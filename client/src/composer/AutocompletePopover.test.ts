// @vitest-environment jsdom
/**
 * The popover as it is drawn: what a heading above a source does to the rows
 * underneath it, what a mark move - or a list rebuilt under one - asks the
 * virtualised window to do, and that every candidate the header counts is a
 * row the list can reach.
 *
 * **Named around `Autocomplete.svelte`'s own module test rather than after the
 * component.** `Autocomplete.test.ts` and `autocomplete.test.ts` are one file
 * on a case-insensitive filesystem, which is what this machine has - writing
 * the second name silently overwrites the first.
 */
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { clearObservers, installResizeObserver, resized } from '../chat/testing/viewport';
import Autocomplete from './Autocomplete.svelte';
import AutocompleteHarness from './AutocompleteHarness.svelte';
import { offer, rowId, type Offer, type Sources } from './autocomplete';
import { keptMounted, resetScrollMoves, scrollMoves, setMeasured } from './virtualizer-stub';
import type { FileEntry } from './wire';

/**
 * The virtualiser is a stub: it measures through APIs jsdom does not
 * implement, and what these cases assert is what the popover HANDS the list -
 * every row, and the index a mark move asks it to bring into view - rather
 * than virtua's own rendering.
 */
vi.mock('virtua/svelte', async () => {
  const { default: Virtualizer } = await import('./VirtualizerStub.svelte');
  return { Virtualizer };
});

/** A `/` list with both sources, which is the list that draws a heading. */
const sources = (): Sources => ({
  forgeCommands: [
    { name: '/compact', description: 'Compact session context' },
    { name: '/mode', description: 'Set session mode' },
    { name: '/model', description: 'Show / set session model' },
  ],
  advertised: [
    { name: '/clear', description: 'Clear chat history' },
    { name: '/help', description: 'Show help' },
  ],
  files: [],
  agents: [],
  sessions: [],
});

/** The list every test here reads out of the DOM rather than out of the offer. */
function held(): Offer {
  const found = offer('/', sources);
  if (found === null) throw new Error('the bare trigger offers nothing');
  return found;
}

/** One file, as the `@` list reads it. */
function file(relPath: string): FileEntry {
  const basename = relPath.split('/').pop() ?? relPath;
  return {
    relPath,
    relPathLower: relPath.toLowerCase(),
    basenameLower: basename.toLowerCase(),
    depth: relPath.split('/').length - 1,
  };
}

/** The `@` list's sources, which is the list whose rows change under a fixed query. */
const files =
  (paths: string[]): (() => Sources) =>
  () => ({
    forgeCommands: [],
    advertised: [],
    files: paths.map(file),
    agents: [],
    sessions: [],
  });

/** The list a draft opens, or a throw, since every test here is about one. */
function opened(draft: string, from: () => Sources): Offer {
  const found = offer(draft, from);
  if (found === null) throw new Error(`${draft} offers nothing`);
  return found;
}

/** The window the rows scroll in, which is the element a mark moves inside. */
function window_(): HTMLElement {
  const found = document.querySelector('.rows');
  if (!(found instanceof HTMLElement)) throw new Error('the popover is not drawing its rows');
  return found;
}

/**
 * Where a row sits in the drawn list, counting the group headings it shares
 * the list with: the index the popover has to hand the virtualiser, since the
 * headings are items of that list too.
 */
function displayIndexOf(list: Offer, at: number): number {
  const drawnRows = [...document.querySelectorAll('.ac .grp, .ac .it')];
  const index = drawnRows.findIndex((node) => node.id === rowId(list, at));
  if (index < 0) throw new Error(`row ${at} is not drawn`);
  return index;
}

/** The harness's own mark and list, which a test sets the way the composer does. */
function pageOf(instance: Record<string, unknown>): { at: number; offer: Offer } {
  return (instance as { page: { at: number; offer: Offer } }).page;
}

let drawn: Record<string, unknown> | null = null;

afterEach(() => {
  if (drawn !== null) void unmount(drawn);
  drawn = null;
  resetScrollMoves();
  // The ResizeObserver double keeps every observer it ever made; a case's
  // scroller must not outlive it.
  clearObservers();
  document.body.innerHTML = '';
});

describe('what the popover draws', () => {
  it('heads each source without heading a row of its own', () => {
    const list = held();
    drawn = mount(Autocomplete, {
      target: document.body,
      props: { offer: list, marked: 2, onpick: () => {} },
    });

    expect(
      [...window_().querySelectorAll('.grp')].map((label) => label.textContent),
      'each source carries its heading once',
    ).toEqual(['forge', 'cli']);
    const firstHeading = window_().querySelector('.grp');
    const firstRow = document.getElementById(rowId(list, 0));
    expect(
      firstHeading !== null &&
        firstRow !== null &&
        (firstHeading.compareDocumentPosition(firstRow) & Node.DOCUMENT_POSITION_FOLLOWING) !== 0,
      'a heading draws above the rows it groups',
    ).toBe(true);
    expect(
      window_().querySelectorAll('[role="option"]').length,
      'a heading is not a candidate, so the mark still counts rows alone',
    ).toBe(list.rows.length);
    expect(
      window_().getAttribute('aria-activedescendant'),
      'and the mark names the row it counted to',
    ).toBe(rowId(list, 2));
    expect(document.querySelector('.it.sel')?.id, 'which is the row drawn as marked').toBe(
      rowId(list, 2),
    );
  });

  it('states in the header exactly the rows the offer holds', () => {
    // A tautology by construction - both sides read `offer.rows.length` - and
    // that is the point: there is no second number the header could state.
    // The no-cut pin is the 289-row case below, which builds a catalogue the
    // offer could not hold under a cap.
    const list = held();
    drawn = mount(Autocomplete, {
      target: document.body,
      props: { offer: list, marked: 0, onpick: () => {} },
    });

    expect(
      document.querySelector('.ac .h .n')?.textContent,
      'the header reads the same row count the list holds',
    ).toBe(String(list.rows.length));
  });

  it('announces each row with its own place in the whole list, not the window', () => {
    const list = held();
    drawn = mount(Autocomplete, {
      target: document.body,
      props: { offer: list, marked: 0, onpick: () => {} },
    });

    const rows = [...window_().querySelectorAll('[role="option"]')];
    expect(
      rows.map((row) => row.getAttribute('aria-setsize')),
      'every option carries the list size the header states',
    ).toEqual(rows.map(() => String(list.rows.length)));
    expect(
      rows.map((row) => row.getAttribute('aria-posinset')),
      'and its own one-based position in the ranked list',
    ).toEqual(rows.map((_, at) => String(at + 1)));
    expect(
      document.getElementById(rowId(list, 0))?.textContent,
      'and the source heading rides the option name, since the flat list has no group',
    ).toContain('forge');
  });
});

/**
 * The list follows the mark, which the mouse never needed: a wheel scrolls the
 * window under it, and a mark nothing scrolled to can walk off the edge it
 * crossed - by a key, and by a query that rebuilds the rows under a mark whose
 * own index never moved.
 *
 * **`nearest` is the alignment that keeps that rule.** virtua scrolls only
 * when the index sits above or below the window and leaves the offset alone
 * when the row is already inside, so a wheel scroll stands while the mark is
 * in view. The tests here assert the index and alignment the popover asks for,
 * since virtua owns the arithmetic.
 */
describe('the window a mark moves in', () => {
  it('asks for the row a mark moved onto, so the list brings it into view', () => {
    const list = held();
    drawn = mount(AutocompleteHarness, {
      target: document.body,
      props: { offer: list, onpick: () => {} },
    });
    flushSync();
    resetScrollMoves();

    const last = list.rows.length - 1;
    pageOf(drawn).at = last;
    flushSync();

    expect(
      scrollMoves,
      'the mark is handed to the list with the alignment that keeps it in view',
    ).toEqual([{ at: displayIndexOf(list, last), align: 'nearest' }]);
    expect(
      keptMounted.at(-1),
      'and the popover asks the list to keep that row mounted, so the active descendant is in the document (the stub draws every row; the rendered window is checked on the page)',
    ).toEqual([displayIndexOf(list, last)]);
  });

  it('restores a marked row on a popover that mounts before the list measures', () => {
    // The remount case: the composer's blocker unmounts the popover and it
    // comes back with `box.marked` where the reader left it. Virtua's window
    // reads 0 until its observer reports, so the mount itself can ask nothing;
    // the restore follows the scroller's first measured report.
    installResizeObserver();
    setMeasured(false);
    const list = held();
    const last = list.rows.length - 1;
    drawn = mount(Autocomplete, {
      target: document.body,
      props: { offer: list, marked: last, onpick: () => {} },
    });
    flushSync();
    expect(scrollMoves, 'a window that has not measured is asked for nothing yet').toEqual([]);

    setMeasured(true);
    // The size report, as the browser delivers it: virtua writes its window
    // from the same delivery, so this is the first moment a restore can land.
    resized(248);
    expect(scrollMoves.at(-1), 'and the first measured report restores the mark').toEqual({
      at: displayIndexOf(list, last),
      align: 'nearest',
    });
  });

  it('keeps a frame backstop for a report that lands before the size is written', async () => {
    // The observer can deliver before virtua's own has written the window
    // (that order is not this component's to fix); the frame backstop is what
    // restores the mark on that ordering, so it needs its own pin.
    installResizeObserver();
    setMeasured(false);
    const list = held();
    const last = list.rows.length - 1;
    drawn = mount(Autocomplete, {
      target: document.body,
      props: { offer: list, marked: last, onpick: () => {} },
    });
    flushSync();
    resized(248);
    expect(scrollMoves, 'a report that lands before the size writes nothing').toEqual([]);

    setMeasured(true);
    await new Promise((resolve) => requestAnimationFrame(() => resolve(null)));
    expect(scrollMoves.at(-1), 'the next frame restores the mark').toEqual({
      at: displayIndexOf(list, last),
      align: 'nearest',
    });
  });

  it('brings the mark back when a query rebuilds the list under it', () => {
    const list = held();
    drawn = mount(AutocompleteHarness, {
      target: document.body,
      props: { offer: list, onpick: () => {} },
    });
    // Settle the mount first: the effect is queued until a flush, so a test
    // that skips this passes on that first run whatever the list does afterwards.
    flushSync();
    resetScrollMoves();

    const narrowed = offer('/c', sources);
    if (narrowed === null) throw new Error('the narrowed query offers nothing');
    pageOf(drawn).offer = narrowed;
    flushSync();

    expect(scrollMoves, 'a rebuilt list puts its mark back in the window').toEqual([
      { at: displayIndexOf(narrowed, 0), align: 'nearest' },
    ]);
  });

  it('brings the mark back when a rebuild changes how many rows matched', () => {
    // The `@` list is the live case: its rows are rebuilt from an index that
    // refreshes under a draft nobody has touched, so the count moves while the
    // kind and the query do not.
    const thin = opened('@sz', files(['a/sz.rs', 'b/sz.rs', 'c/sz.rs']));
    drawn = mount(AutocompleteHarness, {
      target: document.body,
      props: { offer: thin, onpick: () => {} },
    });
    flushSync();
    resetScrollMoves();

    const grown = opened('@sz', files(['a/sz.rs', 'new/sz.rs', 'b/sz.rs', 'c/sz.rs']));
    pageOf(drawn).offer = grown;
    flushSync();

    expect(scrollMoves, 'a list that grew under the mark brings it back').toEqual([
      { at: displayIndexOf(grown, 0), align: 'nearest' },
    ]);
  });

  it('leaves the reader where they are when a frame changes nothing about the list', () => {
    // A frame arrives as a fresh offer object carrying the same kind, query and
    // count - the composer can hand one over with nothing about the list moved -
    // and none of the three changed, so no scroll is asked for and the reader's
    // own offset stands.
    const list = held();
    drawn = mount(AutocompleteHarness, {
      target: document.body,
      props: { offer: list, onpick: () => {} },
    });
    flushSync();
    resetScrollMoves();

    pageOf(drawn).offer = held();
    flushSync();

    expect(
      scrollMoves,
      'a frame that moves neither kind, query nor count leaves the scroll alone',
    ).toEqual([]);
  });
});

/**
 * The defect this cut fixes: the offer was cut at 200 rows while the header
 * kept stating the true count, so 89 late-ranked rows on the live seat (every
 * row ranked 201 through 289) were unreachable from a bare "/" - /visualize
 * among them, and every row past the cut a silent drop.
 *
 * **These cases assert the hand-off**, which is what this component owns: the
 * virtualiser stub draws every item it is given, so "289 options in the DOM"
 * means the popover handed the list all 289, not that the shipped window
 * mounts all of them at once. The window's own drawing is virtua's, measured
 * on the rendered page.
 */
describe('every candidate is reachable', () => {
  /** A source whose rows all match a bare trigger equally well, as commands do. */
  const catalogue = (count: number, last: string): (() => Sources) => {
    return () => ({
      ...sources(),
      forgeCommands: [],
      advertised: [
        ...Array.from({ length: count - 1 }, (_, n) => ({
          name: `/aaa-${String(n).padStart(3, '0')}`,
          description: '',
        })),
        { name: last, description: 'a self-contained visual explainer' },
      ],
    });
  };

  it('hands the list all 289 rows, and the mark reaches and picks the last one', () => {
    const list = opened('/', catalogue(289, '/zzz'));
    let picked: number | null = null;
    drawn = mount(AutocompleteHarness, {
      target: document.body,
      props: { offer: list, onpick: (at: number) => (picked = at) },
    });
    flushSync();

    expect(list.rows.length, 'the offer holds every match').toBe(289);
    expect(
      document.querySelector('.ac .h .n')?.textContent,
      'the header counts every row the offer holds',
    ).toBe('289');
    expect(
      window_().querySelectorAll('[role="option"]').length,
      'and every match is handed over as an option (the stub draws them all)',
    ).toBe(289);

    resetScrollMoves();
    pageOf(drawn).at = 288;
    flushSync();

    const last = document.getElementById(rowId(list, 288));
    if (last === null) throw new Error('the last row is not drawn');
    expect(document.querySelector('.it.sel')?.id, 'the mark can stand on the last row').toBe(
      rowId(list, 288),
    );
    expect(
      window_().getAttribute('aria-activedescendant'),
      'and the listbox names the row the mark reached (the field that points at it is the Composer case)',
    ).toBe(rowId(list, 288));
    expect(
      scrollMoves.at(-1)?.at,
      "and the list is asked for the last row's display index, headings counted",
    ).toBe(displayIndexOf(list, 288));

    last.dispatchEvent(
      new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }),
    );
    expect(picked, 'a key on the last row selects it').toBe(288);
  });

  it('offers /visualize from a bare slash, where the old cut dropped it at index 285', () => {
    // The live repro's shape: 289 offered rows with /visualize at index 285
    // (285 advertised + forge's 8 own - 4 shadowed). The fixture holds 285
    // synthetic commands plus /visualize, so the row sits at the same index
    // 285 in 286 rows.
    const list = opened('/', catalogue(286, '/visualize'));
    expect(list.rows.at(-1)?.insert, 'the last-ranked command is not cut off').toBe('/visualize');

    drawn = mount(AutocompleteHarness, {
      target: document.body,
      props: { offer: list, onpick: () => {} },
    });
    flushSync();

    expect(
      document.getElementById(rowId(list, list.rows.length - 1))?.textContent,
      'and a bare slash hands it to the list for the reader to reach',
    ).toContain('/visualize');
  });
});
