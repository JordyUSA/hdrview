//! Decode any supported file to scRGB half floats: linear sRGB primaries, 1.0 = SDR white,
//! values above 1 kept (HDR), ready to upload as an `Rgba16Float` texture.

mod gainmap;
pub mod hdr_tf;
mod nclx;
mod other;
mod png_hdr;

#[cfg(feature = "avif")]
mod avif;

use std::path::Path;
use std::time::Instant;

use lightcraft_codecs::{DecodeOptions, Format};
use lightcraft_geom::Orientation;
use lightcraft_raster::resample::{self, Filter};
use lightcraft_raster::{Plane, Rgb32f, par_rows};

/// What kind of dynamic range an image has, as shown in the info overlay.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum HdrKind {
    Sdr,
    Pq,
    Hlg,
    /// A gain map image, rebuilt at this weight (0 = SDR base, 1 = full HDR rendition).
    GainMap { weight: f32 },
    /// Scene- or display-linear float data (EXR, Radiance, float TIFF/JXL).
    Linear,
}

impl HdrKind {
    pub fn label(self) -> String {
        match self {
            HdrKind::Sdr => "SDR".into(),
            HdrKind::Pq => "HDR (PQ)".into(),
            HdrKind::Hlg => "HDR (HLG)".into(),
            HdrKind::GainMap { weight } => format!("HDR (gain map, {:.0} %)", weight * 100.0),
            HdrKind::Linear => "HDR (linear float)".into(),
        }
    }

    pub fn is_gain_map(self) -> bool {
        matches!(self, HdrKind::GainMap { .. })
    }
}

/// How large and for which display to decode.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DecodeTarget {
    /// Fit within this box (display orientation, never upscales); `None` = full resolution.
    pub fit: Option<(u32, u32)>,
    /// The GPU's largest texture side: larger images are scaled down to it.
    pub max_side: u32,
    /// Display headroom (highest scRGB value it shows); ≤ 1 = an SDR display.
    pub headroom: f32,
}

/// A decoded image as RGBA half floats (scRGB).
pub struct HdrImage {
    pub width: u32,
    pub height: u32,
    /// `width × height × 4` IEEE half floats (bits).
    pub rgba: Vec<u16>,
    pub kind: HdrKind,
    pub format: &'static str,
    /// Full-resolution size, orientation applied.
    pub source_width: u32,
    pub source_height: u32,
    /// Brightest channel value (scRGB).
    pub peak: f32,
    pub decode_ms: f32,
}

impl HdrImage {
    pub fn bytes(&self) -> usize {
        self.rgba.len() * 2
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
}

/// Read and decode `path`.
pub fn decode_file(path: &Path, target: &DecodeTarget) -> Result<HdrImage, String> {
    let t0 = Instant::now();
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    let mut img = decode_bytes(&bytes, target)?;
    img.decode_ms = t0.elapsed().as_secs_f32() * 1000.0;
    Ok(img)
}

/// Decode an in-memory file.
pub fn decode_bytes(bytes: &[u8], target: &DecodeTarget) -> Result<HdrImage, String> {
    let lin = decode_linear(bytes, target)?;
    Ok(finish(lin, target))
}

fn decode_linear(bytes: &[u8], target: &DecodeTarget) -> Result<Linear, String> {
    match lightcraft_codecs::sniff(bytes) {
        Some(Format::Png) => match png_hdr::decode(bytes, target)? {
            Some(l) => Ok(l),
            None => from_codecs(bytes, target, HdrKind::Sdr),
        },
        Some(Format::Jpeg) => match gainmap::decode(bytes, target)? {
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
        Some(Format::RawTiffLike | Format::RawOther) => other::raw_preview(bytes, target),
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
    let out = resample::fit(&img, bw as usize, bh as usize, filter);
    let alpha = alpha.map(|a| resample::fit(&a, bw as usize, bh as usize, filter));
    (out, alpha)
}

/// Shared finish: fit, orientation, primaries to sRGB, alpha over a checkerboard, half floats.
fn finish(lin: Linear, target: &DecodeTarget) -> HdrImage {
    let Linear { image, alpha, to_srgb, orientation, kind, format, source } = lin;
    let (image, alpha) = fit_to(image, alpha, target, orientation);
    let o = Orientation::from_exif(orientation);
    let (image, alpha) = if orientation > 1 { (image.into_oriented(o), alpha.map(|a| a.into_oriented(o))) } else { (image, alpha) };
    let alpha = alpha.filter(|a| a.width == image.width && a.height == image.height);
    let (w, h) = (image.width, image.height);
    let identity = to_srgb == lightcraft_color::Mat3::IDENTITY.to_f32();

    let mut rgba = vec![0u16; w * h * 4];
    let mut row_peaks = vec![0f32; h];
    let peaks_ptr = std::sync::Mutex::new(&mut row_peaks);
    par_rows(&mut rgba, w * 4, |y, row| {
        let src = image.row(y);
        let a = alpha.as_ref().map(|a| a.row(y));
        let mut peak = 0f32;
        for (x, (out, p)) in row.as_chunks_mut::<4>().0.iter_mut().zip(src).enumerate() {
            let mut c = if identity { *p } else { hdr_tf::mat_apply(&to_srgb, *p) };
            if let Some(a) = a {
                let av = a[x].clamp(0.0, 1.0);
                let bg = checker(x, y);
                c = c.map(|v| v * av + bg * (1.0 - av));
            }
            for (o, v) in out.iter_mut().zip(c) {
                let v = if v.is_finite() { v } else { 0.0 };
                peak = peak.max(v);
                *o = half::f16::from_f32(v).to_bits();
            }
            out[3] = half::f16::ONE.to_bits();
        }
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
        kind,
        format,
        source_width: sw,
        source_height: sh,
        peak,
        decode_ms: 0.0,
    }
}

/// The transparency checkerboard (dark, linear).
fn checker(x: usize, y: usize) -> f32 {
    if (x / 16 + y / 16).is_multiple_of(2) { 0.05 } else { 0.10 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_box_follows_orientation_and_texture_limit() {
        let t = DecodeTarget { fit: Some((2000, 1000)), max_side: 16384, headroom: 4.0 };
        assert_eq!(stored_box(&t, 1), (2000, 1000));
        assert_eq!(stored_box(&t, 6), (1000, 2000));
        let t = DecodeTarget { fit: None, max_side: 8192, headroom: 4.0 };
        assert_eq!(stored_box(&t, 1), (8192, 8192));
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
        };
        let img = finish(lin, &DecodeTarget { fit: None, max_side: 16384, headroom: 4.0 });
        assert_eq!((img.width, img.height), (1, 2));
        assert_eq!((img.source_width, img.source_height), (1, 2));
        assert_eq!(img.peak, 4.0);
        let px: Vec<f32> = img.rgba.iter().map(|b| half::f16::from_bits(*b).to_f32()).collect();
        assert_eq!(&px[..4], &[4.0, 2.0, 1.0, 1.0]);
        assert_eq!(&px[4..], &[0.5, 0.25, 0.0, 1.0]);
    }
}
