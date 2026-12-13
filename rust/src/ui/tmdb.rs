//! TMDB's lists narrowed to the catalog, fallback posters and the update
//! check, from `providers.dart`. Network and matching run on threads; the
//! database is touched only here on the UI thread, as opening a second
//! connection would clear the PIN unlock.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use chrono::{DateTime, Utc};
use cloud_iptv::db::Database;
use cloud_iptv::http::Ureq;
use cloud_iptv::models::CategoryKind;
use cloud_iptv::tmdb::{self, TmdbList};
use eframe::egui;

pub const KEY: &str = "tmdb_key";
const CACHE: &str = "tmdb_cache";
const CACHE_AT: &str = "tmdb_cache_at";
const MAX_AGE: chrono::Duration = chrono::Duration::hours(24);
pub const SHELF_SIZE: usize = 20;

/// One Home list: its name and the matching catalog ids, best first.
pub type Shelf = (String, CategoryKind, Vec<String>);

/// The lists fetched (to cache) when the cache was stale, and the shelves.
type Outcome = Result<(Option<String>, Vec<Shelf>), String>;
type Slot<T> = Arc<Mutex<Option<T>>>;

#[derive(Default)]
pub struct Curated {
    /// The catalog stamp and key the shelves were made for.
    made_for: Option<(String, String)>,
    /// The generation last looked at, so the stamp is read once per change.
    seen: Option<u64>,
    job: Option<Slot<Outcome>>,
    pub shelves: Vec<Shelf>,
    pub error: Option<String>,
    pub busy: bool,
}

impl Curated {
    /// Starts a fresh match when the key or the catalog changed.
    pub fn poll(&mut self, db: &Database, generation: u64, ctx: &egui::Context) {
        if let Some(job) = &self.job {
            let Some(outcome) = job.lock().unwrap().take() else { return };
            self.job = None;
            self.busy = false;
            match outcome {
                Ok((fetched, shelves)) => {
                    if let Some(json) = fetched {
                        let _ = db.save_setting(CACHE, &json);
                        let _ = db.save_setting(CACHE_AT, &Utc::now().to_rfc3339());
                    }
                    self.shelves = shelves;
                    self.error = None;
                }
                Err(e) => self.error = Some(e),
            }
        }
        // The generation also rises for guide data and favourites, which do
        // not change what matches; re-reading the catalog for those stalled Home.
        if self.seen == Some(generation) {
            return;
        }
        self.seen = Some(generation);
        let key = db.setting(KEY).ok().flatten().unwrap_or_default();
        let stamp = (db.catalog_stamp().unwrap_or_default(), key.clone());
        if self.made_for.as_ref() == Some(&stamp) {
            return;
        }
        self.made_for = Some(stamp);
        if key.is_empty() {
            self.shelves.clear();
            self.error = None;
            return;
        }
        let cached = db.setting(CACHE).ok().flatten().filter(|c| !c.is_empty());
        let fresh = db
            .setting(CACHE_AT)
            .ok()
            .flatten()
            .and_then(|at| DateTime::parse_from_rfc3339(&at).ok())
            .is_some_and(|at| Utc::now() - at.with_timezone(&Utc) < MAX_AGE);
        let catalogs = [CategoryKind::Vod, CategoryKind::Series].map(|k| db.catalog_titles(k).unwrap_or_default());
        let slot: Slot<Outcome> = Arc::new(Mutex::new(None));
        let (out, ctx) = (slot.clone(), ctx.clone());
        std::thread::spawn(move || {
            let lists = match (&cached, fresh) {
                (Some(c), true) => tmdb::decode_lists(c).map(|l| (None, l)).ok_or_else(|| "Bad cache".to_string()),
                _ => match tmdb::fetch_lists(&Ureq::default(), &key) {
                    Ok(l) => Ok((Some(tmdb::encode_lists(&l)), l)),
                    // Kept when TMDB cannot be reached.
                    Err(e) => cached.as_deref().and_then(tmdb::decode_lists).map(|l| (None, l)).ok_or(e.to_string()),
                },
            };
            let outcome = lists.map(|(fetched, lists): (Option<String>, Vec<TmdbList>)| {
                let shelves = lists
                    .into_iter()
                    .filter_map(|l| {
                        let catalog = if l.kind == CategoryKind::Series { &catalogs[1] } else { &catalogs[0] };
                        let ids: Vec<String> = tmdb::match_catalog(catalog, &l.titles).into_iter().take(SHELF_SIZE).collect();
                        (!ids.is_empty()).then_some((l.name, l.kind, ids))
                    })
                    .collect();
                (fetched, shelves)
            });
            *out.lock().unwrap() = Some(outcome);
            ctx.request_repaint();
        });
        self.job = Some(slot);
        self.busy = true;
    }

    /// After a new key, so the lists are fetched again.
    pub fn forget(&mut self, db: &Database) {
        let _ = db.save_setting(CACHE, "");
        self.made_for = None;
        self.seen = None;
    }
}

/// TMDB posters for titles without artwork. Answers are kept in settings,
/// "none" included, so each title costs one request ever; failures are not.
#[derive(Default)]
pub struct Posters {
    known: HashMap<String, Option<String>>,
    asked: HashSet<String>,
    done: Arc<Mutex<Vec<(String, Option<String>)>>>,
    in_flight: Arc<AtomicUsize>,
}

impl Posters {
    pub fn get(&mut self, db: &Database, ctx: &egui::Context, title: &str, year: Option<i32>, tv: bool) -> Option<String> {
        let searchable = tmdb::searchable_title(title);
        let cache_key = format!("art:{tv}:{}:{}", tmdb::normalize_title(&searchable), year.map(|y| y.to_string()).unwrap_or("null".into()));
        for (k, url) in std::mem::take(&mut *self.done.lock().unwrap()) {
            let _ = db.save_setting(&k, url.as_deref().unwrap_or(""));
            self.known.insert(k, url);
        }
        if let Some(url) = self.known.get(&cache_key) {
            return url.clone();
        }
        if let Ok(Some(saved)) = db.setting(&cache_key) {
            let url = (!saved.is_empty()).then_some(saved);
            self.known.insert(cache_key, url.clone());
            return url;
        }
        let key = db.setting(KEY).ok().flatten().filter(|k| !k.is_empty())?;
        // A few at once; the rest are asked on a later frame.
        if self.in_flight.load(Ordering::Relaxed) < 4 && self.asked.insert(cache_key.clone()) {
            let (done, ctx, in_flight) = (self.done.clone(), ctx.clone(), self.in_flight.clone());
            in_flight.fetch_add(1, Ordering::Relaxed);
            std::thread::spawn(move || {
                if let Ok(url) = tmdb::search_poster(&Ureq::default(), &key, &searchable, year, tv) {
                    done.lock().unwrap().push((cache_key, url));
                }
                in_flight.fetch_sub(1, Ordering::Relaxed);
                ctx.request_repaint();
            });
        }
        None
    }
}

/// The newer release on GitHub, checked once at start.
pub fn check_for_update(ctx: &egui::Context) -> Slot<String> {
    let slot: Slot<String> = Arc::new(Mutex::new(None));
    let (out, ctx) = (slot.clone(), ctx.clone());
    std::thread::spawn(move || {
        if let Some(version) = tmdb::find_update(&Ureq::default()) {
            *out.lock().unwrap() = Some(version);
            ctx.request_repaint();
        }
    });
    slot
}

/// In the system browser.
pub fn open_in_browser(url: &str) {
    #[cfg(windows)]
    let _ = std::process::Command::new("explorer").arg(url).spawn();
    #[cfg(not(windows))]
    let _ = std::process::Command::new("xdg-open").arg(url).spawn();
}
