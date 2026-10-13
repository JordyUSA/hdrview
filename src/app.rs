//! The viewer window: one image, zoom/pan, keyboard navigation, info overlay.

use std::path::PathBuf;

use egui::{Align2, Color32, Key as K, Pos2, Rect, Sense, Vec2};

use crate::decode::DecodeTarget;
use crate::files;
use crate::loader::{Key, Level, Loader};
use crate::present::{Draw, Presenter};

/// Decoded images kept in memory.
const CACHE_BUDGET: usize = 1536 << 20;
/// Neighbours decoded ahead on each side.
const PREFETCH: usize = 2;
/// Default display headroom (scRGB peak / SDR white). Linux reports none.
const DEFAULT_HEADROOM: f32 = 4.0;

pub struct App {
    files: Vec<PathBuf>,
    index: usize,
    loader: Loader,
    presenter: Option<Presenter>,
    /// Physical screen pixels per source pixel; `None` = fit to the window.
    scale: Option<f32>,
    /// The source point (0..1) at the centre of the view.
    center: Vec2,
    headroom: f32,
    show_info: bool,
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
        let headroom = std::env::var("HDRVIEW_HEADROOM").ok().and_then(|v| v.parse().ok()).filter(|h: &f32| *h >= 1.0).unwrap_or(DEFAULT_HEADROOM);
        let mut app = App {
            files: Vec::new(),
            index: 0,
            loader: Loader::new(cc.egui_ctx.clone(), CACHE_BUDGET),
            presenter,
            scale: None,
            center: Vec2::splat(0.5),
            headroom,
            show_info: false,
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

    /// The display's headroom as the decoders and shader see it (SDR surface: none).
    fn effective_headroom(&self) -> f32 {
        if self.presenter.as_ref().is_some_and(|p| p.hdr) { self.headroom } else { 1.0 }
    }

    fn target(&self, level: Level) -> DecodeTarget {
        DecodeTarget {
            fit: match level {
                Level::Fit => self.fit_box,
                Level::Full => None,
            },
            max_side: self.presenter.as_ref().map_or(8192, |p| p.max_side),
            headroom: self.effective_headroom(),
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

    fn set_headroom(&mut self, h: f32) {
        self.headroom = h.clamp(1.0, 64.0);
        // gain maps are rebuilt for the new headroom; everything else is unaffected
        self.loader.invalidate(|_, img| img.kind.is_gain_map());
    }

    fn handle_keys(&mut self, ctx: &egui::Context) {
        let (prev, next, home, end, fit, one, zin, zout, info, hup, hdown, full, esc, quit, open) = ctx.input(|i| {
            let p = |k| i.key_pressed(k);
            (
                p(K::ArrowLeft) || p(K::Backspace) || p(K::PageUp),
                p(K::ArrowRight) || p(K::Space) || p(K::PageDown),
                p(K::Home),
                p(K::End),
                p(K::Num0),
                p(K::Num1),
                p(K::Plus) || p(K::Equals),
                p(K::Minus),
                p(K::I),
                p(K::H) && !i.modifiers.shift,
                p(K::H) && i.modifiers.shift,
                p(K::F) || p(K::F11),
                p(K::Escape),
                p(K::Q),
                p(K::O) && i.modifiers.command,
            )
        });
        if prev {
            self.go(-1);
        }
        if next {
            self.go(1);
        }
        if home {
            self.go_to(0);
        }
        if end {
            self.go_to(self.files.len().saturating_sub(1));
        }
        if fit {
            self.reset_view();
        }
        if one {
            self.scale = Some(1.0);
        }
        if zin || zout {
            self.zoom_by(if zin { 1.25 } else { 0.8 }, None);
        }
        if info {
            self.show_info = !self.show_info;
        }
        if hup {
            self.set_headroom(self.headroom * 1.25);
        }
        if hdown {
            self.set_headroom(self.headroom / 1.25);
        }
        let fullscreen = ctx.input(|i| i.viewport().fullscreen.unwrap_or(false));
        if full {
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(!fullscreen));
        }
        if esc && fullscreen {
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(false));
        } else if esc || quit {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        if open && let Some(p) = rfd::FileDialog::new().add_filter("Images", files::EXTENSIONS).pick_file() {
            self.open(&p);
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

        egui::CentralPanel::default().frame(egui::Frame::NONE.fill(Color32::BLACK)).show(ui, |ui| self.view(ui));
    }
}

impl App {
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
            format!("{} × {}  {}  {}", img.source_width, img.source_height, img.format.to_uppercase(), img.kind.label()),
            format!("peak {:.2}× SDR white   decoded {}×{} in {:.0} ms", img.peak, img.width, img.height, img.decode_ms),
            format!("zoom {:.0} %{}", scale * 100.0, if loading_full { "  (loading full resolution…)" } else { "" }),
            format!(
                "display: {}   headroom {:.2}× (H / Shift+H)",
                if hdr { "HDR" } else { "SDR" },
                self.headroom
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
