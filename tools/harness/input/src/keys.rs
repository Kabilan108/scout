//! What to press, from the arguments `wtype` takes.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Press(u32),
    Release(u32),
    /// Bits of the modifiers now held.
    Modifiers(u32),
    Sleep(u64),
    /// A key was typed, which the screen should show.
    Typed,
}

/// evdev codes; the keymap is a plain US one.
const SHIFT: u32 = 42;
const SHIFT_BIT: u32 = 1;

const NAMED: [(&str, u32); 38] = [
    ("Escape", 1),
    ("BackSpace", 14),
    ("Tab", 15),
    ("Return", 28),
    ("space", 57),
    ("F1", 59),
    ("F2", 60),
    ("F3", 61),
    ("F4", 62),
    ("F5", 63),
    ("F6", 64),
    ("F7", 65),
    ("F8", 66),
    ("F9", 67),
    ("F10", 68),
    ("F11", 87),
    ("F12", 88),
    ("Home", 102),
    ("Up", 103),
    ("Page_Up", 104),
    ("Prior", 104),
    ("Left", 105),
    ("Right", 106),
    ("End", 107),
    ("Down", 108),
    ("Page_Down", 109),
    ("Next", 109),
    ("Insert", 110),
    ("Delete", 111),
    ("Menu", 127),
    ("minus", 12),
    ("equal", 13),
    ("comma", 51),
    ("period", 52),
    ("slash", 53),
    ("backslash", 43),
    ("semicolon", 39),
    ("apostrophe", 40),
];

/// Runs of neighbouring keys: the code of the first, then the plain and the shifted characters.
const ROWS: [(u32, &str, &str); 6] = [
    (2, "1234567890-=", "!@#$%^&*()_+"),
    (16, "qwertyuiop[]", "QWERTYUIOP{}"),
    (30, "asdfghjkl;'`", "ASDFGHJKL:\"~"),
    (43, "\\zxcvbnm,./", "|ZXCVBNM<>?"),
    (57, " ", ""),
    (15, "\t", ""),
];

/// The key for a character and whether it needs Shift.
fn character(c: char) -> Result<(u32, bool), String> {
    let at = |row: &str| row.chars().position(|r| r == c).and_then(|i| u32::try_from(i).ok());
    ROWS.iter()
        .find_map(|(first, plain, shifted)| {
            at(plain).map(|i| (first + i, false)).or_else(|| at(shifted).map(|i| (first + i, true)))
        })
        .ok_or_else(|| format!("no key types {c:?} on a US keyboard"))
}

fn key(name: &str) -> Result<(u32, bool), String> {
    let named = NAMED.iter().find(|(n, _)| *n == name).map(|&(_, code)| (code, false));
    let mut chars = name.chars();
    match (named, chars.next(), chars.next()) {
        (Some(found), ..) => Ok(found),
        (None, Some(only), None) => character(only),
        _ => Err(format!("unknown key {name}")),
    }
}

fn modifier(name: &str) -> Result<(u32, u32), String> {
    match name {
        "shift" => Ok((SHIFT, SHIFT_BIT)),
        "ctrl" => Ok((29, 4)),
        "alt" => Ok((56, 8)),
        "logo" | "win" => Ok((125, 64)),
        _ => Err(format!("unknown modifier {name}")),
    }
}

/// `-k KEY`, `-M MODIFIER` (hold), `-m MODIFIER` (let go), `-s MS`, or text to type. As in wtype, a
/// space is typed between two texts that follow each other.
pub fn parse(arguments: &[&str]) -> Result<Vec<Action>, String> {
    let mut actions = Vec::new();
    let mut held = 0;
    let mut after_text = false;
    let mut rest = arguments.iter();
    while let Some(&argument) = rest.next() {
        let mut value = || rest.next().copied().ok_or_else(|| format!("{argument} needs a value"));
        let text = match argument {
            "-k" => {
                tap(&mut actions, key(value()?)?, held);
                false
            }
            "-M" => {
                let (code, bit) = modifier(value()?)?;
                held |= bit;
                actions.extend([Action::Press(code), Action::Modifiers(held)]);
                false
            }
            "-m" => {
                let (code, bit) = modifier(value()?)?;
                held &= !bit;
                actions.extend([Action::Release(code), Action::Modifiers(held)]);
                false
            }
            "-s" => {
                let ms = value()?;
                actions.push(Action::Sleep(ms.parse().map_err(|_| format!("-s {ms}: not a number"))?));
                false
            }
            option if option.len() > 1 && option.starts_with('-') => return Err(format!("unknown option {option}")),
            text => {
                for c in after_text.then_some(' ').into_iter().chain(text.chars()) {
                    tap(&mut actions, character(c)?, held);
                }
                true
            }
        };
        after_text = text;
    }
    if held != 0 {
        return Err("a modifier is still held at the end".to_owned());
    }
    Ok(actions)
}

fn tap(actions: &mut Vec<Action>, (code, shift): (u32, bool), held: u32) {
    let shift = shift && held & SHIFT_BIT == 0;
    if shift {
        actions.extend([Action::Press(SHIFT), Action::Modifiers(held | SHIFT_BIT)]);
    }
    actions.extend([Action::Press(code), Action::Release(code)]);
    if shift {
        actions.extend([Action::Release(SHIFT), Action::Modifiers(held)]);
    }
    actions.push(Action::Typed);
}

#[cfg(test)]
mod tests {
    use super::*;
    use Action::{Modifiers, Press, Release, Sleep, Typed};

    #[test]
    fn text_keys_and_modifiers() {
        assert_eq!(parse(&["a"]).unwrap(), [Press(30), Release(30), Typed]);
        assert_eq!(parse(&["-k", "Return", "-s", "40"]).unwrap(), [Press(28), Release(28), Typed, Sleep(40)]);
        assert_eq!(
            parse(&["-M", "ctrl", "k", "-m", "ctrl"]).unwrap(),
            [Press(29), Modifiers(4), Press(37), Release(37), Typed, Release(29), Modifiers(0)]
        );
        assert_eq!(parse(&["G"]).unwrap(), [Press(42), Modifiers(1), Press(34), Release(34), Release(42), Modifiers(0), Typed]);
    }

    #[test]
    fn a_space_only_joins_neighbouring_texts() {
        let spaces = |arguments: &[&str]| parse(arguments).unwrap().iter().filter(|a| **a == Press(57)).count();
        assert_eq!(spaces(&["a", "b"]), 1);
        assert_eq!(spaces(&["show key"]), 1);
        assert_eq!(spaces(&["a", "-k", "Tab", "b"]), 0);
    }

    #[test]
    fn every_printable_ascii_character_has_a_key() {
        let mut seen = std::collections::HashSet::new();
        for c in ' '..='~' {
            assert!(seen.insert(character(c).unwrap()), "{c} shares a key");
        }
        assert_eq!((character('\\').unwrap(), character('`').unwrap()), ((43, false), (41, false)));
    }

    #[test]
    fn mistakes_are_errors() {
        for wrong in [&["-k", "Retrun"][..], &["-k"], &["é"], &["-M", "ctrl", "a"], &["-s", "x"], &["-x"]] {
            assert!(parse(wrong).is_err(), "{wrong:?}");
        }
    }
}
