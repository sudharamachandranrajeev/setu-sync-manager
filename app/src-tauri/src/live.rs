//! Live copy progress for the window, the tray and the progress notifications. One thread reads
//! the engine every three seconds while something is copying (every ten when not), keeps the
//! latest snapshot for the window, sends it as a `progress` event, puts a one-line summary on
//! the tray icon and shows the notification that follows a big round of copying.
//!
//! This is the only place that reads copy progress, so the engine is not asked the same costly
//! questions by the window, the tray and the helper each.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use setu_core::control::now_secs;
use setu_core::local::{config_dir, LocalConfig};
use setu_core::progress::{self, Announcer, Completions, Meter, Snapshot};
use setu_core::syncthing::Client;
use setu_core::watch;
use tauri::{AppHandle, Emitter};

const BUSY: Duration = Duration::from_secs(3);
const IDLE: Duration = Duration::from_secs(10);
const RETRY: Duration = Duration::from_secs(10);
/// While nothing copies, the other computers' completion is asked for every this many rounds
/// (about once a minute) and reused in between.
const COMPLETION_EVERY: u32 = 6;

/// The latest snapshot, shared with the `progress` command.
#[derive(Default, Clone)]
pub struct Live(pub Arc<Mutex<Option<Snapshot>>>);

pub fn start(app: AppHandle, live: Live) {
    std::thread::spawn(move || {
        let mut meter = Meter::default();
        let mut announcer = Announcer::default();
        let mut completions = Completions::default();
        let mut round: u32 = 0;
        let mut busy = false;
        let mut conn: Option<(Client, String)> = None;
        loop {
            let dir = config_dir();
            let cfg = LocalConfig::load(&dir).ok();
            if conn.is_none() {
                // Until the engine runs (moving an old setup, waiting for Tailscale) this fails.
                conn = Client::connect().ok().and_then(|client| client.my_id().ok().map(|me| (client, me)));
            }
            let Some((client, me)) = &conn else {
                crate::tray::show_status(&app, None);
                std::thread::sleep(RETRY);
                continue;
            };
            let fresh = busy || round.is_multiple_of(COMPLETION_EVERY);
            round = round.wrapping_add(1);
            let wait = match progress::read_with(client, me, watch::now_ms(), &mut completions, fresh) {
                Ok(r) => {
                    let w = watch::read_state(&dir);
                    let helper_alive = w.alive_at + 120 >= now_secs();
                    let hold = (helper_alive && !w.gate.open) || cfg.as_ref().is_some_and(|c| c.user_paused(now_secs()));
                    let (mut snap, finished) = meter.observe(r, hold);
                    if let Some(c) = &cfg {
                        progress::mark_pauses(&mut snap, &w, c);
                    }
                    let quiet = cfg.as_ref().is_some_and(|c| c.quiet_progress);
                    for n in announcer.notices(&snap, &finished) {
                        if !quiet {
                            crate::notify::show(&n);
                        }
                    }
                    crate::tray::show_status(&app, Some(&snap));
                    let _ = app.emit("progress", &snap);
                    busy = snap.active();
                    *live.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(snap);
                    if busy { BUSY } else { IDLE }
                }
                Err(_) => {
                    // The engine stopped: connect again next time.
                    conn = None;
                    RETRY
                }
            };
            std::thread::sleep(wait);
        }
    });
}
