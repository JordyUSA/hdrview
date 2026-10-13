//! HDR transfer functions and primaries to scRGB (linear sRGB primaries, 1.0 = SDR white).

use std::sync::OnceLock;

use lightcraft_color::{DISPLAY_P3, Mat3, REC2020, RgbSpace, SRGB, transfer};

/// Luminance shown as SDR white: the BT.2408 HDR reference white.
pub const SDR_WHITE_NITS: f32 = 203.0;

/// HLG nominal display peak for the BT.2100 OOTF.
const HLG_PEAK_NITS: f32 = 1000.0;

/// The signal's transfer function, from H.273 `TransferCharacteristics`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transfer {
    Pq,
    Hlg,
}

impl Transfer {
    /// The HDR transfer named by an H.273 code (16 = PQ, 18 = HLG); `None` for SDR curves.
    pub fn from_h273(code: u16) -> Option<Transfer> {
        match code {
            16 => Some(Transfer::Pq),
            18 => Some(Transfer::Hlg),
            _ => None,
        }
    }
}

/// The RGB primaries named by an H.273 `ColourPrimaries` code (unknown codes: BT.2020, the
/// usual primaries of PQ/HLG content).
pub fn primaries_from_h273(code: u16) -> RgbSpace {
    match code {
        1 => SRGB,
        12 => DISPLAY_P3,
        _ => REC2020,
    }
}

/// Matrix from linear `src` RGB to linear sRGB primaries (identity for sRGB).
pub fn to_srgb_matrix(src: &RgbSpace) -> [[f32; 3]; 3] {
    if src.r == SRGB.r && src.g == SRGB.g && src.b == SRGB.b {
        Mat3::IDENTITY.to_f32()
    } else {
        src.to_space(&SRGB).to_f32()
    }
}

/// PQ code value (0..1) to scRGB.
pub fn pq_to_scrgb(e: f32) -> f32 {
    (transfer::pq_decode(f64::from(e)) * 10000.0) as f32 / SDR_WHITE_NITS
}

/// The HLG OOTF's system gamma for [`HLG_PEAK_NITS`] (BT.2100: 1.2 at 1000 nits).
fn hlg_gamma() -> f32 {
    1.2 + 0.42 * (HLG_PEAK_NITS / 1000.0).log10()
}

/// HLG signal (per channel) to scRGB: inverse OETF, then the BT.2100 OOTF on luminance.
pub fn hlg_to_scrgb(rgb: [f32; 3], luma: [f32; 3]) -> [f32; 3] {
    let e = rgb.map(|v| transfer::hlg_decode(f64::from(v.clamp(0.0, 1.0))) as f32);
    let ys = luma[0] * e[0] + luma[1] * e[1] + luma[2] * e[2];
    let scale = if ys > 0.0 { HLG_PEAK_NITS * ys.powf(hlg_gamma() - 1.0) / SDR_WHITE_NITS } else { 0.0 };
    e.map(|v| v * scale)
}

/// 16-bit PQ code → scRGB, as a table (a `powf` pair per sample is the slow part of a PQ decode).
pub fn pq_lut16() -> &'static [f32] {
    static LUT: OnceLock<Vec<f32>> = OnceLock::new();
    LUT.get_or_init(|| (0..=u16::MAX).map(|c| pq_to_scrgb(f32::from(c) / 65535.0)).collect())
}

/// Luma weights of `space` (for the HLG OOTF).
pub fn luma(space: &RgbSpace) -> [f32; 3] {
    let l = space.luma();
    [l[0] as f32, l[1] as f32, l[2] as f32]
}

#[inline]
pub fn mat_apply(m: &[[f32; 3]; 3], p: [f32; 3]) -> [f32; 3] {
    [
        m[0][0] * p[0] + m[0][1] * p[1] + m[0][2] * p[2],
        m[1][0] * p[0] + m[1][1] * p[1] + m[1][2] * p[2],
        m[2][0] * p[0] + m[2][1] * p[1] + m[2][2] * p[2],
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pq_reference_white_is_sdr_white() {
        let e = transfer::pq_encode(203.0 / 10000.0) as f32;
        assert!((pq_to_scrgb(e) - 1.0).abs() < 1e-3);
        assert!((pq_to_scrgb(1.0) - 10000.0 / 203.0).abs() < 1e-2);
        assert_eq!(pq_to_scrgb(0.0), 0.0);
    }

    #[test]
    fn pq_table_matches_the_curve() {
        let lut = pq_lut16();
        for c in [0u16, 1000, 32768, 45000, 65535] {
            assert!((lut[c as usize] - pq_to_scrgb(f32::from(c) / 65535.0)).abs() < 1e-5);
        }
    }

    #[test]
    fn hlg_reference_white_is_sdr_white() {
        // BT.2408: HLG reference white is a 75 % signal
        let w = hlg_to_scrgb([0.75; 3], luma(&REC2020));
        assert!((w[0] - 1.0).abs() < 0.02, "{w:?}");
        assert_eq!(hlg_to_scrgb([0.0; 3], luma(&REC2020)), [0.0; 3]);
    }

    #[test]
    fn bt2020_white_stays_white_in_srgb() {
        let m = to_srgb_matrix(&REC2020);
        let w = mat_apply(&m, [1.0; 3]);
        assert!(w.iter().all(|v| (v - 1.0).abs() < 1e-4), "{w:?}");
        // a saturated BT.2020 green is out of sRGB gamut: negative red/blue (kept, scRGB allows it)
        let g = mat_apply(&m, [0.0, 1.0, 0.0]);
        assert!(g[0] < 0.0 && g[1] > 1.0);
        assert_eq!(to_srgb_matrix(&SRGB), Mat3::IDENTITY.to_f32());
    }
}
