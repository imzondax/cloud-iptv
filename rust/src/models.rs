//! Entities shared by every backend. Only the ones the ported code uses so far.

use chrono::{DateTime, Utc};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BackendType {
    M3u,
    Xtream,
}

impl BackendType {
    /// As stored in the database.
    pub fn name(self) -> &'static str {
        match self {
            Self::M3u => "m3u",
            Self::Xtream => "xtream",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        [Self::M3u, Self::Xtream].into_iter().find(|t| t.name() == name)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CategoryKind {
    Live,
    Vod,
    Series,
}

impl CategoryKind {
    /// Matches Dart's `kind.name`, which is part of stored category ids.
    pub fn name(self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::Vod => "vod",
            Self::Series => "series",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        [Self::Live, Self::Vod, Self::Series].into_iter().find(|k| k.name() == name)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Category {
    pub id: String,
    pub source_id: i64,
    pub name: String,
    pub kind: CategoryKind,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlaylistChannel {
    pub id: String,
    pub source_id: i64,
    pub name: String,
    pub logo_url: Option<String>,
    pub stream_url: String,
    pub category_id: String,
    pub tvg_id: Option<String>,
    pub backend_type: BackendType,
    pub sort_order: i64,
    /// How far back the provider keeps this channel, for catch-up.
    pub archive_days: i64,
}

impl PlaylistChannel {
    /// The key this channel's programmes are stored under.
    pub fn epg_key(&self) -> &str {
        self.tvg_id.as_deref().unwrap_or(&self.id)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct VodItem {
    pub id: String,
    pub source_id: i64,
    pub title: String,
    pub poster_url: Option<String>,
    pub stream_url: String,
    pub category_id: String,
    pub year: Option<i32>,
    pub rating: Option<f64>,
    pub sort_order: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Source {
    pub id: i64,
    pub kind: BackendType,
    pub name: String,
    pub url: String,
    pub username: Option<String>,
    pub password: Option<String>,
    pub epg_url: Option<String>,
    /// Validator from the last M3U download, used for conditional GETs.
    pub etag: Option<String>,
    pub last_synced_at: Option<DateTime<Utc>>,
}

/// A series listing. Its episodes are fetched on demand as [`VodItem`]s.
#[derive(Debug, Clone, PartialEq)]
pub struct SeriesItem {
    pub id: String,
    pub source_id: i64,
    pub title: String,
    pub poster_url: Option<String>,
    pub category_id: String,
    pub year: Option<i32>,
    pub rating: Option<f64>,
    pub sort_order: i64,
    /// As the panel sends them, such as `Drama, Crime`. Only Xtream has these.
    pub director: Option<String>,
    pub genre: Option<String>,
}

/// One playable episode of a [`SeriesItem`].
#[derive(Debug, Clone, PartialEq)]
pub struct Episode {
    pub item: VodItem,
    pub season: i32,
    pub number: i32,
    pub name: String,
    /// As the panel reports it, such as `00:42:10`.
    pub duration: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EpgProgram {
    /// `tvg-id` of the channel, see [`PlaylistChannel::epg_key`].
    pub channel_id: String,
    pub title: String,
    pub start_time: DateTime<Utc>,
    pub stop_time: DateTime<Utc>,
    pub description: Option<String>,
}

/// What TMDB knows about a movie or series, under its title key. A row with
/// only the key means TMDB found nothing, so the title is not asked again.
#[derive(Debug, Clone, PartialEq)]
pub struct TitleDetail {
    pub key: String,
    /// ISO 639-1 code of the original language, such as `en`.
    pub language: Option<String>,
    /// Production companies, comma separated.
    pub studios: Option<String>,
    /// The lowest age allowed to watch, from the Norwegian or US rating.
    pub age_limit: Option<i64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StreamFallback {
    pub channel_id: String,
    pub url: String,
    pub priority: i64,
}

/// Everything one source contributes, already normalized.
#[derive(Debug, Default)]
pub struct PlaylistData {
    pub categories: Vec<Category>,
    pub channels: Vec<PlaylistChannel>,
    pub vod: Vec<VodItem>,
    pub series: Vec<SeriesItem>,
    pub fallbacks: Vec<StreamFallback>,
    pub etag: Option<String>,
    pub epg_url: Option<String>,
}

impl PlaylistData {
    pub fn is_empty(&self) -> bool {
        self.channels.is_empty() && self.vod.is_empty() && self.series.is_empty()
    }
}
