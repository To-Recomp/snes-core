//! Keyboard mapping of the plain window, input scripts and memory pokes.
#[cfg(feature = "plain-window")]
use snes::key;
#[cfg(feature = "plain-window")]
use winit::keyboard::KeyCode;

#[cfg(feature = "plain-window")]
pub fn map_key(code: KeyCode) -> u16 {
    match code {
        KeyCode::ArrowUp => key::UP,
        KeyCode::ArrowDown => key::DOWN,
        KeyCode::ArrowLeft => key::LEFT,
        KeyCode::ArrowRight => key::RIGHT,
        KeyCode::KeyZ => key::B,
        KeyCode::KeyX => key::A,
        KeyCode::KeyA => key::Y,
        KeyCode::KeyS => key::X,
        KeyCode::KeyQ => key::L,
        KeyCode::KeyW => key::R,
        KeyCode::Enter | KeyCode::NumpadEnter => key::START,
        KeyCode::ShiftRight => key::SELECT,
        _ => 0,
    }
}

/// Input script: one `frame keys_hex` pair per line; the key mask applies from that frame on. `#` starts a comment.
pub struct Script {
    steps: Vec<(u64, u16)>,
    next: usize,
    cur: u16,
}

impl Script {
    pub fn parse(text: &str) -> Result<Script, String> {
        let mut steps = Vec::new();
        for (n, line) in text.lines().enumerate() {
            let line = line.split('#').next().unwrap().trim();
            if line.is_empty() {
                continue;
            }
            let mut it = line.split_whitespace();
            let f = it
                .next()
                .and_then(|s| s.parse::<u64>().ok())
                .ok_or(format!("script line {}: bad frame", n + 1))?;
            let k = it
                .next()
                .and_then(|s| u16::from_str_radix(s.trim_start_matches("0x"), 16).ok())
                .ok_or(format!("script line {}: bad key mask", n + 1))?;
            steps.push((f, k));
        }
        steps.sort_by_key(|s| s.0);
        Ok(Script {
            steps,
            next: 0,
            cur: 0,
        })
    }

    /// Key mask for `frame`.
    pub fn keys_at(&mut self, frame: u64) -> u16 {
        while self.next < self.steps.len() && self.steps[self.next].0 <= frame {
            self.cur = self.steps[self.next].1;
            self.next += 1;
        }
        self.cur
    }
}

/// `--poke FRAME:ADDR:VAL`: write one WRAM byte before frame `frame` runs (cheating to reach game states).
/// `ADDR` and `VAL` are hexadecimal (optional `0x`/`$` prefix); `ADDR` is a 17-bit WRAM offset or a
/// `$7E0000-$7FFFFF` bus address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Poke {
    pub frame: u64,
    pub addr: usize,
    pub val: u8,
}

impl Poke {
    pub fn parse(s: &str) -> Result<Poke, String> {
        let bad = || format!("bad --poke '{s}' (want FRAME:ADDR:VAL, ADDR/VAL in hex)");
        let hex = |t: &str| {
            u32::from_str_radix(t.trim_start_matches("0x").trim_start_matches('$'), 16)
                .map_err(|_| bad())
        };
        let mut it = s.split(':');
        let frame = it
            .next()
            .and_then(|t| t.parse::<u64>().ok())
            .ok_or_else(bad)?;
        let mut addr = hex(it.next().ok_or_else(bad)?)?;
        let val = hex(it.next().ok_or_else(bad)?)?;
        if it.next().is_some() || val > 0xFF {
            return Err(bad());
        }
        if (0x7E_0000..=0x7F_FFFF).contains(&addr) {
            addr -= 0x7E_0000;
        }
        if addr > 0x1FFFF {
            return Err(format!("--poke '{s}': address outside WRAM"));
        }
        Ok(Poke {
            frame,
            addr: addr as usize,
            val: val as u8,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(feature = "plain-window")]
    use snes::key;

    #[test]
    fn mask_holds_until_next_step() {
        let mut s = Script::parse("10 0800 # up\n20 0\n").unwrap();
        assert_eq!(s.keys_at(5), 0);
        assert_eq!(s.keys_at(10), 0x800);
        assert_eq!(s.keys_at(19), 0x800);
        assert_eq!(s.keys_at(20), 0);
        assert!(Script::parse("x 1").is_err());
    }

    #[cfg(feature = "plain-window")]
    #[test]
    fn keyboard_map_matches_design() {
        assert_eq!(map_key(KeyCode::KeyZ), key::B);
        assert_eq!(map_key(KeyCode::KeyX), key::A);
        assert_eq!(map_key(KeyCode::KeyA), key::Y);
        assert_eq!(map_key(KeyCode::KeyS), key::X);
        assert_eq!(map_key(KeyCode::KeyQ), key::L);
        assert_eq!(map_key(KeyCode::KeyW), key::R);
        assert_eq!(map_key(KeyCode::Enter), key::START);
        assert_eq!(map_key(KeyCode::ShiftRight), key::SELECT);
        assert_eq!(map_key(KeyCode::ArrowUp), key::UP);
        assert_eq!(map_key(KeyCode::KeyP), 0);
    }

    #[test]
    fn poke_parsing() {
        assert_eq!(
            Poke::parse("100:1A2B:ff").unwrap(),
            Poke {
                frame: 100,
                addr: 0x1A2B,
                val: 0xFF
            }
        );
        assert_eq!(
            Poke::parse("3:$7F0010:0x05").unwrap(),
            Poke {
                frame: 3,
                addr: 0x10010,
                val: 5
            }
        );
        assert!(Poke::parse("1:20000:1").is_err());
        assert!(Poke::parse("1:2:100").is_err());
        assert!(Poke::parse("1:2").is_err());
    }
}
