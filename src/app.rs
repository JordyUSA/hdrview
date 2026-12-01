//! The viewer window: menu bar, toolbar, one image, zoom/pan/rotate, the gallery, keyboard
//! navigation, info overlay, and the image's info in the title bar.

use std::path::PathBuf;
use std::sync::Arc;

use egui::{Align2, Color32, Key as K, Pos2, Rect, Sense, Vec2};

mod convert_ui;
mod file_ui;
mod settings_ui;

use crate::decode::{DecodeTarget, HdrImage, HdrKind, RawMode, gainmap};
use crate::files::{self, Problem};
use crate::gallery::Gallery;
use crate::headroom::{self, Limits};
use crate::icons::Icon;
use crate::keys::{Action, Keymap};
use crate::loader::{Key, Level, Loader};
use crate::perf::Perf;
use crate::present::{Draw, Presenter, Sampling};
use crate::settings::{Background, Overrides, Settings, Wheel};
use crate::title;
use convert_ui::{Closing, Converter};
use file_ui::FileTasks;
use settings_ui::{Page, Recording, Undo};

/// Neighbours decoded ahead on each side.
const PREFETCH: usize = 2;
/// How long after the photo was moved or zoomed the slower scaling filters wait.
const SETTLE_SECONDS: f64 = 0.15;
/// What a notice along the bottom of the view takes of it.
const NOTICE_HEIGHT: f32 = 48.0;
/// How long a hint stays.
const HINT_SECONDS: f64 = 4.0;
/// The toolbar's buttons: their side and the gap between them; a separator between groups.
const TOOL: f32 = 30.0;
const TOOL_GAP: f32 = 2.0;
const TOOL_SEPARATOR: f32 = 6.0;

/// Behind text over the image: opaque, as an HDR highlight outshines the text through any scrim.
const OVERLAY_FILL: Color32 = Color32::from_gray(18);
/// The HDR status colour.
const HDR_AMBER: Color32 = Color32::from_rgb(255, 200, 80);

/// What the window's output can show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Output {
    /// No HDR surface.
    Sdr,
    /// An HDR surface, but nothing above SDR white to show highlights with.
    NoHeadroom,
    Hdr,
}

impl Output {
    fn new(hdr_surface: bool, value: f32) -> Output {
        match hdr_surface {
            false => Output::Sdr,
            true if value < headroom::SOME => Output::NoHeadroom,
            true => Output::Hdr,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Output::Sdr => "SDR",
            Output::NoHeadroom => "No HDR headroom",
            Output::Hdr => "HDR",
        }
    }

    /// The menu bar's text: with the headroom; and what to know about that (the user's limit, or that
    /// it is assumed).
    fn status(self, limits: Limits) -> (String, String) {
        let note = match (limits.over(), limits.manual, limits.reported) {
            (Some(m), ..) if self == Output::Hdr => format!(" · Manual limit: {m:.1}×"),
            (Some(_), ..) | (None, None, Some(_)) => String::new(),
            (None, Some(_), _) => " (manual)".into(),
            (None, None, None) => " (assumed)".into(),
        };
        match self {
            Output::Sdr => (self.label().into(), String::new()),
            Output::NoHeadroom => (self.label().into(), note),
            Output::Hdr => (format!("{} {:.1}×", self.label(), limits.value()), note),
        }
    }
}

/// What has the keyboard focus, for which keys it needs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Focus {
    #[default]
    None,
    /// Text is typed into it: it needs every key.
    Typing,
    /// A slider: the keys that move it.
    Slider,
    /// Something in an open menu or question: what moves through it, and presses it.
    Menu,
    /// A button and the like: what presses it.
    Button,
}

impl Focus {
    /// Whether it needs `key`, pressed alone. (Egui takes Tab, and Esc to let go of it.)
    fn needs(self, key: K) -> bool {
        match self {
            Focus::None => false,
            Focus::Typing => true,
            Focus::Slider | Focus::Menu => matches!(key, K::ArrowLeft | K::ArrowRight | K::ArrowUp | K::ArrowDown | K::Space | K::Enter),
            Focus::Button => matches!(key, K::Space | K::Enter),
        }
    }
}

/// Add a slider, that keeps the arrow keys while it has the focus.
fn add_slider(ui: &mut egui::Ui, slider: egui::Slider<'_>) -> egui::Response {
    let resp = ui.add(slider);
    if ui.memory(|m| m.has_focus(resp.id)) {
        ui.data_mut(|d| d.insert_temp(egui::Id::new("focused slider"), resp.id));
    }
    resp
}

/// `parts` as one text, those marked in the HDR colour.
fn status_text(ui: &egui::Ui, parts: &[(&str, bool)]) -> egui::text::LayoutJob {
    let mut job = egui::text::LayoutJob::default();
    let font = egui::TextStyle::Body.resolve(ui.style());
    for (text, hdr) in parts {
        job.append(text, 0.0, egui::TextFormat::simple(font.clone(), if *hdr { HDR_AMBER } else { Color32::GRAY }));
    }
    job
}

/// What Esc does: one step back at a time, quitting only when there is nothing to leave.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Back {
    /// (egui closes the menu itself.)
    Menu,
    Problem,
    /// (The question about closing during a conversion: goes on converting.)
    Closing,
    Settings,
    Convert,
    Shortcuts,
    Performance,
    Slideshow,
    Fullscreen,
    Quit,
}

impl Back {
    /// The first of these that is open.
    fn next(open: &[(bool, Back)]) -> Back {
        open.iter().find_map(|(open, back)| open.then_some(*back)).unwrap_or(Back::Quit)
    }
}

/// What to say when a bar (shown and hidden by `key`) was shown or hidden, if it can't be seen.
fn bar_hint(bar: Action, key: &str, on: bool, fullscreen: bool) -> Option<String> {
    let name = bar.label();
    let show = if key.is_empty() { "Right-click to show".into() } else { format!("Press {key} to show") };
    match (on, fullscreen) {
        (true, false) => None,
        (true, true) => Some(format!("{name} will show outside full screen")),
        (false, false) => Some(format!("{name} hidden · {show}")),
        (false, true) => Some(format!("{name} will stay hidden outside full screen · {show}")),
    }
}

fn cache_bytes(s: &Settings) -> usize {
    (s.cache_mb as usize) << 20
}

/// The photo `delta` on from `index` of `n`; past the ends it goes round, or (`wrap` off) is none.
fn neighbour(index: usize, delta: isize, n: usize, wrap: bool) -> Option<usize> {
    let to = index as isize + delta;
    match n {
        0 => None,
        _ if wrap => Some(to.rem_euclid(n as isize) as usize),
        _ => usize::try_from(to).ok().filter(|i| *i < n),
    }
}

/// Turns the mouse wheel into steps through the photos: one a notch, or one a touchpad gesture,
/// however far it goes.
#[derive(Default)]
struct WheelSteps {
    /// Notches, or points of a touchpad gesture.
    moved: f32,
    /// When it last moved.
    last: f64,
    /// The gesture has had its step.
    stepped: bool,
}

impl WheelSteps {
    /// A touchpad gesture's points to a step, and the pause that ends one, seconds.
    const POINTS: f32 = 40.0;
    const PAUSE: f64 = 0.25;

    /// Steps (positive: on) for a movement of `dy` (positive: up) at `now`.
    fn feed(&mut self, unit: egui::MouseWheelUnit, dy: f32, now: f64) -> isize {
        if now - self.last > Self::PAUSE || self.moved * dy < 0.0 {
            *self = WheelSteps::default();
        }
        self.last = now;
        self.moved += dy;
        if unit != egui::MouseWheelUnit::Point {
            let notches = self.moved.trunc();
            self.moved -= notches;
            return -notches as isize;
        }
        if self.stepped || self.moved.abs() < Self::POINTS {
            return 0;
        }
        self.stepped = true;
        -self.moved.signum() as isize
    }
}

/// What to say over a RAW (decoded for `shown`, now wanted as `wanted`, to be seen in HDR or not:
/// `hdr`) that isn't what was asked for: `preview` is its embedded preview; `failed`: it can't be decoded as wanted.
fn raw_status(shown: RawMode, wanted: RawMode, hdr: bool, preview: bool, failed: bool) -> Option<(&'static str, bool)> {
    let updating = shown != wanted && !failed;
    let text = match (preview && wanted != RawMode::Preview, hdr) {
        (true, true) if updating => Some("SDR preview · developing HDR…"),
        (true, true) => Some("SDR preview · HDR developing failed"),
        (true, false) if updating => Some("SDR preview · developing SDR…"),
        (true, false) => Some("SDR preview · SDR developing failed"),
        _ if updating => Some("Previous version · updating RAW…"),
        _ if shown != wanted && !preview => Some("Previous version · updating failed"),
        _ => None,
    };
    text.map(|text| (text, updating))
}

pub struct App {
    files: Vec<PathBuf>,
    index: usize,
    loader: Loader,
    presenter: Option<Presenter>,
    /// Physical screen pixels per source pixel; `None` = fit to the window.
    scale: Option<f32>,
    /// The source point (0..1) at the centre of the view.
    center: Vec2,
    /// The display's headroom as the compositor reports it.
    probe: headroom::Probe,
    /// The settings in use, the environment's included.
    prefs: Settings,
    /// What the environment sets, for this run only.
    overrides: Overrides,
    /// How RAWs are decoded now: follows `prefs` (not while a slider is dragged). What is shown of
    /// that may be its SDR (see [`RawMode::decoded`]).
    raw_mode: RawMode,
    gallery: Gallery,
    /// Quarter turns clockwise the current image is shown rotated by (the file is untouched).
    rotation: u8,
    /// What the view last showed: the image, its frame, the zoom (for the title).
    shown: Option<(Arc<HdrImage>, usize, f32)>,
    /// Why a RAW's SDR preview is on screen in HDR develop mode (`None`: it isn't).
    raw_status: Option<(&'static str, bool)>,
    show_shortcuts: bool,
    /// The folder that couldn't be opened, and why (until closed, or something opens).
    problem: Option<(PathBuf, Problem)>,
    /// A hint over the view, and when it goes.
    hint: Option<(String, f64)>,
    /// egui's time this frame.
    now: f64,
    /// The settings window's page, while it is open.
    page: Option<Page>,
    /// The shortcut being set.
    recording: Option<Recording>,
    /// What the shortcut editor is searched for.
    key_search: String,
    /// The last reset, while it can be undone.
    undo: Option<Undo>,
    /// What had the focus when the last frame was over, and which control that was.
    focus: Focus,
    focus_id: Option<egui::Id>,
    converter: Converter,
    /// The window's Wayland connection (`None`: not on Wayland).
    #[cfg(all(unix, not(target_os = "macos")))]
    wayland: Option<crate::wayland::Link>,
    /// What is being done with the photos' files.
    tasks: FileTasks,
    /// The wheel's movement towards the next photo.
    wheel: WheelSteps,
    /// The photo, zoom, centre and view size last drawn, and when the photo was last moved.
    placed: (usize, f32, Vec2, Vec2),
    moved_at: f64,
    /// Load times and memory.
    perf: Perf,
    show_perf: bool,
    /// What the view showed of the current image this frame: (complete, failed); `None` = nothing yet.
    view_status: Option<(bool, bool)>,
    /// Animation clock: the file index it runs for and when it started (shifted by pauses).
    anim_start: (usize, f64),
    /// When the animation was paused (`None`: playing).
    anim_paused: Option<f64>,
    /// Slideshow: seconds per image, and when the current one appeared (`None` = off).
    slideshow: Option<(f64, f64)>,
    /// Actions picked in the menu this frame (run after the menu closes).
    queued: Vec<Action>,
    /// Screen size in physical pixels: the `Fit` decode size.
    fit_box: Option<(u32, u32)>,
    /// Geometry of the last frame (keyboard zoom needs it).
    last: Option<Geometry>,
    title: String,
    /// The settings as last saved: they are saved again when they change.
    saved: Settings,
}

impl App {
    /// `saved`: the settings as loaded.
    pub fn new(cc: &eframe::CreationContext<'_>, start: Option<PathBuf>, saved: Settings) -> App {
        let mut visuals = egui::Visuals::dark();
        // (egui's own, text at 60 %, is too faint to read on the panels)
        visuals.weak_text_color = Some(Color32::from_gray(140));
        cc.egui_ctx.set_visuals(visuals);
        let presenter = Presenter::new(cc.wgpu_render_state.as_ref());
        let overrides = Overrides::from_env();
        let mut prefs = saved.clone();
        overrides.apply(&mut prefs);
        let ctx = cc.egui_ctx.clone();
        let probe = headroom::spawn(move || ctx.request_repaint());
        #[cfg(all(unix, not(target_os = "macos")))]
        let wayland = {
            use wgpu::rwh::HasDisplayHandle;
            let ctx = cc.egui_ctx.clone();
            cc.display_handle().ok().and_then(|display| crate::wayland::Link::new(display, move || ctx.request_repaint()))
        };
        let mut app = App {
            files: Vec::new(),
            index: 0,
            loader: Loader::new(cc.egui_ctx.clone(), cache_bytes(&prefs)),
            presenter,
            scale: None,
            center: Vec2::splat(0.5),
            probe,
            raw_mode: prefs.raw_mode().decoded(RawMode::Preview),
            prefs,
            overrides,
            gallery: Gallery::new(&cc.egui_ctx),
            rotation: 0,
            shown: None,
            raw_status: None,
            show_shortcuts: false,
            problem: None,
            hint: None,
            now: 0.0,
            page: None,
            recording: None,
            key_search: String::new(),
            undo: None,
            focus: Focus::None,
            focus_id: None,
            #[cfg(all(unix, not(target_os = "macos")))]
            wayland,
            tasks: FileTasks::default(),
            converter: Converter::default(),
            wheel: WheelSteps::default(),
            placed: (usize::MAX, 0.0, Vec2::ZERO, Vec2::ZERO),
            moved_at: f64::NEG_INFINITY,
            perf: Perf::new(),
            show_perf: std::env::var("HDRVIEW_PERF").is_ok_and(|v| v == "1"),
            view_status: None,
            anim_start: (usize::MAX, 0.0),
            anim_paused: None,
            slideshow: std::env::var("HDRVIEW_SLIDESHOW").ok().and_then(|v| v.parse::<f64>().ok()).filter(|s| *s > 0.0).map(|s| (s, 0.0)),
            queued: Vec::new(),
            fit_box: None,
            last: None,
            title: String::new(),
            saved,
        };
        if let Some(p) = start {
            app.open(&p);
        }
        app
    }

    fn open(&mut self, path: &std::path::Path) {
        // a folder that can't be browsed leaves what is open as it is
        let (files, index) = match files::open(path) {
            Ok(found) => found,
            Err(problem) => {
                log::info!("{}: {problem:?}", path.display());
                self.problem = Some((path.to_path_buf(), problem));
                return;
            }
        };
        self.problem = None;
        self.files = files;
        self.index = index;
        self.forget_photos();
        self.reset_view();
        self.rotation = 0;
    }

    fn save_settings_if_changed(&mut self) {
        let now = self.overrides.without(&self.prefs, &self.saved);
        if now != self.saved {
            now.save();
            self.saved = now;
        }
    }

    fn reset_view(&mut self) {
        self.scale = None;
        self.center = Vec2::splat(0.5);
    }

    fn go(&mut self, delta: isize) {
        match neighbour(self.index, delta, self.files.len(), self.prefs.loop_folder) {
            Some(i) => self.go_to(i),
            None if self.files.is_empty() => {}
            None => self.set_hint(if delta < 0 { "First photo in the folder" } else { "Last photo in the folder" }),
        }
    }

    fn go_to(&mut self, index: usize) {
        if index < self.files.len() {
            self.index = index;
            if !self.prefs.keep_zoom {
                self.reset_view();
            }
            self.rotation = 0;
        }
    }

    fn set_hint(&mut self, text: impl Into<String>) {
        self.hint = Some((text.into(), self.now + HINT_SECONDS));
    }

    fn limits(&self) -> Limits {
        Limits { manual: self.prefs.manual_headroom, reported: self.probe.get() }
    }

    /// The headroom in use.
    fn headroom(&self) -> f32 {
        self.limits().value()
    }

    /// The headroom as the decoders and shader see it (an SDR surface has none).
    fn effective_headroom(&self) -> f32 {
        if self.presenter.as_ref().is_some_and(|p| p.hdr) { self.headroom() } else { 1.0 }
    }


    fn target(&self, level: Level) -> DecodeTarget {
        DecodeTarget {
            fit: match level {
                Level::Preview | Level::Fit => self.fit_box,
                Level::Full => None,
            },
            max_side: self.presenter.as_ref().map_or(8192, |p| p.max_side),
            raw: if level == Level::Preview { RawMode::Preview } else { self.raw_mode },
        }
    }

    /// Ask the loader for the current image (at `need_full` resolution too) and its neighbours.
    fn request(&mut self, need_full: bool) {
        let n = self.files.len();
        if n == 0 || self.fit_box.is_none() {
            return;
        }
        let ahead = if self.prefs.load_ahead { PREFETCH } else { self.loader.keep_only(self.index); 0 };
        let neighbours: Vec<usize> =
            (1..=ahead.min(n / 2) as isize).flat_map(|d| [d, -d]).filter_map(|d| neighbour(self.index, d, n, self.prefs.loop_folder)).collect();
        // RAWs still developing: their embedded previews first (quick), the current one's foremost
        let preview = |i: usize| {
            let wants = self.raw_mode != RawMode::Preview && self.prefs.raw_preview_first && files::is_raw(&self.files[i]);
            (wants && !self.loader.has(Key { index: i, level: Level::Fit })).then(|| (Key { index: i, level: Level::Preview }, self.files[i].clone()))
        };
        let mut keys: Vec<(Key, PathBuf)> = preview(self.index).into_iter().collect();
        keys.push((Key { index: self.index, level: Level::Fit }, self.files[self.index].clone()));
        if need_full {
            keys.push((Key { index: self.index, level: Level::Full }, self.files[self.index].clone()));
        }
        keys.extend(neighbours.iter().filter_map(|&i| preview(i)));
        keys.extend(neighbours.iter().map(|&i| (Key { index: i, level: Level::Fit }, self.files[i].clone())));
        keys.dedup_by_key(|(k, _)| *k);
        let targets = [Level::Preview, Level::Fit, Level::Full].map(|l| self.target(l));
        self.loader.want(&keys, |l| targets[l as usize]);
    }

    /// Take on changed settings: not while a slider is dragged, as decoding RAWs again for every
    /// step of it would take long, and saving would write the file each time.
    fn apply_settings(&mut self, ctx: &egui::Context) {
        self.loader.set_budget(cache_bytes(&self.prefs));
        if ctx.input(|i| i.pointer.any_down()) {
            return;
        }
        let mode = self.prefs.raw_mode().decoded(self.raw_mode);
        if mode != self.raw_mode {
            self.raw_mode = mode;
            // (the quick previews are the camera's, whatever the look)
            self.loader.refresh(|k, img| k.level != Level::Preview && img.format == "raw");
        }
        self.save_settings_if_changed();
    }

    fn set_manual_headroom(&mut self, h: Option<f32>) {
        self.prefs.manual_headroom = h.map(|h| h.clamp(1.0, headroom::MAX));
    }

    fn open_settings(&mut self, page: Page) {
        self.page = Some(page);
    }

    fn run(&mut self, ctx: &egui::Context, action: Action) {
        let fullscreen = ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
        match action {
            Action::Fit | Action::Actual | Action::ZoomIn | Action::ZoomOut | Action::RotateLeft | Action::RotateRight if !self.can_view() => {}
            Action::Open => {
                let dir = self.files.get(self.index).and_then(|p| p.parent()).map(PathBuf::from);
                let mut dialog = rfd::FileDialog::new().add_filter("Images", files::EXTENSIONS);
                if let Some(d) = dir {
                    dialog = dialog.set_directory(d);
                }
                if let Some(p) = dialog.pick_file() {
                    self.open(&p);
                }
            }
            Action::OpenFolder => {
                if let Some(p) = rfd::FileDialog::new().pick_folder() {
                    self.open(&p);
                }
            }
            Action::Convert if self.converter.open => self.converter.open = false,
            Action::Convert if self.files.is_empty() && self.converter.job.is_none() => {}
            Action::Convert => self.open_converter(),
            Action::Settings => match self.page {
                Some(_) => self.close_settings(),
                None => self.open_settings(Page::General),
            },
            Action::Quit => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            Action::Prev => self.go(-1),
            Action::Next => self.go(1),
            Action::First => self.go_to(0),
            Action::Last => self.go_to(self.files.len().saturating_sub(1)),
            Action::Fit => self.reset_view(),
            Action::Actual => self.scale = Some(1.0),
            Action::ZoomIn => self.zoom_by(1.25, None),
            Action::ZoomOut => self.zoom_by(0.8, None),
            // the point at the view's centre stays there
            Action::RotateLeft => {
                self.rotation = (self.rotation + 3) % 4;
                self.center = Vec2::new(self.center.y, 1.0 - self.center.x);
            }
            Action::RotateRight => {
                self.rotation = (self.rotation + 1) % 4;
                self.center = Vec2::new(1.0 - self.center.y, self.center.x);
            }
            Action::Fullscreen => ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(!fullscreen)),
            Action::Slideshow => {
                let now = ctx.input(|i| i.time);
                self.slideshow = match self.slideshow {
                    Some(_) => None,
                    None => Some((f64::from(self.prefs.slideshow_seconds), now)),
                };
            }
            Action::Info => self.prefs.show_info = !self.prefs.show_info,
            Action::MenuBar | Action::Toolbar | Action::Gallery => {
                let shown = match action {
                    Action::MenuBar => &mut self.prefs.show_menu,
                    Action::Toolbar => &mut self.prefs.show_toolbar,
                    _ => &mut self.prefs.show_gallery,
                };
                *shown = !*shown;
                let on = *shown;
                self.hint = None;
                if let Some(text) = bar_hint(action, &self.prefs.keys.text(action), on, fullscreen) {
                    self.set_hint(text);
                }
            }
            Action::HeadroomUp => {
                if let Some(h) = self.limits().raised() {
                    self.set_manual_headroom(Some(h));
                }
            }
            Action::HeadroomDown => {
                if let Some(h) = self.limits().lowered() {
                    self.set_manual_headroom(Some(h));
                }
            }
            Action::HeadroomAuto => self.set_manual_headroom(None),
            Action::PlayPause if !self.is_animated() => {}
            Action::PlayPause => {
                let now = ctx.input(|i| i.time);
                match self.anim_paused.take() {
                    Some(at) => self.anim_start.1 += now - at,
                    None => self.anim_paused = Some(now),
                }
            }
            Action::RawHdr => self.prefs.raw_hdr = !self.prefs.raw_hdr,
            Action::CapHighlights => self.prefs.raw_look.cap_highlights = !self.prefs.raw_look.cap_highlights,
            Action::Performance => self.show_perf = !self.show_perf,
            Action::Shortcuts => self.show_shortcuts = !self.show_shortcuts,
            Action::Undo => self.undo_reset(),
            Action::Close => self.close_photos(),
            Action::QuickConvert => self.quick_convert(ctx),
            Action::CopyImage => self.copy_image(ctx),
            Action::CopyPath => self.copy_path(ctx),
            Action::ShowInFolder => self.show_photo_in_folder(ctx),
            Action::Trash => self.ask_to_trash(),
        }
    }

    fn handle_keys(&mut self, ctx: &egui::Context) {
        if self.recording.is_some() {
            self.record_keys(ctx);
            return;
        }
        // only its own buttons answer the question (and Esc, at once: no)
        if self.tasks.asking.is_some() {
            if ctx.input(|i| i.key_pressed(K::Escape)) {
                self.tasks.asking = None;
            }
            return;
        }
        // Esc first only leaves the control that has the focus. (Egui has let go of it by now, but
        // knows that it had it; not so one that is gone, as with a window that was closed.)
        let had_focus = self.focus_id.is_some_and(|id| ctx.memory(|m| m.had_focus_last_frame(id)));
        let focus = if had_focus { self.focus } else { Focus::None };
        let escape = ctx.input(|i| i.key_pressed(K::Escape));
        if focus == Focus::Typing || (escape && focus != Focus::None) {
            return;
        }
        let fullscreen = ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
        if escape {
            // (keys are handled before the menus are drawn, so one open here closes on this Esc)
            match Back::next(&[
                (egui::Popup::is_any_open(ctx), Back::Menu),
                (self.problem.is_some(), Back::Problem),
                (self.converter.closing == Closing::Asking, Back::Closing),
                (self.page.is_some(), Back::Settings),
                (self.converter.open, Back::Convert),
                (self.show_shortcuts, Back::Shortcuts),
                (self.show_perf, Back::Performance),
                (self.slideshow.is_some(), Back::Slideshow),
                (fullscreen, Back::Fullscreen),
            ]) {
                Back::Menu => {}
                Back::Problem => self.problem = None,
                Back::Closing => self.converter.closing = Closing::No,
                Back::Settings => self.close_settings(),
                Back::Convert => self.converter.open = false,
                Back::Shortcuts => self.show_shortcuts = false,
                Back::Performance => self.show_perf = false,
                Back::Slideshow => self.slideshow = None,
                Back::Fullscreen => ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false)),
                Back::Quit if !self.prefs.esc_quits => {}
                Back::Quit => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            }
        }
        // the keys that work the control with the focus aren't shortcuts
        let ours = |e: &&egui::Event| !matches!(e, egui::Event::Key { key, modifiers, .. } if !modifiers.any() && focus.needs(*key));
        let events: Vec<egui::Event> = ctx.input(|i| i.events.iter().filter(ours).cloned().collect());
        for a in self.prefs.keys.pressed(&events) {
            self.run(ctx, a);
        }
        // (selected text is copied instead, by egui)
        let selected = || ctx.plugin::<egui::text_selection::LabelSelectionState>().lock().has_selection();
        if events.iter().any(|e| matches!(e, egui::Event::Copy)) && !selected() {
            self.run(ctx, Action::CopyImage);
        }
    }

    /// See what has the focus now, for the next keys.
    fn update_focus(&mut self, ctx: &egui::Context) {
        let slider = ctx.data(|d| d.get_temp::<egui::Id>(egui::Id::new("focused slider")));
        let id = ctx.memory(|m| m.focused());
        let focus = match id {
            None => Focus::None,
            Some(_) if ctx.text_edit_focused() => Focus::Typing,
            Some(_) if id == slider => Focus::Slider,
            Some(_) if egui::Popup::is_any_open(ctx) || self.tasks.asking.is_some() => Focus::Menu,
            Some(_) => Focus::Button,
        };
        if let (Focus::Button | Focus::Menu, Some(id)) = (focus, id) {
            // (else egui moves the focus with the arrows, that change photos; in a menu, it should)
            let ours = focus == Focus::Button;
            let arrows = egui::EventFilter { horizontal_arrows: ours, vertical_arrows: ours, ..Default::default() };
            ctx.memory_mut(|m| m.set_focus_lock_filter(id, arrows));
        }
        if (focus, id) != (self.focus, self.focus_id) {
            (self.focus, self.focus_id) = (focus, id);
            ctx.request_repaint(); // (it takes hold of the arrows in the next frame)
        }
    }

    /// Whether there is a photo to zoom and turn.
    fn can_view(&self) -> bool {
        self.shown.is_some()
    }

    /// Whether the photo shown is animated.
    fn is_animated(&self) -> bool {
        self.shown.as_ref().and_then(|(img, ..)| img.animation.as_ref()).is_some_and(|a| a.frames.len() > 1)
    }

    /// Scale about `anchor` (a screen point; `None` = the view's centre) by `factor`.
    fn zoom_by(&mut self, factor: f32, anchor: Option<Pos2>) {
        let Some(g) = self.last else { return };
        let s = self.scale.unwrap_or(g.fit_scale);
        let new = (s * factor).clamp(g.fit_scale.min(0.05) * 0.5, 64.0);
        if let Some(a) = anchor {
            // keep the source point under the cursor still
            let size_old = g.src * s / g.ppp;
            let size_new = g.src * new / g.ppp;
            let rect_min_old = g.view.center() - self.center * size_old;
            let p = (a - rect_min_old) / size_old;
            let rect_min_new = a - p * size_new;
            self.center = (g.view.center() - rect_min_new) / size_new;
        }
        self.scale = Some(new);
    }
}

/// Where the image was laid out last frame.
#[derive(Clone, Copy)]
struct Geometry {
    view: Rect,
    src: Vec2,
    ppp: f32,
    fit_scale: f32,
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.now = ctx.input(|i| i.time);
        self.loader.poll();
        self.update_files(&ctx);
        self.update_converter(&ctx);
        self.update_fit_box(&ctx);
        self.handle_keys(&ctx);
        self.track_load();
        // tell the compositor how bright the image gets (scRGB `headroom`): without it KWin 6.8
        // takes scRGB 1.0 as the content's peak and clips every highlight to SDR white
        egui_wgpu::set_hdr_metadata(Some(egui_wgpu::HdrMetadata::srgb_with_headroom(self.headroom())));

        let fullscreen = ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
        let status = self.photo_status();
        if self.prefs.show_menu && !fullscreen {
            egui::Panel::top("menu").show(ui, |ui| self.menu_bar(ui));
        }
        if self.prefs.show_toolbar && !fullscreen {
            egui::Panel::top("toolbar").show(ui, |ui| self.toolbar(ui));
        }
        let height = Gallery::height(self.prefs.thumb_size, self.prefs.thumb_names);
        // (in a small window, the performance panel takes its place)
        let fits = !self.show_perf || ui.available_height() - height >= Perf::ROOM;
        if self.prefs.show_gallery && !fullscreen && !self.files.is_empty() && fits {
            egui::Panel::bottom("gallery").exact_size(height).resizable(false).show(ui, |ui| {
                if let Some(i) = self.gallery.ui(ui, &self.files, self.index, self.prefs.thumb_size, self.prefs.thumb_names) {
                    self.go_to(i);
                }
            });
        }
        if self.show_perf {
            let height = Perf::height(ui.available_height());
            let frame = egui::Frame::NONE.fill(OVERLAY_FILL).inner_margin(12.0);
            egui::Panel::bottom("performance").exact_size(height).resizable(false).frame(frame).show(ui, |ui| {
                self.show_perf = self.perf.ui(ui, "hdrview", &mut self.prefs.load_ahead);
            });
        }
        let background = match self.prefs.background {
            Background::Black => Color32::BLACK,
            Background::DarkGrey => Color32::from_gray(40),
        };
        egui::CentralPanel::default().frame(egui::Frame::NONE.fill(background)).show(ui, |ui| {
            let rect = ui.max_rect();
            self.view(ui);
            self.problem_notice(&ctx, rect);
            self.show_hint(ui, rect);
            self.undo_notice(&ctx, rect);
            self.converter_notice(&ctx, rect);
            self.drop_notice(&ctx, rect);
        });
        if self.photo_status() != status {
            ctx.request_repaint(); // the menu bar was drawn before the view changed
        }
        if let Some((complete, failed)) = self.view_status {
            self.perf.shown(complete, failed);
        }
        self.update_title(&ctx);
        self.shortcuts_window(&ctx);
        self.settings_window(&ctx);
        self.converter_window(&ctx);
        self.trash_window(&ctx);
        for a in std::mem::take(&mut self.queued) {
            self.run(&ctx, a);
        }
        // (a menu or toolbar pick moves on now, not at the next repaint)
        self.track_load();
        self.advance_slideshow(&ctx);
        self.apply_settings(&ctx);
        self.update_focus(&ctx);
    }

    fn on_exit(&mut self) {
        self.finish_files();
        self.save_settings_if_changed();
    }
}

impl App {
    /// Start timing the current image's load if it changed.
    fn track_load(&mut self) {
        self.perf.track(self.files.get(self.index).map(|p| (self.index, p.as_path())));
    }

    /// Next image once the current one has been shown for the interval (counted from when it
    /// appeared, so a slow decode doesn't shorten its turn).
    fn advance_slideshow(&mut self, ctx: &egui::Context) {
        let Some((_, since)) = self.slideshow else { return };
        let interval = f64::from(self.prefs.slideshow_seconds);
        let now = ctx.input(|i| i.time);
        let shown = self.loader.get(Key { index: self.index, level: Level::Fit }).is_some() || self.loader.error(self.index).is_some();
        if !shown || self.tasks.asking.is_some() {
            self.slideshow = Some((interval, now));
        } else if now - since >= interval {
            if neighbour(self.index, 1, self.files.len(), self.prefs.loop_folder).is_none() {
                self.slideshow = None;
                self.set_hint("Last photo in the folder · Slideshow stopped");
                return;
            }
            self.go(1);
            self.slideshow = Some((interval, now));
        }
        ctx.request_repaint_after(std::time::Duration::from_secs_f64((interval - (now - since)).clamp(0.02, interval)));
    }

    fn output(&self) -> Output {
        Output::new(self.presenter.as_ref().is_some_and(|p| p.hdr), self.headroom())
    }

    /// The dynamic range of the photo on screen (`None`: there is none).
    fn photo_status(&self) -> Option<&'static str> {
        let (img, _, _) = self.shown.as_ref()?;
        Some(match img.kind {
            HdrKind::Sdr if img.raw_preview => "SDR preview",
            HdrKind::Sdr => "SDR",
            _ if img.made_sdr(self.raws_as_sdr()) => "SDR",
            _ => "HDR",
        })
    }

    /// Show RAWs developed in HDR in SDR.
    fn raws_as_sdr(&self) -> bool {
        !self.prefs.raw_hdr
    }

    /// A menu entry for `a`: picked actions run after the frame's UI.
    fn item(&mut self, ui: &mut egui::Ui, a: Action, enabled: bool) {
        self.item_named(ui, a, a.label(), enabled);
    }

    fn item_named(&mut self, ui: &mut egui::Ui, a: Action, text: &str, enabled: bool) {
        if ui.add_enabled(enabled, egui::Button::new(text).shortcut_text(self.prefs.keys.text(a))).clicked() {
            self.queued.push(a);
            ui.close();
        }
    }

    fn check_item(&mut self, ui: &mut egui::Ui, a: Action, on: bool) {
        self.check_item_if(ui, a, on, true);
    }

    fn check_item_if(&mut self, ui: &mut egui::Ui, a: Action, on: bool, enabled: bool) {
        let text = format!("{} {}", if on { "☑" } else { "☐" }, a.label());
        if ui.add_enabled(enabled, egui::Button::new(text).shortcut_text(self.prefs.keys.text(a))).clicked() {
            self.queued.push(a);
            ui.close();
        }
    }

    fn menu_bar(&mut self, ui: &mut egui::Ui) {
        let has = !self.files.is_empty();
        let (can_view, animated) = (self.can_view(), self.is_animated());
        egui::MenuBar::new().ui(ui, |ui| {
            ui.menu_button("File", |ui| {
                Self::menu_scroll(ui, |ui| {
                    self.open_items(ui);
                    ui.separator();
                    self.file_items(ui);
                    ui.separator();
                    self.convert_items(ui);
                    self.item(ui, Action::Settings, true);
                    ui.separator();
                    self.item(ui, Action::Trash, self.can_trash());
                    ui.separator();
                    self.item(ui, Action::Quit, true);
                });
            });
            ui.menu_button("View", |ui| {
                self.item(ui, Action::Fit, can_view);
                self.item(ui, Action::Actual, can_view);
                self.item(ui, Action::ZoomIn, can_view);
                self.item(ui, Action::ZoomOut, can_view);
                ui.separator();
                self.item(ui, Action::RotateLeft, can_view);
                self.item(ui, Action::RotateRight, can_view);
                ui.separator();
                self.item(ui, Action::Fullscreen, true);
                self.check_item(ui, Action::Slideshow, self.slideshow.is_some());
                self.check_item_if(ui, Action::PlayPause, animated && self.anim_paused.is_none(), animated);
                ui.separator();
                self.check_item(ui, Action::Info, self.prefs.show_info);
                ui.separator();
                self.check_item(ui, Action::MenuBar, self.prefs.show_menu);
                self.check_item(ui, Action::Toolbar, self.prefs.show_toolbar);
                self.check_item(ui, Action::Gallery, self.prefs.show_gallery);
            });
            ui.menu_button("Go", |ui| {
                self.item(ui, Action::Prev, has);
                self.item(ui, Action::Next, has);
                ui.separator();
                self.item(ui, Action::First, has);
                self.item(ui, Action::Last, has);
            });
            ui.menu_button("RAW", |ui| self.raw_menu(ui));
            ui.menu_button("Help", |ui| {
                self.item(ui, Action::Shortcuts, true);
                ui.separator();
                ui.label(format!("hdrview {}", env!("CARGO_PKG_VERSION")));
            });
            // right side: the file and the HDR state, at a glance
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let grey = |text: &str| egui::RichText::new(text).color(Color32::GRAY);
                // (only what is HDR is in its colour, not the limit someone set)
                let (shows, limit) = self.output().status(self.limits());
                let display = status_text(ui, &[("Display: ", false), (&shows, self.output() == Output::Hdr), (&limit, false)]);
                let photo = self.photo_status().filter(|_| self.prefs.show_photo_status);
                let photo = photo.map(|p| status_text(ui, &[("Photo: ", false), (p, p == "HDR")]));
                let position = (has && self.prefs.show_file_status).then(|| format!("{}/{}", self.index + 1, self.files.len()));
                // in a narrow window, what matters least goes first, rather than run into the menus
                let (font, gap) = (egui::TextStyle::Body.resolve(ui.style()), ui.spacing().item_spacing.x);
                let width = |text: &str| ui.painter().layout_no_wrap(text.into(), font.clone(), Color32::GRAY).size().x + gap;
                let widths =
                    [if self.prefs.show_display_status { width(&display.text) } else { 0.0 }, position.as_deref().map_or(0.0, width), photo.as_ref().map_or(0.0, |p| width(&p.text) + width("·"))];
                let [show_display, show_position, show_photo] = fitting(ui.available_width(), widths);
                let show_display = show_display && self.prefs.show_display_status;
                if show_display {
                    ui.label(display);
                }
                if let Some(photo) = photo.filter(|_| show_photo) {
                    if show_display {
                        ui.label(grey("·"));
                    }
                    ui.label(photo);
                }
                if let Some(text) = position.filter(|_| show_position) {
                    ui.label(grey(&text));
                    if show_photo && ui.available_width() > 48.0 {
                        ui.add(egui::Label::new(grey(&self.file_name())).truncate());
                    }
                }
            });
        });
    }

    /// The toolbar: icon buttons for the common actions (the hover text names each), in
    /// as many rows as the window needs.
    fn toolbar(&mut self, ui: &mut egui::Ui) {
        let has = !self.files.is_empty();
        let can_view = self.can_view();
        let groups: [&[(Icon, Action, bool, bool)]; 6] = [
            &[(Icon::Open, Action::Open, true, false)],
            &[(Icon::Previous, Action::Prev, has, false), (Icon::Next, Action::Next, has, false)],
            &[(Icon::RotateLeft, Action::RotateLeft, can_view, false), (Icon::RotateRight, Action::RotateRight, can_view, false)],
            &[
                (Icon::ZoomOut, Action::ZoomOut, can_view, false),
                (Icon::ZoomIn, Action::ZoomIn, can_view, false),
                (Icon::Fit, Action::Fit, can_view, can_view && self.scale.is_none()),
                (Icon::Actual, Action::Actual, can_view, can_view && self.scale == Some(1.0)),
            ],
            &[(Icon::Info, Action::Info, true, self.prefs.show_info), (Icon::Gallery, Action::Gallery, true, self.prefs.show_gallery)],
            &[(Icon::Slideshow, Action::Slideshow, has, self.slideshow.is_some()), (Icon::Fullscreen, Action::Fullscreen, true, false)],
        ];
        ui.spacing_mut().item_spacing = Vec2::splat(TOOL_GAP);
        for row in toolbar_rows(ui.available_width(), &groups.map(<[_]>::len)) {
            ui.horizontal(|ui| {
                for (i, group) in groups[row].iter().enumerate() {
                    if i > 0 {
                        ui.add(egui::Separator::default().spacing(TOOL_SEPARATOR));
                    }
                    for &(icon, action, enabled, on) in *group {
                        if tool_button(ui, &self.prefs.keys, icon, action, enabled, on) {
                            self.queued.push(action);
                        }
                    }
                }
            });
        }
    }

    fn open_items(&mut self, ui: &mut egui::Ui) {
        self.item(ui, Action::Open, true);
        self.item(ui, Action::OpenFolder, true);
        self.item(ui, Action::Close, !self.files.is_empty());
    }

    /// (These need the file only: they are there for one that can't be shown.)
    fn file_items(&mut self, ui: &mut egui::Ui) {
        let has = !self.files.is_empty();
        ui.add_enabled_ui(has, |ui| {
            ui.menu_button("Copy", |ui| {
                self.item_named(ui, Action::CopyImage, "Image", self.can_view() && !self.is_moving_file());
                self.item_named(ui, Action::CopyPath, "File Path", has);
            });
        });
        self.item(ui, Action::ShowInFolder, has);
    }

    fn convert_items(&mut self, ui: &mut egui::Ui) {
        let has = !self.files.is_empty();
        let quick = format!("{} ({})", Action::QuickConvert.label(), self.prefs.quick.format.label());
        self.item_named(ui, Action::QuickConvert, &quick, has && !self.converter.is_running() && !self.is_moving_file());
        self.item(ui, Action::Convert, has);
    }

    /// What a right-click on the photo offers.
    fn photo_menu(&mut self, ui: &mut egui::Ui) {
        let (has, can_view) = (!self.files.is_empty(), self.can_view());
        self.open_items(ui);
        ui.separator();
        self.item(ui, Action::Fit, can_view);
        self.item(ui, Action::Actual, can_view);
        ui.add_enabled_ui(can_view, |ui| {
            ui.menu_button("Rotate", |ui| {
                self.item(ui, Action::RotateLeft, can_view);
                self.item(ui, Action::RotateRight, can_view);
            });
        });
        self.item(ui, Action::Fullscreen, true);
        self.check_item_if(ui, Action::Slideshow, self.slideshow.is_some(), has);
        self.check_item(ui, Action::Info, self.prefs.show_info);
        ui.separator();
        self.file_items(ui);
        ui.separator();
        ui.menu_button("RAW", |ui| self.raw_menu(ui));
        // (the bars can be brought back with all of them hidden)
        ui.menu_button("Show Bars", |ui| {
            self.check_item(ui, Action::MenuBar, self.prefs.show_menu);
            self.check_item(ui, Action::Toolbar, self.prefs.show_toolbar);
            self.check_item(ui, Action::Gallery, self.prefs.show_gallery);
        });
        ui.separator();
        self.convert_items(ui);
        self.item(ui, Action::Settings, true);
        ui.separator();
        self.item(ui, Action::Trash, self.can_trash());
    }

    /// How camera RAWs are shown (the rest is in the settings).
    fn raw_menu(&mut self, ui: &mut egui::Ui) {
        self.check_item(ui, Action::RawHdr, self.prefs.raw_hdr);
        ui.separator();
        ui.add_enabled_ui(self.prefs.raw_mode() != RawMode::Preview, |ui| self.look_choice(ui));
        ui.separator();
        if ui.button("RAW Settings…").clicked() {
            self.open_settings(Page::Raw);
            ui.close();
        }
    }

    /// With nothing open: how to open something, under what went wrong if it did.
    fn start_screen(&mut self, ui: &mut egui::Ui, view: Rect) {
        let button = Vec2::new(150.0, 32.0);
        let gap = 12.0;
        // side by side, or one above the other in a narrow window
        let wide = view.width() >= 2.0 * button.x + 3.0 * gap;
        let cell = button.y + 28.0;
        let title = view.center() - Vec2::new(0.0, if wide { 60.0 } else { 90.0 });
        let font = egui::FontId::proportional(18.0);
        let heading = Rect::from_center_size(title, Vec2::new(view.width() - 2.0 * gap, 24.0));
        if let Some((path, problem)) = &self.problem {
            let text = egui::RichText::new(problem.text(path)).font(font.clone()).color(Color32::from_gray(240));
            ui.put(heading.translate(Vec2::new(0.0, -40.0)), egui::Label::new(text).truncate()).on_hover_text(path.display().to_string());
        }
        ui.put(heading, egui::Label::new(egui::RichText::new("Open a photo or folder").font(font).color(Color32::GRAY)).selectable(false));
        let top = title.y + 28.0;
        for (i, (text, action)) in [("Open File…", Action::Open), ("Open Folder…", Action::OpenFolder)].into_iter().enumerate() {
            let i = i as f32;
            let min = if wide {
                Pos2::new(view.center().x - button.x - gap / 2.0 + i * (button.x + gap), top)
            } else {
                Pos2::new(view.center().x - button.x / 2.0, top + i * cell)
            };
            let rect = Rect::from_min_size(min, button);
            if ui.put(rect, egui::Button::new(text).min_size(button)).clicked() {
                self.queued.push(action);
            }
            let below = rect.center_bottom() + Vec2::new(0.0, 5.0);
            ui.painter().text(below, Align2::CENTER_TOP, self.prefs.keys.text(action), egui::FontId::proportional(13.0), Color32::GRAY);
        }
    }

    /// Over the open photo: the folder that couldn't be opened instead.
    fn problem_notice(&mut self, ctx: &egui::Context, view: Rect) {
        if self.files.is_empty() {
            return; // (the start screen says it)
        }
        let Some((path, problem)) = &self.problem else { return };
        let (text, full) = (problem.text(path), path.display().to_string());
        let width = (view.width() - 40.0).clamp(80.0, 440.0);
        let mut close = false;
        let mut again = false;
        let area = egui::Area::new(egui::Id::new("problem")).order(egui::Order::Foreground);
        area.pivot(Align2::CENTER_TOP).fixed_pos(view.center_top() + Vec2::new(0.0, 12.0)).show(ctx, |ui| {
            egui::Frame::NONE.fill(OVERLAY_FILL).corner_radius(6.0).inner_margin(8.0).show(ui, |ui| {
                ui.set_width(width);
                let text = egui::RichText::new(text).color(Color32::from_gray(220));
                ui.add(egui::Label::new(text).truncate()).on_hover_text(full);
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    again = ui.button("Open Another Folder…").clicked();
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let x = ui.button("✖").on_hover_text("Close  (Esc)");
                        x.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, "Close"));
                        close = x.clicked();
                    });
                });
            });
        });
        if again {
            self.queued.push(Action::OpenFolder);
        }
        if close {
            self.problem = None;
        }
    }

    /// The hint, along the bottom of the view (under any window, and over the notices there).
    fn show_hint(&mut self, ui: &egui::Ui, view: Rect) {
        let Some((text, until)) = &self.hint else { return };
        let left = until - self.now;
        if left <= 0.0 {
            self.hint = None;
            return;
        }
        ui.ctx().request_repaint_after(std::time::Duration::from_secs_f64(left));
        let width = (view.width() - 40.0).max(80.0);
        let galley = ui.painter().layout(text.clone(), egui::FontId::proportional(13.0), Color32::from_gray(220), width);
        let notices = u8::from(self.undo.is_some()) + u8::from(self.converter.has_notice());
        let above = f32::from(notices) * NOTICE_HEIGHT;
        let pos = Pos2::new(view.center().x - galley.size().x / 2.0, view.max.y - 20.0 - above - galley.size().y);
        overlay_text(ui.painter(), pos, galley);
    }

    fn shortcuts_window(&mut self, ctx: &egui::Context) {
        let mut open = self.show_shortcuts;
        let wheel = match self.prefs.wheel {
            Wheel::Zoom => "Mouse wheel",
            Wheel::Browse => "Ctrl+Mouse wheel",
        };
        let screen = ctx.content_rect();
        let height = (screen.height() - 120.0).max(100.0);
        let gap = if screen.width() < 480.0 { 8.0 } else { 24.0 };
        let window = egui::Window::new("Keyboard Shortcuts").open(&mut open).collapsible(false).resizable(false);
        let window = window.pivot(Align2::CENTER_CENTER).default_pos(screen.center() + Vec2::new(0.0, 20.0)).constrain_to(screen);
        window.max_height(height).vscroll(true).show(ctx, |ui| {
            egui::Grid::new("keys").num_columns(2).spacing([gap, 4.0]).show(ui, |ui| {
                let mouse = [("Zoom", wheel), ("Fit / 100 %", "Double-click"), ("Pan", "Drag"), ("Menu bar, toolbar, gallery", "Right-click")];
                let keys = Action::ALL.into_iter().map(|a| (a.label().trim_end_matches('…'), self.prefs.keys.all_text(a)));
                let rows = keys.filter(|(_, keys)| !keys.is_empty()).chain([("Go back one step", "Esc".into())]);
                for (what, keys) in rows.chain(mouse.map(|(what, how)| (what, how.to_string()))) {
                    ui.label(what);
                    ui.label(egui::RichText::new(keys).monospace());
                    ui.end_row();
                }
            });
        });
        self.show_shortcuts = open;
    }

    /// The screen-size decode box: the monitor, in physical pixels (the window until the
    /// monitor is known; Wayland reports it a few frames in). Growing it re-decodes those (the
    /// smaller ones stay shown meanwhile).
    fn update_fit_box(&mut self, ctx: &egui::Context) {
        let ppp = ctx.pixels_per_point();
        let (monitor, window) = ctx.input(|i| (i.viewport().monitor_size, i.viewport_rect().size()));
        let size = monitor.unwrap_or(window).max(window) * ppp;
        let (w, h) = (size.x.round().max(1.0) as u32, size.y.round().max(1.0) as u32);
        match self.fit_box {
            Some((fw, fh)) if w <= fw && h <= fh => {}
            Some(_) => {
                log::debug!("screen-size decodes now {w}x{h}");
                self.fit_box = Some((w, h));
                self.loader.refresh(|k, _| k.level == Level::Fit);
            }
            // wait briefly for the monitor rather than decode everything twice
            None if monitor.is_none() && ctx.input(|i| i.time) < 0.3 => ctx.request_repaint_after(std::time::Duration::from_millis(20)),
            None => self.fit_box = Some((w, h)),
        }
    }

    /// The image's info in the window title ([`title`]).
    fn update_title(&mut self, ctx: &egui::Context) {
        let title = match self.files.get(self.index) {
            Some(path) => {
                let shown = self.shown.as_ref();
                let status = title::Status {
                    path,
                    index: self.index,
                    count: self.files.len(),
                    image: shown.map(|(img, _, _)| &**img),
                    frame: shown.map_or(0, |s| s.1),
                    zoom: shown.map(|s| s.2),
                    changed: self.rotation != 0,
                    raws_as_sdr: self.raws_as_sdr(),
                };
                title::text(&self.prefs.title_tags, &status)
            }
            None => title::APP_NAME.into(),
        };
        if title != self.title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.title = title;
        }
    }

    fn view(&mut self, ui: &mut egui::Ui) {
        let view = ui.max_rect();
        let resp = ui.allocate_rect(view, Sense::click_and_drag());
        self.photo(ui, view, &resp);
        // (once it is known what is shown)
        let label = match self.photo_status() {
            _ if self.files.is_empty() => "No photo open".into(),
            Some(status) => [Some(self.file_name().as_str()), Some(status), self.raw_status.map(|(text, _)| text)].into_iter().flatten().collect::<Vec<_>>().join(" · "),
            None if self.loader.error(self.index).is_some() => format!("{} · Can't be opened", self.file_name()),
            None => format!("{} · Loading", self.file_name()),
        };
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Image, true, &label));
    }

    /// The photo, or what there is instead, and what is done with it.
    fn photo(&mut self, ui: &mut egui::Ui, view: Rect, resp: &egui::Response) {
        resp.context_menu(|ui| {
            Self::menu_scroll(ui, |ui| self.photo_menu(ui));
        });
        let ppp = ui.ctx().pixels_per_point();

        if self.prefs.wheel == Wheel::Browse && resp.hovered() {
            self.browse_with_wheel(ui.ctx());
        }
        self.shown = None;
        self.raw_status = None;
        self.view_status = None;
        if self.files.is_empty() {
            self.request(false);
            self.start_screen(ui, view);
            return;
        }

        let fit_key = Key { index: self.index, level: Level::Fit };
        let full_key = Key { index: self.index, level: Level::Full };
        let fit = self.loader.get(fit_key);
        // an outdated full-resolution picture gives way to an up-to-date screen-size one
        let full = self.loader.get(full_key).filter(|_| !(self.loader.is_stale(full_key) && fit.is_some() && !self.loader.is_stale(fit_key)));
        // a RAW's embedded preview stands in while it develops
        let preview = if full.is_none() && fit.is_none() { self.loader.get(Key { index: self.index, level: Level::Preview }) } else { None };
        let Some((_, any)) = full.clone().or_else(|| fit.clone()).or_else(|| preview.clone()) else {
            self.request(false);
            let msg = match self.loader.error(self.index) {
                Some(e) => {
                    self.view_status = Some((true, true));
                    let keys = &self.prefs.keys;
                    let next = format!("Choose another photo, or {}", keys.with_key("open a file", Action::Open));
                    format!("Can't open {}:\n{e}\n\n{next}", self.file_name())
                }
                None => "Loading…".into(),
            };
            let width = (view.width() - 40.0).max(80.0);
            let mut job = egui::text::LayoutJob::simple(msg, egui::FontId::proportional(18.0), Color32::GRAY, width);
            job.halign = egui::Align::Center;
            let galley = ui.fonts_mut(|f| f.layout_job(job));
            // (centred text is placed by its middle)
            ui.painter().galley(view.center() - Vec2::new(0.0, galley.size().y / 2.0), galley, Color32::GRAY);
            self.last = None;
            return;
        };

        // geometry: physical pixels per source pixel, in the image as rotated
        let src0 = Vec2::new(any.source_width as f32, any.source_height as f32);
        let src = if self.rotation % 2 == 1 { Vec2::new(src0.y, src0.x) } else { src0 };
        let avail = view.size() * ppp;
        let fit_scale = (avail.x / src.x).min(avail.y / src.y).min(1.0);
        self.last = Some(Geometry { view, src, ppp, fit_scale });

        // input: wheel / pinch zoom about the cursor, drag to pan, double-click to fit
        // (Ctrl and the wheel is a pinch to egui)
        let (scroll, pinch, hover) = ui.ctx().input(|i| (i.smooth_scroll_delta().y, i.zoom_delta(), i.pointer.hover_pos()));
        if resp.hovered() {
            let scroll = if self.prefs.wheel == Wheel::Zoom { scroll } else { 0.0 };
            let factor = pinch * (scroll / 400.0).exp2();
            if (factor - 1.0).abs() > 1e-4 {
                self.zoom_by(factor, hover);
            }
        }
        let s = self.scale.unwrap_or(fit_scale);
        let size = src * s / ppp;
        if resp.dragged() {
            self.center -= resp.drag_delta() / size;
        }
        if resp.double_clicked() {
            if self.scale.is_some() {
                self.reset_view();
            } else {
                self.scale = Some(1.0);
                self.zoom_by(1.0, resp.interact_pointer_pos());
            }
        }

        // keep the image on screen: centred along an axis where it fits, edges pinned otherwise
        let s = self.scale.unwrap_or(fit_scale);
        let size = src * s / ppp;
        for (c, (sz, vw)) in [(&mut self.center.x, (size.x, view.width())), (&mut self.center.y, (size.y, view.height()))] {
            *c = if sz <= vw { 0.5 } else { c.clamp(vw / sz * 0.5, 1.0 - vw / sz * 0.5) };
        }
        let rect = Rect::from_min_size(view.center() - self.center * size, size);
        // snap to physical pixels so 1:1 is exactly 1:1
        let rect = Rect::from_min_size(((rect.min.to_vec2() * ppp).round() / ppp).to_pos2(), size);
        let visible = rect.intersect(view);

        // full resolution once the screen shows more pixels than the screen-size decode has
        let need_full = fit.as_ref().is_some_and(|(_, f)| (src0.x * s) > f.width as f32 * 1.01);
        self.request(need_full);

        let Some((id, img)) = full.clone().or_else(|| fit.clone()).or_else(|| preview.clone()) else { return };
        let frame = self.animation_frame(ui.ctx(), &img);
        self.shown = Some((img.clone(), frame, s));
        if img.format == "raw" {
            let failed = self.loader.error(self.index).is_some();
            self.raw_status = raw_status(img.raw_mode, self.raw_mode, self.prefs.raw_hdr, img.raw_preview, failed);
        }
        self.view_status = Some((preview.is_none() && !(need_full && full.is_none()), false));
        if visible.width() > 0.0 && visible.height() > 0.0 {
            let uv = [
                (visible.min.x - rect.min.x) / size.x,
                (visible.min.y - rect.min.y) / size.y,
                (visible.max.x - rect.min.x) / size.x,
                (visible.max.y - rect.min.y) / size.y,
            ];
            let shown = src0.x * s;
            let texels_per_px = img.width as f32 / shown;
            // (the picture is placed on whole pixels: as wide as its texture, each is one texel)
            let exact = (img.width as f32 - shown).abs() < 0.01;
            let sampling = Sampling::new(self.prefs.enlarge, self.prefs.shrink, texels_per_px, exact);
            let sampling = if self.is_moving(ui.ctx(), s, view.size()) { sampling.moving() } else { sampling };
            if let Some(p) = &self.presenter {
                let draw = Draw { key: id, image: &img, frame, uv, rotation: self.rotation, headroom: self.effective_headroom(), sampling, texels_per_px, as_sdr: self.raws_as_sdr() };
                p.paint(ui.painter(), visible, draw);
            }
        }

        let raw_status = self.raw_status.filter(|(_, progress)| !progress || self.prefs.show_raw_progress).map(|(text, _)| text);
        if self.prefs.show_info {
            let loading = match raw_status {
                Some(status) => format!("  ({status})"),
                None if need_full && full.is_none() => "  (loading full resolution…)".into(),
                None => String::new(),
            };
            self.info_overlay(ui, view, &img, frame, s, &loading);
        } else if let Some(status) = raw_status {
            let galley = ui.painter().layout_no_wrap(status.into(), egui::FontId::proportional(13.0), Color32::from_gray(220));
            let pos = egui::pos2(view.max.x - 12.0 - galley.size().x, view.min.y + 12.0);
            overlay_text(ui.painter(), pos, galley);
        }
    }

    /// Whether the photo, now at zoom `s`, is being moved, zoomed or resized (not: a new photo).
    fn is_moving(&mut self, ctx: &egui::Context, s: f32, view: Vec2) -> bool {
        let placed = (self.index, s, self.center, view);
        if placed != self.placed {
            self.moved_at = if placed.0 == self.placed.0 { self.now } else { f64::NEG_INFINITY };
            self.placed = placed;
        }
        let left = self.moved_at + SETTLE_SECONDS - self.now;
        if left > 0.0 {
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(left));
        }
        left > 0.0
    }

    /// The wheel moves through the photos (but for Ctrl, which zooms).
    fn browse_with_wheel(&mut self, ctx: &egui::Context) {
        let moves: Vec<(egui::MouseWheelUnit, f32)> = ctx.input(|i| {
            let wheel = |e: &egui::Event| match e {
                egui::Event::MouseWheel { unit, delta, modifiers, .. } if !modifiers.any() => Some((*unit, delta.y)),
                _ => None,
            };
            i.events.iter().filter_map(wheel).collect()
        });
        for (unit, dy) in moves {
            match self.wheel.feed(unit, dy, self.now) {
                0 => {}
                steps => self.go(steps),
            }
        }
    }

    /// The frame of `img` to show now (0 for a still), and a repaint for the next one.
    fn animation_frame(&mut self, ctx: &egui::Context, img: &crate::decode::HdrImage) -> usize {
        let Some(a) = &img.animation else { return 0 };
        let now = ctx.input(|i| i.time);
        if self.anim_start.0 != self.index {
            // a new image starts from its first frame (paused if the last one was)
            self.anim_start = (self.index, now);
            self.anim_paused = self.anim_paused.map(|_| now);
        }
        let (frame, wait) = a.frame_at(self.anim_paused.unwrap_or(now) - self.anim_start.1);
        if self.anim_paused.is_none() && wait.is_finite() {
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(wait.max(0.005)));
        }
        frame
    }

    fn file_name(&self) -> String {
        self.files.get(self.index).and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    }

    fn info_overlay(&self, ui: &egui::Ui, view: Rect, img: &crate::decode::HdrImage, frame: usize, scale: f32, loading: &str) {
        let mut lines = vec![format!("{}  ({}/{})", self.file_name(), self.index + 1, self.files.len())];
        let details = &img.file.details;
        let location = details.location.as_ref().filter(|_| self.prefs.show_location).map(|l| ("Location", l));
        let known: Vec<String> = details.lines.iter().map(|(name, text)| (*name, text)).chain(location).map(|(name, text)| format!("{name:<10}{text}")).collect();
        if !known.is_empty() {
            lines.push(String::new());
            lines.extend(known);
            lines.push(String::new());
        }
        lines.extend([
            format!(
                "{} × {}  {}  {}{}",
                img.source_width,
                img.source_height,
                // (Radiance files are ".hdr": "HDR" here would read as the dynamic range)
                if img.format == "hdr" { "Radiance".into() } else { img.format.to_uppercase() },
                if img.made_sdr(self.raws_as_sdr()) { "SDR (developed RAW)".into() } else { img.kind.label() },
                img.gain.as_ref().map_or(String::new(), |g| format!(", shown at {:.0} %", 100.0 * gainmap::weight(&g.meta, self.effective_headroom())))
            ),
            format!("peak {:.2}× SDR white   decoded {}×{} in {:.0} ms", if img.made_sdr(self.raws_as_sdr()) { img.peak.min(1.0) } else { img.peak }, img.width, img.height, img.decode_ms),
            format!(
                "zoom {:.0} %{}{}",
                scale * 100.0,
                loading,
                img.animation.as_ref().map_or(String::new(), |a| format!(
                    "   frame {}/{} ({:.1} s){}",
                    frame + 1,
                    a.frames.len(),
                    a.duration(),
                    if self.anim_paused.is_some() { ", paused" } else { "" }
                ))
            ),
            format!(
                "display: {}   headroom {:.2}× ({})",
                self.output().label(),
                self.headroom(),
                self.limits().source()
            ),
        ]);
        let text = lines.join("\n");
        let font = egui::FontId::monospace(13.0);
        let mut job = egui::text::LayoutJob::simple(text, font.clone(), Color32::from_gray(220), (view.width() - 40.0).max(80.0));
        // (as much of it as there is room for)
        let galley = ui.fonts_mut(|f| {
            job.wrap.max_rows = (((view.height() - 32.0) / f.row_height(&font)) as usize).max(1);
            f.layout_job(job)
        });
        let pos = view.min + Vec2::splat(12.0);
        overlay_text(ui.painter(), pos, galley);
    }
}

/// Which of `widths` (most important first) fit together in `available`: the rest are left out
/// from the first that doesn't.
fn fitting<const N: usize>(available: f32, widths: [f32; N]) -> [bool; N] {
    let mut used = 0.0;
    widths.map(|w| {
        used += w;
        used <= available
    })
}

/// Text at `pos` over the image, readable on any photo.
fn overlay_text(painter: &egui::Painter, pos: Pos2, galley: Arc<egui::Galley>) {
    let bg = Rect::from_min_size(pos, galley.size()).expand(8.0);
    painter.rect_filled(bg, 6.0, OVERLAY_FILL);
    painter.galley(pos, galley, Color32::WHITE);
}

/// The manual limit's slider, up to what the display can show; returns a limit the user picked.
fn headroom_slider(ui: &mut egui::Ui, limits: Limits) -> Option<f32> {
    // (a slider rounds its value as it is drawn: rounded already, that isn't taken for a change)
    let max = ((limits.max() * 100.0).floor() / 100.0).max(headroom::SOME);
    let shown = ((limits.value() * 100.0).floor() / 100.0).clamp(1.0, max);
    let mut picked = shown;
    let slider = egui::Slider::new(&mut picked, 1.0..=max).logarithmic(true).suffix("×").max_decimals(2);
    let changed = add_slider(ui, slider).changed();
    (changed && (picked - shown).abs() > 1e-3).then_some(picked)
}

/// A toolbar button; returns whether it was clicked.
fn tool_button(ui: &mut egui::Ui, keys: &Keymap, icon: Icon, action: Action, enabled: bool, on: bool) -> bool {
    let button = egui::Button::new("").selected(on).min_size(Vec2::splat(TOOL)).frame_when_inactive(on);
    let resp = ui.add_enabled(enabled, button);
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, enabled, on, action.label()));
    let color = ui.style().interact_selectable(&resp, on).text_color();
    icon.paint(ui.painter(), resp.rect, if enabled { color } else { ui.visuals().disable(color) });
    resp.on_hover_text(keys.with_key(action.label(), action)).clicked()
}

/// The groups of toolbar buttons (`sizes`: buttons in each) that go in each row of `available` width.
fn toolbar_rows(available: f32, sizes: &[usize]) -> Vec<std::ops::Range<usize>> {
    let mut rows = Vec::new();
    let (mut start, mut used) = (0, 0.0);
    for (i, &n) in sizes.iter().enumerate() {
        let group = n as f32 * (TOOL + TOOL_GAP) - TOOL_GAP;
        let with = used + 2.0 * TOOL_GAP + TOOL_SEPARATOR + group;
        if i > start && with > available {
            rows.push(start..i);
            (start, used) = (i, group);
        } else {
            used = if i == start { group } else { with };
        }
    }
    rows.push(start..sizes.len());
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::RawLook;

    /// The whole app without a window, worked by its accessible names.
    struct Ui {
        ctx: egui::Context,
        app: App,
        time: f64,
        /// Accessible name (or text) and where it is, of everything in the last frame.
        nodes: Vec<(String, Rect)>,
        closed: bool,
        /// The app kept itself from being closed.
        stayed: bool,
        fullscreen: bool,
        /// What was put on the clipboard.
        copied: Vec<egui::OutputCommand>,
        /// The window's title.
        title: String,
        /// The window's size, what the last frame drew, and the textures made for all so far.
        size: Vec2,
        drawn: Vec<egui::epaint::ClippedShape>,
        textures: Vec<egui::TexturesDelta>,
    }

    impl Ui {
        fn new(reported: f32) -> Ui {
            let ctx = egui::Context::default();
            ctx.enable_accesskit();
            let mut app = App::new(&eframe::CreationContext::_new_kittest(ctx.clone()), None, Settings::default());
            // (not this computer's display, nor its environment's overrides)
            app.probe = headroom::Probe::fixed(reported);
            app.presenter = Some(Presenter::test_hdr());
            app.slideshow = None;
            app.show_perf = false;
            let mut ui = Ui { ctx, app, time: 0.0, nodes: vec![], closed: false, stayed: false, fullscreen: false, copied: vec![], title: String::new(), size: Vec2::new(1000.0, 700.0), drawn: vec![], textures: vec![] };
            ui.frames(vec![]);
            ui
        }

        /// A frame with `events`, then some for it all to settle.
        fn frames(&mut self, events: Vec<egui::Event>) {
            self.frames_closing(events, false);
        }

        /// As [`Ui::frames`]; `close`: the window's close button was pressed.
        fn frames_closing(&mut self, events: Vec<egui::Event>, mut close: bool) {
            for events in [events, vec![], vec![], vec![]] {
                self.time += 0.1;
                let screen_rect = Some(Rect::from_min_size(Pos2::ZERO, self.size));
                let mut input = egui::RawInput { screen_rect, time: Some(self.time), events, ..Default::default() };
                input.viewports.entry(egui::ViewportId::ROOT).or_default().fullscreen = Some(self.fullscreen);
                if std::mem::take(&mut close) {
                    input.viewports.entry(egui::ViewportId::ROOT).or_default().events.push(egui::ViewportEvent::Close);
                }
                let mut frame = eframe::Frame::_new_kittest();
                let out = self.ctx.run_ui(input, |ui| eframe::App::ui(&mut self.app, ui, &mut frame));
                self.stayed |= out.viewport_output.values().flat_map(|v| &v.commands).any(|c| *c == egui::ViewportCommand::CancelClose);
                self.closed |= out.viewport_output.values().flat_map(|v| &v.commands).any(|c| *c == egui::ViewportCommand::Close);
                self.copied.extend(out.platform_output.commands);
                for c in out.viewport_output.into_values().flat_map(|v| v.commands) {
                    if let egui::ViewportCommand::Title(title) = c {
                        self.title = title;
                    }
                }
                self.drawn = out.shapes;
                self.textures.push(out.textures_delta);
                if let Some(update) = out.platform_output.accesskit_update {
                    let name = |n: &egui::accesskit::Node| n.label().or(n.value()).map(str::to_string);
                    let rect = |n: &egui::accesskit::Node| {
                        n.bounds().map_or(Rect::NOTHING, |b| Rect::from_min_max(Pos2::new(b.x0 as f32, b.y0 as f32), Pos2::new(b.x1 as f32, b.y1 as f32)))
                    };
                    self.nodes = update.nodes.iter().filter_map(|(_, n)| Some((name(n)?, rect(n)))).collect();
                }
            }
        }

        /// What is called `name`, else something with it in its name: the smallest (a window is
        /// called what its button may be). (Nodes come in no order.)
        fn find(&self, name: &str) -> Option<Rect> {
            let matches = self.nodes.iter().filter(|(n, _)| n.contains(name));
            matches.min_by(|(a, r), (b, s)| (a != name).cmp(&(b != name)).then(r.area().total_cmp(&s.area()))).map(|(_, r)| *r)
        }

        fn click_at(&mut self, pos: Pos2, button: egui::PointerButton) {
            let press = |pressed| egui::Event::PointerButton { pos, button, pressed, modifiers: Default::default() };
            self.frames(vec![egui::Event::PointerMoved(pos)]);
            self.frames(vec![press(true)]);
            self.frames(vec![press(false)]);
        }

        fn click(&mut self, name: &str) {
            let rect = self.find(name).unwrap_or_else(|| panic!("no {name:?} in {:?}", self.nodes));
            self.click_at(rect.center(), egui::PointerButton::Primary);
        }

        fn key(&mut self, key: K) {
            self.press(key, egui::Modifiers::NONE);
        }

        fn right_click(&mut self) {
            self.click_at(self.app.last.as_ref().map_or(self.size.to_pos2() / 2.0, |g| g.view.center()) - Vec2::new(120.0, 180.0), egui::PointerButton::Secondary);
        }

        /// Frames until `done`.
        fn until(&mut self, what: &str, done: impl Fn(&App) -> bool) {
            for _ in 0..1000 {
                self.frames(vec![]);
                if done(&self.app) {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            panic!("{what}: {:?}", self.nodes);
        }

        fn hint(&self) -> &str {
            self.app.hint.as_ref().map_or("", |(text, _)| text)
        }

        /// Press Tab until what is called `name` has the focus.
        fn tab_to(&mut self, name: &str) {
            for _ in 0..80 {
                self.key(K::Tab);
                let focused = self.ctx.memory(|m| m.focused()).and_then(|id| self.ctx.read_response(id));
                if focused.is_some_and(|r| self.find(name).is_some_and(|n| n.center().distance(r.rect.center()) < 2.0)) {
                    return;
                }
            }
            panic!("Tab doesn't get to {name:?}: {:?}", self.nodes);
        }

        /// Scroll what is under `pos` to its end.
        fn scroll_to_end(&mut self, pos: Pos2) {
            let delta = Vec2::new(0.0, -5000.0);
            let wheel = egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta, phase: egui::TouchPhase::Move, modifiers: Default::default() };
            self.frames(vec![egui::Event::PointerMoved(pos), wheel]);
            for _ in 0..5 {
                self.frames(vec![]);
            }
        }

        /// Wait until the photo is shown, or can't be.
        fn load(&mut self) {
            for _ in 0..500 {
                self.frames(vec![]);
                if self.app.view_status.is_some_and(|(complete, _)| complete) {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            panic!("not loaded: {:?}", self.nodes);
        }

        /// (Pressed again without being let go, a key would be a repeat.)
        fn press(&mut self, key: K, modifiers: egui::Modifiers) {
            let event = |pressed| egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers };
            self.frames(vec![event(true)]);
            self.frames(vec![event(false)]);
        }
    }

    /// Draw the last frame (but for the photo) and write it as `path`.
    fn save_picture(ui: &Ui, path: &std::path::Path) {
        use egui_wgpu::wgpu;
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let adapter = pollster::block_on(instance.request_adapter(&Default::default())).expect("a GPU");
        let (device, queue) = pollster::block_on(adapter.request_device(&Default::default())).unwrap();
        let format = wgpu::TextureFormat::Rgba8Unorm;
        let mut renderer = egui_wgpu::Renderer::new(&device, format, Default::default());
        for (id, deltas) in ui.textures.iter().flat_map(|t| &t.set) {
            for delta in deltas {
                renderer.update_texture(&device, &queue, *id, delta);
            }
        }
        let (w, h) = (ui.size.x as u32, ui.size.y as u32);
        let screen = egui_wgpu::ScreenDescriptor { size_in_pixels: [w, h], pixels_per_point: 1.0 };
        let jobs = ui.ctx.tessellate(ui.drawn.clone(), 1.0);
        let size = wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 };
        let target = device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let row = (w * 4).next_multiple_of(256);
        let usage = wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ;
        let buffer = device.create_buffer(&wgpu::BufferDescriptor { label: None, size: u64::from(row * h), usage, mapped_at_creation: false });
        let mut enc = device.create_command_encoder(&Default::default());
        renderer.update_buffers(&device, &queue, &mut enc, &jobs, &screen);
        {
            let view = target.create_view(&Default::default());
            let ops = wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store };
            let pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(wgpu::RenderPassColorAttachment { view: &view, depth_slice: None, resolve_target: None, ops })],
                ..Default::default()
            });
            renderer.render(&mut pass.forget_lifetime(), &jobs, &screen);
        }
        let layout = wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: None };
        enc.copy_texture_to_buffer(target.as_image_copy(), wgpu::TexelCopyBufferInfo { buffer: &buffer, layout }, size);
        queue.submit([enc.finish()]);
        buffer.slice(..).map_async(wgpu::MapMode::Read, |_| {});
        device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        let data = buffer.slice(..).get_mapped_range().unwrap().to_vec();
        let px: Vec<u8> = data.chunks(row as usize).flat_map(|r| &r[..w as usize * 4]).copied().collect();
        let img = lightcraft_codecs::encode::EncodeImage::new(w, h, 4, lightcraft_codecs::encode::Samples::U8(&px));
        std::fs::write(path, lightcraft_codecs::encode::encode_png(&img, &Default::default()).unwrap()).unwrap();
    }

    /// `HDRVIEW_SHOTS=<folder>`: pictures of the windows, menus and messages, wide and narrow.
    #[test]
    #[ignore]
    fn pictures() {
        let Some(out) = std::env::var_os("HDRVIEW_SHOTS").map(PathBuf::from) else { return };
        let photos = TestDir::new("pictures", &["broken.png"]);
        let empty = TestDir::new("Receipts", &[]);
        for name in ["beach.png", "a-photo-with-quite-a-long-name.png", "city.png"] {
            write_photo(&photos.0.join(name), 64);
        }
        // (the first one, with how it was taken)
        let meta = lightcraft_meta::Metadata {
            make: Some("NIKON CORPORATION".into()),
            model: Some("NIKON Z 6".into()),
            lens_model: Some("NIKKOR Z 24-70mm f/4 S".into()),
            exposure_time: Some(1.0 / 250.0),
            f_number: Some(8.0),
            iso: Some(100),
            focal_length: Some(35.0),
            gps: Some(lightcraft_meta::Gps { latitude: 48.85837, longitude: 2.29448, altitude: None }),
            ..Default::default()
        };
        let (exif, px) = (lightcraft_meta::write_exif(&meta), [90u8; 64 * 64 * 3]);
        let em = lightcraft_codecs::encode::EncodeMeta { exif: Some(&exif), ..Default::default() };
        let img = lightcraft_codecs::encode::EncodeImage::new(64, 64, 3, lightcraft_codecs::encode::Samples::U8(&px));
        std::fs::write(photos.0.join("a-photo-with-quite-a-long-name.png"), lightcraft_codecs::encode::encode_png(&img, &em).unwrap()).unwrap();
        for (width, size) in [("wide", Vec2::new(1000.0, 700.0)), ("narrow", Vec2::new(360.0, 640.0))] {
            let mut ui = Ui::new(3.04);
            ui.size = size;
            ui.app.prefs.manual_headroom = Some(4.0);
            ui.app.open(&photos.0);
            ui.frames(vec![]);
            std::thread::sleep(std::time::Duration::from_millis(300)); // (thumbnails)
            ui.frames(vec![]);
            let save = |ui: &Ui, name: &str| save_picture(ui, &out.join(format!("{width}-{name}.png")));
            for page in Page::ALL {
                ui.app.open_settings(page);
                ui.time += 1.0;
                ui.frames(vec![]);
                save(&ui, &format!("settings-{page:?}"));
            }
            ui.app.recording = Some(Recording::new(Action::Open, None));
            ui.key(K::M);
            ui.time += 1.0;
            ui.frames(vec![]);
            save(&ui, "shortcut-taken");
            ui.app.recording = None;
            ui.app.key_search = "next".into();
            ui.frames(vec![]);
            save(&ui, "shortcut-search");
            ui.app.open_settings(Page::Keys);
            ui.app.prefs.loop_folder = false;
            ui.app.open_settings(Page::General);
            ui.time += 1.0;
            ui.frames(vec![]);
            ui.app.reset("General", |s| s.loop_folder = true);
            ui.frames(vec![]);
            save(&ui, "undo");
            ui.app.undo = None;
            ui.app.close_settings();
            ui.press(K::E, egui::Modifiers::CTRL);
            save(&ui, "convert");
            let convert = if ui.find("Convert 4").is_some() { "Convert 4" } else { "Convert" };
            ui.app.converter.open = true;
            ui.click("All 4 photos");
            save(&ui, "convert-folder");
            ui.click(if convert == "Convert" { "Convert 4" } else { convert });
            wait(&mut ui);
            save(&ui, "converted");
            ui.app.converter.open = false;
            ui.app.converter.unsee();
            ui.app.set_hint("A hint, above the notice");
            ui.frames(vec![]);
            save(&ui, "converted-notice");
            ui.app.converter.job = None;
            ui.key(K::F8);
            save(&ui, "performance");
            (ui.size, ui.app.hint) = (Vec2::new(size.x, 300.0), None);
            ui.frames(vec![]);
            save(&ui, "performance-small");
            ui.size = size;
            ui.key(K::F8);
            (ui.app.probe, ui.app.prefs.manual_headroom) = (headroom::Probe::fixed(1.0), None);
            ui.app.open_settings(Page::Display);
            ui.frames(vec![]);
            save(&ui, "no-headroom");
            ui.app.close_settings();
            ui.app.go_to(ui.app.files.iter().position(|f| f.ends_with("broken.png")).unwrap());
            ui.load();
            save(&ui, "broken");
            for menu in ["File", "View", "RAW"] {
                ui.click(menu);
                save(&ui, &format!("menu-{menu}"));
                ui.key(K::Escape);
            }
            ui.app.go_to(0);
            ui.load();
            ui.right_click();
            save(&ui, "right-click");
            ui.click("Copy");
            save(&ui, "right-click-copy");
            ui.key(K::Escape);
            ui.key(K::Escape);
            ui.key(K::Delete);
            save(&ui, "trash");
            ui.key(K::Escape);
            ui.key(K::I);
            save(&ui, "info");
            ui.key(K::I);
            ui.key(K::T);
            save(&ui, "hint");
            ui.app.open(&empty.0);
            ui.frames(vec![]);
            save(&ui, "folder-message");
            ui.key(K::Escape);
            ui.key(K::F1);
            save(&ui, "shortcuts");
        }
    }

    /// A folder for one test, gone with it.
    struct TestDir(PathBuf);

    impl TestDir {
        fn new(name: &str, files: &[&str]) -> TestDir {
            let dir = std::env::temp_dir().join(format!("hdrview-ui-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            for f in files {
                std::fs::write(dir.join(f), "").unwrap();
            }
            TestDir(dir)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn ui_controls_have_accessible_names() {
        let photos = TestDir::new("names", &["one.png", "two.png"]);
        let mut ui = Ui::new(3.0);
        for name in ["No photo open", "Open File…", "Open Folder…", "Previous", "Rotate Left", "Fit to Window", "Image Info", "Slideshow", "Full Screen", "View", "RAW"] {
            assert!(ui.find(name).is_some(), "no {name:?} in {:?}", ui.nodes);
        }
        ui.app.open(&photos.0);
        ui.frames(vec![]);
        assert!(ui.find("one.png").is_some() && ui.find("two.png").is_some(), "{:?}", ui.nodes);
    }

    #[test]
    fn ui_folder_problem_keeps_the_photos_open() {
        let photos = TestDir::new("photos", &["one.png", "two.png", "three.png"]);
        let empty = TestDir::new("empty", &[]);
        let mut ui = Ui::new(3.0);
        ui.app.open(&empty.0);
        ui.frames(vec![]);
        assert!(ui.find("No supported photos in").is_some() && ui.find("Open a photo or folder").is_some(), "{:?}", ui.nodes);
        ui.app.open(&photos.0);
        ui.frames(vec![]);
        assert!(ui.find("No supported photos in").is_none(), "opening something clears it");
        ui.app.go_to(1);
        (ui.app.scale, ui.app.rotation) = (Some(2.0), 1);
        ui.app.open(&empty.0);
        ui.frames(vec![]);
        assert!(ui.find("No supported photos in").is_some() && ui.find("Open Another Folder…").is_some(), "{:?}", ui.nodes);
        assert_eq!((ui.app.files.len(), ui.app.index, ui.app.scale, ui.app.rotation), (3, 1, Some(2.0), 1));
        ui.click("Close");
        assert!(ui.app.problem.is_none() && !ui.closed);
        ui.app.open(&empty.0);
        ui.key(K::Escape);
        assert!(ui.app.problem.is_none() && !ui.closed, "Esc closes the message first");
        ui.key(K::Escape);
        assert!(ui.closed, "then, with nothing left, the app");
    }

    #[test]
    fn ui_settings_keep_a_limit_above_the_display() {
        let mut ui = Ui::new(3.0434);
        ui.app.prefs.manual_headroom = Some(4.0);
        ui.app.prefs.keys.headroom = true;
        ui.frames(vec![]);
        assert!(ui.find("Display: HDR 3.0× · Manual limit: 4.0×").is_some(), "{:?}", ui.nodes);
        ui.app.open_settings(Page::Display);
        ui.frames(vec![]);
        assert!(ui.find("Display can show: 3.0× SDR white").is_some(), "{:?}", ui.nodes);
        assert!(ui.find("Using 3.0×").is_some(), "{:?}", ui.nodes);
        ui.key(K::H);
        assert_eq!((ui.app.prefs.manual_headroom, ui.app.headroom()), (Some(4.0), 3.0434));
        ui.key(K::Escape);
        assert!(ui.find("Display can show").is_none() && !ui.closed, "Esc only closes the window");
        ui.key(K::A);
        ui.key(K::H);
        assert_eq!(ui.app.prefs.manual_headroom, None, "automatic is already all the display can show");
        ui.app.probe = headroom::Probe::fixed(1.0);
        ui.app.prefs.manual_headroom = Some(4.0);
        ui.app.open_settings(Page::Display);
        ui.frames(vec![]);
        assert!(ui.find("No HDR headroom: highlights can't go above SDR white").is_some(), "{:?}", ui.nodes);
        assert_eq!((ui.app.prefs.manual_headroom, ui.app.headroom()), (Some(4.0), 1.0));
    }

    #[test]
    fn ui_headroom_is_automatic_and_tucked_away() {
        let mut ui = Ui::new(3.0);
        ui.key(K::H);
        assert_eq!(ui.app.prefs.manual_headroom, None, "the H keys are off");
        ui.app.open_settings(Page::Display);
        ui.frames(vec![]);
        assert!(ui.find("Automatic: 3.0×").is_some() && ui.find("Manual limit").is_none(), "{:?}", ui.nodes);
        ui.click("Advanced");
        ui.frames(vec![]);
        assert!(ui.find("Manual limit").is_some(), "{:?}", ui.nodes);
        assert_eq!(ui.app.prefs.manual_headroom, None, "looking changes nothing");
    }

    #[test]
    fn ui_settings_open_from_everywhere_and_every_page_shows() {
        let mut ui = Ui::new(3.0);
        ui.press(K::Comma, egui::Modifiers::CTRL);
        assert_eq!(ui.app.page, Some(Page::General));
        for (page, text) in [
            (Page::General, "Slideshow"),
            (Page::Display, "Automatic: 3.0×"),
            (Page::Scaling, "Enlarging"),
            (Page::Raw, "When HDR is off"),
            (Page::Gallery, "Thumbnail size"),
            (Page::Convert, "Include the location"),
            (Page::Keys, "Mouse wheel"),
        ] {
            ui.click(page.label());
            assert_eq!(ui.app.page, Some(page));
            let reset = if page == Page::Keys { "Reset mouse and keys" } else { "Reset this page" };
            assert!(ui.find(text).is_some() && ui.find(reset).is_some(), "{page:?}: {:?}", ui.nodes);
            assert!(!ui.nodes.iter().any(|(n, _)| n.to_lowercase().contains(concat!("image", "glass"))));
        }
        ui.press(K::Comma, egui::Modifiers::CTRL);
        assert_eq!(ui.app.page, None);
        ui.click("File");
        ui.click("Settings…");
        assert_eq!(ui.app.page, Some(Page::General));
        ui.key(K::Escape);
        ui.click("RAW");
        ui.click("RAW Settings…");
        assert_eq!(ui.app.page, Some(Page::Raw));
        ui.key(K::Escape);
        ui.app.prefs.show_menu = false;
        ui.frames(vec![]);
        ui.click_at(Pos2::new(500.0, 600.0), egui::PointerButton::Secondary);
        ui.click("Settings…");
        assert_eq!(ui.app.page, Some(Page::General));
        assert!(!ui.closed);
    }

    #[test]
    fn ui_resetting_a_page_leaves_the_others() {
        let mut ui = Ui::new(3.0);
        ui.app.prefs.loop_folder = false;
        ui.app.prefs.esc_quits = false;
        ui.app.open_settings(Page::General);
        ui.frames(vec![]);
        ui.scroll_to_end(ui.size.to_pos2() / 2.0);
        ui.click("Reset this page");
        assert!(ui.app.prefs.loop_folder && !ui.app.prefs.esc_quits);
    }

    #[test]
    fn ui_shortcuts_can_be_changed() {
        let mut ui = Ui::new(3.0);
        ui.app.open_settings(Page::Keys);
        ui.app.recording = Some(Recording::new(Action::Info, None));
        // a free key is taken at once, and does nothing else
        ui.press(K::N, egui::Modifiers::CTRL);
        assert!(ui.app.recording.is_none());
        assert_eq!(ui.app.prefs.keys.all_text(Action::Info), "I  Ctrl+N");
        // another action's only when told to
        ui.app.recording = Some(Recording::new(Action::Info, None));
        ui.key(K::M);
        ui.time += 1.0; // (it scrolls into view)
        ui.frames(vec![]);
        assert!(ui.app.prefs.show_menu, "recording isn't a shortcut");
        assert_eq!(ui.app.prefs.keys.text(Action::MenuBar), "M");
        assert!(ui.find("M is used for Menu Bar").is_some(), "{:?}", ui.nodes);
        ui.click("Use it here");
        assert_eq!((ui.app.prefs.keys.text(Action::MenuBar), ui.app.prefs.keys.all_text(Action::Info)), (String::new(), "I  Ctrl+N  M".into()));
        // Esc only stops recording
        ui.app.recording = Some(Recording::new(Action::Info, None));
        ui.key(K::Escape);
        assert!(ui.app.recording.is_none() && ui.app.page.is_some() && !ui.closed);
        // and Ctrl+C, which comes as a copy, is refused
        ui.app.recording = Some(Recording::new(Action::Info, None));
        ui.frames(vec![egui::Event::Copy]);
        assert!(ui.find("Copy, cut and paste keys can't be used").is_some(), "{:?}", ui.nodes);
    }

    #[test]
    fn ui_esc_first_only_leaves_the_control() {
        let photos = TestDir::new("focus", &["a.png", "b.png", "c.png"]);
        let mut ui = Ui::new(3.0);
        ui.app.open(&photos.0);
        ui.frames(vec![]);
        ui.key(K::Tab);
        assert!(ui.ctx.memory(|m| m.focused()).is_some(), "Tab focuses a control");
        ui.key(K::Escape);
        assert!(ui.ctx.memory(|m| m.focused()).is_none() && !ui.closed, "Esc leaves it, and doesn't quit");
        ui.key(K::Escape);
        assert!(ui.closed, "the next one does");
    }

    #[test]
    fn ui_focus_leaves_the_arrows_to_the_photos() {
        let photos = TestDir::new("arrows", &["a.png", "b.png", "c.png"]);
        let mut ui = Ui::new(3.0);
        ui.app.open(&photos.0);
        ui.frames(vec![]);
        ui.tab_to("Image Info");
        let focused = ui.ctx.memory(|m| m.focused());
        let info = ui.app.prefs.show_info;
        ui.key(K::ArrowRight);
        assert_eq!((ui.app.index, ui.ctx.memory(|m| m.focused())), (1, focused), "it changes the photo, not the focus");
        ui.key(K::Space);
        assert!(ui.app.index == 1 && ui.app.prefs.show_info != info, "Space presses the button, and only that");
        ui.key(K::Enter);
        assert!(ui.app.index == 1 && ui.app.prefs.show_info == info);
        ui.key(K::T);
        assert!(!ui.app.prefs.show_toolbar, "other shortcuts work");
        // the focused button is gone: nothing is left for Esc to leave
        ui.key(K::Escape);
        assert!(ui.closed);
    }

    #[test]
    fn ui_sliders_text_and_menus_keep_their_keys() {
        let photos = TestDir::new("keep-keys", &["a.png", "b.png", "c.png"]);
        let mut ui = Ui::new(3.0);
        ui.app.open(&photos.0);
        ui.app.open_settings(Page::General);
        ui.frames(vec![]);
        let seconds = ui.app.prefs.slideshow_seconds;
        for _ in 0..80 {
            ui.key(K::Tab);
            if ui.app.focus == Focus::Slider {
                break;
            }
        }
        assert_eq!(ui.app.focus, Focus::Slider);
        ui.key(K::ArrowRight);
        assert!(ui.app.prefs.slideshow_seconds > seconds && ui.app.index == 0, "{}", ui.app.prefs.slideshow_seconds);
        // its number is typed into
        ui.key(K::Tab);
        assert_eq!(ui.app.focus, Focus::Typing);
        ui.key(K::ArrowRight);
        ui.key(K::T);
        assert!(ui.app.index == 0 && ui.app.prefs.show_toolbar);
        ui.key(K::Escape);
        assert!(ui.app.page.is_some() && ui.app.focus == Focus::None, "Esc only leaves it");
        // and so is the search
        ui.click(Page::Keys.label());
        ui.click("Search commands or keys");
        assert_eq!(ui.app.focus, Focus::Typing);
        ui.key(K::T);
        assert!(ui.app.prefs.show_toolbar);
        ui.key(K::Escape);
        assert!(ui.app.page.is_some());
        ui.key(K::Escape);
        assert!(ui.app.page.is_none() && !ui.closed);
        // the arrows move through an open menu
        ui.tab_to("View");
        ui.key(K::Enter);
        assert!(egui::Popup::is_any_open(&ui.ctx));
        let focused = ui.ctx.memory(|m| m.focused());
        ui.key(K::ArrowDown);
        ui.key(K::ArrowRight);
        assert!(ui.app.index == 0 && ui.ctx.memory(|m| m.focused()) != focused, "{:?}", ui.app.focus);
        ui.key(K::Escape);
        assert!(!egui::Popup::is_any_open(&ui.ctx) && !ui.closed);
    }

    #[test]
    fn ui_every_reset_can_be_undone() {
        let custom = || {
            let mut s = Settings { slideshow_seconds: 9.0, loop_folder: false, manual_headroom: Some(2.0), esc_quits: false, thumb_size: 200.0, quick_location: true, show_location: false, show_raw_progress: false, ..Settings::default() };
            (s.show_file_status, s.show_photo_status, s.show_display_status, s.quick.quality) = (false, false, false, 50);
            (s.enlarge, s.raw_look, s.title_tags) = (crate::settings::Enlarge::Pixels, RawLook::CAMERA, vec![]);
            s.keys.assign(Action::Info, None, crate::keys::Chord::new(K::J, egui::Modifiers::CTRL).unwrap());
            s.keys.remove(Action::Open, 0);
            s.keys.headroom = true;
            s
        };
        let pages = [Page::General, Page::Display, Page::Scaling, Page::Raw, Page::Gallery, Page::Convert].map(|p| (p, "Reset this page"));
        let others = [(Page::Keys, "Reset mouse and keys"), (Page::Keys, "Reset all shortcuts"), (Page::Keys, "Reset the keys for Image Info"), (Page::Gallery, "Reset to defaults")];
        for (page, button) in pages.into_iter().chain(others) {
            for how in ["button", "shortcut", "closed", "keyboard"] {
                let mut ui = Ui::new(3.0);
                ui.size = Vec2::new(1000.0, 1800.0);
                ui.app.prefs = custom();
                ui.app.open_settings(page);
                ui.frames(vec![]);
                if page == Page::Keys {
                    ui.app.key_search = "image info".into(); // (all of it in view)
                    ui.frames(vec![]);
                }
                if !["Reset all shortcuts", "Reset the keys for Image Info"].contains(&button) {
                    ui.scroll_to_end(ui.size.to_pos2() / 2.0);
                }
                ui.click(button);
                assert!(ui.app.prefs != custom() && ui.app.saved == ui.app.prefs, "{page:?} {button}: reset, and saved");
                assert!(ui.find(" reset").is_some(), "{page:?} {button}: {:?}", ui.nodes);
                match how {
                    "shortcut" => ui.press(K::Z, egui::Modifiers::CTRL),
                    "keyboard" => {
                        ui.tab_to("Undo  (Ctrl+Z)");
                        ui.key(K::Enter);
                    }
                    _ => {
                        if how == "closed" {
                            ui.app.close_settings();
                            ui.frames(vec![]);
                        }
                        ui.click("Undo  (Ctrl+Z)");
                    }
                }
                assert!(ui.app.prefs == custom() && ui.app.saved == custom(), "{page:?} {button} {how}");
                assert!(ui.app.undo.is_none());
            }
        }
    }

    #[test]
    fn ui_undo_goes_after_a_while_or_another_change() {
        let mut ui = Ui::new(3.0);
        ui.app.open_settings(Page::General);
        ui.app.prefs.loop_folder = false;
        ui.frames(vec![]);
        ui.scroll_to_end(ui.size.to_pos2() / 2.0);
        ui.click("Reset this page");
        assert!(ui.app.undo.is_some() && ui.app.prefs.loop_folder);
        ui.click_at(Pos2::new(10.0, 600.0), egui::PointerButton::Primary);
        ui.time += 11.0;
        ui.frames(vec![]);
        ui.press(K::Z, egui::Modifiers::CTRL);
        assert!(ui.app.undo.is_none() && ui.app.prefs.loop_folder && ui.find("General reset").is_none());
        ui.app.prefs.loop_folder = false;
        ui.frames(vec![]);
        ui.scroll_to_end(ui.size.to_pos2() / 2.0);
        ui.click("Reset this page");
        ui.key(K::T);
        ui.press(K::Z, egui::Modifiers::CTRL);
        assert!(ui.app.prefs.loop_folder && !ui.app.prefs.show_toolbar, "the later change is kept");
        ui.scroll_to_end(ui.size.to_pos2() / 2.0);
        ui.click("Reset this page");
        assert!(ui.app.undo.is_none(), "nothing was reset");
    }

    #[test]
    fn ui_all_shortcuts_reset_leaves_the_mouse() {
        let mut ui = Ui::new(3.0);
        (ui.app.prefs.wheel, ui.app.prefs.esc_quits, ui.app.prefs.keys.headroom) = (Wheel::Browse, false, true);
        ui.app.prefs.keys.remove(Action::Open, 0);
        ui.app.open_settings(Page::Keys);
        ui.frames(vec![]);
        ui.click("Reset all shortcuts");
        let s = &ui.app.prefs;
        assert!(s.keys.is_default(Action::Open) && s.wheel == Wheel::Browse && !s.esc_quits && s.keys.headroom);
    }

    #[test]
    fn ui_shortcuts_are_grouped_and_searched() {
        for size in [Vec2::new(1000.0, 1800.0), Vec2::new(360.0, 640.0)] {
            let mut ui = Ui::new(3.0);
            ui.size = size;
            ui.app.open_settings(Page::Keys);
            ui.frames(vec![]);
            for (group, _) in crate::keys::GROUPS {
                assert!(ui.find(group).is_some(), "{group}: {:?}", ui.nodes);
            }
            ui.click("Search commands or keys");
            ui.frames(vec![egui::Event::Text("NEXT".into())]);
            assert!(ui.find("Add a key for Next").is_some() && ui.find("Add a key for Previous").is_none(), "{:?}", ui.nodes);
            // keys on every line start at the same place, and the buttons are big enough
            let keys = |start: &str| -> Vec<Rect> { ui.nodes.iter().filter(|(n, _)| n.starts_with(start) && n.ends_with(" Next")).map(|(_, r)| *r).collect() };
            let (changes, removes) = (keys("Change "), keys("Remove "));
            assert!(changes.len() > 1 && changes.len() == removes.len());
            let left = changes.iter().map(|r| r.min.x).fold(f32::INFINITY, f32::min);
            let top = changes.iter().map(|r| r.min.y).fold(f32::INFINITY, f32::min);
            assert!(changes.iter().any(|r| r.min.y == top && (r.min.x - left).abs() < 1.0));
            for r in removes.iter().chain(&keys("Add a key for")) {
                assert!(r.width() >= 24.0 && r.height() >= 24.0 && r.max.x <= ui.size.x && r.min.x >= left, "{r:?}");
            }
            ui.app.key_search = "nothing like it".into();
            ui.frames(vec![]);
            assert!(ui.find("No commands or keys match").is_some());
        }
    }

    #[test]
    fn ui_only_offers_what_works() {
        let photos = TestDir::new("offers", &["z-broken.png"]);
        write_photo(&photos.0.join("a.png"), 32);
        let mut ui = Ui::new(3.0);
        assert!(!ui.app.can_view());
        ui.app.open(&photos.0);
        ui.load();
        assert!(ui.app.can_view() && !ui.app.is_animated() && ui.find("a.png · SDR").is_some(), "{:?}", ui.nodes);
        let paused = ui.app.anim_paused;
        ui.app.queued.push(Action::PlayPause);
        ui.app.queued.push(Action::RotateRight);
        ui.frames(vec![]);
        assert_eq!((ui.app.anim_paused, ui.app.rotation), (paused, 1));
        ui.app.go_to(1);
        ui.load();
        assert!(!ui.app.can_view() && ui.find("z-broken.png · Can't be opened").is_some(), "{:?}", ui.nodes);
        ui.app.queued.push(Action::RotateRight);
        ui.frames(vec![]);
        assert_eq!(ui.app.rotation, 0);
        // the Default look has no adjustments
        ui.app.open_settings(Page::Raw);
        ui.frames(vec![]);
        assert!(ui.find("Adjustments: Accurate and Camera-like only").is_some() && ui.find("Exposure").is_none(), "{:?}", ui.nodes);
        ui.app.prefs.raw_look = RawLook::ACCURATE;
        ui.frames(vec![]);
        assert!(ui.find("Adjustments:").is_none() && ui.find("Exposure").is_some(), "{:?}", ui.nodes);
    }

    #[test]
    fn ui_performance_panel_is_beside_the_photo() {
        let photos = TestDir::new("panel", &[]);
        write_photo(&photos.0.join("a.png"), 2000);
        for (size, fullscreen) in [(Vec2::new(1000.0, 700.0), false), (Vec2::new(360.0, 640.0), false), (Vec2::new(400.0, 300.0), false), (Vec2::new(1000.0, 700.0), true)] {
            let mut ui = Ui::new(3.0);
            (ui.size, ui.fullscreen) = (size, fullscreen);
            ui.app.open(&photos.0);
            ui.load();
            (ui.app.scale, ui.app.center) = (Some(1.0), Pos2::new(0.4, 0.6).to_vec2());
            ui.frames(vec![]);
            let (before, center) = (ui.app.last.as_ref().unwrap().view, ui.app.center);
            ui.key(K::F8);
            let panel = ui.find("Load ahead").unwrap();
            let view = ui.app.last.as_ref().unwrap().view;
            assert!(view.max.y <= panel.min.y && view.height() >= 40.0 && panel.max.y <= size.y, "{size:?}: {view:?} {panel:?}");
            assert!(ui.app.scale == Some(1.0) && (ui.app.center - center).length() < 1e-4);
            ui.key(K::F8);
            assert_eq!(ui.app.last.as_ref().unwrap().view, before);
            assert!(ui.app.scale == Some(1.0) && (ui.app.center - center).length() < 1e-4);
        }
    }

    #[test]
    fn ui_conversion_is_followed_with_its_window_closed() {
        let photos = TestDir::new("followed", &["z-broken.png"]);
        write_photo(&photos.0.join("a.png"), 32);
        let mut ui = Ui::new(3.0);
        ui.app.open(&photos.0);
        ui.load();
        ui.fullscreen = true;
        (ui.app.prefs.show_menu, ui.app.prefs.show_toolbar, ui.app.prefs.show_gallery) = (false, false, false);
        ui.press(K::E, egui::Modifiers::CTRL);
        ui.click("All 2 photos");
        ui.click("Convert 2");
        // (it may have been so quick that its results were seen)
        ui.app.converter.open = false;
        wait(&mut ui);
        ui.app.converter.unsee();
        // a failure stays until it is looked at
        ui.time += 60.0;
        ui.frames(vec![]);
        ui.click("Conversion: 1 failed");
        assert!(ui.app.converter.open && ui.find("z-broken.png: ").is_some(), "{:?}", ui.nodes);
        assert!(ui.find("Show in Folder").is_some() && ui.find("Open Photo").is_none());
        ui.click("Show in Folder");
        assert!(ui.find("Can't show").is_none());
        std::fs::remove_dir_all(photos.0.join("Converted")).unwrap();
        ui.click("Show in Folder");
        assert!(ui.find("Can't show it").is_some(), "{:?}", ui.nodes);
        ui.key(K::Escape);
        assert!(ui.app.converter.notice().is_none(), "it has been seen");
        // one photo, that can be opened; success goes by itself
        for look in [true, false] {
            ui.press(K::E, egui::Modifiers::CTRL);
            ui.click("Convert");
            ui.app.converter.open = false;
            wait(&mut ui);
            ui.app.converter.unsee();
            ui.frames(vec![]);
            assert!(ui.find("Conversion done").is_some(), "{:?}", ui.nodes);
            if look {
                ui.click("Conversion done");
                assert!(ui.find("Open Photo").is_some() && ui.find("Show in Folder").is_some(), "{:?}", ui.nodes);
                ui.key(K::Escape);
            }
        }
        ui.time += 11.0;
        ui.frames(vec![]);
        assert!(ui.app.converter.job.is_none() && ui.find("Conversion done").is_none());
        ui.press(K::E, egui::Modifiers::CTRL);
        ui.click("Convert");
        wait(&mut ui);
        let made = ui.app.converter.job.as_ref().unwrap().done[0].result.as_ref().unwrap().0.clone();
        let moved = made.with_extension("moved");
        std::fs::rename(&made, &moved).unwrap();
        ui.click("Open Photo");
        assert!(ui.app.files[0] == photos.0.join("a.png") && ui.find("Can't open it").is_some(), "{:?}", ui.nodes);
        std::fs::rename(&moved, &made).unwrap();
        ui.click("Open Photo");
        assert!(ui.app.files[ui.app.index] == made && !ui.app.converter.open && ui.app.converter.job.is_none());
    }

    #[test]
    fn ui_right_click_menu_offers_what_works() {
        let photos = TestDir::new("right-click", &["z-broken.png"]);
        write_photo(&photos.0.join("a.png"), 32);
        let names = ["Open File…", "Open Folder…", "Close", "Fit to Window", "Actual Size", "Rotate", "Full Screen", "Slideshow", "Image Info", "Copy", "Show in Folder", "RAW", "Show Bars", "Quick Convert (JPEG)", "Convert…", "Settings…", "Move to Trash…"];
        for size in [Vec2::new(1000.0, 700.0), Vec2::new(360.0, 640.0)] {
            let mut ui = Ui::new(3.0);
            ui.size = size;
            (ui.app.prefs.show_menu, ui.app.prefs.show_toolbar, ui.app.prefs.show_gallery) = (false, false, false);
            ui.frames(vec![]);
            ui.right_click();
            for name in names {
                let at = ui.find(name).unwrap_or_else(|| panic!("no {name:?} in {:?}", ui.nodes));
                assert!(at.min.y >= 0.0 && at.max.y <= size.y && at.max.x <= size.x, "{name} at {at:?}");
            }
            // with nothing open, this does nothing
            ui.click("Move to Trash…");
            assert!(ui.app.tasks.asking.is_none());
            ui.key(K::Escape);
            ui.key(K::Escape);
            ui.closed = false;
            ui.app.open(&photos.0);
            ui.load();
            ui.right_click();
            ui.click("Rotate");
            ui.click("Rotate Right");
            assert_eq!(ui.app.rotation, 1);
            ui.right_click();
            ui.click("Copy");
            ui.click("File Path");
            let path = photos.0.join("a.png").to_str().unwrap().to_string();
            assert!(ui.copied.iter().any(|c| matches!(c, egui::OutputCommand::CopyText(t) if *t == path)), "{:?}", ui.copied);
            // a broken photo still has its file
            ui.app.go_to(1);
            ui.load();
            assert!(!ui.app.can_view() && ui.app.can_trash());
            ui.right_click();
            ui.click("Show in Folder");
            assert!(ui.app.tasks.asking.is_none() && !ui.hint().starts_with("Can't"), "{}", ui.hint());
        }
        // it scrolls where it doesn't fit
        let mut ui = Ui::new(3.0);
        ui.size = Vec2::new(400.0, 300.0);
        ui.frames(vec![]);
        ui.click("File");
        let first = ui.find("Open Folder…").unwrap();
        ui.scroll_to_end(first.center());
        let last = ui.find("Quit").unwrap();
        assert!(last.max.y <= 300.0, "{last:?}");
        ui.click("Quit");
        assert!(ui.closed);
    }

    #[test]
    fn ui_close_goes_back_to_the_start_screen() {
        let photos = TestDir::new("close", &[]);
        for name in ["a.png", "b.png"] {
            write_photo(&photos.0.join(name), 600);
        }
        let mut ui = Ui::new(3.0);
        ui.press(K::W, egui::Modifiers::CTRL);
        assert!(!ui.closed && ui.app.files.is_empty());
        // while it loads: what comes later doesn't bring it back
        ui.app.open(&photos.0);
        ui.frames(vec![]);
        ui.press(K::W, egui::Modifiers::CTRL);
        for _ in 0..20 {
            std::thread::sleep(std::time::Duration::from_millis(10));
            ui.frames(vec![]);
        }
        assert!(ui.app.files.is_empty() && ui.app.shown.is_none() && ui.find("Open a photo or folder").is_some(), "{:?}", ui.nodes);
        // turned and zoomed in a slideshow, with a message, and a conversion going on
        ui.app.open(&photos.0);
        ui.load();
        assert!(ui.title.contains("a.png"), "{}", ui.title);
        ui.press(K::E, egui::Modifiers::CTRL | egui::Modifiers::SHIFT);
        (ui.app.rotation, ui.app.scale, ui.app.index) = (1, Some(3.0), 1);
        ui.key(K::S);
        ui.app.problem = Some((photos.0.clone(), Problem::Missing));
        ui.click("File");
        ui.click("Close Ctrl+W");
        let app = &ui.app;
        assert!(app.files.is_empty() && app.shown.is_none() && app.slideshow.is_none() && app.problem.is_none());
        assert_eq!((app.rotation, app.scale, app.index), (0, None, 0));
        assert!(ui.title == "hdrview" && !ui.closed && ui.find("No photo open").is_some(), "{:?} {:?}", ui.title, ui.nodes);
        wait(&mut ui);
        assert!(photos.0.join("Converted/a.jpg").is_file() && photos.0.join("a.png").is_file());
        ui.app.open(&photos.0);
        ui.load();
        assert!(ui.app.can_view());
    }

    #[test]
    fn ui_menu_bar_text_can_be_hidden() {
        let photos = TestDir::new("bar-text", &[]);
        write_photo(&photos.0.join("a.png"), 32);
        for width in [1000.0, 500.0] {
            let mut ui = Ui::new(3.0);
            ui.size.x = width;
            ui.app.prefs.show_gallery = false;
            ui.app.open(&photos.0);
            ui.load();
            for shown in 0..8 {
                let [file, photo, display] = [1, 2, 4].map(|bit| shown & bit != 0);
                (ui.app.prefs.show_file_status, ui.app.prefs.show_photo_status, ui.app.prefs.show_display_status) = (file, photo, display);
                ui.frames(vec![]);
                let has = |text: &str| ui.nodes.iter().any(|(n, _)| n == text);
                assert_eq!(has("Photo: SDR"), photo, "{shown} {:?}", ui.nodes);
                assert_eq!(has("Display: HDR 3.0×"), display, "{shown}");
                assert_eq!(has("1/1"), file, "{shown}");
                assert_eq!(has("·"), photo && display, "{shown}");
                assert!(!has("a.png") || file, "{shown}");
                assert!(has("a.png · SDR") && ui.title.contains("a.png"), "the photo's name is told anyway");
            }
        }
    }

    #[test]
    fn ui_dropped_files_open() {
        let photos = TestDir::new("dropped", &["notes.txt"]);
        let other = TestDir::new("dropped-other", &[]);
        for path in [photos.0.join("a.png"), photos.0.join("b c.png"), other.0.join("d.png")] {
            write_photo(&path, 32);
        }
        let mut ui = Ui::new(3.0);
        let txt = photos.0.join("notes.txt");
        // the first that can be opened, with its folder
        ui.app.open_dropped(&[txt.clone(), photos.0.join("b c.png"), other.0.clone()], true);
        assert_eq!((ui.app.files.len(), ui.app.index), (2, 1));
        ui.app.open_dropped(std::slice::from_ref(&other.0), false);
        assert_eq!(ui.app.files, [other.0.join("d.png")]);
        // what can't be leaves the photo
        for (paths, others, says) in [(vec![txt], false, "No supported photos"), (vec![], true, "Only files on this computer"), (vec![other.0.join("gone.png")], false, "Can't find")] {
            ui.app.open_dropped(&paths, others);
            assert!(ui.hint().starts_with(says) && ui.app.files == [other.0.join("d.png")], "{}", ui.hint());
        }
        // nor does a drop answer a question
        ui.load();
        ui.key(K::Delete);
        assert!(ui.app.tasks.asking.is_some());
        ui.app.open_dropped(std::slice::from_ref(&photos.0), false);
        assert!(ui.app.files == [other.0.join("d.png")] && ui.app.tasks.asking.is_some());
        ui.key(K::Escape);
        assert!(ui.app.tasks.asking.is_none() && !ui.closed && other.0.join("d.png").is_file());
    }

    #[test]
    fn ui_copies_the_photo() {
        let photos = TestDir::new("copied", &["z-broken.png"]);
        write_grey(&photos.0.join("a.png"), 6, 4);
        let mut ui = Ui::new(3.0);
        ui.frames(vec![egui::Event::Copy]);
        assert!(!ui.app.is_making_copy(), "there is nothing to copy");
        ui.app.open(&photos.0);
        ui.load();
        ui.app.rotation = 1;
        // not while something is typed, or a shortcut is set
        ui.app.open_settings(Page::Keys);
        ui.frames(vec![]);
        ui.click("Search commands or keys");
        ui.frames(vec![egui::Event::Copy]);
        ui.key(K::Escape);
        ui.app.recording = Some(Recording::new(Action::Open, None));
        ui.frames(vec![egui::Event::Copy]);
        ui.app.close_settings();
        ui.frames(vec![]);
        assert!(ui.app.hint.is_none() && ui.copied.is_empty(), "{}", ui.hint());
        ui.frames(vec![egui::Event::Copy]);
        ui.until("copied", |app| app.hint.as_ref().is_some_and(|(h, _)| h == "Image copied"));
        let images: Vec<[usize; 2]> = ui.copied.iter().filter_map(|c| match c {
            egui::OutputCommand::CopyImage(image) => Some(image.size),
            _ => None,
        }).collect();
        assert_eq!(images, [[4, 6]], "full size, turned as it is shown");
        // a later copy takes the place of one being made
        ui.copied.clear();
        let ctx = ui.ctx.clone();
        ui.app.copy_image(&ctx);
        ui.app.copy_path(&ctx);
        ui.app.copied(1, Ok(()));
        for _ in 0..10 {
            std::thread::sleep(std::time::Duration::from_millis(10));
            ui.frames(vec![]);
        }
        assert!(ui.hint() == "File path copied" && !ui.copied.iter().any(|c| matches!(c, egui::OutputCommand::CopyImage(_))), "{}", ui.hint());
        ui.app.go_to(1);
        ui.load();
        ui.frames(vec![egui::Event::Copy]);
        ui.until("it can't be", |app| app.hint.as_ref().is_some_and(|(h, _)| h.starts_with("Can't copy the image: ")));
    }

    #[cfg(unix)]
    #[test]
    fn ui_paths_that_arent_text_arent_copied() {
        use std::os::unix::ffi::OsStrExt;
        let photos = TestDir::new("not-text", &[]);
        write_photo(&photos.0.join(std::ffi::OsStr::from_bytes(b"a\xff.png")), 8);
        let mut ui = Ui::new(3.0);
        ui.app.open(&photos.0);
        ui.app.queued.push(Action::CopyPath);
        ui.frames(vec![]);
        assert!(ui.copied.is_empty() && ui.hint().starts_with("Can't copy the path"), "{}", ui.hint());
    }

    #[test]
    fn ui_quick_convert_uses_its_own_settings() {
        use lightcraft_meta::{Gps, Metadata};
        let photos = TestDir::new("quick", &["z-broken.png"]);
        let meta = Metadata { make: Some("Maker".into()), city: Some("Paris".into()), gps: Some(Gps { latitude: 1.0, longitude: 2.0, altitude: None }), ..Default::default() };
        let exif = lightcraft_meta::write_exif(&meta);
        let xmp = lightcraft_meta::write_xmp(&meta, None);
        let px = [128u8; 6 * 4 * 3];
        let img = lightcraft_codecs::encode::EncodeImage::new(6, 4, 3, lightcraft_codecs::encode::Samples::U8(&px));
        let em = lightcraft_codecs::encode::EncodeMeta { exif: Some(&exif), xmp: Some(&xmp), ..Default::default() };
        std::fs::write(photos.0.join("a.png"), lightcraft_codecs::encode::encode_png(&img, &em).unwrap()).unwrap();
        let out = photos.0.join("Converted");
        let mut ui = Ui::new(3.0);
        ui.app.prefs.convert.format = crate::convert::Format::Tiff;
        ui.app.open(&photos.0);
        ui.load();
        ui.app.rotation = 1;
        let keys = egui::Modifiers::CTRL | egui::Modifiers::SHIFT;
        let mut quick = |location: bool, details: bool, name: &str| {
            (ui.app.prefs.quick_location, ui.app.prefs.quick.details) = (location, details);
            ui.press(K::E, keys);
            assert!(!ui.app.converter.open);
            wait(&mut ui);
            assert!(ui.find("Conversion done").is_some(), "{:?}", ui.nodes);
            let bytes = std::fs::read(out.join(name)).unwrap();
            let l = crate::decode::decode_full(&bytes, true, &RawLook::DEFAULT).unwrap();
            assert_eq!((l.image.width, l.image.height, l.format), (4, 6, "jpg"), "turned, and never over another");
            let m = lightcraft_meta::extract(&bytes);
            (m.make.is_some(), m.gps.is_some(), m.city.is_some())
        };
        assert_eq!(quick(false, true, "a.jpg"), (true, false, false), "the location is off at first");
        assert_eq!(quick(true, true, "a (2).jpg"), (true, true, true));
        assert_eq!(quick(true, false, "a (3).jpg"), (false, false, false));
        // the window's own is off each time
        ui.app.converter.job = None;
        ui.press(K::E, egui::Modifiers::CTRL);
        assert!(!ui.app.converter.keeps_location());
        ui.key(K::Escape);
        // a failure is looked at before another is started
        ui.app.go_to(1);
        ui.load();
        ui.press(K::E, keys);
        wait(&mut ui);
        assert!(ui.find("Conversion: 1 failed").is_some(), "{:?}", ui.nodes);
        ui.app.go_to(0);
        ui.load();
        ui.press(K::E, keys);
        assert!(ui.app.converter.open && ui.find("z-broken.png: ").is_some() && !out.join("a (4).jpg").exists(), "{:?}", ui.nodes);
        ui.key(K::Escape);
        ui.press(K::E, keys);
        wait(&mut ui);
        assert!(out.join("a (4).jpg").exists());
    }

    /// A trash for tests: beside the folder.
    fn test_trash(path: &std::path::Path) -> Result<(), String> {
        let to = path.parent().unwrap().join("trashed");
        std::fs::create_dir_all(&to).and_then(|()| std::fs::rename(path, to.join(path.file_name().unwrap()))).map_err(|e| e.to_string())
    }

    #[test]
    fn ui_trash_asks_first_and_moves_only_that_photo() {
        let photos = TestDir::new("trash", &["b.nef"]);
        for name in ["a.png", "b.png", "c.png", "d.png"] {
            write_photo(&photos.0.join(name), 16);
        }
        let mut ui = Ui::new(3.0);
        ui.app.tasks.trash = test_trash;
        ui.app.open(&photos.0);
        let shown = |ui: &Ui| ui.app.files[ui.app.index].file_name().unwrap().to_str().unwrap().to_string();
        let names = |ui: &Ui| ui.app.files.iter().map(|f| f.file_name().unwrap().to_str().unwrap().to_string()).collect::<Vec<_>>();
        ui.app.go_to(2);
        ui.load();
        assert_eq!(shown(&ui), "b.png");
        let all = names(&ui);
        // no: by Esc, by the focused button (also with the key held), and nothing else works meanwhile
        ui.key(K::Delete);
        assert!(ui.find("Move “b.png” to Trash?").is_some(), "{:?}", ui.nodes);
        ui.key(K::Escape);
        assert!(ui.app.tasks.asking.is_none() && !ui.closed);
        ui.key(K::Delete);
        for _ in 0..3 {
            ui.frames(vec![egui::Event::Key { key: K::Delete, physical_key: None, pressed: true, repeat: true, modifiers: Default::default() }]);
        }
        ui.frames(vec![egui::Event::Key { key: K::Delete, physical_key: None, pressed: false, repeat: false, modifiers: Default::default() }]);
        ui.key(K::W);
        ui.press(K::W, egui::Modifiers::CTRL);
        ui.key(K::F1);
        assert!(ui.app.tasks.asking.is_some() && !ui.app.show_shortcuts && names(&ui) == all);
        ui.key(K::Enter);
        assert!(ui.app.tasks.asking.is_none() && !ui.app.is_moving_file() && names(&ui) == all, "Cancel has the focus");
        // a slideshow waits
        ui.key(K::S);
        ui.key(K::Delete);
        ui.time += 20.0;
        ui.frames(vec![]);
        assert_eq!(shown(&ui), "b.png");
        ui.app.slideshow = None;
        // yes: the next one is shown; its RAW stays
        ui.click("Move to Trash");
        ui.until("moved", |app| !app.is_moving_file());
        assert!(ui.hint() == "Moved to Trash" && photos.0.join("trashed/b.png").is_file() && photos.0.join("b.nef").is_file(), "{}", ui.hint());
        assert_eq!((names(&ui), shown(&ui)), (["a.png", "b.nef", "c.png", "d.png"].map(String::from).to_vec(), "c.png".into()));
        ui.load();
        assert!(ui.find("c.png · SDR").is_some(), "{:?}", ui.nodes);
        // it was another one by the time it was moved: the one shown stays
        ui.app.go_to(0);
        ui.load();
        ui.key(K::Delete);
        ui.click("Move to Trash");
        ui.until("moved", |app| !app.is_moving_file());
        assert_eq!(shown(&ui), "b.nef");
        // the last one, then the only ones
        ui.app.go_to(2);
        ui.load();
        for left in ["c.png", "b.nef", ""] {
            ui.key(K::Delete);
            ui.click("Move to Trash");
            ui.until("moved", |app| !app.is_moving_file());
            if !left.is_empty() {
                assert_eq!(shown(&ui), left);
            }
        }
        assert!(ui.app.files.is_empty() && ui.find("Open a photo or folder").is_some() && !ui.closed);
    }

    #[test]
    fn ui_trash_leaves_everything_when_it_fails() {
        let photos = TestDir::new("trash-fails", &[]);
        let other = TestDir::new("trash-other", &[]);
        for path in [photos.0.join("a.png"), photos.0.join("b.png"), other.0.join("a.png")] {
            write_photo(&path, 16);
        }
        let a = photos.0.join("a.png");
        let mut ui = Ui::new(3.0);
        ui.app.open(&photos.0);
        ui.load();
        // there is no trash
        ui.key(K::Delete);
        ui.click("Move to Trash");
        ui.until("failed", |app| !app.is_moving_file());
        assert!(ui.hint() == "Can't move a.png to the trash: tests have no trash" && a.is_file() && ui.app.files.len() == 2, "{}", ui.hint());
        // another file took its place
        ui.app.tasks.trash = test_trash;
        ui.key(K::Delete);
        std::fs::remove_file(&a).unwrap();
        write_photo(&a, 20);
        ui.click("Move to Trash");
        ui.until("changed", |app| !app.is_moving_file());
        assert!(ui.hint().ends_with("it has changed since you were asked") && a.is_file() && ui.app.files.len() == 2, "{}", ui.hint());
        // another folder is open by the time it is moved
        ui.key(K::Delete);
        ui.app.tasks.trash = |path| {
            std::thread::sleep(std::time::Duration::from_millis(200));
            test_trash(path)
        };
        ui.click("Move to Trash");
        assert!(ui.app.is_moving_file() && !ui.app.can_trash());
        ui.app.open(&other.0);
        ui.until("moved", |app| !app.is_moving_file());
        assert!(!a.exists() && ui.app.files == [other.0.join("a.png")] && other.0.join("a.png").is_file());
        // it waits for a conversion
        ui.load();
        ui.press(K::E, egui::Modifiers::CTRL | egui::Modifiers::SHIFT);
        if ui.app.converter.is_running() {
            assert!(!ui.app.can_trash());
        }
        wait(&mut ui);
        assert!(ui.app.can_trash());
        // a file that is gone isn't asked about
        std::fs::remove_file(other.0.join("a.png")).unwrap();
        ui.key(K::Delete);
        assert!(ui.app.tasks.asking.is_none() && ui.hint().starts_with("Can't move it to the trash"), "{}", ui.hint());
    }

    #[cfg(unix)]
    #[test]
    fn ui_trash_moves_the_link_not_its_photo() {
        let photos = TestDir::new("trash-link", &[]);
        let real = TestDir::new("trash-real", &[]);
        write_photo(&real.0.join("real.png"), 16);
        std::os::unix::fs::symlink(real.0.join("real.png"), photos.0.join("link.png")).unwrap();
        let mut ui = Ui::new(3.0);
        ui.app.tasks.trash = test_trash;
        ui.app.open(&photos.0);
        ui.load();
        ui.key(K::Delete);
        assert!(ui.find("Move “link.png” to Trash?").is_some(), "{:?}", ui.nodes);
        ui.click("Move to Trash");
        ui.until("done", |app| !app.is_moving_file());
        // (on another device than the trash's, it isn't moved)
        let moved = std::fs::symlink_metadata(photos.0.join("trashed/link.png")).is_ok_and(|m| m.file_type().is_symlink());
        assert!(real.0.join("real.png").is_file() && (moved || ui.hint().ends_with("on another drive")), "{}", ui.hint());
    }

    #[test]
    fn ui_info_panel_shows_how_the_photo_was_taken() {
        use lightcraft_meta::{Gps, Metadata};
        let photos = TestDir::new("info", &[]);
        let meta = Metadata { make: Some("Maker".into()), model: Some("Model 1".into()), iso: Some(200), gps: Some(Gps { latitude: 1.0, longitude: 2.0, altitude: None }), ..Default::default() };
        let exif = lightcraft_meta::write_exif(&meta);
        let px = [128u8; 6 * 4 * 3];
        let img = lightcraft_codecs::encode::EncodeImage::new(6, 4, 3, lightcraft_codecs::encode::Samples::U8(&px));
        let em = lightcraft_codecs::encode::EncodeMeta { exif: Some(&exif), ..Default::default() };
        std::fs::write(photos.0.join("a.png"), lightcraft_codecs::encode::encode_png(&img, &em).unwrap()).unwrap();
        let text = |ui: &Ui| -> String {
            fn collect(s: &egui::Shape, out: &mut String) {
                match s {
                    egui::Shape::Text(t) => {
                        out.push_str(t.galley.text());
                        out.push('\n');
                    }
                    egui::Shape::Vec(v) => v.iter().for_each(|s| collect(s, out)),
                    _ => {}
                }
            }
            let mut out = String::new();
            ui.drawn.iter().for_each(|s| collect(&s.shape, &mut out));
            out
        };
        let mut ui = Ui::new(3.0);
        ui.app.prefs.show_info = true;
        ui.app.open(&photos.0);
        ui.load();
        let shown = text(&ui);
        let at = |what: &str| shown.find(what).unwrap_or_else(|| panic!("no {what:?} in {shown}"));
        assert!(at("Camera    Maker Model 1") < at("Exposure  ISO 200") && at("Exposure") < at("Location  1.00000° N") && at("Location") < at("zoom "), "{shown}");
        ui.app.prefs.show_location = false;
        ui.frames(vec![]);
        assert!(!text(&ui).contains("Location") && text(&ui).contains("Maker"));
    }

    #[test]
    fn ui_esc_need_not_quit() {
        let mut ui = Ui::new(3.0);
        ui.app.prefs.esc_quits = false;
        ui.app.show_perf = true;
        ui.key(K::Escape);
        assert!(!ui.app.show_perf);
        ui.key(K::Escape);
        assert!(!ui.closed);
    }

    #[test]
    fn ui_folder_ends_and_zoom_between_photos() {
        let photos = TestDir::new("ends", &["a.png", "b.png", "c.png"]);
        let mut ui = Ui::new(3.0);
        ui.app.open(&photos.0);
        ui.frames(vec![]);
        ui.key(K::ArrowLeft);
        assert_eq!(ui.app.index, 2, "goes round");
        ui.app.prefs.loop_folder = false;
        ui.key(K::ArrowRight);
        assert_eq!((ui.app.index, ui.app.hint.as_ref().unwrap().0.as_str()), (2, "Last photo in the folder"));
        // (a photo's turn starts once it has loaded, or here failed to)
        let start = std::time::Instant::now();
        while ui.app.loader.error(2).is_none() {
            assert!(start.elapsed().as_secs() < 60, "it never loaded");
            std::thread::sleep(std::time::Duration::from_millis(5));
            ui.frames(vec![]);
        }
        ui.app.slideshow = Some((4.0, ui.time));
        ui.time += 5.0;
        ui.frames(vec![]);
        assert!(ui.app.slideshow.is_none() && ui.app.index == 2);
        (ui.app.scale, ui.app.center, ui.app.rotation) = (Some(2.0), Vec2::new(0.2, 0.7), 1);
        ui.app.prefs.keep_zoom = true;
        ui.app.go(-1);
        assert_eq!((ui.app.scale, ui.app.center, ui.app.rotation), (Some(2.0), Vec2::new(0.2, 0.7), 0));
        ui.app.prefs.keep_zoom = false;
        ui.app.go(-1);
        assert_eq!((ui.app.scale, ui.app.index), (None, 0));
    }

    #[test]
    fn ui_wheel_changes_photos_when_set_to() {
        let photos = TestDir::new("wheel", &["a.png", "b.png", "c.png"]);
        let mut ui = Ui::new(3.0);
        ui.app.open(&photos.0);
        let wheel = |modifiers| egui::Event::MouseWheel { unit: egui::MouseWheelUnit::Line, delta: Vec2::new(0.0, -1.0), phase: egui::TouchPhase::Move, modifiers };
        ui.frames(vec![egui::Event::PointerMoved(Pos2::new(500.0, 300.0))]);
        ui.frames(vec![wheel(egui::Modifiers::NONE)]);
        assert_eq!(ui.app.index, 0, "it zooms");
        ui.app.prefs.wheel = Wheel::Browse;
        ui.frames(vec![wheel(egui::Modifiers::NONE)]);
        assert_eq!(ui.app.index, 1);
        ui.frames(vec![wheel(egui::Modifiers::CTRL)]);
        assert_eq!(ui.app.index, 1, "Ctrl still zooms");
    }

    #[test]
    fn slow_filters_wait_for_the_photo_to_stop() {
        let mut ui = Ui::new(3.0);
        let (ctx, view) = (ui.ctx.clone(), Vec2::splat(500.0));
        let mut at = |now: f64, index: usize, zoom: f32| {
            (ui.app.now, ui.app.index) = (now, index);
            ui.app.is_moving(&ctx, zoom, view)
        };
        assert!(!at(1.0, 0, 1.0), "a photo just opened");
        assert!(at(1.1, 0, 1.2) && at(1.2, 0, 1.2) && !at(1.3, 0, 1.2));
        assert!(!at(1.4, 1, 0.5), "the next photo");
        assert_eq!((Sampling::Lanczos.moving(), Sampling::Nearest.moving()), (Sampling::Linear, Sampling::Nearest));
    }

    #[test]
    fn wheel_steps_once_a_notch_or_gesture() {
        use egui::MouseWheelUnit::{Line, Point};
        let mut w = WheelSteps::default();
        assert_eq!((w.feed(Line, -1.0, 1.0), w.feed(Line, -2.0, 1.1), w.feed(Line, 1.0, 1.2)), (1, 2, -1));
        // a fine wheel adds up to notches
        assert_eq!((w.feed(Line, -0.5, 5.0), w.feed(Line, -0.5, 5.1)), (0, 1));
        // a long swipe is one step, until it pauses or turns back
        let swipe: isize = (0..50).map(|i| w.feed(Point, -15.0, 9.0 + f64::from(i) * 0.02)).sum();
        assert_eq!(swipe, 1);
        assert_eq!((w.feed(Point, -50.0, 20.0), w.feed(Point, -50.0, 20.1), w.feed(Point, 50.0, 20.2)), (1, 0, -1));
    }

    #[test]
    fn neighbours_go_round_only_when_looping() {
        assert_eq!((neighbour(2, 1, 3, true), neighbour(2, 1, 3, false)), (Some(0), None));
        assert_eq!((neighbour(0, -1, 3, true), neighbour(0, -1, 3, false)), (Some(2), None));
        assert_eq!((neighbour(0, 1, 3, false), neighbour(0, 1, 0, true)), (Some(1), None));
    }

    #[test]
    fn raw_status_tells_previews_from_developed() {
        let (hdr, sdr) = (RawMode::Hdr(RawLook::DEFAULT), RawMode::Sdr(RawLook::DEFAULT));
        let preview = RawMode::Preview;
        let raw_text = |a, b, c, d, e| raw_status(a, b, c, d, e).map(|(text, _)| text);
        // whether that is progress, or a failure
        assert!(raw_status(preview, hdr, true, true, false).is_some_and(|(_, progress)| progress));
        assert!(raw_status(hdr, sdr, false, false, false).is_some_and(|(_, progress)| progress));
        for failed in [raw_status(hdr, hdr, true, true, false), raw_status(preview, sdr, false, true, true), raw_status(hdr, sdr, false, false, true)] {
            assert!(failed.is_some_and(|(_, progress)| !progress));
        }
        assert_eq!(raw_text(preview, hdr, true, true, false), Some("SDR preview · developing HDR…"));
        assert_eq!(raw_text(preview, hdr, false, true, false), Some("SDR preview · developing SDR…"));
        // the decoder fell back to the preview, or gave up
        assert_eq!(raw_text(hdr, hdr, true, true, false), Some("SDR preview · HDR developing failed"));
        assert_eq!(raw_text(preview, sdr, false, true, true), Some("SDR preview · SDR developing failed"));
        // developed, or the preview as asked for
        for (mode, is_preview) in [(hdr, false), (sdr, false), (preview, true), (preview, false)] {
            assert_eq!(raw_text(mode, mode, mode == hdr, is_preview, false), None);
        }
        // the settings changed
        assert_eq!(raw_text(hdr, sdr, false, false, false), Some("Previous version · updating RAW…"));
        assert_eq!(raw_text(hdr, preview, false, false, false), Some("Previous version · updating RAW…"));
        assert_eq!(raw_text(hdr, sdr, false, false, true), Some("Previous version · updating failed"));
    }

    /// A grey PNG.
    fn write_grey(path: &std::path::Path, w: u32, h: u32) {
        let px = vec![128u8; (w * h * 3) as usize];
        let img = lightcraft_codecs::encode::EncodeImage::new(w, h, 3, lightcraft_codecs::encode::Samples::U8(&px));
        std::fs::write(path, lightcraft_codecs::encode::encode_png(&img, &Default::default()).unwrap()).unwrap();
    }

    /// A PNG that takes a moment to convert.
    fn write_photo(path: &std::path::Path, side: u32) {
        let px: Vec<u8> = (0..side * side * 3).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8).collect();
        let img = lightcraft_codecs::encode::EncodeImage::new(side, side, 3, lightcraft_codecs::encode::Samples::U8(&px));
        std::fs::write(path, lightcraft_codecs::encode::encode_png(&img, &Default::default()).unwrap()).unwrap();
    }

    /// Frames until the conversion is over.
    fn wait(ui: &mut Ui) {
        let start = std::time::Instant::now();
        while ui.app.converter.is_running() {
            assert!(start.elapsed().as_secs() < 60, "it never finished");
            std::thread::sleep(std::time::Duration::from_millis(5));
            ui.frames(vec![]);
        }
        ui.frames(vec![]);
    }

    #[test]
    fn ui_converts_the_photo_or_the_folder() {
        let photos = TestDir::new("convert", &["broken.png"]);
        write_photo(&photos.0.join("a.png"), 32);
        write_photo(&photos.0.join("b.png"), 32);
        let mut ui = Ui::new(3.0);
        ui.press(K::E, egui::Modifiers::CTRL);
        assert!(!ui.app.converter.open, "there is nothing to convert");
        ui.app.open(&photos.0);
        ui.frames(vec![]);
        ui.press(K::E, egui::Modifiers::CTRL);
        for name in ["This photo", "All 3 photos in the folder", "JPEG XL", "Quality", "Keep HDR", "Longest side", "Keep photo details", "Include the location", "Choose…", "Existing files are never replaced"] {
            assert!(ui.find(name).is_some(), "no {name:?} in {:?}", ui.nodes);
        }
        let out = photos.0.join("Converted");
        assert!(!out.exists(), "the folder is only made when it starts");
        ui.click("TIFF");
        assert!(ui.find("SDR only here").is_some() && ui.find("Quality").is_none(), "{:?}", ui.nodes);
        assert!(ui.app.prefs.convert.keep_hdr, "kept for the formats that have it");
        // one photo, then all of them: nothing is replaced
        ui.click("Convert");
        wait(&mut ui);
        assert!(ui.find("Converted 1 of 1").is_some() && out.join("a.tif").is_file(), "{:?}", ui.nodes);
        ui.click("Back to options");
        ui.click("All 3 photos");
        ui.click("Convert 3");
        wait(&mut ui);
        assert!(ui.find("Converted 2 of 3").is_some() && ui.find("broken.png: ").is_some(), "{:?}", ui.nodes);
        assert!(out.join("a (2).tif").is_file() && out.join("b.tif").is_file());
        ui.key(K::Escape);
        assert!(!ui.app.converter.open && !ui.closed);
        // the location is asked for each time
        ui.press(K::E, egui::Modifiers::CTRL);
        assert!(ui.app.converter.job.is_none(), "the last results are gone");
        ui.click("Include the location");
        assert!(ui.app.converter.keeps_location());
        ui.key(K::Escape);
        ui.press(K::E, egui::Modifiers::CTRL);
        assert!(!ui.app.converter.keeps_location() && !ui.closed);
    }

    #[test]
    fn ui_closing_waits_for_the_conversion() {
        let photos = TestDir::new("closing", &[]);
        for i in 0..40 {
            write_photo(&photos.0.join(format!("{i}.png")), 500);
        }
        let mut ui = Ui::new(3.0);
        ui.app.prefs.convert.format = crate::convert::Format::Jxl;
        ui.app.open(&photos.0);
        ui.frames(vec![]);
        ui.press(K::E, egui::Modifiers::CTRL);
        ui.click("All 40 photos");
        ui.click("Convert 40");
        // closing its window doesn't stop it, nor does opening something else
        ui.key(K::Escape);
        assert!(!ui.app.converter.open && ui.app.converter.is_running());
        ui.fullscreen = true;
        ui.frames(vec![]);
        ui.click("/40");
        assert!(ui.app.converter.open && ui.app.converter.is_running(), "its notice opens it again");
        ui.key(K::Escape);
        ui.fullscreen = false;
        ui.frames_closing(vec![], true);
        assert!(ui.stayed && ui.find("Still converting").is_some(), "{:?}", ui.nodes);
        ui.click("Keep converting");
        assert!(ui.app.converter.is_running() && ui.app.converter.closing == Closing::No);
        ui.frames_closing(vec![], true);
        ui.key(K::Escape);
        assert!(ui.app.converter.is_running() && ui.app.converter.closing == Closing::No && !ui.closed);
        ui.frames_closing(vec![], true);
        ui.click("Stop and quit");
        wait(&mut ui);
        assert!(ui.closed);
        let job = ui.app.converter.job.as_ref().unwrap();
        assert!(job.is_cancelled() && job.done.len() < 40, "{}", job.done.len());
        let files = std::fs::read_dir(photos.0.join("Converted")).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect::<Vec<_>>();
        assert!(files.len() == job.done.len() && files.iter().all(|f| f.ends_with(".jxl")), "{files:?}");
    }

    #[test]
    fn ui_raw_mode_follows_the_settings() {
        let mut ui = Ui::new(3.0);
        // Default's SDR is made of its HDR: switching decodes nothing
        assert!(ui.app.raw_mode == RawMode::Hdr(RawLook::DEFAULT) && ui.app.raws_as_sdr());
        ui.key(K::R);
        assert!(ui.app.raw_mode == RawMode::Hdr(RawLook::DEFAULT) && !ui.app.raws_as_sdr());
        ui.key(K::C);
        let capped = RawMode::Hdr(RawLook { cap_highlights: true, ..RawLook::DEFAULT });
        assert_eq!(ui.app.raw_mode, capped);
        ui.key(K::R);
        assert!(ui.app.raw_mode == capped && ui.app.raws_as_sdr());
        ui.key(K::C);
        assert_eq!(ui.app.raw_mode, capped, "capping makes no difference to SDR");
        ui.key(K::R);
        assert_eq!(ui.app.raw_mode, RawMode::Hdr(RawLook::DEFAULT), "but to HDR");
        ui.key(K::R);
        ui.click("RAW");
        ui.click("Camera-like");
        assert!(matches!(ui.app.raw_mode, RawMode::Sdr(l) if !l.default_look));
        ui.app.prefs.raw_develop_sdr = false;
        ui.frames(vec![]);
        assert_eq!(ui.app.raw_mode, RawMode::Preview);
    }

    #[test]
    fn ui_hidden_bars_come_back() {
        let mut ui = Ui::new(3.0);
        for key in [K::T, K::G, K::M] {
            ui.key(key);
        }
        assert!(!ui.app.prefs.show_menu && !ui.app.prefs.show_toolbar && !ui.app.prefs.show_gallery);
        assert_eq!(ui.app.hint.as_ref().unwrap().0, "Menu Bar hidden · Press M to show");
        assert!(ui.find("RAW").is_none());
        ui.click_at(Pos2::new(60.0, 60.0), egui::PointerButton::Secondary);
        ui.click("Show Bars");
        ui.click("Menu Bar");
        assert!(ui.app.prefs.show_menu && ui.find("RAW").is_some(), "{:?}", ui.nodes);
        ui.time += HINT_SECONDS;
        ui.frames(vec![]);
        assert!(ui.app.hint.is_none());
    }

    #[test]
    fn fonts_have_every_shortcut_and_label() {
        let ctx = egui::Context::default();
        let _ = ctx.run_ui(egui::RawInput::default(), |_| {});
        let font = egui::FontId::proportional(13.0);
        let keys = Keymap::default();
        for a in Action::ALL {
            for text in [a.label().to_string(), keys.all_text(a)] {
                assert!(ctx.fonts_mut(|f| f.has_glyphs(&font, &text)), "{text:?} has characters the font doesn't");
            }
        }
        let missing = |font: &egui::FontId, text: &str| text.chars().filter(|c| !ctx.fonts_mut(|f| f.has_glyph(font, *c))).collect::<String>();
        // (not ✖ or ☑, nor the monospace font: egui takes all of the font its replacement
        // character is from as missing)
        assert_eq!(missing(&font, "×÷·“”…☐⏱−"), "");
    }

    fn limits(manual: Option<f32>, reported: Option<f32>) -> Limits {
        Limits { manual, reported }
    }

    #[test]
    fn output_says_hdr_only_with_headroom() {
        let text = |surface, l: Limits| {
            let (shows, note) = Output::new(surface, l.value()).status(l);
            format!("{shows}{note}")
        };
        assert_eq!(text(true, limits(None, Some(1.0))), "No HDR headroom");
        assert_eq!(text(true, limits(Some(4.0), Some(1.0))), "No HDR headroom");
        assert_eq!(text(true, limits(Some(1.0), Some(3.0))), "No HDR headroom (manual)");
        assert_eq!(text(true, limits(None, Some(3.0))), "HDR 3.0×");
        assert_eq!(text(true, limits(Some(2.0), Some(3.0))), "HDR 2.0× (manual)");
        assert_eq!(text(true, limits(Some(4.0), Some(3.0))), "HDR 3.0× · Manual limit: 4.0×");
        assert_eq!(text(true, limits(None, None)), "HDR 4.0× (assumed)");
        assert_eq!(text(false, limits(None, None)), "SDR");
    }

    #[test]
    fn drawing_the_headroom_slider_changes_nothing() {
        for l in [limits(None, Some(3.0434)), limits(Some(4.0), Some(3.0348)), limits(Some(2.713), Some(46.923)), limits(Some(4.0), Some(1.0)), limits(Some(33.333), None)] {
            let ctx = egui::Context::default();
            for _ in 0..3 {
                let _ = ctx.run_ui(egui::RawInput::default(), |ui| assert_eq!(headroom_slider(ui, l), None, "{l:?}"));
            }
        }
    }

    #[test]
    fn toolbar_wraps_between_groups() {
        let sizes = [1, 2, 2, 4, 2, 2];
        assert_eq!(toolbar_rows(1000.0, &sizes), vec![0..6]);
        assert_eq!(toolbar_rows(384.0, &sizes), vec![0..5, 5..6]);
        assert_eq!(toolbar_rows(10.0, &sizes).len(), 6); // never an empty row
    }

    #[test]
    fn hidden_bars_say_how_to_come_back() {
        assert_eq!(bar_hint(Action::MenuBar, "M", false, false).unwrap(), "Menu Bar hidden · Press M to show");
        assert_eq!(bar_hint(Action::MenuBar, "", false, false).unwrap(), "Menu Bar hidden · Right-click to show");
        assert_eq!(bar_hint(Action::Gallery, "G", true, false), None);
        assert!(bar_hint(Action::Toolbar, "T", true, true).unwrap().contains("outside full screen"));
    }

    #[test]
    fn narrow_windows_drop_the_least_important_status_first() {
        let widths = [150.0, 40.0, 100.0];
        assert_eq!(fitting(300.0, widths), [true, true, true]);
        assert_eq!(fitting(200.0, widths), [true, true, false]);
        assert_eq!(fitting(160.0, widths), [true, false, false]);
        assert_eq!(fitting(100.0, widths), [false, false, false]);
    }

    #[test]
    fn esc_goes_back_one_step_at_a_time() {
        let order = [Back::Menu, Back::Problem, Back::Closing, Back::Settings, Back::Convert, Back::Shortcuts, Back::Performance, Back::Slideshow, Back::Fullscreen];
        for first in 0..order.len() {
            let open: Vec<(bool, Back)> = order.iter().enumerate().map(|(i, b)| (i >= first, *b)).collect();
            assert_eq!(Back::next(&open), order[first]);
        }
        assert_eq!(Back::next(&order.map(|b| (false, b))), Back::Quit);
    }

    /// A menu is still seen as open at the start of the frame whose Esc closes it.
    #[test]
    fn esc_with_a_menu_open_only_closes_the_menu() {
        let ctx = egui::Context::default();
        let frame = |events: Vec<egui::Event>| {
            let (mut open, mut button) = (None, Rect::NOTHING);
            let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(800.0, 600.0))), events, ..Default::default() };
            let _ = ctx.run_ui(input, |ui| {
                // (the first pass is the one that sees the keys)
                open.get_or_insert(egui::Popup::is_any_open(ui.ctx()));
                egui::MenuBar::new().ui(ui, |ui| {
                    button = ui.menu_button("File", |ui| ui.label("Open")).response.rect;
                });
            });
            (open.unwrap(), button)
        };
        let pos = frame(vec![]).1.center();
        let click = |pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
        frame(vec![egui::Event::PointerMoved(pos)]);
        frame(vec![click(true)]);
        frame(vec![click(false)]);
        assert!(frame(vec![]).0, "the menu opened");
        let esc = egui::Event::Key { key: K::Escape, physical_key: None, pressed: true, repeat: false, modifiers: Default::default() };
        assert!(frame(vec![esc]).0, "still open when the app handles Esc");
        assert!(!frame(vec![]).0, "egui closed it");
    }
}
