//! harness-input --control MS: a window of a few rectangles that does nothing but move one of them MS milliseconds
//! after a key goes down. Timing it shows what the measurement itself adds, and that a delay of known length is seen.
//! Prints when it got each key and when it handed over the picture, on the monotonic clock.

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

use crate::screen::{Result, now};

const WIDTH: i32 = 1280;
const HEIGHT: i32 = 800;
const ROW: i32 = 24;
const ROWS: i32 = 30;
const BACKGROUND: u32 = 0x001e_1e2e;
const CURSOR: u32 = 0x0031_3244;

struct Control {
    delay: Duration,
    surface: wl_surface::WlSurface,
    memory: File,
    buffers: Vec<wl_buffer::WlBuffer>,
    row: i32,
    drawn: usize,
    shown: bool,
}

pub fn run(delay: Duration) -> Result<()> {
    let connection = Connection::connect_to_env()?;
    let (globals, mut queue) = registry_queue_init::<Control>(&connection)?;
    let qh = queue.handle();
    let compositor: wl_compositor::WlCompositor = globals.bind(&qh, 4..=4, ())?;
    let shm: wl_shm::WlShm = globals.bind(&qh, 1..=1, ())?;
    let shell: xdg_wm_base::XdgWmBase = globals.bind(&qh, 1..=1, ())?;
    let seat: wl_seat::WlSeat = globals.bind(&qh, 1..=5, ())?;
    seat.get_keyboard(&qh, ());
    let surface = compositor.create_surface(&qh, ());
    shell.get_xdg_surface(&surface, &qh, ()).get_toplevel(&qh, ()).set_title("control".to_owned());
    surface.commit();
    let size = WIDTH * HEIGHT * 4;
    let memory: File = rustix::fs::memfd_create("control", rustix::fs::MemfdFlags::CLOEXEC)?.into();
    memory.set_len(u64::try_from(size)? * 2)?;
    let pool = shm.create_pool(memory.as_fd(), size * 2, &qh, ());
    let buffers = (0..2).map(|i| pool.create_buffer(i * size, WIDTH, HEIGHT, WIDTH * 4, Format::Xrgb8888, &qh, ())).collect();
    let mut control = Control { delay, surface, memory, buffers, row: 0, drawn: 0, shown: false };
    loop {
        queue.blocking_dispatch(&mut control)?;
    }
}

impl Control {
    fn draw(&mut self) -> std::io::Result<()> {
        self.drawn = (self.drawn + 1) % self.buffers.len();
        let mut pixels = Vec::with_capacity((WIDTH * HEIGHT * 4) as usize);
        for y in 0..HEIGHT {
            let color = if y / ROW == self.row { CURSOR } else { BACKGROUND };
            for _ in 0..WIDTH {
                pixels.extend(color.to_le_bytes());
            }
        }
        self.memory.write_all_at(&pixels, (self.drawn * pixels.len()) as u64)?;
        self.surface.attach(Some(&self.buffers[self.drawn]), 0, 0);
        self.surface.damage_buffer(0, 0, WIDTH, HEIGHT);
        self.surface.commit();
        Ok(())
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
        if let wl_keyboard::Event::Key { state: WEnum::Value(wl_keyboard::KeyState::Pressed), .. } = event {
            let got = now();
            sleep(control.delay);
            control.row = (control.row + 1) % ROWS;
            if control.draw().is_ok() && connection.flush().is_ok() {
                println!("{got} {}", now());
            }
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
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            surface.ack_configure(serial);
            if !std::mem::replace(&mut control.shown, true) && control.draw().is_err() {
                std::process::exit(1);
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
delegate_noop!(Control: ignore xdg_toplevel::XdgToplevel);
delegate_noop!(Control: wl_shm_pool::WlShmPool);
delegate_noop!(Control: wl_compositor::WlCompositor);
