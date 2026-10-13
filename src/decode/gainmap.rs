//! JPEG gain map images (Ultra HDR / ISO 21496-1 / Adobe hdrgm): the SDR base and its gain map,
//! kept apart so the shader combines them at the display's current headroom (a brightness
//! change is then a uniform update, not a re-decode).

use lightcraft_codecs::gainmap::{GainMapMeta, read_jpeg};

use super::{DecodeTarget, HdrKind, Linear, from_codecs};

/// Decode `bytes` if it is a gain map JPEG; `Ok(None)` for a plain JPEG.
pub(crate) fn decode(bytes: &[u8], target: &DecodeTarget) -> Result<Option<Linear>, String> {
    let Some(gm) = read_jpeg(bytes) else { return Ok(None) };
    let alternate = gm.meta.alternate_headroom.exp2();
    let mut lin = from_codecs(bytes, target, HdrKind::GainMap { alternate })?;
    lin.gain = Some((gm.gain, gm.meta));
    Ok(Some(lin))
}

/// ISO 21496-1 weight for a display with `headroom` (linear; ≤ 1 = SDR): 0 shows the base,
/// 1 the full alternate rendition. The shader computes the same.
pub fn weight(m: &GainMapMeta, headroom: f32) -> f32 {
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
}
