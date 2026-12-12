//! M3U playlist parsing, ported from `lib/services/m3u_parser.dart`.

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, BufRead, BufReader};
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;
use url::Url;

use crate::backend::{fallbacks_for, is_safe_stream_url, year_in_title};
use crate::models::*;

static ATTRIBUTE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"([A-Za-z0-9_-]+)="([^"]*)""#).unwrap());
const VOD_EXTENSIONS: [&str; 6] = [".mp4", ".mkv", ".avi", ".mov", ".wmv", ".m4v"];

/// Streams the file line by line, so a 50MB+ playlist never exists as one string.
pub fn parse_m3u_file(path: &Path, source_id: i64) -> io::Result<PlaylistData> {
    parse_m3u(BufReader::new(File::open(path)?), source_id)
}

/// Tolerates bad UTF-8, like Dart's `Utf8Decoder(allowMalformed: true)`.
pub fn parse_m3u(mut reader: impl BufRead, source_id: i64) -> io::Result<PlaylistData> {
    let mut data = PlaylistData::default();
    let mut categories: Vec<Category> = Vec::new();
    let mut category_index: HashMap<String, usize> = HashMap::new();
    let mut seen: HashMap<String, usize> = HashMap::new();
    let mut extinf: Option<String> = None;
    let mut extgrp: Option<String> = None;
    let mut buf = Vec::new();

    loop {
        buf.clear();
        if reader.read_until(b'\n', &mut buf)? == 0 {
            break;
        }
        let raw = String::from_utf8_lossy(&buf);
        // Dart's trim also strips a byte order mark.
        let line = raw.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}');

        if line.starts_with("#EXTM3U") {
            let attrs = attributes(line);
            let url = attrs.get("url-tvg").or_else(|| attrs.get("x-tvg-url"));
            if let Some(url) = url.filter(|u| !u.is_empty()) {
                data.epg_url = Some(url.split(',').next().unwrap().trim().to_string());
            }
        } else if line.starts_with("#EXTINF") {
            extinf = Some(line.to_string());
            extgrp = None;
        } else if let Some(group) = line.strip_prefix("#EXTGRP:") {
            extgrp = Some(group.trim().to_string());
        } else if !line.is_empty() && !line.starts_with('#') {
            let Some(header) = extinf.take() else { continue };
            if !is_safe_stream_url(line) {
                continue;
            }

            let (attr_part, display_name) = split_extinf(&header);
            let attrs = attributes(attr_part);
            let name = if display_name.is_empty() {
                attrs.get("tvg-name").cloned().unwrap_or_else(|| "Unnamed".into())
            } else {
                display_name.to_string()
            };
            let tvg_id = non_empty(attrs.get("tvg-id"));
            let logo = non_empty(attrs.get("tvg-logo"));
            let group = non_empty(attrs.get("group-title"))
                .or_else(|| non_empty(extgrp.as_ref()))
                .unwrap_or_else(|| "Uncategorized".into());
            let kind = if is_vod(line) { CategoryKind::Vod } else { CategoryKind::Live };

            let category_id = format!("{source_id}:{}:{group}", kind.name());
            category_index.entry(category_id.clone()).or_insert_with(|| {
                categories.push(Category {
                    id: category_id.clone(),
                    source_id,
                    name: group,
                    kind,
                });
                categories.len() - 1
            });

            // Stable across syncs, unlike tokenised URLs, so favourites survive.
            let key = format!("{}|{name}", tvg_id.as_deref().unwrap_or(""));
            let occurrence = seen.entry(key.clone()).and_modify(|n| *n += 1).or_insert(0);
            let id = match *occurrence {
                0 => format!("{source_id}:{key}"),
                n => format!("{source_id}:{key}#{n}"),
            };

            if kind == CategoryKind::Vod {
                data.vod.push(VodItem {
                    id,
                    source_id,
                    year: year_in_title(&name),
                    title: name,
                    poster_url: logo,
                    stream_url: line.to_string(),
                    category_id,
                    rating: None,
                    sort_order: data.vod.len() as i64,
                });
            } else {
                data.channels.push(PlaylistChannel {
                    id,
                    source_id,
                    name,
                    logo_url: logo,
                    stream_url: line.to_string(),
                    category_id,
                    tvg_id,
                    backend_type: BackendType::M3u,
                    sort_order: data.channels.len() as i64,
                    archive_days: 0,
                });
            }
        }
    }

    data.categories = categories;
    data.fallbacks = fallbacks_for(&data.channels, 3);
    Ok(data)
}

fn attributes(text: &str) -> HashMap<String, String> {
    ATTRIBUTE
        .captures_iter(text)
        .map(|c| (c[1].to_lowercase(), c[2].to_string()))
        .collect()
}

fn non_empty(s: Option<&String>) -> Option<String> {
    s.filter(|s| !s.is_empty()).cloned()
}

/// Splits on the first comma outside quotes: attribute values may hold commas
/// and display names may hold quotes.
fn split_extinf(line: &str) -> (&str, &str) {
    let mut quoted = false;
    for (i, c) in line.bytes().enumerate() {
        match c {
            b'"' => quoted = !quoted,
            b',' if !quoted => return (&line[..i], line[i + 1..].trim()),
            _ => {}
        }
    }
    (line, "")
}

fn is_vod(url: &str) -> bool {
    let path = Url::parse(url).map_or_else(|_| url.to_string(), |u| u.path().to_string());
    let path = path.to_lowercase();
    path.contains("/movie/")
        || path.contains("/series/")
        || VOD_EXTENSIONS.iter().any(|e| path.ends_with(e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn parse(text: &str) -> PlaylistData {
        parse_m3u(text.as_bytes(), 7).unwrap()
    }

    #[test]
    fn extracts_standard_tags_and_the_guide_url() {
        let data = parse(
            r#"#EXTM3U url-tvg="http://epg.test/a.xml,http://epg.test/b.xml"
#EXTINF:-1 tvg-id="bbc1.uk" tvg-logo="http://l.test/b.png" group-title="UK",BBC One
http://s.test/1.ts
"#,
        );
        let c = &data.channels[0];
        assert_eq!(data.channels.len(), 1);
        assert_eq!(c.name, "BBC One");
        assert_eq!(c.tvg_id.as_deref(), Some("bbc1.uk"));
        assert_eq!(c.logo_url.as_deref(), Some("http://l.test/b.png"));
        assert_eq!(c.stream_url, "http://s.test/1.ts");
        assert_eq!(c.backend_type, BackendType::M3u);
        assert_eq!(data.categories.len(), 1);
        assert_eq!(data.categories[0].name, "UK");
        assert_eq!(c.category_id, data.categories[0].id);
        assert_eq!(data.epg_url.as_deref(), Some("http://epg.test/a.xml"));
    }

    #[test]
    fn handles_commas_in_attributes_and_quotes_in_names() {
        let data = parse(
            "#EXTINF:-1 group-title=\"News, Sport\",The \"Best\" TV, HD\nhttp://s.test/1.ts\n",
        );
        assert_eq!(data.channels[0].name, "The \"Best\" TV, HD");
        assert_eq!(data.categories[0].name, "News, Sport");
    }

    #[test]
    fn never_passes_non_network_urls_to_the_player() {
        let data = parse(
            "#EXTINF:-1,Evil file\nfile:///C:/Windows/win.ini\n#EXTINF:-1,Evil edl\nedl://http://x.test/a;\n\
             #EXTINF:-1,Evil lavfi\nlavfi://color\n#EXTINF:-1,Good\nhttps://s.test/1.m3u8\n",
        );
        let names: Vec<_> = data.channels.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["Good"]);
    }

    #[test]
    fn a_skipped_entry_does_not_lend_its_header_to_the_next_url() {
        let data = parse("#EXTINF:-1,Evil\nfile:///etc/passwd\nhttp://orphan.test/1.ts\n");
        assert!(data.channels.is_empty());
    }

    #[test]
    fn separates_vod_from_live_and_uses_extgrp_as_a_fallback() {
        let data = parse(
            "#EXTINF:-1,Movie\nhttp://s.test/movie/u/p/1.mkv\n#EXTINF:-1,Live\n#EXTGRP:Fallback Group\n\
             http://s.test/live/u/p/2.ts\n",
        );
        assert_eq!(data.vod[0].title, "Movie");
        assert_eq!(data.channels[0].name, "Live");
        let cats: Vec<_> = data.categories.iter().map(|c| (c.name.as_str(), c.kind)).collect();
        assert!(cats.contains(&("Uncategorized", CategoryKind::Vod)));
        assert!(cats.contains(&("Fallback Group", CategoryKind::Live)));
    }

    #[test]
    fn ids_are_unique_and_survive_a_url_change() {
        let playlist = "#EXTINF:-1 tvg-id=\"a\",Same\nhttp://s.test/TOKEN/1.ts\n\
                        #EXTINF:-1 tvg-id=\"a\",Same\nhttp://s.test/TOKEN/2.ts\n";
        let ids = |d: PlaylistData| d.channels.into_iter().map(|c| c.id).collect::<Vec<_>>();
        let first = ids(parse(playlist));
        let second = ids(parse(&playlist.replace("TOKEN", "rotated")));
        assert_ne!(first[0], first[1]);
        assert_eq!(first, second);
    }

    #[test]
    fn channels_sharing_a_tvg_id_back_each_other_up() {
        let data = parse(
            "#EXTINF:-1 tvg-id=\"a\",One HD\nhttp://s.test/hd.ts\n#EXTINF:-1 tvg-id=\"a\",One SD\n\
             http://s.test/sd.ts\n#EXTINF:-1,No id\nhttp://s.test/none.ts\n",
        );
        let hd = &data.channels[0];
        let mine: Vec<_> = data.fallbacks.iter().filter(|f| f.channel_id == hd.id).collect();
        assert_eq!(mine.len(), 1);
        assert_eq!(mine[0].url, "http://s.test/sd.ts");
        assert_eq!(data.fallbacks.len(), 2);
    }

    #[test]
    fn parses_a_50mb_file_from_disk_tolerating_bad_utf8() {
        let dir = std::env::temp_dir().join(format!("m3u_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("big.m3u");
        let mut f = io::BufWriter::new(File::create(&path).unwrap());
        writeln!(f, "\u{feff}#EXTM3U").unwrap();
        let count = 350_000;
        for i in 0..count {
            writeln!(
                f,
                "#EXTINF:-1 tvg-id=\"ch{i}.test\" tvg-logo=\"http://logo.test/{i}.png\" \
                 group-title=\"Group {}\",Channel {i}\nhttp://stream.test/live/user/pass/{i}.ts",
                i % 40
            )
            .unwrap();
        }
        f.write_all(b"#EXTINF:-1,\xE6\nhttp://x/1\n").unwrap();
        drop(f);
        assert!(std::fs::metadata(&path).unwrap().len() > 50 * 1024 * 1024);

        let data = parse_m3u_file(&path, 1).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(data.channels.len(), count + 1);
    }
}
