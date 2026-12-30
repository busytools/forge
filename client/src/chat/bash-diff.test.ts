import { describe, expect, it } from 'vitest';

import {
  bashDiffFigure,
  bashEditDiffOf,
  diffLanguage,
  type BashEditDiff,
  type BashFileDiff,
  type DiffPiece,
} from './bash-diff';

/** A parsed diff, failing the row rather than answering null where one is due. */
function parsed(record: unknown): BashEditDiff {
  const diff = bashEditDiffOf(record);
  if (diff === null) throw new Error('expected bashEditDiffOf to parse the record');
  return diff;
}

/** An empty parsed diff to hang the figure cases on. */
const EMPTY: BashEditDiff = {
  files: [],
  moreFiles: 0,
  changedFiles: [],
  skipped: false,
  unavailable: false,
  added: 0,
  removed: 0,
};

const FILE: BashFileDiff = { path: 'a.ts', created: false, deleted: false, hunks: [] };

describe('reading a Bash call record', () => {
  it('reads files, hunk lines and their numbers, and totals the listed hunks', () => {
    const diff = bashEditDiffOf({
      bashEditDiff: {
        files: [
          {
            filePath: 'src/a.ts',
            hunks: [
              {
                oldStart: 10,
                oldLines: 3,
                newStart: 10,
                newLines: 4,
                lines: [' one', '-two', '+two changed', '+three', ' four'],
              },
              {
                oldStart: 30,
                oldLines: 3,
                newStart: 31,
                newLines: 4,
                lines: [' keep', '-old', '+new', '+added', ' tail'],
              },
            ],
          },
          {
            filePath: 'src/b.ts',
            created: true,
            hunks: [
              {
                oldStart: 0,
                oldLines: 0,
                newStart: 1,
                newLines: 2,
                lines: ['+alpha', '+beta'],
              },
            ],
          },
        ],
        moreFiles: 0,
        changedFiles: ['src/a.ts', 'src/b.ts'],
        skipped: false,
        unavailable: false,
      },
    });

    expect(diff).toEqual({
      files: [
        {
          path: 'src/a.ts',
          created: false,
          deleted: false,
          hunks: [
            {
              kind: 'hunk',
              header: '@@ -10,3 +10,4 @@',
              lines: [
                { kind: 'ctx', text: 'one', old: 10, new: 10 },
                { kind: 'del', text: 'two', old: 11, new: null },
                { kind: 'add', text: 'two changed', old: null, new: 11 },
                { kind: 'add', text: 'three', old: null, new: 12 },
                { kind: 'ctx', text: 'four', old: 12, new: 13 },
              ],
            },
            {
              kind: 'hunk',
              header: '@@ -30,3 +31,4 @@',
              lines: [
                { kind: 'ctx', text: 'keep', old: 30, new: 31 },
                { kind: 'del', text: 'old', old: 31, new: null },
                { kind: 'add', text: 'new', old: null, new: 32 },
                { kind: 'add', text: 'added', old: null, new: 33 },
                { kind: 'ctx', text: 'tail', old: 32, new: 34 },
              ],
            },
          ],
        },
        {
          path: 'src/b.ts',
          created: true,
          deleted: false,
          hunks: [
            {
              kind: 'hunk',
              header: '@@ -0,0 +1,2 @@',
              lines: [
                { kind: 'add', text: 'alpha', old: null, new: 1 },
                { kind: 'add', text: 'beta', old: null, new: 2 },
              ],
            },
          ],
        },
      ],
      moreFiles: 0,
      changedFiles: ['src/a.ts', 'src/b.ts'],
      skipped: false,
      unavailable: false,
      added: 6,
      removed: 2,
    });
    expect(bashDiffFigure(diff)).toBe('2 files \u{b7} +6 \u{2212}2');
  });

  it('reads created and deleted only when they are true', () => {
    const diff = parsed({
      bashEditDiff: {
        files: [
          { filePath: 'new.txt', created: true, hunks: [] },
          { filePath: 'gone.txt', deleted: true, hunks: [] },
          { filePath: 'both.txt', created: true, deleted: true, hunks: [] },
          { filePath: 'truthy.txt', created: 'true', deleted: 1, hunks: [] },
        ],
      },
    });

    expect(diff.files.map((file) => [file.path, file.created, file.deleted])).toEqual([
      ['new.txt', true, false],
      ['gone.txt', false, true],
      ['both.txt', true, true],
      ['truthy.txt', false, false],
    ]);
  });

  it('keeps the no-newline meta line whole, out of the counters and out of the totals', () => {
    const diff = parsed({
      bashEditDiff: {
        files: [
          {
            filePath: 'a.rs',
            hunks: [
              {
                oldStart: 10,
                oldLines: 3,
                newStart: 10,
                newLines: 2,
                lines: [' one', '-two', '\\ No newline at end of file', ' three'],
              },
            ],
          },
        ],
      },
    });

    expect(diff.files[0]?.hunks[0]?.lines).toEqual([
      { kind: 'ctx', text: 'one', old: 10, new: 10 },
      { kind: 'del', text: 'two', old: 11, new: null },
      { kind: 'ctx', text: '\\ No newline at end of file', old: 12, new: 11 },
      { kind: 'ctx', text: 'three', old: 12, new: 11 },
    ]);
    expect([diff.added, diff.removed], 'counts add and del lines only').toEqual([0, 1]);
  });

  it('counts the listed files only, never moreFiles', () => {
    const diff = parsed({
      bashEditDiff: {
        files: [
          {
            filePath: 'made.txt',
            created: true,
            hunks: [{ oldStart: 0, oldLines: 0, newStart: 1, newLines: 1, lines: ['+only'] }],
          },
        ],
        moreFiles: 5,
      },
    });

    expect(diff.files).toHaveLength(1);
    expect(diff.moreFiles).toBe(5);
    expect([diff.added, diff.removed]).toEqual([1, 0]);
    expect(bashDiffFigure(diff)).toBe('1 file \u{b7} +1 \u{2212}0');
  });

  const flagCases: {
    why: string;
    diff: unknown;
    skipped: boolean;
    unavailable: boolean;
  }[] = [
    {
      why: 'skipped true is the skipped state',
      diff: { skipped: true },
      skipped: true,
      unavailable: false,
    },
    {
      why: 'unavailable true is the unavailable state',
      diff: { unavailable: true },
      skipped: false,
      unavailable: true,
    },
    {
      why: 'both flags can be set',
      diff: { skipped: true, unavailable: true },
      skipped: true,
      unavailable: true,
    },
    {
      why: 'truthy flags that are not true are false',
      diff: { files: [{ filePath: 'a.ts', hunks: [] }], skipped: 1, unavailable: 'yes' },
      skipped: false,
      unavailable: false,
    },
  ];

  it.each(flagCases)('$why', ({ why, diff, skipped, unavailable }) => {
    const read = parsed({ bashEditDiff: diff });
    expect(read.skipped, why).toBe(skipped);
    expect(read.unavailable, why).toBe(unavailable);
  });
});

describe('malformed and partial bashEditDiff records', () => {
  const cases: { why: string; record: unknown; expected: BashEditDiff | null }[] = [
    { why: 'a null record', record: null, expected: null },
    { why: 'a string record', record: 'bashEditDiff', expected: null },
    { why: 'a number record', record: 7, expected: null },
    { why: 'an array record', record: [{ bashEditDiff: { skipped: true } }], expected: null },
    { why: 'an undefined record', record: undefined, expected: null },
    { why: 'a record with no bashEditDiff', record: {}, expected: null },
    { why: 'a null bashEditDiff', record: { bashEditDiff: null }, expected: null },
    { why: 'a string bashEditDiff', record: { bashEditDiff: 'diff' }, expected: null },
    { why: 'a number bashEditDiff', record: { bashEditDiff: 7 }, expected: null },
    {
      why: 'an array bashEditDiff',
      record: { bashEditDiff: [{ skipped: true }] },
      expected: null,
    },
    { why: 'a boolean bashEditDiff', record: { bashEditDiff: true }, expected: null },
    { why: 'an empty bashEditDiff', record: { bashEditDiff: {} }, expected: null },
    {
      why: 'non-array files with no edge flag',
      record: { bashEditDiff: { files: 'nope' } },
      expected: null,
    },
    {
      why: 'non-array files keeps an edge flag',
      record: { bashEditDiff: { files: 'nope', skipped: true } },
      expected: {
        files: [],
        moreFiles: 0,
        changedFiles: [],
        skipped: true,
        unavailable: false,
        added: 0,
        removed: 0,
      },
    },
    {
      why: 'an empty files array with moreFiles stays a diff',
      record: { bashEditDiff: { files: [], moreFiles: 3 } },
      expected: {
        files: [],
        moreFiles: 3,
        changedFiles: [],
        skipped: false,
        unavailable: false,
        added: 0,
        removed: 0,
      },
    },
    {
      why: 'changedFiles alone is not an edge flag',
      record: { bashEditDiff: { files: [], changedFiles: ['a'] } },
      expected: null,
    },
    {
      why: 'moreFiles zero alone is not a diff',
      record: { bashEditDiff: { files: [], moreFiles: 0 } },
      expected: null,
    },
    {
      why: 'a negative moreFiles is not used',
      record: { bashEditDiff: { files: [], moreFiles: -1 } },
      expected: null,
    },
    {
      why: 'a fractional moreFiles is not used',
      record: { bashEditDiff: { files: [], moreFiles: 2.5 } },
      expected: null,
    },
    {
      why: 'an infinite moreFiles is not used',
      record: { bashEditDiff: { files: [], moreFiles: Infinity } },
      expected: null,
    },
    {
      why: 'a NaN moreFiles is not used',
      record: { bashEditDiff: { files: [], moreFiles: NaN } },
      expected: null,
    },
    {
      why: 'a string moreFiles is not used',
      record: { bashEditDiff: { files: [], moreFiles: '3' } },
      expected: null,
    },
    {
      why: 'a file entry with a missing, empty or non-string filePath is skipped while its sibling stays',
      record: {
        bashEditDiff: {
          files: [
            {
              hunks: [{ oldStart: 1, oldLines: 1, newStart: 1, newLines: 1, lines: ['+ignored'] }],
            },
            {
              filePath: '',
              hunks: [{ oldStart: 1, oldLines: 1, newStart: 1, newLines: 1, lines: ['+ignored'] }],
            },
            {
              filePath: 7,
              hunks: [{ oldStart: 1, oldLines: 1, newStart: 1, newLines: 1, lines: ['+ignored'] }],
            },
            null,
            'a.ts',
            ['a.ts'],
            {
              filePath: 'kept.ts',
              hunks: [{ oldStart: 1, oldLines: 1, newStart: 1, newLines: 1, lines: ['+kept'] }],
            },
          ],
        },
      },
      expected: {
        files: [
          {
            path: 'kept.ts',
            created: false,
            deleted: false,
            hunks: [
              {
                kind: 'hunk',
                header: '@@ -1,1 +1,1 @@',
                lines: [{ kind: 'add', text: 'kept', old: null, new: 1 }],
              },
            ],
          },
        ],
        moreFiles: 0,
        changedFiles: [],
        skipped: false,
        unavailable: false,
        added: 1,
        removed: 0,
      },
    },
    {
      why: 'a file with non-array hunks keeps the file with no hunks',
      record: { bashEditDiff: { files: [{ filePath: 'a.ts', hunks: 'nope' }] } },
      expected: {
        files: [{ path: 'a.ts', created: false, deleted: false, hunks: [] }],
        moreFiles: 0,
        changedFiles: [],
        skipped: false,
        unavailable: false,
        added: 0,
        removed: 0,
      },
    },
    {
      why: 'a hunk with a missing or non-numeric range, or non-string lines, is skipped while its sibling stays',
      record: {
        bashEditDiff: {
          files: [
            {
              filePath: 'a.ts',
              hunks: [
                { oldStart: 1, oldLines: 1, newStart: 1, newLines: 1, lines: ['+kept'] },
                { oldStart: '1', oldLines: 1, newStart: 1, newLines: 1, lines: ['+bad'] },
                { oldLines: 1, newStart: 1, newLines: 1, lines: ['+bad'] },
                { oldStart: 1, oldLines: '1', newStart: 1, newLines: 1, lines: ['+bad'] },
                { oldStart: 1, oldLines: 1, newStart: null, newLines: 1, lines: ['+bad'] },
                { oldStart: 1, oldLines: 1, newStart: 1, newLines: NaN, lines: ['+bad'] },
                { oldStart: NaN, oldLines: 1, newStart: 1, newLines: 1, lines: ['+bad'] },
                { oldStart: 1, oldLines: 1, newStart: Infinity, newLines: 1, lines: ['+bad'] },
                { oldStart: 1, oldLines: 1, newStart: 1, newLines: 1, lines: 'not lines' },
                { oldStart: 1, oldLines: 1, newStart: 1, newLines: 1, lines: ['+bad', 7] },
                { oldStart: 1, oldLines: 1, newStart: 1, newLines: 1, lines: [null] },
                { oldStart: 1, oldLines: 1, newStart: 1, newLines: 1 },
                null,
                'hunk',
                [],
              ],
            },
          ],
        },
      },
      expected: {
        files: [
          {
            path: 'a.ts',
            created: false,
            deleted: false,
            hunks: [
              {
                kind: 'hunk',
                header: '@@ -1,1 +1,1 @@',
                lines: [{ kind: 'add', text: 'kept', old: null, new: 1 }],
              },
            ],
          },
        ],
        moreFiles: 0,
        changedFiles: [],
        skipped: false,
        unavailable: false,
        added: 1,
        removed: 0,
      },
    },
    {
      why: 'changedFiles keeps only its non-empty string entries',
      record: {
        bashEditDiff: {
          files: [{ filePath: 'a.ts', hunks: [] }],
          changedFiles: ['a.ts', '', 7, null, 'b.ts'],
        },
      },
      expected: {
        files: [{ path: 'a.ts', created: false, deleted: false, hunks: [] }],
        moreFiles: 0,
        changedFiles: ['a.ts', 'b.ts'],
        skipped: false,
        unavailable: false,
        added: 0,
        removed: 0,
      },
    },
    {
      why: 'a non-array changedFiles is ignored',
      record: {
        bashEditDiff: {
          files: [{ filePath: 'a.ts', hunks: [] }],
          changedFiles: 'a.ts',
        },
      },
      expected: {
        files: [{ path: 'a.ts', created: false, deleted: false, hunks: [] }],
        moreFiles: 0,
        changedFiles: [],
        skipped: false,
        unavailable: false,
        added: 0,
        removed: 0,
      },
    },
  ];

  it.each(cases)('$why', ({ why, record, expected }) => {
    expect(bashEditDiffOf(record), why).toEqual(expected);
  });
});

describe('the closed-row figure', () => {
  const cases: { why: string; diff: BashEditDiff | null; expected: string | null }[] = [
    { why: 'no parsed diff', diff: null, expected: null },
    { why: 'a diff with no listed files', diff: { ...EMPTY, moreFiles: 3 }, expected: null },
    { why: 'a skipped diff', diff: { ...EMPTY, files: [FILE], skipped: true }, expected: null },
    {
      why: 'an unavailable diff beside listed files still draws its figure',
      diff: { ...EMPTY, files: [FILE], unavailable: true },
      expected: '1 file \u{b7} +0 \u{2212}0',
    },
    {
      why: 'an unavailable diff with no listed files',
      diff: { ...EMPTY, unavailable: true },
      expected: null,
    },
    {
      why: 'one listed file is singular',
      diff: { ...EMPTY, files: [FILE], added: 11, removed: 1 },
      expected: '1 file \u{b7} +11 \u{2212}1',
    },
    {
      why: 'two listed files are plural',
      diff: { ...EMPTY, files: [FILE, FILE], added: 3, removed: 0 },
      expected: '2 files \u{b7} +3 \u{2212}0',
    },
  ];

  it.each(cases)('$why', ({ why, diff, expected }) => {
    expect(bashDiffFigure(diff), why).toBe(expected);
  });

  it('draws no figure for moreFiles alone, while the diff keeps the count', () => {
    const diff = parsed({ bashEditDiff: { files: [], moreFiles: 3 } });
    expect(diff.moreFiles).toBe(3);
    expect(diff.files).toEqual([]);
    expect(bashDiffFigure(diff), 'the caption carries the moreFiles count, never the figure').toBe(
      null,
    );
  });
});

describe('the patch grammar', () => {
  const cases: { why: string; pieces: DiffPiece[]; path: string; expected: string | null }[] = [
    {
      why: 'the path names the grammar when no piece probes one',
      pieces: [],
      path: 'src/a.ts',
      expected: 'typescript',
    },
    {
      why: 'a markdown path has no grammar',
      pieces: [],
      path: 'docs/a.md',
      expected: null,
    },
    {
      why: 'a hunk starting at line 1 probes its new side shebang',
      pieces: [
        {
          kind: 'hunk',
          header: '@@ -0,0 +1,1 @@',
          lines: [{ kind: 'add', text: '#!/usr/bin/env python3', old: null, new: 1 }],
        },
      ],
      path: 'tool',
      expected: 'python',
    },
    {
      why: 'a hunk starting past line 1 leaves the grammar to the path',
      pieces: [
        {
          kind: 'hunk',
          header: '@@ -30,1 +30,1 @@',
          lines: [{ kind: 'ctx', text: '#!/usr/bin/env python3', old: 30, new: 30 }],
        },
      ],
      path: 'tool',
      expected: null,
    },
    {
      why: 'a diff piece probes its new side',
      pieces: [{ kind: 'diff', old: 'print(1)', new: '#!/bin/bash\necho hi' }],
      path: 'tool',
      expected: 'shellscript',
    },
    {
      why: 'an emptied diff new side names nothing without a path grammar',
      pieces: [{ kind: 'diff', old: 'print(1)', new: '' }],
      path: 'tool',
      expected: null,
    },
    {
      why: 'an emptied diff new side still takes the path grammar',
      pieces: [{ kind: 'diff', old: 'print(1)', new: '' }],
      path: 'src/a.py',
      expected: 'python',
    },
  ];

  it.each(cases)('$why', ({ why, pieces, path, expected }) => {
    expect(diffLanguage(pieces, path), why).toBe(expected);
  });
});
