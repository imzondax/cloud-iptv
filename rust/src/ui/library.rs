//! Movies and Series, ported from `lib/ui/library_tab.dart`: a poster grid,
//! and for series an episode panel.
//!
//! shortcut: no "More filters" (language, genre, director, studio, year,
//! rating, age) and no TMDB details lookup behind it; port `_FiltersDialog`
//! and `detailsLookupProvider` when filtering by more than category is missed.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

use cloud_iptv::db::FAVORITES_CATEGORY_ID;
use cloud_iptv::http::Ureq;
use cloud_iptv::models::{Category, CategoryKind, Episode, SeriesItem, VodItem};
use cloud_iptv::xtream::XtreamBackend;
use eframe::egui::{self, Pos2, Rect, RichText, Sense, Ui, Vec2};

use super::Shared;
use super::theme::{self, ACCENT, ACCENT_SOFT, GROUND, LINE, MUTED, PANEL, RAISED, TEXT};
use super::widgets;

const MAX_TILE: f32 = 200.0;
const GAP_X: f32 = 20.0;
const GAP_Y: f32 = 22.0;
const ASPECT: f32 = 0.58;
const TEXT_HEIGHT: f32 = 30.0;

pub enum LibraryAction {
    /// Play this, then continue with the rest.
    Play(VodItem, Vec<VodItem>),
}

type Fetched = Arc<Mutex<Option<Result<Vec<Episode>, String>>>>;

struct EpisodePanel {
    series: SeriesItem,
    episodes: Fetched,
    season: Option<i32>,
}

pub struct LibraryTab {
    kind: CategoryKind,
    picked: Option<String>,
    search: String,
    loaded: Option<(u64, Option<String>, String)>,
    categories: Vec<Category>,
    favorites: HashSet<String>,
    movies: Vec<VodItem>,
    series: Vec<SeriesItem>,
    panel: Option<EpisodePanel>,
    panel_closed: bool,
}

/// A grid cell, movie or series.
struct Title<'a> {
    id: &'a str,
    title: &'a str,
    poster: Option<&'a str>,
    year: Option<i32>,
    rating: Option<f64>,
}

impl LibraryTab {
    pub fn new(kind: CategoryKind) -> Self {
        Self {
            kind,
            picked: None,
            search: String::new(),
            loaded: None,
            categories: Vec::new(),
            favorites: HashSet::new(),
            movies: Vec::new(),
            series: Vec::new(),
            panel: None,
            panel_closed: false,
        }
    }

    fn is_series(&self) -> bool {
        self.kind == CategoryKind::Series
    }

    fn saved_category(&self) -> String {
        format!("category_{}", self.kind.name())
    }

    fn reload(&mut self, shared: &Shared, generation: u64) {
        let db = &shared.db;
        if self.picked.is_none() {
            self.picked = db.setting(&self.saved_category()).ok().flatten();
        }
        self.categories = db.categories(self.kind).unwrap_or_default();
        self.favorites = db.favorite_titles(self.kind).unwrap_or_default();
        let category = widgets::pick_category(self.picked.as_deref(), &self.categories);
        if self.is_series() {
            self.series = db.series(category.as_deref(), &self.search).unwrap_or_default();
        } else {
            self.movies = db.vod(category.as_deref(), &self.search).unwrap_or_default();
        }
        // Locking a category must also close the series open from it.
        if self.panel.as_ref().is_some_and(|p| !self.categories.iter().any(|c| c.id == p.series.category_id)) {
            self.panel = None;
        }
        self.loaded = Some((generation, self.picked.clone(), self.search.clone()));
    }

    fn titles(&self) -> Vec<Title<'_>> {
        if self.is_series() {
            self.series
                .iter()
                .map(|s| Title { id: &s.id, title: &s.title, poster: s.poster_url.as_deref(), year: s.year, rating: s.rating })
                .collect()
        } else {
            self.movies
                .iter()
                .map(|v| Title { id: &v.id, title: &v.title, poster: v.poster_url.as_deref(), year: v.year, rating: v.rating })
                .collect()
        }
    }

    pub fn open_series(&mut self, shared: &Shared, ctx: &egui::Context, series: SeriesItem) {
        let episodes: Fetched = Arc::new(Mutex::new(None));
        let source = shared.db.source(series.source_id).map(|s| shared.secrets.with_password(&s));
        let (slot, ctx, wanted) = (episodes.clone(), ctx.clone(), series.clone());
        std::thread::spawn(move || {
            let result = match source {
                Ok(source) => XtreamBackend(Ureq::default()).fetch_episodes(&source, &wanted).map_err(|e| e.to_string()),
                Err(_) => Err("This source is gone.".into()),
            };
            *slot.lock().unwrap() = Some(result);
            ctx.request_repaint();
        });
        self.panel = Some(EpisodePanel { series, episodes, season: None });
        self.panel_closed = false;
    }

    pub fn show(&mut self, ui: &mut Ui, shared: &mut Shared) -> Option<LibraryAction> {
        let generation = shared.sync.generation();
        if self.loaded != Some((generation, self.picked.clone(), self.search.clone())) {
            self.reload(shared, generation);
        }
        let wide = ui.available_width() >= 1100.0;
        let mut action = None;

        // The first series opens in the side panel, unless it was closed.
        if self.is_series() && wide && self.panel.is_none() && !self.panel_closed {
            if let Some(first) = self.series.first().cloned() {
                self.open_series(shared, ui.ctx(), first);
            }
        }
        if self.is_series() && wide && self.panel.is_some() {
            egui::Panel::right(("episodes", self.kind.name()))
                .exact_size(440.0)
                .resizable(false)
                .frame(egui::Frame::new().fill(PANEL).stroke(egui::Stroke::new(1.0, LINE)).inner_margin(egui::Margin { left: 24, right: 24, top: 28, bottom: 0 }))
                .show(ui, |ui| {
                    let (play, close) = self.episode_panel(ui, shared, true);
                    action = play.or(action.take());
                    if close {
                        self.panel = None;
                        self.panel_closed = true;
                    }
                });
        }
        egui::CentralPanel::default()
            .frame(egui::Frame::new().inner_margin(egui::Margin { left: 32, right: 32, top: 28, bottom: 0 }))
            .show(ui, |ui| {
                if let Some(a) = self.grid(ui, shared, wide) {
                    action = Some(a);
                }
            });
        if self.is_series() && !wide && self.panel.is_some() {
            let modal = theme::modal("episodes").show(ui.ctx(), |ui| {
                ui.set_width(560.0);
                ui.set_height(ui.ctx().content_rect().height() * 0.8);
                self.episode_panel(ui, shared, true)
            });
            let should_close = modal.should_close();
            let (play, close) = modal.inner;
            if play.is_some() || close || should_close {
                self.panel = None;
            }
            action = play.or(action);
        }
        action
    }

    fn grid(&mut self, ui: &mut Ui, shared: &mut Shared, wide: bool) -> Option<LibraryAction> {
        let label = if self.is_series() { "Series" } else { "Movies" };
        ui.horizontal(|ui| {
            ui.label(theme::heading(label, 28.0));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.set_max_width(360.0);
                widgets::search_field(ui, &mut self.search, &format!("Search {}", label.to_lowercase()));
            });
        });
        ui.add_space(12.0);
        let category = widgets::pick_category(self.picked.as_deref(), &self.categories);
        let chips: Vec<(String, String)> = std::iter::once((FAVORITES_CATEGORY_ID.into(), "Favorites".into()))
            .chain(self.categories.iter().map(|c| (c.id.clone(), c.name.clone())))
            .collect();
        if let Some(id) = widgets::category_chips(ui, &chips, category.as_deref()) {
            let _ = shared.db.save_setting(&self.saved_category(), &id);
            self.picked = Some(id);
        }
        ui.add_space(12.0);

        let count = if self.is_series() { self.series.len() } else { self.movies.len() };
        if count == 0 {
            let text = if category.as_deref() == Some(FAVORITES_CATEGORY_ID) {
                "No favorites yet. Use the star on a poster."
            } else {
                "Nothing here yet. Add a source in Sources."
            };
            widgets::empty_message(ui, text);
            return None;
        }
        let width = ui.available_width();
        let columns = ((width + GAP_X) / (MAX_TILE + GAP_X)).ceil().max(1.0) as usize;
        let tile_w = (width - GAP_X * (columns - 1) as f32) / columns as f32;
        let tile_h = tile_w / ASPECT;
        let rows = count.div_ceil(columns);
        let open_id = self.panel.as_ref().filter(|_| wide).map(|p| p.series.id.clone());
        let mut clicked = None;
        let mut starred = None;
        let titles = self.titles();
        let is_series = self.is_series();
        egui::ScrollArea::vertical().auto_shrink(false).show_rows(ui, tile_h + GAP_Y, rows, |ui, range| {
            for row in range {
                let (line, _) = ui.allocate_exact_size(Vec2::new(width, tile_h + GAP_Y), Sense::hover());
                for col in 0..columns {
                    let Some(t) = titles.get(row * columns + col) else { break };
                    let min = Pos2::new(line.left() + col as f32 * (tile_w + GAP_X), line.top());
                    let poster = Rect::from_min_size(min, Vec2::new(tile_w, tile_h - TEXT_HEIGHT));
                    let id = egui::Id::unique(("tile", t.id));
                    let tile = ui.interact(poster, id, Sense::click());
                    let favorite = self.favorites.contains(t.id);
                    let selected = open_id.as_deref() == Some(t.id);
                    let art = match t.poster {
                        Some(url) => Some(url.to_string()),
                        None if ui.is_rect_visible(poster) => shared.posters.get(&shared.db, ui.ctx(), t.title, t.year, is_series),
                        None => None,
                    };
                    widgets::poster(ui, &mut shared.images, poster, t.title, art.as_deref(), t.rating, selected, true);
                    if tile.hovered() && !selected {
                        ui.painter().rect_stroke(poster, 12.0, egui::Stroke::new(2.0, LINE), egui::StrokeKind::Inside);
                    }
                    // The star, top left on the poster.
                    let star = Rect::from_min_size(poster.min + Vec2::splat(8.0), Vec2::splat(36.0));
                    let star_response = ui.interact(star, id.with("star"), Sense::click());
                    ui.painter().rect_filled(star, 10.0, GROUND);
                    ui.painter().text(star.center(), egui::Align2::CENTER_CENTER, if favorite { "★" } else { "☆" }, egui::FontId::proportional(18.0), ACCENT);
                    let tip = if favorite { "Remove from favorites" } else { "Add to favorites" };
                    if star_response.on_hover_text(tip).clicked() {
                        starred = Some(t.id.to_string());
                    } else if tile.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        clicked = Some(row * columns + col);
                    }
                    // Title and year under the poster.
                    let text_rect = Rect::from_min_size(poster.left_bottom() + Vec2::new(0.0, 8.0), Vec2::new(tile_w, 20.0));
                    let year = t.year.map(|y| y.to_string()).unwrap_or_default();
                    let year_w = if year.is_empty() { 0.0 } else { 44.0 };
                    let mut job = egui::text::LayoutJob::single_section(t.title.to_string(), egui::TextFormat::simple(egui::FontId::proportional(15.0), TEXT));
                    job.wrap = egui::text::TextWrapping { max_width: tile_w - year_w, max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
                    let galley = ui.fonts_mut(|f| f.layout_job(job));
                    ui.painter().galley(text_rect.min, galley, TEXT);
                    if !year.is_empty() {
                        ui.painter().text(text_rect.right_top(), egui::Align2::RIGHT_TOP, year, egui::FontId::proportional(15.0), MUTED);
                    }
                }
            }
        });
        if let Some(id) = starred {
            let on = !self.favorites.contains(&id);
            let _ = shared.db.set_favorite_title(&id, self.kind, on);
            if on { self.favorites.insert(id) } else { self.favorites.remove(&id) };
            shared.touch();
        }
        let i = clicked?;
        if self.is_series() {
            let series = self.series[i].clone();
            self.open_series(shared, ui.ctx(), series);
            None
        } else {
            Some(LibraryAction::Play(self.movies[i].clone(), Vec::new()))
        }
    }

    /// Returns a play request, and whether Close was pressed.
    fn episode_panel(&mut self, ui: &mut Ui, shared: &mut Shared, closable: bool) -> (Option<LibraryAction>, bool) {
        let Some(panel) = &mut self.panel else { return (None, false) };
        let series = panel.series.clone();
        let mut close = false;
        ui.horizontal(|ui| {
            let (rect, _) = ui.allocate_exact_size(Vec2::new(92.0, 138.0), Sense::hover());
            widgets::poster(ui, &mut shared.images, rect, &series.title, series.poster_url.as_deref(), None, false, false);
            ui.vertical(|ui| {
                ui.set_width(ui.available_width() - if closable { 36.0 } else { 0.0 });
                ui.add_space(40.0);
                ui.add(egui::Label::new(theme::heading(&series.title, 24.0)).wrap());
                let mut details = Vec::new();
                if let Some(y) = series.year {
                    details.push(y.to_string());
                }
                if let Some(r) = series.rating.filter(|r| *r > 0.0) {
                    details.push(format!("Rated {r:.1}"));
                }
                if !details.is_empty() {
                    ui.label(RichText::new(details.join(" · ")).size(13.0).color(MUTED));
                }
            });
            if closable {
                close = theme::icon(ui, "×", "Close", TEXT).clicked();
            }
        });
        ui.add_space(12.0);
        let result = panel.episodes.lock().unwrap().clone();
        let episodes = match result {
            None => {
                ui.centered_and_justified(|ui| ui.add(egui::Spinner::new().color(ACCENT)));
                return (None, close);
            }
            Some(Err(e)) => {
                widgets::empty_message(ui, &e);
                return (None, close);
            }
            Some(Ok(e)) if e.is_empty() => {
                widgets::empty_message(ui, "No episodes found");
                return (None, close);
            }
            Some(Ok(e)) => e,
        };
        let mut seasons: Vec<i32> = episodes.iter().map(|e| e.season).collect::<HashSet<_>>().into_iter().collect();
        seasons.sort();
        let season = panel.season.filter(|s| seasons.contains(s)).unwrap_or(seasons[0]);
        egui::ScrollArea::horizontal().id_salt("seasons").show(ui, |ui| {
            ui.horizontal(|ui| {
                for s in &seasons {
                    let on = *s == season;
                    let button = egui::Button::new(RichText::new(format!("Season {s}")).color(if on { ACCENT } else { TEXT }))
                        .fill(if on { ACCENT_SOFT } else { RAISED })
                        .stroke(egui::Stroke::NONE)
                        .corner_radius(10)
                        .min_size(Vec2::new(0.0, 40.0));
                    if ui.add(button.selected(on)).clicked() {
                        panel.season = Some(*s);
                    }
                }
            });
        });
        ui.add_space(8.0);
        let shown: Vec<&Episode> = episodes.iter().filter(|e| e.season == season).collect();
        let mut play = None;
        egui::ScrollArea::vertical().id_salt("episode list").auto_shrink(false).show_rows(ui, 61.0, shown.len(), |ui, range| {
            for e in &shown[range] {
                let (row, response) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 61.0), Sense::click());
                if response.hovered() {
                    ui.painter().rect_filled(row, 0.0, RAISED);
                }
                ui.painter().hline(row.x_range(), row.top(), egui::Stroke::new(1.0, LINE));
                ui.painter().text(row.left_center() + Vec2::new(4.0, 0.0), egui::Align2::LEFT_CENTER, e.number.to_string(), theme::heading_font(17.0), MUTED);
                let name_y = if e.duration.is_some() { row.center().y - 9.0 } else { row.center().y };
                let mut job = egui::text::LayoutJob::single_section(e.name.clone(), egui::TextFormat::simple(egui::FontId::proportional(15.0), TEXT));
                job.wrap = egui::text::TextWrapping { max_width: row.width() - 80.0, max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
                let galley = ui.fonts_mut(|f| f.layout_job(job));
                ui.painter().galley(Pos2::new(row.left() + 40.0, name_y - galley.size().y / 2.0), galley, TEXT);
                if let Some(d) = &e.duration {
                    ui.painter().text(Pos2::new(row.left() + 40.0, row.center().y + 11.0), egui::Align2::LEFT_CENTER, d, egui::FontId::proportional(12.0), MUTED);
                }
                ui.painter().text(row.right_center() - Vec2::new(8.0, 0.0), egui::Align2::RIGHT_CENTER, "▶", egui::FontId::proportional(16.0), ACCENT);
                if response.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    play = Some(*e);
                }
            }
        });
        let play = play.map(|episode| {
            let mut ordered: Vec<&Episode> = episodes.iter().collect();
            ordered.sort_by_key(|e| (e.season, e.number));
            let at = ordered.iter().position(|e| std::ptr::eq(*e, episode)).unwrap_or(0);
            let up_next = ordered[at + 1..].iter().map(|e| e.item.clone()).collect();
            LibraryAction::Play(episode.item.clone(), up_next)
        });
        (play, close)
    }
}
