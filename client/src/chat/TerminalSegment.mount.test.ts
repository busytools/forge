// @vitest-environment jsdom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';

vi.mock('../terminal/link', () => ({
  clearTerminalLink: vi.fn(),
  installTerminal: vi.fn(),
  terminalLink: () => ({
    attachable: true,
    show: vi.fn((_seat: unknown, id: number) => Promise.resolve(id)),
    hide: vi.fn(() => Promise.resolve()),
    input: vi.fn(),
    resize: vi.fn(),
    pause: vi.fn(),
    close: vi.fn(),
    onFrame: () => () => {},
    onView: () => () => {},
    onState: () => () => {},
  }),
}));

import TerminalSegment from './TerminalSegment.svelte';
import { terminalRecord } from '../terminal/record.svelte';
import { surface } from '../terminal/surface.svelte';
import type { TerminalSummary } from '../wire/terminal';

const seat = { org: 'TestOrg', project: 'proj', label: 'orchestrator' };

function summary(over: Partial<TerminalSummary> = {}): TerminalSummary {
  return {
    id: 1,
    shell: '/bin/zsh',
    cwd: '/tmp',
    alive: true,
    state: { running: false },
    held: false,
    ...over,
  };
}

let instance: ReturnType<typeof mount> | null = null;
let host: HTMLElement | null = null;

afterEach(() => {
  if (instance !== null) void unmount(instance);
  instance = null;
  if (host !== null) host.remove();
  host = null;
  surface.phase = 'closed';
  surface.seat = null;
  surface.id = null;
  surface.viewer = null;
  surface.controller = null;
  terminalRecord.terminal = null;
  terminalRecord.seat = null;
});

function draw(terminal: TerminalSummary | null, sessionless = false): string {
  if (instance !== null) void unmount(instance);
  instance = null;
  if (host !== null) host.remove();
  const target = document.createElement('div');
  host = target;
  document.body.appendChild(target);
  terminalRecord.terminal = terminal;
  instance = mount(TerminalSegment, {
    target,
    props: { slot: seat, sessionless },
  });
  flushSync();
  return target.textContent ?? '';
}

describe('the terminal strip row', () => {
  it('draws the state in words and offers show', () => {
    const text = draw(summary({ state: { ...summary().state, running: true } }));
    expect(text).toContain('terminal');
    expect(text).toContain('a command is running');
    expect(text).toContain('show');
  });

  it('says a parked hand-off is waiting for the person', () => {
    const text = draw(summary({ held: true }));
    expect(text).toContain('waiting for you');
  });

  it('is the person door on a seat with no terminal', () => {
    const text = draw(null);
    expect(text).toContain('terminal');
    expect(text).toContain('off');
    expect(text).toContain('start');
  });

  it('draws no door and says why when the seat holds no session', () => {
    const text = draw(null, true);
    expect(text).toContain('terminal');
    expect(text).toContain('the seat has no session yet - start it first');
    expect(host?.querySelector('button'), 'a seat with no session gets no door').toBeNull();
  });

  it('is one pill with the terminal glyph, the state dot and its door', () => {
    const target = document.createElement('div');
    document.body.appendChild(target);
    host = target;
    terminalRecord.terminal = summary();
    instance = mount(TerminalSegment, { target, props: { slot: seat } });
    flushSync();
    const pill = target.querySelector('button.tm-tog');
    expect(pill, 'the row is one button').not.toBeNull();
    expect(target.querySelectorAll('button').length, 'and not a second button inside it').toBe(1);
    expect(pill?.querySelector('use')?.getAttribute('href'), 'the terminal glyph').toBe(
      '#i-square-terminal',
    );
    expect(pill?.querySelector('.dot.idle'), 'the state mark').not.toBeNull();
    expect(pill?.textContent, 'the word, the state and the door').toContain('terminal');
    expect(pill?.textContent).toContain('idle');
    expect(pill?.textContent).toContain('show');
  });

  it('words each surviving strip state and refuses the removed inferred-input copy', () => {
    expect(draw(summary({ alive: false })), 'an exited shell').toContain('exited');

    expect(
      draw(summary({ state: { ...summary().state, running: true } })),
      'a running command',
    ).toContain('a command is running');

    expect(draw(summary({ held: true })), 'a parked hand-off').toContain('waiting for you');

    expect(draw(summary()), 'an idle shell').toContain('idle');

    // A v50-shaped summary carrying either inferred input kind: the strip's
    // removed password branch ("a password is wanted") and confirm branch
    // ("waiting for you", with the held mark) never return.
    for (const kind of ['password', 'confirm'] as const) {
      const v50 = {
        ...summary(),
        state: { running: false, input_expected: { kind } },
      } as TerminalSummary;
      const text = draw(v50);
      expect(text, `the idle shell (${kind})`).toContain('idle');
      expect(text, `no removed password copy (${kind})`).not.toContain('a password is wanted');
      expect(text, `no held copy from the confirm arm (${kind})`).not.toContain('waiting for you');
      expect(host?.querySelector('.dot.idle'), `the idle mark (${kind})`).not.toBeNull();
      expect(host?.querySelector('.dot.warn'), `not the held/warn mark (${kind})`).toBeNull();
    }
  });

  it('says you have control when this page fronts the terminal and holds its keyboard', () => {
    surface.phase = 'live';
    surface.seat = seat;
    surface.id = 1;
    surface.viewer = 9;
    surface.controller = 9;
    const text = draw(summary());
    expect(text, 'the holder reads its own role').toContain('you have control');
    expect(text, 'and the door says hide while fronting').toContain('hide');
    expect(text, 'not the held sentence').not.toContain('waiting for you');
    expect(text, 'not the idle word').not.toContain('idle');
  });
});
