//! HDR HEIC, camera RAW previews, OpenEXR and Radiance HDR.

use std::io::Cursor;

use lightcraft_raster::{Plane, Rgb32f, par_rows};

use super::hdr_tf::{self, Transfer};
use super::nclx::Nclx;
use super::{DecodeTarget, HdrKind, Linear, from_codecs};


/// A PQ/HLG HEIC: lightcraft-heif gives full-range 16-bit RGB in the file's primaries.
pub(crate) fn heif_hdr(bytes: &[u8], tf: Transfer, nclx: Nclx) -> Result<Linear, String> {
    let d = lightcraft_heif::decode(bytes, &lightcraft_heif::Options::default()).map_err(|e| e.to_string())?;
    // the decoded image's own colour wins over the first `nclx` in the file
    let (tf, prim) = match Transfer::from_h273(d.colour.transfer) {
        Some(t) => (t, d.colour.primaries),
        None => (tf, nclx.primaries),
    };
    let space = hdr_tf::primaries_from_h273(prim);
    let (w, h) = (d.width as usize, d.height as usize);
    let ch = if d.has_alpha { 4 } else { 3 };
    let lut = hdr_tf::pq_lut16();
    let luma = hdr_tf::luma(&space);
    let mut image = Rgb32f::new(w, h);
    par_rows(&mut image.data, w, |y, out| {
        let row = &d.data[y * w * ch..][..w * ch];
        for (o, px) in out.iter_mut().zip(row.chunks_exact(ch)) {
            *o = match tf {
                Transfer::Pq => [lut[px[0] as usize], lut[px[1] as usize], lut[px[2] as usize]],
                Transfer::Hlg => hdr_tf::hlg_to_scrgb([px[0], px[1], px[2]].map(|c| f32::from(c) / 65535.0), luma),
            };
        }
    });
    let alpha = d.has_alpha.then(|| {
        let mut a = Plane::new(w, h);
        for (o, px) in a.data.iter_mut().zip(d.data.as_chunks::<4>().0) {
            *o = f32::from(px[3]) / 65535.0;
        }
        a
    });
    Ok(Linear {
        image,
        alpha,
        to_srgb: hdr_tf::to_srgb_matrix(&space),
        orientation: 1, // the container's rotation/mirror are already applied
        kind: if tf == Transfer::Pq { HdrKind::Pq } else { HdrKind::Hlg },
        format: "heic",
        source: (d.width, d.height),
        gain: None,
        raw_preview: false,
        to_sdr: None,
        animation: None,
    })
}

/// A camera RAW shown by its largest embedded preview (fast; what the camera rendered).
pub(crate) fn raw_preview(bytes: &[u8], target: &DecodeTarget) -> Result<Linear, String> {
    let preview = lightcraft_raw::embedded_preview(bytes).ok_or("this RAW file has no embedded preview")?;
    let mut lin = from_codecs(&preview, target, HdrKind::Sdr)?;
    // previews usually carry no orientation of their own: the raw's applies
    if lin.orientation <= 1
        && let Ok(info) = lightcraft_raw::probe_info(bytes)
    {
        lin.orientation = info.orientation.to_exif();
    }
    lin.format = "raw";
    lin.raw_preview = true;
    Ok(lin)
}

pub(crate) fn is_exr(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0x76, 0x2f, 0x31, 0x01])
}

pub(crate) fn is_radiance(bytes: &[u8]) -> bool {
    bytes.starts_with(b"#?RADIANCE") || bytes.starts_with(b"#?RGBE")
}

/// OpenEXR: the first RGBA layer, scene-linear (1.0 = diffuse white), Rec.709 primaries.
pub(crate) fn exr(bytes: &[u8], _target: &DecodeTarget) -> Result<Linear, String> {
    use exr::prelude::*;
    struct Px {
        w: usize,
        rgb: Vec<[f32; 3]>,
        a: Vec<f32>,
    }
    let img = read()
        .no_deep_data()
        .largest_resolution_level()
        .rgba_channels(
            |res, _| Px { w: res.width(), rgb: vec![[0.0; 3]; res.width() * res.height()], a: vec![1.0; res.width() * res.height()] },
            |px: &mut Px, pos, (r, g, b, a): (f32, f32, f32, f32)| {
                let i = pos.y() * px.w + pos.x();
                px.rgb[i] = [r, g, b];
                px.a[i] = a;
            },
        )
        .first_valid_layer()
        .all_attributes()
        .from_buffered(Cursor::new(bytes))
        .map_err(|e| e.to_string())?;
    let size = img.layer_data.size;
    let px = img.layer_data.channel_data.pixels;
    let (w, h) = (size.width(), size.height());
    let has_alpha = px.a.iter().any(|a| *a < 1.0);
    let mut image = Rgb32f::new(w, h);
    image.data = px.rgb;
    let alpha = has_alpha.then(|| {
        let mut a = Plane::new(w, h);
        a.data = px.a;
        a
    });
    Ok(Linear {
        image,
        alpha,
        to_srgb: lightcraft_color::Mat3::IDENTITY.to_f32(),
        orientation: 1,
        kind: HdrKind::Linear,
        format: "exr",
        source: (w as u32, h as u32),
        gain: None,
        raw_preview: false,
        to_sdr: None,
        animation: None,
    })
}

/// Radiance RGBE (`.hdr`): scene-linear.
pub(crate) fn radiance(bytes: &[u8], _target: &DecodeTarget) -> Result<Linear, String> {
    let img = image::load_from_memory_with_format(bytes, image::ImageFormat::Hdr).map_err(|e| e.to_string())?.into_rgb32f();
    let (w, h) = (img.width() as usize, img.height() as usize);
    let mut image = Rgb32f::new(w, h);
    image.data = img.into_raw().as_chunks::<3>().0.to_vec();
    Ok(Linear {
        image,
        alpha: None,
        to_srgb: lightcraft_color::Mat3::IDENTITY.to_f32(),
        orientation: 1,
        kind: HdrKind::Linear,
        format: "hdr",
        source: (w as u32, h as u32),
        gain: None,
        raw_preview: false,
        to_sdr: None,
        animation: None,
    })
}
