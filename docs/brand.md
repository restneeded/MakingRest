# Brand notes

These notes keep the UI close to the look of [rest.ac](https://rest.ac) without copying that site's copy.

## Palette

Warm grey, almost monochrome, with no accent color. The values are the CSS variables at the top of `crates/makingrest-app/ui/src/style.css`: dark in `:root`, light under `data-theme="light"`. Both themes use the same roles. Use `--err` only for actual errors.

## Type

* Headings: Instrument Serif, weight 400, slightly tight (`letter-spacing` around `-0.025em`).
* Body and UI: Manrope, weights 300 to 700.
* Small labels: Manrope at 11 or 12px, weight 500, uppercase, tracked `0.20em` to `0.24em`, in the muted color.

MakingRest is a typographic mark. Do not invent a pictorial logo.

Both families are under the SIL Open Font License. Use the official releases, not files copied from rest.ac. The SVG banners in `docs/assets` use outlined glyphs so GitHub can render them without a webfont.

## Layout and feel

Hairline rules, nearly square corners, and quiet invert buttons (ink fill, background colored text on hover). Shadows are soft and rare. Motion is short and eased.

## Voice

Plain, specific, and short. Say what the thing does and what it does not do. No filler, emoji, or claims the code cannot back up. In prose, do not use em dashes, en dashes, or hyphens as dashes.

## Product UI

The app is a workspace, not an editorial page. Use short headings and labels, and put essential actions first. Keep advanced setup collapsed, and show explanations only for errors, unfamiliar advanced options, or on demand through tooltips.

Do not add page ledes, feature tours, stat cards, tool inventories, navigation numerals, secondary brand text, or instructional paragraphs beneath ordinary controls. Do not maintain a second provider catalog or a duplicate browser for the same records.
