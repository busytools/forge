// @vitest-environment jsdom
import { readFileSync } from 'node:fs';

import { afterEach, describe, expect, it, vi } from 'vitest';

import {
  chooseFilesPrompt,
  isSupersededAnswer,
  MAX_UPLOAD_BYTES,
  MAX_UPLOAD_FILES,
  saveDownloadOnWeb,
  withoutPromptState,
} from './picker';

/** One selected file, with a real ArrayBuffer for the picker to read. */
function picked(name: string, bytes: number[], size = bytes.length): File {
  const buffer = new ArrayBuffer(bytes.length);
  new Uint8Array(buffer).set(bytes);
  return {
    name,
    size,
    arrayBuffer: () => Promise.resolve(buffer),
  } as unknown as File;
}

function controls(overlay: HTMLElement): {
  choose: HTMLButtonElement;
  cancel: HTMLButtonElement;
  input: HTMLInputElement;
} {
  const buttons = Array.from(overlay.querySelectorAll('button'));
  const choose = buttons[0];
  const cancel = buttons[1];
  const input = overlay.querySelector('input[type="file"]');
  if (choose === undefined || cancel === undefined || !(input instanceof HTMLInputElement)) {
    throw new Error('the file prompt drew no Choose, Cancel and file input');
  }
  return { choose, cancel, input };
}

function opened(options: { id?: number; multiple?: boolean } = {}): {
  answer: Promise<{ name: string; data: string }[]>;
  overlay: HTMLElement;
  choose: HTMLButtonElement;
  cancel: HTMLButtonElement;
  input: HTMLInputElement;
} {
  const answer = chooseFilesPrompt({ id: options.id ?? 7, multiple: options.multiple ?? true });
  const overlay = document.querySelector<HTMLElement>('[data-forge-file-prompt]');
  if (overlay === null) throw new Error('the file prompt did not open');
  return { answer, overlay, ...controls(overlay) };
}

afterEach(() => {
  document.body.innerHTML = '';
  vi.restoreAllMocks();
});

describe('the web file picker', () => {
  it('draws an accessible modal with a hidden input', async () => {
    const { answer, overlay, input, cancel } = opened({ id: 12, multiple: true });
    const dialog = overlay.querySelector('[role="dialog"]');
    expect(dialog?.getAttribute('aria-modal')).toBe('true');
    expect(overlay.textContent).toContain('the page is asking for a file');
    expect(input.multiple).toBe(true);
    expect(input.hidden, 'the file input is hidden').toBe(true);
    expect(overlay.dataset['forgeFilePrompt']).toBe('12');

    cancel.click();
    await expect(answer).resolves.toEqual([]);
    expect(overlay.isConnected, 'the prompt closes').toBe(false);
  });

  it('opens the file input from the Choose gesture', async () => {
    const clicked = vi.spyOn(HTMLInputElement.prototype, 'click').mockImplementation(() => {});
    const { answer, choose, cancel } = opened();
    choose.click();
    expect(clicked, 'Choose opens the hidden input').toHaveBeenCalledTimes(1);

    cancel.click();
    await expect(answer).resolves.toEqual([]);
  });

  /**
   * **A newer dialog supersedes the open prompt.** One prompt is active per
   * page, as the native picker and the server replace the previous ask: the
   * older promise answers empty, marked so the surface does not answer the
   * server's now-stale dialog id, and its overlay leaves before the new one
   * mounts.
   */
  it('supersedes an open prompt with the newer dialog', async () => {
    const first = opened({ id: 1, multiple: true });
    const second = opened({ id: 2, multiple: false });
    expect(first.overlay.isConnected, 'the superseded overlay stayed mounted').toBe(false);
    const superseded = await first.answer;
    expect(isSupersededAnswer(superseded), 'the superseded answer is marked').toBe(true);
    expect([...superseded], 'the superseded prompt answered no files').toEqual([]);
    expect(
      document.querySelectorAll('[data-forge-file-prompt]'),
      'two prompts are open at once',
    ).toHaveLength(1);
    expect(second.overlay.dataset['forgeFilePrompt']).toBe('2');

    second.cancel.click();
    const cancelled = await second.answer;
    expect(isSupersededAnswer(cancelled), 'a cancel is a real answer').toBe(false);
    expect(cancelled).toEqual([]);
  });

  /**
   * **A superseding prompt takes over the open prompt's entry rather than
   * stacking another.** The successor's cancel pops that one entry and lands
   * on the state beneath the first prompt.
   */
  it('hands the open entry to a superseding prompt and pops it once on cancel', async () => {
    window.history.replaceState({ base: true }, '', '/');
    const pushed = vi.spyOn(window.history, 'pushState');
    const back = vi.spyOn(window.history, 'back');

    const first = opened({ id: 51 });
    const second = opened({ id: 52 });
    expect(pushed, 'the superseding prompt pushed a second history entry').toHaveBeenCalledTimes(1);
    const superseded = await first.answer;
    expect(isSupersededAnswer(superseded), 'the superseded answer is marked').toBe(true);
    expect([...superseded], 'the superseded prompt answered no files').toEqual([]);
    expect(second.overlay.isConnected, 'the superseding prompt stayed mounted').toBe(true);

    second.cancel.click();
    await expect(second.answer).resolves.toEqual([]);
    await vi.waitFor(() =>
      expect(
        window.history.state,
        'cancelling the superseding prompt left a stale prompt entry behind',
      ).toEqual({ base: true }),
    );
    expect(
      back,
      'cancelling the superseding prompt did not pop exactly one entry',
    ).toHaveBeenCalledTimes(1);
  });

  /**
   * **The prompt owns a history entry, so Back closes the prompt rather than
   * lowering the takeover under it.** Choosing or cancelling pops that entry
   * again before resolving.
   */
  it('pushes a history entry and finishes empty when Back pops it', async () => {
    window.history.replaceState({ base: true }, '', '/');
    const first = opened({ id: 21 });
    expect(window.history.state, 'the prompt pushed no history entry').toMatchObject({
      forgeFilePrompt: true,
      base: true,
    });

    window.history.back();
    await expect(first.answer, 'Back did not finish the prompt empty').resolves.toEqual([]);
    expect(first.overlay.isConnected, 'the prompt stayed mounted after Back').toBe(false);
    await vi.waitFor(() => expect(window.history.state).toEqual({ base: true }));

    // A normal cancel pops its own entry too.
    const second = opened({ id: 22 });
    expect(window.history.state).toMatchObject({ forgeFilePrompt: true });
    second.cancel.click();
    await expect(second.answer).resolves.toEqual([]);
    await vi.waitFor(() => expect(window.history.state).toEqual({ base: true }));
  });

  /**
   * **A stale prompt mark left in history across a reload is not this open's
   * entry.** A reload with the prompt open leaves `forgeFilePrompt: true` in
   * the current entry, and a later takeover push copies that flag forward.
   * A freshly opened prompt must not treat the stale flag as its own: it
   * pushes its own entry, and a cancel pops only that entry rather than the
   * live takeover beneath it.
   */
  it('does not trust a stale prompt flag left in history across a reload', async () => {
    window.history.replaceState({ base: true }, '', '/');
    window.history.pushState({ base: true, forgeFilePrompt: true }, '', '/');
    window.history.pushState(
      { base: true, forgeFilePrompt: true, forgeTakeover: true, forgeTakeoverToken: 7 },
      '',
      '/',
    );
    const pushed = vi.spyOn(window.history, 'pushState');

    const first = opened({ id: 41 });
    expect(
      pushed,
      'the fresh prompt trusted the stale flag and pushed no history entry of its own',
    ).toHaveBeenCalledTimes(1);

    first.cancel.click();
    await expect(first.answer).resolves.toEqual([]);
    await vi.waitFor(() =>
      expect(
        window.history.state,
        'cancel popped the live takeover entry the prompt did not push',
      ).toMatchObject({ forgeTakeover: true, forgeTakeoverToken: 7 }),
    );
  });

  /**
   * **A closing takeover or an unmounting surface aborts the prompt empty.**
   * The browser surface sends the cancel event on unmount and the surface's
   * close does too; the lowered takeover event covers the keyboard's way out.
   */
  it('answers empty when the surface cancels the prompt', async () => {
    window.history.replaceState({ base: true }, '', '/');
    const first = opened({ id: 31 });
    window.dispatchEvent(new Event('forge-file-prompt-cancel'));
    await expect(first.answer).resolves.toEqual([]);
    expect(first.overlay.isConnected).toBe(false);
    await vi.waitFor(() => expect(window.history.state).toEqual({ base: true }));

    const second = opened({ id: 32 });
    window.dispatchEvent(new CustomEvent('forge-takeover', { detail: 'lowered' }));
    await expect(second.answer).resolves.toEqual([]);
    expect(second.overlay.isConnected).toBe(false);
    await vi.waitFor(() => expect(window.history.state).toEqual({ base: true }));
  });

  it('strips the prompt keys from copied history state and keeps the rest', () => {
    expect(
      withoutPromptState({
        base: true,
        forgeFilePrompt: true,
        forgeFilePromptToken: 4,
        forgeTakeover: true,
      }),
      'the prompt keys survived into the copied history state',
    ).toEqual({ base: true, forgeTakeover: true });
  });

  it('answers empty on cancel and Escape', async () => {
    const first = opened();
    first.cancel.click();
    const cancelled = await first.answer;
    expect(cancelled).toEqual([]);
    expect(isSupersededAnswer(cancelled), 'a cancellation is a real answer').toBe(false);

    const second = opened();
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }));
    await expect(second.answer).resolves.toEqual([]);
    expect(second.overlay.isConnected).toBe(false);

    // A key the prompt claims must not reach the page behind it: a document
    // bubble listener behind the prompt never hears the Escape.
    const behind = vi.fn();
    document.addEventListener('keydown', behind);
    try {
      const isolated = opened();
      const dialog = document.activeElement;
      if (!(dialog instanceof HTMLElement)) throw new Error('the dialog took no focus');
      dialog.dispatchEvent(
        new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }),
      );
      await expect(isolated.answer).resolves.toEqual([]);
      expect(
        behind,
        'the modal Escape leaked to a listener behind the prompt',
      ).not.toHaveBeenCalled();
    } finally {
      document.removeEventListener('keydown', behind);
    }

    // The file input's own cancel event (a dismissed native picker) answers
    // empty too.
    const third = opened();
    third.input.dispatchEvent(new Event('cancel'));
    await expect(third.answer).resolves.toEqual([]);
    expect(third.overlay.isConnected).toBe(false);
  });

  it('keeps the keyboard inside the dialog and moves it on open', async () => {
    const { answer, overlay, choose, cancel } = opened();
    const dialog = overlay.querySelector<HTMLElement>('[role="dialog"]');
    expect(document.activeElement, 'the dialog takes the keyboard on open').toBe(dialog);
    dialog?.focus();
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Tab', shiftKey: true }));
    expect(document.activeElement, 'Shift+Tab from the dialog lands on Cancel').toBe(cancel);
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Tab' }));
    expect(document.activeElement, 'Tab wraps to Choose').toBe(choose);
    cancel.click();
    await expect(answer).resolves.toEqual([]);
  });

  it('gives the prompt buttons the 44px finger target under a coarse pointer', () => {
    const style =
      /<style>([\s\S]*?)<\/style>/.exec(
        readFileSync('src/components/FilePrompt.svelte', 'utf8'),
      )?.[1] ?? '';
    const coarse = /@media \(pointer: coarse\)\s*\{([\s\S]*?)\n\s*\}/.exec(style)?.[1] ?? '';
    expect(coarse, 'no coarse-pointer rule in the prompt sheet').toContain('min-height: 44px');
    expect(coarse, 'the touch target has no minimum width').toContain('min-width: 44px');
  });

  /**
   * **The prompt paints above every surface the page can draw**, the browser
   * takeover's bar included: `.takeover-bar` is z-index 60 and `.pal` 70 in
   * the app sheet, so the prompt takes the next step of that scale.
   */
  it('paints the prompt above the browser takeover bar', async () => {
    const style =
      /<style>([\s\S]*?)<\/style>/.exec(
        readFileSync('src/components/FilePrompt.svelte', 'utf8'),
      )?.[1] ?? '';
    const rule = /\.file-prompt\s*\{[^}]*\}/.exec(style)?.[0] ?? '';
    const z = Number(rule.match(/z-index:\s*(\d+)/)?.[1]);
    expect(Number.isFinite(z), 'the prompt declares no z-index').toBe(true);
    expect(z, 'the prompt paints beneath the takeover bar (z-index 60)').toBeGreaterThan(60);
    const { answer, cancel } = opened();
    cancel.click();
    await expect(answer).resolves.toEqual([]);
  });

  it('answers empty past the file count cap', async () => {
    const { answer, input } = opened();
    const files = Array.from({ length: MAX_UPLOAD_FILES + 1 }, (_, index) =>
      picked(`file-${index}.txt`, [104, 105]),
    );
    Object.defineProperty(input, 'files', { value: files, configurable: true });
    input.dispatchEvent(new Event('change', { bubbles: true }));
    await expect(answer).resolves.toEqual([]);
  });

  it('answers empty past the byte cap', async () => {
    const { answer, input } = opened();
    const files = [picked('huge.bin', [], MAX_UPLOAD_BYTES + 1)];
    Object.defineProperty(input, 'files', { value: files, configurable: true });
    input.dispatchEvent(new Event('change', { bubbles: true }));
    await expect(answer).resolves.toEqual([]);
  });

  it('reads the chosen files as base64 wire files', async () => {
    const { answer, input } = opened();
    const files = [picked('a.txt', [104, 105]), picked('b.bin', [0, 1, 2])];
    Object.defineProperty(input, 'files', { value: files, configurable: true });
    input.dispatchEvent(new Event('change', { bubbles: true }));
    await expect(answer).resolves.toEqual([
      { name: 'a.txt', data: 'aGk=' },
      { name: 'b.bin', data: 'AAEC' },
    ]);
  });
});

describe('the web download save', () => {
  it('names the refusal for a dropped offer and a refused save', () => {
    expect(
      saveDownloadOnWeb({
        tab: 1,
        name: 'a.pdf',
        data: null,
        error: null,
        dropped: true,
        lost: 3,
      }),
    ).toBe('downloads were dropped before they were read');
    expect(
      saveDownloadOnWeb({
        tab: 1,
        name: 'a.pdf',
        data: null,
        error: null,
        dropped: true,
        lost: 1,
      }),
    ).toBe('a download was dropped before it was read');
    expect(
      saveDownloadOnWeb({
        tab: null,
        name: 'a.pdf',
        data: null,
        error: 'the file was too large',
        dropped: false,
        lost: null,
      }),
      'a refused save keeps the server host reason',
    ).toBe('the download was not saved: the file was too large');
    expect(
      saveDownloadOnWeb({
        tab: null,
        name: 'a.pdf',
        data: null,
        error: '',
        dropped: false,
        lost: null,
      }),
      'an empty refusal reason keeps the generic line',
    ).toBe('the download was not saved');
  });

  it('draws the generic refusal when the save itself fails', () => {
    vi.spyOn(URL, 'createObjectURL').mockImplementation(() => {
      throw new Error('the blob URL could not be made');
    });
    expect(
      saveDownloadOnWeb({
        tab: 3,
        name: 'report.pdf',
        data: 'aGk=',
        error: null,
        dropped: false,
        lost: null,
      }),
      'a failed save keeps the generic line',
    ).toBe('the download was not saved');
  });

  it('saves the bytes through a Blob anchor and answers null', () => {
    vi.useFakeTimers();
    try {
      const clicked: { download: string; href: string }[] = [];
      vi.spyOn(HTMLAnchorElement.prototype, 'click').mockImplementation(function (
        this: HTMLAnchorElement,
      ) {
        clicked.push({ download: this.download, href: this.href });
      });
      const created = vi.spyOn(URL, 'createObjectURL').mockReturnValue('blob:forge-report');
      const revoked = vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => {});

      expect(
        saveDownloadOnWeb({
          tab: 2,
          name: 'report.pdf',
          data: 'aGk=',
          error: null,
          dropped: false,
          lost: null,
        }),
      ).toBeNull();
      expect(created).toHaveBeenCalledTimes(1);
      expect(clicked).toEqual([{ download: 'report.pdf', href: 'blob:forge-report' }]);
      expect(
        revoked,
        'the blob URL was revoked synchronously after the click',
      ).not.toHaveBeenCalled();

      vi.advanceTimersByTime(0);
      expect(revoked, 'the deferred revoke did not run').toHaveBeenCalledWith('blob:forge-report');
    } finally {
      vi.useRealTimers();
    }
  });
});
