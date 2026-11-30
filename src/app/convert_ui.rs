//! The converter's window, and what closing the app does while it works.

use std::path::{Path, PathBuf};

use egui::{RichText, Ui};

use super::App;
use super::settings_ui::note;
use crate::convert::{Format, Job, Options};

/// The converter, apart from the choices that are kept (see `ConvertSettings`).
#[derive(Default)]
pub(super) struct Converter {
    pub(super) open: bool,
    /// All photos of the folder (else the one shown).
    whole_folder: bool,
    /// Keep where photos were taken: asked for each time.
    location: bool,
    /// Where to write (`None`: beside the photos).
    dir: Option<PathBuf>,
    pub(super) job: Option<Job>,
    /// The app was to be closed while it works.
    pub(super) closing: Closing,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Closing {
    #[default]
    No,
    /// Asking what to do.
    Asking,
    /// Closing once the photo being converted is done with.
    Stopping,
}

impl Converter {
    #[cfg(test)]
    pub(super) fn keeps_location(&self) -> bool {
        self.location
    }

    pub(super) fn is_running(&self) -> bool {
        self.job.as_ref().is_some_and(Job::is_running)
    }
}

/// Where photos beside `photo` go unless another folder is chosen.
fn default_dir(photo: &Path) -> PathBuf {
    photo.parent().unwrap_or(Path::new(".")).join("Converted")
}

impl App {
    /// Open the window, with what isn't kept as it is at first.
    pub(super) fn open_converter(&mut self) {
        let c = &mut self.converter;
        if !c.open {
            (c.open, c.whole_folder, c.location, c.dir) = (true, false, false, None);
            if !c.is_running() {
                c.job = None;
            }
        }
    }

    /// Follow the conversion, and hold the app's closing until it has stopped.
    pub(super) fn update_converter(&mut self, ctx: &egui::Context) {
        let c = &mut self.converter;
        if let Some(job) = &mut c.job {
            job.poll();
        }
        if !c.is_running() {
            if std::mem::take(&mut c.closing) == Closing::Stopping {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        } else if ctx.input(|i| i.viewport().close_requested()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            if c.closing == Closing::No {
                c.closing = Closing::Asking;
            }
        }
    }

    pub(super) fn converter_window(&mut self, ctx: &egui::Context) {
        self.closing_window(ctx);
        if !self.converter.open {
            return;
        }
        let screen = ctx.content_rect();
        let width = (screen.width() - 40.0).clamp(200.0, 440.0);
        let (mut open, mut choose) = (true, false);
        let window = egui::Window::new("Convert").open(&mut open).collapsible(false).resizable(false).constrain_to(screen);
        window.default_pos(screen.center() - egui::vec2(width / 2.0, 180.0)).show(ctx, |ui| {
            ui.set_width(width);
            // (as high as what it shows, up to the screen)
            egui::ScrollArea::vertical().id_salt("convert").max_height((screen.height() - 100.0).max(100.0)).show(ui, |ui| {
                ui.set_width(width);
                ui.spacing_mut().item_spacing.y = 6.0;
                if self.converter.job.is_some() {
                    self.conversion(ui);
                } else if self.files.is_empty() {
                    ui.label("Open a photo first");
                } else {
                    choose = self.conversion_options(ui);
                }
            });
        });
        self.converter.open &= open;
        // (the dialog waits, so it opens outside the window's drawing)
        if choose {
            let photos = self.files.get(self.index).and_then(|p| p.parent());
            let dialog = photos.map_or_else(rfd::FileDialog::new, |d| rfd::FileDialog::new().set_directory(d));
            self.converter.dir = dialog.pick_folder().or(self.converter.dir.take());
        }
    }

    /// What to convert, and how; returns whether to choose a folder.
    fn conversion_options(&mut self, ui: &mut Ui) -> bool {
        let Some(photo) = self.files.get(self.index).cloned() else { return false };
        let n = self.files.len();
        let (c, o) = (&mut self.converter, &mut self.prefs.convert);
        ui.horizontal_wrapped(|ui| {
            ui.radio_value(&mut c.whole_folder, false, "This photo");
            ui.add_enabled_ui(n > 1, |ui| ui.radio_value(&mut c.whole_folder, true, format!("All {n} photos in the folder")));
        });
        if !c.whole_folder {
            let name = photo.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            ui.add(egui::Label::new(RichText::new(name).weak()).truncate());
        }
        ui.separator();
        ui.horizontal_wrapped(|ui| {
            ui.label("Format:");
            for &f in Format::ALL {
                ui.radio_value(&mut o.format, f, f.label());
            }
        });
        if o.format.lossy() {
            ui.add(egui::Slider::new(&mut o.quality, 1..=100).text("Quality"));
        } else {
            note(ui, "Lossless");
        }
        ui.add_enabled_ui(o.format.hdr(), |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label("HDR photos:");
                let mut keep = o.keep_hdr && o.format.hdr();
                let a = ui.radio_value(&mut keep, true, "Keep HDR");
                let b = ui.radio_value(&mut keep, false, "Convert to SDR");
                if a.changed() || b.changed() {
                    o.keep_hdr = keep;
                }
            });
        });
        let about = match o.format {
            f if !f.hdr() => "This format is SDR only here, so highlights are eased into white",
            _ if !o.keep_hdr => "Highlights are eased into white",
            Format::Png => "HDR PNGs look washed out in apps that don't support them",
            Format::Jpeg => "Other apps show an SDR photo; those that support gain maps show HDR",
            _ => "Other apps need to support HDR JPEG XL",
        };
        note(ui, about);
        ui.horizontal_wrapped(|ui| {
            ui.label("Size:");
            ui.radio_value(&mut o.resize, false, "Original");
            ui.radio_value(&mut o.resize, true, "Longest side");
            let side = ui.add_enabled(o.resize, egui::DragValue::new(&mut o.side).range(16..=65535).suffix(" px"));
            side.on_hover_text("Smaller photos are never enlarged");
        });
        ui.checkbox(&mut o.details, "Keep photo details").on_hover_text("Camera, date, rating, title, keywords and so on");
        ui.add_enabled_ui(o.details, |ui| {
            let mut location = c.location && o.details;
            if ui.checkbox(&mut location, "Include the location").changed() {
                c.location = location;
            }
            note(ui, "Titles, captions and keywords are kept as they are, and may name a place");
        });
        ui.separator();
        let dir = c.dir.clone().unwrap_or_else(|| default_dir(&photo));
        let mut choose = false;
        ui.horizontal(|ui| {
            ui.label("Save to:");
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                choose = ui.button("Choose…").clicked();
                let text = dir.display().to_string();
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.add(egui::Label::new(&text).truncate()).on_hover_text(&text);
                });
            });
        });
        note(ui, "Existing files are never replaced");
        let start = if c.whole_folder { format!("Convert {n}") } else { "Convert".into() };
        ui.horizontal(|ui| {
            if ui.button(start).clicked() {
                self.start_conversion(ui.ctx(), dir);
            }
            if ui.button("Cancel").clicked() {
                self.converter.open = false;
            }
        });
        choose
    }

    fn start_conversion(&mut self, ctx: &egui::Context, dir: PathBuf) {
        let o = &self.prefs.convert;
        let options = Options {
            format: o.format,
            quality: o.quality,
            keep_hdr: o.keep_hdr,
            max_side: o.resize.then_some(o.side),
            details: o.details,
            location: self.converter.location,
            look: self.prefs.raw_look,
        };
        // (only the photo shown is turned, and only in view)
        let files = match self.converter.whole_folder {
            true => self.files.iter().map(|f| (f.clone(), 0)).collect(),
            false => self.files.get(self.index).map(|f| (f.clone(), self.rotation)).into_iter().collect(),
        };
        let ctx = ctx.clone();
        self.converter.job = Some(Job::start(files, dir, options, move || ctx.request_repaint()));
    }

    /// The conversion's progress, then its results.
    fn conversion(&mut self, ui: &mut Ui) {
        let Some(job) = self.converter.job.take() else { return };
        let (done, total) = (job.done.len(), job.total);
        let failed = job.done.iter().filter(|d| d.result.is_err()).count();
        if job.is_running() {
            ui.add(egui::ProgressBar::new(done as f32 / total.max(1) as f32).text(format!("{done} of {total}")));
            let text = match (&job.current, job.is_cancelled()) {
                (_, true) => "Stopping once this step is done…".into(),
                (Some(name), _) => format!("Converting {name}"),
                (None, _) => "Starting…".to_string(),
            };
            ui.add(egui::Label::new(text).truncate());
        } else if let Some(e) = &job.error {
            ui.strong("Nothing was converted");
            ui.label(e);
        } else {
            let stopped = if job.is_cancelled() && done < total { "Stopped: converted" } else { "Converted" };
            ui.strong(format!("{stopped} {} of {total}", done - failed));
            if failed > 0 {
                ui.label(format!("{failed} couldn't be converted"));
            }
            if done > failed {
                let text = format!("Saved to {}", job.dir.display());
                ui.add(egui::Label::new(&text).truncate()).on_hover_text(&text);
            }
        }
        // what went wrong, or should be known
        let lines = job.done.iter().filter_map(|d| match &d.result {
            Err(e) => Some((&d.name, e.clone())),
            Ok((_, notes)) if !notes.is_empty() => Some((&d.name, notes.join("; "))),
            Ok(_) => None,
        });
        egui::ScrollArea::vertical().max_height(160.0).id_salt("results").show(ui, |ui| {
            ui.set_width(ui.available_width());
            for (name, text) in lines {
                note(ui, &format!("{name}: {text}"));
            }
        });
        let mut dismissed = false;
        ui.horizontal(|ui| {
            if job.is_running() {
                if ui.add_enabled(!job.is_cancelled(), egui::Button::new("Cancel")).clicked() {
                    job.cancel();
                }
                note(ui, "It goes on if this window is closed");
                return;
            }
            let again = ui.button("Convert more").clicked();
            let over = ui.button("Done").clicked();
            self.converter.open &= !over;
            dismissed = again || over;
        });
        if !dismissed {
            self.converter.job = Some(job);
        }
    }

    /// The app was to be closed during a conversion.
    fn closing_window(&mut self, ctx: &egui::Context) {
        let c = &mut self.converter;
        if c.closing == Closing::No {
            return;
        }
        let window = egui::Window::new("Still converting").collapsible(false).resizable(false).order(egui::Order::Foreground);
        window.anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO).show(ctx, |ui| {
            if c.closing == Closing::Stopping {
                ui.label("Stopping, then closing…");
                return;
            }
            ui.label("Photos already converted are kept.");
            ui.horizontal(|ui| {
                if ui.button("Keep converting").clicked() {
                    c.closing = Closing::No;
                }
                if ui.button("Stop and quit").clicked() {
                    c.closing = Closing::Stopping;
                    if let Some(job) = &c.job {
                        job.cancel();
                    }
                }
            });
        });
    }
}
