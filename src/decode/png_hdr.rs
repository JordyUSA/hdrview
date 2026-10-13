//! PNGs tagged PQ or HLG by a cICP chunk (LightCraft's own decoder reads these as sRGB).

use std::io::Cursor;

use lightcraft_raster::{Plane, Rgb32f, par_rows};
use png::{BitDepth, ColorType, Transformations};

use super::hdr_tf::{self, Transfer};
use super::{DecodeTarget, HdrKind, Linear};

/// Decode `bytes` if it is a PQ/HLG PNG; `Ok(None)` for every other PNG.
pub(crate) fn decode(bytes: &[u8], _target: &DecodeTarget) -> Result<Option<Linear>, String> {
    let mut dec = png::Decoder::new(Cursor::new(bytes));
    dec.set_transformations(Transformations::EXPAND);
    let mut reader = dec.read_info().map_err(|e| e.to_string())?;
    let Some(cicp) = reader.info().coding_independent_code_points else { return Ok(None) };
    let Some(tf) = Transfer::from_h273(u16::from(cicp.transfer_function)) else { return Ok(None) };
    let space = hdr_tf::primaries_from_h273(u16::from(cicp.color_primaries));

    let size = reader.output_buffer_size().ok_or("PNG too large")?;
    let mut buf = vec![0u8; size];
    let info = reader.next_frame(&mut buf).map_err(|e| e.to_string())?;
    let (w, h) = (info.width as usize, info.height as usize);
    let channels = match info.color_type {
        ColorType::Grayscale => 1,
        ColorType::GrayscaleAlpha => 2,
        ColorType::Rgb => 3,
        ColorType::Rgba => 4,
        ColorType::Indexed => return Err("indexed PQ/HLG PNG".into()),
    };
    let wide = info.bit_depth == BitDepth::Sixteen;
    let sample = |row: &[u8], i: usize| -> u16 {
        if wide { u16::from_be_bytes([row[i * 2], row[i * 2 + 1]]) } else { u16::from(row[i]) * 257 }
    };

    let lut = hdr_tf::pq_lut16();
    let luma = hdr_tf::luma(&space);
    let mut image = Rgb32f::new(w, h);
    par_rows(&mut image.data, w, |y, out| {
        let row = &buf[y * info.line_size..][..info.line_size];
        for (x, o) in out.iter_mut().enumerate() {
            let base = x * channels;
            let codes: [u16; 3] = if channels < 3 { [sample(row, base); 3] } else { [0, 1, 2].map(|c| sample(row, base + c)) };
            *o = match tf {
                Transfer::Pq => codes.map(|c| lut[c as usize]),
                Transfer::Hlg => hdr_tf::hlg_to_scrgb(codes.map(|c| f32::from(c) / 65535.0), luma),
            };
        }
    });
    let alpha = matches!(channels, 2 | 4).then(|| {
        let mut a = Plane::new(w, h);
        par_rows(&mut a.data, w, |y, out| {
            let row = &buf[y * info.line_size..][..info.line_size];
            for (x, o) in out.iter_mut().enumerate() {
                *o = f32::from(sample(row, x * channels + channels - 1)) / 65535.0;
            }
        });
        a
    });
    Ok(Some(Linear {
        image,
        alpha,
        to_srgb: hdr_tf::to_srgb_matrix(&space),
        orientation: 1,
        kind: if tf == Transfer::Pq { HdrKind::Pq } else { HdrKind::Hlg },
        format: "png",
        source: (info.width, info.height),
    }))
}
