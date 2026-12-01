//! Game control lists for the Key map window: what each button does in a game,
//! and optionally a suggested keyboard and mouse layout. Built-in lists are in
//! packaging/controls; your own go in ~/.config/lookinglass/controls/*.txt and
//! replace a built-in list with the same file name.
//!
//!   title = Zelda: Breath of the Wild
//!   match = breath of the wild, botw      game-profile names it fits
//!   X = Jump                              action = what it does in this game
//!   aim = ZR                              button held to aim (optional)
//!   mouse = stick                         stick, gyro or hybrid (optional)
//!   keys = default                        start from the default keys (optional)
//!   key Space = X                         suggested key (optional)

use crate::keymap;
use std::collections::BTreeMap;

pub type Names = BTreeMap<&'static str, String>;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct List {
    pub id: String,
    pub title: String,
    pub matches: Vec<String>,
    pub names: Names,
    pub keys: keymap::Map,
    pub aim: Option<String>,
    pub mouse: Option<String>,
}

fn built_in() -> [(&'static str, &'static str); 14] {
    [
        ("acnh", include_str!("../packaging/controls/acnh.txt")),
        ("botw", include_str!("../packaging/controls/botw.txt")),
        ("dk-bananza", include_str!("../packaging/controls/dk-bananza.txt")),
        ("echoes-of-wisdom", include_str!("../packaging/controls/echoes-of-wisdom.txt")),
        ("mario-kart-world", include_str!("../packaging/controls/mario-kart-world.txt")),
        ("mario-odyssey", include_str!("../packaging/controls/mario-odyssey.txt")),
        ("metroid-prime-4", include_str!("../packaging/controls/metroid-prime-4.txt")),
        ("pikmin-4", include_str!("../packaging/controls/pikmin-4.txt")),
        ("pokemon-legends-za", include_str!("../packaging/controls/pokemon-legends-za.txt")),
        ("silksong", include_str!("../packaging/controls/silksong.txt")),
        ("smash-ultimate", include_str!("../packaging/controls/smash-ultimate.txt")),
        ("splatoon-3", include_str!("../packaging/controls/splatoon-3.txt")),
        ("totk", include_str!("../packaging/controls/totk.txt")),
        ("xenoblade-3", include_str!("../packaging/controls/xenoblade-3.txt")),
    ]
}

/// A list, and the lines that made no sense.
pub fn parse(id: &str, text: &str) -> (List, Vec<String>) {
    let mut l = List { id: id.into(), title: id.into(), ..Default::default() };
    let mut bad = Vec::new();
    for line in text.lines().map(str::trim).filter(|s| !s.is_empty() && !s.starts_with('#')) {
        // "key = = X" binds the = key: split at the last " = " then.
        let split = if line.starts_with("key ") { line.rsplit_once('=') } else { line.split_once('=') };
        let Some((k, v)) = split.map(|(k, v)| (k.trim(), v.trim())) else {
            bad.push(line.to_string());
            continue;
        };
        if let Some(key) = k.strip_prefix("key ") {
            match (keymap::key_code(key.trim()), keymap::action_id(v)) {
                (Some(c), Some(a)) if !keymap::reserved(c) => {
                    l.keys.insert(c, a);
                }
                _ => bad.push(line.to_string()),
            }
        } else if k == "title" {
            l.title = v.into();
        } else if k == "match" {
            l.matches = v.split(',').map(|m| m.trim().to_lowercase()).filter(|m| !m.is_empty()).collect();
        } else if k == "aim" && ["ZL", "ZR", "L", "R"].contains(&v) {
            l.aim = Some(v.into());
        } else if k == "mouse" && ["stick", "gyro", "hybrid"].contains(&v) {
            l.mouse = Some(v.into());
        } else if k == "keys" && v == "default" {
            l.keys = keymap::defaults();
        } else if let Some(a) = keymap::action_id(k) {
            l.names.insert(a, v.into());
        } else {
            bad.push(line.to_string());
        }
    }
    (l, bad)
}

/// Built-in lists plus the user's, by title.
pub fn load(dir: Option<&std::path::Path>) -> Vec<List> {
    let mut all: BTreeMap<String, List> = built_in().into_iter().map(|(id, t)| (id.into(), parse(id, t).0)).collect();
    let files = dir.and_then(|d| std::fs::read_dir(d).ok()).into_iter().flatten().flatten();
    for p in files.map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "txt")) {
        let (Some(id), Ok(text)) = (p.file_stem().map(|s| s.to_string_lossy().into_owned()), std::fs::read_to_string(&p)) else {
            continue;
        };
        let (l, bad) = parse(&id, &text);
        for b in bad {
            log::warn!("{}: can't use \"{b}\"", p.display());
        }
        all.insert(id, l);
    }
    let mut v: Vec<List> = all.into_values().collect();
    v.sort_by(|a, b| a.title.cmp(&b.title));
    v
}

impl List {
    /// For the "Add a game" box: part of the title or of a match name.
    pub fn found_by(&self, text: &str) -> bool {
        let plain = |s: &str| s.to_lowercase().replace('é', "e");
        let t = plain(text.trim());
        plain(&self.title).contains(&t) || self.matches.iter().any(|m| plain(m).contains(&t))
    }
}

/// The list that fits a game-profile name.
pub fn for_game<'a>(lists: &'a [List], game: &str) -> Option<&'a List> {
    let g = game.to_lowercase();
    lists.iter().find(|l| l.matches.iter().any(|m| g.contains(m.as_str())))
}

/// Names typed in the Key map window, as stored per game ("X=Jump|Y=Attack").
pub fn encode_names(n: &Names) -> String {
    n.iter()
        .map(|(a, t)| (a, t.replace(['|', '\n', '\r'], " ")))
        .filter(|(_, t)| !t.trim().is_empty())
        .map(|(a, t)| format!("{a}={t}"))
        .collect::<Vec<_>>()
        .join("|")
}

pub fn decode_names(s: &str) -> Names {
    s.split('|').filter_map(|e| e.split_once('=')).filter_map(|(a, t)| Some((keymap::action_id(a)?, t.to_string()))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn built_in_lists_are_complete() {
        for (id, text) in built_in() {
            let (l, bad) = parse(id, text);
            assert!(bad.is_empty(), "{id}: {bad:?}");
            assert!((l.aim.is_some() || l.mouse.is_some()) && !l.matches.is_empty(), "{id}");
            // Every button has a key (C, GL and GR aren't used).
            for (a, _) in keymap::ACTIONS.iter().filter(|a| !["C", "GL", "GR"].contains(&a.0)) {
                assert!(l.keys.values().any(|x| x == a), "{id}: no key for {a}");
            }
        }
    }

    #[test]
    fn matches_game_names() {
        let l = load(None);
        assert_eq!(for_game(&l, "Zelda BotW").map(|l| l.id.as_str()), Some("botw"));
        assert_eq!(for_game(&l, "Tears of the Kingdom").map(|l| l.id.as_str()), Some("totk"));
        assert_eq!(for_game(&l, "Pokemon Legends Z-A").map(|l| l.id.as_str()), Some("pokemon-legends-za"));
        assert!(l.iter().find(|l| l.id == "pokemon-legends-za").unwrap().found_by("pokemon"));
        assert!(for_game(&l, "Default").is_none() && for_game(&l, "Zelda").is_none());
    }

    #[test]
    fn bad_lines_are_reported_not_used() {
        let (l, bad) = parse("x", "X = Jump\nnonsense\nkey Right Ctrl = A\nkey Nope = A\nQ = ?\nkey = = B\n# note");
        assert_eq!(l.names, Names::from([("X", "Jump".into())]));
        assert_eq!(l.keys, keymap::Map::from([(13, "B")]));
        assert_eq!(bad.len(), 4);
    }

    #[test]
    fn names_roundtrip() {
        let n = Names::from([("X", "Jump | dash".to_string()), ("Y", "a=b".into()), ("A", " ".into())]);
        assert_eq!(decode_names(&encode_names(&n)), Names::from([("X", "Jump   dash".into()), ("Y", "a=b".into())]));
    }
}
