//! Camera RAWs developed from their sensor data in HDR: scene-linear, with an optional look
//! (exposure, a contrast curve, saturation, the DNG's own profile tables) on top.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::SystemTime;

use lightcraft_color::REC2020;
use lightcraft_raster::{Rgb32f, par_rows};
use rayon::prelude::*;
use lightcraft_raw::{Method, RawData, RawImage, color, highlight, profile::ProfileTables};

#[path = "adobe_coeff.rs"]
mod adobe_coeff;

use super::hdr_tf;
use super::other::raw_preview;
use super::{DecodeTarget, HdrKind, Linear, stored_box};

/// Sensor clip in normalised units, a little under the white level (DNG white levels are nominal).
const CLIP: f32 = 0.99;

/// An embedded preview is used while its long side is at least this share of the pixels the
/// target needs; smaller ones are only blurry enlargements, so the sensor data is developed.
const PREVIEW_ENOUGH: f64 = 0.75;

/// Where SDR developing starts rolling highlights off towards white.
const SDR_KNEE: f32 = 0.8;

/// The contrast curve's strength at `contrast = 1` (see [`contrast_curve`]); larger would bend
/// the shadows back on themselves.
const CURVE_MAX: f32 = 10.0;

/// The contrast curve's pivot, sRGB-encoded: middle grey (0.18 linear) stays put.
const CURVE_PIVOT: f32 = 0.46;

/// How a developed RAW looks. Applied in linear BT.2020, in this order: the DNG profile tables,
/// exposure, contrast (below SDR white only), saturation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RawLook {
    /// EV on top of the file's `BaselineExposure`. Sensor data puts middle grey about three stops
    /// under the clip; a camera's tone curve lifts the midtones by about a stop.
    pub exposure: f32,
    /// Strength (0..=1) of a per-channel S-curve below SDR white, as cameras apply: deeper
    /// shadows, brighter and more saturated midtones. 0 = linear.
    pub contrast: f32,
    /// Chroma scale around luminance (1 = the camera matrix alone).
    pub saturation: f32,
    /// Apply the DNG's `ProfileHueSatMap` / `ProfileLookTable` (other RAWs have none).
    pub profile: bool,
    /// Rebuild partly clipped highlights from nearby colour (else: clip them neutral).
    pub rebuild_highlights: bool,
    /// Ignore the rest and develop with LibRaw's defaults (see [`libraw_tone`]), in HDR with
    /// what they clip kept.
    pub default_look: bool,
    /// With [`RawLook::default_look`]: hold large bright areas near SDR white (see
    /// [`HighlightExpansion::for_image`]); else every photo's highlights are lifted fully.
    pub cap_highlights: bool,
}

impl RawLook {
    /// Colorimetric: what the camera's colour matrix says the scene was.
    pub const ACCURATE: RawLook =
        RawLook { exposure: 1.0, contrast: 0.0, saturation: 1.0, profile: false, rebuild_highlights: true, default_look: false, cap_highlights: false };
    /// Close to a camera's own rendering, with the highlights kept in HDR.
    pub const CAMERA: RawLook =
        RawLook { exposure: 1.0, contrast: 0.6, saturation: 1.6, profile: true, rebuild_highlights: true, default_look: false, cap_highlights: false };
    /// LibRaw's default colours and brightness; in HDR, the highlights they clip are kept.
    pub const DEFAULT: RawLook = RawLook { default_look: true, ..RawLook::CAMERA };
}

impl Default for RawLook {
    fn default() -> RawLook {
        RawLook::DEFAULT
    }
}

/// How camera RAWs are shown.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RawMode {
    /// The camera's embedded preview (developed when that is missing or too small).
    Preview,
    /// Developed from the sensor data, within SDR white.
    Sdr(RawLook),
    /// Developed from the sensor data, highlights kept above SDR white.
    Hdr(RawLook),
}

impl RawMode {
    /// What to decode to show RAWs as `self` asks, when they are decoded as `now`: Default's SDR is
    /// made of its HDR (see [`ToSdr`]), capped or not as that is.
    pub fn decoded(self, now: RawMode) -> RawMode {
        let RawMode::Sdr(look) = self else { return self };
        match now {
            _ if !look.default_look => self,
            RawMode::Hdr(l) if RawLook { cap_highlights: false, ..l } == look => now,
            _ => RawMode::Hdr(look),
        }
    }

    /// The mode for these settings, without what makes no difference to it: two modes that
    /// develop alike are equal.
    pub fn new(hdr: bool, develop_sdr: bool, look: RawLook) -> RawMode {
        let cap_highlights = look.cap_highlights && look.default_look && hdr;
        let look = RawLook { cap_highlights, ..look };
        match (hdr, develop_sdr) {
            (true, _) => RawMode::Hdr(look),
            (false, true) => RawMode::Sdr(look),
            (false, false) => RawMode::Preview,
        }
    }
}

/// A camera RAW as `target.raw` asks. One that can't be developed shows its embedded preview; a
/// preview that is missing or too small for `target` is developed instead, within SDR white.
///
/// `kept` is the file's, if its unpacked data is to be kept for the next time (see [`Kept`]).
pub(crate) fn decode(bytes: &[u8], target: &DecodeTarget, kept: Option<&Stamp>) -> Result<Linear, String> {
    let developed = match &target.raw {
        RawMode::Hdr(look) => Some(unpack(bytes, kept).and_then(|raw| develop_unpacked(raw, bytes, target, look, false))),
        RawMode::Sdr(look) => Some(unpack(bytes, kept).and_then(|raw| develop_unpacked(raw, bytes, target, look, true))),
        RawMode::Preview => None,
    };
    if let Some(developed) = developed {
        return developed.or_else(|e| {
            log::warn!("RAW develop failed ({e}); showing the embedded preview");
            raw_preview(bytes, target)
        });
    }
    let preview = raw_preview(bytes, target);
    if let Ok(p) = &preview
        && !preview_too_small(bytes, p.source, target)
    {
        return preview;
    }
    match develop(bytes, target, &RawLook::CAMERA, true) {
        Ok(l) => Ok(l),
        Err(e) => {
            log::warn!("RAW develop failed ({e}); showing the embedded preview");
            preview
        }
    }
}

/// Whether a `preview`-sized embedded image has clearly fewer pixels than `target` would show of
/// the sensor data.
fn preview_too_small(bytes: &[u8], preview: (u32, u32), target: &DecodeTarget) -> bool {
    let Ok(info) = lightcraft_raw::probe_info(bytes) else { return false };
    let (dw, dh) = info.developed_size();
    let (bw, bh) = stored_box(target, info.orientation.to_exif());
    let scale = (f64::from(bw) / dw as f64).min(f64::from(bh) / dh as f64).min(1.0);
    let need = dw.max(dh) as f64 * scale;
    (f64::from(preview.0.max(preview.1))) < need * PREVIEW_ENOUGH
}

/// A camera RAW developed from its sensor data: demosaiced (binned 2×+ when it is to be shown that
/// much smaller), clipped highlights handled, as-shot white balance, the camera's colour matrix to
/// linear BT.2020, `look`, and scene-linear values kept above SDR white (`sdr`: rolled off to it).
pub(crate) fn develop(bytes: &[u8], target: &DecodeTarget, look: &RawLook, sdr: bool) -> Result<Linear, String> {
    develop_unpacked(unpack(bytes, None)?, bytes, target, look, sdr)
}

/// Which version of which file.
#[derive(Clone, Debug, PartialEq)]
pub struct Stamp {
    path: PathBuf,
    size: u64,
    modified: Option<SystemTime>,
}

impl Stamp {
    pub fn new(path: &Path) -> Option<Stamp> {
        let m = std::fs::metadata(path).ok()?;
        Some(Stamp { path: path.to_path_buf(), size: m.len(), modified: m.modified().ok() })
    }
}

/// The unpacked sensor data of the RAW on screen: unpacking is slow (one thread, for most formats),
/// and another look or the full size needs the same.
static KEPT: Mutex<Option<(Stamp, Arc<RawImage>)>> = Mutex::new(None);

/// The most sensor data to keep, bytes.
const KEEP_MAX: usize = 160 << 20;

/// Let go of the kept sensor data.
pub fn forget_kept() {
    *KEPT.lock().unwrap_or_else(PoisonError::into_inner) = None;
}

fn unpack(bytes: &[u8], kept: Option<&Stamp>) -> Result<RawImage, String> {
    let slot = || KEPT.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(stamp) = kept {
        let found = slot().as_ref().filter(|(s, _)| s == stamp).map(|(_, raw)| raw.clone());
        if let Some(raw) = found {
            return Ok((*raw).clone()); // (developing changes it; copying is quick)
        }
    }
    let raw = lightcraft_raw::decode(bytes).map_err(|e| e.to_string())?;
    if let Some(stamp) = kept {
        let size = match &raw.data {
            RawData::U16(v) => v.len() * 2,
            RawData::F32(v) => v.len() * 4,
        };
        // the last one goes first: never two
        *slot() = None;
        if size <= KEEP_MAX {
            *slot() = Some((stamp.clone(), Arc::new(raw.clone())));
        }
    }
    Ok(raw)
}

/// `raw` is `bytes` unpacked.
fn develop_unpacked(mut raw: RawImage, bytes: &[u8], target: &DecodeTarget, look: &RawLook, sdr: bool) -> Result<Linear, String> {
    // where the sensor clips, in normalised units
    let mut clip = CLIP;
    let limit = linearity_limit(bytes).and_then(|limit| early_saturation(&raw, limit));
    fill_matrix(&mut raw, look.default_look);
    if look.default_look {
        raw.crop = without_aspect_crop(raw.crop, raw.active_area);
        match limit {
            Some(limit) => raw.white.iter_mut().for_each(|w| *w = limit),
            None => adjust_maximum(&mut raw),
        }
    } else if let Some(limit) = limit {
        // (the camera's own pictures, which these looks are nearer to, keep the full range's
        // brightness: only what is clipped is told by the limit)
        let black = raw.black.mean();
        clip *= (limit - black) / (raw.white_at(0) - black);
    }
    let orientation = raw.orientation.to_exif();
    let (dw, dh) = raw.info().developed_size();
    let (bw, bh) = stored_box(target, orientation);
    let k = (dw / bw.max(1) as usize).min(dh / bh.max(1) as usize);
    let binned = if k >= 2 { raw.develop_binned_masked(k, clip).map_err(|e| e.to_string())? } else { None };
    let white = color::as_shot_white_xy(&raw);
    let t = color::camera_transform(&raw, white);
    let rebuild = look.rebuild_highlights || look.default_look;
    let mut image = match binned {
        Some((mut img, mask)) if rebuild => {
            highlight::reconstruct_masked(&mut img, t.wb, clip, [1.0; 3], &mask);
            img
        }
        Some((img, _)) => img,
        None => {
            let mut img = raw.develop(Method::Ppg).map_err(|e| e.to_string())?;
            if rebuild {
                highlight::reconstruct(&mut img, t.wb, clip);
            }
            img
        }
    };
    if !rebuild {
        highlight::clip_neutral(&mut image, t.wb, clip);
    }
    let to_srgb = hdr_tf::to_srgb_matrix(&REC2020);
    if look.default_look {
        let mut to_sdr = None;
        libraw_tone(&mut image, &mat_mul(&to_srgb, &t.matrix.to_f32()), t.wb);
        if sdr {
            clip_white(&mut image);
        } else {
            to_sdr = Some(ToSdr { lift: lift_highlights(&mut image, look.cap_highlights) });
        }
        return Ok(Linear {
            image,
            alpha: None,
            to_srgb: lightcraft_color::Mat3::IDENTITY.to_f32(),
            orientation,
            kind: if sdr { HdrKind::Sdr } else { HdrKind::Raw },
            format: "raw",
            source: (dw as u32, dh as u32),
            gain: None,
            raw_preview: false,
            to_sdr,
            animation: None,
        });
    }
    let tables = if look.profile { ProfileTables::new(&raw.color.profile, color::illuminant_weight(&raw.color, white)) } else { None };
    drop(raw);

    let gain = 2f64.powf(t.baseline_exposure + f64::from(look.exposure)) as f32;
    let m = t.matrix.to_f32();
    let wb = t.wb;
    let luma = hdr_tf::luma(&REC2020);
    // SDR rolls off in the display's (sRGB) primaries, where white is reached
    let k = look.contrast.clamp(0.0, 1.0) * CURVE_MAX;
    let w = image.width;
    par_rows(&mut image.data, w, |_, row| {
        for p in row {
            let rgb = hdr_tf::mat_apply(&m, [p[0] * wb[0], p[1] * wb[1], p[2] * wb[2]]);
            let rgb = match &tables {
                Some(t) => t.apply(rgb, gain),
                None => rgb.map(|v| v * gain),
            };
            let rgb = if k > 0.0 { rgb.map(|v| contrast_curve(v, k)) } else { rgb };
            let rgb = saturate(rgb, look.saturation, luma);
            *p = if sdr { sdr_roll_off(hdr_tf::mat_apply(&to_srgb, rgb).map(|v| v.max(0.0))) } else { rgb };
        }
    });
    Ok(Linear {
        image,
        alpha: None,
        to_srgb: if sdr { lightcraft_color::Mat3::IDENTITY.to_f32() } else { to_srgb },
        orientation,
        kind: if sdr { HdrKind::Sdr } else { HdrKind::Raw },
        format: "raw",
        source: (dw as u32, dh as u32),
        gain: None,
        raw_preview: false,
        to_sdr: None, // (its SDR is made before it is shrunk, which shows at strong colours)
        animation: None,
    })
}

/// Give a RAW without colour matrices of its own (most non-DNGs) its camera's: LightCraft's
/// measured ones, else Adobe's from LibRaw's table (LibRaw's choice, so first for `libraw_first`).
/// Without either, the generic camera model makes colours muted and casts them.
fn fill_matrix(raw: &mut RawImage, libraw_first: bool) {
    if color::has_matrix(&raw.color) {
        return;
    }
    let (make, model) = (raw.metadata.make.as_deref(), raw.metadata.model.as_deref().unwrap_or(""));
    let measured = lightcraft_raw::spectral::find(make, model);
    let adobe = make.and_then(|make| adobe_matrix(make, model));
    match (measured, adobe) {
        (Some(c), _) if !libraw_first || adobe.is_none() => {
            c.fill(&mut raw.color);
        }
        (_, Some(m)) => {
            raw.color.illuminant = [21, 0]; // D65
            raw.color.color_matrix = [Some(m), None];
            raw.color.forward_matrix = [None, None];
        }
        _ => log::info!("no colour matrix for {} {model}", make.unwrap_or("?")),
    }
}

/// Canon's American names for the bodies LibRaw's table lists by their European ones.
const CANON_REBELS: &[(&str, &str)] = &[
    ("REBEL XSI", "EOS 450D"), ("REBEL XS", "EOS 1000D"), ("REBEL T1I", "EOS 500D"), ("REBEL T2I", "EOS 550D"),
    ("REBEL T3I", "EOS 600D"), ("REBEL T3", "EOS 1100D"), ("REBEL T4I", "EOS 650D"), ("REBEL T5I", "EOS 700D"),
    ("REBEL T5", "EOS 1200D"), ("REBEL T6I", "EOS 750D"), ("REBEL T6S", "EOS 760D"), ("REBEL T6", "EOS 1300D"),
    ("REBEL T7I", "EOS 800D"), ("REBEL T7", "EOS 2000D"), ("REBEL T8I", "EOS 850D"), ("REBEL T100", "EOS 4000D"),
    ("REBEL SL1", "EOS 100D"), ("REBEL SL2", "EOS 200D"), ("REBEL SL3", "EOS 250D"),
];

/// XYZ (D65) → camera from LibRaw's `adobe_coeff` table, matched as LibRaw does: the first row
/// of the maker whose model prefix the model starts with (ignoring case), on the model without
/// the brand ("NIKON D610" → "D610", "Canon EOS 6D" → "EOS 6D").
fn adobe_matrix(make: &str, model: &str) -> Option<lightcraft_color::Mat3> {
    let brand = |name: &str| name.split_whitespace().next().unwrap_or("").to_lowercase();
    let lower = make.to_lowercase().replace([' ', '-'], "");
    let model_brand = brand(model);
    let maker = |row: &str| {
        let row = row.to_lowercase();
        lower.starts_with(&row) || row.starts_with(&brand(make)) || model_brand == row
    };
    let mut name = model.trim();
    if let Some((first, rest)) = name.split_once(' ')
        && (first.eq_ignore_ascii_case(&brand(make)) || adobe_coeff::ADOBE_COEFF.iter().any(|r| r.0.eq_ignore_ascii_case(first)))
    {
        name = rest.trim();
    }
    let mut name = name.to_uppercase();
    if let Some(rest) = name.strip_prefix("EOS ")
        && let Some((_, eu)) = CANON_REBELS.iter().find(|(us, _)| rest.trim_end_matches(" DIGITAL") == *us)
    {
        name = eu.to_string();
    }
    let (_, _, m) = adobe_coeff::ADOBE_COEFF.iter().find(|(mk, prefix, _)| maker(mk) && name.starts_with(&prefix.to_uppercase()))?;
    if m[0] == 0 {
        return None;
    }
    let v = |i: usize| f64::from(m[i]) / 10000.0;
    Some(lightcraft_color::Mat3([[v(0), v(1), v(2)], [v(3), v(4), v(5)], [v(6), v(7), v(8)]]))
}

/// LibRaw's picture: what its `dcraw_process` makes with its defaults (camera white balance, sRGB
/// output, highlights clipped, auto-brighten, the BT.709 curve), shown as sRGB. So, on
/// white-balanced camera RGB `image` (clipped highlights rebuilt above 1), `m` to linear sRGB:
/// set white at the brightest channel's 99th percentile of the [0, 1]-clipped picture
/// (`auto_bright_thr` 1 %, LibRaw's 8192-bin histogram); encode with the BT.709 curve (`gamm`
/// 0.45 / 4.5) and decode as sRGB. Linear sRGB out, what LibRaw clips left above 1: see
/// [`clip_white`] and [`lift_highlights`].
fn libraw_tone(image: &mut Rgb32f, m: &[[f32; 3]; 3], wb: [f32; 3]) {
    const BINS: usize = 0x2000;
    let w = image.width;
    par_rows(&mut image.data, w, |_, row| {
        for p in row {
            *p = hdr_tf::mat_apply(m, [p[0] * wb[0], p[1] * wb[1], p[2] * wb[2]]).map(|v| v.max(0.0));
        }
    });
    let empty = || vec![[0u32; 3]; BINS];
    let hist = image
        .data
        .par_chunks(1 << 16)
        .fold(empty, |mut hist, px| {
            for p in px {
                for c in 0..3 {
                    hist[((p[c].min(1.0) * 65535.0) as usize >> 3).min(BINS - 1)][c] += 1;
                }
            }
            hist
        })
        .reduce(empty, |mut a, b| {
            for (a, b) in a.iter_mut().zip(&b) {
                for c in 0..3 {
                    a[c] += b[c];
                }
            }
            a
        });
    let perc = image.data.len() as f64 * 0.01;
    let mut top = 32;
    #[allow(clippy::needless_range_loop)] // (`val` changes as each channel is walked)
    for c in 0..3 {
        let (mut val, mut total) = (BINS, 0u64);
        loop {
            val -= 1;
            if val <= 32 {
                break;
            }
            total += u64::from(hist[val][c]);
            if total as f64 > perc {
                break;
            }
        }
        top = top.max(val);
    }
    let white = (top * 8) as f32 / 65535.0;
    let curve = ToneTable::new(&Bt709Curve::new());
    par_rows(&mut image.data, w, |_, row| {
        for p in row {
            *p = p.map(|v| curve.apply(v / white));
        }
    });
}

/// [`libraw_tone`]'s picture in SDR: each channel clipped at white, as LibRaw does.
fn clip_white(image: &mut Rgb32f) {
    let w = image.width;
    par_rows(&mut image.data, w, |_, row| {
        for p in row {
            *p = p.map(|v| v.min(1.0));
        }
    });
}

/// [`libraw_tone`]'s picture in HDR: below middle grey ([`HDR_KNEE`]) exactly it, above lifted
/// (hue kept, see [`HighlightExpansion`]), what LibRaw clips flat rising beyond in the colour
/// LibRaw clips it to; `cap`: only as much as this photo takes without large areas glaring
/// ([`HighlightExpansion::for_image`]). The viewer eases the result into whatever headroom the
/// display has.
/// Returns the stops white was lifted by.
fn lift_highlights(image: &mut Rgb32f, cap: bool) -> f32 {
    let w = image.width;
    let expand = if cap { HighlightExpansion::for_image(&image.data) } else { HighlightExpansion::new(1.0) };
    par_rows(&mut image.data, w, |_, row| {
        for p in row {
            let m = p[0].max(p[1]).max(p[2]);
            if m > HDR_KNEE {
                // past LibRaw's white, LibRaw's colour (each channel clipped there), brighter:
                // a star's or glint's demosaic false colour, a rebuilt highlight's guessed one, stays
                // as near white as LibRaw shows it instead of lit up purple
                let k = expand.apply(m);
                *p = if m > 1.0 { p.map(|v| v.min(1.0) * k) } else { p.map(|v| v * k / m) };
            }
        }
    });
    expand.lift
}

/// How a RAW developed in HDR with the Default look becomes what developing it in SDR gives, by
/// undoing [`lift_highlights`]: the shader does it, so that showing one instead of the other needs
/// no decoding.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ToSdr {
    /// The stops white was lifted by.
    pub lift: f32,
}

impl ToSdr {
    /// Linear sRGB `c` in SDR, as the shader makes it (which must be kept the same).
    #[cfg(test)]
    pub fn apply(self, c: [f32; 3]) -> [f32; 3] {
        let c = c.map(|v| v.max(0.0));
        let m = c[0].max(c[1]).max(c[2]);
        if m <= HDR_KNEE {
            return c;
        }
        let (lift, white, stops) = (self.lift, (1.0 / HDR_KNEE).log2(), (m / HDR_KNEE).log2());
        // what LibRaw clips was made its clipped colour (its brightest channel 1), brighter
        if stops >= white + lift {
            return c.map(|v| v / m);
        }
        // the lift, turned round: where `white`·t + `lift`·t²(3 − 2t) is `stops` (Newton)
        let mut t = stops / (white + lift);
        for _ in 0..5 {
            t -= (white * t + lift * t * t * (3.0 - 2.0 * t) - stops) / (white + 6.0 * lift * t * (1.0 - t));
        }
        c.map(|v| v * HDR_KNEE * (white * t).exp2() / m)
    }
}

/// Where [`libraw_tone`] starts lifting above LibRaw's picture: middle grey
/// (display-linear; ≈ 0.46 sRGB-encoded), darker tones stay exactly LibRaw's. The lift is
/// spread over the 2.5 stops from there to white, so contrast rises evenly (at most 1.6×) and
/// no tone (skin) shows where SDR ends and HDR begins.
const HDR_KNEE: f32 = 0.18;

/// The most [`HighlightExpansion`] lifts LibRaw's white, in stops; what it clips rises up to
/// [`HDR_EASE`] stops beyond (both scaled down together for photos with large bright areas).
const HDR_MAX_LIFT: f32 = 1.0;
const HDR_EASE: f32 = 1.0;

/// Large areas stay near SDR white, as in HDR mastering (a display's frame-average limit is well
/// under its peak): at most [`HDR_AREA`] of the picture may end up above [`HDR_AREA_LIMIT`].
const HDR_AREA: f32 = 0.03;
const HDR_AREA_LIMIT: f32 = 1.25;

/// Lifts display-linear `m` above [`HDR_KNEE`], in stops `u` above the knee: by `lift`·
/// smoothstep(`u / u_white`) up to LibRaw's white (1.0), so tones leave its picture smoothly
/// and its white ends up `lift` stops above SDR white; what it clips (rebuilt highlights) eases
/// out above that towards `ease` more stops, keeping its gradation. Smooth, monotone.
struct HighlightExpansion {
    lift: f32,
    ease: f32,
    /// Stops from the knee to LibRaw's white.
    u_white: f32,
}

impl HighlightExpansion {
    /// At `strength` 0..=1 of [`HDR_MAX_LIFT`] and [`HDR_EASE`] (0: LibRaw's picture, what it
    /// clips held at its white).
    fn new(strength: f32) -> HighlightExpansion {
        let s = strength.clamp(0.0, 1.0);
        HighlightExpansion { lift: s * HDR_MAX_LIFT, ease: (s * HDR_EASE).max(1e-3), u_white: (1.0 / HDR_KNEE).log2() }
    }

    /// The largest strength keeping all but [`HDR_AREA`] of `pixels` (LibRaw's picture, with
    /// what it clips above 1) under [`HDR_AREA_LIMIT`]: a photo whose bright parts are small
    /// (lamps, glints, a sunlit edge) gets them bright; a wide bright or blown sky stays near white.
    fn for_image(pixels: &[[f32; 3]]) -> HighlightExpansion {
        let step = (pixels.len() / 200_000).max(1);
        let mut m: Vec<f32> = pixels.iter().step_by(step).map(|p| p[0].max(p[1]).max(p[2])).collect();
        if m.is_empty() {
            return HighlightExpansion::new(0.0);
        }
        let i = (((1.0 - HDR_AREA) * m.len() as f32) as usize).min(m.len() - 1);
        let q = *m.select_nth_unstable_by(i, f32::total_cmp).1;
        if HighlightExpansion::new(1.0).apply(q) <= HDR_AREA_LIMIT {
            return HighlightExpansion::new(1.0);
        }
        let (mut lo, mut hi) = (0.0, 1.0);
        for _ in 0..20 {
            let mid = (lo + hi) / 2.0;
            if HighlightExpansion::new(mid).apply(q) <= HDR_AREA_LIMIT { lo = mid } else { hi = mid }
        }
        HighlightExpansion::new(lo)
    }

    fn apply(&self, m: f32) -> f32 {
        if m <= HDR_KNEE {
            return m;
        }
        let u = (m / HDR_KNEE).log2();
        let f = if u <= self.u_white {
            let t = u / self.u_white;
            u + self.lift * t * t * (3.0 - 2.0 * t)
        } else {
            self.u_white + self.lift + self.ease * (1.0 - (-(u - self.u_white) / self.ease).exp())
        };
        HDR_KNEE * f.exp2()
    }
}

/// LibRaw ignores the in-camera aspect-ratio crop (a Panasonic shot in 16:9 or 1:1), so
/// its picture is of the whole sensor: undo a crop that cuts more than 5 % off a side's length,
/// keeping the few-pixel border trims (ARW and NEF active areas hold junk columns there).
fn without_aspect_crop(crop: lightcraft_raw::Rect, active: lightcraft_raw::Rect) -> lightcraft_raw::Rect {
    let mut c = crop;
    if c.width > 0 && (c.width as f32) < 0.95 * active.width as f32 {
        (c.x, c.width) = (0, active.width);
    }
    if c.height > 0 && (c.height as f32) < 0.95 * active.height as f32 {
        (c.y, c.height) = (0, active.height);
    }
    c
}

/// The level (black included) up to which a Panasonic RW2 says its samples are linear: the least of
/// its `LinearityLimit` tags (0x000e to 0x0010), of its first directory.
fn linearity_limit(bytes: &[u8]) -> Option<f32> {
    let u16_at = |i: usize| Some(u16::from_le_bytes(*bytes.get(i..)?.first_chunk()?));
    let u32_at = |i: usize| Some(u32::from_le_bytes(*bytes.get(i..)?.first_chunk()?));
    if !bytes.starts_with(b"IIU\0") {
        return None;
    }
    let dir = usize::try_from(u32_at(4)?).ok()?;
    let mut least: Option<u16> = None;
    for i in 0..usize::from(u16_at(dir)?) {
        let entry = dir.checked_add(2 + 12 * i)?;
        // (a SHORT is in its entry)
        if (0x000e..=0x0010).contains(&u16_at(entry)?) && u16_at(entry + 2)? == 3 && u32_at(entry + 4)? == 1 {
            let v = u16_at(entry + 8)?;
            least = Some(least.map_or(v, |l| l.min(v)));
        }
    }
    least.filter(|v| *v > 0).map(f32::from)
}

/// `limit` (see [`linearity_limit`]) if it is where `raw` saturates, well under its white level: as
/// at extended low ISOs, where a blown sky would otherwise not count as clipped, and turn magenta
/// (white balance lifts red and blue past the green). Some cameras record a limit far under their
/// samples, so these must bear it out: some are past it (by noise, and the sensor's last, bent bit),
/// but next to none (hot pixels) by half or more.
fn early_saturation(raw: &RawImage, limit: f32) -> Option<f32> {
    const FAR: f32 = 1.5;
    const STRAYS: f64 = 1e-4;
    let black = raw.black.mean();
    let level = limit - black;
    if raw.cpp != 1 || level <= 0.0 || level >= 0.95 * (raw.white_at(0) - black) {
        return None;
    }
    let a = raw.active_area;
    let far = black + FAR * level;
    let (past, far) = (a.y..a.y + a.height)
        .into_par_iter()
        .map(|y| {
            (a.x..a.x + a.width).map(|x| raw.data.get(y * raw.width + x)).fold((0usize, 0usize), |(p, f), v| (p + usize::from(v > limit), f + usize::from(v > far)))
        })
        .reduce(|| (0, 0), |a, b| (a.0 + b.0, a.1 + b.1));
    let strays = (STRAYS * (a.width * a.height) as f64) as usize;
    (past > strays && far <= strays).then(|| {
        log::debug!("saturates at {limit} of {}", raw.white_at(0));
        limit
    })
}

/// LibRaw's `adjust_maximum_thr` (0.75 by default): when the brightest sample, above black, is
/// under the white level the file states but over 3/4 of it, that is where the sensor really
/// saturates, and it becomes white. Otherwise a blown green stops short of white while white
/// balance lifts red and blue past it: magenta highlights LibRaw doesn't show.
fn adjust_maximum(raw: &mut RawImage) {
    const THRESHOLD: f32 = 0.75;
    let (a, cpp) = (raw.active_area, raw.cpp);
    let rows: Vec<usize> = (a.y..a.y + a.height).collect();
    let max = rows
        .par_iter()
        .map(|&y| {
            let mut m = f32::MIN;
            for x in a.x..a.x + a.width {
                for s in 0..cpp {
                    let v = raw.data.get((y * raw.width + x) * cpp + s) - raw.black.at(x - a.x, y - a.y, s, cpp);
                    m = m.max(v);
                }
            }
            m
        })
        .reduce(|| f32::MIN, f32::max);
    let black = raw.black.mean();
    for w in &mut raw.white {
        let range = *w - black;
        if max > THRESHOLD * range && max < range {
            log::debug!("white level {w} lowered to the data's maximum {}", black + max);
            *w = black + max;
        }
    }
}

/// BT.709's curve: a power segment joined smoothly to a linear toe.
struct Bt709Curve {
    pwr: f32,
    slope: f32,
    /// Input below which the curve is linear.
    knee: f32,
    offset: f32,
}

impl Bt709Curve {
    /// With the constants to more digits than BT.709's 0.018 and 0.099, as in BT.2020 for 12 bits
    /// and more: where the two segments meet with the same slope.
    fn new() -> Bt709Curve {
        Bt709Curve { pwr: 0.45, slope: 4.5, knee: 0.018_053_97, offset: 0.099_296_82 }
    }

    fn encode(&self, r: f32) -> f32 {
        if r < self.knee { r * self.slope } else { r.powf(self.pwr) * (1.0 + self.offset) - self.offset }
    }
}

/// [`Bt709Curve::encode`], then [`srgb_decode`], from a table: each takes a power, which is slow
/// for every channel of every pixel. The table is over the square root (where the curve is nearly
/// straight), up to [`ToneTable::MAX`]; what is brighter is worked out.
struct ToneTable {
    values: Vec<f32>,
    curve: Bt709Curve,
}

impl ToneTable {
    const STEPS: usize = 1 << 14;
    const MAX: f32 = 4.0;
    /// Table steps to one of the square root (whose largest is 2).
    const SCALE: f32 = Self::STEPS as f32 / 2.0;

    fn new(curve: &Bt709Curve) -> ToneTable {
        let values = (0..=Self::STEPS + 1).map(|i| srgb_decode(curve.encode((i as f32 / Self::SCALE).powi(2)))).collect();
        ToneTable { values, curve: Bt709Curve { ..*curve } }
    }

    #[inline]
    fn apply(&self, v: f32) -> f32 {
        if !(0.0..Self::MAX).contains(&v) {
            return srgb_decode(self.curve.encode(v));
        }
        let x = v.sqrt() * Self::SCALE;
        let i = (x as usize).min(Self::STEPS);
        let (a, b) = (self.values[i], self.values[i + 1]);
        a + (b - a) * (x - i as f32)
    }
}

fn mat_mul(a: &[[f32; 3]; 3], b: &[[f32; 3]; 3]) -> [[f32; 3]; 3] {
    std::array::from_fn(|i| std::array::from_fn(|j| (0..3).map(|k| a[i][k] * b[k][j]).sum()))
}

/// A per-channel S-curve of strength `k` on linear `v`, in the sRGB-encoded domain:
/// `e + k·e²(1−e)²(e − pivot)`. Middle grey, 0 and SDR white stay put, with slope 1 at both ends,
/// so it joins the untouched HDR range above white smoothly; monotone for `k ≤ CURVE_MAX`.
fn contrast_curve(v: f32, k: f32) -> f32 {
    if !(0.0..1.0).contains(&v) {
        return v;
    }
    let e = srgb_encode(v);
    let d = e * (1.0 - e);
    srgb_decode(e + k * d * d * (e - CURVE_PIVOT))
}

/// Bring highlights within SDR white: the brightest channel rolls off smoothly above
/// [`SDR_KNEE`], the others scaled with it (hue kept).
fn sdr_roll_off(rgb: [f32; 3]) -> [f32; 3] {
    let m = rgb[0].max(rgb[1]).max(rgb[2]);
    if m <= SDR_KNEE {
        return rgb;
    }
    let span = 1.0 - SDR_KNEE;
    let to = SDR_KNEE + span * ((m - SDR_KNEE) / span).tanh();
    rgb.map(|v| v * to / m)
}

/// Scale chroma around luminance by `s`; no channel goes negative.
fn saturate(rgb: [f32; 3], s: f32, luma: [f32; 3]) -> [f32; 3] {
    if s == 1.0 {
        return rgb.map(|v| v.max(0.0));
    }
    let y = luma[0] * rgb[0] + luma[1] * rgb[1] + luma[2] * rgb[2];
    rgb.map(|v| (y + s * (v - y)).max(0.0))
}

fn srgb_encode(v: f32) -> f32 {
    if v <= 0.003_130_8 { 12.92 * v } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 }
}

fn srgb_decode(e: f32) -> f32 {
    if e <= 0.040_45 { e / 12.92 } else { ((e + 0.055) / 1.055).powf(2.4) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contrast_curve_keeps_grey_and_white_and_never_reverses() {
        for k in [0.0, 5.0, CURVE_MAX] {
            assert!((contrast_curve(0.18, k) - 0.18).abs() < 2e-3);
            assert_eq!(contrast_curve(1.0, k), 1.0);
            assert_eq!(contrast_curve(3.0, k), 3.0);
            let mut last = 0.0;
            for i in 1..1000 {
                let y = contrast_curve(i as f32 / 1000.0, k);
                assert!(y >= last, "k {k} at {i}");
                last = y;
            }
        }
        // shadows darker, upper midtones brighter
        assert!(contrast_curve(0.05, 5.0) < 0.05);
        assert!(contrast_curve(0.6, 5.0) > 0.6);
    }

    #[test]
    fn sdr_roll_off_stays_under_white_and_keeps_hue() {
        assert_eq!(sdr_roll_off([0.5, 0.2, 0.1]), [0.5, 0.2, 0.1]);
        let c = sdr_roll_off([8.0, 4.0, 2.0]);
        assert!(c[0] <= 1.0 && c[0] > 0.99, "{c:?}");
        assert!((c[1] / c[0] - 0.5).abs() < 1e-6);
        assert!(sdr_roll_off([0.9; 3])[0] < 0.9);
    }

    #[test]
    fn bt709_curve_is_smooth() {
        let c = Bt709Curve::new();
        assert!((c.knee - 0.018).abs() < 1e-3, "{}", c.knee);
        assert!((c.offset - 0.099).abs() < 1e-3, "{}", c.offset);
        assert!((c.encode(1.0) - 1.0).abs() < 1e-6);
        // continuous at the knee
        assert!((c.encode(c.knee - 1e-6) - c.encode(c.knee)).abs() < 1e-4);
        assert!(c.encode(2.0) > 1.0);
        // (to the bit what 1.0.0 had, so that photos stay as they were)
        assert_eq!((c.knee.to_bits(), c.offset.to_bits()), (0x3c93e5eb, 0x3dcb5c22));
        // the slopes on both sides of the knee are the same
        let slope = c.pwr * (1.0 + c.offset) * c.knee.powf(c.pwr - 1.0);
        assert!((slope - c.slope).abs() < 1e-4, "{slope}");
    }

    #[test]
    fn tone_table_is_the_curve() {
        let curve = Bt709Curve::new();
        let table = ToneTable::new(&curve);
        let mut worst = 0f32;
        for i in 0..=500_000 {
            let v = i as f32 / 100_000.0; // past the table's end
            let (got, want) = (table.apply(v), srgb_decode(curve.encode(v)));
            worst = worst.max((got - want).abs() / want.max(1e-3));
        }
        assert!(worst < 2e-4, "{worst}"); // (a half float's step is 5e-4 to 1e-3)
        assert_eq!(table.apply(0.0), 0.0);
        assert!(table.apply(f32::NAN).is_nan());
    }

    #[test]
    fn adobe_matrices_found_as_libraw_names_them() {
        let first = |make, model| adobe_matrix(make, model).map(|m| (m.0[0][0] * 10000.0).round() as i32);
        assert_eq!(first("NIKON CORPORATION", "NIKON D610"), Some(8178));
        assert_eq!(first("Canon", "Canon EOS 6D"), Some(7034));
        assert_eq!(first("Canon", "Canon EOS 6D Mark II"), Some(6875));
        assert_eq!(first("Canon", "Canon EOS Rebel T7i"), first("Canon", "Canon EOS 800D"));
        assert!(first("Canon", "Canon EOS 800D").is_some());
        assert_eq!(first("SONY", "ILCE-7M2"), Some(5271));
        assert!(first("Panasonic", "DC-S1").is_some() && first("FUJIFILM", "GFX 50R").is_some());
        assert_eq!(first("Nobody", "X1"), None);
    }

    #[test]
    fn highlight_expansion_is_smooth_and_spares_large_bright_areas() {
        let e = HighlightExpansion::new(1.0);
        assert_eq!(e.apply(0.15), 0.15);
        assert!((e.apply(1.0) - HDR_MAX_LIFT.exp2()).abs() < 1e-4);
        assert!(e.apply(1e6) <= (HDR_MAX_LIFT + HDR_EASE).exp2() + 1e-3);
        // contrast (stops out per stop in) rises gently and evenly from grey to white
        let slope = |x: f32| (e.apply(x * 1.001) / e.apply(x / 1.001)).ln() / (1.001f32 * 1.001).ln();
        let steepest = (1..100).map(|i| slope(HDR_KNEE + (1.0 - HDR_KNEE) * i as f32 / 100.0)).fold(0.0, f32::max);
        assert!(steepest < 1.65, "{steepest}");
        let d = |x: f32| (e.apply(x + 1e-4) - e.apply(x - 1e-4)) / 2e-4;
        assert!((d(HDR_KNEE + 2e-4) - 1.0).abs() < 0.05);
        assert!((d(1.0 - 2e-4) - d(1.0 + 2e-4)).abs() < 0.1);
        let mut last = 0.0;
        for i in 1..1000 {
            let y = e.apply(i as f32 / 100.0);
            assert!(y >= last);
            last = y;
        }
        // a few bright pixels: full lift; a fifth of the picture at white: little
        let mut px = vec![[0.1f32; 3]; 1000];
        px[..5].fill([1.0; 3]);
        assert_eq!(HighlightExpansion::for_image(&px).lift, HDR_MAX_LIFT);
        px[..200].fill([1.0; 3]);
        let e = HighlightExpansion::for_image(&px);
        assert!(e.lift < 0.5 && e.apply(1.0) <= HDR_AREA_LIMIT + 1e-3, "{}", e.lift);
        // a fifth of the picture blown far past white: held near white too
        px[..200].fill([6.0; 3]);
        let e = HighlightExpansion::for_image(&px);
        assert!(e.apply(6.0) <= HDR_AREA_LIMIT + 1e-3, "{}", e.apply(6.0));
        // strength 0 is LibRaw's picture, clipped at its white
        assert!((HighlightExpansion::new(0.0).apply(50.0) - 1.0).abs() < 2e-3);
    }

    #[test]
    fn default_look_in_sdr_is_its_hdr_without_the_lift() {
        let mut sdr = Rgb32f::new(64, 4);
        for (i, p) in sdr.data.iter_mut().enumerate() {
            let v = (i % 64) as f32 / 40.0; // past the clip
            *p = [v, v * 0.8, v * 0.5];
        }
        let identity = lightcraft_color::Mat3::IDENTITY.to_f32();
        libraw_tone(&mut sdr, &identity, [1.0; 3]);
        let mut hdr = sdr.clone();
        clip_white(&mut sdr);
        lift_highlights(&mut hdr, false);
        let (mut same, mut brighter) = (0, 0);
        for (s, h) in sdr.data.iter().zip(&hdr.data) {
            assert!(s.iter().all(|v| (0.0..=1.0).contains(v)), "{s:?}");
            if h.iter().all(|v| *v <= HDR_KNEE) {
                assert_eq!(s, h);
                same += 1;
            } else if h[0] > 1.0 {
                brighter += 1;
            }
        }
        assert!(same > 0 && brighter > 0);
        assert_eq!(sdr.data[63][0], 1.0);
    }

    #[test]
    fn hdr_turns_back_into_sdr() {
        let identity = lightcraft_color::Mat3::IDENTITY.to_f32();
        let mut toned = Rgb32f::new(512, 2);
        for (i, p) in toned.data.iter_mut().enumerate() {
            let v = (i % 512) as f32 / 250.0; // well past the clip
            *p = if i < 512 { [v, v * 0.7, v * 0.2] } else { [v * 0.1, v * 0.9, v] };
        }
        libraw_tone(&mut toned, &identity, [1.0; 3]);
        // fully lifted, and held back by large bright areas
        for cap in [false, true] {
            let (mut sdr, mut hdr) = (toned.clone(), toned.clone());
            clip_white(&mut sdr);
            let lift = lift_highlights(&mut hdr, cap);
            assert!(if cap { lift < 0.6 } else { lift == HDR_MAX_LIFT }, "{lift}");
            for (h, s) in hdr.data.iter().zip(&sdr.data) {
                let back = ToSdr { lift }.apply(*h);
                assert!(back.iter().zip(s).all(|(a, b)| (a - b).abs() < 2e-5), "{h:?} gives {back:?} for {s:?} (lift {lift})");
            }
        }
    }

    #[test]
    fn kept_data_is_for_one_version_of_one_file() {
        let dir = std::env::temp_dir().join(format!("hdrview-stamp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (a, b) = (dir.join("a.nef"), dir.join("b.nef"));
        std::fs::write(&a, "one").unwrap();
        std::fs::write(&b, "one").unwrap();
        let first = Stamp::new(&a).unwrap();
        assert_eq!(Stamp::new(&a), Some(first.clone()));
        assert_ne!(Stamp::new(&b), Some(first.clone()));
        // another size; or the same, written later
        std::fs::write(&a, "longer").unwrap();
        assert_ne!(Stamp::new(&a), Some(first.clone()));
        std::fs::write(&a, "two").unwrap();
        std::fs::File::options().write(true).open(&a).unwrap().set_modified(SystemTime::now() + std::time::Duration::from_secs(5)).unwrap();
        assert_ne!(Stamp::new(&a), Some(first));
        assert_eq!(Stamp::new(&dir.join("gone.nef")), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// An RW2's first directory, with `entries`: (tag, type, count, value).
    fn rw2(entries: &[(u16, u16, u32, u16)]) -> Vec<u8> {
        let mut b = b"IIU\0".to_vec();
        b.extend(8u32.to_le_bytes());
        b.extend((entries.len() as u16).to_le_bytes());
        for (tag, kind, count, value) in entries {
            b.extend(tag.to_le_bytes());
            b.extend(kind.to_le_bytes());
            b.extend(count.to_le_bytes());
            b.extend(u32::from(*value).to_le_bytes());
        }
        b
    }

    #[test]
    fn linearity_limit_is_read_and_junk_is_not() {
        let file = rw2(&[(0x0002, 3, 1, 9), (0x000e, 3, 1, 2111), (0x000f, 3, 1, 2100), (0x0010, 3, 1, 2120), (0x0017, 3, 1, 100)]);
        assert_eq!(linearity_limit(&file), Some(2100.0));
        assert_eq!(linearity_limit(&rw2(&[(0x0017, 3, 1, 100)])), None);
        assert_eq!(linearity_limit(&rw2(&[(0x000e, 3, 1, 0), (0x000f, 4, 1, 50), (0x0010, 3, 2, 50)])), None);
        for n in 0..file.len() {
            linearity_limit(&file[..n]); // (cut short: no panic)
        }
        let mut far = file.clone();
        far[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(linearity_limit(&far), None);
        assert_eq!(linearity_limit(b"II*\0\x08\0\0\0"), None);
    }

    #[test]
    fn limit_is_believed_only_where_samples_bear_it_out() {
        let Ok(path) = std::env::var("HDRVIEW_RAW") else { return }; // (a RAW to borrow the structure of)
        let mut raw = lightcraft_raw::decode(&std::fs::read(path).unwrap()).unwrap();
        let (black, white) = (raw.black.mean(), raw.white_at(0));
        let at = |share: f32| black + share * (white - black);
        let n = raw.data.len();
        let mut fill = |sky: f32, strays: usize| {
            let v: Vec<u16> = (0..n).map(|i| if i < n / 2 { at(sky) } else { at(0.1) } as u16).collect();
            let mut v = v;
            let step = n / strays.max(1);
            (0..strays).for_each(|i| v[i * step] = at(1.0) as u16);
            raw.data = RawData::U16(v);
            early_saturation(&raw, at(0.5)).is_some()
        };
        assert!(fill(0.62, 0) && fill(0.62, 20)); // a blown sky; with hot pixels
        assert!(!fill(0.3, 0)); // nothing reaches the limit
        assert!(!fill(0.95, 0)); // samples go on far past it: it is wrong
    }

    #[test]
    fn default_look_needs_no_decoding_to_switch() {
        let capped = RawLook { cap_highlights: true, ..RawLook::DEFAULT };
        let (hdr, hdr_capped, sdr) = (RawMode::Hdr(RawLook::DEFAULT), RawMode::Hdr(capped), RawMode::new(false, true, capped));
        assert_eq!((sdr.decoded(hdr), hdr.decoded(hdr)), (hdr, hdr));
        assert_eq!(sdr.decoded(hdr_capped), hdr_capped);
        assert_eq!((sdr.decoded(RawMode::Preview), sdr.decoded(RawMode::Hdr(RawLook::CAMERA))), (hdr, hdr));
        // the others' SDR is developed
        let camera = RawMode::Sdr(RawLook::CAMERA);
        assert_eq!((camera.decoded(hdr), camera.decoded(RawMode::Hdr(RawLook::CAMERA))), (camera, camera));
        assert_eq!(RawMode::Preview.decoded(hdr), RawMode::Preview);
    }

    #[test]
    fn raw_modes_that_develop_alike_are_equal() {
        let cap = |look| RawLook { cap_highlights: true, ..look };
        assert_eq!(RawMode::new(false, true, cap(RawLook::DEFAULT)), RawMode::Sdr(RawLook::DEFAULT));
        assert_eq!(RawMode::new(true, true, cap(RawLook::CAMERA)), RawMode::Hdr(RawLook::CAMERA));
        assert_eq!(RawMode::new(true, false, cap(RawLook::DEFAULT)), RawMode::Hdr(cap(RawLook::DEFAULT)));
        assert_eq!(RawMode::new(false, false, RawLook::DEFAULT), RawMode::Preview);
        assert_eq!(RawLook::default(), RawLook::DEFAULT);
    }

    #[test]
    fn saturation_keeps_greys_and_luminance() {
        let l = hdr_tf::luma(&REC2020);
        assert_eq!(saturate([0.5; 3], 1.5, l), [0.5; 3]);
        let c = saturate([0.6, 0.4, 0.3], 1.3, l);
        let y = |p: [f32; 3]| l[0] * p[0] + l[1] * p[1] + l[2] * p[2];
        assert!((y(c) - y([0.6, 0.4, 0.3])).abs() < 1e-6);
        assert!(c[0] - c[2] > 0.3);
    }
}

#[cfg(test)]
mod libraw_dump {
    use super::*;

    /// `HDRVIEW_RAWS=<file>…` (newline-separated): active area and default crop of each.
    #[test]
    #[ignore]
    fn areas() {
        let Ok(list) = std::env::var("HDRVIEW_RAWS") else { return };
        for path in list.lines() {
            let Ok(raw) = std::fs::read(path).map_err(|e| e.to_string()).and_then(|b| lightcraft_raw::decode(&b).map_err(|e| e.to_string())) else { continue };
            let (a, c) = (raw.active_area, raw.crop);
            println!("AREA {path}\t{:?}\t{}x{}\t{}x{}+{}+{}", raw.format, a.width, a.height, c.width, c.height, c.x, c.y);
        }
    }

    /// `HDRVIEW_RAW=<file>`: how the SDR made of the HDR image (by the shader) differs from
    /// developing in SDR, in 8-bit steps of the sRGB-encoded channels.
    #[test]
    #[ignore]
    fn sdr_difference() {
        let Ok(path) = std::env::var("HDRVIEW_RAW") else { return };
        let looks = [("default", RawLook::DEFAULT), ("capped", RawLook { cap_highlights: true, ..RawLook::DEFAULT })];
        for (name, look) in looks {
            for fit in [Some((2880, 1800)), None] {
                let get = |raw| crate::decode::decode_file(std::path::Path::new(&path), &DecodeTarget { fit, max_side: 16384, raw }).unwrap();
                let (hdr, sdr) = (get(RawMode::Hdr(look)), get(RawMode::Sdr(look)));
                let to_sdr = hdr.to_sdr.unwrap();
                let px = |img: &crate::decode::HdrImage, i: usize| [0, 1, 2].map(|c| half::f16::from_bits(img.rgba[i * 4 + c]).to_f32());
                let n = (hdr.width * hdr.height) as usize;
                let (mut over_1, mut over_4, mut most, mut sum) = (0usize, 0usize, 0f32, 0f64);
                for i in 0..n {
                    let (a, b) = (to_sdr.apply(px(&hdr, i)), px(&sdr, i).map(|v| v.clamp(0.0, 1.0)));
                    let d = (0..3).map(|c| (srgb_encode(a[c].min(1.0)) - srgb_encode(b[c])).abs() * 255.0).fold(0.0, f32::max);
                    sum += f64::from(d);
                    most = most.max(d);
                    over_1 += usize::from(d > 1.0);
                    over_4 += usize::from(d > 4.0);
                }
                let share = |c: usize| c as f64 * 100.0 / n as f64;
                println!("DIFF {name:<9}{} mean {:.4}  over 1 step: {:.4} %  over 4: {:.4} %  most {most:.1}  ({to_sdr:?})", if fit.is_some() { "fit " } else { "full" }, sum / n as f64, share(over_1), share(over_4));
            }
        }
    }

    /// `HDRVIEW_RAWS=<file>…` (newline-separated): how much of each, developed, is bright magenta
    /// (red and blue at white, green well under), as sensor clipping that wasn't told makes it.
    #[test]
    #[ignore]
    fn magenta() {
        let Ok(list) = std::env::var("HDRVIEW_RAWS") else { return };
        for path in list.lines() {
            let name = Path::new(path).file_name().unwrap().to_string_lossy();
            for (look_name, look) in [("default", RawLook::DEFAULT), ("camera", RawLook::CAMERA)] {
                let t = DecodeTarget { fit: Some((1200, 800)), max_side: 16384, raw: RawMode::Sdr(look) };
                let img = match std::fs::read(path).map_err(|e| e.to_string()).and_then(|b| develop(&b, &t, &look, true)) {
                    Ok(l) => l,
                    Err(e) => {
                        println!("MAGENTA {name} {look_name}: error {e}");
                        continue;
                    }
                };
                let n = img.image.data.len() as f64;
                let share = |f: &dyn Fn(&[f32; 3]) -> bool| img.image.data.iter().filter(|p| f(p)).count() as f64 * 100.0 / n;
                let magenta = share(&|p| p[0] > 0.8 && p[2] > 0.8 && p[1] < 0.8 * p[0].min(p[2]));
                let white = share(&|p| p.iter().all(|v| *v > 0.9));
                println!("MAGENTA {magenta:>7.3} %  white {white:>7.3} %  {look_name:<8}{name}");
                if std::env::var_os("HDRVIEW_HDR_SKY").is_some() {
                    let hdr = crate::decode::decode_file(Path::new(path), &DecodeTarget { raw: RawMode::Hdr(look), ..t }).unwrap();
                    let px: Vec<[f32; 3]> = hdr.rgba.as_chunks::<4>().0.iter().map(|p| [0, 1, 2].map(|c| half::f16::from_bits(p[c]).to_f32())).filter(|p| p.iter().any(|v| *v > 1.0)).collect();
                    let mean = [0, 1, 2].map(|c| px.iter().map(|p| f64::from(p[c])).sum::<f64>() / px.len().max(1) as f64);
                    let tinted = px.iter().filter(|p| p[1] < 0.85 * p[0].min(p[2])).count() as f64 * 100.0 / px.len().max(1) as f64;
                    println!("HDR {look_name:<8} above white: {:.2} %, mean R G B {mean:.3?}, magenta among them {tinted:.3} %  {name}", px.len() as f64 * 100.0 / (hdr.rgba.len() / 4) as f64);
                }
            }
        }
    }

    /// `HDRVIEW_RAWS=<file>…` (newline-separated): each one's white level, and where its channels
    /// saturate: their top samples, above black, as a share of the white level.
    #[test]
    #[ignore]
    fn saturation_levels() {
        let Ok(list) = std::env::var("HDRVIEW_RAWS") else { return };
        for path in list.lines() {
            let Ok(mut raw) = std::fs::read(path).map_err(|e| e.to_string()).and_then(|b| lightcraft_raw::decode(&b).map_err(|e| e.to_string())) else { continue };
            let name = Path::new(path).file_name().unwrap().to_string_lossy();
            let stated = raw.white.clone();
            let wb = color::camera_transform(&raw, color::as_shot_white_xy(&raw)).wb;
            adjust_maximum(&mut raw);
            println!("LEVELS {name}\n  {:?} {} bits cpp {}  white {stated:?} -> {:?}  black {:.1}  wb {wb:.3?}", raw.format, raw.bits, raw.cpp, raw.white, raw.black.mean());
            let Some(cfa) = raw.cfa.clone().filter(|_| raw.cpp == 1) else { continue };
            let a = raw.active_area;
            let mut hist = vec![[0u32; 1 << 16]; 3];
            for y in a.y..a.y + a.height {
                for x in a.x..a.x + a.width {
                    let c = cfa.color_at(x, y) as usize;
                    if c < 3 {
                        hist[c][(raw.data.get(y * raw.width + x) as usize).min(65535)] += 1;
                    }
                }
            }
            let range = raw.white[0] - raw.black.mean();
            if std::env::var_os("HDRVIEW_BINS").is_some() {
                for (c, h) in hist.iter().enumerate() {
                    let total: u32 = h.iter().sum();
                    let bins: Vec<String> = (0..20)
                        .map(|i| {
                            let edge = |i: usize| ((0.5 + i as f32 * 0.01) * range + raw.black.mean()) as usize;
                            format!("{:.2}", h[edge(i)..edge(i + 1)].iter().sum::<u32>() as f64 * 100.0 / f64::from(total))
                        })
                        .collect();
                    println!("  BINS {} % of samples in each 1 % from 0.50: {}", ["R", "G", "B"][c], bins.join(" "));
                }
            }
            for (c, h) in hist.iter().enumerate() {
                let total: u32 = h.iter().sum();
                let max = h.iter().rposition(|n| *n > 0).unwrap_or(0);
                let top = |share: f64| {
                    let (mut left, mut v) = ((f64::from(total) * share) as i64, max);
                    while v > 0 && left >= i64::from(h[v]) {
                        left -= i64::from(h[v]);
                        v -= 1;
                    }
                    v
                };
                let peak = (max / 2..=max).max_by_key(|v| h[*v]).unwrap_or(0);
                let level = |v: usize| (v as f32 - raw.black.mean()) / range;
                let at_clip = h.iter().enumerate().filter(|(v, _)| level(*v) >= CLIP).map(|(_, n)| n).sum::<u32>();
                println!(
                    "  {} max {max} ({:.4})  top 0.01 % {} ({:.4})  top 1 % {} ({:.4})  top 5 % ({:.4})  commonest bright {peak} ({:.4}): {:.2} %  counted as clipped {:.3} %",
                    ["R", "G", "B"][c], level(max), top(1e-4), level(top(1e-4)), top(0.01), level(top(0.01)), level(top(0.05)), level(peak),
                    f64::from(h[peak]) * 100.0 / f64::from(total), f64::from(at_clip) * 100.0 / f64::from(total)
                );
            }
        }
    }

    /// `HDRVIEW_RAW=<file>`: decoding it again for the photo on screen (unpacked data kept), and the
    /// steps of its preview.
    #[test]
    #[ignore]
    fn again_and_preview() {
        let Ok(path) = std::env::var("HDRVIEW_RAW").map(PathBuf::from) else { return };
        let time = |what: &str, f: &mut dyn FnMut()| {
            let mut t: Vec<f64> = (0..5)
                .map(|_| {
                    let t = std::time::Instant::now();
                    f();
                    t.elapsed().as_secs_f64() * 1000.0
                })
                .collect();
            t.sort_by(f64::total_cmp);
            println!("AGAIN {what:<34} {:>6.0} ms (median of 5)", t[2]);
        };
        let fit = DecodeTarget { fit: Some((2880, 1800)), max_side: 16384, raw: RawMode::Hdr(RawLook::DEFAULT) };
        let full = DecodeTarget { fit: None, ..fit };
        let camera = DecodeTarget { raw: RawMode::Hdr(RawLook::CAMERA), ..fit };
        for (name, t) in [("fit", fit), ("full", full), ("another look, fit", camera)] {
            time(&format!("{name}: from the start"), &mut || drop(crate::decode::decode_file(&path, &t).unwrap()));
            drop(crate::decode::decode_file_keeping(&path, &t, true).unwrap());
            time(&format!("{name}: data kept"), &mut || drop(crate::decode::decode_file_keeping(&path, &t, true).unwrap()));
        }
        forget_kept();
        let bytes = std::fs::read(&path).unwrap();
        time("preview: find", &mut || drop(lightcraft_raw::embedded_preview(&bytes)));
        let jpeg = lightcraft_raw::embedded_preview(&bytes).unwrap();
        let preview = DecodeTarget { raw: RawMode::Preview, ..fit };
        time("preview: decode", &mut || drop(crate::decode::from_codecs(&jpeg, &preview, HdrKind::Sdr).unwrap()));
        time("preview: probe", &mut || drop(lightcraft_raw::probe_info(&bytes)));
        let image = crate::decode::from_codecs(&jpeg, &preview, HdrKind::Sdr).unwrap().image;
        println!("AGAIN preview decodes to {}x{}", image.width, image.height);
        time("preview: shrink", &mut || drop(crate::decode::fit_to(image.clone(), None, &preview, 1)));
        let image = Rgb32f::new(3016, 2016);
        time("fit: shrink 3016 to 2693", &mut || drop(crate::decode::fit_to(image.clone(), None, &fit, 1)));
        time("fit: copy 3016x2016", &mut || drop(image.clone()));
    }

    /// `HDRVIEW_RAW=<file>`: how long each step of developing it takes, at screen and full size.
    #[test]
    #[ignore]
    fn stages() {
        let Ok(path) = std::env::var("HDRVIEW_RAW") else { return };
        let look = RawLook::DEFAULT;
        for (name, fit) in [("fit", Some((2880, 1800))), ("full", None), ("fit", Some((2880, 1800))), ("full", None)] {
            let t = std::cell::Cell::new(std::time::Instant::now());
            let step = |what: &str| println!("{name:<5} {what:<12} {:>6.0} ms", t.replace(std::time::Instant::now()).elapsed().as_secs_f64() * 1000.0);
            let target = DecodeTarget { fit, max_side: 16384, raw: RawMode::Hdr(look) };
            let bytes = std::fs::read(&path).unwrap();
            step("read");
            let mut raw = lightcraft_raw::decode(&bytes).unwrap();
            step("unpack");
            fill_matrix(&mut raw, true);
            raw.crop = without_aspect_crop(raw.crop, raw.active_area);
            adjust_maximum(&mut raw);
            step("levels");
            let (dw, dh) = raw.info().developed_size();
            let (bw, bh) = stored_box(&target, raw.orientation.to_exif());
            let k = (dw / bw.max(1) as usize).min(dh / bh.max(1) as usize);
            let tr = color::camera_transform(&raw, color::as_shot_white_xy(&raw));
            let mut image = if k >= 2 {
                let (mut img, mask) = raw.develop_binned_masked(k, CLIP).unwrap().unwrap();
                step("bin");
                highlight::reconstruct_masked(&mut img, tr.wb, CLIP, [1.0; 3], &mask);
                img
            } else {
                let mut img = raw.develop(Method::Ppg).unwrap();
                step("demosaic");
                highlight::reconstruct(&mut img, tr.wb, CLIP);
                img
            };
            step("highlights");
            let m = mat_mul(&hdr_tf::to_srgb_matrix(&REC2020), &tr.matrix.to_f32());
            println!("{name:<5} camera RGB is {}x{}, {} MB", image.width, image.height, (image.data.len() * 12) >> 20);
            libraw_tone(&mut image, &m, tr.wb);
            step("tone");
            lift_highlights(&mut image, false);
            step("lift");
            let lin = Linear { image, alpha: None, to_srgb: lightcraft_color::Mat3::IDENTITY.to_f32(), orientation: raw.orientation.to_exif(), kind: HdrKind::Raw, format: "raw", source: (dw as u32, dh as u32), gain: None, raw_preview: false, to_sdr: None, animation: None };
            let meta = crate::decode::FileMeta::read(std::path::Path::new(&path), &bytes);
            step("details");
            let img = crate::decode::finish(lin, &target);
            step("finish");
            println!("{name:<5} result {} MB ({:?})", img.bytes() >> 20, meta.rating);
        }
    }

    /// `HDRVIEW_RAW=<file> HDRVIEW_DUMP=<out>`: the Default look's develop at full size, as
    /// `w h` (u32 LE) then linear sRGB f32 RGB, for comparing with LibRaw.
    #[test]
    #[ignore]
    fn dump() {
        let (Ok(path), Ok(out)) = (std::env::var("HDRVIEW_RAW"), std::env::var("HDRVIEW_DUMP")) else { return };
        let bytes = std::fs::read(path).unwrap();
        let look = RawLook::DEFAULT;
        let t = DecodeTarget { fit: None, max_side: 16384, raw: RawMode::Hdr(look) };
        let l = develop(&bytes, &t, &look, false).unwrap();
        let mut v = Vec::new();
        v.extend((l.image.width as u32).to_le_bytes());
        v.extend((l.image.height as u32).to_le_bytes());
        for p in &l.image.data {
            for c in p {
                v.extend(c.to_le_bytes());
            }
        }
        std::fs::write(out, v).unwrap();
    }
}
