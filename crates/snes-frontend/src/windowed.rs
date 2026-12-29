//! The window of the player: frame pacing, audio, input. The picture and the controls come from the `torec_player` library when it is
//! there (SDL3 window with the settings overlay, see player.rs), else from the plain winit window (feature `plain-window`).
use crate::audio::AudioOut;
use crate::headless::wav_bytes;
use crate::input::{Poke, Script};
use crate::player::{cap, Player, Poll, Window, STATE_LOAD, STATE_SAVE};
use crate::save::write_save;
use crate::states;
use crate::FB_W;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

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

#[cfg(feature = "plain-window")]
mod plain;
#[cfg(not(feature = "plain-window"))]
mod plain {
    //! Without the `plain-window` feature the library is the only window.
    use super::App;

    pub struct Plain;

    impl Plain {
        pub fn new(_with_pad: bool) -> Plain {
            Plain
        }
    }

    impl App {
        pub(super) fn pad_keys(&mut self) -> u16 {
            0
        }
    }

    pub(super) fn run(_app: &mut App) -> Result<(), String> {
        Err("no window: this build plays only in the window of the torec_player library (playerlib/ of the release archive, $TOREC_PLAYER_LIB with $TOREC_MANIFEST), which was not found or could not open one (see above)".into())
    }
}

struct App {
    snes: snes::Snes,
    /// The player's speed setting (1, 2 or 4) and whether the overlay holds the game still.
    speed_setting: f64,
    paused: bool,
    /// The picture's quality as the settings say: internal resolution 1..=4, wide aspect.
    quality: (usize, bool),
    opts: WindowOpts,
    audio: Option<AudioOut>,
    #[cfg_attr(not(feature = "plain-window"), allow(dead_code))]
    plain: plain::Plain,
    keys: u16,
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
            None => self.keys | self.pad_keys(),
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
        // The sound follows the speed up to 2x (higher pitch); faster than that it is muted (decimating 4x or more is noise).
        if let (Some(a), true) = (&self.audio, self.cur_speed > 0.0 && self.cur_speed <= 2.0) {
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
        let speed = if self.fast_key {
            4.0
        } else if self.opts.speed == 1.0 {
            self.speed_setting
        } else {
            self.opts.speed
        };
        if self.paused {
            return Tick::Idle;
        }
        if speed != self.cur_speed {
            self.cur_speed = speed;
            if let Some(a) = &self.audio {
                a.clear();
                a.set_speed(speed.clamp(1.0, 2.0));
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
}

impl App {
    /// Plays in the window of the `torec_player` library: its keyboard and pads (through the bindings of settings.toml), its overlay.
    fn run_player(&mut self, mut player: Player) {
        self.next_frame = Instant::now();
        self.last_frame = self.next_frame;
        let mut last_present = Instant::now();
        let mut audio_generation = player.poll().audio_generation;
        loop {
            let st = player.poll();
            if st.quit != 0 {
                break;
            }
            self.keys = map_actions(st.actions);
            self.fast_key = st.fast != 0;
            self.speed_setting = st.speed.max(1) as f64;
            self.set_paused(st.paused != 0);
            self.quality = (st.resolution.clamp(1, 4) as usize, st.wide != 0);
            self.snes.set_quality(self.quality.0, self.quality.1);
            if st.audio_generation != audio_generation && !self.opts.no_audio {
                audio_generation = st.audio_generation;
                self.audio = player.open_audio();
            }
            if let Some(a) = &self.audio {
                a.set_volume(st.volume);
            }
            if st.state_op != 0 {
                self.state_action(&mut player, &st);
            }
            let now = Instant::now();
            let due = match self.tick(now) {
                Tick::Exit => break,
                Tick::Ran => true,
                Tick::Idle => false,
            };
            // A paused game is still shown (the overlay moves); a fast one is shown at most 120 times a second.
            let every = if self.cur_speed > 1.0 {
                Duration::from_millis(8)
            } else {
                Duration::ZERO
            };
            if (due && now - last_present >= every)
                || (self.paused && now - last_present >= Duration::from_millis(15))
            {
                last_present = now;
                self.show(&mut player);
            } else if !due {
                let wait = if self.paused {
                    Duration::from_millis(2)
                } else {
                    self.next_frame.saturating_duration_since(now)
                };
                std::thread::sleep(wait.min(Duration::from_millis(2)));
            }
        }
    }

    /// The overlay holds the game still: no frame, and the sound queue is dropped so that nothing piles up or loops.
    fn set_paused(&mut self, paused: bool) {
        if paused && !self.paused {
            if let Some(a) = &self.audio {
                a.clear();
            }
        }
        if !paused && self.paused {
            self.next_frame = Instant::now();
        }
        self.paused = paused;
    }

    fn show(&mut self, player: &mut Player) {
        let rows = self.snes.visible_lines();
        let wide = if self.quality.1 {
            FB_W + 2 * snes::WIDE_EXTRA
        } else {
            FB_W
        };
        match self.snes.hq_fb() {
            Some((px, w, h)) => player.present(px, w, h, (wide, rows)),
            None => player.present(&self.snes.fb()[..FB_W * rows], FB_W, rows, (FB_W, rows)),
        }
    }

    /// Save or load a state slot (the overlay's rows, or the state controls) and tell the player how it went.
    fn state_action(&mut self, player: &mut Player, st: &Poll) {
        let (save, slot) = (st.state_op == STATE_SAVE, st.state_slot.clamp(1, 4));
        debug_assert!(save || st.state_op == STATE_LOAD);
        let outcome = if save {
            states::write(slot, &self.snes.save_state())
        } else {
            states::read(slot).and_then(|bytes| {
                self.snes
                    .load_state(&bytes)
                    .map_err(|e| states::classify(&e))
            })
        };
        if outcome.is_ok() && !save {
            // The machine jumped: the battery RAM it holds reaches the save file when the game next saves, not now, and what the
            // sound queue holds belongs to the old timeline.
            self.snes.clear_sram_dirty();
            if let Some(a) = &self.audio {
                a.clear();
            }
            self.next_frame = Instant::now();
        }
        let msg = states::message(save, slot, &outcome, st.ui_french != 0);
        player.notify(&msg, outcome.is_err());
    }
}

#[cfg(feature = "plain-window")]
fn plain_audio() -> Option<AudioOut> {
    AudioOut::new()
}

#[cfg(not(feature = "plain-window"))]
fn plain_audio() -> Option<AudioOut> {
    None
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
    .fold(
        0,
        |k, &(bit, snes_key)| if a & bit != 0 { k | snes_key } else { k },
    )
}

pub fn run_windowed(snes: snes::Snes, opts: WindowOpts) -> Result<(), String> {
    let frame_dur = Duration::from_secs_f64(1.0 / snes.fps());
    let player = match Player::open(&Window {
        title: &opts.title,
        width: FB_W,
        height: snes.visible_lines(),
        scale: opts.scale.unwrap_or(0),
        fullscreen: opts.fullscreen.then_some(true),
        caps: cap::SPEED
            | cap::PAUSE
            | cap::RESOLUTION
            | cap::WIDESCREEN
            | if states::dir().is_some() {
                cap::STATES
            } else {
                0
            },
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
        match player.as_mut() {
            Some(p) => p.open_audio(),
            None => plain_audio(),
        }
    };
    let mut app = App {
        snes,
        speed_setting: 1.0,
        paused: false,
        quality: (1, false),
        opts,
        audio,
        plain: plain::Plain::new(player.is_none()),
        keys: 0,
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
        None => plain::run(&mut app)?,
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
        assert_eq!(
            map_actions(UP | RIGHT | START | SELECT),
            key::UP | key::RIGHT | key::START | key::SELECT
        );
        assert_eq!(map_actions(1 << 10 | 1 << 11), 0, "L2 and R2 do nothing");
    }
}
