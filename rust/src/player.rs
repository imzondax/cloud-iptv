//! libmpv tuned for unreliable IPTV links, plus retry and failover. Ported
//! from `lib/player/iptv_player.dart` and `failover.dart`.
//!
//! [`Supervisor`] holds the decisions and knows nothing of mpv, so tests can
//! drive it with events and a clock. [`Player`] runs it on a thread against a
//! real mpv.

use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::mpv::{self, Mpv};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailoverAction {
    Retry,
    SwitchUrl,
    GiveUp,
}

/// Walks a stream's URLs, moving on after `max_failures` consecutive failures.
pub struct FailoverPolicy {
    urls: Vec<String>,
    max_failures: u32,
    index: usize,
    failures: u32,
}

impl FailoverPolicy {
    pub fn new(urls: Vec<String>) -> Self {
        assert!(!urls.is_empty());
        Self { urls, max_failures: 3, index: 0, failures: 0 }
    }

    pub fn current_url(&self) -> &str {
        &self.urls[self.index]
    }

    pub fn failures(&self) -> u32 {
        self.failures
    }

    pub fn on_failure(&mut self) -> FailoverAction {
        self.failures += 1;
        if self.failures < self.max_failures {
            return FailoverAction::Retry;
        }
        self.failures = 0;
        if self.index + 1 >= self.urls.len() {
            return FailoverAction::GiveUp;
        }
        self.index += 1;
        FailoverAction::SwitchUrl
    }

    pub fn on_healthy(&mut self) {
        self.failures = 0;
    }
}

/// Hysteresis over the buffered time ahead of playback, so the indicator does
/// not flicker: it turns on below 1s and off again above 3s.
#[derive(Default)]
pub struct BufferGauge {
    pub is_low: bool,
}

const LOW_WATER: f64 = 1.0;
const HIGH_WATER: f64 = 3.0;

impl BufferGauge {
    pub fn update(&mut self, ahead: f64) -> bool {
        if ahead < LOW_WATER {
            self.is_low = true;
        } else if ahead >= HIGH_WATER {
            self.is_low = false;
        }
        self.is_low
    }
}

/// How the picture fills the screen, as `PictureSize` in player_view.dart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PictureSize {
    #[default]
    Fit,
    Zoom,
    Stretch,
    Wide,
    Classic,
}

impl PictureSize {
    pub const ALL: [Self; 5] = [Self::Fit, Self::Zoom, Self::Stretch, Self::Wide, Self::Classic];

    pub fn label(self) -> &'static str {
        match self {
            Self::Fit => "Fit",
            Self::Zoom => "Zoom",
            Self::Stretch => "Stretch",
            Self::Wide => "16:9",
            Self::Classic => "4:3",
        }
    }
}

/// Trades channel change speed against riding out a shaky connection. On a
/// stream arriving in real time, playback starts about 1s, 2s and 3s in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BufferProfile {
    Small,
    Medium,
    Large,
}

impl BufferProfile {
    /// As saved in the `buffer_profile` setting.
    pub fn name(self) -> &'static str {
        match self {
            Self::Small => "small",
            Self::Medium => "medium",
            Self::Large => "large",
        }
    }

    /// Medium for anything unknown, as in the Flutter app.
    pub fn from_name(name: &str) -> Self {
        match name {
            "small" => Self::Small,
            "large" => Self::Large,
            _ => Self::Medium,
        }
    }

    /// Whether to wait for the resume time of video before the first frame,
    /// and the seconds to hold before resuming after the buffer runs dry.
    fn settings(self) -> (&'static str, &'static str) {
        match self {
            Self::Small => ("no", "1"),
            Self::Medium => ("yes", "2"),
            Self::Large => ("yes", "4"),
        }
    }
}

/// What the UI shows.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PlayerState {
    /// User-facing state of the failover logic, `None` while all is well.
    pub notice: Option<String>,
    /// True once every URL has failed.
    pub failed: bool,
    pub buffering: bool,
    pub position: f64,
    pub duration: f64,
    pub paused: bool,
    pub volume: f64,
    /// A movie reached its end.
    pub completed: bool,
}

/// What mpv reported.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Event {
    Position(f64),
    CacheTime(f64),
    Duration(f64),
    PausedForCache(bool),
    Pause(bool),
    Volume(f64),
    EndOfFile,
    /// The file failed to open or broke off.
    Error,
}

/// What mpv should do.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// `start` in seconds, for a movie resumed after a reconnect.
    Load { url: String, start: Option<f64> },
    Stop,
}

const HEALTHY_AFTER: f64 = 10.0;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const STALL_TIMEOUT: Duration = Duration::from_secs(15);
/// Grace period after an mpv error. Decoder errors are routine on IPTV (one
/// corrupt frame logs one), so only an error that stops playback counts.
const ERROR_GRACE: Duration = Duration::from_secs(3);

#[derive(Default)]
pub struct Supervisor {
    policy: Option<FailoverPolicy>,
    urls: Vec<String>,
    live: bool,
    last_position: f64,
    healthy_at: Option<f64>,
    watchdog: Option<Instant>,
    reload_at: Option<Instant>,
    cache_time: f64,
    paused_for_cache: bool,
    gauge: BufferGauge,
    pub state: PlayerState,
}

impl Supervisor {
    /// A movie begins at `start` seconds, if given.
    pub fn open(&mut self, urls: Vec<String>, live: bool, start: Option<f64>, now: Instant) -> Vec<Action> {
        if urls.is_empty() {
            return Vec::new();
        }
        self.policy = Some(FailoverPolicy::new(urls.clone()));
        self.urls = urls;
        self.live = live;
        self.last_position = start.unwrap_or(0.0);
        self.reload_at = None;
        self.state.notice = None;
        self.state.failed = false;
        self.state.completed = false;
        // The last file's place, or the next title would be saved with it.
        self.state.position = self.last_position;
        self.state.duration = 0.0;
        self.load(now)
    }

    pub fn retry(&mut self, now: Instant) -> Vec<Action> {
        let (urls, start) = (self.urls.clone(), Some(self.last_position));
        self.open(urls, self.live, start, now)
    }

    pub fn stop(&mut self) -> Vec<Action> {
        self.policy = None;
        self.watchdog = None;
        self.reload_at = None;
        self.state.buffering = false;
        self.state.notice = None;
        self.state.failed = false;
        vec![Action::Stop]
    }

    /// When [`Self::tick`] next has something to do.
    pub fn next_deadline(&self) -> Option<Instant> {
        [self.watchdog, self.reload_at].into_iter().flatten().min()
    }

    pub fn tick(&mut self, now: Instant) -> Vec<Action> {
        if self.reload_at.is_some_and(|t| t <= now) {
            self.reload_at = None;
            return self.load(now);
        }
        if self.watchdog.is_some_and(|t| t <= now) {
            return self.on_failure(now);
        }
        Vec::new()
    }

    fn load(&mut self, now: Instant) -> Vec<Action> {
        let Some(policy) = &self.policy else { return Vec::new() };
        let url = policy.current_url().to_string();
        self.healthy_at = None;
        self.arm(now, CONNECT_TIMEOUT);
        // A reopened movie must not restart from the beginning.
        let start = (!self.live && self.last_position > 0.0).then_some(self.last_position);
        vec![Action::Load { url, start }]
    }

    fn arm(&mut self, now: Instant, timeout: Duration) {
        self.watchdog = Some(now + timeout);
    }

    pub fn event(&mut self, event: Event, now: Instant) -> Vec<Action> {
        match event {
            Event::Position(p) => {
                self.state.position = p;
                if self.policy.is_none() || p == self.last_position || p == 0.0 {
                    return Vec::new();
                }
                self.last_position = p;
                self.arm(now, STALL_TIMEOUT);
                self.update_buffering();
                let healthy_at = *self.healthy_at.get_or_insert(p + HEALTHY_AFTER);
                if p >= healthy_at {
                    if let Some(policy) = &mut self.policy {
                        policy.on_healthy();
                    }
                    self.state.notice = None;
                }
            }
            Event::CacheTime(t) => {
                self.cache_time = t;
                self.update_buffering();
            }
            Event::Duration(d) => self.state.duration = d,
            Event::PausedForCache(b) => {
                self.paused_for_cache = b;
                self.update_buffering();
            }
            Event::Volume(v) => self.state.volume = v,
            Event::Pause(paused) => {
                self.state.paused = paused;
                if self.policy.is_some() {
                    // A user pause must not read as a stall.
                    if paused { self.watchdog = None } else { self.arm(now, STALL_TIMEOUT) }
                }
            }
            Event::Error => {
                if self.policy.is_some() {
                    self.arm(now, ERROR_GRACE);
                }
            }
            Event::EndOfFile => {
                // A live stream has no end, so reaching one means the connection dropped.
                if self.live {
                    return self.on_failure(now);
                }
                self.watchdog = None;
                self.state.completed = true;
            }
        }
        Vec::new()
    }

    fn update_buffering(&mut self) {
        let ahead = self.cache_time - self.state.position;
        // The last seconds of a movie have nothing left to buffer.
        let near_end = !self.live && self.state.duration > 0.0 && self.state.duration - self.state.position < HIGH_WATER;
        let low = self.healthy_at.is_some() && !near_end && self.gauge.update(ahead);
        self.state.buffering = self.paused_for_cache || low;
    }

    fn on_failure(&mut self, now: Instant) -> Vec<Action> {
        let Some(policy) = &mut self.policy else { return Vec::new() };
        self.watchdog = None;
        match policy.on_failure() {
            FailoverAction::Retry => {
                self.state.notice = Some("Reconnecting…".into());
                self.reload_at = Some(now + Duration::from_secs(policy.failures().into()));
                Vec::new()
            }
            FailoverAction::SwitchUrl => {
                self.state.notice = Some("Switching to a backup stream…".into());
                self.load(now)
            }
            FailoverAction::GiveUp => {
                self.state.notice = Some("This stream is unavailable.".into());
                self.state.failed = true;
                self.state.buffering = false;
                self.policy = None;
                vec![Action::Stop]
            }
        }
    }
}

enum Command {
    Open { urls: Vec<String>, live: bool, start: Option<f64> },
    Retry,
    Stop,
    Quit,
}

/// The cache, forward and back.
const CACHE_BYTES: &str = "67108864";

/// mpv plus the supervisor thread. Commands that need no decision (pause,
/// seek, volume) go straight to mpv; the thread hears the outcome.
pub struct Player {
    pub mpv: Arc<Mpv>,
    state: Arc<Mutex<PlayerState>>,
    commands: Sender<Command>,
    thread: Option<JoinHandle<()>>,
}

impl Player {
    /// `on_change` runs on the player thread whenever the state changes.
    pub fn new(
        hardware_acceleration: bool,
        buffer: BufferProfile,
        volume: f64,
        on_change: impl Fn() + Send + 'static,
    ) -> Result<Self, String> {
        let (initial, wait) = buffer.settings();
        let volume = volume.to_string();
        let mpv = Arc::new(Mpv::new(&[
            ("vo", "libmpv"),
            ("idle", "yes"),
            ("title", "Cloud IPTV"),
            ("demuxer-max-bytes", CACHE_BYTES),
            ("demuxer-max-back-bytes", CACHE_BYTES),
            ("cache-secs", "30"),
            ("demuxer-readahead-secs", "5"),
            ("network-timeout", "10"),
            ("cache-pause-initial", initial),
            ("cache-pause-wait", wait),
            ("hwdec", if hardware_acceleration { "auto-safe" } else { "no" }),
            ("volume", &volume),
        ])?);
        for (i, (name, format)) in [
            ("time-pos", mpv::FORMAT_DOUBLE),
            ("demuxer-cache-time", mpv::FORMAT_DOUBLE),
            ("duration", mpv::FORMAT_DOUBLE),
            ("paused-for-cache", mpv::FORMAT_FLAG),
            ("pause", mpv::FORMAT_FLAG),
            ("volume", mpv::FORMAT_DOUBLE),
        ]
        .into_iter()
        .enumerate()
        {
            mpv.observe(i as u64, name, format);
        }
        let state = Arc::new(Mutex::new(PlayerState::default()));
        let (commands, receiver) = channel();
        let thread = {
            let (mpv, state) = (mpv.clone(), state.clone());
            std::thread::Builder::new()
                .name("player".into())
                .spawn(move || run(&mpv, &receiver, &state, &on_change))
                .map_err(|e| e.to_string())?
        };
        Ok(Self { mpv, state, commands, thread: Some(thread) })
    }

    fn send(&self, command: Command) {
        let _ = self.commands.send(command);
        self.mpv.wakeup();
    }

    /// A movie begins at `start` seconds, if given.
    pub fn open(&self, urls: Vec<String>, live: bool, start: Option<f64>) {
        self.send(Command::Open { urls, live, start });
    }

    pub fn retry(&self) {
        self.send(Command::Retry);
    }

    pub fn stop(&self) {
        self.send(Command::Stop);
    }

    pub fn state(&self) -> PlayerState {
        self.state.lock().unwrap().clone()
    }

    pub fn set_paused(&self, paused: bool) {
        self.mpv.set("pause", if paused { "yes" } else { "no" });
    }

    pub fn set_volume(&self, volume: f64) {
        self.mpv.set("volume", &volume.clamp(0.0, 100.0).to_string());
    }

    pub fn seek(&self, seconds: f64) {
        self.mpv.command(&["seek", &seconds.to_string(), "absolute"]);
    }

    pub fn set_hardware_acceleration(&self, enabled: bool) {
        self.mpv.set("hwdec", if enabled { "auto-safe" } else { "no" });
    }

    pub fn set_buffer_profile(&self, profile: BufferProfile) {
        let (initial, wait) = profile.settings();
        self.mpv.set("cache-pause-initial", initial);
        self.mpv.set("cache-pause-wait", wait);
    }

    pub fn set_picture(&self, picture: PictureSize) {
        // keepaspect, panscan (crop to fill), and a forced aspect ratio.
        let (keep, panscan, aspect) = match picture {
            PictureSize::Fit => ("yes", "0", "-1"),
            PictureSize::Zoom => ("yes", "1", "-1"),
            PictureSize::Stretch => ("no", "0", "-1"),
            PictureSize::Wide => ("yes", "0", "16:9"),
            PictureSize::Classic => ("yes", "0", "4:3"),
        };
        self.mpv.set("keepaspect", keep);
        self.mpv.set("panscan", panscan);
        self.mpv.set("video-aspect-override", aspect);
    }

    /// Tracks to prefer, as mpv's comma separated language codes.
    pub fn set_languages(&self, audio: &str, subtitles: &str) {
        self.mpv.set("alang", audio);
        self.mpv.set("slang", subtitles);
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.send(Command::Quit);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn run(mpv: &Mpv, commands: &Receiver<Command>, shared: &Mutex<PlayerState>, on_change: &dyn Fn()) {
    let mut supervisor = Supervisor::default();
    loop {
        let now = Instant::now();
        let mut actions = Vec::new();
        while let Ok(command) = commands.try_recv() {
            actions.extend(match command {
                Command::Open { urls, live, start } => supervisor.open(urls, live, start, now),
                Command::Retry => supervisor.retry(now),
                Command::Stop => supervisor.stop(),
                Command::Quit => return,
            });
        }
        actions.extend(supervisor.tick(now));
        apply(mpv, actions);
        publish(&supervisor, shared, on_change);

        let timeout = supervisor.next_deadline().map_or(-1.0, |d| d.saturating_duration_since(Instant::now()).as_secs_f64());
        let event = mpv.wait_event(timeout);
        let now = Instant::now();
        let reported = match (event.event_id, mpv::property(event), mpv::end_file_reason(event)) {
            (mpv::EVENT_SHUTDOWN, ..) => return,
            (_, Some((name, number, flag)), _) => match (name, number, flag) {
                ("time-pos", Some(v), _) => Some(Event::Position(v)),
                ("demuxer-cache-time", Some(v), _) => Some(Event::CacheTime(v)),
                ("duration", Some(v), _) => Some(Event::Duration(v)),
                ("volume", Some(v), _) => Some(Event::Volume(v)),
                ("paused-for-cache", _, Some(f)) => Some(Event::PausedForCache(f)),
                ("pause", _, Some(f)) => Some(Event::Pause(f)),
                _ => None,
            },
            (_, _, Some(mpv::END_FILE_EOF)) => Some(Event::EndOfFile),
            (_, _, Some(mpv::END_FILE_ERROR)) => Some(Event::Error),
            _ => None,
        };
        if let Some(event) = reported {
            let actions = supervisor.event(event, now);
            apply(mpv, actions);
        }
        publish(&supervisor, shared, on_change);
    }
}

fn apply(mpv: &Mpv, actions: Vec<Action>) {
    for action in actions {
        match action {
            Action::Load { url, start } => {
                // An option for the next file; mpv's loadfile arguments vary by version.
                mpv.set("start", &start.map_or("none".into(), |s| s.to_string()));
                mpv.command(&["loadfile", &url, "replace"]);
            }
            Action::Stop => {
                mpv.command(&["stop"]);
            }
        }
    }
}

fn publish(supervisor: &Supervisor, shared: &Mutex<PlayerState>, on_change: &dyn Fn()) {
    let mut state = shared.lock().unwrap();
    if *state != supervisor.state {
        *state = supervisor.state.clone();
        drop(state);
        on_change();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switches_after_exactly_3_consecutive_failures_then_gives_up() {
        let mut p = FailoverPolicy::new(vec!["a".into(), "b".into()]);
        assert_eq!(p.on_failure(), FailoverAction::Retry);
        assert_eq!(p.on_failure(), FailoverAction::Retry);
        assert_eq!(p.current_url(), "a");
        assert_eq!(p.on_failure(), FailoverAction::SwitchUrl);
        assert_eq!(p.current_url(), "b");
        assert_eq!(p.on_failure(), FailoverAction::Retry);
        assert_eq!(p.on_failure(), FailoverAction::Retry);
        assert_eq!(p.on_failure(), FailoverAction::GiveUp);
    }

    #[test]
    fn healthy_playback_resets_the_count() {
        let mut p = FailoverPolicy::new(vec!["a".into(), "b".into()]);
        p.on_failure();
        p.on_failure();
        p.on_healthy();
        assert_eq!(p.on_failure(), FailoverAction::Retry);
        assert_eq!(p.current_url(), "a");
    }

    #[test]
    fn buffer_gauge_has_hysteresis_between_the_water_marks() {
        let mut g = BufferGauge::default();
        assert!(!g.update(2.0));
        assert!(g.update(0.5));
        assert!(g.update(2.0));
        assert!(!g.update(3.0));
    }

    fn load(url: &str) -> Action {
        Action::Load { url: url.into(), start: None }
    }

    #[test]
    fn a_dead_stream_retries_with_growing_pauses_then_moves_to_the_backup() {
        let t0 = Instant::now();
        let mut s = Supervisor::default();
        assert_eq!(s.open(vec!["a".into(), "b".into()], true, None, t0), [load("a")]);
        assert_eq!(s.tick(t0 + Duration::from_secs(19)), []);
        // Connect timeout: wait 1s, then reload.
        let t1 = t0 + CONNECT_TIMEOUT;
        assert_eq!(s.tick(t1), []);
        assert_eq!(s.state.notice.as_deref(), Some("Reconnecting…"));
        assert_eq!(s.next_deadline(), Some(t1 + Duration::from_secs(1)));
        assert_eq!(s.tick(t1 + Duration::from_secs(1)), [load("a")]);
        // Second failure waits 2s.
        let t2 = t1 + Duration::from_secs(1) + CONNECT_TIMEOUT;
        assert_eq!(s.tick(t2), []);
        assert_eq!(s.tick(t2 + Duration::from_secs(2)), [load("a")]);
        // Third failure switches straight away.
        let t3 = t2 + Duration::from_secs(2) + CONNECT_TIMEOUT;
        assert_eq!(s.tick(t3), [load("b")]);
        assert_eq!(s.state.notice.as_deref(), Some("Switching to a backup stream…"));
    }

    #[test]
    fn giving_up_stops_and_says_so() {
        let t0 = Instant::now();
        let mut s = Supervisor::default();
        s.open(vec!["a".into()], true, None, t0);
        let mut t = t0;
        let mut last = Vec::new();
        for _ in 0..3 {
            t += CONNECT_TIMEOUT;
            last = s.tick(t);
            if let Some(reload) = s.next_deadline().filter(|_| last.is_empty()) {
                t = reload;
                s.tick(t);
            }
        }
        assert_eq!(last, [Action::Stop]);
        assert!(s.state.failed);
        assert_eq!(s.next_deadline(), None);
    }

    #[test]
    fn playback_keeps_the_watchdog_away_and_a_pause_is_not_a_stall() {
        let t0 = Instant::now();
        let mut s = Supervisor::default();
        s.open(vec!["a".into()], true, None, t0);
        s.event(Event::Position(1.0), t0 + Duration::from_secs(1));
        assert_eq!(s.next_deadline(), Some(t0 + Duration::from_secs(1) + STALL_TIMEOUT));
        s.event(Event::Pause(true), t0 + Duration::from_secs(2));
        assert_eq!(s.next_deadline(), None);
        assert_eq!(s.tick(t0 + Duration::from_secs(600)), []);
    }

    #[test]
    fn a_live_stream_ending_is_a_dropped_connection_but_a_movie_ending_is_not() {
        let t0 = Instant::now();
        let mut live = Supervisor::default();
        live.open(vec!["a".into()], true, None, t0);
        live.event(Event::EndOfFile, t0);
        assert_eq!(live.state.notice.as_deref(), Some("Reconnecting…"));

        let mut movie = Supervisor::default();
        movie.open(vec!["m".into()], false, None, t0);
        movie.event(Event::EndOfFile, t0);
        assert!(movie.state.completed);
        assert_eq!(movie.next_deadline(), None);
    }

    #[test]
    fn errors_get_a_grace_period_and_reopened_movies_resume() {
        let t0 = Instant::now();
        let mut s = Supervisor::default();
        s.open(vec!["m".into()], false, None, t0);
        s.event(Event::Position(42.0), t0);
        s.event(Event::Duration(600.0), t0);
        // The next title starts clean, so it is never saved with this place.
        let mut next = Supervisor { state: s.state.clone(), ..Supervisor::default() };
        next.open(vec!["n".into()], false, None, t0);
        assert_eq!((next.state.position, next.state.duration), (0.0, 0.0));
        s.event(Event::Error, t0);
        assert_eq!(s.next_deadline(), Some(t0 + ERROR_GRACE));
        s.tick(t0 + ERROR_GRACE);
        let reload = s.next_deadline().unwrap();
        assert_eq!(s.tick(reload), [Action::Load { url: "m".into(), start: Some(42.0) }]);
    }

    #[test]
    fn ten_healthy_seconds_clear_the_notice_and_the_failure_count() {
        let t0 = Instant::now();
        let mut s = Supervisor::default();
        s.open(vec!["a".into(), "b".into()], true, None, t0);
        s.event(Event::EndOfFile, t0);
        s.event(Event::EndOfFile, t0);
        assert_eq!(s.state.notice.as_deref(), Some("Reconnecting…"));
        s.event(Event::Position(5.0), t0);
        s.event(Event::Position(15.0), t0);
        assert_eq!(s.state.notice, None);
        // Two more drops only retry: the count started over.
        s.event(Event::EndOfFile, t0);
        s.event(Event::EndOfFile, t0);
        assert_eq!(s.state.notice.as_deref(), Some("Reconnecting…"));
    }

    #[test]
    fn buffering_shows_while_mpv_waits_or_the_buffer_runs_low() {
        let t0 = Instant::now();
        let mut s = Supervisor::default();
        s.open(vec!["a".into()], true, None, t0);
        s.event(Event::PausedForCache(true), t0);
        assert!(s.state.buffering);
        s.event(Event::PausedForCache(false), t0);
        s.event(Event::CacheTime(10.0), t0);
        s.event(Event::Position(9.0), t0);
        s.event(Event::Position(9.5), t0);
        assert!(s.state.buffering, "half a second ahead is low");
        s.event(Event::CacheTime(14.0), t0);
        assert!(!s.state.buffering);
    }
}
