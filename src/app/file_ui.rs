//! What is done with the open photos' files: dropped ones opened, the photo copied, shown in its
//! folder or moved to the trash, and all of them closed.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::thread::JoinHandle;
use std::time::SystemTime;

use egui::{Color32, Rect, Vec2};

use super::{App, overlay_text};
use crate::convert::{self, Notes};
use crate::files;

/// How long it can take to make the picture to copy, seconds: its hint stays until it is there.
const COPYING_SECONDS: f64 = 600.0;

pub(super) struct FileTasks {
    /// Files are dragged over the window.
    pub(super) dragged_over: bool,
    /// Counts what was opened (or closed), to know the list a file was in.
    pub(super) opened: u64,
    copying: Option<Copying>,
    copies: u64,
    /// The photo to be moved to the trash, if the answer is yes.
    pub(super) asking: Option<Asking>,
    moving: Option<Moving>,
    /// Why a folder can't be shown, from the file manager being started.
    opening: Option<Receiver<String>>,
    /// Moves a file to the trash. (Tests have their own.)
    pub(super) trash: fn(&Path) -> Result<(), String>,
}

impl Default for FileTasks {
    fn default() -> FileTasks {
        let trash = if cfg!(test) { |_: &Path| Err("tests have no trash".into()) } else { move_to_trash };
        FileTasks { dragged_over: false, opened: 0, copying: None, copies: 0, asking: None, moving: None, opening: None, trash }
    }
}

type Picture = Result<(Vec<u8>, Notes), String>;

struct Copying {
    id: u64,
    /// The picture being made (`None`: it is being put on the clipboard).
    making: Option<Receiver<Picture>>,
    cancel: Arc<AtomicBool>,
    /// How often the clipboard had changed when it was asked for.
    #[cfg_attr(any(not(unix), target_os = "macos"), allow(dead_code))]
    changes: u64,
    notes: Notes,
}

pub(super) struct Asking {
    /// As it is in the list.
    path: PathBuf,
    full: PathBuf,
    file: Identity,
    opened: u64,
    /// "Cancel" has been given the focus.
    focused: bool,
}

struct Moving {
    path: PathBuf,
    opened: u64,
    done: Receiver<Result<(), String>>,
    thread: Option<JoinHandle<()>>,
}

/// Tells a file (or link) from another that has taken its place.
#[derive(Debug, PartialEq)]
struct Identity {
    size: u64,
    modified: Option<SystemTime>,
    link: bool,
    /// The device and the file's number on it.
    place: (u64, u64),
}

impl Identity {
    fn of(path: &Path) -> std::io::Result<Identity> {
        let m = std::fs::symlink_metadata(path)?;
        #[cfg(unix)]
        let place = {
            use std::os::unix::fs::MetadataExt;
            (m.dev(), m.ino())
        };
        #[cfg(not(unix))]
        let place = (0, 0);
        Ok(Identity { size: m.len(), modified: m.modified().ok(), link: m.file_type().is_symlink(), place })
    }
}

/// Move `path` to the system's trash. It is never deleted instead: should the trash be on another
/// device, the file only goes once there is a whole copy of it there.
fn move_to_trash(path: &Path) -> Result<(), String> {
    trash::delete(path).map_err(|e| match e {
        trash::Error::FileSystem { source, .. } => source.to_string(),
        e => e.to_string(),
    })
}

/// Whether this is a link that may have to be copied to get to the trash, which would copy the photo
/// it leads to instead.
#[cfg(unix)]
fn is_far_link(file: &Identity) -> bool {
    if !file.link {
        return false;
    }
    let home = std::env::var_os("XDG_DATA_HOME").filter(|d| !d.is_empty()).map(PathBuf::from);
    let home = home.or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".local/share")));
    // (the trash itself, or the nearest folder there is for it)
    let trash = home.as_deref().map(|h| h.join("Trash"));
    let near = trash.iter().flat_map(|t| t.ancestors()).find_map(|d| std::fs::metadata(d).ok());
    near.is_none_or(|m| std::os::unix::fs::MetadataExt::dev(&m) != file.place.0)
}

#[cfg(not(unix))]
fn is_far_link(_: &Identity) -> bool {
    false
}

fn full(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf())
}

fn name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Open the folder `dir` in the system's file manager; what is received is why that failed.
pub(super) fn open_folder(ctx: &egui::Context, dir: &Path) -> Result<Receiver<String>, String> {
    if !dir.is_dir() {
        return Err(format!("Can't show it: {} isn't there any more", dir.display()));
    }
    let (tx, rx) = channel();
    if cfg!(test) {
        return Ok(rx); // (tests open no windows)
    }
    let program = if cfg!(target_os = "macos") { "open" } else if cfg!(windows) { "explorer" } else { "xdg-open" };
    // (from the root, so that no name is taken for an option)
    let (dir, ctx) = (full(dir), ctx.clone());
    // (waited for, so that it can be said when it fails, on a thread: it may take as long as its window)
    let spawned = std::thread::Builder::new().name("file manager".into()).spawn(move || {
        let problem = match std::process::Command::new(program).arg(&dir).status() {
            Ok(status) if status.success() || cfg!(windows) => return, // (explorer's status says nothing)
            Ok(status) => format!("Can't show the folder: {program} failed ({status})"),
            Err(e) => format!("Can't show the folder: {program} can't be started ({e})"),
        };
        let _ = tx.send(problem);
        ctx.request_repaint();
    });
    spawned.map(|_| rx).map_err(|e| format!("Can't show the folder: {e}"))
}

impl App {
    /// Back to the start screen; the files are untouched, and a conversion goes on.
    pub(super) fn close_photos(&mut self) {
        self.files.clear();
        self.index = 0;
        self.problem = None;
        self.slideshow = None;
        self.anim_paused = None;
        self.forget_photos();
        self.reset_view();
        self.rotation = 0;
    }

    /// Drop what is kept of the photos by their place in the list, which has changed.
    pub(super) fn forget_photos(&mut self) {
        self.tasks.opened += 1;
        self.tasks.asking = None;
        self.loader.clear();
        self.gallery.clear();
        (self.shown, self.raw_status, self.view_status, self.last) = (None, None, None, None);
        self.anim_start.0 = usize::MAX;
    }

    fn current(&self) -> Option<PathBuf> {
        self.files.get(self.index).cloned()
    }

    /// Take in what is dragged over the window or dropped on it, and how files' tasks went.
    pub(super) fn update_files(&mut self, ctx: &egui::Context) {
        // (where winit has drops)
        let (over, dropped) = ctx.input(|i| (!i.raw.hovered_files.is_empty(), i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect::<Vec<_>>()));
        if !dropped.is_empty() {
            self.open_dropped(&dropped, false);
        }
        self.update_copying(ctx);
        self.update_moving();
        if let Some(e) = self.tasks.opening.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.tasks.opening = None;
            self.set_hint(e);
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        if self.wayland.is_some() {
            use crate::wayland::{Event, Link};
            while let Some(event) = self.wayland.as_ref().and_then(Link::poll) {
                match event {
                    Event::Hover(over) => self.tasks.dragged_over = over,
                    Event::Dropped(Ok(list)) => {
                        let (files, others) = files::from_uri_list(&list);
                        self.open_dropped(&files, others);
                    }
                    Event::Dropped(Err(e)) => self.set_hint(format!("Can't open what was dropped: {e}")),
                    Event::Copied(id, result) => self.copied(id, result),
                }
            }
            return;
        }
        self.tasks.dragged_over = over;
    }

    /// Whether a question is open that only its own buttons (or Esc) should answer.
    fn is_asking(&self) -> bool {
        self.tasks.asking.is_some() || self.converter.closing != super::Closing::No
    }

    /// Open the first folder or photo of what was dropped; `others`: it also had what isn't a
    /// file on this computer.
    pub(super) fn open_dropped(&mut self, paths: &[PathBuf], others: bool) {
        if self.is_asking() {
            return;
        }
        match paths.iter().find(|p| p.is_dir() || (p.is_file() && files::is_image(p))) {
            Some(path) => self.open(path),
            None if paths.is_empty() && others => self.set_hint("Only files on this computer can be opened"),
            None if paths.iter().any(|p| p.exists()) => self.set_hint("No supported photos in what was dropped"),
            None => self.set_hint("Can't find what was dropped"),
        }
    }

    /// Over the photo while files are dragged over the window.
    pub(super) fn drop_notice(&self, ctx: &egui::Context, view: Rect) {
        if !self.tasks.dragged_over || self.is_asking() {
            return;
        }
        let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::new("drop")));
        painter.rect_stroke(view.shrink(8.0), 6.0, egui::Stroke::new(2.0, Color32::WHITE), egui::StrokeKind::Inside);
        let galley = painter.layout_no_wrap("Drop to open".into(), egui::FontId::proportional(18.0), Color32::WHITE);
        overlay_text(&painter, view.center() - galley.size() / 2.0, galley);
    }

    pub(super) fn show_photo_in_folder(&mut self, ctx: &egui::Context) {
        let Some(path) = self.current().map(|p| full(&p)) else { return };
        match open_folder(ctx, path.parent().unwrap_or(&path)) {
            Ok(rx) => self.tasks.opening = Some(rx),
            Err(e) => self.set_hint(e),
        }
    }

    pub(super) fn copy_path(&mut self, ctx: &egui::Context) {
        let Some(path) = self.current().map(|p| full(&p)) else { return };
        match path.to_str() {
            Some(text) => {
                self.stop_copying();
                ctx.copy_text(text.into());
                self.set_hint("File path copied");
            }
            None => self.set_hint("Can't copy the path: it has characters that aren't text"),
        }
    }

    fn stop_copying(&mut self) {
        if let Some(c) = self.tasks.copying.take() {
            c.cancel.store(true, Ordering::Release);
        }
    }

    /// Whether the picture to copy is still being made, from the photo's file.
    pub(super) fn is_making_copy(&self) -> bool {
        self.tasks.copying.as_ref().is_some_and(|c| c.making.is_some())
    }

    /// Whether a photo is on its way to the trash.
    pub(super) fn is_moving_file(&self) -> bool {
        self.tasks.moving.is_some()
    }

    /// Put the photo on the clipboard (in place of one still being copied).
    pub(super) fn copy_image(&mut self, ctx: &egui::Context) {
        let Some(path) = self.current() else { return };
        if self.is_moving_file() {
            self.set_hint("A photo is still being moved to the trash");
            return;
        }
        self.stop_copying();
        self.tasks.copies += 1;
        let cancel: Arc<AtomicBool> = Arc::default();
        let (tx, rx) = channel();
        let (turns, look, stop, ctx) = (self.rotation, self.prefs.raw_look, cancel.clone(), ctx.clone());
        let spawned = std::thread::Builder::new().name("copy".into()).spawn(move || {
            let _ = tx.send(convert::picture(&path, turns, look, &stop));
            ctx.request_repaint();
        });
        if let Err(e) = spawned {
            self.set_hint(format!("Can't copy the photo: {e}"));
            return;
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        let changes = self.wayland.as_ref().map_or(0, crate::wayland::Link::clipboard_changes);
        #[cfg(not(all(unix, not(target_os = "macos"))))]
        let changes = 0;
        self.tasks.copying = Some(Copying { id: self.tasks.copies, making: Some(rx), cancel, changes, notes: Notes::new() });
        self.hint = Some(("Copying image…".into(), self.now + COPYING_SECONDS));
    }

    fn update_copying(&mut self, ctx: &egui::Context) {
        let Some(copying) = &mut self.tasks.copying else { return };
        let Some(made) = copying.making.as_ref().and_then(|rx| match rx.try_recv() {
            Ok(made) => Some(made),
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => Some(Err("making the picture stopped unexpectedly".into())),
        }) else {
            return;
        };
        copying.making = None;
        let id = copying.id;
        match made {
            Ok((png, notes)) => {
                copying.notes = notes;
                #[cfg(all(unix, not(target_os = "macos")))]
                if let Some(link) = &self.wayland {
                    // (it says how that went)
                    if !link.copy(id, png, copying.changes) {
                        self.copied(id, Err("the connection to the desktop was lost".into()));
                    }
                    return;
                }
                let result = pixels(&png).map(|image| ctx.copy_image(image));
                self.copied(id, result);
            }
            Err(e) => self.copied(id, Err(e)),
        }
    }

    /// The picture `id` is on the clipboard, or not.
    pub(super) fn copied(&mut self, id: u64, result: Result<(), String>) {
        let Some(copying) = self.tasks.copying.take_if(|c| c.id == id) else { return };
        self.set_hint(match result {
            Ok(()) if copying.notes.is_empty() => "Image copied".into(),
            Ok(()) => format!("Image copied · {}", copying.notes.join("; ")),
            Err(e) => format!("Can't copy the image: {e}"),
        });
    }

    /// Whether the photo could be moved to the trash now: nothing else may be reading it.
    pub(super) fn can_trash(&self) -> bool {
        !self.files.is_empty() && !self.is_moving_file() && !self.is_making_copy() && !self.converter.is_running()
    }

    pub(super) fn ask_to_trash(&mut self) {
        let Some(path) = self.current().filter(|_| !self.is_asking()) else { return };
        if !self.can_trash() {
            self.set_hint("Wait until the photo has been converted, copied or moved");
            return;
        }
        let full = full(&path);
        match Identity::of(&full) {
            Ok(file) => self.tasks.asking = Some(Asking { path, full, file, opened: self.tasks.opened, focused: false }),
            Err(e) => self.set_hint(format!("Can't move it to the trash: {e}")),
        }
    }

    /// Ask whether to move the photo to the trash.
    pub(super) fn trash_window(&mut self, ctx: &egui::Context) {
        let Some(asking) = &mut self.tasks.asking else { return };
        let mut answer = None;
        let width = (ctx.content_rect().width() - 60.0).clamp(160.0, 360.0);
        // (a modal, so that nothing else is clicked; the photo behind it isn't dimmed)
        let modal = egui::Modal::new(egui::Id::new("trash")).backdrop_color(Color32::TRANSPARENT);
        modal.show(ctx, |ui| {
            ui.set_width(width);
            let question = format!("Move “{}” to Trash?", name(&asking.full));
            ui.add(egui::Label::new(egui::RichText::new(question).color(ui.visuals().strong_text_color())).wrap());
            ui.add_space(4.0);
            ui.label("You can restore it from the system's trash.");
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let button = |text| egui::Button::new(text).min_size(Vec2::new(0.0, 24.0));
                let cancel = ui.add(button("Cancel"));
                if !std::mem::replace(&mut asking.focused, true) {
                    cancel.request_focus();
                }
                if cancel.clicked() {
                    answer = Some(false);
                }
                if ui.add(button("Move to Trash")).clicked() {
                    answer = Some(true);
                }
            });
        });
        match answer {
            Some(true) => self.start_moving(ctx),
            Some(false) => self.tasks.asking = None,
            None => {}
        }
    }

    fn start_moving(&mut self, ctx: &egui::Context) {
        let Some(Asking { path, full, file, opened, .. }) = self.tasks.asking.take() else { return };
        let (tx, done) = channel();
        let (trash, ctx) = (self.tasks.trash, ctx.clone());
        let spawned = std::thread::Builder::new().name("trash".into()).spawn(move || {
            let result = match Identity::of(&full) {
                Err(e) => Err(e.to_string()),
                Ok(now) if now != file => Err("it has changed since you were asked".into()),
                Ok(_) if is_far_link(&file) => Err("it is a link, and the trash is on another drive".into()),
                Ok(_) => trash(&full),
            };
            let _ = tx.send(result);
            ctx.request_repaint();
        });
        match spawned {
            Ok(thread) => self.tasks.moving = Some(Moving { path, opened, done, thread: Some(thread) }),
            Err(e) => self.set_hint(format!("Can't move it to the trash: {e}")),
        }
    }

    fn update_moving(&mut self) {
        let Some(moving) = &self.tasks.moving else { return };
        let result = match moving.done.try_recv() {
            Ok(result) => result,
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => Err("it stopped unexpectedly".into()),
        };
        let Some(moving) = self.tasks.moving.take() else { return };
        match result {
            Ok(()) => {
                // (another folder may be open by now)
                if moving.opened == self.tasks.opened
                    && let Some(i) = self.files.iter().position(|f| *f == moving.path)
                {
                    self.remove_from_list(i);
                }
                self.set_hint("Moved to Trash");
            }
            Err(e) => {
                log::warn!("moving {} to the trash: {e}", moving.path.display());
                self.set_hint(format!("Can't move {} to the trash: {e}", name(&moving.path)));
            }
        }
    }

    /// The file `i` is gone: show the next one if it was shown (or the last).
    fn remove_from_list(&mut self, i: usize) {
        self.files.remove(i);
        if self.files.is_empty() {
            self.close_photos();
            return;
        }
        if i == self.index {
            if !self.prefs.keep_zoom {
                self.reset_view();
            }
            self.rotation = 0;
        } else if i < self.index {
            self.index -= 1;
        }
        self.index = self.index.min(self.files.len() - 1);
        self.forget_photos();
    }

    /// The app is closing: a file being moved is moved first.
    pub(super) fn finish_files(&mut self) {
        self.stop_copying();
        if let Some(thread) = self.tasks.moving.as_mut().and_then(|m| m.thread.take()) {
            let _ = thread.join();
        }
        // (before the window's display goes)
        #[cfg(all(unix, not(target_os = "macos")))]
        if let Some(link) = &mut self.wayland {
            link.stop();
        }
    }

    /// A long menu, that scrolls in a small window.
    pub(super) fn menu_scroll(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui)) {
        let room = ui.ctx().content_rect().height() - 40.0;
        if room >= 560.0 {
            add(ui);
        } else {
            egui::ScrollArea::vertical().max_height(room.max(80.0)).show(ui, add);
        }
    }
}

/// The pixels of a PNG that [`convert::picture`] made, for where they are what is copied.
fn pixels(png: &[u8]) -> Result<egui::ColorImage, String> {
    let mut reader = png::Decoder::new(std::io::Cursor::new(png)).read_info().map_err(|e| e.to_string())?;
    let mut data = vec![0; reader.output_buffer_size().ok_or("it is too large")?];
    let info = reader.next_frame(&mut data).map_err(|e| e.to_string())?;
    data.truncate(info.buffer_size());
    let size = [info.width as usize, info.height as usize];
    match (info.color_type, info.bit_depth) {
        (png::ColorType::Rgb, png::BitDepth::Eight) => Ok(egui::ColorImage::from_rgb(size, &data)),
        (png::ColorType::Rgba, png::BitDepth::Eight) => Ok(egui::ColorImage::from_rgba_unmultiplied(size, &data)),
        other => Err(format!("unexpected pixels: {other:?}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// With the real trash code, but a trash of its own: `XDG_DATA_HOME` and `HDRVIEW_TRASH_TEST`
    /// have to be the same new folder.
    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    #[ignore]
    fn real_trash() {
        let Some(dir) = std::env::var_os("HDRVIEW_TRASH_TEST").map(PathBuf::from) else { return };
        assert_eq!(std::env::var_os("XDG_DATA_HOME").map(PathBuf::from), Some(dir.clone()), "never the user's trash");
        let trash = dir.join("Trash");
        assert!(!trash.exists());
        let photo = dir.join("a b%.png");
        for text in ["first", "second"] {
            std::fs::write(&photo, text).unwrap();
            assert!(!is_far_link(&Identity::of(&photo).unwrap()));
            move_to_trash(&photo).unwrap();
            assert!(!photo.exists());
        }
        // neither is over the other, and both can be restored
        let read = |name: &str| std::fs::read_to_string(trash.join(name)).unwrap();
        assert_eq!((read("files/a b%.png").as_str(), read("files/a b%.png.2").as_str()), ("first", "second"));
        let info = read("info/a b%.png.trashinfo");
        assert!(info.contains("/a%20b%25.png") && info.contains("DeletionDate="), "{info}");
        // a link goes, not what it leads to
        std::fs::write(&photo, "real").unwrap();
        let link = dir.join("link.png");
        std::os::unix::fs::symlink(&photo, &link).unwrap();
        assert!(!is_far_link(&Identity::of(&link).unwrap()));
        move_to_trash(&link).unwrap();
        assert!(std::fs::symlink_metadata(trash.join("files/link.png")).unwrap().is_symlink());
        assert_eq!(std::fs::read_to_string(&photo).unwrap(), "real");
        // what can't be moved stays
        std::fs::remove_dir_all(&trash).unwrap();
        std::fs::write(&trash, "in the way").unwrap();
        let e = move_to_trash(&photo).unwrap_err();
        assert!(!e.is_empty() && std::fs::read_to_string(&photo).unwrap() == "real", "{e}");
        println!("it says: {e}");
    }

    #[test]
    fn copied_pixels_are_the_pngs() {
        use lightcraft_codecs::encode::{EncodeImage, Samples, encode_png};
        let png = encode_png(&EncodeImage::new(2, 1, 3, Samples::U8(&[255, 0, 0, 0, 0, 255])), &Default::default()).unwrap();
        let image = pixels(&png).unwrap();
        assert_eq!((image.size, image.pixels), ([2, 1], vec![Color32::from_rgb(255, 0, 0), Color32::from_rgb(0, 0, 255)]));
        assert!(pixels(b"no").is_err());
    }
}
