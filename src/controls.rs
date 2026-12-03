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

macro_rules! built_in {
    ($($id:literal)*) => {
        const BUILT_IN: &[(&str, &str)] = &[$(($id, include_str!(concat!("../packaging/controls/", $id, ".txt")))),*];
    };
}

built_in! {
    "acnh"
    "age-of-calamity"
    "age-of-imprisonment"
    "arms"
    "astral-chain"
    "bayonetta-2"
    "bayonetta-3"
    "botw"
    "captain-toad"
    "dk-bananza"
    "dkc-returns"
    "dkc-tropical-freeze"
    "echoes-of-wisdom"
    "fire-emblem-three-hopes"
    "fire-emblem-three-houses"
    "kirby-air-riders"
    "kirby-dream-land-deluxe"
    "kirby-forgotten-land"
    "kirby-star-allies"
    "links-awakening"
    "luigis-mansion-2"
    "luigis-mansion-3"
    "mario-3d-world"
    "mario-64"
    "mario-galaxy"
    "mario-golf-super-rush"
    "mario-kart-8"
    "mario-kart-world"
    "mario-luigi-brothership"
    "mario-maker-2"
    "mario-odyssey"
    "mario-rabbids-sparks"
    "mario-rpg"
    "mario-strikers"
    "mario-sunshine"
    "mario-tennis-aces"
    "mario-tennis-fever"
    "mario-wonder"
    "metroid-dread"
    "metroid-prime-4"
    "metroid-prime-remastered"
    "monster-hunter-rise"
    "nsmbu-deluxe"
    "paper-mario-origami"
    "paper-mario-ttyd"
    "peach-showtime"
    "pikmin-1"
    "pikmin-2"
    "pikmin-3"
    "pikmin-4"
    "pokemon-bdsp"
    "pokemon-legends-arceus"
    "pokemon-legends-za"
    "pokemon-pokopia"
    "pokemon-scarlet-violet"
    "pokemon-snap"
    "pokemon-sword-shield"
    "silksong"
    "skyward-sword"
    "smash-ultimate"
    "splatoon-2"
    "splatoon-3"
    "splatoon-raiders"
    "star-fox-switch2"
    "totk"
    "xenoblade-2"
    "xenoblade-3"
    "xenoblade-de"
    "xenoblade-x"
    "yoshi-crafted-world"
    "yoshi-mysterious-book"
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
    let mut all: BTreeMap<String, List> = BUILT_IN.iter().map(|(id, t)| (id.to_string(), parse(id, t).0)).collect();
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
    v.sort_by_key(|l| l.title.to_lowercase());
    v
}

/// For comparing game names: case, accents and punctuation don't matter.
fn plain(s: &str) -> String {
    let s = s.to_lowercase().replace('é', "e");
    let s: String = s.chars().filter(|c| !"'’:.!™®".contains(*c)).collect();
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

impl List {
    /// For the "Add a game" box: part of the title or of a match name.
    pub fn found_by(&self, text: &str) -> bool {
        let t = plain(text.trim());
        plain(&self.title).contains(&t) || self.matches.iter().any(|m| plain(m).contains(&t))
    }
}

/// The list that fits a game-profile name.
pub fn for_game<'a>(lists: &'a [List], game: &str) -> Option<&'a List> {
    let g = format!(" {} ", plain(game));
    // Whole words, so "arms" doesn't fit "Farms". The longest name that fits wins.
    let fit = |l: &List| l.matches.iter().map(|m| plain(m)).filter(|m| g.contains(&format!(" {m} "))).map(|m| m.len()).max();
    lists.iter().filter_map(|l| Some((fit(l)?, l))).max_by_key(|x| x.0).map(|x| x.1)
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
        for (id, text) in BUILT_IN {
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
        for g in ["Pokémon Sword", "Pokemon Shield", "Pokémon Sword and Shield"] {
            assert_eq!(for_game(&l, g).map(|l| l.id.as_str()), Some("pokemon-sword-shield"), "{g}");
        }
        assert!(l.iter().find(|l| l.id == "pokemon-legends-za").unwrap().found_by("pokemon"));
        for x in &l {
            assert_eq!(for_game(&l, &x.title).map(|l| l.id.as_str()), Some(x.id.as_str()), "{}", x.title);
        }
        for g in ["Farms", "Pokemon", "Zelda"] {
            assert!(for_game(&l, g).is_none(), "{g}");
        }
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
