//! winit + softbuffer window with cpal audio and frame pacing.
use crate::audio::AudioOut;
use crate::input::map_key;
use crate::save::write_save;
use crate::FB_W;
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::PhysicalKey;
use winit::window::{Window, WindowId};

pub struct WindowOpts {
    pub title: String,
    pub scale: u32,
    pub save_path: Option<PathBuf>,
    pub no_audio: bool,
    pub stats: bool,
}

impl Default for WindowOpts {
    fn default() -> Self {
        WindowOpts { title: "snes".into(), scale: 3, save_path: None, no_audio: false, stats: false }
    }
}

struct App {
    snes: snes::Snes,
    opts: WindowOpts,
    window: Option<Arc<Window>>,
    surface: Option<softbuffer::Surface<Arc<Window>, Arc<Window>>>,
    audio: Option<AudioOut>,
    keys: u16,
    next_frame: Instant,
    stat_t: Instant,
    stat_frames: u32,
    abuf: Vec<i16>,
    frame_dur: Duration,
}

impl App {
    fn frame(&mut self) {
        self.snes.set_pad(0, self.keys);
        self.snes.run_frame();
        self.abuf.clear();
        self.snes.take_audio(&mut self.abuf);
        if let Some(a) = &self.audio {
            a.push(&self.abuf);
        }
        if self.snes.sram_dirty() {
            if let Some(p) = &self.opts.save_path {
                write_save(p, self.snes.sram());
            }
            self.snes.clear_sram_dirty();
        }
        self.stat_frames += 1;
        if self.opts.stats && self.stat_t.elapsed() >= Duration::from_secs(2) {
            eprintln!("{:.1} fps", self.stat_frames as f64 / self.stat_t.elapsed().as_secs_f64());
            self.stat_t = Instant::now();
            self.stat_frames = 0;
        }
    }

    fn present(&mut self) {
        let (Some(w), Some(surf)) = (&self.window, &mut self.surface) else { return };
        let sz = w.inner_size();
        let (Some(nw), Some(nh)) = (NonZeroU32::new(sz.width), NonZeroU32::new(sz.height)) else { return };
        if surf.resize(nw, nh).is_err() {
            return;
        }
        let Ok(mut buf) = surf.buffer_mut() else { return };
        let fb = self.snes.fb();
        let rows = self.snes.visible_lines();
        let scale = (sz.width as usize / FB_W).min(sz.height as usize / rows).max(1);
        let (ox, oy) = ((sz.width as usize).saturating_sub(FB_W * scale) / 2, (sz.height as usize).saturating_sub(rows * scale) / 2);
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
        if self.window.is_some() {
            return;
        }
        let rows = self.snes.visible_lines() as u32;
        let attrs = Window::default_attributes()
            .with_title(self.opts.title.clone())
            .with_inner_size(LogicalSize::new((FB_W as u32 * self.opts.scale) as f64, (rows * self.opts.scale) as f64));
        let w = Arc::new(el.create_window(attrs).expect("window"));
        let ctx = softbuffer::Context::new(w.clone()).expect("softbuffer context");
        self.surface = Some(softbuffer::Surface::new(&ctx, w.clone()).expect("softbuffer surface"));
        self.window = Some(w);
        self.next_frame = Instant::now();
        el.set_control_flow(ControlFlow::Poll);
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _id: WindowId, ev: WindowEvent) {
        match ev {
            WindowEvent::CloseRequested => el.exit(),
            WindowEvent::KeyboardInput { event, .. } => {
                if let PhysicalKey::Code(c) = event.physical_key {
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
        let now = Instant::now();
        if now >= self.next_frame {
            self.frame();
            self.next_frame += self.frame_dur;
            if self.next_frame + Duration::from_millis(100) < now {
                self.next_frame = now;
            }
            if let Some(w) = &self.window {
                w.request_redraw();
            }
        }
        el.set_control_flow(ControlFlow::WaitUntil(self.next_frame));
    }
}

pub fn run_windowed(snes: snes::Snes, opts: WindowOpts) -> Result<(), String> {
    let audio = if opts.no_audio { None } else { AudioOut::new() };
    let el = EventLoop::new().map_err(|e| e.to_string())?;
    let frame_dur = Duration::from_secs_f64(1.0 / snes.fps());
    let mut app = App {
        snes,
        opts,
        window: None,
        surface: None,
        audio,
        keys: 0,
        next_frame: Instant::now(),
        stat_t: Instant::now(),
        stat_frames: 0,
        abuf: Vec::new(),
        frame_dur,
    };
    el.run_app(&mut app).map_err(|e| e.to_string())?;
    if app.snes.sram_dirty() {
        if let Some(p) = &app.opts.save_path {
            write_save(p, app.snes.sram());
        }
    }
    Ok(())
}
