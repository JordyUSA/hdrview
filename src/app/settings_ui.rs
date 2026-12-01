//! The settings window: what isn't needed often enough for the menus. Changes apply at once,
//! with the photo in view.

use egui::{RichText, Ui};

use super::{App, Color32, OVERLAY_FILL, Vec2, add_slider, headroom_slider};
use crate::decode::{RawLook, RawMode};
use crate::headroom::{self, Limits};
use crate::keys::{Action, COPY, Chord, GROUPS};
use crate::settings::{Background, CACHE_MB, Enlarge, Settings, Shrink, Wheel};
use crate::title::Tag;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Page {
    General,
    Display,
    Scaling,
    Raw,
    Gallery,
    Convert,
    Keys,
}

impl Page {
    pub(super) const ALL: [Page; 7] = [Page::General, Page::Display, Page::Scaling, Page::Raw, Page::Gallery, Page::Convert, Page::Keys];

    pub(super) fn label(self) -> &'static str {
        match self {
            Page::General => "General",
            Page::Display => "Display",
            Page::Scaling => "Scaling",
            Page::Raw => "RAW photos",
            Page::Gallery => "Gallery & title",
            Page::Convert => "Convert",
            Page::Keys => "Mouse & keys",
        }
    }
}

/// A shortcut being set: the next key pressed is for `action`.
#[derive(Clone, Debug)]
pub(super) struct Recording {
    action: Action,
    /// The chord it replaces (`None`: one more).
    at: Option<usize>,
    /// Another action's chord, that was pressed: to be confirmed.
    taken: Option<(Chord, Action)>,
    /// Why the last key can't be used.
    problem: Option<&'static str>,
    /// What it says has changed: it is to be scrolled into view.
    scroll: bool,
}

impl Recording {
    pub(super) fn new(action: Action, at: Option<usize>) -> Recording {
        Recording { action, at, taken: None, problem: None, scroll: true }
    }
}

/// How long a reset can be undone, seconds.
const UNDO_SECONDS: f64 = 10.0;

/// A reset that can be undone, until something else is changed.
#[derive(Clone, Debug)]
pub(super) struct Undo {
    /// What was reset.
    what: String,
    before: Settings,
    after: Settings,
    until: f64,
}

/// The least side of the shortcut editor's buttons.
const KEY_BUTTON: f32 = 24.0;

/// A line of small print.
pub(super) fn note(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).size(11.0).weak());
}

impl App {
    pub(super) fn close_settings(&mut self) {
        self.page = None;
        self.recording = None;
        self.key_search.clear();
    }

    /// Reset some settings, so that it can be undone.
    pub(super) fn reset(&mut self, what: &str, reset: impl FnOnce(&mut Settings)) {
        let before = self.prefs.clone();
        reset(&mut self.prefs);
        self.recording = None;
        self.undo = if self.prefs == before {
            self.set_hint("Nothing to reset");
            None
        } else {
            Some(Undo { what: what.into(), before, after: self.prefs.clone(), until: self.now + UNDO_SECONDS })
        };
    }

    /// Put back what the last reset changed.
    pub(super) fn undo_reset(&mut self) {
        // (not over something changed since)
        if let Some(undo) = self.undo.take().filter(|u| u.after == self.prefs && self.now < u.until) {
            self.prefs = undo.before;
            self.recording = None;
            self.set_hint("Reset undone");
        }
    }

    /// What was reset, and a button to undo it: along the bottom of `view`, or of the app's window
    /// with the settings open, to keep off them.
    pub(super) fn undo_notice(&mut self, ctx: &egui::Context, view: egui::Rect) {
        let Some(undo) = &mut self.undo else { return };
        if undo.after != self.prefs || self.now >= undo.until {
            self.undo = None;
            return;
        }
        ctx.request_repaint_after(std::time::Duration::from_secs_f64(undo.until - self.now));
        let button = self.prefs.keys.with_key("Undo", Action::Undo);
        let view = if self.page.is_some() { ctx.content_rect() } else { view };
        let at = view.center_bottom() - Vec2::new(0.0, 12.0);
        let area = egui::Area::new(egui::Id::new("undo")).order(egui::Order::Foreground).constrain_to(view);
        let shown = area.pivot(egui::Align2::CENTER_BOTTOM).fixed_pos(at).show(ctx, |ui| {
            egui::Frame::NONE.fill(OVERLAY_FILL).stroke(ui.visuals().window_stroke).corner_radius(6.0).inner_margin(8.0).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(format!("{} reset", undo.what)).color(Color32::from_gray(220)));
                    let button = ui.button(button);
                    (button.clicked(), button.has_focus())
                })
                .inner
            })
            .inner
        });
        let (clicked, focused) = shown.inner;
        if clicked {
            self.undo_reset();
        } else if focused || shown.response.contains_pointer() {
            // (it doesn't go away from under the pointer, or the focus)
            undo.until = undo.until.max(self.now + 2.0);
        }
    }

    pub(super) fn settings_window(&mut self, ctx: &egui::Context) {
        let Some(page) = self.page else { return };
        let screen = ctx.content_rect();
        let size = Vec2::new((screen.width() - 40.0).clamp(200.0, 620.0), (screen.height() - 100.0).clamp(120.0, 460.0));
        let mut open = true;
        let window = egui::Window::new("Settings").open(&mut open).collapsible(false).resizable(false).constrain_to(screen);
        window.default_pos(screen.center() - size / 2.0).fixed_size(size).show(ctx, |ui| {
            // the pages beside the settings, or above them in a narrow window
            if size.x >= 480.0 {
                ui.horizontal_top(|ui| {
                    ui.vertical(|ui| {
                        ui.set_width(110.0);
                        self.page_list(ui, page);
                    });
                    ui.separator();
                    ui.vertical(|ui| self.page_ui(ui, page));
                });
            } else {
                ui.horizontal_wrapped(|ui| self.page_list(ui, page));
                ui.separator();
                self.page_ui(ui, page);
            }
        });
        if !open {
            self.close_settings();
        }
    }

    fn page_list(&mut self, ui: &mut Ui, page: Page) {
        for p in Page::ALL {
            if ui.selectable_label(p == page, p.label()).clicked() {
                self.page = Some(p);
                self.recording = None;
                self.key_search.clear();
            }
        }
    }

    fn page_ui(&mut self, ui: &mut Ui, page: Page) {
        egui::ScrollArea::vertical().id_salt(page.label()).auto_shrink(false).show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 6.0;
            match page {
                Page::General => self.general_page(ui),
                Page::Display => self.display_page(ui),
                Page::Scaling => self.scaling_page(ui),
                Page::Raw => self.raw_page(ui),
                Page::Gallery => self.gallery_page(ui),
                Page::Convert => self.quick_page(ui),
                Page::Keys => self.keys_page(ui),
            }
            ui.separator();
            let (button, what) = match page {
                Page::Keys => ("Reset mouse and keys", "Mouse and keys"),
                Page::Convert => ("Reset this page", "Quick Convert"),
                page => ("Reset this page", page.label()),
            };
            if ui.button(button).clicked() {
                self.reset(what, |s| reset_page(s, page));
            }
        });
    }

    fn general_page(&mut self, ui: &mut Ui) {
        let s = &mut self.prefs;
        ui.strong("Browsing");
        add_slider(ui, egui::Slider::new(&mut s.slideshow_seconds, 1.0..=60.0).text("Slideshow seconds").max_decimals(1));
        ui.checkbox(&mut s.loop_folder, "Loop at the ends of a folder");
        ui.checkbox(&mut s.keep_zoom, "Keep the zoom between photos");
        ui.add_space(8.0);
        ui.strong("Window");
        ui.horizontal_wrapped(|ui| {
            ui.label("Around the photo:");
            for &b in Background::ALL {
                ui.radio_value(&mut s.background, b, b.label());
            }
        });
        ui.checkbox(&mut s.start_maximized, "Start maximized");
        ui.add_space(8.0);
        ui.strong("Menu bar shows");
        ui.checkbox(&mut s.show_file_status, "File name and position");
        ui.checkbox(&mut s.show_photo_status, "Photo status").on_hover_text("Whether the photo is HDR, SDR or a preview");
        ui.checkbox(&mut s.show_display_status, "Display status").on_hover_text("Whether the display shows HDR, and how much");
        ui.add_space(8.0);
        ui.strong("Image info");
        ui.checkbox(&mut s.show_location, "Show location").on_hover_text("Where the photo was taken, if its file says so");
        ui.add_space(8.0);
        ui.strong("Speed and memory");
        ui.checkbox(&mut s.load_ahead, "Load ahead").on_hover_text("Decode the neighbouring images ahead and keep visited ones");
        ui.horizontal_wrapped(|ui| {
            ui.label("Image cache:");
            for mb in CACHE_MB {
                let text = if mb >= 1024 { format!("{} GB", mb / 1024) } else { format!("{mb} MB") };
                ui.radio_value(&mut s.cache_mb, mb, text);
            }
        });
        note(ui, "For decoded photos; the app uses more memory besides");
        let text = s.keys.with_key(Action::Performance.label(), Action::Performance);
        if ui.button(text).clicked() {
            self.queued.push(Action::Performance);
        }
    }

    /// What the display can show, and how much of it to use.
    fn display_page(&mut self, ui: &mut Ui) {
        let hdr = self.presenter.as_ref().is_some_and(|p| p.hdr);
        let limits = self.limits();
        let some = limits.max() >= headroom::SOME;
        ui.strong("Highlights");
        ui.label(match limits.reported {
            _ if !hdr => "Output is SDR: the system offers no HDR output here".into(),
            Some(_) if !some => "No HDR headroom: highlights can't go above SDR white".into(),
            Some(r) => format!("Display can show: {r:.1}× SDR white"),
            None => "The display doesn't report its headroom".to_string(),
        });
        note(ui, "Headroom: how much brighter than normal white highlights can be");
        if !hdr {
            note(ui, "For HDR, check that your display supports it, that it is on in your system's display settings, and that this is a Wayland session.");
        } else if !some {
            note(ui, "If your display supports HDR, check that it is on in your system's display settings. Lowering the SDR brightness there can also make room for highlights.");
        }
        ui.add_enabled_ui(hdr, |ui| {
            let auto = Limits { manual: None, ..limits };
            let text = format!("Automatic: {:.1}×{}", auto.value(), if limits.reported.is_some() { "" } else { " (assumed)" });
            if ui.radio(limits.manual.is_none(), text).clicked() {
                self.set_manual_headroom(None);
            }
            // (open when it is in use, so it can be seen why highlights are limited)
            let advanced = egui::CollapsingHeader::new("Advanced").default_open(limits.manual.is_some());
            advanced.show(ui, |ui| {
                ui.add_enabled_ui(some, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        if ui.radio(limits.manual.is_some(), "Manual limit").clicked() && limits.manual.is_none() {
                            self.set_manual_headroom(Some(limits.value()));
                        }
                        if let Some(h) = headroom_slider(ui, limits) {
                            self.set_manual_headroom(Some(h));
                        }
                    });
                });
                if let Some(m) = limits.over() {
                    note(ui, &format!("Manual limit: {m:.1}× · Using {:.1}×, the most this display can show", limits.value()));
                }
            });
        });
    }

    fn scaling_page(&mut self, ui: &mut Ui) {
        let s = &mut self.prefs;
        ui.strong("Enlarging");
        for &f in Enlarge::ALL {
            ui.radio_value(&mut s.enlarge, f, f.label());
        }
        note(ui, "Automatic is smooth up to 200 %, then shows the pixels");
        ui.add_space(8.0);
        ui.strong("Shrinking");
        for &f in Shrink::ALL {
            ui.radio_value(&mut s.shrink, f, f.label());
        }
        note(ui, "Photos are first loaded near the screen's size; this is for the rest of the way.\nAt 100 %, pixels are always exact.");
    }

    /// The looks developed RAWs can have.
    pub(super) fn look_choice(&mut self, ui: &mut Ui) {
        let look = &mut self.prefs.raw_look;
        for (name, preset) in [("Default", RawLook::DEFAULT), ("Accurate", RawLook::ACCURATE), ("Camera-like", RawLook::CAMERA)] {
            let on = if preset.default_look { look.default_look } else { RawLook { cap_highlights: false, ..*look } == preset };
            if ui.radio(on, name).clicked() {
                *look = RawLook { cap_highlights: look.cap_highlights, ..preset };
            }
        }
    }

    /// How camera RAWs are shown. (What changes here is decoded once no slider is dragged: see
    /// [`App::apply_settings`].)
    fn raw_page(&mut self, ui: &mut Ui) {
        ui.strong("Developing");
        let text = self.prefs.keys.with_key(Action::RawHdr.label(), Action::RawHdr);
        ui.checkbox(&mut self.prefs.raw_hdr, text);
        ui.horizontal_wrapped(|ui| {
            ui.label("When HDR is off:");
            ui.radio_value(&mut self.prefs.raw_develop_sdr, true, "Develop in SDR");
            ui.radio_value(&mut self.prefs.raw_develop_sdr, false, "Use camera preview");
        });
        let developed = self.prefs.raw_mode() != RawMode::Preview;
        if !developed {
            note(ui, "The settings below are for developed RAWs");
        }
        ui.add_enabled_ui(developed, |ui| {
            ui.checkbox(&mut self.prefs.raw_preview_first, "Show preview while developing")
                .on_hover_text("Moving through RAWs, show the camera's quick SDR preview until the photo is developed");
            ui.checkbox(&mut self.prefs.show_raw_progress, "Show developing messages")
                .on_hover_text("While a RAW is developed or updated. If that fails, it is always said.");
            ui.add_space(8.0);
            ui.strong("Look");
            ui.horizontal_wrapped(|ui| self.look_choice(ui));
            let hdr = self.prefs.raw_hdr;
            let cap = self.prefs.keys.with_key(Action::CapHighlights.label(), Action::CapHighlights);
            let look = &mut self.prefs.raw_look;
            let default_look = look.default_look;
            let can_cap = hdr && default_look;
            ui.add_enabled(can_cap, egui::Checkbox::new(&mut look.cap_highlights, cap))
                .on_hover_text("Otherwise, every photo's highlights are as bright as they can be");
            note(ui, "In photos with large bright areas, such as a wide sky, makes the highlights less bright. Other photos stay the same.");
            if !can_cap {
                note(ui, "Capping is for the Default look in HDR");
            }
            if look.default_look {
                note(ui, "Default has LibRaw's standard colours and brightness, so it has no sliders.\nIn HDR, highlights it would clip stay brighter, as in the scene.");
            }
            let mut adjustments = |ui: &mut Ui| {
                add_slider(ui, egui::Slider::new(&mut look.exposure, -2.0..=3.0).text("Exposure").suffix(" EV").max_decimals(2));
                add_slider(ui, egui::Slider::new(&mut look.contrast, 0.0..=1.0).text("Contrast").max_decimals(2));
                add_slider(ui, egui::Slider::new(&mut look.saturation, 0.5..=2.0).text("Saturation").suffix("×").max_decimals(2));
                ui.checkbox(&mut look.profile, "DNG profile look").on_hover_text("The DNG's own hue/saturation and look tables");
                ui.checkbox(&mut look.rebuild_highlights, "Rebuild clipped highlights")
                    .on_hover_text("Off: clip them neutral (faster, flatter skies)");
            };
            if default_look {
                egui::CollapsingHeader::new("Adjustments: Accurate and Camera-like only").show(ui, |ui| ui.add_enabled_ui(false, adjustments));
            } else {
                adjustments(ui);
            }
        });
    }

    fn gallery_page(&mut self, ui: &mut Ui) {
        let s = &mut self.prefs;
        ui.strong("Gallery");
        add_slider(ui, egui::Slider::new(&mut s.thumb_size, 32.0..=256.0).text("Thumbnail size").suffix(" pt").max_decimals(0));
        ui.checkbox(&mut s.thumb_names, "File names");
        ui.add_space(8.0);
        ui.strong("Title bar");
        for tag in Tag::ALL {
            let mut on = s.title_tags.contains(&tag);
            if ui.checkbox(&mut on, tag.label()).changed() {
                Tag::toggle(&mut s.title_tags, tag);
            }
        }
        if ui.button("Reset to defaults").clicked() {
            self.reset("Title bar", |s| s.title_tags = Tag::DEFAULT.to_vec());
        }
    }

    fn quick_page(&mut self, ui: &mut Ui) {
        ui.strong("Quick Convert");
        let how = self.prefs.keys.with_key("Right-click a photo, or use the File menu", Action::QuickConvert);
        ui.label(how);
        note(ui, "It saves a copy in a “Converted” folder beside the photo. Existing files are never replaced.");
        ui.add_space(4.0);
        super::convert_ui::choices(ui, &mut self.prefs.quick, &mut self.prefs.quick_location);
    }

    fn keys_page(&mut self, ui: &mut Ui) {
        ui.strong("Mouse");
        ui.horizontal_wrapped(|ui| {
            ui.label("Mouse wheel:");
            for &w in Wheel::ALL {
                ui.radio_value(&mut self.prefs.wheel, w, w.label());
            }
        });
        note(ui, "Ctrl with the wheel, or a pinch, always zooms");
        ui.add_space(8.0);
        ui.strong("Keyboard");
        ui.checkbox(&mut self.prefs.esc_quits, "Esc quits when there is nothing to close");
        ui.checkbox(&mut self.prefs.keys.headroom, "Keys that change the headroom")
            .on_hover_text("For Brighter and Dimmer Highlights. Using them turns automatic headroom off.");
        ui.add_space(8.0);
        ui.strong("Shortcuts");
        ui.horizontal_wrapped(|ui| {
            let search = egui::TextEdit::singleline(&mut self.key_search).hint_text("Search commands or keys");
            let search = ui.add(search.vertical_align(egui::Align::Center).desired_width(180.0).min_size(Vec2::new(0.0, KEY_BUTTON)));
            search.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::TextEdit, true, "Search commands or keys"));
            if ui.add(egui::Button::new("Reset all shortcuts").min_size(Vec2::new(0.0, KEY_BUTTON))).clicked() {
                self.reset("All shortcuts", |s| s.keys.reset_all());
            }
        });
        let search = self.key_search.trim().to_lowercase();
        let mut any = false;
        for (group, actions) in GROUPS {
            // (what a key is being set for stays)
            let found = |a: &Action| self.prefs.keys.matches(*a, &search) || self.recording.as_ref().is_some_and(|r| r.action == *a);
            let actions: Vec<Action> = actions.iter().copied().filter(found).collect();
            if actions.is_empty() {
                continue;
            }
            any = true;
            ui.add_space(4.0);
            ui.label(RichText::new(group).color(ui.visuals().strong_text_color()));
            for action in actions {
                self.key_row(ui, action);
            }
        }
        if !any {
            ui.label("No commands or keys match");
        }
    }

    /// An action, its keys (a click on one changes it) and what else can be done with them.
    fn key_row(&mut self, ui: &mut Ui, action: Action) {
        let name = action.label().trim_end_matches('…');
        ui.push_id(action, |ui| {
            ui.horizontal_top(|ui| {
                let column = if ui.available_width() < 400.0 { 110.0 } else { 150.0 };
                ui.allocate_ui_with_layout(Vec2::new(column, KEY_BUTTON), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.set_min_width(column);
                    ui.add(egui::Label::new(name).truncate());
                });
                // the keys have a column of their own, also where they take more lines
                let width = ui.available_width();
                ui.allocate_ui_with_layout(Vec2::new(width, KEY_BUTTON), egui::Layout::top_down(egui::Align::Min), |ui| {
                    ui.set_width(width);
                    ui.horizontal_wrapped(|ui| self.key_buttons(ui, action, name));
                });
            });
            let Some(r) = self.recording.clone().filter(|r| r.action == action) else { return };
            let asked = ui.horizontal_wrapped(|ui| match r.taken {
                Some((chord, owner)) => {
                    ui.label(format!("{} is used for {}", chord.text(), owner.label().trim_end_matches('…')));
                    if ui.button("Use it here").clicked() {
                        self.prefs.keys.assign(action, r.at, chord);
                        self.recording = None;
                    }
                    if ui.button("Cancel").clicked() {
                        self.recording = None;
                    }
                }
                None => {
                    ui.strong("Press a key…");
                    ui.label(r.problem.unwrap_or("Esc cancels"));
                }
            });
            if let Some(now) = self.recording.as_mut().filter(|now| now.scroll) {
                now.scroll = false;
                asked.response.scroll_to_me(None);
            }
        });
    }

    fn key_buttons(&mut self, ui: &mut Ui, action: Action, name: &str) {
        let named = |resp: egui::Response, text: String| {
            resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &text));
            resp
        };
        let button = |text: RichText| egui::Button::new(text).min_size(Vec2::splat(KEY_BUTTON));
        if action == Action::CopyImage {
            ui.add(egui::Label::new(COPY).selectable(false)).on_hover_text("This can't be changed, but other keys can be added");
            note(ui, "(fixed)");
        }
        let chords = self.prefs.keys.chords(action).to_vec();
        for (i, chord) in chords.iter().enumerate() {
            // a key and its ✖ stay together
            let font = egui::TextStyle::Button.resolve(ui.style());
            let text = ui.painter().layout_no_wrap(chord.text(), font, Color32::GRAY).size().x;
            let width = (text + 2.0 * ui.spacing().button_padding.x).max(KEY_BUTTON) + ui.spacing().item_spacing.x + KEY_BUTTON;
            if i > 0 && ui.available_size_before_wrap().x < width + 1.0 {
                ui.end_row();
            }
            let text = RichText::new(chord.text());
            let change = ui.add(button(if self.prefs.keys.is_on(action) { text } else { text.weak() })).on_hover_text("Change");
            if named(change, format!("Change {} for {name}", chord.text())).clicked() {
                self.start_recording(ui, action, Some(i));
            }
            let remove = ui.add(button("✖".into())).on_hover_text("Remove");
            if named(remove, format!("Remove {} from {name}", chord.text())).clicked() {
                self.prefs.keys.remove(action, i);
                self.recording = None;
            }
        }
        let add = ui.add(button("+".into())).on_hover_text("Add a key");
        if named(add, format!("Add a key for {name}")).clicked() {
            self.start_recording(ui, action, None);
        }
        if !self.prefs.keys.is_default(action) {
            let reset = ui.add(button("Reset".into()));
            if named(reset, format!("Reset the keys for {name}")).clicked() {
                self.reset(&format!("{name} keys"), |s| s.keys.reset(action));
            }
        }
    }

    fn start_recording(&mut self, ui: &Ui, action: Action, at: Option<usize>) {
        self.recording = Some(Recording::new(action, at));
        // (the button would take Space and Enter)
        ui.memory_mut(|m| {
            if let Some(id) = m.focused() {
                m.surrender_focus(id);
            }
        });
    }

    /// Take the next key for the shortcut being set; no shortcut works meanwhile.
    pub(super) fn record_keys(&mut self, ctx: &egui::Context) {
        let Some(mut r) = self.recording.take() else { return };
        let pressed = ctx.input(|i| {
            i.events.iter().find_map(|e| match e {
                egui::Event::Key { key, pressed: true, repeat: false, modifiers, .. } => Some((*key, *modifiers)),
                egui::Event::Copy => Some((egui::Key::Copy, egui::Modifiers::NONE)),
                egui::Event::Cut => Some((egui::Key::Cut, egui::Modifiers::NONE)),
                egui::Event::Paste(_) => Some((egui::Key::Paste, egui::Modifiers::NONE)),
                _ => None,
            })
        });
        match pressed {
            Some((egui::Key::Escape, _)) => return,
            // (waiting for the answer about a chord that is taken)
            Some((key, modifiers)) if r.taken.is_none() => match Chord::new(key, modifiers) {
                Ok(chord) => match self.prefs.keys.owner(chord).filter(|o| *o != r.action) {
                    Some(owner) => (r.taken, r.scroll) = (Some((chord, owner)), true),
                    None => {
                        self.prefs.keys.assign(r.action, r.at, chord);
                        return;
                    }
                },
                Err(why) => (r.problem, r.scroll) = (Some(why), true),
            },
            _ => {}
        }
        self.recording = Some(r);
    }
}

/// Put `page`'s settings back to their defaults.
fn reset_page(s: &mut Settings, page: Page) {
    let d = Settings::default();
    match page {
        Page::General => {
            s.slideshow_seconds = d.slideshow_seconds;
            s.loop_folder = d.loop_folder;
            s.keep_zoom = d.keep_zoom;
            s.background = d.background;
            s.start_maximized = d.start_maximized;
            s.load_ahead = d.load_ahead;
            s.cache_mb = d.cache_mb;
            s.show_file_status = d.show_file_status;
            s.show_photo_status = d.show_photo_status;
            s.show_display_status = d.show_display_status;
            s.show_location = d.show_location;
        }
        Page::Display => s.manual_headroom = d.manual_headroom,
        Page::Scaling => (s.enlarge, s.shrink) = (d.enlarge, d.shrink),
        Page::Raw => {
            s.raw_hdr = d.raw_hdr;
            s.raw_develop_sdr = d.raw_develop_sdr;
            s.raw_preview_first = d.raw_preview_first;
            s.raw_look = d.raw_look;
            s.show_raw_progress = d.show_raw_progress;
        }
        Page::Gallery => {
            s.thumb_size = d.thumb_size;
            s.thumb_names = d.thumb_names;
            s.title_tags = d.title_tags;
        }
        Page::Convert => (s.quick, s.quick_location) = (d.quick, d.quick_location),
        Page::Keys => {
            s.wheel = d.wheel;
            s.esc_quits = d.esc_quits;
            s.keys = d.keys;
        }
    }
}
