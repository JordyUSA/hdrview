//! What is known of how a photo was taken, as lines of text for the info panel.

use lightcraft_codecs::Format;
use lightcraft_meta::{Gps, Metadata};

/// The longest text shown from a file, characters.
const MAX_TEXT: usize = 80;

/// The photo `bytes`' metadata.
pub fn read(bytes: &[u8]) -> Metadata {
    let mut m = lightcraft_meta::extract(bytes);
    // (some RAWs keep theirs where only their reader looks)
    if matches!(lightcraft_codecs::sniff(bytes), Some(Format::RawTiffLike | Format::RawOther))
        && let Ok(raw) = lightcraft_raw::probe_info(bytes)
    {
        m.fill_missing(&raw.metadata);
    }
    m
}

/// Only what is known, ready to be shown.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Details {
    /// Each with its name.
    pub lines: Vec<(&'static str, String)>,
    pub location: Option<String>,
}

impl Details {
    pub fn new(m: &Metadata) -> Details {
        let lines = [("Camera", camera(m)), ("Lens", text(&m.lens_model)), ("Exposure", exposure(m)), ("Focal", focal(m)), ("Taken", taken(m))];
        Details { lines: lines.into_iter().filter_map(|(name, text)| Some((name, text?))).collect(), location: location(m) }
    }
}

/// A file's text on one line, with nothing that can move or hide what is around it.
fn text(s: &Option<String>) -> Option<String> {
    let hidden = |c: char| matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}');
    let clean: String = s.as_ref()?.chars().filter(|c| !hidden(*c)).map(|c| if c.is_control() { ' ' } else { c }).take(4 * MAX_TEXT).collect();
    let mut out = clean.split_whitespace().collect::<Vec<_>>().join(" ");
    if let Some((end, _)) = out.char_indices().nth(MAX_TEXT) {
        out.truncate(end);
        out.push('…');
    }
    (!out.is_empty()).then_some(out)
}

/// A positive number that makes sense.
fn positive(v: Option<f64>) -> Option<f64> {
    v.filter(|v| v.is_finite() && *v > 0.0 && *v < 1e6)
}

/// With one decimal, unless that is 0.
fn short(v: f64) -> String {
    let s = format!("{v:.1}");
    s.strip_suffix(".0").map_or(s.clone(), str::to_string)
}

fn camera(m: &Metadata) -> Option<String> {
    match (text(&m.make), text(&m.model)) {
        (Some(make), Some(model)) => {
            // ("NIKON CORPORATION" "NIKON Z 6")
            let brand = make.split(' ').next().unwrap_or_default().to_lowercase();
            Some(if model.to_lowercase().starts_with(&brand) { model } else { format!("{make} {model}") })
        }
        (make, model) => model.or(make),
    }
}

fn exposure(m: &Metadata) -> Option<String> {
    let time = positive(m.exposure_time).map(|t| match t {
        t if t >= 0.3 => format!("{} s", short(t)),
        t => format!("1/{:.0} s", 1.0 / t),
    });
    let f = positive(m.f_number).map(|f| format!("f/{}", short(f)));
    let iso = m.iso.filter(|iso| *iso > 0).map(|iso| format!("ISO {iso}"));
    let bias = m.exposure_bias.filter(|b| b.is_finite() && (0.05..=20.0).contains(&b.abs()));
    let bias = bias.map(|b| format!("{}{} EV", if b < 0.0 { "−" } else { "+" }, short(b.abs())));
    let flash = m.flash.filter(|f| f.fired).map(|_| "Flash".to_string());
    let all: Vec<String> = [time, f, iso, bias, flash].into_iter().flatten().collect();
    (!all.is_empty()).then(|| all.join("  "))
}

fn focal(m: &Metadata) -> Option<String> {
    let (real, full) = (positive(m.focal_length), positive(m.focal_length_35mm));
    match (real, full) {
        (Some(r), Some(f)) if (r - f).abs() >= 1.0 => Some(format!("{} mm ({} mm in 35 mm)", short(r), short(f))),
        (Some(r), _) => Some(format!("{} mm", short(r))),
        (None, f) => f.map(|f| format!("{} mm in 35 mm", short(f))),
    }
}

fn taken(m: &Metadata) -> Option<String> {
    let t = m.capture_time.filter(|t| t.year > 0 && t.month > 0 && t.day > 0)?;
    Some(format!("{:04}/{:02}/{:02} {:02}:{:02}:{:02}", t.year, t.month, t.day, t.hour, t.minute, t.second))
}

fn location(m: &Metadata) -> Option<String> {
    let names: Vec<String> = [&m.sublocation, &m.city, &m.state, &m.country].into_iter().filter_map(text).collect();
    let place = m.gps.as_ref().and_then(coordinates);
    match (names.is_empty(), place) {
        (true, place) => place,
        (false, None) => Some(names.join(", ")),
        (false, Some(place)) => Some(format!("{} ({place})", names.join(", "))),
    }
}

/// (Cameras without a fix may write 0, 0.)
fn coordinates(g: &Gps) -> Option<String> {
    let (lat, lon) = (g.latitude, g.longitude);
    let good = (-90.0..=90.0).contains(&lat) && (-180.0..=180.0).contains(&lon) && (lat, lon) != (0.0, 0.0);
    let side = |v: f64, plus, minus| format!("{:.5}° {}", v.abs(), if v < 0.0 { minus } else { plus });
    good.then(|| format!("{}, {}", side(lat, "N", "S"), side(lon, "E", "W")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use lightcraft_meta::{DateTime, Flash};

    fn line(m: &Metadata, name: &str) -> Option<String> {
        Details::new(m).lines.into_iter().find(|(n, _)| *n == name).map(|(_, text)| text)
    }

    #[test]
    fn shows_what_is_known_in_order() {
        let m = Metadata {
            make: Some("NIKON CORPORATION".into()),
            model: Some("NIKON Z 6".into()),
            lens_model: Some("NIKKOR Z 24-70mm f/4 S".into()),
            exposure_time: Some(1.0 / 250.0),
            f_number: Some(8.0),
            iso: Some(100),
            exposure_bias: Some(-2.0 / 3.0),
            flash: Some(Flash { fired: true, raw: 1 }),
            focal_length: Some(35.0),
            focal_length_35mm: Some(35.0),
            capture_time: Some(DateTime { year: 2026, month: 5, day: 14, hour: 18, minute: 22, second: 7, millis: 0, offset_minutes: None }),
            city: Some("Paris".into()),
            country: Some("France".into()),
            gps: Some(Gps { latitude: 48.85837, longitude: -2.29448, altitude: None }),
            ..Default::default()
        };
        let d = Details::new(&m);
        let lines: Vec<String> = d.lines.iter().map(|(n, t)| format!("{n}: {t}")).collect();
        assert_eq!(
            lines,
            [
                "Camera: NIKON Z 6",
                "Lens: NIKKOR Z 24-70mm f/4 S",
                "Exposure: 1/250 s  f/8  ISO 100  −0.7 EV  Flash",
                "Focal: 35 mm",
                "Taken: 2026/05/14 18:22:07"
            ]
        );
        assert_eq!(d.location.as_deref(), Some("Paris, France (48.85837° N, 2.29448° W)"));
        assert_eq!(Details::new(&Metadata::default()), Details::default());
    }

    #[test]
    fn numbers_read_well_or_are_left_out() {
        let time = |t| line(&Metadata { exposure_time: Some(t), ..Default::default() }, "Exposure");
        assert_eq!(time(0.5).as_deref(), Some("0.5 s"));
        assert_eq!(time(30.0).as_deref(), Some("30 s"));
        assert_eq!(time(1.0 / 8000.0).as_deref(), Some("1/8000 s"));
        for bad in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            assert_eq!(time(bad), None);
            let m = Metadata { f_number: Some(bad), focal_length: Some(bad), exposure_bias: Some(if bad < 0.0 { f64::NAN } else { bad }), iso: Some(0), ..Default::default() };
            assert_eq!(Details::new(&m), Details::default());
        }
        let m = Metadata { focal_length: Some(4.25), focal_length_35mm: Some(26.0), f_number: Some(1.8), ..Default::default() };
        assert_eq!(line(&m, "Focal").as_deref(), Some("4.2 mm (26 mm in 35 mm)"));
        assert_eq!(line(&m, "Exposure").as_deref(), Some("f/1.8"));
        for (latitude, longitude) in [(0.0, 0.0), (91.0, 1.0), (1.0, 181.0), (f64::NAN, 1.0)] {
            assert_eq!(Details::new(&Metadata { gps: Some(Gps { latitude, longitude, altitude: None }), ..Default::default() }).location, None);
        }
    }

    #[test]
    fn text_stays_on_its_line() {
        let camera = |make: Option<&str>, model: Option<&str>| line(&Metadata { make: make.map(Into::into), model: model.map(Into::into), ..Default::default() }, "Camera");
        assert_eq!(camera(Some("Panasonic"), Some("DMC-G7")).as_deref(), Some("Panasonic DMC-G7"));
        assert_eq!(camera(Some("Canon"), Some("Canon EOS R5")).as_deref(), Some("Canon EOS R5"));
        assert_eq!(camera(Some("Canon"), None).as_deref(), Some("Canon"));
        assert_eq!(camera(None, Some(" a\n\tb\0 \u{202e}c ")).as_deref(), Some("a b c"));
        assert_eq!(camera(Some("\n"), Some("\u{202e}")), None);
        let long = camera(None, Some(&"é".repeat(5000))).unwrap();
        assert!(long.chars().count() == MAX_TEXT + 1 && long.ends_with('…'));
    }
}
