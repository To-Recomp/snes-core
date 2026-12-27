//! The winit window: softbuffer picture, keyboard, gilrs pads, no overlay. What a build with the `plain-window` feature plays in when
//! the `torec_player` library is not there (a development tree).
use super::{App, Tick};
use crate::input::map_key;
use crate::pad::Gamepad;
use crate::FB_W;
use std::num::NonZeroU32;
use std::sync::Arc;
use std::time::Instant;
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::KeyCode;
use winit::keyboard::PhysicalKey;
use winit::window::{Fullscreen, Window as WinitWindow, WindowId};

pub struct Plain {
    window: Option<Arc<WinitWindow>>,
    surface: Option<softbuffer::Surface<Arc<WinitWindow>, Arc<WinitWindow>>>,
    pad: Option<Gamepad>,
    alt: bool,
}

impl Plain {
    pub fn new(with_pad: bool) -> Plain {
        Plain {
            window: None,
            surface: None,
            pad: if with_pad { Gamepad::new() } else { None },
            alt: false,
        }
    }
}

impl App {
    /// Keys of the pads, polled once per frame.
    pub(super) fn pad_keys(&mut self) -> u16 {
        self.plain.pad.as_mut().map_or(0, |p| p.poll())
    }

    fn toggle_fullscreen(&mut self) {
        if let Some(w) = &self.plain.window {
            let on = w.fullscreen().is_some();
            w.set_fullscreen((!on).then_some(Fullscreen::Borderless(None)));
        }
    }

    fn present(&mut self) {
        let (Some(w), Some(surf)) = (&self.plain.window, &mut self.plain.surface) else {
            return;
        };
        let sz = w.inner_size();
        let (Some(nw), Some(nh)) = (NonZeroU32::new(sz.width), NonZeroU32::new(sz.height)) else {
            return;
        };
        if surf.resize(nw, nh).is_err() {
            return;
        }
        let Ok(mut buf) = surf.buffer_mut() else {
            return;
        };
        let fb = self.snes.fb();
        let rows = self.snes.visible_lines();
        let scale = (sz.width as usize / FB_W)
            .min(sz.height as usize / rows)
            .max(1);
        let (ox, oy) = (
            (sz.width as usize).saturating_sub(FB_W * scale) / 2,
            (sz.height as usize).saturating_sub(rows * scale) / 2,
        );
        buf.fill(0);
        for y in 0..rows * scale {
            let dy = oy + y;
            if dy >= sz.height as usize {
                break;
            }
            for x in 0..FB_W * scale {
                let dx = ox + x;
                if dx < sz.width as usize {
                    buf[dy * sz.width as usize + dx] = fb[(y / scale) * FB_W + x / scale];
                }
            }
        }
        let _ = buf.present();
    }
}

impl ApplicationHandler for App {
    fn resumed(&mut self, el: &ActiveEventLoop) {
        if self.plain.window.is_some() {
            return;
        }
        let rows = self.snes.visible_lines() as u32;
        let scale = self.opts.scale.unwrap_or(3);
        let attrs = WinitWindow::default_attributes()
            .with_title(self.opts.title.clone())
            .with_inner_size(LogicalSize::new(
                (FB_W as u32 * scale) as f64,
                (rows * scale) as f64,
            ));
        let attrs = if self.opts.fullscreen {
            attrs.with_fullscreen(Some(Fullscreen::Borderless(None)))
        } else {
            attrs
        };
        let w = Arc::new(el.create_window(attrs).expect("window"));
        let ctx = softbuffer::Context::new(w.clone()).expect("softbuffer context");
        self.plain.surface =
            Some(softbuffer::Surface::new(&ctx, w.clone()).expect("softbuffer surface"));
        self.plain.window = Some(w);
        self.next_frame = Instant::now();
        self.last_frame = self.next_frame;
        el.set_control_flow(ControlFlow::Poll);
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _id: WindowId, ev: WindowEvent) {
        match ev {
            WindowEvent::CloseRequested => el.exit(),
            WindowEvent::Focused(false) => {
                self.keys = 0;
                self.plain.alt = false;
                self.fast_key = false;
            }
            WindowEvent::KeyboardInput { event, .. } => {
                if let PhysicalKey::Code(c) = event.physical_key {
                    let pressed = event.state == ElementState::Pressed;
                    match c {
                        KeyCode::AltLeft | KeyCode::AltRight => self.plain.alt = pressed,
                        KeyCode::Tab => self.fast_key = pressed,
                        KeyCode::F11 | KeyCode::Enter
                            if pressed
                                && !event.repeat
                                && (c == KeyCode::F11 || self.plain.alt) =>
                        {
                            self.toggle_fullscreen();
                            return;
                        }
                        _ => {}
                    }
                    let k = map_key(c);
                    if event.state == ElementState::Pressed {
                        self.keys |= k;
                    } else {
                        self.keys &= !k;
                    }
                }
            }
            WindowEvent::RedrawRequested => self.present(),
            _ => {}
        }
    }

    fn about_to_wait(&mut self, el: &ActiveEventLoop) {
        match self.tick(Instant::now()) {
            Tick::Exit => return el.exit(),
            Tick::Ran => {
                if let Some(w) = &self.plain.window {
                    w.request_redraw();
                }
            }
            Tick::Idle => {}
        }
        el.set_control_flow(ControlFlow::WaitUntil(self.next_frame));
    }
}

pub(super) fn run(app: &mut App) -> Result<(), String> {
    EventLoop::new()
        .map_err(|e| e.to_string())?
        .run_app(app)
        .map_err(|e| e.to_string())
}
