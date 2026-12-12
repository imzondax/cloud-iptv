//! The Sources tab, ported from `lib/ui/sources_tab.dart`: sources, category
//! rules behind a PIN, and playback settings.
//!

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use cloud_iptv::db::{CategoryRule, NewSource, SourceStats};
use cloud_iptv::models::{BackendType, Category, CategoryKind, Source};
use cloud_iptv::player::BufferProfile;
use eframe::egui::{self, Color32, RichText, TextEdit, Ui};
use sha2::{Digest, Sha256};

use super::Shared;
use super::theme::{self, ACCENT, BODY, MUTED};

pub const PIN_KEY: &str = "parental_pin";
pub const HARDWARE_KEY: &str = "hardware_acceleration";
pub const BUFFER_KEY: &str = "buffer_profile";
pub const AUDIO_KEY: &str = "audio_language";
pub const SUBTITLE_KEY: &str = "subtitle_language";

const ERROR: Color32 = Color32::from_rgb(0xCF, 0x66, 0x79);

const LANGUAGES: [(&str, &str); 15] = [
    ("", "Automatic"),
    ("en,eng", "English"),
    ("no,nor,nob,nb", "Norwegian"),
    ("sv,swe", "Swedish"),
    ("da,dan", "Danish"),
    ("fi,fin", "Finnish"),
    ("de,deu,ger", "German"),
    ("fr,fra,fre", "French"),
    ("es,spa", "Spanish"),
    ("it,ita", "Italian"),
    ("nl,nld,dut", "Dutch"),
    ("pt,por", "Portuguese"),
    ("pl,pol", "Polish"),
    ("tr,tur", "Turkish"),
    ("ar,ara", "Arabic"),
];

// shortcut: unsalted, so a 4 digit PIN falls to anyone who can read the
// database. Fine against a child at the screen, not against a determined adult.
pub fn hash_pin(pin: &str) -> String {
    Sha256::digest(format!("cloud-iptv:{pin}")).iter().map(|b| format!("{b:02x}")).collect()
}

pub fn synced_ago(time: Option<DateTime<Utc>>, now: DateTime<Utc>) -> String {
    let Some(time) = time else { return "Not synced yet".into() };
    let age = now - time;
    let plural = |n: i64, unit: &str| format!("Synced {n} {unit}{} ago", if n == 1 { "" } else { "s" });
    if age.num_minutes() < 1 {
        "Synced just now".into()
    } else if age.num_hours() < 1 {
        plural(age.num_minutes(), "minute")
    } else if age.num_days() < 1 {
        plural(age.num_hours(), "hour")
    } else {
        plural(age.num_days(), "day")
    }
}

fn is_http_url(v: &str) -> bool {
    url::Url::parse(v.trim())
        .is_ok_and(|u| matches!(u.scheme(), "http" | "https") && u.host_str().is_some_and(|h| !h.is_empty()))
}

#[derive(Default)]
pub struct SourcesTab {
    /// The sync generation this was read at, or `None` to read again.
    loaded: Option<u64>,
    sources: Vec<(Source, SourceStats)>,
    pin: Option<String>,
    unlocked: bool,
    hardware: bool,
    buffer: Option<BufferProfile>,
    audio: String,
    subtitles: String,
    /// The key field, filled from settings on first show.
    tmdb_key: Option<String>,
    dialog: Dialog,
}

#[derive(Default)]
enum Dialog {
    #[default]
    None,
    Source(Box<SourceForm>),
    Remove(Source),
    Pin { unlock: bool, text: String },
    Categories { search: String, all: Vec<Category>, rules: HashMap<String, CategoryRule> },
}

/// Adds a source, or edits `editing` when given.
struct SourceForm {
    editing: Option<Source>,
    kind: BackendType,
    name: String,
    url: String,
    username: String,
    password: String,
    epg: String,
    /// What the keychain held when the dialog opened.
    saved_password: Option<String>,
    show_password: bool,
    /// Errors show once Save was pressed, as in a Flutter form.
    tried: bool,
}

impl SourceForm {
    fn new(editing: Option<Source>, shared: &Shared) -> Self {
        let saved_password = editing.as_ref().and_then(|s| shared.secrets.password(s));
        let s = editing.as_ref();
        Self {
            kind: s.map_or(BackendType::M3u, |s| s.kind),
            name: s.map(|s| s.name.clone()).unwrap_or_default(),
            url: s.map(|s| s.url.clone()).unwrap_or_default(),
            username: s.and_then(|s| s.username.clone()).unwrap_or_default(),
            password: saved_password.clone().unwrap_or_default(),
            epg: s.and_then(|s| s.epg_url.clone()).unwrap_or_default(),
            saved_password,
            editing,
            show_password: false,
            tried: false,
        }
    }

    fn xtream(&self) -> bool {
        self.kind == BackendType::Xtream
    }

    fn errors(&self) -> [Option<&'static str>; 5] {
        let required = |v: &str| v.trim().is_empty().then_some("Required");
        let url = |v: &str| (!is_http_url(v)).then_some("Enter an http:// or https:// URL");
        [
            required(&self.name),
            url(&self.url),
            if self.xtream() { required(&self.username) } else { None },
            if self.xtream() { required(&self.password) } else { None },
            if !self.xtream() && !self.epg.trim().is_empty() { url(&self.epg) } else { None },
        ]
    }

    /// Saves, and says whether the source needs a sync.
    fn save(&self, shared: &Shared) -> cloud_iptv::db::Result<bool> {
        let xtream = self.xtream();
        let name = self.name.trim().to_string();
        let url = self.url.trim().to_string();
        let username = xtream.then(|| self.username.trim().to_string());
        let password = xtream.then(|| self.password.clone());
        let epg = (!xtream && !self.epg.trim().is_empty()).then(|| self.epg.trim().to_string());
        let db = &shared.db;
        // Only where the keychain is unavailable does a password stay in the
        // database, until a later start can move it.
        let keep = |id: i64| {
            if shared.secrets.save_password(id, password.as_deref()) { None } else { password.clone() }
        };
        let Some(existing) = &self.editing else {
            let id = db.add_source(&NewSource { kind: self.kind, name, url, username, password: None, epg_url: epg })?;
            if password.is_some() {
                db.update_source(&Source { password: keep(id), ..db.source(id)? })?;
            }
            return Ok(true);
        };
        let new_password = password != self.saved_password;
        let needs_sync =
            url != existing.url || username != existing.username || new_password || epg != existing.epg_url;
        db.update_source(&Source {
            name,
            url,
            username,
            password: if new_password { keep(existing.id) } else { existing.password.clone() },
            epg_url: epg,
            ..existing.clone()
        })?;
        if needs_sync {
            db.forget_sync(existing.id)?;
        }
        Ok(needs_sync)
    }
}

impl SourcesTab {
    fn reload(&mut self, shared: &Shared, generation: u64) {
        let db = &shared.db;
        self.sources = db
            .all_sources()
            .unwrap_or_default()
            .into_iter()
            .map(|s| {
                let stats = db.source_stats(s.id).unwrap_or(SourceStats { live: 0, movies: 0, series: 0, guide: 0 });
                (s, stats)
            })
            .collect();
        let setting = |key| db.setting(key).ok().flatten();
        self.pin = setting(PIN_KEY);
        self.unlocked = db.unlocked().unwrap_or(false);
        self.hardware = setting(HARDWARE_KEY).as_deref() != Some("false");
        self.buffer = Some(BufferProfile::from_name(&setting(BUFFER_KEY).unwrap_or_default()));
        self.audio = setting(AUDIO_KEY).unwrap_or_default();
        self.subtitles = setting(SUBTITLE_KEY).unwrap_or_default();
        self.loaded = Some(generation);
    }

    pub fn show(&mut self, ui: &mut Ui, shared: &mut Shared) {
        let sync = shared.sync.state();
        if self.loaded != Some(sync.generation) {
            self.reload(shared, sync.generation);
        }
        // A new or re-added source has no locks, so this needs the PIN as well.
        let guarded = self.pin.is_some() && !self.unlocked;

        egui::ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
            let width = (ui.available_width() - 64.0).min(880.0);
            ui.horizontal(|ui| {
                ui.add_space(((ui.available_width() - width) / 2.0).max(32.0));
                ui.vertical(|ui| {
                    ui.set_width(width);
                    ui.add_space(28.0);
                    self.header(ui, shared, sync.running, guarded);
                    ui.add_space(20.0);
                    if self.sources.is_empty() {
                        theme::card(ui, |ui| {
                            ui.label(
                                RichText::new(
                                    "No sources yet. Add an M3U playlist or Xtream Codes login to start watching.",
                                )
                                .color(MUTED),
                            );
                        });
                    }
                    for i in 0..self.sources.len() {
                        self.source_card(ui, shared, i, !guarded, sync.issues.get(&self.sources[i].0.id));
                        ui.add_space(4.0);
                    }
                    ui.add_space(20.0);
                    ui.label(theme::heading("Categories", 20.0));
                    self.parental_card(ui, shared);
                    ui.add_space(20.0);
                    ui.label(theme::heading("Playback", 20.0));
                    self.playback_cards(ui, shared);
                    ui.add_space(28.0);
                });
            });
        });
        self.dialog(ui.ctx(), shared, sync.running);
    }

    fn header(&mut self, ui: &mut Ui, shared: &mut Shared, syncing: bool, guarded: bool) {
        ui.horizontal(|ui| {
            ui.label(theme::heading("Sources", 28.0));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if !guarded && theme::filled(ui, "+  Add source", true).clicked() {
                    self.dialog = Dialog::Source(Box::new(SourceForm::new(None, shared)));
                }
                if theme::outlined(ui, if syncing { "Syncing…" } else { "🔄  Sync now" }, !syncing).clicked() {
                    shared.sync.sync_all(false);
                }
                if syncing {
                    ui.add(egui::Spinner::new().color(ACCENT));
                }
            });
        });
    }

    fn source_card(&mut self, ui: &mut Ui, shared: &mut Shared, i: usize, editable: bool, issue: Option<&String>) {
        let (s, stats) = &self.sources[i];
        let xtream = s.kind == BackendType::Xtream;
        theme::card(ui, |ui| {
            ui.horizontal(|ui| {
                let (badge, _) = ui.allocate_exact_size(egui::vec2(44.0, 44.0), egui::Sense::hover());
                ui.painter().rect_filled(badge, 10.0, theme::RAISED);
                let text = if xtream { "XC" } else { "M3U" };
                ui.painter().text(badge.center(), egui::Align2::CENTER_CENTER, text, theme::heading_font(13.0), ACCENT);
                ui.add_space(6.0);
                // Room for the edit and remove buttons.
                ui.vertical(|ui| {
                    ui.set_width(ui.available_width() - 80.0);
                    ui.add(egui::Label::new(theme::strong(&s.name).size(17.0)).truncate());
                    let kind = if xtream { "Xtream login" } else { "Playlist" };
                    ui.label(theme::muted(format!("{kind} · {}", synced_ago(s.last_synced_at, Utc::now()))));
                });
                if editable {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if theme::icon(ui, "🗑", &format!("Remove {}", s.name), MUTED).clicked() {
                            self.dialog = Dialog::Remove(s.clone());
                        }
                        if theme::icon(ui, "✏", &format!("Edit {}", s.name), theme::TEXT).clicked() {
                            self.dialog = Dialog::Source(Box::new(SourceForm::new(Some(s.clone()), shared)));
                        }
                    });
                }
            });
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 28.0;
                let guide = if stats.guide == 0 { "No guide".into() } else { format!("Guide for {} channels", stats.guide) };
                for text in [
                    format!("{} channels", stats.live),
                    format!("{} movies", stats.movies),
                    format!("{} series", stats.series),
                    guide,
                ] {
                    ui.label(RichText::new(text).size(13.0).color(BODY));
                }
            });
            if let Some(issue) = issue {
                ui.add_space(6.0);
                theme::notice(ui, issue);
            }
        });
    }

    fn parental_card(&mut self, ui: &mut Ui, shared: &mut Shared) {
        let open = self.pin.is_none() || self.unlocked;
        theme::card(ui, |ui| {
            ui.label(theme::strong("Hide and lock categories"));
            ui.label(theme::muted(match (&self.pin, self.unlocked) {
                (None, _) => "Hide groups you never want to see. Set a PIN to lock groups as well.",
                (Some(_), true) => "Unlocked until you lock it again or close the app.",
                (Some(_), false) => "Locked categories are out of sight until you enter your PIN.",
            }));
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if open && theme::outlined(ui, "Manage categories", true).clicked() {
                    self.dialog = Dialog::Categories {
                        search: String::new(),
                        all: shared.db.all_categories().unwrap_or_default(),
                        rules: shared.db.category_rules().unwrap_or_default(),
                    };
                }
                match (&self.pin, self.unlocked) {
                    (None, _) => {
                        if theme::outlined(ui, "Set PIN", true).clicked() {
                            self.dialog = Dialog::Pin { unlock: false, text: String::new() };
                        }
                    }
                    (Some(_), true) => {
                        if theme::outlined(ui, "Lock now", true).clicked() {
                            let _ = shared.db.set_unlocked(false);
                            self.loaded = None;
                        }
                        if theme::outlined(ui, "Remove PIN", true).clicked() {
                            let db = &shared.db;
                            let _ = db.clear_locks().and_then(|_| db.delete_setting(PIN_KEY)).and_then(|_| db.set_unlocked(false));
                            self.loaded = None;
                        }
                    }
                    (Some(_), false) => {
                        if theme::outlined(ui, "Unlock", true).clicked() {
                            self.dialog = Dialog::Pin { unlock: true, text: String::new() };
                        }
                    }
                }
            });
        });
    }

    fn playback_cards(&mut self, ui: &mut Ui, shared: &mut Shared) {
        theme::card(ui, |ui| {
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.label(theme::strong("Hardware acceleration"));
                    ui.label(theme::muted("Turn off if video shows artifacts or a black picture."));
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if theme::switch(ui, &mut self.hardware, "Hardware acceleration").changed() {
                        let _ = shared.db.save_setting(HARDWARE_KEY, &self.hardware.to_string());
                        shared.player.set_hardware_acceleration(self.hardware);
                    }
                });
            });
        });
        theme::card(ui, |ui| {
            ui.label(theme::strong("Buffer"));
            ui.label(theme::muted("Small changes channels fastest. Large rides out a shaky connection."));
            ui.add_space(6.0);
            let mut buffer = self.buffer.unwrap_or(BufferProfile::Medium);
            let options = [(BufferProfile::Small, "Small"), (BufferProfile::Medium, "Medium"), (BufferProfile::Large, "Large")];
            if theme::segments(ui, &mut buffer, &options, true) {
                self.buffer = Some(buffer);
                let _ = shared.db.save_setting(BUFFER_KEY, buffer.name());
                shared.player.set_buffer_profile(buffer);
            }
        });
        theme::card(ui, |ui| {
            ui.label(theme::strong("Preferred languages"));
            ui.label(theme::muted("Picked whenever a stream offers them. Applies from the next stream you open."));
            for (label, key, value) in [("Audio", AUDIO_KEY, &mut self.audio), ("Subtitles", SUBTITLE_KEY, &mut self.subtitles)] {
                ui.horizontal(|ui| {
                    ui.label(label);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let shown = LANGUAGES.iter().find(|(k, _)| k == value).map_or("Automatic", |(_, v)| v);
                        egui::ComboBox::from_id_salt(key).selected_text(shown).width(160.0).show_ui(ui, |ui| {
                            for (k, v) in LANGUAGES {
                                if ui.selectable_label(value == k, v).clicked() {
                                    *value = k.to_string();
                                    let _ = shared.db.save_setting(key, k);
                                }
                            }
                        });
                    });
                });
            }
        });
        self.tmdb_card(ui, shared);
    }

    fn tmdb_card(&mut self, ui: &mut Ui, shared: &mut Shared) {
        shared.curated.poll(&shared.db, shared.sync.generation(), ui.ctx());
        let saved = shared.db.setting(super::tmdb::KEY).ok().flatten().filter(|k| !k.is_empty());
        let key = self.tmdb_key.get_or_insert_with(|| saved.clone().unwrap_or_default());
        theme::card(ui, |ui| {
            ui.label(theme::strong("TMDB API key"));
            ui.label(theme::muted("Adds trending, top rated and Westerns lists to Home. Get a free key at themoviedb.org/settings/api."));
            ui.add_space(8.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let save = theme::outlined(ui, "Save key", true);
                ui.add_sized(
                    egui::vec2(ui.available_width() - 10.0, 36.0),
                    egui::TextEdit::singleline(key).password(true).hint_text("Paste your key"),
                );
                if save.clicked() {
                    let _ = shared.db.save_setting(super::tmdb::KEY, key.trim());
                    shared.curated.forget(&shared.db);
                }
            });
            let curated = &shared.curated;
            let status = if let Some(e) = &curated.error {
                Some(e.clone())
            } else if curated.busy || saved.is_none() {
                None
            } else if curated.shelves.is_empty() {
                Some("None of TMDB's lists match your sources yet.".to_string())
            } else {
                Some(format!("Showing {} lists on Home.", curated.shelves.len()))
            };
            if let Some(status) = status {
                ui.label(RichText::new(status).size(13.0).color(theme::ACCENT_TEXT));
            }
            ui.add_space(4.0);
            ui.label(RichText::new("This product uses the TMDB API but is not endorsed or certified by TMDB.").size(12.0).color(theme::MUTED));
        });
    }

    fn dialog(&mut self, ctx: &egui::Context, shared: &mut Shared, syncing: bool) {
        let close;
        let pin = self.pin.clone();
        match &mut self.dialog {
            Dialog::None => return,
            Dialog::Source(form) => {
                let modal = theme::modal("source").show(ctx, |ui| {
                    ui.set_width(460.0);
                    source_dialog(ui, form, shared, syncing)
                });
                close = modal.inner || modal.should_close();
            }
            Dialog::Remove(source) => {
                let modal = theme::modal("remove").show(ctx, |ui| {
                    ui.set_width(400.0);
                    ui.label(theme::heading(format!("Remove {}?", source.name), 22.0));
                    ui.label("Its channels and favorites will be removed from this device.");
                    ui.add_space(12.0);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if theme::filled(ui, "Remove", true).clicked() {
                            let id = source.id;
                            if let Err(e) = shared.db.delete_source(id) {
                                shared.toast(format!("Couldn't remove {}: {e}", source.name));
                            }
                            shared.secrets.save_password(id, None);
                            return true;
                        }
                        theme::outlined(ui, "Cancel", true).clicked()
                    })
                    .inner
                });
                close = modal.inner || modal.should_close();
            }
            Dialog::Pin { unlock, text } => {
                let unlock = *unlock;
                let modal = theme::modal("pin").show(ctx, |ui| {
                    ui.set_width(360.0);
                    ui.label(theme::heading(if unlock { "Enter your PIN" } else { "Choose a PIN" }, 22.0));
                    let field = ui.add(
                        TextEdit::singleline(text).password(true).hint_text("At least 4 digits").desired_width(f32::INFINITY),
                    );
                    field.request_focus();
                    let entered = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    ui.add_space(12.0);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let ok = theme::filled(ui, "OK", true).clicked() || entered;
                        (ok, theme::outlined(ui, "Cancel", true).clicked())
                    })
                    .inner
                });
                let (ok, cancel) = modal.inner;
                if ok {
                    let db = &shared.db;
                    if unlock {
                        if pin.as_deref() == Some(hash_pin(text).as_str()) {
                            let _ = db.set_unlocked(true);
                        } else {
                            shared.toast("Wrong PIN".into());
                        }
                    } else if text.len() >= 4 && text.chars().all(|c| c.is_ascii_digit()) {
                        let _ = db.save_setting(PIN_KEY, &hash_pin(text)).and_then(|_| db.set_unlocked(true));
                    } else {
                        shared.toast("A PIN needs at least 4 digits".into());
                    }
                }
                close = ok || cancel || modal.should_close();
            }
            Dialog::Categories { search, all, rules } => {
                let can_lock = pin.is_some();
                let modal = theme::modal("categories").show(ctx, |ui| {
                    ui.set_width(520.0);
                    ui.label(theme::heading("Categories", 24.0));
                    ui.add(TextEdit::singleline(search).hint_text("Search categories").desired_width(f32::INFINITY));
                    let query = search.to_lowercase();
                    let shown: Vec<&Category> = all.iter().filter(|c| c.name.to_lowercase().contains(&query)).collect();
                    egui::ScrollArea::vertical().max_height(420.0).auto_shrink([false, true]).show_rows(
                        ui,
                        48.0,
                        shown.len(),
                        |ui, range| {
                            for c in &shown[range] {
                                category_row(ui, shared, rules, c, can_lock);
                            }
                        },
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        theme::outlined(ui, "Done", true).clicked()
                    })
                    .inner
                });
                close = modal.inner || modal.should_close();
            }
        }
        if close {
            self.dialog = Dialog::None;
            self.loaded = None;
        }
    }
}

fn category_row(ui: &mut Ui, shared: &Shared, rules: &mut HashMap<String, CategoryRule>, c: &Category, can_lock: bool) {
    let rule = rules.get(&c.id);
    let (hidden, locked) = (rule.is_some_and(|r| r.hidden), rule.is_some_and(|r| r.locked));
    let mut set = |hidden, locked| {
        let _ = shared.db.set_category_rule(&c.id, hidden, locked);
        rules.insert(c.id.clone(), CategoryRule { category_id: c.id.clone(), hidden, locked });
    };
    ui.horizontal(|ui| {
        ui.set_height(44.0);
        ui.vertical(|ui| {
            ui.add(egui::Label::new(&c.name).truncate());
            ui.label(RichText::new(match c.kind {
                CategoryKind::Live => "Live",
                CategoryKind::Vod => "Movies",
                CategoryKind::Series => "Series",
            })
            .size(12.0)
            .color(MUTED));
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let lock_tip = match (can_lock, locked) {
                (false, _) => "Set a PIN to lock categories".to_string(),
                (true, true) => format!("Unlock {}", c.name),
                (true, false) => format!("Lock {}", c.name),
            };
            let lock = ui.add_enabled(
                can_lock,
                egui::Button::new(RichText::new(if locked { "🔒" } else { "🔓" }).color(if locked { ACCENT } else { MUTED }))
                    .frame(false),
            );
            if lock.on_hover_text(lock_tip).on_disabled_hover_text("Set a PIN to lock categories").clicked() {
                set(hidden, !locked);
            }
            let tip = if hidden { format!("Show {}", c.name) } else { format!("Hide {}", c.name) };
            if theme::icon(ui, if hidden { "🚫" } else { "👁" }, &tip, if hidden { ACCENT } else { MUTED }).clicked() {
                set(!hidden, locked);
            }
        });
    });
}

/// Returns true once saved or cancelled.
fn source_dialog(ui: &mut Ui, f: &mut SourceForm, shared: &mut Shared, syncing: bool) -> bool {
    let editing = f.editing.is_some();
    ui.label(theme::heading(if editing { "Edit source" } else { "Add source" }, 24.0));
    ui.add_space(6.0);
    // Channel ids differ per type, so changing it would lose favourites.
    theme::segments(ui, &mut f.kind, &[(BackendType::M3u, "M3U"), (BackendType::Xtream, "Xtream Codes")], !editing);
    if editing {
        ui.label(theme::muted(
            "The type can't change, because that would remove your favorites. Add a new source instead.",
        ));
    }
    let errors = if f.tried { f.errors() } else { [None; 5] };
    let xtream = f.xtream();
    field(ui, "Name", &mut f.name, false, errors[0]);
    field(ui, if xtream { "Server URL" } else { "Playlist URL" }, &mut f.url, false, errors[1]);
    if xtream {
        field(ui, "Username", &mut f.username, false, errors[2]);
        ui.label(theme::strong("Password").size(13.0));
        ui.horizontal(|ui| {
            ui.add(
                TextEdit::singleline(&mut f.password)
                    .password(!f.show_password)
                    .desired_width(ui.available_width() - 40.0)
                    .margin(egui::Margin::symmetric(12, 10)),
            );
            let tip = if f.show_password { "Hide password" } else { "Show password" };
            if theme::icon(ui, "👁", tip, MUTED).clicked() {
                f.show_password = !f.show_password;
            }
        });
        if let Some(e) = errors[3] {
            ui.label(RichText::new(e).size(12.0).color(ERROR));
        }
    } else {
        field(ui, "XMLTV guide URL (optional)", &mut f.epg, false, errors[4]);
    }
    if editing {
        ui.add_space(6.0);
        egui::Frame::new().fill(theme::RAISED).corner_radius(10).inner_margin(12).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(
                RichText::new("Changing the URL or login resyncs this source. Your favorites are kept.")
                    .size(13.0)
                    .color(BODY),
            );
        });
    }
    ui.add_space(12.0);
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        // A running sync would mark this source fresh using its old details.
        let label = if syncing { "Syncing…" } else if editing { "Save" } else { "Add" };
        if theme::filled(ui, label, !syncing).clicked() {
            f.tried = true;
            if f.errors().iter().all(Option::is_none) {
                match f.save(shared) {
                    Ok(needs_sync) => {
                        if needs_sync {
                            shared.sync.sync_all(true);
                        }
                        return true;
                    }
                    Err(e) => shared.toast(format!("Couldn't save the source: {e}")),
                }
            }
        }
        theme::outlined(ui, "Cancel", true).clicked()
    })
    .inner
}

fn field(ui: &mut Ui, label: &str, text: &mut String, password: bool, error: Option<&str>) {
    ui.add_space(4.0);
    ui.label(theme::strong(label).size(13.0));
    ui.add(
        TextEdit::singleline(text).password(password).desired_width(f32::INFINITY).margin(egui::Margin::symmetric(12, 10)),
    );
    if let Some(e) = error {
        ui.label(RichText::new(e).size(12.0).color(ERROR));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pin_hash_matches_the_flutter_app() {
        // sha256("cloud-iptv:1234"), as `hashPin` in providers.dart stores it.
        assert_eq!(hash_pin("1234"), "9628c1b0e963b46f5c515131a24e3b5758e19d3ab6b5cb9806d4c42f5c7558aa");
    }

    #[test]
    fn synced_ago_reads_like_the_flutter_app() {
        let now = Utc::now();
        assert_eq!(synced_ago(None, now), "Not synced yet");
        assert_eq!(synced_ago(Some(now), now), "Synced just now");
        assert_eq!(synced_ago(Some(now - chrono::Duration::minutes(1)), now), "Synced 1 minute ago");
        assert_eq!(synced_ago(Some(now - chrono::Duration::hours(3)), now), "Synced 3 hours ago");
        assert_eq!(synced_ago(Some(now - chrono::Duration::days(2)), now), "Synced 2 days ago");
    }

    #[test]
    fn only_web_addresses_count_as_urls() {
        assert!(is_http_url(" https://example.com/list.m3u "));
        assert!(!is_http_url("ftp://example.com"));
        assert!(!is_http_url("example.com"));
    }
}
