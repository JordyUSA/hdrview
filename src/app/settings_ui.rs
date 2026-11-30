//! The settings window: what isn't needed often enough for the menus. Changes apply at once,
//! with the photo in view.

use egui::{RichText, Ui};

use super::{App, Vec2, headroom_slider};
use crate::decode::{RawLook, RawMode};
use crate::headroom::{self, Limits};
use crate::keys::{Action, Chord};
use crate::settings::{Background, CACHE_MB, Enlarge, Settings, Shrink, Wheel};
use crate::title::Tag;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Page {
    General,
    Display,
    Scaling,
    Raw,
    Gallery,
    Keys,
}

impl Page {
    const ALL: [Page; 6] = [Page::General, Page::Display, Page::Scaling, Page::Raw, Page::Gallery, Page::Keys];

    pub(super) fn label(self) -> &'static str {
        match self {
            Page::General => "General",
            Page::Display => "Display",
            Page::Scaling => "Scaling",
            Page::Raw => "RAW photos",
            Page::Gallery => "Gallery & title",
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

/// A line of small print.
pub(super) fn note(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).size(11.0).weak());
}

impl App {
    pub(super) fn close_settings(&mut self) {
        self.page = None;
        self.recording = None;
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
                Page::Keys => self.keys_page(ui),
            }
            ui.separator();
            if ui.button("Reset this page").clicked() {
                self.reset_page(page);
            }
        });
    }

    fn reset_page(&mut self, page: Page) {
        let (s, d) = (&mut self.prefs, Settings::default());
        match page {
            Page::General => {
                s.slideshow_seconds = d.slideshow_seconds;
                s.loop_folder = d.loop_folder;
                s.keep_zoom = d.keep_zoom;
                s.background = d.background;
                s.start_maximized = d.start_maximized;
                s.load_ahead = d.load_ahead;
                s.cache_mb = d.cache_mb;
            }
            Page::Display => s.manual_headroom = d.manual_headroom,
            Page::Scaling => (s.enlarge, s.shrink) = (d.enlarge, d.shrink),
            Page::Raw => {
                s.raw_hdr = d.raw_hdr;
                s.raw_develop_sdr = d.raw_develop_sdr;
                s.raw_preview_first = d.raw_preview_first;
                s.raw_look = d.raw_look;
            }
            Page::Gallery => {
                s.thumb_size = d.thumb_size;
                s.thumb_names = d.thumb_names;
                s.title_tags = d.title_tags;
            }
            Page::Keys => {
                s.wheel = d.wheel;
                s.esc_quits = d.esc_quits;
                s.keys = d.keys;
                self.recording = None;
            }
        }
    }

    fn general_page(&mut self, ui: &mut Ui) {
        let s = &mut self.prefs;
        ui.strong("Browsing");
        ui.add(egui::Slider::new(&mut s.slideshow_seconds, 1.0..=60.0).text("Slideshow seconds").max_decimals(1));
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
            ui.add_space(8.0);
            ui.strong("Look");
            ui.horizontal_wrapped(|ui| self.look_choice(ui));
            let hdr = self.prefs.raw_hdr;
            let cap = self.prefs.keys.with_key(Action::CapHighlights.label(), Action::CapHighlights);
            let look = &mut self.prefs.raw_look;
            let can_cap = hdr && look.default_look;
            ui.add_enabled(can_cap, egui::Checkbox::new(&mut look.cap_highlights, cap))
                .on_hover_text("Hold large bright areas (a wide sky, a blown area) near SDR white\n(else every photo's highlights are lifted fully)");
            if !can_cap {
                note(ui, "Capping is for the Default look in HDR");
            }
            if look.default_look {
                note(ui, "Default has LibRaw's standard colours and brightness, so it has no sliders.\nIn HDR, highlights it would clip stay brighter, as in the scene.");
            }
            ui.add_enabled_ui(!look.default_look, |ui| {
                ui.add(egui::Slider::new(&mut look.exposure, -2.0..=3.0).text("Exposure").suffix(" EV").max_decimals(2));
                ui.add(egui::Slider::new(&mut look.contrast, 0.0..=1.0).text("Contrast").max_decimals(2));
                ui.add(egui::Slider::new(&mut look.saturation, 0.5..=2.0).text("Saturation").suffix("×").max_decimals(2));
                ui.checkbox(&mut look.profile, "DNG profile look").on_hover_text("The DNG's own hue/saturation and look tables");
                ui.checkbox(&mut look.rebuild_highlights, "Rebuild clipped highlights")
                    .on_hover_text("Off: clip them neutral (faster, flatter skies)");
            });
        });
    }

    fn gallery_page(&mut self, ui: &mut Ui) {
        let s = &mut self.prefs;
        ui.strong("Gallery");
        ui.add(egui::Slider::new(&mut s.thumb_size, 32.0..=256.0).text("Thumbnail size").suffix(" pt").max_decimals(0));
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
            s.title_tags = Tag::DEFAULT.to_vec();
        }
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
        ui.add_space(4.0);
        for action in Action::ALL {
            self.key_row(ui, action);
        }
    }

    /// An action, its keys (a click on one changes it) and what else can be done with them.
    fn key_row(&mut self, ui: &mut Ui, action: Action) {
        let name = action.label().trim_end_matches('…');
        let named = |resp: egui::Response, text: String| {
            resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &text));
            resp
        };
        ui.push_id(action, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.allocate_ui_with_layout(Vec2::new(150.0, 18.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.set_min_width(150.0);
                    ui.add(egui::Label::new(name).truncate());
                });
                let chords = self.prefs.keys.chords(action).to_vec();
                for (i, chord) in chords.iter().enumerate() {
                    // a key and its ✖ stay together
                    let font = egui::TextStyle::Button.resolve(ui.style());
                    let width = ui.painter().layout_no_wrap(chord.text(), font, egui::Color32::GRAY).size().x;
                    if ui.available_size_before_wrap().x < width + 48.0 {
                        ui.end_row();
                    }
                    let text = RichText::new(chord.text());
                    let text = if self.prefs.keys.is_on(action) { text } else { text.weak() };
                    let change = ui.button(text).on_hover_text("Change");
                    if named(change, format!("Change {} for {name}", chord.text())).clicked() {
                        self.start_recording(ui, action, Some(i));
                    }
                    let remove = ui.small_button("✖").on_hover_text("Remove");
                    if named(remove, format!("Remove {} from {name}", chord.text())).clicked() {
                        self.prefs.keys.remove(action, i);
                        self.recording = None;
                    }
                }
                let add = ui.button("+").on_hover_text("Add a key");
                if named(add, format!("Add a key for {name}")).clicked() {
                    self.start_recording(ui, action, None);
                }
                if !self.prefs.keys.is_default(action) {
                    let reset = ui.button("Reset");
                    if named(reset, format!("Reset the keys for {name}")).clicked() {
                        self.prefs.keys.reset(action);
                        self.recording = None;
                    }
                }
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
