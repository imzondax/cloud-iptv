//! Home, ported from `lib/ui/dashboard_tab.dart`: shelves of what to watch,
//! and a search across channels, movies and series.

use chrono::Utc;
use cloud_iptv::models::{CategoryKind, PlaylistChannel, SeriesItem, VodItem};
use eframe::egui::{self, Rect, Sense, Ui, Vec2};

use super::Shared;
use super::theme::{self, ACCENT, GROUND, LINE, MUTED, PANEL, TEXT};
use super::tmdb::SHELF_SIZE;
use super::widgets;

pub enum HomeAction {
    Channel(PlaylistChannel, Vec<PlaylistChannel>),
    Vod(VodItem),
    Series(SeriesItem),
}

enum Item {
    Movie(VodItem),
    Series(SeriesItem),
}

struct Watching {
    item: VodItem,
    progress: f32,
}

#[derive(Default)]
pub struct HomeTab {
    search: String,
    loaded: Option<(u64, i64, String, usize)>,
    keep_watching: Vec<Watching>,
    recent: Vec<PlaylistChannel>,
    live: Vec<PlaylistChannel>,
    /// Curated lists, then the plain rankings where TMDB offers nothing.
    shelves: Vec<(String, Vec<Item>)>,
    found_channels: Vec<PlaylistChannel>,
}

const CARD_W: f32 = 170.0;
const POSTER_H: f32 = 250.0;

impl HomeTab {
    fn reload(&mut self, shared: &Shared) {
        let db = &shared.db;
        if !self.search.is_empty() {
            self.found_channels = db.channels(None, &self.search).unwrap_or_default();
            self.shelves = vec![
                ("Movies".into(), db.vod(None, &self.search).unwrap_or_default().into_iter().map(Item::Movie).collect()),
                ("Series".into(), db.series(None, &self.search).unwrap_or_default().into_iter().map(Item::Series).collect()),
            ];
            self.shelves.retain(|(_, items)| !items.is_empty());
            return;
        }
        self.keep_watching = db
            .keep_watching(SHELF_SIZE as i64)
            .unwrap_or_default()
            .into_iter()
            .map(|p| Watching {
                progress: p.position.as_secs_f32() / p.duration.as_secs_f32().max(1.0),
                item: VodItem {
                    id: p.item_id,
                    source_id: p.source_id,
                    title: p.title,
                    poster_url: p.poster_url,
                    stream_url: p.stream_url,
                    category_id: p.category_id.unwrap_or_default(),
                    year: None,
                    rating: None,
                    sort_order: 0,
                },
            })
            .collect();
        self.recent = db.recent_channels(SHELF_SIZE).unwrap_or_default();
        self.live = db.recommended_channels(Utc::now(), SHELF_SIZE).unwrap_or_default();
        self.shelves.clear();
        for (name, kind, ids) in &shared.curated.shelves {
            let items: Vec<Item> = if *kind == CategoryKind::Series {
                db.series_by_ids(ids).unwrap_or_default().into_iter().map(Item::Series).collect()
            } else {
                db.vod_by_ids(ids).unwrap_or_default().into_iter().map(Item::Movie).collect()
            };
            if !items.is_empty() {
                self.shelves.push((name.clone(), items));
            }
        }
        let curated_has = |series: bool| self.shelves.iter().any(|(_, items)| matches!(items[0], Item::Series(_)) == series);
        let (has_movies, has_series) = (curated_has(false), curated_has(true));
        if !has_movies {
            self.shelves.push(("Top movies".into(), db.top_vod(SHELF_SIZE).unwrap_or_default().into_iter().map(Item::Movie).collect()));
        }
        if !has_series {
            self.shelves.push(("Top series".into(), db.top_series(SHELF_SIZE).unwrap_or_default().into_iter().map(Item::Series).collect()));
        }
        self.shelves.retain(|(_, items)| !items.is_empty());
    }

    pub fn show(&mut self, ui: &mut Ui, shared: &mut Shared) -> Option<HomeAction> {
        let generation = shared.sync.generation();
        shared.curated.poll(&shared.db, generation, ui.ctx());
        let key = (generation, Utc::now().timestamp() / 60, self.search.clone(), shared.curated.shelves.len());
        if self.loaded.as_ref() != Some(&key) {
            self.reload(shared);
            self.loaded = Some(key);
        }
        let mut action = None;
        egui::Frame::new().inner_margin(egui::Margin { left: 32, right: 32, top: 28, bottom: 0 }).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(theme::heading("Home", 28.0));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.set_max_width(360.0);
                    widgets::search_field(ui, &mut self.search, "Search everything");
                });
            });
            let empty = self.live.is_empty() && self.shelves.is_empty() && self.keep_watching.is_empty();
            if self.search.is_empty() && empty {
                widgets::empty_message(ui, "Nothing to recommend yet. Add a source in Sources.");
                return;
            }
            if !self.search.is_empty() && self.found_channels.is_empty() && self.shelves.is_empty() {
                widgets::empty_message(ui, "Nothing matches your search");
                return;
            }
            // Results scroll on their own, so they start at the top.
            egui::ScrollArea::vertical().id_salt(self.search.is_empty()).auto_shrink(false).show(ui, |ui| {
                action = self.shelves_ui(ui, shared);
                ui.add_space(28.0);
            });
        });
        action
    }

    fn shelves_ui(&mut self, ui: &mut Ui, shared: &mut Shared) -> Option<HomeAction> {
        let mut action = None;
        if !self.search.is_empty() {
            if !self.found_channels.is_empty() {
                action = live_shelf(ui, shared, "Channels", &self.found_channels).or(action);
            }
        } else {
            if !self.keep_watching.is_empty() {
                let mut removed = None;
                shelf(ui, "Keep watching", self.keep_watching.len(), |ui, i| {
                    let w = &self.keep_watching[i];
                    let card = poster_card(ui, shared, &w.item.title, w.item.poster_url.as_deref(), None, None, Some(w.progress), true);
                    match card {
                        Card::Open => action = Some(HomeAction::Vod(w.item.clone())),
                        Card::Remove => removed = Some(w.item.id.clone()),
                        Card::None => {}
                    }
                });
                if let Some(id) = removed {
                    let _ = shared.db.clear_progress(&id);
                    shared.touch();
                }
            }
            if !self.recent.is_empty() {
                action = live_shelf(ui, shared, "Recently watched", &self.recent).or(action);
            }
            if !self.live.is_empty() {
                action = live_shelf(ui, shared, "Live now", &self.live).or(action);
            }
        }
        for (name, items) in &self.shelves {
            if items.is_empty() {
                continue;
            }
            shelf(ui, name, items.len(), |ui, i| {
                let opened = match &items[i] {
                    Item::Movie(m) => {
                        let art = m.poster_url.clone().or_else(|| shared.posters.get(&shared.db, ui.ctx(), &m.title, m.year, false));
                        matches!(poster_card(ui, shared, &m.title, art.as_deref(), m.year, m.rating, None, false), Card::Open)
                            .then(|| HomeAction::Vod(m.clone()))
                    }
                    Item::Series(s) => {
                        let art = s.poster_url.clone().or_else(|| shared.posters.get(&shared.db, ui.ctx(), &s.title, s.year, true));
                        matches!(poster_card(ui, shared, &s.title, art.as_deref(), s.year, s.rating, None, false), Card::Open)
                            .then(|| HomeAction::Series(s.clone()))
                    }
                };
                if opened.is_some() {
                    action = opened;
                }
            });
        }
        action
    }
}

/// A titled row that scrolls sideways.
fn shelf(ui: &mut Ui, title: &str, count: usize, mut card: impl FnMut(&mut Ui, usize)) {
    ui.add_space(28.0);
    ui.label(theme::heading(title, 20.0));
    ui.add_space(14.0);
    egui::ScrollArea::horizontal().id_salt(("shelf", title)).show(ui, |ui| {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 16.0;
            for i in 0..count {
                card(ui, i);
            }
        });
    });
}

fn live_shelf(ui: &mut Ui, shared: &mut Shared, title: &str, channels: &[PlaylistChannel]) -> Option<HomeAction> {
    let mut action = None;
    shelf(ui, title, channels.len(), |ui, i| {
        let channel = &channels[i];
        let (rect, response) = ui.allocate_exact_size(Vec2::new(300.0, 76.0), Sense::click());
        if !ui.is_rect_visible(rect) {
            return;
        }
        let fill = if response.hovered() { theme::RAISED } else { PANEL };
        ui.painter().rect(rect, 14.0, fill, egui::Stroke::new(1.0, LINE), egui::StrokeKind::Inside);
        let mut inner = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink(14.0)).layout(egui::Layout::left_to_right(egui::Align::Center)));
        widgets::channel_logo(&mut inner, &mut shared.images, channel, 48.0);
        inner.add_space(14.0);
        inner.vertical(|ui| {
            let program = shared.current_program(channel);
            ui.add_space(if program.is_some() { 2.0 } else { 14.0 });
            ui.add(egui::Label::new(theme::strong(&channel.name).color(TEXT)).truncate().selectable(false));
            if let Some(p) = program {
                ui.add(egui::Label::new(egui::RichText::new(&p.title).size(13.0).color(MUTED)).truncate().selectable(false));
                widgets::progress(ui, widgets::progress_of(&p, Utc::now()), 3.0, LINE);
            }
        });
        if response.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
            action = Some(HomeAction::Channel(channel.clone(), channels.to_vec()));
        }
    });
    action
}

enum Card {
    None,
    Open,
    Remove,
}

#[allow(clippy::too_many_arguments)]
fn poster_card(
    ui: &mut Ui,
    shared: &mut Shared,
    title: &str,
    url: Option<&str>,
    year: Option<i32>,
    rating: Option<f64>,
    progress: Option<f32>,
    removable: bool,
) -> Card {
    let height = POSTER_H + 30.0 + if progress.is_some() { 9.0 } else { 0.0 };
    let (rect, response) = ui.allocate_exact_size(Vec2::new(CARD_W, height), Sense::click());
    if !ui.is_rect_visible(rect) {
        return Card::None;
    }
    let poster = Rect::from_min_size(rect.min, Vec2::new(CARD_W, POSTER_H));
    widgets::poster(ui, &mut shared.images, poster, title, url, rating, false, true);
    if response.hovered() {
        ui.painter().rect_stroke(poster, 12.0, egui::Stroke::new(2.0, LINE), egui::StrokeKind::Inside);
    }
    let mut y = poster.bottom() + 6.0;
    if let Some(p) = progress {
        widgets::paint_progress(ui, Rect::from_min_size(egui::pos2(rect.left(), y), Vec2::new(CARD_W, 3.0)), p, LINE);
        y += 9.0;
    }
    let year_text = year.map(|y| y.to_string()).unwrap_or_default();
    let year_w = if year_text.is_empty() { 0.0 } else { 44.0 };
    let mut job = egui::text::LayoutJob::single_section(title.to_string(), egui::TextFormat::simple(egui::FontId::proportional(15.0), TEXT));
    job.wrap = egui::text::TextWrapping { max_width: CARD_W - year_w, max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
    let galley = ui.fonts_mut(|f| f.layout_job(job));
    ui.painter().galley(egui::pos2(rect.left(), y), galley, TEXT);
    if !year_text.is_empty() {
        ui.painter().text(egui::pos2(rect.right(), y), egui::Align2::RIGHT_TOP, year_text, egui::FontId::proportional(15.0), MUTED);
    }
    if removable {
        let button = Rect::from_min_size(poster.min + Vec2::splat(8.0), Vec2::splat(36.0));
        let hit = ui.interact(button, egui::Id::unique(("remove", title)), Sense::click());
        ui.painter().rect_filled(button, 10.0, GROUND);
        ui.painter().text(button.center(), egui::Align2::CENTER_CENTER, "×", egui::FontId::proportional(20.0), ACCENT);
        if hit.on_hover_text("Remove from Keep watching").clicked() {
            return Card::Remove;
        }
    }
    if response.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() { Card::Open } else { Card::None }
}
