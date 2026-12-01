//! The converter: photos decoded again from their files at full size, and written as new files in
//! another format, in HDR where the format has it. Never over a file that is there.

use std::collections::VecDeque;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};

use lightcraft_codecs::encode::{self, ChromaSubsampling, EncodeImage, EncodeMeta, Samples, TiffCompression};
use lightcraft_codecs::{JxlColour, JxlOptions, NamedSpace, encode_jxl, gainmap, icc};
use lightcraft_color::{SRGB, transfer};
use lightcraft_geom::Orientation;
use lightcraft_meta::Metadata;
use lightcraft_raster::resample::Filter;
use lightcraft_raster::{Image, Plane, Rgb32f};

use crate::decode::{self, HdrKind, Linear, RawLook, hdr_tf};
use crate::settings::choices;

choices! {
    /// What photos can be converted to.
    Format {
        Jpeg = "jpeg", "JPEG";
        Jxl = "jxl", "JPEG XL";
        Png = "png", "PNG";
        Tiff = "tiff", "TIFF";
        WebP = "webp", "WebP";
    }
}

impl Format {
    fn extension(self) -> &'static str {
        match self {
            Format::Jpeg => "jpg",
            Format::Tiff => "tif",
            other => other.key(),
        }
    }

    /// Whether it can hold HDR as written here.
    pub fn hdr(self) -> bool {
        matches!(self, Format::Jpeg | Format::Jxl | Format::Png)
    }

    /// Whether it has a quality (the others are lossless).
    pub fn lossy(self) -> bool {
        matches!(self, Format::Jpeg | Format::Jxl)
    }

    /// The longest side it can have.
    fn max_side(self) -> usize {
        match self {
            Format::Jpeg => 65_535,
            Format::WebP => 16_383,
            _ => usize::MAX,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Options {
    pub format: Format,
    /// 1..=100, for a lossy format.
    pub quality: u8,
    /// Keep HDR photos HDR, if the format can.
    pub keep_hdr: bool,
    /// Shrink photos with a longer side than this, pixels.
    pub max_side: Option<u32>,
    /// Keep the photo's details (camera, date, title, …).
    pub details: bool,
    /// With `details`: also where it was taken.
    pub location: bool,
    /// How to develop camera RAWs.
    pub look: RawLook,
    /// SDR in sRGB whatever the photo's colours (else in Display P3 unless it is in sRGB).
    pub srgb: bool,
}

/// Why a photo wasn't converted.
#[derive(Debug, PartialEq)]
enum Stop {
    Cancelled,
    Failed(String),
}

impl From<String> for Stop {
    fn from(e: String) -> Stop {
        Stop::Failed(e)
    }
}

impl From<lightcraft_codecs::Error> for Stop {
    fn from(e: lightcraft_codecs::Error) -> Stop {
        Stop::Failed(e.to_string())
    }
}

/// What a result should mention.
pub type Notes = Vec<&'static str>;

const FLATTENED: &str = "transparency is now white";
const FIRST_FRAME: &str = "only the first frame of the animation";
const NO_DETAILS: &str = "its details were too long to keep";

/// Convert the photo file `bytes`, turned by `turns` quarter turns clockwise.
fn convert(bytes: &[u8], o: &Options, turns: u8, cancel: &AtomicBool) -> Result<(Vec<u8>, Notes), Stop> {
    let go_on = || if cancel.load(Ordering::Acquire) { Err(Stop::Cancelled) } else { Ok(()) };
    let mut notes = Notes::new();
    go_on()?;
    let lin = decode::decode_full(bytes, o.keep_hdr && o.format.hdr(), &o.look)?;
    go_on()?;
    let Linear { mut image, alpha, to_srgb, orientation, kind, gain, animation, .. } = lin;
    if animation.is_some_and(|a| a.frames.len() > 1) {
        notes.push(FIRST_FRAME);
    }
    let hdr = o.keep_hdr && o.format.hdr() && kind != HdrKind::Sdr;

    // a gain map image is its SDR base; with the gain, in the base's primaries, it is HDR
    let mut sdr = None;
    let is_gain = gain.is_some();
    if let Some((map, meta)) = gain
        && hdr
    {
        if o.format == Format::Jpeg {
            sdr = Some(image.clone());
        }
        let (w, h) = (image.width, image.height);
        gainmap::apply(&mut image.data, w, h, &map, &meta, 1.0)?;
    }
    go_on()?;

    // as it is shown, at its new size
    let place = Placement { orientation: Orientation::from_exif(orientation), turns, max_side: o.max_side };
    let alpha = alpha.filter(|a| (a.width, a.height) == (image.width, image.height) && a.data.iter().any(|v| *v < 1.0));
    let sdr = sdr.map(|s| place.apply(s, alpha.clone()).0);
    let (mut image, mut alpha) = place.apply(image, alpha);
    let (w, h) = (image.width, image.height);
    if w.max(h) > o.format.max_side() {
        return Err(Stop::Failed(format!("{w}×{h} is too large for {}: its longest side can be {}", o.format.label(), o.format.max_side())));
    }
    go_on()?;

    // colours: HDR in Rec. 2020 (but with a gain map, as its SDR base), SDR in sRGB if it was
    // that, else in Display P3
    let is_srgb = (0..3).all(|i| (0..3).all(|j| (to_srgb[i][j] - if i == j { 1.0 } else { 0.0 }).abs() < 2e-3));
    let space = match (hdr && o.format != Format::Jpeg, is_srgb) {
        (true, _) => NamedSpace::Rec2020,
        (false, srgb) if srgb || o.srgb => NamedSpace::Srgb,
        (false, _) => NamedSpace::DisplayP3,
    };
    let from_srgb = SRGB.to_space(&space.rgb_space()).to_f32();
    let to_space = |image: &mut Rgb32f| {
        for p in &mut image.data {
            let c = if is_srgb && space == NamedSpace::Srgb { *p } else { hdr_tf::mat_apply(&from_srgb, hdr_tf::mat_apply(&to_srgb, *p)) };
            *p = c.map(|v| if v.is_finite() { v.max(0.0) } else { 0.0 });
        }
    };
    to_space(&mut image);
    let sdr = match (hdr && o.format == Format::Jpeg, sdr) {
        (true, Some(mut base)) => {
            to_space(&mut base);
            Some(base)
        }
        (true, None) => {
            let mut base = image.clone();
            ease_to_sdr(&mut base);
            Some(base)
        }
        _ => None,
    };
    if !hdr && kind != HdrKind::Sdr && !is_gain {
        ease_to_sdr(&mut image);
    }
    go_on()?;

    // transparency, where the encoder has it
    let mut sdr = sdr;
    let keeps_alpha = o.format != Format::Jpeg && !(hdr && o.format == Format::Png);
    if !keeps_alpha && let Some(a) = alpha.take() {
        for image in [Some(&mut image), sdr.as_mut()].into_iter().flatten() {
            for (p, a) in image.data.iter_mut().zip(&a.data) {
                *p = p.map(|v| v * a + 1.0 - a);
            }
        }
        notes.push(FLATTENED);
    }

    let details = if o.details { details(bytes, o.location, w, h) } else { None };
    // (a JPEG holds each in one segment of 64 KB, also with a gain map's description added)
    let details = match details {
        Some((exif, xmp)) if o.format == Format::Jpeg && (exif.len() > 65_000 || xmp.len() > 60_000) => {
            notes.push(NO_DETAILS);
            None
        }
        details => details,
    };
    let profile = icc::write_named(space);
    let meta = EncodeMeta {
        icc: Some(&profile),
        exif: details.as_ref().map(|d| d.0.as_slice()),
        xmp: details.as_ref().map(|d| d.1.as_str()),
        ppi: None,
    };
    let (ew, eh) = (w as u32, h as u32);
    let channels = if alpha.is_some() { 4 } else { 3 };
    let quality = o.quality.clamp(1, 100);
    let sub = if quality >= 90 { ChromaSubsampling::S444 } else { ChromaSubsampling::S420 };
    let out = match (o.format, sdr) {
        (Format::Jpeg, Some(sdr)) => {
            let codes = samples(sdr, None, |v| (encode_srgb(v) * 255.0).round() as u8);
            // the gain is over the base as it is stored
            let table: Vec<f32> = (0..=255u8).map(|v| transfer::srgb_to_linear(f32::from(v) / 255.0)).collect();
            let base: Vec<[f32; 3]> = codes.as_chunks::<3>().0.iter().map(|p| p.map(|v| table[v as usize])).collect();
            let luma = hdr_tf::luma(&space.rgb_space());
            let (map, gain) = gainmap::compute(&base, &image.data, w, h, luma, &gainmap::GainMapOptions::default())?;
            drop((base, image));
            go_on()?;
            gainmap::encode_jpeg(&EncodeImage::new(ew, eh, 3, Samples::U8(&codes)), &map, &gain, quality, sub, &meta)?
        }
        (Format::Png, _) if hdr => encode::encode_png_pq(ew, eh, image.data.as_flattened(), &meta)?,
        (Format::Jxl, _) if hdr => {
            let s = samples(image, alpha, |v| v);
            let jxl = JxlOptions { quality, colour: JxlColour::Rec2020Pq, ..Default::default() };
            encode_jxl(&EncodeImage::new(ew, eh, channels, Samples::F32(&s)), &jxl, &meta)?
        }
        (Format::Jxl, _) => {
            let s = samples(image, alpha, SixteenBit);
            let colour = if space == NamedSpace::Srgb { JxlColour::Srgb } else { JxlColour::DisplayP3 };
            encode_jxl(&EncodeImage::new(ew, eh, channels, Samples::U16(&s)), &JxlOptions { quality, colour, ..Default::default() }, &meta)?
        }
        (Format::Tiff, _) => {
            let s = samples(image, alpha, SixteenBit);
            encode::encode_tiff(&EncodeImage::new(ew, eh, channels, Samples::U16(&s)), TiffCompression::Deflate, &meta)?
        }
        (Format::Jpeg | Format::Png | Format::WebP, _) => {
            let s = samples(image, alpha, |v| (encode_srgb(v) * 255.0).round() as u8);
            let img = EncodeImage::new(ew, eh, channels, Samples::U8(&s));
            match o.format {
                Format::Jpeg => encode::encode_jpeg(&img, quality, sub, &meta)?,
                Format::Png => encode::encode_png(&img, &meta)?,
                _ => encode::encode_webp_lossless(&img, &meta)?,
            }
        }
    };
    go_on()?;
    Ok((out, notes))
}

/// sRGB's curve (Display P3's too), within 0..=1.
fn encode_srgb(v: f32) -> f32 {
    transfer::linear_to_srgb(v.clamp(0.0, 1.0)).clamp(0.0, 1.0)
}

/// HDR into SDR, as the viewer shows it on an SDR display.
fn ease_to_sdr(image: &mut Rgb32f) {
    let peak = image.data.iter().flatten().copied().fold(0.0, f32::max);
    let room = (peak - 1.0).clamp(0.0, 0.2);
    for p in &mut image.data {
        *p = decode::roll_off(*p, 1.0, room);
    }
}

/// How linear values become a file's samples; alpha, always 0..=1, is stored as it is.
trait Sample<T> {
    fn colour(&self, v: f32) -> T;
    fn alpha(&self, v: f32) -> T;
}

/// sRGB-encoded 16-bit.
struct SixteenBit;

impl Sample<u16> for SixteenBit {
    fn colour(&self, v: f32) -> u16 {
        (encode_srgb(v) * 65535.0).round() as u16
    }

    fn alpha(&self, v: f32) -> u16 {
        (v * 65535.0).round() as u16
    }
}

impl<F: Fn(f32) -> u8> Sample<u8> for F {
    fn colour(&self, v: f32) -> u8 {
        self(v)
    }

    fn alpha(&self, v: f32) -> u8 {
        (v * 255.0).round() as u8
    }
}

impl<F: Fn(f32) -> f32> Sample<f32> for F {
    fn colour(&self, v: f32) -> f32 {
        self(v)
    }

    fn alpha(&self, v: f32) -> f32 {
        v
    }
}

/// Interleaved RGB, or with `alpha` RGBA, samples.
fn samples<T>(image: Rgb32f, alpha: Option<Plane>, to: impl Sample<T>) -> Vec<T> {
    let mut out = Vec::with_capacity(image.data.len() * if alpha.is_some() { 4 } else { 3 });
    for (i, p) in image.data.iter().enumerate() {
        out.extend(p.iter().map(|v| to.colour(*v)));
        if let Some(a) = &alpha {
            out.push(to.alpha(a.data[i].clamp(0.0, 1.0)));
        }
    }
    out
}

/// Where a decoded picture's pixels go.
struct Placement {
    /// The file's own.
    orientation: Orientation,
    /// Then, quarter turns clockwise.
    turns: u8,
    max_side: Option<u32>,
}

impl Placement {
    fn apply(&self, image: Rgb32f, alpha: Option<Plane>) -> (Rgb32f, Option<Plane>) {
        let turn = match self.turns % 4 {
            0 => Orientation::Normal,
            1 => Orientation::Rotate90,
            2 => Orientation::Rotate180,
            _ => Orientation::Rotate270,
        };
        let image = image.into_oriented(self.orientation).into_oriented(turn);
        let alpha = alpha.map(|a| a.into_oriented(self.orientation).into_oriented(turn));
        match self.max_side.map(|s| s.max(1) as usize) {
            Some(side) if image.width.max(image.height) > side => shrink(image, alpha, side),
            _ => (image, alpha),
        }
    }
}

/// Shrink to a longest side of `side`, in linear light; colours count by their alpha (what is
/// transparent has none that should bleed out). Lanczos's overshoot is cut off.
fn shrink(image: Rgb32f, alpha: Option<Plane>, side: usize) -> (Rgb32f, Option<Plane>) {
    let peak = image.data.iter().flatten().copied().filter(|v| v.is_finite()).fold(0.0, f32::max);
    let Some(alpha) = alpha else {
        let mut out = decode::shrink::fit(&image, side, side, Filter::Lanczos3);
        for p in &mut out.data {
            *p = p.map(|v| v.clamp(0.0, peak));
        }
        return (out, None);
    };
    let (w, h) = (image.width, image.height);
    let mut both = Image::<[f32; 4]>::new(w, h);
    for ((o, p), a) in both.data.iter_mut().zip(&image.data).zip(&alpha.data) {
        *o = [p[0] * a, p[1] * a, p[2] * a, *a];
    }
    drop((image, alpha));
    let both = decode::shrink::fit(&both, side, side, Filter::Lanczos3);
    let mut image = Rgb32f::new(both.width, both.height);
    let mut alpha = Plane::new(both.width, both.height);
    for (i, p) in both.data.iter().enumerate() {
        let a = p[3].clamp(0.0, 1.0);
        alpha.data[i] = a;
        if a > 1e-4 {
            image.data[i] = [p[0], p[1], p[2]].map(|v| (v / a).clamp(0.0, peak));
        }
    }
    (image, Some(alpha))
}

/// The photo's details for its `w` × `h` conversion, as EXIF and XMP, written anew: the picture
/// is upright now, and what marks places in it (faces, focus) may not be there any more.
fn details(bytes: &[u8], location: bool, w: usize, h: usize) -> Option<(Vec<u8>, String)> {
    let mut m = crate::details::read(bytes);
    if m == Metadata::default() {
        return None;
    }
    if !location {
        m.gps = None;
        (m.sublocation, m.city, m.state, m.country) = (None, None, None, None);
    }
    m.regions.clear();
    m.focus = None;
    m.orientation = Some(Orientation::Normal);
    (m.width, m.height) = (u32::try_from(w).ok(), u32::try_from(h).ok());
    Some((lightcraft_meta::write_exif(&m), lightcraft_meta::write_xmp(&m, None)))
}

/// Write `bytes` as a new file `stem.ext` in `dir`, or `stem (2).ext` and so on: the first name
/// that nothing has. Returns where.
fn save_new(dir: &Path, stem: &str, ext: &str, bytes: &[u8]) -> io::Result<PathBuf> {
    for n in 1..10_000 {
        let name = if n == 1 { format!("{stem}.{ext}") } else { format!("{stem} ({n}).{ext}") };
        let path = dir.join(name);
        // (a link is taken too, also one to nothing: writing through it would be somewhere else)
        if path.symlink_metadata().is_ok() {
            continue;
        }
        match craft_atomic::write_new(&path, bytes) {
            Ok(()) => return Ok(path),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(io::ErrorKind::AlreadyExists, format!("too many files are named “{stem}”")))
}

/// What became of one photo.
#[derive(Debug)]
pub struct Outcome {
    pub name: String,
    /// The new file and what to mention, or what went wrong.
    pub result: Result<(PathBuf, Notes), String>,
}

enum Message {
    Started(String),
    Done(Outcome),
    /// Nothing can be converted.
    Failed(String),
    Finished,
}

/// Photos being converted, one at a time, on a thread of their own.
pub struct Job {
    rx: Receiver<Message>,
    cancel: Arc<AtomicBool>,
    pub total: usize,
    pub dir: PathBuf,
    /// The photo being converted.
    pub current: Option<String>,
    pub done: Vec<Outcome>,
    /// Why nothing could be converted.
    pub error: Option<String>,
    running: bool,
}

impl Job {
    /// Convert `files` (each with the quarter turns it is shown by) into `dir`, made if need be.
    /// `wake` runs after each step.
    pub fn start(files: Vec<(PathBuf, u8)>, dir: PathBuf, options: Options, wake: impl Fn() + Send + 'static) -> Job {
        let (tx, rx) = channel();
        let cancel: Arc<AtomicBool> = Arc::default();
        let mut job =
            Job { rx, cancel: cancel.clone(), total: files.len(), dir: dir.clone(), current: None, done: Vec::new(), error: None, running: true };
        let spawned = std::thread::Builder::new().name("convert".into()).spawn(move || {
            let send = Sending { tx, wake };
            run(files.into(), &dir, &options, &cancel, &send);
            send.message(Message::Finished);
        });
        if let Err(e) = spawned {
            (job.error, job.running) = (Some(format!("Can't start converting: {e}")), false);
        }
        job
    }

    /// Take in what has happened.
    pub fn poll(&mut self) {
        loop {
            match self.rx.try_recv() {
                Ok(Message::Started(name)) => self.current = Some(name),
                Ok(Message::Done(outcome)) => {
                    self.current = None;
                    self.done.push(outcome);
                }
                Ok(Message::Failed(e)) => self.error = Some(e),
                Ok(Message::Finished) | Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    (self.running, self.current) = (false, None);
                    return;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => return,
            }
        }
    }

    pub fn is_running(&self) -> bool {
        self.running
    }

    /// Stop as soon as it can: between steps (encoding is one).
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Release);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Acquire)
    }
}

/// The photo `path`, turned by `turns` quarter turns clockwise, as a PNG for the clipboard: in SDR
/// and sRGB, as many apps that paste pictures know no other, and with nothing about the photo.
pub fn picture(path: &Path, turns: u8, look: RawLook, cancel: &AtomicBool) -> Result<(Vec<u8>, Notes), String> {
    let o = Options { format: Format::Png, quality: 100, keep_hdr: false, max_side: None, details: false, location: false, look, srgb: true };
    let made = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
        convert(&bytes, &o, turns, cancel)
    }));
    crate::loader::trim_heap();
    match made {
        Ok(Ok(done)) => Ok(done),
        Ok(Err(Stop::Cancelled)) => Err("it was stopped".into()),
        Ok(Err(Stop::Failed(e))) => Err(e),
        Err(_) => Err("making the picture stopped unexpectedly".into()),
    }
}

struct Sending<W> {
    tx: Sender<Message>,
    wake: W,
}

impl<W: Fn()> Sending<W> {
    fn message(&self, m: Message) {
        let _ = self.tx.send(m); // (nobody listens once the window is gone)
        (self.wake)();
    }
}

fn run<W: Fn()>(mut files: VecDeque<(PathBuf, u8)>, dir: &Path, o: &Options, cancel: &AtomicBool, send: &Sending<W>) {
    if let Err(e) = std::fs::create_dir_all(dir) {
        send.message(Message::Failed(format!("Can't make the folder {}: {e}", dir.display())));
        return;
    }
    while let Some((path, turns)) = files.pop_front() {
        if cancel.load(Ordering::Acquire) {
            return;
        }
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        send.message(Message::Started(name.clone()));
        // a decoder or encoder that panics fails its photo, not the others
        let converted = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| convert_file(&path, turns, dir, o, cancel)))
            .unwrap_or_else(|_| Err(Stop::Failed("the converter stopped unexpectedly on it".into())));
        crate::loader::trim_heap();
        let result = match converted {
            Ok(done) => Ok(done),
            Err(Stop::Cancelled) => return,
            Err(Stop::Failed(e)) => {
                log::warn!("converting {}: {e}", path.display());
                Err(e)
            }
        };
        send.message(Message::Done(Outcome { name, result }));
    }
}

fn convert_file(path: &Path, turns: u8, dir: &Path, o: &Options, cancel: &AtomicBool) -> Result<(PathBuf, Notes), Stop> {
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    let (out, notes) = convert(&bytes, o, turns, cancel)?;
    drop(bytes);
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "photo".into());
    let saved = save_new(dir, &stem, o.format.extension(), &out).map_err(|e| e.to_string())?;
    Ok((saved, notes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightcraft_meta::{DateTime, Gps};

    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Dir {
            let dir = std::env::temp_dir().join(format!("hdrview-convert-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Dir(dir)
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn options(format: Format) -> Options {
        Options { format, quality: 95, keep_hdr: true, max_side: None, details: true, location: false, look: RawLook::DEFAULT, srgb: false }
    }

    fn converted(bytes: &[u8], o: &Options, turns: u8) -> (Linear, Vec<u8>, Notes) {
        let (out, notes) = convert(bytes, o, turns, &AtomicBool::new(false)).unwrap();
        (decode::decode_full(&out, true, &RawLook::DEFAULT).unwrap(), out, notes)
    }

    /// Linear sRGB of the pixel at `x`, `y`.
    fn srgb(l: &Linear, x: usize, y: usize) -> [f32; 3] {
        hdr_tf::mat_apply(&l.to_srgb, l.image.data[y * l.image.width + x])
    }

    fn near(a: [f32; 3], b: [f32; 3], tolerance: f32) -> bool {
        a.iter().zip(b).all(|(a, b)| (a - b).abs() <= tolerance * b.max(1.0))
    }

    /// A 64 × 32 PNG: white on the left, then `right` (sRGB codes).
    fn sdr_png(right: [u8; 4], meta: &EncodeMeta) -> Vec<u8> {
        let px: Vec<u8> = (0..64 * 32).flat_map(|i| if i % 64 < 32 { [255; 4] } else { right }).collect();
        encode::encode_png(&EncodeImage::new(64, 32, 4, Samples::U8(&px)), meta).unwrap()
    }

    /// A 64 × 32 HDR PNG: 0.5 on the left, 4× SDR white on the right.
    fn hdr_png() -> Vec<u8> {
        let px: Vec<f32> = (0..64 * 32).flat_map(|i| [if i % 64 < 32 { 0.5 } else { 4.0 }; 3]).collect();
        encode::encode_png_pq(64, 32, &px, &EncodeMeta::default()).unwrap()
    }

    #[test]
    fn sdr_photos_keep_size_white_and_colour_in_every_format() {
        let png = sdr_png([200, 60, 30, 255], &EncodeMeta::default());
        let red = [200u8, 60, 30].map(|v| transfer::srgb_to_linear(f32::from(v) / 255.0));
        for &format in Format::ALL {
            let (l, _, notes) = converted(&png, &options(format), 0);
            assert_eq!((l.image.width, l.image.height, l.kind), (64, 32, HdrKind::Sdr), "{format:?}");
            assert!(near(srgb(&l, 10, 16), [1.0; 3], 0.012), "{format:?} white {:?}", srgb(&l, 10, 16));
            assert!(near(srgb(&l, 54, 16), red, 0.03), "{format:?} red {:?} for {red:?}", srgb(&l, 54, 16));
            assert!(notes.is_empty(), "{format:?} {notes:?}");
        }
    }

    #[test]
    fn hdr_photos_stay_hdr_where_they_can() {
        let png = hdr_png();
        for format in [Format::Png, Format::Jxl] {
            let (l, out, _) = converted(&png, &options(format), 0);
            let (dark, bright) = (srgb(&l, 10, 16), srgb(&l, 54, 16));
            assert_eq!(l.kind, HdrKind::Pq, "{format:?}");
            assert!(near(dark, [0.5; 3], 0.03) && near(bright, [4.0; 3], 0.05), "{format:?} {dark:?} {bright:?} ({} bytes)", out.len());
        }
        // a JPEG: an SDR base, and a gain map that makes it HDR again
        let (mut l, _, _) = converted(&png, &options(Format::Jpeg), 0);
        let (map, meta) = l.gain.take().expect("a gain map");
        let base = srgb(&l, 54, 16);
        assert!(base.iter().all(|v| (0.9..=1.0).contains(v)), "{base:?}");
        gainmap::apply(&mut l.image.data, 64, 32, &map, &meta, 1.0).unwrap();
        assert!(near(srgb(&l, 10, 16), [0.5; 3], 0.03) && near(srgb(&l, 54, 16), [4.0; 3], 0.08), "{:?}", srgb(&l, 54, 16));
        // and the other way round: its SDR is its base, its HDR the whole
        let (jpeg, _) = convert(&png, &options(Format::Jpeg), 0, &AtomicBool::new(false)).unwrap();
        let (l, _, _) = converted(&jpeg, &options(Format::Png), 0);
        assert!(near(srgb(&l, 54, 16), [4.0; 3], 0.1), "{:?}", srgb(&l, 54, 16));
        let (l, _, _) = converted(&jpeg, &Options { keep_hdr: false, ..options(Format::Png) }, 0);
        assert!(near(srgb(&l, 54, 16), base, 0.02), "{:?} for {base:?}", srgb(&l, 54, 16));
        let (l, _, _) = converted(&jpeg, &options(Format::Jpeg), 0);
        assert!(l.gain.is_some());
    }

    #[test]
    fn pictures_for_the_clipboard_are_turned_sdr_srgb_and_anonymous() {
        let dir = std::env::temp_dir().join(format!("hdrview-picture-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (hdr, p3) = (dir.join("hdr.png"), dir.join("p3.png"));
        std::fs::write(&hdr, hdr_png()).unwrap();
        // pure P3 red, with where it was taken
        let meta = Metadata { make: Some("Maker".into()), gps: Some(Gps { latitude: 1.0, longitude: 2.0, altitude: None }), ..Default::default() };
        let (exif, icc) = (lightcraft_meta::write_exif(&meta), icc::write_named(NamedSpace::DisplayP3));
        let px = [255u8, 0, 0].repeat(6 * 4);
        let em = EncodeMeta { icc: Some(&icc), exif: Some(&exif), ..Default::default() };
        std::fs::write(&p3, encode::encode_png(&EncodeImage::new(6, 4, 3, Samples::U8(&px)), &em).unwrap()).unwrap();

        let go = AtomicBool::new(false);
        let (out, _) = picture(&hdr, 0, RawLook::DEFAULT, &go).unwrap();
        let l = decode::decode_full(&out, true, &RawLook::DEFAULT).unwrap();
        assert!(l.kind == HdrKind::Sdr && l.gain.is_none());
        let (out, _) = picture(&p3, 1, RawLook::DEFAULT, &go).unwrap();
        let l = decode::decode_full(&out, true, &RawLook::DEFAULT).unwrap();
        assert_eq!((l.image.width, l.image.height), (4, 6));
        assert!((0..3).all(|i| (0..3).all(|j| (l.to_srgb[i][j] - if i == j { 1.0 } else { 0.0 }).abs() < 2e-3)), "{:?}", l.to_srgb);
        assert!(near(l.image.data[0], [1.0, 0.0, 0.0], 0.01), "{:?}", l.image.data[0]);
        let m = lightcraft_meta::extract(&out);
        assert!(m.make.is_none() && m.gps.is_none());
        assert!(picture(&dir.join("gone.png"), 0, RawLook::DEFAULT, &go).is_err());
        assert!(picture(&p3, 0, RawLook::DEFAULT, &AtomicBool::new(true)).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn hdr_is_eased_into_sdr_when_asked_or_needed() {
        let png = hdr_png();
        for &format in Format::ALL {
            let o = Options { keep_hdr: !format.hdr(), ..options(format) };
            let (l, _, _) = converted(&png, &o, 0);
            assert!(l.kind == HdrKind::Sdr && l.gain.is_none(), "{format:?} {:?}", l.kind);
            let (dark, bright) = (srgb(&l, 10, 16), srgb(&l, 54, 16));
            assert!(near(dark, [0.5; 3], 0.03) && bright.iter().all(|v| (0.95..=1.01).contains(v)), "{format:?} {dark:?} {bright:?}");
        }
    }

    #[test]
    fn wide_colours_stay_wide() {
        // Display P3's green isn't in sRGB
        let p3 = icc::write_named(NamedSpace::DisplayP3);
        let png = sdr_png([0, 255, 0, 255], &EncodeMeta { icc: Some(&p3), ..Default::default() });
        let want = hdr_tf::mat_apply(&NamedSpace::DisplayP3.rgb_space().to_space(&SRGB).to_f32(), [0.0, 1.0, 0.0]);
        assert!(want[0] < -0.1);
        for &format in Format::ALL {
            let (l, _, _) = converted(&png, &options(format), 0);
            assert!(near(srgb(&l, 54, 16), want, 0.04), "{format:?} {:?} for {want:?}", srgb(&l, 54, 16));
        }
    }

    #[test]
    fn transparency_is_kept_or_white() {
        // half transparent black
        let png = sdr_png([0, 0, 0, 128], &EncodeMeta::default());
        for &format in Format::ALL {
            let (l, _, notes) = converted(&png, &options(format), 0);
            if format == Format::Jpeg {
                assert_eq!(notes, [FLATTENED]);
                assert!(near(srgb(&l, 54, 16), [0.498; 3], 0.02), "{:?}", srgb(&l, 54, 16));
            } else {
                let a = l.alpha.unwrap_or_else(|| panic!("{format:?} lost its alpha"));
                assert!((a.data[16 * 64 + 54] - 0.502).abs() < 0.01 && a.data[16 * 64 + 10] > 0.99, "{format:?} {}", a.data[16 * 64 + 54]);
                assert!(notes.is_empty());
            }
        }
    }

    #[test]
    fn shrinking_keeps_shape_and_colour_and_never_enlarges() {
        let png = sdr_png([0, 0, 0, 0], &EncodeMeta::default());
        let (l, _, _) = converted(&png, &Options { max_side: Some(16), ..options(Format::Png) }, 0);
        assert_eq!((l.image.width, l.image.height), (16, 8));
        // the transparent half's black doesn't bleed into what is seen of the white
        let alpha = l.alpha.as_ref().unwrap();
        for (p, a) in l.image.data.iter().zip(&alpha.data) {
            assert!(*a < 0.02 || p.iter().all(|v| *v > 0.98), "{p:?} at {a}");
        }
        let (l, _, _) = converted(&png, &Options { max_side: Some(500), ..options(Format::Png) }, 0);
        assert_eq!((l.image.width, l.image.height), (64, 32));
        let (l, _, _) = converted(&hdr_png(), &Options { max_side: Some(20), ..options(Format::Png) }, 0);
        let peak = l.image.data.iter().flatten().copied().fold(0.0, f32::max);
        assert!(peak < 4.1, "no overshoot: {peak}");
    }

    #[test]
    fn files_are_turned_upright_and_then_as_shown() {
        let meta = |o: Orientation| lightcraft_meta::write_exif(&Metadata { orientation: Some(o), make: Some("Maker".into()), ..Default::default() });
        // stored 64 × 32, white on its left
        let exif = meta(Orientation::Rotate90);
        let px: Vec<u8> = (0..64 * 32).flat_map(|i| if i % 64 < 32 { [255; 3] } else { [0; 3] }).collect();
        let m = EncodeMeta { exif: Some(&exif), ..Default::default() };
        let jpeg = encode::encode_jpeg(&EncodeImage::new(64, 32, 3, Samples::U8(&px)), 95, ChromaSubsampling::S444, &m).unwrap();
        for (turns, size, white, black) in
            [(0, (32, 64), (16, 8), (16, 56)), (1, (64, 32), (56, 16), (8, 16)), (2, (32, 64), (16, 56), (16, 8)), (3, (64, 32), (8, 16), (56, 16))]
        {
            for format in [Format::Jpeg, Format::Png, Format::Jxl] {
                let (l, out, _) = converted(&jpeg, &options(format), turns);
                assert_eq!((l.image.width, l.image.height), size, "{format:?} {turns}");
                assert!(srgb(&l, white.0, white.1)[0] > 0.9 && srgb(&l, black.0, black.1)[0] < 0.05, "{format:?} {turns}");
                // and isn't turned again by its details
                assert!(l.orientation <= 1, "{format:?} {}", l.orientation);
                if format != Format::Jxl {
                    let m = lightcraft_meta::extract(&out);
                    assert_eq!((m.orientation, m.make.as_deref()), (Some(Orientation::Normal), Some("Maker")));
                }
            }
        }
    }

    #[test]
    fn details_are_kept_but_the_location_only_when_asked() {
        let full = Metadata {
            make: Some("Maker".into()),
            model: Some("Model 1".into()),
            capture_time: DateTime::parse_exif("2026:11:30 17:32:28"),
            rating: Some(4),
            title: Some("A title".into()),
            gps: Some(Gps { latitude: 12.5, longitude: 99.25, altitude: None }),
            sublocation: Some("Secret Beach".into()),
            city: Some("Hidden City".into()),
            state: Some("Hidden State".into()),
            country: Some("Hidden Country".into()),
            ..Default::default()
        };
        let (exif, xmp) = (lightcraft_meta::write_exif(&full), lightcraft_meta::write_xmp(&full, None));
        let png = sdr_png([9, 9, 9, 255], &EncodeMeta { exif: Some(&exif), xmp: Some(&xmp), ..Default::default() });
        assert!(lightcraft_meta::extract(&png).gps.is_some());
        let has = |bytes: &[u8], text: &str| bytes.windows(text.len()).any(|w| w == text.as_bytes());
        for &format in Format::ALL {
            let (_, out, _) = converted(&png, &options(format), 0);
            for place in ["Secret Beach", "Hidden", "GPSLatitude"] {
                assert!(!has(&out, place), "{format:?} still has {place}");
            }
            if matches!(format, Format::Jpeg | Format::Png | Format::WebP) {
                let m = lightcraft_meta::extract(&out);
                assert!(m.gps.is_none() && m.city.is_none(), "{format:?}");
                assert_eq!((m.make, m.rating, m.title), (full.make.clone(), Some(4), full.title.clone()), "{format:?}");
                assert_eq!(m.capture_time, full.capture_time);
            }
            let (_, out, _) = converted(&png, &Options { details: false, location: true, ..options(format) }, 0);
            assert!(!has(&out, "Model 1") && !has(&out, "Secret Beach"), "{format:?}");
        }
        let (_, out, _) = converted(&png, &Options { location: true, ..options(Format::Jpeg) }, 0);
        let m = lightcraft_meta::extract(&out);
        assert!((m.gps.unwrap().latitude - 12.5).abs() < 1e-4);
        assert_eq!(m.city.as_deref(), Some("Hidden City"));
    }

    #[test]
    fn existing_files_are_never_replaced() {
        let dir = Dir::new("names");
        let d = &dir.0;
        std::fs::write(d.join("a.jpg"), "mine").unwrap();
        assert_eq!(save_new(d, "a", "jpg", b"1").unwrap(), d.join("a (2).jpg"));
        assert_eq!(save_new(d, "a", "jpg", b"2").unwrap(), d.join("a (3).jpg"));
        assert_eq!(std::fs::read(d.join("a.jpg")).unwrap(), b"mine");
        #[cfg(unix)]
        {
            // a link to nothing isn't written through
            std::os::unix::fs::symlink(d.join("elsewhere"), d.join("b.jpg")).unwrap();
            assert_eq!(save_new(d, "b", "jpg", b"3").unwrap(), d.join("b (2).jpg"));
            assert!(!d.join("elsewhere").exists());
        }
        // many at once: each its own file, whole
        let saved: Vec<PathBuf> = std::thread::scope(|s| {
            let all: Vec<_> = (0..16u8).map(|i| s.spawn(move || save_new(d, "c", "png", &[i; 1000]).unwrap())).collect();
            all.into_iter().map(|t| t.join().unwrap()).collect()
        });
        let mut contents: Vec<Vec<u8>> = saved.iter().map(|p| std::fs::read(p).unwrap()).collect();
        contents.sort();
        assert_eq!(contents, (0..16u8).map(|i| vec![i; 1000]).collect::<Vec<_>>());
        assert!(!std::fs::read_dir(d).unwrap().any(|e| e.unwrap().file_name().to_string_lossy().ends_with(".craft_tmp")));
        assert!(save_new(&d.join("nowhere"), "a", "jpg", b"").is_err());
    }

    fn finish(mut job: Job) -> Job {
        let start = std::time::Instant::now();
        while job.is_running() {
            job.poll();
            assert!(start.elapsed().as_secs() < 60, "it never finished");
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        job
    }

    #[test]
    fn a_job_goes_on_past_broken_photos_and_leaves_originals_alone() {
        let dir = Dir::new("job");
        let photos = [("a.png", sdr_png([1, 2, 3, 255], &EncodeMeta::default())), ("b.jpg", b"not a photo".to_vec()), ("c.png", hdr_png())];
        let files: Vec<(PathBuf, u8)> = photos
            .iter()
            .map(|(name, bytes)| {
                std::fs::write(dir.0.join(name), bytes).unwrap();
                (dir.0.join(name), 0)
            })
            .chain([(dir.0.join("gone.png"), 0)])
            .collect();
        // into the photos' own folder, in the format they already have
        let job = finish(Job::start(files.clone(), dir.0.clone(), options(Format::Png), || {}));
        let ok: Vec<bool> = job.done.iter().map(|o| o.result.is_ok()).collect();
        assert_eq!((job.total, ok, job.error.as_deref()), (4, vec![true, false, true, false], None));
        assert_eq!(job.done[0].result.as_ref().unwrap().0, dir.0.join("a (2).png"));
        assert!(job.done[1].result.as_ref().unwrap_err().contains("not a recognised"));
        for (name, bytes) in &photos {
            assert_eq!(&std::fs::read(dir.0.join(name)).unwrap(), bytes, "{name} changed");
        }
        // a folder is made when it starts; one that can't be says why
        let out = dir.0.join("new/Converted");
        assert!(finish(Job::start(files[..1].to_vec(), out.clone(), options(Format::Jpeg), || {})).error.is_none());
        assert!(out.join("a.jpg").is_file());
        let job = finish(Job::start(files, dir.0.join("a.png"), options(Format::Jpeg), || {}));
        assert!(job.done.is_empty() && job.error.unwrap().starts_with("Can't make the folder"));
    }

    #[test]
    fn cancelling_writes_nothing_more() {
        let dir = Dir::new("cancel");
        let png = hdr_png();
        assert_eq!(convert(&png, &options(Format::Png), 0, &AtomicBool::new(true)).unwrap_err(), Stop::Cancelled);
        std::fs::write(dir.0.join("a.png"), &png).unwrap();
        let out = dir.0.join("out");
        let job = Job::start(vec![(dir.0.join("a.png"), 0); 500], out.clone(), options(Format::Jxl), || {});
        job.cancel();
        let job = finish(job);
        assert!(job.is_cancelled() && job.done.len() < 500);
        assert_eq!(std::fs::read_dir(&out).map_or(0, Iterator::count), job.done.len());
    }

    #[test]
    fn too_large_for_the_format_is_said() {
        let px = vec![128u8; 17_000 * 3];
        let png = encode::encode_png(&EncodeImage::new(17_000, 1, 3, Samples::U8(&px)), &EncodeMeta::default()).unwrap();
        let Err(Stop::Failed(e)) = convert(&png, &options(Format::WebP), 0, &AtomicBool::new(false)) else { panic!() };
        assert!(e.contains("too large for WebP"), "{e}");
        assert!(convert(&png, &Options { max_side: Some(16_000), ..options(Format::WebP) }, 0, &AtomicBool::new(false)).is_ok());
    }
}
