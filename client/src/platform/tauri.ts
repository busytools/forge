/**
 * The Tauri shell's Platform: every capability a page inside the client
 * shell answers with the shell's commands, events and plugins.
 *
 * Every member is implemented here explicitly; there is no base class and no
 * default.
 */

import { invoke } from '@tauri-apps/api/core';
import { emit, listen, type UnlistenFn } from '@tauri-apps/api/event';
import { writeText as writeClipboard } from '@tauri-apps/plugin-clipboard-manager';

import { reasonOf } from '../biometric/reason';
import { deviceName } from '../biometric/name';
import { browserChordEventOf } from '../browser/chords';
import { routeFrom } from '../notify/format';
import { report } from '../report';
import { seqOf, shareOf } from '../share/wire';
import {
  holdShellMic,
  micDevices as shellMicDevices,
  micSilence as shellMicSilence,
  onShellMicAwake,
  openShellMic,
  setShellMicHidden,
} from './mic-tauri';
import type { Availability, Release } from '../biometric/index';
import type { MicDevice, MicSilence } from '../composer/mic';
import type { MicSource } from '../composer/take';
import type { AskNotice, WaitNotice } from '../notify';
import type { PerfRecord } from '../perf';
import type { BrowserDownloadWire, BrowserFileWire } from '../protocol';
import type { Route } from '../routes';
import type { Shared } from '../share/pending';
import type { SessionSlot } from '../wire/types';
import type { Platform } from './index';

/** How long the readiness announcement waits for the intake, at most. */
const READY_CAP_MS = 2000;

/**
 * The share listener's registration, settled `true` when it is up and
 * `false` when it could not be installed.
 *
 * **A listener that could not be registered is not announced as ready**: the
 * announcement flips the intake's latch, and flipping it with no listener is
 * the swallow the latch exists to prevent. The registration is started by
 * `onShare` and awaited by `shareReady` so the order cannot race.
 */
let shareListening: Promise<boolean> | null = null;

/**
 * The shell's answer on whether its macOS key monitor is installed, read
 * once: the first call asks the shell and every later call shares the same
 * promise. A command that cannot answer resolves `false`, so the page keeps
 * the chords its DOM owns rather than advertising host chords nothing claims.
 */
let browserChordsInstalled: Promise<boolean> | null = null;

/** The notification id a routed click carries back for the shell to spend. */
function noticeIdOf(payload: unknown): number | null {
  if (typeof payload !== 'object' || payload === null) return null;
  const id = (payload as Record<string, unknown>)['notice_id'];
  return typeof id === 'number' ? id : null;
}

/** One notification as the shell's command carries it. */
function noticePayloadOf(
  notice: AskNotice | WaitNotice,
): { kind: 'ask'; ask: AskNotice['kind'] } | { kind: 'wait'; words: string; more: number } {
  return 'words' in notice
    ? { kind: 'wait', words: notice.words, more: notice.more }
    : { kind: 'ask', ask: notice.kind };
}

/**
 * Tell the shell's share intake the pushed share arrived.
 *
 * **A push is not proof of receipt**: the shell drops an emit into a page with
 * no listener, so the intake holds the share until this arrives. Best-effort;
 * an ack that cannot be sent leaves the share to the next ask, which shows it
 * again rather than losing it.
 */
async function ackShare(seq: number): Promise<void> {
  try {
    await invoke('client_share_ack', { seq });
  } catch (why) {
    console.warn('the share intake was not told the push arrived', why);
  }
}

export const tauriPlatform: Platform = {
  notify(notice: AskNotice | WaitNotice): void {
    void invoke('client_notify', {
      seat: notice.slot,
      notice: noticePayloadOf(notice),
    }).catch((why: unknown) => {
      report('the notification could not be delivered', why);
    });
  },

  onNotificationRoute(cb: (route: Route) => void): () => void {
    let closed = false;
    let stop: UnlistenFn | null = null;
    let epoch: number | null = null;
    // **An unknown epoch is never guessed at**: the shell matches an epoch
    // against its own counter, so a made-up value lets a stale page disarm a
    // reloaded one. A failed read is reported and nothing downstream is told.
    const epochReady: Promise<number | null> = invoke<unknown>('client_notifications_epoch')
      .then((value) => {
        if (typeof value === 'number') {
          epoch = value;
          return value;
        }
        report('the notification epoch was not a number', value);
        return null;
      })
      .catch((why: unknown) => {
        report('the notification epoch could not be read', why);
        return null;
      });
    void listen<unknown>('client://notification', (event) => {
      const route = routeFrom(event.payload);
      if (route !== null) cb(route);
      const id = noticeIdOf(event.payload);
      if (id !== null) {
        void epochReady
          .then((epoch) => {
            if (epoch === null) return undefined;
            return invoke('client_notification_received', { id, epoch });
          })
          .catch((why: unknown) => {
            report('the shell was not told the notification route arrived', why);
          });
      }
    })
      .then((off) => {
        if (closed) {
          off();
          return;
        }
        stop = off;
        // **The shell holds clicks until this acknowledgement**: a click
        // that lands before the listener is attached waits instead of
        // emitting into a page that would drop it, and the epoch keeps a
        // stale page from arming a reloaded one.
        void epochReady
          .then((epoch) => {
            if (epoch === null || closed) return undefined;
            return invoke('client_notifications_ready', { listening: true, epoch });
          })
          .catch((why: unknown) => {
            report('the shell was not told the notification listener is up', why);
          });
      })
      .catch((why: unknown) => {
        report('the notification click listener could not be installed', why);
      });
    return () => {
      closed = true;
      stop?.();
      // **The teardown is sent in this same task once the epoch is known**: a
      // subscription that mounts straight after the stop reads its own epoch
      // immediately, so a deferred teardown would land after that read rather
      // than disarming this listener first.
      if (epoch !== null) {
        void invoke('client_notifications_ready', { listening: false, epoch }).catch(
          (why: unknown) => {
            report('the shell was not told the notification listener is gone', why);
          },
        );
        return;
      }
      void epochReady
        .then((resolved) => {
          if (resolved === null) return undefined;
          return invoke('client_notifications_ready', { listening: false, epoch: resolved });
        })
        .catch((why: unknown) => {
          report('the shell was not told the notification listener is gone', why);
        });
    };
  },

  async takeLaunchRoute(): Promise<Route | null> {
    try {
      return routeFrom(await invoke<unknown>('client_tap_seat'));
    } catch (why) {
      // **A seat the shell cannot answer is still a launch**: the page routes
      // as if no tap opened it, rather than holding the launch on the command.
      console.warn('the launch seat could not be read', why);
      return null;
    }
  },

  async chooseFiles(options): Promise<BrowserFileWire[]> {
    return await invoke<BrowserFileWire[]>('client_pick_files', {
      id: options.id,
      multiple: options.multiple,
    });
  },

  async saveDownload(download: BrowserDownloadWire): Promise<string | null> {
    await invoke('client_save_download', {
      name: download.name,
      data: download.data,
      error: download.error,
      dropped: download.dropped,
      lost: download.lost,
    });
    return null;
  },

  onBrowserChord(cb): () => void {
    let closed = false;
    let stop: UnlistenFn | null = null;
    void listen<unknown>('client://browser-chord', (event) => {
      const chord = browserChordEventOf(event.payload);
      if (chord !== null) cb(chord);
    })
      .then((off) => {
        if (closed) off();
        else stop = off;
      })
      .catch((why: unknown) => {
        report('the browser chord listener could not be installed', why);
      });
    return () => {
      closed = true;
      stop?.();
    };
  },

  setBrowserKeyboard(active: boolean): Promise<void> {
    return emit('client://browser-keyboard', { active });
  },

  /**
   * Whether the shell's key monitor is installed and claims the three host
   * chords (Cmd+W, Cmd+[, Cmd+]) before the page's DOM sees them. The macOS
   * shell's key monitor is the only client that claims the three host chords;
   * elsewhere they stay the host's - the web tab keeps them for its browser,
   * and the DOM claims only the editing chords.
   */
  shellBrowserChords(): Promise<boolean> {
    if (browserChordsInstalled === null) {
      browserChordsInstalled = invoke<boolean>('client_browser_chords').catch((why: unknown) => {
        console.warn('whether the shell claims the browser chords could not be read', why);
        return false;
      });
    }
    return browserChordsInstalled;
  },

  micDevices(): Promise<MicDevice[]> {
    return shellMicDevices();
  },

  micSilence(): Promise<MicSilence | null> {
    return shellMicSilence();
  },

  openMic(device: string | null, seat: SessionSlot): Promise<MicSource> {
    return openShellMic(device, seat);
  },

  holdMic(device: string | null, hidden: boolean): Promise<MicDevice | null> {
    return holdShellMic(device, hidden);
  },

  hiddenMic(hidden: boolean): void {
    setShellMicHidden(hidden);
  },

  onMicAwake(cb: () => void): () => void {
    return onShellMicAwake(cb);
  },

  async copyText(text: string): Promise<void> {
    try {
      await writeClipboard(text);
    } catch (why) {
      console.debug('the shell clipboard refused the landed words', why);
    }
  },

  onForeground(cb: () => void): () => void {
    let closed = false;
    let stop: UnlistenFn | null = null;
    void listen('client://foreground', () => {
      cb();
    })
      .then((off) => {
        if (closed) off();
        else stop = off;
      })
      .catch((why: unknown) => {
        report('the foreground listener could not be installed', why);
      });
    return () => {
      closed = true;
      stop?.();
    };
  },

  looking(): boolean {
    // A running Tauri page that receives updates is foreground; suspension
    // stops it.
    return true;
  },

  async biometricAvailability(): Promise<Availability> {
    try {
      return await invoke<Availability>('biometric_availability');
    } catch (why) {
      return { available: false, biometric: false, reason: reasonOf(why) };
    }
  },

  async biometricRelease(purpose: string): Promise<Release> {
    try {
      return await invoke<Release>('biometric_release', { purpose });
    } catch (why) {
      // A cancelled passkey prompt or a refused one reaches here as its own
      // error; the card draws the platform's words and keeps the password.
      return { outcome: 'refused', reason: reasonOf(why) };
    }
  },

  async biometricRemove(purpose: string): Promise<void> {
    await invoke<void>('biometric_remove', { purpose });
  },

  async biometricStore(purpose: string, blob: string): Promise<void> {
    await invoke<void>('biometric_store', { purpose, blob });
  },

  biometricDeviceName(enrolment: string): string {
    return deviceName(enrolment, true);
  },

  async shareTake(): Promise<Shared | null> {
    return shareOf(await invoke<unknown>('client_share_take'));
  },

  onShare(cb: (shared: Shared) => void): () => void {
    let closed = false;
    let stop: UnlistenFn | null = null;
    shareListening = listen<unknown>('client://share', (event) => {
      // **Received is what the intake needs to know**, whether or not the
      // sheet opens: the payload reached this page, so the intake may stop
      // holding it for the next ask.
      const seq = seqOf(event.payload);
      if (seq !== null) void ackShare(seq);
      const shared = shareOf(event.payload);
      if (shared !== null) cb(shared);
    })
      .then((off) => {
        if (closed) off();
        else stop = off;
        return true;
      })
      .catch((why: unknown) => {
        console.warn('the share listener could not be registered', why);
        return false;
      });
    return () => {
      closed = true;
      stop?.();
    };
  },

  async shareReady(): Promise<void> {
    if (shareListening !== null && !(await shareListening)) return;
    try {
      const announced = invoke('client_share_ready').catch((why: unknown) => {
        console.warn('the share intake was not told the page is listening', why);
      });
      // **A hung intake must not hold the launch.** The announcement is a
      // two-line plugin command; if it has not answered in two seconds the
      // page launches anyway and every warm share waits in the intake's
      // buffer for the next ask, which is the safe side of a missing
      // announcement. **A late failure is still said**: the race below has
      // already settled by then, so the warning rides the promise rather
      // than the await.
      let timer: ReturnType<typeof setTimeout> | undefined;
      const capped = new Promise<void>((resolve) => {
        timer = setTimeout(resolve, READY_CAP_MS);
      });
      try {
        await Promise.race([announced, capped]);
      } finally {
        if (timer !== undefined) clearTimeout(timer);
      }
    } catch (why) {
      console.warn('the share intake was not told the page is listening', why);
    }
  },

  shareAck(seq: number): Promise<void> {
    return ackShare(seq);
  },

  async shareRead(
    path: string,
    offset: number,
    length: number,
  ): Promise<{ data: string; size: number }> {
    const body = await invoke<{ data: string; size: number }>('client_share_read', {
      path,
      offset,
      length,
    });
    return { data: body.data, size: body.size };
  },

  async checkUpdate(): Promise<string | null> {
    return await invoke<string | null>('check_update');
  },

  async installUpdate(): Promise<'restart' | 'browser'> {
    const stage = await invoke<string>('install_update');
    if (stage !== 'restart' && stage !== 'browser') {
      throw new Error(`the shell answered an unknown update stage: ${stage}`);
    }
    return stage;
  },

  async restartApp(): Promise<void> {
    await invoke('restart_app');
  },

  hasNativeUpdater(): boolean {
    return true;
  },

  recordPerf(records: PerfRecord[]): boolean {
    void invoke('client_perf', { records }).catch(() => {
      // A refused write is a lost record, not a broken page: the shell may be
      // gone, and a perf sink that threw would take a render path with it.
    });
    return true;
  },

  needsPdfJs(): boolean {
    return /Android/i.test(navigator.userAgent);
  },

  dictationDeviceKey(seat: string): string {
    return `forge.dictate.device.shell.${seat}`;
  },
};
