//! The viewer's settings, kept between runs in `$XDG_CONFIG_HOME/hdrview/settings.conf`
//! (`~/.config/…`): one `key = value` per line; unknown keys and bad values are ignored.

use std::path::PathBuf;

use crate::convert::Format;
use crate::decode::{RawLook, RawMode};
use crate::keys::Keymap;
use crate::title::Tag;

/// An enum of choices, each with its name in the settings file and its label.
macro_rules! choices {
    ($(#[$meta:meta])* $name:ident { $($(#[$vmeta:meta])* $variant:ident = $key:literal, $label:literal;)+ }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum $name { $($(#[$vmeta])* $variant),+ }

        impl $name {
            pub const ALL: &'static [$name] = &[$($name::$variant),+];

            pub fn key(self) -> &'static str {
                match self { $($name::$variant => $key),+ }
            }

            pub fn label(self) -> &'static str {
                match self { $($name::$variant => $label),+ }
            }

            pub fn from_key(key: &str) -> Option<$name> {
                $name::ALL.iter().copied().find(|v| v.key() == key)
            }
        }
    };
}
pub(crate) use choices;

choices! {
    /// What the mouse wheel does over the photo.
    Wheel { Zoom = "zoom", "Zoom"; Browse = "browse", "Change photo"; }
}

choices! {
    /// What is around the photo.
    Background { Black = "black", "Black"; DarkGrey = "dark_grey", "Dark grey"; }
}

choices! {
    /// How a photo is enlarged.
    Enlarge {
        /// Smooth up to 2×, then pixels.
        Auto = "auto", "Automatic";
        Pixels = "pixels", "Pixels";
        Bilinear = "bilinear", "Bilinear";
        Bicubic = "bicubic", "Bicubic";
        Lanczos = "lanczos", "Lanczos";
    }
}

choices! {
    /// How a photo is shrunk.
    Shrink { Bilinear = "bilinear", "Bilinear"; Bicubic = "bicubic", "Bicubic"; Lanczos = "lanczos", "Lanczos"; }
}

/// The converter's choices that are kept. (Not the folder, nor whether to keep the location:
/// that is asked for each time.)
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ConvertSettings {
    pub format: Format,
    pub quality: u8,
    pub keep_hdr: bool,
    /// Shrink what is larger to `side`.
    pub resize: bool,
    /// The longest side, pixels.
    pub side: u32,
    /// Keep the photo's details (camera, date, …).
    pub details: bool,
}

impl Default for ConvertSettings {
    fn default() -> ConvertSettings {
        ConvertSettings { format: Format::Jpeg, quality: 90, keep_hdr: true, resize: false, side: 2048, details: true }
    }
}

impl ConvertSettings {
    /// Take in the setting `what`, unless its value is bad.
    fn parse(&mut self, what: &str, value: &str) {
        let flag = value.parse::<bool>().ok();
        match what {
            "format" => self.format = Format::from_key(value).unwrap_or(self.format),
            "quality" => self.quality = value.parse().ok().filter(|v| (1..=100).contains(v)).unwrap_or(self.quality),
            "keep_hdr" => self.keep_hdr = flag.unwrap_or(self.keep_hdr),
            "resize" => self.resize = flag.unwrap_or(self.resize),
            "side" => self.side = value.parse().ok().filter(|v| (16..=65535).contains(v)).unwrap_or(self.side),
            "details" => self.details = flag.unwrap_or(self.details),
            _ => {}
        }
    }
}

/// The image cache's sizes, MB.
pub const CACHE_MB: [u32; 3] = [256, 512, 1024];

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    /// Headroom the user set (`None`: follow the display).
    pub manual_headroom: Option<f32>,
    pub raw_hdr: bool,
    pub raw_look: RawLook,
    /// With `raw_hdr` off: develop RAWs in SDR (else: the camera's embedded preview).
    pub raw_develop_sdr: bool,
    /// Show a RAW's embedded preview while it develops.
    pub raw_preview_first: bool,
    /// Seconds each photo is shown for.
    pub slideshow_seconds: f32,
    /// From a folder's last photo on to its first, and back.
    pub loop_folder: bool,
    /// Keep the zoom and position from photo to photo.
    pub keep_zoom: bool,
    pub background: Background,
    pub start_maximized: bool,
    /// Decode neighbours ahead and keep visited images.
    pub load_ahead: bool,
    /// The image cache's size, MB: one of [`CACHE_MB`].
    pub cache_mb: u32,
    pub enlarge: Enlarge,
    pub shrink: Shrink,
    pub wheel: Wheel,
    /// Esc quits when there is nothing to leave.
    pub esc_quits: bool,
    pub convert: ConvertSettings,
    /// How Quick Convert does it.
    pub quick: ConvertSettings,
    /// Quick Convert keeps where photos were taken (with their details).
    pub quick_location: bool,
    pub keys: Keymap,
    /// In the menu bar: the file's name and position, what the photo is, and what the display shows.
    pub show_file_status: bool,
    pub show_photo_status: bool,
    pub show_display_status: bool,
    /// In the info panel: where the photo was taken.
    pub show_location: bool,
    /// That a RAW is being developed (that it failed is always told).
    pub show_raw_progress: bool,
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
            raw_develop_sdr: true,
            raw_preview_first: true,
            slideshow_seconds: 4.0,
            loop_folder: true,
            keep_zoom: false,
            background: Background::Black,
            start_maximized: true,
            load_ahead: true,
            cache_mb: CACHE_MB[0],
            enlarge: Enlarge::Auto,
            shrink: Shrink::Bilinear,
            wheel: Wheel::Zoom,
            esc_quits: true,
            convert: ConvertSettings::default(),
            quick: ConvertSettings { keep_hdr: false, ..ConvertSettings::default() },
            quick_location: false,
            keys: Keymap::default(),
            show_file_status: true,
            show_photo_status: true,
            show_display_status: true,
            show_location: true,
            show_raw_progress: true,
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
    /// How to show camera RAWs.
    pub fn raw_mode(&self) -> RawMode {
        RawMode::new(self.raw_hdr, self.raw_develop_sdr, self.raw_look)
    }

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
        let mut out = String::from("# hdrview settings (written by the app)\n");
        let mut line = |key: &str, value: &dyn std::fmt::Display| out += &format!("{key} = {value}\n");
        match &self.manual_headroom {
            Some(h) => line("headroom", h),
            None => line("headroom", &"auto"),
        }
        line("raw_hdr", &self.raw_hdr);
        line("raw_develop_sdr", &self.raw_develop_sdr);
        line("raw_exposure", &l.exposure);
        line("raw_contrast", &l.contrast);
        line("raw_saturation", &l.saturation);
        line("raw_profile", &l.profile);
        line("raw_rebuild_highlights", &l.rebuild_highlights);
        line("raw_default_look", &l.default_look);
        line("raw_cap_highlights", &l.cap_highlights);
        line("raw_preview_first", &self.raw_preview_first);
        line("slideshow_seconds", &self.slideshow_seconds);
        line("loop_folder", &self.loop_folder);
        line("keep_zoom", &self.keep_zoom);
        line("background", &self.background.key());
        line("start_maximized", &self.start_maximized);
        line("load_ahead", &self.load_ahead);
        line("cache_mb", &self.cache_mb);
        line("enlarge_filter", &self.enlarge.key());
        line("shrink_filter", &self.shrink.key());
        line("mouse_wheel", &self.wheel.key());
        line("esc_quits", &self.esc_quits);
        line("headroom_keys", &self.keys.headroom);
        for (name, c) in [("convert", &self.convert), ("quick_convert", &self.quick)] {
            line(&format!("{name}_format"), &c.format.key());
            line(&format!("{name}_quality"), &c.quality);
            line(&format!("{name}_keep_hdr"), &c.keep_hdr);
            line(&format!("{name}_resize"), &c.resize);
            line(&format!("{name}_side"), &c.side);
            line(&format!("{name}_details"), &c.details);
        }
        line("quick_convert_location", &self.quick_location);
        line("show_file_status", &self.show_file_status);
        line("show_photo_status", &self.show_photo_status);
        line("show_display_status", &self.show_display_status);
        line("show_location", &self.show_location);
        line("show_raw_progress", &self.show_raw_progress);
        line("show_info", &self.show_info);
        line("show_menu", &self.show_menu);
        line("show_toolbar", &self.show_toolbar);
        line("show_gallery", &self.show_gallery);
        line("thumbnail_size", &self.thumb_size);
        line("thumbnail_names", &self.thumb_names);
        line("title_info", &Tag::list_text(&self.title_tags));
        out + &self.keys.save()
    }

    fn parse(text: &str) -> Settings {
        let mut s = Settings::default();
        // (the look's name before it was `raw_default_look`)
        let mut old_look = None;
        let mut new_look = None;
        let mut keys = Vec::new();
        let mut headroom_keys = false;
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
                "raw_match_imageglass" => old_look = flag,
                "raw_default_look" => new_look = flag,
                "raw_develop_sdr" => s.raw_develop_sdr = flag.unwrap_or(s.raw_develop_sdr),
                "slideshow_seconds" => s.slideshow_seconds = num(1.0..=60.0).unwrap_or(s.slideshow_seconds),
                "loop_folder" => s.loop_folder = flag.unwrap_or(s.loop_folder),
                "keep_zoom" => s.keep_zoom = flag.unwrap_or(s.keep_zoom),
                "background" => s.background = Background::from_key(value).unwrap_or(s.background),
                "start_maximized" => s.start_maximized = flag.unwrap_or(s.start_maximized),
                "load_ahead" => s.load_ahead = flag.unwrap_or(s.load_ahead),
                "cache_mb" => s.cache_mb = value.parse().ok().filter(|v| CACHE_MB.contains(v)).unwrap_or(s.cache_mb),
                "enlarge_filter" => s.enlarge = Enlarge::from_key(value).unwrap_or(s.enlarge),
                "shrink_filter" => s.shrink = Shrink::from_key(value).unwrap_or(s.shrink),
                "mouse_wheel" => s.wheel = Wheel::from_key(value).unwrap_or(s.wheel),
                "esc_quits" => s.esc_quits = flag.unwrap_or(s.esc_quits),
                "quick_convert_location" => s.quick_location = flag.unwrap_or(s.quick_location),
                "show_file_status" => s.show_file_status = flag.unwrap_or(s.show_file_status),
                "show_photo_status" => s.show_photo_status = flag.unwrap_or(s.show_photo_status),
                "show_display_status" => s.show_display_status = flag.unwrap_or(s.show_display_status),
                "show_location" => s.show_location = flag.unwrap_or(s.show_location),
                "show_raw_progress" => s.show_raw_progress = flag.unwrap_or(s.show_raw_progress),
                "headroom_keys" => headroom_keys = flag.unwrap_or(false),
                "raw_cap_highlights" => s.raw_look.cap_highlights = flag.unwrap_or(s.raw_look.cap_highlights),
                "raw_preview_first" => s.raw_preview_first = flag.unwrap_or(s.raw_preview_first),
                "show_info" => s.show_info = flag.unwrap_or(s.show_info),
                "show_menu" => s.show_menu = flag.unwrap_or(s.show_menu),
                "show_toolbar" => s.show_toolbar = flag.unwrap_or(s.show_toolbar),
                "show_gallery" => s.show_gallery = flag.unwrap_or(s.show_gallery),
                "thumbnail_size" => s.thumb_size = num(32.0..=256.0).unwrap_or(s.thumb_size),
                "thumbnail_names" => s.thumb_names = flag.unwrap_or(s.thumb_names),
                "title_info" => s.title_tags = Tag::parse_list(value),
                _ => {
                    if let Some(action) = key.strip_prefix("key.") {
                        keys.push((action.to_string(), value.to_string()));
                    } else if let Some(what) = key.strip_prefix("quick_convert_") {
                        s.quick.parse(what, value);
                    } else if let Some(what) = key.strip_prefix("convert_") {
                        s.convert.parse(what, value);
                    }
                }
            }
        }
        s.raw_look.default_look = new_look.or(old_look).unwrap_or(s.raw_look.default_look);
        s.keys = Keymap::load(&keys, headroom_keys);
        s
    }
}

/// What the environment sets for this run only.
#[derive(Clone, Copy, Debug, Default)]
pub struct Overrides {
    headroom: Option<f32>,
    raw_hdr: Option<bool>,
    load_ahead: Option<bool>,
}

impl Overrides {
    pub fn from_env() -> Overrides {
        if cfg!(test) {
            return Overrides::default();
        }
        let var = |name: &str| std::env::var(name).ok();
        Overrides {
            headroom: var("HDRVIEW_HEADROOM").and_then(|v| v.parse().ok()).filter(|h| *h >= 1.0),
            raw_hdr: var("HDRVIEW_RAW_HDR").map(|v| v == "1"),
            load_ahead: var("HDRVIEW_LOAD_AHEAD").map(|v| v != "0"),
        }
    }

    pub fn apply(&self, s: &mut Settings) {
        s.manual_headroom = self.headroom.or(s.manual_headroom);
        s.raw_hdr = self.raw_hdr.unwrap_or(s.raw_hdr);
        s.load_ahead = self.load_ahead.unwrap_or(s.load_ahead);
    }

    /// `now` as it is to be saved: what is still as the environment set it stays as `saved`.
    pub fn without(&self, now: &Settings, saved: &Settings) -> Settings {
        let mut s = now.clone();
        if self.headroom.is_some() && self.headroom == now.manual_headroom {
            s.manual_headroom = saved.manual_headroom;
        }
        if self.raw_hdr == Some(now.raw_hdr) {
            s.raw_hdr = saved.raw_hdr;
        }
        if self.load_ahead == Some(now.load_ahead) {
            s.load_ahead = saved.load_ahead;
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
            raw_look: RawLook { exposure: -0.5, contrast: 0.3, saturation: 1.4, profile: false, rebuild_highlights: false, default_look: false, cap_highlights: true },
            raw_develop_sdr: false,
            raw_preview_first: false,
            slideshow_seconds: 7.5,
            loop_folder: false,
            keep_zoom: true,
            background: Background::DarkGrey,
            start_maximized: false,
            load_ahead: false,
            cache_mb: 1024,
            enlarge: Enlarge::Lanczos,
            shrink: Shrink::Bicubic,
            wheel: Wheel::Browse,
            esc_quits: false,
            convert: ConvertSettings { format: Format::Jxl, quality: 75, keep_hdr: false, resize: true, side: 1000, details: false },
            quick: ConvertSettings { format: Format::WebP, quality: 60, keep_hdr: true, resize: true, side: 1500, details: false },
            quick_location: true,
            show_file_status: false,
            show_photo_status: false,
            show_display_status: false,
            show_location: false,
            show_raw_progress: false,
            keys: Keymap::load(&[("Next".into(), "Ctrl+N, Right".into()), ("Quit".into(), String::new())], true),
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
        let d = Settings::parse("convert_format = png\nquick_convert_quality = 0\nquick_convert_location = maybe\nshow_location = 1");
        assert_eq!(d, Settings { convert: ConvertSettings { format: Format::Png, ..Default::default() }, ..Default::default() });
        let q = d.quick;
        assert!(q.format == Format::Jpeg && q.quality == 90 && !q.keep_hdr && !q.resize && q.details && !d.quick_location && d.show_location);
    }

    #[test]
    fn ignores_junk() {
        let s = Settings::parse("raw_hdr = yes\nheadroom = 900\nraw_contrast = 0.4\nnonsense\nwhat = 1\n");
        assert!(!s.raw_hdr);
        assert_eq!(s.manual_headroom, None);
        assert_eq!(s.raw_look.contrast, 0.4);
        let s = Settings::parse("cache_mb = 300\nslideshow_seconds = 0\nbackground = pink\nshrink_filter = auto\nmouse_wheel =\nconvert_quality = 0\nconvert_side = 3\nconvert_format = avif\nkey.Next = Nope\n");
        assert_eq!(s, Settings::default());
    }

    #[test]
    fn new_users_get_automatic_headroom_and_the_default_look() {
        let s = Settings::parse("");
        assert_eq!(s.manual_headroom, None);
        assert!(!s.keys.headroom);
        assert_eq!(s.raw_mode(), RawMode::Sdr(RawLook::DEFAULT));
    }

    #[test]
    fn saved_looks_carry_over() {
        let look = |text: &str| Settings::parse(text).raw_look.default_look;
        assert!(look("raw_match_imageglass = true\n"));
        assert!(!look("raw_match_imageglass = false\n"));
        // the new name wins, wherever it is
        assert!(!look("raw_default_look = false\nraw_match_imageglass = true\n"));
        assert!(look("raw_match_imageglass = false\nraw_default_look = true\n"));
        assert_eq!(Settings::parse("headroom = 4\n").manual_headroom, Some(4.0));
    }

    #[test]
    fn the_environment_is_not_saved() {
        let saved = Settings { manual_headroom: Some(2.0), ..Default::default() };
        let env = Overrides { headroom: Some(4.0), raw_hdr: Some(true), load_ahead: Some(false) };
        let mut now = saved.clone();
        env.apply(&mut now);
        assert_eq!((now.manual_headroom, now.raw_hdr, now.load_ahead), (Some(4.0), true, false));
        assert_eq!(env.without(&now, &saved), saved);
        // but a change made in the app is
        now.manual_headroom = None;
        assert_eq!(env.without(&now, &saved).manual_headroom, None);
    }
}
