/**
 * The terminal's link: the one seam between what the page draws and the
 * seat's terminal on the server.
 *
 * Every client holds the page socket, so the calls go through the
 * `TerminalWire` half of the connection and the output arrives on its binary
 * stream.
 */

import type { Connection, TerminalWire } from '../socket';
import type { SessionSlot } from '../wire/types';

/** One output frame, as a surface draws it. */
export interface TerminalOutput {
  id: number;
  seq: number;
  bytes: Uint8Array;
}

/** What the surface store and the dock call. */
export interface TerminalLink {
  /**
   * Attach this connection to a seat's terminal; answers the id it attached.
   * `id` is null when the seat has no terminal yet: the server opens one.
   * **`cols` and `rows` are the grid the client will draw on**, so the
   * repaint comes laid out for it rather than being skipped.
   */
  show(
    seat: SessionSlot,
    id: number | null,
    cols: number | null,
    rows: number | null,
  ): Promise<number>;
  /** Give the surface up; the terminal keeps running. */
  hide(): Promise<void>;
  /** One client input frame: the keystrokes, as bytes. */
  input(id: number, bytes: Uint8Array): void;
  /** The surface changed size, in columns and rows. */
  resize(seat: SessionSlot, id: number, cols: number, rows: number): void;
  /** Stop or resume the byte stream. */
  pause(paused: boolean): void;
  /** Take the person's control, or give it back. */
  control(seat: SessionSlot, id: number, take: boolean): void;
  /** Every output frame, with the id it belongs to. */
  onFrame(listener: (frame: TerminalOutput) => void): () => void;
  /** Every attach snapshot: the screen as a VT stream and where it continues. */
  onView(listener: (view: TerminalViewMessage) => void): () => void;
  /** Every controller change for the attached terminal. */
  onControl(listener: (state: TerminalControlMessage) => void): () => void;
  /** Whether there is a link to call at all. */
  readonly attachable: boolean;
}

/** One attach snapshot, as the server writes it. */
export interface TerminalViewMessage {
  seat: SessionSlot;
  id: number;
  cols: number;
  rows: number;
  seq: number;
  screen: string;
  viewers: number;
  /** This connection's own viewer number. */
  viewer: number;
  /** Who holds the person's control, or null for the agent. */
  controller: number | null;
}

/** Who holds a terminal's input, as the server pushes it on a change. */
export interface TerminalControlMessage {
  seat: SessionSlot;
  id: number;
  controller: number | null;
}

function viewOf(value: unknown): TerminalViewMessage | null {
  if (typeof value !== 'object' || value === null) return null;
  const held = value as Record<string, unknown>;
  if (typeof held['id'] !== 'number' || typeof held['seq'] !== 'number') return null;
  if (typeof held['screen'] !== 'string') return null;
  return {
    seat: held['seat'] as SessionSlot,
    id: held['id'],
    cols: typeof held['cols'] === 'number' ? held['cols'] : 80,
    rows: typeof held['rows'] === 'number' ? held['rows'] : 24,
    seq: held['seq'],
    screen: held['screen'],
    viewers: typeof held['viewers'] === 'number' ? held['viewers'] : 0,
    viewer: typeof held['viewer'] === 'number' ? held['viewer'] : 0,
    controller: typeof held['controller'] === 'number' ? held['controller'] : null,
  };
}

/** One controller change, as the server writes it. */
function controlOf(value: unknown): TerminalControlMessage | null {
  if (typeof value !== 'object' || value === null) return null;
  const held = value as Record<string, unknown>;
  if (typeof held['id'] !== 'number') return null;
  return {
    seat: held['seat'] as SessionSlot,
    id: held['id'],
    controller: typeof held['controller'] === 'number' ? held['controller'] : null,
  };
}

/** The page's link: the connection's own terminal half. */
function wireLink(connection: Connection & TerminalWire): TerminalLink {
  return {
    attachable: true,
    show: (seat, id, cols, rows) => connection.terminalView(seat, id, cols, rows),
    hide: () => {
      connection.terminalDetach();
      return Promise.resolve();
    },
    input: (id, bytes) => {
      connection.terminalInput(id, bytes);
    },
    resize: (seat, id, cols, rows) => {
      if (!connection.terminalResize(seat, id, cols, rows)) {
        console.warn('the terminal was not resized: the socket is not open');
      }
    },
    pause: (paused) => {
      if (!connection.terminalPause(paused)) {
        console.warn('the terminal stream was not paused: the socket is not open');
      }
    },
    control: (seat, id, take) => {
      if (!connection.terminalControl(seat, id, take)) {
        console.warn('the terminal control did not change: the socket is not open');
      }
    },
    onFrame: (listener) => connection.onTerminalFrame(listener),
    onView: (listener) =>
      connection.onMessage((message) => {
        if (message.kind !== 'terminal_view') return;
        const view = viewOf(message);
        if (view !== null) listener(view);
      }),
    onControl: (listener) =>
      connection.onMessage((message) => {
        if (message.kind !== 'terminal_control') return;
        const state = controlOf(message);
        if (state !== null) listener(state);
      }),
  };
}

let link: TerminalLink | null = null;

/** Install the link for the connection the page draws through. */
export function installTerminal(connection: Connection): void {
  link = wireLink(connection as Connection & TerminalWire);
}

/** Give the link up with the connection it was made for. */
export function clearTerminalLink(): void {
  link = null;
}

/** The current link, or one that refuses by name. */
export function terminalLink(): TerminalLink {
  return (
    link ?? {
      attachable: false,
      show: () => Promise.reject(new Error('this page is not connected to a forge')),
      hide: async () => {},
      input: () => {},
      resize: () => {},
      pause: () => {},
      control: () => {},
      onFrame: () => () => {},
      onView: () => () => {},
      onControl: () => () => {},
    }
  );
}
