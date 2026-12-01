---
name: hdrview
description: Compact, neutral dark controls around an HDR photo
colors:
  selection-blue: "#005c80"
  selection-ice: "#c0deff"
  hdr-amber: "#ffc850"
  ram-blue: "#5aa0ff"
  swap-orange: "#ff9646"
  photo-black: "#000000"
  perf-ground: "#121212"
  graph-ground: "#141414"
  panel: "#1b1b1b"
  thumb-placeholder: "#282828"
  control: "#3c3c3c"
  control-hover: "#464646"
  control-active: "#373737"
  text: "#8c8c8c"
  text-status: "#a0a0a0"
  text-control: "#b4b4b4"
  text-overlay: "#dcdcdc"
  text-hover: "#f0f0f0"
  text-strong: "#ffffff"
typography:
  display:
    fontFamily: "Ubuntu-Light"
    fontSize: "28px"
  headline:
    fontFamily: "Ubuntu-Light"
    fontSize: "18px"
  title:
    fontFamily: "Ubuntu-Light"
    fontSize: "16px"
  body:
    fontFamily: "Ubuntu-Light"
    fontSize: "13px"
  label:
    fontFamily: "Ubuntu-Light"
    fontSize: "11px"
  mono:
    fontFamily: "Hack"
    fontSize: "13px"
rounded:
  control: "2px"
  control-hover: "3px"
  tile: "4px"
  surface: "6px"
spacing:
  toolbar-gap: "2px"
  item-y: "3px"
  tile: "4px"
  surface: "6px"
  item-x: "8px"
  panel: "12px"
  stats-column: "16px"
  shortcut-column: "24px"
components:
  toolbar-button-selected:
    backgroundColor: "{colors.selection-blue}"
    textColor: "{colors.selection-ice}"
    rounded: "{rounded.control}"
    size: "30px"
  button:
    backgroundColor: "{colors.control}"
    textColor: "{colors.text-control}"
    typography: "{typography.body}"
    rounded: "{rounded.control}"
    padding: "1px 4px"
  button-hover:
    backgroundColor: "{colors.control-hover}"
    textColor: "{colors.text-hover}"
    rounded: "{rounded.control-hover}"
  button-active:
    backgroundColor: "{colors.control-active}"
    textColor: "{colors.text-strong}"
    rounded: "{rounded.control}"
  gallery-tile-current:
    backgroundColor: "{colors.selection-blue}"
    textColor: "{colors.selection-ice}"
    typography: "{typography.label}"
    rounded: "{rounded.tile}"
    padding: "4px"
  gallery-tile-hover:
    backgroundColor: "{colors.control-hover}"
    textColor: "{colors.text}"
    rounded: "{rounded.tile}"
  info-overlay:
    backgroundColor: "{colors.perf-ground}"
    textColor: "{colors.text-overlay}"
    typography: "{typography.mono}"
    rounded: "{rounded.surface}"
    padding: "8px"
  performance-panel:
    backgroundColor: "{colors.perf-ground}"
    textColor: "{colors.text-control}"
    padding: "12px"
---

# Design System: hdrview

## Overview

**Creative North Star: "The Dark Viewing Room"**

*The North Star, descriptive names, rule names and style wording are inferred from the code, not confirmed with the owner. Values come from the app source and egui commit `66c5afff`, pinned in `Cargo.lock`. Main states were checked in a virtual session without HDR headroom; real HDR output wasn't.*

hdrview uses egui's stock dark theme, with a few values of its own. Neutral grey controls surround a black image area. The interface is compact and familiar, and most of it can be hidden. The toolbar and gallery use familiar image viewer patterns.

Colour is mostly used for status, selection and data. The photo may be far brighter than the interface, so its appearance must not depend on the controls around it.

There's no separate theme file. Inherited values come from `egui::Visuals::dark()` and the default egui style. Custom values are set in `src/app.rs`, `src/gallery.rs` and `src/perf.rs`. Sizes written as `px` in this file are egui logical points, not physical pixels; this doesn't affect the photo's 1:1 pixel mapping.

**Key Characteristics:**
- Black image area with neutral dark controls
- Compact egui widgets and small text
- Colour mainly for status, selection and data
- Panels that can be hidden and disappear in full screen
- Technical readouts with explicit units

## Colors

The palette is mostly neutral grey, with a few colours that each have a specific job.

### Primary
- **Selection Blue** (`selection-blue`): the current gallery tile, selected controls and the **Convert** button.
- **Selection Ice** (`selection-ice`): text and icons on selected controls, and the current gallery tile's file name (or `?`).

### Secondary
- **HDR Amber** (`hdr-amber`): `Photo: HDR`, and `Display: HDR` when there is HDR headroom. Only the HDR value is amber: the manual limit and all other statuses use Status Grey.

### Tertiary
- **RAM Blue** (`ram-blue`) and **Swap Orange** (`swap-orange`): memory labels and graph areas. The graph fills apply `gamma_multiply(0.55)`.

### Neutral
- **Photo Black** (`photo-black`): the default image area. Settings can change it to Placeholder Grey.
- **Performance Ground** (`perf-ground`) and **Graph Ground** (`graph-ground`): the performance panel and its graph. Performance Ground is also the opaque background for text over the photo.
- **Panel Grey** (`panel`): the menu bar, toolbar, gallery, menus and windows.
- **Placeholder Grey** (`thumb-placeholder`): thumbnails that haven't loaded, and the optional dark grey image area.
- **Control Greys** (`control`, `control-hover`, `control-active`): control backgrounds. `control` is also used for separators and window borders.
- **Text Greys:** `text` for normal labels and weak text, `text-status` for status, messages and graph labels, `text-control` for controls and performance values, `text-overlay` for image info and `text-hover` for hovered controls.
- **White** (`text-strong`): strong text, pressed controls, large performance figures and the graph line.

The app sets egui's weak text to `text` instead of 60% of normal text, which was too faint. Performance values use the brighter `text-control`, so they still stand out from their headings.

### Named Rules
**The Photo Is Not a Surface Rule.** Interface colours and effects never change the photo's pixels. Optional overlays may cover part of the image.

**The Amber Means HDR Rule.** Keep HDR Amber for HDR status, not general emphasis. Never use it for the display when there's no HDR headroom.

**The Opaque Overlay Rule.** Text over the photo needs an opaque background, because HDR highlights can shine through a translucent one.

## Typography

**Display Font:** Ubuntu-Light
**Body Font:** Ubuntu-Light
**Label/Mono Font:** Ubuntu-Light for labels; Hack for monospace text

**Character:** These are egui's bundled fonts, with its bundled emoji fonts as fallbacks. The app doesn't load any fonts of its own. egui's "strong" style changes text colour, not font weight.

### Hierarchy
- **Display** (28px): the latest load time and current memory use in the performance panel.
- **Headline** (18px): empty, loading and error messages. egui headings are also this size.
- **Title** (16px): the performance panel title.
- **Body** (13px): menus, controls, tables and most labels.
- **Label** (11px): gallery file names, graph labels and notes in Settings and Convert.
- **Mono** (Hack, 13px): image info and the keys in the shortcuts window.

### Named Rules
**The Units Stay Attached Rule.** Show units or scale with measurements, such as `×`, `ms`, `MB`, `EV` and `%`.

## Layout

The image area fills the space left by the menu bar and toolbar at the top and the gallery and performance panel at the bottom. Each can be turned off. Full screen hides them all except the performance panel. The gallery also hides when no files are open.

- **Window:** requests 1400 × 900 logical points and starts maximized. There are no responsive breakpoints.
- **Spacing:** egui's default gap is 8px across and 3px down. Toolbar buttons and rows are 2px apart, and top and bottom panels have 8px × 2px inner margins.
- **Gallery:** a horizontal strip that centres the current image when it changes. Thumbnails default to 70px and can be set from 32 to 256px, with 4px padding. File names add 16px to the tile height.
- **Image info:** text starts 12px from the image area's top-left corner. Its background extends 8px beyond the text.
- **Performance panel:** sits below the photo and above the gallery, never over either. It takes 45% of the space left, from 90 to 320px, or less if the photo would get under 80px. It replaces the gallery if both don't fit. It has 12px padding and scrolls. Load times and memory are side by side, or stacked below 640px.
- **Table spacing:** performance statistics use 16px × 2px gaps; the shortcuts window uses 24px × 4px.

## Elevation & Depth

Docked panels, gallery tiles, image info and the performance panel have no shadows. They use background shades, and text over the photo has an opaque dark background. Menus and floating windows keep egui's shadows and 1px borders.

### Shadow Vocabulary
- **Window** (`10px 20px 15px 0 rgba(0, 0, 0, 0.376)`): the keyboard shortcuts window.
- **Popup** (`6px 10px 8px 0 rgba(0, 0, 0, 0.376)`): menus and popups.

### Named Rules
**The Only Floating Things Cast Shadows Rule.** Use shadows for egui menus, popups and windows. Docked panels and custom overlays stay flat.

## Shapes

Corners are small. Controls use 2px, increasing to 3px on hover. Gallery highlights and the memory graph use 4px, while menus, windows and the image info background use 6px. Thumbnail placeholders are a 2px exception. The photo, docked panels and performance panel have square corners.

Thumbnails keep their aspect ratio inside a square area and aren't cropped. Toolbar icons are drawn in `src/icons.rs` with 1.5px lines on an 18px square, apart from the `1:1` label. Use the same style for new icons, not font symbols.

## Components

### Buttons
Standard buttons are compact and use egui's styling.
- **Shape:** 2px corners, or 3px on hover.
- **Default:** Control Grey background, `text-control` text and 1px × 4px padding.
- **Hover:** lighter background and text, with a 1px `#969696` border.
- **Pressed:** darker background, with white text and a 1px white border.
- **Disabled:** faded by egui (`disabled_alpha` 0.5).

### Toolbar Buttons
Compact buttons with 18px drawn icons and a minimum size of 30px × 30px. In narrow windows, the toolbar wraps between groups.
- **Default:** no frame unless selected; egui adds interaction styling.
- **Disabled:** zoom and rotate, until a photo is shown. They stay disabled for a broken file.
- **Selected:** Selection Blue background with Selection Ice text. Used for active states such as Fit, 100 %, Image Info, Gallery and Slideshow.
- **Groups:** open; previous and next; rotate; zoom; image info and gallery; slideshow and full screen. Performance opens from Settings or with F8.
- **Tooltip:** gives the command and its shortcut. Keep this for symbol-only buttons.

### Navigation
The menu bar has File, View, Go, RAW and Help menus, with only frequently used commands. RAW has HDR developing, the looks and a link to its settings. Right-click the image area for common commands: open and close, view, copy and Show in Folder, RAW, bars, convert and Settings, then Move to Trash. Rotate, Copy, RAW and Show Bars are submenus. File has the file commands too. Long menus scroll in small windows. Menu items show their shortcuts on the right, and shared on/off commands use ☑ or ☐. **Play Animation** is enabled only for animations, and ticked only while one plays. Menus use egui's compact style, with transparent default buttons and no button borders. View menu groups have up to four items. The right side shows the file name, position, then separate statuses such as `Photo: SDR` and `Display: HDR 3.0×`. The file details and each status can be hidden in Settings. At about 1.0×, the display status is `No HDR headroom`. Manual and assumed values are labelled. If a manual limit is higher than the display's, both appear: `Display: HDR 3.0× · Manual limit: 4.0×`. In narrow windows, the file name is shortened and then hidden, followed by the photo status, position and display status, so they never overlap the menus. Esc first only leaves the selected control. It then goes back one step at a time (menu, folder message, closing question, Settings, Convert, shortcuts, performance panel, slideshow, full screen), then quits unless that's turned off.

### Inputs / Fields
Sliders, checkboxes, radio buttons and selectable labels use egui's styling. The headroom slider is logarithmic and stops at the display's reported headroom. Opening the menu never changes the saved limit. RAW sliders update their value while dragged, but the image is developed again only when the slider is released. Clicks and keyboard changes apply straight away. Explanations use tooltips or 11px weak text.

### Settings
A movable window that keeps the photo visible and applies changes straight away. Pages are listed on the left, or above the settings in narrow windows: General, Display, Scaling, RAW photos, Gallery & title, Convert (for Quick Convert), and Mouse & keys. Each has **Reset this page**, except Mouse & keys, which has **Reset mouse and keys** and a separate **Reset all shortcuts**. Every reset can be undone (see Notices). In the Default look, the RAW adjustments are collapsed under **Adjustments: Accurate and Camera-like only**. Without HDR or headroom, the Display page says what to check, but doesn't claim to know the cause. Manual headroom is under **Advanced** on the Display page, which starts open only if a manual limit is set.

### Shortcut Editor
Commands are grouped (Files, Browsing, View, Photo and HDR, Other), with a search by name or key above them. Each row has a left-aligned command name, its keys, and buttons to remove or add keys. **Reset** appears if they've changed. Click a key to replace it. While waiting for a key, the row shows `Press a key…`. If the key is taken, it names the other command and asks before moving it. Keys that wrap stay in their own column, each beside its ✖. The buttons are at least 24px. Copy Image's Ctrl+C is marked `(fixed)`, but other keys can be added. Never hard-code a shortcut in a label.

### Convert
A window that fits its content: what to convert, format, HDR, size, photo details and folder. A note explains what the selected format does with HDR. **Convert** is the one standard button in Selection Blue. The window then shows progress and Cancel, followed by a summary, any problems, **Show in Folder**, **Back to options** and **Done**, plus **Open Photo** for a single photo. If opening either fails, it says why. If hdrview is closed while converting, it offers **Keep converting** or **Stop and quit**.

### Gallery Tiles
Each tile shows the whole thumbnail and, if enabled, a centred one-line file name that shortens with `…`. Hovering shows the full name, and keyboard focus adds a 2px white outline. Tiles have accessible names.
- **Current:** Selection Blue background. The file name uses Selection Ice.
- **Hover:** Control Hover background, unless it's the current image.
- **Loading:** an inset Placeholder Grey square.
- **Failed:** a centred grey `?`.

### Image Info
Optional monospace text on an opaque Performance Ground background, showing the file name, then camera, lens, exposure, focal length, date and location, then format, HDR, decode, zoom and display details. Missing details are left out, and the panel is cut short if it doesn't fit. It covers part of the photo but doesn't change how the image is rendered.

### RAW Preview Status
While a preview stands in for a developed RAW, the top-right corner shows `SDR preview · developing HDR…` or `developing SDR…`. If developing fails, it says so. Settings can hide progress messages, but not failures. After a settings change, it shows `Previous version · updating RAW…` until the new version is ready. It uses 13px `text-overlay` text on the same background as image info. When image info is on, the message appears there instead.

### Performance Panel
A flat panel with large load-time and memory figures, small tables and a 60-second memory graph. RAM and swap are stacked, with a 1.5px white line for their total. Their labels use the same colours as the graph.

### Start Screen
`Open a photo or folder` appears above **Open File…** and **Open Folder…** buttons (150px × 32px), with shortcuts below. The buttons stack in narrow windows. Folder problems appear above in `text-hover`. Files can also be dropped here, but the screen doesn't mention it because not every compositor has been tested.

### Dropping Files
While files are dragged over the window, the image area gets a 2px white outline and `Drop to open` in the centre, on Performance Ground.

### Trash Question
`Move “name” to Trash?`, with **Cancel** and **Move to Trash**. It blocks everything else but doesn't dim the photo. Cancel is selected first, and one Esc cancels. Slideshows wait while it's open.

### Folder Message
If photos are already open, a folder problem appears at the top centre on Performance Ground, with **Open Another Folder…** and a close button. The current photo and view stay as they are. Hovering over the message shows the full path.

### Hints
When a bar is hidden, a message such as `Menu Bar hidden · Press M to show` appears at the bottom centre for 4 seconds, with the same background as image info. Hints stay under windows and above notices.

### Notices
Small messages with buttons on Performance Ground, with a 1px border and no shadow.
- **Undo:** `General reset` with **Undo**, at the bottom centre for 10 seconds or until another setting changes. It stays while it's hovered or its button is selected. With Settings open, it moves to the bottom of the app window, usually below Settings.
- **Conversion:** at the bottom right of the image area while the Convert window is closed, also in full screen. It shows `Converting 12/24`, then `Conversion done` for 10 seconds. `Conversion: 3 failed` stays until clicked. Clicking it opens Convert.

### Loading and Error Messages
18px Status Grey text on black, with each line centred: `Loading…`, or `Can't open <file>:` with the reason and what to do next. Error messages don't use a separate error colour. Use words such as `Left` for arrow keys, because the interface font has no arrow symbols.

### Motion
The app doesn't define its own interface transitions. egui handles interface animation, with a default `animation_time` of 0.2 seconds. Slideshow timing and animated image playback are viewing features, not interface motion.

## Do's and Don'ts

*These guidelines are based on the current interface. They aren't rules confirmed by the owner.*

### Do:
- **Do** keep the image area black or neutral grey, and its surrounding controls neutral.
- **Do** use egui's shared visuals for standard controls and colours before adding fixed values.
- **Do** use Selection Blue for selected controls, the current gallery image and the **Convert** button.
- **Do** keep tooltips with command names and shortcuts on symbol-only buttons.
- **Do** show HDR or SDR as text as well as colour, with separate photo and display statuses.
- **Do** put text over the photo on an opaque background.
- **Do** check interface changes in the running app, on both HDR and SDR displays when they affect the image or overlays.

### Don't:
- **Don't** put tints, gradients, rounded corners or shadows on the photo.
- **Don't** use HDR Amber for general emphasis, or RAM Blue and Swap Orange outside memory data.
- **Don't** add shadows to docked panels, gallery tiles, image info or the performance panel.
- **Don't** crop gallery thumbnails to fill their tiles.
- **Don't** treat the HTML/CSS previews in `.impeccable/design.json` as app code; they only approximate the egui interface.
