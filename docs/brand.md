# Brand notes

These notes exist so the UI stays close to the look of [rest.ac](https://rest.ac) without copying any of that site's client facing copy. The palette, type, and tone below were taken from the public rest.ac stylesheet and markup in December 2026.

## Palette

The site is warm grey, almost monochrome. There is no accent color in the main theme. Light and dark both use the same roles.

Light:

* Background `--bg`: `#F7F7F5` (also the theme color in the HTML)
* Recessed background `--bg-2`: `#F0F0EC`
* Panel `--panel`: `#FFFFFF`
* Ink `--ink`: `#111111`
* Secondary ink `--ink-2`: `#33332F`
* Tertiary ink `--ink-3`: `#4A4A46`
* Muted `--mute`: `#6F6F6B`
* Hairline `--line`: `#E2E1DD`
* Stronger hairline `--line-2`: `#CFCEC9`
* Inverted fill `--invert-bg`: `#111111`
* Inverted ink `--invert-ink`: `#F7F7F5`

Dark (`prefers-color-scheme: dark`, or a `data-theme="dark"` override):

* Background `--bg`: `#0B0B0C`
* Recessed background `--bg-2`: `#101012`
* Panel `--panel`: `#141416`
* Ink `--ink`: `#F2F2F0`
* Secondary ink `--ink-2`: `#CFCFCA`
* Tertiary ink `--ink-3`: `#B4B4AF`
* Muted `--mute`: `#8C8C88`
* Hairline `--line`: `#232326`
* Stronger hairline `--line-2`: `#34343A`
* Inverted fill `--invert-bg`: `#F2F2F0`
* Inverted ink `--invert-ink`: `#0B0B0C`

Form errors on the site use `#b3261e` in light and `#f2b8b5` in dark. Use those only for actual errors.

## Type

* Display and headings: Instrument Serif, weight 400, with an italic of the same weight. Fallback is Georgia, then Times New Roman. Headings are slightly tight (`letter-spacing` around `-0.025em`).
* Body and UI: Manrope, variable weights 300 to 700. Fallback is `system-ui`, then `-apple-system`, then Segoe UI.
* Small labels and eyebrows: Manrope at 11 or 12px, weight 500, uppercase, with wide tracking (`letter-spacing` around `0.20em` to `0.24em`) in the muted color.

The rest.ac wordmark is type only: the word "Rest" in Instrument Serif, then a small uppercase "Services" in Manrope. MakingRest should stay typographic as well. Do not invent a pictorial logo.

Both families are under the SIL Open Font License. For app UI, use official releases of those fonts. Do not copy the font files off rest.ac. The SVG banners in `docs/assets` use outlined glyphs so GitHub can render them without shipping a webfont.

## Layout and feel

The site is editorial more than "product." A wide wrap (1296px), generous padding, plenty of empty space, hairline rules, and quiet invert buttons (ink fill, background colored text on hover). Shadows are soft and rare. Corners stay nearly square. Motion, when it exists, is short and eased.

## Voice

Plain, specific, and short. Say what the thing does and what it does not do. Do not lean on filler words, emoji, or claims the code cannot back up. Prefer short sentences. In prose, do not use em dashes, en dashes, or hyphens as dashes.

## Product UI

The app is a workspace, not an editorial page. Use short headings and labels. Do not add page ledes, feature tours, stat cards, tool inventories, navigation numerals, secondary brand text, or instructional paragraphs beneath ordinary controls. Put essential actions first. Keep advanced setup collapsed and show explanations only for errors, unfamiliar advanced options, or on demand through tooltips. Do not maintain a second provider catalog or a duplicate browser for the same records.
