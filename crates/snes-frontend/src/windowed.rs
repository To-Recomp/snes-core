//! winit + softbuffer window with cpal audio and frame pacing.
use crate::audio::{output_devices, AudioOut};
use crate::headless::wav_bytes;
use crate::input::{map_key, Poke, Script};
use crate::pad::Gamepad;
use crate::player::{Player, Window};
use crate::save::write_save;
use crate::FB_W;
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::KeyCode;
use winit::keyboard::PhysicalKey;
use winit::window::{Fullscreen, Window as WinitWindow, WindowId};

pub struct WindowOpts {
    pub title: String,
    /// `--scale`; None = the `video/scale` setting (3 in the plain window).
    pub scale: Option<u32>,
    pub save_path: Option<PathBuf>,
    pub no_audio: bool,
    pub stats: bool,
    /// `--fullscreen` (the plain window; the player's setting `video/fullscreen` otherwise).
    pub fullscreen: bool,
    /// Emulation speed against real time (1.0 = real time, 0 = as fast as possible, no sound); Tab held = 4x.
    pub speed: f64,
    /// Scripted input instead of keyboard and pad (reproducible runs and tests); `frames` and `pokes` as in headless runs.
    pub script: Option<Script>,
    pub pokes: Vec<Poke>,
    /// Exit after this many frames.
    pub max_frames: Option<u64>,
    /// Write every audio sample handed to the sound device (32 kHz stereo, before resampling) here on exit.
    pub wav: Option<PathBuf>,
}

impl Default for WindowOpts {
    fn default() -> Self {
        WindowOpts {
            title: "snes".into(),
            scale: None,
            save_path: None,
            no_audio: false,
            stats: false,
            fullscreen: false,
            speed: 1.0,
            script: None,
            pokes: Vec::new(),
            max_frames: None,
            wav: None,
        }
    }
}

enum Tick {
    Idle,
    Ran,
    Exit,
}

struct App {
    snes: snes::Snes,
    opts: WindowOpts,
    window: Option<Arc<WinitWindow>>,
    surface: Option<softbuffer::Surface<Arc<WinitWindow>, Arc<WinitWindow>>>,
    audio: Option<AudioOut>,
    pad: Option<Gamepad>,
    keys: u16,
    alt: bool,
    fast_key: bool,
    cur_speed: f64,
    next_frame: Instant,
    last_frame: Instant,
    last_elapsed: u32,
    max_gap: Duration,
    stat_t: Instant,
    stat_frames: u32,
    abuf: Vec<i16>,
    recorded: Vec<i16>,
    frame_dur: Duration,
    frames: u64,
    next_poke: usize,
}

impl App {
    /// Run one `run_frame`; returns the video frames of emulated time it covered (a long DMA in forced blank spans several).
    fn frame(&mut self) -> u32 {
        self.frames += 1;
        while self.next_poke < self.opts.pokes.len()
            && self.opts.pokes[self.next_poke].frame <= self.frames
        {
            let p = self.opts.pokes[self.next_poke];
            self.snes.poke_wram(p.addr, p.val);
            self.next_poke += 1;
        }
        let keys = match self.opts.script.as_mut() {
            Some(s) => s.keys_at(self.frames),
            None => self.keys | self.pad.as_mut().map_or(0, |p| p.poll()),
        };
        self.snes.set_pad(0, keys);
        let now = Instant::now();
        self.max_gap = self
            .max_gap
            .max((now - self.last_frame).div_f64(self.last_elapsed as f64));
        self.last_frame = now;
        let f0 = self.snes.frame_count();
        self.snes.run_frame();
        let elapsed = (self.snes.frame_count() - f0).max(1) as u32;
        self.last_elapsed = elapsed;
        self.abuf.clear();
        self.snes.take_audio(&mut self.abuf);
        if let (Some(a), true) = (&self.audio, self.cur_speed == 1.0) {
            a.push(&self.abuf);
        }
        if self.opts.wav.is_some() {
            self.recorded.extend_from_slice(&self.abuf);
        }
        if self.snes.sram_dirty() {
            if let Some(p) = &self.opts.save_path {
                write_save(p, self.snes.sram());
            }
            self.snes.clear_sram_dirty();
        }
        self.stat_frames += elapsed;
        let stat_now = Instant::now();
        if self.opts.stats && stat_now - self.stat_t >= Duration::from_secs(2) {
            let audio = self.audio.as_ref().map_or(String::new(), |a| {
                let c = a.counters();
                format!(
                    ", audio queue {} ms, underrun {} frames, dropped {} frames",
                    a.queued() * 1000 / crate::AUDIO_RATE as usize,
                    c.underrun_frames.load(Ordering::Relaxed),
                    c.dropped_frames.load(Ordering::Relaxed)
                )
            });
            eprintln!(
                "{:.2} fps, longest frame interval {:.1} ms{audio}, frame {}",
                self.stat_frames as f64 / (stat_now - self.stat_t).as_secs_f64(),
                self.max_gap.as_secs_f64() * 1000.0,
                self.frames
            );
            // The interval ends where it was measured, not after the write above: a slow stderr (a redirected file on
            // Windows takes about 20 ms) would otherwise drop its time from the next interval and not its catch-up frames.
            self.stat_t = stat_now;
            self.stat_frames = 0;
            self.max_gap = Duration::ZERO;
        }
        elapsed
    }

    /// One wake-up of the pacing loop: runs the frame that is due, if any.
    fn tick(&mut self, now: Instant) -> Tick {
        let speed = if self.fast_key { 4.0 } else { self.opts.speed };
        if speed != self.cur_speed {
            self.cur_speed = speed;
            if let Some(a) = &self.audio {
                a.clear();
            }
            self.next_frame = now;
        }
        if now < self.next_frame {
            return Tick::Idle;
        }
        // Unlimited speed runs frames for ~10 ms per wake-up so the window keeps being served.
        let end = now + Duration::from_millis(10);
        loop {
            if self.opts.max_frames.is_some_and(|m| self.frames >= m) {
                return Tick::Exit;
            }
            let elapsed = self.frame();
            if speed > 0.0 {
                self.next_frame += self.frame_dur.mul_f64(elapsed as f64 / speed);
                if self.next_frame + Duration::from_millis(100) < now {
                    self.next_frame = now;
                }
                break;
            }
            if Instant::now() >= end {
                break;
            }
        }
        Tick::Ran
    }

    fn toggle_fullscreen(&mut self) {
        if let Some(w) = &self.window {
            let on = w.fullscreen().is_some();
            w.set_fullscreen((!on).then_some(Fullscreen::Borderless(None)));
        }
    }

    fn present(&mut self) {
        let (Some(w), Some(surf)) = (&self.window, &mut self.surface) else {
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
        if self.window.is_some() {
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
        self.surface = Some(softbuffer::Surface::new(&ctx, w.clone()).expect("softbuffer surface"));
        self.window = Some(w);
        self.next_frame = Instant::now();
        self.last_frame = self.next_frame;
        el.set_control_flow(ControlFlow::Poll);
    }

    fn window_event(&mut self, el: &ActiveEventLoop, _id: WindowId, ev: WindowEvent) {
        match ev {
            WindowEvent::CloseRequested => el.exit(),
            WindowEvent::Focused(false) => {
                self.keys = 0;
                self.alt = false;
                self.fast_key = false;
            }
            WindowEvent::KeyboardInput { event, .. } => {
                if let PhysicalKey::Code(c) = event.physical_key {
                    let pressed = event.state == ElementState::Pressed;
                    match c {
                        KeyCode::AltLeft | KeyCode::AltRight => self.alt = pressed,
                        KeyCode::Tab => self.fast_key = pressed,
                        KeyCode::F11 | KeyCode::Enter
                            if pressed && !event.repeat && (c == KeyCode::F11 || self.alt) =>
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
                if let Some(w) = &self.window {
                    w.request_redraw();
                }
            }
            Tick::Idle => {}
        }
        el.set_control_flow(ControlFlow::WaitUntil(self.next_frame));
    }
}

impl App {
    /// Plays in the window of the `torec_player` library: its keyboard and pads (through the bindings of settings.toml), its overlay.
    fn run_player(&mut self, mut player: Player) {
        self.next_frame = Instant::now();
        self.last_frame = self.next_frame;
        let mut audio_generation = player.poll().audio_generation;
        loop {
            let st = player.poll();
            if st.quit != 0 {
                break;
            }
            self.keys = map_actions(st.actions);
            self.fast_key = st.fast != 0;
            if st.audio_generation != audio_generation && !self.opts.no_audio {
                audio_generation = st.audio_generation;
                self.audio = AudioOut::open(player.audio_device().as_deref());
            }
            if let Some(a) = &self.audio {
                a.set_volume(st.volume);
            }
            let now = Instant::now();
            match self.tick(now) {
                Tick::Exit => break,
                Tick::Ran => {
                    let rows = self.snes.visible_lines();
                    player.present(&self.snes.fb()[..FB_W * rows], FB_W, rows);
                }
                Tick::Idle => std::thread::sleep((self.next_frame - now).min(Duration::from_millis(2))),
            }
        }
    }
}

/// The console's buttons from the player's positional ones: the bottom button is B, the right one A, the left Y, the top X.
fn map_actions(a: u32) -> u16 {
    use crate::player::action::*;
    use snes::key;
    [
        (UP, key::UP),
        (DOWN, key::DOWN),
        (LEFT, key::LEFT),
        (RIGHT, key::RIGHT),
        (SOUTH, key::B),
        (EAST, key::A),
        (WEST, key::Y),
        (NORTH, key::X),
        (L1, key::L),
        (R1, key::R),
        (START, key::START),
        (SELECT, key::SELECT),
    ]
    .iter()
    .fold(0, |k, &(bit, snes_key)| if a & bit != 0 { k | snes_key } else { k })
}

pub fn run_windowed(snes: snes::Snes, opts: WindowOpts) -> Result<(), String> {
    let frame_dur = Duration::from_secs_f64(1.0 / snes.fps());
    let player = match Player::open(&Window {
        title: &opts.title,
        width: FB_W,
        height: snes.visible_lines(),
        scale: opts.scale.unwrap_or(0),
        fullscreen: opts.fullscreen.then_some(true),
        audio_devices: &if opts.no_audio { Vec::new() } else { output_devices() },
    }) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("settings overlay unavailable ({e}): plain window");
            None
        }
    };
    let mut player = player;
    let audio = if opts.no_audio {
        None
    } else {
        AudioOut::open(player.as_mut().and_then(|p| p.audio_device()).as_deref())
    };
    let mut app = App {
        snes,
        opts,
        window: None,
        surface: None,
        audio,
        pad: if player.is_none() { Gamepad::new() } else { None },
        keys: 0,
        alt: false,
        fast_key: false,
        cur_speed: 1.0,
        next_frame: Instant::now(),
        last_frame: Instant::now(),
        last_elapsed: 1,
        max_gap: Duration::ZERO,
        stat_t: Instant::now(),
        stat_frames: 0,
        abuf: Vec::new(),
        recorded: Vec::new(),
        frame_dur,
        frames: 0,
        next_poke: 0,
    };
    app.opts.pokes.sort_by_key(|p| p.frame);
    match player {
        Some(p) => app.run_player(p),
        None => EventLoop::new()
            .map_err(|e| e.to_string())?
            .run_app(&mut app)
            .map_err(|e| e.to_string())?,
    }
    if let Some(p) = &app.opts.wav {
        std::fs::write(p, wav_bytes(&app.recorded)).map_err(|e| format!("{}: {e}", p.display()))?;
    }
    if app.snes.sram_dirty() {
        if let Some(p) = &app.opts.save_path {
            write_save(p, app.snes.sram());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::player::action::*;
    use snes::key;

    #[test]
    fn positional_buttons_map_to_the_super_famicom_pad() {
        assert_eq!(map_actions(SOUTH), key::B);
        assert_eq!(map_actions(EAST), key::A);
        assert_eq!(map_actions(WEST), key::Y);
        assert_eq!(map_actions(NORTH), key::X);
        assert_eq!(map_actions(L1 | R1), key::L | key::R);
        assert_eq!(map_actions(UP | RIGHT | START | SELECT), key::UP | key::RIGHT | key::START | key::SELECT);
        assert_eq!(map_actions(1 << 10 | 1 << 11), 0, "L2 and R2 do nothing");
    }
}
