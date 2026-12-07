// @vitest-environment jsdom
import { flushSync, mount, unmount } from 'svelte';
import { writable } from 'svelte/store';
import { afterEach, describe, expect, it, vi } from 'vitest';

import type { ClientMessage, ServerMessage } from '../protocol';
import type { Connection } from '../socket';
import type { SessionSlot } from '../wire/types';

/**
 * The list is a stub, as it is for the scroll tests: what has to be seen here
 * is what the column HANDS the list as the page re-reads, and `virtua` measures
 * through APIs jsdom does not implement.
 */
vi.mock('virtua/svelte', async () => {
  const { default: List } = await import('./testing/List.svelte');
  return { VList: List };
});

// The column's record is frozen where the class publishes it, so a write into
// any part of it - a page re-read included - throws here too.
vi.mock('./conversation', async (importOriginal) => {
  const { frozenConversation } = await import('./testing/frozen');
  return frozenConversation(await importOriginal<typeof import('./conversation')>());
});

const { default: Churned } = await import('./testing/Churned.svelte');
const { installResizeObserver } = await import('./testing/viewport');

installResizeObserver();

const ORCHESTRATOR: SessionSlot = { org: 'Busytools', project: 'forge', label: 'orchestrator' };

/** The connection the column reaches for, and the asks it makes of it. */
function stub() {
  const listeners = new Set<(message: ServerMessage) => void>();
  const asks: ClientMessage[] = [];
  const connection = {
    more: (conversation: SessionSlot, before: string | null, turns: number) => {
      asks.push({ kind: 'more', conversation, before, turns });
      return true;
    },
    onMessage: (fn: (message: ServerMessage) => void) => {
      listeners.add(fn);
      return () => listeners.delete(fn);
    },
    onStatus: () => () => undefined,
    // The seat made for this connection asks whether it is still alive before
    // taking its page listeners.
    status: () => 'open' as const,
    // The chat holds the seat's subscription for its own lifetime (the maintainer,
    // 2026-10-09); this stub only has to answer the pair.
    subscribe: () => ({ state: () => ({ kind: 'loading' }) }),
    unsubscribe: () => undefined,
    store: () => undefined,
  } as unknown as Connection;

  return {
    connection,
    asks,
    /** The page the server would answer `more` with. */
    answer(turns: unknown[]): void {
      for (const fn of listeners)
        fn({ kind: 'page', conversation: ORCHESTRATOR, turns, cursor: null });
      flushSync();
    },
  };
}

let app: Record<string, unknown> | null = null;

afterEach(async () => {
  if (app !== null) await unmount(app);
  app = null;
  document.body.innerHTML = '';
});

/**
 * The column under the page it really draws in.
 *
 * **The page re-derives what it hands the column on every read it makes**, and
 * a seat re-reads on every frame it emits while its words arrive. Re-writing an
 * object-valued prop counts as a change however equal it is, so a column whose
 * conversation is keyed on its props is torn down and rebuilt many times a
 * second - which a reader sees as the column flickering between their
 * conversation and its own loading state.
 */
describe('the chat column under a page that re-reads', () => {
  it('keeps the conversation it built when the page hands its props over again', () => {
    const server = stub();
    const reads = writable(0);
    app = mount(Churned, {
      target: document.body,
      props: { slot: ORCHESTRATOR, connection: server.connection, reads },
    });
    flushSync();
    server.answer([{ key: 't1', messages: [{ type: 'assistant', uuid: 'a1' }] }]);
    // The column itself, not a string the cut removed from it: the state this
    // test guards is that the SAME column survives the page's own re-reads.
    const column = document.querySelector('.conv');
    expect(column, 'the page answered and the column did not draw').not.toBeNull();

    reads.set(1);
    flushSync();
    reads.set(2);
    flushSync();

    expect(
      server.asks,
      "the page's own read asked the server nothing: the subscribe answered the page",
    ).toEqual([]);
    expect(document.querySelector('.conv'), "the page's own read rebuilt the column").toBe(column);
  });

  it("draws what a Read came back with as the page's own code panel", () => {
    const server = stub();
    app = mount(Churned, {
      target: document.body,
      props: { slot: ORCHESTRATOR, connection: server.connection, reads: writable(0) },
    });
    flushSync();
    server.answer([
      {
        key: 't1',
        messages: [
          {
            type: 'assistant',
            uuid: 'a1',
            message: {
              role: 'assistant',
              model: 'claude-opus-5',
              content: [
                {
                  type: 'tool_use',
                  id: 'c1',
                  name: 'Read',
                  input: { file_path: 'crates/forge-server/src/family.rs' },
                },
              ],
            },
          },
          {
            type: 'user',
            uuid: 'r1',
            message: {
              role: 'user',
              content: [{ type: 'tool_result', tool_use_id: 'c1', content: 'pub fn main() {}' }],
            },
          },
        ],
      },
    ]);

    // The panel the fence in a message also draws, so a slip in the builder
    // leaves both surfaces wrong rather than one.
    // The body is drawn onto the open: the row is opened the way a reader
    // opens it, and then the panel reads.
    const row = document.querySelector('details.leaf');
    if (!(row instanceof HTMLDetailsElement)) throw new Error('the read row drew no details');
    row.open = true;
    row.dispatchEvent(new Event('toggle'));
    flushSync();

    expect(document.body.innerHTML, 'the read body is the code panel').toContain(
      '<div class="code panel">',
    );
    expect(
      document.body.innerHTML,
      'and the header names the language the call path names',
    ).toContain('<div class="lang">rust</div>');
  });
});
