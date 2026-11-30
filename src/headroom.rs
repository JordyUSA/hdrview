//! The display's HDR headroom (peak ÷ SDR white), read from the Wayland compositor.
//!
//! winit doesn't expose it, so a background thread opens its own Wayland connection and follows
//! each output's image description (`wp_color_manager_v1`). KWin's reference luminance tracks
//! the SDR brightness slider, so the headroom changes live: about 3× at full brightness on a
//! 600-nit panel, 40× and more near the bottom. scRGB 1.0 is shown at that reference white.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

/// The latest headroom reported by the compositor (`None` until known, or unsupported).
#[derive(Clone, Default)]
pub struct Probe(Arc<AtomicU32>);

impl Probe {
    pub fn get(&self) -> Option<f32> {
        let v = f32::from_bits(self.0.load(Ordering::Acquire));
        (v.is_finite() && v >= 1.0).then_some(v)
    }

    /// One that always reports `v`, for tests.
    #[cfg(test)]
    pub(crate) fn fixed(v: f32) -> Probe {
        let p = Probe::default();
        p.set(v);
        p
    }

    fn set(&self, v: f32) {
        self.0.store(v.to_bits(), Ordering::Release);
    }
}

/// Display headroom until the compositor reports one.
pub const ASSUMED: f32 = 4.0;
/// Less than this reads as 1.0×: none.
pub const SOME: f32 = 1.05;
/// The most a manual limit can be.
pub const MAX: f32 = 100.0;

/// The headroom to use: the user's limit, but never more than the display reports. (Telling the
/// compositor of more makes it darken the whole window, SDR photos and controls too, to fit.)
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Limits {
    /// The user's limit, kept as set even while the display's is lower (`None`: automatic).
    pub manual: Option<f32>,
    pub reported: Option<f32>,
}

impl Limits {
    pub fn value(self) -> f32 {
        match (self.manual, self.reported) {
            (Some(m), Some(r)) => m.min(r),
            (m, r) => m.or(r).unwrap_or(ASSUMED),
        }
    }

    /// The manual limit, when the display's is lower and used instead (not for a difference too
    /// small to show).
    pub fn over(self) -> Option<f32> {
        let tenths = |v: f32| (v * 10.0).round();
        self.manual.filter(|m| self.reported.is_some_and(|r| *m > r && tenths(*m) > tenths(r)))
    }

    /// The most the manual limit can be set to now.
    pub fn max(self) -> f32 {
        self.reported.unwrap_or(MAX).clamp(1.0, MAX)
    }

    /// The manual limit a step up (`None`: already all the display can show).
    pub fn raised(self) -> Option<f32> {
        (self.value() < self.max()).then(|| (self.value() * 1.25).min(self.max()))
    }

    /// The manual limit a step down (`None`: there is no headroom to lower).
    pub fn lowered(self) -> Option<f32> {
        (self.value() > 1.0).then(|| (self.value() / 1.25).max(1.0))
    }

    /// Where [`Limits::value`] is from.
    pub fn source(self) -> String {
        match (self.manual, self.reported) {
            _ if self.over().is_some() => format!("display limit; manual {:.2}×", self.manual.unwrap_or_default()),
            (Some(_), _) => "manual".into(),
            (None, Some(_)) => "from display".into(),
            (None, None) => "assumed".into(),
        }
    }
}

/// Start following the compositor; `on_change` runs (on the probe thread) after each update.
pub fn spawn(on_change: impl Fn() + Send + 'static) -> Probe {
    let probe = Probe::default();
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let p = probe.clone();
        let spawned = std::thread::Builder::new().name("headroom".into()).spawn(move || {
            if let Err(e) = wayland::run(p, Box::new(on_change)) {
                log::info!("display headroom unavailable: {e}");
            }
        });
        if let Err(e) = spawned {
            log::warn!("headroom thread: {e}");
        }
    }
    #[cfg(not(all(unix, not(target_os = "macos"))))]
    let _ = on_change;
    probe
}

/// Headroom from an image description's luminances: the target (what the panel can show) over
/// the reference white; the primary range when no target was sent.
fn headroom(max: u32, reference: u32, target_max: Option<u32>) -> Option<f32> {
    let peak = target_max.filter(|t| *t > 0).unwrap_or(max);
    (reference > 0 && peak > 0).then(|| (peak as f32 / reference as f32).max(1.0))
}

#[cfg(all(unix, not(target_os = "macos")))]
mod wayland {
    use super::*;
    use wayland_client::globals::{GlobalListContents, registry_queue_init};
    use wayland_client::protocol::{wl_output, wl_registry};
    use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, delegate_noop};
    use wayland_protocols::wp::color_management::v1::client::{
        wp_color_management_output_v1 as cm_output, wp_color_manager_v1 as cm, wp_image_description_info_v1 as info,
        wp_image_description_v1 as desc,
    };

    /// Per output: its colour-management object and the luminances being collected.
    #[derive(Default)]
    struct Lum {
        max: u32,
        reference: u32,
        target_max: Option<u32>,
    }

    struct State {
        probe: Probe,
        on_change: Box<dyn Fn() + Send>,
        /// Headroom per output (keyed by the colour-management output object).
        outputs: HashMap<u32, f32>,
        /// Information being collected, keyed by info object, with its output.
        pending: HashMap<u32, (u32, Lum)>,
    }

    impl State {
        /// Report the brightest output's headroom (the window's output isn't known to us; on a
        /// single panel this is the panel).
        fn publish(&self) {
            if let Some(h) = self.outputs.values().copied().reduce(f32::max)
                && self.probe.get() != Some(h)
            {
                log::info!("display headroom {h:.2}× (compositor)");
                self.probe.set(h);
                (self.on_change)();
            }
        }
    }

    pub fn run(probe: Probe, on_change: Box<dyn Fn() + Send>) -> Result<(), String> {
        let conn = Connection::connect_to_env().map_err(|e| e.to_string())?;
        let (globals, mut queue) = registry_queue_init::<State>(&conn).map_err(|e| e.to_string())?;
        let qh = queue.handle();
        let manager: cm::WpColorManagerV1 = globals.bind(&qh, 1..=1, ()).map_err(|e| format!("no colour management: {e}"))?;
        let mut state = State { probe, on_change, outputs: HashMap::new(), pending: HashMap::new() };
        for g in globals.contents().clone_list().into_iter().filter(|g| g.interface == wl_output::WlOutput::interface().name) {
            let output: wl_output::WlOutput = globals.registry().bind(g.name, g.version.min(4), &qh, ());
            let cmo = manager.get_output(&output, &qh, ());
            cmo.get_image_description(&qh, cmo.id().protocol_id());
        }
        loop {
            queue.blocking_dispatch(&mut state).map_err(|e| e.to_string())?;
        }
    }

    impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for State {
        fn event(_: &mut Self, _: &wl_registry::WlRegistry, _: wl_registry::Event, _: &GlobalListContents, _: &Connection, _: &QueueHandle<Self>) {}
    }

    delegate_noop!(State: ignore wl_output::WlOutput);
    delegate_noop!(State: ignore cm::WpColorManagerV1);

    impl Dispatch<cm_output::WpColorManagementOutputV1, ()> for State {
        fn event(_: &mut Self, cmo: &cm_output::WpColorManagementOutputV1, event: cm_output::Event, _: &(), _: &Connection, qh: &QueueHandle<Self>) {
            // brightness or HDR mode changed: read the new description
            if let cm_output::Event::ImageDescriptionChanged = event {
                cmo.get_image_description(qh, cmo.id().protocol_id());
            }
        }
    }

    /// User data: the colour-management output the description belongs to.
    impl Dispatch<desc::WpImageDescriptionV1, u32> for State {
        fn event(state: &mut Self, d: &desc::WpImageDescriptionV1, event: desc::Event, output: &u32, _: &Connection, qh: &QueueHandle<Self>) {
            match event {
                desc::Event::Ready { .. } | desc::Event::Ready2 { .. } => {
                    let i = d.get_information(qh, ());
                    state.pending.insert(i.id().protocol_id(), (*output, Lum::default()));
                    d.destroy();
                }
                desc::Event::Failed { msg, .. } => {
                    log::info!("output image description failed: {msg}");
                    d.destroy();
                }
                _ => {}
            }
        }
    }

    impl Dispatch<info::WpImageDescriptionInfoV1, ()> for State {
        fn event(state: &mut Self, i: &info::WpImageDescriptionInfoV1, event: info::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
            let id = i.id().protocol_id();
            match event {
                info::Event::Luminances { max_lum, reference_lum, .. } => {
                    if let Some((_, l)) = state.pending.get_mut(&id) {
                        (l.max, l.reference) = (max_lum, reference_lum);
                    }
                }
                info::Event::TargetLuminance { max_lum, .. } => {
                    if let Some((_, l)) = state.pending.get_mut(&id) {
                        l.target_max = Some(max_lum);
                    }
                }
                info::Event::Done => {
                    if let Some((output, l)) = state.pending.remove(&id) {
                        log::debug!("output luminances: max {} reference {} target max {:?}", l.max, l.reference, l.target_max);
                        if let Some(h) = headroom(l.max, l.reference, l.target_max) {
                            state.outputs.insert(output, h);
                            state.publish();
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headroom_is_peak_over_reference_white() {
        assert!((headroom(610, 201, Some(610)).unwrap() - 3.035).abs() < 0.01);
        assert!((headroom(610, 13, Some(610)).unwrap() - 46.9).abs() < 0.1);
        assert_eq!(headroom(80, 80, None), Some(1.0)); // SDR output
        assert_eq!(headroom(610, 0, None), None);
        assert_eq!(headroom(100, 203, None), Some(1.0)); // never below SDR white
    }

    #[test]
    fn manual_limit_never_exceeds_the_display() {
        let l = |manual, reported| Limits { manual, reported };
        // below, at and above what the display reports
        assert_eq!((l(Some(2.0), Some(3.0)).value(), l(Some(2.0), Some(3.0)).over()), (2.0, None));
        assert_eq!((l(Some(3.0), Some(3.0)).value(), l(Some(3.0), Some(3.0)).over()), (3.0, None));
        assert_eq!((l(Some(4.0), Some(3.0)).value(), l(Some(4.0), Some(3.0)).over()), (3.0, Some(4.0)));
        // the saved limit comes back as the display's rises
        assert_eq!(l(Some(4.0), Some(1.0)).value(), 1.0);
        assert_eq!(l(Some(4.0), Some(10.0)).value(), 4.0);
        // automatic, and nothing reported
        assert_eq!(l(None, Some(3.0)).value(), 3.0);
        assert_eq!(l(Some(6.0), None).value(), 6.0);
        assert_eq!(l(None, None).value(), ASSUMED);
        assert_eq!(l(Some(4.0), Some(3.0)).source(), "display limit; manual 4.00×");
        // (3.0× and 3.0×: nothing to tell, but still no more than the display)
        assert_eq!((l(Some(3.04), Some(3.0349)).value(), l(Some(3.04), Some(3.0349)).over()), (3.0349, None));
    }

    #[test]
    fn steps_stay_within_the_display_and_keep_a_higher_limit() {
        let l = |manual, reported| Limits { manual, reported };
        assert_eq!(l(Some(2.0), Some(3.0)).raised(), Some(2.5));
        assert_eq!(l(Some(2.8), Some(3.0)).raised(), Some(3.0));
        assert_eq!(l(None, Some(3.0)).raised(), None);
        assert_eq!(l(Some(4.0), Some(3.0)).raised(), None); // 4 stays saved
        assert_eq!(l(Some(4.0), Some(1.0)).lowered(), None); // here too
        assert_eq!(l(None, Some(2.5)).lowered(), Some(2.0));
        assert_eq!(l(None, None).raised(), Some(5.0));
    }

    #[test]
    fn probe_reports_only_real_values() {
        let p = Probe::default();
        assert_eq!(p.get(), None);
        p.set(3.0);
        assert_eq!(p.get(), Some(3.0));
    }
}
