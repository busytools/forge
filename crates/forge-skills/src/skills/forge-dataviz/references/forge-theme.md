# Forge theme

This is the **reference instance** of the data-viz method for forge: the parameter
values drawn from the `[client] theme` tokens in `client/src/theme.ts` (the
`DARK` mapping) and `forge.toml`'s `[client] theme` key. The rest of the skill is
system-agnostic; the values here are forge's, and every page reads them through
the theme tokens rather than raw hexes.

**Forge ships one dark palette.** There is no light mode to validate or flip to:
every run uses `--mode dark --surface "#0d111a"`.

## How to use these values

In the client's page, reference the theme's CSS custom properties directly
(`var(--s1)`, `var(--blue)`, `var(--text)`). In a standalone HTML export, copy the
token block you use into a local `<style>` block, so the chart is written against
roles rather than raw hex:

```css
.viz-root {
  --surface-1: #0d111a;   /* --s1, the chart surface */
  --text-primary: #c9d1d9; /* --text */
  --text-secondary: #8f98a8; /* --muted */
  --grid: #222a3c;         /* --line */
  --series-1: #61a0e0;     /* --blue, categorical slot 1 */
  --series-2: #f47600;     /* --accent, categorical slot 2 */
  --series-3: #4ec9c9;     /* --teal, categorical slot 3 */
}
```

## Categorical palette

The **fixed order** is the theme's blue, accent and teal, assigned in sequence and
never cycled. These are the validated adjacent-pair slots:

| Slot | Token | Hex |
|---|---|---|
| 1 | `--blue` | `#61a0e0` |
| 2 | `--accent` | `#f47600` |
| 3 | `--teal` | `#4ec9c9` |

Validated on the dark chart surface `--s1` (`#0d111a`) with
`--mode dark --surface "#0d111a"`:

- **CVD separation**: PASS - worst adjacent pair (teal and accent) Delta E **19.1**
  under deutan, tritan 31.8 (target >= 8).
- **Normal-vision floor**: PASS - worst adjacent pair Delta E **28.5** (>= 15).
- **Chroma floor**: PASS - all three >= 0.10 (closed values: blue 0.69 L, accent
  0.702 L, teal 0.768 L).
- **Contrast vs surface**: PASS - all three >= 3:1 (blue 6.84:1, accent 6.69:1,
  teal 9.46:1 on `--s1`).
- **Lightness band**: FAIL on the validator's dark band (0.48-0.67) - the theme's
  accent tokens are bright UI steps at OKLCH L 0.69-0.77, not chart-band steps.
  The theme is the source of truth, so the tokens are used unchanged; if a chart
  ever needs a band-passing palette, derive darker steps from the same hue
  families rather than inventing new ones, and re-run the validator.

**Cap at three series.** `--violet` (`#b79ae0`) is the theme's fourth accent, but
it fails the floors against the first three: adjacent only to teal it is
normal-vision 17.4 while CVD 5.8; adjacent to blue it is normal-vision 10.9 and
CVD 1.3; the 12.9 figure is the blue-teal all-pairs floor. So it is not a
validated categorical slot. A fourth series folds into "Other," small multiples,
or composite encoding instead.

**All-pairs forms cap at two.** For scatter, bubble, choropleth and small
multiples pass `--pairs all`: `--blue` and `--accent` validate at CVD Delta E
24.6 / normal-vision 29.4, and no three-token subset of the theme's accents clears
both floors. Past two series, fold to "Other" or facet.

## Sequential hue

Default single hue: **blue** (`--blue`), stepped toward the chart surface `--s1`,
light->dark in the CSS sense of more saturated = more magnitude. Use `color-mix`
on the tokens so no values leave the theme:

```css
--seq-1: color-mix(in oklab, var(--blue) 20%, var(--s1));
--seq-2: color-mix(in oklab, var(--blue) 40%, var(--s1));
--seq-3: color-mix(in oklab, var(--blue) 60%, var(--s1));
--seq-4: color-mix(in oklab, var(--blue) 80%, var(--s1));
--seq-5: var(--blue);
```

For **ordinal** ramps (discrete ordered marks - funnel stages, tiers), the step
nearest the surface must still clear 2:1. Check the rendered steps with
`--ordinal` (the validator's categorical six fail a correct ramp by design). When
a second sequential context appears at once, use `--teal` for it as its own
one-hue ramp.

## Diverging pair

**`--accent` <-> `--blue`** - warm/cool poles that read as opposite. Neutral
midpoint is the theme's hairline gray (`--line` `#222a3c`, or `--s3` `#1b2130`).
Equal step count per arm. (Two cool hues were rejected - both read as the same
side and the midpoint does not read as "nothing".)

## Status palette (fixed - never themed for series)

| role | token | hex | contrast vs `--s1` |
|---|---|---|---|
| good | `--ok` | `#82c76b` | 9.29 |
| warning | `--warn` | `#c9a13b` | 7.77 |
| serious | `--hot` | `#ffb058` | 10.43 |
| critical | `--bad` | `#e0683e` | 5.59 |

All four clear 3:1 on the chart surface and stay distinct from the categorical
slots. They are reserved for state and always ship with an icon + label, never
color alone; a status token is never "series 4".

## Texture fill (the accessibility channel)

One hand-drawn **"Lines"** fill, used at **45° and its 135° mirror only**. Inked
tone-on-tone (a step from the fill's own ramp). On value scales it is *ordered*
(rotation steps with magnitude; arm angle carries the diverging sign). Triggered
by the accessibility setting, print, or `forced-colors` - never decorative, never
on by default.

## Surfaces (for the validator)

- Chart surface: `--s1` `#0d111a` (the validator's `--surface`)
- Page plane: `--bg` `#04050a`
- Raised planes: `--s2` `#141926`, `--s3` `#1b2130`
- Selection ground: `--sel` `#20140a`

Run every chart palette against the surface the chart actually renders on:
`--mode dark --surface "#0d111a"`. A chart on a raised card uses `--s2` as its
surface and re-runs the contrast check against `#141926`.

## Chart chrome & ink

| Role | Token | Hex |
|---|---|---|
| Chart surface | `--s1` | `#0d111a` |
| Page plane | `--bg` | `#04050a` |
| Primary ink | `--text` | `#c9d1d9` |
| Secondary ink | `--muted` | `#8f98a8` |
| Muted axis/labels | `--dim` | `#788294` |
| Gridline (hairline) | `--line` | `#222a3c` |
| Axis / control boundary | `--ctl` | `#516590` |
| Selection ground | `--sel` | `#20140a` |
| Accent / emphasis | `--accent` | `#f47600` |
| Delta up good | `--ok` | `#82c76b` |
| Delta down bad | `--bad` | `#e0683e` |

Text never wears a series hue: values, labels, legends and axes stay on `--text`,
`--muted` and `--dim`.

## Filter controls

Filters are standard UI, not chart components - the chart layer only adds the
composition rules in `interaction.md`. A date-range control is a list of preset
rows (today, last 7/30/90 days, month-to-date) with selection marked by a 16px
bold check, hover as a ghost wash, and custom range behind a hairline in the
footer. Dimension filters are a standard combobox. Controls on `--s1` use `--ctl`
for the mark and `--sel` for the selected option row.

## Typeface & figures

Everything - including the hero figure - stays in the `[client] font` stack (the
theme's UI sans; built-in `"Fira Code", system-ui, -apple-system, "Segoe UI",
sans-serif`). No display or serif face anywhere. Large standalone numbers (hero
figure, stat-tile values) use the default proportional figures; reserve
`font-variant-numeric: tabular-nums` for columns that must align vertically
(table rows, axis ticks).
