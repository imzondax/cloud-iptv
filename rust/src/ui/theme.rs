//! The "On Air" palette and widgets, ported from `lib/ui/theme.dart`. One
//! accent, like a studio tally light.

use std::sync::Arc;

use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Margin, Response, RichText, Stroke,
    Ui, Vec2,
};

pub const GROUND: Color32 = Color32::from_rgb(0x0E, 0x11, 0x16);
pub const PANEL: Color32 = Color32::from_rgb(0x15, 0x1A, 0x21);
pub const RAISED: Color32 = Color32::from_rgb(0x1E, 0x24, 0x2D);
pub const LINE: Color32 = Color32::from_rgb(0x2B, 0x32, 0x3D);
pub const FIELD_LINE: Color32 = Color32::from_rgb(0x3A, 0x42, 0x50);
pub const TEXT: Color32 = Color32::from_rgb(0xF0, 0xF2, 0xF5);
pub const BODY: Color32 = Color32::from_rgb(0xC7, 0xCE, 0xD8);
pub const MUTED: Color32 = Color32::from_rgb(0xA3, 0xAD, 0xBA);
pub const ACCENT: Color32 = Color32::from_rgb(0xFF, 0xB2, 0x24);
pub const ACCENT_INK: Color32 = Color32::from_rgb(0x1A, 0x12, 0x04);
pub const ACCENT_SOFT: Color32 = Color32::from_rgb(0x2A, 0x24, 0x15);
pub const ACCENT_TEXT: Color32 = Color32::from_rgb(0xFF, 0xD2, 0x7A);

const HEADING: &str = "heading";
const STRONG: &str = "strong";

pub fn install(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let mut add = |name: &str, bytes: &'static [u8]| {
        fonts.font_data.insert(name.into(), Arc::new(FontData::from_static(bytes)));
    };
    add("Inter", include_bytes!("../../../assets/fonts/Inter-400.ttf"));
    add("Inter SemiBold", include_bytes!("../../../assets/fonts/Inter-600.ttf"));
    add("Space Grotesk", include_bytes!("../../../assets/fonts/SpaceGrotesk-600.ttf"));
    // egui's own fonts stay behind ours, for its icons and emoji.
    let fallback = fonts.families[&FontFamily::Proportional].clone();
    let family = |first: &str| [vec![first.to_string()], fallback.clone()].concat();
    fonts.families.insert(FontFamily::Proportional, family("Inter"));
    fonts.families.insert(FontFamily::Name(STRONG.into()), family("Inter SemiBold"));
    fonts.families.insert(FontFamily::Name(HEADING.into()), family("Space Grotesk"));
    ctx.set_fonts(fonts);

    ctx.global_style_mut(|style| {
        style.text_styles.insert(egui::TextStyle::Body, FontId::proportional(15.0));
        style.text_styles.insert(egui::TextStyle::Button, FontId::proportional(15.0));
        style.text_styles.insert(egui::TextStyle::Small, FontId::proportional(13.0));
        style.spacing.item_spacing = Vec2::new(8.0, 8.0);
        style.spacing.button_padding = Vec2::new(16.0, 8.0);
        style.spacing.interact_size.y = 36.0;
        let v = &mut style.visuals;
        *v = egui::Visuals::dark();
        v.panel_fill = GROUND;
        v.window_fill = PANEL;
        v.window_stroke = Stroke::new(1.0, LINE);
        v.window_corner_radius = CornerRadius::same(18);
        v.extreme_bg_color = GROUND;
        v.faint_bg_color = PANEL;
        v.override_text_color = Some(TEXT);
        v.hyperlink_color = ACCENT_TEXT;
        v.selection.bg_fill = ACCENT_SOFT;
        v.selection.stroke = Stroke::new(1.5, ACCENT);
        v.text_cursor.stroke = Stroke::new(2.0, ACCENT);
        for (w, fill) in [
            (&mut v.widgets.noninteractive, PANEL),
            (&mut v.widgets.inactive, RAISED),
            (&mut v.widgets.hovered, LINE),
            (&mut v.widgets.active, FIELD_LINE),
            (&mut v.widgets.open, RAISED),
        ] {
            w.bg_fill = fill;
            w.weak_bg_fill = fill;
            w.corner_radius = CornerRadius::same(12);
            w.fg_stroke.color = TEXT;
        }
        v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, LINE);
        v.widgets.noninteractive.fg_stroke.color = BODY;
        v.widgets.inactive.bg_stroke = Stroke::new(1.0, FIELD_LINE);
        v.widgets.hovered.bg_stroke = Stroke::new(1.0, MUTED);
        v.widgets.active.bg_stroke = Stroke::new(1.0, ACCENT);
    });
}

pub fn heading_font(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name(HEADING.into()))
}

pub fn heading(text: impl Into<String>, size: f32) -> RichText {
    RichText::new(text).font(heading_font(size)).color(TEXT)
}

pub fn strong(text: impl Into<String>) -> RichText {
    RichText::new(text).family(FontFamily::Name(STRONG.into())).color(TEXT)
}

pub fn muted(text: impl Into<String>) -> RichText {
    RichText::new(text).size(13.0).color(MUTED)
}

/// A bordered panel, as `_Card` in the Flutter app.
pub fn card<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    egui::Frame::new()
        .fill(PANEL)
        .stroke(Stroke::new(1.0, LINE))
        .corner_radius(14)
        .inner_margin(Margin::symmetric(20, 18))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
        .inner
}

/// A dialog with the Flutter app's padding and corners.
pub fn modal(id: &str) -> egui::Modal {
    egui::Modal::new(egui::Id::unique(id))
        .frame(egui::Frame::new().fill(PANEL).stroke(Stroke::new(1.0, LINE)).corner_radius(18).inner_margin(24))
}

/// A note on accent ground, for sync problems.
pub fn notice(ui: &mut Ui, text: &str) {
    egui::Frame::new().fill(ACCENT_SOFT).corner_radius(10).inner_margin(12).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(RichText::new(text).size(13.0).color(ACCENT_TEXT));
    });
}

pub fn filled(ui: &mut Ui, label: &str, enabled: bool) -> Response {
    let (fill, ink) = if enabled { (ACCENT, ACCENT_INK) } else { (RAISED, MUTED) };
    ui.add_enabled(
        enabled,
        egui::Button::new(strong(label).color(ink)).fill(fill).corner_radius(12).min_size(Vec2::new(0.0, 42.0)),
    )
}

pub fn outlined(ui: &mut Ui, label: &str, enabled: bool) -> Response {
    ui.add_enabled(
        enabled,
        egui::Button::new(RichText::new(label).color(if enabled { TEXT } else { MUTED }))
            .fill(Color32::TRANSPARENT)
            .stroke(Stroke::new(1.0, LINE))
            .corner_radius(12)
            .min_size(Vec2::new(0.0, 40.0)),
    )
}

/// A quiet icon button with a tooltip, which is also its accessible name.
pub fn icon(ui: &mut Ui, glyph: &str, tip: &str, color: Color32) -> Response {
    ui.add(egui::Button::new(RichText::new(glyph).size(17.0).color(color)).frame(false)).on_hover_text(tip)
}

/// One of a row of choices; returns true when picked.
pub fn segments<T: PartialEq + Copy>(ui: &mut Ui, value: &mut T, options: &[(T, &str)], enabled: bool) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        for (i, (option, label)) in options.iter().enumerate() {
            let on = *value == *option;
            let radius = match i {
                0 => CornerRadius { nw: 20, sw: 20, ne: 0, se: 0 },
                _ if i == options.len() - 1 => CornerRadius { nw: 0, sw: 0, ne: 20, se: 20 },
                _ => CornerRadius::ZERO,
            };
            let button = egui::Button::new(RichText::new(*label).color(if on { ACCENT } else { MUTED }))
                .fill(if on { ACCENT_SOFT } else { GROUND })
                .stroke(Stroke::new(1.0, LINE))
                .corner_radius(radius)
                .min_size(Vec2::new(96.0, 38.0));
            if ui.add_enabled(enabled, button.selected(on)).clicked() && !on {
                *value = *option;
                changed = true;
            }
        }
    });
    changed
}

/// An on/off switch, from egui's demo `toggle_switch`.
pub fn switch(ui: &mut Ui, on: &mut bool, label: &str) -> Response {
    let size = Vec2::new(46.0, 26.0);
    let (rect, mut response) = ui.allocate_exact_size(size, egui::Sense::click());
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, ui.is_enabled(), *on, label));
    if ui.is_rect_visible(rect) {
        let t = ui.ctx().animate_bool_responsive(response.id, *on);
        let radius = rect.height() / 2.0;
        ui.painter().rect_filled(rect, radius, if *on { ACCENT } else { LINE });
        let x = egui::lerp((rect.left() + radius)..=(rect.right() - radius), t);
        ui.painter().circle_filled(egui::pos2(x, rect.center().y), radius - 4.0, if *on { ACCENT_INK } else { MUTED });
    }
    response
}

/// Windows only: paints the native title bar in the app's ground colour, with
/// dark-mode minimise, maximise and close buttons. The native frame stays, so
/// Snap Layouts, resizing and the system menu keep working. Older Windows
/// ignores the colours it does not know (the caption colour needs Windows 11).
#[cfg(windows)]
pub fn title_bar(cc: &eframe::CreationContext) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::Graphics::Dwm::{
        DWMWA_BORDER_COLOR, DWMWA_CAPTION_COLOR, DWMWA_TEXT_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute,
    };
    let Ok(handle) = cc.window_handle() else { return };
    let RawWindowHandle::Win32(win) = handle.as_raw() else { return };
    let hwnd = win.hwnd.get() as windows_sys::Win32::Foundation::HWND;
    // COLORREF is 0x00BBGGRR.
    let colorref = |c: Color32| u32::from(c.r()) | u32::from(c.g()) << 8 | u32::from(c.b()) << 16;
    let set = |attribute: i32, value: u32| {
        // SAFETY: a live window handle, and a 4 byte value as each attribute expects.
        unsafe { DwmSetWindowAttribute(hwnd, attribute as u32, (&raw const value).cast(), 4) };
    };
    set(DWMWA_USE_IMMERSIVE_DARK_MODE, 1);
    set(DWMWA_CAPTION_COLOR, colorref(GROUND));
    set(DWMWA_TEXT_COLOR, colorref(TEXT));
    set(DWMWA_BORDER_COLOR, colorref(LINE));
}

#[cfg(not(windows))]
pub fn title_bar(_: &eframe::CreationContext) {}
