//! The gallery, as ImageGlass shows it: the folder's thumbnails in a strip along the bottom, the
//! current one highlighted and kept in view; a click opens one. Thumbnails are made on their own
//! thread (a RAW's embedded preview, other files decoded at thumbnail size) and kept up to a
//! memory budget, the ones farthest from the current image going first.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, PoisonError};

use egui::{Align, Color32, Rect, Sense, Vec2};

use crate::decode::{self, DecodeTarget, HdrImage};

/// Thumbnail memory (ImageGlass's `GalleryCacheSizeInMb` default is 100).
const BUDGET: usize = 100 << 20;
/// Padding around a tile's picture, and the gap below for its name.
const PAD: f32 = 4.0;
const NAME_H: f32 = 16.0;

struct Done {
    index: usize,
    epoch: u64,
    result: Result<egui::ColorImage, String>,
}

#[derive(Default)]
struct Shared {
    queue: VecDeque<(usize, PathBuf, u32, u64)>,
    running: HashSet<usize>,
}

enum Thumb {
    Ready(egui::TextureHandle),
    Failed,
}

pub struct Gallery {
    shared: Arc<(Mutex<Shared>, Condvar)>,
    rx: Receiver<Done>,
    thumbs: HashMap<usize, Thumb>,
    /// Bumped on a new folder or thumbnail size: results in flight are dropped.
    epoch: Arc<AtomicU64>,
    /// Pixel size thumbnails are made at.
    side: u32,
    /// The current image last frame (scrolled into view when it changes).
    shown: Option<usize>,
}

impl Gallery {
    pub fn new(ctx: &egui::Context) -> Gallery {
        let shared: Arc<(Mutex<Shared>, Condvar)> = Arc::default();
        let (tx, rx) = channel();
        let epoch: Arc<AtomicU64> = Arc::default();
        let (sh, ep, ctx) = (shared.clone(), epoch.clone(), ctx.clone());
        if let Err(e) = std::thread::Builder::new().name("thumbnails".into()).spawn(move || worker(&sh, &tx, &ep, &ctx)) {
            log::error!("thumbnail thread: {e}");
        }
        Gallery { shared, rx, thumbs: HashMap::new(), epoch, side: 0, shown: None }
    }

    /// Forget every thumbnail (a new list of files).
    pub fn clear(&mut self) {
        self.epoch.fetch_add(1, Ordering::AcqRel);
        self.thumbs.clear();
        self.shown = None;
        let mut sh = self.shared.0.lock().unwrap_or_else(PoisonError::into_inner);
        sh.queue.clear();
        sh.running.clear();
    }

    /// The strip's height in points for thumbnails of `size` points.
    pub fn height(size: f32, names: bool) -> f32 {
        size + 2.0 * PAD + if names { NAME_H } else { 0.0 } + 2.0
    }

    /// Draw the strip of `files` (thumbnails `size` points, names under them if `names`), the
    /// `current` one highlighted; returns the one clicked.
    pub fn ui(&mut self, ui: &mut egui::Ui, files: &[PathBuf], current: usize, size: f32, names: bool) -> Option<usize> {
        self.receive(ui.ctx());
        let side = ((size * ui.ctx().pixels_per_point()).ceil() as u32).next_multiple_of(64).max(128);
        if side != self.side {
            self.clear();
            self.side = side;
        }
        let tile = Vec2::new(size + 2.0 * PAD, size + 2.0 * PAD + if names { NAME_H } else { 0.0 });
        let n = files.len();
        let mut clicked = None;
        let mut wanted = Vec::new();
        egui::ScrollArea::horizontal().auto_shrink(false).show_viewport(ui, |ui, viewport| {
            ui.set_width(tile.x * n as f32);
            ui.set_height(tile.y);
            let origin = ui.max_rect().min;
            let rect_of = |i: usize| Rect::from_min_size(origin + Vec2::new(i as f32 * tile.x, 0.0), tile);
            if self.shown != Some(current) && current < n {
                ui.scroll_to_rect(rect_of(current), Some(Align::Center));
                self.shown = Some(current);
            }
            let first = (viewport.min.x / tile.x).floor().max(0.0) as usize;
            let last = ((viewport.max.x / tile.x).ceil() as usize).min(n);
            // the visible ones, then a screenful either side
            let span = last.saturating_sub(first).max(1);
            wanted.extend(first..last);
            for d in 1..=span {
                wanted.extend([last + d - 1, first.wrapping_sub(d)].into_iter().filter(|i| *i < n));
            }
            let visuals = ui.visuals().clone();
            for (i, path) in files.iter().enumerate().take(last).skip(first) {
                let rect = rect_of(i);
                let resp = ui.interact(rect, ui.id().with(("thumb", i)), Sense::click());
                let name = path.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                resp.widget_info(|| egui::WidgetInfo::selected(egui::WidgetType::SelectableLabel, true, i == current, &name));
                let painter = ui.painter();
                if i == current {
                    painter.rect_filled(rect.shrink(1.0), 4.0, visuals.selection.bg_fill);
                } else if resp.hovered() {
                    painter.rect_filled(rect.shrink(1.0), 4.0, visuals.widgets.hovered.weak_bg_fill);
                }
                let frame = Rect::from_min_size(rect.min + Vec2::splat(PAD), Vec2::splat(size));
                match self.thumbs.get(&i) {
                    Some(Thumb::Ready(tex)) => {
                        let ts = tex.size_vec2();
                        let fit = (size / ts.x).min(size / ts.y);
                        let r = Rect::from_center_size(frame.center(), ts * fit);
                        painter.image(tex.id(), r, Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), Color32::WHITE);
                    }
                    Some(Thumb::Failed) => {
                        let color = if i == current { visuals.selection.stroke.color } else { Color32::GRAY };
                        painter.text(frame.center(), egui::Align2::CENTER_CENTER, "?", egui::FontId::proportional(size * 0.3), color);
                    }
                    None => {
                        painter.rect_filled(frame.shrink(size * 0.1), 2.0, Color32::from_gray(40));
                    }
                }
                if names {
                    let color = if i == current { visuals.selection.stroke.color } else { visuals.text_color() };
                    let mut job = egui::text::LayoutJob::single_section(
                        name.clone(),
                        egui::TextFormat { font_id: egui::FontId::proportional(11.0), color, ..Default::default() },
                    );
                    job.wrap = egui::text::TextWrapping { max_width: tile.x - 2.0 * PAD, max_rows: 1, break_anywhere: true, overflow_character: Some('…') };
                    job.halign = Align::Center;
                    let galley = ui.fonts_mut(|f| f.layout_job(job));
                    painter.galley(egui::pos2(rect.center().x, frame.max.y + PAD * 0.5), galley, Color32::WHITE);
                }
                if resp.has_focus() {
                    ui.painter().rect_stroke(rect.shrink(1.0), 4.0, egui::Stroke::new(2.0, Color32::WHITE), egui::StrokeKind::Inside);
                }
                if resp.on_hover_text(name).clicked() {
                    clicked = Some(i);
                }
            }
        });
        self.request(&wanted, files);
        self.evict(current, &wanted);
        clicked
    }

    fn receive(&mut self, ctx: &egui::Context) {
        let epoch = self.epoch.load(Ordering::Acquire);
        while let Ok(done) = self.rx.try_recv() {
            if done.epoch != epoch {
                continue;
            }
            let thumb = match done.result {
                Ok(img) => Thumb::Ready(ctx.load_texture(format!("thumb-{}", done.index), img, egui::TextureOptions {
                    mipmap_mode: Some(egui::TextureFilter::Linear),
                    ..egui::TextureOptions::LINEAR
                })),
                Err(e) => {
                    log::debug!("thumbnail {}: {e}", done.index);
                    Thumb::Failed
                }
            };
            self.thumbs.insert(done.index, thumb);
        }
    }

    /// Queue exactly `wanted` (most important first) that aren't made or being made.
    fn request(&mut self, wanted: &[usize], files: &[PathBuf]) {
        let epoch = self.epoch.load(Ordering::Acquire);
        let (lock, cv) = &*self.shared;
        let mut sh = lock.lock().unwrap_or_else(PoisonError::into_inner);
        sh.queue.clear();
        for &i in wanted {
            if !self.thumbs.contains_key(&i) && !sh.running.contains(&i) {
                sh.queue.push_back((i, files[i].clone(), self.side, epoch));
            }
        }
        if !sh.queue.is_empty() {
            cv.notify_all();
        }
    }

    /// Over budget: drop the thumbnails farthest from `current` that aren't `wanted`.
    fn evict(&mut self, current: usize, wanted: &[usize]) {
        let bytes = |t: &Thumb| match t {
            Thumb::Ready(tex) => tex.byte_size(),
            Thumb::Failed => 0,
        };
        let mut total: usize = self.thumbs.values().map(bytes).sum();
        if total <= BUDGET {
            return;
        }
        let keep: HashSet<usize> = wanted.iter().copied().collect();
        let mut far: Vec<usize> = self.thumbs.keys().copied().filter(|i| !keep.contains(i)).collect();
        far.sort_by_key(|i| std::cmp::Reverse(i.abs_diff(current)));
        for i in far {
            if total <= BUDGET {
                break;
            }
            if let Some(t) = self.thumbs.remove(&i) {
                total -= bytes(&t);
            }
        }
    }
}

fn worker(shared: &(Mutex<Shared>, Condvar), tx: &Sender<Done>, epoch: &AtomicU64, ctx: &egui::Context) {
    let (lock, cv) = shared;
    loop {
        let (index, path, side, job_epoch) = {
            let mut sh = lock.lock().unwrap_or_else(PoisonError::into_inner);
            loop {
                if let Some(job) = sh.queue.pop_front() {
                    sh.running.insert(job.0);
                    break job;
                }
                sh = cv.wait(sh).unwrap_or_else(PoisonError::into_inner);
            }
        };
        let result = if job_epoch == epoch.load(Ordering::Acquire) { thumbnail(&path, side) } else { Err("dropped".into()) };
        lock.lock().unwrap_or_else(PoisonError::into_inner).running.remove(&index);
        if tx.send(Done { index, epoch: job_epoch, result }).is_err() {
            return;
        }
        ctx.request_repaint();
    }
}

/// `path` fitted within `side`² as sRGB (a RAW's embedded preview; HDR rolled off to white).
fn thumbnail(path: &Path, side: u32) -> Result<egui::ColorImage, String> {
    let target = DecodeTarget { fit: Some((side, side)), max_side: 4096, raw_hdr: None };
    let img = decode::decode_file(path, &target)?;
    log::debug!("thumbnail {} {}x{} in {:.0} ms", path.display(), img.width, img.height, img.decode_ms);
    Ok(to_srgb8(&img))
}

fn to_srgb8(img: &HdrImage) -> egui::ColorImage {
    let size = [img.width as usize, img.height as usize];
    if let Some(a) = &img.animation
        && let Some(f) = a.frames.first()
    {
        return egui::ColorImage::from_rgba_unmultiplied(size, f);
    }
    let m = img.to_srgb;
    let room = img.roll_off_room(1.0);
    let knee = 1.0 - room;
    let encode = |v: f32| {
        let v = v.clamp(0.0, 1.0);
        let e = if v <= 0.003_130_8 { v * 12.92 } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 };
        (e * 255.0 + 0.5) as u8
    };
    let rgba: Vec<u8> = img
        .rgba
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|p| {
            let c = [0, 1, 2].map(|i| half::f16::from_bits(p[i]).to_f32());
            let c = decode::hdr_tf::mat_apply(&m, c).map(|v| v.max(0.0));
            // as the shader does for an SDR display: ease highlights that don't fit into white, hue kept
            let peak = c[0].max(c[1]).max(c[2]);
            let k = if room > 0.0 && peak > knee { (knee + room * (1.0 - (-(peak - knee) / room).exp())) / peak } else { 1.0 };
            let [r, g, b] = c.map(|v| encode(v * k));
            [r, g, b, 255]
        })
        .collect();
    egui::ColorImage::from_rgba_unmultiplied(size, &rgba)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::HdrKind;

    #[test]
    fn thumbnails_keep_sdr_white_and_ease_hdr() {
        let sdr = to_srgb8(&HdrImage::test_row(HdrKind::Sdr, &[[1.0; 3]]));
        assert_eq!(sdr.pixels[0], Color32::WHITE);
        let hdr = to_srgb8(&HdrImage::test_row(HdrKind::Pq, &[[4.0; 3], [1.0; 3]]));
        assert!(hdr.pixels[1].r() < 255 && hdr.pixels[1].r() < hdr.pixels[0].r(), "{:?}", hdr.pixels);
    }
}
