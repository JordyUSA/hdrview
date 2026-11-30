//! Camera RAWs developed from their sensor data in HDR: scene-linear, with an optional look
//! (exposure, a contrast curve, saturation, the DNG's own profile tables) on top.

use lightcraft_color::REC2020;
use lightcraft_raster::{Rgb32f, par_rows};
use rayon::prelude::*;
use lightcraft_raw::{Method, RawImage, color, highlight, profile::ProfileTables};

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
pub(crate) fn decode(bytes: &[u8], target: &DecodeTarget) -> Result<Linear, String> {
    let developed = match &target.raw {
        RawMode::Hdr(look) => Some(develop(bytes, target, look, false)),
        RawMode::Sdr(look) => Some(develop(bytes, target, look, true)),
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
    let mut raw = lightcraft_raw::decode(bytes).map_err(|e| e.to_string())?;
    fill_matrix(&mut raw, look.default_look);
    if look.default_look {
        raw.crop = without_aspect_crop(raw.crop, raw.active_area);
        adjust_maximum(&mut raw);
    }
    let orientation = raw.orientation.to_exif();
    let (dw, dh) = raw.info().developed_size();
    let (bw, bh) = stored_box(target, orientation);
    let k = (dw / bw.max(1) as usize).min(dh / bh.max(1) as usize);
    let binned = if k >= 2 { raw.develop_binned_masked(k, CLIP).map_err(|e| e.to_string())? } else { None };
    let white = color::as_shot_white_xy(&raw);
    let t = color::camera_transform(&raw, white);
    let rebuild = look.rebuild_highlights || look.default_look;
    let mut image = match binned {
        Some((mut img, mask)) if rebuild => {
            highlight::reconstruct_masked(&mut img, t.wb, CLIP, [1.0; 3], &mask);
            img
        }
        Some((img, _)) => img,
        None => {
            let mut img = raw.develop(Method::Ppg).map_err(|e| e.to_string())?;
            if rebuild {
                highlight::reconstruct(&mut img, t.wb, CLIP);
            }
            img
        }
    };
    if !rebuild {
        highlight::clip_neutral(&mut image, t.wb, CLIP);
    }
    let to_srgb = hdr_tf::to_srgb_matrix(&REC2020);
    if look.default_look {
        libraw_tone(&mut image, &mat_mul(&to_srgb, &t.matrix.to_f32()), t.wb);
        if sdr {
            clip_white(&mut image);
        } else {
            lift_highlights(&mut image, look.cap_highlights);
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
    let mut hist = vec![[0u32; 3]; BINS];
    for p in &image.data {
        for c in 0..3 {
            hist[((p[c].min(1.0) * 65535.0) as usize >> 3).min(BINS - 1)][c] += 1;
        }
    }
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
    let curve = Bt709Curve::dcraw();
    par_rows(&mut image.data, w, |_, row| {
        for p in row {
            *p = p.map(|v| srgb_decode(curve.encode(v / white)));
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
fn lift_highlights(image: &mut Rgb32f, cap: bool) {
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

/// dcraw's `gamma_curve(0.45, 4.5, …)`: a power segment joined to a linear toe, the toe's end
/// and the offset solved for a smooth join (≈ BT.709's 0.018 and 0.099).
struct Bt709Curve {
    pwr: f32,
    slope: f32,
    /// Input below which the curve is linear.
    knee: f32,
    offset: f32,
}

impl Bt709Curve {
    fn dcraw() -> Bt709Curve {
        let (pwr, ts) = (0.45f64, 4.5f64);
        let mut bnd = [0.0f64, 1.0];
        let mut g2 = 0.0;
        for _ in 0..48 {
            g2 = (bnd[0] + bnd[1]) / 2.0;
            let hi = ((g2 / ts).powf(-pwr) - 1.0) / pwr - 1.0 / g2 > -1.0;
            bnd[usize::from(hi)] = g2;
        }
        Bt709Curve { pwr: pwr as f32, slope: ts as f32, knee: (g2 / ts) as f32, offset: (g2 * (1.0 / pwr - 1.0)) as f32 }
    }

    fn encode(&self, r: f32) -> f32 {
        if r < self.knee { r * self.slope } else { r.powf(self.pwr) * (1.0 + self.offset) - self.offset }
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
    fn dcraw_curve_is_bt709() {
        let c = Bt709Curve::dcraw();
        assert!((c.knee - 0.018).abs() < 1e-3, "{}", c.knee);
        assert!((c.offset - 0.099).abs() < 1e-3, "{}", c.offset);
        assert!((c.encode(1.0) - 1.0).abs() < 1e-6);
        // continuous at the knee
        assert!((c.encode(c.knee - 1e-6) - c.encode(c.knee)).abs() < 1e-4);
        assert!(c.encode(2.0) > 1.0);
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
