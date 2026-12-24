---
name: forge-dataviz
description: "Use this skill before writing any chart, graph, dashboard or data visualization - including a quick one - and whenever the user says chart, dashboard or data viz, or a UI cut contains data: it chooses the chart form for the data, the palette from the design system, accessibility and export, so visualizations read as one system. Not for a generic page layout (forge-ui-build), not for the design direction (forge-design-direction), not for general motion craft (forge-animate)."
---

# forge-dataviz

Not for a generic page layout (forge-ui-build), not for the design direction (forge-design-direction), not for general motion craft (forge-animate).

Board: the chart cut's evidence on the row.

For chart motion, use forge-animate.

A chart is **read by people and executed by you**. This skill turns "make it look good" into a procedure with checks, so the result is right by construction rather than by taste.

**The method is design-system-agnostic; the values come from forge's theme.** A design system supplies the parameters (its hue tokens, a categorical order, a diverging pair, a status palette, a texture, its surfaces, its filter components) and the method consumes them unchanged. Forge's reference instance is `references/forge-theme.md`, drawn from the `[client] theme` tokens in `client/src/theme.ts` and `forge.toml`: the chart surface is `--s1` (`#0d111a`), the text tokens are `--text`, `--muted` and `--dim`, and the mark colors are the theme's accent and status tokens. Do not pick values outside that token set.

> The single most important habit: **the color part is computable, so compute it.** Never eyeball whether a palette is colorblind-safe - run `scripts/validate_palette.js`.

## The procedure - do these in order

Color comes LAST. Most bad charts pick colors first.

1. **Pick the form.** What is the data's job - magnitude, identity, polarity, a single headline, change-over-time? The job picks the chart type, and sometimes the answer is *not a chart* (a stat tile or hero number). -> `references/choosing-a-form.md`
2. **Assign color by the job it does.** Categorical (identity), sequential (magnitude), diverging (polarity), or status (state) - each has one rule. Assign categorical hues in fixed order, never cycled. -> `references/color-formula.md`
3. **VALIDATE the palette - run the script, don't reason about Delta E.** Pass the theme hexes in the order they render and the chart surface:
   `node scripts/validate_palette.js "#61a0e0,#f47600,#4ec9c9" --mode dark --surface "#0d111a"`
   (the script lives under this skill's base directory; the Python twin `scripts/validate_palette.py` takes the same arguments). The theme is dark-only, so run `--mode dark --surface "#0d111a"`; a light chart is not a flip of these steps. It returns pass/fail on the lightness band, chroma floor, adjacent-pair CVD separation, the normal-vision floor, and contrast. Fix anything that FAILs before continuing; the theme's own measured results and caps are in `references/forge-theme.md`.
4. **Apply mark specs & spacers.** Thin marks, 4px rounded data-ends anchored to the baseline, 2px lines, >=8px markers, a 2px surface gap between fills (stacked segments and adjacent bars alike) and a 2px surface ring (in the `--s1` surface color) on overlapping marks, selective direct labels. -> `references/marks-and-anatomy.md`
5. **Add the hover layer - by default.** An HTML/SVG chart *is* interactive; ship a crosshair+tooltip on line/area and a per-mark hover tooltip on bar/dot/cell. The only form that skips it is a bare stat tile with no plot. Hit targets bigger than the mark; filters in one row above the charts. -> `references/interaction.md`
6. **Final accessibility pass.** For >= 2 series a legend is always present and <= 4 are also direct-labeled (a single series needs no legend box - the title names it), so identity is never color-alone; a table view exists; dark mode is **selected** - its own steps from the same tokens, validated against the `--s1` surface; texture is available for the CVD/print/forced-colors case.
7. **Render it and look at it.** The validator checks color, not layout - open or screenshot the output and eyeball it for label collisions, geometry, and overflow before calling it done.

Then check the result against **`references/anti-patterns.md`** - it is the catalog of what goes wrong. If your chart matches an entry, it's wrong.

## Non-negotiables (true in every design system)

- **Assign categorical hues in fixed order, never cycled.** Past the validated slots a series never gets a generated hue - it folds into "Other," small multiples, or composite encoding.
- **One axis.** Never a dual-axis chart (two y-scales). Two measures of different scale -> two charts, small multiples, or indexed to a common base. *(This is the #1 chart mistake - see anti-patterns.)*
- **Color follows the entity, never its rank.** A filter that changes the series count must not repaint the survivors.
- **Sequential = one hue, light->dark. Diverging = two hues + a neutral gray midpoint.** Never a rainbow; never a hue at the diverging midpoint.
- **Run the validator before shipping any categorical palette.** CVD Delta E >= 8 is the target (OKLab x100); 6-8 is a floor that is legal ONLY with secondary encoding. A normal-vision floor below 15 is a hard FAIL - full-color readers can't tell the pair apart; re-step it on the adjacent pairlist (secondary encoding does not excuse this one); under `--pairs all` cut series or facet instead - see check 4. A contrast WARN obligates visible labels or a table view - it is not dismissable.
- **Thin marks; a legend always present for >= 2 series (none for one), with selective direct labels (never a number on every point); recessive grid/axes.**
- **Text wears text tokens, never the series color** - values, labels, and legends stay in `--text`, `--muted` or `--dim`; a colored mark beside them carries identity.
- **Status colors are reserved** (`--ok`, `--warn`, `--hot`, `--bad` for good/warning/serious/critical) and never reused for "series 4"; they ship with an icon + label, never color alone.

## Theme mapping

The token map lives in `references/forge-theme.md`; the values are `client/src/theme.ts`'s dark set and every surface reads them through the theme tokens, not raw hexes.

| Role | Theme tokens |
|---|---|
| Chart surface | `--s1` (`#0d111a`); page plane `--bg` (`#04050a`) |
| Text | primary `--text`, secondary `--muted`, muted `--dim` |
| Gridline / axis | hairline `--line`; control boundary `--ctl` |
| Categorical series | fixed order `--blue`, `--accent`, `--teal` (validated adjacent); see `forge-theme.md` for the cap |
| Sequential | `--blue`, stepped toward `--s1` |
| Diverging | `--accent` <-> `--blue`, neutral midpoint `--line`/`--s3` |
| Status | good `--ok`, warning `--warn`, serious `--hot`, critical `--bad` |
| Selected / highlight ground | `--sel` |

## Reference files

| File | What it answers |
|------|-----------------|
| `references/choosing-a-form.md` | Which chart type / is it even a chart? |
| `references/color-formula.md` | The four jobs, the six checks, snap-to-passing |
| `references/marks-and-anatomy.md` | Mark specs, spacers, labels, figures, hero number |
| `references/interaction.md` | Tooltips & hover, filters & time ranges |
| `references/components.md` | The pieces a chart is made of - build each in plain HTML |
| `references/anti-patterns.md` | **What goes wrong - check every chart against this** |
| `references/forge-theme.md` | **The reference palette instance** - every parameter from the `[client] theme` tokens, with the measured validator results |
| `scripts/validate_palette.js` | Runnable six-checks validator (run it; don't eyeball) |
| `scripts/validate_palette.py` | The Python twin of the validator |
