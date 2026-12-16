# Branding

The OpenCompose mark combines an open ring, a note with a leaf-shaped flag,
and two short resonance lines. The same vector drawing supplies the in-app
mark and the desktop and web icons.

## Toolbar mark

- `src/assets/logo/mark.svg` is the source artwork. The toolbar, onboarding,
  and workspace chooser use it as an alpha mask. The default themes share
  a copper mark through `--logo-ink`. Other palettes use the foreground or
  accent of their own surface. The first-run wave animates once, respects
  reduced motion and does not represent a percentage of startup work.
- The toolbar draws the mark at 30 px. The vector stays sharp at different UI
  scales and on high-density displays.
- Window chrome: the window uses an **overlay title bar** (`titleBarStyle:
  "Overlay"`, `hiddenTitle: true`, traffic lights at 16/14), so there is no
  native title strip and no boundary above the toolbar — the bar's own surface
  runs to the top edge and the traffic lights float over it. Drag the window
  from the toolbar background or the brand block. The brand uses
  `data-tauri-drag-region="deep"` so the mark and title are draggable too.
- Placement: the wordmark lives in a **top-left block that spans the toolbar
  height plus the timeline ruler** (`--toolbar-height + --ruler-height`, the
  width of the track-header column), so the mark has room under the traffic
  lights. On macOS the top inset compensates for webview zoom. The mark
  precedes the name in a single flex row. The block is positioned in
  `.daw-root` and the toolbar starts at its right edge.
- Window title: `OpenCompose - <project name>` (`appTitle()` in
  `src/stores/branding.ts`) is drawn centred in the status bar.

## Wordmark type

- Face: **Quicksand** (SIL OFL 1.1), bundled as
  `src/assets/fonts/quicksand-latin.woff2` with its `OFL.txt` next to it and
  declared through `@font-face` / `--font-brand`. The OFL text ships in the
  app's third-party notices. The font is available offline.
- The toolbar wordmark uses weight 600 at 18 px with −0.03em tracking.
  Below 900 px, the name shrinks to fit the narrower track header.
  The splash and first-run guide use the same face and weight.

## Default themes

The light and dark defaults retain the `ivory` and `graphite` CSS keys.
Keep the Preferences swatches in `stores/theme.ts` in sync with the canvas,
surface, accent and secondary accent in `styles/daw/tokens.css`. The selected
placement has a reversed title tinted with the clip or track color over a
neutral thumbnail surface. At narrow widths a short bar replaces the title.
A dashed frame indicates keyboard focus. A project color overrides the theme
in both the timeline and mixer.

## App launcher

The launcher draws the same mark in ink (`#1b1c20`) on a paper plate
(`#f6f4ef`). The plate has no hue, so the icon sits quietly next to other
apps in a dock or taskbar, and the mark stays legible at 16 px.
`src-tauri/icons/` contains the macOS ICNS, multi-size Windows ICO, Linux PNGs,
and Windows tiles. The web assets are the favicon and Apple touch icon in
`public/`.

Run `python3 docs/brand/make-app-icons.py` from the repository root after
installing the frontend dependencies. The script uses the bundled Tauri CLI
to rasterize the vector and Pillow and macOS `iconutil` to generate the icon
set. macOS and Linux use the padded plate. Windows and web use a larger plate
to keep the mark legible at small sizes.

## Documentation site

Both books share `docs/theme/`, which overrides only three parts of mdBook's
default theme:

- `favicon.svg` and `favicon.png` are the launcher icon at tab size.
- `brand.css` draws the mark before the book title as a mask, so it takes the
  text colour of the reader's chosen theme.
- `lang-switch.js` adds a link to the other language to the menu bar. It
  opens the same page in the other book when a translation exists and the
  other book's front page otherwise.

When the mark changes, regenerate the app icons, then copy the new path data
into `favicon.svg` and the data URI in `brand.css`.
