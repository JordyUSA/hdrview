//! Decode any supported file to scRGB half floats: linear sRGB primaries, 1.0 = SDR white,
//! values above 1 kept (HDR), ready to upload as an `Rgba16Float` texture.

mod anim;
pub mod gainmap;
pub mod hdr_tf;
mod jxl_hdr;
mod nclx;
mod other;
mod png_hdr;
mod raw;
pub mod shrink;

pub use raw::{RawLook, RawMode, ToSdr, forget_kept};

#[cfg(feature = "avif")]
mod avif;

use std::path::Path;
use std::time::Instant;

use half::slice::{HalfBitsSliceExt, HalfFloatSliceExt};
use lightcraft_codecs::gainmap::{GainImage, GainMapMeta};
use lightcraft_codecs::{DecodeOptions, Format};
use lightcraft_geom::Orientation;
use lightcraft_raster::resample::Filter;
use lightcraft_raster::{Image, Plane, Rgb32f, par_rows};

/// What kind of dynamic range an image has, as shown in the info overlay.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum HdrKind {
    Sdr,
    Pq,
    Hlg,
    /// A gain map image (SDR base + gain map, combined on the GPU at the display's headroom);
    /// `alternate` is the headroom at which the full HDR rendition shows.
    GainMap { alternate: f32 },
    /// Scene- or display-linear float data (EXR, Radiance, float TIFF/JXL).
    Linear,
    /// A camera RAW's sensor data, developed scene-linear (see [`RawMode::Hdr`]).
    Raw,
}

impl HdrKind {
    pub fn label(self) -> String {
        match self {
            HdrKind::Sdr => "SDR".into(),
            HdrKind::Pq => "HDR (PQ)".into(),
            HdrKind::Hlg => "HDR (HLG)".into(),
            HdrKind::GainMap { alternate } => format!("HDR (gain map, up to {alternate:.1}×)"),
            HdrKind::Linear => "HDR (linear float)".into(),
            HdrKind::Raw => "HDR (developed RAW)".into(),
        }
    }
}

/// How large and for which display to decode.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DecodeTarget {
    /// Fit within this box (display orientation, never upscales); `None` = full resolution.
    pub fit: Option<(u32, u32)>,
    /// The GPU's largest texture side: larger images are scaled down to it.
    pub max_side: u32,
    /// How to show camera RAWs.
    pub raw: RawMode,
}

/// A gain map ready for the GPU: 8-bit codes, oriented like the base image, with the metadata
/// the shader needs. One channel (`R8`) or three (stored RGBA: there is no 3-byte format).
pub struct GainTexture {
    pub width: u32,
    pub height: u32,
    /// 1 or 4 bytes per pixel.
    pub channels: u32,
    pub data: Vec<u8>,
    pub meta: GainMapMeta,
}

/// A decoded image as RGBA half floats (scRGB).
pub struct HdrImage {
    pub width: u32,
    pub height: u32,
    /// `width × height × 4` IEEE half floats (bits): scRGB, or for a gain map image the linear
    /// base in its own primaries (the shader applies the gain, then [`HdrImage::to_srgb`]).
    pub rgba: Vec<u16>,
    pub gain: Option<GainTexture>,
    /// A camera RAW's embedded preview, not its sensor data.
    pub raw_preview: bool,
    /// What it was decoded for (only matters to RAWs).
    pub raw_mode: RawMode,
    /// How to show it in SDR instead (a RAW developed in HDR).
    pub to_sdr: Option<ToSdr>,
    /// The frames of an animated image (frame 0 is also `rgba`).
    pub animation: Option<Animation>,
    /// Base primaries → sRGB, applied by the shader after the gain (identity otherwise).
    pub to_srgb: [[f32; 3]; 3],
    pub kind: HdrKind,
    pub format: &'static str,
    /// Full-resolution size, orientation applied.
    pub source_width: u32,
    pub source_height: u32,
    /// Brightest channel value (scRGB; the SDR base for a gain map image).
    pub peak: f32,
    pub decode_ms: f32,
    /// The primaries the file was in ("sRGB", "Display P3", …; "" when not one of those).
    pub space: &'static str,
    pub file: FileMeta,
}

/// About the file rather than its pixels, for the title bar and the info panel.
#[derive(Clone, Debug, Default)]
pub struct FileMeta {
    pub size: u64,
    pub modified: Option<std::time::SystemTime>,
    /// When the photo was taken (Exif `DateTimeOriginal`).
    pub taken: Option<lightcraft_meta::DateTime>,
    /// Exif / XMP star rating (0..=5; -1 = rejected).
    pub rating: Option<i8>,
    /// How it was taken.
    pub details: crate::details::Details,
}

impl FileMeta {
    fn read(path: &Path, bytes: &[u8]) -> FileMeta {
        let fs = std::fs::metadata(path).ok();
        let m = crate::details::read(bytes);
        FileMeta {
            details: crate::details::Details::new(&m),
            size: fs.as_ref().map_or(bytes.len() as u64, std::fs::Metadata::len),
            modified: fs.and_then(|f| f.modified().ok()),
            taken: m.capture_time,
            rating: m.rating,
        }
    }
}

/// The name of the RGB space whose → sRGB matrix is `m` (identity: sRGB).
fn space_name(m: &[[f32; 3]; 3]) -> &'static str {
    use lightcraft_color::{ADOBE_RGB, DISPLAY_P3, PROPHOTO, REC2020, SRGB};
    [SRGB, DISPLAY_P3, ADOBE_RGB, REC2020, PROPHOTO]
        .into_iter()
        .find(|s| {
            let k = s.to_space(&SRGB).to_f32();
            (0..3).all(|i| (0..3).all(|j| (k[i][j] - m[i][j]).abs() < 2e-3))
        })
        .map_or("", |s| if s.name.starts_with("Adobe") { "Adobe RGB" } else { s.name })
}

impl HdrImage {
    /// The brightest value the image reaches on a display with `headroom` (for a gain map image
    /// at most: its brightest base value with the largest gain).
    fn peak_at(&self, headroom: f32) -> f32 {
        let Some(g) = &self.gain else { return self.peak };
        let (m, w) = (&g.meta, gainmap::weight(&g.meta, headroom));
        (0..3).map(|c| (self.peak + m.base_offset[c]) * (m.max[c].max(m.min[c]) * w).exp2() - m.alternate_offset[c]).fold(0.0, f32::max)
    }

    /// Whether showing it in SDR (if `sdr`) makes it so.
    pub fn made_sdr(&self, sdr: bool) -> bool {
        sdr && self.to_sdr.is_some()
    }

    /// How far below `headroom` the highlight roll-off starts: 0 (no roll-off) for an SDR image
    /// or one that fits, else as much as the image goes over, up to a fifth of the headroom.
    /// Growing from 0, it doesn't make highlights jump as the headroom passes the image's peak.
    pub fn roll_off_room(&self, headroom: f32) -> f32 {
        if self.kind == HdrKind::Sdr || !(headroom.is_finite() && headroom >= 1.0) {
            return 0.0;
        }
        (self.peak_at(headroom) - headroom).clamp(0.0, 0.2 * headroom)
    }

    /// A one-row image of `pixels`, for tests.
    #[cfg(test)]
    pub(crate) fn test_row(kind: HdrKind, pixels: &[[f32; 3]]) -> HdrImage {
        let w = pixels.len() as u32;
        HdrImage {
            width: w,
            height: 1,
            rgba: pixels.iter().flat_map(|p| [p[0], p[1], p[2], 1.0]).map(|v| half::f16::from_f32(v).to_bits()).collect(),
            gain: None,
            raw_preview: false,
            raw_mode: RawMode::Preview,
            to_sdr: None,
            animation: None,
            to_srgb: lightcraft_color::Mat3::IDENTITY.to_f32(),
            kind,
            format: "png",
            source_width: w,
            source_height: 1,
            peak: pixels.iter().flatten().copied().fold(0.0, f32::max),
            decode_ms: 0.0,
            space: "sRGB",
            file: FileMeta::default(),
        }
    }

    pub fn bytes(&self) -> usize {
        self.rgba.len() * 2 + self.gain.as_ref().map_or(0, |g| g.data.len()) + self.animation.as_ref().map_or(0, Animation::bytes)
    }
}

/// An animation's frames, the image's size: opaque 8-bit sRGB RGBA (transparency already over
/// the checkerboard), with how long each shows.
pub struct Animation {
    pub frames: Vec<Vec<u8>>,
    /// Seconds per frame.
    pub delays: Vec<f32>,
}

impl Animation {
    fn bytes(&self) -> usize {
        self.frames.iter().map(Vec::len).sum()
    }

    pub fn duration(&self) -> f32 {
        self.delays.iter().sum()
    }

    /// The frame showing `t` seconds in (looping), and the seconds until the next one.
    pub fn frame_at(&self, t: f64) -> (usize, f64) {
        let total = f64::from(self.duration());
        if self.frames.len() < 2 || total <= 0.0 {
            return (0, f64::INFINITY);
        }
        let mut t = t.rem_euclid(total);
        for (i, d) in self.delays.iter().enumerate() {
            let d = f64::from(*d);
            if t < d {
                return (i, d - t);
            }
            t -= d;
        }
        (self.frames.len() - 1, f64::from(self.delays[self.frames.len() - 1]))
    }
}

/// Linear-light pixels from a decoder, before the shared finish (matrix, orientation, f16).
pub(crate) struct Linear {
    pub image: Rgb32f,
    pub alpha: Option<Plane>,
    /// Linear source primaries → linear sRGB.
    pub to_srgb: [[f32; 3]; 3],
    /// EXIF orientation still to apply (1 = none).
    pub orientation: u16,
    pub kind: HdrKind,
    pub format: &'static str,
    /// Full-resolution stored size (orientation not applied).
    pub source: (u32, u32),
    /// The gain map of a gain map image (stored orientation).
    pub gain: Option<(GainImage, GainMapMeta)>,
    /// A camera RAW's embedded preview, not its sensor data.
    pub raw_preview: bool,
    /// How to show it in SDR instead (a RAW developed in HDR).
    pub to_sdr: Option<ToSdr>,
    /// An animated image's frames, already fitted (no orientation).
    pub animation: Option<Animation>,
}

/// Read and decode `path`.
pub fn decode_file(path: &Path, target: &DecodeTarget) -> Result<HdrImage, String> {
    decode_file_keeping(path, target, false)
}

/// As [`decode_file`]; `keep`: if it is a camera RAW, keep its unpacked data (and no other's) to
/// decode it again sooner.
pub fn decode_file_keeping(path: &Path, target: &DecodeTarget, keep: bool) -> Result<HdrImage, String> {
    let t0 = Instant::now();
    let stamp = if keep { raw::Stamp::new(path) } else { None };
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    // (the decoding stays on this thread: one that has just woken may be on a slower core, where
    // unpacking a RAW, which takes one thread, would take much longer)
    let (lin, file) = std::thread::scope(|s| {
        let file = s.spawn(|| FileMeta::read(path, &bytes));
        (decode_linear(&bytes, target, stamp.as_ref()), file.join().unwrap_or_default())
    });
    let lin = lin?;
    drop(bytes); // (can be 100+ MB; not needed for the finish)
    let mut img = finish(lin, target);
    img.file = file;
    img.decode_ms = t0.elapsed().as_secs_f32() * 1000.0;
    Ok(img)
}

/// A camera RAW's embedded preview, whatever its size, as a quick stand-in while the RAW
/// develops (its source size scaled to the sensor's, so it lays out as the developed image will).
pub fn decode_preview_file(path: &Path, target: &DecodeTarget) -> Result<HdrImage, String> {
    let t0 = Instant::now();
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    if !matches!(lightcraft_codecs::sniff(&bytes), Some(Format::RawTiffLike | Format::RawOther)) {
        return Err("not a camera RAW".into());
    }
    let mut lin = other::raw_preview(&bytes, target)?;
    if let Ok(info) = lightcraft_raw::probe_info(&bytes) {
        let (dw, dh) = info.developed_size();
        let (pw, ph) = lin.source;
        // a preview of another shape is an edit's crop (some DNGs), not the photo as it develops
        let shape = |a: f64, b: f64| a.max(b) / a.min(b).max(1.0);
        // (or the whole sensor's, as an aspect-ratio crop is undone for the Default look)
        let a = &info.active_area;
        let same = |w: usize, h: usize| (shape(f64::from(pw), f64::from(ph)) / shape(w as f64, h as f64) - 1.0).abs() <= 0.03;
        if !same(dw, dh) && !same(a.width, a.height) {
            return Err(format!("the embedded preview ({pw}x{ph}) is cropped"));
        }
        let k = dw.max(dh) as f64 / f64::from(pw.max(ph).max(1));
        if k > 1.0 {
            lin.source = ((f64::from(pw) * k).round() as u32, (f64::from(ph) * k).round() as u32);
        }
    }
    let file = FileMeta::read(path, &bytes);
    drop(bytes);
    let mut img = finish(lin, target);
    img.file = file;
    img.decode_ms = t0.elapsed().as_secs_f32() * 1000.0;
    Ok(img)
}

/// Decode `bytes` at full size for converting: nothing scaled, turned or put over a background.
/// A camera RAW is developed (in HDR or SDR) with `look`, or an error: never its preview.
pub(crate) fn decode_full(bytes: &[u8], hdr: bool, look: &RawLook) -> Result<Linear, String> {
    let raw = RawMode::new(hdr, true, *look);
    let target = DecodeTarget { fit: None, max_side: u32::MAX, raw };
    match lightcraft_codecs::sniff(bytes) {
        Some(Format::RawTiffLike | Format::RawOther) => raw::develop(bytes, &target, look, !hdr),
        _ => decode_linear(bytes, &target, None),
    }
}

/// Ease `c` into `headroom` from `room` below it (see [`HdrImage::roll_off_room`]), hue kept, as
/// the shader does.
pub fn roll_off(c: [f32; 3], headroom: f32, room: f32) -> [f32; 3] {
    let (peak, knee) = (c[0].max(c[1]).max(c[2]), headroom - room);
    if room <= 0.0 || peak <= knee {
        return c;
    }
    let k = (knee + room * (1.0 - (-(peak - knee) / room).exp())) / peak;
    c.map(|v| v * k)
}

fn decode_linear(bytes: &[u8], target: &DecodeTarget, kept: Option<&raw::Stamp>) -> Result<Linear, String> {
    match lightcraft_codecs::sniff(bytes) {
        Some(Format::Png) => match png_hdr::decode(bytes, target)? {
            Some(l) => Ok(l),
            None => from_codecs(bytes, target, HdrKind::Sdr),
        },
        Some(Format::Jpeg) => match gainmap::decode(bytes, target)? {
            Some(l) => Ok(l),
            None => from_codecs(bytes, target, HdrKind::Sdr),
        },
        Some(Format::Jxl) => match jxl_hdr::decode(bytes)? {
            Some(l) => Ok(l),
            None => from_codecs(bytes, target, HdrKind::Sdr),
        },
        Some(Format::Heif) => match nclx::hdr(bytes) {
            Some((tf, n)) => other::heif_hdr(bytes, tf, n),
            None => from_codecs(bytes, target, HdrKind::Sdr),
        },
        #[cfg(feature = "avif")]
        Some(Format::Avif) => avif::decode(bytes, target),
        #[cfg(not(feature = "avif"))]
        Some(Format::Avif) => Err("AVIF support is not built in (build with --features avif)".into()),
        Some(Format::RawTiffLike | Format::RawOther) => raw::decode(bytes, target, kept),
        Some(Format::Gif) => match anim::gif(bytes, target)? {
            Some(l) => Ok(l),
            None => from_codecs(bytes, target, HdrKind::Sdr),
        },
        Some(_) => from_codecs(bytes, target, HdrKind::Sdr),
        None if other::is_exr(bytes) => other::exr(bytes, target),
        None if other::is_radiance(bytes) => other::radiance(bytes, target),
        None => Err("not a recognised image format".into()),
    }
}

/// Decode through LightCraft's codecs (JPEG, PNG, TIFF, WebP, GIF, BMP, PSD, JPEG XL, HEIC).
pub(crate) fn from_codecs(bytes: &[u8], target: &DecodeTarget, kind: HdrKind) -> Result<Linear, String> {
    let orientation = lightcraft_codecs::read_header(bytes).map(|h| h.orientation).unwrap_or(1);
    let opts = DecodeOptions { max_size: Some(stored_box(target, orientation)), ..Default::default() };
    let d = lightcraft_codecs::decode(bytes, opts).map_err(|e| e.to_string())?;
    let kind = if kind == HdrKind::Sdr && d.float { HdrKind::Linear } else { kind };
    Ok(Linear {
        to_srgb: d.space.to_space(&lightcraft_color::SRGB).to_f32(),
        image: d.image,
        alpha: d.alpha,
        orientation: d.orientation,
        kind,
        format: d.format.extension(),
        source: (d.source_width, d.source_height),
        gain: None,
        raw_preview: false,
        to_sdr: None,
        animation: None,
    })
}

/// The fit box in stored (pre-orientation) terms, capped at the texture limit.
pub(crate) fn stored_box(target: &DecodeTarget, orientation: u16) -> (u32, u32) {
    let max = target.max_side.max(1);
    match target.fit {
        Some((w, h)) if rotates(orientation) => (h.min(max), w.min(max)),
        Some((w, h)) => (w.min(max), h.min(max)),
        None => (max, max),
    }
}

/// EXIF orientations 5..=8 swap width and height.
fn rotates(orientation: u16) -> bool {
    (5..=8).contains(&orientation)
}

/// Fit `img` (and `alpha`) within the target box, for decoders that only decode at full size.
pub(crate) fn fit_to(img: Rgb32f, alpha: Option<Plane>, target: &DecodeTarget, orientation: u16) -> (Rgb32f, Option<Plane>) {
    let (bw, bh) = stored_box(target, orientation);
    if img.width <= bw as usize && img.height <= bh as usize {
        return (img, alpha);
    }
    let s = (f64::from(bw) / img.width as f64).min(f64::from(bh) / img.height as f64);
    // box is exact for ≥ 2× reductions and much faster; Mitchell for gentle ones
    let filter = if s <= 0.5 { Filter::Box } else { Filter::Mitchell };
    let out = shrink::fit(&img, bw as usize, bh as usize, filter);
    let alpha = alpha.map(|a| shrink::fit(&a, bw as usize, bh as usize, filter));
    (out, alpha)
}

/// Shared finish: fit, orientation, primaries to sRGB, alpha over a checkerboard, half floats.
fn finish(lin: Linear, target: &DecodeTarget) -> HdrImage {
    let Linear { image, alpha, to_srgb, orientation, kind, format, source, gain, animation, raw_preview, to_sdr: raw_to_sdr } = lin;
    let (image, alpha) = fit_to(image, alpha, target, orientation);
    let o = Orientation::from_exif(orientation);
    let (image, alpha) = if orientation > 1 { (image.into_oriented(o), alpha.map(|a| a.into_oriented(o))) } else { (image, alpha) };
    let alpha = alpha.filter(|a| a.width == image.width && a.height == image.height);
    let (w, h) = (image.width, image.height);
    let space = space_name(&to_srgb);
    let identity_m = lightcraft_color::Mat3::IDENTITY.to_f32();
    // a gain map applies in the base's own primaries: the shader converts after it
    let (to_srgb, shader_m) = if gain.is_some() { (identity_m, to_srgb) } else { (to_srgb, identity_m) };
    let identity = to_srgb == identity_m;
    let gain = gain.map(|(g, meta)| gain_texture(&g, meta, o));

    let mut rgba = vec![0u16; w * h * 4];
    let mut row_peaks = vec![0f32; h];
    let peaks_ptr = std::sync::Mutex::new(&mut row_peaks);
    par_rows(&mut rgba, w * 4, |y, row| {
        let src = image.row(y);
        let a = alpha.as_ref().map(|a| a.row(y));
        let mut peak = 0f32;
        let mut line = vec![1f32; w * 4];
        for (x, (out, p)) in line.as_chunks_mut::<4>().0.iter_mut().zip(src).enumerate() {
            let mut c = if identity { *p } else { hdr_tf::mat_apply(&to_srgb, *p) };
            if let Some(a) = a {
                let av = a[x].clamp(0.0, 1.0);
                let bg = checker(x, y);
                c = c.map(|v| v * av + bg * (1.0 - av));
            }
            for (o, v) in out.iter_mut().zip(c) {
                let v = if v.is_finite() { v } else { 0.0 };
                peak = peak.max(v);
                *o = v;
            }
        }
        // (a whole row at once uses the processor's own conversion)
        row.reinterpret_cast_mut::<half::f16>().convert_from_f32_slice(&line);
        if let Ok(mut p) = peaks_ptr.lock() {
            p[y] = peak;
        }
    });
    let peak = row_peaks.iter().copied().fold(0f32, f32::max);
    let (sw, sh) = if rotates(orientation) { (source.1, source.0) } else { source };
    HdrImage {
        width: w as u32,
        height: h as u32,
        rgba,
        gain,
        raw_preview,
        raw_mode: target.raw,
        to_sdr: raw_to_sdr,
        animation,
        to_srgb: shader_m,
        kind,
        format,
        source_width: sw,
        source_height: sh,
        peak,
        decode_ms: 0.0,
        space,
        file: FileMeta::default(),
    }
}

/// The gain map's codes for the GPU, oriented like the base.
fn gain_texture(g: &GainImage, meta: GainMapMeta, o: Orientation) -> GainTexture {
    if g.channels == 1 {
        let img = Image::<u8>::from_fn(g.width, g.height, |x, y| g.data[y * g.width + x]);
        let img = if o == Orientation::Normal { img } else { img.into_oriented(o) };
        return GainTexture { width: img.width as u32, height: img.height as u32, channels: 1, data: img.data, meta };
    }
    let img = Image::<[u8; 4]>::from_fn(g.width, g.height, |x, y| {
        let i = (y * g.width + x) * 3;
        [g.data[i], g.data[i + 1], g.data[i + 2], 255]
    });
    let img = if o == Orientation::Normal { img } else { img.into_oriented(o) };
    GainTexture { width: img.width as u32, height: img.height as u32, channels: 4, data: img.data.into_flattened(), meta }
}

/// The transparency checkerboard (dark, linear).
pub(crate) fn checker(x: usize, y: usize) -> f32 {
    if (x / 16 + y / 16).is_multiple_of(2) { 0.05 } else { 0.10 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_box_follows_orientation_and_texture_limit() {
        let t = DecodeTarget { fit: Some((2000, 1000)), max_side: 16384, raw: RawMode::Preview };
        assert_eq!(stored_box(&t, 1), (2000, 1000));
        assert_eq!(stored_box(&t, 6), (1000, 2000));
        let t = DecodeTarget { fit: None, max_side: 8192, raw: RawMode::Preview };
        assert_eq!(stored_box(&t, 1), (8192, 8192));
    }

    #[test]
    fn roll_off_starts_smoothly_and_only_when_needed() {
        let sdr = HdrImage::test_row(HdrKind::Sdr, &[[1.0; 3]]);
        assert_eq!(sdr.roll_off_room(1.0), 0.0);
        let hdr = HdrImage::test_row(HdrKind::Pq, &[[4.0; 3]]);
        assert_eq!(hdr.roll_off_room(5.0), 0.0);
        assert_eq!(hdr.roll_off_room(4.0), 0.0);
        assert!((hdr.roll_off_room(3.99) - 0.01).abs() < 1e-5);
        assert!((hdr.roll_off_room(2.0) - 0.4).abs() < 1e-6);
        assert_eq!(hdr.roll_off_room(0.0), 0.0); // unknown headroom
    }

    #[test]
    fn gain_map_roll_off_counts_the_gain() {
        let meta = GainMapMeta { max: [3.0; 3], alternate_headroom: 2.0, ..Default::default() };
        let mut img = HdrImage::test_row(HdrKind::GainMap { alternate: 4.0 }, &[[1.0; 3]]);
        img.gain = Some(GainTexture { width: 1, height: 1, channels: 1, data: vec![255], meta });
        assert!(img.roll_off_room(1.0) < 0.02, "the SDR base fits");
        assert!((img.roll_off_room(4.0) - 0.8).abs() < 1e-5, "8x doesn't fit in 4x");
        assert_eq!(img.roll_off_room(16.0), 0.0);
    }

    #[test]
    fn finish_converts_orients_and_keeps_hdr_values() {
        let mut image = Rgb32f::new(2, 1);
        image.data = vec![[4.0, 2.0, 1.0], [0.5, 0.25, 0.0]];
        let lin = Linear {
            image,
            alpha: None,
            to_srgb: lightcraft_color::Mat3::IDENTITY.to_f32(),
            orientation: 6, // rotate 90° cw: 2×1 becomes 1×2
            kind: HdrKind::Pq,
            format: "png",
            source: (2, 1),
            gain: None,
            raw_preview: false,
            to_sdr: None,
            animation: None,
        };
        let img = finish(lin, &DecodeTarget { fit: None, max_side: 16384, raw: RawMode::Preview });
        assert_eq!((img.width, img.height), (1, 2));
        assert_eq!((img.source_width, img.source_height), (1, 2));
        assert_eq!(img.peak, 4.0);
        let px: Vec<f32> = img.rgba.iter().map(|b| half::f16::from_bits(*b).to_f32()).collect();
        assert_eq!(&px[..4], &[4.0, 2.0, 1.0, 1.0]);
        assert_eq!(&px[4..], &[0.5, 0.25, 0.0, 1.0]);
    }
}
