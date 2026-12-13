//! TMDB lists for Home, posters for titles without artwork, and the update
//! check. Ported from `lib/services/tmdb.dart` and `updates.dart`.

use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Value, json};
use url::Url;

use crate::backend::year_in_title;
use crate::http::{Error, Http};
use crate::models::CategoryKind;

/// Keep in step with `version` in pubspec.yaml.
pub const APP_VERSION: &str = "1.0.5";
pub const RELEASES_URL: &str = "https://github.com/imzondax/cloud-iptv/releases/latest";
const LATEST_RELEASE: &str = "https://api.github.com/repos/imzondax/cloud-iptv/releases/latest";

/// The languages counted as western film and television.
const WESTERN: &[&str] = &["en", "fr", "de", "es", "it", "nl", "pt", "sv", "da", "no", "nb", "fi", "is"];
const PAGES: u32 = 3;

struct Shelf {
    name: &'static str,
    kind: CategoryKind,
    path: &'static str,
    query: &'static [(&'static str, &'static str)],
}

const SHELVES: &[Shelf] = &[
    Shelf { name: "Trending movies", kind: CategoryKind::Vod, path: "trending/movie/week", query: &[] },
    Shelf { name: "Top rated movies", kind: CategoryKind::Vod, path: "movie/top_rated", query: &[] },
    Shelf {
        name: "Westerns",
        kind: CategoryKind::Vod,
        path: "discover/movie",
        query: &[("with_genres", "37"), ("sort_by", "vote_average.desc"), ("vote_count.gte", "300")],
    },
    Shelf { name: "Trending series", kind: CategoryKind::Series, path: "trending/tv/week", query: &[] },
    Shelf { name: "Top rated series", kind: CategoryKind::Series, path: "tv/top_rated", query: &[] },
];

#[derive(Debug, Clone, PartialEq)]
pub struct TmdbTitle {
    pub title: String,
    pub original: String,
    pub year: Option<i32>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TmdbList {
    pub name: String,
    pub kind: CategoryKind,
    pub titles: Vec<TmdbTitle>,
}

/// A movie or series as the catalog has it.
#[derive(Debug, Clone)]
pub struct CatalogTitle {
    pub id: String,
    pub title: String,
    pub year: Option<i32>,
}

fn s<'a>(v: &'a Value, a: &str, b: &str) -> &'a str {
    v[a].as_str().or_else(|| v[b].as_str()).unwrap_or("")
}

/// Western titles from one page of a movie or TV list.
pub fn parse_page(body: &Value) -> Result<Vec<TmdbTitle>, Error> {
    let results = body["results"].as_array().ok_or(Error::Format)?;
    Ok(results
        .iter()
        .filter(|r| r["original_language"].as_str().is_some_and(|l| WESTERN.contains(&l)))
        .map(|r| TmdbTitle {
            title: s(r, "title", "name").to_string(),
            original: s(r, "original_title", "original_name").to_string(),
            year: s(r, "release_date", "first_air_date").split('-').next().and_then(|y| y.parse().ok()),
        })
        .collect())
}

/// [key] is a v3 API key, or a v4 read token, which is a dotted JWT.
fn get(http: &dyn Http, key: &str, path: &str, query: &[(&str, &str)]) -> Result<Value, Error> {
    let token = key.contains('.');
    let mut pairs: Vec<(&str, &str)> = query.to_vec();
    if !token {
        pairs.push(("api_key", key));
    }
    let url = Url::parse_with_params(&format!("https://api.themoviedb.org/3/{path}"), &pairs).map_err(|_| Error::Other)?;
    let bearer = format!("Bearer {key}");
    let headers: &[(&str, &str)] = if token { &[("Authorization", &bearer)] } else { &[] };
    let response = http.get(url.as_str(), headers)?;
    if response.status == 401 {
        return Err(Error::Playlist("TMDB rejected this key".into()));
    }
    serde_json::from_str(&response.ok()?.text()?).map_err(|_| Error::Format)
}

pub fn fetch_lists(http: &dyn Http, key: &str) -> Result<Vec<TmdbList>, Error> {
    let mut lists = Vec::new();
    for shelf in SHELVES {
        let mut titles = Vec::new();
        for n in 1..=PAGES {
            let page = n.to_string();
            let mut query = shelf.query.to_vec();
            query.push(("page", &page));
            titles.extend(parse_page(&get(http, key, shelf.path, &query)?)?);
        }
        lists.push(TmdbList { name: shelf.name.into(), kind: shelf.kind, titles });
    }
    Ok(lists)
}

/// A poster for one title, for catalogs that came without artwork.
pub fn search_poster(http: &dyn Http, key: &str, title: &str, year: Option<i32>, tv: bool) -> Result<Option<String>, Error> {
    let year = year.map(|y| y.to_string());
    let mut query = vec![("query", title)];
    if let Some(y) = &year {
        query.push((if tv { "first_air_date_year" } else { "year" }, y));
    }
    let body = get(http, key, if tv { "search/tv" } else { "search/movie" }, &query)?;
    Ok(body["results"]
        .as_array()
        .and_then(|r| r.iter().find_map(|r| r["poster_path"].as_str()))
        .map(|p| format!("https://image.tmdb.org/t/p/w342{p}")))
}

pub fn encode_lists(lists: &[TmdbList]) -> String {
    let value: Vec<Value> = lists
        .iter()
        .map(|l| {
            let titles: Vec<Value> =
                l.titles.iter().map(|t| json!({"title": t.title, "original": t.original, "year": t.year})).collect();
            json!({"name": l.name, "kind": l.kind.name(), "titles": titles})
        })
        .collect();
    Value::Array(value).to_string()
}

/// Reads what [encode_lists] wrote, or what the Flutter app cached.
pub fn decode_lists(text: &str) -> Option<Vec<TmdbList>> {
    let value: Value = serde_json::from_str(text).ok()?;
    value
        .as_array()?
        .iter()
        .map(|l| {
            Some(TmdbList {
                name: l["name"].as_str()?.to_string(),
                kind: CategoryKind::from_name(l["kind"].as_str()?)?,
                titles: l["titles"]
                    .as_array()?
                    .iter()
                    .map(|t| TmdbTitle {
                        title: t["title"].as_str().unwrap_or("").to_string(),
                        original: t["original"].as_str().unwrap_or("").to_string(),
                        year: t["year"].as_i64().map(|y| y as i32),
                    })
                    .collect(),
            })
        })
        .collect()
}

static TAG_PREFIX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(\|[A-Z0-9+]{2,5}\|\s*|[A-Z0-9+]{2,5}\s*[-|:]\s+)").unwrap());
static BRACKETED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\[(][^\])]*[\])]").unwrap());
static QUALITY_SUFFIX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\s+(4k|uhd|fhd|hd|sd|hevc|multi[- ]?(sub|audio))\s*$").unwrap());
static TRAILING_YEAR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+(19|20)\d\d$").unwrap());
// Capitals only, so a title such as `The French` keeps its last word.
static RELEASE_TAGS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(\s+(NORDIC|REPACK|HYBRID|SUBBED|DUBBED|INTERNAL|FRENCH|SUBFRENCH|FLEMISH|DANISH|NORWEGIAN|SWEDISH|FINNISH|DL))+\s*$")
        .unwrap()
});
static PUNCTUATION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^\p{L}\p{N}]+").unwrap());

/// The title a search should use: the provider's, without its tags.
pub fn searchable_title(raw: &str) -> String {
    let mut t = raw.trim().to_string();
    // Tags first and repeatedly: providers stack them, as in `4K | EN - Title`.
    while TAG_PREFIX.is_match(&t) {
        t = TAG_PREFIX.replace(&t, "").into_owned();
    }
    let t = BRACKETED.replace_all(&t, " ");
    let t = RELEASE_TAGS.replace(&t, "");
    let t = QUALITY_SUFFIX.replace(&t, "");
    TRAILING_YEAR.replace(t.trim(), "").into_owned()
}

/// Reduces provider and TMDB spellings to one comparable form, so that
/// `EN - The Matrix (1999) [4K]` and `The Matrix` meet.
pub fn normalize_title(raw: &str) -> String {
    let t = searchable_title(raw).to_lowercase().replace('&', " and ");
    let t = PUNCTUATION.replace_all(&t, " ");
    let t = TRAILING_YEAR.replace(t.trim(), "").into_owned();
    t.strip_prefix("the ").map(str::to_string).unwrap_or(t)
}

/// The catalog ids of `wanted`, in its order, leaving out what is not there.
/// A known year must agree, or remakes would stand in for the original.
pub fn match_catalog(catalog: &[CatalogTitle], wanted: &[TmdbTitle]) -> Vec<String> {
    let mut index: HashMap<String, Vec<&CatalogTitle>> = HashMap::new();
    for item in catalog {
        index.entry(normalize_title(&item.title)).or_default().push(item);
    }
    let mut ids: Vec<String> = Vec::new();
    for want in wanted {
        let candidates = [normalize_title(&want.title), normalize_title(&want.original)];
        let found = candidates.iter().filter_map(|k| index.get(k)).flatten().find(|item| {
            match (item.year.or_else(|| year_in_title(&item.title)), want.year) {
                (Some(a), Some(b)) => (a - b).abs() <= 1,
                _ => true,
            }
        });
        if let Some(item) = found.filter(|i| !ids.contains(&i.id)) {
            ids.push(item.id.clone());
        }
    }
    ids
}

/// Whether dotted version `latest` is above `current`. A leading `v` is fine.
pub fn is_newer_version(latest: &str, current: &str) -> bool {
    let parts = |v: &str| -> Vec<i64> {
        v.trim_start_matches('v').split('+').next().unwrap_or("").split('.').map(|p| p.parse().unwrap_or(0)).collect()
    };
    let (a, b) = (parts(latest), parts(current));
    for i in 0..a.len().max(b.len()) {
        let (x, y) = (a.get(i).copied().unwrap_or(0), b.get(i).copied().unwrap_or(0));
        if x != y {
            return x > y;
        }
    }
    false
}

/// The newer version on GitHub, or None. Failing to check is never worth showing.
pub fn find_update(http: &dyn Http) -> Option<String> {
    let body: Value = serde_json::from_str(&http.get(LATEST_RELEASE, &[]).ok()?.ok().ok()?.text().ok()?).ok()?;
    let tag = body["tag_name"].as_str()?;
    is_newer_version(tag, APP_VERSION).then(|| tag.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn want(title: &str, original: &str, year: i32) -> TmdbTitle {
        TmdbTitle { title: title.into(), original: original.into(), year: Some(year) }
    }

    fn item(id: &str, title: &str, year: Option<i32>) -> CatalogTitle {
        CatalogTitle { id: id.into(), title: title.into(), year }
    }

    #[test]
    fn provider_spellings_normalise_to_the_tmdb_title() {
        for raw in ["EN - The Matrix (1999) [4K]", "4K | EN - The Matrix", "|EN| The Matrix FHD", "The Matrix 1999", "THE MATRIX", "The Matrix (Multi-Sub)"] {
            assert_eq!(normalize_title(raw), "matrix", "{raw}");
        }
        assert_eq!(normalize_title("Fast & Furious"), normalize_title("Fast and Furious"));
        assert_eq!(normalize_title("Mission: Impossible"), "mission impossible");
        assert_eq!(normalize_title("Amélie"), "amélie");
        assert_eq!(normalize_title("2012"), "2012");
    }

    #[test]
    fn searchable_titles_drop_tags() {
        assert_eq!(searchable_title("EN - The Matrix (1999) [4K]"), "The Matrix");
        assert_eq!(searchable_title("|NO| Kon-Tiki"), "Kon-Tiki");
        assert_eq!(searchable_title("The Matrix HD"), "The Matrix");
        assert_eq!(searchable_title("The Matrix 1999"), "The Matrix");
        assert_eq!(searchable_title("Dune (2021) FHD"), "Dune");
        assert_eq!(searchable_title("1917"), "1917");
        assert_eq!(searchable_title("Orange Justice NORDIC REPACK (2026)"), "Orange Justice");
        assert_eq!(searchable_title("The French"), "The French");
    }

    #[test]
    fn matching_respects_years_order_and_original_titles() {
        let catalog =
            [item("old", "EN - Dune (1984)", None), item("new", "Dune", Some(2021)), item("any", "Heat", None), item("de", "Das Boot", Some(1981))];
        let wanted = [want("Heat", "Heat", 1995), want("Dune", "Dune", 2021), want("The Boat", "Das Boot", 1981), want("Missing", "Missing", 2000)];
        assert_eq!(match_catalog(&catalog, &wanted), ["any", "new", "de"]);
        // A remake must not stand in for the original.
        assert!(match_catalog(&catalog[..1], &[want("Dune", "Dune", 2021)]).is_empty());
    }

    #[test]
    fn pages_keep_western_titles() {
        let body = json!({"results": [
            {"title": "Heat", "original_title": "Heat", "original_language": "en", "release_date": "1995-12-15"},
            {"name": "Sacred Games", "original_name": "Sacred Games", "original_language": "hi", "first_air_date": "2018-07-06"},
            {"name": "Borgen", "original_name": "Borgen", "original_language": "da", "first_air_date": ""},
        ]});
        let titles = parse_page(&body).unwrap();
        assert_eq!(titles, [want("Heat", "Heat", 1995), TmdbTitle { title: "Borgen".into(), original: "Borgen".into(), year: None }]);
        let lists = vec![TmdbList { name: "Trending movies".into(), kind: CategoryKind::Vod, titles }];
        assert_eq!(decode_lists(&encode_lists(&lists)).unwrap(), lists);
    }

    #[test]
    fn the_version_matches_pubspec() {
        let pubspec = include_str!("../../pubspec.yaml");
        let line = pubspec.lines().find_map(|l| l.strip_prefix("version: ")).unwrap();
        assert_eq!(line.split('+').next().unwrap().trim(), APP_VERSION, "update APP_VERSION with pubspec.yaml");
    }

    #[test]
    fn newer_versions() {
        assert!(is_newer_version("v1.10.0", "1.9.0"));
        assert!(is_newer_version("1.0.1", "1.0.0"));
        assert!(!is_newer_version("v1.0.0", "1.0.0"));
        assert!(!is_newer_version("1.0", "1.0.0"));
        assert!(!is_newer_version("0.9.9", "1.0.0"));
    }
}
