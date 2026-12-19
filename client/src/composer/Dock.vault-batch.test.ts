// @vitest-environment jsdom
/**
 * The vault batch card, driven through the shared Dock: every item in the
 * agent's order, the count, the rule line, the verbs, the locked variant, and
 * the scrollable list's own keys.
 */
import { readFileSync } from 'node:fs';

import { flushSync, mount, unmount } from 'svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

/** The shell's door, recorded per command so the gate's availability answers. */
const shell = vi.hoisted(() => ({
  inTauri: true,
  answers: new Map<string, (args?: Record<string, unknown>) => unknown>(),
}));

vi.mock('@tauri-apps/api/core', () => ({
  isTauri: (): boolean => shell.inTauri,
  invoke: (command: string, args?: Record<string, unknown>): Promise<unknown> => {
    const answer = shell.answers.get(command);
    if (answer === undefined) return Promise.reject(new Error(`no answer for ${command}`));
    return Promise.resolve(answer(args));
  },
}));

/** The vault consumer's release, which the card calls as its primary action,
 *  and the record this client minted when it enrolled. */
const consumer = vi.hoisted(() => ({
  releaseVaultMaterial: vi.fn(),
  enrolmentIdIfMinted: vi.fn(),
}));

vi.mock('../biometric/vault-enrolment', () => ({
  releaseVaultMaterial: consumer.releaseVaultMaterial,
  enrolmentIdIfMinted: consumer.enrolmentIdIfMinted,
}));

import Dock from './Dock.svelte';
import { setPlatform } from '../platform';
import { tauriPlatform } from '../platform/tauri';
import type { ServerMessage } from '../protocol';
import type { Ask } from './wire';

const SLOT = { org: 'TestOrg', project: 'proj', label: 'orchestrator' };

function aBatchAsk(needsUnlock = false): Ask {
  return {
    kind: 'vault_batch',
    request: {
      id: 'batch-1',
      summary: '3 vault actions, applied in order',
      // **A locked batch carries no decrypted names**: the core sends id-only
      // summaries and no item names until the session unlocks, while the
      // unlocked rows keep the names it resolved. The replaced attachment is
      // named by its id under lock, never its decrypted file name.
      actions: needsUnlock
        ? [
            {
              tool: 'vault__update',
              summary: "change password, notes on 'cipher-bank'",
              itemId: 'cipher-bank',
              itemName: null,
              field: null,
              destination: null,
              maskedDiff: 'notes, password changed',
              attachment: null,
            },
            {
              tool: 'vault__get',
              summary: 'read password for item cipher-notes',
              itemId: 'cipher-notes',
              itemName: null,
              field: 'password',
              destination: '/tmp/forge-vault-1/a-1',
              maskedDiff: null,
              attachment: null,
            },
            {
              tool: 'vault__attachment_put',
              summary: "replace 'att-recovery' on 'cipher-bank' with 'codes.txt'",
              itemId: 'cipher-bank',
              itemName: null,
              field: null,
              destination: null,
              maskedDiff: null,
              attachment: { name: 'codes.txt', size: 2048, replaces: 'att-recovery' },
            },
          ]
        : [
            {
              tool: 'vault__update',
              summary: "change password, notes on 'bank'",
              itemId: 'cipher-bank',
              itemName: 'bank',
              field: null,
              destination: null,
              maskedDiff: 'notes, password changed',
              attachment: null,
            },
            {
              tool: 'vault__get',
              summary: "read password for 'bank'",
              itemId: 'cipher-bank',
              itemName: 'bank',
              field: 'password',
              destination: '/tmp/forge-vault-1/a-1',
              maskedDiff: null,
              attachment: null,
            },
            {
              tool: 'vault__attachment_put',
              summary: "replace 'recovery.txt' on 'bank' with 'codes.txt'",
              itemId: 'cipher-bank',
              itemName: 'bank',
              field: null,
              destination: null,
              maskedDiff: null,
              attachment: { name: 'codes.txt', size: 2048, replaces: 'recovery.txt' },
            },
          ],
      needsUnlock,
    },
  };
}

let app: Record<string, unknown> | null = null;
const dispatched: unknown[][] = [];
/** The frames the card listens for: the live lock state arrives this way. */
const listeners: ((message: ServerMessage) => void)[] = [];

function mountDock(ask: Ask): void {
  app = mount(Dock, {
    target: document.body,
    props: {
      ask,
      slot: SLOT,
      connection: {
        claimVaultEnrolment: () => {},
        dispatch: (command: unknown, slot: unknown) => {
          dispatched.push([command, slot]);
          return Promise.resolve();
        },
        onMessage: (fn: (message: ServerMessage) => void) => {
          listeners.push(fn);
          return () => {
            const at = listeners.indexOf(fn);
            if (at !== -1) listeners.splice(at, 1);
          };
        },
      },
    },
  });
  flushSync();
}

/** Deliver a live lock frame, as the socket does. */
function sendLock(locked: boolean): void {
  for (const listener of listeners) {
    listener({
      kind: 'update',
      update: { vault_lock_changed: { locked } },
    } as unknown as ServerMessage);
  }
  flushSync();
}

/** Type into a masked field and let the bound state settle. */
function typeInto(input: HTMLInputElement, value: string): void {
  input.value = value;
  input.dispatchEvent(new Event('input', { bubbles: true }));
  flushSync();
}

/**
 * Let the gate's promises settle and redraw. The card asks the platform for
 * availability in an effect, so microtasks alone leave it in its first paint.
 */
async function settled(): Promise<void> {
  for (let turn = 0; turn < 6; turn += 1) await Promise.resolve();
  await new Promise((resolve) => setTimeout(resolve, 0));
  for (let turn = 0; turn < 6; turn += 1) await Promise.resolve();
  flushSync();
}

function button(text: string): HTMLButtonElement | null {
  const found = Array.from(document.querySelectorAll('button')).find(
    (candidate) => candidate.textContent?.trim().startsWith(text) === true,
  );
  return found ?? null;
}

/** The card's text with runs of whitespace folded, as a reader sees it. */
function drawn(): string {
  return (document.querySelector('.dock')?.textContent ?? '').replace(/\s+/g, ' ').trim();
}

beforeEach(() => {
  dispatched.length = 0;
  listeners.length = 0;
  shell.inTauri = true;
  shell.answers.clear();
  shell.answers.set('biometric_availability', () => ({ available: true, biometric: true }));
  consumer.releaseVaultMaterial.mockReset();
  consumer.enrolmentIdIfMinted.mockReset();
  consumer.enrolmentIdIfMinted.mockReturnValue(null);
  setPlatform(tauriPlatform);
});

afterEach(() => {
  if (app !== null) void unmount(app);
  app = null;
  document.body.innerHTML = '';
  setPlatform(null);
});

describe('the unlocked vault batch card', () => {
  it('draws every row in order with the count, the rule line and the approve-all label', async () => {
    mountDock(aBatchAsk());
    await settled();

    const head = document.querySelector('.dock .d-head .q');
    expect(head?.textContent?.replace(/\s+/g, ' ').trim(), 'the head counts the actions').toBe(
      '3 actions',
    );
    const headEl = document.querySelector('.dock .d-head');
    expect(
      headEl?.classList.contains('batch-head'),
      'the batch head wraps so the count never ellipsizes',
    ).toBe(true);
    expect(headEl?.classList.contains('wrap'), 'and never wears the page-root wrap class').toBe(
      false,
    );
    expect(
      document.querySelector('.dock .d-head .tag')?.textContent,
      'the head tag says it needs the reader',
    ).toContain('needs you');
    expect(
      document.querySelector('.dock .d-head .bt')?.textContent?.trim(),
      'the head names the card in words',
    ).toBe('Vault batch');
    expect(drawn(), 'the raw wire tool id never draws').not.toContain('vault__');
    const headEnd = document.querySelector('.dock .d-head .headend');
    expect(
      headEnd?.querySelector('.q')?.textContent?.replace(/\s+/g, ' ').trim(),
      'the count and the fold control share one end block',
    ).toBe('3 actions');
    expect(
      headEnd?.querySelector('.chevb'),
      'so the fold chevron never strands on a line of its own',
    ).not.toBeNull();
    expect(drawn(), 'the headline is the draft summary').toContain(
      '3 vault actions, applied in order',
    );

    const list = document.querySelector('.dock .vb');
    if (!(list instanceof HTMLElement)) throw new Error('the batch list did not draw');
    expect(list.getAttribute('tabindex'), 'the list is a keyboard tab stop').toBe('0');
    expect(list.getAttribute('role'), 'the list names its rows').toBe('list');
    expect(list.hasAttribute('data-vault-list'), 'the dock yields scroll keys to it').toBe(true);

    const rows = Array.from(list.querySelectorAll('.vb-item'));
    expect(rows).toHaveLength(3);
    for (const row of rows) {
      expect(row.getAttribute('role'), 'every row is a list item').toBe('listitem');
    }
    expect(
      rows.map((row) => row.querySelector('.vb-n')?.textContent),
      'the rows are numbered from one in order',
    ).toEqual(['1', '2', '3']);
    expect(rows[0]?.textContent, 'a row names the item it touches').toContain('item: bank');
    expect(rows[0]?.textContent, 'and the id the core named').toContain('id: cipher-bank');
    expect(
      rows[0]?.querySelector('.vb-desc.mono')?.textContent,
      'the id draws on the mono detail line',
    ).toBe('id: cipher-bank');
    expect(rows[0]?.querySelector('.vb-verb')?.textContent).toBe('update');
    expect(rows[0]?.querySelector('.vb-verb')?.classList.contains('bad')).toBe(false);
    expect(rows[0]?.textContent).toContain("change password, notes on 'bank'");
    expect(rows[0]?.textContent, 'and its masked diff').toContain('notes, password changed');
    expect(rows[1]?.querySelector('.vb-verb')?.textContent).toBe('read');
    expect(rows[1]?.textContent).toContain("read password for 'bank'");
    expect(rows[1]?.textContent, 'a get row names its field and destination').toContain(
      'field: password',
    );
    expect(rows[1]?.textContent).toContain('writes to: /tmp/forge-vault-1/a-1');
    expect(rows[2]?.querySelector('.vb-verb')?.textContent).toBe('upload');
    expect(rows[2]?.textContent).toContain("replace 'recovery.txt' on 'bank' with 'codes.txt'");
    expect(rows[2]?.textContent, 'an attachment row names its size and replacement').toContain(
      "attachment: codes.txt (2048 bytes) · replaces 'recovery.txt'",
    );
    expect(document.querySelector('.dock .vb-tool'), 'no raw tool span draws').toBeNull();

    expect(drawn(), 'the rule line states the order and partial-failure contract').toContain(
      'Every item is attempted in this order after approval. If one fails, the rest still run ' +
        'and the result names each item applied or failed.',
    );
    expect(button('Approve all 3'), 'the approve verb names the count').not.toBeNull();
    expect(button('Send back with a note')).not.toBeNull();
    expect(button('Decline')).not.toBeNull();
    expect(drawn(), 'the unlocked hint names the list, its diffs and the verbs').toContain(
      'Tab through the list, its diffs and the verbs',
    );
    expect(
      document.querySelector('.dock input[type="password"]'),
      'an unlocked card draws no unlock field',
    ).toBeNull();
    expect(drawn(), 'and no unlock line').not.toContain('Unlocking approves');
  });

  it('draws the destructive tone, the fallback word and no chip for an empty tool', async () => {
    const ask = aBatchAsk();
    if (ask.kind !== 'vault_batch') throw new Error('the fixture is a batch');
    ask.request = {
      ...ask.request,
      summary: '4 vault actions, applied in order',
      actions: [
        {
          tool: 'vault__trash',
          summary: "move 'old forum' to the trash",
          itemId: 'cipher-forum',
          itemName: 'old forum',
          field: null,
          destination: null,
          maskedDiff: null,
          attachment: null,
        },
        {
          tool: 'vault__folder_delete',
          summary: "delete folder 'Finance'",
          itemId: null,
          itemName: null,
          field: null,
          destination: null,
          maskedDiff: null,
          attachment: null,
        },
        {
          tool: 'vault__totp_code',
          summary: 'show a code',
          itemId: null,
          itemName: null,
          field: null,
          destination: null,
          maskedDiff: null,
          attachment: null,
        },
        {
          tool: '',
          summary: 'do a thing',
          itemId: null,
          itemName: null,
          field: null,
          destination: null,
          maskedDiff: null,
          attachment: null,
        },
      ],
    };
    mountDock(ask);
    await settled();

    const rows = Array.from(document.querySelectorAll('.dock .vb-item'));
    expect(rows).toHaveLength(4);
    expect(rows[0]?.querySelector('.vb-verb')?.textContent).toBe('trash');
    expect(rows[0]?.querySelector('.vb-verb')?.classList.contains('bad')).toBe(true);
    expect(rows[1]?.querySelector('.vb-verb')?.textContent).toBe('delete folder');
    expect(rows[1]?.querySelector('.vb-verb')?.classList.contains('bad')).toBe(true);
    expect(rows[2]?.querySelector('.vb-verb')?.textContent).toBe('totp code');
    expect(rows[2]?.querySelector('.vb-verb')?.classList.contains('bad')).toBe(false);
    expect(rows[3]?.querySelector('.vb-verb'), 'an empty tool draws no chip').toBeNull();
    expect(rows[3]?.textContent, 'the row keeps its summary').toContain('do a thing');
    expect(drawn(), 'the raw wire prefix never draws').not.toContain('vault__');
  });

  it("keeps the core's retry and confirmation headlines", async () => {
    for (const summary of [
      'the master password was refused; type it again to retry',
      'the reveal destination moved; approving runs the batch at the new destination',
    ]) {
      const ask = aBatchAsk();
      if (ask.kind !== 'vault_batch') throw new Error('the fixture is a batch');
      ask.request = { ...ask.request, summary };
      mountDock(ask);
      await settled();

      expect(
        document.querySelector('.dock .d-q')?.textContent?.trim(),
        'the headline is the core summary verbatim',
      ).toBe(summary);
      expect(drawn(), 'the raw wire prefix never draws').not.toContain('vault__');

      if (app !== null) await unmount(app);
      app = null;
      document.body.innerHTML = '';
    }
  });

  it('draws a one-action batch with the bare approve verb', async () => {
    const one = aBatchAsk();
    if (one.kind !== 'vault_batch') throw new Error('the fixture is a batch');
    one.request = {
      ...one.request,
      summary: '1 vault action, applied in order',
      actions: one.request.actions.slice(0, 1),
    };
    mountDock(one);
    await settled();

    expect(
      document.querySelector('.dock .d-head .q')?.textContent?.replace(/\s+/g, ' ').trim(),
      'the head counts one action',
    ).toBe('1 action');
    const labels = Array.from(document.querySelectorAll('.dock .acts button')).map((candidate) =>
      candidate.textContent?.trim(),
    );
    expect(labels, 'a lone action reads as the bare approve verb').toContain('Approve');
    expect(labels, 'and never Approve all 1').not.toContain('Approve all 1');
  });

  it('names each masked-diff region for its own row', async () => {
    const ask = aBatchAsk();
    if (ask.kind !== 'vault_batch') throw new Error('the fixture is a batch');
    ask.request.actions = [
      {
        tool: 'vault__update',
        summary: "change password on 'bank'",
        itemId: 'cipher-bank',
        itemName: 'bank',
        field: 'password',
        destination: null,
        maskedDiff: 'password changed',
        attachment: null,
      },
      {
        tool: 'vault__update',
        summary: 'change notes',
        itemId: 'cipher-other',
        itemName: null,
        field: 'notes',
        destination: null,
        maskedDiff: 'notes changed',
        attachment: null,
      },
    ];
    mountDock(ask);
    await settled();

    const labels = Array.from(document.querySelectorAll('.dock .vb pre.wv[role="region"]')).map(
      (region) => region.getAttribute('aria-label'),
    );
    expect(labels, 'each diff region names its own action').toEqual([
      'the change for action 1 (bank) with every secret value masked',
      'the change for action 2 with every secret value masked',
    ]);
  });

  it('draws a batch whose actions did not narrow as not approvable, but still declineable', async () => {
    const empty = aBatchAsk();
    if (empty.kind !== 'vault_batch') throw new Error('the fixture is a batch');
    empty.request = {
      ...empty.request,
      summary: 'batch of unreadable actions',
      actions: [],
    };
    mountDock(empty);
    await settled();

    const alert = document.querySelector('.dock [role="alert"]');
    expect(alert?.textContent?.trim(), 'the card says the list is unreadable').toBe(
      'this batch carries no readable actions',
    );
    expect(
      alert?.classList.contains('desc') === true && alert?.classList.contains('why') === true,
      'in the desc why class',
    ).toBe(true);
    expect(document.querySelector('.dock .vb'), 'no empty list box draws').toBeNull();

    const verbs = Array.from(document.querySelectorAll<HTMLButtonElement>('.dock .acts button'));
    expect(
      verbs.map((verb) => verb.textContent?.trim()),
      'the verbs draw with the bare approve label, never Approve all 0',
    ).toEqual(['Approve', 'Send back with a note', 'Decline']);
    expect(button('Approve')?.disabled, 'Approve stays unavailable').toBe(true);
    expect(button('Send back with a note')?.disabled, 'Send back stays unavailable').toBe(true);
    expect(button('Decline')?.disabled, 'Decline is the live way out').toBe(false);
    expect(
      document.querySelector('.dock .keys'),
      'the hint row is suppressed rather than promising stops nothing draws',
    ).toBeNull();
    expect(drawn(), 'and no misleading tab hint is drawn').not.toContain('Tab through');
    expect(drawn()).not.toContain('Tab between');
    expect(drawn()).not.toContain('Enter activates');
    expect(drawn(), 'the raw wire prefix never draws').not.toContain('vault__');

    button('Decline')?.click();
    await settled();
    expect(dispatched, 'Decline sends the decline answer').toEqual([
      [{ respond_vault_ask: { key: SLOT, id: 'batch-1', answer: { decision: 'decline' } } }, SLOT],
    ]);
  });

  it('lets Escape decline an empty batch so the held card is not a dead end', async () => {
    const empty = aBatchAsk();
    if (empty.kind !== 'vault_batch') throw new Error('the fixture is a batch');
    empty.request = {
      ...empty.request,
      summary: 'batch of unreadable actions',
      actions: [],
    };
    mountDock(empty);
    await settled();

    const card = document.querySelector('.dock');
    if (!(card instanceof HTMLElement)) throw new Error('the dock did not draw');
    card.focus();
    card.dispatchEvent(
      new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }),
    );
    await settled();

    expect(dispatched, 'Escape sends the decline answer').toEqual([
      [{ respond_vault_ask: { key: SLOT, id: 'batch-1', answer: { decision: 'decline' } } }, SLOT],
    ]);
  });

  it('sends the approve answer with the batch id when Approve all is pressed', async () => {
    mountDock(aBatchAsk());
    await settled();

    button('Approve all 3')?.click();
    await settled();

    expect(dispatched).toEqual([
      [{ respond_vault_ask: { key: SLOT, id: 'batch-1', answer: { decision: 'approve' } } }, SLOT],
    ]);
  });

  it('sends the decline answer with the batch id', async () => {
    mountDock(aBatchAsk());
    await settled();

    button('Decline')?.click();
    await settled();

    expect(dispatched).toEqual([
      [{ respond_vault_ask: { key: SLOT, id: 'batch-1', answer: { decision: 'decline' } } }, SLOT],
    ]);
  });

  it('sends one send-back note for the whole batch', async () => {
    mountDock(aBatchAsk());
    await settled();

    button('Send back with a note')?.click();
    flushSync();
    const note = document.querySelector('.dock .sendback textarea');
    if (!(note instanceof HTMLTextAreaElement)) throw new Error('the dock drew no note field');
    note.value = 'skip the trash, keep the update';
    note.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    const sendBack = document.querySelector('.dock .sendback button');
    if (!(sendBack instanceof HTMLButtonElement))
      throw new Error('the dock drew no send-back verb');
    sendBack.click();
    await settled();

    expect(dispatched).toEqual([
      [
        {
          respond_vault_ask: {
            key: SLOT,
            id: 'batch-1',
            answer: { decision: 'send_back', note: 'skip the trash, keep the update' },
          },
        },
        SLOT,
      ],
    ]);
  });

  it('lets the focused list keep its scroll keys instead of the dock swallowing them', async () => {
    mountDock(aBatchAsk());
    await settled();

    const list = document.querySelector('.dock .vb');
    if (!(list instanceof HTMLElement)) throw new Error('the batch list did not draw');
    list.focus();
    expect(document.activeElement, 'the list took focus').toBe(list);

    const key = new KeyboardEvent('keydown', {
      key: 'ArrowDown',
      bubbles: true,
      cancelable: true,
    });
    list.dispatchEvent(key);

    expect(key.defaultPrevented, 'ArrowDown is left to the list to scroll').toBe(false);
    expect(document.activeElement, 'and the keyboard stays on the list').toBe(list);
  });
});

describe('the locked vault batch card', () => {
  it('draws the unlock fields, the disabled approve and the unlock line', async () => {
    mountDock(aBatchAsk(true));
    await settled();

    expect(
      document.querySelectorAll('.dock input[type="password"]').length,
      'the master-password field is drawn',
    ).toBe(1);
    expect(
      document.querySelector('.dock input[autocomplete="one-time-code"]'),
      'the optional 2FA field is drawn',
    ).not.toBeNull();
    const approve = button('Approve all 3');
    expect(approve, 'the approve verb is still the batch label').not.toBeNull();
    expect(approve?.disabled, 'it cannot run without the master password').toBe(true);
    expect(drawn(), 'the locked hint names the list, its diffs and the fields').toContain(
      'Tab through the list, its diffs and the fields',
    );
    expect(drawn(), 'the card says unlocking approves and runs every action').toContain(
      'Unlocking approves and runs every action, in this order.',
    );
    expect(drawn(), 'the locked batch draws no item lines').not.toContain('item:');
    expect(
      drawn().replaceAll('cipher-bank', ''),
      'nor any decrypted item name beyond its cipher id',
    ).not.toContain('bank');
    for (const phrase of ['operation card', 'second phase', 'fresh id']) {
      expect(drawn(), `the locked batch card never says ${phrase}`).not.toContain(phrase);
    }
    expect(drawn(), 'the locked update summary lists the fields its diff masks').toContain(
      "change password, notes on 'cipher-bank'",
    );
    expect(drawn(), 'the locked attachment row names the replaced attachment by its id').toContain(
      "replace 'att-recovery' on 'cipher-bank' with 'codes.txt'",
    );
    expect(drawn(), 'and never its decrypted file name').not.toContain('recovery.txt');
    expect(drawn(), 'and names the ids the core sent').toContain('id: cipher-bank');
    expect(drawn()).toContain('id: cipher-notes');
    expect(drawn(), 'the raw wire prefix never draws').not.toContain('vault__');
  });

  it('sends the master password with the batch id when the locked card approves', async () => {
    mountDock(aBatchAsk(true));
    await settled();

    const password = document.querySelector('.dock input[type="password"]');
    if (!(password instanceof HTMLInputElement)) {
      throw new Error('the locked card drew no masked password field');
    }
    typeInto(password, 'open sesame');
    const approve = button('Approve all 3');
    expect(approve?.disabled, 'a password makes the approve available').toBe(false);
    approve?.click();
    await settled();

    expect(dispatched).toEqual([
      [
        {
          respond_vault_ask: {
            key: SLOT,
            id: 'batch-1',
            answer: { decision: 'approve', master_password: 'open sesame' },
          },
        },
        SLOT,
      ],
    ]);
  });

  it('runs the device gesture and sends the released material for the batch id', async () => {
    consumer.enrolmentIdIfMinted.mockReturnValue('device-1');
    consumer.releaseVaultMaterial.mockResolvedValue({
      outcome: 'released',
      material: { refresh_token: 'refresh-1', user_key: 'user-key-1' },
    });
    mountDock(aBatchAsk(true));
    await settled();

    expect(
      button('Approve all 3'),
      'the gesture is the primary action, not a bare approve',
    ).toBeNull();
    expect(
      button('Unlock and approve with this device'),
      'the gesture names this device',
    ).not.toBeNull();
    expect(
      document.querySelector('.dock input[type="password"]'),
      'the password fields stay closed until they are asked for',
    ).toBeNull();
    expect(drawn(), 'the hint names the list and its diffs before the verbs').toContain(
      'Tab through the list, its diffs and the verbs',
    );
    expect(drawn(), 'and promises Enter unlocks').toContain(
      'Enter unlocks and approves with this device',
    );
    expect(drawn(), 'not the single card tab hint').not.toContain('Tab to the password');
    expect(drawn(), 'the raw wire prefix never draws').not.toContain('vault__');
    button('Unlock and approve with this device')?.click();
    await settled();

    expect(
      consumer.releaseVaultMaterial,
      'the consumer was asked to release',
    ).toHaveBeenCalledOnce();
    expect(dispatched).toEqual([
      [
        {
          respond_vault_ask: {
            key: SLOT,
            id: 'batch-1',
            answer: {
              decision: 'approve',
              released: { refresh_token: 'refresh-1', user_key: 'user-key-1' },
            },
          },
        },
        SLOT,
      ],
    ]);
  });

  it('names the device password when the platform falls back to it', async () => {
    consumer.enrolmentIdIfMinted.mockReturnValue('device-1');
    shell.answers.set('biometric_availability', () => ({ available: true, biometric: false }));
    consumer.releaseVaultMaterial.mockResolvedValue({
      outcome: 'released',
      material: { refresh_token: 'refresh-1', user_key: 'user-key-1' },
    });
    mountDock(aBatchAsk(true));
    await settled();

    expect(
      button('Approve all 3'),
      'the gesture is the primary action, not a bare approve',
    ).toBeNull();
    expect(
      button('Unlock and approve with the device password'),
      'the gesture is named for the device password',
    ).not.toBeNull();
    expect(drawn(), 'and promises Enter unlocks with the device password').toContain(
      'Enter unlocks and approves with the device password',
    );

    button('Unlock and approve with the device password')?.click();
    await settled();

    expect(
      consumer.releaseVaultMaterial,
      'the consumer was asked to release',
    ).toHaveBeenCalledOnce();
    expect(dispatched).toEqual([
      [
        {
          respond_vault_ask: {
            key: SLOT,
            id: 'batch-1',
            answer: {
              decision: 'approve',
              released: { refresh_token: 'refresh-1', user_key: 'user-key-1' },
            },
          },
        },
        SLOT,
      ],
    ]);
  });

  it('clears the refusal and password state when the session unlocks elsewhere', async () => {
    mountDock(aBatchAsk(false));
    await settled();
    expect(button('Approve all 3')?.disabled, 'the unlocked card approves without a password').toBe(
      false,
    );

    sendLock(true);
    await settled();
    const password = document.querySelector('.dock input[type="password"]');
    if (!(password instanceof HTMLInputElement)) {
      throw new Error('the lock frame drew no masked password field');
    }
    expect(button('Approve all 3')?.disabled, 'the locked card waits for the password').toBe(true);

    password.dispatchEvent(
      new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }),
    );
    flushSync();
    const alert = document.querySelector('.dock .unlock [role="alert"]');
    expect(alert?.textContent, 'the locked guard says why nothing was sent').toContain(
      'the vault is locked',
    );
    const helper = Array.from(document.querySelectorAll('.dock .desc')).find(
      (line) =>
        line.textContent?.trim() === 'Unlocking approves and runs every action, in this order.',
    );
    expect(helper, 'the helper line draws below the unlock block').toBeDefined();
    expect(helper?.closest('.unlock'), 'outside the unlock block').toBeNull();
    expect(
      alert !== null && helper !== undefined
        ? (alert.compareDocumentPosition(helper) & Node.DOCUMENT_POSITION_FOLLOWING) !== 0
        : false,
      'the refusal precedes the helper line',
    ).toBe(true);

    typeInto(password, 'typed-secret');
    sendLock(false);
    await settled();
    expect(
      document.querySelector('.dock [role="alert"]'),
      'the refusal clears with the lock',
    ).toBeNull();
    expect(
      document.querySelector('.dock input[type="password"]'),
      'the unlock fields stand down',
    ).toBeNull();
    expect(button('Approve all 3')?.disabled, 'the unlocked card approves again').toBe(false);

    sendLock(true);
    await settled();
    const again = document.querySelector('.dock input[type="password"]');
    expect(
      again instanceof HTMLInputElement && again.value,
      'no typed password outlives the unlock',
    ).toBe('');
    expect(button('Approve all 3')?.disabled, 'and a fresh lock asks for the password again').toBe(
      true,
    );
  });

  it('carries the typed password when a lock frame locks an unlocked batch card', async () => {
    mountDock(aBatchAsk(false));
    await settled();
    expect(button('Approve all 3')?.disabled, 'precondition: the unlocked batch approves').toBe(
      false,
    );

    sendLock(true);
    await settled();
    for (const phrase of ['operation card', 'second phase', 'fresh id']) {
      expect(drawn(), `the lock-frame batch card never says ${phrase}`).not.toContain(phrase);
    }
    const password = document.querySelector('.dock input[type="password"]');
    if (!(password instanceof HTMLInputElement)) {
      throw new Error('the lock frame drew no masked password field');
    }
    typeInto(password, 'typed-secret');
    const approve = button('Approve all 3');
    expect(approve?.disabled, 'the typed password makes the approve live').toBe(false);
    approve?.click();
    await settled();

    expect(dispatched, 'the approval carries the unlock material from the lock frame').toEqual([
      [
        {
          respond_vault_ask: {
            key: SLOT,
            id: 'batch-1',
            answer: { decision: 'approve', master_password: 'typed-secret' },
          },
        },
        SLOT,
      ],
    ]);
  });

  it('leaves Enter on the batch list and its diffs inert under the device gesture', async () => {
    consumer.enrolmentIdIfMinted.mockReturnValue('device-1');
    consumer.releaseVaultMaterial.mockResolvedValue({
      outcome: 'released',
      material: { refresh_token: 'refresh-1', user_key: 'user-key-1' },
    });
    mountDock(aBatchAsk(true));
    await settled();
    expect(
      button('Unlock and approve with this device'),
      'precondition: the gesture is the primary action',
    ).not.toBeNull();

    const list = document.querySelector('.dock .vb');
    if (!(list instanceof HTMLElement)) throw new Error('the batch list did not draw');
    list.focus();
    expect(document.activeElement, 'the list took focus').toBe(list);
    list.dispatchEvent(
      new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }),
    );
    await settled();
    expect(
      consumer.releaseVaultMaterial,
      'Enter on the list runs no gesture',
    ).not.toHaveBeenCalled();
    expect(dispatched, 'and sends no answer').toHaveLength(0);

    const diff = list.querySelector('pre.wv');
    if (!(diff instanceof HTMLElement)) throw new Error('the masked diff did not draw');
    diff.focus();
    expect(document.activeElement, 'the diff took focus').toBe(diff);
    diff.dispatchEvent(
      new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }),
    );
    await settled();
    expect(consumer.releaseVaultMaterial, 'Enter on a diff runs no gesture').not.toHaveBeenCalled();
    expect(dispatched, 'and sends no answer').toHaveLength(0);
  });
});

describe('the vault batch sheet', () => {
  // A path rather than `new URL(..., import.meta.url)`: jsdom hands a test an
  // http URL, which `readFileSync` refuses.
  const sheet = readFileSync('src/assets/web.css', 'utf8').replace(/\/\*[\s\S]*?\*\//g, ' ');

  it('scopes the head modifier and keeps the row padding and chip rules', () => {
    expect(sheet, 'the dock head modifier targets batch-head').toMatch(
      /\.dock \.d-head\.batch-head\b/,
    );
    expect(sheet, 'no dock head wears the page-root wrap class').not.toMatch(
      /\.dock \.d-head\.wrap\b/,
    );
    const item = sheet.match(/\.dock \.vb-item\s*\{([^}]*)\}/)?.[1] ?? '';
    expect(item, 'the batch row tightens to 7px vertical padding').toContain('padding: 7px 11px');
    expect(sheet, 'the raw tool span rule is gone').not.toMatch(/\.dock \.vb-tool\s*\{/);
    expect(sheet, 'the verb chip rule exists').toMatch(/\.dock \.vb-verb\s*\{/);
    const bad = sheet.match(/\.dock \.vb-verb\.bad\s*\{([^}]*)\}/)?.[1] ?? '';
    expect(bad, 'the destructive chip tints with the failure tone').toContain(
      'color-mix(in srgb, var(--bad) 8%, var(--s1))',
    );
  });
});
