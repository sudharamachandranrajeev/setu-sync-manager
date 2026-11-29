//! End to end: folders moved by hand on one computer are renamed on the other, with nothing
//! copied again and no conflict copies. Two built-in engines on loopback, as in `two_engines`.
//!
//! Slow (about a minute), so it is ignored by default:
//! `cargo test -p setu-engine --test moves -- --ignored`.

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::json;
use setu_core::apply::{self, Action, Ctx};
use setu_core::rules::{Device, Kind, Mode, Os, RuleSet};
use setu_core::syncthing::Client;

mod common;
use common::*;

fn add_peer(me: &St, other: &St, name: &str) {
    let dev = json!({ "deviceID": other.id, "name": name, "addresses": [format!("tcp://127.0.0.1:{}", other.listen)] });
    me.client.put_device(&dev).unwrap();
}

fn received_from(c: &Client, peer: &str) -> u64 {
    c.connections().unwrap()["connections"][peer]["inBytesTotal"].as_u64().unwrap_or(0)
}

fn conflict_copies(root: &Path) -> Vec<String> {
    walk(root).into_iter().filter(|p| p.contains(".sync-conflict-")).collect()
}

fn walk(root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            if e.file_type().unwrap().is_dir() {
                stack.push(e.path());
            } else {
                out.push(e.path().strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/"));
            }
        }
    }
    out
}

fn set_paused(c: &Client, paused: bool) {
    for f in c.folders().unwrap() {
        let id = f["id"].as_str().unwrap();
        if id.starts_with("setu-f-") {
            c.patch_folder(id, &json!({ "paused": paused })).unwrap();
        }
    }
}

fn apply_both(rs: &RuleSet, sides: [(&Ctx, &St); 2]) -> Vec<Vec<Action>> {
    sides
        .iter()
        .map(|(ctx, st)| {
            let plan = apply::plan(ctx, rs, &st.client).unwrap();
            assert!(plan.problems.is_empty(), "{:?}", plan.problems);
            apply::execute(ctx, rs, &plan, &st.client).unwrap();
            plan.actions
        })
        .collect()
}

#[test]
#[ignore]
fn moved_folders_are_renamed_not_copied() {
    let tmp = tempfile::tempdir().unwrap();
    unsafe { std::env::set_var("SETU_CONFIG_DIR", tmp.path().join("setu-config")) };
    let (da, db) = (tmp.path().join("a"), tmp.path().join("b"));
    let (ra, rb) = (da.join("root"), db.join("root"));
    std::fs::create_dir_all(&ra).unwrap();
    std::fs::create_dir_all(&rb).unwrap();
    let a = start(&da);
    let b = start(&db);
    add_peer(&a, &b, "b");
    add_peer(&b, &a, "a");

    // 4 MB that must not travel again after the move.
    let big: String = (0..4 * 1024 * 1024).map(|i| char::from(b'a' + (i % 26) as u8)).collect();
    put(&ra, "chanda/big.txt", &big);
    put(&ra, "chanda/src/main.rs", "fn main() {}");
    put(&ra, "bhandara/app.txt", "app");
    put(&ra, "bhandara-scan/scan.txt", "scan");

    let mut devices = BTreeMap::new();
    devices.insert(a.id.clone(), Device { name: "a".into(), os: Os::Linux, receive_only: false });
    devices.insert(b.id.clone(), Device { name: "b".into(), os: Os::Linux, receive_only: false });
    let mut rs = RuleSet::new(devices);
    for p in ["chanda", "bhandara", "bhandara-scan"] {
        rs.set(p, Kind::Dir, Some(Mode::Both)).unwrap();
    }
    rs.revision = 1;
    let ca = Ctx { me: a.id.clone(), root: ra.clone(), os: Os::Linux };
    let cb = Ctx { me: b.id.clone(), root: rb.clone(), os: Os::Linux };
    apply_both(&rs, [(&ca, &a), (&cb, &b)]);
    for rel in ["chanda/big.txt", "bhandara/app.txt", "bhandara-scan/scan.txt"] {
        assert!(wait_for(90, || read(&rb, rel)).is_some(), "{rel} never arrived on B");
    }
    let settled = |c: &Client| c.folders().unwrap().iter().filter(|f| f["id"].as_str().unwrap().starts_with("setu-f-")).all(|f| c.folder_status(f["id"].as_str().unwrap()).is_ok_and(|s| s["state"] == "idle" && s["needFiles"] == 0));
    assert!(wait_for(60, || (settled(&a.client) && settled(&b.client)).then_some(())).is_some());

    // The reorganisation on A, done while Setu was not running there (folders paused).
    set_paused(&a.client, true);
    // In two steps, as on Windows, where `chanda` and `Chanda` are the same name.
    std::fs::rename(ra.join("chanda"), ra.join("chanda-old")).unwrap();
    std::fs::create_dir_all(ra.join("Chanda")).unwrap();
    std::fs::rename(ra.join("chanda-old"), ra.join("Chanda/Code")).unwrap();
    std::fs::create_dir_all(ra.join("bhandara/Scans")).unwrap();
    std::fs::rename(ra.join("bhandara-scan"), ra.join("bhandara/Scans/bhandara-scan")).unwrap();

    // Setu on A finds both moves by their markers.
    let found = setu_core::moves::detect(&ra, &rs, &a.client.folders().unwrap());
    let mut pairs: Vec<(String, String)> = found.iter().map(|m| (m.from.clone(), m.to.clone())).collect();
    pairs.sort();
    assert_eq!(pairs, vec![("bhandara-scan".to_string(), "bhandara/Scans/bhandara-scan".to_string()), ("chanda".to_string(), "Chanda/Code".to_string())]);
    assert!(found.iter().all(|m| m.problem.is_none()), "{found:?}");

    // Accept the moves: revision 2. Before it, a new folder over a moved one is refused.
    let mut wrong = rs.clone();
    wrong.set("Chanda/Code", Kind::Dir, Some(Mode::Both)).unwrap();
    let refused = apply::plan(&ca, &wrong, &a.client).unwrap();
    assert!(refused.problems.iter().any(|p| p.message.contains("Moved folders")), "{:?}", refused.problems);
    setu_core::moves::accept(&mut rs, &pairs).unwrap();
    rs.revision = 2;

    // On B, bhandara-scan lost its marker (re-created by hand, say): B cannot prove that copy is
    // the folder, so it must start afresh at the new place and leave the old files alone.
    std::fs::remove_dir_all(rb.join("bhandara-scan/.stfolder")).unwrap();

    let before = received_from(&b.client, &a.id);
    let actions = apply_both(&rs, [(&ca, &a), (&cb, &b)]);
    set_paused(&a.client, false);
    let moves = |acts: &[Action]| acts.iter().filter_map(|x| if let Action::Move { rename, .. } = x { Some(*rename) } else { None }).collect::<Vec<_>>();
    assert_eq!(moves(&actions[0]), vec![false, false], "A already has them in place: {:?}", actions[0]);
    assert_eq!(moves(&actions[1]), vec![true], "B renames the copy it can prove: {:?}", actions[1]);
    let fresh = |acts: &[Action], k: &str| acts.iter().filter(|x| matches!((x, k), (Action::Remove { .. }, "remove") | (Action::Add { .. }, "add"))).count();
    assert_eq!((fresh(&actions[1], "remove"), fresh(&actions[1], "add")), (1, 1), "B starts the unproved folder afresh: {:?}", actions[1]);

    // B now has the same layout, its files renamed in place.
    assert_eq!(read(&rb, "Chanda/Code/big.txt").map(|s| s.len()), Some(big.len()));
    assert!(wait_for(90, || read(&rb, "bhandara/Scans/bhandara-scan/scan.txt")).as_deref() == Some("scan"), "the fresh folder was never filled");
    // The unproved old copy on B is left untouched, and nothing was deleted on A.
    assert_eq!(read(&rb, "bhandara-scan/scan.txt").as_deref(), Some("scan"));
    assert_eq!(read(&ra, "bhandara/Scans/bhandara-scan/scan.txt").as_deref(), Some("scan"));
    // Exact names: on Windows `chanda` would "exist" as `Chanda`.
    let top: Vec<String> = std::fs::read_dir(&rb).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    assert!(!top.iter().any(|n| n == "chanda" || n.ends_with(".setu-moving")), "{top:?}");
    assert!(wait_for(90, || (settled(&a.client) && settled(&b.client)).then_some(())).is_some(), "folders never settled after the move");

    // Nothing travelled again: far less than the 4 MB file (index updates only).
    let moved_bytes = received_from(&b.client, &a.id).saturating_sub(before);
    assert!(moved_bytes < 512 * 1024, "{moved_bytes} bytes travelled for a rename");
    // No duplicates and no conflict copies on either side.
    for root in [&ra, &rb] {
        assert!(conflict_copies(root).is_empty(), "{:?}", conflict_copies(root));
        let files = walk(root);
        assert_eq!(files.iter().filter(|p| p.ends_with("/big.txt")).count(), 1, "{files:?}");
        // B also keeps its unproved old copy of scan.txt, for the person to check.
        let scans = if *root == rb { 2 } else { 1 };
        assert_eq!(files.iter().filter(|p| p.ends_with("scan.txt")).count(), scans, "{files:?}");
    }

    // Syncing goes on at the new places.
    put(&ra, "Chanda/Code/after.txt", "after the move");
    let _ = a.client.scan(&rs.folder_id("Chanda/Code"));
    assert!(wait_for(90, || read(&rb, "Chanda/Code/after.txt")).is_some(), "an edit after the move never arrived");
    // Applying the same revision again changes nothing.
    let again = apply::plan(&cb, &rs, &b.client).unwrap();
    assert!(again.actions.is_empty(), "{:?}", again.actions);
}
