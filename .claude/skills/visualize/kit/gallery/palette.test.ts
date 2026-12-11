import { describe, it } from "node:test";
import assert from "node:assert/strict";
import {
  ACCENT_HEXES,
  classifyPalette,
  isAccentColor,
  normalizeColor,
  type PaletteNode,
} from "./palette.ts";

function node(overrides: Partial<PaletteNode> = {}): PaletteNode {
  return {
    kind: "3d",
    id: "part",
    fill: null,
    stroke: null,
    structural: true,
    focused: false,
    flow: false,
    ...overrides,
  };
}

describe("palette: color normalization", () => {
  it("reads short and long hex, ignoring alpha", () => {
    assert.equal(normalizeColor("#E05A1E"), "#e05a1e");
    assert.equal(normalizeColor("#e51"), "#ee5511");
    assert.equal(normalizeColor("#e05a1eff"), "#e05a1e");
    assert.equal(normalizeColor("  #2563EB  "), "#2563eb");
  });

  it("reads rgb and rgba forms", () => {
    assert.equal(normalizeColor("rgb(224, 90, 30)"), "#e05a1e");
    assert.equal(normalizeColor("rgba(224, 90, 30, 0.5)"), "#e05a1e");
    assert.equal(normalizeColor("rgb(224 90 30 / 50%)"), "#e05a1e");
    assert.equal(normalizeColor("rgb(100% 0% 0%)"), "#ff0000");
  });

  it("returns null for absent, transparent and unreadable values", () => {
    assert.equal(normalizeColor(null), null);
    assert.equal(normalizeColor(undefined), null);
    assert.equal(normalizeColor(""), null);
    assert.equal(normalizeColor("none"), null);
    assert.equal(normalizeColor("transparent"), null);
    assert.equal(normalizeColor("var(--ink)"), null);
  });

  it("matches only the five accent tokens", () => {
    for (const accent of ACCENT_HEXES) {
      assert.equal(isAccentColor(accent), true, accent);
    }
    assert.equal(isAccentColor("#e05a1f"), false);
    assert.equal(isAccentColor("#f7f6f2"), false);
    assert.equal(isAccentColor("rgb(224, 90, 31)"), false);
  });
});

describe("palette: classifier", () => {
  it("passes mono structural fills and strokes", () => {
    const nodes = [
      node({ fill: "#f7f6f2", stroke: "#2d3036" }),
      node({ kind: "2d", fill: "#ebe9e2" }),
    ];
    assert.deepEqual(classifyPalette(nodes), []);
  });

  it("flags an accent fill on unfocused structure", () => {
    const violations = classifyPalette([
      node({ id: "plate", fill: "#e05a1e" }),
    ]);
    assert.deepEqual(violations, [
      { kind: "3d", id: "plate", property: "fill", color: "#e05a1e" },
    ]);
  });

  it("flags an accent stroke on unfocused structure", () => {
    const violations = classifyPalette([
      node({ kind: "2d", id: "rail", stroke: "rgb(37, 99, 235)" }),
    ]);
    assert.deepEqual(violations, [
      { kind: "2d", id: "rail", property: "stroke", color: "#2563eb" },
    ]);
  });

  it("flags both a fill and a stroke when both are accents", () => {
    const violations = classifyPalette([
      node({ id: "both", fill: "#0d9488", stroke: "#d69624" }),
    ]);
    assert.deepEqual(
      violations.map((violation) => violation.property),
      ["fill", "stroke"],
    );
  });

  it("exempts a focused element", () => {
    assert.deepEqual(
      classifyPalette([node({ id: "focused", fill: "#ef4444", focused: true })]),
      [],
    );
  });

  it("exempts a flow element", () => {
    assert.deepEqual(
      classifyPalette([node({ id: "flow", fill: "#ef4444", flow: true })]),
      [],
    );
  });

  it("exempts labels, which are not structure", () => {
    assert.deepEqual(
      classifyPalette([
        node({ id: "label", fill: "#e05a1e", structural: false }),
      ]),
      [],
    );
  });

  it("reports a repeated violation once", () => {
    const violations = classifyPalette([
      node({ id: "plate", fill: "#e05a1e" }),
      node({ id: "plate", fill: "#e05a1e" }),
    ]);
    assert.equal(violations.length, 1);
  });
});
