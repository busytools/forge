/**
 * The platform seam: the one interface between the client-agnostic core and
 * the capabilities that differ by client.
 *
 * Every member is required and both clients implement each explicitly; there
 * is no base implementation and no default method. Generic behaviour lives
 * in the core modules, not behind this interface.
 */

import type { Availability, Release } from '../biometric/index';
import type { MicDevice, MicSilence } from '../composer/mic';
import type { MicSource } from '../composer/take';
import type { AskNotice, WaitNotice } from '../notify';
import type { PerfRecord } from '../perf';
import type { BrowserDownloadWire, BrowserFileWire } from '../protocol';
import type { Route } from '../routes';
import type { Shared } from '../share/pending';
import type { SharedFile, ShareProgress, Uploaded } from '../share/upload';
import type { SessionSlot } from '../wire/types';
import { tauriPlatform, tauriShareUpload } from './tauri';
import { webPlatform } from './web';

export interface Platform {
  notify(notice: AskNotice | WaitNotice): void;
  onNotificationRoute(cb: (route: Route) => void): () => void;
  takeLaunchRoute(): Promise<Route | null>;
  chooseFiles(options: { id: number; multiple: boolean }): Promise<BrowserFileWire[]>;
  saveDownload(download: BrowserDownloadWire): Promise<string | null>;
  micDevices(): Promise<MicDevice[]>;
  micSilence(): Promise<MicSilence | null>;
  openMic(device: string | null): Promise<MicSource>;
  holdMic(device: string | null, hidden: boolean): Promise<MicDevice | null>;
  hiddenMic(hidden: boolean): void;
  onMicAwake(cb: () => void): () => void;
  copyText(text: string): Promise<void>;
  onForeground(cb: () => void): () => void;
  looking(): boolean;
  biometricAvailability(): Promise<Availability>;
  biometricRelease(purpose: string): Promise<Release>;
  biometricRemove(purpose: string): Promise<void>;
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

/**
 * The shell's share-upload channel command, until the driver moves to
 * TypeScript over the page socket. Not a Platform capability; it is deleted
 * with that move.
 */
export async function shareUploadThroughHost(
  seat: SessionSlot,
  files: SharedFile[],
  uploadId: number | null,
  onProgress: (progress: ShareProgress) => void,
): Promise<Uploaded> {
  if (platform() !== tauriPlatform) throw new Error('sharing a file needs the app');
  return tauriShareUpload(seat, files, uploadId, onProgress);
}
