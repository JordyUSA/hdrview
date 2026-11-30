//! HDR (PQ and HLG) JPEG XL. Asked for linear light, jxl-oxide tone maps HDR to SDR (that isn't an
//! HDR encoding to it), so this asks for PQ and decodes that here.

use jxl_oxide::color::{ColourEncoding, ColourSpace, EnumColourEncoding, Primaries, RenderingIntent, TransferFunction, WhitePoint};
use jxl_oxide::{AllocTracker, HdrType, InitializeResult, JxlImage};
use lightcraft_color::{REC2020, RgbSpace, SRGB};
use lightcraft_raster::{Plane, Rgb32f};

use super::hdr_tf;
use super::{HdrKind, Linear};

/// Bytes given to the decoder at a time: its header needs few.
const CHUNK: usize = 4096;
/// The most memory the decoder may take for an image, and the most pixels one may have.
const MAX_MEMORY: usize = 8 << 30;
const MAX_PIXELS: u64 = 500_000_000;

/// Decode `bytes` if it is an HDR colour JPEG XL; `Ok(None)` for any other (also one whose colours
/// an ICC profile describes).
pub(crate) fn decode(bytes: &[u8]) -> Result<Option<Linear>, String> {
    let mut rest = bytes;
    let mut feeding = JxlImage::builder().alloc_tracker(AllocTracker::with_limit(MAX_MEMORY)).build_uninit();
    let mut window = CHUNK;
    let mut img = loop {
        let used = feeding.feed_bytes(rest.get(..window).unwrap_or(rest)).map_err(|e| e.to_string())?;
        rest = &rest[used..];
        match feeding.try_init().map_err(|e| e.to_string())? {
            InitializeResult::Initialized(img) => break img,
            InitializeResult::NeedMoreData(more) => feeding = more,
        }
        if used == 0 {
            if window >= rest.len() {
                return Ok(None); // (cut short: the other decoder says so)
            }
            window *= 2;
        }
    };
    let Some(hdr) = img.hdr_type() else { return Ok(None) };
    let meta = &img.image_header().metadata;
    let ColourEncoding::Enum(encoding) = &meta.colour_encoding else { return Ok(None) };
    if meta.grayscale() || encoding.white_point != WhitePoint::D65 {
        return Ok(None);
    }
    // a lossy (XYB) image decodes to sRGB primaries, with negative values for what is outside:
    // another conversion would clip those. A lossless one is in its own primaries already.
    let (primaries, space): (Primaries, &RgbSpace) = match (meta.xyb_encoded, &encoding.primaries) {
        (true, _) | (_, Primaries::Srgb) => (Primaries::Srgb, &SRGB),
        (_, Primaries::Bt2100) => (Primaries::Bt2100, &REC2020),
        (_, Primaries::P3) => (Primaries::P3, &lightcraft_color::DISPLAY_P3),
        _ => return Ok(None),
    };
    let (w, h) = (img.width(), img.height());
    if u64::from(w) * u64::from(h) > MAX_PIXELS {
        return Err(format!("the image is too large ({w}×{h})"));
    }
    img.request_color_encoding(EnumColourEncoding {
        colour_space: ColourSpace::Rgb,
        white_point: WhitePoint::D65,
        primaries,
        tf: TransferFunction::Pq,
        rendering_intent: RenderingIntent::Relative,
    });
    while !img.is_loading_done() && !rest.is_empty() {
        let used = img.feed_bytes(rest.get(..CHUNK).unwrap_or(rest)).map_err(|e| e.to_string())?;
        if used == 0 {
            break;
        }
        rest = &rest[used..];
    }
    img.finalize().map_err(|e| e.to_string())?;
    let has_alpha = img.pixel_format().has_alpha();
    let frame = img.render_frame(0).map_err(|e| e.to_string())?.image_all_channels();
    let (fw, fh, ch) = (frame.width(), frame.height(), frame.channels());
    if ch < 3 {
        return Err("too few channels".into());
    }
    let mut image = Rgb32f::new(fw, fh);
    for (o, px) in image.data.iter_mut().zip(frame.buf().chunks_exact(ch)) {
        *o = [px[0], px[1], px[2]].map(|v| hdr_tf::pq_to_scrgb(v.abs()).copysign(v));
    }
    let alpha = (has_alpha && ch > 3).then(|| {
        let mut a = Plane::new(fw, fh);
        for (o, px) in a.data.iter_mut().zip(frame.buf().chunks_exact(ch)) {
            *o = px[3];
        }
        a
    });
    Ok(Some(Linear {
        image,
        alpha,
        to_srgb: hdr_tf::to_srgb_matrix(space),
        orientation: 1, // (jxl-oxide applies it)
        kind: if hdr == HdrType::Hlg { HdrKind::Hlg } else { HdrKind::Pq },
        format: "jxl",
        source: (w, h),
        gain: None,
        raw_preview: false,
        to_sdr: None,
        animation: None,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightcraft_codecs::encode::{EncodeImage, EncodeMeta, Samples};
    use lightcraft_codecs::{JxlColour, JxlOptions, encode_jxl};

    /// Two halves, linear Rec. 2020 with alpha, as a JPEG XL.
    fn file(left: [f32; 4], right: [f32; 4], lossless: bool) -> Vec<u8> {
        let px: Vec<f32> = (0..64 * 64).flat_map(|i| if i % 64 < 32 { left } else { right }).collect();
        let o = JxlOptions { quality: 98, lossless, colour: JxlColour::Rec2020Pq, ..Default::default() };
        encode_jxl(&EncodeImage::new(64, 64, 4, Samples::F32(&px)), &o, &EncodeMeta::default()).unwrap()
    }

    #[test]
    fn hdr_keeps_its_light_wide_colours_and_alpha() {
        // a 4× white highlight, and a red that sRGB doesn't have
        let (white, red) = ([4.0, 4.0, 4.0, 1.0], [1.5, 0.05, 0.05, 0.5]);
        let to_srgb = hdr_tf::to_srgb_matrix(&REC2020);
        let want = hdr_tf::mat_apply(&to_srgb, [red[0], red[1], red[2]]);
        assert!(want[1] < 0.0 && want[0] > 2.0);
        for lossless in [false, true] {
            let l = decode(&file(white, red, lossless)).unwrap().expect("HDR");
            assert_eq!((l.kind, l.source), (HdrKind::Pq, (64, 64)));
            let at = |x: usize| hdr_tf::mat_apply(&l.to_srgb, l.image.data[32 * 64 + x]);
            assert!(at(10).iter().all(|v| (v - 4.0).abs() < 0.15), "lossless {lossless}: {:?}", at(10));
            assert!(at(54).iter().zip(want).all(|(a, b)| (a - b).abs() < 0.12), "lossless {lossless}: {:?} for {want:?}", at(54));
            let alpha = l.alpha.expect("alpha");
            assert!((alpha.data[32 * 64 + 54] - 0.5).abs() < 0.01 && alpha.data[32 * 64 + 10] > 0.99);
        }
    }

    #[test]
    fn sdr_and_broken_files_are_left_to_the_other_decoder() {
        let px = vec![30_000u16; 32 * 32 * 3];
        for colour in [JxlColour::Srgb, JxlColour::DisplayP3] {
            let sdr = encode_jxl(&EncodeImage::new(32, 32, 3, Samples::U16(&px)), &JxlOptions { colour, ..Default::default() }, &EncodeMeta::default());
            assert!(decode(&sdr.unwrap()).unwrap().is_none());
        }
        let hdr = file([1.0; 4], [1.0; 4], false);
        assert!(!matches!(decode(&hdr[..2]), Ok(Some(_))));
    }
}
