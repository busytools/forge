/**
 * The PDF surface decision: whether this client has to draw a PDF itself.
 *
 * The platform answers it: the Android shell has no PDF viewer and draws with
 * pdf.js; the desktop webview and every browser render PDFs natively.
 */

import { platform } from '../platform';

/** Whether a PDF needs pdf.js here. */
export function needsPdfJs(): boolean {
  return platform().needsPdfJs();
}
