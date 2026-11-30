//! Everything the viewer can do, and the keys for it: the menus, hover texts, hints and the
//! shortcuts window all show what is set here.

use std::collections::BTreeMap;

use egui::{Event, Key as K, Modifiers};

/// Everything the menus, toolbar and keyboard can do. (The names are in the settings file.)
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Action {
    Open,
    OpenFolder,
    Convert,
    Settings,
    Quit,
    Prev,
    Next,
    First,
    Last,
    Fit,
    Actual,
    ZoomIn,
    ZoomOut,
    RotateLeft,
    RotateRight,
    Fullscreen,
    Slideshow,
    PlayPause,
    Info,
    MenuBar,
    Toolbar,
    Gallery,
    HeadroomUp,
    HeadroomDown,
    HeadroomAuto,
    RawHdr,
    CapHighlights,
    Performance,
    Shortcuts,
}

impl Action {
    pub const ALL: [Action; 29] = [
        Action::Open,
        Action::OpenFolder,
        Action::Convert,
        Action::Settings,
        Action::Quit,
        Action::Prev,
        Action::Next,
        Action::First,
        Action::Last,
        Action::Fit,
        Action::Actual,
        Action::ZoomIn,
        Action::ZoomOut,
        Action::RotateLeft,
        Action::RotateRight,
        Action::Fullscreen,
        Action::Slideshow,
        Action::PlayPause,
        Action::Info,
        Action::MenuBar,
        Action::Toolbar,
        Action::Gallery,
        Action::HeadroomUp,
        Action::HeadroomDown,
        Action::HeadroomAuto,
        Action::RawHdr,
        Action::CapHighlights,
        Action::Performance,
        Action::Shortcuts,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Action::Open => "Open File…",
            Action::OpenFolder => "Open Folder…",
            Action::Convert => "Convert…",
            Action::Settings => "Settings…",
            Action::Quit => "Quit",
            Action::Prev => "Previous",
            Action::Next => "Next",
            Action::First => "First",
            Action::Last => "Last",
            Action::Fit => "Fit to Window",
            Action::Actual => "Actual Size (100 %)",
            Action::ZoomIn => "Zoom In",
            Action::ZoomOut => "Zoom Out",
            Action::RotateLeft => "Rotate Left",
            Action::RotateRight => "Rotate Right",
            Action::Fullscreen => "Full Screen",
            Action::Slideshow => "Slideshow",
            Action::PlayPause => "Play / Pause Animation",
            Action::Info => "Image Info",
            Action::MenuBar => "Menu Bar",
            Action::Toolbar => "Toolbar",
            Action::Gallery => "Gallery",
            Action::HeadroomUp => "Brighter Highlights",
            Action::HeadroomDown => "Dimmer Highlights",
            Action::HeadroomAuto => "Automatic Headroom",
            Action::RawHdr => "Develop RAWs in HDR",
            Action::CapHighlights => "Cap HDR Highlights",
            Action::Performance => "Performance Metrics",
            Action::Shortcuts => "Keyboard Shortcuts",
        }
    }

    /// The name in the settings file.
    fn name(self) -> String {
        format!("{self:?}")
    }

    /// Whether holding the key down does it again and again.
    fn repeats(self) -> bool {
        matches!(self, Action::Prev | Action::Next | Action::ZoomIn | Action::ZoomOut | Action::HeadroomUp | Action::HeadroomDown)
    }

    fn defaults(self) -> Vec<Chord> {
        let key = |key| Chord { ctrl: false, shift: false, alt: false, key };
        let ctrl = |k| Chord { ctrl: true, ..key(k) };
        let shift = |c: Chord| Chord { shift: true, ..c };
        match self {
            Action::Open => vec![ctrl(K::O)],
            Action::OpenFolder => vec![shift(ctrl(K::O))],
            Action::Convert => vec![ctrl(K::E)],
            Action::Settings => vec![ctrl(K::Comma)],
            Action::Quit => vec![key(K::Q)],
            Action::Prev => vec![key(K::ArrowLeft), key(K::Backspace), key(K::PageUp)],
            Action::Next => vec![key(K::ArrowRight), key(K::Space), key(K::PageDown)],
            Action::First => vec![key(K::Home)],
            Action::Last => vec![key(K::End)],
            Action::Fit => vec![key(K::Num0)],
            Action::Actual => vec![key(K::Num1)],
            Action::ZoomIn => vec![key(K::Plus), key(K::Equals)],
            Action::ZoomOut => vec![key(K::Minus)],
            Action::RotateLeft => vec![ctrl(K::Period)],
            Action::RotateRight => vec![ctrl(K::Slash)],
            Action::Fullscreen => vec![key(K::F), key(K::F11)],
            Action::Slideshow => vec![key(K::S)],
            Action::PlayPause => vec![key(K::P)],
            Action::Info => vec![key(K::I)],
            Action::MenuBar => vec![key(K::M)],
            Action::Toolbar => vec![key(K::T)],
            Action::Gallery => vec![key(K::G)],
            Action::HeadroomUp => vec![key(K::H)],
            Action::HeadroomDown => vec![shift(key(K::H))],
            Action::HeadroomAuto => vec![key(K::A)],
            Action::RawHdr => vec![key(K::R)],
            Action::CapHighlights => vec![key(K::C)],
            Action::Performance => vec![key(K::F8)],
            Action::Shortcuts => vec![key(K::F1)],
        }
    }
}

/// A key with its modifiers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Chord {
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
    pub key: K,
}

impl Chord {
    /// The chord for a key press, or why it can't be one.
    pub fn new(key: K, m: Modifiers) -> Result<Chord, &'static str> {
        if matches!(key, K::Escape) {
            return Err("Esc always goes back, so it can't be used");
        }
        if matches!(key, K::Tab) {
            return Err("Tab moves between controls, so it can't be used");
        }
        if matches!(key, K::Copy | K::Cut | K::Paste) || ((m.command || m.ctrl) && matches!(key, K::C | K::X | K::V)) {
            return Err("Copy, cut and paste keys can't be used");
        }
        if is_modifier(key) {
            return Err("Press another key with it");
        }
        // (those are typed with Shift already)
        let shift = m.shift && !matches!(key, K::Plus | K::Questionmark | K::Colon | K::Pipe | K::Exclamationmark | K::OpenCurlyBracket | K::CloseCurlyBracket);
        Ok(Chord { ctrl: m.command || m.ctrl, shift, alt: m.alt, key })
    }

    /// Whether it was pressed: `exact`, or with a Shift that the keyboard may need to type the key.
    fn pressed(self, key: K, m: Modifiers, exact: bool) -> bool {
        let shift = m.shift == self.shift || (!exact && m.shift && typed_with_shift(key));
        key == self.key && self.ctrl == (m.command || m.ctrl) && self.alt == m.alt && shift
    }

    /// As shown: `Ctrl+Shift+O`.
    pub fn text(self) -> String {
        let key = match self.key {
            K::Plus => "+",
            K::Minus => "−",
            K::Equals => "=",
            K::Period => ".",
            K::Comma => ",",
            K::Slash => "/",
            K::Semicolon => ";",
            K::Quote => "'",
            K::OpenBracket => "[",
            K::CloseBracket => "]",
            key => key.name(),
        };
        self.with_modifiers(key)
    }

    fn with_modifiers(self, key: &str) -> String {
        let name = |on, name| if on { name } else { "" };
        format!("{}{}{}{key}", name(self.ctrl, "Ctrl+"), name(self.alt, "Alt+"), name(self.shift, "Shift+"))
    }

    /// In the settings file: like [`Chord::text`], keys by name (`Ctrl+Period`).
    fn save(self) -> String {
        self.with_modifiers(self.key.name())
    }

    fn parse(s: &str) -> Option<Chord> {
        let mut parts: Vec<&str> = s.split('+').map(str::trim).collect();
        let key = K::from_name(parts.pop()?)?;
        let mut m = Modifiers::NONE;
        for part in parts {
            match part {
                "Ctrl" => m.ctrl = true,
                "Alt" => m.alt = true,
                "Shift" => m.shift = true,
                _ => return None,
            }
        }
        Chord::new(key, m).ok()
    }
}

fn is_modifier(key: K) -> bool {
    matches!(key, K::ShiftLeft | K::ShiftRight | K::ControlLeft | K::ControlRight | K::AltLeft | K::AltRight | K::SuperLeft | K::SuperRight)
}

/// Symbols and digits, which some keyboard layouts have on Shift.
fn typed_with_shift(key: K) -> bool {
    let name = key.name();
    name.len() == 1 && name.as_bytes()[0].is_ascii_digit()
        || matches!(
            key,
            K::Colon
                | K::Comma
                | K::Backslash
                | K::Slash
                | K::Pipe
                | K::Questionmark
                | K::Exclamationmark
                | K::OpenBracket
                | K::CloseBracket
                | K::OpenCurlyBracket
                | K::CloseCurlyBracket
                | K::Backtick
                | K::Minus
                | K::Period
                | K::Plus
                | K::Equals
                | K::Semicolon
                | K::Quote
        )
}

/// The keys of every action. A chord belongs to one action at most.
#[derive(Clone, Debug, PartialEq)]
pub struct Keymap {
    chords: BTreeMap<Action, Vec<Chord>>,
    /// Whether the keys that raise and lower the headroom work (a stray press would leave
    /// automatic).
    pub headroom: bool,
}

impl Default for Keymap {
    fn default() -> Keymap {
        Keymap { chords: Action::ALL.into_iter().map(|a| (a, a.defaults())).collect(), headroom: false }
    }
}

impl Keymap {
    /// The chords set for `a` (whether or not they are on).
    pub fn chords(&self, a: Action) -> &[Chord] {
        self.chords.get(&a).map_or(&[], Vec::as_slice)
    }

    /// Whether `a`'s chords work.
    pub fn is_on(&self, a: Action) -> bool {
        self.headroom || !matches!(a, Action::HeadroomUp | Action::HeadroomDown)
    }

    /// `a`'s main key, as shown ("" for none).
    pub fn text(&self, a: Action) -> String {
        self.chords(a).first().filter(|_| self.is_on(a)).map_or_else(String::new, |c| c.text())
    }

    /// All of `a`'s keys, as shown.
    pub fn all_text(&self, a: Action) -> String {
        if !self.is_on(a) {
            return String::new();
        }
        self.chords(a).iter().map(|c| c.text()).collect::<Vec<_>>().join("  ")
    }

    /// `label` with `a`'s key after it, if it has one.
    pub fn with_key(&self, label: &str, a: Action) -> String {
        let key = self.text(a);
        if key.is_empty() { label.to_string() } else { format!("{label}  ({key})") }
    }

    /// The action `chord` belongs to.
    pub fn owner(&self, chord: Chord) -> Option<Action> {
        Action::ALL.into_iter().find(|a| self.chords(*a).contains(&chord))
    }

    /// Give `chord` to `a` (taking it from any other action), in place of its chord `at` if any.
    pub fn assign(&mut self, a: Action, at: Option<usize>, chord: Chord) {
        let old = at.and_then(|i| self.chords(a).get(i).copied());
        if old == Some(chord) {
            return;
        }
        for c in self.chords.values_mut() {
            c.retain(|c| *c != chord);
        }
        let chords = self.chords.entry(a).or_default();
        match old.and_then(|old| chords.iter().position(|c| *c == old)) {
            Some(i) => chords[i] = chord,
            None => chords.push(chord),
        }
    }

    pub fn remove(&mut self, a: Action, at: usize) {
        if let Some(chords) = self.chords.get_mut(&a)
            && at < chords.len()
        {
            chords.remove(at);
        }
    }

    pub fn is_default(&self, a: Action) -> bool {
        self.chords(a) == a.defaults()
    }

    /// Back to `a`'s default chords, but for those other actions have now.
    pub fn reset(&mut self, a: Action) {
        let free = a.defaults().into_iter().filter(|c| self.owner(*c).is_none_or(|o| o == a)).collect();
        self.chords.insert(a, free);
    }

    /// The actions whose keys were pressed, in order.
    pub fn pressed(&self, events: &[Event]) -> Vec<Action> {
        let find = |key: K, m: Modifiers, exact: bool| {
            Action::ALL.into_iter().filter(|a| self.is_on(*a)).find(|a| self.chords(*a).iter().any(|c| c.pressed(key, m, exact)))
        };
        let mut out = Vec::new();
        for e in events {
            if let Event::Key { key, pressed: true, repeat, modifiers, .. } = e
                && let Some(a) = find(*key, *modifiers, true).or_else(|| find(*key, *modifiers, false))
                && (!*repeat || a.repeats())
            {
                out.push(a);
            }
        }
        out
    }

    /// Lines for the settings file: the actions whose chords aren't the defaults.
    pub fn save(&self) -> String {
        Action::ALL
            .into_iter()
            .filter(|a| !self.is_default(*a))
            .map(|a| format!("key.{} = {}\n", a.name(), self.chords(a).iter().map(|c| c.save()).collect::<Vec<_>>().join(", ")))
            .collect()
    }

    /// The keymap with saved `lines`: (action name, chords). Unknown actions and bad chords are
    /// ignored; a line with only bad ones keeps the defaults. A chord saved for two actions goes
    /// to the first of [`Action::ALL`], and a saved one is taken from another action's defaults.
    pub fn load(lines: &[(String, String)], headroom: bool) -> Keymap {
        let saved: BTreeMap<Action, Vec<Chord>> = lines
            .iter()
            .filter_map(|(name, value)| {
                let action = Action::ALL.into_iter().find(|a| a.name() == *name)?;
                let chords: Vec<Chord> = value.split(',').filter_map(Chord::parse).collect();
                (!chords.is_empty() || value.trim().is_empty()).then_some((action, chords))
            })
            .collect();
        let mut taken: Vec<Chord> = Vec::new();
        let mut chords = BTreeMap::new();
        let defaults = Action::ALL.into_iter().filter(|a| !saved.contains_key(a)).map(|a| (a, a.defaults()));
        for (action, wanted) in saved.iter().map(|(a, c)| (*a, c.clone())).chain(defaults) {
            let mut mine = Vec::new();
            for c in wanted {
                if !taken.contains(&c) {
                    taken.push(c);
                    mine.push(c);
                }
            }
            chords.insert(action, mine);
        }
        Keymap { chords, headroom }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(key: K, modifiers: Modifiers) -> Event {
        Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }
    }

    fn lines(keys: &Keymap) -> Vec<(String, String)> {
        keys.save().lines().map(|l| l.strip_prefix("key.").unwrap().split_once('=').map(|(k, v)| (k.trim().into(), v.trim().into())).unwrap()).collect()
    }

    #[test]
    fn every_action_is_listed_once_and_no_default_is_shared() {
        assert_eq!(Keymap::default().chords.len(), Action::ALL.len());
        let all: Vec<Chord> = Action::ALL.into_iter().flat_map(Action::defaults).collect();
        for (i, c) in all.iter().enumerate() {
            assert!(!all[..i].contains(c), "{} is used twice", c.text());
            assert_eq!(Chord::parse(&c.save()), Some(*c));
        }
        assert_eq!(Keymap::load(&[], false), Keymap::default());
        assert_eq!(Keymap::default().save(), "");
    }

    #[test]
    fn modifiers_must_match() {
        let keys = Keymap::default();
        let ctrl = Modifiers::CTRL;
        assert_eq!(keys.pressed(&[press(K::S, Modifiers::NONE)]), [Action::Slideshow]);
        assert_eq!(keys.pressed(&[press(K::S, ctrl)]), []);
        assert_eq!(keys.pressed(&[press(K::O, ctrl)]), [Action::Open]);
        assert_eq!(keys.pressed(&[press(K::O, ctrl | Modifiers::SHIFT)]), [Action::OpenFolder]);
        // symbols and digits may need Shift to type; letters don't
        assert_eq!(keys.pressed(&[press(K::Plus, Modifiers::SHIFT)]), [Action::ZoomIn]);
        assert_eq!(keys.pressed(&[press(K::Num0, Modifiers::SHIFT)]), [Action::Fit]);
        assert_eq!(keys.pressed(&[press(K::S, Modifiers::SHIFT)]), []);
        // an exact chord wins over one that allows for Shift
        let mut keys = keys;
        keys.assign(Action::Info, None, Chord { ctrl: false, shift: true, alt: false, key: K::Num0 });
        assert_eq!(keys.pressed(&[press(K::Num0, Modifiers::SHIFT)]), [Action::Info]);
    }

    #[test]
    fn only_moving_and_zooming_repeat() {
        let keys = Keymap::default();
        let held = |key| Event::Key { key, physical_key: None, pressed: true, repeat: true, modifiers: Modifiers::NONE };
        assert_eq!(keys.pressed(&[held(K::ArrowRight), held(K::Plus), held(K::F), held(K::M)]), [Action::Next, Action::ZoomIn]);
    }

    #[test]
    fn headroom_keys_are_off_until_turned_on() {
        let mut keys = Keymap::default();
        assert_eq!(keys.pressed(&[press(K::H, Modifiers::NONE), press(K::H, Modifiers::SHIFT)]), []);
        assert_eq!((keys.text(Action::HeadroomUp), keys.text(Action::HeadroomAuto)), (String::new(), "A".into()));
        keys.headroom = true;
        assert_eq!(keys.pressed(&[press(K::H, Modifiers::NONE), press(K::H, Modifiers::SHIFT)]), [Action::HeadroomUp, Action::HeadroomDown]);
    }

    #[test]
    fn chords_move_between_actions() {
        let mut keys = Keymap::default();
        let chord = |s| Chord::parse(s).unwrap();
        assert_eq!(keys.owner(chord("S")), Some(Action::Slideshow));
        keys.assign(Action::Info, None, chord("S"));
        assert_eq!((keys.text(Action::Slideshow), keys.all_text(Action::Info)), (String::new(), "I  S".into()));
        // in place of another, also when it was the action's own
        keys.assign(Action::Next, Some(0), chord("Ctrl+N"));
        assert_eq!(keys.all_text(Action::Next), "Ctrl+N  Space  PageDown");
        keys.assign(Action::Next, Some(2), chord("Ctrl+N"));
        assert_eq!(keys.all_text(Action::Next), "Space  Ctrl+N");
        keys.remove(Action::Fullscreen, 0);
        assert_eq!(keys.all_text(Action::Fullscreen), "F11");
        assert_eq!(keys.with_key("Full Screen", Action::Fullscreen), "Full Screen  (F11)");
        assert_eq!(keys.with_key("Slideshow", Action::Slideshow), "Slideshow");
        assert_eq!(Keymap::load(&lines(&keys), false), keys);
        // S is Info's now: resetting Slideshow doesn't take it back
        keys.reset(Action::Slideshow);
        assert_eq!(keys.text(Action::Slideshow), "");
        keys.reset(Action::Info);
        keys.reset(Action::Slideshow);
        assert!(keys.is_default(Action::Info) && keys.is_default(Action::Slideshow));
    }

    #[test]
    fn saved_keys_survive_mistakes() {
        let load = |l: &[(&str, &str)]| Keymap::load(&l.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect::<Vec<_>>(), false);
        let keys = load(&[("Next", "Ctrl+Shift+Period, Nonsense, Hyper+A"), ("Nothing", "A"), ("Quit", ""), ("Prev", "Escape, Ctrl+C")]);
        assert_eq!(keys.all_text(Action::Next), "Ctrl+Shift+.");
        assert_eq!(keys.text(Action::Quit), ""); // none, on purpose
        assert!(keys.is_default(Action::Prev)); // nothing usable
        // the same chord twice: the first action's, and no other's default
        let keys = load(&[("Next", "S, S"), ("Open", "S")]);
        assert_eq!((keys.all_text(Action::Open), keys.text(Action::Next), keys.text(Action::Slideshow)), ("S".into(), String::new(), String::new()));
        assert_eq!(Keymap::load(&lines(&keys), false), keys);
    }

    #[test]
    fn some_keys_cannot_be_used() {
        for (key, m) in [(K::Escape, Modifiers::NONE), (K::Tab, Modifiers::NONE), (K::C, Modifiers::CTRL), (K::Paste, Modifiers::NONE), (K::ShiftLeft, Modifiers::SHIFT)] {
            assert!(Chord::new(key, m).is_err(), "{key:?}");
        }
        assert_eq!(Chord::new(K::Plus, Modifiers::SHIFT).unwrap().text(), "+");
        assert_eq!(Chord::new(K::A, Modifiers::SHIFT | Modifiers::ALT).unwrap().text(), "Alt+Shift+A");
    }
}
