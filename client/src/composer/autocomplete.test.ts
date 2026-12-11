import { describe, expect, it } from 'vitest';

import { offer, type Sources } from './autocomplete';
import type { FileEntry } from './wire';

/** A file index with the shapes the ranking turns on: a basename, a path, a depth. */
function file(relPath: string): FileEntry {
  const basename = relPath.split('/').pop() ?? relPath;
  return {
    relPath,
    relPathLower: relPath.toLowerCase(),
    basenameLower: basename.toLowerCase(),
    depth: relPath.split('/').length - 1,
  };
}

/**
 * The lists, as a pull rather than a value: the caller reads them only for the
 * list it is opening, so a draft that opens nothing never builds the index.
 */
const sources = (): Sources => ({
  forgeCommands: [
    { name: '/compact', description: 'Compact session context' },
    { name: '/model', description: 'Show / set session model' },
    { name: '/memory', description: 'Edit project memory' },
  ],
  advertised: [
    { name: '/clear', description: 'Clear chat history' },
    // A name in both lists is forge's: drawing the CLI's copy beside it would
    // offer one command twice.
    { name: '/compact', description: "the CLI's own words for it" },
  ],
  files: [
    file('src/home.rs'),
    file('src/forge.rs'),
    file('crates/forge-web/src/home.rs'),
    file('docs/home-notes.md'),
    file('src/tap.rs'),
    // A name with a space in it, which is the only shape where a scan that
    // skips a trailing space becomes visible: its query would match here
    // where the closed-token rule must open nothing.
    file('docs/space here.md'),
  ],
  agents: [
    { name: 'cli-version', description: 'settled 3m' },
    { name: 'cli-audit', description: 'never run' },
  ],
  // Newest first, which is the order the core sends and the order the list
  // keeps. `7f3` sits in the NEWEST row's summary, mid-id in a newer row than
  // the prefix match, and at the front of the oldest id - so one query
  // separates all three tiers from a merely recent list.
  sessions: [
    { id: '9e8d7c6b-5a49-4382-9170-6f5e4d3c2b1a', summary: 'the 7f3 fold audit' },
    { id: 'c40d18aa-2b3c-4d5e-9f01-b2c3d4e5f607', summary: 'fix auth timeout' },
    { id: '1b2c3d4e-5f60-4718-9a2b-c3d4e5f60718', summary: 'auth retry after timeout' },
    { id: 'a7f3c2b1-9d4e-4f60-8a2b-5c6d7e8f9012', summary: 'mid-id mention' },
    { id: '7f3a92e0-1c2b-4d3e-8f90-a1b2c3d4e5f6', summary: 'resume picker' },
    // Capitalised, so a query typed in lower case proves the fold rather than
    // the fixture happening to match.
    { id: '5d6e7f80-9a1b-4c2d-8e3f-4a5b6c7d8e9f', summary: 'Weekly Review Sweep' },
  ],
});

/**
 * Five triggers, one popover shape.
 *
 * The trigger rules are ported from the view this client replaced: a slash
 * command is the WHOLE draft while it is being typed, which is what keeps a
 * slash inside a sentence a path rather than a command, and the `:` counts
 * only at the start of the text or after whitespace, so a URL never opens a
 * picker.
 */
describe('which list a draft opens', () => {
  it('opens on the trigger it ends in, and on nothing that only looks like one', () => {
    expect(offer('/m', sources)?.kind).toBe('command');
    expect(
      offer('ship it /m', sources),
      'a command is the whole draft while it is typed',
    ).toBeNull();
    expect(offer('look at @home', sources)?.kind).toBe('file');
    expect(offer('ask &cli', sources)?.kind).toBe('agent');
    expect(offer('nice :sm', sources)?.kind).toBe('emoji');

    expect(offer('see http://example.com', sources), 'a URL opens nothing').toBeNull();
    expect(offer('note:todo', sources), 'a colon mid-word opens nothing').toBeNull();
    expect(offer('Foo::bar', sources), 'and neither does a second colon').toBeNull();
    expect(offer('note :t', sources), 'one character selects nothing').toBeNull();
    expect(offer('look at @', sources), 'a bare trigger has nothing to match on').toBeNull();
  });

  it('reads the token the draft ENDS in, so a closed token opens nothing', () => {
    // The end anchor is the whole of it: a draft ending in whitespace has no
    // final token. The scan behind this reads backwards, where the
    // regex it replaced went quadratic the moment a long token was followed
    // by a space - and it must keep answering the same.
    expect(offer('/m ', sources), 'a space did not close the command').toBeNull();
    expect(offer('@home\n', sources), 'a newline did not close the file picker').toBeNull();
    expect(
      offer('@space ', sources),
      'a trailing space stayed in the query and matched a name it must not',
    ).toBeNull();
    expect(offer('ask &cli', sources)?.kind, 'the ordinary tail still opens').toBe('agent');
  });

  it('names what the row writes, which is the value the draft takes', () => {
    expect(
      offer('/m', sources)?.rows.map((row) => row.insert),
      'the rows carry the names as they are typed, which is what a pick writes',
    ).toEqual(['/memory', '/model', '/compact']);
    expect(offer('@tap', sources)?.rows[0]?.insert).toBe('@src/tap.rs');
    expect(offer('&cli', sources)?.rows[0]?.insert).toBe('&cli-version');
    expect(offer(':sm', sources)?.rows[0]?.insert).toBe('\u{1F604}');
  });
});

/**
 * The two sources the `/` list draws from, which is the one list with more
 * than one. The view this client replaced separated them with a group heading
 * and ordered forge's first; a query that matches both keeps forge's in front
 * wherever the two matched equally well, and the heading goes with the filter -
 * a header over a list that has collapsed to one source reads as a list that
 * lost the other.
 */
describe("forge's commands and the CLI's", () => {
  it("leads with forge's own wherever two rows matched equally well", () => {
    expect(
      offer('/c', sources)?.rows.map((row) => row.insert),
      "the CLI's own name match leads a forge row that only matched its description",
    ).toEqual(['/compact', '/clear', '/memory']);
    expect(
      offer('/', sources)?.rows.map((row) => row.insert),
      "and a bare trigger is forge's whole group before the CLI's, which is the list the maintainer presses / on",
    ).toEqual(['/compact', '/memory', '/model', '/clear']);
  });

  it('heads each source while the list is whole, and neither once a query narrows it', () => {
    expect(
      offer('/', sources)?.rows.map((row) => row.group),
      'the heading sits on the first row of its group, and each group carries one',
    ).toEqual(['forge', null, null, 'cli']);
    expect(
      offer('/m', sources)?.rows.map((row) => row.group),
      'the terminal drops the dividers with the filter, and so does this',
    ).toEqual([null, null, null]);
  });
});

/**
 * `/resume`'s argument: the sessions the seat can jump back to.
 *
 * The list is the one trigger whose value is a word rather than a glyph or a
 * path, so its rule is the command's own: `/resume` is a command until the
 * space, and the argument after it is a closed token - a second word is the
 * misuse forge answers with its usage line, never a query a pick could fix.
 */
describe('the sessions a /resume argument offers', () => {
  it('opens after the space, whole and with a partial, and only as a whole argument', () => {
    expect(offer('/resume ', sources)?.kind, 'the space is the argument').toBe('resume');
    expect(offer('/resume 7f', sources)?.kind, 'and a partial narrows it').toBe('resume');
    const named = (): Sources => ({
      ...sources(),
      forgeCommands: [{ name: '/resume', description: 'Resume a session by ID' }],
    });
    expect(offer('/resume', named)?.kind, 'a bare name is still the command list').toBe('command');
    expect(
      offer('/resume 7f3 fold', sources),
      'two words is the misuse forge answers, so a pick must not compose it - and the words ' +
        'are ones a summary carries, which is what a rule that only matched them would open',
    ).toBeNull();
    expect(offer('hello /resume 7f', sources), 'not at the start of the draft').toBeNull();
    expect(
      offer('/resumes', sources),
      'and not a name that merely starts the same: its tail would match as a query',
    ).toBeNull();
  });

  it('writes the id alone, so the send is the ordinary /resume <id>', () => {
    const held = offer('/resume 7f', sources);
    expect(held?.rows[0]?.insert, 'the row is the value, not the command').toBe(
      '7f3a92e0-1c2b-4d3e-8f90-a1b2c3d4e5f6',
    );
    expect(held?.from, 'the pick replaces the partial it was typed as').toBe('/resume '.length);
    expect(
      `${'/resume 7f'.slice(0, held?.from ?? 0)}${held?.rows[0]?.insert} `,
      'which is what a pick leaves in the box',
    ).toBe('/resume 7f3a92e0-1c2b-4d3e-8f90-a1b2c3d4e5f6 ');
  });

  it('shows the id with the transcript summary beside it, newest first', () => {
    expect(
      offer('/resume ', sources)?.rows.map((row) => [row.text, row.detail]),
      'each row is the id with the summary that names it, in the order the core sent',
    ).toEqual([
      ['9e8d7c6b-5a49-4382-9170-6f5e4d3c2b1a', 'the 7f3 fold audit'],
      ['c40d18aa-2b3c-4d5e-9f01-b2c3d4e5f607', 'fix auth timeout'],
      ['1b2c3d4e-5f60-4718-9a2b-c3d4e5f60718', 'auth retry after timeout'],
      ['a7f3c2b1-9d4e-4f60-8a2b-5c6d7e8f9012', 'mid-id mention'],
      ['7f3a92e0-1c2b-4d3e-8f90-a1b2c3d4e5f6', 'resume picker'],
      ['5d6e7f80-9a1b-4c2d-8e3f-4a5b6c7d8e9f', 'Weekly Review Sweep'],
    ]);
  });

  it('ranks an id prefix, then an id anywhere, then the summary, keeping recency within each', () => {
    expect(
      offer('/resume 7f3', sources)?.rows.map((row) => row.detail),
      'the oldest row leads because its id STARTS with the query; the mid-id match is newer ' +
        'but still ranks below it; the newest row only says the words - so a list that merely ' +
        'kept the core order would read back to front',
    ).toEqual(['resume picker', 'mid-id mention', 'the 7f3 fold audit']);
    expect(
      offer('/resume timeout', sources)?.rows.map((row) => row.detail),
      'and an equal match never reorders: the newer stays above the older',
    ).toEqual(['fix auth timeout', 'auth retry after timeout']);
  });

  it('folds case both ways: a lower-case query finds a capitalised title, and the reverse', () => {
    expect(
      offer('/resume weekly', sources)?.rows.map((row) => row.detail),
      'a typed lower-case word matches the summary that is capitalised',
    ).toEqual(['Weekly Review Sweep']);
    expect(
      offer('/resume WEEEKLY', sources),
      'an upper-case query that matches nothing opens nothing',
    ).toBeNull();
    expect(
      offer('/resume 7F3', sources)?.rows[0]?.detail,
      'and an upper-case query matches the lower-case id it starts',
    ).toBe('resume picker');
  });

  it('opens nothing for a seat with no sessions to offer', () => {
    expect(offer('/resume ', (): Sources => ({ ...sources(), sessions: [] }))).toBeNull();
  });
});

describe('what a list is ranked and grouped by', () => {
  it('ranks a file by where the match is, then by how deep it sits, then by path', () => {
    expect(
      offer('@for', sources)?.rows.map((row) => row.text),
      'a basename match leads a path match',
    ).toEqual(['src/forge.rs', 'crates/forge-web/src/home.rs']);

    expect(
      offer('@home', sources)?.rows.map((row) => row.text),
      'and the basename matches break by depth, then alphabetically',
    ).toEqual(['docs/home-notes.md', 'src/home.rs', 'crates/forge-web/src/home.rs']);
  });

  it('ranks the emoji exact, then prefix, then substring, ties alphabetical', () => {
    expect(offer(':check', sources)?.rows[0]?.insert).toBe('\u{2714}');
    // `alarm_clock` contains `cl` and sorts first in the table, so a version
    // that handed back the table's own order would lead with it.
    expect(offer(':cl', sources)?.rows[0]?.insert, 'the prefix match leads').toBe('\u{1F44F}');
  });

  it('offers every match, so the header count is exactly what the offer holds', () => {
    const many = (): Sources => ({
      ...sources(),
      files: [...Array(300).keys()].map((n) => file(`src/home${n}.rs`)),
    });
    const held = offer('@home', many);
    expect(
      held?.rows.length,
      'every match is a row of the offer; a window bounds what is drawn, not what exists',
    ).toBe(300);
  });

  it('reaches a command the alphabet puts last, which a bare slash must surface', () => {
    // The live shape this reproduces: 289 offered rows with /visualize at
    // index 285 (285 advertised + forge's 8 own - 4 shadowed), where a 200-row
    // cut dropped it for a bare "/". The fixture holds 285 synthetic commands
    // plus /visualize, so the row sits at the same index 285 in 286 rows.
    // Rows are ranked on the name without its slash, so every command matches
    // a bare trigger equally well and the alphabet settles the order.
    const crowded = (): Sources => ({
      ...sources(),
      forgeCommands: [],
      advertised: [
        ...Array.from({ length: 285 }, (_, n) => ({
          name: `/aaa-${String(n).padStart(3, '0')}`,
          description: '',
        })),
        { name: '/visualize', description: 'a self-contained visual explainer' },
      ],
    });
    const held = offer('/', crowded);
    expect(held?.rows.length, 'the offer holds every match').toBe(286);
    expect(held?.rows.at(-1)?.insert, 'the last-ranked command is a row like any other').toBe(
      '/visualize',
    );
  });
});
