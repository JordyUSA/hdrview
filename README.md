<p align="center">
  <img src="assets/hdrview.svg" width="128" height="128" alt="">
</p>

<h1 align="center">hdrview</h1>

<p align="center">A fast image viewer for Linux that shows HDR photos in HDR.</p>

Many image viewers show HDR photos in SDR, so bright skies, lights and reflections lose their
brightness. hdrview sends those highlights to your HDR display, up to what it can show. It opens
everyday photos, HDR photos and camera RAWs, and has a built-in converter.

- [Features](#features)
- [Requirements](#requirements)
- [Install](#install)
- [Using hdrview](#using-hdrview)
- [Known limits](#known-limits)
- [Development](#development)
- [Licence](#licence)

## Features

### HDR
- **Real HDR output** for PQ, HLG, gain map and linear-light photos, and for camera RAWs developed
  in HDR.
- **Follows your display.** *Headroom* is how much brighter than normal (SDR) white your display can
  go. hdrview reads it from the desktop and adjusts when it changes, for example when you move KDE's
  SDR brightness slider. You can also set a lower limit.
- **Accurate SDR.** SDR photos aren't brightened, and white stays white. On an SDR display, HDR
  highlights are eased into its range.
- **Clear status.** The menu bar shows whether the *photo* is HDR and, separately, what the *display*
  can show.

### Camera RAWs
- **Developed from the sensor data** in HDR or SDR. HDR is off at first; press `R` to switch. You can
  also choose to see the camera's own preview instead when HDR is off.
- **Three looks:** Default (LibRaw's standard colours and brightness), Accurate and Camera-like.
  Accurate and Camera-like have exposure, contrast and saturation sliders.
- **Quick previews:** a suitable camera preview can be shown while the RAW is developed.

### Viewing
- Zoom at the pointer, pan, rotate, full screen, slideshow and GIF animation.
- A thumbnail gallery, with nearby photos loaded ahead.
- At 100 %, each photo pixel is exactly one screen pixel, up to your graphics card's size limit.
- A choice of scaling filters for enlarging (including Bicubic and Lanczos) and shrinking.
- Photo info: camera, lens, exposure, focal length, date and location, plus technical details.
  Location can be hidden, and nothing is looked up online.

### Files
- **Open** photos and folders by dragging them in, from the menus or from the command line.
- **Copy** a photo as a full-size SDR image, or copy its file path. Copied images have no photo
  details or location.
- **Show in Folder** opens the photo's folder in your file manager.
- **Move to Trash** always asks first. If it can't use the trash, it leaves the photo alone and never
  permanently deletes it instead.

Trash is the only command that moves or removes your original photos. Rotating and RAW adjustments
only change how they're shown, copied and converted.

### Converting
- Convert one photo or a whole folder in the background. Existing files are never replaced.
- **Quick Convert** converts the current photo with your saved settings. By default, it makes an SDR
  JPEG at 90 % quality in a `Converted` folder beside the photo.
- Location is left out unless you include it. Titles, captions and keywords are kept along with the
  other photo details, so they could still name a place. You can leave all details out.

| Format | SDR | HDR |
|---|---|---|
| JPEG | 8-bit | Gain map (apps without support for it show SDR) |
| JPEG XL | 16-bit | Rec. 2020 PQ |
| PNG | 8-bit | 16-bit Rec. 2020 PQ |
| TIFF | 16-bit, lossless | – |
| WebP | 8-bit, lossless | – |

### Make it yours
- Change almost any keyboard shortcut, and search them by name or key.
- Hide the menu bar, toolbar, gallery, status text or RAW progress messages.
- Choose what the mouse wheel and Esc do, the background, memory for loaded photos, slideshow
  timing and more. Undo a settings reset for about 10 seconds, until you change something else.

### Supported files
JPEG, PNG, TIFF, WebP, GIF, BMP, HEIC/HEIF, JPEG XL, PSD/PSB, OpenEXR, Radiance HDR, and these camera
RAWs: DNG, CR2, CR3, NEF, NRW, ARW, RAF, RW2, PEF, SRW, ORF, 3FR, FFF, ERF and IIQ. AVIF needs an
[optional build feature](#build-it-yourself). Not every variation of these formats will open.

## Requirements

- **Linux** with working graphics drivers. hdrview is developed on Fedora with KDE Plasma (KWin 6.8),
  where HDR output, drag and drop and image copying have been used. Other desktops haven't been
  tested. Some of the code supports Windows and macOS, but hdrview hasn't been tested there.
- **For HDR:** an HDR display with HDR turned on, in a **Wayland** session. X11 and XWayland windows
  can't show HDR. Automatic headroom also needs a desktop that supports `wp_color_manager_v1`.
- **For the download:** a 64-bit Intel or AMD computer with **glibc 2.44 or newer** (run
  `ldd --version` to check). If yours is older, build hdrview yourself.

## Install

### Download
Download `hdrview-1.0.1-linux-x86_64.tar.gz` and its `.sha256` file from the
[releases page](https://github.com/JordyUSA/hdrview/releases). In the folder you downloaded them to,
run:

```sh
sha256sum -c hdrview-1.0.1-linux-x86_64.tar.gz.sha256
tar -xzf hdrview-1.0.1-linux-x86_64.tar.gz
cd hdrview-1.0.1-linux-x86_64
install -Dm755 hdrview ~/.local/bin/hdrview
```

Make sure `~/.local/bin` is in your `PATH`. Then [add it to the app menu](#add-it-to-the-app-menu).

### Build it yourself
You need Git, [Rust](https://rustup.rs) 1.95 or newer and a C compiler and linker, such as GCC.

```sh
git clone https://github.com/JordyUSA/hdrview.git
cd hdrview
cargo install --path . --locked --profile dist
```

This installs `hdrview` in `~/.cargo/bin`. The `dist` profile makes the smallest program but takes
longer to build; leave out `--profile dist` for a quicker build.

For AVIF, install the dav1d development package (`libdav1d-devel` on Fedora, `libdav1d-dev` on Debian
and Ubuntu) and `pkg-config`, then add `--features avif`. The download doesn't include AVIF support.

### Add it to the app menu
From the extracted or cloned folder, run:

```sh
icons=~/.local/share/icons/hicolor
install -Dm644 assets/hdrview.desktop ~/.local/share/applications/hdrview.desktop
install -Dm644 assets/hdrview.svg "$icons/scalable/apps/hdrview.svg"
install -Dm644 assets/hdrview-16.svg "$icons/16x16/apps/hdrview.svg"
```

This replaces any launcher you already have with the same name. If hdrview or its icon doesn't
appear, log out and back in. If the launcher doesn't start hdrview, edit its `Exec=` line to use the
full path to the program.

## Using hdrview

```sh
hdrview                  # start screen
hdrview photo.jxl        # open a photo and browse its folder
hdrview ~/Pictures       # browse a folder (not its subfolders)
```

Right-click for common commands. Press `F1` for all shortcuts or `Ctrl+,` for Settings.

| Action | Default shortcut |
|---|---|
| Open a file / folder | `Ctrl+O` / `Ctrl+Shift+O` |
| Close the photos | `Ctrl+W` |
| Previous / next photo | `Left` / `Right` |
| First / last photo | `Home` / `End` |
| Zoom | Mouse wheel, or `+` / `-` |
| Fit to window / 100 % | `0` / `1`, or double-click |
| Rotate left / right | `Ctrl+.` / `Ctrl+/` |
| Full screen | `F` or `F11` |
| Slideshow | `S` |
| Play or pause an animation | `P` |
| Photo info | `I` |
| Menu bar / toolbar / gallery | `M` / `T` / `G` |
| RAWs in HDR or SDR | `R` |
| Copy image | `Ctrl+C` (fixed, but you can add other keys) |
| Quick Convert / Convert | `Ctrl+Shift+E` / `Ctrl+E` |
| Move to Trash | `Delete` |
| Performance panel | `F8` |
| Undo a settings reset | `Ctrl+Z` |
| Go back one step, then quit | `Esc` |
| Quit | `Q` |

Settings are saved as text in `~/.config/hdrview/settings.conf`, or in `$XDG_CONFIG_HOME/hdrview/` if
that's set.

### If HDR isn't working
Look at **Display** at the top right, or open **Settings → Display**:
- **SDR:** hdrview can't get HDR output. Check that you're using Wayland and that your display and
  graphics driver support HDR.
- **No HDR headroom:** check that HDR is on in your system's display settings. Lowering the SDR
  brightness can also make room for highlights.
- **(assumed):** your desktop doesn't report the headroom, so hdrview uses 4×. If highlights look
  wrong, set a limit under **Settings → Display → Advanced**.

### For troubleshooting
`hdrview --check <file or folder>…` decodes photos without opening a window, then shows their type,
peak brightness and decoding time. Add `--fit-only` to skip the full-size decode, or
`--raw-hdr` or `--raw-sdr` to develop RAWs instead of using their previews.

These environment variables apply to one run:

| Variable | Effect |
|---|---|
| `HDRVIEW_HDR=0` | Turns off HDR output |
| `HDRVIEW_HEADROOM=3` | Sets a headroom limit |
| `HDRVIEW_RAW_HDR=1` or `0` | Turns HDR developing for RAWs on or off |
| `HDRVIEW_LOAD_AHEAD=0` | Turns off loading ahead |
| `HDRVIEW_SLIDESHOW=1` | Starts a slideshow, using the time set in Settings |
| `HDRVIEW_PERF=1` | Opens the performance panel |
| `RUST_LOG=hdrview=debug` | Shows more detail in the terminal |

## Known limits
- With several displays, hdrview uses the highest reported headroom because it can't tell which
  display it's on. An SDR display connected alongside an HDR one can look too dark.
- Thumbnails and camera previews from some Panasonic RAWs can have magenta highlights, even when the
  developed photo doesn't.
- Converting very large photos can use several GB of memory. Only the first frame of an animation is
  copied or converted.
- Copied images may disappear when hdrview closes, unless you have a clipboard manager that keeps
  them.
- hdrview has accessible names and keyboard controls, but hasn't been tested with the Orca screen
  reader.

## Development

```sh
cargo test --release --locked
cargo clippy --release --all-targets --locked
```

hdrview is written in Rust with [egui](https://github.com/emilk/egui) and
[wgpu](https://github.com/gfx-rs/wgpu). It uses an [egui fork](https://github.com/JordyUSA/egui) for
HDR output, and [LightCraft](https://github.com/JordyUSA/lightcraft) for most decoding and RAW
developing. [PRODUCT.md](PRODUCT.md) explains how it should behave, and [DESIGN.md](DESIGN.md)
describes its interface.

## Licence

hdrview's own code is available under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your
choice. The one exception is the camera colour table in `src/decode/adobe_coeff.rs`. It was generated
from [LibRaw](https://www.libraw.org) and is under [CDDL-1.0](licenses/CDDL-1.0.txt).

[THIRD-PARTY-NOTICES.txt](THIRD-PARTY-NOTICES.txt) lists the licences and notices for the code, fonts
and data in the Linux download. After changing `Cargo.lock`, update it with
`python3 tools/third_party_notices.py`. Rust's standard library notices are included separately in
the download.

HEIC photos use HEVC, which is covered by patents in some countries. These licences don't include
rights to other companies' patents.
