//! harness-input --control: the least a program can do, to measure what measuring costs. A window with one marked row,
//! which `j` moves down and `k` up as soon as the key arrives. It redraws those two rows and nothing else.
//! `0`, `1`, `2` and `3` make every later move wait for 0, 5, 10 or 25 ms, which shows that a known delay is seen.
//! `l` does nothing until it goes up. Then it draws the barcode of the next number, as a preview that was ready.
//! For each move and barcode it prints when the key came and when it had handed over the picture, on the monotonic clock.

use std::fs::File;
use std::os::fd::AsFd;
use std::os::unix::fs::FileExt;
use std::thread::sleep;
use std::time::Duration;

use wayland_client::globals::{GlobalListContents, registry_queue_init};
use wayland_client::protocol::{
    wl_buffer, wl_compositor, wl_keyboard, wl_registry, wl_seat,
    wl_shm::{self, Format},
    wl_shm_pool, wl_surface,
};
use wayland_client::{Connection, Dispatch, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

use crate::frame::barcode_bits;
use crate::screen::{Result, now};

/// Rows of scout's size, below a bar like its own.
const TOP: i32 = 32;
const ROW: i32 = 24;
const BACKGROUND: u32 = 0x001e_1e2e;
const CURSOR: u32 = 0x0031_3244;
/// evdev codes and what they do.
const DOWN: u32 = 36;
const UP: u32 = 37;
const HELD: u32 = 38;
/// Where the barcode is: from this far right of the middle of the window, in two columns of this width.
const CODE: i32 = 40;
const COLUMN: i32 = 36;
const BRIGHT: u32 = 0x00cd_d6f4;
const DELAYS: [(u32, u64); 4] = [(11, 0), (2, 5), (3, 10), (4, 25)];

struct Control {
    delay: Duration,
    surface: wl_surface::WlSurface,
    shm: wl_shm::WlShm,
    memory: File,
    /// Two pictures, and the row that is marked in each.
    buffers: Vec<(wl_buffer::WlBuffer, i32)>,
    /// What the buffers were made for. The compositor names the real size only once the window is there.
    opened: (i32, i32),
    size: (i32, i32),
    row: i32,
    drawn: usize,
    number: u8,
}

pub fn run() -> Result<()> {
    let connection = Connection::connect_to_env()?;
    let (globals, mut queue) = registry_queue_init::<Control>(&connection)?;
    let qh = queue.handle();
    let compositor: wl_compositor::WlCompositor = globals.bind(&qh, 4..=4, ())?;
    let shell: xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=1, ())?;
    let seat: wl_seat::WlSeat = globals.bind(&qh, 1..=5, ())?;
    seat.get_keyboard(&qh, ());
    let surface = compositor.create_surface(&qh, ());
    shell.get_xdg_surface(&surface, &qh, ()).get_toplevel(&qh, ()).set_title("control".to_owned());
    surface.commit();
    let memory = rustix::fs::memfd_create("control", rustix::fs::MemfdFlags::CLOEXEC)?.into();
    let shm = globals.bind(&qh, 1..=1, ())?;
    let mut control = Control {
        delay: Duration::ZERO,
        surface,
        shm,
        memory,
        buffers: Vec::new(),
        size: (1280, 800),
        opened: (0, 0),
        row: 5,
        drawn: 0,
        number: 0,
    };
    loop {
        queue.blocking_dispatch(&mut control)?;
    }
}

impl Control {
    fn open(&mut self, qh: &QueueHandle<Self>) -> Result<()> {
        let (width, height) = self.size;
        let size = width * height * 4;
        self.opened = self.size;
        for (buffer, _) in self.buffers.drain(..) {
            buffer.destroy();
        }
        self.memory.set_len(self.memory.metadata()?.len().max(u64::try_from(size)? * 2))?;
        let pool = self.shm.create_pool(self.memory.as_fd(), size * 2, qh, ());
        let picture = BACKGROUND.to_le_bytes().repeat(usize::try_from(width * height)?);
        for i in 0..2 {
            self.memory.write_all_at(&picture, u64::try_from(i * size)?)?;
            self.buffers.push((pool.create_buffer(i * size, width, height, width * 4, Format::Xrgb8888, qh, ()), self.row));
        }
        self.surface.damage_buffer(0, 0, width, height);
        self.draw(self.row)
    }

    fn draw(&mut self, before: i32) -> Result<()> {
        self.drawn = 1 - self.drawn;
        let marked = self.buffers[self.drawn].1;
        self.fill(marked, BACKGROUND)?;
        self.fill(self.row, CURSOR)?;
        self.buffers[self.drawn].1 = self.row;
        self.draw_code()?;
        self.surface.attach(Some(&self.buffers[self.drawn].0), 0, 0);
        for row in [before, self.row] {
            self.surface.damage_buffer(0, TOP + row * ROW, self.size.0, ROW);
        }
        self.surface.commit();
        Ok(())
    }

    fn fill(&self, row: i32, color: u32) -> Result<()> {
        let (width, height) = self.size;
        let start = i32::try_from(self.drawn)? * width * height + (TOP + row * ROW) * width;
        let pixels = color.to_le_bytes().repeat(usize::try_from(width * ROW)?);
        Ok(self.memory.write_all_at(&pixels, u64::try_from(start)? * 4)?)
    }

    /// Into the picture that is drawn next. There is none before the first number, and then this costs nothing.
    fn draw_code(&self) -> Result<()> {
        if self.number == 0 {
            return Ok(());
        }
        let (width, height) = self.size;
        let left = width / 2 + CODE;
        for (i, bit) in (0..).zip(barcode_bits(self.number)) {
            for y in TOP + 2 * i * ROW..TOP + (2 * i + 1) * ROW {
                let pixels =
                    [BRIGHT, if bit { BRIGHT } else { BACKGROUND }].map(|c| c.to_le_bytes().repeat(COLUMN as usize)).concat();
                let start = i32::try_from(self.drawn)? * width * height + y * width + left;
                self.memory.write_all_at(&pixels, u64::try_from(start)? * 4)?;
            }
        }
        self.surface.damage_buffer(left, TOP, 2 * COLUMN, 24 * ROW);
        Ok(())
    }

    fn let_go(&mut self, code: u32, connection: &Connection) -> Result<()> {
        if code != HELD {
            return Ok(());
        }
        let got = now();
        sleep(self.delay);
        self.number = self.number.wrapping_add(1).max(1);
        self.draw(self.row)?;
        connection.flush()?;
        println!("{got} {}", now());
        Ok(())
    }

    fn key(&mut self, code: u32, connection: &Connection) -> Result<()> {
        let got = now();
        if let Some((_, delay)) = DELAYS.iter().find(|(c, _)| *c == code) {
            self.delay = Duration::from_millis(*delay);
        }
        let step = i32::from(code == DOWN) - i32::from(code == UP);
        let row = self.row + step;
        if step == 0 || row < 0 || TOP + (row + 1) * ROW > self.size.1 {
            return Ok(());
        }
        sleep(self.delay);
        let before = std::mem::replace(&mut self.row, row);
        self.draw(before)?;
        connection.flush()?;
        println!("{got} {}", now());
        Ok(())
    }
}

/// Nothing is worth measuring after a failure.
fn check(result: Result<()>) {
    if let Err(e) = result {
        eprintln!("control: {e}");
        std::process::exit(1);
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, ()> for Control {
    fn event(
        control: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        (): &(),
        connection: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_keyboard::Event::Key { key, state: WEnum::Value(wl_keyboard::KeyState::Pressed), .. } => {
                check(control.key(key, connection));
            }
            wl_keyboard::Event::Key { key, state: WEnum::Value(wl_keyboard::KeyState::Released), .. } => {
                check(control.let_go(key, connection));
            }
            _ => {}
        }
    }
}

impl Dispatch<xdg_toplevel::XdgToplevel, ()> for Control {
    fn event(
        control: &mut Self,
        _: &xdg_toplevel::XdgToplevel,
        event: xdg_toplevel::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_toplevel::Event::Configure { width, height, .. } = event
            && width > 0
            && height > 0
        {
            control.size = (width, height);
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for Control {
    fn event(
        control: &mut Self,
        surface: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        (): &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            surface.ack_configure(serial);
            if control.opened != control.size {
                check(control.open(qh));
            }
        }
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for Control {
    fn event(
        _: &mut Self,
        shell: &xdg_wm_base::XdgWmBase,
        event: xdg_wm_base::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            shell.pong(serial);
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Control {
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

delegate_noop!(Control: ignore wl_seat::WlSeat);
delegate_noop!(Control: ignore wl_shm::WlShm);
delegate_noop!(Control: ignore wl_buffer::WlBuffer);
delegate_noop!(Control: ignore wl_surface::WlSurface);
delegate_noop!(Control: wl_shm_pool::WlShmPool);
delegate_noop!(Control: wl_compositor::WlCompositor);
