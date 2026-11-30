//! The viewer window: menu bar, toolbar, one image, zoom/pan/rotate, the gallery, keyboard
//! navigation, info overlay, and the image's info in the title (as ImageGlass shows them).

use std::path::PathBuf;
use std::sync::Arc;

use egui::{Align2, Color32, Key as K, Pos2, Rect, Sense, Vec2};

use crate::decode::{DecodeTarget, HdrImage, HdrKind, RawLook, gainmap};
use crate::files::{self, Problem};
use crate::gallery::Gallery;
use crate::headroom::{self, Limits};
use crate::icons::Icon;
use crate::loader::{Key, Level, Loader};
use crate::perf::Perf;
use crate::present::{Draw, Presenter};
use crate::settings::Settings;
use crate::title::{self, Tag};

/// Decoded images kept in memory.
const CACHE_BUDGET: usize = 256 << 20;
/// Neighbours decoded ahead on each side.
const PREFETCH: usize = 2;
/// Slideshow interval.
const SLIDESHOW_SECONDS: f64 = 4.0;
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

    /// The menu bar's text: with the headroom, and where it's from unless the display reports it.
    fn status(self, limits: Limits) -> String {
        let note = match (limits.over(), limits.manual, limits.reported) {
            (Some(_), ..) | (None, None, Some(_)) => "",
            (None, Some(_), _) => " (manual)",
            (None, None, None) => " (assumed)",
        };
        match (self, limits.over()) {
            (Output::Sdr, _) => self.label().into(),
            (Output::NoHeadroom, _) => format!("{}{note}", self.label()),
            (Output::Hdr, Some(m)) => format!("{} {:.1}× · Manual limit: {m:.1}×", self.label(), limits.value()),
            (Output::Hdr, None) => format!("{} {:.1}×{note}", self.label(), limits.value()),
        }
    }
}

/// What Esc does: one step back at a time, quitting only when there is nothing to leave.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Back {
    /// (egui closes the menu itself.)
    Menu,
    Problem,
    Shortcuts,
    Performance,
    Slideshow,
    Fullscreen,
    Quit,
}

impl Back {
    /// The first of these that is open.
    fn next(open: [(bool, Back); 6]) -> Back {
        open.into_iter().find_map(|(open, back)| open.then_some(back)).unwrap_or(Back::Quit)
    }
}

/// What to say when a bar was shown or hidden, if it can't be seen to have been.
fn bar_hint(bar: Action, on: bool, fullscreen: bool) -> Option<String> {
    let (name, key) = (bar.label(), bar.shortcut());
    match (on, fullscreen) {
        (true, false) => None,
        (true, true) => Some(format!("{name} will show outside full screen")),
        (false, false) => Some(format!("{name} hidden · Press {key} to show")),
        (false, true) => Some(format!("{name} will stay hidden outside full screen · Press {key} to show")),
    }
}

/// Everything the menu bar and the keyboard can do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    Open,
    OpenFolder,
    Quit,
    Prev,
    Next,
    First,
    Last,
    Fit,
    Actual,
    ZoomIn,
    ZoomOut,
    RotateLeft,
    RotateRight,
    Fullscreen,
    Slideshow,
    Info,
    MenuBar,
    Toolbar,
    Gallery,
    HeadroomUp,
    HeadroomDown,
    HeadroomAuto,
    RawHdr,
    CapHighlights,
    PlayPause,
    Performance,
    Shortcuts,
}

impl Action {
    fn label(self) -> &'static str {
        match self {
            Action::Open => "Open File…",
            Action::OpenFolder => "Open Folder…",
            Action::Quit => "Quit",
            Action::Prev => "Previous",
            Action::Next => "Next",
            Action::First => "First",
            Action::Last => "Last",
            Action::Fit => "Fit to Window",
            Action::Actual => "Actual Size (100 %)",
            Action::ZoomIn => "Zoom In",
            Action::ZoomOut => "Zoom Out",
            Action::RotateLeft => "Rotate Left",
            Action::RotateRight => "Rotate Right",
            Action::Fullscreen => "Full Screen",
            Action::Slideshow => "Slideshow",
            Action::Info => "Image Info",
            Action::MenuBar => "Menu Bar",
            Action::Toolbar => "Toolbar",
            Action::Gallery => "Gallery",
            Action::HeadroomUp => "Brighter Highlights",
            Action::HeadroomDown => "Dimmer Highlights",
            Action::HeadroomAuto => "Automatic (from display)",
            Action::RawHdr => "Develop RAWs in HDR",
            Action::CapHighlights => "Cap HDR Highlights",
            Action::PlayPause => "Play / Pause Animation",
            Action::Performance => "Performance Metrics",
            Action::Shortcuts => "Keyboard Shortcuts",
        }
    }

    fn shortcut(self) -> &'static str {
        match self {
            Action::Open => "Ctrl+O",
            Action::OpenFolder => "Ctrl+Shift+O",
            Action::Quit => "Q",
            // (the proportional font has no arrows)
            Action::Prev => "Left",
            Action::Next => "Right",
            Action::First => "Home",
            Action::Last => "End",
            Action::Fit => "0",
            Action::Actual => "1",
            Action::ZoomIn => "+",
            Action::ZoomOut => "−",
            Action::RotateLeft => "Ctrl+.",
            Action::RotateRight => "Ctrl+/",
            Action::Fullscreen => "F",
            Action::Slideshow => "S",
            Action::Info => "I",
            Action::MenuBar => "M",
            Action::Toolbar => "T",
            Action::Gallery => "G",
            Action::HeadroomUp => "H",
            Action::HeadroomDown => "Shift+H",
            Action::HeadroomAuto => "A",
            Action::RawHdr => "R",
            Action::CapHighlights => "C",
            Action::PlayPause => "P",
            Action::Performance => "F8",
            Action::Shortcuts => "F1",
        }
    }

    /// The actions whose keys were pressed this frame.
    fn pressed(i: &egui::InputState) -> Vec<Action> {
        let p = |k| i.key_pressed(k);
        let (cmd, shift) = (i.modifiers.command, i.modifiers.shift);
        [
            (Action::Open, p(K::O) && cmd && !shift),
            (Action::OpenFolder, p(K::O) && cmd && shift),
            (Action::Quit, p(K::Q)),
            (Action::Prev, p(K::ArrowLeft) || p(K::Backspace) || p(K::PageUp)),
            (Action::Next, p(K::ArrowRight) || p(K::Space) || p(K::PageDown)),
            (Action::First, p(K::Home)),
            (Action::Last, p(K::End)),
            (Action::Fit, p(K::Num0)),
            (Action::Actual, p(K::Num1)),
            (Action::ZoomIn, p(K::Plus) || p(K::Equals)),
            (Action::ZoomOut, p(K::Minus)),
            (Action::RotateLeft, p(K::Period) && cmd),
            (Action::RotateRight, p(K::Slash) && cmd),
            (Action::Fullscreen, p(K::F) || p(K::F11)),
            (Action::Slideshow, p(K::S)),
            (Action::Info, p(K::I)),
            (Action::MenuBar, p(K::M)),
            (Action::Toolbar, p(K::T)),
            (Action::Gallery, p(K::G)),
            (Action::HeadroomUp, p(K::H) && !shift),
            (Action::HeadroomDown, p(K::H) && shift),
            (Action::HeadroomAuto, p(K::A)),
            (Action::RawHdr, p(K::R)),
            (Action::CapHighlights, p(K::C) && !cmd),
            (Action::PlayPause, p(K::P)),
            (Action::Performance, p(K::F8)),
            (Action::Shortcuts, p(K::F1)),
        ]
        .into_iter()
        .filter_map(|(a, on)| on.then_some(a))
        .collect()
    }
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
    /// Headroom the user set (`None`: follow the display).
    manual_headroom: Option<f32>,
    /// The display's headroom as the compositor reports it.
    probe: headroom::Probe,
    /// Develop camera RAWs from their sensor data in HDR (else: their embedded SDR preview).
    raw_hdr: bool,
    /// How developed RAWs look.
    raw_look: RawLook,
    /// Show a RAW's embedded preview while it develops.
    raw_preview_first: bool,
    show_info: bool,
    show_menu: bool,
    show_toolbar: bool,
    show_gallery: bool,
    thumb_size: f32,
    thumb_names: bool,
    title_tags: Vec<Tag>,
    gallery: Gallery,
    /// Quarter turns clockwise the current image is shown rotated by (the file is untouched).
    rotation: u8,
    /// What the view last showed: the image, its frame, the zoom (for the title).
    shown: Option<(Arc<HdrImage>, usize, f32)>,
    /// Why a RAW's SDR preview is on screen in HDR develop mode (`None`: it isn't).
    raw_status: Option<&'static str>,
    show_shortcuts: bool,
    /// The folder that couldn't be opened, and why (until closed, or something opens).
    problem: Option<(PathBuf, Problem)>,
    /// A hint over the view, and when it goes.
    hint: Option<(String, f64)>,
    /// Load times and memory, for comparing with ImageGlass.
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
    pub fn new(cc: &eframe::CreationContext<'_>, start: Option<PathBuf>) -> App {
        let mut visuals = egui::Visuals::dark();
        // (egui's own, text at 60 %, is too faint to read on the panels)
        visuals.weak_text_color = Some(Color32::from_gray(140));
        cc.egui_ctx.set_visuals(visuals);
        let presenter = Presenter::new(cc.wgpu_render_state.as_ref());
        let saved = Settings::load();
        // the environment overrides the saved settings for this run
        let manual_headroom = std::env::var("HDRVIEW_HEADROOM").ok().and_then(|v| v.parse().ok()).filter(|h: &f32| *h >= 1.0).or(saved.manual_headroom);
        let ctx = cc.egui_ctx.clone();
        let probe = headroom::spawn(move || ctx.request_repaint());
        let mut app = App {
            files: Vec::new(),
            index: 0,
            loader: Loader::new(cc.egui_ctx.clone(), CACHE_BUDGET),
            presenter,
            scale: None,
            center: Vec2::splat(0.5),
            manual_headroom,
            probe,
            raw_hdr: std::env::var("HDRVIEW_RAW_HDR").map_or(saved.raw_hdr, |v| v == "1"),
            raw_look: saved.raw_look,
            raw_preview_first: saved.raw_preview_first,
            show_info: saved.show_info,
            show_menu: saved.show_menu,
            show_toolbar: saved.show_toolbar,
            show_gallery: saved.show_gallery,
            thumb_size: saved.thumb_size,
            thumb_names: saved.thumb_names,
            title_tags: saved.title_tags.clone(),
            gallery: Gallery::new(&cc.egui_ctx),
            rotation: 0,
            shown: None,
            raw_status: None,
            show_shortcuts: false,
            problem: None,
            hint: None,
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
        self.loader.clear();
        self.gallery.clear();
        self.reset_view();
        self.rotation = 0;
    }

    fn settings(&self) -> Settings {
        Settings {
            manual_headroom: self.manual_headroom,
            raw_hdr: self.raw_hdr,
            raw_look: self.raw_look,
            raw_preview_first: self.raw_preview_first,
            show_info: self.show_info,
            show_menu: self.show_menu,
            show_toolbar: self.show_toolbar,
            show_gallery: self.show_gallery,
            thumb_size: self.thumb_size,
            thumb_names: self.thumb_names,
            title_tags: self.title_tags.clone(),
        }
    }

    fn save_settings_if_changed(&mut self) {
        let now = self.settings();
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
        let n = self.files.len();
        if n == 0 {
            return;
        }
        self.index = (self.index as isize + delta).rem_euclid(n as isize) as usize;
        self.reset_view();
        self.rotation = 0;
    }

    fn go_to(&mut self, index: usize) {
        if index < self.files.len() {
            self.index = index;
            self.reset_view();
            self.rotation = 0;
        }
    }

    fn limits(&self) -> Limits {
        Limits { manual: self.manual_headroom, reported: self.probe.get() }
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
            raw_hdr: (self.raw_hdr && level != Level::Preview).then_some(self.raw_look),
        }
    }

    /// Ask the loader for the current image (at `need_full` resolution too) and its neighbours.
    fn request(&mut self, need_full: bool) {
        let n = self.files.len();
        if n == 0 || self.fit_box.is_none() {
            return;
        }
        let ahead = if self.perf.load_ahead { PREFETCH } else { self.loader.keep_only(self.index); 0 };
        let neighbours: Vec<usize> = (1..=ahead.min(n / 2)).flat_map(|d| [(self.index + d) % n, (self.index + n - d) % n]).collect();
        // RAWs still developing: their embedded previews first (quick), the current one's foremost
        let preview = |i: usize| {
            let wants = self.raw_hdr && self.raw_preview_first && files::is_raw(&self.files[i]);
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

    /// Decode the RAWs again (the RAW mode or look changed).
    fn redecode_raws(&mut self) {
        // (a preview is the camera's, whatever the look)
        self.loader.refresh(|k, img| k.level != Level::Preview && img.format == "raw");
    }

    fn set_manual_headroom(&mut self, h: Option<f32>) {
        self.manual_headroom = h.map(|h| h.clamp(1.0, headroom::MAX));
    }

    fn run(&mut self, ctx: &egui::Context, action: Action) {
        let fullscreen = ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
        match action {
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
                    None => Some((SLIDESHOW_SECONDS, now)),
                };
            }
            Action::Info => self.show_info = !self.show_info,
            Action::MenuBar | Action::Toolbar | Action::Gallery => {
                let shown = match action {
                    Action::MenuBar => &mut self.show_menu,
                    Action::Toolbar => &mut self.show_toolbar,
                    _ => &mut self.show_gallery,
                };
                *shown = !*shown;
                let until = ctx.input(|i| i.time) + HINT_SECONDS;
                self.hint = bar_hint(action, *shown, fullscreen).map(|text| (text, until));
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
            Action::PlayPause => {
                let now = ctx.input(|i| i.time);
                match self.anim_paused.take() {
                    Some(at) => self.anim_start.1 += now - at,
                    None => self.anim_paused = Some(now),
                }
            }
            Action::RawHdr => {
                self.raw_hdr = !self.raw_hdr;
                self.redecode_raws();
            }
            Action::CapHighlights => {
                self.raw_look.cap_highlights = !self.raw_look.cap_highlights;
                // it only changes the ImageGlass look
                if self.raw_hdr && self.raw_look.match_imageglass {
                    self.redecode_raws();
                }
            }
            Action::Performance => self.show_perf = !self.show_perf,
            Action::Shortcuts => self.show_shortcuts = !self.show_shortcuts,
        }
    }

    fn handle_keys(&mut self, ctx: &egui::Context) {
        // typing into a widget (the headroom field) isn't a shortcut
        if ctx.egui_wants_keyboard_input() {
            return;
        }
        let fullscreen = ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
        if ctx.input(|i| i.key_pressed(K::Escape)) {
            // (keys are handled before the menus are drawn, so one open here closes on this Esc)
            match Back::next([
                (egui::Popup::is_any_open(ctx), Back::Menu),
                (self.problem.is_some(), Back::Problem),
                (self.show_shortcuts, Back::Shortcuts),
                (self.show_perf, Back::Performance),
                (self.slideshow.is_some(), Back::Slideshow),
                (fullscreen, Back::Fullscreen),
            ]) {
                Back::Menu => {}
                Back::Problem => self.problem = None,
                Back::Shortcuts => self.show_shortcuts = false,
                Back::Performance => self.show_perf = false,
                Back::Slideshow => self.slideshow = None,
                Back::Fullscreen => ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false)),
                Back::Quit => ctx.send_viewport_cmd(egui::ViewportCommand::Close),
            }
        }
        for a in ctx.input(Action::pressed) {
            self.run(ctx, a);
        }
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
        self.loader.poll();
        self.update_fit_box(&ctx);
        self.handle_keys(&ctx);
        self.track_load();
        // tell the compositor how bright the image gets (scRGB `headroom`): without it KWin 6.8
        // takes scRGB 1.0 as the content's peak and clips every highlight to SDR white
        egui_wgpu::set_hdr_metadata(Some(egui_wgpu::HdrMetadata::srgb_with_headroom(self.headroom())));

        let fullscreen = ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
        let status = self.photo_status();
        if self.show_menu && !fullscreen {
            egui::Panel::top("menu").show(ui, |ui| self.menu_bar(ui));
        }
        if self.show_toolbar && !fullscreen {
            egui::Panel::top("toolbar").show(ui, |ui| self.toolbar(ui));
        }
        if self.show_gallery && !fullscreen && !self.files.is_empty() {
            let height = Gallery::height(self.thumb_size, self.thumb_names);
            egui::Panel::bottom("gallery").exact_size(height).resizable(false).show(ui, |ui| {
                if let Some(i) = self.gallery.ui(ui, &self.files, self.index, self.thumb_size, self.thumb_names) {
                    self.go_to(i);
                }
            });
        }
        egui::CentralPanel::default().frame(egui::Frame::NONE.fill(Color32::BLACK)).show(ui, |ui| {
            let rect = ui.max_rect();
            self.view(ui);
            self.problem_notice(&ctx, rect);
            self.show_hint(&ctx, rect);
        });
        if self.photo_status() != status {
            ctx.request_repaint(); // the menu bar was drawn before the view changed
        }
        if let Some((complete, failed)) = self.view_status {
            self.perf.shown(complete, failed);
        }
        self.update_title(&ctx);
        self.shortcuts_window(&ctx);
        if self.show_perf && !self.perf.ui(&ctx, ctx.content_rect(), "hdrview") {
            self.show_perf = false;
        }
        for a in std::mem::take(&mut self.queued) {
            self.run(&ctx, a);
        }
        // (a menu or toolbar pick moves on now, not at the next repaint)
        self.track_load();
        self.advance_slideshow(&ctx);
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
        let Some((interval, since)) = self.slideshow else { return };
        let now = ctx.input(|i| i.time);
        let shown = self.loader.get(Key { index: self.index, level: Level::Fit }).is_some() || self.loader.error(self.index).is_some();
        if !shown {
            self.slideshow = Some((interval, now));
        } else if now - since >= interval {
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
            HdrKind::Sdr if img.format == "raw" => "SDR preview",
            HdrKind::Sdr => "SDR",
            _ => "HDR",
        })
    }

    /// A menu entry for `a`: picked actions run after the frame's UI.
    fn item(&mut self, ui: &mut egui::Ui, a: Action, enabled: bool) {
        if ui.add_enabled(enabled, egui::Button::new(a.label()).shortcut_text(a.shortcut())).clicked() {
            self.queued.push(a);
            ui.close();
        }
    }

    fn check_item(&mut self, ui: &mut egui::Ui, a: Action, on: bool) {
        let text = format!("{} {}", if on { "☑" } else { "☐" }, a.label());
        if ui.add(egui::Button::new(text).shortcut_text(a.shortcut())).clicked() {
            self.queued.push(a);
            ui.close();
        }
    }

    fn menu_bar(&mut self, ui: &mut egui::Ui) {
        let has = !self.files.is_empty();
        egui::MenuBar::new().ui(ui, |ui| {
            ui.menu_button("File", |ui| {
                self.item(ui, Action::Open, true);
                self.item(ui, Action::OpenFolder, true);
                ui.separator();
                self.item(ui, Action::Quit, true);
            });
            ui.menu_button("View", |ui| {
                self.item(ui, Action::Fit, has);
                self.item(ui, Action::Actual, has);
                self.item(ui, Action::ZoomIn, has);
                self.item(ui, Action::ZoomOut, has);
                ui.separator();
                self.item(ui, Action::RotateLeft, has);
                self.item(ui, Action::RotateRight, has);
                ui.separator();
                self.item(ui, Action::Fullscreen, true);
                self.check_item(ui, Action::Slideshow, self.slideshow.is_some());
                self.check_item(ui, Action::PlayPause, self.anim_paused.is_none());
                ui.separator();
                self.check_item(ui, Action::Info, self.show_info);
                self.check_item(ui, Action::Performance, self.show_perf);
                ui.separator();
                self.check_item(ui, Action::MenuBar, self.show_menu);
                self.check_item(ui, Action::Toolbar, self.show_toolbar);
                self.check_item(ui, Action::Gallery, self.show_gallery);
                ui.separator();
                ui.menu_button("Gallery Options", |ui| {
                    ui.add(egui::Slider::new(&mut self.thumb_size, 32.0..=256.0).text("Thumbnail size").suffix(" pt").max_decimals(0));
                    ui.checkbox(&mut self.thumb_names, "File names");
                });
                ui.menu_button("Title Bar Info", |ui| {
                    for tag in Tag::ALL {
                        let mut on = self.title_tags.contains(&tag);
                        if ui.checkbox(&mut on, tag.label()).changed() {
                            Tag::toggle(&mut self.title_tags, tag);
                        }
                    }
                    ui.separator();
                    if ui.button("ImageGlass's defaults").clicked() {
                        self.title_tags = Tag::DEFAULT.to_vec();
                    }
                });
            });
            ui.menu_button("Go", |ui| {
                self.item(ui, Action::Prev, has);
                self.item(ui, Action::Next, has);
                ui.separator();
                self.item(ui, Action::First, has);
                self.item(ui, Action::Last, has);
            });
            ui.menu_button("HDR", |ui| self.hdr_menu(ui));
            ui.menu_button("RAW", |ui| self.raw_menu(ui));
            ui.menu_button("Help", |ui| {
                self.item(ui, Action::Shortcuts, true);
                ui.separator();
                ui.label(format!("hdrview {}", env!("CARGO_PKG_VERSION")));
            });
            // right side: the file and the HDR state, at a glance
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let status = |text: &str, hdr: bool| egui::RichText::new(text).color(if hdr { HDR_AMBER } else { Color32::GRAY });
                let output = self.output();
                let display = format!("Display: {}", output.status(self.limits()));
                let photo = self.photo_status().map(|p| (format!("Photo: {p}"), p == "HDR"));
                let position = has.then(|| format!("{}/{}", self.index + 1, self.files.len()));
                // in a narrow window, what matters least goes first, rather than run into the menus
                let (font, gap) = (egui::TextStyle::Body.resolve(ui.style()), ui.spacing().item_spacing.x);
                let width = |text: &str| ui.painter().layout_no_wrap(text.into(), font.clone(), Color32::GRAY).size().x + gap;
                let widths = [width(&display), position.as_deref().map_or(0.0, width), photo.as_ref().map_or(0.0, |(t, _)| width(t) + width("·"))];
                let [show_display, show_position, show_photo] = fitting(ui.available_width(), widths);
                if show_display {
                    ui.label(status(&display, output == Output::Hdr));
                }
                if let Some((text, hdr)) = photo.filter(|_| show_photo) {
                    ui.label(status("·", false));
                    ui.label(status(&text, hdr));
                }
                if let Some(text) = position.filter(|_| show_position) {
                    ui.label(status(&text, false));
                    if show_photo && ui.available_width() > 48.0 {
                        ui.add(egui::Label::new(status(&self.file_name(), false)).truncate());
                    }
                }
            });
        });
    }

    /// ImageGlass's toolbar: icon buttons for the common actions (the hover text names each), in
    /// as many rows as the window needs.
    fn toolbar(&mut self, ui: &mut egui::Ui) {
        let has = !self.files.is_empty();
        let groups: [&[(Icon, Action, bool, bool)]; 6] = [
            &[(Icon::Open, Action::Open, true, false)],
            &[(Icon::Previous, Action::Prev, has, false), (Icon::Next, Action::Next, has, false)],
            &[(Icon::RotateLeft, Action::RotateLeft, has, false), (Icon::RotateRight, Action::RotateRight, has, false)],
            &[
                (Icon::ZoomOut, Action::ZoomOut, has, false),
                (Icon::ZoomIn, Action::ZoomIn, has, false),
                (Icon::Fit, Action::Fit, has, self.scale.is_none()),
                (Icon::Actual, Action::Actual, has, self.scale == Some(1.0)),
            ],
            &[(Icon::Info, Action::Info, true, self.show_info), (Icon::Gallery, Action::Gallery, true, self.show_gallery)],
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
                        if tool_button(ui, icon, action, enabled, on) {
                            self.queued.push(action);
                        }
                    }
                }
            });
        }
    }

    /// What the display can show, and how much of it to use.
    fn hdr_menu(&mut self, ui: &mut egui::Ui) {
        let hdr = self.presenter.as_ref().is_some_and(|p| p.hdr);
        let limits = self.limits();
        let some = limits.max() >= headroom::SOME;
        ui.label(match limits.reported {
            _ if !hdr => "Output is SDR: the system offers no HDR output here".into(),
            Some(_) if !some => "No HDR headroom: highlights can't go above SDR white".into(),
            Some(r) => format!("Display can show: {r:.1}× SDR white"),
            None => "The display doesn't report its headroom".to_string(),
        });
        ui.label(egui::RichText::new("Headroom: how much brighter than normal white highlights can be").small().weak());
        ui.separator();
        ui.add_enabled_ui(hdr, |ui| {
            let auto = Limits { manual: None, ..limits };
            let auto_text = format!("Automatic: {:.1}×{}", auto.value(), if limits.reported.is_some() { "" } else { " (assumed)" });
            if ui.radio(limits.manual.is_none(), auto_text).clicked() {
                self.queued.push(Action::HeadroomAuto);
            }
            ui.add_enabled_ui(some, |ui| {
                ui.horizontal(|ui| {
                    if ui.radio(limits.manual.is_some(), "Manual limit").clicked() && limits.manual.is_none() {
                        self.set_manual_headroom(Some(limits.value()));
                    }
                    if let Some(h) = headroom_slider(ui, limits) {
                        self.set_manual_headroom(Some(h));
                    }
                });
            });
            if let Some(m) = limits.over() {
                let text = format!("Manual limit: {m:.1}× · Using {:.1}×, the most this display can show", limits.value());
                ui.label(egui::RichText::new(text).small().weak());
            }
        });
        ui.separator();
        self.item(ui, Action::HeadroomUp, hdr && limits.raised().is_some());
        self.item(ui, Action::HeadroomDown, hdr && limits.lowered().is_some());
        self.item(ui, Action::HeadroomAuto, hdr && limits.manual.is_some());
    }

    /// How camera RAWs are shown.
    fn raw_menu(&mut self, ui: &mut egui::Ui) {
        self.check_item(ui, Action::RawHdr, self.raw_hdr);
        let note = match self.files.get(self.index) {
            _ if !self.raw_hdr => "Off: RAWs show the camera's SDR preview.\nTurn it on to use the settings below.",
            Some(path) if files::is_raw(path) => "Developed from the sensor data",
            _ => "These settings only affect RAW photos",
        };
        ui.label(egui::RichText::new(note).small().weak());
        ui.separator();
        ui.add_enabled_ui(self.raw_hdr, |ui| {
            ui.checkbox(&mut self.raw_preview_first, "Show preview while developing")
                .on_hover_text("Moving through RAWs, show the camera's quick SDR preview until the HDR develop is ready");
            self.raw_look_ui(ui);
        });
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
            ui.painter().text(below, Align2::CENTER_TOP, action.shortcut(), egui::FontId::proportional(13.0), Color32::GRAY);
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

    /// The hint, over everything along the bottom of the view.
    fn show_hint(&mut self, ctx: &egui::Context, view: Rect) {
        let Some((text, until)) = &self.hint else { return };
        let left = until - ctx.input(|i| i.time);
        if left <= 0.0 {
            self.hint = None;
            return;
        }
        ctx.request_repaint_after(std::time::Duration::from_secs_f64(left));
        let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::new("hint")));
        let width = (view.width() - 40.0).max(80.0);
        let galley = painter.layout(text.clone(), egui::FontId::proportional(13.0), Color32::from_gray(220), width);
        let pos = Pos2::new(view.center().x - galley.size().x / 2.0, view.max.y - 20.0 - galley.size().y);
        overlay_text(&painter, pos, galley);
    }

    /// The look of developed RAWs: presets, sliders (applied when let go), switches.
    fn raw_look_ui(&mut self, ui: &mut egui::Ui) {
        let mut look = self.raw_look;
        let mut commit = false;
        ui.horizontal(|ui| {
            ui.label("Look:");
            for (name, preset) in [("Accurate", RawLook::ACCURATE), ("Camera-like", RawLook::CAMERA), ("ImageGlass", RawLook::IMAGEGLASS)] {
                let on = if preset.match_imageglass { look.match_imageglass } else { RawLook { cap_highlights: false, ..look } == preset };
                if ui.selectable_label(on, name).clicked() {
                    look = RawLook { cap_highlights: look.cap_highlights, ..preset };
                    commit = true;
                }
            }
        });
        if look.match_imageglass {
            ui.label(
                egui::RichText::new("ImageGlass's colours and brightness (LibRaw defaults), locked;\nwhat it clips to white stays brighter, as in the scene").small().weak(),
            );
            commit |= ui
                .checkbox(&mut look.cap_highlights, format!("Cap HDR highlights  ({})", Action::CapHighlights.shortcut()))
                .on_hover_text("Hold large bright areas (a wide sky, a blown area) near SDR white\n(else every photo's highlights are lifted fully)")
                .changed();
            self.raw_look = look;
            if commit {
                self.redecode_raws();
            }
            return;
        }
        // a slider re-decodes when let go (or on a click / keyboard step), not on every drag frame
        let mut slider = |ui: &mut egui::Ui, v: &mut f32, range: std::ops::RangeInclusive<f32>, text: &str, suffix: &str| {
            let r = ui.add(egui::Slider::new(v, range).text(text).suffix(suffix).max_decimals(2));
            commit |= r.drag_stopped() || (r.changed() && !r.dragged());
        };
        slider(ui, &mut look.exposure, -2.0..=3.0, "Exposure", " EV");
        slider(ui, &mut look.contrast, 0.0..=1.0, "Contrast", "");
        slider(ui, &mut look.saturation, 0.5..=2.0, "Saturation", "×");
        commit |= ui.checkbox(&mut look.profile, "DNG profile look").on_hover_text("The DNG's own hue/saturation and look tables").changed();
        commit |= ui
            .checkbox(&mut look.rebuild_highlights, "Rebuild clipped highlights")
            .on_hover_text("Off: clip them neutral (faster, flatter skies)")
            .changed();
        self.raw_look = look;
        if commit {
            self.redecode_raws();
        }
    }

    fn shortcuts_window(&mut self, ctx: &egui::Context) {
        let mut open = self.show_shortcuts;
        egui::Window::new("Keyboard Shortcuts").open(&mut open).collapsible(false).resizable(false).show(ctx, |ui| {
            egui::Grid::new("keys").num_columns(2).spacing([24.0, 4.0]).show(ui, |ui| {
                let rows = [
                    ("Previous / next", "Left Right  Backspace Space  PgUp PgDn"),
                    ("First / last", "Home  End"),
                    ("Zoom", "Mouse wheel (at cursor)  + −"),
                    ("Fit / 100 %", "0  1  Double-click"),
                    ("Pan", "Drag"),
                    ("Full screen", "F  F11"),
                    ("Slideshow", "S"),
                    ("Image info", "I"),
                    ("Menu bar / toolbar / gallery", "M  T  G  Right-click"),
                    ("Rotate left / right", "Ctrl+.  Ctrl+/"),
                    ("Highlight headroom", "H  Shift+H  (A = automatic)"),
                    ("Develop RAWs in HDR", "R"),
                    ("Cap HDR highlights (ImageGlass look)", "C"),
                    ("Play / pause animation", "P"),
                    ("Performance metrics", "F8"),
                    ("Open file / folder", "Ctrl+O  Ctrl+Shift+O"),
                    ("Go back one step, then quit", "Esc"),
                    ("Quit", "Q"),
                ];
                for (what, keys) in rows {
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

    /// The image's info in the window title, ImageGlass's way ([`title`]).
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
                };
                title::text(&self.title_tags, &status)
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
        let label = if self.files.is_empty() { "No photo open".into() } else { self.file_name() };
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Image, true, &label));
        // (the bars can be brought back with all of them hidden)
        resp.context_menu(|ui| {
            self.check_item(ui, Action::MenuBar, self.show_menu);
            self.check_item(ui, Action::Toolbar, self.show_toolbar);
            self.check_item(ui, Action::Gallery, self.show_gallery);
        });
        let ppp = ui.ctx().pixels_per_point();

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
                    let next = if self.files.len() > 1 { "Press Left or Right for another photo, or Ctrl+O to open a file" } else { "Press Ctrl+O to open another file" };
                    format!("Can't open {}:\n{e}\n\n{next}", self.file_name())
                }
                None => "Loading…".into(),
            };
            let width = (view.width() - 40.0).max(80.0);
            let galley = ui.painter().layout(msg, egui::FontId::proportional(18.0), Color32::GRAY, width);
            ui.painter().galley(view.center() - galley.size() / 2.0, galley, Color32::GRAY);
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
        let (scroll, pinch, hover) = ui.ctx().input(|i| (i.smooth_scroll_delta().y, i.zoom_delta(), i.pointer.hover_pos()));
        if resp.hovered() {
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
        // a RAW's SDR preview, on screen only until its HDR develop is ready
        let temporary = preview.is_some() || self.loader.is_stale(if full.is_some() { full_key } else { fit_key });
        if self.raw_hdr && img.format == "raw" && img.kind == HdrKind::Sdr && temporary {
            let failed = self.loader.error(self.index).is_some();
            self.raw_status = Some(if failed { "SDR preview · HDR developing failed" } else { "SDR preview · developing HDR…" });
        }
        self.view_status = Some((preview.is_none() && !(need_full && full.is_none()), false));
        if visible.width() > 0.0 && visible.height() > 0.0 {
            let uv = [
                (visible.min.x - rect.min.x) / size.x,
                (visible.min.y - rect.min.y) / size.y,
                (visible.max.x - rect.min.x) / size.x,
                (visible.max.y - rect.min.y) / size.y,
            ];
            let texel_per_px = img.width as f32 / (src0.x * s);
            if let Some(p) = &self.presenter {
                let draw = Draw { key: id, image: &img, frame, uv, rotation: self.rotation, headroom: self.effective_headroom(), nearest: texel_per_px < 0.5 };
                p.paint(ui.painter(), visible, draw);
            }
        }

        if self.show_info {
            let loading = match self.raw_status {
                Some(status) => format!("  ({status})"),
                None if need_full && full.is_none() => "  (loading full resolution…)".into(),
                None => String::new(),
            };
            self.info_overlay(ui, view, &img, frame, s, &loading);
        } else if let Some(status) = self.raw_status {
            let galley = ui.painter().layout_no_wrap(status.into(), egui::FontId::proportional(13.0), Color32::from_gray(220));
            let pos = egui::pos2(view.max.x - 12.0 - galley.size().x, view.min.y + 12.0);
            overlay_text(ui.painter(), pos, galley);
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
        let lines = [
            format!("{}  ({}/{})", self.file_name(), self.index + 1, self.files.len()),
            format!(
                "{} × {}  {}  {}{}",
                img.source_width,
                img.source_height,
                // (Radiance files are ".hdr": "HDR" here would read as the dynamic range)
                if img.format == "hdr" { "Radiance".into() } else { img.format.to_uppercase() },
                img.kind.label(),
                img.gain.as_ref().map_or(String::new(), |g| format!(", shown at {:.0} %", 100.0 * gainmap::weight(&g.meta, self.effective_headroom())))
            ),
            format!("peak {:.2}× SDR white   decoded {}×{} in {:.0} ms", img.peak, img.width, img.height, img.decode_ms),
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
        ];
        let text = lines.join("\n");
        let font = egui::FontId::monospace(13.0);
        let galley = ui.painter().layout(text, font, Color32::from_gray(220), (view.width() - 24.0).max(80.0));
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
    let changed = ui.add(slider).changed();
    (changed && (picked - shown).abs() > 1e-3).then_some(picked)
}

/// A toolbar button; returns whether it was clicked.
fn tool_button(ui: &mut egui::Ui, icon: Icon, action: Action, enabled: bool, on: bool) -> bool {
    let button = egui::Button::new("").selected(on).min_size(Vec2::splat(TOOL)).frame_when_inactive(on);
    let resp = ui.add_enabled(enabled, button);
    resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::Button, enabled, on, action.label()));
    let color = ui.style().interact_selectable(&resp, on).text_color();
    icon.paint(ui.painter(), resp.rect, if enabled { color } else { ui.visuals().disable(color) });
    resp.on_hover_text(format!("{}  ({})", action.label(), action.shortcut())).clicked()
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

    /// The whole app without a window, worked by its accessible names.
    struct Ui {
        ctx: egui::Context,
        app: App,
        time: f64,
        /// Accessible name (or text) and where it is, of everything in the last frame.
        nodes: Vec<(String, Rect)>,
        closed: bool,
    }

    impl Ui {
        fn new(reported: f32) -> Ui {
            let ctx = egui::Context::default();
            ctx.enable_accesskit();
            let mut app = App::new(&eframe::CreationContext::_new_kittest(ctx.clone()), None);
            // (not this computer's display, nor its environment's overrides)
            app.probe = headroom::Probe::fixed(reported);
            app.presenter = Some(Presenter::test_hdr());
            app.manual_headroom = None;
            app.raw_hdr = false;
            app.slideshow = None;
            app.show_perf = false;
            let mut ui = Ui { ctx, app, time: 0.0, nodes: vec![], closed: false };
            ui.frames(vec![]);
            ui
        }

        /// A frame with `events`, then some for it all to settle.
        fn frames(&mut self, events: Vec<egui::Event>) {
            for events in [events, vec![], vec![], vec![]] {
                self.time += 0.1;
                let screen_rect = Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1000.0, 700.0)));
                let input = egui::RawInput { screen_rect, time: Some(self.time), events, ..Default::default() };
                let mut frame = eframe::Frame::_new_kittest();
                let out = self.ctx.run_ui(input, |ui| eframe::App::ui(&mut self.app, ui, &mut frame));
                self.closed |= out.viewport_output.values().flat_map(|v| &v.commands).any(|c| *c == egui::ViewportCommand::Close);
                if let Some(update) = out.platform_output.accesskit_update {
                    let name = |n: &egui::accesskit::Node| n.label().or(n.value()).map(str::to_string);
                    let rect = |n: &egui::accesskit::Node| {
                        n.bounds().map_or(Rect::NOTHING, |b| Rect::from_min_max(Pos2::new(b.x0 as f32, b.y0 as f32), Pos2::new(b.x1 as f32, b.y1 as f32)))
                    };
                    self.nodes = update.nodes.iter().filter_map(|(_, n)| Some((name(n)?, rect(n)))).collect();
                }
            }
        }

        fn find(&self, name: &str) -> Option<Rect> {
            self.nodes.iter().find(|(n, _)| n.contains(name)).map(|(_, r)| *r)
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
            self.frames(vec![egui::Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: Default::default() }]);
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
        for name in ["No photo open", "Open File…", "Open Folder…", "Previous", "Rotate Left", "Fit to Window", "Image Info", "Slideshow", "Full Screen", "HDR", "RAW"] {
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
    fn ui_hdr_menu_keeps_a_limit_above_the_display() {
        let mut ui = Ui::new(3.0434);
        ui.app.manual_headroom = Some(4.0);
        ui.frames(vec![]);
        assert!(ui.find("Display: HDR 3.0× · Manual limit: 4.0×").is_some(), "{:?}", ui.nodes);
        ui.click("HDR");
        assert!(ui.find("Display can show: 3.0× SDR white").is_some(), "{:?}", ui.nodes);
        assert!(ui.find("Using 3.0×").is_some(), "{:?}", ui.nodes);
        ui.key(K::H);
        assert_eq!((ui.app.manual_headroom, ui.app.headroom()), (Some(4.0), 3.0434));
        ui.key(K::Escape);
        assert!(ui.find("Display can show").is_none() && !ui.closed, "Esc only closes the menu");
        ui.key(K::A);
        ui.key(K::H);
        assert_eq!(ui.app.manual_headroom, None, "automatic is already all the display can show");
        ui.app.probe = headroom::Probe::fixed(1.0);
        ui.app.manual_headroom = Some(4.0);
        ui.frames(vec![]);
        ui.click("HDR");
        assert!(ui.find("No HDR headroom: highlights can't go above SDR white").is_some(), "{:?}", ui.nodes);
        assert_eq!((ui.app.manual_headroom, ui.app.headroom()), (Some(4.0), 1.0));
    }

    #[test]
    fn ui_raw_menu_says_why_it_is_off() {
        let mut ui = Ui::new(3.0);
        ui.click("RAW");
        assert!(ui.find("Develop RAWs in HDR").is_some() && ui.find("Turn it on to use").is_some(), "{:?}", ui.nodes);
        assert!(ui.find("Show preview while developing").is_some() && ui.find("Camera-like").is_some(), "{:?}", ui.nodes);
        ui.app.raw_hdr = true;
        ui.frames(vec![]);
        assert!(ui.find("These settings only affect RAW photos").is_some(), "{:?}", ui.nodes);
    }

    #[test]
    fn ui_hidden_bars_come_back() {
        let mut ui = Ui::new(3.0);
        for key in [K::T, K::G, K::M] {
            ui.key(key);
        }
        assert!(!ui.app.show_menu && !ui.app.show_toolbar && !ui.app.show_gallery);
        assert_eq!(ui.app.hint.as_ref().unwrap().0, "Menu Bar hidden · Press M to show");
        assert!(ui.find("HDR").is_none());
        ui.click_at(Pos2::new(60.0, 60.0), egui::PointerButton::Secondary);
        ui.click("Menu Bar");
        assert!(ui.app.show_menu && ui.find("HDR").is_some(), "{:?}", ui.nodes);
        ui.time += HINT_SECONDS;
        ui.frames(vec![]);
        assert!(ui.app.hint.is_none());
    }

    #[test]
    fn fonts_have_every_shortcut_and_label() {
        let ctx = egui::Context::default();
        let _ = ctx.run_ui(egui::RawInput::default(), |_| {});
        let font = egui::FontId::proportional(13.0);
        for a in [
            Action::Open, Action::OpenFolder, Action::Quit, Action::Prev, Action::Next, Action::First, Action::Last, Action::Fit, Action::Actual,
            Action::ZoomIn, Action::ZoomOut, Action::RotateLeft, Action::RotateRight, Action::HeadroomUp, Action::HeadroomDown, Action::Shortcuts,
        ] {
            for text in [a.label(), a.shortcut()] {
                assert!(ctx.fonts_mut(|f| f.has_glyphs(&font, text)), "{text:?} has characters the font doesn't");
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
        let text = |surface, l: Limits| Output::new(surface, l.value()).status(l);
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
        assert_eq!(bar_hint(Action::MenuBar, false, false).unwrap(), "Menu Bar hidden · Press M to show");
        assert_eq!(bar_hint(Action::Gallery, true, false), None);
        assert!(bar_hint(Action::Toolbar, true, true).unwrap().contains("outside full screen"));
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
        let order = [Back::Menu, Back::Problem, Back::Shortcuts, Back::Performance, Back::Slideshow, Back::Fullscreen];
        for first in 0..order.len() {
            assert_eq!(Back::next(std::array::from_fn(|i| (i >= first, order[i]))), order[first]);
        }
        assert_eq!(Back::next(order.map(|b| (false, b))), Back::Quit);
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
