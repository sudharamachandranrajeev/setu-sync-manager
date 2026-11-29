//! Brings this computer's Syncthing in line with the rules, in two steps: `plan` works out what
//! would change and why, `execute` does it. Nothing changes until `execute` runs, and `execute`
//! never deletes a file: removing a Syncthing folder leaves its files where they are.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::{json, Value};

use crate::compile::{compile, folder_type, render, Problem, FOLDER_PREFIX, HEADER};
use crate::control::now_secs;
use crate::local::{expand_home, join_rel};
use crate::rules::{Os, RuleSet};
use crate::syncthing::Client;
use crate::Error;

/// Versions of replaced and deleted files are kept this long (seconds).
pub const KEEP_VERSIONS_SECS: u64 = 30 * 24 * 3600;

/// This computer, as the rules see it.
#[derive(Clone, Debug)]
pub struct Ctx {
    pub me: String,
    pub root: PathBuf,
    pub os: Os,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Action {
    #[serde(rename_all = "camelCase")]
    Remove { id: String, rel: String, path: String },
    #[serde(rename_all = "camelCase")]
    Update { id: String, rel: String, path: String, changes: Vec<String>, folder_type: String, lines: Vec<String>, set_type: bool, set_devices: bool, set_ignores: bool },
    #[serde(rename_all = "camelCase")]
    Add { id: String, rel: String, path: String, folder_type: String, files_only: bool, lines: Vec<String> },
    /// A folder that moved (its rule moved with a kept folder ID): `from` is where Syncthing has
    /// it now. `rename`: the files are still at `from` and are renamed to `path` on this
    /// computer; otherwise they are already at `path` (moved here by hand) and only Syncthing
    /// is pointed there. No file is copied either way.
    #[serde(rename_all = "camelCase")]
    Move { id: String, rel: String, from: String, path: String, rename: bool, folder_type: String, lines: Vec<String> },
}

/// The folder ID in a Syncthing folder marker (`.stfolder/syncthing-folder-*.txt`), if `dir`
/// has one.
pub fn marker_id(dir: &Path) -> Option<String> {
    for e in std::fs::read_dir(dir.join(".stfolder")).ok()?.flatten() {
        let name = e.file_name();
        if !name.to_string_lossy().starts_with("syncthing-folder-") {
            continue;
        }
        let text = std::fs::read_to_string(e.path()).ok()?;
        if let Some(id) = text.lines().find_map(|l| l.trim().strip_prefix("folderID:")) {
            return Some(id.trim().to_string());
        }
    }
    None
}

/// Is `dir` the Setu folder `id`, where Syncthing's own settings already put that folder?
/// Markers made by older Syncthing are an empty `.stfolder` folder with no ID in it; there, the
/// settings are the proof. A marker that names another folder never counts.
fn configured_marker(dir: &Path, id: &str) -> bool {
    match marker_id(dir) {
        Some(found) => found == id,
        None => dir.join(".stfolder").is_dir(),
    }
}

/// Has `dir` anything in it? A missing folder counts as empty.
fn has_files(dir: &Path) -> bool {
    std::fs::read_dir(dir).map(|mut d| d.next().is_some()).unwrap_or(false)
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Plan {
    pub revision: u64,
    pub actions: Vec<Action>,
    /// Blocking: nothing can be applied until these are fixed.
    pub problems: Vec<Problem>,
    /// Not blocking, but worth reading before confirming.
    pub warnings: Vec<String>,
    /// Setu folders that already match.
    pub unchanged: usize,
    /// How many Syncthing folders the rules make.
    pub folders: usize,
}

impl Plan {
    pub fn is_empty(&self) -> bool {
        self.actions.is_empty()
    }
}

fn same_path(a: &Path, b: &Path, os: Os) -> bool {
    if os == Os::Windows {
        a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
    } else {
        a == b
    }
}

fn inside(child: &Path, parent: &Path, os: Os) -> bool {
    if os == Os::Windows {
        let (c, p) = (child.to_string_lossy().to_lowercase(), parent.to_string_lossy().to_lowercase());
        let p = p.trim_end_matches('\\').to_string() + "\\";
        c.starts_with(&p)
    } else {
        child.starts_with(parent) && child != parent
    }
}

/// `inside`, with links followed: the nearest part of `path` that exists, resolved, must lie
/// under the resolved root. A link inside the folder that leads elsewhere does not count.
fn really_inside(path: &Path, root: &Path) -> bool {
    let Ok(root) = root.canonicalize() else { return false };
    let mut probe = path;
    loop {
        if let Ok(real) = probe.canonicalize() {
            return real.starts_with(&root);
        }
        match probe.parent() {
            Some(p) => probe = p,
            None => return false,
        }
    }
}

fn label(rel: &str, root: &Path) -> String {
    let name = if rel.is_empty() {
        root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "root".into())
    } else {
        rel.to_string()
    };
    format!("Setu · {name}")
}

pub fn plan(ctx: &Ctx, rs: &RuleSet, client: &Client) -> Result<Plan, Error> {
    let mut plan = Plan { revision: rs.revision, ..Default::default() };
    if !rs.devices.contains_key(&ctx.me) {
        plan.problems.push(Problem { path: String::new(), message: "These rules do not name this computer.".into() });
        return Ok(plan);
    }
    let specs = match compile(rs) {
        Ok(s) => s,
        Err(p) => {
            plan.problems = p;
            return Ok(plan);
        }
    };
    plan.folders = specs.len();

    let known: BTreeSet<String> = client.devices()?.iter().filter_map(|d| d["deviceID"].as_str().map(String::from)).collect();
    for (id, d) in &rs.devices {
        if id != &ctx.me && !known.contains(id) {
            plan.problems.push(Problem {
                path: String::new(),
                message: format!("Syncthing on this computer does not know {} yet. Add it as a device first.", d.name),
            });
        }
    }
    let want_devices: BTreeSet<String> = rs.devices.keys().cloned().collect();

    let folders = client.folders()?;
    let mut current: BTreeMap<String, &Value> = BTreeMap::new();
    let mut others: Vec<(&str, PathBuf)> = Vec::new();
    for f in &folders {
        let id = f["id"].as_str().unwrap_or_default();
        if id.starts_with(FOLDER_PREFIX) {
            current.insert(id.to_string(), f);
        } else {
            others.push((id, expand_home(f["path"].as_str().unwrap_or_default())));
        }
    }

    let mut removes = Vec::new();
    let mut updates = Vec::new();
    let mut moves = Vec::new();
    let mut adds = Vec::new();
    for spec in &specs {
        let path = join_rel(&ctx.root, &spec.rel);
        // A part such as `C:` makes Windows drop the root when joining. Rules come from other
        // computers, so never act on a folder outside this computer's Setu folder.
        if !spec.rel.is_empty() && !inside(&path, &ctx.root, ctx.os) {
            plan.problems.push(Problem { path: spec.rel.clone(), message: "This path points outside this computer's Setu folder, so it is left alone.".into() });
            continue;
        }
        let ftype = folder_type(&spec.mode, &ctx.me, rs.receive_only(&ctx.me)).to_string();
        let lines = render(spec, &rs.always_ignore, ctx.os);
        let shown = path.to_string_lossy().into_owned();

        for (oid, opath) in &others {
            if same_path(opath, &path, ctx.os) || inside(opath, &path, ctx.os) || inside(&path, opath, ctx.os) {
                plan.problems.push(Problem {
                    path: spec.rel.clone(),
                    message: format!(
                        "Another Syncthing folder ({oid}) already covers {}, which overlaps {shown}. A file must never be in two Syncthing folders: remove that folder from Syncthing first (its files stay).",
                        opath.display()
                    ),
                });
            }
        }
        if path.exists() && !path.is_dir() {
            plan.problems.push(Problem { path: spec.rel.clone(), message: format!("{shown} is a file here, but the rules treat it as a folder.") });
            continue;
        }

        match current.remove(&spec.id) {
            Some(cur) if same_path(&expand_home(cur["path"].as_str().unwrap_or_default()), &path, ctx.os) => {
                let cur_type = cur["type"].as_str().unwrap_or_default();
                let cur_devices: BTreeSet<String> = cur["devices"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|d| d["deviceID"].as_str().map(String::from))
                    .collect();
                let set_type = cur_type != ftype;
                let set_devices = cur_devices != want_devices;
                let set_ignores = client.ignores(&spec.id)? != lines;
                let mut changes = Vec::new();
                if set_type {
                    changes.push(format!("direction here: {} → {}", describe(cur_type), describe(&ftype)));
                    if ftype == "receiveonly" {
                        plan.warnings.push(format!(
                            "{shown}: this computer will now only receive. Files that differ here will be replaced by the other computer's copies; the old copies are kept for 30 days."
                        ));
                    }
                }
                if set_devices {
                    changes.push("devices".into());
                }
                if set_ignores {
                    changes.push("what is left out".into());
                }
                if changes.is_empty() {
                    plan.unchanged += 1;
                } else {
                    updates.push(Action::Update { id: spec.id.clone(), rel: spec.rel.clone(), path: shown, changes, folder_type: ftype, lines, set_type, set_devices, set_ignores });
                }
            }
            Some(cur) if rs.ids.contains_key(&spec.rel) && inside(&expand_home(cur["path"].as_str().unwrap_or_default()), &ctx.root, ctx.os) => {
                // A moved folder. Never copy it: rename it here, or point Syncthing at where it
                // already is. When that is not clearly safe, stop and say why.
                let from = expand_home(cur["path"].as_str().unwrap_or_default());
                let from_shown = from.to_string_lossy().into_owned();
                let at_new = marker_id(&path).as_deref() == Some(spec.id.as_str());
                // `from` is where Syncthing has this very folder, so an old-style marker will do.
                let at_old = configured_marker(&from, &spec.id);
                let rename = if at_new {
                    false
                } else if at_old && !has_files(&path) {
                    true
                } else if at_old {
                    plan.problems.push(Problem {
                        path: spec.rel.clone(),
                        message: format!("{shown} already has files, and the folder that moved there is still at {from_shown}. Setu never merges two folders: empty or rename {shown}, then review again."),
                    });
                    continue;
                } else if !has_files(&path) {
                    // Neither place has this folder's marker: what is at the old place (if
                    // anything) cannot be proved to be this folder, and trusting it could send
                    // "deleted" for every file it lacks. Start the folder afresh at the new
                    // place, filled from the other computers; the old files stay untouched.
                    removes.push(Action::Remove { id: spec.id.clone(), rel: spec.rel.clone(), path: from_shown.clone() });
                    adds.push(Action::Add { id: spec.id.clone(), rel: spec.rel.clone(), path: shown.clone(), folder_type: ftype, files_only: spec.files_only, lines });
                    if has_files(&from) {
                        plan.warnings.push(format!("{from_shown} has no Syncthing marker, so Setu cannot be sure it is this folder. It is left as it is; {shown} is filled from the other computers. Delete {from_shown} once you have checked it."));
                    }
                    continue;
                } else {
                    plan.problems.push(Problem {
                        path: spec.rel.clone(),
                        message: format!("The folder that moved to {shown} is not at {from_shown}, and {shown} has files without this folder's marker. Setu never merges two folders: empty or rename {shown}, then review again."),
                    });
                    continue;
                };
                moves.push(Action::Move { id: spec.id.clone(), rel: spec.rel.clone(), from: from_shown, path: shown, rename, folder_type: ftype, lines });
            }
            Some(cur) => {
                // Same folder ID at a different path: remove and add again, so the other computer
                // never sees "every file deleted".
                removes.push(Action::Remove { id: spec.id.clone(), rel: spec.rel.clone(), path: cur["path"].as_str().unwrap_or_default().to_string() });
                adds.push(Action::Add { id: spec.id.clone(), rel: spec.rel.clone(), path: shown, folder_type: ftype, files_only: spec.files_only, lines });
            }
            None => {
                // A new folder must not take over another Setu folder's files: that would copy
                // them a second time under a new name.
                if let Some(other) = marker_id(&path).filter(|m| *m != spec.id && m.starts_with(FOLDER_PREFIX)) {
                    plan.problems.push(Problem {
                        path: spec.rel.clone(),
                        message: format!("{shown} is the Setu folder {other}, moved here by hand. Use Moved folders to tell Setu about the move, so it is renamed on the other computers instead of copied again."),
                    });
                    continue;
                }
                adds.push(Action::Add { id: spec.id.clone(), rel: spec.rel.clone(), path: shown, folder_type: ftype, files_only: spec.files_only, lines })
            }
        }
    }
    for (id, cur) in current {
        removes.push(Action::Remove { id, rel: String::new(), path: cur["path"].as_str().unwrap_or_default().to_string() });
    }
    // Removals first, so a folder that rejoins its parent is gone before the parent covers it;
    // then updates, so a parent leaves out a new nested folder before that folder is added or
    // moved into it.
    plan.actions = removes.into_iter().chain(updates).chain(moves).chain(adds).collect();
    Ok(plan)
}

fn describe(t: &str) -> &'static str {
    match t {
        "sendonly" => "send only",
        "receiveonly" => "receive only",
        "sendreceive" => "both ways",
        _ => "other",
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Report {
    pub added: usize,
    pub updated: usize,
    pub removed: usize,
    #[serde(default)]
    pub moved: usize,
}

/// Move one folder: pause it, rename it on disk when asked, point Syncthing at the new place,
/// then let it run again as it was. If the rename fails nothing has changed and the folder runs
/// on at its old place.
fn move_folder(client: &Client, id: &str, from: &Path, to: &Path, rename: bool, patch: Value) -> Result<(), Error> {
    let was_paused = client.folders()?.iter().find(|f| f["id"] == id).is_some_and(|f| f["paused"] == true);
    // Paused, so its watcher lets go of the folder (Windows refuses to rename a watched folder)
    // and it does not scan the half-moved state.
    client.patch_folder(id, &json!({ "paused": true }))?;
    if rename {
        let moved = (|| -> std::io::Result<()> {
            // `chanda` to `Chanda/Code`: where names ignore case (Windows, macOS) that is a move
            // into itself, which the system refuses. Step aside to a temporary name first.
            let lower = |p: &Path| p.to_string_lossy().to_lowercase().replace('\\', "/");
            let into_itself = lower(to).starts_with(&format!("{}/", lower(from)));
            let from = if into_itself {
                let name = from.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let aside = from.with_file_name(format!("{name}.setu-moving"));
                std::fs::rename(from, &aside)?;
                aside
            } else {
                from.to_path_buf()
            };
            let done = (|| {
                if let Some(p) = to.parent() {
                    std::fs::create_dir_all(p)?;
                }
                if to.is_dir() {
                    // Checked empty when planning; `remove_dir` refuses if that changed since.
                    std::fs::remove_dir(to)?;
                }
                // Same disk, so this is a rename: nothing is copied. Across disks it fails, and
                // the folder stays where it is.
                std::fs::rename(&from, to)
            })();
            if done.is_err() && into_itself {
                let _ = std::fs::rename(&from, from.with_file_name(from.file_name().unwrap_or_default().to_string_lossy().trim_end_matches(".setu-moving")));
            }
            done
        })();
        if let Err(e) = moved {
            let _ = client.patch_folder(id, &json!({ "paused": was_paused }));
            return Err(Error::Setup(format!("could not move {} to {}: {e}", from.display(), to.display())));
        }
    }
    let mut patch = patch;
    patch["path"] = json!(to.to_string_lossy());
    patch["paused"] = json!(was_paused);
    client.patch_folder(id, &patch)
}

pub fn execute(ctx: &Ctx, rs: &RuleSet, plan: &Plan, client: &Client) -> Result<Report, Error> {
    if !plan.problems.is_empty() {
        return Err(Error::Rules(format!("{} problem(s) must be fixed first", plan.problems.len())));
    }
    let devices: Vec<Value> = rs.devices.keys().map(|id| json!({ "deviceID": id })).collect();
    let mut report = Report::default();
    let mut defaults: Option<Value> = None;
    for a in &plan.actions {
        match a {
            Action::Remove { id, .. } => {
                client.delete_folder(id)?;
                report.removed += 1;
            }
            Action::Update { id, folder_type, lines, set_type, set_devices, set_ignores, .. } => {
                if *set_ignores {
                    client.set_ignores(id, lines)?;
                }
                if *set_type || *set_devices {
                    client.patch_folder(id, &json!({ "type": folder_type, "devices": devices }))?;
                }
                report.updated += 1;
            }
            Action::Add { id, rel, path, folder_type, lines, .. } => {
                let path = PathBuf::from(path);
                if !rel.is_empty() && !really_inside(&path, &ctx.root) {
                    return Err(Error::Rules(format!("{rel}: leads outside this computer's Setu folder (through a link); left alone")));
                }
                std::fs::create_dir_all(&path)?;
                write_stignore(&path, id, lines)?;
                if defaults.is_none() {
                    defaults = Some(client.default_folder()?);
                }
                let mut f = defaults.clone().unwrap();
                f["id"] = json!(id);
                f["label"] = json!(label(rel, &ctx.root));
                f["path"] = json!(path.to_string_lossy());
                f["type"] = json!(folder_type);
                f["devices"] = json!(devices);
                f["paused"] = json!(false);
                f["fsWatcherEnabled"] = json!(true);
                f["versioning"]["type"] = json!("staggered");
                f["versioning"]["params"] = json!({ "maxAge": KEEP_VERSIONS_SECS.to_string(), "cleanInterval": "3600" });
                client.put_folder(&f)?;
                report.added += 1;
            }
            Action::Move { id, rel, from, path, rename, folder_type, lines } => {
                let to = PathBuf::from(path);
                // Checked when planning; checked again here because a plan is data too.
                if !inside(&to, &ctx.root, ctx.os) || !inside(Path::new(from), &ctx.root, ctx.os) || !really_inside(&to, &ctx.root) || !really_inside(Path::new(from), &ctx.root) {
                    return Err(Error::Rules(format!("{rel}: a move outside this computer's Setu folder was refused")));
                }
                let patch = json!({ "label": label(rel, &ctx.root), "type": folder_type, "devices": devices });
                move_folder(client, id, Path::new(from), &to, *rename, patch)?;
                client.set_ignores(id, lines)?;
                report.moved += 1;
            }
        }
    }
    Ok(report)
}

/// Write a folder's ignore file before Syncthing first sees the folder, so it never scans or
/// offers what should be left out. An ignore file Setu did not write is first copied to Setu's
/// own settings folder (not into the synced folder, where the copy would sync too).
fn write_stignore(dir: &Path, id: &str, lines: &[String]) -> Result<(), Error> {
    let p = dir.join(".stignore");
    if let Ok(old) = std::fs::read_to_string(&p)
        && !old.starts_with(HEADER)
    {
        let b = crate::local::config_dir().join("stignore-backups");
        std::fs::create_dir_all(&b)?;
        std::fs::write(b.join(format!("{id}-{}.stignore", now_secs())), old)?;
    }
    std::fs::write(&p, lines.join("\n") + "\n")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::really_inside;

    #[test]
    fn an_old_style_marker_counts_only_where_syncthing_has_the_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let (old, named, other) = (tmp.path().join("old"), tmp.path().join("named"), tmp.path().join("other"));
        std::fs::create_dir_all(old.join(".stfolder")).unwrap();
        std::fs::create_dir_all(named.join(".stfolder")).unwrap();
        std::fs::write(named.join(".stfolder/syncthing-folder-1.txt"), "folderID: setu-f-aaa
").unwrap();
        std::fs::create_dir_all(&other).unwrap();
        assert!(super::configured_marker(&old, "setu-f-aaa"), "empty marker from older Syncthing");
        assert!(super::configured_marker(&named, "setu-f-aaa"));
        assert!(!super::configured_marker(&named, "setu-f-bbb"), "marker names another folder");
        assert!(!super::configured_marker(&other, "setu-f-aaa"), "no marker at all");
    }

    #[test]
    fn paths_are_inside_only_when_their_real_place_is() {
        let tmp = tempfile::tempdir().unwrap();
        let (root, away) = (tmp.path().join("root"), tmp.path().join("away"));
        std::fs::create_dir_all(root.join("a")).unwrap();
        std::fs::create_dir_all(&away).unwrap();
        assert!(really_inside(&root.join("a/new/deeper"), &root), "not made yet, under the root");
        assert!(really_inside(&root.join("new"), &root));
        assert!(!really_inside(&away.join("x"), &root));
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&away, root.join("link")).unwrap();
            assert!(!really_inside(&root.join("link/x"), &root), "a link that leads out does not count");
        }
    }
}
