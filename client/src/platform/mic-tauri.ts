/**
 * The desktop's microphone: the shell's own capture, framed in Rust.
 *
 * The page does not open a device here. The shell does, natively through
 * `forge-capture`, and hands the frames back as `client://mic` events - the
 * bytes of the very frames the browser's capture sends, so the server and
 * the take feed see no difference at all. This side owns the take around
 * them exactly as it does for a browser's microphone: one take path, two
 * sources.
 *
 * **Why it is not `getUserMedia`.** The webview's capture pays the browser's
 * own pipeline - a permission round trip, an audio graph, a resampling
 * context - before the first sample exists, and on a microphone that has gone
 * cold the device itself adds its wake on top. A native open starts at the
 * device, which is what the terminal did and what makes a press capture from
 * the press.
 */

import { invoke } from '@tauri-apps/api/core';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';

import { report } from '../report';
import { mintPromptId } from '../wire/ids';
import type { MicDevice, MicSilence } from '../composer/mic';
import type { MicSource } from '../composer/take';
import type { SessionSlot } from '../wire/types';

/**
 * This page load's own id, stated on the hold and the press.
 *
 * It is what lets the shell end a take a reload stranded: a reload discards
 * the page that held the take's stop, so a recording another page finds is
 * one no live page owns, and the shell ends it rather than keeping it. One id
 * per call would make each call a new page, and a page's own pick change
 * mid-take would end its own recording.
 *
 * Minted through the guarded helper, because `crypto.randomUUID` is
 * secure-context-only and the web half is served over plain http: a raw call
 * at module scope throws before the app draws anything.
 */
const page = mintPromptId();

/**
 * The shell's wake route: it says the screen is back, and the page takes the
 * hold up from its own pick. Kept in step with `MIC_AWAKE` in the shell's
 * `lib.rs`.
 */
export const MIC_AWAKE = 'client://mic-awake';

/** One live capture in the shell, as this side sees it. */
export class ShellMic implements MicSource {
  onFrame: ((bytes: Uint8Array) => void) | null = null;

  private constructor(
    private readonly hearing: UnlistenFn,
    /**
     * The input the shell opened, which is the one moment a plain take names
     * the system default: the picker's own list carries no default mark, so
     * the take learns it from here and remembers it, as it does on the web.
     */
    readonly resolved: { id: string; label: string },
    /**
     * This take's own token on the wire, minted at the open. The shell
     * matches the take's stop and drain against it, which the page id could
     * not do: a second take of the same page is a different token.
     */
    private readonly take: string,
  ) {}

  /**
   * Open the picked input - or the system default when nothing is picked -
   * or report why it would not open.
   *
   * The listener goes up before the shell is asked to start, because the
   * first frames arrive as soon as the device does. The shell answers the
   * start with the input it opened.
   *
   * **The seat is the session whose work the take serves.** It rides the
   * start to the shell's press log; `null` is the default for callers with
   * no seat (one-argument tests and helpers), and renders `session none`
   * there. Every take passes its seat through `Platform.openMic`.
   */
  static async open(device: string | null, seat: SessionSlot | null = null): Promise<ShellMic> {
    const take = mintPromptId();
    const held: { mic: ShellMic | null } = { mic: null };
    const hearing = await listen<number[]>('client://mic', (event) => {
      held.mic?.onFrame?.(new Uint8Array(event.payload));
    });
    let resolved: { id: string; label: string };
    try {
      resolved = await invoke<{ id: string; label: string }>('client_mic_start', {
        device,
        page,
        take,
        session: seat,
      });
    } catch (why) {
      hearing();
      throw why;
    }
    const mic = new ShellMic(hearing, resolved, take);
    held.mic = mic;
    return mic;
  }

  /**
   * The take's last partial frame, if this side held one.
   *
   * It never does: the shell frames the audio, and it hands its own partial
   * over on the drain - where this side could not reach it at all.
   */
  flush(): Uint8Array | null {
    return null;
  }

  /** Nothing to ask for: the shell's own drain is what hands the rest over. */
  flushWorklet(): void {
    // The framing lives in the shell's half.
  }

  /**
   * Ask the shell to drain its pipeline, hand over the frames still in it,
   * and end the take. The device stays held, so the next press is warm.
   *
   * **This waits on the shell's answer, not on the frames.** Frames cross as
   * events and the answer as this invoke's reply, and the two channels are
   * not ordered against each other: the last partial frame (up to 20 ms) can
   * land after this resolves, and the stop the take sends next can overtake
   * it. The drained audio - the part that was being cut - is out by then, so
   * what that costs is one partial frame, bounded.
   */
  async drain(): Promise<void> {
    await invoke('client_mic_drain', { take: this.take });
  }

  /**
   * End the take at once, for audio that is being thrown away. The device
   * stays held, so the next press is warm.
   *
   * It names this take's own token, so one landing after the take ended -
   * the page re-pressed - ends nothing.
   */
  stop(): void {
    this.hearing();
    void invoke('client_mic_stop', { take: this.take }).catch(() => {
      // The shell is gone, and the held device went with it.
    });
  }
}

/**
 * The shell's capture, as a take opens it. `seat` is the session whose work
 * the take serves; `null` is the default for callers with no seat.
 */
export function openShellMic(
  device: string | null,
  seat: SessionSlot | null = null,
): Promise<MicSource> {
  return ShellMic.open(device, seat);
}

/** The inputs this machine can record from, through the shell's own list. */
export async function micDevices(): Promise<MicDevice[]> {
  const listed = await invoke<{ id: string; label: string }[]>('client_mic_devices');
  return listed.map((held) => ({ id: held.id, label: held.label }));
}

/**
 * What the platform says about this app's capture, or `null` where it says
 * nothing: no reader on this platform or a shell that is not there.
 *
 * Never throws: a cause is an embellishment on a line that is already owed,
 * so a read that fails draws the line without one.
 */
export async function micSilence(): Promise<MicSilence | null> {
  try {
    return await invoke<MicSilence | null>('client_mic_state');
  } catch {
    return null;
  }
}

/**
 * Keep the picked input open and warm in the shell, so the next press
 * records from the press.
 *
 * Called where the input in force becomes known - the surface that takes
 * typing, as it mounts, and the panel on every pick - and it is the shell
 * that holds the device from there: a take consumes the held stream without
 * closing it, and the hold outlives every take while the client is on screen
 * and unlocked.
 *
 * The cost is the microphone indicator staying lit while the hold is on.
 * A hold that will not open is not drawn: the shell logs it, and the next
 * press opens the device itself, exactly as it did before there was a hold.
 */
export async function holdShellMic(
  device: string | null,
  hidden: boolean,
): Promise<MicDevice | null> {
  try {
    // **The page's own visibility rides the hold**, so the shell's hidden
    // flag and the hold are one reading: a hold can never land between the
    // page hiding and the shell learning it.
    const held = await invoke<MicDevice | null>('client_mic_hold', { device, page, hidden });
    return held ?? null;
  } catch {
    // The shell's own log carries why; the press falls back to a cold open.
    return null;
  }
}

/**
 * Tell the shell this page is hidden, so the hold is let go.
 *
 * **The hold does not exist behind a hidden page.** A minimized or occluded
 * window feeds no take, and the shell cannot see its own visibility - this
 * side is the only one that can say. A hold taken while the page is visible
 * states that in its own call, so this is the hide's half alone; the page
 * takes the hold up again from its own pick when it is back.
 *
 * The screen's own lock is the shell's to read, and it applies the same rule
 * there; see `onShellMicAwake` for the other half.
 */
export function setShellMicHidden(hidden: boolean): void {
  void invoke('client_mic_hidden', { hidden }).catch(() => {
    // The shell is gone, and the hold went with it.
  });
}

/**
 * The screen is back: the shell let the hold go when the screen locked, and
 * the page takes it up again.
 *
 * **Only a surface that offers dictation re-holds** - the shell cannot know
 * which route is showing, so it says the screen is back rather than opening
 * a device behind the home or board page. `awake` is asked to hold for the
 * route it is on, and does nothing where dictation is not offered.
 */
export function onShellMicAwake(awake: () => void): () => void {
  let closed = false;
  let stop: UnlistenFn | null = null;
  void listen(MIC_AWAKE, () => {
    awake();
  })
    .then((off) => {
      if (closed) off();
      else stop = off;
    })
    .catch((why: unknown) => {
      report('the microphone wake route did not open', why);
    });
  return () => {
    closed = true;
    stop?.();
  };
}
