//! The seam between remote formats and the rest of the app, ported from
//! `lib/services/playlist_backend.dart`, plus the M3U backend.

use std::collections::{HashMap, HashSet};
use std::io::BufReader;
use std::sync::LazyLock;

use chrono::{Duration, Utc};
use regex::Regex;
use url::Url;

use crate::http::{Error, Http};
use crate::models::*;
use crate::{m3u, xmltv};

pub trait PlaylistBackend {
    /// `None` when the remote playlist is unchanged since the last sync. A
    /// backend that has the live channels first may hand them to `on_live`.
    fn fetch(
        &self,
        source: &Source,
        on_live: Option<&mut dyn FnMut(&PlaylistData)>,
    ) -> Result<Option<PlaylistData>, Error>;

    /// Programmes for the tvg-ids in `wanted`, each paired with a channel id
    /// carrying it. Empty when the source has no guide.
    fn fetch_epg(&self, source: &Source, wanted: &[(String, String)]) -> Result<Vec<EpgProgram>, Error>;
}

pub struct M3uBackend<H: Http>(pub H);

impl<H: Http> PlaylistBackend for M3uBackend<H> {
    /// One file holds everything, so there is nothing to hand to `on_live`.
    fn fetch(&self, source: &Source, _: Option<&mut dyn FnMut(&PlaylistData)>) -> Result<Option<PlaylistData>, Error> {
        let headers: Vec<_> = source.etag.iter().map(|e| ("If-None-Match", e.as_str())).collect();
        let response = self.0.get(&source.url, &headers)?;
        if response.status == 304 {
            return Ok(None);
        }
        let response = response.ok()?;
        let etag = response.etag.clone();
        // Parsed straight off the socket, so a 50MB+ playlist never sits in memory.
        let mut data = m3u::parse_m3u(BufReader::new(response.body), source.id).map_err(|_| Error::Network)?;
        data.etag = etag;
        Ok(Some(data))
    }

    fn fetch_epg(&self, source: &Source, wanted: &[(String, String)]) -> Result<Vec<EpgProgram>, Error> {
        match &source.epg_url {
            None => Ok(Vec::new()),
            Some(url) => fetch_xmltv(&self.0, url, wanted.iter().map(|(k, _)| k.clone()).collect()),
        }
    }
}

/// Streams and parses an XMLTV guide, keeping the last day onwards.
pub fn fetch_xmltv(http: &dyn Http, url: &str, wanted: HashSet<String>) -> Result<Vec<EpgProgram>, Error> {
    let body = http.get(url, &[])?.ok()?.body;
    xmltv::parse_xmltv_maybe_gzip(BufReader::new(body), &wanted, Utc::now() - Duration::days(1))
        .map_err(|_| Error::Format)
}

const STREAM_SCHEMES: [&str; 9] = ["http", "https", "rtmp", "rtmps", "rtsp", "rtp", "udp", "mms", "mmsh"];

/// Playlists are untrusted, and mpv also opens `file://`, `edl://`, `lavfi://`
/// and friends, so only network schemes may ever reach the player.
pub fn is_safe_stream_url(url: &str) -> bool {
    Url::parse(url).is_ok_and(|u| STREAM_SCHEMES.contains(&u.scheme()) && u.host_str().is_some_and(|h| !h.is_empty()))
}

/// Channels sharing a tvg-id carry the same programme, so each one backs the
/// others up. Providers rarely publish explicit mirrors.
pub fn fallbacks_for(channels: &[PlaylistChannel], max_per_channel: usize) -> Vec<StreamFallback> {
    let mut groups: Vec<Vec<&PlaylistChannel>> = Vec::new();
    let mut index: HashMap<&str, usize> = HashMap::new();
    for c in channels {
        if let Some(tvg) = c.tvg_id.as_deref() {
            let i = *index.entry(tvg).or_insert_with(|| {
                groups.push(Vec::new());
                groups.len() - 1
            });
            groups[i].push(c);
        }
    }
    let mut out = Vec::new();
    for group in groups.iter().filter(|g| g.len() >= 2) {
        for c in group {
            let mut urls: Vec<&str> = Vec::new();
            for o in group {
                if o.stream_url != c.stream_url && !urls.contains(&o.stream_url.as_str()) {
                    urls.push(&o.stream_url);
                }
            }
            for (priority, url) in urls.into_iter().take(max_per_channel).enumerate() {
                out.push(StreamFallback { channel_id: c.id.clone(), url: url.to_string(), priority: priority as i64 });
            }
        }
    }
    out
}

static YEAR_IN_TITLE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[\[(]((?:19|20)[0-9]{2})[\])]|\s((?:19|20)[0-9]{2})\s*$").unwrap());

/// A year written into a title, as in `Heat (1995)` or `Heat 1995`. From `tmdb.dart`.
pub fn year_in_title(title: &str) -> Option<i32> {
    let m = YEAR_IN_TITLE.captures(title)?;
    m.get(1).or_else(|| m.get(2))?.as_str().parse().ok()
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::http::Response;
    use std::sync::Mutex;

    /// Answers by URL, so a test can break one endpoint at a time.
    pub struct Fake<F: Fn(&Url) -> (u16, String) + Sync> {
        pub handler: F,
        pub requests: Mutex<Vec<(Url, Vec<(String, String)>)>>,
    }

    impl<F: Fn(&Url) -> (u16, String) + Sync> Fake<F> {
        pub fn new(handler: F) -> Self {
            Self { handler, requests: Mutex::new(Vec::new()) }
        }
    }

    impl<F: Fn(&Url) -> (u16, String) + Sync> Http for Fake<F> {
        fn get(&self, url: &str, headers: &[(&str, &str)]) -> Result<Response, Error> {
            let url = Url::parse(url).unwrap();
            let headers = headers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
            self.requests.lock().unwrap().push((url.clone(), headers));
            let (status, body) = (self.handler)(&url);
            Ok(Response { status, etag: Some("e2".into()), body: Box::new(std::io::Cursor::new(body)) })
        }
    }

    pub fn source(kind: BackendType) -> Source {
        Source {
            id: 1,
            kind,
            name: "n".into(),
            url: "http://x.test".into(),
            username: Some("u".into()),
            password: Some("p".into()),
            epg_url: None,
            etag: None,
            last_synced_at: None,
        }
    }

    #[test]
    fn reads_years_from_titles() {
        assert_eq!(year_in_title("Heat (1995)"), Some(1995));
        assert_eq!(year_in_title("Heat 1995"), Some(1995));
        assert_eq!(year_in_title("Blade Runner 2049 Final"), None);
    }

    #[test]
    fn m3u_sends_the_etag_and_treats_304_as_unchanged() {
        let fake = Fake::new(|_| (304, String::new()));
        let mut s = source(BackendType::M3u);
        s.etag = Some("e1".into());
        assert!(M3uBackend(&fake).fetch(&s, None).unwrap().is_none());
        let sent = &fake.requests.lock().unwrap()[0].1;
        assert_eq!(sent, &[("If-None-Match".to_string(), "e1".to_string())]);
    }

    #[test]
    fn m3u_parses_the_download_and_keeps_the_new_etag() {
        let fake = Fake::new(|_| (200, "#EXTINF:-1,One\nhttp://s.test/1.ts\n".into()));
        let data = M3uBackend(&fake).fetch(&source(BackendType::M3u), None).unwrap().unwrap();
        assert_eq!(data.channels[0].name, "One");
        assert_eq!(data.etag.as_deref(), Some("e2"));
        let failing = Fake::new(|_| (500, String::new()));
        assert_eq!(M3uBackend(&failing).fetch(&source(BackendType::M3u), None).unwrap_err(), Error::Status(500));
    }
}
