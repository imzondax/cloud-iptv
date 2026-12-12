//! XMLTV guide parsing, ported from `lib/services/xmltv_parser.dart`.

use std::collections::HashSet;
use std::error::Error;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::sync::LazyLock;

use chrono::{DateTime, Duration, NaiveDate, Utc};
use flate2::bufread::GzDecoder;
use quick_xml::events::{BytesStart, Event};
use quick_xml::Reader;
use regex::Regex;

use crate::models::EpgProgram;

static XMLTV_DATE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^([0-9]{4})([0-9]{2})([0-9]{2})([0-9]{2})([0-9]{2})([0-9]{2})\s*([+-])?([0-9]{2})?([0-9]{2})?")
        .unwrap()
});

/// Accepts plain or gzipped XMLTV and streams it, keeping only programmes for
/// known channels: full guides are mostly irrelevant rows.
pub fn parse_xmltv_file(
    path: &Path,
    wanted: &HashSet<String>,
    not_before: DateTime<Utc>,
) -> Result<Vec<EpgProgram>, Box<dyn Error>> {
    parse_xmltv_maybe_gzip(BufReader::new(File::open(path)?), wanted, not_before)
}

pub fn parse_xmltv_maybe_gzip(
    mut input: impl BufRead,
    wanted: &HashSet<String>,
    not_before: DateTime<Utc>,
) -> Result<Vec<EpgProgram>, Box<dyn Error>> {
    if input.fill_buf()?.starts_with(&[0x1f, 0x8b]) {
        parse_xmltv(BufReader::new(GzDecoder::new(input)), wanted, not_before)
    } else {
        parse_xmltv(input, wanted, not_before)
    }
}

pub fn parse_xmltv(
    xml: impl BufRead,
    wanted: &HashSet<String>,
    not_before: DateTime<Utc>,
) -> Result<Vec<EpgProgram>, Box<dyn Error>> {
    let mut reader = Reader::from_reader(xml);
    let mut out = Vec::new();
    let mut buf = Vec::new();
    let mut channel: Option<String> = None;
    let (mut start, mut stop) = (None, None);
    let (mut title, mut description): (Option<String>, Option<String>) = (None, None);
    let mut field: Option<&'static str> = None;
    let mut text = String::new();

    loop {
        match reader.read_event_into(&mut buf)? {
            Event::Start(e) if e.name().as_ref() == b"programme" => {
                channel = attr(&e, b"channel");
                start = parse_xmltv_date(attr(&e, b"start").as_deref());
                stop = parse_xmltv_date(attr(&e, b"stop").as_deref());
                title = None;
                description = None;
            }
            Event::Start(e) if channel.is_some() => {
                field = match e.name().as_ref() {
                    b"title" => Some("title"),
                    b"desc" => Some("desc"),
                    _ => field,
                };
                text.clear();
            }
            // Text arrives in pieces around entities and CDATA, so collect it.
            Event::Text(t) if field.is_some() => {
                let raw = String::from_utf8_lossy(&t);
                text.push_str(&quick_xml::escape::unescape(&raw).unwrap_or(raw.clone()));
            }
            Event::CData(t) if field.is_some() => text.push_str(&String::from_utf8_lossy(&t)),
            Event::End(e) if matches!(e.name().as_ref(), b"title" | b"desc") => {
                let slot = if field == Some("title") { &mut title } else { &mut description };
                if field.is_some() && slot.is_none() && !text.is_empty() {
                    *slot = Some(std::mem::take(&mut text));
                }
                field = None;
            }
            Event::End(e) if e.name().as_ref() == b"programme" => {
                if let (Some(ch), Some(t), Some(s), Some(e)) =
                    (channel.take(), title.take(), start, stop)
                {
                    if wanted.contains(&ch) && e > not_before {
                        out.push(EpgProgram {
                            channel_id: ch,
                            title: t,
                            start_time: s,
                            stop_time: e,
                            description: description.take(),
                        });
                    }
                }
                channel = None;
            }
            Event::Eof => break,
            _ => {}
        }
        buf.clear();
    }
    Ok(out)
}

fn attr(e: &BytesStart, name: &[u8]) -> Option<String> {
    let a = e.attributes().flatten().find(|a| a.key.as_ref() == name)?;
    let raw = String::from_utf8_lossy(&a.value);
    Some(quick_xml::escape::unescape(&raw).map_or_else(|_| raw.to_string(), |v| v.into_owned()))
}

/// `20240101120000 +0100` to UTC. A missing offset means UTC, per the XMLTV DTD.
pub fn parse_xmltv_date(value: Option<&str>) -> Option<DateTime<Utc>> {
    let m = XMLTV_DATE.captures(value?.trim())?;
    let n = |i: usize| m[i].parse::<u32>().unwrap();
    let utc = NaiveDate::from_ymd_opt(n(1) as i32, n(2), n(3))?
        .and_hms_opt(n(4), n(5), n(6))?
        .and_utc();
    let (Some(sign), Some(_)) = (m.get(7), m.get(8)) else { return Some(utc) };
    let offset = Duration::hours(n(8) as i64)
        + Duration::minutes(m.get(9).map_or(0, |_| n(9) as i64));
    Some(if sign.as_str() == "+" { utc - offset } else { utc + offset })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use std::io::Write;

    const GUIDE: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<tv>
  <channel id="a"><display-name>Not a programme title</display-name></channel>
  <programme start="20300101120000 +0100" stop="20300101130000 +0100" channel="a">
    <title lang="en">News &amp; Weather</title>
    <title lang="no">Nyheter</title>
    <desc><![CDATA[Daily <news>]]></desc>
  </programme>
  <programme start="20300101120000 +0000" stop="20300101130000 +0000" channel="other">
    <title>Unwanted</title>
  </programme>
  <programme start="20000101120000 +0000" stop="20000101130000 +0000" channel="a">
    <title>Expired</title>
  </programme>
  <programme start="garbage" stop="20300101130000 +0000" channel="a">
    <title>Bad date</title>
  </programme>
</tv>"#;

    fn wanted() -> HashSet<String> {
        HashSet::from(["a".to_string()])
    }

    fn not_before() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2029, 1, 1, 0, 0, 0).unwrap()
    }

    #[test]
    fn keeps_only_wanted_current_well_formed_programmes() {
        let programs = parse_xmltv(GUIDE.as_bytes(), &wanted(), not_before()).unwrap();
        assert_eq!(programs.len(), 1);
        let p = &programs[0];
        assert_eq!(p.title, "News & Weather");
        assert_eq!(p.description.as_deref(), Some("Daily <news>"));
        assert_eq!(p.start_time, Utc.with_ymd_and_hms(2030, 1, 1, 11, 0, 0).unwrap());
    }

    #[test]
    fn parses_dates_with_and_without_offsets() {
        assert_eq!(
            parse_xmltv_date(Some("20240101120000 -0530")),
            Some(Utc.with_ymd_and_hms(2024, 1, 1, 17, 30, 0).unwrap())
        );
        assert_eq!(
            parse_xmltv_date(Some("20240101120000")),
            Some(Utc.with_ymd_and_hms(2024, 1, 1, 12, 0, 0).unwrap())
        );
        assert_eq!(parse_xmltv_date(Some("nonsense")), None);
        assert_eq!(parse_xmltv_date(None), None);
    }

    #[test]
    fn reads_plain_and_gzipped_files() {
        let dir = std::env::temp_dir().join(format!("xmltv_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let plain = dir.join("g.xml");
        std::fs::write(&plain, GUIDE).unwrap();
        let zipped = dir.join("g.xml.gz");
        let mut gz = flate2::write::GzEncoder::new(File::create(&zipped).unwrap(), Default::default());
        gz.write_all(GUIDE.as_bytes()).unwrap();
        gz.finish().unwrap();

        for f in [&plain, &zipped] {
            assert_eq!(parse_xmltv_file(f, &wanted(), not_before()).unwrap().len(), 1);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
