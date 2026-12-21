import { readFileSync } from 'node:fs';

import { repoPath } from '../../repo';

/** The app's own stylesheet, for the chat sheet guards that import this helper. */
export const SHEET = readFileSync(repoPath('client/src/assets/web.css'), 'utf8');

/** The book's session page, the visual truth every surface drawing is pinned against. */
export const PAGE = readFileSync(repoPath('docs/book/src/ui/client/web-session.html'), 'utf8');

/** The book page's own copy of the rules it draws with. */
export const BOOK = /<style>([\s\S]*?)<\/style>/.exec(PAGE)?.[1] ?? '';

/** The two sheets a page reads: the app's, and the book's own drawing of it. */
export const SHEETS: Array<[string, string]> = [
  ['web.css', SHEET],
  ['the book drawing', BOOK],
];
