//! Save-state slots of the players: `<data>/states/slot<N>.state`, N = 1..=4, where `<data>` is `$RECOMPLAUNCHER_DATA`. They are
//! scratch files of the machine, never the game's own save file (`.srm` / `.sav`), which saving or loading a state does not touch.
use std::path::PathBuf;

/// Why a state action did not happen.
#[derive(Debug, PartialEq, Eq)]
pub enum Refused {
    /// Loading from a slot nobody saved into.
    Empty,
    /// The state belongs to another game or build of the player.
    OtherGame,
    /// Truncated, edited or from an incompatible version.
    Damaged,
    /// The file system said no.
    Io(String),
}

pub fn dir() -> Option<PathBuf> {
    let data = std::env::var_os("RECOMPLAUNCHER_DATA")?;
    (!data.is_empty()).then(|| PathBuf::from(data).join("states"))
}

pub fn slot_path(slot: i32) -> Option<PathBuf> {
    Some(dir()?.join(format!("slot{}.state", slot.clamp(1, 4))))
}

/// Writes a state (temp file and rename, so that a crash never leaves half a state behind).
pub fn write(slot: i32, bytes: &[u8]) -> Result<(), Refused> {
    let path = slot_path(slot).ok_or_else(|| Refused::Io("no data folder".into()))?;
    let io = |e: std::io::Error| Refused::Io(e.to_string());
    std::fs::create_dir_all(path.parent().unwrap()).map_err(io)?;
    let mut tmp = path.clone().into_os_string();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    std::fs::write(&tmp, bytes)
        .and_then(|_| std::fs::rename(&tmp, &path))
        .map_err(io)
}

pub fn read(slot: i32) -> Result<Vec<u8>, Refused> {
    let path = slot_path(slot).ok_or_else(|| Refused::Io("no data folder".into()))?;
    match std::fs::read(&path) {
        Ok(b) => Ok(b),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(Refused::Empty),
        Err(e) => Err(Refused::Io(e.to_string())),
    }
}

/// What the machine's `load_state` said, as a reason.
pub fn classify(error: &str) -> Refused {
    if error.contains("another") {
        Refused::OtherGame
    } else {
        Refused::Damaged
    }
}

/// The line the overlay shows after a state action, in its language.
pub fn message(save: bool, slot: i32, outcome: &Result<(), Refused>, french: bool) -> String {
    match (outcome, french) {
        (Ok(()), false) if save => format!("State saved to slot {slot}"),
        (Ok(()), false) => format!("State loaded from slot {slot}"),
        (Ok(()), true) if save => format!("État enregistré dans l'emplacement {slot}"),
        (Ok(()), true) => format!("État chargé depuis l'emplacement {slot}"),
        (Err(Refused::Empty), false) => format!("Slot {slot} is empty"),
        (Err(Refused::Empty), true) => format!("L'emplacement {slot} est vide"),
        (Err(Refused::OtherGame), false) => {
            "This state is from another game or another build".into()
        }
        (Err(Refused::OtherGame), true) => {
            "Cet état vient d'un autre jeu ou d'une autre version".into()
        }
        (Err(Refused::Damaged), false) => {
            "This state is damaged or from another version of the player".into()
        }
        (Err(Refused::Damaged), true) => {
            "Cet état est endommagé ou vient d'une autre version du lecteur".into()
        }
        (Err(Refused::Io(e)), false) => format!(
            "The state file could not be {}: {e}",
            if save { "written" } else { "read" }
        ),
        (Err(Refused::Io(e)), true) => format!(
            "Le fichier d'état n'a pas pu être {} : {e}",
            if save { "écrit" } else { "lu" }
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refusals_are_told_in_both_languages_and_other_games_are_told_apart() {
        assert_eq!(
            classify("save state is from another ROM"),
            Refused::OtherGame
        );
        assert_eq!(
            classify("save state is from another game"),
            Refused::OtherGame
        );
        assert_eq!(classify("state is truncated or corrupt"), Refused::Damaged);
        assert!(message(false, 2, &Err(Refused::Empty), true).contains("vide"));
        assert!(message(false, 2, &Err(Refused::OtherGame), false).contains("another game"));
        assert!(message(true, 3, &Ok(()), true).contains('3'));
    }
}
