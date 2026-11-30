//! Animated GIFs: every frame composited on the canvas, fitted like a still, kept as 8-bit sRGB.

use std::io::Cursor;

use image::AnimationDecoder;
use image::codecs::gif::GifDecoder;
use lightcraft_raster::{Plane, Rgb32f, par_rows};

use super::{Animation, DecodeTarget, HdrKind, Linear, checker, fit_to};

/// Frames kept per animation at most, in bytes (8-bit RGBA): a longer one shows its first frames.
const FRAMES_BUDGET: usize = 512 << 20;

/// Browsers show GIF delays this short (0 and 10 ms, "as fast as possible") at 100 ms.
const MIN_DELAY: f32 = 0.02;
const SLOW_DELAY: f32 = 0.1;

/// A GIF with more than one frame; `None` for a still (decoded as an ordinary image).
pub(crate) fn gif(bytes: &[u8], target: &DecodeTarget) -> Result<Option<Linear>, String> {
    let frames = GifDecoder::new(Cursor::new(bytes)).map_err(|e| e.to_string())?.into_frames();
    let mut first: Option<(Rgb32f, Plane)> = None;
    let mut anim = Animation { frames: Vec::new(), delays: Vec::new() };
    let mut bytes_kept = 0;
    let mut source = (0, 0);
    for f in frames {
        let f = f.map_err(|e| e.to_string())?;
        let (num, den) = f.delay().numer_denom_ms();
        let delay = num as f32 / den.max(1) as f32 / 1000.0;
        let buf = f.into_buffer();
        source = buf.dimensions();
        let (img, alpha) = to_linear(&buf);
        let (img, alpha) = fit_to(img, Some(alpha), target, 1);
        let alpha = alpha.unwrap_or_else(|| Plane::new(img.width, img.height));
        let frame = to_srgb8(&img, &alpha);
        bytes_kept += frame.len();
        if bytes_kept > FRAMES_BUDGET {
            log::warn!("GIF too long to keep in memory: showing its first {} frames", anim.frames.len());
            break;
        }
        anim.frames.push(frame);
        anim.delays.push(if delay < MIN_DELAY { SLOW_DELAY } else { delay });
        if first.is_none() {
            first = Some((img, alpha));
        }
    }
    let Some((image, alpha)) = first.filter(|_| anim.frames.len() > 1) else { return Ok(None) };
    Ok(Some(Linear {
        image,
        alpha: Some(alpha),
        to_srgb: lightcraft_color::Mat3::IDENTITY.to_f32(),
        orientation: 1,
        kind: HdrKind::Sdr,
        format: "gif",
        source,
        gain: None,
        raw_preview: false,
        to_sdr: None,
        animation: Some(anim),
    }))
}

/// sRGB 8-bit RGBA → linear RGB and alpha.
fn to_linear(buf: &image::RgbaImage) -> (Rgb32f, Plane) {
    let lut: [f32; 256] = std::array::from_fn(|i| srgb_decode(i as f32 / 255.0));
    let (w, h) = (buf.width() as usize, buf.height() as usize);
    let mut img = Rgb32f::new(w, h);
    let mut alpha = Plane::new(w, h);
    for ((o, a), p) in img.data.iter_mut().zip(&mut alpha.data).zip(buf.pixels()) {
        *o = [lut[p[0] as usize], lut[p[1] as usize], lut[p[2] as usize]];
        *a = f32::from(p[3]) / 255.0;
    }
    (img, alpha)
}

/// Linear RGB over the transparency checkerboard, as 8-bit sRGB RGBA (opaque).
fn to_srgb8(img: &Rgb32f, alpha: &Plane) -> Vec<u8> {
    let w = img.width;
    let mut out = vec![0u8; w * img.height * 4];
    par_rows(&mut out, w * 4, |y, row| {
        for (x, (o, p)) in row.as_chunks_mut::<4>().0.iter_mut().zip(img.row(y)).enumerate() {
            let a = alpha.row(y)[x].clamp(0.0, 1.0);
            let bg = checker(x, y);
            for (o, v) in o.iter_mut().zip(p) {
                *o = (srgb_encode(v * a + bg * (1.0 - a)).clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            }
            o[3] = 255;
        }
    });
    out
}

fn srgb_encode(v: f32) -> f32 {
    if v <= 0.003_130_8 { 12.92 * v } else { 1.055 * v.max(0.0).powf(1.0 / 2.4) - 0.055 }
}

fn srgb_decode(e: f32) -> f32 {
    if e <= 0.040_45 { e / 12.92 } else { ((e + 0.055) / 1.055).powf(2.4) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::codecs::gif::GifEncoder;
    use image::{Delay, Frame, Rgba, RgbaImage};

    fn gif_bytes(colors: &[[u8; 4]], delay_ms: u32) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut enc = GifEncoder::new(&mut out);
            for c in colors {
                let f = Frame::from_parts(RgbaImage::from_pixel(8, 4, Rgba(*c)), 0, 0, Delay::from_numer_denom_ms(delay_ms, 1));
                enc.encode_frame(f).unwrap();
            }
        }
        out
    }

    #[test]
    fn animated_gif_keeps_every_frame_and_its_timing() {
        let target = DecodeTarget { fit: None, max_side: 16384, raw: crate::decode::RawMode::Preview };
        let bytes = gif_bytes(&[[255, 0, 0, 255], [0, 255, 0, 255], [0, 0, 255, 255]], 50);
        let img = super::super::decode_linear(&bytes, &target, None).unwrap();
        let a = img.animation.expect("animated");
        assert_eq!(a.frames.len(), 3);
        assert_eq!(a.delays, [0.05; 3]);
        assert_eq!(&a.frames[1][..4], &[0, 255, 0, 255]);
        assert_eq!(&a.frames[2][..4], &[0, 0, 255, 255]);
        assert_eq!(img.image.data[0], [1.0, 0.0, 0.0]);
        // a single frame is a still
        let still = super::super::decode_linear(&gif_bytes(&[[9, 9, 9, 255]], 0), &target, None).unwrap();
        assert!(still.animation.is_none());
    }

    #[test]
    fn instant_delays_play_at_browser_speed() {
        let target = DecodeTarget { fit: None, max_side: 16384, raw: crate::decode::RawMode::Preview };
        let img = super::super::decode_linear(&gif_bytes(&[[0; 4], [255; 4]], 0), &target, None).unwrap();
        assert_eq!(img.animation.unwrap().delays, [SLOW_DELAY; 2]);
    }

    #[test]
    fn frame_at_loops() {
        let a = Animation { frames: vec![vec![]; 3], delays: vec![0.1, 0.2, 0.3] };
        assert_eq!(a.frame_at(0.0).0, 0);
        assert_eq!(a.frame_at(0.15).0, 1);
        assert_eq!(a.frame_at(0.35).0, 2);
        assert_eq!(a.frame_at(0.65).0, 0);
        assert!((a.frame_at(0.15).1 - 0.15).abs() < 1e-6);
    }
}
