//! The window with the settings overlay: the SDL3 `torec_player` library of the release archive (top-recomp/overlay-player),
//! loaded at run time. A machine without it (a development tree) plays in the winit window, without the overlay; a Rust
//! build therefore needs no C++ toolchain and no SDL3.
use crate::audio::{AudioOut, AudioShared};
use libloading::Library;
use std::ffi::{c_char, c_void, CStr, CString};
use std::path::PathBuf;
use std::sync::Arc;

/// Version of the library's C interface (`TOREC_PLAYER_ABI` in torec_player.h).
const ABI: u32 = 3;

/// Buttons by position, the bits of [`Poll::actions`] (torec_player.h).
pub mod action {
    pub const UP: u32 = 1 << 0;
    pub const DOWN: u32 = 1 << 1;
    pub const LEFT: u32 = 1 << 2;
    pub const RIGHT: u32 = 1 << 3;
    pub const SOUTH: u32 = 1 << 4;
    pub const EAST: u32 = 1 << 5;
    pub const WEST: u32 = 1 << 6;
    pub const NORTH: u32 = 1 << 7;
    pub const L1: u32 = 1 << 8;
    pub const R1: u32 = 1 << 9;
    pub const START: u32 = 1 << 12;
    pub const SELECT: u32 = 1 << 13;
}

/// What the player can honour (`TOREC_CAP_*`): the overlay hides the rows of the others.
pub mod cap {
    pub const SPEED: u32 = 1 << 0;
    pub const PAUSE: u32 = 1 << 1;
    pub const STATES: u32 = 1 << 2;
    pub const RESOLUTION: u32 = 1 << 3;
    pub const WIDESCREEN: u32 = 1 << 4;
    pub const LANGUAGE: u32 = 1 << 5;
}

/// `TorecPoll::state_op`.
pub const STATE_SAVE: i32 = 1;
pub const STATE_LOAD: i32 = 2;

#[repr(C)]
struct Config {
    abi: u32,
    title: *const c_char,
    width: i32,
    height: i32,
    manifest: *const c_char,
    data_dir: *const c_char,
    scale: i32,
    fullscreen: i32,
    caps: u32,
}

/// What the window and the devices say right now.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Poll {
    /// [`action`] bits held; 0 while the overlay is open.
    pub actions: u32,
    pub quit: i32,
    /// The fast-forward key is held.
    pub fast: i32,
    pub overlay: i32,
    /// `audio/volume`, 0..1.
    pub volume: f32,
    /// Changes when the player picked another sound output (`audio/device`): [`Player::open_audio`] again.
    pub audio_generation: u32,
    /// The overlay is open with `emulation/pause_in_menu` on: no frame, no sound.
    pub paused: i32,
    /// `emulation/speed`: 1, 2 or 4.
    pub speed: i32,
    /// `video/resolution`, 1..=4.
    pub resolution: i32,
    /// `video/aspect` is `wide`.
    pub wide: i32,
    /// [`STATE_SAVE`] / [`STATE_LOAD`] once, from the overlay or the state controls.
    pub state_op: i32,
    /// The slot (1..=4) `state_op` acts on.
    pub state_slot: i32,
    /// The overlay's language is French.
    pub ui_french: i32,
    language: [c_char; 8],
}

impl Poll {
    /// `game/language`: "" (the game decides) or a two-letter code.
    pub fn language(&self) -> String {
        let bytes: Vec<u8> = self
            .language
            .iter()
            .take_while(|&&c| c != 0)
            .map(|&c| c as u8)
            .collect();
        String::from_utf8_lossy(&bytes).into_owned()
    }
}

type OpenFn = unsafe extern "C" fn(*const Config, *mut c_char, usize) -> *mut c_void;
type CloseFn = unsafe extern "C" fn(*mut c_void);
type PollFn = unsafe extern "C" fn(*mut c_void, *mut Poll);
type AudioOpenFn = unsafe extern "C" fn(*mut c_void) -> i32;
type AudioStartFn = unsafe extern "C" fn(*mut c_void, AudioCallback, *mut c_void);
type AudioCallback = unsafe extern "C" fn(*mut c_void, *mut f32, i32);
type PresentFn = unsafe extern "C" fn(*mut c_void, *const u32, i32, i32, i32, i32);
type NotifyFn = unsafe extern "C" fn(*mut c_void, *const c_char, i32);

pub struct Player {
    raw: *mut c_void,
    close: CloseFn,
    poll: PollFn,
    present: PresentFn,
    notify: NotifyFn,
    audio_open: AudioOpenFn,
    audio_start: AudioStartFn,
    /// What the sound callback reads; the library stops calling it before it is let go.
    audio_keep: Option<Arc<AudioShared>>,
    _lib: Library,
}

/// What the player is told about its window.
pub struct Window<'a> {
    pub title: &'a str,
    /// The picture's size in pixels; the window is that times the scale.
    pub width: usize,
    pub height: usize,
    /// Command-line override of `video/scale` (0 = the setting).
    pub scale: u32,
    /// Command-line override of `video/fullscreen` (None = the setting).
    pub fullscreen: Option<bool>,
    /// What this player honours ([`cap`]).
    pub caps: u32,
}

fn library_name() -> &'static str {
    if cfg!(windows) {
        "torec_player.dll"
    } else {
        "libtorec_player.so"
    }
}

/// `$TOREC_PLAYER_LIB`, else `playerlib/` next to the game's manifest (`$TOREC_MANIFEST`: the archive root), if the file exists.
pub fn library_path() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("TOREC_PLAYER_LIB") {
        return Some(p.into());
    }
    let manifest = PathBuf::from(std::env::var_os("TOREC_MANIFEST")?);
    let lib = manifest.parent()?.join("playerlib").join(library_name());
    lib.is_file().then_some(lib)
}

impl Player {
    /// Opens the window; Ok(None) when this machine has no player library, Err with the reason when it has one that cannot open a window.
    pub fn open(w: &Window) -> Result<Option<Player>, String> {
        let Some(path) = library_path() else {
            return Ok(None);
        };
        // SAFETY: the library is the one our own release ships; its entry points are declared in torec_player.h.
        unsafe {
            let lib = Library::new(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            let abi: libloading::Symbol<unsafe extern "C" fn() -> u32> = lib
                .get(b"torec_player_abi")
                .map_err(|e| format!("{}: {e}", path.display()))?;
            if abi() != ABI {
                return Err(format!(
                    "{} has interface version {}, this player wants {ABI}",
                    path.display(),
                    abi()
                ));
            }
            let open: libloading::Symbol<OpenFn> =
                lib.get(b"torec_player_open").map_err(|e| e.to_string())?;
            let close = *lib
                .get::<CloseFn>(b"torec_player_close")
                .map_err(|e| e.to_string())?;
            let poll = *lib
                .get::<PollFn>(b"torec_player_poll")
                .map_err(|e| e.to_string())?;
            let present = *lib
                .get::<PresentFn>(b"torec_player_present")
                .map_err(|e| e.to_string())?;
            let notify = *lib
                .get::<NotifyFn>(b"torec_player_notify")
                .map_err(|e| e.to_string())?;
            let audio_open = *lib
                .get::<AudioOpenFn>(b"torec_player_audio_open")
                .map_err(|e| e.to_string())?;
            let audio_start = *lib
                .get::<AudioStartFn>(b"torec_player_audio_start")
                .map_err(|e| e.to_string())?;
            let title = CString::new(w.title.replace('\0', "")).unwrap();
            let env = |k: &str| {
                std::env::var_os(k)
                    .and_then(|v| CString::new(v.to_string_lossy().into_owned()).ok())
            };
            let (manifest, data) = (env("TOREC_MANIFEST"), env("RECOMPLAUNCHER_DATA"));
            let cfg = Config {
                abi: ABI,
                title: title.as_ptr(),
                width: w.width as i32,
                height: w.height as i32,
                manifest: manifest.as_ref().map_or(std::ptr::null(), |m| m.as_ptr()),
                data_dir: data.as_ref().map_or(std::ptr::null(), |m| m.as_ptr()),
                scale: w.scale as i32,
                fullscreen: w.fullscreen.map_or(-1, |f| f as i32),
                caps: w.caps,
            };
            let mut err = [0 as c_char; 512];
            let raw = open(&cfg, err.as_mut_ptr(), err.len());
            if raw.is_null() {
                return Err(CStr::from_ptr(err.as_ptr()).to_string_lossy().into_owned());
            }
            Ok(Some(Player {
                raw,
                close,
                poll,
                present,
                notify,
                audio_open,
                audio_start,
                audio_keep: None,
                _lib: lib,
            }))
        }
    }

    /// Serves the window's events and reads the keyboard and the pads.
    pub fn poll(&mut self) -> Poll {
        let mut p = Poll::default();
        // SAFETY: `raw` is the open player, used from this thread only.
        unsafe { (self.poll)(self.raw, &mut p) };
        p
    }

    /// Opens the sound output the setting `audio/device` names (the system's default when it is empty or gone) and plays the emulator's
    /// samples through it; the one opened before is closed first. None when there is no sound output.
    pub fn open_audio(&mut self) -> Option<AudioOut> {
        // SAFETY: `raw` is the open player; the library stops the old stream before `audio_open` returns.
        let rate = unsafe { (self.audio_open)(self.raw) };
        self.audio_keep = None;
        if rate <= 0 {
            return None;
        }
        let out = AudioOut::with_rate(rate as u32);
        let shared = Arc::new(out.shared());
        // SAFETY: the callback reads `shared`, which `audio_keep` keeps until the stream is closed (next open, or drop).
        unsafe { (self.audio_start)(self.raw, render, Arc::as_ptr(&shared) as *mut c_void) };
        self.audio_keep = Some(shared);
        Some(out)
    }

    /// Shows a picture (0x00RRGGBB, `width` x `height`, top row first) with the overlay over it. `logical` is the picture's
    /// size at one pixel per console pixel (`width` x `height` unless the picture is an internal resolution above 1).
    pub fn present(
        &mut self,
        pixels: &[u32],
        width: usize,
        height: usize,
        logical: (usize, usize),
    ) {
        assert!(pixels.len() >= width * height);
        // SAFETY: the picture holds at least width x height pixels, checked above.
        unsafe {
            (self.present)(
                self.raw,
                pixels.as_ptr(),
                width as i32,
                height as i32,
                logical.0 as i32,
                logical.1 as i32,
            )
        };
    }

    /// Tells the player (in the overlay's language): shown in the overlay's notice line, or as a toast over the picture.
    pub fn notify(&mut self, message: &str, error: bool) {
        let m = CString::new(message.replace('\0', "")).unwrap();
        // SAFETY: `raw` is the open player, used from this thread only; the text is copied by the call.
        unsafe { (self.notify)(self.raw, m.as_ptr(), error as i32) };
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        // SAFETY: `raw` is closed once, which stops the sound callback, before its data (`audio_keep`) and the library (`_lib`) go.
        unsafe { (self.close)(self.raw) };
        self.audio_keep = None;
    }
}

/// The sound callback of the library: the emulator's queue, resampled to the device and scaled by the volume.
unsafe extern "C" fn render(user: *mut c_void, out: *mut f32, frames: i32) {
    // SAFETY: `user` is the `AudioShared` kept alive by the player while the stream runs; `out` holds `frames` stereo frames.
    let (shared, out) = unsafe {
        (
            &*(user as *const AudioShared),
            std::slice::from_raw_parts_mut(out, frames as usize * 2),
        )
    };
    shared.render(out);
}
