/**
 * The shapes the HTML/SVG document viewer carries: the sanitized document,
 * its comment targets and the client-side anchor placement built on them.
 */

import type { ReviewThreadRecord } from '../session/wire';

export type HtmlDocKind = 'html' | 'svg';

export interface HtmlAnchor {
  key: string | null;
  quote: string;
  prefix: string;
  suffix: string;
  occurrence: number;
  label: string;
  path: string;
}

export interface SanitizeResult {
  /** null when the document cannot be drawn (refused is set instead). */
  doc: Document | null;
  css: string;
  stripped: boolean;
  reasons: string[];
  refused: string | null;
}

export interface HtmlTarget {
  ordinal: number; // 1-based in document order
  element: Element;
  key: string | null;
  quote: string;
  label: string;
  path: string;
}

export interface HtmlPlacement {
  thread: ReviewThreadRecord;
  ordinal: number | null;
  movedFrom: number | null;
  stale: boolean;
  why: string;
}
