//! The Guide tab, ported from `lib/ui/guide_tab.dart`: a 12 hour timeline per
//! channel, reminders, and catch-up.
//!
//! One scroll area moves both ways; the channel names and the time ruler are
//! painted over it at the viewport's edge, so they stay pinned.

use std::collections::HashMap;
use std::sync::Arc;

use chrono::{DateTime, Duration, Local, Timelike, Utc};
use cloud_iptv::db::Reminder;
use cloud_iptv::models::{Category, CategoryKind, EpgProgram, PlaylistChannel};
use cloud_iptv::xtream::can_catch_up;
use eframe::egui::{self, Color32, FontId, Galley, Pos2, Rect, RichText, Sense, Ui, Vec2};

use super::Shared;
use super::theme::{self, ACCENT, ACCENT_INK, ACCENT_TEXT, FIELD_LINE, LINE, MUTED, PANEL, RAISED, TEXT};
use super::widgets::{self, clock};

const PX_PER_MINUTE: f32 = 4.5;
const NAME_WIDTH: f32 = 208.0;
const ROW_HEIGHT: f32 = 76.0;
const RULER_HEIGHT: f32 = 44.0;
const HOURS: i64 = 12;
const TIMELINE_WIDTH: f32 = HOURS as f32 * 60.0 * PX_PER_MINUTE;
const AIRING: Color32 = Color32::from_rgb(0x3A, 0x2F, 0x12);
const AIRING_TIME: Color32 = Color32::from_rgb(0xE8, 0xC4, 0x7A);

/// What the tab asks the app to do.
pub enum GuideAction {
    Channel(PlaylistChannel, Vec<PlaylistChannel>),
    CatchUp(PlaylistChannel, EpgProgram),
}

#[derive(Default)]
pub struct GuideTab {
    picked: Option<String>,
    /// The generation, category and window start the lists were read for.
    loaded: Option<(u64, Option<String>, i64)>,
    categories: Vec<Category>,
    channels: Vec<PlaylistChannel>,
    reminders: Vec<Reminder>,
    rows: HashMap<String, Vec<EpgProgram>>,
    catch_up: Option<(PlaylistChannel, Vec<EpgProgram>)>,
}

/// Half an hour before the current whole hour, so the window shifts hourly.
fn window_start(now: DateTime<Utc>) -> DateTime<Utc> {
    let local = now.with_timezone(&Local);
    let hour = local.with_minute(0).and_then(|t| t.with_second(0)).and_then(|t| t.with_nanosecond(0)).unwrap_or(local);
    hour.with_timezone(&Utc) - Duration::minutes(30)
}

/// Clamped, as programmes may start before or end after the window.
fn x_of(t: DateTime<Utc>, from: DateTime<Utc>) -> f32 {
    (t - from).num_minutes().clamp(0, HOURS * 60) as f32 * PX_PER_MINUTE
}

/// One or two lines, cut with an ellipsis.
fn elided(ui: &Ui, text: &str, font: FontId, color: Color32, width: f32, rows: usize) -> Arc<Galley> {
    let mut job = egui::text::LayoutJob::single_section(text.to_string(), egui::TextFormat::simple(font, color));
    job.wrap = egui::text::TextWrapping { max_width: width.max(1.0), max_rows: rows, break_anywhere: rows == 1, overflow_character: Some('…') };
    ui.fonts_mut(|f| f.layout_job(job))
}

impl GuideTab {
    fn reload(&mut self, shared: &Shared, stamp: (u64, Option<String>, i64)) {
        let db = &shared.db;
        self.categories = db.categories(CategoryKind::Live).unwrap_or_default();
        let category = widgets::pick_category(self.picked.as_deref(), &self.categories);
        self.channels = db.channels(category.as_deref(), "").unwrap_or_default();
        self.reminders = db.reminders().unwrap_or_default();
        self.rows.clear();
        self.loaded = Some(stamp);
    }

    pub fn show(&mut self, ui: &mut Ui, shared: &mut Shared) -> Option<GuideAction> {
        let now = Utc::now();
        let from = window_start(now);
        let stamp = (shared.sync.generation(), self.picked.clone(), from.timestamp());
        if self.loaded.as_ref() != Some(&stamp) {
            self.reload(shared, stamp);
        }
        // The now line moves each minute.
        ui.ctx().request_repaint_after(std::time::Duration::from_secs(60 - now.second() as u64));
        let category = widgets::pick_category(self.picked.as_deref(), &self.categories);
        let mut action = None;

        egui::Frame::new().inner_margin(egui::Margin { left: 32, right: 32, top: 28, bottom: 24 }).show(ui, |ui| {
            ui.label(theme::heading("Guide", 28.0));
            ui.add_space(12.0);
            let chips: Vec<(String, String)> = std::iter::once((cloud_iptv::db::FAVORITES_CATEGORY_ID.into(), "Favorites".into()))
                .chain(self.categories.iter().map(|c| (c.id.clone(), c.name.clone())))
                .collect();
            if let Some(id) = widgets::category_chips(ui, &chips, category.as_deref()) {
                self.picked = Some(id);
            }
            ui.add_space(12.0);
            egui::Frame::new().fill(PANEL).stroke(egui::Stroke::new(1.0, LINE)).corner_radius(14).show(ui, |ui| {
                ui.set_min_size(ui.available_size());
                if self.channels.is_empty() {
                    widgets::empty_message(ui, "Nothing here yet. Add a source in Sources.");
                    return;
                }
                action = self.grid(ui, shared, from, now);
            });
        });
        if let Some(a) = self.catch_up_dialog(ui.ctx()) {
            action = Some(a);
        }
        action
    }

    fn grid(&mut self, ui: &mut Ui, shared: &mut Shared, from: DateTime<Utc>, now: DateTime<Utc>) -> Option<GuideAction> {
        let mut action = None;
        let count = self.channels.len();
        egui::ScrollArea::both().auto_shrink(false).show_viewport(ui, |ui, viewport| {
            let origin = ui.min_rect().min;
            ui.set_min_size(Vec2::new(NAME_WIDTH + TIMELINE_WIDTH, RULER_HEIGHT + count as f32 * ROW_HEIGHT));
            let painter = ui.painter().clone();
            // What is under the pinned name column and ruler takes no clicks.
            let open = Rect::from_min_max(
                origin + viewport.min.to_vec2() + Vec2::new(NAME_WIDTH, RULER_HEIGHT),
                origin + viewport.max.to_vec2(),
            );
            let first = ((viewport.min.y - RULER_HEIGHT) / ROW_HEIGHT).floor().max(0.0) as usize;
            let last = ((viewport.max.y / ROW_HEIGHT).ceil() as usize + 1).min(count);
            let timeline_x = origin.x + NAME_WIDTH;

            for i in first..last {
                let channel = self.channels[i].clone();
                let top = origin.y + RULER_HEIGHT + i as f32 * ROW_HEIGHT;
                let key = channel.epg_key().to_string();
                let programs = self
                    .rows
                    .entry(key.clone())
                    .or_insert_with(|| shared.db.programs(&key, from, from + Duration::hours(HOURS)).unwrap_or_default())
                    .clone();
                painter.hline(origin.x..=origin.x + NAME_WIDTH + TIMELINE_WIDTH, top + ROW_HEIGHT, egui::Stroke::new(1.0, LINE));
                if programs.is_empty() {
                    let rect = Rect::from_min_size(Pos2::new(timeline_x + 6.0, top + 6.0), Vec2::new(420.0, ROW_HEIGHT - 12.0));
                    painter.rect_stroke(rect, 9.0, egui::Stroke::new(1.0, FIELD_LINE), egui::StrokeKind::Inside);
                    painter.text(rect.left_center() + Vec2::new(14.0, 0.0), egui::Align2::LEFT_CENTER, "No guide data for this channel", FontId::proportional(13.0), MUTED);
                }
                for p in &programs {
                    let (x0, x1) = (x_of(p.start_time, from), x_of(p.stop_time, from));
                    if x1 - x0 < 4.0 {
                        continue;
                    }
                    let rect = Rect::from_min_max(Pos2::new(timeline_x + x0, top + 6.0), Pos2::new(timeline_x + x1 - 3.0, top + ROW_HEIGHT - 6.0));
                    if let Some(a) = self.block(ui, shared, &painter, rect, open, &channel, p, now) {
                        action = Some(a);
                    }
                }
            }

            // The now line, under the pinned column.
            let now_x = timeline_x + x_of(now, from);
            painter.vline(now_x, (origin.y + viewport.min.y)..=(origin.y + viewport.max.y), egui::Stroke::new(2.0, ACCENT));

            // Pinned channel names.
            let left = origin.x + viewport.min.x;
            painter.rect_filled(Rect::from_min_size(Pos2::new(left, origin.y + viewport.min.y), Vec2::new(NAME_WIDTH, viewport.height())), 0.0, PANEL);
            for i in first..last {
                let top = origin.y + RULER_HEIGHT + i as f32 * ROW_HEIGHT;
                let rect = Rect::from_min_size(Pos2::new(left, top), Vec2::new(NAME_WIDTH, ROW_HEIGHT));
                if let Some(a) = self.name_cell(ui, shared, rect, i) {
                    action = Some(a);
                }
            }
            painter.vline(left + NAME_WIDTH, (origin.y + viewport.min.y)..=(origin.y + viewport.max.y), egui::Stroke::new(1.0, LINE));

            // Pinned ruler.
            let ruler_top = origin.y + viewport.min.y;
            painter.rect_filled(Rect::from_min_size(Pos2::new(origin.x + viewport.min.x, ruler_top), Vec2::new(viewport.width(), RULER_HEIGHT)), 0.0, PANEL);
            for h in 0..HOURS {
                let x = timeline_x + h as f32 * 60.0 * PX_PER_MINUTE;
                if x + 60.0 * PX_PER_MINUTE < left + NAME_WIDTH {
                    continue;
                }
                painter.vline(x, ruler_top..=ruler_top + RULER_HEIGHT, egui::Stroke::new(1.0, LINE));
                painter.text(Pos2::new(x + 10.0, ruler_top + RULER_HEIGHT / 2.0), egui::Align2::LEFT_CENTER, clock(from + Duration::hours(h)), FontId::proportional(13.0), MUTED);
            }
            if now_x > left + NAME_WIDTH {
                let badge = Rect::from_center_size(Pos2::new(now_x, ruler_top + 22.0), Vec2::new(54.0, 26.0));
                painter.rect_filled(badge, 7.0, ACCENT);
                painter.text(badge.center(), egui::Align2::CENTER_CENTER, clock(now), FontId::new(12.0, egui::FontFamily::Name("strong".into())), ACCENT_INK);
            }
            // The corner over the names.
            let corner = Rect::from_min_size(Pos2::new(left, ruler_top), Vec2::new(NAME_WIDTH, RULER_HEIGHT));
            painter.rect_filled(corner, 0.0, PANEL);
            painter.text(corner.left_center() + Vec2::new(16.0, 0.0), egui::Align2::LEFT_CENTER, "Today", FontId::proportional(13.0), MUTED);
            painter.hline(origin.x + viewport.min.x..=origin.x + viewport.max.x, ruler_top + RULER_HEIGHT, egui::Stroke::new(1.0, LINE));
        });
        action
    }

    #[allow(clippy::too_many_arguments)]
    fn block(&mut self, ui: &mut Ui, shared: &mut Shared, painter: &egui::Painter, rect: Rect, open: Rect, channel: &PlaylistChannel, p: &EpgProgram, now: DateTime<Utc>) -> Option<GuideAction> {
        let airing = p.start_time <= now && p.stop_time > now;
        let reminded = self.reminders.iter().any(|r| r.channel_id == channel.id && r.start_time == p.start_time);
        let catch_up = can_catch_up(channel, p, now);
        let hit = rect.intersect(open);
        let response = (hit.width() > 0.0 && hit.height() > 0.0)
            .then(|| ui.interact(hit, egui::Id::unique(("guide block", &channel.id, p.start_time.timestamp())), Sense::click()));
        let hovered = response.as_ref().is_some_and(|r| r.hovered());
        let fill = match (airing, hovered) {
            (true, _) => AIRING,
            (false, true) => LINE,
            (false, false) => RAISED,
        };
        painter.rect_filled(rect, 9.0, fill);
        let clip = painter.with_clip_rect(rect.intersect(painter.clip_rect()));
        let badge = if reminded { Some("🔔") } else if catch_up { Some("↺") } else { None };
        let mut x = rect.left() + 10.0;
        if let Some(b) = badge {
            clip.text(Pos2::new(x, rect.center().y - 9.0), egui::Align2::LEFT_CENTER, b, FontId::proportional(13.0), ACCENT);
            x += 18.0;
        }
        let title_font = FontId::new(13.0, egui::FontFamily::Name("strong".into()));
        let title = elided(ui, &p.title, title_font, if airing { ACCENT_TEXT } else { TEXT }, rect.right() - 10.0 - x, 1);
        clip.galley(Pos2::new(x, rect.center().y - 9.0 - title.size().y / 2.0), title, TEXT);
        clip.text(
            Pos2::new(rect.left() + 10.0, rect.center().y + 10.0),
            egui::Align2::LEFT_CENTER,
            format!("{} – {}", clock(p.start_time), clock(p.stop_time)),
            FontId::proportional(12.0),
            if airing { AIRING_TIME } else { MUTED },
        );
        let response = response?;
        let response = response.on_hover_text(&p.title).on_hover_cursor(egui::CursorIcon::PointingHand);
        if !response.clicked() {
            return None;
        }
        if p.start_time > now {
            self.toggle_reminder(shared, channel, p, !reminded);
            None
        } else if catch_up {
            Some(GuideAction::CatchUp(channel.clone(), p.clone()))
        } else {
            Some(GuideAction::Channel(channel.clone(), self.channels.clone()))
        }
    }

    fn toggle_reminder(&mut self, shared: &mut Shared, channel: &PlaylistChannel, p: &EpgProgram, on: bool) {
        let db = &shared.db;
        let saved = if on { db.add_reminder(&channel.id, p) } else { db.remove_reminder(&channel.id, p.start_time) };
        if saved.is_ok() {
            self.reminders = db.reminders().unwrap_or_default();
            shared.toast(if on { format!("We'll remind you before {}", p.title) } else { "Reminder removed".into() });
        }
    }

    fn name_cell(&mut self, ui: &mut Ui, shared: &mut Shared, rect: Rect, i: usize) -> Option<GuideAction> {
        let channel = self.channels[i].clone();
        let response = ui.interact(rect, egui::Id::unique(("guide name", &channel.id)), Sense::click());
        let painter = ui.painter();
        if response.hovered() {
            painter.rect_filled(rect, 0.0, RAISED);
        }
        painter.hline(rect.x_range(), rect.bottom(), egui::Stroke::new(1.0, LINE));
        let mut cell = ui.new_child(
            egui::UiBuilder::new().max_rect(rect.shrink2(Vec2::new(14.0, 0.0))).layout(egui::Layout::left_to_right(egui::Align::Center)),
        );
        widgets::channel_logo(&mut cell, &mut shared.images, &channel, 40.0);
        let archive = channel.archive_days > 0;
        let width = cell.available_width() - if archive { 30.0 } else { 0.0 };
        let name = elided(&cell, &channel.name, FontId::new(15.0, egui::FontFamily::Name("strong".into())), TEXT, width, 2);
        let (name_rect, _) = cell.allocate_exact_size(Vec2::new(width, name.size().y), Sense::hover());
        cell.painter().galley(name_rect.min, name, TEXT);
        if archive && theme::icon(&mut cell, "↺", &format!("Catch up on {}", channel.name), MUTED).clicked() {
            let now = Utc::now();
            let mut past: Vec<_> = shared
                .db
                .programs(channel.epg_key(), now - Duration::days(channel.archive_days), now)
                .unwrap_or_default()
                .into_iter()
                .filter(|p| can_catch_up(&channel, p, now))
                .collect();
            past.reverse();
            self.catch_up = Some((channel, past));
            return None;
        }
        response.on_hover_cursor(egui::CursorIcon::PointingHand).clicked().then(|| GuideAction::Channel(channel, self.channels.clone()))
    }

    fn catch_up_dialog(&mut self, ctx: &egui::Context) -> Option<GuideAction> {
        let (channel, programs) = self.catch_up.as_ref()?;
        let mut action = None;
        let modal = theme::modal("catch up").show(ctx, |ui| {
            ui.set_width(480.0);
            ui.label(theme::heading(format!("Catch up on {}", channel.name), 22.0));
            ui.add_space(6.0);
            if programs.is_empty() {
                ui.label(RichText::new("No past programmes in the guide").color(MUTED));
            }
            egui::ScrollArea::vertical().max_height(420.0).show(ui, |ui| {
                for p in programs {
                    let row = ui.add(
                        egui::Button::new(format!("{}\n{} – {}", p.title, clock(p.start_time), clock(p.stop_time)))
                            .frame(false)
                            .min_size(Vec2::new(ui.available_width(), 44.0)),
                    );
                    if row.clicked() {
                        action = Some(GuideAction::CatchUp(channel.clone(), p.clone()));
                    }
                }
            });
            ui.add_space(6.0);
            theme::outlined(ui, "Close", true).clicked()
        });
        if action.is_some() || modal.inner || modal.should_close() {
            self.catch_up = None;
        }
        action
    }
}

