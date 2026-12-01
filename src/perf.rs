//! The performance panel, under the photo: how long each image took to load
//! completely (from when it was asked for until it is on screen in full quality, a RAW developed),
//! and the process's memory (resident RAM and swap, from `/proc/self/status`).

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use egui::{Color32, RichText, Stroke, Vec2};

/// Loads remembered.
const KEEP: usize = 500;
/// Memory sampled this often while the panel is open, and the graph's span.
const SAMPLE: Duration = Duration::from_millis(250);
const GRAPH: Duration = Duration::from_secs(60);
/// Rows in the list of recent loads.
const ROWS: usize = 10;

const RAM_COLOR: Color32 = Color32::from_rgb(90, 160, 255);
const SWAP_COLOR: Color32 = Color32::from_rgb(255, 150, 70);

/// The process's memory, bytes.
#[derive(Clone, Copy, Debug, Default)]
pub struct Mem {
    pub ram: u64,
    pub swap: u64,
    /// The most RAM it has held.
    pub peak: u64,
}

impl Mem {
    pub fn read() -> Mem {
        let Ok(s) = std::fs::read_to_string("/proc/self/status") else { return Mem::default() };
        let kb = |key: &str| {
            s.lines()
                .find_map(|l| l.strip_prefix(key))
                .and_then(|v| v.trim().trim_end_matches("kB").trim().parse::<u64>().ok())
                .map_or(0, |k| k * 1024)
        };
        Mem { ram: kb("VmRSS:"), swap: kb("VmSwap:"), peak: kb("VmHWM:") }
    }
}

struct Load {
    name: String,
    /// To the first picture (a RAW's embedded preview), when that came before the complete one.
    first_ms: Option<f64>,
    ms: f64,
    failed: bool,
}

struct Pending {
    index: usize,
    path: PathBuf,
    since: Instant,
    first: Option<Instant>,
    done: bool,
}

pub struct Perf {
    pending: Option<Pending>,
    loads: VecDeque<Load>,
    /// Images left before they had loaded completely.
    skipped: usize,
    mem: VecDeque<(Instant, Mem)>,
}

impl Perf {
    pub fn new() -> Perf {
        Perf { pending: None, loads: VecDeque::new(), skipped: 0, mem: VecDeque::new() }
    }

    /// The image asked for now (call whenever it may have changed): a different one starts the clock.
    pub fn track(&mut self, current: Option<(usize, &Path)>) {
        let same = match (&self.pending, current) {
            (Some(p), Some((i, path))) => p.index == i && p.path == path,
            (None, None) => true,
            _ => false,
        };
        if same {
            return;
        }
        if self.pending.as_ref().is_some_and(|p| !p.done) {
            self.skipped += 1;
        }
        self.pending = current.map(|(index, path)| Pending { index, path: path.to_path_buf(), since: Instant::now(), first: None, done: false });
    }

    /// The view showed the current image: `complete` once in full quality (or failed to load).
    pub fn shown(&mut self, complete: bool, failed: bool) {
        let Some(p) = &mut self.pending else { return };
        if p.done {
            return;
        }
        let now = Instant::now();
        if !complete {
            p.first.get_or_insert(now);
            return;
        }
        p.done = true;
        let ms = |t: Instant| t.duration_since(p.since).as_secs_f64() * 1000.0;
        let name = p.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        log::debug!("loaded {name} in {:.0} ms (first picture {:?} ms)", ms(now), p.first.map(|t| ms(t).round()));
        self.loads.push_front(Load { name, first_ms: p.first.map(ms), ms: ms(now), failed });
        self.loads.truncate(KEEP);
    }

    fn reset(&mut self) {
        self.loads.clear();
        self.skipped = 0;
        self.mem.clear();
    }

    /// The least room for the panel and the photo.
    pub const ROOM: f32 = 170.0;

    /// How high the panel is where there are `available` points: some are left for the photo.
    pub fn height(available: f32) -> f32 {
        (available * 0.45).clamp(90.0, 320.0).min((available - 80.0).max(60.0))
    }

    /// Sample the memory (when due) and draw the panel's contents; returns whether it stays open.
    pub fn ui(&mut self, ui: &mut egui::Ui, app: &str, load_ahead: &mut bool) -> bool {
        let now = Instant::now();
        if self.mem.front().is_none_or(|(t, _)| now.duration_since(*t) >= SAMPLE) {
            self.mem.push_front((now, Mem::read()));
            while self.mem.back().is_some_and(|(t, _)| now.duration_since(*t) > GRAPH) {
                self.mem.pop_back();
            }
        }
        ui.ctx().request_repaint_after(SAMPLE);

        let mut open = true;
        // values stand out from their (weak) headings
        ui.visuals_mut().widgets.noninteractive.fg_stroke.color = Color32::from_gray(180);
        ui.horizontal(|ui| {
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let close = ui.button("✖").on_hover_text("Close");
                close.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, "Close"));
                if close.clicked() {
                    open = false;
                }
                if ui.button("Reset").clicked() {
                    self.reset();
                }
                ui.checkbox(load_ahead, "Load ahead")
                    .on_hover_text("Decode the neighbouring images ahead and keep visited ones; off, every image loads from scratch");
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.add(egui::Label::new(RichText::new(format!("⏱ Performance — {app}")).strong().size(16.0)).truncate());
                });
            });
        });
        ui.separator();
        // (the graph takes what is left below the numbers)
        let graph = (ui.available_height() - 120.0).max(60.0);
        egui::ScrollArea::vertical().auto_shrink(false).min_scrolled_height(0.0).show(ui, |ui| {
            // side by side, where the numbers have room for it
            if ui.available_width() >= 640.0 {
                ui.columns(2, |cols| {
                    self.loads_ui(&mut cols[0]);
                    self.memory_ui(&mut cols[1], graph);
                });
            } else {
                self.loads_ui(ui);
                ui.separator();
                self.memory_ui(ui, graph);
            }
        });
        open
    }

    fn loads_ui(&self, ui: &mut egui::Ui) {
        ui.label(RichText::new("Image load: asked for until complete on screen").strong());
        let done: Vec<f64> = self.loads.iter().filter(|l| !l.failed).map(|l| l.ms).collect();
        match self.loads.front() {
            Some(l) => {
                ui.label(RichText::new(ms_text(l.ms)).size(28.0).strong().color(Color32::WHITE));
                ui.label(RichText::new(&l.name).weak());
            }
            None => {
                ui.label(RichText::new("—").size(28.0));
                ui.label(RichText::new("flip through some images").weak());
            }
        }
        if !done.is_empty() {
            let mut sorted = done.clone();
            sorted.sort_by(f64::total_cmp);
            let mean = done.iter().sum::<f64>() / done.len() as f64;
            let median = sorted[sorted.len() / 2];
            egui::Grid::new("perf-stats").num_columns(5).spacing([16.0, 2.0]).show(ui, |ui| {
                for h in ["images", "mean", "median", "min", "max"] {
                    ui.label(RichText::new(h).weak());
                }
                ui.end_row();
                ui.label(format!("{}", done.len()));
                for v in [mean, median, sorted[0], sorted[sorted.len() - 1]] {
                    ui.label(ms_text(v));
                }
                ui.end_row();
            });
        }
        if self.skipped > 0 {
            ui.label(RichText::new(format!("{} left before they had loaded (not counted)", self.skipped)).weak());
        }
        ui.add_space(6.0);
        // (the times stay in view beside long names)
        let names = (ui.available_width() - 180.0).max(60.0);
        egui::Grid::new("perf-loads").num_columns(3).striped(true).spacing([16.0, 2.0]).show(ui, |ui| {
            ui.label(RichText::new("file").weak());
            ui.label(RichText::new("first picture").weak());
            ui.label(RichText::new("complete").weak());
            ui.end_row();
            for l in self.loads.iter().take(ROWS) {
                ui.horizontal(|ui| {
                    ui.set_max_width(names);
                    ui.add(egui::Label::new(&l.name).truncate()).on_hover_text(&l.name);
                });
                ui.label(l.first_ms.map_or("—".into(), ms_text));
                ui.label(if l.failed { "failed".into() } else { ms_text(l.ms) });
                ui.end_row();
            }
        });
    }

    fn memory_ui(&self, ui: &mut egui::Ui, graph: f32) {
        ui.label(RichText::new("Memory: RAM + swap (this process)").strong());
        let m = self.mem.front().map_or_else(Mem::default, |(_, m)| *m);
        ui.label(RichText::new(mb(m.ram + m.swap)).size(28.0).strong().color(Color32::WHITE));
        egui::Grid::new("perf-mem").num_columns(4).spacing([16.0, 2.0]).show(ui, |ui| {
            ui.label(RichText::new("RAM").color(RAM_COLOR));
            ui.label(RichText::new("swap").color(SWAP_COLOR));
            ui.label(RichText::new("peak RAM").weak());
            ui.label(RichText::new("peak in graph").weak());
            ui.end_row();
            let shown_peak = self.mem.iter().map(|(_, m)| m.ram + m.swap).max().unwrap_or(0);
            for v in [m.ram, m.swap, m.peak, shown_peak] {
                ui.label(mb(v));
            }
            ui.end_row();
        });
        ui.add_space(6.0);
        self.graph(ui, graph);
    }

    /// RAM and swap stacked over the last [`GRAPH`], newest at the right.
    fn graph(&self, ui: &mut egui::Ui, height: f32) {
        let size = Vec2::new(ui.available_width(), height);
        let (rect, _) = ui.allocate_exact_size(size, egui::Sense::hover());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 4.0, Color32::from_gray(20));
        let Some((newest, _)) = self.mem.front() else { return };
        let top = self.mem.iter().map(|(_, m)| m.ram + m.swap).max().unwrap_or(1).max(1) as f32 * 1.15;
        let x = |t: Instant| rect.max.x - newest.duration_since(t).as_secs_f32() / GRAPH.as_secs_f32() * rect.width();
        let y = |v: u64| rect.max.y - v as f32 / top * rect.height();
        for (i, (t, m)) in self.mem.iter().enumerate().skip(1) {
            let (t1, m1) = self.mem[i - 1];
            let (x0, x1) = (x(*t), x(t1));
            for (lo, hi, color) in [(0, m.ram, RAM_COLOR), (m.ram, m.ram + m.swap, SWAP_COLOR)] {
                let (lo1, hi1) = if color == RAM_COLOR { (0, m1.ram) } else { (m1.ram, m1.ram + m1.swap) };
                if hi > lo || hi1 > lo1 {
                    let pts = vec![egui::pos2(x0, y(lo)), egui::pos2(x1, y(lo1)), egui::pos2(x1, y(hi1)), egui::pos2(x0, y(hi))];
                    painter.add(egui::Shape::convex_polygon(pts, color.gamma_multiply(0.55), Stroke::NONE));
                }
            }
            painter.line_segment([egui::pos2(x0, y(m.ram + m.swap)), egui::pos2(x1, y(m1.ram + m1.swap))], Stroke::new(1.5, Color32::WHITE));
        }
        let label = |v: u64, pos: egui::Pos2| {
            painter.text(pos, egui::Align2::LEFT_TOP, mb(v), egui::FontId::proportional(11.0), Color32::GRAY);
        };
        label((top / 1.15) as u64, egui::pos2(rect.min.x + 4.0, y((top / 1.15) as u64)));
        painter.text(rect.left_bottom() + Vec2::new(4.0, -4.0), egui::Align2::LEFT_BOTTOM, "60 s ago", egui::FontId::proportional(11.0), Color32::GRAY);
        painter.text(rect.right_bottom() + Vec2::new(-4.0, -4.0), egui::Align2::RIGHT_BOTTOM, "now", egui::FontId::proportional(11.0), Color32::GRAY);
    }
}

fn ms_text(ms: f64) -> String {
    if ms >= 10_000.0 { format!("{:.1} s", ms / 1000.0) } else { format!("{ms:.0} ms") }
}

/// Bytes as MB (MiB, as `/proc` counts), or GB from 1 GiB.
fn mb(bytes: u64) -> String {
    let m = bytes as f64 / (1024.0 * 1024.0);
    if m >= 1024.0 { format!("{:.2} GB", m / 1024.0) } else { format!("{m:.0} MB") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panel_leaves_room_for_the_photo() {
        for available in [120.0, 200.0, 400.0, 900.0, 2000.0] {
            let h = Perf::height(available);
            assert!(h >= 60.0 && available - h >= if available < Perf::ROOM { 59.0 } else { 79.0 }, "{h} of {available}");
        }
    }

    #[test]
    fn reads_own_memory() {
        let m = Mem::read();
        assert!(m.ram > 0 && m.peak >= m.ram);
    }

    #[test]
    fn times_loads_and_counts_skips() {
        let mut p = Perf::new();
        p.track(Some((0, Path::new("a.raw"))));
        p.shown(false, false);
        p.track(Some((1, Path::new("b.raw"))));
        p.shown(false, false);
        p.shown(true, false);
        p.shown(true, false);
        assert_eq!((p.loads.len(), p.skipped), (1, 1));
        assert_eq!(p.loads[0].name, "b.raw");
        assert!(p.loads[0].first_ms.is_some());
    }
}
