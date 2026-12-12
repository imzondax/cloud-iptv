//! The Live TV tab, ported from `lib/ui/live_tab.dart`: categories, the
//! channel list, and a preview pane on wide windows.

use std::collections::{HashMap, HashSet};

use chrono::Utc;
use cloud_iptv::db::FAVORITES_CATEGORY_ID;
use cloud_iptv::models::{Category, CategoryKind, PlaylistChannel};
use eframe::egui::{self, Color32, RichText, Sense, Ui, Vec2};

use super::Shared;
use super::theme::{self, ACCENT, ACCENT_SOFT, BODY, LINE, MUTED, PANEL, RAISED, TEXT};
use super::widgets::{self, clock, progress_of, time_left};

const SAVED_CATEGORY: &str = "category_live";

/// What the tab asks the app to do.
pub enum Play {
    Channel(PlaylistChannel, Vec<PlaylistChannel>),
}

#[derive(Default)]
pub struct LiveTab {
    picked: Option<String>,
    search: String,
    selected: Option<String>,
    /// The generation, category and search the lists were read for.
    loaded: Option<(u64, Option<String>, String)>,
    categories: Vec<Category>,
    counts: HashMap<String, i64>,
    favorites: HashSet<String>,
    channels: Vec<PlaylistChannel>,
}

impl LiveTab {
    fn reload(&mut self, shared: &Shared, generation: u64) {
        let db = &shared.db;
        if self.picked.is_none() {
            self.picked = db.setting(SAVED_CATEGORY).ok().flatten();
        }
        self.categories = db.categories(CategoryKind::Live).unwrap_or_default();
        self.counts = db.category_counts().unwrap_or_default();
        self.favorites = db.favorite_ids().unwrap_or_default();
        let category = widgets::pick_category(self.picked.as_deref(), &self.categories);
        self.channels = db.channels(category.as_deref(), &self.search).unwrap_or_default();
        self.loaded = Some((generation, self.picked.clone(), self.search.clone()));
    }

    pub fn show(&mut self, ui: &mut Ui, shared: &mut Shared) -> Option<Play> {
        let generation = shared.sync.generation();
        if self.loaded != Some((generation, self.picked.clone(), self.search.clone())) {
            self.reload(shared, generation);
        }
        let category = widgets::pick_category(self.picked.as_deref(), &self.categories);
        let show_preview = ui.available_width() >= 1100.0;
        let mut play = None;

        egui::Panel::left("live categories")
            .exact_size(264.0)
            .resizable(false)
            .frame(egui::Frame::new().fill(theme::GROUND).stroke(egui::Stroke::new(1.0, LINE)))
            .show(ui, |ui| self.category_pane(ui, shared, category.as_deref()));
        let selected = self
            .channels
            .iter()
            .find(|c| Some(&c.id) == self.selected.as_ref())
            .or(self.channels.first())
            .cloned();
        if show_preview {
            egui::Panel::right("live preview")
                .exact_size(368.0)
                .resizable(false)
                .frame(egui::Frame::new().fill(PANEL).stroke(egui::Stroke::new(1.0, LINE)))
                .show(ui, |ui| {
                    if let Some(c) = &selected {
                        if preview_pane(ui, shared, c) {
                            play = Some(Play::Channel(c.clone(), self.channels.clone()));
                        }
                    }
                });
        }
        egui::CentralPanel::default()
            .frame(egui::Frame::new().inner_margin(egui::Margin { left: 20, right: 20, top: 28, bottom: 0 }))
            .show(ui, |ui| {
                widgets::search_field(ui, &mut self.search, "Search channels");
                ui.add_space(6.0);
                if self.channels.is_empty() {
                    widgets::empty_message(ui, "Nothing here yet. Add a source in Sources.");
                    return;
                }
                let selected_id = show_preview.then(|| selected.as_ref().map(|c| c.id.clone())).flatten();
                egui::ScrollArea::vertical().auto_shrink(false).show_rows(ui, 84.0, self.channels.len(), |ui, range| {
                    for i in range {
                        let channel = &self.channels[i];
                        let row = channel_row(ui, shared, channel, selected_id.as_ref() == Some(&channel.id), &mut self.favorites);
                        // Without the preview pane a click has nothing to select.
                        if row.double_clicked() || (row.clicked() && !show_preview) {
                            play = Some(Play::Channel(channel.clone(), self.channels.clone()));
                        } else if row.clicked() {
                            self.selected = Some(channel.id.clone());
                        }
                    }
                });
            });
        play
    }

    fn category_pane(&mut self, ui: &mut Ui, shared: &Shared, value: Option<&str>) {
        ui.add_space(28.0);
        ui.horizontal(|ui| {
            ui.add_space(28.0);
            ui.label(theme::heading("Live TV", 28.0));
        });
        ui.add_space(12.0);
        let rows: Vec<(String, String, i64)> = std::iter::once((
            FAVORITES_CATEGORY_ID.to_string(),
            "Favorites".to_string(),
            self.favorites.len() as i64,
        ))
        .chain(self.categories.iter().map(|c| (c.id.clone(), c.name.clone(), self.counts.get(&c.id).copied().unwrap_or(0))))
        .collect();
        egui::ScrollArea::vertical().auto_shrink(false).show_rows(ui, 46.0, rows.len(), |ui, range| {
            for (id, name, count) in &rows[range] {
                let selected = Some(id.as_str()) == value;
                ui.horizontal(|ui| {
                    ui.add_space(16.0);
                    let (rect, response) = ui.allocate_exact_size(Vec2::new(ui.available_width() - 16.0, 44.0), Sense::click());
                    let fill = if selected { ACCENT_SOFT } else if response.hovered() { RAISED } else { Color32::TRANSPARENT };
                    ui.painter().rect_filled(rect, 10.0, fill);
                    let color = if selected { ACCENT } else { TEXT };
                    let count_text = count.to_string();
                    let count_width = 12.0 + count_text.len() as f32 * 8.0;
                    let name_rect = egui::Rect::from_min_max(rect.min + Vec2::new(12.0, 0.0), rect.max - Vec2::new(count_width, 0.0));
                    let mut text = RichText::new(name).color(color);
                    if selected {
                        text = theme::strong(name).color(color);
                    }
                    ui.scope_builder(
                        egui::UiBuilder::new().max_rect(name_rect).layout(egui::Layout::left_to_right(egui::Align::Center)),
                        |ui| ui.add(egui::Label::new(text).truncate().selectable(false)),
                    );
                    ui.painter().text(
                        rect.right_center() - Vec2::new(12.0, 0.0),
                        egui::Align2::RIGHT_CENTER,
                        count_text,
                        egui::FontId::proportional(12.0),
                        if selected { ACCENT } else { MUTED },
                    );
                    if response.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        self.picked = Some(id.clone());
                        let _ = shared.db.save_setting(SAVED_CATEGORY, id);
                    }
                });
                ui.add_space(2.0);
            }
        });
    }
}

fn channel_row(
    ui: &mut Ui,
    shared: &mut Shared,
    channel: &PlaylistChannel,
    selected: bool,
    favorites: &mut HashSet<String>,
) -> egui::Response {
    let now = Utc::now();
    let program = shared.schedule(channel.epg_key()).now;
    let (rect, response) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 80.0), Sense::click());
    let fill = if selected { RAISED } else if response.hovered() { PANEL } else { Color32::TRANSPARENT };
    ui.painter().rect_filled(rect, 12.0, fill);
    let inner = rect.shrink2(Vec2::new(12.0, 10.0));
    let mut row = ui.new_child(egui::UiBuilder::new().max_rect(inner).layout(egui::Layout::left_to_right(egui::Align::Center)));
    widgets::channel_logo(&mut row, &mut shared.images, channel, 52.0);
    row.add_space(6.0);
    let favorite = favorites.contains(&channel.id);
    let text_width = row.available_width() - 44.0;
    row.vertical(|ui| {
        ui.set_width(text_width);
        ui.spacing_mut().item_spacing.y = 4.0;
        // Centred in the row, with or without a programme under the name.
        ui.add_space(if program.is_some() { 6.0 } else { 20.0 });
        ui.horizontal(|ui| {
            let left = program.as_ref().map(|p| time_left(p.stop_time, now));
            let reserve = if left.is_some() { 110.0 } else { 0.0 };
            let width = ui.available_width() - reserve;
            ui.allocate_ui_with_layout(Vec2::new(width, 18.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.set_width(width);
                ui.add(egui::Label::new(theme::strong(&channel.name)).truncate().selectable(false));
            });
            if let Some(left) = left {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.label(RichText::new(left).size(12.0).color(MUTED));
                });
            }
        });
        if let Some(p) = &program {
            ui.add(egui::Label::new(RichText::new(&p.title).size(13.0).color(MUTED)).truncate().selectable(false));
            widgets::progress(ui, progress_of(p, now), 3.0, LINE);
        }
    });
    let tip = if favorite { "Remove from favorites" } else { "Add to favorites" };
    let star = row.add(
        egui::Button::new(RichText::new(if favorite { "★" } else { "☆" }).size(20.0).color(if favorite { ACCENT } else { MUTED }))
            .frame(false),
    );
    if star.on_hover_text(tip).clicked() {
        let _ = shared.db.set_favorite(&channel.id, !favorite);
        if favorite { favorites.remove(&channel.id) } else { favorites.insert(channel.id.clone()) };
        shared.touch();
    }
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Returns true when Watch now is pressed.
fn preview_pane(ui: &mut Ui, shared: &mut Shared, channel: &PlaylistChannel) -> bool {
    let schedule = shared.schedule(channel.epg_key());
    let mut watch = false;
    egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
        egui::Frame::new().inner_margin(egui::Margin { left: 24, right: 24, top: 28, bottom: 24 }).show(ui, |ui| {
            ui.set_width(ui.available_width());
            let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 200.0), Sense::hover());
            ui.painter().rect_filled(rect, 14.0, RAISED);
            let inner = rect.shrink(16.0);
            let mut art = ui.new_child(egui::UiBuilder::new().max_rect(inner).layout(egui::Layout::left_to_right(egui::Align::Max)));
            widgets::channel_logo(&mut art, &mut shared.images, channel, 72.0);
            art.with_layout(egui::Layout::right_to_left(egui::Align::Max), widgets::live_pill);
            ui.add_space(10.0);
            let program = schedule.now.as_ref();
            ui.label(RichText::new(if program.is_none() { "Live now" } else { &channel.name }).size(13.0).color(MUTED));
            ui.label(theme::heading(program.map_or(&channel.name, |p| &p.title), 24.0));
            if let Some(p) = program {
                ui.label(RichText::new(format!("{} – {}", clock(p.start_time), clock(p.stop_time))).size(13.0).color(MUTED));
            }
            ui.add_space(8.0);
            watch = theme::filled(ui, "▶  Watch now", true).clicked();
            if let Some(about) = program.and_then(|p| p.description.as_deref()) {
                ui.add_space(8.0);
                // shortcut: no five-line clamp as in Flutter; long text just scrolls.
                ui.label(RichText::new(about).color(BODY));
            }
            if !schedule.next.is_empty() {
                ui.add_space(8.0);
                ui.label(theme::strong("Up next").size(12.0).color(MUTED));
                for p in schedule.next.iter().take(3) {
                    widgets::line(ui);
                    ui.horizontal(|ui| {
                        ui.add_sized(Vec2::new(48.0, 18.0), egui::Label::new(RichText::new(clock(p.start_time)).size(13.0).color(MUTED)));
                        ui.label(RichText::new(&p.title).size(13.0));
                    });
                }
            }
        });
    });
    watch
}
