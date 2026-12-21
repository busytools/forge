import { flushSync } from 'svelte';
import { expect, it, vi } from 'vitest';

/** What a strip segment's own mount suite hands the shared runner. */
export interface StripSegment {
  /** Mount the segment over its fixture, closed. */
  draw: () => void;
  /** The strip's toggle button. */
  toggle: () => HTMLButtonElement | null;
  /** The strip's list panel. */
  list: () => Element | null;
  /** The strip's rows. */
  rows: () => HTMLButtonElement[];
}

/** A pointer event of the kind the browser synthesises, with its device said. */
function pointer(type: string, pointerType: string): PointerEvent {
  return new PointerEvent(type, { pointerType, bubbles: false });
}

/**
 * The strip segments' shared interaction state machine, as MOUNTED DOM.
 *
 * Every strip row is a sibling by construction: the hover-into-the-gap
 * crossing, the close grace, focus opening and Escape closing (toggle and
 * rows, with focus returned), the tap whose synthesised enter must not eat its
 * click, and the mouseup that lets a press go.
 */
export function stripSegment(strip: StripSegment): void {
  it('reads a tap as open: the synthesised enter must not eat the click', () => {
    strip.draw();
    strip.toggle()?.dispatchEvent(pointer('pointerenter', 'touch'));
    strip.toggle()?.click();
    flushSync();

    expect(strip.list(), 'the first tap leaves the list open').not.toBeNull();
  });

  it('reads a tap as open when the press itself focuses the toggle first', () => {
    strip.draw();
    window.dispatchEvent(pointer('pointerdown', 'touch'));
    window.dispatchEvent(pointer('pointerup', 'touch'));
    strip.toggle()?.dispatchEvent(new MouseEvent('mousedown', { bubbles: true }));
    strip.toggle()?.dispatchEvent(new FocusEvent('focusin', { bubbles: true }));
    strip.toggle()?.dispatchEvent(new MouseEvent('mouseup', { bubbles: true }));
    strip.toggle()?.click();
    flushSync();

    expect(strip.list(), 'the tap opens and stays open').not.toBeNull();
  });

  it('opens on hover and closes after the grace when the pointer leaves', () => {
    strip.draw();
    strip.toggle()?.dispatchEvent(pointer('pointerenter', 'mouse'));
    flushSync();
    expect(strip.list(), 'hover opens it').not.toBeNull();

    strip.toggle()?.dispatchEvent(pointer('pointerleave', 'mouse'));
    flushSync();
    expect(strip.list(), 'still open inside the grace').not.toBeNull();
    vi.advanceTimersByTime(150);
    flushSync();
    expect(strip.list(), 'and closed after it').toBeNull();
  });

  it('opens on a keyboard focus after a press that focused nothing', () => {
    // A press on the already-focused toggle: no focusin consumes the press,
    // so the mouseup is what lets go - without it the next Tab would find
    // the door shut.
    strip.draw();
    strip.toggle()?.dispatchEvent(new MouseEvent('mousedown', { bubbles: true }));
    strip.toggle()?.dispatchEvent(new MouseEvent('mouseup', { bubbles: true }));
    flushSync();
    strip.toggle()?.dispatchEvent(new FocusEvent('focusin', { bubbles: true }));
    flushSync();

    expect(strip.list(), 'the keyboard focus still opens it').not.toBeNull();
  });

  it('opens on focus, and Escape closes it and puts focus back on the toggle', () => {
    strip.draw();
    strip.toggle()?.dispatchEvent(new FocusEvent('focusin', { bubbles: true }));
    flushSync();
    expect(strip.list(), 'focus opens it').not.toBeNull();

    strip.toggle()?.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    flushSync();
    expect(strip.list(), 'Escape closes it').toBeNull();
    expect(document.activeElement, 'and focus returns to the toggle').toBe(strip.toggle());
  });

  it('keeps the list while focus moves inside it, and closes on a row Escape', () => {
    strip.draw();
    strip.toggle()?.click();
    flushSync();
    const row = strip.rows()[0];
    expect(row, 'the list drew its row').not.toBeUndefined();
    if (row === undefined) return;

    row.focus();
    strip
      .toggle()
      ?.dispatchEvent(new FocusEvent('focusout', { bubbles: true, relatedTarget: row }));
    flushSync();
    vi.advanceTimersByTime(150);
    flushSync();
    expect(strip.list(), 'focus inside keeps it').not.toBeNull();

    row.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape', bubbles: true }));
    flushSync();
    expect(strip.list(), 'Escape on a row closes it').toBeNull();
    expect(document.activeElement, 'and focus returns to the toggle').toBe(strip.toggle());
  });

  it('keeps the list when a pointer leave lands while a row holds focus', () => {
    // Opened by FOCUS rather than a tap, because the pointer really has left
    // the segment here - a click would leave jsdom matching `:hover`, where
    // the crossing guard shadows the row guard under test.
    strip.draw();
    strip.toggle()?.dispatchEvent(new FocusEvent('focusin', { bubbles: true }));
    flushSync();
    const row = strip.rows()[0];
    row?.focus();
    strip.toggle()?.dispatchEvent(pointer('pointerleave', 'mouse'));
    flushSync();
    vi.advanceTimersByTime(150);
    flushSync();

    expect(strip.list(), 'the focused row keeps it').not.toBeNull();
  });

  it('closes when focus leaves the segment entirely', () => {
    strip.draw();
    strip.toggle()?.dispatchEvent(new FocusEvent('focusin', { bubbles: true }));
    flushSync();
    expect(strip.list(), 'focus opened it').not.toBeNull();

    strip
      .toggle()
      ?.dispatchEvent(new FocusEvent('focusout', { bubbles: true, relatedTarget: document.body }));
    flushSync();
    vi.advanceTimersByTime(150);
    flushSync();
    expect(strip.list(), 'a focus that left the segment closes it').toBeNull();
  });

  it('closes a list the toggle opened when the toggle is clicked again', () => {
    strip.draw();
    strip.toggle()?.dispatchEvent(new FocusEvent('focusin', { bubbles: true }));
    flushSync();
    expect(strip.list(), 'focus opened it, visibly').not.toBeNull();

    strip.toggle()?.click();
    flushSync();

    expect(strip.list(), 'the activation closes what the reader saw open').toBeNull();
  });
}
