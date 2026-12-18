/**
 * The dictation panel's own reads: the axes, the value in force on each, the
 * key hint, and what a chip asks the core for.
 *
 * Ported in VOCABULARY from the view this client replaced and drawn as the
 * mockup draws it rather than as that view's rows: the axes and their exact
 * values are the reference's, the form is the web's own.
 */

import { platform } from '../platform';
import type { Mode } from './dictate-key';
import { axesFrom, type DictateAxes } from '../session/wire';
import type { DictateContext, DictateStructure, DictateStyling } from '../session/wire';

/** One value an axis offers, with the label the panel draws for it. */
export interface Option<T extends string> {
  value: T;
  label: string;
}

/** What the take's cleanup may do, least to most formal. */
export const VOICE: readonly Option<DictateStyling>[] = [
  { value: 'casual', label: 'casual' },
  { value: 'semi_casual', label: 'semi-casual' },
  { value: 'semi_formal', label: 'semi-formal' },
  { value: 'formal', label: 'formal' },
];

/** Whether the model may turn enumerable content into a list. */
export const STRUCTURE: readonly Option<DictateStructure>[] = [
  { value: 'prose', label: 'prose' },
  { value: 'lists', label: 'may bullet a list' },
];

/** What the words are being written for. */
export const DESTINATION: readonly Option<DictateContext>[] = [
  { value: 'general', label: 'plain text' },
  { value: 'email', label: 'email layout' },
];

/** How a press of the push-to-talk key maps onto a take. */
export const MODES: readonly Option<Mode>[] = [
  { value: 'auto', label: 'auto' },
  { value: 'toggle', label: 'toggle' },
  { value: 'hold', label: 'hold' },
];

/** The axes a chip may set, which is every one the wire carries a command for. */
export type Axis = 'voice' | 'structure' | 'destination';

/** The Rust variant each panel axis crosses as, which is not its label. */
export const OVERRIDE: Readonly<Record<Axis, string>> = {
  voice: 'styling',
  structure: 'structure',
  destination: 'context',
};

/**
 * Where this client keeps what the reader chose on a seat: the axes its panel
 * is showing and the input it picked.
 *
 * Per seat, in the browser's own storage. The values are the CLIENT's now -
 * the greeting carries the defaults, and each take carries the values in
 * force - so a reload or a reconnect returns them from here rather than from
 * the server, and the panel's marks keep their meaning against the config
 * value as the default.
 */
function stored(key: string): unknown {
  try {
    const raw = globalThis.localStorage?.getItem(key);
    return raw === null || raw === undefined ? null : JSON.parse(raw);
  } catch {
    // Storage refused (private mode, a hardened browser): the defaults stand
    // for this session rather than the panel failing to draw.
    return null;
  }
}

function keep(key: string, value: unknown): void {
  try {
    if (value === null) globalThis.localStorage?.removeItem(key);
    else globalThis.localStorage?.setItem(key, JSON.stringify(value));
  } catch {
    // The choice stands for the session; nothing else can be done about it.
  }
}

const axesKey = (seat: string): string => `forge.dictate.axes.${seat}`;
/**
 * The pick's key, per capture leg.
 *
 * A browser names its inputs and the shell names the device itself, so an id
 * kept by one means nothing to the other: the platforms key their own pick
 * so neither is handed an id it cannot resolve.
 */
const deviceKey = (seat: string): string => platform().dictationDeviceKey(seat);

/** Whether the page is behind another window right now, as the hold states it. */
function hiddenNow(): boolean {
  return globalThis.document?.hidden ?? false;
}

/** What this seat dictates with: its own edits over the greeting's defaults. */
export function axesFor(seat: string, defaults: DictateAxes): DictateAxes {
  const held = stored(axesKey(seat));
  return held === null ? defaults : axesFrom(held);
}

/** Remember this seat's axes, or forget them (reset). */
export function rememberAxes(seat: string, axes: DictateAxes | null): void {
  keep(axesKey(seat), axes);
}

/** The input this seat records from, or `null` for the system default. */
export function deviceFor(seat: string): string | null {
  const held = stored(deviceKey(seat));
  return typeof held === 'string' ? held : null;
}

/**
 * Remember this seat's input, or forget it (back to the system default).
 *
 * The shell's hold moves with it: every pick goes through here, and a pick
 * the shell is not holding is a press that opens a device under itself.
 * The hold is best-effort - a shell leg that is not there (a browser), or a
 * device that will not open, leaves the press its own cold open.
 */
export function rememberDevice(seat: string, device: string | null): void {
  keep(deviceKey(seat), device);
  void platform().holdMic(device, hiddenNow());
}

/**
 * Hold what a press on this seat would ask for.
 *
 * The other half of the hold: a pick states itself as it changes, and this
 * states the one already in force when a page that takes typing appears, so
 * the session's first press is warm rather than paying the device open.
 * Nothing happens in a browser, and a shell that will not open the input
 * says so in its own log.
 */
export function holdDeviceFor(seat: string): void {
  void platform().holdMic(deviceFor(seat), hiddenNow());
}

/**
 * The name the system default resolved to, learned the one way the browser
 * gives it: the first take that records WITHOUT a pick reports the input the
 * stream actually opened (an `enumerateDevices` list carries no default mark).
 *
 * Machine-level rather than per seat, because the default is the machine's:
 * every seat records from the same one, and a pick on any seat leaves it
 * standing.
 */
const defaultKey = 'forge.dictate.default';

/** The default's own name, or `null` before any default take has run. */
export function defaultDeviceFor(): { id: string; label: string } | null {
  const held = stored(defaultKey);
  if (held === null || typeof held !== 'object') return null;
  const record = held as Record<string, unknown>;
  const label = record['label'];
  if (typeof label !== 'string' || label === '') return null;
  return { id: typeof record['id'] === 'string' ? record['id'] : '', label };
}

/** Remember what the system default resolved to. */
export function rememberDefaultDevice(held: { id: string; label: string } | null): void {
  keep(defaultKey, held);
}

/**
 * The key the panel advertises, or `null` when no key is bound.
 *
 * `null` is the whole point: `forge.toml` allows the binding to be `off`, and a
 * hint naming a key that will never fire the take is worse than no hint.
 */
export function keyHint(bind: string, mac: boolean): string | null {
  if (bind === 'off') return null;
  const side = bind === 'left_cmd' ? 'left' : 'right';
  return `${mac ? '\u{2318}' : 'Ctrl'} ${side} to talk`;
}
