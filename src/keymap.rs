//! Keyboard and mouse bindings, shared by LookinGlass (Key map window, game
//! profiles) and the lookinglass-pad service: the actions, the default keys,
//! key names, and the text form stored per game ("57:B 18:A").
//! Keys are Linux evdev codes; one key does one action, an action may have
//! several keys.

// Each binary uses its own part.
#![allow(dead_code)]

use std::collections::BTreeMap;

pub type Map = BTreeMap<u16, &'static str>;

/// (id, label) in Key map order.
pub const ACTIONS: &[(&str, &str)] = &[
    ("MoveUp", "Left stick up"),
    ("MoveLeft", "Left stick left"),
    ("MoveDown", "Left stick down"),
    ("MoveRight", "Left stick right"),
    ("Walk", "Walk (hold)"),
    ("A", "A"),
    ("B", "B"),
    ("X", "X"),
    ("Y", "Y"),
    ("L", "L"),
    ("R", "R"),
    ("ZL", "ZL"),
    ("ZR", "ZR"),
    ("LS", "Left stick click"),
    ("RS", "Right stick click"),
    ("Up", "D-pad up"),
    ("Right", "D-pad right"),
    ("Down", "D-pad down"),
    ("Left", "D-pad left"),
    ("Plus", "Plus"),
    ("Minus", "Minus"),
    ("Home", "Home"),
    ("Capture", "Capture"),
    ("C", "C (GameChat)"),
    ("GL", "GL"),
    ("GR", "GR"),
    ("ToggleMouse", "Swap mouse stick / gyro"),
];

pub fn action_id(id: &str) -> Option<&'static str> {
    ACTIONS.iter().map(|a| a.0).find(|a| *a == id)
}

/// PC-style default layout.
pub fn defaults() -> Map {
    BTreeMap::from([
        (17, "MoveUp"),
        (30, "MoveLeft"),
        (31, "MoveDown"),
        (32, "MoveRight"),
        (56, "Walk"),
        (18, "A"),
        (57, "B"),
        (19, "X"),
        (33, "Y"),
        (16, "L"),
        (275, "L"),
        (34, "R"),
        (276, "R"),
        (273, "ZL"),
        (272, "ZR"),
        (42, "LS"),
        (46, "RS"),
        (274, "RS"),
        (2, "Up"),
        (103, "Up"),
        (3, "Right"),
        (106, "Right"),
        (4, "Down"),
        (108, "Down"),
        (5, "Left"),
        (105, "Left"),
        (1, "Plus"),
        (15, "Minus"),
        (35, "Home"),
        (88, "Capture"),
        (58, "ToggleMouse"),
    ])
}

/// Keys that can't be bound: they release the keyboard and mouse.
pub fn reserved(code: u16) -> bool {
    matches!(code, 97 | 125 | 126) // Right Ctrl, left/right Super
}

pub fn encode(m: &Map) -> String {
    m.iter().map(|(k, a)| format!("{k}:{a}")).collect::<Vec<_>>().join(" ")
}

/// Unknown actions and reserved keys are dropped.
pub fn decode(s: &str) -> Map {
    s.split_whitespace()
        .filter_map(|e| {
            let (k, a) = e.split_once(':')?;
            Some((k.parse().ok().filter(|k| !reserved(*k))?, action_id(a)?))
        })
        .collect()
}

/// The code for a name from `key_name` (any case).
pub fn key_code(name: &str) -> Option<u16> {
    (1..=276u16).find(|c| key_name(*c).eq_ignore_ascii_case(name))
}

pub fn key_name(code: u16) -> String {
    let n = match code {
        1 => "Esc",
        12 => "-",
        13 => "=",
        14 => "Backspace",
        15 => "Tab",
        26 => "[",
        27 => "]",
        28 => "Enter",
        29 => "Left Ctrl",
        39 => ";",
        40 => "'",
        41 => "`",
        42 => "Left Shift",
        43 => "\\",
        51 => ",",
        52 => ".",
        53 => "/",
        54 => "Right Shift",
        55 => "Num *",
        56 => "Left Alt",
        57 => "Space",
        58 => "Caps Lock",
        69 => "Num Lock",
        70 => "Scroll Lock",
        71..=73 => return format!("Num {}", code - 64),
        74 => "Num -",
        75..=77 => return format!("Num {}", code - 71),
        78 => "Num +",
        79..=81 => return format!("Num {}", code - 78),
        82 => "Num 0",
        83 => "Num .",
        86 => "<",
        87 => "F11",
        88 => "F12",
        96 => "Num Enter",
        97 => "Right Ctrl",
        98 => "Num /",
        99 => "Print Screen",
        100 => "Right Alt",
        102 => "Home",
        103 => "Up",
        104 => "Page Up",
        105 => "Left",
        106 => "Right",
        107 => "End",
        108 => "Down",
        109 => "Page Down",
        110 => "Insert",
        111 => "Delete",
        119 => "Pause",
        125 | 126 => "Super",
        127 => "Menu",
        272 => "Left click",
        273 => "Right click",
        274 => "Middle click",
        275 => "Mouse back",
        276 => "Mouse forward",
        11 => "0",
        2..=10 => return (code - 1).to_string(),
        59..=68 => return format!("F{}", code - 58),
        16..=25 => return "QWERTYUIOP"[(code - 16) as usize..=(code - 16) as usize].into(),
        30..=38 => return "ASDFGHJKL"[(code - 30) as usize..=(code - 30) as usize].into(),
        44..=50 => return "ZXCVBNM"[(code - 44) as usize..=(code - 44) as usize].into(),
        _ => return format!("Key {code}"),
    };
    n.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_roundtrip_and_are_valid() {
        let d = defaults();
        assert_eq!(decode(&encode(&d)), d);
        assert!(d.iter().all(|(k, a)| !reserved(*k) && action_id(a).is_some() && !key_name(*k).starts_with("Key ")));
        assert!(decode("").is_empty());
    }

    #[test]
    fn bad_entries_are_dropped() {
        assert_eq!(decode("57:B 97:A 18:Nope x:A 19 30:Walk"), BTreeMap::from([(57, "B"), (30, "Walk")]));
    }

    #[test]
    fn names() {
        for (c, n) in [(16, "Q"), (25, "P"), (38, "L"), (50, "M"), (2, "1"), (11, "0"), (59, "F1"), (68, "F10"), (71, "Num 7"), (75, "Num 4"), (79, "Num 1"), (276, "Mouse forward")] {
            assert_eq!(key_name(c), n);
        }
    }
}
