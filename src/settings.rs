//! The viewer's settings, kept between runs in `$XDG_CONFIG_HOME/hdrview/settings.conf`
//! (`~/.config/…`): one `key = value` per line; unknown keys and bad values are ignored.

use std::path::PathBuf;

use crate::decode::RawLook;
use crate::title::Tag;

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    /// Headroom the user set (`None`: follow the display).
    pub manual_headroom: Option<f32>,
    pub raw_hdr: bool,
    pub raw_look: RawLook,
    /// Show a RAW's embedded preview while it develops.
    pub raw_preview_first: bool,
    pub show_info: bool,
    pub show_menu: bool,
    pub show_toolbar: bool,
    pub show_gallery: bool,
    /// Gallery thumbnails' size, points.
    pub thumb_size: f32,
    /// File names under the gallery's thumbnails.
    pub thumb_names: bool,
    /// What the window title shows, in order.
    pub title_tags: Vec<Tag>,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings {
            manual_headroom: None,
            raw_hdr: false,
            raw_look: RawLook::default(),
            raw_preview_first: true,
            show_info: false,
            show_menu: true,
            show_toolbar: true,
            show_gallery: true,
            thumb_size: 70.0,
            thumb_names: true,
            title_tags: Tag::DEFAULT.to_vec(),
        }
    }
}

impl Settings {
    fn path() -> Option<PathBuf> {
        if cfg!(test) {
            return None; // tests run the app: the user's own settings stay out of it
        }
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
        Some(base.join("hdrview").join("settings.conf"))
    }

    /// The saved settings (defaults for anything missing).
    pub fn load() -> Settings {
        Settings::path().and_then(|p| std::fs::read_to_string(p).ok()).map_or_else(Settings::default, |s| Settings::parse(&s))
    }

    pub fn save(&self) {
        let Some(path) = Settings::path() else { return };
        let write = || -> std::io::Result<()> {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            // write then rename: a crash never leaves a half-written file
            let tmp = path.with_extension("conf.tmp");
            std::fs::write(&tmp, self.to_text())?;
            std::fs::rename(&tmp, &path)
        };
        if let Err(e) = write() {
            log::warn!("can't save settings to {}: {e}", path.display());
        }
    }

    fn to_text(&self) -> String {
        let l = &self.raw_look;
        let headroom = self.manual_headroom.map_or("auto".to_string(), |h| h.to_string());
        format!(
            "# hdrview settings (written by the app)\n\
             headroom = {headroom}\n\
             raw_hdr = {}\n\
             raw_exposure = {}\n\
             raw_contrast = {}\n\
             raw_saturation = {}\n\
             raw_profile = {}\n\
             raw_rebuild_highlights = {}\n\
             raw_match_imageglass = {}\n\
             raw_cap_highlights = {}\n\
             raw_preview_first = {}\n\
             show_info = {}\n\
             show_menu = {}\n\
             show_toolbar = {}\n\
             show_gallery = {}\n\
             thumbnail_size = {}\n\
             thumbnail_names = {}\n\
             title_info = {}\n",
            self.raw_hdr,
            l.exposure,
            l.contrast,
            l.saturation,
            l.profile,
            l.rebuild_highlights,
            l.match_imageglass,
            l.cap_highlights,
            self.raw_preview_first,
            self.show_info,
            self.show_menu,
            self.show_toolbar,
            self.show_gallery,
            self.thumb_size,
            self.thumb_names,
            Tag::list_text(&self.title_tags),
        )
    }

    fn parse(text: &str) -> Settings {
        let mut s = Settings::default();
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else { continue };
            let (key, value) = (key.trim(), value.trim());
            let num = |range: std::ops::RangeInclusive<f32>| value.parse::<f32>().ok().filter(|v| range.contains(v));
            let flag = value.parse::<bool>().ok();
            match key {
                "headroom" => s.manual_headroom = if value == "auto" { None } else { num(1.0..=100.0).or(s.manual_headroom) },
                "raw_hdr" => s.raw_hdr = flag.unwrap_or(s.raw_hdr),
                "raw_exposure" => s.raw_look.exposure = num(-2.0..=3.0).unwrap_or(s.raw_look.exposure),
                "raw_contrast" => s.raw_look.contrast = num(0.0..=1.0).unwrap_or(s.raw_look.contrast),
                "raw_saturation" => s.raw_look.saturation = num(0.5..=2.0).unwrap_or(s.raw_look.saturation),
                "raw_profile" => s.raw_look.profile = flag.unwrap_or(s.raw_look.profile),
                "raw_rebuild_highlights" => s.raw_look.rebuild_highlights = flag.unwrap_or(s.raw_look.rebuild_highlights),
                "raw_match_imageglass" => s.raw_look.match_imageglass = flag.unwrap_or(s.raw_look.match_imageglass),
                "raw_cap_highlights" => s.raw_look.cap_highlights = flag.unwrap_or(s.raw_look.cap_highlights),
                "raw_preview_first" => s.raw_preview_first = flag.unwrap_or(s.raw_preview_first),
                "show_info" => s.show_info = flag.unwrap_or(s.show_info),
                "show_menu" => s.show_menu = flag.unwrap_or(s.show_menu),
                "show_toolbar" => s.show_toolbar = flag.unwrap_or(s.show_toolbar),
                "show_gallery" => s.show_gallery = flag.unwrap_or(s.show_gallery),
                "thumbnail_size" => s.thumb_size = num(32.0..=256.0).unwrap_or(s.thumb_size),
                "thumbnail_names" => s.thumb_names = flag.unwrap_or(s.thumb_names),
                "title_info" => s.title_tags = Tag::parse_list(value),
                _ => {}
            }
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        let s = Settings {
            manual_headroom: Some(3.25),
            raw_hdr: true,
            raw_look: RawLook { exposure: -0.5, contrast: 0.3, saturation: 1.4, profile: false, rebuild_highlights: false, match_imageglass: true, cap_highlights: true },
            raw_preview_first: false,
            show_info: true,
            show_menu: false,
            show_toolbar: false,
            show_gallery: true,
            thumb_size: 96.0,
            thumb_names: false,
            title_tags: vec![Tag::Path, Tag::Zoom, Tag::AppName],
        };
        assert_eq!(Settings::parse(&s.to_text()), s);
        assert_eq!(Settings::parse(&Settings::default().to_text()), Settings::default());
    }

    #[test]
    fn ignores_junk() {
        let s = Settings::parse("raw_hdr = yes\nheadroom = 900\nraw_contrast = 0.4\nnonsense\nwhat = 1\n");
        assert!(!s.raw_hdr);
        assert_eq!(s.manual_headroom, None);
        assert_eq!(s.raw_look.contrast, 0.4);
    }
}
