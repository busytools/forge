/**
 * The browser's Platform: every capability a page outside the shell answers
 * with its own browser APIs.
 *
 * Every member is implemented here explicitly; there is no base class and no
 * default, so a new capability is a typecheck error in both clients until
 * both answer it.
 */

import { reasonOf } from '../biometric/reason';
import { deviceName } from '../biometric/name';
import * as webBiometric from '../biometric/web';
import { Microphone } from '../composer/mic';
import { askWords, waitWords } from '../notify/format';
import { recordToSocket } from '../perf';
import { CLIENT_VERSION, subjectKey } from '../protocol';
import { goTo } from '../routes';
import { isNewer } from '../update/version';
import { latestPublished } from '../update/web';
import { chooseFilesPrompt, saveDownloadOnWeb } from './picker';
import type { Availability, Release } from '../biometric/index';
import type { MicDevice, MicSilence } from '../composer/mic';
import type { MicSource } from '../composer/take';
import type { AskNotice, WaitNotice } from '../notify';
import type { PerfRecord } from '../perf';
import type { BrowserDownloadWire, BrowserFileWire } from '../protocol';
import type { Route } from '../routes';
import type { Shared } from '../share/pending';
import type { Platform } from './index';

/** One notification, as the page's own surface carries it. */
interface Held {
  words: { title: string; body: string };
  /** What the platform replaces by: an ask and a wait on one seat are two. */
  tag: string;
  /** Where a click lands: the ask's seat, or the board a wait lives on. */
  route: Route;
}

/** What waits for a gesture that can carry the permission prompt. */
const waiting: Held[] = [];

/** Whether a gesture listener is up. */
let armed = false;

/**
 * The page's own notification.
 *
 * **The permission is asked from a user gesture, not from an ask.** Firefox
 * and Safari refuse a request made without activation, so the prompt would
 * reject and nothing would ever show; the first gesture after a would-notify
 * ask carries it instead. A denial is respected silently and never retried.
 */
function notifyPage(held: Held): void {
  if (typeof Notification === 'undefined') return;
  if (Notification.permission === 'denied') return;
  if (Notification.permission === 'granted') {
    show(held);
    return;
  }
  waiting.push(held);
  if (waiting.length > 8) waiting.shift();
  arm();
}

/** One notification, whose click opens where its ask can be answered. */
function show(held: Held): void {
  const note = new Notification(held.words.title, {
    body: held.words.body,
    tag: held.tag,
  });
  note.onclick = () => {
    window.focus();
    goTo(held.route);
    note.close();
  };
}

/** Hold the next gesture that arrives long enough to ask. */
function arm(): void {
  if (armed) return;
  armed = true;
  const asked = (): void => {
    window.removeEventListener('pointerdown', asked, true);
    window.removeEventListener('keydown', asked, true);
    armed = false;
    const held = waiting.splice(0);
    if (held.length === 0) return;
    /** Put the asks back, and hold the next gesture that can ask for them. */
    const requeue = (): void => {
      waiting.unshift(...held);
      if (waiting.length > 8) waiting.splice(0, waiting.length - 8);
      arm();
    };
    Notification.requestPermission().then(
      (answer) => {
        // **A denial is final for the page**: browsers never prompt again
        // after a block, so the held asks are dropped and no later gesture
        // asks. Anything that is not an answer (`default`) puts the asks
        // back for the next gesture instead of emptying the queue.
        if (answer === 'denied') return;
        if (answer !== 'granted') {
          requeue();
          return;
        }
        for (const entry of held) show(entry);
      },
      () => {
        // A refused request is no answer; the asks wait for the next gesture.
        requeue();
      },
    );
  };
  window.addEventListener('pointerdown', asked, true);
  window.addEventListener('keydown', asked, true);
}

/**
 * A selection copied from a box the page never shows: the last best-effort
 * path for a non-secure origin, where no clipboard API exists.
 */
function copyThroughSelection(text: string): void {
  if (typeof document.execCommand !== 'function') return;
  const box = document.createElement('textarea');
  box.value = text;
  // **Off screen rather than hidden.** A `display: none` box cannot be
  // selected, and an unselected copy is a no-op; `readonly` keeps a phone's
  // keyboard down for the frame the box exists.
  box.setAttribute('readonly', '');
  box.style.position = 'fixed';
  box.style.top = '0';
  box.style.left = '-9999px';
  document.body.appendChild(box);
  box.select();
  try {
    document.execCommand('copy');
  } catch (why) {
    console.debug('the copied selection was refused', why);
  } finally {
    box.remove();
  }
}

export const webPlatform: Platform = {
  notify(notice: AskNotice | WaitNotice): void {
    if ('words' in notice) {
      notifyPage({
        words: waitWords(notice),
        tag: `wait:${subjectKey({ session: notice.slot })}`,
        route: { name: 'board', org: notice.slot.org, project: notice.slot.project },
      });
      return;
    }
    notifyPage({
      words: askWords(notice),
      tag: `ask:${subjectKey({ session: notice.slot })}`,
      route: { name: 'session', slot: notice.slot },
    });
  },

  onNotificationRoute(): () => void {
    return () => {};
  },

  takeLaunchRoute(): Promise<Route | null> {
    return Promise.resolve(null);
  },

  chooseFiles(options): Promise<BrowserFileWire[]> {
    return chooseFilesPrompt(options);
  },

  saveDownload(download: BrowserDownloadWire): Promise<string | null> {
    return Promise.resolve(saveDownloadOnWeb(download));
  },

  onBrowserChord(): () => void {
    // The DOM receives the canvas field's chords itself.
    return () => {};
  },

  shellBrowserChords(): Promise<boolean> {
    // The browser tab keeps Cmd+W, Cmd+[ and Cmd+] for itself.
    return Promise.resolve(false);
  },

  async setBrowserKeyboard(): Promise<void> {
    // The browser has no shell key monitor to tell.
  },

  async micDevices(): Promise<MicDevice[]> {
    const devices = await navigator.mediaDevices.enumerateDevices();
    return devices
      .filter((device) => device.kind === 'audioinput')
      .map((device) => ({ id: device.deviceId, label: device.label }));
  },

  micSilence(): Promise<MicSilence | null> {
    return Promise.resolve(null);
  },

  openMic(device: string | null): Promise<MicSource> {
    return Microphone.open(device);
  },

  holdMic(): Promise<MicDevice | null> {
    return Promise.resolve(null);
  },

  hiddenMic(): void {
    // The browser has no native hold to let go.
  },

  onMicAwake(): () => void {
    return () => {};
  },

  async copyText(text: string): Promise<void> {
    const clipboard = navigator.clipboard;
    if (clipboard !== undefined) {
      try {
        await clipboard.writeText(text);
      } catch (why) {
        console.debug('the clipboard refused the landed words', why);
      }
      return;
    }
    copyThroughSelection(text);
  },

  onForeground(): () => void {
    // The browser page's own visibility is its resume signal.
    return () => {};
  },

  looking(): boolean {
    return (
      typeof document !== 'undefined' &&
      document.visibilityState === 'visible' &&
      document.hasFocus()
    );
  },

  biometricAvailability(): Promise<Availability> {
    return webBiometric.availability();
  },

  async biometricRelease(purpose: string): Promise<Release> {
    try {
      return await webBiometric.release(purpose);
    } catch (why) {
      // The Platform contract returns the Release union, while
      // webBiometric.release deliberately rethrows a non-focus refusal; catch
      // it here and map it into the union's refused outcome.
      return { outcome: 'refused', reason: reasonOf(why) };
    }
  },

  biometricRemove(purpose: string): Promise<void> {
    webBiometric.remove(purpose);
    return Promise.resolve();
  },

  async biometricStore(purpose: string, blob: string): Promise<void> {
    // **The gate's refusals are thrown, not mapped**: a focus refusal keeps
    // its name so the lifecycle can tell it from a dismissal.
    await webBiometric.store(purpose, blob);
  },

  biometricDeviceName(enrolment: string): string {
    return deviceName(enrolment, false);
  },

  shareTake(): Promise<Shared | null> {
    return Promise.resolve(null);
  },

  onShare(): () => void {
    return () => {};
  },

  shareReady(): Promise<void> {
    return Promise.resolve();
  },

  shareAck(): Promise<void> {
    return Promise.resolve();
  },

  shareRead(): Promise<{ data: string; size: number }> {
    return Promise.reject(new Error('sharing a file needs the app'));
  },

  async checkUpdate(): Promise<string | null> {
    const published = await latestPublished();
    return published !== null && isNewer(published, CLIENT_VERSION) ? published : null;
  },

  installUpdate(): Promise<'restart' | 'browser'> {
    return Promise.resolve('browser');
  },

  restartApp(): Promise<void> {
    return Promise.resolve();
  },

  hasNativeUpdater(): boolean {
    return false;
  },

  recordPerf(records: PerfRecord[]): boolean {
    return recordToSocket(records);
  },

  needsPdfJs(): boolean {
    return false;
  },

  dictationDeviceKey(seat: string): string {
    return `forge.dictate.device.${seat}`;
  },
};
