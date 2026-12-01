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
- **Used to desktop image viewers:** the toolbar, gallery and detailed title bar follow familiar patterns.
- **Comfortable with technical detail:** the interface shows headroom, peak brightness, decode times and memory. Whether less technical users are also an audience is undecided.

## Product Purpose

A fast image viewer that shows HDR photos in HDR. *Inferred* success: highlights are shown to the display's real capability without unintended clipping, moving between images feels immediate, and memory use stays low.

## Positioning

- Highlights follow the display live. On compositors that report it through `wp_color_manager_v1`, hdrview reads the display's headroom (peak ÷ SDR white) and adjusts as it changes, for example with KWin's SDR brightness slider.
- Gain maps are applied on the GPU at the current headroom, so a brightness change doesn't decode the image again.
- Camera RAWs can be developed from sensor data in HDR or SDR. The Default look uses LibRaw's standard colours and brightness. In HDR, it keeps highlights brighter that LibRaw would clip.

## Operating Context

- Opens a file or folder from the command line or a file dialog, then browses that folder's images in natural name order. It doesn't search subfolders.
- The window starts maximized. Full screen hides the menu bar, toolbar and gallery.
- HDR needs native Wayland; X11/XWayland windows don't get an HDR surface. KWin has had the most specific work, including HDR metadata for KWin 6.8.
- Without an HDR surface, HDR images are fitted to SDR. If the display's headroom isn't reported, 4× is assumed. The menu bar shows photo and display status separately, labels manual and assumed headroom, and shows when there's no HDR headroom. A manual limit never goes above the display's reported headroom, because that can make the compositor darken the whole window. With several displays, hdrview uses the highest reported value because it can't tell which display it's on. An SDR display connected alongside an HDR one can therefore still look darker.
- The performance panel shows load times and memory use.
- `--check` decodes files without opening a window and reports image type and timings. `HDRVIEW_*` environment variables override some behaviour at startup.

## Capabilities and Constraints

**Viewing**
- Zoom at the cursor, pan, fit, 100 %, quarter-turn rotation, full screen, slideshow (4 s by default), and animated GIF playback. Options control folder looping, kept zoom, what the wheel does, scaling filters and keyboard shortcuts.
- Optional menu bar, toolbar, thumbnail gallery, info overlay and performance panel, plus a keyboard shortcuts window.
- If a folder is empty, missing or unreadable, hdrview explains why and keeps any open photos and the current view.
- **Drag and drop:** drop a photo or folder on the window to open it. winit 0.30 doesn't support drops on native Wayland, so `src/wayland.rs` handles them on the window's own connection. It was tested with Dolphin on KWin 6.8; other compositors may behave differently. Other systems use winit's support.
- **Close** goes back to the start screen. Files and running conversions aren't affected.
- **Copy Image** copies a full-size SDR sRGB PNG with the on-screen rotation and no photo details. On Wayland, `src/wayland.rs` puts it on the clipboard, because egui copies images through X11. **Copy File Path** copies the full path, and **Show in Folder** opens the folder without selecting the file.
- **Move to Trash** always asks first. It's the only command that moves or removes originals, and it never permanently deletes a photo instead. It uses the reviewed `trash` crate, pinned to 5.4.0. If the trash is on another drive, the original is only removed after it has been copied there. Links that might need copying between drives are refused.
- **Image info** shows the camera, lens, exposure, focal length, date and location from the file, then technical details. Location is on by default and can be hidden. Nothing is looked up online.
- The file name, photo status and display status in the menu bar can each be hidden, and so can RAW developing messages. RAW failures always appear.
- **Converter:** saves the current photo or whole folder as new files. It never replaces existing files and runs in the background, one photo at a time. With its window closed, the main window shows its progress and result, also in full screen. Afterwards it can show the folder or, for a single photo, open the new file.
  - **Quick Convert:** converts the current photo straight away with its own saved settings. Defaults: JPEG, SDR, 90% quality, photo details kept and location left out. Its location setting is saved; the Convert window's is off every time.
  - **Formats:** JPEG, JPEG XL, PNG, TIFF and lossless WebP. HDR can be kept as a JPEG gain map, or as Rec. 2020 PQ in JPEG XL and PNG. Other output is SDR, in sRGB or Display P3.
  - **Source:** uses the original file at full size, not the on-screen copy. RAWs are developed, never saved from their preview. Very large photos can need several GB of memory.
  - **Privacy:** photo details are written again without face regions, focus points or, by default, location. Titles, captions and keywords are kept and could still name a place. TIFF keeps details as XMP, but not EXIF.
  - **Saving:** uses `craft-atomic` from craft-libs, pinned to a reviewed commit because the release tag in its README doesn't exist.
- HDR (PQ and HLG) colour JPEG XL files use hdrview's own decoder. The shared one tone maps HDR to SDR when asked for linear light. Greyscale and ICC-based HDR JPEG XL files still use the shared decoder.
- It's a viewer, not an editor: rotation and RAW look settings change only what's shown, never the image file. Copies and conversions use them.

**Formats**
- Recognises common image extensions plus HEIC/HEIF, AVIF, JPEG XL, PSD/PSB, EXR, Radiance HDR and many camera RAW types. `src/files.rs` has the full list; being listed doesn't guarantee that every variant decodes.
- AVIF decoding needs the optional `avif` build feature and system libdav1d; it's off by default.
- HDR types: PQ, HLG, gain maps, linear float and developed RAW.

**RAW**
- HDR developing is off by default. RAWs are then developed in SDR, or shown as the camera preview if chosen in Settings. By default, a suitable preview stands in while either version develops. Messages say when a preview or older version is showing, or if developing fails.
- In the Default look, switching between HDR and SDR doesn't develop the RAW again: the shader makes SDR from the HDR image. This must match SDR developing, so don't use it for other looks without measuring the difference (it visibly changed Camera-like). The converter still develops SDR directly.
- Only the RAW on screen keeps its unpacked sensor data (up to 160 MB), so changing looks and zooming in are faster.
- Some Panasonic cameras reach their limit early at extra-low ISOs. hdrview uses the limit recorded in the file only if the photo's data supports it; otherwise, blown skies can turn magenta. Thumbnails and camera previews can still look magenta.
- Looks: Default, Accurate and Camera-like, in HDR and SDR. Only Accurate and Camera-like have sliders. Highlight capping is only for the Default look in HDR.

**Behaviour to preserve**
- Image values stay in scRGB, where 1.0 is SDR white and higher values are HDR. Interface changes must not clip, tint or tone map the photo.
- SDR images skip the highlight roll-off, so white stays 255. For HDR images, it starts smoothly when their peak goes above the available headroom.
- At 100 %, one source pixel maps to one physical screen pixel when the full-resolution image fits the GPU's texture limit. Larger images are scaled down to that limit.
- Screen-size images load first, with full resolution only when needed. Decoding and thumbnails run on background threads. Don't block the UI thread with image work.
- Memory budgets: 256 MB for the decoded image cache and 100 MB for gallery thumbnails. These are cache targets, not limits on the whole process.
- Nearby images load ahead by default. After a RAW settings change, the old image stays up until the new one is ready.
- Menu, toolbar and keyboard commands share the `Action` list in `src/keys.rs`. Its keymap supplies every shortcut shown in the app. Shortcuts are off while typing. Otherwise only the keys a selected control needs are kept from them: Space and Enter for buttons, plus the arrows for sliders and open menus. On buttons and thumbnails, the arrows change photos. The first Esc only leaves the selected control.
- Every settings reset can be undone for about 10 seconds, until another setting changes, with a button or a shortcut (Ctrl+Z by default).
- Preferences are saved as readable text in `$XDG_CONFIG_HOME/hdrview/settings.conf` (or `~/.config/hdrview/settings.conf`). Keep existing keys working, including the Default look's old name. Environment overrides last for one run and aren't saved. Shortcuts are saved only if changed.

**Terms:** headroom, SDR white, peak, gain map, develop, embedded preview, look, cap highlights.

**Undecided**
- Support beyond Linux. Some code is cross-platform, but automatic headroom needs a Wayland compositor and the memory readings use Linux's `/proc`.
- Packaging beyond the Linux download. The repository and its releases have been public since 1 December 2026. Releases are Linux x86-64 archives built on Fedora, so they need glibc 2.44 or newer. Each includes the licence files, `THIRD-PARTY-NOTICES.txt` (regenerate it with `tools/third_party_notices.py`) and Rust's standard library notices. HEIC support uses HEVC, so patents are a decision for whoever distributes hdrview. Build release files with the home folder's path replaced (`--remap-path-prefix`).

## Brand Commitments

- The name is lowercase: `hdrview`. It's used for the window title, app ID and settings folder.
- Existing interface text is short, literal and technical, with British spelling ("Colour space"). Keeping that voice is *inferred*, not a confirmed brand rule.
- Don't name other image viewers in the app.

## Evidence on Hand

- Behaviour is documented in source comments, tests and commit messages. `Cargo.toml` has the product description and the licence: MIT or Apache-2.0, except CDDL-1.0 for `src/decode/adobe_coeff.rs`, which comes from LibRaw.
- Commit `584cc86` records peak memory falling from 1043 to 635 MB in a fast slideshow of LightCraft exports. That's one historical test, not a current or general benchmark.
- `--check` and the performance panel can produce new measurements.
- `README.md` describes the features, requirements, installation and known limits. The logo is `assets/hdrview.svg`, with a simpler version for 16px. `assets/hdrview.desktop` is the launcher.
- The repository has no screenshots, sample photos, user research, testimonials or published comparisons with other viewers. Don't invent any of these, or claim hdrview is faster than another viewer without measurements.

## Product Principles

*Inferred from the project; not confirmed by interview.*

1. **The photo comes first.** Controls support viewing and can be hidden; they never change how the photo is rendered.
2. **Be accurate about HDR.** Use the display's reported headroom when available, and make clear when a value is manual or assumed, or output is SDR.
3. **Keep browsing fast.** Show something useful early, finish in the background, and treat load time and memory as part of the design.
4. **Keep it familiar.** Use patterns people know from other image viewers, and change them when HDR needs something different. Keep rarely used options in Settings.
5. **Keep control with the user.** Use sensible automatic defaults, with overrides for settings such as headroom and RAW look, and don't change the original files.

## Accessibility & Inclusion

No accessibility standard or specific user needs have been set; this is undecided. Commands in the shared `Action` list have keyboard shortcuts, and toolbar buttons have hover text with their names and shortcuts. This isn't full keyboard access: some settings have no shortcut. AccessKit is on. Toolbar buttons, gallery tiles and the image area have accessible names, and the photo's includes its HDR, SDR or RAW status. The interface tests check key names and keyboard focus. Orca and text scaling haven't been tested. Contrast was measured for main text in SDR screenshots, but not for every state or on an HDR display.
