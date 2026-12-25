/**
 * The platform seam: the one interface between the client-agnostic core and
 * the capabilities that differ by client.
 *
 * Every member is required and both clients implement each explicitly; there
 * is no base implementation and no default method. Generic behaviour lives
 * in the core modules, not behind this interface.
 */

import type { Availability, Release } from '../biometric/index';
import type { BrowserChordEvent } from '../browser/chords';
import type { MicDevice, MicSilence } from '../composer/mic';
import type { MicSource } from '../composer/take';
import type { AskNotice, WaitNotice } from '../notify';
import type { PerfRecord } from '../perf';
import type { BrowserDownloadWire, BrowserFileWire } from '../protocol';
import type { Route } from '../routes';
import type { Shared } from '../share/pending';
import type { SessionSlot } from '../wire/types';
import { tauriPlatform } from './tauri';
import { webPlatform } from './web';

export interface Platform {
  notify(notice: AskNotice | WaitNotice): void;
  onNotificationRoute(cb: (route: Route) => void): () => void;
  takeLaunchRoute(): Promise<Route | null>;
  chooseFiles(options: { id: number; multiple: boolean }): Promise<BrowserFileWire[]>;
  saveDownload(download: BrowserDownloadWire): Promise<string | null>;
  /**
   * Listen for a chord the shell's macOS key monitor forwarded while the
   * takeover's page canvas held the keyboard. The web answers a no-op: its
   * DOM receives the chords itself.
   */
  onBrowserChord(cb: (event: BrowserChordEvent) => void): () => void;
  /**
   * Whether this client's host claims the browser-reserved Command chords
   * (Cmd+W, Cmd+[, Cmd+]) itself: the macOS shell answers whether its key
   * monitor installed, and the web tab is the browser's own and resolves
   * false, so a page leaves them to the host and the bar advertises them only
   * where the shell claims them.
   */
  shellBrowserChords(): Promise<boolean>;
  /**
   * Tell the shell whether the takeover's page canvas currently holds the
   * keyboard, so its key monitor claims the menu's chords only there. The
   * shell resolves once the event left and rejects when it could not; the
   * web has no shell to tell and resolves at once.
   */
  setBrowserKeyboard(active: boolean): Promise<void>;
  micDevices(): Promise<MicDevice[]>;
  micSilence(): Promise<MicSilence | null>;
  openMic(device: string | null, seat: SessionSlot): Promise<MicSource>;
  holdMic(device: string | null, hidden: boolean): Promise<MicDevice | null>;
  hiddenMic(hidden: boolean): void;
  onMicAwake(cb: () => void): () => void;
  copyText(text: string): Promise<void>;
  onForeground(cb: () => void): () => void;
  looking(): boolean;
  biometricAvailability(): Promise<Availability>;
  biometricRelease(purpose: string): Promise<Release>;
  biometricRemove(purpose: string): Promise<void>;
  /** Store `purpose`'s wrapped blob, replacing any blob already there. */
  biometricStore(purpose: string, blob: string): Promise<void>;
  /** The name this device enrols under: the app family in the shell, the browser on the web. */
  biometricDeviceName(enrolment: string): string;
  shareTake(): Promise<Shared | null>;
  onShare(cb: (shared: Shared) => void): () => void;
  shareReady(): Promise<void>;
  shareAck(seq: number): Promise<void>;
  shareRead(path: string, offset: number, length: number): Promise<{ data: string; size: number }>;
  checkUpdate(): Promise<string | null>;
  installUpdate(): Promise<'restart' | 'browser'>;
  restartApp(): Promise<void>;
  hasNativeUpdater(): boolean;
  recordPerf(records: PerfRecord[]): boolean;
  needsPdfJs(): boolean;
  dictationDeviceKey(seat: string): string;
}

let active: Platform | null = null;

/** The active client's platform: the shell when its marker is present, web otherwise. */
export function platform(): Platform {
  active ??=
    typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window ? tauriPlatform : webPlatform;
  return active;
}

/** Pin a platform for a test, or pass `null` to let the marker decide again. */
export function setPlatform(p: Platform | null): void {
  active = p;
}
