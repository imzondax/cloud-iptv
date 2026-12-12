//! The app shell, ported from `lib/ui/home_screen.dart`: a rail of tabs, the
//! sync progress line, and toasts in place of snack bars.

mod guide;
mod home;
mod images;
mod library;
mod live;
mod player;
mod sources;
mod sync;
mod theme;
mod tmdb;
mod widgets;

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use chrono::Utc;
use cloud_iptv::models::{EpgProgram, PlaylistChannel};

use cloud_iptv::db::Database;
use cloud_iptv::player::{BufferProfile, Player};
use cloud_iptv::secrets::Secrets;
use cloud_iptv::video::VideoView;
use eframe::egui::{self, Color32, RichText, Stroke, Ui};

use cloud_iptv::models::CategoryKind;
use guide::{GuideAction, GuideTab};
use home::{HomeAction, HomeTab};
use images::Images;
use library::{LibraryAction, LibraryTab};
use live::{LiveTab, Play};
use player::{PlayerScreen, VOLUME_KEY};
use sources::SourcesTab;
use widgets::Schedule;
use sync::SyncController;
use theme::{ACCENT, ACCENT_SOFT, LINE, MUTED};

const LAST_TAB: &str = "last_tab";

struct Toast {
    text: String,
    until: Instant,
    /// A reminder's channel, for its Watch button.
    watch: Option<PlaylistChannel>,
    /// A newer release, for its Get it button.
    update: bool,
}

/// What every tab may use.
pub struct Shared {
    pub db: Database,
    pub secrets: Secrets,
    pub sync: SyncController,
    pub player: Player,
    pub images: Images,
    pub curated: tmdb::Curated,
    pub posters: tmdb::Posters,
    toast: Option<Toast>,
    /// Guide rows by key, read again each minute and after every change.
    schedules: HashMap<String, Schedule>,
    schedules_at: (i64, u64),
    short_epg_asked: HashSet<String>,
}

impl Shared {
    /// From the local guide only: this feeds list rows, so it must never
    /// reach the network.
    pub fn schedule(&mut self, key: &str) -> Schedule {
        let now = Utc::now();
        let stamp = (now.timestamp() / 60, self.sync.generation());
        if stamp != self.schedules_at {
            self.schedules.clear();
            self.schedules_at = stamp;
        }
        let db = &self.db;
        self.schedules
            .entry(key.to_string())
            .or_insert_with(|| Schedule::split(db.programs(key, now, now + chrono::Duration::hours(12)).unwrap_or_default(), now))
            .clone()
    }

    /// What is on now. Asks an Xtream provider once when the guide has nothing.
    pub fn current_program(&mut self, channel: &PlaylistChannel) -> Option<EpgProgram> {
        let now = self.schedule(channel.epg_key()).now;
        if now.is_none() && player::wants_short_epg(channel) && self.short_epg_asked.insert(channel.id.clone()) {
            self.sync.fetch_short_epg(channel.clone());
        }
        now
    }

    /// After the UI's own writes, so every tab reads again.
    pub fn touch(&self) {
        self.sync.bump();
    }

    pub fn toast(&mut self, text: String) {
        self.toast = Some(Toast { text, until: Instant::now() + Duration::from_secs(5), watch: None, update: false });
    }
}

/// In the order of the Flutter rail, whose index is saved as `last_tab`.
const TABS: [(&str, &str); 5] = [("📺", "Live"), ("🎬", "Movies"), ("📚", "Series"), ("📅", "Guide"), ("⚙", "Sources")];
/// Reached from the brand tile, so it sits after the rail's tabs.
const HOME: usize = 5;
const SOURCES: usize = 4;
const LIVE: usize = 0;
const GUIDE: usize = 3;
const MOVIES: usize = 1;
const SERIES: usize = 2;

pub struct App {
    shared: Shared,
    video: VideoView,
    tab: usize,
    home: HomeTab,
    live: LiveTab,
    movies: LibraryTab,
    series: LibraryTab,
    guide: GuideTab,
    sources: SourcesTab,
    player: PlayerScreen,
    fullscreen: bool,
    /// The minute reminders were last checked in.
    reminders_at: i64,
    update: std::sync::Arc<std::sync::Mutex<Option<String>>>,
    logo: egui::TextureHandle,
}

impl App {
    pub fn new(cc: &eframe::CreationContext) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        theme::install(&cc.egui_ctx);
        theme::title_bar(cc);
        let path = Database::app_support_dir().ok_or("no app data folder")?.join("cloud_iptv.sqlite");
        let db = Database::open(&path)?;
        let setting = |key| db.setting(key).ok().flatten();
        let ctx = cc.egui_ctx.clone();
        let player = Player::new(
            setting(sources::HARDWARE_KEY).as_deref() != Some("false"),
            BufferProfile::from_name(&setting(sources::BUFFER_KEY).unwrap_or_default()),
            setting(VOLUME_KEY).and_then(|v| v.parse().ok()).unwrap_or(100.0),
            move || ctx.request_repaint(),
        )?;
        let video = VideoView::new(cc, player.mpv.clone())?;
        let tab = setting(LAST_TAB).and_then(|t| t.parse().ok()).filter(|t| *t <= HOME).unwrap_or(0);
        // Startup reads only the cache; the worker reaches the network.
        let sync = SyncController::start(path, cc.egui_ctx.clone());
        let shared = Shared {
            db,
            secrets: Secrets::default(),
            sync,
            player,
            images: Images::new(&cc.egui_ctx),
            curated: tmdb::Curated::default(),
            posters: tmdb::Posters::default(),
            toast: None,
            schedules: HashMap::new(),
            schedules_at: (0, 0),
            short_epg_asked: HashSet::new(),
        };
        Ok(Self {
            shared,
            video,
            tab,
            home: HomeTab::default(),
            update: tmdb::check_for_update(&cc.egui_ctx),
            logo: load_logo(&cc.egui_ctx),
            live: LiveTab::default(),
            movies: LibraryTab::new(CategoryKind::Vod),
            series: LibraryTab::new(CategoryKind::Series),
            guide: GuideTab::default(),
            reminders_at: 0,
            sources: SourcesTab::default(),
            player: PlayerScreen::default(),
            fullscreen: false,
        })
    }

    fn go(&mut self, tab: usize) {
        self.tab = tab;
        let _ = self.shared.db.save_setting(LAST_TAB, &tab.to_string());
    }

    fn rail(&mut self, ui: &mut Ui) {
        ui.add_space(20.0);
        ui.vertical_centered(|ui| {
            let logo = self.logo.id();
            let brand = rail_button(ui, self.tab == HOME, egui::vec2(44.0, 44.0), |ui, rect| {
                let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
                ui.painter().image(logo, rect.shrink(4.0), uv, Color32::WHITE);
            });
            if brand.on_hover_text("Home").clicked() {
                self.go(HOME);
            }
            ui.add_space(18.0);
            for (i, (glyph, label)) in TABS.iter().enumerate() {
                let selected = self.tab == i;
                let color = if selected { ACCENT } else { MUTED };
                let item = rail_button(ui, selected, egui::vec2(72.0, 64.0), |ui, rect| {
                    let p = ui.painter();
                    p.text(rect.center() - egui::vec2(0.0, 9.0), egui::Align2::CENTER_CENTER, *glyph, egui::FontId::proportional(20.0), color);
                    p.text(rect.center() + egui::vec2(0.0, 15.0), egui::Align2::CENTER_CENTER, *label, egui::FontId::proportional(12.0), color);
                });
                if item.clicked() {
                    self.go(i);
                }
                ui.add_space(6.0);
            }
        });
    }

    fn sync_line(&mut self, ui: &mut Ui) {
        let state = self.shared.sync.state();
        let (rect, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 2.0), egui::Sense::hover());
        if !state.running {
            return;
        }
        // An indeterminate bar: a segment sweeping across.
        let t = (ui.input(|i| i.time) % 1.6 / 1.6) as f32;
        let x = rect.left() + rect.width() * (t * 1.4 - 0.4);
        let bar = egui::Rect::from_x_y_ranges(x.max(rect.left())..=(x + rect.width() * 0.4).min(rect.right()), rect.y_range());
        ui.painter().rect_filled(rect, 0.0, ACCENT_SOFT);
        ui.painter().rect_filled(bar, 0.0, ACCENT);
        ui.ctx().request_repaint_after(Duration::from_millis(16));
        let step = state.step.as_deref().unwrap_or("sources");
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.add_space(16.0);
            ui.add(egui::Label::new(RichText::new(format!("Syncing {step}…")).size(12.0).color(MUTED)).truncate());
        });
    }

    fn toast(&mut self, ctx: &egui::Context) {
        if let Some(error) = self.shared.sync.take_error() {
            self.shared.toast(error);
        }
        let Some(toast) = &self.shared.toast else { return };
        if Instant::now() >= toast.until {
            self.shared.toast = None;
            return;
        }
        ctx.request_repaint_after(Duration::from_millis(250));
        let mut watch = None;
        let mut get_it = false;
        egui::Area::new(egui::Id::unique("toast"))
            .anchor(egui::Align2::CENTER_BOTTOM, egui::vec2(0.0, -24.0))
            .order(egui::Order::Tooltip)
            .show(ctx, |ui| {
                egui::Frame::new().fill(theme::RAISED).stroke(Stroke::new(1.0, LINE)).corner_radius(10).inner_margin(14).show(ui, |ui| {
                    ui.set_max_width(560.0);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(&toast.text).color(theme::TEXT));
                        if let Some(channel) = &toast.watch {
                            if ui.add(egui::Button::new(theme::strong("Watch").color(ACCENT)).frame(false)).clicked() {
                                watch = Some(channel.clone());
                            }
                        }
                        if toast.update && ui.add(egui::Button::new(theme::strong("Get it").color(ACCENT)).frame(false)).clicked() {
                            get_it = true;
                        }
                    });
                });
            });
        if get_it {
            self.shared.toast = None;
            tmdb::open_in_browser(cloud_iptv::tmdb::RELEASES_URL);
        }
        if let Some(channel) = watch {
            self.shared.toast = None;
            let playlist = self.player.playing.is_none().then(|| vec![channel.clone()]);
            self.player.play_channel(&mut self.shared, channel, playlist);
        }
    }

    /// Fires reminders due in the next two minutes, once a minute.
    fn fire_reminders(&mut self) {
        let now = Utc::now();
        if now.timestamp() / 60 == self.reminders_at {
            return;
        }
        self.reminders_at = now.timestamp() / 60;
        let db = &self.shared.db;
        for r in db.take_due_reminders(now + chrono::Duration::minutes(2)).unwrap_or_default() {
            // Set before the app was closed, and long gone by now.
            if r.start_time < now - chrono::Duration::minutes(10) {
                continue;
            }
            let Ok(Some(channel)) = db.channel_by_id(&r.channel_id) else { continue };
            let text = format!("{} starts at {} on {}", r.title, widgets::clock(r.start_time), channel.name);
            self.shared.toast = Some(Toast { text, until: Instant::now() + Duration::from_secs(60), watch: Some(channel), update: false });
        }
    }
}

fn load_logo(ctx: &egui::Context) -> egui::TextureHandle {
    let image = image::load_from_memory(include_bytes!("../../../assets/logo.png")).expect("bundled logo").thumbnail(96, 96).to_rgba8();
    let size = [image.width() as usize, image.height() as usize];
    ctx.load_texture("logo", egui::ColorImage::from_rgba_unmultiplied(size, image.as_raw()), egui::TextureOptions::LINEAR)
}

/// A rail tile: accent-soft when selected, faint on hover.
fn rail_button(ui: &mut Ui, selected: bool, size: egui::Vec2, paint: impl FnOnce(&Ui, egui::Rect)) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(size, egui::Sense::click());
    let fill = if selected {
        ACCENT_SOFT
    } else if response.hovered() {
        theme::RAISED
    } else {
        Color32::TRANSPARENT
    };
    ui.painter().rect_filled(rect, 12.0, fill);
    paint(ui, rect);
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.fire_reminders();
        if let Some(version) = self.update.lock().unwrap().take() {
            let text = format!("Cloud IPTV {version} is available");
            self.shared.toast = Some(Toast { text, until: Instant::now() + Duration::from_secs(15), watch: None, update: true });
        }
        // What scrolled out of view before loading is asked for again if it returns.
        self.shared.images.forget_queued();
        ctx.request_repaint_after(Duration::from_secs(60));
        let fullscreen = self.player.fullscreen();
        if fullscreen != self.fullscreen {
            self.fullscreen = fullscreen;
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(fullscreen));
        }
        if self.player.playing.is_some() {
            egui::CentralPanel::default().frame(egui::Frame::new().fill(Color32::BLACK)).show(ui, |ui| {
                self.player.show(ui, &mut self.shared, &mut self.video);
            });
            self.toast(&ctx);
            return;
        }
        egui::Panel::left("rail")
            .exact_size(96.0)
            .resizable(false)
            .frame(egui::Frame::new().fill(theme::GROUND).stroke(Stroke::new(1.0, LINE)))
            .show(ui, |ui| self.rail(ui));
        egui::CentralPanel::default().frame(egui::Frame::new().fill(theme::GROUND)).show(ui, |ui| {
            self.sync_line(ui);
            match self.tab {
                SOURCES => self.sources.show(ui, &mut self.shared),
                GUIDE => match self.guide.show(ui, &mut self.shared) {
                    Some(GuideAction::Channel(channel, playlist)) => {
                        self.player.play_channel(&mut self.shared, channel, Some(playlist));
                    }
                    Some(GuideAction::CatchUp(channel, program)) => {
                        self.player.play_catch_up(&mut self.shared, &channel, &program);
                    }
                    None => {}
                },
                MOVIES | SERIES => {
                    let tab = if self.tab == MOVIES { &mut self.movies } else { &mut self.series };
                    if let Some(LibraryAction::Play(item, up_next)) = tab.show(ui, &mut self.shared) {
                        self.player.play_vod(&mut self.shared, item, up_next);
                    }
                }
                LIVE => {
                    if let Some(Play::Channel(channel, playlist)) = self.live.show(ui, &mut self.shared) {
                        self.player.play_channel(&mut self.shared, channel, Some(playlist));
                    }
                }
                _ => match self.home.show(ui, &mut self.shared) {
                    Some(HomeAction::Channel(channel, playlist)) => {
                        self.player.play_channel(&mut self.shared, channel, Some(playlist));
                    }
                    Some(HomeAction::Vod(item)) => self.player.play_vod(&mut self.shared, item, Vec::new()),
                    // Its episodes open in the Series tab.
                    Some(HomeAction::Series(series)) => {
                        self.series.open_series(&self.shared, &ctx, series);
                        self.go(SERIES);
                    }
                    None => {}
                },
            }
        });
        self.toast(&ctx);
    }

    fn on_exit(&mut self, gl: Option<&eframe::glow::Context>) {
        if self.player.playing.is_some() {
            self.player.stop(&self.shared);
        }
        self.video.destroy(gl);
    }
}
