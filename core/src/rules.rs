//! The rules: one choice per path, inherited by everything below it until another rule
//! overrides it. Both computers share the same rules file (in the `setu-control` folder), so it
//! names devices by their Syncthing device ID and paths relative to each computer's root.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::Error;

pub const FORMAT: &str = "setu-rules";
pub const VERSION: u32 = 1;
/// Rules with moved folders (`RuleSet::ids`). Setu before 0.1.0-alpha.9 does not know about
/// kept IDs and would copy a moved folder again, so it must refuse these rules.
pub const VERSION_MOVES: u32 = 2;
/// How many computers one set of rules can name.
pub const MAX_DEVICES: usize = 8;

/// Which way a path syncs.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Mode {
    /// Never synced; each computer keeps its own.
    Off,
    /// Changes on either computer reach the other.
    Both,
    /// Only this device (a Syncthing device ID) sends; the other only receives.
    From(String),
}

impl Mode {
    pub fn parse(s: &str) -> Result<Mode, Error> {
        match s {
            "off" => Ok(Mode::Off),
            "both" => Ok(Mode::Both),
            _ => match s.strip_prefix("from:") {
                Some(id) if valid_device_id(id) => Ok(Mode::From(id.to_string())),
                _ => Err(Error::Rules(format!("unknown direction {s:?}"))),
            },
        }
    }

    pub fn is_off(&self) -> bool {
        matches!(self, Mode::Off)
    }
}

impl fmt::Display for Mode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Mode::Off => f.write_str("off"),
            Mode::Both => f.write_str("both"),
            Mode::From(id) => write!(f, "from:{id}"),
        }
    }
}

impl Serialize for Mode {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for Mode {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Mode, D::Error> {
        let s = String::deserialize(d)?;
        Mode::parse(&s).map_err(serde::de::Error::custom)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Dir,
    File,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rule {
    pub kind: Kind,
    pub mode: Mode,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Os {
    Linux,
    Windows,
    Macos,
}

impl Os {
    pub fn current() -> Os {
        if cfg!(windows) {
            Os::Windows
        } else if cfg!(target_os = "macos") {
            Os::Macos
        } else {
            Os::Linux
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Device {
    pub name: String,
    pub os: Os,
    /// A backup copy: this computer only ever receives, whatever the rules say, so nothing
    /// changed or deleted on it reaches the others.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub receive_only: bool,
}

/// Never synced, whatever the rules say. These come first in every ignore file, and the first
/// matching line wins in Syncthing, so no rule can include them.
pub const NEVER_SYNC: &[&str] = &[
    "API keys",
    "*-android-keystore",
    "*.jks",
    "*.keystore",
    "key.properties",
    ".env",
    ".env.*",
];

/// Check one "always left out" entry: a file or folder name, optionally with `*` and `?`, that
/// matches at any depth. Anything Syncthing would read as more than a name is refused, because
/// the same line goes into every Setu folder's ignore list on both computers.
pub fn check_leave_out(line: &str) -> Result<(), String> {
    let mut name = line;
    while let Some(rest) = name.strip_prefix("(?d)").or_else(|| name.strip_prefix("(?i)")) {
        name = rest;
    }
    if name.is_empty() {
        return Err(format!("{line:?}: give a name, such as videos or *.iso"));
    }
    if name.contains(['/', '\\']) {
        return Err(format!("{line:?}: give a name only, without / or \\; it is left out wherever it appears"));
    }
    if name.starts_with(['!', '#']) || name.starts_with("//") || name.contains(['\n', '\r']) {
        return Err(format!("{line:?}: cannot start with ! or # or //"));
    }
    if name.chars().all(|c| c == '*' || c == '?' || c == '.') {
        return Err(format!("{line:?} would leave out everything"));
    }
    Ok(())
}

/// The starting "always ignore" list: build output, caches, git data and OS clutter. Editable.
pub const DEFAULT_ALWAYS_IGNORE: &[&str] = &[
    ".git",
    "(?d)build",
    "(?d).dart_tool",
    "(?d)node_modules",
    "(?d).gradle",
    "(?d)target",
    "(?d)dist",
    "(?d).wrangler",
    "(?d).venv",
    "(?d)venv",
    "(?d)__pycache__",
    "(?d).pytest_cache",
    "(?d).mypy_cache",
    "(?d).cxx",
    "(?d)ephemeral",
    "(?d)local.properties",
    "(?d).flutter-plugins",
    "(?d).flutter-plugins-dependencies",
    "(?d).DS_Store",
    "(?d)Thumbs.db",
    "(?d)desktop.ini",
];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleSet {
    pub format: String,
    pub version: u32,
    /// Goes up by one on every apply, so each computer can tell which rules it has applied.
    pub revision: u64,
    /// The computers, by Syncthing device ID.
    pub devices: BTreeMap<String, Device>,
    /// The choice for the root folder itself.
    pub root: Mode,
    /// Path (relative, `/`-separated) to its rule.
    #[serde(default)]
    pub rules: BTreeMap<String, Rule>,
    #[serde(default)]
    pub always_ignore: Vec<String>,
    /// Folder IDs kept across a move: rule path to the Syncthing folder ID it had before it was
    /// moved. Without an entry a folder's ID comes from its path (`compile::folder_id`). Keeping
    /// the ID keeps Syncthing's file index, so a moved folder is renamed on each computer
    /// instead of being copied again.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub ids: BTreeMap<String, String>,
}

impl RuleSet {
    /// New rules: everything off.
    pub fn new(devices: BTreeMap<String, Device>) -> RuleSet {
        RuleSet {
            format: FORMAT.into(),
            version: VERSION,
            revision: 0,
            devices,
            root: Mode::Off,
            rules: BTreeMap::new(),
            always_ignore: DEFAULT_ALWAYS_IGNORE.iter().map(|s| s.to_string()).collect(),
            ids: BTreeMap::new(),
        }
    }

    pub fn from_json(s: &str) -> Result<RuleSet, Error> {
        let rs: RuleSet = serde_json::from_str(s).map_err(|e| Error::Rules(e.to_string()))?;
        rs.validate()?;
        Ok(rs)
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).expect("rules serialise") + "\n"
    }

    pub fn validate(&self) -> Result<(), Error> {
        let bad = |m: String| Err(Error::Rules(m));
        if self.format != FORMAT {
            return bad(format!("not a Setu rules file (format {:?})", self.format));
        }
        if self.version != VERSION && self.version != VERSION_MOVES {
            return bad(format!("rules version {} is not supported by this Setu", self.version));
        }
        if !self.ids.is_empty() && self.version != VERSION_MOVES {
            return bad("rules with moved folders must be version 2".into());
        }
        for (path, id) in &self.ids {
            if normalize(path)? != *path || path.is_empty() {
                return bad(format!("{path:?} is not a clean relative path"));
            }
            if !id.starts_with(crate::compile::FOLDER_PREFIX) {
                return bad(format!("{id:?} is not a Setu folder ID"));
            }
        }
        // One ID, one folder: two folders sharing an ID would take turns moving each other.
        let kept: BTreeSet<&String> = self.ids.values().collect();
        if kept.len() != self.ids.len() {
            return bad("two moved folders keep the same folder ID".into());
        }
        if kept.contains(&crate::compile::folder_id("")) {
            return bad("a moved folder keeps the ID of the whole folder".into());
        }
        if let Some(p) = self.rules.keys().find(|p| !self.ids.contains_key(*p) && kept.contains(&crate::compile::folder_id(p))) {
            return bad(format!("{p:?} has the folder ID a moved folder keeps"));
        }
        if self.devices.is_empty() || self.devices.len() > MAX_DEVICES {
            return bad(format!("rules must name 1 to {MAX_DEVICES} computers, found {}", self.devices.len()));
        }
        for id in self.devices.keys() {
            if !valid_device_id(id) {
                return bad(format!("{id:?} is not a Syncthing device ID"));
            }
        }
        let check_mode = |m: &Mode, at: &str| match m {
            Mode::From(id) if !self.devices.contains_key(id) => {
                Err(Error::Rules(format!("{at}: sends from a device the rules do not name")))
            }
            Mode::From(id) if self.devices[id].receive_only => {
                Err(Error::Rules(format!("{at}: {} is a backup copy, so it cannot be the one that sends", self.devices[id].name)))
            }
            _ => Ok(()),
        };
        check_mode(&self.root, "root")?;
        for line in &self.always_ignore {
            check_leave_out(line).map_err(Error::Rules)?;
        }
        for (path, rule) in &self.rules {
            if normalize(path)? != *path {
                return bad(format!("{path:?} is not a clean relative path"));
            }
            check_mode(&rule.mode, path)?;
            let mut p = path.as_str();
            while let Some((parent, _)) = p.rsplit_once('/') {
                if self.rules.get(parent).is_some_and(|r| r.kind == Kind::File) {
                    return bad(format!("{path:?} sits under {parent:?}, which is a file"));
                }
                p = parent;
            }
        }
        Ok(())
    }

    /// The choice that applies at `path` and the path of the rule it comes from (`None` = root).
    pub fn effective(&self, path: &str) -> (&Mode, Option<&str>) {
        let mut p = path;
        loop {
            if p.is_empty() {
                return (&self.root, None);
            }
            if let Some((k, r)) = self.rules.get_key_value(p) {
                return (&r.mode, Some(k.as_str()));
            }
            p = parent(p).unwrap_or("");
        }
    }

    /// Set (`Some`) or clear (`None`, back to inherited) the rule at `path`. A rule equal to
    /// what it would inherit is dropped, so the file stays minimal.
    pub fn set(&mut self, path: &str, kind: Kind, mode: Option<Mode>) -> Result<(), Error> {
        let path = normalize(path)?;
        let before = self.clone();
        if path.is_empty() {
            self.root = mode.unwrap_or(Mode::Off);
        } else {
            self.rules.remove(&path);
            if let Some(mode) = mode {
                let inherited = self.effective(parent(&path).unwrap_or("")).0.clone();
                if mode != inherited {
                    self.rules.insert(path, Rule { kind, mode });
                }
            }
        }
        // Rules below that now repeat what they inherit add nothing, except a moved folder's:
        // it stays its own Syncthing folder so it keeps its ID.
        let redundant: Vec<String> = self
            .rules
            .iter()
            .filter(|(p, r)| !self.ids.contains_key(*p) && *self.effective(parent(p).unwrap_or("")).0 == r.mode)
            .map(|(p, _)| p.clone())
            .collect();
        for p in redundant {
            self.rules.remove(&p);
        }
        // A moved folder switched off or back to its folder's choice gives up its kept ID.
        self.ids.retain(|p, _| self.rules.get(p).is_some_and(|r| r.kind == Kind::Dir && !r.mode.is_off()));
        self.validate().inspect_err(|_| *self = before)
    }

    /// The Syncthing folder ID for a folder at `rel`: the one it kept from before a move, else
    /// the one its path gives.
    pub fn folder_id(&self, rel: &str) -> String {
        self.ids.get(rel).cloned().unwrap_or_else(|| crate::compile::folder_id(rel))
    }

    /// Record that the folder at `from` now lives at `to` (both relative to the root). Its rule,
    /// the rules below it and its Syncthing folder IDs move with it, so every computer renames
    /// the folder on disk instead of copying it. `ids` gives the folder IDs this computer
    /// uses now (rel to ID), so a folder keeps exactly the ID its files are indexed under.
    pub fn move_path(&mut self, from: &str, to: &str, ids: &BTreeMap<String, String>) -> Result<(), Error> {
        let (from, to) = (normalize(from)?, normalize(to)?);
        if from.is_empty() || to.is_empty() {
            return Err(Error::Rules("the whole synced folder cannot be moved inside itself".into()));
        }
        if from == to {
            return Ok(());
        }
        let under = |p: &str, base: &str| p == base || p.starts_with(&format!("{base}/"));
        if under(&to, &from) || under(&from, &to) {
            return Err(Error::Rules(format!("{from:?} cannot move into itself or its own folder ({to:?})")));
        }
        let Some(rule) = self.rules.get(&from) else {
            return Err(Error::Rules(format!("{from:?} has no choice of its own, so there is nothing to move")));
        };
        if rule.kind != Kind::Dir || rule.mode.is_off() {
            return Err(Error::Rules(format!("{from:?} is not a synced folder")));
        }
        if self.rules.keys().any(|p| under(p, &to)) {
            return Err(Error::Rules(format!("{to:?} already has choices of its own; move it somewhere new")));
        }
        let before = self.clone();
        let rekey = |p: &str| -> Option<String> { under(p, &from).then(|| format!("{to}{}", &p[from.len()..])) };
        let moved: Vec<(String, Rule)> = self.rules.iter().filter_map(|(p, r)| rekey(p).map(|n| (n, r.clone()))).collect();
        self.rules.retain(|p, _| !under(p, &from));
        self.rules.extend(moved);
        let mut kept: BTreeMap<String, String> = BTreeMap::new();
        for (p, id) in &self.ids {
            kept.insert(rekey(p).unwrap_or_else(|| p.clone()), id.clone());
        }
        for (p, id) in ids {
            if let Some(n) = rekey(p) {
                kept.insert(n, id.clone());
            }
        }
        // Only folders that are still Syncthing folders keep an ID.
        kept.retain(|p, _| self.rules.get(p).is_some_and(|r| r.kind == Kind::Dir && !r.mode.is_off()));
        self.ids = kept;
        if !self.ids.is_empty() {
            self.version = VERSION_MOVES;
        }
        self.validate().inspect_err(|_| *self = before.clone())?;
        Ok(())
    }

    /// Replace the "always left out" list. Entries are trimmed; blanks and repeats are dropped.
    pub fn set_always_ignore(&mut self, list: &[String]) -> Result<(), Error> {
        let mut out: Vec<String> = Vec::new();
        for l in list {
            let l = l.trim();
            if l.is_empty() || out.iter().any(|x| x == l) {
                continue;
            }
            check_leave_out(l).map_err(Error::Rules)?;
            out.push(l.to_string());
        }
        self.always_ignore = out;
        Ok(())
    }

    /// Is `id` a backup copy that only receives?
    pub fn receive_only(&self, id: &str) -> bool {
        self.devices.get(id).is_some_and(|d| d.receive_only)
    }

    pub fn device_name<'a>(&'a self, id: &'a str) -> &'a str {
        self.devices.get(id).map(|d| d.name.as_str()).unwrap_or(id)
    }
}

/// The parent of a relative path (`""` is the root, which has no parent).
pub fn parent(path: &str) -> Option<&str> {
    if path.is_empty() {
        None
    } else {
        Some(path.rsplit_once('/').map(|(p, _)| p).unwrap_or(""))
    }
}

/// A clean relative path: `/`-separated, no `.` or `..`, no empty parts, no backslashes.
pub fn normalize(path: &str) -> Result<String, Error> {
    let trimmed = path.trim_matches('/');
    if trimmed.is_empty() {
        return Ok(String::new());
    }
    for part in trimmed.split('/') {
        if part.is_empty() || part == "." || part == ".." || part.contains(['\\', '\0', '\n', '\r']) {
            return Err(Error::Rules(format!("{path:?} is not a clean relative path")));
        }
    }
    Ok(trimmed.to_string())
}

/// A Syncthing device ID: eight groups of seven base32 characters.
pub fn valid_device_id(id: &str) -> bool {
    let groups: Vec<&str> = id.split('-').collect();
    groups.len() == 8
        && groups
            .iter()
            .all(|g| g.len() == 7 && g.bytes().all(|b| b.is_ascii_uppercase() || (b'2'..=b'7').contains(&b)))
}

/// The first group of a device ID, for file names and short labels.
pub fn short_id(id: &str) -> &str {
    id.split('-').next().unwrap_or(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    pub const A: &str = "AAAAAAA-AAAAAAA-AAAAAAA-AAAAAAA-AAAAAAA-AAAAAAA-AAAAAAA-AAAAAAA";
    pub const B: &str = "BBBBBBB-BBBBBBB-BBBBBBB-BBBBBBB-BBBBBBB-BBBBBBB-BBBBBBB-BBBBBBB";

    fn two() -> RuleSet {
        let mut d = BTreeMap::new();
        d.insert(A.into(), Device { name: "lin".into(), os: Os::Linux, receive_only: false });
        d.insert(B.into(), Device { name: "win".into(), os: Os::Windows, receive_only: false });
        RuleSet::new(d)
    }

    #[test]
    fn inherits_from_nearest_rule() {
        let mut rs = two();
        rs.set("a", Kind::Dir, Some(Mode::Both)).unwrap();
        rs.set("a/b/c", Kind::Dir, Some(Mode::From(A.into()))).unwrap();
        assert_eq!(rs.effective("a/x"), (&Mode::Both, Some("a")));
        assert_eq!(rs.effective("a/b/c/d.txt"), (&Mode::From(A.into()), Some("a/b/c")));
        assert_eq!(rs.effective("z"), (&Mode::Off, None));
    }

    fn ids_of(rs: &RuleSet) -> BTreeMap<String, String> {
        crate::compile::compile(rs).unwrap().into_iter().map(|s| (s.rel, s.id)).collect()
    }

    #[test]
    fn a_move_keeps_the_folder_id_and_the_rules_below() {
        let mut rs = two();
        rs.set("chanda", Kind::Dir, Some(Mode::Both)).unwrap();
        rs.set("chanda/out", Kind::Dir, Some(Mode::Off)).unwrap();
        let old = ids_of(&rs)["chanda"].clone();
        rs.move_path("chanda", "Chanda/Code", &ids_of(&rs)).unwrap();
        assert!(!rs.rules.contains_key("chanda"));
        assert_eq!(rs.rules["Chanda/Code"].mode, Mode::Both);
        assert_eq!(rs.rules["Chanda/Code/out"].mode, Mode::Off);
        assert_eq!(rs.folder_id("Chanda/Code"), old);
        assert_eq!(ids_of(&rs)["Chanda/Code"], old);
        assert_eq!(rs.version, VERSION_MOVES);
        // Survives the round trip through the account.
        assert_eq!(RuleSet::from_json(&rs.to_json()).unwrap(), rs);
    }

    #[test]
    fn a_folder_moved_into_another_synced_folder_stays_its_own() {
        // bhandara-scan moved into bhandara/Scans: both go both ways, but joining bhandara
        // would send its files again under the new path.
        let mut rs = two();
        rs.set("bhandara", Kind::Dir, Some(Mode::Both)).unwrap();
        rs.set("bhandara-scan", Kind::Dir, Some(Mode::Both)).unwrap();
        let old = ids_of(&rs)["bhandara-scan"].clone();
        rs.move_path("bhandara-scan", "bhandara/Scans/bhandara-scan", &ids_of(&rs)).unwrap();
        let specs = crate::compile::compile(&rs).unwrap();
        let scan = specs.iter().find(|s| s.rel == "bhandara/Scans/bhandara-scan").expect("still its own folder");
        assert_eq!(scan.id, old);
        let outer = specs.iter().find(|s| s.rel == "bhandara").unwrap();
        assert!(outer.lines.contains(&crate::compile::Line::Exclude("Scans/bhandara-scan".into())));
        // Another edit does not drop it as "same as its folder".
        rs.set("bhandara/x", Kind::Dir, Some(Mode::Off)).unwrap();
        assert!(rs.rules.contains_key("bhandara/Scans/bhandara-scan"));
    }

    #[test]
    fn bad_moves_are_refused_and_change_nothing() {
        let mut rs = two();
        rs.set("a", Kind::Dir, Some(Mode::Both)).unwrap();
        rs.set("b", Kind::Dir, Some(Mode::Both)).unwrap();
        let before = rs.clone();
        let ids = ids_of(&rs);
        assert!(rs.move_path("a", "a/inner", &ids).is_err());
        assert!(rs.move_path("a", "b", &ids).is_err(), "b has choices of its own");
        assert!(rs.move_path("nothing", "x", &ids).is_err());
        assert!(rs.move_path("a", "", &ids).is_err());
        assert_eq!(rs, before);
    }

    #[test]
    fn rules_with_moves_need_version_2() {
        let mut rs = two();
        rs.ids.insert("x".into(), "setu-f-000000000000".into());
        assert!(rs.validate().is_err());
        rs.version = VERSION_MOVES;
        rs.validate().unwrap();
    }

    #[test]
    fn a_folder_id_is_kept_by_one_folder_only() {
        let mut rs = two();
        rs.version = VERSION_MOVES;
        rs.ids.insert("x".into(), "setu-f-000000000000".into());
        rs.ids.insert("y".into(), "setu-f-000000000000".into());
        assert!(rs.validate().is_err(), "two moved folders, one ID");
        rs.ids.remove("y");
        rs.set("other", Kind::Dir, Some(Mode::Both)).unwrap();
        rs.ids.insert("x".into(), crate::compile::folder_id("other"));
        assert!(rs.validate().is_err(), "a moved folder keeps another folder's ID");
        rs.ids.insert("x".into(), crate::compile::folder_id(""));
        assert!(rs.validate().is_err(), "a moved folder keeps the whole folder's ID");
    }

    #[test]
    fn redundant_rule_is_dropped() {
        let mut rs = two();
        rs.set("a", Kind::Dir, Some(Mode::Both)).unwrap();
        rs.set("a/b", Kind::Dir, Some(Mode::Both)).unwrap();
        assert!(!rs.rules.contains_key("a/b"));
        rs.set("a", Kind::Dir, None).unwrap();
        assert!(rs.rules.is_empty());
    }

    #[test]
    fn round_trips_json() {
        let mut rs = two();
        rs.set("x/y.txt", Kind::File, Some(Mode::From(B.into()))).unwrap();
        assert_eq!(RuleSet::from_json(&rs.to_json()).unwrap(), rs);
    }

    #[test]
    fn rejects_bad_input() {
        assert!(normalize("a/../b").is_err());
        assert!(normalize("a\\b").is_err());
        assert_eq!(normalize("/a/b/").unwrap(), "a/b");
        let mut rs = two();
        assert!(rs.set("a", Kind::Dir, Some(Mode::From("CCCCCCC-CCCCCCC-CCCCCCC-CCCCCCC-CCCCCCC-CCCCCCC-CCCCCCC-CCCCCCC".into()))).is_err());
        assert!(Mode::parse("sideways").is_err());
        assert!(!valid_device_id("abc"));
    }

    #[test]
    fn leave_out_entries() {
        for ok in ["videos", "*.iso", "(?d)node_modules", "Big Project", "a?c"] {
            assert!(check_leave_out(ok).is_ok(), "{ok}");
        }
        for bad in ["", "a/b", "/x", "a\\b", "!keep", "#include x", "//c", "*", "*.*", "(?d)"] {
            assert!(check_leave_out(bad).is_err(), "{bad}");
        }
        let mut rs = two();
        rs.set_always_ignore(&[" *.iso ".into(), "".into(), "*.iso".into(), "videos".into()]).unwrap();
        assert_eq!(rs.always_ignore, vec!["*.iso", "videos"]);
        assert!(rs.set_always_ignore(&["a/b".into()]).is_err());
        assert_eq!(rs.always_ignore, vec!["*.iso", "videos"]);
    }

    #[test]
    fn nothing_under_a_file() {
        let mut rs = two();
        rs.set("f", Kind::File, Some(Mode::Both)).unwrap();
        assert!(rs.set("f/g", Kind::File, Some(Mode::Off)).is_err());
    }
}
