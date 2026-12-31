import { describe, expect, it } from 'vitest';

import { bashDiffFigure } from './bash-diff';
import { leafOf, omittedText, opensByDefault, type CallBody } from './leaves';

/** A result block as the wire shapes one, which is where a tool's answer arrives. */
const answered = (content: string): { type: string; content: string } => ({
  type: 'tool_result',
  content,
});

/** What the CLI writes on a mutation, addressed to the model rather than to a reader. */
const NOTE =
  'File created successfully at a.rs (file state is current in your context \u{2014} no need to Read it back)';

describe('what a call body draws', () => {
  /**
   * A call the frames never answered says so in words.
   *
   * #1836: a settled turn whose call got no result draws the failure mark,
   * and the tone alone would be the state's only carrier - the body would
   * open onto nothing. This is the synthesis's own pin; the drawing of the
   * words onto the open is `Call.test.ts`'s.
   */
  it('gives a call the frames never answered the words for it', () => {
    const leaf = leafOf(
      't1',
      'Bash',
      { command: 'just check' },
      undefined,
      undefined,
      undefined,
      true,
    );
    expect(JSON.stringify(leaf.body), 'the row says so in words').toContain('no result');
  });

  /**
   * A call whose result carried nothing says so in words too.
   *
   * The sibling of #1836 for the OTHER way a row ends up with nothing to open
   * onto: the call came back cleanly and its result drew no line - an empty
   * answer, a command that wrote nothing, a call the fold answered with an
   * empty body. The chevron opened an empty box for every one of them, and
   * #2201's second defect names exactly this shape, which is no more
   * despawn's than it is any other tool's.
   */
  it('gives a call whose result said nothing the words for it', () => {
    const leaf = leafOf(
      't1',
      'Bash',
      { command: 'just check' },
      { type: 'tool_result', content: [{ type: 'text', text: '' }] },
    );
    expect(leaf.status, 'the call came back').toBe('completed');
    expect(JSON.stringify(leaf.body), 'and the row still says so in words').toContain('no result');
  });

  /**
   * **The fold keeps the command's escapes on the body**, because the terminal
   * box is the one renderer that can use them (`Ansi.svelte`): a strip here
   * would throw the colour away before any box saw it. The consumers that want
   * plain text strip at their own draw.
   */
  it("keeps a command's own escapes on the body for the box to draw", () => {
    const leaf = leafOf(
      't1',
      'Bash',
      { command: 'cargo build' },
      {
        type: 'tool_result',
        content: '\u001b[32mCompiling\u001b[0m forge-server',
      },
    );

    expect(leaf.body).toEqual([
      { kind: 'text', text: '\u001b[32mCompiling\u001b[0m forge-server' },
    ]);
  });

  /** A result that is only escapes said nothing, and draws as the words for it. */
  it('reads a result that is only escapes as nothing said', () => {
    const leaf = leafOf(
      't1',
      'Bash',
      { command: 'true' },
      {
        type: 'tool_result',
        content: '\u001b[0m\n',
      },
    );

    expect(JSON.stringify(leaf.body), 'the row says so in words').toContain('no result');
  });

  it("draws the CLI's own hunk where the result carries one, marks included", () => {
    // What the wire says about the change: the range it covers, and the lines
    // with a space for context, `-` for removed, `+` for added. Without it the
    // row is two sides with nothing saying where in the file they sit.
    const leaf = leafOf(
      't1',
      'Edit',
      {
        file_path: '/x/a.rs',
        old_string: 'flex: none;',
        new_string: 'flex: 0 1 auto;',
        replace_all: true,
      },
      answered(NOTE),
      {
        userModified: true,
        structuredPatch: [
          {
            oldStart: 30,
            oldLines: 7,
            newStart: 30,
            newLines: 9,
            lines: [' display: flex;', '-  flex: none;', '+  flex: 0 1 auto;', ' }'],
          },
        ],
      },
    );

    const [hunk] = leaf.body;
    expect(hunk?.kind, 'the hunk is what the row draws, not the two sides').toBe('hunk');
    if (hunk?.kind !== 'hunk') throw new Error('the row drew no hunk');
    expect(hunk.header, 'the range the hunk covers, before and after').toBe('@@ -30,7 +30,9 @@');
    expect(
      hunk.lines.map((line) => line.kind),
      'each line read by its mark',
    ).toEqual(['ctx', 'del', 'add', 'ctx']);
    expect(hunk.lines[0]?.text, 'a context line loses its prefix like every other kind').toBe(
      'display: flex;',
    );
    expect(hunk.lines[1]?.text, 'and a change loses its mark, which the row draws itself').toBe(
      '  flex: none;',
    );
    expect(leaf.mutation, 'and what the line under it counts, with the two marks').toEqual({
      hunks: 1,
      added: 1,
      removed: 1,
      all: true,
      outside: true,
      omitted: null,
    });
  });

  /**
   * **The caption counts the rows that draw.** A fallback change keeps its
   * shared lines as context, so counting the raw sides said `+3 -3` under a
   * panel drawing one removal and one addition.
   */
  it('counts a two-sided change the way its rows draw, not the raw sides', () => {
    const leaf = leafOf(
      't1',
      'Edit',
      {
        file_path: '/x/a.css',
        old_string: 'one\ntwo\nthree\nfour',
        new_string: 'one\nTWO\nthree\nfour',
      },
      answered('The file /x/a.css has been updated.'),
    );

    const [diff] = leaf.body;
    expect(diff?.kind, 'the call draws a fallback diff').toBe('diff');
    expect(leaf.mutation, 'one line removed and one added, the shared ones not counted').toEqual({
      hunks: 1,
      added: 1,
      removed: 1,
      all: false,
      outside: false,
      omitted: null,
    });
  });

  it('draws a mutation as its diff, without the note the CLI writes to the model', () => {
    const path = '/Users/x/project/a.rs';
    const leaf = leafOf(
      't1',
      'Edit',
      { file_path: path, old_string: 'one', new_string: 'two' },
      answered(NOTE),
    );

    // The row names the file the wire named, whole: the same path is on the
    // diff under it, and a row that shortened one of them would be naming two
    // files. The signature is the enforcement - `leafOf` is handed no working
    // tree to cut against - and this is what a reader sees of it.
    expect(leaf.title, 'the title is the path the call carried').toBe(path);

    expect(
      leaf.body.map((part) => part.kind),
      'the diff, and nothing after it',
    ).toEqual(['diff']);
    expect(JSON.stringify(leaf.body), 'and the note never reaches the body').not.toContain(
      'no need to Read it back',
    );
    expect(leaf.status, 'the call still settles on the result it drew').toBe('completed');

    // The text is what a body has where there is no diff to draw: the rule the
    // view this client replaced kept is the diff for a mutation, the result's
    // words for everything else.
    // A Write is a file the CLI reports as created, with no patch at all: the
    // body falls back to the call's own content, which is the ADDED side and
    // nothing removed. Read the other way round the counts invert.
    const wrote = leafOf(
      't3',
      'Write',
      { file_path: '/x/a.rs', content: 'one\ntwo\n' },
      answered('File created successfully at /x/a.rs'),
      { type: 'create', structuredPatch: [] },
    );
    expect(wrote.mutation, 'a create adds, and removes nothing').toMatchObject({
      hunks: 1,
      added: 2,
      removed: 0,
    });
    const [made] = wrote.body;
    expect(made?.kind, 'and it draws as the file it made').toBe('hunk');
    if (made?.kind !== 'hunk') throw new Error('a create drew no hunk');
    expect(made.header, 'from line zero, which is what git writes for a new file').toBe(
      '@@ -0,0 +1,2 @@',
    );

    const bash = leafOf('t2', 'Bash', { command: 'ls' }, answered('a.rs\nb.rs'));
    expect(
      bash.body.map((part) => part.kind),
      'a call with no diff still says what it said',
    ).toEqual(['text']);
  });

  it("keeps a failed mutation's own reason, which is the one thing the result has to say", () => {
    // A successful mutation's result text repeats the path and the CLI's note
    // to the model, which the row drops in favour of the diff. A FAILED one's
    // text is the reason nothing changed, and the view this client replaced
    // drew it (its guard was `if !is_error`) - dropped here it is a row that
    // says the edit failed and never says why.
    const failed = leafOf(
      't4',
      'Edit',
      { file_path: '/x/a.rs', old_string: 'one', new_string: 'two' },
      { type: 'tool_result', content: 'String to replace not found in file.', is_error: true },
    );

    expect(
      failed.body.map((part) => part.kind),
      "the diff it meant to make, and the CLI's reason after it",
    ).toEqual(['diff', 'text']);
    expect(
      failed.body.some(
        (part) => part.kind === 'text' && part.text.includes('String to replace not found'),
      ),
      'the reason itself reaches the row',
    ).toBe(true);
    expect(failed.status, 'and the row still settles on the failure').toBe('failed');
  });

  it("reads the CLI's own envelope off a failed result, keeping the words it wrapped", () => {
    // **The wrapper is addressed to the model, not to a reader.** It was drawn
    // raw under the diff (measured on the maintainer's 2026-10-03 screenshot), and the
    // fold is the one point every result's text enters - so it is read off
    // once here, the same reading the view this client replaced gave the same
    // payload. The first line is the message; the rest is detail the note path
    // would drop.
    const wrapped =
      '<tool_use_error>String to replace not found in file.\n' +
      'String:   fn outcome(answer: Answer) {\n' +
      '    AskOutcome { model: "test-model".to_owned() }</tool_use_error>';
    const failed = leafOf(
      't5',
      'Edit',
      { file_path: '/x/a.rs', old_string: 'one', new_string: 'two' },
      { type: 'tool_result', content: wrapped, is_error: true },
    );

    expect(failed.body.at(-1), 'the failure draws as its own piece, wrapper gone').toEqual({
      kind: 'error',
      message: 'String to replace not found in file.',
      detail:
        'String:   fn outcome(answer: Answer) {\n    AskOutcome { model: "test-model".to_owned() }',
    });
    expect(JSON.stringify(failed.body), 'and the tag never reaches the page').not.toContain(
      'tool_use_error',
    );

    // The single-line payload, which is the other shape the envelope arrives
    // in: a message with nothing under it.
    const quiet = leafOf(
      't6',
      'Edit',
      { file_path: '/x/a.rs', old_string: 'one', new_string: 'two' },
      {
        type: 'tool_result',
        content: '<tool_use_error>File has not been read yet.</tool_use_error>',
        is_error: true,
      },
    );
    expect(quiet.body.at(-1), 'a one-line envelope carries no detail').toEqual({
      kind: 'error',
      message: 'File has not been read yet.',
      detail: '',
    });
  });

  /**
   * **The envelope's words are read as plain text.** A failure draws in the
   * caption lane - the collapsed row's tail, the error block under it - where
   * there is no terminal box to read a sequence into a colour, so an escape
   * left on the message is residue on the page. Quotes, backticks and words
   * survive; only the sequences go.
   */
  it('reads the envelope plain, with the escapes a failed command wrote taken off', () => {
    const failed = leafOf(
      't7',
      'Bash',
      { command: 'false' },
      {
        type: 'tool_result',
        content:
          '\u001b[31m<tool_use_error>Exit code 1\u001b[0m\n\u001b[1mthe detail line\u001b[0m</tool_use_error>',
        is_error: true,
      },
    );

    expect(failed.body.at(-1), 'the reason draws without its colour codes').toEqual({
      kind: 'error',
      message: 'Exit code 1',
      detail: 'the detail line',
    });
  });

  it('draws a completed result verbatim even when it quotes both tags', () => {
    // **The failure direction is the only one the envelope belongs to.** Ten
    // real completed results on this machine carry both tags - Reads of forge
    // source, a diff, a grep for the string - and unwrapping those rewrites
    // what the tool actually said (a 23,305-character Read collapsing to a
    // bogus hint). The view this client replaced gated the same question on
    // Failed|Killed; a completed run shows its output verbatim, tags and all.
    const quoting = leafOf(
      't7',
      'Read',
      { file_path: '/x/a.rs' },
      {
        type: 'tool_result',
        content: 'the error path writes <tool_use_error> and </tool_use_error> around it',
      },
    );

    expect(quoting.body.at(-1), 'a completed result keeps its own words').toEqual({
      kind: 'text',
      text: 'the error path writes <tool_use_error> and </tool_use_error> around it',
    });
  });

  it('reads the envelope off a failed result whose content is a block array', () => {
    // The MCP-result shape: an array of blocks rather than a string, which is
    // where the wrapped refusals of the forge tools arrive.
    const failed = leafOf(
      't8',
      // replay-only: agents__tell
      'agents__tell',
      { label: 'companies', message: 'picking it up' },
      {
        type: 'tool_result',
        content: [
          {
            type: 'text',
            text: '<tool_use_error>no label companies under this project</tool_use_error>',
          },
        ],
        is_error: true,
      },
    );

    expect(failed.body.at(-1), 'the array branch reads the envelope too').toEqual({
      kind: 'error',
      message: 'no label companies under this project',
      detail: '',
    });
  });

  it('reads the tag without letting a non-ASCII letter shift it', () => {
    // **`toLowerCase()` is not a safe scan.** U+0130 lowercases to two code
    // units, so indices taken off a lowercased copy slice the original at
    // shifted offsets - the view this client replaced scanned with
    // ASCII-lowercasing for exactly this reason. Measured against the old
    // form this payload reads `sg<` (the İ before the tag pulls every index
    // one to the right and the close marker leaks into the words); the
    // length-preserving scan reads `msg`, which is what the payload says.
    const dotted = leafOf(
      't9',
      'Bash',
      { command: 'run it' },
      {
        type: 'tool_result',
        content: 'İ<tool_use_error>msg</tool_use_error>',
        is_error: true,
      },
    );

    expect(dotted.body.at(-1), 'the tag is read where it actually sits').toEqual({
      kind: 'error',
      message: 'msg',
      detail: '',
    });
  });
});

describe('what opens without being asked', () => {
  /** A mutation whose two sides carry `lines` lines each, every line changed. */
  const edit = (lines: number) => {
    const side = Array.from({ length: lines }, (_, n) => `line ${n}`).join('\n');
    const changed = Array.from({ length: lines }, (_, n) => `line ${n} changed`).join('\n');
    return leafOf(
      't1',
      'Edit',
      { file_path: '/x/a.rs', old_string: side, new_string: changed },
      answered('The file /x/a.rs has been updated.'),
    );
  };

  /** A mutation whose two sides are identical, so every line draws as context. */
  const unchanged = (lines: number) => {
    const side = Array.from({ length: lines }, (_, n) => `line ${n}`).join('\n');
    return leafOf(
      't1',
      'Edit',
      { file_path: '/x/a.rs', old_string: side, new_string: side },
      answered('The file /x/a.rs has been updated.'),
    );
  };

  it('opens a mutation while its diff is small enough to draw, and not past the bound', () => {
    // The bound is why this exists: an open diff of ~245,000px pinned the
    // renderer on the seat that held it (WebKit re-lays every mounted giant on
    // each pass), so a very large one must start closed rather than be drawn
    // unbounded. Dropping the size term re-opens every giant diff silently.
    const small = edit(10);
    expect(
      opensByDefault(small.name, small.body, null),
      'an ordinary mutation draws its diff without being asked',
    ).toBe(true);

    const huge = edit(1500);
    expect(
      opensByDefault(huge.name, huge.body, null),
      'a mutation over the bound starts closed, and one click still opens it',
    ).toBe(false);

    // The bound counts the rows the drawing would make, and a two-sided
    // change whose lines all match draws one context row per line, not two.
    // Raw sides would read this as 3,000 and close it.
    const shared = unchanged(1500);
    expect(
      opensByDefault(shared.name, shared.body, null),
      'a change that is mostly shared lines draws fewer rows than its sides hold',
    ).toBe(true);

    // The unit is rows, not newlines: a real diff carried a 441,094-character
    // line, which a newline count reads as one line and the drawing wraps into
    // ~245,000px of rows. Counting newlines let exactly that shape through.
    const oneLongLine = leafOf(
      't3',
      'Edit',
      { file_path: '/x/gen.rs', old_string: 'x'.repeat(441_094), new_string: 'y'.repeat(441_094) },
      answered('The file /x/gen.rs has been updated.'),
    );
    expect(
      opensByDefault(oneLongLine.name, oneLongLine.body, null),
      'a few enormous lines are rows in the hundreds of thousands, and stay closed',
    ).toBe(false);

    const bash = leafOf('t2', 'Bash', { command: 'ls' }, answered('a.rs\nb.rs'));
    expect(
      opensByDefault(bash.name, bash.body, null, bash.bashDiff ?? null),
      'a Bash call with no edit diff never opens itself',
    ).toBe(false);
  });

  it('counts a blank hunk line as one drawn row in an edit bound', () => {
    const blankEdit = (lines: number) =>
      leafOf(
        't1',
        'Edit',
        { file_path: '/x/a.rs', old_string: 'x', new_string: 'y' },
        answered(NOTE),
        {
          structuredPatch: [
            {
              oldStart: 1,
              oldLines: lines,
              newStart: 1,
              newLines: lines,
              lines: Array.from({ length: lines }, () => ' '),
            },
          ],
        },
      );
    const over = blankEdit(2001);
    expect(over.body[0]?.kind, 'precondition: the hunk parsed').toBe('hunk');
    expect(
      opensByDefault(over.name, over.body, over.decision),
      '2001 blank hunk lines pass the bound',
    ).toBe(false);

    const at = blankEdit(2000);
    expect(at.body[0]?.kind, 'precondition: the hunk parsed').toBe('hunk');
    expect(
      opensByDefault(at.name, at.body, at.decision),
      '2000 blank hunk lines reach the bound and open',
    ).toBe(true);
  });

  it('counts a blank line as one drawn row in a two-sided diff bound', () => {
    const twoSided = (blanks: number) =>
      leafOf(
        't1',
        'Edit',
        {
          file_path: '/x/a.rs',
          old_string: '\n'.repeat(blanks),
          new_string: `${'\n'.repeat(blanks - 1)}changed`,
        },
        answered('The file /x/a.rs has been updated.'),
      );

    // The line diff leaves `blanks` blank lines beside the one changed line,
    // and the grid draws a row for every blank line too.
    const over = twoSided(2000);
    expect(over.body[0]?.kind, 'precondition: the two-sided fallback parsed').toBe('diff');
    expect(
      opensByDefault(over.name, over.body, over.decision),
      '2000 blank lines plus one changed line is 2001 drawn rows and stays closed',
    ).toBe(false);

    const at = twoSided(1999);
    expect(at.body[0]?.kind, 'precondition: the two-sided fallback parsed').toBe('diff');
    expect(
      opensByDefault(at.name, at.body, at.decision),
      '1999 blank lines plus one changed line is 2000 drawn rows and opens',
    ).toBe(true);
  });
});

describe("a Bash call's edit diff", () => {
  const RECORD = {
    bashEditDiff: {
      files: [
        {
          filePath: 'src/a.ts',
          hunks: [
            {
              oldStart: 1,
              oldLines: 2,
              newStart: 1,
              newLines: 2,
              lines: [' keep', '-old', '+new'],
            },
          ],
        },
        {
          filePath: 'src/b.ts',
          created: true,
          hunks: [{ oldStart: 0, oldLines: 0, newStart: 1, newLines: 1, lines: ['+fresh'] }],
        },
      ],
      changedFiles: ['src/a.ts', 'src/b.ts'],
    },
  };

  it('attaches the parsed diff to a Bash leaf and opens the row by default', () => {
    const leaf = leafOf('t1', 'Bash', { command: 'formatter' }, answered('formatted'), RECORD);
    expect(leaf.bashDiff ?? null, 'the record parsed onto the leaf').not.toBeNull();
    expect(
      leaf.bashDiff?.files.map((file) => file.path),
      'the listed files',
    ).toEqual(['src/a.ts', 'src/b.ts']);
    expect(bashDiffFigure(leaf.bashDiff ?? null), 'the closed-row figure').toBe(
      '2 files \u{b7} +2 \u{2212}1',
    );
    expect(
      opensByDefault(leaf.name, leaf.body, leaf.decision, leaf.bashDiff ?? null),
      'a Bash diff opens like an edit diff',
    ).toBe(true);
    expect(leaf.body, 'the output stays the body').toEqual([{ kind: 'text', text: 'formatted' }]);
  });

  it('leaves the body empty when the output printed nothing and the diff is the body', () => {
    const leaf = leafOf(
      't1',
      'Bash',
      { command: 'true' },
      { type: 'tool_result', content: '' },
      RECORD,
    );
    expect(leaf.bashDiff ?? null, 'the diff parsed').not.toBeNull();
    expect(leaf.body, 'no synthetic no-result piece beside a diff').toEqual([]);
    expect(leaf.status, 'the call completed').toBe('completed');
    expect(
      opensByDefault(leaf.name, leaf.body, leaf.decision, leaf.bashDiff ?? null),
      'and the diff still opens by default',
    ).toBe(true);
  });

  it('keeps a Bash diff over the drawn-row bound closed by default', () => {
    const recordOf = (lines: string[]) => ({
      bashEditDiff: {
        files: [
          {
            filePath: 'src/huge.ts',
            hunks: [{ oldStart: 1, oldLines: 0, newStart: 1, newLines: lines.length, lines }],
          },
        ],
      },
    });
    const within = leafOf(
      't1',
      'Bash',
      { command: 'formatter' },
      answered('formatted'),
      recordOf(Array.from({ length: 1999 }, (_, n) => `+line ${n}`)),
    );
    expect(
      opensByDefault(within.name, within.body, within.decision, within.bashDiff ?? null),
      'a Bash diff within the bound opens',
    ).toBe(true);

    const over = leafOf(
      't2',
      'Bash',
      { command: 'formatter' },
      answered('formatted'),
      recordOf(Array.from({ length: 2000 }, (_, n) => `+line ${n}`)),
    );
    expect(over.bashDiff ?? null, 'precondition: the diff parsed').not.toBeNull();
    expect(
      opensByDefault(over.name, over.body, over.decision, over.bashDiff ?? null),
      'a Bash diff over the bound starts closed, and one click still opens it',
    ).toBe(false);

    // The unit is rows, not newlines, the same as an edit's diff: one line of
    // 441,094 characters wraps past the bound at any plausible column width
    // although the hunk holds a single line.
    const longLine = leafOf(
      't3',
      'Bash',
      { command: 'formatter' },
      answered('formatted'),
      recordOf([`+${'x'.repeat(441_094)}`]),
    );
    expect(longLine.bashDiff ?? null, 'precondition: the diff parsed').not.toBeNull();
    expect(
      opensByDefault(longLine.name, longLine.body, longLine.decision, longLine.bashDiff ?? null),
      'a Bash diff whose lines wrap past the bound stays closed',
    ).toBe(false);
  });

  it('bounds a Bash row whole drawn body, counting output rows with the diff rows', () => {
    const smallDiff = {
      bashEditDiff: {
        files: [
          {
            filePath: 'src/a.ts',
            hunks: [{ oldStart: 1, oldLines: 0, newStart: 1, newLines: 2, lines: ['+a', '+b'] }],
          },
        ],
      },
    };
    const output = (rows: number): string =>
      Array.from({ length: rows }, (_, n) => `out ${n}`).join('\n');

    const hugeOutput = leafOf(
      't1',
      'Bash',
      { command: 'formatter' },
      answered(output(2001)),
      smallDiff,
    );
    expect(hugeOutput.bashDiff ?? null, 'precondition: the diff parsed').not.toBeNull();
    expect(
      opensByDefault(
        hugeOutput.name,
        hugeOutput.body,
        hugeOutput.decision,
        hugeOutput.bashDiff ?? null,
      ),
      'a small diff beside a huge output is over the bound',
    ).toBe(false);

    const small = leafOf('t2', 'Bash', { command: 'formatter' }, answered('formatted'), smallDiff);
    expect(
      opensByDefault(small.name, small.body, small.decision, small.bashDiff ?? null),
      'a small output and a small diff open',
    ).toBe(true);

    const boundary = (diffRows: number) =>
      leafOf('t3', 'Bash', { command: 'formatter' }, answered('formatted'), {
        bashEditDiff: {
          files: [
            {
              filePath: 'src/b.ts',
              hunks: [
                {
                  oldStart: 1,
                  oldLines: 0,
                  newStart: 1,
                  newLines: diffRows,
                  lines: Array.from({ length: diffRows }, (_, n) => `+line ${n}`),
                },
              ],
            },
          ],
        },
      });
    const atBound = boundary(1999);
    expect(atBound.bashDiff ?? null, 'precondition: the diff parsed').not.toBeNull();
    expect(
      opensByDefault(atBound.name, atBound.body, atBound.decision, atBound.bashDiff ?? null),
      'one output row plus 1999 diff rows reaches the bound and opens',
    ).toBe(true);
    const pastBound = boundary(2000);
    expect(pastBound.bashDiff ?? null, 'precondition: the diff parsed').not.toBeNull();
    expect(
      opensByDefault(
        pastBound.name,
        pastBound.body,
        pastBound.decision,
        pastBound.bashDiff ?? null,
      ),
      'one output row plus 2000 diff rows passes the bound and stays closed',
    ).toBe(false);
  });

  it('counts a blank hunk line as one drawn row under the bound', () => {
    const recordOf = (lines: string[]) => ({
      bashEditDiff: {
        files: [
          {
            filePath: 'src/blank.ts',
            hunks: [{ oldStart: 1, oldLines: 0, newStart: 1, newLines: lines.length, lines }],
          },
        ],
      },
    });
    const bash = (lines: string[]) =>
      leafOf(
        't1',
        'Bash',
        { command: 'formatter' },
        { type: 'tool_result', content: '' },
        recordOf(lines),
      );
    const nonBlank = Array.from({ length: 2000 }, (_, n) => `+line ${n}`);

    const mixed = bash([...nonBlank, ' ']);
    expect(mixed.bashDiff ?? null, 'precondition: the diff parsed').not.toBeNull();
    expect(
      opensByDefault(mixed.name, mixed.body, mixed.decision, mixed.bashDiff ?? null),
      '2000 non-blank rows plus one blank row passes the bound',
    ).toBe(false);

    const blanksOver = bash(Array.from({ length: 2001 }, () => ' '));
    expect(blanksOver.bashDiff ?? null, 'precondition: the diff parsed').not.toBeNull();
    expect(
      opensByDefault(
        blanksOver.name,
        blanksOver.body,
        blanksOver.decision,
        blanksOver.bashDiff ?? null,
      ),
      '2001 blank hunk lines pass the bound',
    ).toBe(false);

    const blanksAt = bash(Array.from({ length: 2000 }, () => ' '));
    expect(blanksAt.bashDiff ?? null, 'precondition: the diff parsed').not.toBeNull();
    expect(
      opensByDefault(blanksAt.name, blanksAt.body, blanksAt.decision, blanksAt.bashDiff ?? null),
      '2000 blank hunk lines reach the bound and open',
    ).toBe(true);
  });

  it('does not count a skipped Bash diff files against the open bound', () => {
    const leaf = leafOf(
      't1',
      'Bash',
      { command: 'formatter' },
      { type: 'tool_result', content: '' },
      {
        bashEditDiff: {
          skipped: true,
          files: [
            {
              filePath: 'src/skipped.ts',
              hunks: [
                {
                  oldStart: 1,
                  oldLines: 0,
                  newStart: 1,
                  newLines: 2001,
                  lines: Array.from({ length: 2001 }, (_, n) => `+line ${n}`),
                },
              ],
            },
          ],
        },
      },
    );
    expect(leaf.bashDiff ?? null, 'precondition: the diff parsed').not.toBeNull();
    expect(
      opensByDefault(leaf.name, leaf.body, leaf.decision, leaf.bashDiff ?? null),
      'a skipped diff draws only a caption line, so it opens by default',
    ).toBe(true);
  });

  it('opens caption-only Bash diff records by default', () => {
    const cases = [
      { name: 'skipped only', record: { bashEditDiff: { skipped: true } } },
      { name: 'unavailable only', record: { bashEditDiff: { unavailable: true } } },
      { name: 'moreFiles only', record: { bashEditDiff: { files: [], moreFiles: 3 } } },
    ];
    for (const { name, record } of cases) {
      const leaf = leafOf('t1', 'Bash', { command: 'formatter' }, answered('formatted'), record);
      expect(leaf.bashDiff ?? null, `${name}: the diff parsed`).not.toBeNull();
      expect(
        opensByDefault(leaf.name, leaf.body, leaf.decision, leaf.bashDiff ?? null),
        `${name}: opens by default`,
      ).toBe(true);
    }
  });

  it('leaves a malformed record to the output and adds no diff', () => {
    const leaf = leafOf('t1', 'Bash', { command: 'echo ok' }, answered('ok'), {
      bashEditDiff: { files: 'not an array', moreFiles: 0 },
    });
    expect(leaf.bashDiff, 'a malformed record yields no diff').toBeNull();
    expect(leaf.body, 'the output still draws').toEqual([{ kind: 'text', text: 'ok' }]);

    const empty = leafOf(
      't2',
      'Bash',
      { command: 'echo ok' },
      { type: 'tool_result', content: '' },
      { bashEditDiff: { skipped: 'yes', unavailable: 1 } },
    );
    expect(empty.bashDiff, 'truthy flags that are not true yield no diff').toBeNull();
    expect(empty.body, 'the empty result still says so').toEqual([
      { kind: 'text', text: 'no result' },
    ]);
  });

  it('reads the edit diff only for a Bash call', () => {
    const leaf = leafOf('t1', 'Read', { file_path: 'src/a.ts' }, answered('file text'), RECORD);
    expect(leaf.bashDiff, 'another tool never reads bashEditDiff').toBeNull();
  });
});

describe('a systemone decision on its row', () => {
  const NOUL = JSON.stringify({
    model: 'jev-1.13.0',
    answer: { type: 'noul', noul: 0.93 },
    usage: { input_tokens: 392, output_tokens: 20 },
  });
  const asked = {
    state: 'a one-line import fix',
    instructions: 'Is this mechanical and reversible?\nAnd nothing else.',
  };

  it('names the row with the question alone, never the tool word', () => {
    const leaf = leafOf('t1', 'systemone__ask_noul', asked, answered(NOUL));
    expect(leaf.title, 'the question is the subject, and the row is cut to one line').toBe(
      'Is this mechanical and reversible?',
    );
    expect(leaf.decision !== null, 'and the result parses onto the row').toBe(true);
  });

  it('draws the word alone where the call carried no question', () => {
    const leaf = leafOf('t2', 'systemone__ask_choice', {}, answered(NOUL));
    expect(leaf.title).toBe('ask choice');
  });

  it('opens a decided row without being asked, and leaves a raw fallback closed', () => {
    const decided = leafOf('t1', 'systemone__ask_noul', asked, answered(NOUL));
    expect(
      opensByDefault(decided.name, decided.body, decided.decision),
      'a decided row opens like a small edit',
    ).toBe(true);

    const unreadable = leafOf(
      't2',
      'systemone__ask_noul',
      asked,
      answered('not the JSON this page reads'),
    );
    expect(unreadable.decision, 'an unreadable result is not dressed').toBeNull();
    expect(
      opensByDefault(unreadable.name, unreadable.body, unreadable.decision),
      'and stays closed like every other call',
    ).toBe(false);
  });
});

describe('a server-side call on its row', () => {
  it('carries the server, which the lane header used to say', () => {
    // #1733's read: the flatten deleted the lane whose label was the server
    // (the old `labelOf` named mcp rows by it), so a bare tool name left two
    // servers' calls drawn as the same word.
    const bare = leafOf('t1', 'mcp__other__list', {}, undefined);
    expect(bare.title, 'the server leads the title').toBe('other: list');

    const subject = leafOf('t1', 'mcp__other__fetch', { url: 'https://example.org' }, undefined);
    expect(subject.title, 'and rides a call named by its subject').toBe(
      'other: https://example.org',
    );
  });

  /** **A browser call says `browser`, not `playwright`.** The sessions drive
   *  the server's own browser; the driver's server name is plumbing, and the
   *  verb names the call where nothing else does. */
  it('names a browser call for what it drives, not the server that carried it', () => {
    const bare = leafOf('t1', 'mcp__playwright__browser_snapshot', {}, undefined);
    expect(bare.title, 'the verb names a call with no subject').toBe('browser: snapshot');

    const navigate = leafOf(
      't1',
      'mcp__playwright__browser_navigate',
      { url: 'https://example.org' },
      undefined,
    );
    expect(navigate.title, 'and the URL is the subject where there is one').toBe(
      'browser: https://example.org',
    );

    const bareSnapshot = leafOf('t1', 'browser_snapshot', {}, undefined);
    expect(bareSnapshot.title, "the bare name is forge's own and names the verb").toBe(
      'browser: snapshot',
    );

    const bareNavigate = leafOf('t1', 'browser_navigate', {}, undefined);
    expect(bareNavigate.title, 'with no URL the verb names the bare call').toBe(
      'browser: navigate',
    );

    const bareNavigateUrl = leafOf(
      't1',
      'browser_navigate',
      { url: 'https://example.org' },
      undefined,
    );
    expect(bareNavigateUrl.title, 'and the URL is the subject where there is one').toBe(
      'browser: https://example.org',
    );
  });
});

/**
 * How many times anything walked a string through its character iterator while
 * `fn` ran.
 *
 * The reader below reads each hunk line by its mark, and one way of writing it
 * walks the whole line: `const [mark, ...rest] = line` iterates the string into
 * one array entry and one string per character, which on the line this was
 * measured against - 439,612 characters - is some 440,000 allocations for that
 * one line. The fold re-reads every hunk of a turn on every frame the seat
 * emits, so the count is the assertion rather than an elapsed time. It sees the
 * iterator only: a `line.split('')` rewrite is the same allocation class and
 * would pass at 0.
 */
function stringSteps(fn: () => void): number {
  const native = String.prototype[Symbol.iterator];
  let steps = 0;
  String.prototype[Symbol.iterator] = function (this: string): StringIterator<string> {
    const held = native.call(this);
    const counting = {
      next: (): IteratorResult<string> => {
        steps += 1;
        return held.next();
      },
    };
    // The declared iterator type carries helper methods a spread never calls;
    // `next` is the whole of what the reader under test walks it with.
    return counting as unknown as StringIterator<string>;
  };
  try {
    fn();
  } finally {
    String.prototype[Symbol.iterator] = native;
  }
  return steps;
}

describe("the wire's own meta lines", () => {
  it('keeps the no-newline marker whole, and out of the count', () => {
    // The wire sends `\ No newline at end of file` as its own line - 46 of
    // them across 30 hunks in the transcripts scanned for the fix - and it is
    // meta text, not file content: peeling its first column drew the row as
    // if the file contained it, and advancing the counters on it numbered
    // every line after it one too high.
    const leaf = leafOf('t8', 'Edit', { file_path: '/x/a.rs' }, answered(NOTE), {
      structuredPatch: [
        {
          oldStart: 10,
          oldLines: 3,
          newStart: 10,
          newLines: 3,
          lines: [' one', '-two', '\\ No newline at end of file', ' three'],
        },
      ],
    });

    const [hunk] = leaf.body;
    if (hunk?.kind !== 'hunk') throw new Error('the row drew no hunk');
    expect(hunk.lines[2]?.text, 'the marker keeps its backslash').toBe(
      '\\ No newline at end of file',
    );
    expect(
      [hunk.lines[3]?.old, hunk.lines[3]?.new],
      'and the line after it keeps the numbers the wire counted',
    ).toEqual([12, 11]);
  });
});

describe('what one hunk line costs to read', () => {
  it('reads a line by its mark, with no character-iterator walk', () => {
    // Not hypothetical: two Edit results in the inbox-triage transcript carry
    // lines this size in their `structuredPatch` (439,612 characters), and
    // reading them that way was 23% of the client's busy time while the seat
    // streams (seat mirror, 2026-10-03).
    const long = 'x'.repeat(200_000);
    let body: CallBody[] = [];
    const steps = stringSteps(() => {
      const leaf = leafOf(
        't1',
        'Edit',
        { file_path: '/x/a.rs' },
        answered('The file /x/a.rs has been updated.'),
        {
          structuredPatch: [
            {
              oldStart: 1,
              oldLines: 3,
              newStart: 1,
              newLines: 3,
              lines: [`+${long}`, `-${long}`, ` ${long}`],
            },
          ],
        },
      );
      body = leaf.body;
    });

    expect(steps, 'a line is read with no character-iterator walk').toBe(0);
    const [hunk] = body;
    if (hunk?.kind !== 'hunk') throw new Error('the row drew no hunk');
    expect(
      hunk.lines.map((line) => [line.kind, line.text.length]),
      'each line read by its mark, its text whole',
    ).toEqual([
      ['add', long.length],
      ['del', long.length],
      ['ctx', long.length],
    ]);
    expect(hunk.lines[0]?.text, 'and a change loses its mark, which the row draws itself').toBe(
      long,
    );
  });

  /**
   * **An omitted record is named on the call's marks line** (#2374): the
   * served page caps a frame's structured record and leaves
   * `{omitted, bytes}` in its place, so the edit carries the size beside its
   * hunk count rather than reading as a change with no patch, and no body
   * piece is spent on the marker.
   */
  it('names an over-cap record on the marks line, not as a body', () => {
    const omitted = { omitted: true, bytes: 5_200_000 };
    const edit = leafOf(
      't1',
      'Edit',
      { file_path: 'a.rs', old_string: 'one', new_string: 'two' },
      answered('The file a.rs has been updated.'),
      omitted,
    );
    expect(edit.mutation?.omitted, 'the bytes reach the marks line').toBe(5_200_000);
    expect(
      edit.body.some((part) => part.kind === 'diff' || part.kind === 'hunk'),
      'the call input still draws its own two sides',
    ).toBe(true);
    expect(
      edit.body.some((part) => part.kind === 'text'),
      'and the marker is not a body piece of its own',
    ).toBe(false);

    // **A capped question has no patch to draw**, so its body is the omission
    // alone and the row opens on it.
    const question = leafOf(
      't2',
      'AskUserQuestion',
      { questions: [{ question: 'Which?', options: [{ label: 'A' }] }] },
      answered('User has answered your questions: Which?="A"'),
      omitted,
    );
    expect(question.body, 'the body carries the size').toContainEqual({
      kind: 'omitted',
      bytes: 5_200_000,
    });
    expect(question.title, 'and the row says the question it asked').toBe('Which?');
    expect(
      opensByDefault(question.name, question.body, question.decision),
      'opening on the omission',
    ).toBe(true);

    // **A Bash call reads its record for its edit diff**, so a capped record's
    // omission reaches its body after the output - the call has no marks line
    // of its own to carry the bytes.
    const bash = leafOf('t3', 'Bash', { command: 'ls' }, answered('ok'), omitted);
    expect(bash.mutation, 'a call that draws no diff carries no marks').toBeNull();
    expect(bash.body, 'the omission lands after the output').toEqual([
      { kind: 'text', text: 'ok' },
      { kind: 'omitted', bytes: 5_200_000 },
    ]);
    expect(opensByDefault(bash.name, bash.body, bash.decision), 'opening on the omission').toBe(
      true,
    );
  });

  /** The marker's figure reads in the unit the size belongs to. */
  it('scales the omitted size to the unit it belongs to', () => {
    expect(omittedText(500), 'under a kilobyte').toBe('omitted, 500 bytes');
    expect(omittedText(80_000), 'kilobytes').toBe('omitted, 78 KB');
    expect(omittedText(5_200_000), 'megabytes').toBe('omitted, 5.0 MB');
  });

  /** The question title branch belongs to the capped row alone (#2374). */
  it('titles only a capped question row by the question it asked', () => {
    const asked = { questions: [{ question: 'Which one?\nA second line' }] };
    const capped = leafOf('q1', 'AskUserQuestion', asked, undefined, {
      omitted: true,
      bytes: 10,
    });
    expect(capped.title, 'a capped question takes the first line of its question').toBe(
      'Which one?',
    );
    const whole = leafOf('q2', 'AskUserQuestion', asked, undefined, {
      answers: { 'Which one?': 'A' },
    });
    expect(whole.title, 'an ordinary question leaf keeps the title it had').toBe('AskUserQuestion');
    const unnamed = leafOf('q3', 'AskUserQuestion', { questions: [] }, undefined, {
      omitted: true,
      bytes: 10,
    });
    expect(unnamed.title, 'a capped question that named none keeps the tool name').toBe(
      'AskUserQuestion',
    );
  });

  /** Under the cap the record is untouched: the hunks still draw, no marker. */
  it('draws a record under the cap exactly as before', () => {
    const record = {
      structuredPatch: [
        { oldStart: 1, oldLines: 1, newStart: 1, newLines: 1, lines: ['-one', '+two'] },
      ],
    };
    const leaf = leafOf(
      't4',
      'Edit',
      { file_path: 'a.rs', old_string: 'one', new_string: 'two' },
      answered('The file a.rs has been updated.'),
      record,
    );
    expect(
      leaf.body.some((part) => part.kind === 'hunk'),
      'the patch draws',
    ).toBe(true);
    expect(leaf.mutation?.omitted, 'and nothing says omitted').toBeNull();
  });
});

describe('a call whose title depends on how far it got', () => {
  /**
   * **The leaf hands the title an outcome, not a boolean.** A held upload is
   * `uploading 'brief.pdf'` until it answers and `uploaded 'brief.pdf'` after;
   * a title built from a two-way `running | failed` split cannot say either
   * without lying about the other, and this is the wiring that carries the
   * third state.
   */
  it('tenses a Slack attachment by whether its result has landed', () => {
    const upload = { path: '/tmp/brief.pdf', conversation: 'C1' };
    const held = leafOf('t1', 'slack__attachment', upload, undefined);
    expect(held.title, 'the dock still holds it').toBe("uploading 'brief.pdf'");
    expect(held.forge?.chips, 'and the row says so').toEqual([
      { text: 'waiting for your approval', tone: 'warn' },
    ]);
    const sent = leafOf('t2', 'slack__attachment', upload, answered('uploaded'));
    expect(sent.title, 'only the answer makes it past tense').toBe("uploaded 'brief.pdf'");
    expect(sent.forge, 'and the raw answer is what its open holds').toBeNull();
    const fetching = leafOf('t3', 'slack__attachment', { file_id: 'F1', dir: 'docs/' }, undefined);
    expect(fetching.title, 'a fetch in flight is not downloaded yet').toBe(
      'downloading attachment F1',
    );
    expect(fetching.forge?.chips, 'a fetch is not held').toEqual([]);
  });
});

describe('a settled settings unset on its row', () => {
  /**
   * The settled result sentence carries the verb, so the leaf has to hand it
   * to the title; a title built from the key alone cannot tell a removed
   * account entry from a cleared leaf.
   */
  it('reads the verb from the settled result sentence', () => {
    const removed = leafOf(
      't1',
      'settings__unset',
      { key: 'accounts.Qwen.token' },
      {
        type: 'tool_result',
        content: [
          {
            type: 'text',
            text: 'the reader approved; `accounts.Qwen.token` was removed and takes effect live',
          },
        ],
      },
    );
    expect(removed.title).toBe('settings \u{b7} remove accounts.Qwen.token');
    const cleared = leafOf(
      't2',
      'settings__unset',
      { key: 'client.theme' },
      {
        type: 'tool_result',
        content: [
          {
            type: 'text',
            text: 'the reader approved; `client.theme` was cleared and takes effect live',
          },
        ],
      },
    );
    expect(cleared.title).toBe('settings \u{b7} clear client.theme');
  });
});

describe('a vault call once its ask resolves', () => {
  it('chips waiting while the ask is pending and running when none is', () => {
    const input = { id: 'cipher-bank' };
    const waiting = leafOf(
      't1',
      'vault__update',
      input,
      undefined,
      undefined,
      undefined,
      false,
      null,
      null,
      true,
    );
    expect(waiting.forge?.chips).toEqual([{ text: 'waiting for your approval', tone: 'warn' }]);
    const running = leafOf(
      't2',
      'vault__update',
      input,
      undefined,
      undefined,
      undefined,
      false,
      null,
      null,
      false,
    );
    expect(running.forge?.chips).toEqual([{ text: 'running', tone: 'info' }]);
  });
});

describe('a tool-search call on its row', () => {
  /** A result naming the tools whose definitions loaded. */
  const refs = (...names: string[]) => ({
    type: 'tool_result',
    content: names.map((tool_name) => ({ type: 'tool_reference', tool_name })),
  });

  it('names a select call by what loaded, in result order', () => {
    const leaf = leafOf(
      't1',
      'ToolSearch',
      { query: 'select:vault__get,vault__search', max_results: 5 },
      refs('vault__search', 'vault__get'),
    );
    expect(leaf.status).toBe('completed');
    expect(leaf.title, 'the row names what loaded, in result order').toBe(
      'loaded 2 tools \u{b7} vault search, get',
    );
    expect(leaf.body, 'the open body lists what loaded, in result order').toEqual([
      {
        kind: 'tools',
        query: 'select:vault__get,vault__search',
        loaded: [
          { short: 'vault search', wire: 'vault__search' },
          { short: 'vault get', wire: 'vault__get' },
        ],
        note: null,
      },
    ]);
  });

  it('names a singular loaded select on the row and lists it in the body', () => {
    const leaf = leafOf(
      't-singular-select',
      'ToolSearch',
      { query: 'select:vault__get' },
      refs('vault__get'),
    );
    expect(leaf.status).toBe('completed');
    expect(leaf.title).toBe('loaded 1 tool \u{b7} vault get');
    expect(leaf.body).toEqual([
      {
        kind: 'tools',
        query: 'select:vault__get',
        loaded: [{ short: 'vault get', wire: 'vault__get' }],
        note: null,
      },
    ]);
  });

  it('gives a running keyword search no suffix and nothing to open onto', () => {
    const pending = leafOf('t2', 'ToolSearch', { query: 'rust regex', max_results: 5 }, undefined);
    expect(pending.status).toBe('pending');
    expect(pending.title).toBe("tool search \u{b7} 'rust regex'");
    expect(pending.body).toEqual([]);

    const running = leafOf(
      't3',
      'ToolSearch',
      { query: 'rust regex', max_results: 5 },
      undefined,
      undefined,
      { status: 'in_progress', backgrounded: true, note: null },
    );
    expect(running.status, 'a backgrounded call stays in progress until its result lands').toBe(
      'in_progress',
    );
    expect(running.title, 'an in-progress keyword search carries no suffix either').toBe(
      "tool search \u{b7} 'rust regex'",
    );
    expect(running.body, 'a running call has nothing to open onto yet').toEqual([]);
  });

  it('counts a completed keyword search by the reference blocks it loaded', () => {
    const leaf = leafOf(
      't4',
      'ToolSearch',
      { query: 'busymail', max_results: 10 },
      refs('mcp__busymail__search', 'mcp__busymail__list_feed', 'mcp__busymail__open_older_mail'),
    );
    expect(leaf.title).toBe("tool search \u{b7} 'busymail' \u{b7} 3 matched");
    expect(leaf.body).toEqual([
      {
        kind: 'tools',
        query: 'busymail',
        loaded: [
          { short: 'busymail search', wire: 'mcp__busymail__search' },
          { short: 'busymail list_feed', wire: 'mcp__busymail__list_feed' },
          { short: 'busymail open_older_mail', wire: 'mcp__busymail__open_older_mail' },
        ],
        note: null,
      },
    ]);
  });

  it('draws the no-match sentence under the query line and says so on the row', () => {
    const leaf = leafOf(
      't5',
      'ToolSearch',
      { query: 'SendMessage' },
      answered('No matching deferred tools found'),
    );
    expect(leaf.title).toBe("tool search \u{b7} 'SendMessage' \u{b7} no match");
    expect(leaf.body).toEqual([
      {
        kind: 'tools',
        query: 'SendMessage',
        loaded: [],
        note: 'No matching deferred tools found',
      },
    ]);
  });

  it('gives a failed keyword search no suffix and keeps the error body', () => {
    const failed = leafOf(
      't6',
      'ToolSearch',
      { query: 'busymail' },
      {
        type: 'tool_result',
        content: '<tool_use_error>Tool search failed\nno search backend</tool_use_error>',
        is_error: true,
      },
    );
    expect(failed.status).toBe('failed');
    expect(failed.title, 'a failed call carries no match suffix').toBe(
      "tool search \u{b7} 'busymail'",
    );
    expect(failed.body, 'the error message and detail draw as every failure does').toEqual([
      { kind: 'error', message: 'Tool search failed', detail: 'no search backend' },
    ]);
  });

  it.each(['tool_search_tool_regex', 'tool_search_tool_bm25'])(
    'draws %s as a keyword tool-search row with its loaded tool',
    (name) => {
      const leaf = leafOf('t-wire', name, { query: 'busymail' }, refs('mcp__busymail__search'));
      expect(leaf.status).toBe('completed');
      expect(leaf.title).toBe("tool search \u{b7} 'busymail' \u{b7} 1 matched");
      expect(leaf.body).toEqual([
        {
          kind: 'tools',
          query: 'busymail',
          loaded: [{ short: 'busymail search', wire: 'mcp__busymail__search' }],
          note: null,
        },
      ]);
    },
  );

  it('keeps a killed call with a clean result free of the match suffix', () => {
    const killed = leafOf(
      't-killed',
      'ToolSearch',
      { query: 'busymail' },
      refs('mcp__busymail__search'),
      undefined,
      { status: 'killed', backgrounded: false, note: null },
    );
    expect(killed.status).toBe('killed');
    expect(killed.title, 'a killed call carries no match suffix').toBe(
      "tool search \u{b7} 'busymail'",
    );
    expect(killed.body, 'the loaded tools still draw in the open body').toEqual([
      {
        kind: 'tools',
        query: 'busymail',
        loaded: [{ short: 'busymail search', wire: 'mcp__busymail__search' }],
        note: null,
      },
    ]);
  });

  it('names a partial select load by the loaded tools and the asked total', () => {
    const leaf = leafOf(
      't7',
      'ToolSearch',
      { query: 'select:tasks__approve,tasks__list' },
      refs('tasks__list'),
    );
    expect(leaf.title, 'the row counts what loaded against what was asked').toBe(
      'loaded 1 of 2 tools \u{b7} tasks list',
    );
    expect(leaf.body).toEqual([
      {
        kind: 'tools',
        query: 'select:tasks__approve,tasks__list',
        loaded: [{ short: 'tasks list', wire: 'tasks__list' }],
        note: null,
      },
    ]);
  });

  const twoAsk = 'select:tasks__approve,tasks__list';
  const neutralTwo = 'select 2 tools \u{b7} tasks approve, list';

  it('names a pending select call by what it asked, claiming no load', () => {
    const leaf = leafOf('t-pending-select', 'ToolSearch', { query: twoAsk }, undefined);
    expect(leaf.status).toBe('pending');
    expect(leaf.title).toBe(neutralTwo);
  });

  it('names an in-progress select call by what it asked even when backgrounded', () => {
    const leaf = leafOf(
      't-progress-select',
      'ToolSearch',
      { query: twoAsk },
      undefined,
      undefined,
      {
        status: 'in_progress',
        backgrounded: true,
        note: null,
      },
    );
    expect(leaf.status).toBe('in_progress');
    expect(leaf.title).toBe(neutralTwo);
  });

  it('keeps a backgrounded completed tool-search call neutral on its launch ack', () => {
    const launchAck = answered('ToolSearch started in the background');
    const task = {
      status: 'completed' as const,
      backgrounded: true,
      note: { text: 'done', tone: null },
    };
    const select = leafOf(
      't-background-select',
      'ToolSearch',
      { query: twoAsk },
      launchAck,
      undefined,
      task,
    );
    expect(select.status).toBe('completed');
    expect(select.title, 'a backgrounded select keeps the neutral title').toBe(neutralTwo);

    const keyword = leafOf(
      't-background-keyword',
      'ToolSearch',
      { query: 'busymail' },
      launchAck,
      undefined,
      task,
    );
    expect(keyword.status).toBe('completed');
    expect(keyword.title, 'a backgrounded keyword search carries no match suffix').toBe(
      "tool search \u{b7} 'busymail'",
    );
  });

  it('names a failed select call by what it asked even when the result names refs', () => {
    const leaf = leafOf(
      't-failed-select',
      'ToolSearch',
      { query: twoAsk },
      {
        type: 'tool_result',
        content: [
          { type: 'tool_reference', tool_name: 'tasks__list' },
          { type: 'tool_reference', tool_name: 'tasks__approve' },
        ],
        is_error: true,
      },
    );
    expect(leaf.status).toBe('failed');
    expect(leaf.title).toBe(neutralTwo);
  });

  it('names a killed select call by what it asked and still lists the loaded tools', () => {
    const leaf = leafOf(
      't-killed-select',
      'ToolSearch',
      { query: twoAsk },
      refs('tasks__list'),
      undefined,
      { status: 'killed', backgrounded: false, note: null },
    );
    expect(leaf.status).toBe('killed');
    expect(leaf.title).toBe(neutralTwo);
    expect(leaf.body, 'the loaded tools still draw in the open body').toEqual([
      {
        kind: 'tools',
        query: twoAsk,
        loaded: [{ short: 'tasks list', wire: 'tasks__list' }],
        note: null,
      },
    ]);
  });

  it('names a denied select call by what it asked and keeps the refusal', () => {
    const denied = { mark: 'permission_denied', reason: 'denied by policy' };
    const leaf = leafOf(
      't-denied-select',
      'ToolSearch',
      { query: twoAsk },
      undefined,
      undefined,
      undefined,
      true,
      null,
      denied,
    );
    expect(leaf.status).toBe('failed');
    expect(leaf.title).toBe(neutralTwo);
    expect(leaf.denied, 'the refusal stays on the row').toEqual(denied);
    expect(leaf.body, 'the refusal reason is the body').toEqual([
      { kind: 'text', text: 'denied by policy' },
    ]);
  });

  it('names a denied select call neutrally beside a clean result and still lists the loaded tools', () => {
    const leaf = leafOf(
      't-denied-clean-select',
      'ToolSearch',
      { query: twoAsk },
      refs('tasks__list'),
      undefined,
      undefined,
      false,
      null,
      { mark: 'permission_denied', reason: 'denied by policy' },
    );
    expect(leaf.status).toBe('completed');
    expect(leaf.title).toBe(neutralTwo);
    expect(leaf.denied, 'the refusal stays on the row').toEqual({
      mark: 'permission_denied',
      reason: 'denied by policy',
    });
    expect(leaf.body, 'the refusal reason is drawn under the loaded tools').toEqual([
      {
        kind: 'tools',
        query: twoAsk,
        loaded: [{ short: 'tasks list', wire: 'tasks__list' }],
        note: null,
      },
      { kind: 'text', text: 'denied by policy' },
    ]);
  });

  it('keeps a denied tool search error body free of the refusal reason', () => {
    const leaf = leafOf(
      't-denied-error-select',
      'ToolSearch',
      { query: twoAsk },
      {
        type: 'tool_result',
        content: '<tool_use_error>Tool search failed\nno search backend</tool_use_error>',
        is_error: true,
      },
      undefined,
      undefined,
      true,
      null,
      { mark: 'permission_denied', reason: 'denied by policy' },
    );
    expect(leaf.status).toBe('failed');
    expect(leaf.title).toBe(neutralTwo);
    expect(leaf.body).toEqual([
      { kind: 'error', message: 'Tool search failed', detail: 'no search backend' },
    ]);
    expect(JSON.stringify(leaf.body), 'the refusal does not repeat under the error').not.toContain(
      'denied by policy',
    );
  });

  it('keeps a denied non-search mutation body free of the refusal reason when the result spoke', () => {
    const leaf = leafOf(
      't-denied-edit',
      'Edit',
      { file_path: '/x/a.rs', old_string: 'one', new_string: 'two' },
      answered('The file has been updated.'),
      undefined,
      undefined,
      false,
      null,
      { mark: 'permission_denied', reason: 'denied by policy' },
    );
    expect(
      leaf.body.map((part) => part.kind),
      'the diff alone, as before this cut',
    ).toEqual(['diff']);
    expect(JSON.stringify(leaf.body), 'no refusal reason rides under it').not.toContain(
      'denied by policy',
    );
  });

  it('keeps an empty-query tool search named ToolSearch with its loaded tools in the body', () => {
    const leaf = leafOf('t-empty-select', 'ToolSearch', {}, refs('tasks__list'));
    expect(leaf.status).toBe('completed');
    expect(leaf.title).toBe('ToolSearch');
    expect(leaf.body).toEqual([
      {
        kind: 'tools',
        query: '',
        loaded: [{ short: 'tasks list', wire: 'tasks__list' }],
        note: null,
      },
    ]);
  });

  it('keeps a denied keyword search neutral with no suffix and its reason under the loaded tools', () => {
    const leaf = leafOf(
      't-denied-keyword',
      'ToolSearch',
      { query: 'busymail' },
      refs('tasks__list'),
      undefined,
      undefined,
      false,
      null,
      { mark: 'permission_denied', reason: 'denied by policy' },
    );
    expect(leaf.status).toBe('completed');
    expect(leaf.title).toBe("tool search \u{b7} 'busymail'");
    expect(leaf.denied, 'the refusal stays on the row').toEqual({
      mark: 'permission_denied',
      reason: 'denied by policy',
    });
    expect(leaf.body).toEqual([
      {
        kind: 'tools',
        query: 'busymail',
        loaded: [{ short: 'tasks list', wire: 'tasks__list' }],
        note: null,
      },
      { kind: 'text', text: 'denied by policy' },
    ]);
  });

  const noneLoaded: { why: string; content: unknown; note: string | null }[] = [
    {
      why: 'a no-match string says so in the note',
      content: 'No matching deferred tools found',
      note: 'No matching deferred tools found',
    },
    {
      why: 'a plain string without references stays the note',
      content: 'Deferred tools loaded.',
      note: 'Deferred tools loaded.',
    },
    {
      why: 'an empty content array loads nothing and has no note',
      content: [],
      note: null,
    },
    {
      why: 'a text block without references stays the note',
      content: [{ type: 'text', text: 'Deferred tools loaded.' }],
      note: 'Deferred tools loaded.',
    },
  ];

  it.each(noneLoaded)(
    'reads a settled select that loaded nothing: $why',
    ({ why, content, note }) => {
      const leaf = leafOf(
        't-none-select',
        'ToolSearch',
        { query: twoAsk },
        {
          type: 'tool_result',
          content,
        },
      );
      expect(leaf.status, why).toBe('completed');
      expect(leaf.title, why).toBe('nothing loaded \u{b7} asked tasks approve, list');
      expect(leaf.body, why).toEqual([{ kind: 'tools', query: twoAsk, loaded: [], note }]);
    },
  );

  it('names a select that loaded more than it asked by the loaded tools', () => {
    const leaf = leafOf(
      't-more-select',
      'ToolSearch',
      { query: 'select:vault__get' },
      refs('vault__get', 'vault__search'),
    );
    expect(leaf.title).toBe('loaded 2 tools \u{b7} vault get, search');
    expect(leaf.body).toEqual([
      {
        kind: 'tools',
        query: 'select:vault__get',
        loaded: [
          { short: 'vault get', wire: 'vault__get' },
          { short: 'vault search', wire: 'vault__search' },
        ],
        note: null,
      },
    ]);
  });

  it('names a select call on the regex wire name the same way', () => {
    const leaf = leafOf(
      't-regex-select',
      'tool_search_tool_regex',
      { query: twoAsk },
      refs('tasks__list'),
    );
    expect(leaf.status).toBe('completed');
    expect(leaf.title).toBe('loaded 1 of 2 tools \u{b7} tasks list');
  });

  const longAsk =
    'select:vault__get,vault__search,vault__fill,tasks__list,tasks__get,tasks__update,tasks__approve';
  const longLoaded = ['vault__get', 'vault__search', 'tasks__list', 'tasks__get', 'tasks__update'];

  it('counts buckets for a long select that loaded some of what it asked', () => {
    const leaf = leafOf('t-long-partial', 'ToolSearch', { query: longAsk }, refs(...longLoaded));
    expect(leaf.title).toBe('loaded 5 of 7 tools \u{b7} vault 2, tasks 3');
  });

  it('names a pending long select by the asked buckets', () => {
    const leaf = leafOf('t-long-pending', 'ToolSearch', { query: longAsk }, undefined);
    expect(leaf.status).toBe('pending');
    expect(leaf.title).toBe('select 7 tools \u{b7} vault 3, tasks 4');
  });

  it('reads loaded tools from content first, then the record, content winning when both exist', () => {
    const contentOnly = leafOf('t8', 'ToolSearch', { query: 'tasks' }, refs('tasks__list'));
    expect(contentOnly.title).toBe("tool search \u{b7} 'tasks' \u{b7} 1 matched");
    expect(contentOnly.body).toEqual([
      {
        kind: 'tools',
        query: 'tasks',
        loaded: [{ short: 'tasks list', wire: 'tasks__list' }],
        note: null,
      },
    ]);

    const recordOnly = leafOf(
      't9',
      'ToolSearch',
      { query: 'vault' },
      answered('Deferred tools loaded.'),
      { matches: ['vault__get', 'vault__search'] },
    );
    expect(
      recordOnly.title,
      'the record names the matches when content carries no references',
    ).toBe("tool search \u{b7} 'vault' \u{b7} 2 matched");
    expect(recordOnly.body).toEqual([
      {
        kind: 'tools',
        query: 'vault',
        loaded: [
          { short: 'vault get', wire: 'vault__get' },
          { short: 'vault search', wire: 'vault__search' },
        ],
        note: 'Deferred tools loaded.',
      },
    ]);

    const both = leafOf('t10', 'ToolSearch', { query: 'tasks' }, refs('tasks__list'), {
      matches: ['vault__get', 'vault__search'],
    });
    expect(both.title, 'content wins when both content and record name tools').toBe(
      "tool search \u{b7} 'tasks' \u{b7} 1 matched",
    );
    expect(both.body).toEqual([
      {
        kind: 'tools',
        query: 'tasks',
        loaded: [{ short: 'tasks list', wire: 'tasks__list' }],
        note: null,
      },
    ]);
  });

  it('reads a settled select over object-shaped content by its matches and keeps the other keys', () => {
    const leaf = leafOf(
      't-object-select',
      'ToolSearch',
      { query: 'select:tasks__approve,tasks__list' },
      {
        type: 'tool_result',
        content: { matches: ['tasks__list'], total: 1 },
      },
    );
    expect(leaf.status).toBe('completed');
    expect(leaf.title).toBe('loaded 1 of 2 tools \u{b7} tasks list');
    expect(leaf.body).toEqual([
      {
        kind: 'tools',
        query: 'select:tasks__approve,tasks__list',
        loaded: [{ short: 'tasks list', wire: 'tasks__list' }],
        note: '{"total":1}',
      },
    ]);
  });

  it('counts a settled keyword search over object-shaped content by its matches', () => {
    const leaf = leafOf(
      't-object-keyword',
      'ToolSearch',
      { query: 'tasks' },
      {
        type: 'tool_result',
        content: { matches: ['tasks__list'] },
      },
    );
    expect(leaf.status).toBe('completed');
    expect(leaf.title).toBe("tool search \u{b7} 'tasks' \u{b7} 1 matched");
    expect(leaf.body).toEqual([
      {
        kind: 'tools',
        query: 'tasks',
        loaded: [{ short: 'tasks list', wire: 'tasks__list' }],
        note: null,
      },
    ]);
  });

  it('reads a capped or non-object record as carrying no matches', () => {
    const capped = leafOf(
      't11',
      'ToolSearch',
      { query: 'SendMessage' },
      answered('No matching deferred tools found'),
      { omitted: true, bytes: 5_200_000 },
    );
    expect(capped.title).toBe("tool search \u{b7} 'SendMessage' \u{b7} no match");
    expect(capped.body).toEqual([
      {
        kind: 'tools',
        query: 'SendMessage',
        loaded: [],
        note: 'No matching deferred tools found',
      },
    ]);

    const nonObject = leafOf(
      't12',
      'ToolSearch',
      { query: 'SendMessage' },
      answered('No matching deferred tools found'),
      'capped',
    );
    expect(nonObject.title, 'an unreadable record leaves the content to answer').toBe(
      "tool search \u{b7} 'SendMessage' \u{b7} no match",
    );
    expect(nonObject.body).toEqual([
      {
        kind: 'tools',
        query: 'SendMessage',
        loaded: [],
        note: 'No matching deferred tools found',
      },
    ]);
  });

  it('keeps an unknown result block in the open body as its JSON', () => {
    const leaf = leafOf(
      't13',
      'ToolSearch',
      { query: 'tasks' },
      {
        type: 'tool_result',
        content: [
          { type: 'tool_reference', tool_name: 'tasks__list' },
          { type: 'mystery', value: 1 },
        ],
      },
    );
    expect(leaf.title).toBe("tool search \u{b7} 'tasks' \u{b7} 1 matched");
    expect(leaf.body).toEqual([
      {
        kind: 'tools',
        query: 'tasks',
        loaded: [{ short: 'tasks list', wire: 'tasks__list' }],
        note: '{"type":"mystery","value":1}',
      },
    ]);
  });

  it('keeps an image block in the open body beside the loaded tools', () => {
    const leaf = leafOf(
      't15',
      'ToolSearch',
      { query: 'select:vault__get' },
      {
        type: 'tool_result',
        content: [
          { type: 'tool_reference', tool_name: 'vault__get' },
          {
            type: 'image',
            source: { media_type: 'image/png', url: 'https://example.org/a.png' },
          },
        ],
      },
    );
    expect(leaf.body, 'an image with no inline data still reaches the open body').toEqual([
      {
        kind: 'tools',
        query: 'select:vault__get',
        loaded: [{ short: 'vault get', wire: 'vault__get' }],
        note: null,
      },
      { kind: 'image', mime: 'image/png', uri: 'https://example.org/a.png' },
    ]);
  });

  it('draws an empty tool-search result as the query with no tools, never no result', () => {
    const leaf = leafOf(
      't14',
      'ToolSearch',
      { query: 'SendMessage' },
      { type: 'tool_result', content: [] },
    );
    expect(leaf.title).toBe("tool search \u{b7} 'SendMessage' \u{b7} no match");
    expect(leaf.body).toEqual([{ kind: 'tools', query: 'SendMessage', loaded: [], note: null }]);
    expect(
      JSON.stringify(leaf.body),
      'the open body is never the no-result fallback',
    ).not.toContain('no result');
  });
});

describe('a legacy mcp__forge__ call on replay', () => {
  it('titles a forge call by its own logic, never with a forge server prefix', () => {
    const slack = leafOf('t1', 'mcp__forge__slack__list', {}, undefined);
    expect(slack.title, 'the legacy forge name still draws its family noun').toBe('conversations');
    expect(slack.row, 'and keeps its forge row').toEqual({ kind: 'forge', family: 'slack' });

    // A forge name outside the card families reaches titleOf with no server
    // prefix: `forge: ...` was never a reader word and is not owed on replay.
    const other = leafOf('t2', 'mcp__forge__systemone__something_else', {}, undefined);
    expect(other.title, 'no forge server prefix').toBe('systemone__something_else');
    expect(other.title, 'never forge:').not.toContain('forge:');

    const bare = leafOf('t3', 'systemone__something_else', {}, undefined);
    expect(bare.title, 'the bare spelling matches').toBe('systemone__something_else');
  });
});
