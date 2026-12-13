//! Source syncing, ported from `lib/services/sync_service.dart`.

use std::collections::HashMap;

use chrono::{DateTime, Duration, Utc};

use crate::backend::PlaylistBackend;
use crate::db::Database;
use crate::http::Error;
use crate::models::*;
use crate::secrets::Secrets;

pub const STALE_AFTER: Duration = Duration::hours(6);

pub struct SyncService<'a> {
    pub db: &'a Database,
    pub secrets: &'a Secrets,
    pub backends: HashMap<BackendType, Box<dyn PlaylistBackend + 'a>>,
}

impl SyncService<'_> {
    /// Returns a user-safe error message, or `None` on success. The cached
    /// catalog is only replaced by a successful, non-empty result. `on_step`
    /// hears what it is doing, for the progress line.
    pub fn sync(&self, source: &Source, on_step: &mut dyn FnMut(&str)) -> Option<String> {
        let backend = &self.backends[&source.kind];
        if let Err(e) = self.fetch_catalog(backend.as_ref(), source, on_step) {
            return Some(format!("{}: {e}", source.name));
        }

        // The guide is optional: losing it must not read as a failed playlist.
        let guide = (|| -> Result<(), Error> {
            let current = self.secrets.with_password(&self.db.source(source.id)?);
            let wanted = self.db.epg_channels(source.id)?;
            if !wanted.is_empty() {
                on_step("updating the TV guide");
                self.db.save_epg(&backend.fetch_epg(&current, &wanted)?)?;
            }
            self.db.prune_epg(Utc::now() - Duration::days(1))?;
            Ok(())
        })();
        let marked = self.db.mark_synced(source.id);
        match (guide, marked) {
            (Err(e), _) => Some(format!("{}: guide not updated. {e}", source.name)),
            (Ok(()), Err(e)) => Some(format!("{}: {}", source.name, Error::from(e))),
            (Ok(()), Ok(())) => None,
        }
    }

    fn fetch_catalog(&self, backend: &dyn PlaylistBackend, source: &Source, on_step: &mut dyn FnMut(&str)) -> Result<(), Error> {
        on_step("downloading the playlist");
        let mut early_error = None;
        let mut save_live = |live: &PlaylistData| {
            on_step(&format!("saving {} live channels", live.channels.len()));
            if let Err(e) = self.db.add_live_channels(source, live) {
                early_error = Some(e);
            }
            on_step("downloading movies and series");
        };
        // Later syncs show the old catalog meanwhile, so only a first gains.
        let on_live: Option<&mut dyn FnMut(&PlaylistData)> =
            if source.last_synced_at.is_none() { Some(&mut save_live) } else { None };
        let data = backend.fetch(&self.secrets.with_password(source), on_live)?;
        if let Some(e) = early_error {
            return Err(e.into());
        }
        if let Some(data) = data {
            // Expired accounts and error pages often arrive as a valid empty list.
            if data.is_empty() {
                return Err(Error::Playlist("The playlist contains no streams".into()));
            }
            on_step(&format!(
                "saving {} channels, {} movies and {} series",
                data.channels.len(),
                data.vod.len(),
                data.series.len()
            ));
            self.db.replace_catalog(source, &data)?;
        }
        Ok(())
    }
}

pub fn is_stale(source: &Source, now: DateTime<Utc>) -> bool {
    source.last_synced_at.is_none_or(|t| now - t >= STALE_AFTER)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::fallbacks_for;
    use crate::db::{FAVORITES_CATEGORY_ID, NewSource};
    use crate::secrets::{move_logins_to_keychain, playable_urls, tests::memory};
    use crate::xtream::with_login;
    use chrono::TimeZone;
    use std::cell::{Cell, RefCell};
    use std::time::Duration as StdDuration;

    #[derive(Default)]
    struct FakeBackend<'a> {
        data: RefCell<Option<PlaylistData>>,
        error: RefCell<Option<Error>>,
        epg_error: RefCell<Option<Error>>,
        /// Handed to `on_live` before `data` returns; the stored channel
        /// count is then taken into `midway`.
        live: RefCell<Option<PlaylistData>>,
        db: Option<&'a Database>,
        midway: Cell<Option<usize>>,
        offered_live: Cell<bool>,
    }

    impl PlaylistBackend for &FakeBackend<'_> {
        fn fetch(&self, source: &Source, on_live: Option<&mut dyn FnMut(&PlaylistData)>) -> Result<Option<PlaylistData>, Error> {
            if let Some(e) = self.error.borrow().clone() {
                return Err(e);
            }
            self.offered_live.set(on_live.is_some());
            if let (Some(live), Some(on_live)) = (self.live.borrow().as_ref(), on_live) {
                on_live(live);
            }
            if let Some(db) = self.db {
                let category = format!("{}:live:g", source.id);
                self.midway.set(Some(db.channels(Some(&category), "").unwrap().len()));
            }
            Ok(self.data.borrow().as_ref().map(copy))
        }

        fn fetch_epg(&self, _: &Source, _: &[(String, String)]) -> Result<Vec<EpgProgram>, Error> {
            match self.epg_error.borrow().clone() {
                Some(e) => Err(e),
                None => Ok(Vec::new()),
            }
        }
    }

    fn copy(d: &PlaylistData) -> PlaylistData {
        PlaylistData {
            categories: d.categories.clone(),
            channels: d.channels.clone(),
            vod: d.vod.clone(),
            series: d.series.clone(),
            fallbacks: d.fallbacks.clone(),
            etag: d.etag.clone(),
            epg_url: d.epg_url.clone(),
        }
    }

    fn channel(source: i64, id: &str, tvg_id: Option<&str>) -> PlaylistChannel {
        PlaylistChannel {
            id: format!("{source}:{id}"),
            source_id: source,
            name: id.into(),
            logo_url: None,
            stream_url: format!("http://s.test/{id}.ts"),
            category_id: format!("{source}:live:g"),
            tvg_id: tvg_id.map(String::from),
            backend_type: BackendType::M3u,
            sort_order: 0,
            archive_days: 0,
        }
    }

    fn catalog(source: i64, channels: Vec<PlaylistChannel>) -> PlaylistData {
        PlaylistData {
            categories: vec![Category {
                id: format!("{source}:live:g"),
                source_id: source,
                name: "g".into(),
                kind: CategoryKind::Live,
            }],
            fallbacks: fallbacks_for(&channels, 3),
            channels,
            etag: Some("v1".into()),
            epg_url: Some("http://epg.test/g.xml".into()),
            ..Default::default()
        }
    }

    fn new_source(kind: BackendType, username: Option<&str>, password: Option<&str>) -> NewSource {
        NewSource {
            kind,
            name: "Test".into(),
            url: "http://p.test".into(),
            username: username.map(String::from),
            password: password.map(String::from),
            epg_url: None,
        }
    }

    struct World<'a> {
        db: &'a Database,
        backend: &'a FakeBackend<'a>,
        service: SyncService<'a>,
        id: i64,
    }

    impl World<'_> {
        fn source(&self) -> Source {
            self.db.source(self.id).unwrap()
        }
        fn sync(&self) -> Option<String> {
            self.service.sync(&self.source(), &mut |_| {})
        }
        fn stored(&self) -> Vec<PlaylistChannel> {
            self.db.channels(Some(&format!("{}:live:g", self.id)), "").unwrap()
        }
    }

    fn with_world(test: impl for<'a> FnOnce(World<'a>)) {
        let db = Database::open_in_memory().unwrap();
        let secrets = memory();
        let backend = FakeBackend { db: Some(&db), ..Default::default() };
        let id = db.add_source(&new_source(BackendType::M3u, None, None)).unwrap();
        let mut backends: HashMap<BackendType, Box<dyn PlaylistBackend>> = HashMap::new();
        backends.insert(BackendType::M3u, Box::new(&backend));
        let service = SyncService { db: &db, secrets: &secrets, backends };
        test(World { db: &db, backend: &backend, service, id });
    }

    #[test]
    fn sync_stores_the_catalog_and_records_etag_guide_url_and_time() {
        with_world(|w| {
            *w.backend.data.borrow_mut() = Some(catalog(w.id, vec![channel(w.id, "a", None)]));
            assert_eq!(w.sync(), None);
            assert_eq!(w.stored().len(), 1);
            let after = w.source();
            assert_eq!(after.etag.as_deref(), Some("v1"));
            assert_eq!(after.epg_url.as_deref(), Some("http://epg.test/g.xml"));
            assert!(after.last_synced_at.is_some());
        });
    }

    #[test]
    fn favourites_survive_a_resync_removed_channels_leave_the_catalog() {
        with_world(|w| {
            *w.backend.data.borrow_mut() = Some(catalog(w.id, vec![channel(w.id, "a", None), channel(w.id, "b", None)]));
            w.sync();
            w.db.set_favorite(&format!("{}:a", w.id), true).unwrap();
            *w.backend.data.borrow_mut() = Some(catalog(w.id, vec![channel(w.id, "a", None)]));
            w.sync();
            let names = |c: Vec<PlaylistChannel>| c.into_iter().map(|c| c.name).collect::<Vec<_>>();
            assert_eq!(names(w.stored()), ["a"]);
            assert_eq!(names(w.db.channels(Some(FAVORITES_CATEGORY_ID), "").unwrap()), ["a"]);
        });
    }

    #[test]
    fn a_failed_or_empty_sync_keeps_the_cached_catalog() {
        with_world(|w| {
            *w.backend.data.borrow_mut() = Some(catalog(w.id, vec![channel(w.id, "a", None)]));
            w.sync();
            *w.backend.data.borrow_mut() = Some(PlaylistData::default());
            assert!(w.sync().unwrap().contains("no streams"));
            assert_eq!(w.stored().len(), 1);
            *w.backend.error.borrow_mut() = Some(Error::Format);
            assert!(w.sync().unwrap().contains("invalid response"));
            assert_eq!(w.stored().len(), 1);
        });
    }

    #[test]
    fn an_unchanged_playlist_leaves_rows_alone_and_still_syncs() {
        with_world(|w| {
            *w.backend.data.borrow_mut() = Some(catalog(w.id, vec![channel(w.id, "a", None)]));
            w.sync();
            *w.backend.data.borrow_mut() = None;
            assert_eq!(w.sync(), None);
            assert_eq!(w.stored().len(), 1);
        });
    }

    #[test]
    fn sync_reports_each_step_for_the_progress_line() {
        with_world(|w| {
            *w.backend.data.borrow_mut() = Some(catalog(w.id, vec![channel(w.id, "a", Some("x"))]));
            let mut steps = Vec::new();
            w.service.sync(&w.source(), &mut |s| steps.push(s.to_string()));
            assert_eq!(steps, ["downloading the playlist", "saving 1 channels, 0 movies and 0 series", "updating the TV guide"]);
        });
    }

    #[test]
    fn search_ignores_the_case_of_letters_like_o_slash_and_takes_wildcards_as_typed() {
        with_world(|w| {
            let names = ["Østfold TV", "BLÅBÆR", "100% Hits", "A_B", "AxB"];
            *w.backend.data.borrow_mut() = Some(catalog(w.id, names.iter().map(|n| channel(w.id, n, None)).collect()));
            w.sync();
            let search = |t: &str| w.db.channels(None, t).unwrap().into_iter().map(|c| c.name).collect::<Vec<_>>();
            assert_eq!(search("østfold"), ["Østfold TV"]);
            assert_eq!(search("blå"), ["BLÅBÆR"]);
            assert_eq!(search("0%"), ["100% Hits"]);
            assert_eq!(search("a_b"), ["A_B"]);
        });
    }

    #[test]
    fn a_first_sync_saves_live_channels_before_the_rest_arrives() {
        with_world(|w| {
            *w.backend.live.borrow_mut() = Some(catalog(w.id, vec![channel(w.id, "a", None)]));
            *w.backend.data.borrow_mut() = Some(catalog(w.id, vec![channel(w.id, "a", None), channel(w.id, "b", None)]));
            assert_eq!(w.sync(), None);
            assert_eq!(w.backend.midway.get(), Some(1));
            assert_eq!(w.stored().len(), 2);

            // Later syncs keep showing the old catalog, so they skip the early write.
            w.sync();
            assert!(!w.backend.offered_live.get());
        });
    }

    #[test]
    fn a_guide_failure_is_reported_but_keeps_the_new_channels() {
        with_world(|w| {
            *w.backend.data.borrow_mut() = Some(catalog(w.id, vec![channel(w.id, "a", Some("x"))]));
            *w.backend.epg_error.borrow_mut() = Some(Error::Format);
            assert!(w.sync().unwrap().contains("guide not updated"));
            assert_eq!(w.stored().len(), 1);
        });
    }

    #[test]
    fn fallbacks_come_back_in_priority_order_and_go_with_their_source() {
        with_world(|w| {
            let channels = ["a", "b", "c"].map(|n| channel(w.id, n, Some("x"))).to_vec();
            *w.backend.data.borrow_mut() = Some(catalog(w.id, channels));
            w.sync();
            let id = format!("{}:a", w.id);
            assert_eq!(w.db.fallback_urls(&id).unwrap(), ["http://s.test/b.ts", "http://s.test/c.ts"]);
            w.db.set_favorite(&id, true).unwrap();
            w.db.delete_source(w.id).unwrap();
            assert!(w.db.fallback_urls(&id).unwrap().is_empty());
            assert!(w.db.favorite_ids().unwrap().is_empty());
        });
    }

    #[test]
    fn guide_lookup_returns_overlapping_programmes_in_order() {
        let db = Database::open_in_memory().unwrap();
        let base = Utc.with_ymd_and_hms(2030, 1, 1, 0, 0, 0).unwrap();
        let p = |start: i64, stop: i64| EpgProgram {
            channel_id: "x".into(),
            title: start.to_string(),
            start_time: base + Duration::hours(start),
            stop_time: base + Duration::hours(stop),
            description: None,
        };
        db.save_epg(&[p(5, 6), p(1, 3), p(3, 5), p(0, 1)]).unwrap();
        let found = db.programs("x", base + Duration::hours(2), base + Duration::hours(4)).unwrap();
        assert_eq!(found.iter().map(|e| e.title.as_str()).collect::<Vec<_>>(), ["1", "3"]);
        db.prune_epg(base + Duration::hours(4)).unwrap();
        assert_eq!(db.programs("x", base, base + Duration::days(1)).unwrap().len(), 2);
    }

    #[test]
    fn an_item_in_two_categories_shows_in_both_but_once_in_search_and_favourites() {
        with_world(|w| {
            let a = channel(w.id, "a", None);
            let other = PlaylistChannel { category_id: format!("{}:live:other", w.id), sort_order: 1, ..a.clone() };
            *w.backend.data.borrow_mut() = Some(catalog(w.id, vec![a.clone(), other]));
            w.sync();
            w.db.set_favorite(&a.id, true).unwrap();
            assert_eq!(w.stored().len(), 1);
            assert_eq!(w.db.channels(Some(&format!("{}:live:other", w.id)), "").unwrap().len(), 1);
            assert_eq!(w.db.channels(None, "a").unwrap().len(), 1);
            assert_eq!(w.db.channels(Some(FAVORITES_CATEGORY_ID), "").unwrap().len(), 1);
        });
    }

    #[test]
    fn older_database_versions_are_refused_not_damaged() {
        let path = std::env::temp_dir().join(format!("old_db_{}.sqlite", std::process::id()));
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch("CREATE TABLE sources (id INTEGER PRIMARY KEY); PRAGMA user_version = 1;").unwrap();
        drop(conn);
        assert!(Database::open(&path).is_err());
        let conn = rusqlite::Connection::open(&path).unwrap();
        assert_eq!(conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
        drop(conn);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn the_catalog_stamp_moves_with_syncs_and_category_rules_only() {
        with_world(|w| {
            let before = w.db.catalog_stamp().unwrap();
            w.db.set_favorite("x", true).unwrap();
            assert_eq!(w.db.catalog_stamp().unwrap(), before, "a favourite changes no catalog");
            w.db.set_category_rule("1:vod:g", true, false).unwrap();
            let hidden = w.db.catalog_stamp().unwrap();
            assert_ne!(hidden, before);
            w.db.mark_synced(w.id).unwrap();
            assert_ne!(w.db.catalog_stamp().unwrap(), hidden);
        });
    }

    #[test]
    fn staleness_drives_startup_sync() {
        let now = Utc.with_ymd_and_hms(2030, 1, 1, 0, 0, 0).unwrap();
        let at = |t: Option<DateTime<Utc>>| Source {
            id: 1,
            kind: BackendType::M3u,
            name: "n".into(),
            url: "u".into(),
            username: None,
            password: None,
            epg_url: None,
            etag: None,
            last_synced_at: t,
        };
        assert!(is_stale(&at(None), now));
        assert!(!is_stale(&at(Some(now - Duration::hours(1))), now));
        assert!(is_stale(&at(Some(now - Duration::hours(7))), now));
    }

    #[test]
    fn the_player_gets_stored_xtream_urls_with_the_login_filled_in() {
        let db = Database::open_in_memory().unwrap();
        let secrets = memory();
        let id = db.add_source(&new_source(BackendType::Xtream, Some("us er"), None)).unwrap();
        assert!(secrets.save_password(id, Some("p/w")));
        let urls = vec!["http://x.test/live/{user}/{pass}/1.m3u8".into(), "http://x.test/movie/{user}/{pass}/2.mp4".into()];
        assert_eq!(
            playable_urls(&db, &secrets, id, urls).unwrap(),
            ["http://x.test/live/us%20er/p%2Fw/1.m3u8", "http://x.test/movie/us%20er/p%2Fw/2.mp4"]
        );
        // M3U links carry no placeholder, and need no source lookup.
        assert_eq!(playable_urls(&db, &secrets, 999, vec!["http://m/a.ts".into()]).unwrap(), ["http://m/a.ts"]);
    }

    #[test]
    fn a_start_moves_an_old_saved_login_into_the_keychain() {
        let db = Database::open_in_memory().unwrap();
        let secrets = memory();
        let id = db.add_source(&new_source(BackendType::Xtream, Some("us er"), Some("p/w"))).unwrap();
        let live = |stream: &str| PlaylistChannel {
            stream_url: format!("http://x.test/live/us%20er/p%2Fw/{stream}.ts"),
            tvg_id: Some("same".into()),
            backend_type: BackendType::Xtream,
            ..channel(id, stream, None)
        };
        db.replace_catalog(&db.source(id).unwrap(), &catalog(id, vec![live("1"), live("2")])).unwrap();
        let episode = VodItem {
            id: format!("{id}:ep:9"),
            source_id: id,
            title: "Episode".into(),
            poster_url: None,
            stream_url: "http://x.test/series/us%20er/p%2Fw/9.mp4".into(),
            category_id: "c".into(),
            year: None,
            rating: None,
            sort_order: 0,
        };
        db.save_progress(&episode, StdDuration::from_secs(300), StdDuration::from_secs(2400)).unwrap();

        move_logins_to_keychain(&db, &secrets).unwrap();
        move_logins_to_keychain(&db, &secrets).unwrap(); // Nothing left to move.

        let moved = db.source(id).unwrap();
        assert_eq!(moved.password, None);
        assert_eq!(secrets.password(&moved).as_deref(), Some("p/w"));
        let mut urls: Vec<String> = db.channels(Some(&format!("{id}:live:g")), "").unwrap().into_iter().map(|c| c.stream_url).collect();
        urls.extend(db.fallback_urls(&format!("{id}:1")).unwrap());
        urls.extend(db.keep_watching(5).unwrap().into_iter().map(|w| w.stream_url));
        assert_eq!(urls.len(), 4);
        for url in urls {
            assert!(url.contains("/{user}/{pass}/"), "{url}");
            assert!(with_login(&url, "us er", "p/w").contains("/us%20er/p%2Fw/"));
        }
    }
}
