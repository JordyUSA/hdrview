//! JPEG gain map images (Ultra HDR / ISO 21496-1 / Adobe hdrgm): the SDR base plus its gain map,
//! rebuilt at the weight the display's headroom allows.

use lightcraft_codecs::gainmap::{GainImage, GainMapMeta, read_jpeg};
use lightcraft_raster::par_rows;

use super::{DecodeTarget, HdrKind, Linear, from_codecs};

/// Decode `bytes` if it is a gain map JPEG; `Ok(None)` for a plain JPEG.
pub(crate) fn decode(bytes: &[u8], target: &DecodeTarget) -> Result<Option<Linear>, String> {
    let Some(gm) = read_jpeg(bytes) else { return Ok(None) };
    let weight = weight(&gm.meta, target.headroom);
    let mut lin = from_codecs(bytes, target, HdrKind::GainMap { weight })?;
    if weight > 0.0 {
        apply(&mut lin.image.data, lin.image.width, &gm.gain, &gm.meta, weight);
    }
    Ok(Some(lin))
}

/// ISO 21496-1 weight for a display with `headroom` (linear; ≤ 1 = SDR): 0 shows the base,
/// 1 the full alternate rendition.
pub(crate) fn weight(m: &GainMapMeta, headroom: f32) -> f32 {
    if !(headroom.is_finite() && headroom > 1.0) {
        return 0.0;
    }
    let h = headroom.log2();
    let span = m.alternate_headroom - m.base_headroom;
    if span.abs() < 1e-6 {
        return if h >= m.alternate_headroom { 1.0 } else { 0.0 };
    }
    ((h - m.base_headroom) / span).clamp(0.0, 1.0)
}

/// `lightcraft_codecs::gainmap::apply`, row-parallel (the same maths: a log2 gain from the
/// bilinearly sampled map, so a base decoded smaller than the map's own resolution works).
fn apply(base: &mut [[f32; 3]], width: usize, gain: &GainImage, m: &GainMapMeta, weight: f32) {
    if width == 0 || gain.width == 0 || gain.height == 0 || gain.data.len() < gain.width * gain.height * gain.channels {
        return;
    }
    let height = base.len() / width;
    let (sx, sy) = (gain.width as f32 / width as f32, gain.height as f32 / height as f32);
    let inv_gamma = m.gamma.map(|g| if g > 0.0 { 1.0 / g } else { 1.0 });
    par_rows(base, width, |y, row| {
        let gy = (y as f32 + 0.5) * sy;
        for (x, p) in row.iter_mut().enumerate() {
            let gx = (x as f32 + 0.5) * sx;
            for c in 0..3 {
                let src = if gain.channels == 3 { c } else { 0 };
                let norm = (sample(gain, gx, gy, src) / 255.0).clamp(0.0, 1.0).powf(inv_gamma[c]);
                let g = m.min[c] + (m.max[c] - m.min[c]) * norm;
                p[c] = ((p[c] + m.base_offset[c]) * (g * weight).exp2() - m.alternate_offset[c]).max(0.0);
            }
        }
    });
}

/// Bilinear code of channel `c` at gain map coordinates (`x`, `y`) (pixel centres at +0.5).
fn sample(g: &GainImage, x: f32, y: f32, c: usize) -> f32 {
    let (w, h) = (g.width, g.height);
    let fx = (x - 0.5).clamp(0.0, (w - 1) as f32);
    let fy = (y - 0.5).clamp(0.0, (h - 1) as f32);
    let (x0, y0) = (fx as usize, fy as usize);
    let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
    let (tx, ty) = (fx - x0 as f32, fy - y0 as f32);
    let at = |x: usize, y: usize| f32::from(g.data[(y * w + x) * g.channels + c]);
    let a = at(x0, y0) + (at(x1, y0) - at(x0, y0)) * tx;
    let b = at(x0, y1) + (at(x1, y1) - at(x0, y1)) * tx;
    a + (b - a) * ty
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta(base: f32, alt: f32) -> GainMapMeta {
        GainMapMeta { base_headroom: base, alternate_headroom: alt, ..Default::default() }
    }

    #[test]
    fn weight_follows_the_display_headroom() {
        let m = meta(0.0, 2.0); // full HDR at 4× SDR white
        assert_eq!(weight(&m, 1.0), 0.0);
        assert_eq!(weight(&m, 0.5), 0.0);
        assert_eq!(weight(&m, f32::NAN), 0.0);
        assert!((weight(&m, 2.0) - 0.5).abs() < 1e-6);
        assert_eq!(weight(&m, 4.0), 1.0);
        assert_eq!(weight(&m, 16.0), 1.0);
        assert_eq!(weight(&meta(1.0, 1.0), 4.0), 1.0);
    }

    #[test]
    fn parallel_apply_matches_lightcraft() {
        let gain = GainImage { width: 3, height: 2, channels: 1, data: vec![0, 64, 128, 192, 255, 30] };
        let m = GainMapMeta { max: [3.0; 3], gamma: [1.2; 3], ..meta(0.0, 3.0) };
        let (w, h) = (7, 5);
        let base: Vec<[f32; 3]> = (0..w * h).map(|i| [i as f32 / 40.0, 0.3, 0.9]).collect();
        let mut ours = base.clone();
        let mut theirs = base;
        apply(&mut ours, w, &gain, &m, 0.7);
        lightcraft_codecs::gainmap::apply(&mut theirs, w, h, &gain, &m, 0.7).unwrap();
        for (a, b) in ours.iter().zip(&theirs) {
            for c in 0..3 {
                assert!((a[c] - b[c]).abs() < 1e-5, "{a:?} vs {b:?}");
            }
        }
    }
}
