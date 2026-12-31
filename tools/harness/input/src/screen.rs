//! The connection to the compositor: one keyboard, held open, and screenshots of the first output.

use std::fs::File;
use std::io::Write;
use std::os::fd::AsFd;
use std::os::unix::fs::FileExt;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::thread::sleep;
use std::time::{Duration, Instant};

use rustix::event::{PollFd, PollFlags};
use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_shm::{Format, WlShm};
use wayland_client::protocol::{wl_buffer, wl_keyboard::KeymapFormat, wl_output, wl_registry, wl_seat, wl_shm, wl_shm_pool};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, WEnum, delegate_noop};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::{
    zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1, zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
};
use wayland_protocols_wlr::screencopy::v1::client::{
    zwlr_screencopy_frame_v1::{self, ZwlrScreencopyFrameV1},
    zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1,
};

use crate::frame::{Area, Frame};
use crate::keys::Action;

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// The compositor resolves the includes with its own xkb data.
const KEYMAP: &str = "xkb_keymap {
    xkb_keycodes { include \"evdev+aliases(qwerty)\" };
    xkb_types { include \"complete\" };
    xkb_compat { include \"complete\" };
    xkb_symbols { include \"pc+us+inet(evdev)\" };
};\0";

/// How long a key stays down, and the pause after it.
pub const TAP: Duration = Duration::from_millis(6);

pub struct Screen {
    connection: Connection,
    queue: EventQueue<State>,
    state: State,
    output: wl_output::WlOutput,
    copier: ZwlrScreencopyManagerV1,
    shm: WlShm,
    keyboard: ZwpVirtualKeyboardV1,
    memory: File,
    buffer: Option<(Shape, wl_buffer::WlBuffer)>,
    /// The part of the output that `next_change` copies, in the compositor's logical pixels. Everything if `None`.
    part: Option<Area>,
    /// A copy that was asked for and waits for the picture to change.
    waiting: Option<(ZwlrScreencopyFrameV1, Shape)>,
    start: Instant,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Shape {
    format: Format,
    width: u32,
    height: u32,
    stride: u32,
}

#[derive(Default)]
struct State {
    shape: Option<Shape>,
    copied: Option<bool>,
    /// When the compositor put the copied picture out, on the monotonic clock.
    committed: u64,
}

/// A picture and when it came: `committed` is when the compositor put it out, `read` when its pixels had arrived
/// here. A picture can only be read once every program has finished drawing it, on the graphics card too.
pub struct Shot {
    pub frame: Frame,
    pub committed: u64,
    pub read: u64,
}

/// Nanoseconds on the monotonic clock, which every process shares.
pub fn now() -> u64 {
    let t = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
    t.tv_sec.cast_unsigned() * 1_000_000_000 + t.tv_nsec.cast_unsigned()
}

impl Screen {
    /// `server` is the compositor that may be typed into: the socket must belong to it or to a process it started.
    pub fn connect(socket: &Path, server: u32) -> Result<Self> {
        let stream = UnixStream::connect(socket)?;
        let peer = rustix::net::sockopt::socket_peercred(&stream)?.pid.as_raw_nonzero().get().cast_unsigned();
        if !descends_from(peer, server) {
            return Err(format!("{} belongs to process {peer}, not to the harness's sway ({server})", socket.display()).into());
        }
        let connection = Connection::from_socket(stream)?;
        let (globals, mut queue) = registry_queue_init::<State>(&connection)?;
        let qh = queue.handle();
        let seat: wl_seat::WlSeat = globals.bind(&qh, 1..=7, ())?;
        let keyboards: ZwpVirtualKeyboardManagerV1 = globals.bind(&qh, 1..=1, ())?;
        let keyboard = keyboards.create_virtual_keyboard(&seat, &qh, ());
        let mut keymap = memory("keymap")?;
        keymap.write_all(KEYMAP.as_bytes())?;
        keyboard.keymap(KeymapFormat::XkbV1.into(), keymap.as_fd(), u32::try_from(KEYMAP.len())?);
        let mut state = State::default();
        let (output, copier, shm) = (globals.bind(&qh, 1..=3, ())?, globals.bind(&qh, 2..=2, ())?, globals.bind(&qh, 1..=1, ())?);
        queue.roundtrip(&mut state)?;
        Ok(Screen {
            connection,
            queue,
            state,
            output,
            copier,
            shm,
            keyboard,
            memory: memory("frame")?,
            buffer: None,
            part: None,
            waiting: None,
            start: Instant::now(),
        })
    }

    pub fn play(&mut self, actions: &[Action]) -> Result<()> {
        for action in actions {
            if let Action::Sleep(ms) = *action {
                sleep(Duration::from_millis(ms));
            }
            self.send(*action)?;
            if matches!(action, Action::Press(_) | Action::Release(_)) {
                sleep(TAP);
            }
        }
        self.delivered()
    }

    /// Sends one event at once. Returns when, on the monotonic clock.
    pub fn send(&mut self, action: Action) -> Result<u64> {
        let stamp = u32::try_from(self.start.elapsed().as_millis() % u128::from(u32::MAX))?;
        match action {
            Action::Press(code) => self.keyboard.key(stamp, code, 1),
            Action::Release(code) => self.keyboard.key(stamp, code, 0),
            Action::Modifiers(held) => self.keyboard.modifiers(held, 0, 0, 0),
            Action::Sleep(_) | Action::Typed => {}
        }
        let at = now();
        self.connection.flush()?;
        Ok(at)
    }

    /// Waits until the compositor has handled everything sent. An error, such as a refused keymap, arrives here
    /// instead of keys vanishing.
    pub fn delivered(&mut self) -> Result<()> {
        self.queue.roundtrip(&mut self.state)?;
        Ok(())
    }

    /// The whole output as it is.
    pub fn capture(&mut self) -> Result<Frame> {
        self.copy_now(None)
    }

    /// The part set with `look_at` as it is.
    pub fn glance(&mut self) -> Result<Frame> {
        self.copy_now(self.part)
    }

    fn copy_now(&mut self, part: Option<Area>) -> Result<Frame> {
        self.stop_waiting();
        let (request, shape) = self.request(false, part)?;
        while self.state.copied.is_none() {
            self.queue.blocking_dispatch(&mut self.state)?;
        }
        Ok(self.read(&request, shape)?.frame)
    }

    /// The next picture that isn't the last one this function gave, or nothing if none came before `deadline`.
    /// The request then stays with the compositor, so no later change is missed.
    pub fn next_change(&mut self, deadline: Instant) -> Result<Option<Shot>> {
        if self.waiting.is_none() {
            self.waiting = Some(self.request(true, self.part)?);
        }
        while self.state.copied.is_none() {
            if self.queue.dispatch_pending(&mut self.state)? > 0 {
                continue;
            }
            self.connection.flush()?;
            let Some(guard) = self.queue.prepare_read() else { continue };
            let left = rustix::time::Timespec::try_from(deadline.saturating_duration_since(Instant::now()))?;
            let mut sockets = [PollFd::from_borrowed_fd(guard.connection_fd(), PollFlags::IN)];
            match rustix::event::poll(&mut sockets, Some(&left)) {
                Ok(0) => return Ok(None),
                Ok(_) => guard.read()?,
                Err(rustix::io::Errno::INTR) => continue,
                Err(e) => return Err(e.into()),
            };
        }
        let (request, shape) = self.waiting.take().ok_or("no screenshot was asked for")?;
        self.read(&request, shape).map(Some)
    }

    /// Copies only a part from now on. A small one is read back in a fraction of the time, and as before not until the
    /// graphics card has finished it.
    pub fn look_at(&mut self, part: Option<Area>) {
        self.stop_waiting();
        self.part = part;
    }

    pub fn stop_waiting(&mut self) {
        if let Some((request, _)) = self.waiting.take() {
            request.destroy();
        }
    }

    /// Asks for a picture: the next one that changed, or the one on screen.
    fn request(&mut self, changed: bool, part: Option<Area>) -> Result<(ZwlrScreencopyFrameV1, Shape)> {
        let qh = self.queue.handle();
        self.state = State::default();
        let request = match part {
            Some(Area { x, y, width, height }) => {
                let [x, y, width, height] = [x, y, width, height].map(|v| i32::try_from(v).unwrap_or(i32::MAX));
                self.copier.capture_output_region(0, &self.output, x, y, width, height, &qh, ())
            }
            None => self.copier.capture_output(0, &self.output, &qh, ()),
        };
        while self.state.shape.is_none() && self.state.copied.is_none() {
            self.queue.blocking_dispatch(&mut self.state)?;
        }
        let shape = self.state.shape.ok_or("the compositor refused a screenshot")?;
        let buffer = self.buffer_for(shape, &qh)?;
        if changed {
            request.copy_with_damage(&buffer);
        } else {
            request.copy(&buffer);
        }
        self.connection.flush()?;
        Ok((request, shape))
    }

    fn read(&mut self, request: &ZwlrScreencopyFrameV1, shape: Shape) -> Result<Shot> {
        let read = now();
        request.destroy();
        if self.state.copied != Some(true) {
            return Err("the compositor failed to copy the screen".into());
        }
        let pixel_bytes = match shape.format {
            Format::Xrgb8888 | Format::Argb8888 | Format::Xbgr8888 | Format::Abgr8888 => 4,
            // What sway gives on an NVIDIA card.
            Format::Rgb888 | Format::Bgr888 => 3,
            other => return Err(format!("screenshots come as {other:?}, which harness-input can't read").into()),
        };
        let mut pixels = vec![0; shape.stride as usize * shape.height as usize];
        self.memory.read_exact_at(&mut pixels, 0)?;
        // The names give the order within a little-endian number, so the last letter comes first.
        let red_first = matches!(shape.format, Format::Xbgr8888 | Format::Abgr8888 | Format::Bgr888);
        let frame = Frame { width: shape.width as usize, pixel_bytes, stride: shape.stride as usize, red_first, pixels };
        Ok(Shot { frame, committed: self.state.committed, read })
    }

    fn buffer_for(&mut self, shape: Shape, qh: &QueueHandle<State>) -> Result<wl_buffer::WlBuffer> {
        if let Some((_, buffer)) = self.buffer.as_ref().filter(|(s, _)| *s == shape) {
            return Ok(buffer.clone());
        }
        let size = u64::from(shape.stride) * u64::from(shape.height);
        // Never smaller: the compositor may still have the old size mapped.
        self.memory.set_len(size.max(self.memory.metadata()?.len()))?;
        let pool = self.shm.create_pool(self.memory.as_fd(), i32::try_from(size)?, qh, ());
        let (width, height, stride) = (i32::try_from(shape.width)?, i32::try_from(shape.height)?, i32::try_from(shape.stride)?);
        let buffer = pool.create_buffer(0, width, height, stride, shape.format, qh, ());
        pool.destroy();
        if let Some((_, old)) = self.buffer.replace((shape, buffer.clone())) {
            old.destroy();
        }
        Ok(buffer)
    }
}

fn memory(name: &str) -> Result<File> {
    Ok(rustix::fs::memfd_create(name, rustix::fs::MemfdFlags::CLOEXEC)?.into())
}

/// A wrapped sway may run a level or two below the process the harness started.
fn descends_from(mut pid: u32, ancestor: u32) -> bool {
    while pid > 1 {
        if pid == ancestor {
            return true;
        }
        // The command name, in parentheses, may itself contain any of the separators.
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
        let parent = stat.rsplit_once(')').and_then(|(_, rest)| rest.split_whitespace().nth(1)?.parse().ok());
        pid = parent.unwrap_or(0);
    }
    false
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwlrScreencopyFrameV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ZwlrScreencopyFrameV1,
        event: zwlr_screencopy_frame_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            zwlr_screencopy_frame_v1::Event::Buffer { format: WEnum::Value(format), width, height, stride } => {
                state.shape = Some(Shape { format, width, height, stride });
            }
            zwlr_screencopy_frame_v1::Event::Ready { tv_sec_hi, tv_sec_lo, tv_nsec } => {
                let seconds = u64::from(tv_sec_hi) << 32 | u64::from(tv_sec_lo);
                state.committed = seconds * 1_000_000_000 + u64::from(tv_nsec);
                state.copied = Some(true);
            }
            zwlr_screencopy_frame_v1::Event::Failed => state.copied = Some(false),
            _ => {}
        }
    }
}

delegate_noop!(State: ignore wl_seat::WlSeat);
delegate_noop!(State: ignore wl_output::WlOutput);
delegate_noop!(State: ignore wl_shm::WlShm);
delegate_noop!(State: ignore wl_buffer::WlBuffer);
delegate_noop!(State: wl_shm_pool::WlShmPool);
delegate_noop!(State: ZwpVirtualKeyboardManagerV1);
delegate_noop!(State: ZwpVirtualKeyboardV1);
delegate_noop!(State: ZwlrScreencopyManagerV1);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ancestry_follows_parents() {
        let me = std::process::id();
        let mut child = std::process::Command::new("sleep").arg("5").spawn().unwrap();
        assert!(descends_from(child.id(), me) && descends_from(me, me));
        assert!(!descends_from(me, child.id()));
        child.kill().unwrap();
        child.wait().unwrap();
    }
}
