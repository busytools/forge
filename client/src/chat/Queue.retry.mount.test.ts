// @vitest-environment jsdom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, describe, expect, it } from 'vitest';

import { subjectKey } from '../protocol';
import type { SessionSlot } from '../wire/types';
import { echoes } from './echoes.svelte';
import Queue from './Queue.svelte';

/**
 * The pile's retry, as MOUNTED DOM.
 *
 * **A retry needs words to send.** The handler returns at once on empty
 * words, so a button drawn over an image-only press is a control that does
 * nothing; the ending line alone says why the press failed.
 */
const SLOT: SessionSlot = { org: 'Busytools', project: 'forge', label: 'orchestrator' };
const seat = subjectKey({ session: SLOT });

const draw = (): ReturnType<typeof mount> => {
  const app = mount(Queue, {
    target: document.body,
    props: {
      rows: [],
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
});
