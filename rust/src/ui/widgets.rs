//! Shared pieces, ported from `lib/ui/widgets.dart`.

use chrono::{DateTime, Local, Utc};
use cloud_iptv::models::{Category, EpgProgram, PlaylistChannel};

use super::images::Images;
use eframe::egui::{self, Color32, Rect, Response, RichText, Ui, Vec2};

use super::theme::{self, ACCENT, GROUND, LINE, MUTED};

const TILES: [Color32; 8] = [
    Color32::from_rgb(0x7F, 0xB7, 0xFF),
    Color32::from_rgb(0x8D, 0xE0, 0xC0),
    Color32::from_rgb(0xFF, 0x9E, 0xC4),
    Color32::from_rgb(0xC6, 0xB6, 0xFF),
    Color32::from_rgb(0x9B, 0xE1, 0xF0),
    Color32::from_rgb(0xFF, 0xC6, 0xA0),
    Color32::from_rgb(0xD5, 0xE5, 0x8A),
    Color32::from_rgb(0xFF, 0xB2, 0x24),
];

/// Up to two initials, for channels without a logo.
pub fn monogram(name: &str) -> String {
    let initials: String = name.split_whitespace().take(2).filter_map(|w| w.chars().next()).collect();
    if initials.is_empty() { "?".into() } else { initials.to_uppercase() }
}

/// The same colour per name as the Flutter app, which sums UTF-16 code units.
pub fn tile_color(seed: &str) -> Color32 {
    let sum: usize = seed.encode_utf16().map(usize::from).sum();
    TILES[sum % TILES.len()]
}

pub fn clock(t: DateTime<Utc>) -> String {
    t.with_timezone(&Local).format("%H:%M").to_string()
}

pub fn time_left(stop: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let minutes = (stop - now).num_minutes();
    if minutes < 60 { format!("{minutes} min left") } else { format!("{} h {} min left", minutes / 60, minutes % 60) }
}

/// 0 to 1 through `p` at `now`.
pub fn progress_of(p: &EpgProgram, now: DateTime<Utc>) -> f32 {
    let total = (p.stop_time - p.start_time).num_seconds();
    if total <= 0 {
        return 0.0;
    }
    ((now - p.start_time).num_seconds() as f32 / total as f32).clamp(0.0, 1.0)
}

/// The chosen category, unless it has since been hidden, locked or removed.
pub fn pick_category(picked: Option<&str>, categories: &[Category]) -> Option<String> {
    match picked {
        Some(p) if p == cloud_iptv::db::FAVORITES_CATEGORY_ID || categories.iter().any(|c| c.id == p) => {
            Some(p.to_string())
        }
        _ => categories.first().map(|c| c.id.clone()),
    }
}

/// The channel's logo on a raised tile, or coloured initials without one.
pub fn channel_logo(ui: &mut Ui, images: &mut Images, channel: &PlaylistChannel, size: f32) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(size), egui::Sense::hover());
    let radius = size * 0.19;
    let texture = channel.logo_url.as_deref().and_then(|url| images.get(ui.ctx(), url));
    match texture {
        Some(texture) => {
            ui.painter().rect_filled(rect, radius, theme::RAISED);
            let inner = rect.shrink(4.0);
            let fitted = Rect::from_center_size(inner.center(), super::images::contain_size(&texture, inner.size()));
            ui.painter().image(texture.id(), fitted, Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), Color32::WHITE);
        }
        None => {
            ui.painter().rect_filled(rect, radius, tile_color(&channel.name));
            let text = monogram(&channel.name);
            ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, text, theme::heading_font(size * 0.33), GROUND);
        }
    }
    response
}

/// A poster, or a coloured card carrying the title when there is none.
pub fn poster(ui: &Ui, images: &mut Images, rect: Rect, title: &str, url: Option<&str>, rating: Option<f64>, selected: bool, show_title: bool) {
    let painter = ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
    painter.rect_filled(rect, 12.0, tile_color(title));
    let texture = url.and_then(|u| images.get(ui.ctx(), u));
    match texture {
        Some(texture) => {
            let uv = super::images::cover_uv(&texture, rect.size());
            // Rounded like the card: an image brush on a rounded rect.
            painter.add(egui::epaint::RectShape::filled(rect, 12.0, Color32::WHITE).with_texture(texture.id(), uv));
        }
        None if show_title => {
            let mut job = egui::text::LayoutJob::single_section(
                title.to_string(),
                egui::TextFormat::simple(theme::heading_font(22.0), GROUND),
            );
            job.wrap = egui::text::TextWrapping { max_width: rect.width() - 28.0, max_rows: 4, break_anywhere: false, overflow_character: Some('…') };
            let galley = ui.fonts_mut(|f| f.layout_job(job));
            let pos = rect.left_bottom() + Vec2::new(14.0, -14.0 - galley.size().y);
            painter.galley(pos, galley, GROUND);
        }
        None => {}
    }
    if let Some(r) = rating.filter(|r| *r > 0.0) {
        let font = egui::FontId::new(12.0, egui::FontFamily::Name("strong".into()));
        let galley = painter.layout_no_wrap(format!("★ {r:.1}"), font, ACCENT);
        let pill = Rect::from_min_size(rect.right_top() + Vec2::new(-10.0 - galley.size().x - 16.0, 10.0), galley.size() + Vec2::new(16.0, 8.0));
        painter.rect_filled(pill, 7.0, GROUND);
        painter.galley(pill.min + Vec2::new(8.0, 4.0), galley, ACCENT);
    }
    if selected {
        painter.rect_stroke(rect, 12.0, egui::Stroke::new(3.0, ACCENT), egui::StrokeKind::Inside);
    }
}

/// Drawn at a fixed size, so it sits the same in any layout.
pub fn live_pill(ui: &mut Ui) {
    let font = egui::FontId::new(12.0, egui::FontFamily::Name("strong".into()));
    let galley = ui.painter().layout_no_wrap("LIVE".into(), font, ACCENT);
    let size = galley.size() + Vec2::new(8.0 + 13.0 + 8.0, 8.0);
    let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
    ui.painter().rect_filled(rect, 7.0, GROUND);
    ui.painter().circle_filled(rect.left_center() + Vec2::new(12.0, 0.0), 4.0, ACCENT);
    ui.painter().galley(rect.left_top() + Vec2::new(21.0, 4.0), galley, ACCENT);
}

/// A thin bar, filled to `value`.
pub fn progress(ui: &mut Ui, value: f32, height: f32, track: Color32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), height), egui::Sense::hover());
    paint_progress(ui, rect, value, track);
}

pub fn paint_progress(ui: &Ui, rect: Rect, value: f32, track: Color32) {
    ui.painter().rect_filled(rect, 2.0, track);
    let mut done = rect;
    done.set_width(rect.width() * value);
    ui.painter().rect_filled(done, 2.0, ACCENT);
}

pub fn search_field(ui: &mut Ui, text: &mut String, hint: &str) -> Response {
    ui.add(
        egui::TextEdit::singleline(text)
            .hint_text(format!("🔍  {hint}"))
            .desired_width(f32::INFINITY)
            .margin(egui::Margin::symmetric(14, 11))
            .background_color(theme::RAISED),
    )
}

/// One scrolling line of chips: providers can have hundreds of categories.
/// Returns the id picked this frame.
pub fn category_chips(ui: &mut Ui, chips: &[(String, String)], value: Option<&str>) -> Option<String> {
    let mut picked = None;
    egui::ScrollArea::horizontal().id_salt("chips").max_height(48.0).show(ui, |ui| {
        // A wheel cannot move a sideways row, so it does here.
        let wheel: f32 = ui.input(|i| {
            i.events
                .iter()
                .map(|e| match e {
                    egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Line, delta, .. } => delta.y * 48.0,
                    egui::Event::MouseWheel { delta, .. } => delta.y,
                    _ => 0.0,
                })
                .sum()
        });
        if wheel != 0.0 && ui.rect_contains_pointer(ui.clip_rect()) {
            ui.scroll_with_delta_animation(Vec2::new(wheel, 0.0), egui::style::ScrollAnimation::none());
        }
        ui.horizontal(|ui| {
            for (id, name) in chips {
                let on = Some(id.as_str()) == value;
                let text = RichText::new(name).color(if on { theme::ACCENT_INK } else { theme::TEXT });
                let chip = egui::Button::new(text)
                    .fill(if on { ACCENT } else { Color32::TRANSPARENT })
                    .stroke(egui::Stroke::new(1.0, if on { ACCENT } else { LINE }))
                    .corner_radius(22)
                    .min_size(Vec2::new(0.0, 40.0));
                if ui.add(chip.selected(on)).clicked() {
                    picked = Some(id.clone());
                }
            }
        });
    });
    picked
}

pub fn empty_message(ui: &mut Ui, text: &str) {
    ui.centered_and_justified(|ui| ui.label(RichText::new(text).color(MUTED)));
}

/// What is on and up next, from the local guide only.
#[derive(Default, Clone)]
pub struct Schedule {
    pub now: Option<EpgProgram>,
    pub next: Vec<EpgProgram>,
}

impl Schedule {
    pub fn split(programs: Vec<EpgProgram>, now: DateTime<Utc>) -> Self {
        let (current, next): (Vec<_>, Vec<_>) = programs.into_iter().partition(|p| p.start_time <= now);
        Self { now: current.into_iter().next(), next }
    }
}

pub fn line(ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), egui::Sense::hover());
    ui.painter().rect_filled(rect, 0.0, LINE);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monograms_take_two_initials() {
        assert_eq!(monogram("bbc one hd"), "BO");
        assert_eq!(monogram("  "), "?");
        assert_eq!(monogram("ÆØÅ tv"), "ÆT");
    }

    #[test]
    fn time_left_reads_like_the_flutter_app() {
        let now = Utc::now();
        assert_eq!(time_left(now + chrono::Duration::minutes(42), now), "42 min left");
        assert_eq!(time_left(now + chrono::Duration::minutes(135), now), "2 h 15 min left");
    }
}
