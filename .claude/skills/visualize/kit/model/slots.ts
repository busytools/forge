import type { Sim, SlotStyle, VoiceLink } from "./types.ts";
import { fact } from "./facts.ts";
import { formatFact } from "./units.ts";

const STYLES: readonly SlotStyle[] = ["unit", "bare", "words", "about", "atleast", "atmost"];

export interface RenderedText {
  /** The text with slots resolved and `[phrase|part]` markers stripped to the phrase. */
  text: string;
  slotCount: number;
  /** One link per marker, with its character share of the final text. */
  links: VoiceLink[];
}

/**
 * Resolve one `{path}` or `{path:style}` slot against the model.
 * A missing path or an unknown style is an error naming it.
 */
function renderSlot(spec: string, sim: Sim): string {
  const colon = spec.indexOf(":");
  let path = spec;
  let style: SlotStyle = "unit";
  if (colon >= 0) {
    path = spec.slice(0, colon);
    const name = spec.slice(colon + 1).trim();
    if (!STYLES.includes(name as SlotStyle)) {
      throw new Error(`slot {${spec}}: unknown style "${name}"; use ${STYLES.join(", ")}`);
    }
    style = name as SlotStyle;
  }
  if (path.length === 0) throw new Error(`slot {${spec}}: the path is empty`);
  return formatFact(fact(sim, path), style);
}

function renderSlotsOnly(raw: string, sim: Sim): { text: string; slotCount: number } {
  let text = "";
  let slotCount = 0;
  let i = 0;
  while (i < raw.length) {
    const ch = raw.charAt(i);
    if (ch === "{") {
      const close = raw.indexOf("}", i + 1);
      if (close > i) {
        text += renderSlot(raw.slice(i + 1, close), sim);
        slotCount += 1;
        i = close + 1;
        continue;
      }
    }
    text += ch;
    i += 1;
  }
  return { text, slotCount };
}

/**
 * Resolve every slot and strip every `[phrase|part]` marker in one pass.
 * The link windows are character shares of the final, fully resolved text,
 * so a slot that expands inside a phrase still lands its window correctly.
 */
export function renderText(raw: string, sim: Sim): RenderedText {
  let text = "";
  let slotCount = 0;
  const spans: { part: string; start: number; end: number }[] = [];
  let i = 0;
  while (i < raw.length) {
    const ch = raw.charAt(i);
    if (ch === "{") {
      const close = raw.indexOf("}", i + 1);
      if (close > i) {
        text += renderSlot(raw.slice(i + 1, close), sim);
        slotCount += 1;
        i = close + 1;
        continue;
      }
    }
    if (ch === "[") {
      const close = raw.indexOf("]", i + 1);
      if (close > i) {
        const inner = raw.slice(i + 1, close);
        const bar = inner.indexOf("|");
        if (bar > 0) {
          const phrase = inner.slice(0, bar);
          const part = inner.slice(bar + 1).trim();
          const start = text.length;
          const rendered = renderSlotsOnly(phrase, sim);
          text += rendered.text;
          slotCount += rendered.slotCount;
          if (part.length > 0) spans.push({ part, start, end: text.length });
          i = close + 1;
          continue;
        }
      }
    }
    text += ch;
    i += 1;
  }
  const length = text.length;
  const links: VoiceLink[] = spans.map((span) => ({
    part: span.part,
    startFraction: length === 0 ? 0 : span.start / length,
    endFraction: length === 0 ? 0 : span.end / length,
  }));
  return { text, slotCount, links };
}
