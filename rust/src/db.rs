//! The SQLite catalog and user data, ported from `lib/services/database.dart`.
//!
//! It opens the Flutter app's own database file (drift schema version 7), so
//! sources, favourites and history carry over. Times are Unix seconds, as
//! drift stores them. The Dart `watch*` streams are plain queries here.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use chrono::{DateTime, Utc};
use rusqlite::types::Type;
use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::models::*;
use crate::xtream::{LOGIN_PLACEHOLDER, with_login};

pub use rusqlite::Result;

pub const FAVORITES_CATEGORY_ID: &str = "__favorites__";
const UNLOCKED_RULE: &str = "__unlocked__";
const SCHEMA_VERSION: i64 = 7;

// shortcut: search shows the first 500 matches, add paging if users need more.
const SEARCH_LIMIT: i64 = 500;

/// Leaves out what sits in hidden categories, and in locked ones until the
/// PIN has been entered.
fn shown(column: &str) -> String {
    format!(
        "{column} NOT IN (SELECT category_id FROM category_rules WHERE hidden OR (locked AND NOT EXISTS \
         (SELECT 1 FROM category_rules WHERE category_id = '{UNLOCKED_RULE}')))"
    )
}

/// `column` holds the search, ignoring case. SQLite's LIKE only folds A to Z,
/// so both cases of the search are tried, and its wildcards are escaped.
fn contains_text(column: &str) -> String {
    format!(r"({column} LIKE ?1 ESCAPE '\' OR {column} LIKE ?2 ESCAPE '\')")
}

fn like_patterns(search: &str) -> (String, String) {
    let text: String = search
        .chars()
        .flat_map(|c| if matches!(c, '\\' | '%' | '_') { vec!['\\', c] } else { vec![c] })
        .collect();
    (format!("%{}%", text.to_lowercase()), format!("%{}%", text.to_uppercase()))
}

/// Search and favourites span categories, where one item has several rows.
fn unique_by_id<T>(rows: Vec<T>, id: impl Fn(&T) -> &str) -> Vec<T> {
    let mut seen = HashSet::new();
    rows.into_iter().filter(|r| seen.insert(id(r).to_string())).collect()
}

fn time(row: &Row, i: usize) -> Result<DateTime<Utc>> {
    let secs: i64 = row.get(i)?;
    DateTime::from_timestamp(secs, 0).ok_or(rusqlite::Error::InvalidColumnType(i, "time".into(), Type::Integer))
}

fn enum_at<T>(row: &Row, i: usize, parse: fn(&str) -> Option<T>) -> Result<T> {
    let name: String = row.get(i)?;
    parse(&name).ok_or(rusqlite::Error::InvalidColumnType(i, name, Type::Text))
}

fn source_row(r: &Row) -> Result<Source> {
    Ok(Source {
        id: r.get(0)?,
        kind: enum_at(r, 1, BackendType::from_name)?,
        name: r.get(2)?,
        url: r.get(3)?,
        username: r.get(4)?,
        password: r.get(5)?,
        epg_url: r.get(6)?,
        etag: r.get(7)?,
        last_synced_at: r.get::<_, Option<i64>>(8)?.and_then(|s| DateTime::from_timestamp(s, 0)),
    })
}

fn category_row(r: &Row) -> Result<Category> {
    Ok(Category { id: r.get(0)?, source_id: r.get(1)?, name: r.get(2)?, kind: enum_at(r, 3, CategoryKind::from_name)? })
}

fn channel_row(r: &Row) -> Result<PlaylistChannel> {
    Ok(PlaylistChannel {
        id: r.get(0)?,
        source_id: r.get(1)?,
        name: r.get(2)?,
        logo_url: r.get(3)?,
        stream_url: r.get(4)?,
        category_id: r.get(5)?,
        tvg_id: r.get(6)?,
        backend_type: enum_at(r, 7, BackendType::from_name)?,
        sort_order: r.get(8)?,
        archive_days: r.get(9)?,
    })
}

fn vod_row(r: &Row) -> Result<VodItem> {
    Ok(VodItem {
        id: r.get(0)?,
        source_id: r.get(1)?,
        title: r.get(2)?,
        poster_url: r.get(3)?,
        stream_url: r.get(4)?,
        category_id: r.get(5)?,
        year: r.get(6)?,
        rating: r.get(7)?,
        sort_order: r.get(8)?,
    })
}

fn series_row(r: &Row) -> Result<SeriesItem> {
    Ok(SeriesItem {
        id: r.get(0)?,
        source_id: r.get(1)?,
        title: r.get(2)?,
        poster_url: r.get(3)?,
        category_id: r.get(4)?,
        year: r.get(5)?,
        rating: r.get(6)?,
        sort_order: r.get(7)?,
        director: r.get(8)?,
        genre: r.get(9)?,
    })
}

fn program_row(r: &Row) -> Result<EpgProgram> {
    Ok(EpgProgram {
        channel_id: r.get(0)?,
        title: r.get(1)?,
        start_time: time(r, 2)?,
        stop_time: time(r, 3)?,
        description: r.get(4)?,
    })
}

/// A source as the user enters it; the rest arrives with a sync.
pub struct NewSource {
    pub kind: BackendType,
    pub name: String,
    pub url: String,
    pub username: Option<String>,
    pub password: Option<String>,
    pub epg_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CategoryRule {
    pub category_id: String,
    pub hidden: bool,
    pub locked: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Reminder {
    pub channel_id: String,
    pub title: String,
    pub start_time: DateTime<Utc>,
}

/// Where a movie or episode was left. A snapshot, because episodes are not
/// stored in the catalog.
#[derive(Debug, Clone, PartialEq)]
pub struct WatchProgress {
    pub item_id: String,
    pub source_id: i64,
    pub title: String,
    pub poster_url: Option<String>,
    pub stream_url: String,
    pub category_id: Option<String>,
    pub position: Duration,
    pub duration: Duration,
    pub updated_at: DateTime<Utc>,
}

/// Unique items per source. `guide` counts channels that have programmes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceStats {
    pub live: i64,
    pub movies: i64,
    pub series: i64,
    pub guide: i64,
}

pub struct Database(Connection);

impl Database {
    /// Where the Flutter app keeps its data, so both share one database.
    pub fn app_support_dir() -> Option<PathBuf> {
        if cfg!(windows) {
            Some(PathBuf::from(std::env::var_os("APPDATA")?).join("com.cloudiptv").join("Cloud IPTV"))
        } else {
            let data = std::env::var_os("XDG_DATA_HOME")
                .map(PathBuf::from)
                .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".local/share")))?;
            Some(data.join("com.cloudiptv.cloud_iptv"))
        }
    }

    pub fn open(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        Self::init(Connection::open(path)?)
    }

    pub fn open_in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Self> {
        let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        match version {
            0 => conn.execute_batch(SCHEMA)?,
            SCHEMA_VERSION => {}
            // shortcut: older drift schemas are not migrated here. Open them once
            // with the Flutter app 1.0.5, which upgrades them to version 7.
            _ => {
                return Err(rusqlite::Error::InvalidParameterName(format!(
                    "database schema version {version} is not supported, expected {SCHEMA_VERSION}"
                )));
            }
        }
        let db = Self(conn);
        // A PIN unlock lasts until the app closes.
        db.set_unlocked(false)?;
        Ok(db)
    }

    // Sources

    pub fn all_sources(&self) -> Result<Vec<Source>> {
        self.0.prepare_cached("SELECT * FROM sources")?.query_map([], source_row)?.collect()
    }

    pub fn source(&self, id: i64) -> Result<Source> {
        self.0.query_row("SELECT * FROM sources WHERE id = ?1", [id], source_row)
    }

    pub fn add_source(&self, s: &NewSource) -> Result<i64> {
        self.0.execute(
            "INSERT INTO sources (type, name, url, username, password, epg_url) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![s.kind.name(), s.name, s.url, s.username, s.password, s.epg_url],
        )?;
        Ok(self.0.last_insert_rowid())
    }

    /// Writes what the user can edit: name, address, login and guide URL.
    pub fn update_source(&self, s: &Source) -> Result<()> {
        self.0.execute(
            "UPDATE sources SET name = ?2, url = ?3, username = ?4, password = ?5, epg_url = ?6 WHERE id = ?1",
            params![s.id, s.name, s.url, s.username, s.password, s.epg_url],
        )?;
        Ok(())
    }

    /// An old ETag means nothing to a new server, so a connection change must
    /// force a full refresh.
    pub fn forget_sync(&self, id: i64) -> Result<()> {
        self.0.execute("UPDATE sources SET etag = NULL, last_synced_at = NULL WHERE id = ?1", [id])?;
        Ok(())
    }

    pub fn delete_source(&self, id: i64) -> Result<()> {
        let tx = self.0.unchecked_transaction()?;
        self.delete_catalog(id)?;
        let prefix = format!("{id}:%");
        for table in ["favorites WHERE channel_id", "favorite_titles WHERE item_id",
            "category_rules WHERE category_id", "reminders WHERE channel_id", "recent_channels WHERE channel_id"]
        {
            tx.execute(&format!("DELETE FROM {table} LIKE ?1"), [&prefix])?;
        }
        tx.execute("DELETE FROM watch_progress WHERE source_id = ?1", [id])?;
        tx.execute("DELETE FROM sources WHERE id = ?1", [id])?;
        tx.commit()
    }

    fn delete_catalog(&self, id: i64) -> Result<()> {
        self.0.execute("DELETE FROM stream_fallbacks WHERE channel_id LIKE ?1", [format!("{id}:%")])?;
        for table in ["categories", "channels", "vod_items", "series_items"] {
            self.0.execute(&format!("DELETE FROM {table} WHERE source_id = ?1"), [id])?;
        }
        Ok(())
    }

    fn exists(&self, source_id: i64) -> Result<bool> {
        self.0.query_row("SELECT EXISTS (SELECT 1 FROM sources WHERE id = ?1)", [source_id], |r| r.get(0))
    }

    /// Atomic, so a failure part-way keeps the previous catalog.
    pub fn replace_catalog(&self, source: &Source, data: &PlaylistData) -> Result<()> {
        let tx = self.0.unchecked_transaction()?;
        // Removed while this sync ran: rows without a source can never go.
        if !self.exists(source.id)? {
            return Ok(());
        }
        self.delete_catalog(source.id)?;
        self.insert_catalog(data)?;
        tx.execute(
            "UPDATE sources SET etag = ?2, epg_url = ?3 WHERE id = ?1",
            params![source.id, data.etag, source.epg_url.as_ref().or(data.epg_url.as_ref())],
        )?;
        tx.commit()
    }

    /// Live channels ahead of the rest of a first sync, so the list fills
    /// sooner. [`Self::replace_catalog`] then writes the whole catalog as usual.
    pub fn add_live_channels(&self, source: &Source, live: &PlaylistData) -> Result<()> {
        let tx = self.0.unchecked_transaction()?;
        if self.exists(source.id)? {
            self.insert_catalog(live)?;
        }
        tx.commit()
    }

    fn insert_catalog(&self, d: &PlaylistData) -> Result<()> {
        let mut s = self.0.prepare_cached("INSERT OR REPLACE INTO categories VALUES (?1, ?2, ?3, ?4)")?;
        for c in &d.categories {
            s.execute(params![c.id, c.source_id, c.name, c.kind.name()])?;
        }
        let mut s = self.0.prepare_cached("INSERT OR REPLACE INTO channels VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)")?;
        for c in &d.channels {
            s.execute(params![c.id, c.source_id, c.name, c.logo_url, c.stream_url, c.category_id, c.tvg_id,
                c.backend_type.name(), c.sort_order, c.archive_days])?;
        }
        let mut s = self.0.prepare_cached("INSERT OR REPLACE INTO vod_items VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)")?;
        for v in &d.vod {
            s.execute(params![v.id, v.source_id, v.title, v.poster_url, v.stream_url, v.category_id, v.year,
                v.rating, v.sort_order])?;
        }
        let mut s = self.0.prepare_cached("INSERT OR REPLACE INTO series_items VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)")?;
        for v in &d.series {
            s.execute(params![v.id, v.source_id, v.title, v.poster_url, v.category_id, v.year, v.rating,
                v.sort_order, v.director, v.genre])?;
        }
        let mut s = self.0.prepare_cached("INSERT OR REPLACE INTO stream_fallbacks VALUES (?1, ?2, ?3)")?;
        for f in &d.fallbacks {
            s.execute(params![f.channel_id, f.url, f.priority])?;
        }
        Ok(())
    }

    /// Swaps `password` and the username in stored stream URLs for
    /// [`LOGIN_PLACEHOLDER`], and clears the password column.
    pub fn forget_login(&self, source: &Source, password: &str) -> Result<()> {
        let tx = self.0.unchecked_transaction()?;
        if source.kind == BackendType::Xtream {
            let placeholder = format!("/{LOGIN_PLACEHOLDER}/");
            let login = with_login(&placeholder, source.username.as_deref().unwrap_or(""), password);
            for (table, column, filter) in [
                ("channels", "stream_url", "source_id = ?3"),
                ("vod_items", "stream_url", "source_id = ?3"),
                ("watch_progress", "stream_url", "source_id = ?3"),
                ("stream_fallbacks", "url", "channel_id LIKE ?3 || ':%'"),
            ] {
                tx.execute(
                    &format!("UPDATE {table} SET {column} = REPLACE({column}, ?1, ?2) WHERE {filter}"),
                    params![login, placeholder, source.id],
                )?;
            }
        }
        tx.execute("UPDATE sources SET password = NULL WHERE id = ?1", [source.id])?;
        tx.commit()
    }

    pub fn mark_synced(&self, id: i64) -> Result<()> {
        self.0.execute("UPDATE sources SET last_synced_at = ?2 WHERE id = ?1", [id, Utc::now().timestamp()])?;
        Ok(())
    }

    // Browsing

    /// Only categories with something in them: providers list plenty of empty
    /// ones, and one could otherwise open as the default.
    pub fn categories(&self, kind: CategoryKind) -> Result<Vec<Category>> {
        let table = match kind {
            CategoryKind::Live => "channels",
            CategoryKind::Vod => "vod_items",
            CategoryKind::Series => "series_items",
        };
        let sql = format!(
            "SELECT * FROM categories WHERE kind = ?1 AND id IN (SELECT category_id FROM {table}) AND {} ORDER BY name",
            shown("id")
        );
        self.0.prepare_cached(&sql)?.query_map([kind.name()], category_row)?.collect()
    }

    /// Rows of `table`: a category's, the shown favourites by name, or up to
    /// 500 shown search matches.
    fn browse<T>(
        &self,
        table: &str,
        name: &str,
        favorites: &str,
        category_id: Option<&str>,
        search: &str,
        map: fn(&Row) -> Result<T>,
        id: fn(&T) -> &str,
    ) -> Result<Vec<T>> {
        let rows: Result<Vec<T>> = if category_id == Some(FAVORITES_CATEGORY_ID) && search.is_empty() {
            let sql = format!("SELECT t.* FROM {table} t JOIN {favorites} AND {} ORDER BY t.{name}", shown("t.category_id"));
            self.0.prepare_cached(&sql)?.query_map([], map)?.collect()
        } else if !search.is_empty() {
            let sql = format!(
                "SELECT * FROM {table} WHERE {} AND {} ORDER BY sort_order LIMIT {SEARCH_LIMIT}",
                contains_text(name),
                shown("category_id")
            );
            let (lower, upper) = like_patterns(search);
            self.0.prepare_cached(&sql)?.query_map([lower, upper], map)?.collect()
        } else {
            let sql = format!("SELECT * FROM {table} WHERE category_id = ?1 ORDER BY sort_order");
            self.0.prepare_cached(&sql)?.query_map([category_id], map)?.collect()
        };
        Ok(unique_by_id(rows?, id))
    }

    // shortcut: a category loads whole, add paging if a provider ships one
    // group with 100k+ entries.
    pub fn channels(&self, category_id: Option<&str>, search: &str) -> Result<Vec<PlaylistChannel>> {
        self.browse("channels", "name", "favorites f ON f.channel_id = t.id", category_id, search, channel_row, |c| &c.id)
    }

    pub fn vod(&self, category_id: Option<&str>, search: &str) -> Result<Vec<VodItem>> {
        let join = "favorite_titles f ON f.item_id = t.id AND f.kind = 'vod'";
        self.browse("vod_items", "title", join, category_id, search, vod_row, |v| &v.id)
    }

    pub fn series(&self, category_id: Option<&str>, search: &str) -> Result<Vec<SeriesItem>> {
        let join = "favorite_titles f ON f.item_id = t.id AND f.kind = 'series'";
        self.browse("series_items", "title", join, category_id, search, series_row, |s| &s.id)
    }

    /// Live channels per category id.
    pub fn category_counts(&self) -> Result<HashMap<String, i64>> {
        self.0
            .prepare_cached("SELECT category_id, COUNT(id) FROM channels GROUP BY category_id")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect()
    }

    pub fn source_stats(&self, source_id: i64) -> Result<SourceStats> {
        self.0.query_row(
            "SELECT
               (SELECT COUNT(DISTINCT id) FROM channels WHERE source_id = ?1),
               (SELECT COUNT(DISTINCT id) FROM vod_items WHERE source_id = ?1),
               (SELECT COUNT(DISTINCT id) FROM series_items WHERE source_id = ?1),
               (SELECT COUNT(DISTINCT tvg_id) FROM channels WHERE source_id = ?1
                 AND tvg_id IN (SELECT channel_id FROM epg_programs))",
            [source_id],
            |r| Ok(SourceStats { live: r.get(0)?, movies: r.get(1)?, series: r.get(2)?, guide: r.get(3)? }),
        )
    }

    // Category rules

    /// Every category, whatever its rules, for managing them.
    pub fn all_categories(&self) -> Result<Vec<Category>> {
        self.0.prepare_cached("SELECT * FROM categories ORDER BY kind, name")?.query_map([], category_row)?.collect()
    }

    pub fn category_rules(&self) -> Result<HashMap<String, CategoryRule>> {
        self.0
            .prepare_cached("SELECT * FROM category_rules")?
            .query_map([], |r| {
                Ok((r.get(0)?, CategoryRule { category_id: r.get(0)?, hidden: r.get(1)?, locked: r.get(2)? }))
            })?
            .collect()
    }

    pub fn set_category_rule(&self, category_id: &str, hidden: bool, locked: bool) -> Result<()> {
        self.0.execute("INSERT OR REPLACE INTO category_rules VALUES (?1, ?2, ?3)", params![category_id, hidden, locked])?;
        Ok(())
    }

    /// Without a PIN, a lock could never be opened again.
    pub fn clear_locks(&self) -> Result<()> {
        self.0.execute("UPDATE category_rules SET locked = 0", [])?;
        Ok(())
    }

    pub fn set_unlocked(&self, unlocked: bool) -> Result<()> {
        if unlocked {
            self.set_category_rule(UNLOCKED_RULE, false, false)
        } else {
            self.0.execute("DELETE FROM category_rules WHERE category_id = ?1", [UNLOCKED_RULE])?;
            Ok(())
        }
    }

    pub fn unlocked(&self) -> Result<bool> {
        self.0.query_row("SELECT EXISTS (SELECT 1 FROM category_rules WHERE category_id = ?1)", [UNLOCKED_RULE], |r| r.get(0))
    }

    // Favourite movies and series

    pub fn favorite_titles(&self, kind: CategoryKind) -> Result<HashSet<String>> {
        self.0.prepare_cached("SELECT item_id FROM favorite_titles WHERE kind = ?1")?.query_map([kind.name()], |r| r.get(0))?.collect()
    }

    pub fn set_favorite_title(&self, item_id: &str, kind: CategoryKind, favorite: bool) -> Result<()> {
        let sql = if favorite {
            "INSERT OR REPLACE INTO favorite_titles VALUES (?1, ?2)"
        } else {
            "DELETE FROM favorite_titles WHERE item_id = ?1 AND kind = ?2"
        };
        self.0.execute(sql, [item_id, kind.name()])?;
        Ok(())
    }

    // Reminders

    pub fn reminders(&self) -> Result<Vec<Reminder>> {
        self.0.prepare_cached("SELECT * FROM reminders")?.query_map([], reminder_row)?.collect()
    }

    pub fn add_reminder(&self, channel_id: &str, program: &EpgProgram) -> Result<()> {
        self.0.execute(
            "INSERT OR REPLACE INTO reminders VALUES (?1, ?2, ?3)",
            params![channel_id, program.title, program.start_time.timestamp()],
        )?;
        Ok(())
    }

    pub fn remove_reminder(&self, channel_id: &str, start_time: DateTime<Utc>) -> Result<()> {
        self.0.execute("DELETE FROM reminders WHERE channel_id = ?1 AND start_time = ?2", params![channel_id, start_time.timestamp()])?;
        Ok(())
    }

    /// Takes the reminders starting by `until`, so each fires only once.
    pub fn take_due_reminders(&self, until: DateTime<Utc>) -> Result<Vec<Reminder>> {
        let tx = self.0.unchecked_transaction()?;
        let due: Vec<Reminder> = tx
            .prepare_cached("SELECT * FROM reminders WHERE start_time <= ?1")?
            .query_map([until.timestamp()], reminder_row)?
            .collect::<Result<_>>()?;
        tx.execute("DELETE FROM reminders WHERE start_time <= ?1", [until.timestamp()])?;
        tx.commit()?;
        Ok(due)
    }

    pub fn channel_by_id(&self, id: &str) -> Result<Option<PlaylistChannel>> {
        self.0.query_row("SELECT * FROM channels WHERE id = ?1 LIMIT 1", [id], channel_row).optional()
    }

    // Watch history

    pub fn save_progress(&self, item: &VodItem, position: Duration, duration: Duration) -> Result<()> {
        self.0.execute(
            "INSERT OR REPLACE INTO watch_progress
               (item_id, source_id, title, poster_url, stream_url, category_id, position_ms, duration_ms, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![item.id, item.source_id, item.title, item.poster_url, item.stream_url, item.category_id,
                position.as_millis() as i64, duration.as_millis() as i64, Utc::now().timestamp()],
        )?;
        Ok(())
    }

    pub fn clear_progress(&self, item_id: &str) -> Result<()> {
        self.0.execute("DELETE FROM watch_progress WHERE item_id = ?1", [item_id])?;
        Ok(())
    }

    pub fn progress(&self, item_id: &str) -> Result<Option<Duration>> {
        self.0
            .query_row("SELECT position_ms FROM watch_progress WHERE item_id = ?1", [item_id], |r| r.get::<_, i64>(0))
            .optional()
            .map(|ms| ms.map(|ms| Duration::from_millis(ms.max(0) as u64)))
    }

    /// Episodes saved before version 5 have no category until watched again.
    pub fn keep_watching(&self, limit: i64) -> Result<Vec<WatchProgress>> {
        let sql = format!(
            "SELECT * FROM watch_progress WHERE category_id IS NULL OR {} ORDER BY updated_at DESC LIMIT ?1",
            shown("category_id")
        );
        self.0
            .prepare_cached(&sql)?
            .query_map([limit], |r| {
                Ok(WatchProgress {
                    item_id: r.get(0)?,
                    source_id: r.get(1)?,
                    title: r.get(2)?,
                    poster_url: r.get(3)?,
                    stream_url: r.get(4)?,
                    position: Duration::from_millis(r.get::<_, i64>(5)?.max(0) as u64),
                    duration: Duration::from_millis(r.get::<_, i64>(6)?.max(0) as u64),
                    updated_at: time(r, 7)?,
                    category_id: r.get(8)?,
                })
            })?
            .collect()
    }

    pub fn mark_channel_watched(&self, channel_id: &str) -> Result<()> {
        self.0.execute("INSERT OR REPLACE INTO recent_channels VALUES (?1, ?2)", params![channel_id, Utc::now().timestamp()])?;
        Ok(())
    }

    pub fn recent_channels(&self, limit: usize) -> Result<Vec<PlaylistChannel>> {
        let sql = format!(
            "SELECT c.* FROM channels c JOIN recent_channels r ON r.channel_id = c.id WHERE {} \
             ORDER BY r.watched_at DESC LIMIT ?1",
            shown("c.category_id")
        );
        let rows = self.0.prepare_cached(&sql)?.query_map([limit as i64 * 4], channel_row)?.collect::<Result<_>>()?;
        Ok(unique_by_id(rows, |c| &c.id).into_iter().take(limit).collect())
    }

    // Recommendations

    /// In the order of `ids`.
    pub fn vod_by_ids(&self, ids: &[String]) -> Result<Vec<VodItem>> {
        self.by_ids("vod_items", ids, vod_row, |v| &v.id)
    }

    /// In the order of `ids`.
    pub fn series_by_ids(&self, ids: &[String]) -> Result<Vec<SeriesItem>> {
        self.by_ids("series_items", ids, series_row, |s| &s.id)
    }

    fn by_ids<T>(&self, table: &str, ids: &[String], map: fn(&Row) -> Result<T>, id: fn(&T) -> &str) -> Result<Vec<T>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let marks = vec!["?"; ids.len()].join(", ");
        let rows: Vec<T> = self
            .0
            .prepare(&format!("SELECT * FROM {table} WHERE id IN ({marks})"))?
            .query_map(rusqlite::params_from_iter(ids), map)?
            .collect::<Result<_>>()?;
        let mut by_id: HashMap<String, T> = rows.into_iter().map(|r| (id(&r).to_string(), r)).collect();
        Ok(ids.iter().filter_map(|i| by_id.remove(i)).collect())
    }

    // shortcut: ranks by favourites, the guide and provider ratings only, as
    // nothing records what was watched. Use watch history once that exists.

    /// Favourites, then what is on air now, then the rest of the lineup.
    pub fn recommended_channels(&self, now: DateTime<Utc>, limit: usize) -> Result<Vec<PlaylistChannel>> {
        // Rows repeat per category, so fetch extra to still fill `limit`.
        let rows = limit as i64 * 4;
        let shown = shown("c.category_id");
        let queries = [
            format!("SELECT c.* FROM channels c JOIN favorites f ON f.channel_id = c.id WHERE {shown} ORDER BY c.name LIMIT ?1"),
            format!(
                "SELECT c.* FROM channels c WHERE COALESCE(c.tvg_id, c.id) IN (SELECT channel_id FROM epg_programs \
                 WHERE start_time <= ?2 AND stop_time > ?2) AND {shown} ORDER BY c.sort_order LIMIT ?1"
            ),
            format!("SELECT c.* FROM channels c WHERE {shown} ORDER BY c.sort_order LIMIT ?1"),
        ];
        let mut picks = Vec::new();
        for sql in &queries {
            let mut statement = self.0.prepare_cached(sql)?;
            let result = if sql.contains("?2") {
                statement.query_map(params![rows, now.timestamp()], channel_row)?.collect::<Result<Vec<_>>>()
            } else {
                statement.query_map([rows], channel_row)?.collect()
            };
            picks.extend(result?);
        }
        Ok(unique_by_id(picks, |c| &c.id).into_iter().take(limit).collect())
    }

    /// Id, title and year of every shown movie or series, for TMDB matching.
    pub fn catalog_titles(&self, kind: CategoryKind) -> Result<Vec<crate::tmdb::CatalogTitle>> {
        let table = if kind == CategoryKind::Series { "series_items" } else { "vod_items" };
        let sql = format!("SELECT id, title, year FROM {table} WHERE {}", shown("category_id"));
        self.0
            .prepare_cached(&sql)?
            .query_map([], |r| Ok(crate::tmdb::CatalogTitle { id: r.get(0)?, title: r.get(1)?, year: r.get(2)? }))?
            .collect()
    }

    pub fn top_vod(&self, limit: usize) -> Result<Vec<VodItem>> {
        self.top("vod_items", limit, vod_row, |v| &v.id)
    }

    pub fn top_series(&self, limit: usize) -> Result<Vec<SeriesItem>> {
        self.top("series_items", limit, series_row, |s| &s.id)
    }

    fn top<T>(&self, table: &str, limit: usize, map: fn(&Row) -> Result<T>, id: fn(&T) -> &str) -> Result<Vec<T>> {
        let sql = format!(
            "SELECT * FROM {table} WHERE {} ORDER BY rating DESC, year DESC, sort_order LIMIT ?1",
            shown("category_id")
        );
        let rows = self.0.prepare_cached(&sql)?.query_map([limit as i64 * 4], map)?.collect::<Result<_>>()?;
        Ok(unique_by_id(rows, id).into_iter().take(limit).collect())
    }

    // Favourites

    pub fn favorite_ids(&self) -> Result<HashSet<String>> {
        self.0.prepare_cached("SELECT channel_id FROM favorites")?.query_map([], |r| r.get(0))?.collect()
    }

    pub fn set_favorite(&self, channel_id: &str, favorite: bool) -> Result<()> {
        let sql = if favorite {
            "INSERT OR REPLACE INTO favorites VALUES (?1)"
        } else {
            "DELETE FROM favorites WHERE channel_id = ?1"
        };
        self.0.execute(sql, [channel_id])?;
        Ok(())
    }

    // Failover

    pub fn fallback_urls(&self, channel_id: &str) -> Result<Vec<String>> {
        self.0
            .prepare_cached("SELECT url FROM stream_fallbacks WHERE channel_id = ?1 ORDER BY priority")?
            .query_map([channel_id], |r| r.get(0))?
            .collect()
    }

    // EPG

    /// Each tvg-id of a source, paired with one channel carrying it.
    pub fn epg_channels(&self, source_id: i64) -> Result<Vec<(String, String)>> {
        let rows: Vec<(String, String)> = self
            .0
            .prepare_cached("SELECT tvg_id, id FROM channels WHERE source_id = ?1 AND tvg_id IS NOT NULL")?
            .query_map([source_id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_>>()?;
        // The last channel per tvg-id wins, as in the Dart map literal.
        let mut index: HashMap<String, usize> = HashMap::new();
        let mut out: Vec<(String, String)> = Vec::new();
        for (tvg, id) in rows {
            match index.get(&tvg) {
                Some(&i) => out[i].1 = id,
                None => {
                    index.insert(tvg.clone(), out.len());
                    out.push((tvg, id));
                }
            }
        }
        Ok(out)
    }

    /// Replaces what each channel had over the span `programs` covers, or a
    /// programme moved to a new time would also stay at its old one.
    pub fn save_epg(&self, programs: &[EpgProgram]) -> Result<()> {
        let mut spans: HashMap<&str, (i64, i64)> = HashMap::new();
        for p in programs {
            let t = p.start_time.timestamp();
            let span = spans.entry(&p.channel_id).or_insert((t, t));
            *span = (span.0.min(t), span.1.max(t));
        }
        let tx = self.0.unchecked_transaction()?;
        for (channel, (first, last)) in spans {
            tx.execute(
                "DELETE FROM epg_programs WHERE channel_id = ?1 AND start_time BETWEEN ?2 AND ?3",
                params![channel, first, last],
            )?;
        }
        let mut insert = tx.prepare_cached("INSERT OR REPLACE INTO epg_programs VALUES (?1, ?2, ?3, ?4, ?5)")?;
        for p in programs {
            insert.execute(params![p.channel_id, p.title, p.start_time.timestamp(), p.stop_time.timestamp(), p.description])?;
        }
        drop(insert);
        tx.commit()
    }

    pub fn prune_epg(&self, before: DateTime<Utc>) -> Result<()> {
        self.0.execute("DELETE FROM epg_programs WHERE stop_time < ?1", [before.timestamp()])?;
        Ok(())
    }

    pub fn programs(&self, key: &str, from: DateTime<Utc>, to: DateTime<Utc>) -> Result<Vec<EpgProgram>> {
        self.0
            .prepare_cached(
                "SELECT * FROM epg_programs WHERE channel_id = ?1 AND start_time < ?3 AND stop_time > ?2 ORDER BY start_time",
            )?
            .query_map(params![key, from.timestamp(), to.timestamp()], program_row)?
            .collect()
    }

    // Settings

    pub fn setting(&self, key: &str) -> Result<Option<String>> {
        self.0.query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| r.get(0)).optional()
    }

    pub fn delete_setting(&self, key: &str) -> Result<()> {
        self.0.execute("DELETE FROM settings WHERE key = ?1", [key])?;
        Ok(())
    }

    pub fn save_setting(&self, key: &str, value: &str) -> Result<()> {
        self.0.execute("INSERT OR REPLACE INTO settings VALUES (?1, ?2)", [key, value])?;
        Ok(())
    }

    // TMDB details. `catalogTitles` and `libraryTitles` come with the TMDB port.

    pub fn title_details(&self) -> Result<HashMap<String, TitleDetail>> {
        self.0
            .prepare_cached("SELECT * FROM title_details")?
            .query_map([], |r| {
                Ok((r.get(0)?, TitleDetail { key: r.get(0)?, language: r.get(1)?, studios: r.get(2)?, age_limit: r.get(3)? }))
            })?
            .collect()
    }

    pub fn save_title_details(&self, details: &[TitleDetail]) -> Result<()> {
        let tx = self.0.unchecked_transaction()?;
        let mut insert = tx.prepare_cached("INSERT OR REPLACE INTO title_details VALUES (?1, ?2, ?3, ?4)")?;
        for d in details {
            insert.execute(params![d.key, d.language, d.studios, d.age_limit])?;
        }
        drop(insert);
        tx.commit()
    }
}

fn reminder_row(r: &Row) -> Result<Reminder> {
    Ok(Reminder { channel_id: r.get(0)?, title: r.get(1)?, start_time: time(r, 2)? })
}

/// Drift's schema version 7, statement for statement.
const SCHEMA: &str = r#"
CREATE TABLE "sources" ("id" INTEGER NOT NULL PRIMARY KEY AUTOINCREMENT, "type" TEXT NOT NULL, "name" TEXT NOT NULL, "url" TEXT NOT NULL, "username" TEXT NULL, "password" TEXT NULL, "epg_url" TEXT NULL, "etag" TEXT NULL, "last_synced_at" INTEGER NULL);
CREATE TABLE "categories" ("id" TEXT NOT NULL, "source_id" INTEGER NOT NULL, "name" TEXT NOT NULL, "kind" TEXT NOT NULL, PRIMARY KEY ("id"));
CREATE TABLE "channels" ("id" TEXT NOT NULL, "source_id" INTEGER NOT NULL, "name" TEXT NOT NULL, "logo_url" TEXT NULL, "stream_url" TEXT NOT NULL, "category_id" TEXT NOT NULL, "tvg_id" TEXT NULL, "backend_type" TEXT NOT NULL, "sort_order" INTEGER NOT NULL, "archive_days" INTEGER NOT NULL DEFAULT 0, PRIMARY KEY ("id", "category_id"));
CREATE TABLE "vod_items" ("id" TEXT NOT NULL, "source_id" INTEGER NOT NULL, "title" TEXT NOT NULL, "poster_url" TEXT NULL, "stream_url" TEXT NOT NULL, "category_id" TEXT NOT NULL, "year" INTEGER NULL, "rating" REAL NULL, "sort_order" INTEGER NOT NULL, PRIMARY KEY ("id", "category_id"));
CREATE TABLE "series_items" ("id" TEXT NOT NULL, "source_id" INTEGER NOT NULL, "title" TEXT NOT NULL, "poster_url" TEXT NULL, "category_id" TEXT NOT NULL, "year" INTEGER NULL, "rating" REAL NULL, "sort_order" INTEGER NOT NULL, "director" TEXT NULL, "genre" TEXT NULL, PRIMARY KEY ("id", "category_id"));
CREATE TABLE "epg_programs" ("channel_id" TEXT NOT NULL, "title" TEXT NOT NULL, "start_time" INTEGER NOT NULL, "stop_time" INTEGER NOT NULL, "description" TEXT NULL, PRIMARY KEY ("channel_id", "start_time"));
CREATE TABLE "stream_fallbacks" ("channel_id" TEXT NOT NULL, "url" TEXT NOT NULL, "priority" INTEGER NOT NULL, PRIMARY KEY ("channel_id", "url"));
CREATE TABLE "favorites" ("channel_id" TEXT NOT NULL, PRIMARY KEY ("channel_id"));
CREATE TABLE "settings" ("key" TEXT NOT NULL, "value" TEXT NOT NULL, PRIMARY KEY ("key"));
CREATE TABLE "watch_progress" ("item_id" TEXT NOT NULL, "source_id" INTEGER NOT NULL, "title" TEXT NOT NULL, "poster_url" TEXT NULL, "stream_url" TEXT NOT NULL, "position_ms" INTEGER NOT NULL, "duration_ms" INTEGER NOT NULL, "updated_at" INTEGER NOT NULL, "category_id" TEXT NULL, PRIMARY KEY ("item_id"));
CREATE TABLE "recent_channels" ("channel_id" TEXT NOT NULL, "watched_at" INTEGER NOT NULL, PRIMARY KEY ("channel_id"));
CREATE TABLE "favorite_titles" ("item_id" TEXT NOT NULL, "kind" TEXT NOT NULL, PRIMARY KEY ("item_id", "kind"));
CREATE TABLE "category_rules" ("category_id" TEXT NOT NULL, "hidden" INTEGER NOT NULL DEFAULT 0 CHECK ("hidden" IN (0, 1)), "locked" INTEGER NOT NULL DEFAULT 0 CHECK ("locked" IN (0, 1)), PRIMARY KEY ("category_id"));
CREATE TABLE "reminders" ("channel_id" TEXT NOT NULL, "title" TEXT NOT NULL, "start_time" INTEGER NOT NULL, PRIMARY KEY ("channel_id", "start_time"));
CREATE TABLE "title_details" ("key" TEXT NOT NULL, "language" TEXT NULL, "studios" TEXT NULL, "age_limit" INTEGER NULL, PRIMARY KEY ("key"));
CREATE INDEX categories_kind ON categories (kind);
CREATE INDEX channels_category ON channels (category_id, sort_order);
CREATE INDEX channels_source ON channels (source_id);
CREATE INDEX vod_category ON vod_items (category_id, sort_order);
CREATE INDEX vod_source ON vod_items (source_id);
CREATE INDEX series_category ON series_items (category_id, sort_order);
CREATE INDEX series_source ON series_items (source_id);
PRAGMA user_version = 7;
"#;
