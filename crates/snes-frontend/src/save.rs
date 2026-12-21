//! Battery RAM files.
use std::path::{Path, PathBuf};

/// `.srm` next to the ROM (same stem).
pub fn save_path_for(rom: &Path) -> PathBuf {
    rom.with_extension("srm")
}

pub fn load_save(path: &Path) -> Option<Vec<u8>> {
    std::fs::read(path).ok()
}

/// Atomic-ish write (temp file + rename).
pub fn write_save(path: &Path, data: &[u8]) {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    let res = std::fs::write(&tmp, data).and_then(|_| std::fs::rename(&tmp, path));
    if let Err(e) = res {
        eprintln!("failed to write save {}: {e}", path.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_round_trip_and_path() {
        let dir = std::env::temp_dir().join(format!("snes-save-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let rom = dir.join("game.sfc");
        let p = save_path_for(&rom);
        assert_eq!(p.file_name().unwrap(), "game.srm");
        assert!(load_save(&p).is_none());
        write_save(&p, &[1, 2, 3]);
        assert_eq!(load_save(&p).unwrap(), vec![1, 2, 3]);
        write_save(&p, &[9]);
        assert_eq!(load_save(&p).unwrap(), vec![9]);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
