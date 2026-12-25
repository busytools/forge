/**
 * An explicit in-memory Platform for core tests, with per-test overrides and
 * a call log for assertions.
 *
 * Every member has a typed default (a no-op, `null`, an empty list or `[]`)
 * and records each call before delegating to an override, so a test can both
 * drive the behaviour it cares about and assert what the core asked for.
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
import type { Platform } from './index';

/** One call the fake recorded, in order. */
export interface PlatformCall {
  method: keyof Platform;
  args: unknown[];
}

/** A fake Platform carrying its call log. */
export type FakePlatform = Platform & { calls: PlatformCall[] };

/** An explicit Platform for core tests. */
export function fakePlatform(overrides: Partial<Platform> = {}): FakePlatform {
  const calls: PlatformCall[] = [];
  const record = (method: keyof Platform, ...args: unknown[]): void => {
    calls.push({ method, args });
  };
  const mic: MicSource = {
    onFrame: null,
    flush: () => null,
    flushWorklet: () => undefined,
    stop: () => undefined,
  };

  const base: Platform = {
    notify(notice: AskNotice | WaitNotice): void {
      record('notify', notice);
      overrides.notify?.(notice);
    },

    onNotificationRoute(cb: (route: Route) => void): () => void {
      record('onNotificationRoute', cb);
      return overrides.onNotificationRoute?.(cb) ?? (() => {});
    },

    async takeLaunchRoute(): Promise<Route | null> {
      record('takeLaunchRoute');
      return (await overrides.takeLaunchRoute?.()) ?? null;
    },

    async chooseFiles(options): Promise<BrowserFileWire[]> {
      record('chooseFiles', options);
      return (await overrides.chooseFiles?.(options)) ?? [];
    },

    async saveDownload(download: BrowserDownloadWire): Promise<string | null> {
      record('saveDownload', download);
      return (await overrides.saveDownload?.(download)) ?? null;
    },

    onBrowserChord(cb: (event: BrowserChordEvent) => void): () => void {
      record('onBrowserChord', cb);
      return overrides.onBrowserChord?.(cb) ?? (() => {});
    },

    async shellBrowserChords(): Promise<boolean> {
      record('shellBrowserChords');
      return (await overrides.shellBrowserChords?.()) ?? false;
    },

    async setBrowserKeyboard(active: boolean): Promise<void> {
      record('setBrowserKeyboard', active);
      await overrides.setBrowserKeyboard?.(active);
    },

    async micDevices(): Promise<MicDevice[]> {
      record('micDevices');
      return (await overrides.micDevices?.()) ?? [];
    },

    async micSilence(): Promise<MicSilence | null> {
      record('micSilence');
      return (await overrides.micSilence?.()) ?? null;
    },

    async openMic(device: string | null, seat: SessionSlot): Promise<MicSource> {
      record('openMic', device, seat);
      return (await overrides.openMic?.(device, seat)) ?? mic;
    },

    async holdMic(device: string | null, hidden: boolean): Promise<MicDevice | null> {
      record('holdMic', device, hidden);
      return (await overrides.holdMic?.(device, hidden)) ?? null;
    },

    hiddenMic(hidden: boolean): void {
      record('hiddenMic', hidden);
      overrides.hiddenMic?.(hidden);
    },

    onMicAwake(cb: () => void): () => void {
      record('onMicAwake', cb);
      return overrides.onMicAwake?.(cb) ?? (() => {});
    },

    async copyText(text: string): Promise<void> {
      record('copyText', text);
      await overrides.copyText?.(text);
    },

    onForeground(cb: () => void): () => void {
      record('onForeground', cb);
      return overrides.onForeground?.(cb) ?? (() => {});
    },

    looking(): boolean {
      record('looking');
      return overrides.looking?.() ?? true;
    },

    async biometricAvailability(): Promise<Availability> {
      record('biometricAvailability');
      return (await overrides.biometricAvailability?.()) ?? { available: false, biometric: false };
    },

    async biometricRelease(purpose: string): Promise<Release> {
      record('biometricRelease', purpose);
      return (await overrides.biometricRelease?.(purpose)) ?? { outcome: 'not_enrolled' };
    },

    async biometricRemove(purpose: string): Promise<void> {
      record('biometricRemove', purpose);
      await overrides.biometricRemove?.(purpose);
    },

    async biometricStore(purpose: string, blob: string): Promise<void> {
      record('biometricStore', purpose, blob);
      await overrides.biometricStore?.(purpose, blob);
    },

    biometricDeviceName(enrolment: string): string {
      record('biometricDeviceName', enrolment);
      return overrides.biometricDeviceName?.(enrolment) ?? `this device (${enrolment.slice(0, 8)})`;
    },

    async shareTake(): Promise<Shared | null> {
      record('shareTake');
      return (await overrides.shareTake?.()) ?? null;
    },

    onShare(cb: (shared: Shared) => void): () => void {
      record('onShare', cb);
      return overrides.onShare?.(cb) ?? (() => {});
    },

    async shareReady(): Promise<void> {
      record('shareReady');
      await overrides.shareReady?.();
    },

    async shareAck(seq: number): Promise<void> {
      record('shareAck', seq);
      await overrides.shareAck?.(seq);
    },

    async shareRead(
      path: string,
      offset: number,
      length: number,
    ): Promise<{ data: string; size: number }> {
      record('shareRead', path, offset, length);
      if (overrides.shareRead !== undefined) return overrides.shareRead(path, offset, length);
      throw new Error('sharing a file needs the app');
    },

    async checkUpdate(): Promise<string | null> {
      record('checkUpdate');
      return (await overrides.checkUpdate?.()) ?? null;
    },

    async installUpdate(): Promise<'restart' | 'browser'> {
      record('installUpdate');
      return (await overrides.installUpdate?.()) ?? 'browser';
    },

    async restartApp(): Promise<void> {
      record('restartApp');
      await overrides.restartApp?.();
    },

    hasNativeUpdater(): boolean {
      record('hasNativeUpdater');
      return overrides.hasNativeUpdater?.() ?? false;
    },

    recordPerf(records: PerfRecord[]): boolean {
      record('recordPerf', records);
      return overrides.recordPerf?.(records) ?? true;
    },

    needsPdfJs(): boolean {
      record('needsPdfJs');
      return overrides.needsPdfJs?.() ?? false;
    },

    dictationDeviceKey(seat: string): string {
      record('dictationDeviceKey', seat);
      return overrides.dictationDeviceKey?.(seat) ?? `forge.dictate.device.${seat}`;
    },
  };

  return { ...base, calls };
}
