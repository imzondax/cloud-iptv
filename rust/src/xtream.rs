//! Xtream Codes `player_api.php`, ported from `lib/services/xtream_client.dart`.

use std::collections::HashSet;
use std::sync::LazyLock;
use std::thread;

use base64::Engine;
use base64::engine::{GeneralPurpose, GeneralPurposeConfig, DecodePaddingMode};
use chrono::{DateTime, Duration, Local, Utc};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use regex::Regex;
use serde_json::Value;
use url::Url;

use crate::backend::{PlaylistBackend, fallbacks_for, fetch_xmltv, year_in_title};
use crate::http::{Error, Http};
use crate::models::*;

/// Stands in for the login inside stored Xtream stream URLs, so the database
/// never holds it. [`with_login`] fills it in at play time.
pub const LOGIN_PLACEHOLDER: &str = "{user}/{pass}";

// shortcut: only the first 1000 guide channels are fetched this way, to stay
// polite to the panel. Prioritise favourites if that proves too few.
const JSON_EPG_CHANNEL_LIMIT: usize = 1000;
const JSON_EPG_CONCURRENCY: usize = 5;

/// Characters JavaScript's `encodeComponent` leaves alone, as Dart does.
const COMPONENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-').remove(b'_').remove(b'.').remove(b'!').remove(b'~')
    .remove(b'*').remove(b'\'').remove(b'(').remove(b')');

static API_SUFFIX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"/player_api\.php.*$").unwrap());
static TRAILING_SLASHES: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"/+$").unwrap());
static YEAR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\b(19|20)[0-9]{2}\b").unwrap());
static LIVE_URL: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(.*)/live/([^/]+)/([^/]+)/([0-9]+)\.\w+$").unwrap());
static BASE64: LazyLock<GeneralPurpose> = LazyLock::new(|| {
    GeneralPurpose::new(
        &base64::alphabet::STANDARD,
        GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
    )
});

/// Users often paste the full API URL rather than the server root.
pub fn normalize_base_url(url: &str) -> String {
    let url = API_SUFFIX.replace(url.trim(), "");
    TRAILING_SLASHES.replace(&url, "").into_owned()
}

/// Thin wrapper over `player_api.php`.
pub struct XtreamClient<'a> {
    http: &'a dyn Http,
    pub base_url: String,
    username: String,
    password: String,
}

impl<'a> XtreamClient<'a> {
    pub fn new(http: &'a dyn Http, url: &str, username: &str, password: &str) -> Self {
        Self { http, base_url: normalize_base_url(url), username: username.into(), password: password.into() }
    }

    fn get(&self, action: Option<&str>, extra: &[(&str, &str)]) -> Result<String, Error> {
        let mut query = vec![("username", self.username.as_str()), ("password", self.password.as_str())];
        query.extend(action.map(|a| ("action", a)));
        query.extend_from_slice(extra);
        let url = Url::parse_with_params(&format!("{}/player_api.php", self.base_url), &query)
            .map_err(|_| Error::Network)?;
        self.http.get(url.as_str(), &[])?.ok()?.text()
    }

    /// Fetches several lists at once.
    fn get_all<const N: usize>(&self, actions: [&str; N]) -> Result<[String; N], Error> {
        thread::scope(|s| {
            let handles = actions.map(|a| s.spawn(move || self.get(Some(a), &[])));
            let bodies: Result<Vec<_>, _> = handles.into_iter().map(|h| h.join().unwrap()).collect();
            Ok(bodies?.try_into().unwrap())
        })
    }

    /// Checks the login, and returns the stream formats the panel allows.
    pub fn authenticate(&self) -> Result<Vec<String>, Error> {
        let body: Value = serde_json::from_str(&self.get(None, &[])?).map_err(|_| Error::Format)?;
        let info = &body["user_info"];
        if !info.is_object() || text(info.get("auth")).as_deref() != Some("1") {
            return Err(Error::Playlist("Wrong Xtream username or password".into()));
        }
        Ok(match &info["allowed_output_formats"] {
            Value::Array(formats) => formats.iter().map(|f| text(Some(f)).unwrap_or_default()).collect(),
            _ => Vec::new(),
        })
    }

    pub fn series_info(&self, series_id: &str) -> Result<String, Error> {
        self.get(Some("get_series_info"), &[("series_id", series_id)])
    }

    pub fn short_epg(&self, stream_id: &str) -> Result<String, Error> {
        self.get(Some("get_short_epg"), &[("stream_id", stream_id), ("limit", "20")])
    }

    pub fn epg_table(&self, stream_id: &str) -> Result<String, Error> {
        self.get(Some("get_simple_data_table"), &[("stream_id", stream_id)])
    }

    pub fn xmltv_url(&self) -> Result<String, Error> {
        let query = [("username", &self.username), ("password", &self.password)];
        Ok(Url::parse_with_params(&format!("{}/xmltv.php", self.base_url), query)
            .map_err(|_| Error::Network)?
            .into())
    }
}

/// Reads the password from the source: callers fill it in with
/// `Secrets::with_password`, as the database no longer holds it.
pub struct XtreamBackend<H: Http>(pub H);

impl<H: Http> XtreamBackend<H> {
    fn client(&self, s: &Source) -> XtreamClient<'_> {
        XtreamClient::new(
            &self.0,
            &s.url,
            s.username.as_deref().unwrap_or(""),
            s.password.as_deref().unwrap_or(""),
        )
    }

    fn fetch_json_epg(&self, client: &XtreamClient, wanted: &[(String, String)]) -> Result<Vec<EpgProgram>, Error> {
        let mut programs = Vec::new();
        let (mut succeeded, mut last_error) = (0, None);
        let wanted = &wanted[..wanted.len().min(JSON_EPG_CHANNEL_LIMIT)];
        for chunk in wanted.chunks(JSON_EPG_CONCURRENCY) {
            let results: Vec<_> = thread::scope(|s| {
                let handles: Vec<_> = chunk
                    .iter()
                    .map(|(key, channel)| {
                        s.spawn(move || client.epg_table(raw_id(channel)).and_then(|b| parse_short_epg(&b, key)))
                    })
                    .collect();
                handles.into_iter().map(|h| h.join().unwrap()).collect()
            });
            for result in results {
                match result {
                    Ok(p) => {
                        programs.extend(p);
                        succeeded += 1;
                    }
                    Err(e) => last_error = Some(e), // One bad channel must not cost the whole guide.
                }
            }
        }
        match last_error {
            Some(e) if succeeded == 0 => Err(e),
            _ => Ok(programs),
        }
    }

    /// JSON EPG chunk for one channel, for servers without a usable xmltv.php.
    pub fn fetch_short_epg(&self, source: &Source, channel: &PlaylistChannel) -> Result<Vec<EpgProgram>, Error> {
        parse_short_epg(&self.client(source).short_epg(raw_id(&channel.id))?, channel.epg_key())
    }

    pub fn fetch_episodes(&self, source: &Source, series: &SeriesItem) -> Result<Vec<Episode>, Error> {
        let client = self.client(source);
        parse_episodes(&client.series_info(raw_id(&series.id))?, series, &client.base_url)
    }
}

impl<H: Http> PlaylistBackend for XtreamBackend<H> {
    /// Live channels are parsed and handed to `on_live` as soon as they arrive,
    /// as the movie and series lists are often far larger.
    // shortcut: whole lists are held as strings while parsing, as the Dart app
    // did; stream them with a serde visitor if memory on huge panels hurts.
    fn fetch(
        &self,
        source: &Source,
        on_live: Option<&mut dyn FnMut(&PlaylistData)>,
    ) -> Result<Option<PlaylistData>, Error> {
        let client = self.client(source);
        let formats = client.authenticate()?;
        // Some panels refuse .ts and only serve HLS.
        let live_ext = if formats.is_empty() || formats.iter().any(|f| f == "ts") { "ts" } else { "m3u8" };
        let job = || XtreamCatalogJob {
            source_id: source.id,
            base_url: client.base_url.clone(),
            live_ext: live_ext.into(),
            ..Default::default()
        };

        thread::scope(|s| {
            let rest = s.spawn(|| {
                client.get_all(["get_vod_categories", "get_series_categories", "get_vod_streams", "get_series"])
            });
            let [live_categories, live_streams] = client.get_all(["get_live_categories", "get_live_streams"])?;
            let live = parse_xtream_catalog(XtreamCatalogJob { live_categories, live: live_streams, ..job() })?;
            if let Some(on_live) = on_live {
                on_live(&live);
            }
            let [vod_categories, series_categories, vod, series] = rest.join().unwrap()?;
            let library = parse_xtream_catalog(XtreamCatalogJob { vod_categories, series_categories, vod, series, ..job() })?;
            let mut categories = live.categories;
            categories.extend(library.categories);
            Ok(Some(PlaylistData {
                categories,
                channels: live.channels,
                vod: library.vod,
                series: library.series,
                fallbacks: live.fallbacks,
                ..Default::default()
            }))
        })
    }

    /// Many panels disable xmltv.php (a 404, or an HTML page), so the
    /// per-channel JSON API backs it up.
    fn fetch_epg(&self, source: &Source, wanted: &[(String, String)]) -> Result<Vec<EpgProgram>, Error> {
        let client = self.client(source);
        let keys: HashSet<String> = wanted.iter().map(|(k, _)| k.clone()).collect();
        if let Ok(programs) = client.xmltv_url().and_then(|url| fetch_xmltv(&self.0, &url, keys)) {
            if !programs.is_empty() {
                return Ok(programs);
            }
        }
        self.fetch_json_epg(&client, wanted)
    }
}

/// Strips the `<sourceId>:` prefix from a stored id.
pub fn raw_id(id: &str) -> &str {
    id.split_once(':').map_or(id, |(_, rest)| rest)
}

/// `url` with the login in place of [`LOGIN_PLACEHOLDER`]. Other URLs pass as is.
pub fn with_login(url: &str, username: &str, password: &str) -> String {
    let login = format!("/{}/{}/", utf8_percent_encode(username, COMPONENT), utf8_percent_encode(password, COMPONENT));
    url.replacen(&format!("/{LOGIN_PLACEHOLDER}/"), &login, 1)
}

pub struct XtreamCatalogJob {
    pub source_id: i64,
    pub base_url: String,
    /// `ts`, or `m3u8` on panels that only allow HLS.
    pub live_ext: String,
    pub live_categories: String,
    pub vod_categories: String,
    pub series_categories: String,
    pub live: String,
    pub vod: String,
    pub series: String,
}

impl Default for XtreamCatalogJob {
    fn default() -> Self {
        let empty = || "[]".to_string();
        Self {
            source_id: 0,
            base_url: String::new(),
            live_ext: "ts".into(),
            live_categories: empty(),
            vod_categories: empty(),
            series_categories: empty(),
            live: empty(),
            vod: empty(),
            series: empty(),
        }
    }
}

/// Xtream panels disagree on types (ids as int or string, numbers as "", `[]`
/// for empty objects), hence the lenient readers below.
pub fn parse_xtream_catalog(job: XtreamCatalogJob) -> Result<PlaylistData, Error> {
    let src = job.source_id;
    let mut categories = Vec::new();
    let mut placed = HashSet::new();

    // The categories to file an item under, once each. Panels repeat an item
    // per category, list them all in `category_ids`, or do both.
    let mut placements = |item: &Value, id: &str, kind: CategoryKind| -> Vec<String> {
        let mut raw: Vec<String> = Vec::new();
        let many = match &item["category_ids"] {
            Value::Array(ids) => ids.iter().collect(),
            _ => Vec::new(),
        };
        for c in std::iter::once(&item["category_id"]).chain(many).filter_map(|v| text(Some(v))) {
            if !raw.contains(&c) {
                raw.push(c);
            }
        }
        if raw.is_empty() {
            raw.push("none".into());
        }
        raw.into_iter()
            .map(|c| format!("{src}:{}:{c}", kind.name()))
            .filter(|c| placed.insert(format!("{id}|{c}")))
            .collect()
    };

    for (body, kind) in [
        (&job.live_categories, CategoryKind::Live),
        (&job.vod_categories, CategoryKind::Vod),
        (&job.series_categories, CategoryKind::Series),
    ] {
        for c in list(body)? {
            let Some(id) = text(c.get("category_id")) else { continue };
            categories.push(Category {
                id: format!("{src}:{}:{id}", kind.name()),
                source_id: src,
                name: text(c.get("category_name")).unwrap_or_else(|| "Unnamed".into()),
                kind,
            });
        }
    }

    let mut channels = Vec::new();
    for s in list(&job.live)? {
        let Some(id) = text(s.get("stream_id")) else { continue };
        for category_id in placements(&s, &id, CategoryKind::Live) {
            channels.push(PlaylistChannel {
                id: format!("{src}:{id}"),
                source_id: src,
                name: text(s.get("name")).unwrap_or_else(|| "Unnamed".into()),
                logo_url: text(s.get("stream_icon")),
                stream_url: format!("{}/live/{LOGIN_PLACEHOLDER}/{id}.{}", job.base_url, job.live_ext),
                category_id,
                tvg_id: text(s.get("epg_channel_id")),
                backend_type: BackendType::Xtream,
                sort_order: channels.len() as i64,
                archive_days: if text(s.get("tv_archive")).as_deref() == Some("1") {
                    text(s.get("tv_archive_duration")).and_then(|d| d.parse().ok()).unwrap_or(0)
                } else {
                    0
                },
            });
        }
    }

    let release_year = |s: &Value| {
        year(text(s.get("year")).or_else(|| text(s.get("releaseDate"))).or_else(|| text(s.get("releasedate"))))
    };

    let mut vod = Vec::new();
    for s in list(&job.vod)? {
        let Some(id) = text(s.get("stream_id")) else { continue };
        let ext = text(s.get("container_extension")).unwrap_or_else(|| "mp4".into());
        let name = text(s.get("name"));
        for category_id in placements(&s, &id, CategoryKind::Vod) {
            vod.push(VodItem {
                id: format!("{src}:{id}"),
                source_id: src,
                title: name.clone().unwrap_or_else(|| "Unnamed".into()),
                poster_url: text(s.get("stream_icon")),
                stream_url: format!("{}/movie/{LOGIN_PLACEHOLDER}/{id}.{ext}", job.base_url),
                category_id,
                year: release_year(&s).or_else(|| year_in_title(name.as_deref().unwrap_or(""))),
                rating: number(s.get("rating")),
                sort_order: vod.len() as i64,
            });
        }
    }

    let mut series = Vec::new();
    for s in list(&job.series)? {
        let Some(id) = text(s.get("series_id")) else { continue };
        for category_id in placements(&s, &id, CategoryKind::Series) {
            series.push(SeriesItem {
                id: format!("{src}:{id}"),
                source_id: src,
                title: text(s.get("name")).unwrap_or_else(|| "Unnamed".into()),
                poster_url: text(s.get("cover")),
                category_id,
                year: release_year(&s),
                rating: number(s.get("rating")),
                sort_order: series.len() as i64,
                director: text(s.get("director")),
                genre: text(s.get("genre")),
            });
        }
    }

    // Items pointing at unlisted categories would otherwise be unreachable.
    let mut known: HashSet<String> = categories.iter().map(|c: &Category| c.id.clone()).collect();
    let used = channels.iter().map(|c| (&c.category_id, CategoryKind::Live))
        .chain(vod.iter().map(|v| (&v.category_id, CategoryKind::Vod)))
        .chain(series.iter().map(|s| (&s.category_id, CategoryKind::Series)));
    for (id, kind) in used {
        if known.insert(id.clone()) {
            categories.push(Category { id: id.clone(), source_id: src, name: "Other".into(), kind });
        }
    }

    let fallbacks = fallbacks_for(&channels, 3);
    Ok(PlaylistData { categories, channels, vod, series, fallbacks, ..Default::default() })
}

pub fn parse_short_epg(body: &str, channel_key: &str) -> Result<Vec<EpgProgram>, Error> {
    let json: Value = serde_json::from_str(body).map_err(|_| Error::Format)?;
    let Value::Array(listings) = &json["epg_listings"] else { return Ok(Vec::new()) };
    let time = |v: Option<&Value>| {
        text(v).and_then(|t| t.parse::<i64>().ok()).and_then(|t| DateTime::from_timestamp(t, 0))
    };
    Ok(listings
        .iter()
        .filter(|e| e.is_object())
        .filter_map(|e| {
            Some(EpgProgram {
                channel_id: channel_key.into(),
                start_time: time(e.get("start_timestamp"))?,
                stop_time: time(e.get("stop_timestamp"))?,
                title: base64_text(e.get("title")).unwrap_or_else(|| "Unknown".into()),
                description: base64_text(e.get("description")),
            })
        })
        .collect())
}

/// Whether `program` can be replayed from the provider's archive.
pub fn can_catch_up(channel: &PlaylistChannel, program: &EpgProgram, now: DateTime<Utc>) -> bool {
    channel.archive_days > 0
        && program.stop_time <= now
        && program.start_time > now - Duration::days(channel.archive_days)
}

/// The archive URL for `program`.
// shortcut: uses this device's time zone, but panels read the time in their
// own. If replays start at the wrong moment, use server_info.timezone instead.
pub fn catch_up_url(channel: &PlaylistChannel, program: &EpgProgram) -> Option<String> {
    let live = LIVE_URL.captures(&channel.stream_url)?;
    let start = program.start_time.with_timezone(&Local).format("%Y-%m-%d:%H-%M");
    let minutes = (program.stop_time - program.start_time).num_minutes();
    Some(format!("{}/timeshift/{}/{}/{minutes}/{start}/{}.ts", &live[1], &live[2], &live[3], &live[4]))
}

pub fn parse_episodes(body: &str, series: &SeriesItem, base_url: &str) -> Result<Vec<Episode>, Error> {
    let json: Value = serde_json::from_str(body).map_err(|_| Error::Format)?;
    // A map keyed by season number, or a list of seasons on some panels.
    let seasons: Vec<&Value> = match &json["episodes"] {
        Value::Object(m) => m.values().collect(),
        Value::Array(l) => l.iter().collect(),
        _ => Vec::new(),
    };
    let mut out: Vec<Episode> = Vec::new();
    for season in seasons.into_iter().filter_map(Value::as_array) {
        for e in season.iter().filter(|e| e.is_object()) {
            let Some(id) = text(e.get("id")) else { continue };
            let ext = text(e.get("container_extension")).unwrap_or_else(|| "mp4".into());
            let (season_no, episode_no) = (text(e.get("season")), text(e.get("episode_num")));
            let label = format!(
                "S{}E{}",
                season_no.as_deref().unwrap_or("?"),
                episode_no.as_deref().unwrap_or("?")
            );
            let title = text(e.get("title"));
            let number = episode_no.and_then(|n| n.parse().ok()).unwrap_or(out.len() as i32 + 1);
            out.push(Episode {
                season: season_no.and_then(|s| s.parse().ok()).unwrap_or(1),
                number,
                name: title.clone().unwrap_or_else(|| format!("Episode {number}")),
                duration: text(e.get("info").and_then(|i| i.get("duration"))),
                item: VodItem {
                    id: format!("{}:ep:{id}", series.source_id),
                    source_id: series.source_id,
                    title: match title {
                        Some(t) => format!("{} · {label}  {t}", series.title),
                        None => format!("{} · {label}", series.title),
                    },
                    poster_url: series.poster_url.clone(),
                    stream_url: format!("{base_url}/series/{LOGIN_PLACEHOLDER}/{id}.{ext}"),
                    category_id: series.category_id.clone(),
                    year: None,
                    rating: None,
                    sort_order: out.len() as i64,
                },
            });
        }
    }
    Ok(out)
}

/// The objects in a JSON list. Anything else, such as `{}`, counts as empty.
fn list(body: &str) -> Result<Vec<Value>, Error> {
    match serde_json::from_str(body).map_err(|_| Error::Format)? {
        Value::Array(items) => Ok(items.into_iter().filter(Value::is_object).collect()),
        _ => Ok(Vec::new()),
    }
}

/// Any JSON value as trimmed text, with null and "" as `None`.
fn text(v: Option<&Value>) -> Option<String> {
    let s = match v? {
        Value::Null => return None,
        Value::String(s) => s.trim().to_string(),
        other => other.to_string(),
    };
    (!s.is_empty()).then_some(s)
}

fn number(v: Option<&Value>) -> Option<f64> {
    text(v)?.parse().ok()
}

fn year(v: Option<String>) -> Option<i32> {
    YEAR.find(&v?)?.as_str().parse().ok()
}

fn base64_text(v: Option<&Value>) -> Option<String> {
    let s = text(v)?;
    Some(match BASE64.decode(&s) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
        Err(_) => s,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::tests::{Fake, source};
    use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};

    fn job() -> XtreamCatalogJob {
        XtreamCatalogJob { source_id: 3, base_url: "http://x.test:8080".into(), ..Default::default() }
    }

    fn b64(s: &str) -> String {
        base64::engine::general_purpose::STANDARD.encode(s)
    }

    #[test]
    fn normalizes_the_base_url() {
        assert_eq!(normalize_base_url(" http://x.test:80/ "), "http://x.test:80");
        assert_eq!(normalize_base_url("http://x.test/player_api.php?username=a&password=b"), "http://x.test");
    }

    #[test]
    fn maps_live_streams_into_the_shared_entity_without_the_login() {
        let data = parse_xtream_catalog(XtreamCatalogJob {
            live_categories: r#"[{"category_id":"5","category_name":"News"}]"#.into(),
            live: r#"[{"stream_id":42,"name":"CNN","stream_icon":"http://l/c.png","category_id":"5","epg_channel_id":"cnn.us"}]"#.into(),
            ..job()
        })
        .unwrap();
        let c = &data.channels[0];
        assert_eq!(data.channels.len(), 1);
        assert_eq!(c.id, "3:42");
        assert_eq!(c.stream_url, "http://x.test:8080/live/{user}/{pass}/42.ts");
        assert_eq!(with_login(&c.stream_url, "us er", "p/w"), "http://x.test:8080/live/us%20er/p%2Fw/42.ts");
        assert_eq!(with_login("http://m3u.test/a.ts", "u", "p"), "http://m3u.test/a.ts");
        assert_eq!(c.tvg_id.as_deref(), Some("cnn.us"));
        assert_eq!(c.backend_type, BackendType::Xtream);
        assert_eq!(data.categories.len(), 1);
        assert_eq!(c.category_id, data.categories[0].id);
    }

    #[test]
    fn panels_that_only_allow_hls_get_m3u8_live_links() {
        let data = parse_xtream_catalog(XtreamCatalogJob {
            live_ext: "m3u8".into(),
            live: r#"[{"stream_id":42,"name":"CNN"}]"#.into(),
            ..job()
        })
        .unwrap();
        assert!(data.channels[0].stream_url.ends_with("/42.m3u8"));
    }

    #[test]
    fn tolerates_the_types_real_panels_send() {
        let data = parse_xtream_catalog(XtreamCatalogJob {
            live: r#"[{"stream_id":"1","name":null,"epg_channel_id":"","stream_icon":""},{"name":"no id"}]"#.into(),
            vod: r#"[{"stream_id":2,"name":"Film","rating":"","year":"","releaseDate":"2021-03-04","container_extension":"mkv"}]"#.into(),
            series: "{}".into(),
            ..job()
        })
        .unwrap();
        let c = &data.channels[0];
        assert_eq!(data.channels.len(), 1);
        assert_eq!(c.name, "Unnamed");
        assert_eq!(c.tvg_id, None);
        assert_eq!(c.logo_url, None);
        assert_eq!(data.vod[0].rating, None);
        assert_eq!(data.vod[0].year, Some(2021));
        assert!(data.vod[0].stream_url.ends_with("/2.mkv"));
        assert!(data.series.is_empty());
    }

    #[test]
    fn items_in_unlisted_categories_stay_reachable() {
        let data = parse_xtream_catalog(XtreamCatalogJob {
            live: r#"[{"stream_id":1,"name":"Orphan","category_id":"99"},{"stream_id":2,"name":"None","category_id":null}]"#.into(),
            ..job()
        })
        .unwrap();
        let cats: HashSet<_> = data.categories.iter().map(|c| &c.id).collect();
        let used: HashSet<_> = data.channels.iter().map(|c| &c.category_id).collect();
        assert_eq!(cats, used);
    }

    #[test]
    fn files_an_item_under_every_category_once_each() {
        let data = parse_xtream_catalog(XtreamCatalogJob {
            vod: r#"[{"stream_id":1,"name":"Film","category_id":"4","category_ids":[4,8]},
                     {"stream_id":1,"name":"Film","category_id":"8","category_ids":[4,8]},
                     {"stream_id":1,"name":"Film","category_id":"12"}]"#.into(),
            series: r#"[{"series_id":2,"name":"Show","category_id":"4","category_ids":[4,8,12]}]"#.into(),
            ..job()
        })
        .unwrap();
        let cats: Vec<_> = data.vod.iter().map(|v| v.category_id.as_str()).collect();
        assert_eq!(cats, ["3:vod:4", "3:vod:8", "3:vod:12"]);
        assert!(data.vod.iter().all(|v| v.id == "3:1"));
        assert_eq!(data.series.len(), 3);
    }

    #[test]
    fn reads_a_missing_movie_year_from_the_title() {
        let data = parse_xtream_catalog(XtreamCatalogJob {
            vod: r#"[{"stream_id":1,"name":"Bury Him (2024)","year":""},{"stream_id":2,"name":"2012 (2009)"},
                     {"stream_id":3,"name":"Heat","year":"1995"}]"#.into(),
            ..job()
        })
        .unwrap();
        let years: Vec<_> = data.vod.iter().map(|v| v.year).collect();
        assert_eq!(years, [Some(2024), Some(2009), Some(1995)]);
    }

    #[test]
    fn keeps_the_director_and_genre_of_a_series() {
        let data = parse_xtream_catalog(XtreamCatalogJob {
            series: r#"[{"series_id":2,"name":"Show","category_id":"4","director":"Jane Doe","genre":" Drama / Crime "},
                        {"series_id":3,"name":"Other","category_id":"4","director":""}]"#.into(),
            ..job()
        })
        .unwrap();
        assert_eq!(data.series[0].director.as_deref(), Some("Jane Doe"));
        assert_eq!(data.series[0].genre.as_deref(), Some("Drama / Crime"));
        assert_eq!(data.series[1].director, None);
    }

    #[test]
    fn decodes_base64_short_epg() {
        let body = format!(
            r#"{{"epg_listings":[{{"title":"{}","description":"{}","start_timestamp":"1700000000","stop_timestamp":1700003600}},{{"title":"{}"}}]}}"#,
            b64("Nyheter på NRK"),
            b64("Kveld"),
            b64("broken")
        );
        let programs = parse_short_epg(&body, "nrk1.no").unwrap();
        assert_eq!(programs.len(), 1);
        let p = &programs[0];
        assert_eq!(p.title, "Nyheter på NRK");
        assert_eq!(p.channel_id, "nrk1.no");
        assert_eq!(p.stop_time - p.start_time, Duration::hours(1));
    }

    #[test]
    fn reads_episodes_as_a_season_map_or_a_season_list() {
        let series = SeriesItem {
            id: "3:9".into(),
            source_id: 3,
            title: "Show".into(),
            poster_url: None,
            category_id: "c".into(),
            year: None,
            rating: None,
            sort_order: 0,
            director: None,
            genre: None,
        };
        let episode = r#"{"id":"77","episode_num":2,"season":1,"title":"Two","container_extension":"mp4"}"#;
        for body in [format!(r#"{{"episodes":{{"1":[{episode}]}}}}"#), format!(r#"{{"episodes":[[{episode}]]}}"#)] {
            let episodes = parse_episodes(&body, &series, "http://x.test").unwrap();
            assert_eq!(episodes.len(), 1);
            let e = &episodes[0];
            assert!(e.item.title.ends_with(" · S1E2  Two"));
            assert_eq!(e.item.stream_url, "http://x.test/series/{user}/{pass}/77.mp4");
            assert_eq!((e.season, e.number, e.name.as_str()), (1, 2, "Two"));
        }
        assert!(parse_episodes(r#"{"episodes":[]}"#, &series, "b").unwrap().is_empty());
    }

    #[test]
    fn error_messages_never_contain_the_credentials() {
        let mut s = source(BackendType::Xtream);
        s.password = Some("secret".into());
        for (status, body) in [(403, ""), (200, "not json")] {
            let fake = Fake::new(move |_| (status, body.into()));
            let message = XtreamBackend(&fake).fetch(&s, None).unwrap_err().to_string();
            assert!(fake.requests.lock().unwrap()[0].0.as_str().contains("secret"));
            assert!(!message.contains("secret"), "{message}");
        }
    }

    // --- EPG fetching, from xtream_epg_test.dart ---

    const XMLTV: &str = r#"<tv><programme start="20300101120000 +0000" stop="20300101130000 +0000" channel="a"><title>From XML</title></programme></tv>"#;

    fn listing(title: &str) -> String {
        format!(r#"{{"epg_listings":[{{"title":"{}","start_timestamp":"1900000000","stop_timestamp":"1900003600"}}]}}"#, b64(title))
    }

    fn wanted() -> Vec<(String, String)> {
        vec![("a".into(), "1:10".into()), ("b".into(), "1:20".into())]
    }

    fn is_xmltv(u: &Url) -> bool {
        u.path().ends_with("xmltv.php")
    }

    fn param(u: &Url, name: &str) -> Option<String> {
        u.query_pairs().find(|(k, _)| k == name).map(|(_, v)| v.into_owned())
    }

    #[test]
    fn uses_xmltv_when_it_works_with_no_per_channel_calls() {
        let fake = Fake::new(|_| (200, XMLTV.into()));
        let programs = XtreamBackend(&fake).fetch_epg(&source(BackendType::Xtream), &wanted()).unwrap();
        assert_eq!(programs.len(), 1);
        assert_eq!(programs[0].title, "From XML");
        assert_eq!(fake.requests.lock().unwrap().len(), 1);
    }

    #[test]
    fn falls_back_to_the_json_api_when_xmltv_is_unusable() {
        let broken: [(u16, &str); 4] =
            [(404, "Not found"), (200, "<html><body>Hi</body></html>"), (200, "<tv><programme"), (200, "<tv></tv>")];
        for (status, body) in broken {
            let fake = Fake::new(move |u| {
                if is_xmltv(u) {
                    (status, body.into())
                } else {
                    (200, listing(&format!("id {}", param(u, "stream_id").unwrap())))
                }
            });
            let programs = XtreamBackend(&fake).fetch_epg(&source(BackendType::Xtream), &wanted()).unwrap();
            let got: Vec<_> = programs.iter().map(|p| (p.channel_id.as_str(), p.title.as_str())).collect();
            assert_eq!(got, [("a", "id 10"), ("b", "id 20")], "for {body}");
        }
    }

    #[test]
    fn one_failing_channel_does_not_lose_the_others() {
        let fake = Fake::new(|u| match () {
            _ if is_xmltv(u) => (404, String::new()),
            _ if param(u, "stream_id").as_deref() == Some("10") => (500, String::new()),
            _ => (200, listing("kept")),
        });
        let programs = XtreamBackend(&fake).fetch_epg(&source(BackendType::Xtream), &wanted()).unwrap();
        assert_eq!(programs.len(), 1);
        assert_eq!(programs[0].title, "kept");
    }

    #[test]
    fn reports_an_error_only_when_every_channel_fails() {
        let fake = Fake::new(|_| (404, String::new()));
        let result = XtreamBackend(&fake).fetch_epg(&source(BackendType::Xtream), &wanted());
        assert_eq!(result.unwrap_err(), Error::Status(404));
    }

    fn panel(u: &Url, formats: &str) -> (u16, String) {
        let body = match param(u, "action").as_deref() {
            None => format!(r#"{{"user_info":{{"auth":1,"allowed_output_formats":{formats}}}}}"#),
            Some("get_live_streams") => r#"[{"stream_id":42,"name":"CNN"}]"#.into(),
            Some("get_vod_streams") => r#"[{"stream_id":7,"name":"Heat"}]"#.into(),
            _ => "[]".into(),
        };
        (200, body)
    }

    #[test]
    fn a_catalog_sync_keeps_to_the_allowed_formats_and_hands_live_on_first() {
        let fake = Fake::new(|u| panel(u, r#"["m3u8"]"#));
        let mut early = None;
        let mut on_live = |live: &PlaylistData| early = Some((live.channels.clone(), live.vod.len()));
        let data = XtreamBackend(&fake).fetch(&source(BackendType::Xtream), Some(&mut on_live)).unwrap().unwrap();
        let (live, vod_count) = early.unwrap();
        assert_eq!(live[0].stream_url, "http://x.test/live/{user}/{pass}/42.m3u8");
        assert_eq!(vod_count, 0);
        assert_eq!(data.channels.len(), 1);
        assert_eq!(data.vod[0].title, "Heat");
        assert_eq!(data.vod[0].stream_url, "http://x.test/movie/{user}/{pass}/7.mp4");

        let ts = Fake::new(|u| panel(u, r#"["m3u8","ts"]"#));
        let data = XtreamBackend(&ts).fetch(&source(BackendType::Xtream), None).unwrap().unwrap();
        assert!(data.channels[0].stream_url.ends_with(".ts"));
    }

    #[test]
    fn a_failed_list_fails_the_whole_catalog_sync() {
        let fake = Fake::new(|u| {
            if param(u, "action").as_deref() == Some("get_series") { (500, String::new()) } else { panel(u, r#"["m3u8"]"#) }
        });
        let result = XtreamBackend(&fake).fetch(&source(BackendType::Xtream), None);
        assert_eq!(result.unwrap_err(), Error::Status(500));
    }

    #[test]
    fn stops_at_the_channel_limit_5_requests_at_a_time_at_most() {
        let (active, peak, calls) = (AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0));
        let many: Vec<_> = (0..1200).map(|i| (format!("c{i}"), format!("1:{i}"))).collect();
        let fake = Fake::new(|u| {
            if is_xmltv(u) {
                return (404, String::new());
            }
            calls.fetch_add(1, SeqCst);
            peak.fetch_max(active.fetch_add(1, SeqCst) + 1, SeqCst);
            thread::sleep(std::time::Duration::from_millis(2));
            active.fetch_sub(1, SeqCst);
            (200, "{}".into())
        });
        XtreamBackend(&fake).fetch_epg(&source(BackendType::Xtream), &many).unwrap();
        assert_eq!(calls.load(SeqCst), 1000);
        assert_eq!(peak.load(SeqCst), 5);
    }
}
