//! Folders moved by hand on this computer.
//!
//! Every Syncthing folder has a marker, `.stfolder/syncthing-folder-*.txt`, that names its
//! folder ID, and the marker moves with the folder. When a Setu folder is no longer where
//! Syncthing has it, Setu looks for its marker under the root folder. If it is found in exactly
//! one place, the folder was moved there. Accepting the move (`RuleSet::move_path`) keeps the
//! folder's ID, so every other computer renames its own copy instead of copying the files again.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::apply::marker_id;
use crate::compile::{compile, FOLDER_PREFIX};
use crate::index::name_matches;
use crate::local::expand_home;
use crate::rules::{RuleSet, NEVER_SYNC};

/// How deep under the root a moved folder is looked for. The reorganised layout puts projects
/// two or three levels down (`Project/Archive/old-name`).
const DEPTH: usize = 6;

/// Folders never looked into: build output and Syncthing's own folders hold no markers.
const SKIP: &[&str] = &[".stfolder", ".stversions", ".git", "node_modules", "target", "build", "dist", ".gradle", ".dart_tool", ".venv", "venv", "__pycache__"];

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Moved {
    pub id: String,
    /// Where the rules have it (relative to the root, `/`-separated).
    pub from: String,
    /// Where its marker is now.
    pub to: String,
    /// Why it cannot be moved in the rules as it is, if it cannot.
    pub problem: Option<String>,
}

/// Every Setu folder marker under `root`, by folder ID. An ID can be found in more than one
/// place (a copy of the folder), so each has a list.
pub fn find_markers(root: &Path, always_ignore: &[String]) -> BTreeMap<String, Vec<PathBuf>> {
    let skip = |name: &str| SKIP.contains(&name) || NEVER_SYNC.iter().any(|p| name_matches(p, name)) || always_ignore.iter().any(|p| name_matches(p, name));
    let mut out: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
    let walker = walkdir::WalkDir::new(root).max_depth(DEPTH).follow_links(false).into_iter();
    for e in walker.filter_entry(|e| e.depth() == 0 || (e.file_type().is_dir() && e.file_name().to_str().is_some_and(|n| !skip(n)))).flatten() {
        if let Some(id) = marker_id(e.path()).filter(|id| id.starts_with(FOLDER_PREFIX)) {
            out.entry(id).or_default().push(e.path().to_path_buf());
        }
    }
    out
}

/// A path under `root` as a rules path, or `None` when it is not under `root`.
fn rel_of(root: &Path, p: &Path) -> Option<String> {
    let r = p.strip_prefix(root).ok()?;
    let parts: Vec<String> = r.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
    Some(parts.join("/"))
}

/// The Setu folders in `folders` (Syncthing's folder list) that are no longer at their path,
/// and where each went. Folders still in place, and folders whose marker is nowhere or in more
/// than one place, are left out (the last get a problem instead, so the person can sort it out).
pub fn detect(root: &Path, rules: &RuleSet, folders: &[serde_json::Value]) -> Vec<Moved> {
    let Ok(specs) = compile(rules) else { return Vec::new() };
    let rel_by_id: BTreeMap<&str, &str> = specs.iter().map(|s| (s.id.as_str(), s.rel.as_str())).collect();
    let missing: Vec<(&str, &str)> = folders
        .iter()
        .filter_map(|f| {
            let id = f["id"].as_str()?;
            let rel = *rel_by_id.get(id)?;
            // The whole synced folder cannot move inside itself.
            if rel.is_empty() {
                return None;
            }
            let path = expand_home(f["path"].as_str()?);
            (marker_id(&path).as_deref() != Some(id)).then_some((id, rel))
        })
        .collect();
    if missing.is_empty() {
        return Vec::new();
    }
    let markers = find_markers(root, &rules.always_ignore);
    let ids: BTreeMap<String, String> = specs.iter().map(|s| (s.rel.clone(), s.id.clone())).collect();
    let mut out = Vec::new();
    for (id, from) in missing {
        let places = markers.get(id).map(Vec::as_slice).unwrap_or_default();
        let found: Vec<String> = places.iter().filter_map(|p| rel_of(root, p)).collect();
        let (to, mut problem) = match found.as_slice() {
            [] => continue,
            [one] => (one.clone(), None),
            many => (many[0].clone(), Some(format!("found in {} places ({}); keep one and remove or rename the others' .stfolder", many.len(), many.join(", ")))),
        };
        if problem.is_none() {
            problem = rules.clone().move_path(from, &to, &ids).err().map(|e| e.to_string());
        }
        out.push(Moved { id: id.to_string(), from: from.to_string(), to, problem });
    }
    out
}

/// Accept the moves `list` (`from`, `to`) into `rules`, one after another.
pub fn accept(rules: &mut RuleSet, list: &[(String, String)]) -> Result<(), crate::Error> {
    for (from, to) in list {
        let ids: BTreeMap<String, String> =
            compile(rules).map_err(|p| crate::Error::Rules(format!("{} problem(s) in the rules", p.len())))?.into_iter().map(|s| (s.rel, s.id)).collect();
        rules.move_path(from, to, &ids).map_err(|e| crate::Error::Rules(format!("{from} to {to}: {e}")))?;
    }
    Ok(())
}
