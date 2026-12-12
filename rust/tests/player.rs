//! Drives the real libmpv against a local stream server, like the Flutter app's
//! `integration_test/player_test.dart`. Needs `libmpv-2.dll` beside the test
//! executable (`target/<profile>/deps`); without it each test says so and passes.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use cloud_iptv::player::{BufferProfile, Player, PlayerState};

/// 50s of Big Buck Bunny (CC BY 3.0, Blender Foundation) as H.264/AAC MPEG-TS.
const SAMPLE: &[u8] = include_bytes!("../../integration_test/fixtures/sample.ts");
const SAMPLE_SECONDS: usize = 50;

/// Replays the sample like an IPTV server: an initial burst, then real time.
/// `/dead` answers 404, `/drop` closes after 8s, `/live` keeps going.
struct StreamServer {
    port: u16,
    hits: Arc<Mutex<HashMap<String, usize>>>,
}

impl StreamServer {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let hits = Arc::new(Mutex::new(HashMap::new()));
        let counter = hits.clone();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let counter = counter.clone();
                thread::spawn(move || serve(stream, &counter));
            }
        });
        Self { port, hits }
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    fn count(&self, path: &str) -> usize {
        self.hits.lock().unwrap().get(path).copied().unwrap_or(0)
    }
}

fn serve(stream: TcpStream, hits: &Mutex<HashMap<String, usize>>) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut request = String::new();
    reader.read_line(&mut request).unwrap_or(0);
    let path = request.split_whitespace().nth(1).unwrap_or("/").to_string();
    // Drain the headers.
    let mut line = String::new();
    while reader.read_line(&mut line).is_ok_and(|n| n > 2) {
        line.clear();
    }
    *hits.lock().unwrap().entry(path.clone()).or_default() += 1;
    let mut out = stream;
    if path == "/dead" {
        let _ = out.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        return;
    }
    let _ = out.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: video/mp2t\r\nConnection: close\r\n\r\n");
    let per_second = SAMPLE.len() / SAMPLE_SECONDS / 188 * 188;
    let per_tick = per_second / 10 / 188 * 188;
    let end = if path == "/live" { SAMPLE.len() } else { per_second * 8 };
    let burst = per_second * 5;
    if out.write_all(&SAMPLE[..burst]).is_err() {
        return;
    }
    let mut i = burst;
    while i + per_tick <= end {
        if out.write_all(&SAMPLE[i..i + per_tick]).is_err() {
            return; // The player hung up.
        }
        i += per_tick;
        thread::sleep(Duration::from_millis(100));
    }
}

fn player() -> Option<Player> {
    match Player::new(true, BufferProfile::Medium, 0.0, || {}) {
        Ok(p) => {
            // No window here: decode audio only, the clock still runs.
            p.mpv.set("vid", "no");
            Some(p)
        }
        Err(e) => {
            eprintln!("skipped, libmpv is not available: {e}");
            None
        }
    }
}

fn until(player: &Player, timeout: Duration, done: impl Fn(&PlayerState) -> bool) -> PlayerState {
    let deadline = Instant::now() + timeout;
    loop {
        let state = player.state();
        if done(&state) {
            return state;
        }
        assert!(Instant::now() < deadline, "timed out at {state:?}");
        thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn plays_a_live_stream_without_tripping_failover() {
    let Some(player) = player() else { return };
    let server = StreamServer::start();
    player.open(vec![server.url("/live")], true, None);
    let state = until(&player, Duration::from_secs(60), |s| s.position > 12.0);
    assert_eq!(server.count("/live"), 1);
    assert_eq!(state.notice, None);
}

#[test]
fn a_dead_url_fails_3_times_then_the_backup_plays() {
    let Some(player) = player() else { return };
    let server = StreamServer::start();
    player.open(vec![server.url("/dead"), server.url("/live")], true, None);
    let state = until(&player, Duration::from_secs(90), |s| s.position > 12.0);
    assert_eq!(server.count("/dead"), 3);
    assert_eq!(server.count("/live"), 1);
    assert_eq!(state.notice, None);
}

#[test]
fn gives_up_with_a_message_when_every_url_is_dead() {
    let Some(player) = player() else { return };
    let server = StreamServer::start();
    player.open(vec![server.url("/dead")], true, None);
    let state = until(&player, Duration::from_secs(60), |s| s.failed);
    assert_eq!(state.notice.as_deref(), Some("This stream is unavailable."));
    assert_eq!(server.count("/dead"), 3);
}

#[test]
fn a_dropped_live_connection_reconnects() {
    let Some(player) = player() else { return };
    let server = StreamServer::start();
    player.open(vec![server.url("/drop")], true, None);
    until(&player, Duration::from_secs(90), |_| server.count("/drop") >= 2);
}
