// @vitest-environment jsdom
/**
 * The locked vault card's states, driven through the vault consumer's release
 * mock.
 *
 * **What the card draws at each step is the claim**: the gesture where the
 * device offers one, the password one click beneath it, the working state
 * while the OS prompt is up, and the platform's own words when the gesture
 * refuses - with the password beside them and the card still standing, because
 * a refused gesture must not cost the call the person was answering.
 */
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

/** The shell's door, recorded per command so a case can answer each one. */
const shell = vi.hoisted(() => ({
  inTauri: true,
  answers: new Map<string, (args?: Record<string, unknown>) => unknown>(),
  calls: [] as { command: string; args?: Record<string, unknown> | undefined }[],
}));

vi.mock('@tauri-apps/api/core', () => ({
  isTauri: (): boolean => shell.inTauri,
  invoke: (command: string, args?: Record<string, unknown>): Promise<unknown> => {
    shell.calls.push({ command, args });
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
import { NO_WORD_AFTER_MS } from '../chat/queue';
import { setPlatform } from '../platform';
import { tauriPlatform } from '../platform/tauri';
import type { ServerMessage } from '../protocol';
import type { Ask } from './wire';

const SLOT = { org: 'TestOrg', project: 'proj', label: 'orchestrator' };

function aVaultAsk(needsUnlock = true): Ask {
  return {
    kind: 'vault',
    request: {
      id: 'vault-1',
      tool: 'vault__get',
      // **A locked card carries no decrypted name**: the core sends an id-only
      // summary and no item name until the session unlocks, so the locked
      // fixture holds no key and the unlocked one keeps the named item.
      summary: needsUnlock ? 'read password for item cipher-id' : "read the password for 'bank'",
      itemId: 'cipher-id',
      itemName: needsUnlock ? null : 'bank',
      field: 'password',
      destination: null,
      maskedDiff: null,
      attachment: null,
      needsUnlock,
    },
  };
}

let app: Record<string, unknown> | null = null;
const dispatched: unknown[][] = [];
/** Whether a dispatch is held open like a wedged writer that never answers. */
let wedgeDispatch = false;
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
          return wedgeDispatch ? new Promise<void>(() => {}) : Promise.resolve();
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

/**
 * Let the gate's promises settle and redraw. The shell's `invoke` resolves on
 * a macrotask, so microtasks alone leave the card in its first paint.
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
  wedgeDispatch = false;
  shell.calls.length = 0;
  shell.inTauri = true;
  shell.answers.clear();
  shell.answers.set('biometric_availability', () => ({ available: true, biometric: true }));
  consumer.releaseVaultMaterial.mockReset();
  consumer.enrolmentIdIfMinted.mockReset();
  consumer.enrolmentIdIfMinted.mockReturnValue('device-1');
  setPlatform(tauriPlatform);
});

afterEach(() => {
  if (app !== null) void unmount(app);
  app = null;
  document.body.innerHTML = '';
  setPlatform(null);
});

describe('the locked vault card with an enrolment', () => {
  it('draws the gesture as the primary action, with the password beneath it', async () => {
    mountDock(aVaultAsk());
    await settled();

    expect(
      button('Unlock and approve with this device'),
      'the gesture is the primary action',
    ).not.toBeNull();
    expect(button('use the Vaultwarden password'), 'the password is one click away').not.toBeNull();
    expect(drawn(), 'the card says unlocking approves and runs this call').toContain(
      'Unlocking approves and runs this call.',
    );
    expect(drawn(), 'the locked card draws no item line').not.toContain('item:');
    expect(drawn(), 'nor any decrypted item name').not.toContain('bank');
    expect(drawn(), 'only the id the core named').toContain('id: cipher-id');
    expect(
      document.querySelector('input[type="password"]'),
      'the password fields stay closed until they are asked for',
    ).toBeNull();
    expect(
      document.activeElement?.textContent?.trim().startsWith('Unlock and approve with this device'),
      'the keyboard lands on the gesture, so Enter runs it',
    ).toBe(true);
  });

  it('runs the gesture on Enter and sends the released material with the answer', async () => {
    consumer.releaseVaultMaterial.mockResolvedValue({
      outcome: 'released',
      material: { refresh_token: 'refresh-1', user_key: 'user-key-1' },
    });
    mountDock(aVaultAsk());
    await settled();

    const card = document.querySelector('.dock');
    if (!(card instanceof HTMLElement)) throw new Error('the dock did not draw');
    card.focus();
    card.dispatchEvent(
      new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }),
    );
    await settled();

    expect(
      consumer.releaseVaultMaterial,
      'the consumer was asked to release',
    ).toHaveBeenCalledOnce();
    expect(dispatched).toHaveLength(1);
    expect(dispatched[0]?.[0]).toEqual({
      respond_vault_ask: {
        key: SLOT,
        id: 'vault-1',
        answer: {
          decision: 'approve',
          released: { refresh_token: 'refresh-1', user_key: 'user-key-1' },
        },
      },
    });
  });

  /**
   * **The device password is the fallback gesture.** Where the platform
   * answers availability without a biometric sensor, the one-step approval
   * still leads with the gesture button, named for the device password, and
   * Enter runs it.
   */
  it('names the device password when the platform falls back to it', async () => {
    shell.answers.set('biometric_availability', () => ({ available: true, biometric: false }));
    consumer.releaseVaultMaterial.mockResolvedValue({
      outcome: 'released',
      material: { refresh_token: 'refresh-1', user_key: 'user-key-1' },
    });
    mountDock(aVaultAsk());
    await settled();

    expect(
      button('Unlock and approve with the device password'),
      'the gesture is named for the device password',
    ).not.toBeNull();
    expect(drawn(), 'and the Enter hint names it too').toContain(
      'Enter unlocks and approves with the device password',
    );

    const card = document.querySelector('.dock');
    if (!(card instanceof HTMLElement)) throw new Error('the dock did not draw');
    card.focus();
    card.dispatchEvent(
      new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }),
    );
    await settled();

    expect(consumer.releaseVaultMaterial, 'Enter runs the gesture').toHaveBeenCalledOnce();
    expect(dispatched, 'one answer').toEqual([
      [
        {
          respond_vault_ask: {
            key: SLOT,
            id: 'vault-1',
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

  /**
   * The fallback gesture's button runs the same release and approval on its
   * own fresh card, one release and one answer for the press.
   */
  it('runs the device-password fallback gesture from its button', async () => {
    shell.answers.set('biometric_availability', () => ({ available: true, biometric: false }));
    consumer.releaseVaultMaterial.mockResolvedValue({
      outcome: 'released',
      material: { refresh_token: 'refresh-1', user_key: 'user-key-1' },
    });
    mountDock(aVaultAsk());
    await settled();

    button('Unlock and approve with the device password')?.click();
    await settled();

    expect(consumer.releaseVaultMaterial, 'the button runs the gesture').toHaveBeenCalledOnce();
    expect(dispatched, 'one answer').toEqual([
      [
        {
          respond_vault_ask: {
            key: SLOT,
            id: 'vault-1',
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

  /**
   * **One approval, one release, and no keychain read to decide the drawing.**
   * The card asks the platform only whether it can answer a gesture at all;
   * whether this client holds an item comes from its own record (the id an
   * enrol minted), because asking the keychain is itself a gesture on macOS.
   * The press is the probe: a release with nothing stored answers
   * `not_enrolled` without a prompt, and the card falls to the password.
   */
  it('asks the gate only what it can answer without a gesture', async () => {
    consumer.releaseVaultMaterial.mockResolvedValue({
      outcome: 'released',
      material: { refresh_token: 'refresh-1', user_key: 'user-key-1' },
    });
    mountDock(aVaultAsk());
    await settled();

    expect(
      shell.calls.map((call) => call.command),
      'the draw asks for availability and nothing else',
    ).toEqual(['biometric_availability']);
    expect(consumer.enrolmentIdIfMinted, 'the record decides the gesture').toHaveBeenCalled();

    button('Unlock and approve with this device')?.click();
    await settled();

    expect(consumer.releaseVaultMaterial, 'one gesture for the approval').toHaveBeenCalledTimes(1);
    expect(dispatched, 'one answer').toHaveLength(1);
  });

  it('draws the working state while the prompt is up', async () => {
    const pending: { resolve: ((answer: unknown) => void) | null } = { resolve: null };
    consumer.releaseVaultMaterial.mockReturnValue(
      new Promise((resolve) => {
        pending.resolve = resolve;
      }),
    );
    mountDock(aVaultAsk());
    await settled();

    button('Unlock and approve with this device')?.click();
    await settled();
    const working = button('waiting for this device');
    expect(working, 'the card says what it is waiting for').not.toBeNull();
    expect(working?.disabled, 'the button cannot be pressed twice').toBe(true);
    expect(dispatched, 'nothing is answered while the prompt stands').toHaveLength(0);

    pending.resolve?.({ outcome: 'refused', reason: 'the gesture was cancelled' });
    await settled();
    expect(button('waiting for this device'), 'the working state ends with the gesture').toBeNull();
  });

  /// **A release that throws still ends the working state**: a read that
  /// throws on a closed socket must not leave the button saying it is
  /// waiting for ever.
  it('leaves the working state when the release throws', async () => {
    consumer.releaseVaultMaterial.mockRejectedValue(new Error('the socket is closed'));
    mountDock(aVaultAsk());
    await settled();

    button('Unlock and approve with this device')?.click();
    await settled();

    expect(button('waiting for this device'), 'the working state ends').toBeNull();
    expect(document.body.textContent).toContain('the socket is closed');
    expect(dispatched, 'nothing is answered').toHaveLength(0);
  });

  /**
   * **A lock frame is live news.** The card's `needsUnlock` was stamped when
   * it parked, and the idle clock can land while it stands; the answer then
   * carries no password and the call dies with "Locked" unless the card puts
   * the password back.
   */
  it('asks for the password when a lock frame arrives', async () => {
    mountDock(aVaultAsk(false));
    await settled();
    expect(
      document.querySelector('input[type="password"]'),
      'an unlocked card draws no password field',
    ).toBeNull();

    for (const listener of listeners) {
      // The page reads this update by its own key, exactly as the socket
      // delivers it; the cast is the test standing in for the wire.
      listener({
        kind: 'update',
        update: { vault_lock_changed: { locked: true } },
      } as unknown as ServerMessage);
    }
    await settled();

    expect(
      button('Unlock and approve with this device'),
      'the card now asks for the unlock',
    ).not.toBeNull();
    expect(button('use the Vaultwarden password'), 'and offers the password path').not.toBeNull();
    expect(button('Approve'), 'a bare approve cannot run without unlock material').toBeNull();

    button('use the Vaultwarden password')?.click();
    await settled();
    const password = document.querySelector('.dock input[type="password"]');
    if (!(password instanceof HTMLInputElement)) {
      throw new Error('the lock frame drew no masked password field');
    }
    password.value = 'open sesame';
    password.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();
    const approve = button('Approve');
    expect(approve?.disabled, 'a typed password makes the approve available').toBe(false);
    approve?.click();
    await settled();

    expect(dispatched, 'the approval carries the unlock material').toEqual([
      [
        {
          respond_vault_ask: {
            key: SLOT,
            id: 'vault-1',
            answer: { decision: 'approve', master_password: 'open sesame' },
          },
        },
        SLOT,
      ],
    ]);
  });

  it('keeps the card standing on a refusal, says why, and offers the password', async () => {
    consumer.releaseVaultMaterial.mockResolvedValue({
      outcome: 'refused',
      reason: 'the authenticator refused the gesture',
    });
    mountDock(aVaultAsk());
    await settled();

    button('Unlock and approve with this device')?.click();
    await settled();

    expect(document.body.textContent).toContain('the authenticator refused the gesture');
    const alert = document.querySelector('.dock .unlock [role="alert"]');
    expect(alert?.textContent, 'the refusal draws inside the unlock block').toBe(
      'the authenticator refused the gesture',
    );
    const helper = Array.from(document.querySelectorAll('.dock .desc')).find(
      (line) => line.textContent?.trim() === 'Unlocking approves and runs this call.',
    );
    expect(helper, 'the helper line draws below the unlock block').toBeDefined();
    expect(helper?.closest('.unlock'), 'outside the unlock block').toBeNull();
    expect(
      alert !== null && helper !== undefined
        ? (alert.compareDocumentPosition(helper) & Node.DOCUMENT_POSITION_FOLLOWING) !== 0
        : false,
      'the refusal precedes the helper line',
    ).toBe(true);
    expect(dispatched, 'a refused gesture never settles the call').toHaveLength(0);
    expect(
      button('Unlock and approve with this device'),
      'the card is still the card',
    ).not.toBeNull();

    button('use the Vaultwarden password')?.click();
    await settled();
    expect(
      document.querySelector('input[type="password"]'),
      'the password the refusal offered is drawn',
    ).not.toBeNull();
    expect(
      document.activeElement instanceof HTMLInputElement &&
        document.activeElement.type === 'password',
      'the keyboard lands in the field the refusal offered',
    ).toBe(true);
  });

  it('falls back to the password when the device has nothing enrolled', async () => {
    consumer.releaseVaultMaterial.mockResolvedValue({ outcome: 'not_enrolled' });
    mountDock(aVaultAsk());
    await settled();

    button('Unlock and approve with this device')?.click();
    await settled();

    expect(document.body.textContent).toContain('this device has nothing enrolled');
    expect(dispatched).toHaveLength(0);
    expect(document.querySelector('input[type="password"]')).not.toBeNull();
  });

  /**
   * **A masked-diff block is a scroller too.** On the single vault card the
   * `<pre class="wv">` sits outside the batch list's marker, so without its own
   * scroller mark Enter there ran the device gesture and ArrowDown moved the
   * dock instead of scrolling the diff.
   */
  it('leaves Enter inert and the scroll keys to a masked diff on the locked card', async () => {
    consumer.releaseVaultMaterial.mockResolvedValue({
      outcome: 'released',
      material: { refresh_token: 'refresh-1', user_key: 'user-key-1' },
    });
    const ask = aVaultAsk(true);
    if (ask.kind !== 'vault') throw new Error('the fixture is a vault card');
    ask.request = { ...ask.request, maskedDiff: 'password: ********' };
    mountDock(ask);
    await settled();
    expect(
      button('Unlock and approve with this device'),
      'precondition: the gesture is the primary action',
    ).not.toBeNull();

    const diff = document.querySelector('.dock pre.wv');
    if (!(diff instanceof HTMLElement)) throw new Error('the masked diff did not draw');
    diff.focus();
    expect(document.activeElement, 'the diff took focus').toBe(diff);

    diff.dispatchEvent(
      new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }),
    );
    await settled();
    expect(
      consumer.releaseVaultMaterial,
      'Enter on the diff runs no gesture',
    ).not.toHaveBeenCalled();
    expect(dispatched, 'and sends no answer').toHaveLength(0);

    for (const key of ['ArrowDown', 'PageDown']) {
      const event = new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true });
      diff.dispatchEvent(event);
      expect(event.defaultPrevented, `${key} is left to the diff to scroll`).toBe(false);
      expect(document.activeElement, 'and the keyboard stays on the diff').toBe(diff);
    }
    expect(
      consumer.releaseVaultMaterial,
      'no scroll key runs the gesture either',
    ).not.toHaveBeenCalled();
    expect(dispatched, 'or sends an answer').toHaveLength(0);
  });

  /**
   * **After a send-back times out, the gesture is not the approve verb.**
   * Only the timed-out verb may be re-sent, so Enter on the card must not run
   * the OS prompt for an approval the guard would refuse in silence, and the
   * hint must not promise an Enter that cannot act.
   */
  it('does not run the gesture or promise Enter unlocks after a send-back times out', async () => {
    consumer.releaseVaultMaterial.mockResolvedValue({
      outcome: 'released',
      material: { refresh_token: 'refresh-1', user_key: 'user-key-1' },
    });
    mountDock(aVaultAsk());
    await settled();

    button('Send back with a note')?.click();
    flushSync();
    const note = document.querySelector('.dock .sendback textarea');
    if (!(note instanceof HTMLTextAreaElement)) throw new Error('the dock drew no note field');
    note.value = 'use the old password';
    note.dispatchEvent(new Event('input', { bubbles: true }));
    flushSync();

    vi.useFakeTimers();
    try {
      wedgeDispatch = true;
      const sendBack = document.querySelector('.dock .sendback button');
      if (!(sendBack instanceof HTMLButtonElement)) {
        throw new Error('the dock drew no send-back verb');
      }
      sendBack.click();
      await vi.advanceTimersByTimeAsync(NO_WORD_AFTER_MS);
      for (let turn = 0; turn < 6; turn += 1) await Promise.resolve();
      flushSync();

      expect(drawn(), 'the send-back timed out').toContain('may still go through');
      expect(drawn(), 'the hint does not promise Enter unlocks').not.toContain('Enter unlocks');
      expect(drawn(), 'the tab hint still names the stops').toContain(
        'Tab to the password, the send-back or the decline',
      );

      const card = document.querySelector('.dock');
      if (!(card instanceof HTMLElement)) throw new Error('the dock did not draw');
      card.focus();
      card.dispatchEvent(
        new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }),
      );
      for (let turn = 0; turn < 6; turn += 1) await Promise.resolve();
      flushSync();

      expect(consumer.releaseVaultMaterial, 'Enter runs no gesture').not.toHaveBeenCalled();
      expect(dispatched, 'and sends no second answer').toHaveLength(1);
    } finally {
      vi.useRealTimers();
    }
  });

  /**
   * **The positive half: after an approve times out the gesture is still the
   * approve verb.** Enter is promised, and pressing it runs the gesture again
   * and re-sends the same approve answer with the released material.
   */
  it('keeps the Enter hint and re-runs the gesture after an approve times out', async () => {
    consumer.releaseVaultMaterial.mockResolvedValue({
      outcome: 'released',
      material: { refresh_token: 'refresh-1', user_key: 'user-key-1' },
    });
    mountDock(aVaultAsk());
    await settled();

    vi.useFakeTimers();
    try {
      wedgeDispatch = true;
      button('Unlock and approve with this device')?.click();
      for (let turn = 0; turn < 6; turn += 1) await Promise.resolve();
      flushSync();
      await vi.advanceTimersByTimeAsync(NO_WORD_AFTER_MS);
      for (let turn = 0; turn < 6; turn += 1) await Promise.resolve();
      flushSync();

      expect(drawn(), 'the approve timed out').toContain('may still go through');
      expect(drawn(), 'the hint still promises Enter unlocks').toContain(
        'Enter unlocks and approves with this device',
      );
      expect(
        button('Unlock and approve with this device')?.disabled,
        'the gesture answers again',
      ).toBe(false);
      expect(
        consumer.releaseVaultMaterial,
        'one gesture before the timeout',
      ).toHaveBeenCalledOnce();
      expect(dispatched, 'one answer before the timeout').toHaveLength(1);

      wedgeDispatch = false;
      const card = document.querySelector('.dock');
      if (!(card instanceof HTMLElement)) throw new Error('the dock did not draw');
      card.focus();
      card.dispatchEvent(
        new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }),
      );
      for (let turn = 0; turn < 6; turn += 1) await Promise.resolve();
      flushSync();

      expect(consumer.releaseVaultMaterial, 'Enter runs the gesture again').toHaveBeenCalledTimes(
        2,
      );
      expect(dispatched, 'the approve is re-sent').toHaveLength(2);
      expect(dispatched[1]?.[0]).toEqual(dispatched[0]?.[0]);
      expect(dispatched[1]?.[0]).toEqual({
        respond_vault_ask: {
          key: SLOT,
          id: 'vault-1',
          answer: {
            decision: 'approve',
            released: { refresh_token: 'refresh-1', user_key: 'user-key-1' },
          },
        },
      });
    } finally {
      vi.useRealTimers();
    }
  });
});

describe('the vault card with the vault already unlocked', () => {
  /**
   * **An unlocked vault costs no gesture at all.** The card is an ordinary
   * approve, so it asks the gate for nothing and its answer carries no unlock
   * material.
   */
  it('asks the gate for nothing and approves without unlock material', async () => {
    mountDock(aVaultAsk(false));
    await settled();

    expect(drawn(), 'the unlocked card has no fields to tab between').toContain(
      'Tab between the verbs',
    );
    expect(drawn(), 'and does not promise a field stop').not.toContain("the card's verbs");
    expect(shell.calls, 'no probe while no unlock is needed').toEqual([]);
    button('Approve')?.click();
    await settled();

    expect(consumer.releaseVaultMaterial, 'no release').not.toHaveBeenCalled();
    expect(dispatched, 'one answer').toHaveLength(1);
    expect(dispatched[0]?.[0]).toEqual({
      respond_vault_ask: { key: SLOT, id: 'vault-1', answer: { decision: 'approve' } },
    });
  });
});

describe('the locked vault card without an enrolment', () => {
  it('draws the password card when this client minted no record', async () => {
    consumer.enrolmentIdIfMinted.mockReturnValue(null);
    mountDock(aVaultAsk());
    await settled();

    expect(button('Unlock and approve with this device')).toBeNull();
    expect(document.querySelector('input[type="password"]')).not.toBeNull();
    expect(button('Approve'), 'the password card keeps its approve').not.toBeNull();
    expect(drawn(), 'the password card says unlocking approves and runs this call').toContain(
      'Unlocking approves and runs this call.',
    );
    expect(drawn(), 'the locked card tabs between the fields and the verbs').toContain(
      "Tab between the fields and the card's verbs",
    );
    expect(
      shell.calls.map((call) => call.command),
      'the keychain is never read to answer this',
    ).toEqual(['biometric_availability']);
  });

  it('draws the password card where the platform has no gate', async () => {
    shell.answers.set('biometric_availability', () => ({
      available: false,
      biometric: false,
      reason: 'this platform has no biometric gate yet',
    }));
    mountDock(aVaultAsk());
    await settled();

    expect(button('Unlock and approve with this device')).toBeNull();
    expect(document.querySelector('input[type="password"]')).not.toBeNull();
    expect(drawn(), 'the password card says unlocking approves and runs this call').toContain(
      'Unlocking approves and runs this call.',
    );
  });
});

/** A single-card update draft as the core shapes one, so its masked diff is a Tab stop. */
function withDiff(locked: boolean): Ask {
  return {
    kind: 'vault',
    request: {
      id: 'vault-1',
      tool: 'vault__update',
      summary: locked ? "change password on 'cipher-id'" : "change password on 'bank'",
      itemId: 'cipher-id',
      itemName: locked ? null : 'bank',
      field: null,
      destination: null,
      maskedDiff: 'password changed',
      attachment: null,
      needsUnlock: locked,
    },
  };
}

describe('the single vault card with a masked diff', () => {
  it('names the diff stop in the locked card hint', async () => {
    shell.answers.set('biometric_availability', () => ({
      available: false,
      biometric: false,
      reason: 'this platform has no biometric gate yet',
    }));
    mountDock(withDiff(true));
    await settled();
    expect(drawn(), 'the locked hint names the diff, the fields and the verbs').toContain(
      'Tab through the diff, the fields and the verbs',
    );
  });

  it('names the diff stop in the unlocked card hint', async () => {
    mountDock(withDiff(false));
    await settled();
    expect(drawn(), 'the unlocked hint names the diff and the verbs').toContain(
      'Tab through the diff and the verbs',
    );
    expect(drawn(), 'and does not promise a field stop').not.toContain("the card's verbs");
  });

  it('names the diff stop in the locked biometric card hint', async () => {
    mountDock(withDiff(true));
    await settled();
    expect(drawn(), 'the biometric hint names the diff stop before the password').toContain(
      'Tab through the diff, the password, the send-back or the decline',
    );
  });
});
