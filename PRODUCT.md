# Product

<!-- impeccable:product-schema 1 -->

## Platform

web

## Stack

Native desktop app: Rust, egui/eframe 0.36 and wgpu, with no HTML, CSS, DOM or browser. `web` above is only a placeholder, because the schema has no desktop value; `ios`, `android` and `adaptive` would load mobile guidance. Apply the platform-neutral parts of web guidance only. Don't use browser tooling, CSS recipes, live mode or mobile breakpoints. Check changes in the running app.

egui comes from the `JordyUSA/egui` fork, for the HDR surface and HDR metadata. Decoding and RAW developing come mostly from the pinned `JordyUSA/lightcraft` crates.

## Users

*Inferred from the code and commit history; not confirmed by interview.*

- **Primary:** someone on a Linux desktop with an HDR display, looking through folders of photos (HDR exports, gain map JPEGs, camera RAWs). They want to see each photo's real highlights and move quickly to the next one.
- **Familiar with ImageGlass:** the toolbar, gallery and title info follow ImageGlass, title tag names carry over from its settings, and one RAW look matches its output.
- **Comfortable with technical detail:** the interface shows headroom, peak brightness, decode times and memory. Whether less technical users are also an audience is undecided.

## Product Purpose

A fast image viewer that shows HDR photos in HDR. *Inferred* success: highlights are shown to the display's real capability without unintended clipping, moving between images feels immediate, and memory use stays low.

## Positioning

- Highlights follow the display live. On compositors that report it through `wp_color_manager_v1`, hdrview reads the display's headroom (peak ÷ SDR white) and adjusts as it changes, for example with KWin's SDR brightness slider.
- Gain maps are applied on the GPU at the current headroom, so a brightness change doesn't decode the image again.
- Camera RAWs can be developed in HDR from sensor data. The ImageGlass look keeps that viewer's colours and brightness while lifting the highlights it would clip.

## Operating Context

- Opens a file or folder from the command line or a file dialog, then browses that folder's images in natural name order. It doesn't search subfolders.
- The window starts maximized. Full screen hides the menu bar, toolbar and gallery.
- HDR needs native Wayland; X11/XWayland windows don't get an HDR surface. KWin has had the most specific work, including HDR metadata for KWin 6.8.
- Without an HDR surface, HDR images are fitted to SDR. If the display's headroom isn't reported, 4× is assumed. The menu bar shows photo and display status separately, labels manual and assumed headroom, and shows when there's no HDR headroom. A manual limit never goes above the display's reported headroom, because that can make the compositor darken the whole window. With several displays, hdrview uses the highest reported value because it can't tell which display it's on. An SDR display connected alongside an HDR one can therefore still look darker.
- The performance panel is measured like the one in a matching ImageGlass build, for side-by-side comparison.
- `--check` decodes files without opening a window and reports image type and timings. `HDRVIEW_*` environment variables override some behaviour at startup.

## Capabilities and Constraints

**Viewing**
- Zoom at the cursor, pan, fit, 100 %, quarter-turn rotation, full screen, slideshow (4 s by default), and animated GIF playback.
- Optional menu bar, toolbar, thumbnail gallery, info overlay and performance panel, plus a keyboard shortcuts window.
- If a folder is empty, missing or unreadable, hdrview explains why and keeps any open photos and the current view.
- Drag and drop isn't available, because winit 0.30 doesn't support file drops on native Wayland.
- It's a viewer, not an editor: rotation and RAW look settings change only what's shown, never the image file.

**Formats**
- Recognises common image extensions plus HEIC/HEIF, AVIF, JPEG XL, PSD/PSB, EXR, Radiance HDR and many camera RAW types. `src/files.rs` has the full list; being listed doesn't guarantee that every variant decodes.
- AVIF decoding needs the optional `avif` build feature and system libdav1d; it's off by default.
- HDR types: PQ, HLG, gain maps, linear float and developed RAW.

**RAW**
- Shows the camera's embedded preview by default, or develops from sensor data when HDR developing is on. By default, a suitable preview stands in while developing.
- Looks: Accurate, Camera-like and ImageGlass. Accurate and Camera-like can be adjusted. ImageGlass is locked apart from the option to cap highlights.

**Behaviour to preserve**
- Image values stay in scRGB, where 1.0 is SDR white and higher values are HDR. Interface changes must not clip, tint or tone map the photo.
- SDR images skip the highlight roll-off, so white stays 255. For HDR images, it starts smoothly when their peak goes above the available headroom.
- At 100 %, one source pixel maps to one physical screen pixel when the full-resolution image fits the GPU's texture limit. Larger images are scaled down to that limit.
- Screen-size images load first, with full resolution only when needed. Decoding and thumbnails run on background threads. Don't block the UI thread with image work.
- Memory budgets: 256 MB for the decoded image cache and 100 MB for gallery thumbnails. These are cache targets, not limits on the whole process.
- Nearby images load ahead by default. After a RAW settings change, the old image stays up until the new one is ready.
- Menu, toolbar and keyboard commands share the `Action` list. Keep the labels, shortcuts and shortcuts window in sync. Shortcuts are off while a widget has keyboard focus.
- Viewing preferences are saved as readable text in `$XDG_CONFIG_HOME/hdrview/settings.conf` (or `~/.config/hdrview/settings.conf`). Keep existing keys working.

**Terms:** headroom, SDR white, peak, gain map, develop, embedded preview, look, cap highlights.

**Undecided**
- Support beyond Linux. Some code is cross-platform, but automatic headroom needs a Wayland compositor and the memory readings use Linux's `/proc`.
- Packaging, distribution and public release plans.
- How closely future interface changes should follow ImageGlass.

## Brand Commitments

- The name is lowercase: `hdrview`. It's used for the window title, app ID and settings folder.
- Existing interface text is short, literal and technical, with British spelling ("Colour space"). Keeping that voice is *inferred*, not a confirmed brand rule.
- ImageGlass is a separate product. Credit it where behaviour is matched, but don't present hdrview as an ImageGlass product or use its branding.

## Evidence on Hand

- Behaviour is documented in source comments, tests and commit messages. `Cargo.toml` has the product description and the licence (MIT OR Apache-2.0).
- Commit `584cc86` records peak memory falling from 1043 to 635 MB in a fast slideshow of LightCraft exports. That's one historical test, not a current or general benchmark.
- `--check` and the performance panel can produce new measurements.
- The repository has no README, logo, screenshots, sample photos, user research, testimonials or published comparison with ImageGlass. Don't invent any of these, or claim hdrview is faster than another viewer without measurements.

## Product Principles

*Inferred from the project; not confirmed by interview.*

1. **The photo comes first.** Controls support viewing and can be hidden; they never change how the photo is rendered.
2. **Be accurate about HDR.** Use the display's reported headroom when available, and make clear when a value is manual or assumed, or output is SDR.
3. **Keep browsing fast.** Show something useful early, finish in the background, and treat load time and memory as part of the design.
4. **Keep it familiar.** Follow ImageGlass where that helps, and depart from it when HDR viewing needs something different.
5. **Keep control with the user.** Use sensible automatic defaults, with overrides for settings such as headroom and RAW look, and don't change the original files.

## Accessibility & Inclusion

No accessibility standard or specific user needs have been set; this is undecided. Commands in the shared `Action` list have keyboard shortcuts, and toolbar buttons have hover text with their names and shortcuts. This isn't full keyboard access: some settings have no shortcut. AccessKit is on. Toolbar buttons, gallery tiles and the image area have accessible names, and the interface tests check key names. Orca and text scaling haven't been tested. Contrast was measured for main text in SDR screenshots, but not for every state or on an HDR display.
