//! PNGs the viewer decodes itself: PQ or HLG ones (cICP; LightCraft's decoder reads these as
//! sRGB), plain sRGB ones, and ones with a matrix/TRC or gray ICC profile. LUT-based profiles
//! and custom gamma or chromaticities go through LightCraft's colour-managed decoder.
//!
//! Rows are streamed and, for a screen-size decode, box-averaged straight into the smaller
//! image: a 24 MP 16-bit PNG never exists in memory at full size (raw rows: 144 MB; as linear
//! floats: 288 MB).

use std::io::Cursor;

use lightcraft_raster::{Plane, Rgb32f};
use png::{BitDepth, ColorType, Transformations};

use lightcraft_codecs::Trc;
use lightcraft_codecs::icc::{IccInfo, IccKind};
use lightcraft_codecs::space::rgb_to_xyz_d50;

use super::hdr_tf::{self, Transfer};
use super::{DecodeTarget, HdrKind, Linear, stored_box};

/// The signal curves handled here.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Curve {
    Pq,
    Hlg,
    /// SDR: per-channel tables (sRGB, or the ICC profile's TRCs).
    Sdr,
}

/// Decode `bytes` if it is a PNG this module handles; `Ok(None)` for the rest.
pub(crate) fn decode(bytes: &[u8], target: &DecodeTarget) -> Result<Option<Linear>, String> {
    let mut dec = png::Decoder::new(Cursor::new(bytes));
    dec.set_transformations(Transformations::EXPAND);
    let mut reader = dec.read_info().map_err(|e| e.to_string())?;
    let info = reader.info();
    let srgb = lightcraft_color::SRGB;
    let identity = lightcraft_color::Mat3::IDENTITY.to_f32();
    // (curve, primaries for the HLG OOTF, linear source → sRGB, per-channel tables for SDR)
    let (curve, space, to_srgb, tables) = match info.coding_independent_code_points {
        Some(c) => match (Transfer::from_h273(u16::from(c.transfer_function)), c.transfer_function, c.color_primaries) {
            (Some(Transfer::Pq), _, p) => {
                let sp = hdr_tf::primaries_from_h273(u16::from(p));
                (Curve::Pq, sp, hdr_tf::to_srgb_matrix(&sp), None)
            }
            (Some(Transfer::Hlg), _, p) => {
                let sp = hdr_tf::primaries_from_h273(u16::from(p));
                (Curve::Hlg, sp, hdr_tf::to_srgb_matrix(&sp), None)
            }
            (None, 13, 1) => (Curve::Sdr, srgb, identity, None),
            _ => return Ok(None),
        },
        None => match info.icc_profile.as_deref().map(lightcraft_codecs::icc::parse) {
            // a matrix/TRC profile: its curves as tables, its colorants as the matrix
            Some(Some(IccInfo { kind: IccKind::MatrixTrc { to_xyz_d50, trc }, .. })) => {
                let Some(from_xyz) = rgb_to_xyz_d50(&srgb).inverse() else { return Ok(None) };
                (Curve::Sdr, srgb, from_xyz.mul(&to_xyz_d50).to_f32(), Some(trc.map(|t| trc_table(&t))))
            }
            Some(Some(IccInfo { kind: IccKind::Gray { trc }, .. })) => {
                let t = trc_table(&trc);
                (Curve::Sdr, srgb, identity, Some([t.clone(), t.clone(), t]))
            }
            Some(_) => return Ok(None),
            // untagged or sRGB-tagged: gAMA, if any, must be the sRGB-like 1/2.2
            None if info.chrm_chunk.is_none() && info.gama_chunk.is_none_or(|g| (45000..=46000).contains(&g.into_scaled())) => {
                (Curve::Sdr, srgb, identity, None)
            }
            None => return Ok(None),
        },
    };
    let (w, h) = (info.width as usize, info.height as usize);
    let interlaced = info.interlaced;
    let (color, depth) = reader.output_color_type();
    let channels = match color {
        ColorType::Grayscale => 1,
        ColorType::GrayscaleAlpha => 2,
        ColorType::Rgb => 3,
        ColorType::Rgba => 4,
        ColorType::Indexed => return Err("indexed PQ/HLG PNG".into()),
    };
    let shared = if curve == Curve::Sdr { srgb_lut16() } else { hdr_tf::pq_lut16() };
    let luts: [&[f32]; 3] = match &tables {
        Some(t) => [&t[0], &t[1], &t[2]],
        None => [shared; 3],
    };
    let px = Pixels { wide: depth == BitDepth::Sixteen, channels, curve, luma: hdr_tf::luma(&space), luts };

    // box factor: the largest whole reduction that stays at or above the target size
    let (bw, bh) = stored_box(target, 1);
    let s = (bw as f32 / w as f32).min(bh as f32 / h as f32);
    let k = if interlaced || s >= 0.5 { 1 } else { (1.0 / s).floor() as usize };
    let mut out = Shrink::new(w, h, k, matches!(channels, 2 | 4));

    if interlaced {
        // Adam7 rows arrive in passes: decode the frame whole
        let mut buf = vec![0u8; reader.output_buffer_size().ok_or("PNG too large")?];
        let frame = reader.next_frame(&mut buf).map_err(|e| e.to_string())?;
        for y in 0..h {
            out.add_row(&buf[y * frame.line_size..][..frame.line_size], &px);
        }
    } else {
        // inflate here, convert on a second thread: the two overlap instead of adding up
        let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(64);
        let px = &px;
        let out = &mut out;
        std::thread::scope(|scope| {
            let convert = scope.spawn(move || {
                for row in rx {
                    out.add_row(&row, px);
                }
            });
            let mut result = Ok(());
            loop {
                match reader.next_row() {
                    Ok(Some(row)) => {
                        if tx.send(row.data().to_vec()).is_err() {
                            break;
                        }
                    }
                    Ok(None) => break,
                    Err(e) => {
                        result = Err(e.to_string());
                        break;
                    }
                }
            }
            drop(tx);
            let _ = convert.join();
            result
        })?;
    }
    let (image, alpha) = out.finish();
    Ok(Some(Linear {
        image,
        alpha,
        to_srgb,
        orientation: 1,
        kind: match curve {
            Curve::Pq => HdrKind::Pq,
            Curve::Hlg => HdrKind::Hlg,
            Curve::Sdr => HdrKind::Sdr,
        },
        format: "png",
        source: (w as u32, h as u32),
        gain: None,
        raw_preview: false,
        to_sdr: None,
        animation: None,
    }))
}

/// How to read one pixel of a row.
struct Pixels<'a> {
    wide: bool,
    channels: usize,
    curve: Curve,
    luma: [f32; 3],
    /// 16-bit code → linear, per channel (PQ and SDR curves).
    luts: [&'a [f32]; 3],
}

impl Pixels<'_> {
    /// Sample `i` of a row as 16-bit (8-bit samples widened).
    #[inline]
    fn sample(&self, row: &[u8], i: usize) -> u16 {
        if self.wide { u16::from_be_bytes([row[i * 2], row[i * 2 + 1]]) } else { u16::from(row[i]) * 257 }
    }

    /// Pixel `x`: linear colour (source primaries, 1.0 = SDR white) and alpha.
    #[inline]
    fn at(&self, row: &[u8], x: usize) -> ([f32; 3], f32) {
        let base = x * self.channels;
        let codes: [u16; 3] = if self.channels < 3 { [self.sample(row, base); 3] } else { [0, 1, 2].map(|c| self.sample(row, base + c)) };
        let c = match self.curve {
            Curve::Pq | Curve::Sdr => [self.luts[0][codes[0] as usize], self.luts[1][codes[1] as usize], self.luts[2][codes[2] as usize]],
            Curve::Hlg => hdr_tf::hlg_to_scrgb(codes.map(|c| f32::from(c) / 65535.0), self.luma),
        };
        let a = if matches!(self.channels, 2 | 4) { f32::from(self.sample(row, base + self.channels - 1)) / 65535.0 } else { 1.0 };
        (c, a)
    }
}

/// A 16-bit code → linear table for an ICC curve.
fn trc_table(t: &Trc) -> Vec<f32> {
    (0..=u16::MAX).map(|c| t.to_linear(f32::from(c) / 65535.0)).collect()
}

/// 16-bit sRGB code → linear.
fn srgb_lut16() -> &'static [f32] {
    static LUT: std::sync::OnceLock<Vec<f32>> = std::sync::OnceLock::new();
    LUT.get_or_init(|| (0..=u16::MAX).map(|c| lightcraft_color::transfer::srgb_to_linear(f32::from(c) / 65535.0)).collect())
}

/// A `k × k` box average (in linear light) built one source row at a time.
struct Shrink {
    w: usize,
    k: usize,
    ow: usize,
    image: Rgb32f,
    alpha: Option<Plane>,
    acc: Vec<[f32; 4]>,
    rows: usize,
    oy: usize,
}

impl Shrink {
    fn new(w: usize, h: usize, k: usize, has_alpha: bool) -> Shrink {
        let (ow, oh) = (w.div_ceil(k), h.div_ceil(k));
        Shrink { w, k, ow, image: Rgb32f::new(ow, oh), alpha: has_alpha.then(|| Plane::new(ow, oh)), acc: vec![[0.0; 4]; ow], rows: 0, oy: 0 }
    }

    fn add_row(&mut self, row: &[u8], px: &Pixels<'_>) {
        for x in 0..self.w {
            let (c, a) = px.at(row, x);
            let t = &mut self.acc[x / self.k];
            *t = [t[0] + c[0], t[1] + c[1], t[2] + c[2], t[3] + a];
        }
        self.rows += 1;
        if self.rows == self.k {
            self.emit();
        }
    }

    /// Write the accumulated output row (the last one may cover fewer source rows/columns).
    fn emit(&mut self) {
        let (ow, oy) = (self.ow, self.oy);
        for (ox, a) in self.acc.iter_mut().enumerate() {
            let n = (self.rows * (self.w - ox * self.k).min(self.k)) as f32;
            self.image.data[oy * ow + ox] = [a[0] / n, a[1] / n, a[2] / n];
            if let Some(al) = self.alpha.as_mut() {
                al.data[oy * ow + ox] = a[3] / n;
            }
            *a = [0.0; 4];
        }
        (self.rows, self.oy) = (0, oy + 1);
    }

    fn finish(mut self) -> (Rgb32f, Option<Plane>) {
        if self.rows > 0 {
            self.emit();
        }
        (self.image, self.alpha)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn box_shrink_averages_including_ragged_edges() {
        // 3×3 grey ramp, 8-bit, 2× shrink: 2×2 out, edges average fewer samples
        let px = Pixels { wide: false, channels: 1, curve: Curve::Pq, luma: [0.3, 0.6, 0.1], luts: [hdr_tf::pq_lut16(); 3] };
        let rows: [[u8; 3]; 3] = [[0, 100, 200], [50, 150, 250], [10, 20, 30]];
        let mut s = Shrink::new(3, 3, 2, false);
        for r in &rows {
            s.add_row(r, &px);
        }
        let (img, _) = s.finish();
        assert_eq!((img.width, img.height), (2, 2));
        let v = |c: u8| hdr_tf::pq_to_scrgb(f32::from(c) / 255.0);
        let close = |a: f32, b: f32| (a - b).abs() < 1e-3 * b.max(1.0);
        assert!(close(img.data[0][0], (v(0) + v(100) + v(50) + v(150)) / 4.0));
        assert!(close(img.data[1][0], (v(200) + v(250)) / 2.0));
        assert!(close(img.data[2][0], (v(10) + v(20)) / 2.0));
        assert!(close(img.data[3][0], v(30)));
    }
}

#[cfg(test)]
mod against_codecs {
    use super::*;

    /// `HDRVIEW_PNG=<file> cargo test -- --ignored`: the streaming decode against LightCraft's
    /// colour-managed one, same size (k = 1), in linear sRGB.
    #[test]
    #[ignore]
    fn matches_lightcraft() {
        let Ok(path) = std::env::var("HDRVIEW_PNG") else { return };
        let bytes = std::fs::read(&path).unwrap();
        let t = DecodeTarget { fit: Some((1000, 1000)), max_side: 16384, raw: crate::decode::RawMode::Preview };
        let ours = decode(&bytes, &DecodeTarget { fit: None, ..t }).unwrap().expect("not a streamed PNG");
        let theirs = lightcraft_codecs::decode(&bytes, Default::default()).unwrap();
        let m = theirs.space.to_space(&lightcraft_color::SRGB).to_f32();
        let (mut worst, mut sum) = (0f32, 0f64);
        for (a, b) in ours.image.data.iter().zip(&theirs.image.data) {
            let a = crate::decode::hdr_tf::mat_apply(&ours.to_srgb, *a);
            let b = crate::decode::hdr_tf::mat_apply(&m, *b);
            for k in 0..3 {
                let d = (a[k] - b[k]).abs();
                worst = worst.max(d);
                sum += f64::from(d);
            }
        }
        let mean = sum / (ours.image.data.len() * 3) as f64;
        eprintln!("{path}: mean |Δ| {mean:.2e}, worst {worst:.2e}");
        assert!(mean < 1e-3 && worst < 2e-2);
    }
}
