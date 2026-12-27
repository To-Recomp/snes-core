//! The window with the settings overlay: the SDL3 `torec_player` library of the release archive (top-recomp/overlay-player),
//! loaded at run time. A machine without it (a development tree) plays in the winit window, without the overlay; a Rust
//! build therefore needs no C++ toolchain and no SDL3.
use libloading::Library;
use std::ffi::{c_char, c_void, CStr, CString};
use std::path::PathBuf;

/// Version of the library's C interface (`TOREC_PLAYER_ABI` in torec_player.h).
const ABI: u32 = 1;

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
    audio_devices: *const c_char,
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
    /// Changes when the player picked another sound output: read it with [`Player::audio_device`].
    pub audio_generation: u32,
}

type OpenFn = unsafe extern "C" fn(*const Config, *mut c_char, usize) -> *mut c_void;
type CloseFn = unsafe extern "C" fn(*mut c_void);
type PollFn = unsafe extern "C" fn(*mut c_void, *mut Poll);
type AudioDeviceFn = unsafe extern "C" fn(*mut c_void, *mut c_char, usize);
type PresentFn = unsafe extern "C" fn(*mut c_void, *const u32, i32, i32);

pub struct Player {
    raw: *mut c_void,
    close: CloseFn,
    poll: PollFn,
    present: PresentFn,
    audio_device: AudioDeviceFn,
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
    /// The sound outputs of this machine, for the overlay's list.
    pub audio_devices: &'a [String],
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
            let abi: libloading::Symbol<unsafe extern "C" fn() -> u32> =
                lib.get(b"torec_player_abi").map_err(|e| format!("{}: {e}", path.display()))?;
            if abi() != ABI {
                return Err(format!("{} has interface version {}, this player wants {ABI}", path.display(), abi()));
            }
            let open: libloading::Symbol<OpenFn> = lib.get(b"torec_player_open").map_err(|e| e.to_string())?;
            let close = *lib.get::<CloseFn>(b"torec_player_close").map_err(|e| e.to_string())?;
            let poll = *lib.get::<PollFn>(b"torec_player_poll").map_err(|e| e.to_string())?;
            let present = *lib.get::<PresentFn>(b"torec_player_present").map_err(|e| e.to_string())?;
            let audio_device = *lib.get::<AudioDeviceFn>(b"torec_player_audio_device").map_err(|e| e.to_string())?;
            let devices = CString::new(w.audio_devices.join("\n").replace('\0', "")).unwrap();
            let title = CString::new(w.title.replace('\0', "")).unwrap();
            let env = |k: &str| std::env::var_os(k).and_then(|v| CString::new(v.to_string_lossy().into_owned()).ok());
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
                audio_devices: devices.as_ptr(),
            };
            let mut err = [0 as c_char; 512];
            let raw = open(&cfg, err.as_mut_ptr(), err.len());
            if raw.is_null() {
                return Err(CStr::from_ptr(err.as_ptr()).to_string_lossy().into_owned());
            }
            Ok(Some(Player { raw, close, poll, present, audio_device, _lib: lib }))
        }
    }

    /// Serves the window's events and reads the keyboard and the pads.
    pub fn poll(&mut self) -> Poll {
        let mut p = Poll::default();
        // SAFETY: `raw` is the open player, used from this thread only.
        unsafe { (self.poll)(self.raw, &mut p) };
        p
    }

    /// The sound output the setting `audio/device` names (None = the system's default).
    pub fn audio_device(&mut self) -> Option<String> {
        let mut buf = [0 as c_char; 256];
        // SAFETY: the library writes a NUL-terminated string of at most buf.len() bytes.
        let name = unsafe {
            (self.audio_device)(self.raw, buf.as_mut_ptr(), buf.len());
            CStr::from_ptr(buf.as_ptr()).to_string_lossy().into_owned()
        };
        (!name.is_empty()).then_some(name)
    }

    /// Shows a picture (0x00RRGGBB, `width` x `height`, top row first) with the overlay over it.
    pub fn present(&mut self, pixels: &[u32], width: usize, height: usize) {
        assert!(pixels.len() >= width * height);
        // SAFETY: the picture holds at least width x height pixels, checked above.
        unsafe { (self.present)(self.raw, pixels.as_ptr(), width as i32, height as i32) };
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        // SAFETY: `raw` is closed once, before the library is unloaded (`_lib` drops after this).
        unsafe { (self.close)(self.raw) };
    }
}
