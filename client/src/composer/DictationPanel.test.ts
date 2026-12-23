// @vitest-environment jsdom
import { readFileSync } from 'node:fs';

import { flushSync, mount, unmount } from 'svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { fakeConnection, MODELS, modelsWire } from '../models/testing';
import { DEFAULT_AXES } from '../session/wire';
import DictationPanel from './DictationPanel.svelte';

/**
 * The panel's own vocabulary.
 *
 * The device rows borrowed the sheet's bare `.row` - the home list's name - so
 * a property added to that rule reached the panel's buttons with nothing to say
 * so (#1727). The rows carry their own name now, and this pins it: a revert, or
 * a row drawn with the shared name beside it, dies here.
 */
vi.mock('./mic', async (importOriginal) => {
  const original = await importOriginal<typeof import('./mic')>();
  return {
    ...original,
    inputs: () =>
      Promise.resolve([
        { id: 'a', label: 'Shure SM7B' },
        { id: 'b', label: '' },
      ]),
  };
});

// A path rather than a URL: this file runs under jsdom, where `import.meta.url`
// is the dev server's and not a file the disk can be read at.
const sheet = readFileSync('src/assets/web.css', 'utf8');

/** The last rule body the sheet writes for this exact selector. */
function sheetRule(selector: string): string {
  const escaped = selector.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  const found = [...sheet.matchAll(new RegExp(`^\\s*${escaped}\\s*\\{([^}]*)\\}`, 'gm'))];
  const body = found.at(-1)?.[1];
  // A miss must not read as an empty rule: a not.toContain leg would pass on it.
  if (body === undefined) throw new Error(`the sheet writes no rule for ${selector}`);
  return body;
}

let app: Record<string, unknown> | null = null;

afterEach(() => {
  if (app !== null) void unmount(app);
  app = null;
  document.body.innerHTML = '';
});

/** The panel with its device list walked open. */
async function drawn(): Promise<void> {
  app = mount(DictationPanel, {
    target: document.body,
    props: {
      axes: DEFAULT_AXES,
      defaults: DEFAULT_AXES,
      bind: 'right_cmd',
      mode: 'auto',
      device: null,
      onaxes: () => undefined,
      ondevice: () => undefined,
      onclose: () => undefined,
    },
  });
  flushSync();
  const trigger = document.querySelector<HTMLButtonElement>('.pop .dev');
  if (trigger === null) throw new Error('the panel drew no input-device trigger');
  trigger.click();
  await vi.waitFor(() => {
    if (document.querySelector('.pop .list button') === null) {
      throw new Error('the walk has not landed');
    }
  });
}

describe('the panel rows', () => {
  /**
   * **The device door's mark answers its own state.** It drew a literal
   * chevron that said the same thing open and closed, while every other
   * disclosure on the page draws the shared arrow, turned by the state the
   * button already announces (#1504).
   */
  it('turns the device door arrow by the open state it announces', async () => {
    await drawn();

    const trigger = document.querySelector<HTMLButtonElement>('.pop .dev');
    if (trigger === null) throw new Error('the panel drew no input-device trigger');
    expect(trigger.getAttribute('aria-expanded'), 'the walk left the list open').toBe('true');
    expect(
      trigger.querySelector('svg.arw'),
      'the shared arrow, not a literal glyph',
    ).not.toBeNull();
    expect(trigger.textContent, 'and no literal chevron beside it').not.toContain('▸');
    const turned = sheetRule('.pop .dev[aria-expanded="true"] .arw');
    expect(turned, 'the sheet turns the arrow by the state the button announces').toContain(
      'rotate(90deg)',
    );
  });

  it("carry their own name, not the sheet's bare one", async () => {
    await drawn();

    const rows = [...document.querySelectorAll('.pop .list button')];
    expect(rows.length, 'the open list drew no rows to check').toBe(3);
    for (const row of rows) {
      expect(row.classList.contains('drow'), "a device row lost the panel's own class").toBe(true);
      expect(row.classList.contains('row'), 'a device row carries the shared bare name again').toBe(
        false,
      );
    }
  });
});

describe('the model rows', () => {
  /** Mount the panel on a connection a test drives. */
  function mountWith(forge: ReturnType<typeof fakeConnection>): void {
    app = mount(DictationPanel, {
      target: document.body,
      props: {
        axes: DEFAULT_AXES,
        defaults: DEFAULT_AXES,
        bind: 'right_cmd',
        mode: 'auto',
        device: null,
        onaxes: () => undefined,
        ondevice: () => undefined,
        onclose: () => undefined,
        connection: forge.connection,
      },
    });
    flushSync();
  }

  /** The block one role label drew. */
  function axisFor(label: string): HTMLElement | undefined {
    return [...document.querySelectorAll<HTMLElement>('.pop .ax')].find((ax) =>
      ax.querySelector('.lbl')?.textContent?.trim().startsWith(label),
    );
  }

  /**
   * **The panel states each dictation role's model read-only, off the same
   * read the models page draws.** A panel that drew nothing while the read
   * was out would read as a session with no models rather than one still
   * being read; a panel that drew a door would offer a switch the wire no
   * longer carries.
   */
  it('draws each role from the read, with nothing to press', async () => {
    const forge = fakeConnection();
    mountWith(forge);
    expect(document.body.textContent).toContain('reading the models this session runs');

    forge.arrive({ kind: 'snapshot', subject: MODELS, ask: 1, data: modelsWire });
    await vi.waitFor(() => {
      if (!document.body.textContent?.includes('cohere-transcribe-03-2026-Q4_K_M.gguf')) {
        throw new Error('the read has not landed');
      }
    });

    const transcribing = axisFor('TRANSCRIBING');
    expect(transcribing?.textContent).toContain('cohere-transcribe-03-2026-Q4_K_M.gguf');
    expect(transcribing?.querySelectorAll('button').length, 'the role drew a control').toBe(0);
    expect(transcribing?.querySelector('svg.arw'), 'the role drew a chooser arrow').toBeNull();
    expect(transcribing?.textContent, 'an unpinned role says nothing more').not.toContain(
      'from forge.toml',
    );
    expect(transcribing?.querySelector('.note'), 'an unpinned role draws no note').toBeNull();

    const cleanup = axisFor('CLEANUP');
    expect(cleanup?.textContent).toContain('s1-mini-f16.gguf');
    expect(cleanup?.querySelectorAll('button').length).toBe(0);
    expect(document.body.textContent).not.toContain('the models page installs more');
    expect(forge.dispatched, 'the read-only panel dispatched a command').toEqual([]);
  });

  /** A refused models read is drawn in the server's words rather than as a
   * reading line that never lands. */
  it("draws the server's refusal instead of the reading line", async () => {
    const forge = fakeConnection();
    mountWith(forge);
    forge.arrive({ kind: 'error', what: 'subscribe', why: 'no models on this forge' });
    await vi.waitFor(() => {
      if (!document.body.textContent?.includes('no models on this forge')) {
        throw new Error('the refusal has not landed');
      }
    });

    const models = axisFor('MODELS');
    expect(models?.textContent).toContain(
      'This forge would not answer for the models: no models on this forge',
    );
    expect(models?.querySelector('.note.bad'), 'the refusal is an error note').not.toBeNull();
    expect(document.body.textContent).not.toContain('reading the models this session runs');
  });

  /**
   * **A landed snapshot with no dictation row still draws the MODELS block.**
   * `[dictate] enabled` unset leaves the page's own empty-state words under
   * the heading, with nothing to press.
   */
  it('draws the [dictate] enabled empty state when no dictation model is loaded', async () => {
    const forge = fakeConnection();
    mountWith(forge);
    forge.arrive({
      kind: 'snapshot',
      subject: MODELS,
      ask: 1,
      data: {
        ...modelsWire,
        enabled: false,
        in_use: [],
        speaking: { ...modelsWire.speaking, enabled: false },
      },
    });
    await vi.waitFor(() => {
      if (!document.body.textContent?.includes('[dictate] enabled')) {
        throw new Error('the empty state has not landed');
      }
    });

    const models = axisFor('MODELS');
    expect(models, 'the landed-empty read drew no MODELS heading').toBeDefined();
    const text = (models?.textContent ?? '').replace(/\s+/g, ' ');
    expect(text).toContain(
      '[dictate] enabled is not set in forge.toml, so no dictation models are loaded and a take has nothing to run through. Add it and restart forge.',
    );
    expect(models?.querySelectorAll('button').length, 'the empty state drew a control').toBe(0);
  });

  /**
   * **A landed read with dictation on but only speaking rows resolved says
   * nothing dictation is in use**, rather than dropping the block.
   */
  it('draws the nothing-resolved line when dictation roles are absent', async () => {
    const forge = fakeConnection();
    mountWith(forge);
    forge.arrive({
      kind: 'snapshot',
      subject: MODELS,
      ask: 1,
      data: {
        ...modelsWire,
        in_use: modelsWire.in_use.filter((model) => model.role === 'speaking'),
      },
    });
    await vi.waitFor(() => {
      if (!document.body.textContent?.includes('no dictation model is reported in use')) {
        throw new Error('the landed-empty line has not landed');
      }
    });

    const models = axisFor('MODELS');
    expect(models, 'the landed-empty read drew no MODELS heading').toBeDefined();
    expect(models?.textContent).toContain('no dictation model is reported in use');
    expect(models?.querySelectorAll('button').length, 'the empty state drew a control').toBe(0);
  });

  /**
   * **A speaking-only read with a version gap draws one MODELS heading**: the
   * stream notices stack above the landed-empty copy instead of opening a
   * second block of their own.
   */
  it('draws one MODELS heading when a gap notice meets the landed-empty copy', async () => {
    const forge = fakeConnection();
    mountWith(forge);
    forge.arrive({
      kind: 'snapshot',
      subject: MODELS,
      ask: 1,
      version: 1,
      data: {
        ...modelsWire,
        in_use: modelsWire.in_use.filter((model) => model.role === 'speaking'),
      },
    });
    await vi.waitFor(() => {
      if (!document.body.textContent?.includes('no dictation model is reported in use')) {
        throw new Error('the landed-empty line has not landed');
      }
    });

    forge.arrive({
      kind: 'patch',
      subject: MODELS,
      version: 3,
      data: { in_use: modelsWire.in_use },
    });
    await vi.waitFor(() => {
      if (!document.body.textContent?.includes('Catching up with the server...')) {
        throw new Error('the gap notice has not landed');
      }
    });

    const headings = [...document.querySelectorAll<HTMLElement>('.pop .lbl')].filter((label) =>
      label.textContent?.trim().startsWith('MODELS'),
    );
    expect(headings.length, 'the notices and the empty copy share one MODELS heading').toBe(1);
    const models = axisFor('MODELS');
    expect(models?.textContent).toContain('Catching up with the server...');
    expect(models?.textContent).toContain(
      '1 server update for the models could not be read and was kept',
    );
    expect(models?.textContent).toContain('no dictation model is reported in use');
    expect(models?.querySelectorAll('button').length, 'the empty state drew a control').toBe(0);
  });

  /**
   * **A version gap shows the catching-up line and keeps the unread patch
   * named** while the last snapshot stays drawn, as the models page does.
   */
  it('draws the catching-up line and held updates after a version gap', async () => {
    const forge = fakeConnection();
    mountWith(forge);
    forge.arrive({ kind: 'snapshot', subject: MODELS, ask: 1, version: 1, data: modelsWire });
    await vi.waitFor(() => {
      if (!document.body.textContent?.includes('cohere-transcribe-03-2026-Q4_K_M.gguf')) {
        throw new Error('the read has not landed');
      }
    });

    forge.arrive({
      kind: 'patch',
      subject: MODELS,
      version: 3,
      data: { in_use: modelsWire.in_use },
    });
    await vi.waitFor(() => {
      if (!document.body.textContent?.includes('Catching up with the server...')) {
        throw new Error('the gap notice has not landed');
      }
    });

    expect(document.body.textContent).toContain('Catching up with the server...');
    expect(document.body.textContent).toContain(
      '1 server update for the models could not be read and was kept',
    );
    expect(
      document.body.textContent,
      'the snapshot stays drawn while the gap notice shows',
    ).toContain('cohere-transcribe-03-2026-Q4_K_M.gguf');
  });

  /**
   * A refused read that still carries held patches draws the held line above
   * the server's refusal rather than losing it with the wire.
   */
  it('draws the held updates line above a refused read', async () => {
    const forge = fakeConnection();
    mountWith(forge);
    forge.arrive({ kind: 'snapshot', subject: MODELS, ask: 1, version: 1, data: modelsWire });
    await vi.waitFor(() => {
      if (!document.body.textContent?.includes('cohere-transcribe-03-2026-Q4_K_M.gguf')) {
        throw new Error('the read has not landed');
      }
    });
    forge.arrive({
      kind: 'patch',
      subject: MODELS,
      version: 3,
      data: { in_use: modelsWire.in_use },
    });
    await vi.waitFor(() => {
      if (!document.body.textContent?.includes('Catching up with the server...')) {
        throw new Error('the gap notice has not landed');
      }
    });
    forge.arrive({ kind: 'error', what: 'subscribe', why: 'no models on this forge' });
    await vi.waitFor(() => {
      if (!document.body.textContent?.includes('This forge would not answer for the models')) {
        throw new Error('the refusal has not landed');
      }
    });

    expect(document.body.textContent).toContain(
      '1 server update for the models could not be read and was kept',
    );
    expect(document.body.textContent).toContain(
      'This forge would not answer for the models: no models on this forge',
    );
    const models = axisFor('MODELS');
    expect(models?.querySelector('.note.bad'), 'the refusal is an error note').not.toBeNull();
    const notes = [...(models?.querySelectorAll('.note') ?? [])];
    expect(notes.length, 'the held line and the refusal both draw').toBeGreaterThanOrEqual(2);
    expect(notes[0]?.textContent, 'the held line stands above the refusal').toContain(
      'could not be read and was kept',
    );
    expect(notes.at(-1)?.textContent).toContain('This forge would not answer');
  });

  /** A panel with no connection draws the axes and the input alone: no models
   * block waiting on a read it will never send. */
  it('draws no models block without a connection', () => {
    app = mount(DictationPanel, {
      target: document.body,
      props: {
        axes: DEFAULT_AXES,
        defaults: DEFAULT_AXES,
        bind: 'right_cmd',
        mode: 'auto',
        device: null,
        onaxes: () => undefined,
        ondevice: () => undefined,
        onclose: () => undefined,
      },
    });
    flushSync();

    expect(axisFor('MODELS')).toBeUndefined();
    expect(document.body.textContent).not.toContain('reading the models this session runs');
    expect(document.body.textContent).toContain('INPUT DEVICE');
  });

  /** **When `forge.toml` pins a role the panel names the key**, and the
   * marker sits on that role's own label. */
  it('names the pin key a role forge.toml sets', async () => {
    const forge = fakeConnection();
    mountWith(forge);
    const pinned = {
      ...modelsWire,
      in_use: modelsWire.in_use.map((model) =>
        model.role === 'transcribing'
          ? {
              ...model,
              from: {
                from: 'config' as const,
                key: 'transcribe_model',
                variant: 'cohere-transcribe-03-2026',
              },
            }
          : model,
      ),
    };
    forge.arrive({ kind: 'snapshot', subject: MODELS, ask: 1, data: pinned });
    await vi.waitFor(() => {
      if (!document.body.textContent?.includes('cohere-transcribe-03-2026-Q4_K_M.gguf')) {
        throw new Error('the read has not landed');
      }
    });

    const transcribing = axisFor('TRANSCRIBING');
    expect(transcribing?.textContent).toContain('from forge.toml');
    expect(transcribing?.textContent).toContain('set by [dictate] transcribe_model');
    expect(transcribing?.querySelectorAll('button').length).toBe(0);
    expect(axisFor('CLEANUP')?.textContent).not.toContain('from forge.toml');
    expect(forge.dispatched).toEqual([]);
  });
});

/**
 * **A panel with no row of its own hangs off the host's PADDING box**, which is
 * what the `bottom: calc(100% + 6px)` this replaced measured against. The
 * review's thread card is a bordered host, and a border-box measurement hangs
 * the panel a border's height too high (#2527's gate).
 */
describe('the panel without a row above it', () => {
  it("hangs off the host's padding box, not its border box", () => {
    const host = document.createElement('div');
    document.body.append(host);
    Object.defineProperty(host, 'getBoundingClientRect', {
      configurable: true,
      value: () => ({
        top: 100,
        bottom: 700,
        height: 600,
        left: 0,
        right: 0,
        width: 0,
        x: 0,
        y: 100,
        toJSON: () => ({}),
      }),
    });
    // A 2px border, as the thread card draws.
    Object.defineProperty(host, 'clientTop', { configurable: true, value: 2 });
    Object.defineProperty(host, 'clientHeight', { configurable: true, value: 596 });

    app = mount(DictationPanel, {
      target: host,
      props: {
        axes: DEFAULT_AXES,
        defaults: DEFAULT_AXES,
        bind: 'right_cmd',
        mode: 'auto',
        device: null,
        onaxes: () => undefined,
        ondevice: () => undefined,
        onclose: () => undefined,
      },
    });
    flushSync();

    const pop = document.querySelector('.pop');
    if (!(pop instanceof HTMLElement)) throw new Error('the panel drew nothing to place');
    expect(pop.style.bottom, 'the hang ignored the border').toBe('602px');
    expect(pop.style.maxHeight, 'the room counted the border').toBe('90px');
  });
});
