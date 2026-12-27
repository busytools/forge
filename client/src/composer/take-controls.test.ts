// @vitest-environment jsdom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, describe, expect, it } from 'vitest';

import { stubDictation } from '../session/testing/palette-voice.svelte';
import { cssRules } from '../testing/css';
import { RAW_SHEET as SHEET, sheetRuleSlice as rule } from '../testing/sheet';
import DictateControl from './DictateControl.svelte';
import TakeCard from './TakeCard.svelte';

/**
 * The take row at a phone width under a finger, where the way out sat on the
 * microphone (#2842).
 *
 * **Read off the sheet, because jsdom performs no layout.** What this computes
 * is the engine's own arithmetic for this row: the controls at their finger
 * floor, the card the field gives up beside them, and the width the card's
 * readings need at the ladder step its container fires. The rects themselves
 * were measured in the app at 390x844 with `pointer: coarse`, and the pull
 * request carries those numbers.
 */

let app: Record<string, unknown> | null = null;

afterEach(async () => {
  if (app !== null) await unmount(app);
  app = null;
  document.body.innerHTML = '';
});

/**
 * The reported phone, and the 320px floor this check holds the row to. The
 * client sets no minimum window width, so 320 is the smallest common Android
 * phone's CSS width rather than a bound the app enforces.
 */
const PHONES = [390, 320];
/** The finger floor `.mic`, `.voice`, `.stop` and `.send` take under a coarse pointer. */
const FLOOR = 44;
/** The controls on the row while a turn runs: mic, voice, stop, and the send a draft adds. */
const CONTROL_COUNTS = [3, 4];

/** A declaration's length in pixels, from the rule's own text. */
function pixels(declared: string, property: string): number {
  const text = new RegExp(`(?:^|[;{])\\s*${property}:\\s*([\\d.]+)px`).exec(declared)?.[1];
  expect(text, `${property} is not a length in ${declared}`).toBeDefined();
  return Number(text);
}

/** The four sides of a padding shorthand, its two-value form expanded. */
function sides(declared: string): { top: number; right: number; bottom: number; left: number } {
  const text = /padding:\s*([^;]+)/.exec(declared)?.[1] ?? '';
  const [first, second, third, fourth] = text.trim().split(/\s+/).map(Number.parseFloat);
  if (first === undefined) throw new Error(`padding is empty in ${declared}`);
  if (second !== undefined && third === undefined && fourth === undefined) {
    return { top: first, right: second, bottom: first, left: second };
  }
  if (second !== undefined && third !== undefined && fourth === undefined) {
    return { top: first, right: second, bottom: third, left: second };
  }
  if (second !== undefined && third !== undefined && fourth !== undefined) {
    return { top: first, right: second, bottom: third, left: fourth };
  }
  throw new Error(`padding is not a shorthand in ${declared}`);
}

/** The declarations of every `(pointer: coarse)` block, joined. */
function coarse(): string {
  return [...SHEET.matchAll(/@media \(pointer: coarse\) \{\n([\s\S]*?)\n\}/g)]
    .map((match) => match[1])
    .join('\n');
}

/**
 * The width the card's readings need at the ladder step a container of
 * `container` fires.
 *
 * The numbers are the sheet's ladder comment: fit points measured in the real
 * engine by two independent rigs agreeing within 0.2px. Restated here so a
 * change on either side of the comparison is visible, and the sheet's own
 * steps are checked against them before the arithmetic runs.
 */
const LADDER = [
  { step: 505, needs: 506 },
  { step: 456, needs: 457 },
  { step: 330, needs: 331 },
  { step: 266, needs: 267 },
  { step: 195, needs: 196 },
  { step: 124, needs: 124 },
] as const;

function readingsWidth(container: number): number {
  for (const row of LADDER) {
    if (container > row.step) return row.needs;
  }
  return 52.5;
}

describe('the take row at a phone width under a finger', () => {
  it('keeps the way out off the mic, with a finger target on each', () => {
    // The ladder this test computes from is the sheet's: a moved step or a
    // deleted arm would otherwise make the arithmetic describe a card that is
    // not on the page.
    const steps = [...SHEET.matchAll(/@container \(max-width: (\d+)px\) \{ \.tc /g)].map((match) =>
      Number(match[1]),
    );
    expect(steps, 'the card ladder moved off the widths this check computes from').toEqual(
      LADDER.map((row) => row.step),
    );

    const media = coarse();
    expect(media, 'the mic lost the finger target it takes with the row').toMatch(
      /\.mic, \.voice, \.send, \.stop \{ min-height: 44px; min-width: 44px; \}/,
    );
    expect(media, 'the way out lost its 44px target').toMatch(
      /\.tc \.x::after \{[^}]*width: 44px; height: 44px;/,
    );
    expect(media, 'the way out grows right, into the mic it shares the row with').toMatch(
      /\.takeline \.tc \.x::after,[^{]*\{[^}]*right: 0;/,
    );

    const rowGap = pixels(rule('.line'), 'gap');
    const ctlGap = pixels(rule('.ctls'), 'gap');
    const pad = sides(rule('.surf .slot > .line'));
    const border = pixels(rule('.surf'), 'border');

    for (const phone of PHONES) {
      for (const controls of CONTROL_COUNTS) {
        const surface = phone - 2 * border;
        const controlsWidth = controls * FLOOR + (controls - 1) * ctlGap;
        const card = surface - pad.left - pad.right - rowGap - controlsWidth;
        // The nearest container the ladder measures is the card when the
        // sheet makes one, and the surface it sits in when it does not.
        const container = /container-type:\s*inline-size/.test(rule('.tc')) ? card : surface;
        const needs = readingsWidth(container);
        expect(
          needs,
          `${phone}px with ${controls} controls: the readings run out of the ${card}px card ` +
            'and over the mic beside it',
        ).toBeLessThanOrEqual(card + rowGap);
      }
    }
  });

  /**
   * **The card is the ladder's container in every mount, not just the
   * composer's.** The dock's words row, the takeover bar's note row, the
   * review and document word lines all draw the same card; the review and
   * document rows are the `.line` shape the first case already covers, and
   * the other two measure their own rows here. The intended consequence at a
   * phone: the narrow steps drop the readings a card has no room for, while
   * the state word stays with the dot and the way out; the 430px mounts,
   * which have the room, keep the readings.
   */
  it('measures the dock and the bar cards by the card, not the surface', () => {
    expect(
      rule('.tc'),
      'the container is scoped to one mount, so the others measure the surface again',
    ).toContain('container-type: inline-size');
    expect(SHEET, 'the ladder lost its 330px step').toMatch(
      /@container \(max-width: 330px\) \{ \.tc \.ready, \.tc \.count \{ display: none; \} \}/,
    );
    const phase = rule('.tc .phase');
    expect(phase, 'the state word is still hidden at the 330px step').toContain('display: block');
    expect(phase, 'the state word cannot shrink into the room its controls leave').toContain(
      'min-width: 0',
    );
    expect(phase, 'an over-long state word overflows the card').toContain(
      'text-overflow: ellipsis',
    );

    const border = pixels(rule('.surf'), 'border');
    const dockPad = sides(rule('.dock'));
    const dockGap = pixels(rule('.dock .qrow'), 'gap');
    const barPad = sides(rule('.hf-ask'));
    const barGap = pixels(rule('.hf-ask'), 'gap');
    // The dock is a lane of the surface; the shared deck spans the window.
    const cards = (phone: number): { dock: number; bar: number } => ({
      dock: phone - 2 * border - dockPad.left - dockPad.right - dockGap - FLOOR,
      bar: phone - barPad.left - barPad.right - barGap - FLOOR,
    });

    for (const phone of PHONES) {
      const drawn = cards(phone);
      for (const [where, card] of [
        ['dock', drawn.dock],
        ['bar', drawn.bar],
      ] as const) {
        expect(
          readingsWidth(card),
          `${phone}px ${where}: the readings overflow the ${card}px card`,
        ).toBeLessThanOrEqual(card);
        expect(
          card,
          `${phone}px ${where}: the count step does not fire on a card this narrow`,
        ).toBeLessThanOrEqual(330);
      }
    }

    const wide = cards(430);
    for (const [where, card] of [
      ['dock', wide.dock],
      ['bar', wide.bar],
    ] as const) {
      expect(card, `430px ${where}: the count leaves a card that has room for it`).toBeGreaterThan(
        330,
      );
    }
  });

  /**
   * **The live mic's orange is pinned, not just its class.** A row that keeps
   * `on` but loses the colour rule draws a dim mic while the take runs, so
   * an assertion message that claims the orange needs the rule behind it.
   */
  it('keeps the live mic hot on the words row and the two card rows', () => {
    expect(rule('.dock .qrow.on .mic'), 'the words row lost its hot mic').toContain(
      'color: var(--hot)',
    );
    expect(SHEET, 'the share row and the send-back row lost their hot mic').toMatch(
      /\.share-page \.acts\.on \.mic,\s*\.dock \.sendback\.on \.mic \{[^}]*color: var\(--hot\);/,
    );
  });

  /**
   * **The palette and the Files filter's own rows carry their hot mic.** Both
   * are take rows of their own (their `takeline` class reuses the shared card
   * rules), so each needs the orange a live row draws; and the palette's
   * search input keeps its 44px floor under a finger.
   */
  it('keeps the palette and filter row mics hot, and the palette input at the finger floor', () => {
    expect(rule('.pal .pin.on .mic'), 'the palette row lost its hot mic').toContain(
      'color: var(--hot)',
    );
    expect(rule('.files-filterrow.on .mic'), 'the files filter row lost its hot mic').toContain(
      'color: var(--hot)',
    );
    const palette = cssRules(SHEET).find(
      (candidate) =>
        candidate.selector === '.pal .pin input' &&
        candidate.preludes.includes('@media (pointer: coarse)'),
    );
    expect(palette, 'the palette input lost its finger floor').toBeDefined();
    expect(palette?.declarations, 'the palette input lost its finger floor').toContain(
      'min-height: 44px',
    );
  });

  /**
   * **The state word stays on the narrow card.** Measured in the real browser
   * at the three card widths this cut reports - 232px (the vault row at 430),
   * 257px (the palette pin at 430) and 268px (the Files filter row at 1600):
   * the 12.5px mono "transcribing" draws 92.31px, the spinner 11px, the
   * way-out glyph 13.53px and the card gap 10px. The readings step out ahead
   * of the state word at the 330px step, so all three widths need only the
   * spinner, word and way out: 136.84px, inside the 232px card. The step is
   * pinned here so a dropped rule cannot leave the readings beside the word
   * and paint over the card.
   */
  it('keeps the state word, spinner and way out inside a narrow transcribing card', () => {
    const narrowed = cssRules(SHEET).filter((candidate) =>
      candidate.preludes.includes('@container take (max-width: 330px)'),
    );
    for (const selector of [
      '.tc:has(.phase) .fr',
      '.tc:has(.phase) .kb',
      '.tc:has(.phase) .pace',
    ]) {
      const reading = narrowed.find((candidate) => candidate.selectors.includes(selector));
      expect(
        reading,
        `the readings no longer leave ahead of the state word on a narrow card (${selector})`,
      ).toBeDefined();
      expect(
        reading?.declarations,
        `the readings no longer leave ahead of the state word on a narrow card (${selector})`,
      ).toContain('display: none');
    }
  });
});

describe('the silent take card', () => {
  /**
   * **The silent sentence is a sentence, not a reading.** It takes the card's
   * full width on a line of its own and wraps inside the card; the counts and
   * the graph step out while it is shown, so nothing paints over the sentence
   * or past the card's edge at any width. The sheet's rules are pinned beside
   * the markup because jsdom performs no layout; the measured bounds at 1600
   * and 430 are in the pull request.
   */
  it('wraps the silent sentence on its own line and drops the readings', () => {
    app = mount(TakeCard, {
      target: document.body,
      props: {
        take: null,
        wire: { frames: 12, bytes: 4096, rate: 2048, dbfs: [-12, -6], elapsedMs: 3200 },
        phase: 'recording',
        oncancel: () => {},
        silent:
          'the capture is open and nothing is coming through it \u{b7} check the microphone is not muted, or held by another app',
      },
    });
    flushSync();

    expect(
      document.querySelector('.tc')?.classList.contains('silent'),
      'the card did not enter its silent layout',
    ).toBe(true);
    expect(
      document.querySelector('.tc .silent')?.textContent,
      'the silent sentence is gone',
    ).toContain('nothing is coming through it');
    for (const dropped of ['.fr', '.kb', '.pace', '.wave', '.bars']) {
      expect(
        document.querySelector(`.tc ${dropped}`),
        `${dropped} stayed in the silent card`,
      ).toBeNull();
    }

    const card = rule('.tc.silent');
    expect(card, 'the silent card does not let its sentence wrap').toContain('flex-wrap: wrap');
    expect(card, 'the silent card keeps nowrap text').toContain('white-space: normal');
    const sentence = rule('.tc.silent .silent');
    expect(sentence, 'the silent sentence does not take a line of its own').toContain(
      'flex: 1 1 100%',
    );
    expect(sentence, 'the silent sentence cannot wrap').toContain('white-space: normal');
    expect(sentence, 'the silent sentence cannot shrink inside the card').toContain('min-width: 0');
    expect(sentence, 'the silent sentence paints past its box').toContain(
      'overflow-wrap: anywhere',
    );
  });
});

describe('the mic while a take is opening', () => {
  /** The second press while the microphone opens finishes that take. */
  it('says stop dictating while the microphone opens, and dictate again after', () => {
    const dictate = stubDictation();
    app = mount(DictateControl, { target: document.body, props: { dictate, holdable: false } });
    flushSync();
    const mic = () => document.querySelector<HTMLButtonElement>('.mic');

    expect(mic()?.getAttribute('aria-label'), 'the idle mic says what its press does').toBe(
      'dictate',
    );
    dictate.opening = true;
    flushSync();
    expect(mic()?.getAttribute('aria-label'), 'a second press finishes the opening take').toBe(
      'stop dictating',
    );
    dictate.opening = false;
    flushSync();
    expect(mic()?.getAttribute('aria-label'), 'the label returns once the open settles').toBe(
      'dictate',
    );
  });
});

describe('the dock take line tones', () => {
  /** The dock's take line wears the palette's and Files filter's two tones. */
  it('styles warn and q on the dock refusal line, keeping bad as the default', () => {
    expect(rule('.dock .refusal'), 'the dock refusal lost its bad default').toContain(
      'color: var(--bad)',
    );
    const warn = rule('.dock .refusal.warn');
    expect(warn, 'the dock warn line lost its tone').toContain('color: var(--warn)');
    expect(warn, 'the dock warn line kept the bad border').toContain(
      'border-color: color-mix(in srgb, var(--warn) 45%, transparent)',
    );
    const quiet = rule('.dock .refusal.q');
    expect(quiet, 'the dock quiet line lost its tone').toContain('color: var(--dim)');
    expect(quiet, 'the dock quiet line kept the bad border').toContain(
      'border-color: color-mix(in srgb, var(--dim) 45%, transparent)',
    );
  });
});
