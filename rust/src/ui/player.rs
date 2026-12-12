//! The player screen and what is playing, ported from
//! `lib/ui/player_screen.dart` and `ActiveStream` in providers.dart.
//!
//! shortcut: no audio and subtitle track menu yet (needs mpv's track-list),
//! and no up-next for episodes (step 4, with movies and series).

use std::time::{Duration, Instant};

use cloud_iptv::models::{BackendType, EpgProgram, PlaylistChannel, VodItem};
use cloud_iptv::player::PictureSize;
use cloud_iptv::secrets::playable_urls;
use cloud_iptv::xtream::catch_up_url;
use cloud_iptv::video::VideoView;
use eframe::egui::{self, Color32, Key, Pos2, Rect, RichText, Sense, Ui, Vec2};

use super::Shared;
use super::sources::{AUDIO_KEY, SUBTITLE_KEY};
use super::theme::{self, ACCENT, ACCENT_INK, ACCENT_SOFT, LINE, MUTED, PANEL};
use super::widgets::{self, clock, progress_of};

pub const VOLUME_KEY: &str = "volume";
const HIDE_AFTER: Duration = Duration::from_secs(3);
/// Long enough that channel surfing does not fill the history.
const COUNTS_AS_WATCHED: Duration = Duration::from_secs(10);
const SOFT_TEXT: Color32 = Color32::from_rgb(0xD5, 0xDB, 0xE3);

pub struct NowPlaying {
    pub title: String,
    pub channel: Option<PlaylistChannel>,
    /// The channels previous, next and the drawer move through.
    pub playlist: Vec<PlaylistChannel>,
    /// The movie or episode playing, whose place is saved.
    pub vod: Option<VodItem>,
    /// Episodes to continue with, in order.
    pub up_next: Vec<VodItem>,
}

#[derive(Debug, PartialEq)]
pub enum ProgressAction {
    Save,
    Clear,
    Ignore,
}

/// Under 30s is a false start, and the last 5% is the credits: those count as
/// finished, or the title would linger in Keep watching.
pub fn progress_action(position: f64, duration: f64, completed: bool) -> ProgressAction {
    if completed {
        ProgressAction::Clear
    } else if duration <= 0.0 {
        ProgressAction::Ignore
    } else if position >= duration * 0.95 {
        ProgressAction::Clear
    } else if position < 30.0 {
        ProgressAction::Ignore
    } else {
        ProgressAction::Save
    }
}

const SAVE_EVERY: Duration = Duration::from_secs(15);
const UP_NEXT_AFTER: u64 = 8;

#[derive(Default)]
pub struct PlayerScreen {
    pub playing: Option<NowPlaying>,
    last_channel: Option<PlaylistChannel>,
    /// Opened once the video surface exists, or the first frame never shows.
    pending: Option<(Vec<String>, bool, Option<f64>)>,
    saved_at: Option<Instant>,
    /// When the episode ended, for the up-next countdown.
    ended_at: Option<Instant>,
    /// The title whose up-next was cancelled.
    up_next_cancelled: Option<String>,
    watched: Option<(String, Instant)>,
    awake_until: Option<Instant>,
    drawer: bool,
    fullscreen: bool,
    picture: PictureSize,
    sleep: Option<(u32, Instant)>,
    /// A seek bar drag in progress, in seconds.
    dragging: Option<f64>,
    /// The volume before muting. Muting is volume 0, as in the Flutter app,
    /// which saves it that way.
    unmute_to: Option<f64>,
}

/// The next channel, wrapping at both ends.
pub fn step_channel<'a>(playlist: &'a [PlaylistChannel], current: Option<&str>, delta: i64) -> Option<&'a PlaylistChannel> {
    if playlist.is_empty() {
        return None;
    }
    let index = playlist.iter().position(|c| Some(c.id.as_str()) == current).map_or(-1, |i| i as i64);
    playlist.get((index + delta).rem_euclid(playlist.len() as i64) as usize)
}

/// `h:mm:ss`, or `m:ss` under an hour.
pub fn format_position(seconds: f64) -> String {
    let s = seconds.max(0.0) as u64;
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

impl PlayerScreen {
    pub fn play_channel(&mut self, shared: &mut Shared, channel: PlaylistChannel, playlist: Option<Vec<PlaylistChannel>>) {
        self.save_progress(shared);
        if let Some(current) = self.playing.as_ref().and_then(|p| p.channel.as_ref()) {
            if current.id != channel.id {
                self.last_channel = Some(current.clone());
            }
        }
        let playlist = playlist.or_else(|| self.playing.take().map(|p| p.playlist)).unwrap_or_else(|| vec![channel.clone()]);
        let db = &shared.db;
        let urls = std::iter::once(channel.stream_url.clone()).chain(db.fallback_urls(&channel.id).unwrap_or_default()).collect();
        let urls = playable_urls(db, &shared.secrets, channel.source_id, urls).unwrap_or_default();
        self.watched = Some((channel.id.clone(), Instant::now()));
        self.playing = Some(NowPlaying { title: channel.name.clone(), channel: Some(channel), playlist, vod: None, up_next: Vec::new() });
        self.start(shared, urls, true, None);
    }

    /// Replays `program` from the provider's archive.
    pub fn play_catch_up(&mut self, shared: &mut Shared, channel: &PlaylistChannel, program: &EpgProgram) {
        let Some(url) = catch_up_url(channel, program) else { return };
        let urls = playable_urls(&shared.db, &shared.secrets, channel.source_id, vec![url]).unwrap_or_default();
        self.watched = None;
        self.save_progress(shared);
        self.playing = Some(NowPlaying { title: program.title.clone(), channel: None, playlist: Vec::new(), vod: None, up_next: Vec::new() });
        self.start(shared, urls, false, None);
    }

    /// Plays a movie or episode from where it was left.
    pub fn play_vod(&mut self, shared: &mut Shared, item: VodItem, up_next: Vec<VodItem>) {
        // The episode ending here may not have hit a save tick since it finished.
        self.save_progress(shared);
        let start = shared.db.progress(&item.id).ok().flatten().map(|d| d.as_secs_f64());
        let urls = playable_urls(&shared.db, &shared.secrets, item.source_id, vec![item.stream_url.clone()]).unwrap_or_default();
        self.watched = None;
        self.ended_at = None;
        self.playing = Some(NowPlaying { title: item.title.clone(), channel: None, playlist: Vec::new(), vod: Some(item), up_next });
        self.start(shared, urls, false, start);
    }

    fn save_progress(&mut self, shared: &Shared) {
        let Some(item) = self.playing.as_ref().and_then(|p| p.vod.as_ref()) else { return };
        let state = shared.player.state();
        let db = &shared.db;
        let _ = match progress_action(state.position, state.duration, state.completed) {
            ProgressAction::Save => db.save_progress(
                item,
                Duration::from_secs_f64(state.position.max(0.0)),
                Duration::from_secs_f64(state.duration.max(0.0)),
            ),
            ProgressAction::Clear => db.clear_progress(&item.id),
            ProgressAction::Ignore => Ok(()),
        };
        self.saved_at = Some(Instant::now());
    }

    fn play_next(&mut self, shared: &mut Shared) {
        let Some(playing) = &self.playing else { return };
        let mut next = playing.up_next.clone();
        if next.is_empty() {
            return;
        }
        let first = next.remove(0);
        self.play_vod(shared, first, next);
    }

    fn start(&mut self, shared: &Shared, urls: Vec<String>, live: bool, start: Option<f64>) {
        let setting = |key| shared.db.setting(key).ok().flatten().unwrap_or_default();
        shared.player.set_languages(&setting(AUDIO_KEY), &setting(SUBTITLE_KEY));
        self.pending = Some((urls, live, start));
        self.saved_at = Some(Instant::now());
        self.wake();
    }

    fn step(&mut self, shared: &mut Shared, delta: i64) {
        let Some(playing) = &self.playing else { return };
        let current = playing.channel.as_ref().map(|c| c.id.as_str());
        if let Some(next) = step_channel(&playing.playlist, current, delta).cloned() {
            self.play_channel(shared, next, None);
        }
        self.wake();
    }

    pub fn stop(&mut self, shared: &Shared) {
        self.save_progress(shared);
        self.playing = None;
        self.pending = None;
        self.drawer = false;
        self.sleep = None;
        shared.player.stop();
        let _ = shared.db.save_setting(VOLUME_KEY, &shared.player.state().volume.to_string());
        if self.fullscreen {
            self.fullscreen = false;
        }
    }

    fn toggle_mute(&mut self, shared: &Shared, volume: f64) {
        if volume > 0.0 {
            self.unmute_to = Some(volume);
            shared.player.set_volume(0.0);
        } else {
            shared.player.set_volume(self.unmute_to.unwrap_or(100.0));
        }
        self.wake();
    }

    fn wake(&mut self) {
        self.awake_until = Some(Instant::now() + HIDE_AFTER);
    }

    pub fn fullscreen(&self) -> bool {
        self.playing.is_some() && self.fullscreen
    }

    pub fn show(&mut self, ui: &mut Ui, shared: &mut Shared, video: &mut VideoView) {
        let ctx = ui.ctx().clone();
        if let Some((urls, live, start)) = self.pending.take() {
            if video.ready() {
                shared.player.open(urls, live, start);
            } else {
                self.pending = Some((urls, live, start));
                ctx.request_repaint();
            }
        }
        if let Some((id, at)) = &self.watched {
            if at.elapsed() >= COUNTS_AS_WATCHED {
                let _ = shared.db.mark_channel_watched(id);
                self.watched = None;
            } else {
                ctx.request_repaint_after(COUNTS_AS_WATCHED - at.elapsed());
            }
        }
        if let Some((_, until)) = self.sleep {
            if Instant::now() >= until {
                self.stop(shared);
                return;
            }
        }
        if self.saved_at.is_some_and(|t| t.elapsed() >= SAVE_EVERY) {
            self.save_progress(shared);
        }
        let state = shared.player.state();
        self.keys(ui, shared, state.position, state.paused, state.volume);
        if self.playing.is_none() {
            return;
        }

        let rect = ui.max_rect();
        let response = ui.interact(rect, egui::Id::unique("player video"), Sense::click());
        video.paint(ui, rect);
        if ui.input(|i| i.pointer.delta() != Vec2::ZERO) {
            self.wake();
        }
        if response.double_clicked() {
            self.fullscreen = !self.fullscreen;
        } else if response.clicked() {
            if self.controls_visible() { self.awake_until = None } else { self.wake() }
        }
        // Wheel for volume, unless it is scrolling the channel list.
        let scroll: f32 = ui.input(|i| {
            i.events.iter().map(|e| if let egui::Event::MouseWheel { delta, .. } = e { delta.y } else { 0.0 }).sum()
        });
        if scroll != 0.0 && response.hovered() && !self.drawer {
            shared.player.set_volume(state.volume + if scroll > 0.0 { 5.0 } else { -5.0 });
            self.wake();
        }

        badge(ui, rect, &state);
        let visible = self.controls_visible();
        if visible {
            if let Some(until) = self.awake_until {
                ctx.request_repaint_after(until.saturating_duration_since(Instant::now()));
            }
            self.top_bar(ui, shared, rect);
            self.bottom_bar(ui, shared, rect, &state);
        } else {
            ctx.set_cursor_icon(egui::CursorIcon::None);
        }
        if self.drawer {
            self.channel_drawer(ui, shared, rect);
        }
        self.up_next(ui, shared, rect, state.completed);
        if state.failed {
            self.unavailable(ui, shared, rect);
        }
    }

    /// Counts down to the next episode once one has finished.
    fn up_next(&mut self, ui: &mut Ui, shared: &mut Shared, screen: Rect, completed: bool) {
        let Some(playing) = &self.playing else { return };
        let Some(next) = playing.up_next.first() else { return };
        if !completed || self.up_next_cancelled.as_deref() == Some(playing.title.as_str()) {
            self.ended_at = None;
            return;
        }
        let ended = *self.ended_at.get_or_insert_with(Instant::now);
        let left = UP_NEXT_AFTER.saturating_sub(ended.elapsed().as_secs());
        if left == 0 {
            self.play_next(shared);
            return;
        }
        ui.ctx().request_repaint_after(Duration::from_millis(250));
        let card = Rect::from_min_size(screen.right_bottom() - Vec2::new(24.0 + 340.0, 24.0 + 150.0), Vec2::new(340.0, 150.0));
        let title = next.title.clone();
        let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(card));
        egui::Frame::new().fill(PANEL).stroke(egui::Stroke::new(1.0, LINE)).corner_radius(14).inner_margin(18).show(&mut ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(format!("Up next in {left}")).size(13.0).color(MUTED));
            ui.add(egui::Label::new(theme::heading(&title, 18.0)).truncate());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if theme::filled(ui, "Play now", true).clicked() {
                    self.play_next(shared);
                } else if theme::outlined(ui, "Cancel", true).clicked() {
                    self.up_next_cancelled = self.playing.as_ref().map(|p| p.title.clone());
                }
            });
        });
    }

    fn controls_visible(&self) -> bool {
        self.drawer || self.awake_until.is_some_and(|t| Instant::now() < t)
    }

    fn keys(&mut self, ui: &Ui, shared: &mut Shared, position: f64, paused: bool, volume: f64) {
        if ui.ctx().egui_wants_keyboard_input() {
            return;
        }
        let pressed = |key| ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, key));
        let live = self.playing.as_ref().is_some_and(|p| p.channel.is_some());
        let can_step = self.playing.as_ref().is_some_and(|p| p.playlist.len() > 1);
        if pressed(Key::Space) {
            shared.player.set_paused(!paused);
            self.wake();
        }
        if pressed(Key::F) {
            self.fullscreen = !self.fullscreen;
        }
        if pressed(Key::Escape) {
            if self.fullscreen { self.fullscreen = false } else { self.stop(shared) }
        }
        if pressed(Key::M) {
            self.toggle_mute(shared, volume);
        }
        if can_step && pressed(Key::ArrowUp) {
            self.step(shared, -1);
        }
        if can_step && pressed(Key::ArrowDown) {
            self.step(shared, 1);
        }
        if live && pressed(Key::Backspace) {
            if let Some(channel) = self.last_channel.clone() {
                self.play_channel(shared, channel, None);
            }
        }
        if !live && pressed(Key::ArrowLeft) {
            shared.player.seek((position - 10.0).max(0.0));
            self.wake();
        }
        if !live && pressed(Key::ArrowRight) {
            shared.player.seek(position + 10.0);
            self.wake();
        }
    }

    fn top_bar(&mut self, ui: &mut Ui, shared: &mut Shared, screen: Rect) {
        let rect = Rect::from_min_size(screen.min, Vec2::new(screen.width(), 120.0));
        gradient(ui, rect, Color32::from_black_alpha(0xC8), Color32::TRANSPARENT);
        let mut bar = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(Rect::from_min_size(rect.min + Vec2::new(24.0, 20.0), Vec2::new(rect.width() - 48.0, 44.0)))
                .layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        if control(&mut bar, Icon::Back, "Back", false, true).clicked() {
            self.stop(shared);
            return;
        }
        bar.add_space(10.0);
        let Some(playing) = &self.playing else { return };
        let program = playing.channel.as_ref().and_then(|c| shared.current_program(c));
        if let Some(c) = &playing.channel {
            widgets::channel_logo(&mut bar, &mut shared.images, c, 44.0);
            bar.add_space(6.0);
        }
        // Painted, so the text block centres on the back button's middle.
        let (rect, _) = bar.allocate_exact_size(Vec2::new(bar.available_width(), 44.0), Sense::hover());
        let one_line = |text: &str, font: egui::FontId, color: Color32| {
            let mut job = egui::text::LayoutJob::single_section(text.to_string(), egui::TextFormat::simple(font, color));
            job.wrap = egui::text::TextWrapping { max_width: rect.width(), max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
            bar.fonts_mut(|f| f.layout_job(job))
        };
        let title = one_line(&playing.title, theme::heading_font(20.0), Color32::WHITE);
        let sub = program.map(|p| one_line(&p.title, egui::FontId::proportional(13.0), SOFT_TEXT));
        let height = title.size().y + sub.as_ref().map_or(0.0, |g| 2.0 + g.size().y);
        let mut y = rect.center().y - height / 2.0;
        let title_h = title.size().y;
        bar.painter().galley(Pos2::new(rect.left(), y), title, Color32::WHITE);
        if let Some(sub) = sub {
            y += title_h + 2.0;
            bar.painter().galley(Pos2::new(rect.left(), y), sub, SOFT_TEXT);
        }
    }

    fn bottom_bar(&mut self, ui: &mut Ui, shared: &mut Shared, screen: Rect, state: &cloud_iptv::player::PlayerState) {
        let rect = Rect::from_min_max(Pos2::new(screen.left(), screen.bottom() - 170.0), screen.max);
        gradient(ui, rect, Color32::TRANSPARENT, Color32::from_black_alpha(0xD9));
        let inner = Rect::from_min_max(rect.min + Vec2::new(24.0, 64.0), rect.max - Vec2::new(24.0, 20.0));
        let mut bar = ui.new_child(egui::UiBuilder::new().max_rect(inner).layout(egui::Layout::top_down(egui::Align::Min)));
        let Some(playing) = &self.playing else { return };
        let channel = playing.channel.clone();
        let can_step = playing.playlist.len() > 1;

        match &channel {
            Some(c) => {
                if let Some(p) = shared.current_program(c) {
                    program_bar(&mut bar, &p);
                }
            }
            None => self.seek_bar(&mut bar, shared, state),
        }
        bar.add_space(6.0);
        // One row, everything centred on it.
        bar.allocate_ui_with_layout(Vec2::new(bar.available_width(), 56.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            if can_step && control(ui, Icon::Previous, "Previous channel", false, false).clicked() {
                self.step(shared, -1);
            }
            if play_button(ui, state.paused).clicked() {
                shared.player.set_paused(!state.paused);
            }
            if can_step && control(ui, Icon::Next, "Next channel", false, false).clicked() {
                self.step(shared, 1);
            }
            ui.add_space(6.0);
            if channel.is_some() {
                widgets::live_pill(ui);
            } else if control(ui, Icon::StartOver, "Start over", false, false).clicked() {
                shared.player.seek(0.0);
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let full = if self.fullscreen { "Exit full screen" } else { "Full screen" };
                let icon = if self.fullscreen { Icon::ExitFullscreen } else { Icon::Fullscreen };
                if control(ui, icon, full, false, false).clicked() {
                    self.fullscreen = !self.fullscreen;
                }
                if can_step && control(ui, Icon::List, "Channel list", self.drawer, false).clicked() {
                    self.drawer = !self.drawer;
                    self.wake();
                }
                self.sleep_menu(ui);
                let picture = self.picture;
                let button = control(ui, Icon::Picture, "Picture size", picture != PictureSize::Fit, false);
                menu(&button, |ui| {
                    for p in PictureSize::ALL {
                        if ui.selectable_label(p == picture, p.label()).clicked() {
                            self.picture = p;
                            shared.player.set_picture(p);
                            ui.close();
                        }
                    }
                });
                // A divider between the menus and the sound controls.
                ui.add_space(6.0);
                let (line, _) = ui.allocate_exact_size(Vec2::new(1.0, 24.0), Sense::hover());
                ui.painter().vline(line.center().x, line.y_range(), egui::Stroke::new(1.0, Color32::from_white_alpha(0x30)));
                ui.add_space(6.0);
                if let Some(volume) = volume_slider(ui, state.volume.clamp(0.0, 100.0)) {
                    shared.player.set_volume(volume);
                    self.wake();
                }
                let muted = state.volume == 0.0;
                let icon = if muted { Icon::Muted } else { Icon::Volume };
                if control(ui, icon, if muted { "Unmute" } else { "Mute" }, false, false).clicked() {
                    self.toggle_mute(shared, state.volume);
                }
            });
        });
    }

    fn sleep_menu(&mut self, ui: &mut Ui) {
        let minutes = self.sleep.map_or(0, |(m, _)| m);
        let button = control(ui, Icon::Moon, "Sleep timer", minutes > 0, false);
        menu(&button, |ui| {
            for m in [0, 15, 30, 60, 90] {
                let label = if m == 0 { "Off".to_string() } else { format!("{m} minutes") };
                if ui.selectable_label(m == minutes, label).clicked() {
                    self.sleep = (m > 0).then(|| (m, Instant::now() + Duration::from_secs(u64::from(m) * 60)));
                    ui.close();
                }
            }
        });
    }

    fn seek_bar(&mut self, ui: &mut Ui, shared: &Shared, state: &cloud_iptv::player::PlayerState) {
        if state.duration <= 0.0 {
            return;
        }
        ui.horizontal(|ui| {
            let mut value = self.dragging.unwrap_or(state.position.clamp(0.0, state.duration));
            ui.label(RichText::new(format_position(value)).size(13.0).color(SOFT_TEXT));
            let total = format_position(state.duration);
            ui.style_mut().visuals.selection.bg_fill = ACCENT;
            ui.spacing_mut().slider_width = ui.available_width() - 70.0;
            let slider = ui.add(egui::Slider::new(&mut value, 0.0..=state.duration).show_value(false));
            if slider.dragged() || slider.changed() {
                self.dragging = Some(value);
                self.wake();
            }
            if slider.drag_stopped() || (slider.changed() && !slider.dragged()) {
                shared.player.seek(value);
                self.dragging = None;
            }
            ui.label(RichText::new(total).size(13.0).color(SOFT_TEXT));
        });
    }

    fn channel_drawer(&mut self, ui: &mut Ui, shared: &mut Shared, screen: Rect) {
        let rect = Rect::from_min_max(Pos2::new(screen.right() - 340.0, screen.top()), screen.max);
        ui.painter().rect_filled(rect, 0.0, Color32::from_rgba_unmultiplied(0x0E, 0x11, 0x16, 0xF2));
        ui.painter().vline(rect.left(), rect.y_range(), egui::Stroke::new(1.0, LINE));
        let mut drawer = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink2(Vec2::new(16.0, 18.0))));
        drawer.horizontal(|ui| {
            ui.add_space(8.0);
            ui.label(theme::heading("Channels", 20.0));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if theme::icon(ui, "×", "Close channel list", MUTED).clicked() {
                    self.drawer = false;
                }
            });
        });
        let Some(playing) = &self.playing else { return };
        let current = playing.channel.as_ref().map(|c| c.id.clone());
        let mut pick = None;
        egui::ScrollArea::vertical().auto_shrink(false).show_rows(&mut drawer, 64.0, playing.playlist.len(), |ui, range| {
            for c in &playing.playlist[range] {
                let selected = current.as_ref() == Some(&c.id);
                let (row, response) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 60.0), Sense::click());
                let fill = if selected { ACCENT_SOFT } else if response.hovered() { PANEL } else { Color32::TRANSPARENT };
                ui.painter().rect_filled(row, 12.0, fill);
                let mut inner = ui.new_child(
                    egui::UiBuilder::new().max_rect(row.shrink(8.0)).layout(egui::Layout::left_to_right(egui::Align::Center)),
                );
                widgets::channel_logo(&mut inner, &mut shared.images, c, 44.0);
                let program = shared.schedule(c.epg_key()).now;
                inner.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    ui.add(egui::Label::new(theme::strong(&c.name)).truncate().selectable(false));
                    if let Some(p) = program {
                        ui.add(egui::Label::new(RichText::new(p.title).size(13.0).color(MUTED)).truncate().selectable(false));
                    }
                });
                if response.clicked() {
                    pick = Some(c.clone());
                }
                ui.add_space(4.0);
            }
        });
        if let Some(c) = pick {
            self.play_channel(shared, c, None);
        }
    }

    fn unavailable(&mut self, ui: &mut Ui, shared: &mut Shared, screen: Rect) {
        ui.painter().rect_filled(screen, 0.0, Color32::from_black_alpha(0xB8));
        let card = Rect::from_center_size(screen.center(), Vec2::new(400.0, 210.0));
        let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(card));
        egui::Frame::new().fill(PANEL).stroke(egui::Stroke::new(1.0, LINE)).corner_radius(18).inner_margin(28).show(&mut ui, |ui| {
            ui.vertical_centered(|ui| {
                ui.label(theme::heading("This stream is unavailable", 22.0));
                ui.label(RichText::new("We tried every backup for this channel. The provider may be down.").color(MUTED));
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    ui.add_space((ui.available_width() - 200.0) / 2.0);
                    if theme::outlined(ui, "Back", true).clicked() {
                        self.stop(shared);
                    }
                    if theme::filled(ui, "Try again", true).clicked() {
                        shared.player.retry();
                    }
                });
            });
        });
    }
}

/// The buffering or reconnecting note, top right. Controls stay usable.
fn badge(ui: &Ui, screen: Rect, state: &cloud_iptv::player::PlayerState) {
    let text = state.notice.clone().or_else(|| state.buffering.then(|| "Buffering…".into()));
    let Some(text) = text.filter(|_| !state.failed) else { return };
    let galley = ui.painter().layout_no_wrap(text, egui::FontId::proportional(15.0), Color32::WHITE);
    let size = galley.size() + Vec2::new(28.0 + 24.0, 22.0);
    let rect = Rect::from_min_size(Pos2::new(screen.right() - 22.0 - size.x, screen.top() + 22.0), size);
    ui.painter().rect_filled(rect, 10.0, Color32::from_rgba_unmultiplied(0x0E, 0x11, 0x16, 0xE6));
    let spinner = Rect::from_center_size(rect.left_center() + Vec2::new(21.0, 0.0), Vec2::splat(14.0));
    egui::Spinner::new().color(ACCENT).paint_at(ui, spinner);
    ui.painter().galley(rect.left_top() + Vec2::new(38.0, 11.0), galley, Color32::WHITE);
}

/// Progress through the current programme.
fn program_bar(ui: &mut Ui, p: &EpgProgram) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(clock(p.start_time)).size(13.0).color(SOFT_TEXT));
        let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width() - 60.0, 4.0), Sense::hover());
        widgets::paint_progress(ui, rect, progress_of(p, chrono::Utc::now()), Color32::from_white_alpha(0x40));
        ui.label(RichText::new(clock(p.stop_time)).size(13.0).color(SOFT_TEXT));
    });
}

#[derive(Clone, Copy, PartialEq)]
enum Icon {
    Back,
    Previous,
    Next,
    StartOver,
    Fullscreen,
    ExitFullscreen,
    List,
    Moon,
    Picture,
    Volume,
    Muted,
}

/// A 44 point round button with a drawn icon: crisp at any scale, and every
/// icon the same weight, which mixed font glyphs were not.
fn control(ui: &mut Ui, icon: Icon, tip: &str, selected: bool, filled: bool) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(44.0), Sense::click());
    let hovered = response.hovered();
    let fill = if selected {
        ACCENT_SOFT
    } else if hovered {
        Color32::from_white_alpha(0x26)
    } else if filled {
        Color32::from_rgba_unmultiplied(0x0E, 0x11, 0x16, 0xCC)
    } else {
        Color32::TRANSPARENT
    };
    ui.painter().circle_filled(rect.center(), 22.0, fill);
    let color = if selected { ACCENT } else { Color32::WHITE };
    paint_icon(ui.painter(), rect.center(), icon, color);
    response.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(tip)
}

fn play_button(ui: &mut Ui, paused: bool) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(56.0), Sense::click());
    let grow = if response.hovered() { 2.0 } else { 0.0 };
    let painter = ui.painter();
    painter.circle_filled(rect.center(), 28.0 + grow, ACCENT);
    let c = rect.center();
    if paused {
        // Nudged right, so the triangle looks centred.
        let pts = vec![c + Vec2::new(-6.0, -10.0), c + Vec2::new(11.0, 0.0), c + Vec2::new(-6.0, 10.0)];
        painter.add(egui::Shape::convex_polygon(pts, ACCENT_INK, egui::Stroke::NONE));
    } else {
        for x in [-5.5, 5.5] {
            painter.rect_filled(Rect::from_center_size(c + Vec2::new(x, 0.0), Vec2::new(5.0, 18.0)), 1.5, ACCENT_INK);
        }
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(if paused { "Play" } else { "Pause" })
}

fn paint_icon(painter: &egui::Painter, c: Pos2, icon: Icon, color: Color32) {
    let stroke = egui::Stroke::new(2.0, color);
    let line = |a: Vec2, b: Vec2| painter.line_segment([c + a, c + b], stroke);
    let tri = |pts: [Vec2; 3]| painter.add(egui::Shape::convex_polygon(pts.iter().map(|p| c + *p).collect(), color, egui::Stroke::NONE));
    match icon {
        Icon::Back => {
            line(Vec2::new(-8.0, 0.0), Vec2::new(8.0, 0.0));
            line(Vec2::new(-8.0, 0.0), Vec2::new(-2.0, -6.0));
            line(Vec2::new(-8.0, 0.0), Vec2::new(-2.0, 6.0));
        }
        Icon::Previous | Icon::Next => {
            let d = if icon == Icon::Next { 1.0 } else { -1.0 };
            tri([Vec2::new(-6.0 * d, -7.0), Vec2::new(5.0 * d, 0.0), Vec2::new(-6.0 * d, 7.0)]);
            painter.rect_filled(Rect::from_center_size(c + Vec2::new(7.0 * d, 0.0), Vec2::new(2.5, 14.0)), 1.0, color);
        }
        Icon::StartOver => {
            let points: Vec<Pos2> = (0..=24)
                .map(|i| {
                    let a = -2.4 + i as f32 / 24.0 * 4.9;
                    c + Vec2::new(a.cos(), a.sin()) * 7.5
                })
                .collect();
            let start = points[0];
            painter.add(egui::Shape::line(points, stroke));
            tri([start - c + Vec2::new(-4.0, -3.0), start - c + Vec2::new(3.5, -3.5), start - c + Vec2::new(0.5, 3.5)]);
        }
        Icon::Fullscreen | Icon::ExitFullscreen => {
            // Corners pointing out, or in to exit.
            let (o, d) = if icon == Icon::Fullscreen { (8.0, -5.0) } else { (3.0, 5.0) };
            for (sx, sy) in [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
                let corner = Vec2::new(sx * o, sy * o);
                let (dx, dy) = (sx * d, sy * d);
                line(corner, corner + Vec2::new(dx, 0.0));
                line(corner, corner + Vec2::new(0.0, dy));
            }
        }
        Icon::List => {
            for y in [-6.0, 0.0, 6.0] {
                painter.circle_filled(c + Vec2::new(-7.5, y), 1.4, color);
                line(Vec2::new(-3.5, y), Vec2::new(8.5, y));
            }
        }
        Icon::Moon => {
            // A crescent: the outer circle's arc outside a smaller offset
            // circle, closed by that circle's arc inside the outer one.
            let (r_out, r_in, inner_c) = (8.0, 7.0, c + Vec2::new(4.5, -4.0));
            let away = (c - inner_c).angle();
            let ring = |centre: Pos2, r: f32, mid: f32| -> Vec<Pos2> {
                (0..=64).map(|i| mid - std::f32::consts::PI + i as f32 / 64.0 * std::f32::consts::TAU)
                    .map(|a| centre + Vec2::new(a.cos(), a.sin()) * r)
                    .collect()
            };
            let mut pts: Vec<Pos2> = ring(c, r_out, away).into_iter().filter(|p| p.distance(inner_c) >= r_in).collect();
            let mut inner: Vec<Pos2> = ring(inner_c, r_in, away).into_iter().filter(|p| p.distance(c) <= r_out).collect();
            inner.reverse();
            pts.extend(inner);
            painter.add(egui::Shape::closed_line(pts, stroke));
        }
        Icon::Picture => {
            painter.rect_stroke(Rect::from_center_size(c, Vec2::new(18.0, 13.0)), 2.5, stroke, egui::StrokeKind::Middle);
            line(Vec2::new(-4.0, 10.0), Vec2::new(4.0, 10.0));
        }
        Icon::Volume | Icon::Muted => {
            let body = c + Vec2::new(-4.0, 0.0);
            painter.add(egui::Shape::convex_polygon(
                vec![body + Vec2::new(-5.0, -3.5), body + Vec2::new(-1.0, -3.5), body + Vec2::new(4.0, -8.0), body + Vec2::new(4.0, 8.0), body + Vec2::new(-1.0, 3.5), body + Vec2::new(-5.0, 3.5)],
                color,
                egui::Stroke::NONE,
            ));
            if icon == Icon::Muted {
                line(Vec2::new(3.5, -4.0), Vec2::new(10.5, 4.0));
                line(Vec2::new(3.5, 4.0), Vec2::new(10.5, -4.0));
            } else {
                for r in [5.0, 9.0] {
                    let pts: Vec<Pos2> = (0..=12)
                        .map(|i| {
                            let a = -0.8 + i as f32 / 12.0 * 1.6;
                            c + Vec2::new(-1.0, 0.0) + Vec2::new(a.cos(), a.sin()) * r
                        })
                        .collect();
                    painter.add(egui::Shape::line(pts, stroke));
                }
            }
        }
    }
}

/// A slim track with a round knob. Returns the new volume while dragged.
fn volume_slider(ui: &mut Ui, volume: f64) -> Option<f64> {
    let (rect, response) = ui.allocate_exact_size(Vec2::new(112.0, 24.0), Sense::click_and_drag());
    let track = Rect::from_center_size(rect.center(), Vec2::new(rect.width() - 12.0, 4.0));
    let mut value = volume;
    if let Some(pos) = response.interact_pointer_pos().filter(|_| response.dragged() || response.clicked()) {
        value = (((pos.x - track.left()) / track.width()).clamp(0.0, 1.0) * 100.0) as f64;
    }
    let x = track.left() + track.width() * (value / 100.0) as f32;
    let painter = ui.painter();
    painter.rect_filled(track, 2.0, Color32::from_white_alpha(0x40));
    painter.rect_filled(Rect::from_min_max(track.min, Pos2::new(x, track.max.y)), 2.0, ACCENT);
    let knob = if response.hovered() || response.dragged() { 8.0 } else { 6.5 };
    painter.circle_filled(Pos2::new(x, track.center().y), knob, Color32::WHITE);
    response.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(format!("Volume {}%", value.round()));
    (value != volume).then_some(value)
}

/// A menu that opens above its button.
fn menu(button: &egui::Response, add: impl FnOnce(&mut Ui)) {
    egui::Popup::menu(button).align(egui::RectAlign::TOP_END).gap(8.0).show(|ui| {
        ui.set_min_width(150.0);
        add(ui);
    });
}

/// A vertical fade, for the bars over the picture.
fn gradient(ui: &Ui, rect: Rect, top: Color32, bottom: Color32) {
    let mut mesh = egui::Mesh::default();
    mesh.colored_vertex(rect.left_top(), top);
    mesh.colored_vertex(rect.right_top(), top);
    mesh.colored_vertex(rect.left_bottom(), bottom);
    mesh.colored_vertex(rect.right_bottom(), bottom);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(1, 2, 3);
    ui.painter().add(mesh);
}

/// Xtream channels without guide rows ask the provider once per session.
pub fn wants_short_epg(channel: &PlaylistChannel) -> bool {
    channel.backend_type == BackendType::Xtream
}

#[cfg(test)]
mod tests {
    use super::*;

    fn channel(id: &str) -> PlaylistChannel {
        PlaylistChannel {
            id: id.into(),
            source_id: 1,
            name: id.into(),
            logo_url: None,
            stream_url: String::new(),
            category_id: String::new(),
            tvg_id: None,
            backend_type: BackendType::M3u,
            sort_order: 0,
            archive_days: 0,
        }
    }

    #[test]
    fn stepping_wraps_at_both_ends() {
        let list = [channel("a"), channel("b"), channel("c")];
        assert_eq!(step_channel(&list, Some("c"), 1).unwrap().id, "a");
        assert_eq!(step_channel(&list, Some("a"), -1).unwrap().id, "c");
        assert_eq!(step_channel(&list, Some("gone"), 1).unwrap().id, "a");
        assert!(step_channel(&[], Some("a"), 1).is_none());
    }

    #[test]
    fn progress_is_kept_only_between_a_false_start_and_the_credits() {
        assert_eq!(progress_action(10.0, 3600.0, false), ProgressAction::Ignore);
        assert_eq!(progress_action(600.0, 3600.0, false), ProgressAction::Save);
        assert_eq!(progress_action(3500.0, 3600.0, false), ProgressAction::Clear);
        assert_eq!(progress_action(600.0, 3600.0, true), ProgressAction::Clear);
        assert_eq!(progress_action(600.0, 0.0, false), ProgressAction::Ignore);
    }

    #[test]
    fn positions_read_like_the_flutter_app() {
        assert_eq!(format_position(65.0), "1:05");
        assert_eq!(format_position(3725.0), "1:02:05");
    }
}
