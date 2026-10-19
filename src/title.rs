//! The window title: the image's info as ImageGlass shows it, a chosen list of tags joined by
//! `  ︱  ` (same tag names, order and formats, so an ImageGlass `ImageInfoTags` list carries over).

use std::path::Path;
use std::time::SystemTime;

use crate::decode::{HdrImage, HdrKind};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tag {
    Name,
    Path,
    ListCount,
    FrameCount,
    Zoom,
    Dimension,
    FileSize,
    ColorSpace,
    HdrInfo,
    ExifRating,
    DateTimeAuto,
    ExifDateTimeOriginal,
    ModifiedDateTime,
    AppName,
}

impl Tag {
    /// Every tag, in the order the menu lists them (and a newly ticked one is placed by).
    pub const ALL: [Tag; 14] = [
        Tag::Name,
        Tag::Path,
        Tag::ListCount,
        Tag::FrameCount,
        Tag::Zoom,
        Tag::Dimension,
        Tag::FileSize,
        Tag::ColorSpace,
        Tag::HdrInfo,
        Tag::ExifRating,
        Tag::DateTimeAuto,
        Tag::ExifDateTimeOriginal,
        Tag::ModifiedDateTime,
        Tag::AppName,
    ];

    /// ImageGlass's default `ImageInfoTags`.
    pub const DEFAULT: [Tag; 11] = [
        Tag::Name,
        Tag::ListCount,
        Tag::FrameCount,
        Tag::Zoom,
        Tag::Dimension,
        Tag::FileSize,
        Tag::ColorSpace,
        Tag::HdrInfo,
        Tag::ExifRating,
        Tag::DateTimeAuto,
        Tag::AppName,
    ];

    /// The name in the settings file (ImageGlass's).
    pub fn key(self) -> &'static str {
        match self {
            Tag::Name => "Name",
            Tag::Path => "Path",
            Tag::ListCount => "ListCount",
            Tag::FrameCount => "FrameCount",
            Tag::Zoom => "Zoom",
            Tag::Dimension => "Dimension",
            Tag::FileSize => "FileSize",
            Tag::ColorSpace => "ColorSpace",
            Tag::HdrInfo => "HdrInfo",
            Tag::ExifRating => "ExifRating",
            Tag::DateTimeAuto => "DateTimeAuto",
            Tag::ExifDateTimeOriginal => "ExifDateTimeOriginal",
            Tag::ModifiedDateTime => "ModifiedDateTime",
            Tag::AppName => "AppName",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Tag::Name => "File name",
            Tag::Path => "Full path",
            Tag::ListCount => "Position in folder",
            Tag::FrameCount => "Animation frame",
            Tag::Zoom => "Zoom",
            Tag::Dimension => "Dimensions",
            Tag::FileSize => "File size",
            Tag::ColorSpace => "Colour space",
            Tag::HdrInfo => "HDR info",
            Tag::ExifRating => "Star rating",
            Tag::DateTimeAuto => "Date (taken, else modified)",
            Tag::ExifDateTimeOriginal => "Date taken",
            Tag::ModifiedDateTime => "Date modified",
            Tag::AppName => "App name",
        }
    }

    /// `Name;ListCount;…` (unknown names are skipped).
    pub fn parse_list(s: &str) -> Vec<Tag> {
        s.split(';').filter_map(|k| Tag::ALL.into_iter().find(|t| t.key() == k.trim())).collect()
    }

    pub fn list_text(tags: &[Tag]) -> String {
        tags.iter().map(|t| t.key()).collect::<Vec<_>>().join(";")
    }

    /// Tick `tag` on or off in `tags`; a ticked one goes before the first later tag of [`Tag::ALL`].
    pub fn toggle(tags: &mut Vec<Tag>, tag: Tag) {
        if let Some(i) = tags.iter().position(|t| *t == tag) {
            tags.remove(i);
            return;
        }
        let rank = |t: Tag| Tag::ALL.iter().position(|a| *a == t);
        let at = tags.iter().position(|t| rank(*t) > rank(tag)).unwrap_or(tags.len());
        tags.insert(at, tag);
    }
}

/// What the title describes.
pub struct Status<'a> {
    pub path: &'a Path,
    pub index: usize,
    pub count: usize,
    /// The decoded image (`None` while loading).
    pub image: Option<&'a HdrImage>,
    pub frame: usize,
    /// Screen pixels per image pixel.
    pub zoom: Option<f32>,
    /// Shown rotated (the file itself is untouched): marked `*` as ImageGlass does.
    pub changed: bool,
}

pub const APP_NAME: &str = "hdrview";

/// The title for `s` with `tags`.
pub fn text(tags: &[Tag], s: &Status<'_>) -> String {
    let parts: Vec<String> = tags.iter().filter_map(|t| value(*t, s)).filter(|v| !v.trim().is_empty()).collect();
    if parts.is_empty() { APP_NAME.into() } else { parts.join("  ︱  ") }
}

fn value(tag: Tag, s: &Status<'_>) -> Option<String> {
    let star = if s.changed { "*" } else { "" };
    let img = s.image;
    let file = img.map(|i| &i.file);
    match tag {
        Tag::Name => Some(format!("{}{star}", s.path.file_name()?.to_string_lossy())),
        Tag::Path => Some(format!("{}{star}", s.path.display())),
        Tag::ListCount => Some(format!("{}/{} file(s)", s.index + 1, s.count)),
        Tag::FrameCount => img?.animation.as_ref().filter(|a| a.frames.len() > 1).map(|a| format!("{}/{} frame(s)", s.frame + 1, a.frames.len())),
        Tag::Zoom => s.zoom.map(|z| format!("{}%", group(z * 100.0, 2))),
        Tag::Dimension => img.map(|i| format!("{}×{}", group(i.source_width as f32, 0), group(i.source_height as f32, 0))),
        Tag::FileSize => file.map(|f| size(f.size)),
        Tag::ColorSpace => img.map(|i| i.space.to_string()),
        Tag::HdrInfo => img.and_then(hdr_info),
        Tag::ExifRating => file?.rating.filter(|r| *r > 0).map(|r| stars(r as usize)),
        Tag::DateTimeAuto => file.and_then(|f| taken(f).or_else(|| modified(f))),
        Tag::ExifDateTimeOriginal => file.and_then(taken),
        Tag::ModifiedDateTime => file.and_then(modified),
        Tag::AppName => Some(APP_NAME.into()),
    }
}

fn hdr_info(i: &HdrImage) -> Option<String> {
    Some(match i.kind {
        HdrKind::Pq => "HDR PQ".into(),
        HdrKind::Hlg => "HDR HLG".into(),
        HdrKind::GainMap { alternate } => format!("HDR Gain Map, up to {alternate:.1}×"),
        HdrKind::Linear => "HDR scRGB".into(),
        HdrKind::Raw => "HDR RAW".into(),
        HdrKind::Sdr if !i.space.is_empty() && i.space != "sRGB" => "Wide Gamut".into(),
        HdrKind::Sdr => return None,
    })
}

/// `n` with `decimals`, its whole part grouped by thousands (`1,234.50`).
fn group(n: f32, decimals: usize) -> String {
    let s = format!("{n:.decimals$}");
    let (whole, frac) = s.split_once('.').map_or((s.as_str(), None), |(w, f)| (w, Some(f)));
    let mut out = String::new();
    for (i, c) in whole.chars().enumerate() {
        if i > 0 && (whole.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    if let Some(f) = frac {
        out.push('.');
        out.push_str(f);
    }
    out
}

/// ImageGlass's `FormatSize`: divided by 1024 while larger, rounded to 2 decimals (`22.81 MB`).
fn size(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["bytes", "KB", "MB", "GB", "TB", "PB"];
    let mut v = bytes as f64;
    let mut i = 0;
    while v > 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    let n = format!("{:.2}", (v * 100.0).round() / 100.0);
    format!("{} {}", n.trim_end_matches('0').trim_end_matches('.'), UNITS[i])
}

/// ImageGlass's star text: one ⭐ per star, the rest as ` ✰`.
fn stars(n: usize) -> String {
    let n = n.min(5);
    "⭐".repeat(n) + &" ✰".repeat(5 - n)
}

fn taken(f: &crate::decode::FileMeta) -> Option<String> {
    let t = f.taken?;
    Some(format!("{:04}/{:02}/{:02} {:02}:{:02}:{:02} (o)", t.year, t.month, t.day, t.hour, t.minute, t.second))
}

fn modified(f: &crate::decode::FileMeta) -> Option<String> {
    let (y, mo, d, h, mi, s) = local_time(f.modified?)?;
    Some(format!("{y:04}/{mo:02}/{d:02} {h:02}:{mi:02}:{s:02} (m)"))
}

/// Year, month, day, hour, minute, second in the local time zone.
#[cfg(unix)]
fn local_time(t: SystemTime) -> Option<(i32, u32, u32, u32, u32, u32)> {
    let secs = t.duration_since(SystemTime::UNIX_EPOCH).ok()?.as_secs() as libc::time_t;
    // SAFETY: localtime_r only writes the `tm` it is given.
    let tm = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&secs, &mut tm).is_null() {
            return None;
        }
        tm
    };
    Some((tm.tm_year + 1900, tm.tm_mon as u32 + 1, tm.tm_mday as u32, tm.tm_hour as u32, tm.tm_min as u32, tm.tm_sec as u32))
}

/// (UTC where the local zone isn't known.)
#[cfg(not(unix))]
fn local_time(t: SystemTime) -> Option<(i32, u32, u32, u32, u32, u32)> {
    let secs = t.duration_since(SystemTime::UNIX_EPOCH).ok()?.as_secs() as i64;
    let (days, rem) = (secs.div_euclid(86400), secs.rem_euclid(86400));
    // civil-from-days (Howard Hinnant)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = (yoe + era * 400 + i64::from(m <= 2)) as i32;
    Some((y, m, d, (rem / 3600) as u32, (rem / 60 % 60) as u32, (rem % 60) as u32))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_like_imageglass() {
        assert_eq!(size(512), "512 bytes");
        assert_eq!(size(23_915_008), "22.81 MB");
        assert_eq!(size(2048), "2 KB");
        assert_eq!(group(6000.0, 0), "6,000");
        assert_eq!(group(1234.5, 2), "1,234.50");
        assert_eq!(group(25.0, 2), "25.00");
        assert_eq!(stars(3), "⭐⭐⭐ ✰ ✰");
    }

    #[test]
    fn tags_round_trip_and_toggle_in_order() {
        let mut t = Tag::DEFAULT.to_vec();
        assert_eq!(Tag::parse_list(&Tag::list_text(&t)), t);
        assert_eq!(Tag::parse_list("Name; Bogus ;AppName"), vec![Tag::Name, Tag::AppName]);
        Tag::toggle(&mut t, Tag::Path);
        assert_eq!(t[1], Tag::Path);
        Tag::toggle(&mut t, Tag::Path);
        assert_eq!(t, Tag::DEFAULT.to_vec());
        Tag::toggle(&mut t, Tag::AppName);
        Tag::toggle(&mut t, Tag::AppName);
        assert_eq!(t.last(), Some(&Tag::AppName));
    }
}
