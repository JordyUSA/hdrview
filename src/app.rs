//! The viewer window: menu bar, one image, zoom/pan, keyboard navigation, info overlay.

use std::path::PathBuf;

use egui::{Align2, Color32, Key as K, Pos2, Rect, Sense, Vec2};

use crate::decode::{DecodeTarget, gainmap};
use crate::files;
use crate::headroom;
use crate::loader::{Key, Level, Loader};
use crate::present::{Draw, Presenter};

/// Decoded images kept in memory.
const CACHE_BUDGET: usize = 256 << 20;
/// Neighbours decoded ahead on each side.
const PREFETCH: usize = 2;
/// Slideshow interval.
const SLIDESHOW_SECONDS: f64 = 4.0;
/// Display headroom (scRGB peak / SDR white) until the compositor reports one.
const DEFAULT_HEADROOM: f32 = 4.0;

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
    Fullscreen,
    Slideshow,
    Info,
    MenuBar,
    HeadroomUp,
    HeadroomDown,
    HeadroomAuto,
    Shortcuts,
}

impl Action {
    fn label(self) -> &'static str {
        match self {
            Action::Open => "Open…",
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
            Action::Fullscreen => "Full Screen",
            Action::Slideshow => "Slideshow",
            Action::Info => "Image Info",
            Action::MenuBar => "Menu Bar",
            Action::HeadroomUp => "Brighter Highlights",
            Action::HeadroomDown => "Dimmer Highlights",
            Action::HeadroomAuto => "Automatic (from display)",
            Action::Shortcuts => "Keyboard Shortcuts",
        }
    }

    fn shortcut(self) -> &'static str {
        match self {
            Action::Open => "Ctrl+O",
            Action::OpenFolder => "Ctrl+Shift+O",
            Action::Quit => "Q",
            Action::Prev => "←",
            Action::Next => "→",
            Action::First => "Home",
            Action::Last => "End",
            Action::Fit => "0",
            Action::Actual => "1",
            Action::ZoomIn => "+",
            Action::ZoomOut => "−",
            Action::Fullscreen => "F",
            Action::Slideshow => "S",
            Action::Info => "I",
            Action::MenuBar => "M",
            Action::HeadroomUp => "H",
            Action::HeadroomDown => "Shift+H",
            Action::HeadroomAuto => "A",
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
            (Action::Fullscreen, p(K::F) || p(K::F11)),
            (Action::Slideshow, p(K::S)),
            (Action::Info, p(K::I)),
            (Action::MenuBar, p(K::M)),
            (Action::HeadroomUp, p(K::H) && !shift),
            (Action::HeadroomDown, p(K::H) && shift),
            (Action::HeadroomAuto, p(K::A)),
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
    show_info: bool,
    show_menu: bool,
    show_shortcuts: bool,
    /// Slideshow: seconds per image, and when the current one appeared (`None` = off).
    slideshow: Option<(f64, f64)>,
    /// Actions picked in the menu this frame (run after the menu closes).
    queued: Vec<Action>,
    /// Screen size in physical pixels: the `Fit` decode size.
    fit_box: Option<(u32, u32)>,
    /// Geometry of the last frame (keyboard zoom needs it).
    last: Option<Geometry>,
    title: String,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, start: Option<PathBuf>) -> App {
        cc.egui_ctx.set_visuals(egui::Visuals::dark());
        let presenter = Presenter::new(cc.wgpu_render_state.as_ref());
        let manual_headroom = std::env::var("HDRVIEW_HEADROOM").ok().and_then(|v| v.parse().ok()).filter(|h: &f32| *h >= 1.0);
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
            show_info: false,
            show_menu: true,
            show_shortcuts: false,
            slideshow: std::env::var("HDRVIEW_SLIDESHOW").ok().and_then(|v| v.parse::<f64>().ok()).filter(|s| *s > 0.0).map(|s| (s, 0.0)),
            queued: Vec::new(),
            fit_box: None,
            last: None,
            title: String::new(),
        };
        if let Some(p) = start {
            app.open(&p);
        }
        app
    }

    fn open(&mut self, path: &std::path::Path) {
        let (files, index) = files::list(path);
        self.files = files;
        self.index = index;
        self.loader.clear();
        self.reset_view();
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
    }

    fn go_to(&mut self, index: usize) {
        if index < self.files.len() {
            self.index = index;
            self.reset_view();
        }
    }

    /// The headroom in use: the user's, else the display's, else a guess.
    fn headroom(&self) -> f32 {
        self.manual_headroom.or(self.probe.get()).unwrap_or(DEFAULT_HEADROOM)
    }

    /// The headroom as the decoders and shader see it (an SDR surface has none).
    fn effective_headroom(&self) -> f32 {
        if self.presenter.as_ref().is_some_and(|p| p.hdr) { self.headroom() } else { 1.0 }
    }


    fn target(&self, level: Level) -> DecodeTarget {
        DecodeTarget {
            fit: match level {
                Level::Fit => self.fit_box,
                Level::Full => None,
            },
            max_side: self.presenter.as_ref().map_or(8192, |p| p.max_side),
        }
    }

    /// Ask the loader for the current image (at `need_full` resolution too) and its neighbours.
    fn request(&mut self, need_full: bool) {
        let n = self.files.len();
        if n == 0 || self.fit_box.is_none() {
            return;
        }
        let mut keys = vec![(Key { index: self.index, level: Level::Fit }, self.files[self.index].clone())];
        if need_full {
            keys.push((Key { index: self.index, level: Level::Full }, self.files[self.index].clone()));
        }
        for d in 1..=PREFETCH.min(n / 2) {
            for i in [(self.index + d) % n, (self.index + n - d) % n] {
                keys.push((Key { index: i, level: Level::Fit }, self.files[i].clone()));
            }
        }
        keys.dedup_by_key(|(k, _)| *k);
        let targets = (self.target(Level::Fit), self.target(Level::Full));
        self.loader.want(&keys, |l| if l == Level::Fit { targets.0 } else { targets.1 });
    }

    fn set_manual_headroom(&mut self, h: Option<f32>) {
        self.manual_headroom = h.map(|h| h.clamp(1.0, 100.0));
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
            Action::Fullscreen => ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(!fullscreen)),
            Action::Slideshow => {
                let now = ctx.input(|i| i.time);
                self.slideshow = match self.slideshow {
                    Some(_) => None,
                    None => Some((SLIDESHOW_SECONDS, now)),
                };
            }
            Action::Info => self.show_info = !self.show_info,
            Action::MenuBar => self.show_menu = !self.show_menu,
            Action::HeadroomUp => self.set_manual_headroom(Some(self.headroom() * 1.25)),
            Action::HeadroomDown => self.set_manual_headroom(Some(self.headroom() / 1.25)),
            Action::HeadroomAuto => self.set_manual_headroom(None),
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
            if self.show_shortcuts {
                self.show_shortcuts = false;
            } else if fullscreen {
                ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
            } else {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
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
        self.update_title(&ctx);

        let fullscreen = ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
        if self.show_menu && !fullscreen {
            egui::Panel::top("menu").show(ui, |ui| self.menu_bar(ui));
        }
        egui::CentralPanel::default().frame(egui::Frame::NONE.fill(Color32::BLACK)).show(ui, |ui| self.view(ui));
        self.shortcuts_window(&ctx);
        for a in std::mem::take(&mut self.queued) {
            self.run(&ctx, a);
        }
        self.advance_slideshow(&ctx);
    }
}

impl App {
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

    fn headroom_source(&self) -> &'static str {
        match (self.manual_headroom, self.probe.get()) {
            (Some(_), _) => "manual",
            (None, Some(_)) => "from display",
            (None, None) => "assumed",
        }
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
                self.item(ui, Action::Fullscreen, true);
                self.check_item(ui, Action::Slideshow, self.slideshow.is_some());
                self.check_item(ui, Action::Info, self.show_info);
                self.check_item(ui, Action::MenuBar, self.show_menu);
            });
            ui.menu_button("Go", |ui| {
                self.item(ui, Action::Prev, has);
                self.item(ui, Action::Next, has);
                ui.separator();
                self.item(ui, Action::First, has);
                self.item(ui, Action::Last, has);
            });
            ui.menu_button("HDR", |ui| self.hdr_menu(ui));
            ui.menu_button("Help", |ui| {
                self.item(ui, Action::Shortcuts, true);
                ui.separator();
                ui.label(format!("hdrview {}", env!("CARGO_PKG_VERSION")));
            });
            // right side: the file and the HDR state, at a glance
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let hdr = self.presenter.as_ref().is_some_and(|p| p.hdr);
                let badge = if hdr { format!("HDR {:.1}×", self.headroom()) } else { "SDR".into() };
                ui.label(egui::RichText::new(badge).color(if hdr { Color32::from_rgb(255, 200, 80) } else { Color32::GRAY }));
                if has {
                    ui.label(egui::RichText::new(format!("{}  {}/{}", self.file_name(), self.index + 1, self.files.len())).color(Color32::GRAY));
                }
            });
        });
    }

    fn hdr_menu(&mut self, ui: &mut egui::Ui) {
        let hdr = self.presenter.as_ref().is_some_and(|p| p.hdr);
        ui.label(if hdr { "Output: HDR (scRGB surface)" } else { "Output: SDR (no HDR surface offered)" });
        ui.separator();
        ui.label("Highlight headroom (peak ÷ SDR white):");
        let auto = self.manual_headroom.is_none();
        let auto_text = match self.probe.get() {
            Some(h) => format!("Automatic: display reports {h:.2}×"),
            None => format!("Automatic: not reported, using {DEFAULT_HEADROOM}×"),
        };
        if ui.radio(auto, auto_text).clicked() {
            self.queued.push(Action::HeadroomAuto);
        }
        let mut manual = self.headroom();
        ui.horizontal(|ui| {
            if ui.radio(!auto, "Manual").clicked() && auto {
                self.manual_headroom = Some(manual);
            }
            let slider = egui::Slider::new(&mut manual, 1.0..=100.0).logarithmic(true).suffix("×").max_decimals(2);
            if ui.add(slider).changed() {
                self.manual_headroom = Some(manual);
            }
        });
        ui.separator();
        self.item(ui, Action::HeadroomUp, hdr);
        self.item(ui, Action::HeadroomDown, hdr);
        self.item(ui, Action::HeadroomAuto, hdr && !auto);
    }

    fn shortcuts_window(&mut self, ctx: &egui::Context) {
        let mut open = self.show_shortcuts;
        egui::Window::new("Keyboard Shortcuts").open(&mut open).collapsible(false).resizable(false).show(ctx, |ui| {
            egui::Grid::new("keys").num_columns(2).spacing([24.0, 4.0]).show(ui, |ui| {
                let rows = [
                    ("Previous / next", "← →  Backspace Space  PgUp PgDn"),
                    ("First / last", "Home  End"),
                    ("Zoom", "Mouse wheel (at cursor)  + −"),
                    ("Fit / 100 %", "0  1  Double-click"),
                    ("Pan", "Drag"),
                    ("Full screen", "F  F11  (Esc leaves)"),
                    ("Slideshow", "S"),
                    ("Image info", "I"),
                    ("Menu bar", "M"),
                    ("Highlight headroom", "H  Shift+H  (A = automatic)"),
                    ("Open file / folder", "Ctrl+O  Ctrl+Shift+O"),
                    ("Quit", "Q  Esc"),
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
    /// monitor is known; Wayland reports it a few frames in). Growing it re-decodes those.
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
                self.loader.invalidate(|k, _| k.level == Level::Fit);
            }
            // wait briefly for the monitor rather than decode everything twice
            None if monitor.is_none() && ctx.input(|i| i.time) < 0.3 => ctx.request_repaint_after(std::time::Duration::from_millis(20)),
            None => self.fit_box = Some((w, h)),
        }
    }

    fn update_title(&mut self, ctx: &egui::Context) {
        let title = match self.files.get(self.index) {
            Some(p) => format!(
                "{} ({}/{}) — hdrview",
                p.file_name().map(|n| n.to_string_lossy()).unwrap_or_default(),
                self.index + 1,
                self.files.len()
            ),
            None => "hdrview".into(),
        };
        if title != self.title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.title = title;
        }
    }

    fn view(&mut self, ui: &mut egui::Ui) {
        let view = ui.max_rect();
        let resp = ui.allocate_rect(view, Sense::click_and_drag());
        let ppp = ui.ctx().pixels_per_point();

        if self.files.is_empty() {
            self.request(false);
            ui.painter().text(view.center(), Align2::CENTER_CENTER, "Open an image with Ctrl+O", egui::FontId::proportional(18.0), Color32::GRAY);
            return;
        }

        let fit_key = Key { index: self.index, level: Level::Fit };
        let full_key = Key { index: self.index, level: Level::Full };
        let fit = self.loader.get(fit_key);
        let full = self.loader.get(full_key);
        let Some((_, any)) = full.clone().or_else(|| fit.clone()) else {
            self.request(false);
            let msg = match self.loader.error(self.index) {
                Some(e) => format!("Can't open {}:\n{e}", self.file_name()),
                None => "Loading…".into(),
            };
            ui.painter().text(view.center(), Align2::CENTER_CENTER, msg, egui::FontId::proportional(18.0), Color32::GRAY);
            self.last = None;
            return;
        };

        // geometry: physical pixels per source pixel
        let src = Vec2::new(any.source_width as f32, any.source_height as f32);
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
        let need_full = fit.as_ref().is_some_and(|(_, f)| (src.x * s) > f.width as f32 * 1.01);
        self.request(need_full);

        let (id, img) = match (&full, &fit) {
            (Some(f), _) => f.clone(),
            (None, Some(f)) => f.clone(),
            (None, None) => return,
        };
        if visible.width() > 0.0 && visible.height() > 0.0 {
            let uv = [
                (visible.min.x - rect.min.x) / size.x,
                (visible.min.y - rect.min.y) / size.y,
                (visible.max.x - rect.min.x) / size.x,
                (visible.max.y - rect.min.y) / size.y,
            ];
            let texel_per_px = img.width as f32 / (size.x * ppp);
            if let Some(p) = &self.presenter {
                let draw = Draw { key: id, image: &img, uv, headroom: self.effective_headroom(), nearest: texel_per_px < 0.5 };
                p.paint(ui.painter(), visible, draw);
            }
        }

        if self.show_info {
            self.info_overlay(ui, view, &img, s, need_full && full.is_none());
        }
    }

    fn file_name(&self) -> String {
        self.files.get(self.index).and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    }

    fn info_overlay(&self, ui: &egui::Ui, view: Rect, img: &crate::decode::HdrImage, scale: f32, loading_full: bool) {
        let hdr = self.presenter.as_ref().is_some_and(|p| p.hdr);
        let lines = [
            format!("{}  ({}/{})", self.file_name(), self.index + 1, self.files.len()),
            format!(
                "{} × {}  {}  {}{}",
                img.source_width,
                img.source_height,
                img.format.to_uppercase(),
                img.kind.label(),
                img.gain.as_ref().map_or(String::new(), |g| format!(", shown at {:.0} %", 100.0 * gainmap::weight(&g.meta, self.effective_headroom())))
            ),
            format!("peak {:.2}× SDR white   decoded {}×{} in {:.0} ms", img.peak, img.width, img.height, img.decode_ms),
            format!("zoom {:.0} %{}", scale * 100.0, if loading_full { "  (loading full resolution…)" } else { "" }),
            format!(
                "display: {}   headroom {:.2}× ({})",
                if hdr { "HDR" } else { "SDR" },
                self.headroom(),
                self.headroom_source()
            ),
        ];
        let text = lines.join("\n");
        let font = egui::FontId::monospace(13.0);
        let galley = ui.painter().layout_no_wrap(text, font, Color32::from_gray(220));
        let pos = view.min + Vec2::splat(12.0);
        let bg = Rect::from_min_size(pos, galley.size()).expand(8.0);
        ui.painter().rect_filled(bg, 6.0, Color32::from_black_alpha(170));
        ui.painter().galley(pos, galley, Color32::WHITE);
    }
}
