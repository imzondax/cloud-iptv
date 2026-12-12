//! Background syncing, as `SyncController` in `lib/providers/providers.dart`.
//!
//! One worker thread owns its own database connection for the app's life:
//! opening a connection clears the PIN unlock, so it is opened once, at start.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};

use chrono::Utc;
use cloud_iptv::backend::{M3uBackend, PlaylistBackend};
use cloud_iptv::db::Database;
use cloud_iptv::http::Ureq;
use cloud_iptv::models::{BackendType, PlaylistChannel};
use cloud_iptv::secrets::{Secrets, move_logins_to_keychain};
use cloud_iptv::sync::{SyncService, is_stale};
use cloud_iptv::xtream::XtreamBackend;
use eframe::egui;

#[derive(Default, Clone)]
pub struct SyncState {
    pub running: bool,
    /// What a running sync is doing, such as `Home: saving`.
    pub step: Option<String>,
    /// The last run's problem, shown once.
    pub error: Option<String>,
    /// The last problem per source id, until its next sync.
    pub issues: HashMap<i64, String>,
    /// Raised whenever the catalog may have changed.
    pub generation: u64,
}

enum Job {
    /// Sync all sources, or only stale ones.
    Sync(bool),
    /// What is on, for an Xtream channel without guide data.
    ShortEpg(PlaylistChannel),
}

pub struct SyncController {
    state: Arc<Mutex<SyncState>>,
    jobs: Sender<Job>,
}

impl SyncController {
    /// Moves old logins to the keychain, then syncs stale sources.
    pub fn start(path: PathBuf, ctx: egui::Context) -> Self {
        let state = Arc::new(Mutex::new(SyncState::default()));
        let (jobs, inbox) = mpsc::channel::<Job>();
        let shared = state.clone();
        std::thread::spawn(move || {
            let set = |f: &dyn Fn(&mut SyncState)| {
                f(&mut shared.lock().unwrap());
                ctx.request_repaint();
            };
            let db = match Database::open(&path) {
                Ok(db) => db,
                Err(_) => {
                    for _ in inbox {
                        set(&|s| {
                            s.running = false;
                            s.error = Some("Can't open the database, so nothing was synced.".into());
                        });
                    }
                    return;
                }
            };
            let secrets = Secrets::default();
            // Logins that fail to move still work; the next start tries again.
            let _ = move_logins_to_keychain(&db, &secrets);
            let service = SyncService {
                db: &db,
                secrets: &secrets,
                backends: HashMap::from([
                    (BackendType::M3u, Box::new(M3uBackend(Ureq::default())) as Box<dyn PlaylistBackend>),
                    (BackendType::Xtream, Box::new(XtreamBackend(Ureq::default()))),
                ]),
            };
            let xtream = XtreamBackend(Ureq::default());
            // shortcut: one queue, so a short EPG waits behind a running sync;
            // give it its own worker if that wait shows.
            for job in inbox {
                match job {
                    Job::Sync(only_stale) => run(&db, &service, only_stale, &set),
                    Job::ShortEpg(channel) => {
                        let fetched = db
                            .source(channel.source_id)
                            .ok()
                            .and_then(|s| xtream.fetch_short_epg(&secrets.with_password(&s), &channel).ok());
                        if let Some(programs) = fetched.filter(|p| !p.is_empty()) {
                            if db.save_epg(&programs).is_ok() {
                                set(&|s| s.generation += 1);
                            }
                        }
                    }
                }
            }
        });
        let controller = Self { state, jobs };
        controller.sync_all(true);
        controller
    }

    pub fn state(&self) -> SyncState {
        self.state.lock().unwrap().clone()
    }

    pub fn sync_all(&self, only_stale: bool) {
        let mut state = self.state.lock().unwrap();
        if state.running {
            return;
        }
        // Marked here, so a second click before the worker wakes is ignored.
        state.running = true;
        state.error = None;
        let _ = self.jobs.send(Job::Sync(only_stale));
    }

    pub fn generation(&self) -> u64 {
        self.state.lock().unwrap().generation
    }

    /// For the UI's own writes, so every tab reads again.
    pub fn bump(&self) {
        self.state.lock().unwrap().generation += 1;
    }

    pub fn fetch_short_epg(&self, channel: PlaylistChannel) {
        let _ = self.jobs.send(Job::ShortEpg(channel));
    }

    /// Hands over the last run's error, once.
    pub fn take_error(&self) -> Option<String> {
        self.state.lock().unwrap().error.take()
    }
}

fn run(db: &Database, service: &SyncService, only_stale: bool, set: &dyn Fn(&dyn Fn(&mut SyncState))) {
    let now = Utc::now();
    let sources: Vec<_> = db
        .all_sources()
        .unwrap_or_default()
        .into_iter()
        .filter(|s| !only_stale || is_stale(s, now))
        .collect();
    let mut error = None;
    for (i, source) in sources.iter().enumerate() {
        let count = if sources.len() > 1 { format!(" ({} of {})", i + 1, sources.len()) } else { String::new() };
        let issue = service.sync(source, &mut |step| {
            let step = format!("{}{count}: {step}", source.name);
            set(&|s| {
                s.step = Some(step.clone());
                s.generation += 1;
            });
        });
        set(&|s| match &issue {
            None => drop(s.issues.remove(&source.id)),
            Some(issue) => drop(s.issues.insert(source.id, issue.clone())),
        });
        error = issue.or(error);
    }
    set(&|s| {
        s.running = false;
        s.step = None;
        s.error = error.clone();
        s.generation += 1;
    });
}
