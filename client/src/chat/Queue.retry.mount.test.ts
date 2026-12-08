// @vitest-environment jsdom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, describe, expect, it } from 'vitest';

import { subjectKey } from '../protocol';
import type { QueueEnding, QueuedPromptRow } from '../session/wire';
import type { SessionSlot } from '../wire/types';
import { echoes } from './echoes.svelte';
import Queue from './Queue.svelte';

/**
 * The pile's retry, as MOUNTED DOM.
 *
 * **A retry needs words to send.** The handler returns at once on empty
 * words, so a button drawn over an image-only press, or over the ending the
 * core recorded for one, is a control that does nothing; the ending line
 * alone says why the press failed.
 */
const SLOT: SessionSlot = { org: 'Busytools', project: 'forge', label: 'orchestrator' };
const seat = subjectKey({ session: SLOT });
const down = {
  text: '',
  state: 'not_sent' as const,
  reason: 'the connection is down',
  source: 'you',
};

const draw = (
  over: { rows?: QueuedPromptRow[]; ended?: QueueEnding | null } = {},
): ReturnType<typeof mount> => {
  const app = mount(Queue, {
    target: document.body,
    props: {
      rows: over.rows ?? [],
      ended: over.ended ?? null,
      slot: SLOT,
      connection: { dispatch: () => Promise.resolve(null) } as never,
    },
  });
  flushSync();
  return app;
};

afterEach(() => {
  document.body.innerHTML = '';
  echoes.clearSeat(seat);
});

describe('the pile retry', () => {
  it('is offered over words that can be sent again', () => {
    echoes.post(seat, 'u-words', 'hello', false, 1);
    echoes.refuse(seat, 'u-words', 'the connection is down');
    const app = draw();
    try {
      expect(document.querySelector('button.retry'), 'words have a retry').not.toBeNull();
    } finally {
      void unmount(app);
    }
  });

  it('is not offered over an image-only press, which has no words to retry', () => {
    echoes.post(seat, 'u-image', '', false, 2);
    echoes.refuse(seat, 'u-image', 'the connection is down');
    const app = draw();
    try {
      expect(document.querySelector('button.retry'), 'nothing to send again').toBeNull();
      expect(document.body.textContent ?? '', 'the line still says why').toContain(
        'the connection is down',
      );
    } finally {
      void unmount(app);
    }
  });

  it('is not offered over an image-only press while other prompts are drawn', () => {
    // The pile's drawn state is the other rendering of the same refusal.
    echoes.post(seat, 'u-waiting', '', false, 3);
    echoes.refuse(seat, 'u-waiting', 'the seat went away');
    const app = draw({ rows: [{ uuid: 'q-other', source: 'you', text: 'queued words' }] });
    try {
      expect(document.querySelector('button.retry'), 'the empty press has no retry').toBeNull();
      expect(document.body.textContent ?? '', 'the reason is still drawn').toContain(
        'the seat went away',
      );
    } finally {
      void unmount(app);
    }
  });

  it('is not offered over an image-only ending while other prompts are drawn', () => {
    // The drawn pile is the other rendering of the core's own ending.
    const app = draw({
      rows: [{ uuid: 'q-other', source: 'you', text: 'queued words' }],
      ended: down,
    });
    try {
      expect(document.querySelector('button.retry'), 'nothing to send again').toBeNull();
      expect(document.body.textContent ?? '', 'the reason is still drawn').toContain(
        'the connection is down',
      );
    } finally {
      void unmount(app);
    }
  });

  it('is not offered over an image-only ending the core recorded', () => {
    const app = draw({ ended: down });
    try {
      expect(document.querySelector('button.retry'), 'nothing to send again').toBeNull();
      expect(document.body.textContent ?? '', 'the line still says why').toContain(
        'the connection is down',
      );
    } finally {
      void unmount(app);
    }
  });

  it('is offered over an ending that carries words', () => {
    const app = draw({ ended: { ...down, text: 'hello' } });
    try {
      expect(document.querySelector('button.retry'), 'words have a retry').not.toBeNull();
    } finally {
      void unmount(app);
    }
  });
});
