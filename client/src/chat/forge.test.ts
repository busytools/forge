import { readFileSync } from 'node:fs';

import { describe, expect, it } from 'vitest';

import { forgeCardOf, forgeRowTitle, type ForgeCard } from './forge';

/** A tool result as the wire delivers one: text parts, and whether it failed. */
function result(text: string, is_error = false, trailing: string[] = []) {
  return {
    content: [{ type: 'text', text }, ...trailing.map((line) => ({ type: 'text', text: line }))],
    is_error,
  };
}

/** A task record as the tools echo one. */
const RECORD = {
  id: 't-1',
  project: 'forge',
  subject: 'Wire the review notice into the chat',
  status: 'in_progress',
  owner: 'orchestrator',
  estimate: '2h',
  created_at: '2026-10-06T00:12:00Z',
  updated_at: '2026-10-06T09:30:00Z',
};

/** A cron entry as the tools echo one. */
const ENTRY = {
  id: 'c1',
  project: 'forge',
  schedule: { recurring: '0 9 * * *' },
  prompt: 'Summarise overnight CI and open PRs',
  next_fire: '2030-01-01T09:00:00Z',
  description: 'Morning summary',
};

/** A gotify subscription as the tools answer one. */
const SUB = {
  id: '8f1c2d3e-0000-0000-0000-000000000000',
  applications: ['Backups', 'Alerts'],
  min_priority: 5,
  names_resolve: true,
};

/** The kv pairs across every piece a card's body holds. */
function pairsOf(card: ForgeCard | null): unknown[][] {
  return (card?.pieces ?? []).flatMap((piece) =>
    piece.kind === 'kv' ? piece.pairs.map((pair) => [...pair]) : [],
  );
}

/** The items of a card's first list piece, or an empty list. */
function itemsOf(card: ForgeCard | null) {
  const list = (card?.pieces ?? []).find((piece) => piece.kind === 'list');
  return list?.kind === 'list' ? list.items : [];
}

/** The blocks of a card's first comments piece, or an empty list. */
function commentsOf(card: ForgeCard | null) {
  const block = (card?.pieces ?? []).find((piece) => piece.kind === 'comments');
  return block?.kind === 'comments' ? block.items : [];
}

describe('a forge call with no card of its own', () => {
  it('is titled by the subject its input named, else by the family own noun', () => {
    expect(
      forgeRowTitle('mcp__forge__slack__list', {}, 'failed'),
      'a read with no input to name a subject by',
    ).toBe('conversations');
    expect(
      forgeRowTitle('mcp__forge__tasks__create', { subject: 'Sweep the worktrees' }, 'failed'),
      'a create names what it was making',
    ).toBe('Sweep the worktrees');
    expect(
      forgeRowTitle('mcp__forge__agents__spawn', { label: 'reviewer' }, 'failed'),
      'a failed spawn uses the success wording, under a tail that says it failed',
    ).toBe("spawned thread 'reviewer'");
    expect(
      forgeRowTitle('mcp__forge__agents__spawn', { label: 'reviewer' }, 'pending'),
      'while a spawn still out reads in flight',
    ).toBe('spawning reviewer');
    expect(forgeRowTitle('mcp__forge__slack__post', { conversation: 'C1' }, 'failed')).toBe(
      'posted to C1',
    );
    expect(forgeRowTitle('mcp__forge__slack__search', { query: 'smoke test' }, 'failed')).toBe(
      'search \u{b7} smoke test',
    );
    expect(
      forgeRowTitle('mcp__forge__vault__create', { type: 'login', name: 'bank' }, 'failed'),
      'a failed vault write reads in the success wording, under the failed tail',
    ).toBe("created login 'bank'");
    expect(forgeRowTitle('Bash', {}, 'failed'), 'and no other call is titled here').toBeNull();
  });
});

describe('the settings row says what the call read or wrote', () => {
  it('names the verb and the key, and counts a batch past two', () => {
    expect(forgeRowTitle('mcp__forge__settings__get', { key: 'gotify.url' }, 'settled')).toBe(
      'settings \u{b7} read gotify.url',
    );
    expect(forgeRowTitle('mcp__forge__settings__index', {}, 'settled')).toBe(
      'settings \u{b7} read the catalogue',
    );
    expect(
      forgeRowTitle(
        'mcp__forge__settings__set',
        { edits: [{ key: 'gotify.url', value: 'https://push' }] },
        'settled',
      ),
      'one key is named',
    ).toBe('settings \u{b7} write gotify.url');
    expect(
      forgeRowTitle(
        'mcp__forge__settings__set',
        {
          edits: [
            { key: 'gotify.url', value: 'https://push' },
            { key: 'client.theme', value: 'dark' },
          ],
        },
        'settled',
      ),
      'two keys are both named',
    ).toBe('settings \u{b7} write gotify.url, client.theme');
    expect(
      forgeRowTitle(
        'mcp__forge__settings__set',
        {
          edits: [
            { key: 'a', value: 1 },
            { key: 'b', value: 2 },
            { key: 'c', value: 3 },
          ],
        },
        'settled',
      ),
      'past two the count carries the batch instead of a list nobody can scan',
    ).toBe('settings \u{b7} write 3 keys');
    expect(
      forgeRowTitle('mcp__forge__settings__unset', { key: 'client.theme' }, 'settled'),
      'a clear is a write, and the key is its subject',
    ).toBe('settings \u{b7} clear client.theme');
    expect(
      forgeRowTitle('mcp__forge__settings__unset', { key: 'accounts.Qwen4-Local' }, 'settled'),
      'an unset of a whole account entry reads as a removal',
    ).toBe('settings \u{b7} remove accounts.Qwen4-Local');
    expect(
      forgeRowTitle(
        'mcp__forge__settings__unset',
        { key: 'accounts.Qwen4-Local.token' },
        'settled',
      ),
      'a dotted account path with no result stays neutral',
    ).toBe('settings \u{b7} unset accounts.Qwen4-Local.token');
    expect(
      forgeRowTitle(
        'mcp__forge__settings__unset',
        { key: 'accounts.Qwen4.model_slugs.qwen4' },
        'settled',
      ),
      'a dotted model_slugs path with no result stays neutral',
    ).toBe('settings \u{b7} unset accounts.Qwen4.model_slugs.qwen4');
    expect(
      forgeRowTitle('mcp__forge__settings__unset', { key: 'accounts.Qwen4.env.FOO' }, 'settled'),
      'a dotted env path with no result stays neutral',
    ).toBe('settings \u{b7} unset accounts.Qwen4.env.FOO');
    expect(
      forgeRowTitle('mcp__forge__settings__unset', { key: 'accounts.Qwen4-Local.env' }, 'settled'),
      'a dotted bare sub-table path with no result stays neutral',
    ).toBe('settings \u{b7} unset accounts.Qwen4-Local.env');
    expect(
      forgeRowTitle(
        'mcp__forge__settings__unset',
        { key: 'accounts.Qwen4-Local.extra' },
        'settled',
      ),
      'a dotted path whose last segment is no leaf word stays neutral without a result',
    ).toBe('settings \u{b7} unset accounts.Qwen4-Local.extra');
    expect(
      forgeRowTitle('mcp__forge__settings__unset', { key: 'accounts.Qwen.token' }, 'settled'),
      'a dotted leaf-shaped path with no result text stays neutral',
    ).toBe('settings \u{b7} unset accounts.Qwen.token');
    expect(
      forgeRowTitle(
        'mcp__forge__settings__unset',
        { key: 'accounts.Qwen.token' },
        'settled',
        true,
        'the reader approved; `accounts.Qwen.token` was removed and takes effect live',
      ),
      'a settled answer saying it was removed wins over the key shape',
    ).toBe('settings \u{b7} remove accounts.Qwen.token');
    expect(
      forgeRowTitle(
        'mcp__forge__settings__unset',
        { key: 'accounts.Qwen4-Local.token' },
        'settled',
        true,
        'the reader approved; `accounts.Qwen4-Local.token` was cleared and takes effect live',
      ),
      'a settled answer saying it was cleared names the clear',
    ).toBe('settings \u{b7} clear accounts.Qwen4-Local.token');
    expect(
      forgeRowTitle(
        'mcp__forge__settings__unset',
        { key: 'accounts.Qwen4.env.FOO' },
        'settled',
        true,
        'the reader approved; `accounts.Qwen4.env.FOO` was cleared and takes effect live',
      ),
      'a settled env path cleared by the result reads as a clear',
    ).toBe('settings \u{b7} clear accounts.Qwen4.env.FOO');
    expect(
      forgeRowTitle('mcp__forge__settings__unset', { key: 'accounts.Qwen4.env' }, 'pending'),
      'a pending dotted env unset stays neutral',
    ).toBe('settings \u{b7} unset accounts.Qwen4.env');
    expect(
      forgeRowTitle('mcp__forge__settings__unset', { key: 'accounts.Qwen4.Local' }, 'pending'),
      'a pending dotted account unset stays neutral',
    ).toBe('settings \u{b7} unset accounts.Qwen4.Local');
    expect(
      forgeRowTitle(
        'mcp__forge__settings__unset',
        { key: 'accounts.Qwen4.env' },
        'settled',
        true,
        'the reader declined; `accounts.Qwen4.env` is unchanged and nothing was written',
      ),
      'a declined dotted env unset stays neutral',
    ).toBe('settings \u{b7} unset accounts.Qwen4.env');
    expect(
      forgeRowTitle(
        'mcp__forge__settings__unset',
        { key: 'accounts.Qwen4.Local' },
        'settled',
        true,
        'the reader declined; `accounts.Qwen4.Local` is unchanged and nothing was written',
      ),
      'a declined dotted account unset stays neutral',
    ).toBe('settings \u{b7} unset accounts.Qwen4.Local');
    expect(
      forgeRowTitle('mcp__forge__settings__unset', { key: 'accounts.Qwen4.env' }, 'failed'),
      'a failed dotted env unset stays neutral',
    ).toBe('settings \u{b7} unset accounts.Qwen4.env');
    expect(
      forgeRowTitle('mcp__forge__settings__unset', { key: 'accounts.Qwen4.Local' }, 'failed'),
      'a failed dotted account unset stays neutral',
    ).toBe('settings \u{b7} unset accounts.Qwen4.Local');
    expect(
      forgeRowTitle('mcp__forge__settings__unset', { key: 'accounts.Qwen4-Local' }, 'failed'),
      'a failed unset cannot trust a result, so it stays neutral',
    ).toBe('settings \u{b7} unset accounts.Qwen4-Local');
    expect(
      forgeRowTitle(
        'mcp__forge__settings__unset',
        { key: 'accounts.old' },
        'failed',
        true,
        '`accounts.old was removed` is not a key in this config',
      ),
      'a failed error sentence echoing a verb is never trusted',
    ).toBe('settings \u{b7} unset accounts.old');
    expect(
      forgeRowTitle(
        'mcp__forge__settings__unset',
        { key: 'accounts.Old was removed.token' },
        'settled',
        true,
        'the reader approved; `accounts.Old was removed.token` was cleared and takes effect live',
      ),
      'a key embedding a verb reads the result tail, not the key',
    ).toBe('settings \u{b7} clear accounts.Old was removed.token');
    expect(
      forgeRowTitle(
        'mcp__forge__settings__unset',
        { key: 'client.theme' },
        'settled',
        true,
        'the reader approved; `client.theme` was cleared and takes effect live',
      ),
      'a settled answer saying it was cleared names the clear',
    ).toBe('settings \u{b7} clear client.theme');
    expect(
      forgeRowTitle(
        'mcp__forge__settings__set',
        { edits: [{ key: 'client.theme', value: 'dark' }] },
        'failed',
      ),
      'a failed write reads in the success wording, under the tail that says it failed',
    ).toBe('settings \u{b7} write client.theme');
    expect(
      forgeRowTitle('mcp__forge__settings__get', {}, 'settled'),
      'an input that names no key keeps the family noun rather than inventing one',
    ).toBe('settings');
    expect(
      forgeRowTitle('mcp__forge__settings__set', { edits: [] }, 'settled'),
      'an empty batch names no key either',
    ).toBe('settings');
    expect(
      forgeRowTitle('mcp__forge__settings__get', { key: '  ' }, 'settled'),
      'a blank key is no subject',
    ).toBe('settings');
    expect(
      forgeRowTitle('mcp__forge__settings__unset', { key: '  ' }, 'settled'),
      'and a blank clear names none either',
    ).toBe('settings');
  });

  it('marks a declined write rather than reading as a completed one', () => {
    // A decline is a normal text result, so the call settles completed and
    // its tone goes green: without a face on the row, a write that never
    // happened reads exactly like one that did.
    const declined = 'the reader declined; `client.theme` is unchanged and nothing was written';
    const card = forgeCardOf(
      'mcp__forge__settings__set',
      { edits: [{ key: 'client.theme', value: 'dark' }] },
      result(declined),
    );
    expect(card?.title).toBe('settings \u{b7} write client.theme');
    expect(card?.chips).toEqual([{ text: 'declined', tone: 'warn' }]);
    expect(card?.pieces).toEqual([{ kind: 'text', text: declined }]);
    expect(
      forgeCardOf(
        'mcp__forge__settings__unset',
        { key: 'client.theme' },
        result('the reader declined; `client.theme` is unchanged and nothing was written'),
      )?.chips,
      'a clear that was declined says so too',
    ).toEqual([{ text: 'declined', tone: 'warn' }]);
    // **An applied write keeps the raw payload body.** Only the decline needs
    // a face; a card on the clean answer would replace the body with a
    // second rendering of the same text.
    expect(
      forgeCardOf(
        'mcp__forge__settings__set',
        { edits: [{ key: 'client.theme', value: 'dark' }] },
        result('the reader approved; `client.theme` was written and takes effect live'),
      ),
    ).toBeNull();
  });

  it('chips only a write that is still waiting on the reader', () => {
    // Every settings write parks on the dock; a read is asked and answered
    // without the reader, so a chip on it would name a wait that is not there.
    expect(
      forgeCardOf(
        'mcp__forge__settings__set',
        { edits: [{ key: 'client.theme', value: 'dark' }] },
        undefined,
      )?.chips,
    ).toEqual([{ text: 'waiting for your approval', tone: 'warn' }]);
    expect(
      forgeCardOf('mcp__forge__settings__get', { key: 'gotify.url' }, undefined)?.chips,
    ).toEqual([]);
    expect(
      forgeCardOf('mcp__forge__settings__unset', { key: 'client.theme' }, undefined)?.chips,
      'a clear parks on the dock exactly as a set does',
    ).toEqual([{ text: 'waiting for your approval', tone: 'warn' }]);
  });
});

describe('a slack read the page cannot card', () => {
  it('names what it read rather than the family noun', () => {
    expect(forgeRowTitle('mcp__forge__slack__me', {}, 'settled')).toBe("read the token's identity");
    expect(forgeRowTitle('mcp__forge__slack__history', { conversation: 'C1' }, 'settled')).toBe(
      'read the history of C1',
    );
    expect(
      forgeRowTitle('mcp__forge__slack__replies', { conversation: 'C1', ts: '1.2' }, 'settled'),
    ).toBe('read the thread in C1');
    expect(
      forgeRowTitle('mcp__forge__slack__attachment', { file_id: 'F1', dir: 'docs/' }, 'settled'),
    ).toBe('downloaded attachment F1');
    expect(
      forgeRowTitle(
        'mcp__forge__slack__attachment',
        { path: '/tmp/brief.pdf', conversation: 'C1' },
        'settled',
      ),
    ).toBe("uploaded 'brief.pdf'");
    expect(
      forgeRowTitle('mcp__forge__slack__history', {}, 'settled'),
      'a read whose input names no target keeps the family noun',
    ).toBe('conversations');
    expect(
      forgeRowTitle('mcp__forge__slack__history', { conversation: '  ' }, 'settled'),
      'and a blank one names nothing either',
    ).toBe('conversations');
    expect(
      forgeRowTitle('mcp__forge__slack__replies', { conversation: '  ' }, 'settled'),
      'a blank thread names nothing either',
    ).toBe('conversations');
    expect(
      forgeRowTitle('mcp__forge__slack__users', { query: 'alex' }, 'settled'),
      'a user search names the people it looked for, not a bare search',
    ).toBe("searched users for 'alex'");
    expect(forgeRowTitle('mcp__forge__slack__users', {}, 'settled')).toBe('read the users');
    expect(
      forgeRowTitle('mcp__forge__slack__users', { query: '  ' }, 'settled'),
      'a blank query reads the list rather than an empty search',
    ).toBe('read the users');
  });

  it('reads an attachment in flight as in flight, and the fetch before the upload', () => {
    const upload = { path: '/tmp/brief.pdf', conversation: 'C1' };
    expect(
      forgeRowTitle('mcp__forge__slack__attachment', upload, 'pending'),
      'an upload the dock still holds is not uploaded yet',
    ).toBe("uploading 'brief.pdf'");
    expect(
      forgeCardOf('mcp__forge__slack__attachment', upload, undefined)?.chips,
      'and the row says the wait it is in',
    ).toEqual([{ text: 'waiting for your approval', tone: 'warn' }]);
    expect(
      forgeRowTitle('mcp__forge__slack__attachment', { file_id: 'F1', dir: 'docs/' }, 'pending'),
      'a fetch in flight is not downloaded yet',
    ).toBe('downloading attachment F1');
    expect(
      forgeCardOf('mcp__forge__slack__attachment', { file_id: 'F1', dir: 'docs/' }, undefined)
        ?.chips,
      'a fetch is not held, so it carries no wait',
    ).toEqual([]);
    expect(
      forgeRowTitle(
        'mcp__forge__slack__attachment',
        { file_id: 'F1', path: '/tmp/brief.pdf', dir: 'docs/', conversation: 'C1' },
        'settled',
      ),
      'the server fetches whenever file_id is present, whatever else the call carries',
    ).toBe('downloaded attachment F1');
  });
});

describe('a forge call the page cannot dress', () => {
  it('falls back to the raw text for each way a tasks result is not a card', () => {
    const update = 'mcp__forge__tasks__update';
    // A payload that PARSES, so each fallback is its guard's doing and not a
    // malformed body every return path would refuse anyway.
    const wellFormed = JSON.stringify(RECORD);

    expect(forgeCardOf(update, {}, undefined), 'no result yet').toBeNull();
    expect(forgeCardOf(update, {}, result(wellFormed, true)), 'a failed call').toBeNull();
    expect(forgeCardOf(update, {}, result('not json at all')), 'malformed').toBeNull();
    expect(forgeCardOf(update, {}, result('{"id":"t-1"}')), 'no subject to name it by').toBeNull();
    expect(
      forgeCardOf('mcp__forge__tasks__something_new', {}, result(wellFormed)),
      'a verb this family has no arm for',
    ).toBeNull();
    expect(
      forgeCardOf('mcp__playwright__browser_click', {}, result(wellFormed)),
      'a call that is not forge',
    ).toBeNull();
  });

  it('refuses a payload each family reader cannot name its subject by', () => {
    // One case per reader the arms share, so a relaxed guard is a failed
    // assertion rather than a card drawing under a name nobody has.
    const named = (name: string, answer: unknown): ForgeCard | null =>
      forgeCardOf(name, {}, result(JSON.stringify(answer)));

    expect(named('mcp__forge__gotify__list', [{ applications: ['Backups'] }]), 'no id').toBeNull();
    expect(
      named('mcp__forge__gotify__unsubscribe', { status: 'deleted', removed: {} }),
      'a removed subscription the echo does not name',
    ).toBeNull();
    expect(
      named('mcp__forge__cron__list', [{ description: 'Morning summary' }]),
      'no id',
    ).toBeNull();
    expect(named('mcp__forge__tasks__list', [{ id: 't-1' }]), 'no subject').toBeNull();
    expect(
      named('mcp__forge__slack__unsubscribe', {
        status: 'deleted',
        removed: { target: { kind: 'conversation' } },
      }),
      'a target with no id',
    ).toBeNull();
    expect(
      named('mcp__forge__slack__post', { ts: '1790186552.442169' }),
      'a ts that is not a list',
    ).toBeNull();
    expect(
      named('mcp__forge__agents__capacity', { cap: '8', live: 7 }),
      'numbers arriving as strings',
    ).toBeNull();

    // The schedule reader has no null: a schedule it cannot read draws as the
    // one word rather than dropping the entry.
    const unreadable = named('mcp__forge__cron__list', [
      { id: 'c1', prompt: 'sweep', schedule: {} },
    ]);
    expect(unreadable?.chips).toEqual([]);
    expect(
      itemsOf(unreadable)[0]?.tag,
      'an unreadable schedule still draws a word, not a dropped entry',
    ).toBe('scheduled');
  });
});

describe('the handoff card', () => {
  it('shows the note it carried, not the raw answer', () => {
    const note = 'Now: the cut is in.\nNext: the PR.';
    const card = forgeCardOf(
      'mcp__forge__agents__handoff',
      { brief: note },
      result('{"status":"handoff note accepted","runs":"after this turn ends"}'),
    );
    expect(card?.title, "its own wording, not the thread's one").toBe('handed the seat over');
    expect(card?.chips).toEqual([
      { text: 'handoff note accepted', tone: 'info' },
      { text: 'after this turn ends', tone: 'dim' },
    ]);
    expect(
      card?.pieces.find((piece) => piece.kind === 'quote'),
      'the note is the body a reader came for',
    ).toEqual({ kind: 'quote', text: note });
  });
});

describe('the terminal card', () => {
  it('names the terminal it opened and shows the screen it answered', () => {
    const card = forgeCardOf(
      'mcp__forge__terminal__open',
      {},
      result(
        JSON.stringify({
          id: 3,
          shell: '/bin/zsh',
          cwd: '/tmp/proj',
          cols: 80,
          rows: 24,
          screen: 'user@host:/tmp/proj $ ',
        }),
      ),
    );
    expect(card?.title, 'the terminal, not the tool').toBe('opened terminal 3');
    expect(card?.pieces.find((piece) => piece.kind === 'tag')).toEqual({
      kind: 'tag',
      text: '/bin/zsh · /tmp/proj',
    });
    expect(card?.pieces.find((piece) => piece.kind === 'quote')).toEqual({
      kind: 'quote',
      text: 'user@host:/tmp/proj $',
    });
  });

  it('titles a run by its description, and by the command when it has none', () => {
    const answered = result(
      JSON.stringify({ exit: { code: 0, signal: null }, text: 'ok', truncated: false }),
    );
    const described = forgeCardOf(
      'mcp__forge__terminal__run',
      { command: 'make test', description: 'run the test suite' },
      answered,
    );
    expect(described?.title, 'the label the caller gave it').toBe('run the test suite');
    const bare = forgeCardOf('mcp__forge__terminal__run', { command: 'make test' }, answered);
    expect(bare?.title, 'the command, when no label was given').toBe('make test');
  });

  it('leads a run body with the command, then the output, and chips no exit', () => {
    const card = forgeCardOf(
      'mcp__forge__terminal__run',
      { command: 'echo hi' },
      result(JSON.stringify({ exit: { code: 0, signal: null }, text: 'hi', truncated: false })),
    );
    expect(card?.chips, 'no success chip: the row itself is not a failure').toEqual([]);
    expect(card?.pieces[0], 'the command the row elided').toEqual({ kind: 'tag', text: 'echo hi' });
    expect(card?.pieces.find((piece) => piece.kind === 'quote')).toEqual({
      kind: 'quote',
      text: 'hi',
    });
  });

  it('keeps the truncated chip and carries a long command whole in the body', () => {
    const long = 'grep -rn "a long pattern" . --include=*.rs --exclude-dir=target';
    const card = forgeCardOf(
      'mcp__forge__terminal__run',
      { command: long },
      result(JSON.stringify({ exit: { code: 0, signal: null }, text: '', truncated: true })),
    );
    expect(card?.title, 'the row elides this; the title is the whole command').toBe(long);
    expect(card?.pieces[0]).toEqual({ kind: 'tag', text: long });
    expect(card?.chips).toEqual([{ text: 'truncated', tone: 'dim' }]);
  });

  it('names the command a failed run ran, under the reason it failed', () => {
    expect(
      forgeRowTitle('mcp__forge__terminal__run', { command: 'exit 2' }, 'failed'),
      'a red row still says what it ran',
    ).toBe('exit 2');
  });

  it('chips nothing for a non-zero exit that arrived as a success', () => {
    const card = forgeCardOf(
      'mcp__forge__terminal__run',
      { command: 'exit 1' },
      result(JSON.stringify({ exit: { code: 2, signal: null }, text: 'hi', truncated: false })),
    );
    expect(card?.title).toBe('exit 1');
    expect(card?.chips, 'the failed row is the signal, not a chip').toEqual([]);
  });

  it('says how much a read read, and says when it continued from the mark', () => {
    const lines = Array.from({ length: 40 }, (_, at) => `line ${at + 1}`).join('\n');
    const answered = result(JSON.stringify({ text: lines, cursor: 9, truncated: false }));
    const whole = forgeCardOf('mcp__forge__terminal__read', { id: 3 }, answered);
    expect(whole?.title).toBe('read terminal 3 · 40 lines');
    const continued = forgeCardOf('mcp__forge__terminal__read', { id: 3, since: 9 }, answered);
    expect(continued?.title, 'a continuation did not start at the top').toBe(
      'read terminal 3 · 40 lines since the mark',
    );
  });

  it('names the condition a wait waited on', () => {
    const answered = result(JSON.stringify({ matched: true, text: 'done', cursor: 3 }));
    const cases: [unknown, string][] = [
      ['exit', 'waited on terminal 2 for exit'],
      [{ pattern: 'ready' }, 'waited on terminal 2 for "ready"'],
      ['quiet', 'waited on terminal 2 to go quiet'],
    ];
    for (const [until, title] of cases) {
      const card = forgeCardOf('mcp__forge__terminal__wait', { id: 2, until }, answered);
      expect(card?.title).toBe(title);
    }
  });

  it('chips running and the exit code, and no inferred input state', () => {
    const running = result(
      JSON.stringify({
        matched: true,
        text: 'done',
        cursor: 3,
        state: { running: true, input_expected: { kind: 'password' }, exit: null },
      }),
    );
    const live = forgeCardOf('mcp__forge__terminal__wait', { id: 2, until: 'exit' }, running);
    expect(live?.chips).toEqual([
      { text: 'running', tone: 'info' },
      { text: 'matched', tone: 'ok' },
    ]);

    const exited = result(
      JSON.stringify({
        matched: true,
        text: 'done',
        cursor: 3,
        state: {
          running: false,
          input_expected: { kind: 'confirm' },
          exit: { code: 2, signal: null },
        },
      }),
    );
    const ended = forgeCardOf('mcp__forge__terminal__wait', { id: 2, until: 'exit' }, exited);
    expect(ended?.chips).toEqual([
      { text: 'exit 2', tone: 'bad' },
      { text: 'matched', tone: 'ok' },
    ]);

    const clean = result(
      JSON.stringify({
        matched: true,
        text: 'done',
        cursor: 3,
        state: {
          running: false,
          input_expected: { kind: 'confirm' },
          exit: { code: 0, signal: null },
        },
      }),
    );
    const ok = forgeCardOf('mcp__forge__terminal__wait', { id: 2, until: 'exit' }, clean);
    expect(ok?.chips).toEqual([
      { text: 'exit 0', tone: 'plain' },
      { text: 'matched', tone: 'ok' },
    ]);
  });

  it('shows what a write typed, its newline visible, and the keys it pressed', () => {
    const answered = result(JSON.stringify({ ok: true, state: {} }));
    const typed = forgeCardOf(
      'mcp__forge__terminal__write',
      { id: 1, text: 'make test\n' },
      answered,
    );
    expect(typed?.title, 'the trailing newline is part of what went in').toBe(
      'typed `make test\\n` into terminal 1',
    );
    const pressed = forgeCardOf(
      'mcp__forge__terminal__write',
      { id: 1, keys: ['ctrl_c'] },
      answered,
    );
    expect(pressed?.title).toBe('pressed ctrl_c in terminal 1');
    const both = forgeCardOf(
      'mcp__forge__terminal__write',
      { id: 1, text: 'yes', keys: ['enter'] },
      answered,
    );
    expect(both?.title, 'the text and the key both went in').toBe(
      'typed `yes` and pressed enter in terminal 1',
    );
  });
});

describe('the vault card', () => {
  it('names the item a held call would touch and says it is waiting', () => {
    const card = forgeCardOf(
      'mcp__forge__vault__create',
      { type: 'login', name: 'bank', password: 'hunter2' },
      undefined,
    );
    expect(card?.title, 'the item, not the tool').toBe("creating login 'bank'");
    expect(card?.chips).toEqual([{ text: 'waiting for your approval', tone: 'warn' }]);
    expect(JSON.stringify(card), 'the input secret is never drawn').not.toContain('hunter2');

    const input = { type: 'login', name: 'bank' };
    expect(forgeCardOf('mcp__forge__vault__create', input, undefined, false)?.chips).toEqual([
      { text: 'running', tone: 'info' },
    ]);
  });

  it('says a held search waits too, naming the query', () => {
    const card = forgeCardOf('mcp__forge__vault__search', { query: 'bank' }, undefined);
    expect(card?.title).toBe("searching the vault for 'bank'");
    expect(card?.chips).toEqual([{ text: 'waiting for your approval', tone: 'warn' }]);
  });

  it('draws a search as the rows it found and the count', () => {
    const card = forgeCardOf(
      'mcp__forge__vault__search',
      { query: 'bank' },
      result(
        JSON.stringify({
          items: [
            {
              id: 'i-1',
              name: 'bank',
              username: 'me',
              uris: [],
              folder: 'Money',
              updated_at: '2026-11-06T10:00:00Z',
            },
          ],
        }),
      ),
    );
    expect(card?.title).toBe("searched the vault for 'bank'");
    expect(card?.chips).toEqual([{ text: '1 hit', tone: 'plain' }]);
    expect(itemsOf(card)).toMatchObject([{ text: 'bank', tag: 'me' }]);
  });

  it('draws the reveal paths, never the values the files hold', () => {
    const card = forgeCardOf(
      'mcp__forge__vault__get',
      { id: 'i-1', fields: ['password', 'totp'] },
      result(
        JSON.stringify({
          id: 'i-1',
          name: 'bank',
          type: 1,
          folder_id: 'f-1',
          values: [
            { field: 'password', path: '/tmp/forge-vault-1/password' },
            { field: 'totp', path: '/tmp/forge-vault-1/totp', period: 30, remaining: 12 },
          ],
        }),
      ),
    );
    expect(card?.title).toBe("read 'bank'");
    expect(pairsOf(card)).toContainEqual(['folder id', 'f-1']);
    expect(pairsOf(card)).toContainEqual(['password', '/tmp/forge-vault-1/password']);
    expect(pairsOf(card)).toContainEqual(['totp', '/tmp/forge-vault-1/totp']);
  });

  it('draws a fill by its field, not by the value it typed', () => {
    const card = forgeCardOf(
      'mcp__forge__vault__fill',
      { item_id: 'i-1', field: 'password' },
      result(JSON.stringify({ filled: true, field: 'password' })),
    );
    expect(card?.title).toBe('filled password into the page');
  });

  it('names a write by its result and keeps the id a reader acts on', () => {
    const card = forgeCardOf(
      'mcp__forge__vault__create',
      { name: 'bank' },
      result(JSON.stringify({ id: 'i-1', name: 'bank', type: 'login' })),
    );
    expect(card?.title).toBe("created login 'bank'");
    expect(pairsOf(card)).toContainEqual(['id', 'i-1']);
  });

  it('draws the folder list as rows', () => {
    const card = forgeCardOf(
      'mcp__forge__vault__folder_list',
      {},
      result(JSON.stringify({ folders: [{ id: 'f-1', name: 'Money' }] })),
    );
    expect(card?.title).toBe('folders');
    expect(itemsOf(card)).toMatchObject([{ text: 'Money' }]);
  });

  it('names a held batch by its count while it waits', () => {
    const actions = [
      { tool: 'vault__update', args: { id: 'cipher-bank' } },
      { tool: 'vault__trash', args: { id: 'cipher-forum' } },
      { tool: 'vault__folder_create', args: { name: 'Finance' } },
    ];
    const card = forgeCardOf('mcp__forge__vault__batch', { actions }, undefined);
    expect(card?.title, 'the count, not the tool').toBe('batching 3 vault actions');
    expect(card?.chips).toEqual([{ text: 'waiting for your approval', tone: 'warn' }]);
    expect(forgeCardOf('mcp__forge__vault__batch', { actions }, undefined, false)?.chips).toEqual([
      { text: 'running', tone: 'info' },
    ]);
  });

  it('draws an applied batch as the per-item results and the applied count', () => {
    const card = forgeCardOf(
      'mcp__forge__vault__batch',
      {
        actions: [
          { tool: 'vault__update', args: {} },
          { tool: 'vault__trash', args: {} },
        ],
      },
      result(
        JSON.stringify({
          results: [
            {
              index: 1,
              tool: 'vault__update',
              summary: "change password on 'bank'",
              outcome: 'applied',
              result: { id: 'cipher-bank' },
            },
            {
              index: 2,
              tool: 'vault__trash',
              summary: "move 'old forum' to the trash",
              outcome: 'applied',
              result: {},
            },
          ],
        }),
      ),
    );
    expect(card?.title).toBe('applied 2 vault actions');
    expect(card?.chips).toEqual([{ text: '2 applied', tone: 'plain' }]);
    expect(itemsOf(card)).toMatchObject([
      {
        state: { text: 'applied', tone: 'ok' },
        text: "change password on 'bank'",
        tag: 'vault__update',
      },
      {
        state: { text: 'applied', tone: 'ok' },
        text: "move 'old forum' to the trash",
        tag: 'vault__trash',
      },
    ]);

    const one = forgeCardOf(
      'mcp__forge__vault__batch',
      { actions: [{ tool: 'vault__trash', args: {} }] },
      result(
        JSON.stringify({
          results: [
            {
              index: 1,
              tool: 'vault__trash',
              summary: "move 'old forum' to the trash",
              outcome: 'applied',
              result: {},
            },
          ],
        }),
      ),
    );
    expect(one?.title, 'a one-action batch stays singular').toBe('applied 1 vault action');
  });

  it('draws a partly failed batch from its error body, with the failed chip and reason', () => {
    const card = forgeCardOf(
      'mcp__forge__vault__batch',
      { actions: [{ tool: 'vault__update', args: {} }] },
      result(
        JSON.stringify({
          results: [
            {
              index: 1,
              tool: 'vault__update',
              summary: "change password on 'bank'",
              outcome: 'applied',
              result: {},
            },
            {
              index: 2,
              tool: 'vault__trash',
              summary: "move 'old forum' to the trash",
              outcome: 'failed',
              error: 'vaultwarden answered 404',
            },
            {
              index: 3,
              tool: 'vault__folder_create',
              summary: "create folder 'Finance'",
              outcome: 'applied',
              result: {},
            },
          ],
        }),
        true,
      ),
    );
    expect(card, 'a partial failure still draws its card').not.toBeNull();
    expect(card?.title).toBe('applied 2 of 3 vault actions');
    expect(card?.chips).toEqual([
      { text: '2 applied', tone: 'plain' },
      { text: '1 failed', tone: 'bad' },
    ]);
    expect(itemsOf(card)).toMatchObject([
      { state: { text: 'applied', tone: 'ok' }, tag: 'vault__update' },
      {
        state: { text: 'failed', tone: 'bad' },
        text: "move 'old forum' to the trash: vaultwarden answered 404",
        tag: 'vault__trash',
      },
      { state: { text: 'applied', tone: 'ok' }, tag: 'vault__folder_create' },
    ]);

    const one = forgeCardOf(
      'mcp__forge__vault__batch',
      { actions: [{ tool: 'vault__trash', args: {} }] },
      result(
        JSON.stringify({
          results: [
            {
              index: 1,
              tool: 'vault__trash',
              summary: "move 'old forum' to the trash",
              outcome: 'failed',
              error: 'vaultwarden answered 404',
            },
          ],
        }),
        true,
      ),
    );
    expect(one?.title, 'a one-action failed batch stays singular').toBe(
      'applied 0 of 1 vault action',
    );
  });

  it('draws an unknown or missing outcome plainly and never claims it applied', () => {
    const card = forgeCardOf(
      'mcp__forge__vault__batch',
      {
        actions: [
          { tool: 'vault__update', args: {} },
          { tool: 'vault__trash', args: {} },
          { tool: 'vault__folder_create', args: {} },
        ],
      },
      result(
        JSON.stringify({
          results: [
            {
              index: 1,
              tool: 'vault__update',
              summary: "change password on 'bank'",
              outcome: 'applied',
              result: {},
            },
            {
              index: 2,
              tool: 'vault__trash',
              summary: "move 'old forum' to the trash",
              outcome: 'skipped',
            },
            { index: 3, tool: 'vault__folder_create', summary: "create folder 'Finance'" },
          ],
        }),
      ),
    );
    expect(card?.title, 'unknown outcomes do not count as applied').toBe(
      'applied 1 of 3 vault actions',
    );
    expect(card?.chips).toEqual([{ text: '1 applied', tone: 'plain' }]);
    expect(itemsOf(card)).toMatchObject([
      { state: { text: 'applied', tone: 'ok' } },
      { state: { text: 'skipped', tone: 'plain' }, text: "move 'old forum' to the trash" },
      { state: { text: 'unknown', tone: 'plain' }, text: "create folder 'Finance'" },
    ]);
  });

  it('narrows blank outcomes and missing row fields defensively', () => {
    const card = forgeCardOf(
      'mcp__forge__vault__batch',
      { actions: [] },
      result(
        JSON.stringify({
          results: [
            { index: 1, outcome: '   ', tool: 'vault__folder_list', summary: 'list folders' },
            { index: 2, outcome: 'applied' },
          ],
        }),
      ),
    );
    expect(card?.title, 'a blank outcome is not an applied action').toBe(
      'applied 1 of 2 vault actions',
    );
    expect(itemsOf(card)).toMatchObject([
      { state: { text: 'unknown', tone: 'plain' }, tag: 'vault__folder_list' },
      { state: { text: 'applied', tone: 'ok' }, text: '', tag: null },
    ]);
  });

  it('draws an empty batch results list as having no results', () => {
    const card = forgeCardOf(
      'mcp__forge__vault__batch',
      { actions: [] },
      result(JSON.stringify({ results: [] })),
    );
    expect(card, 'an empty array still builds a card').not.toBeNull();
    expect(JSON.stringify(card?.pieces)).toContain('no results');
  });

  it('keeps a second text block beside a failed vault batch results card', () => {
    const card = forgeCardOf(
      'mcp__forge__vault__batch',
      {
        actions: [
          { tool: 'vault__update', args: {} },
          { tool: 'vault__trash', args: {} },
        ],
      },
      result(
        JSON.stringify({
          results: [
            {
              index: 1,
              tool: 'vault__update',
              summary: "change password on 'bank'",
              outcome: 'applied',
              result: {},
            },
            {
              index: 2,
              tool: 'vault__trash',
              summary: "move 'old forum' to the trash",
              outcome: 'failed',
              error: 'vaultwarden answered 404',
            },
          ],
        }),
        true,
        ['the run was cancelled after the failure'],
      ),
    );
    expect(card, 'the results card still draws').not.toBeNull();
    expect(card?.pieces, 'and the second text block is kept, not dropped').toContainEqual({
      kind: 'text',
      text: 'the run was cancelled after the failure',
    });
  });

  it('keeps the failure tail for a declined batch, titled by its count', () => {
    const actions = [
      { tool: 'vault__update', args: {} },
      { tool: 'vault__trash', args: {} },
      { tool: 'vault__folder_create', args: {} },
    ];
    const card = forgeCardOf(
      'mcp__forge__vault__batch',
      { actions },
      result('the reader declined the vault batch', true),
    );
    expect(card, 'a refusal body is not the per-item results').toBeNull();
    expect(
      forgeRowTitle('mcp__forge__vault__batch', { actions }, 'failed'),
      'the no-card row title claims nothing was applied',
    ).toBe('batch of 3 vault actions');
  });
});

describe('the tasks card', () => {
  it('names an update by the subject the echo carries, and says what moved', () => {
    const card = forgeCardOf(
      'mcp__forge__tasks__update',
      // One field with an underscore, which is the one the meta line's own
      // spelling check turns on: the server's name, not a spaced-out version.
      { id: 't-1', status: 'in_progress', active_form: 'Building' },
      result(JSON.stringify(RECORD)),
    );
    expect(card, 'the record reads as a card').not.toBeNull();
    expect(card?.title, 'titled by the subject, not the tool').toBe(RECORD.subject);
    expect(card?.chips, 'the state the record now holds').toEqual([
      { text: 'in progress', tone: 'info' },
    ]);
    expect(card?.figure, "the owner is the figure at the row's right").toBe('owner orchestrator');
    // The stamp is the READER's wall clock, so the assertion holds its shape
    // and not its value: a fixed value here would pass in one zone and fail
    // in the next.
    const pairs = pairsOf(card);
    expect(pairs[0], "the patch the record cannot show, in the server's own spelling").toEqual([
      'changed',
      'status, active_form',
    ]);
    expect(pairs.slice(1, 3), "then the record's own facts").toEqual([
      ['owner', 'orchestrator'],
      ['estimate', '2h'],
    ]);
    expect(pairs[3], 'and when it last moved, as a readable local time').toEqual([
      'updated',
      expect.stringMatching(/^\d{4}-\d{2}-\d{2} \d{2}:\d{2}$/),
    ]);
  });

  it('draws a detail as prose above the facts, not as one more pair', () => {
    // The detail is the one free-prose field a task carries: an instance's row
    // splits its brief from its facts the same way.
    const stated = { ...RECORD, detail: 'One agents family.' };
    const card = forgeCardOf('mcp__forge__tasks__create', {}, result(JSON.stringify(stated)));
    expect(card?.pieces[0]).toEqual({ kind: 'quote', text: 'One agents family.' });
    expect(
      pairsOf(card).map((pair) => pair[0]),
      'and the detail is not repeated in the meta line',
    ).not.toContain('detail');
  });

  it('names a claim by the subject the echo carries, with the state it took', () => {
    // A claim's echo is the record itself, the same one an update reads, so
    // the row draws the task as it now stands. No patch line: the input named
    // only the row, and the claim moved fields the record already shows.
    const card = forgeCardOf(
      'mcp__forge__tasks__claim',
      // Claimed by epic, the input that could be mistaken for a patch: the
      // row a claim was asked for is not a field it moved.
      { epic: 't-5' },
      result(JSON.stringify(RECORD)),
    );
    expect(card?.title, 'titled by the subject, not the tool').toBe(RECORD.subject);
    expect(card?.chips, 'the state the claim took').toEqual([
      { text: 'in progress', tone: 'info' },
    ]);
    expect(card?.figure, "the owner is the figure at the row's right").toBe('owner orchestrator');
    expect(
      pairsOf(card).map((pair) => pair[0]),
      "the record's own facts, and no changed line",
    ).toEqual(['owner', 'estimate', 'updated']);
  });

  it('names a wait by what it waits on, and labels the words the caller left', () => {
    const card = forgeCardOf(
      'mcp__forge__tasks__wait',
      { id: 't-1', kind: 'dependency', detail: 'the board read has to land first', on: ['t-9'] },
      result(JSON.stringify({ ...RECORD, status: 'waiting', detail: 'One agents family.' })),
    );
    expect(card?.title).toBe(RECORD.subject);
    expect(card?.chips, 'a wait has one state word, and it is what it waits on').toEqual([
      { text: 'on t-9', tone: 'warn' },
    ]);
    expect(card?.figure).toBe('owner orchestrator');
    expect(card?.pieces[0], "the task's own words, as every record card draws them").toEqual({
      kind: 'quote',
      text: 'One agents family.',
    });
    expect(card?.pieces[1], "the wait's words, labelled apart from them").toEqual({
      kind: 'tag',
      text: 'the wait',
    });
    expect(card?.pieces[2]).toEqual({
      kind: 'quote',
      text: 'the board read has to land first',
    });
    expect(pairsOf(card), "the record's own facts, under the words").toEqual([
      ['owner', 'orchestrator'],
      ['estimate', '2h'],
      ['updated', expect.stringMatching(/^\d{4}-\d{2}-\d{2} \d{2}:\d{2}$/)],
    ]);
  });

  it('names a dependency wait by its blocker set', () => {
    const chip = (on?: string | string[]) => {
      const card = forgeCardOf(
        'mcp__forge__tasks__wait',
        on === undefined
          ? { id: 't-1', kind: 'dependency' }
          : { id: 't-1', kind: 'dependency', on },
        result(JSON.stringify({ ...RECORD, status: 'waiting' })),
      );
      return card?.chips;
    };
    expect(chip(['t-9']), 'one blocker names its id').toEqual([{ text: 'on t-9', tone: 'warn' }]);
    expect(chip('t-9'), 'a legacy single-string input still names its id').toEqual([
      { text: 'on t-9', tone: 'warn' },
    ]);
    expect(chip(['t-9', 't-10']), 'several blockers are a count').toEqual([
      { text: 'on 2 rows', tone: 'warn' },
    ]);
    expect(chip(['t-9', 't-9']), 'a repeated blocker is one blocker').toEqual([
      { text: 'on t-9', tone: 'warn' },
    ]);
    expect(chip(['t-9', 't-10', 't-9']), 'duplicates do not inflate the count').toEqual([
      { text: 'on 2 rows', tone: 'warn' },
    ]);
    expect(chip([]), 'an empty array names no blocker').toEqual([
      { text: 'on another row', tone: 'warn' },
    ]);
    expect(chip(), 'an absent on names no blocker').toEqual([
      { text: 'on another row', tone: 'warn' },
    ]);
    expect(
      forgeCardOf(
        'mcp__forge__tasks__wait',
        { id: 't-1', kind: 'dependency', on: ['t-9', 5, null] },
        result(JSON.stringify({ ...RECORD, status: 'waiting' })),
      )?.chips,
      'a non-string entry in the input array is not a blocker',
    ).toEqual([{ text: 'on t-9', tone: 'warn' }]);
  });

  it('names a dependency wait by the resolved blocker set the answer echoes', () => {
    const chip = (input: Record<string, unknown>, on: string[]) => {
      const card = forgeCardOf(
        'mcp__forge__tasks__wait',
        input,
        result(
          JSON.stringify({
            ...RECORD,
            status: 'waiting',
            waiting: { kind: 'dependency', detail: null, on, verification: false, parked: false },
          }),
        ),
      );
      return card?.chips;
    };
    expect(
      chip({ id: 't-1', kind: 'dependency', on: ['abc'] }, ['abcd']),
      'the resolved prefix the answer echoes wins over the raw input id',
    ).toEqual([{ text: 'on abcd', tone: 'warn' }]);
    expect(
      chip({ id: 't-1', kind: 'dependency', on: ['abcd', 'abc'] }, ['abcd']),
      'the collapsed set the answer echoes wins over the raw two-id input',
    ).toEqual([{ text: 'on abcd', tone: 'warn' }]);
    // No echoed wait (a recorded transcript): the input still dedupes.
    const fallback = forgeCardOf(
      'mcp__forge__tasks__wait',
      { id: 't-1', kind: 'dependency', on: ['t-9', 't-9'] },
      result(JSON.stringify({ ...RECORD, status: 'waiting' })),
    );
    expect(fallback?.chips, 'the no-answer fallback still dedupes the input').toEqual([
      { text: 'on t-9', tone: 'warn' },
    ]);
  });

  it("draws an orchestrator wait's words in either shape", () => {
    // The question comes off the call's own input - the same statement the
    // server wrote. A questionless one is the hand-over shape, whose words
    // ride the echo's `waiting` detail.
    const card = forgeCardOf(
      'mcp__forge__tasks__wait',
      { id: 't-1', kind: 'orchestrator', question: 'ship the additive shape?' },
      result(JSON.stringify({ ...RECORD, status: 'waiting' })),
    );
    expect(card?.chips).toEqual([{ text: 'waiting on the orchestrator', tone: 'warn' }]);
    expect(card?.pieces, 'the question is the wait, labelled apart').toContainEqual({
      kind: 'tag',
      text: 'the wait',
    });
    expect(card?.pieces).toContainEqual({
      kind: 'quote',
      text: 'ship the additive shape?',
    });

    const handOver = forgeCardOf(
      'mcp__forge__tasks__wait',
      { id: 't-1', kind: 'orchestrator', detail: 'local head 4f2a1c9, cut/hand-over, repo forge' },
      result(
        JSON.stringify({
          ...RECORD,
          status: 'waiting',
          waiting: {
            kind: 'orchestrator',
            detail: 'local head 4f2a1c9, cut/hand-over, repo forge',
            on: null,
            verification: false,
            parked: false,
          },
        }),
      ),
    );
    expect(handOver?.chips, 'a hand-over draws the same chip').toEqual([
      { text: 'waiting on the orchestrator', tone: 'warn' },
    ]);
    expect(handOver?.pieces, 'the hand-over words are the wait, labelled apart').toContainEqual({
      kind: 'tag',
      text: 'the wait',
    });
    expect(handOver?.pieces).toContainEqual({
      kind: 'quote',
      text: 'local head 4f2a1c9, cut/hand-over, repo forge',
    });
  });

  it('draws the record own state word when a wait kind is unreadable', () => {
    // A field the page cannot read must keep the RECORD's state, not a
    // constant: the status here is not the wait's own, so a hardcoded
    // "waiting" would be this test's failure rather than a pass.
    const card = forgeCardOf(
      'mcp__forge__tasks__wait',
      { id: 't-1' },
      result(JSON.stringify({ ...RECORD, status: 'blocked' })),
    );
    expect(card?.chips, 'the record state, the way the family spells it').toEqual([
      { text: 'blocked', tone: 'warn' },
    ]);
  });

  it('spells its wait words the way the board spells them', () => {
    // One wait, one reading: the chat's chips must be the board's own
    // (client/src/board/view.ts), and this reads that arm out of its source so
    // the two cannot drift apart again. The dependency arm carries two
    // templates - one blocker with the board's own fallback phrase, and several
    // blockers as a count - so neither half is a value this side substituted
    // in.
    const board = readFileSync(new URL('../board/view.ts', import.meta.url), 'utf8');
    const arm = board.slice(board.indexOf('if (task.waiting_on !== null)'));
    const labels = [
      ...arm.slice(0, arm.indexOf('if (marks.')).matchAll(/label: (?:'([^']*)'|`([^`]*)`)/g),
    ].map((found) => found[1] ?? found[2] ?? '');
    // Located by shape, not position: the arm also spells the inherited-park
    // case ("waiting"), which this tool never sends.
    const onYou = labels.find((label) => label === 'waiting on you') ?? '';
    const template = labels.find((label) => label.includes('another row')) ?? '';
    const multi = labels.find((label) => label.includes('wait.on.length')) ?? '';
    const resource = labels.find((label) => label.includes('resource')) ?? '';
    const orchestratorWord = labels.find((label) => label === 'waiting on the orchestrator') ?? '';
    expect(onYou, 'the board arm was found and read').toBe('waiting on you');
    expect(template, 'the single-blocker dependency template was found').not.toBe('');
    expect(multi, 'the multi-blocker dependency template was found').not.toBe('');
    expect(resource, 'the resource word was found').toBe('waiting on a resource');
    expect(orchestratorWord, 'the orchestrator word was found').toBe('waiting on the orchestrator');
    const withBlocker = template.replace(/\$\{[^}]*\}/g, 't-9');
    const withoutBlocker = template.replace(/\$\{[^}]*\?\?\s*'([^']*)'\}/g, '$1');
    expect(withoutBlocker, "the board's own fallback phrase, read rather than assumed").not.toBe(
      template,
    );
    const chatWord = (input: Record<string, unknown>): string => {
      const card = forgeCardOf(
        'mcp__forge__tasks__wait',
        input,
        result(JSON.stringify({ ...RECORD, status: 'waiting' })),
      );
      return card?.chips?.[0]?.text ?? '';
    };
    expect(chatWord({ id: 't-1', kind: 'user' }), "the board's decision word").toBe(onYou);
    expect(
      chatWord({ id: 't-1', kind: 'dependency', on: ['t-9'] }),
      "the board's dependency word, with one blocker",
    ).toBe(withBlocker);
    expect(
      chatWord({ id: 't-1', kind: 'dependency', on: ['t-9', 't-10'] }),
      "the board's dependency word, with several blockers",
    ).toBe(multi.replace('${wait.on.length}', '2'));
    expect(
      chatWord({ id: 't-1', kind: 'dependency' }),
      "the board's dependency word, with its own fallback",
    ).toBe(withoutBlocker);
    expect(chatWord({ id: 't-1', kind: 'resource' }), "the board's resource word").toBe(resource);
    expect(chatWord({ id: 't-1', kind: 'orchestrator' }), "the board's orchestrator word").toBe(
      orchestratorWord,
    );
  });

  it('names a delete by the removed subject and counts the subtasks that went', () => {
    const deleted = (descendants: number) =>
      forgeCardOf(
        'mcp__forge__tasks__delete',
        { id: 't-1' },
        result(
          JSON.stringify({ status: 'deleted', removed: RECORD, descendants_removed: descendants }),
        ),
      );
    expect(deleted(2)?.title).toBe(RECORD.subject);
    expect(deleted(2)?.chips).toEqual([{ text: 'removed', tone: 'dim' }]);
    expect(deleted(2)?.figure, "the cascade's own count").toBe('with 2 subtasks');
    expect(deleted(1)?.figure, 'one subtask is not two subtasks').toBe('with 1 subtask');
    expect(deleted(0)?.figure, 'a leaf says nothing about subtasks').toBeNull();
  });

  it('draws a project with no schedules and no subscriptions as words too', () => {
    expect(forgeCardOf('mcp__forge__cron__list', {}, result('[]'))?.pieces).toEqual([
      { kind: 'empty', text: 'no schedules registered by this session' },
    ]);
    expect(forgeCardOf('mcp__forge__gotify__list', {}, result('[]'))?.pieces).toEqual([
      {
        kind: 'empty',
        text: 'no Gotify subscriptions - nothing from the server reaches this session',
      },
    ]);
  });

  it("lists a project's tasks as rows, each naming its own state", () => {
    const rows = [
      RECORD,
      { ...RECORD, id: 't-2', subject: 'Sweep', status: 'pending', owner: null, estimate: null },
    ];
    const card = forgeCardOf('mcp__forge__tasks__list', {}, result(JSON.stringify(rows)));
    expect(card?.title).toBe('tasks');
    expect(card?.figure).toBe('2 in flight');
    expect(itemsOf(card)).toEqual([
      {
        id: 't-1',
        state: { text: 'in progress', tone: 'info' },
        text: RECORD.subject,
        tag: null,
        when: 'orchestrator \u{b7} 2h',
      },
      {
        id: 't-2',
        state: { text: 'pending', tone: 'dim' },
        text: 'Sweep',
        tag: null,
        when: 'unclaimed',
      },
    ]);
  });

  it('draws a cut list envelope with what it withheld and how to narrow', () => {
    const envelope = {
      rows: [RECORD],
      returned: 1,
      total: 47,
      truncated: true,
      narrow: 'narrow with `owner`, `parent`, `status`, `kind` or `ready`',
    };
    const card = forgeCardOf('mcp__forge__tasks__list', {}, result(JSON.stringify(envelope)));
    expect(card?.figure, 'the figure counts what the answer carries').toBe('1 in flight');
    const said = card?.pieces.find((piece) => piece.kind === 'text');
    expect(said?.kind === 'text' ? said.text : '').toContain('showing 1 of 47');
  });

  it('reads the tasks list past the clock line the tool opens it with', () => {
    // The real result text, as `tasks__list` writes it: the `now <rfc3339>`
    // line the server pins first (crates/forge-workspace/src/mcp/tasks.rs),
    // then the pretty-printed rows array.
    const rows = [
      { ...RECORD, worked: '3h', updated_ago: '12m', marks: ['in_review'] },
      { ...RECORD, id: 't-2', subject: 'Sweep', status: 'pending', owner: null, estimate: null },
    ];
    const text = `now 2026-10-13T06:23:51.696933Z\n${JSON.stringify(rows, null, 2)}`;
    const card = forgeCardOf('mcp__forge__tasks__list', {}, result(text));
    expect(card?.title, 'the clock line does not cost the card').toBe('tasks');
    expect(card?.figure).toBe('2 in flight');
    expect(itemsOf(card)).toEqual([
      {
        id: 't-1',
        state: { text: 'in progress', tone: 'info' },
        text: RECORD.subject,
        tag: null,
        when: 'orchestrator \u{b7} 2h',
      },
      {
        id: 't-2',
        state: { text: 'pending', tone: 'dim' },
        text: 'Sweep',
        tag: null,
        when: 'unclaimed',
      },
    ]);
  });

  it('draws the withheld-row line beside the card instead of parsing it', () => {
    // The default read ends with a second text block when it left finished
    // rows out: the first block is still the clock line plus the rows
    // array, and the closing line is drawn beside the card (rule 25).
    const rows = [{ ...RECORD, worked: '3h', marks: [] }];
    const body = `now 2026-10-13T06:23:51.696933Z\n${JSON.stringify(rows, null, 2)}`;
    const withheld =
      '2 finished rows withheld by status: 1 completed, 1 canceled. Pass status: "completed" or status: "canceled" to read them.';
    const card = forgeCardOf('mcp__forge__tasks__list', {}, result(body, false, [withheld]));
    expect(card?.title, 'the extra block does not cost the card').toBe('tasks');
    expect(itemsOf(card), 'the rows still draw').toHaveLength(1);
    const drawn = (card?.pieces ?? []).flatMap((piece) =>
      piece.kind === 'text' ? [piece.text] : [],
    );
    expect(drawn, 'the closing line is shown, not dropped').toEqual([withheld]);
  });

  it('falls to the raw row for a body past the clock line that is not JSON', () => {
    // The failing half is the BODY, not the clock line - the read steps over
    // the line and the body does not parse. The helper's own null contract is
    // pinned in result-json.test.ts, which the card layer cannot see.
    expect(
      forgeCardOf(
        'mcp__forge__tasks__list',
        {},
        result('now 2026-10-13T06:23:51.696933Z\nnot json at all'),
      ),
    ).toBeNull();
  });

  it('draws a list of nothing as a row, not as an empty box', () => {
    const card = forgeCardOf('mcp__forge__tasks__list', {}, result('[]'));
    expect(card?.title).toBe('tasks');
    expect(card?.figure, 'no count for no rows').toBeNull();
    expect(card?.pieces, 'what it found nothing of, in words').toEqual([
      { kind: 'empty', text: 'no tasks in flight - anything this project declares lands here' },
    ]);
  });

  it('reads an empty board past the clock line the tool opens it with', () => {
    // The empty result in its real wire shape: the clock line, then `[]` -
    // the shortest body a read that assumes a pretty-printed array would lose.
    const card = forgeCardOf('mcp__forge__tasks__list', {}, result('now 2026-01-02T03:04:05Z\n[]'));
    expect(card?.title, 'the empty board still draws the card').toBe('tasks');
    expect(card?.figure, 'no count for no rows').toBeNull();
    expect(card?.pieces).toEqual([
      { kind: 'empty', text: 'no tasks in flight - anything this project declares lands here' },
    ]);
  });
});

describe('the cron card', () => {
  it('titles a create by its description and chips the raw expression', () => {
    const card = forgeCardOf('mcp__forge__cron__create', {}, result(JSON.stringify(ENTRY)));
    expect(card?.title, 'the description headlines the row').toBe('Morning summary');
    expect(card?.chips, 'the expression, unglossed').toEqual([
      { text: '0 9 * * *', tone: 'plain' },
    ]);
    expect(card?.figure, 'how long until it fires').toMatch(/^next /);
    expect(pairsOf(card), 'where it fires, and when, in the reader own clock').toEqual([
      ['lands in', 'this session'],
      ['next fire', expect.stringMatching(/^\d{4}-\d{2}-\d{2} \d{2}:\d{2} \(\d{2}:\d{2} UTC\)$/)],
    ]);
    expect(card?.pieces.at(-1), 'and the prompt is the quote').toEqual({
      kind: 'quote',
      text: ENTRY.prompt,
    });
  });

  it('falls back to the prompt first line when no description was given', () => {
    const bare = { ...ENTRY, description: undefined, prompt: 'Check the deploy\nand report' };
    const card = forgeCardOf('mcp__forge__cron__create', {}, result(JSON.stringify(bare)));
    expect(card?.title, 'the prompt first line headlines it').toBe('Check the deploy');
    expect(card?.pieces.at(-1), 'and the whole prompt is still the quote').toEqual({
      kind: 'quote',
      text: bare.prompt,
    });
  });

  it('reads a run-once as once, with its own time', () => {
    const once = { ...ENTRY, schedule: { once_at: '2030-01-01T09:00:00Z' } };
    const card = forgeCardOf('mcp__forge__cron__create', {}, result(JSON.stringify(once)));
    expect(card?.chips[0]?.text).toMatch(/^once · \d{4}-\d{2}-\d{2} \d{2}:\d{2}$/);
  });

  it('names a delete by the entry it removed', () => {
    const card = forgeCardOf(
      'mcp__forge__cron__delete',
      { id: 'c1' },
      result(JSON.stringify({ status: 'deleted', removed: ENTRY })),
    );
    expect(card?.title).toBe('Morning summary');
    expect(card?.chips).toEqual([{ text: 'removed', tone: 'dim' }]);
    expect(card?.pieces).toEqual([{ kind: 'kv', pairs: [['removed', '0 9 * * *']] }]);
  });

  it('lists the schedules with their expressions and next fires', () => {
    const card = forgeCardOf('mcp__forge__cron__list', {}, result(JSON.stringify([ENTRY])));
    expect(card?.title).toBe('schedules');
    expect(card?.figure).toBe('1 registered');
    expect(itemsOf(card)[0]).toMatchObject({ text: 'Morning summary', tag: '0 9 * * *' });
  });
});

describe('the gotify card', () => {
  it('draws a subscription as its own filter', () => {
    const card = forgeCardOf('mcp__forge__gotify__subscribe', {}, result(JSON.stringify(SUB)));
    expect(card?.title).toBe('watching notifications');
    expect(card?.chips, 'the apps and the floor, each as its own words').toEqual([
      { text: 'Backups, Alerts', tone: 'plain' },
      { text: 'priority \u{2265} 5', tone: 'plain' },
    ]);
    expect(card?.figure, 'a resolvable filter says nothing about the index').toBeNull();
    expect(pairsOf(card)[0]).toEqual(['subscription', '8f1c…']);
  });

  it('reports a degraded index as a field and a warning, not only a figure', () => {
    const degraded = { ...SUB, names_resolve: false };
    const card = forgeCardOf('mcp__forge__gotify__subscribe', {}, result(JSON.stringify(degraded)));
    expect(card?.figure, 'the row says the index is stale').toBe('index stale');
    expect(card?.pieces[0], 'and the body says what that costs').toMatchObject({
      kind: 'warnline',
      label: 'warning',
    });
  });

  it('names an unsubscribe by the filter that stopped', () => {
    const card = forgeCardOf(
      'mcp__forge__gotify__unsubscribe',
      { id: SUB.id },
      result(JSON.stringify({ status: 'deleted', removed: SUB })),
    );
    expect(card?.title).toBe('stopped watching');
    expect(card?.chips, 'the whole filter that stopped, as one record').toEqual([
      { text: 'Backups, Alerts \u{b7} priority \u{2265} 5', tone: 'dim' },
    ]);
  });

  it('lists subscriptions, saying any where nothing is filtered', () => {
    const any = {
      id: 'b20d0000-0000-0000-0000-000000000000',
      applications: [],
      min_priority: null,
    };
    const card = forgeCardOf('mcp__forge__gotify__list', {}, result(JSON.stringify([SUB, any])));
    expect(card?.figure).toBe('2 active');
    expect(itemsOf(card)[1], 'a filter with nothing set says so in both halves').toMatchObject({
      text: 'any application',
      tag: 'any priority',
    });
  });

  it('lists recent notifications, with an elevated priority as a word', () => {
    const rows = [
      { app: 'Backups', title: 'Nightly backup done', priority: 3, date: '2026-10-06T09:00:00Z' },
      { app: 'Alerts', title: 'Volume 3 failed', priority: 8, date: '2026-10-06T09:05:00Z' },
    ];
    const card = forgeCardOf('mcp__forge__gotify__recent', {}, result(JSON.stringify(rows)));
    expect(card?.figure).toBe('2');
    expect(itemsOf(card)[0]).toMatchObject({
      text: 'Nightly backup done',
      tag: 'Backups',
      state: null,
    });
    expect(itemsOf(card)[1]?.state, 'an elevated priority carries its own word').toEqual({
      text: 'priority 8',
      tone: 'warn',
    });
  });
});

describe('the slack card', () => {
  const subscription = (id: string, target: unknown) => ({ id, workspace: 'acme', target });

  it('draws one row per subscription, a channel by name and an id as an id', () => {
    const rows = [
      subscription('41a2', {
        kind: 'conversation',
        id: 'C1',
        name: 'granite-staging',
        mode: 'all',
      }),
      subscription('41a3', { kind: 'dm' }),
      subscription('41a4', { kind: 'mentions' }),
      subscription('41a5', { kind: 'conversation', id: 'C9', mode: 'mentions' }),
    ];
    const card = forgeCardOf('mcp__forge__slack__subscribe', {}, result(JSON.stringify(rows)));
    expect(card?.title, 'the workspace is part of the address').toBe('subscribed in acme');
    expect(card?.chips[0], 'a channel is named, with its mode').toEqual({
      text: '#granite-staging · all',
      tone: 'info',
    });
    expect(card?.chips[1]).toEqual({ text: 'DMs', tone: 'plain' });
    expect(card?.chips[2]).toEqual({ text: 'mentions', tone: 'plain' });
    expect(card?.chips[3], 'an id is never dressed as a channel').toEqual({
      text: 'C9 · mentions',
      tone: 'info',
    });
  });

  it('names a post by its channel, with its parts and ts', () => {
    const posted = {
      workspace: 'Acme',
      ts: ['1790186552.442169', '1790186552.442170'],
      conversation_name: 'granite-staging',
      parts: 2,
    };
    const card = forgeCardOf(
      'mcp__forge__slack__post',
      { conversation: 'C1', text: 'hi' },
      result(JSON.stringify(posted)),
    );
    expect(card?.title, 'the resolved workspace names where it landed').toBe(
      'posted to Acme · #granite-staging',
    );
    expect(card?.chips).toEqual([{ text: '2 parts', tone: 'plain' }]);
    expect(card?.figure).toBe('ts 1790186552.442169');
  });

  it('names a post by its channel alone when no workspace was stated', () => {
    const posted = { ts: ['1.0'], conversation_name: 'ops', parts: 1 };
    const card = forgeCardOf('mcp__forge__slack__post', {}, result(JSON.stringify(posted)));
    expect(card?.title).toBe('posted to #ops');
    expect(card?.chips, 'one part is not worth a word').toEqual([]);
  });

  it('cards a write from its input, whose result is only one word', () => {
    // `slack__edit` and `slack__react` answer with a bare acknowledgement, so
    // the subject comes from the input: the message's id, and the shortcode.
    const edited = forgeCardOf(
      'mcp__forge__slack__edit',
      { conversation: 'C1', ts: '179.1', text: 'Deploy is green now.' },
      result('updated'),
    );
    expect(edited?.title).toBe('updated a message in C1');
    expect(edited?.pieces).toEqual([{ kind: 'quote', text: 'Deploy is green now.' }]);

    const deleted = forgeCardOf(
      'mcp__forge__slack__edit',
      { conversation: 'C1', ts: '179.1', delete: true },
      result('deleted'),
    );
    expect(deleted?.title).toBe('deleted a message in C1');
    expect(deleted?.pieces, 'a deletion has no replacement body to draw').toEqual([]);

    const reacted = forgeCardOf(
      'mcp__forge__slack__react',
      { conversation: 'C1', ts: '179.1', name: 'white_check_mark' },
      result('reaction applied'),
    );
    expect(reacted?.title).toBe('reacted :white_check_mark: in C1');

    const removed = forgeCardOf(
      'mcp__forge__slack__react',
      { conversation: 'C1', ts: '179.1', name: 'x', remove: true },
      result('reaction applied'),
    );
    expect(removed?.title, 'removing is not reacting').toBe('removed :x: in C1');
  });

  it('lists pins by their text and bookmarks by their title, either fallback to the link', () => {
    const pins = forgeCardOf(
      'mcp__forge__slack__pins',
      { conversation: 'C1' },
      result(
        JSON.stringify({
          workspace: 'acme',
          pins: [{ ts: '1.0', user: 'U1', text: 'standup at 9' }],
        }),
      ),
    );
    expect(pins?.title).toBe('pins in C1 \u{b7} acme');
    expect(itemsOf(pins)[0]).toMatchObject({ text: 'standup at 9', when: 'U1' });

    const bookmarks = forgeCardOf(
      'mcp__forge__slack__bookmarks',
      { conversation: 'C1' },
      result(
        JSON.stringify({
          workspace: 'acme',
          bookmarks: [{ id: 'B1', title: null, link: 'https://runbook' }],
        }),
      ),
    );
    expect(bookmarks?.title).toBe('bookmarks in C1 \u{b7} acme');
    expect(
      itemsOf(bookmarks)[0],
      'an untitled bookmark draws the link as its own words',
    ).toMatchObject({ text: 'https://runbook' });
  });

  it('names an unsubscribe by the workspace and the target that stopped', () => {
    const removed = subscription('41a2', {
      kind: 'conversation',
      id: 'C1',
      name: 'ops',
      mode: 'all',
    });
    const card = forgeCardOf(
      'mcp__forge__slack__unsubscribe',
      { id: '41a2' },
      result(JSON.stringify({ status: 'deleted', removed })),
    );
    expect(card?.title).toBe('unsubscribed in acme');
    expect(card?.chips).toEqual([{ text: '#ops · all', tone: 'dim' }]);
  });
});

describe('the review card', () => {
  it('titles a reply by the anchor the comment sits on', () => {
    const anchor = {
      comment_id: 'c-71',
      file: 'src/chat/units.ts',
      line: 919,
      side: 'new',
      status: 'addressed',
      number: 3,
    };
    const card = forgeCardOf(
      'mcp__forge__review__reply',
      { comment_id: 'c-71', text: 'It is replay-only.' },
      result(JSON.stringify(anchor)),
    );
    expect(card?.title, 'the file and line, not the comment id').toBe(
      'replied on src/chat/units.ts:919',
    );
    expect(card?.chips).toEqual([{ text: 'addressed', tone: 'info' }]);
    expect(card?.figure).toBe('c-71');
    expect(card?.pieces[0], 'and the reply itself is the body').toEqual({
      kind: 'quote',
      text: 'It is replay-only.',
    });
  });

  it('titles a resolve the same way, with the state it reached', () => {
    const anchor = {
      comment_id: 'c-68',
      file: 'src/x.rs',
      line: 48,
      side: 'new',
      status: 'resolved',
      number: 3,
    };
    const card = forgeCardOf(
      'mcp__forge__review__resolve',
      { comment_id: 'c-68' },
      result(JSON.stringify(anchor)),
    );
    expect(card?.title).toBe('resolved src/x.rs:48');
    expect(card?.chips).toEqual([{ text: 'resolved', tone: 'ok' }]);
  });

  it('keeps every text block a result carried, not only the one the card reads', () => {
    // `review__list` appends a second block naming the other branches that
    // have reviews; a card that read block one and drew INSTEAD of the body
    // would put that sentence nowhere.
    const rows = [
      {
        review_id: 'rv-1',
        number: 1,
        summary: 'First pass',
        created_at: '2026-10-05T09:00:00Z',
        open: 0,
        addressed: 0,
        resolved: 0,
        outdated: 0,
      },
    ];
    const card = forgeCardOf(
      'mcp__forge__review__list',
      {},
      {
        content: [
          { type: 'text', text: JSON.stringify(rows) },
          { type: 'text', text: 'this project also has reviews on: work/x.' },
        ],
        is_error: false,
      },
    );

    expect(card?.title, 'the card still draws').toBe('review #1 - First pass');
    expect(card?.pieces.at(-1), 'and the block it does not read draws beside it').toEqual({
      kind: 'text',
      text: 'this project also has reviews on: work/x.',
    });
  });

  it('tallies a review detail, drawing each comment as its own block', () => {
    const comment = (id: string, file: string, status: string, turns: number) => ({
      comment_id: id,
      file,
      line: 919,
      side: 'new',
      status,
      context: ['mcp__forge__agents__send_message: { body: "message" },'],
      thread: Array.from({ length: turns }, (_held, at) => ({
        author: at === 0 ? 'you' : 'thread',
        text: at === 0 ? 'Reading this fresh' : 'Right - that is shipped',
        at: '2026-10-05T09:00:00Z',
        review: null,
      })),
    });
    const detail = {
      review_id: 'r1',
      number: 3,
      summary: 'Second pass over the card grammar',
      comments: [
        comment('c-71', 'src/chat/units.ts', 'open', 0),
        comment('c-68', 'src/chat/Inbound.svelte', 'addressed', 2),
      ],
    };
    const card = forgeCardOf(
      'mcp__forge__review__get',
      { review_id: 'r1' },
      result(JSON.stringify(detail)),
    );
    expect(card?.title, 'the tally is in the title, the way the mock draws it').toBe(
      'review #3 - 1 open, 1 addressed',
    );
    expect(card?.figure).toBe('2 comments');
    const blocks = commentsOf(card);
    expect(blocks[1], 'each comment is a block of its own').toMatchObject({
      where: 'src/chat/Inbound.svelte:919',
      side: 'new side',
      state: { text: 'addressed', tone: 'info' },
      context: ['mcp__forge__agents__send_message: { body: "message" },'],
    });
    expect(blocks[1]?.turns, 'with the thread it was argued in').toEqual([
      { author: 'you', text: 'Reading this fresh', you: true },
      { author: 'thread', text: 'Right - that is shipped', you: false },
    ]);
  });
});

describe('the agents spawn card', () => {
  it('names the thread by the label the orchestrator asked for, and says fresh or resumed', () => {
    const spawned = {
      session_id: 's-4b1e0000-0000-0000-0000-000000000000',
      tag: 'forge:thread:reviewer',
      resumed: false,
      session_choice: 'fresh',
      mcp_families: ['review', 'tasks', 'slack'],
      worktree: '/repo/.claude/worktrees/reviewer',
    };
    const card = forgeCardOf(
      'mcp__forge__agents__spawn',
      { label: 'reviewer', charter: 'review the diff', kick: 'start with the diff' },
      result(JSON.stringify(spawned)),
    );
    expect(card?.title).toBe("spawned thread 'reviewer'");
    expect(card?.chips).toEqual([
      { text: 'fresh', tone: 'plain' },
      { text: 'review, tasks, slack', tone: 'dim' },
    ]);
    expect(card?.figure, 'the session it landed on, short').toBe('s-4b1e');
    expect(pairsOf(card), 'where it landed').toEqual([
      ['worktree', '/repo/.claude/worktrees/reviewer'],
    ]);
    expect(card?.pieces.at(-1), 'and the kick it was started with').toEqual({
      kind: 'quote',
      text: 'start with the diff',
    });
  });

  it('says resumed when the label came back', () => {
    const spawned = { session_id: 's-77aa', resumed: true, session_choice: 'resumed' };
    const card = forgeCardOf(
      'mcp__forge__agents__spawn',
      { label: 'implementer', charter: 'c' },
      result(JSON.stringify(spawned)),
    );
    expect(card?.chips[0]).toEqual({ text: 'resumed', tone: 'info' });
    expect(card?.chips[1], 'no families stated means every family').toEqual({
      text: 'all families',
      tone: 'dim',
    });
  });
});

describe('the reads that draw a list or a fact', () => {
  it('lists the Gotify applications the server knows', () => {
    const card = forgeCardOf(
      'mcp__forge__gotify__apps',
      {},
      result(JSON.stringify(['Backups', 'Alerts'])),
    );
    expect(card?.title, 'the read is named by what it lists').toBe('applications');
    expect(card?.figure, 'how many the server knows').toBe('2');
    expect(
      itemsOf(card).map((item) => item.text),
      'each under its own name',
    ).toEqual(['Backups', 'Alerts']);
  });

  it('draws a Slack search as its hits, the query in the title', () => {
    const card = forgeCardOf(
      'mcp__forge__slack__search',
      { query: 'smoke test' },
      result(
        JSON.stringify({
          workspace: 'acme',
          matches: [
            {
              ts: '1.0',
              text: 'smoke test passed on 1.0.115',
              conversation: 'C1',
              conversation_name: 'deploys',
              username: 'bot',
            },
          ],
        }),
      ),
    );
    expect(card?.title, 'the query is the subject, the workspace follows').toBe(
      'search \u{b7} "smoke test" \u{b7} acme',
    );
    expect(card?.figure, 'how many hits').toBe('1 hits');
    expect(itemsOf(card)[0], 'each with its channel and its author').toMatchObject({
      text: 'smoke test passed on 1.0.115',
      tag: '#deploys',
      when: 'bot',
    });
  });

  it('lists Slack conversations, marking the ones this session watches', () => {
    const card = forgeCardOf(
      'mcp__forge__slack__list',
      {},
      result(
        JSON.stringify({
          workspace: 'acme',
          conversations: [
            { id: 'C1', name: 'ops', kind: 'public', subscribed: true, subscription_ids: ['s1'] },
            // A DM's name falls back to the partner's user id, which is an id
            // and never a channel to be dressed with a marker.
            { id: 'D1', name: 'U0AE0CBJ77G', kind: 'im', subscribed: false, subscription_ids: [] },
          ],
          subscriptions: [
            {
              id: 'e5b1aaaa-bbbb-cccc-dddd-eeeeeeeeeeee',
              workspace: 'acme',
              target: 'direct messages',
            },
          ],
        }),
      ),
    );
    expect(card?.title, 'the workspace is part of the address').toBe('conversations \u{b7} acme');
    expect(card?.figure, 'how many the filter matched').toBe('2');
    expect(itemsOf(card)[0], 'a watched channel marked and named').toMatchObject({
      text: '#ops',
      tag: 'public',
      state: { text: 'watching', tone: 'ok' },
    });
    expect(itemsOf(card)[1], 'a user id is left as the id it is').toMatchObject({
      text: 'U0AE0CBJ77G',
    });
    // The class subscriptions cover no conversation row, and their ids are the
    // only handles `slack__unsubscribe` takes for them: the card carries both.
    expect(
      pairsOf(card)[0],
      'the class subscription draws with the handle it is removed by',
    ).toEqual(['also watching', 'direct messages (e5b1\u{2026})']);
  });

  it('draws a Slack user as its own facts', () => {
    const card = forgeCardOf(
      'mcp__forge__slack__user',
      { user: 'U1' },
      result(
        JSON.stringify({
          workspace: 'acme',
          id: 'U1',
          name: 'alex',
          real_name: 'Alex Doe',
          tz: 'Asia/Kolkata',
        }),
      ),
    );
    expect(card?.title, 'the handle the row knows it by').toBe('user alex');
    expect(pairsOf(card), 'and the facts the workspace reported').toEqual([
      ['real name', 'Alex Doe'],
      ['tz', 'Asia/Kolkata'],
    ]);
    expect(card?.figure, 'a user is not a count').toBeNull();
  });

  it('draws the newest review by its number, tally and date, older rounds under it', () => {
    const review = (number: number, summary: string, open: number, addressed: number) => ({
      review_id: `rv-${String(number)}`,
      number,
      summary,
      created_at: '2026-10-05T09:00:00Z',
      comment_count: open + addressed,
      open,
      addressed,
      resolved: 0,
      outdated: 0,
    });

    const card = forgeCardOf(
      'mcp__forge__review__list',
      {},
      result(
        JSON.stringify([
          review(3, 'Second pass over the card grammar', 4, 3),
          review(2, 'First pass', 0, 0),
        ]),
      ),
    );
    expect(card?.title, 'the newest, by number and summary').toBe(
      'review #3 - Second pass over the card grammar',
    );
    expect(card?.chips, 'its tally as chips').toEqual([
      { text: '4 open', tone: 'bad' },
      { text: '3 addressed', tone: 'info' },
    ]);
    expect(card?.figure, 'when it was written, as a month and a day').toMatch(/^[a-z]{3} \d{1,2}$/);
    expect(itemsOf(card)[0], 'and the rounds under it').toMatchObject({
      text: 'First pass',
      tag: '#2',
    });

    const none = forgeCardOf('mcp__forge__review__list', {}, result('[]'));
    expect(none?.pieces, 'and no reviews says so rather than drawing an empty box').toEqual([
      { kind: 'empty', text: 'no reviews on this branch' },
    ]);
  });
});

describe('the thread lifecycle cards', () => {
  it('names an update by its label and chips the fields the server wrote', () => {
    // The result carries the field NAMES, not their new values, so the row
    // says what moved and never what it moved to.
    const card = forgeCardOf(
      'mcp__forge__agents__update',
      { label: 'card-smoke', kick: 'stand down' },
      result(JSON.stringify({ label: 'card-smoke', updated: ['kick', 'resume_kick'] })),
    );
    expect(card?.title, 'the thread, by the label the orchestrator asked for').toBe(
      "updated thread 'card-smoke'",
    );
    expect(card?.chips, 'the field names as the server spells them').toEqual([
      { text: 'kick', tone: 'plain' },
      { text: 'resume_kick', tone: 'plain' },
    ]);
    expect(card?.figure, 'when the fields take effect').toBe('next respawn');
  });

  it('draws capacity as its two numbers and the proportion between them', () => {
    const card = forgeCardOf(
      'mcp__forge__agents__capacity',
      {},
      result(
        JSON.stringify({
          project: 'forge',
          cap: 8,
          live: 7,
          available: 1,
          cap_source: 'max_threads',
        }),
      ),
    );
    expect(card?.title).toBe('thread capacity');
    expect(card?.chips, 'both numbers, each in its own words').toEqual([
      { text: '7 live', tone: 'plain' },
      { text: 'cap 8 \u{b7} forge.toml', tone: 'dim' },
    ]);
    expect(card?.figure).toBe('1 free');
    expect(card?.meter, 'the bar is the chips drawn, never their substitute').toEqual({
      fill: 7,
      of: 8,
    });
    expect(pairsOf(card), 'where the default came from, as the server names it').toEqual([
      ['project', 'forge'],
      ['cap source', 'max_threads'],
    ]);
  });

  it('names a despawn by the thread it closed', () => {
    const card = forgeCardOf(
      'mcp__forge__agents__despawn',
      { label: 'card-smoke' },
      result(JSON.stringify({ status: 'despawned' })),
    );
    expect(card?.title).toBe("closed thread 'card-smoke'");
    expect(card?.chips).toEqual([{ text: 'worktree removed', tone: 'dim' }]);
    expect(card?.pieces, 'a clean despawn carries no text').toEqual([]);
  });

  it('keeps what a despawn could not clean as its warnings, and drops the chip that lies', () => {
    const branch = forgeCardOf(
      'mcp__forge__agents__despawn',
      { label: 'card-smoke' },
      result(
        JSON.stringify({
          status: 'despawned',
          branch_cleanup_warning: "branch 'worktree-w1' kept: 2 commits",
        }),
      ),
    );
    expect(branch?.title, 'the thread it closed').toBe("closed thread 'card-smoke'");
    expect(branch?.pieces, 'the branch it could not clean, labelled as the branch').toEqual([
      { kind: 'warnline', label: 'branch', text: "branch 'worktree-w1' kept: 2 commits" },
    ]);
    expect(branch?.chips, 'a kept branch still had its worktree removed').toEqual([
      { text: 'worktree removed', tone: 'dim' },
    ]);

    // The other field, and the one that contradicts the chip: a worktree the
    // teardown could not remove.
    const worktree = forgeCardOf(
      'mcp__forge__agents__despawn',
      { label: 'card-smoke' },
      result(
        JSON.stringify({
          status: 'despawned',
          worktree_cleanup_warning: 'the directory lingers',
        }),
      ),
    );
    expect(worktree?.pieces, 'the other warning field, under its own label').toEqual([
      { kind: 'warnline', label: 'worktree', text: 'the directory lingers' },
    ]);
    expect(worktree?.chips, 'and the chip goes with it').toEqual([]);
  });

  it('draws a call still out from its own input, saying the wait it is in', () => {
    // The dock holds a Slack write until the user answers, and an approval
    // prompt nobody has answered is the one thing the row must not hide.
    const posting = forgeCardOf(
      'mcp__forge__slack__post',
      { conversation: 'C1', text: 'Deploy is green.' },
      undefined,
    );
    expect(posting?.title, 'where it would land, from the id alone').toBe('posting to C1');
    expect(posting?.chips).toEqual([{ text: 'waiting for your approval', tone: 'warn' }]);
    expect(posting?.pieces, 'and the draft, which is what is being asked about').toEqual([
      { kind: 'quote', text: 'Deploy is green.' },
    ]);

    const spawning = forgeCardOf(
      'mcp__forge__agents__spawn',
      { label: 'reviewer', charter: 'be terse' },
      undefined,
    );
    expect(spawning?.title).toBe('spawning reviewer');
    expect(spawning?.pieces.at(-1)).toEqual({ kind: 'quote', text: 'be terse' });

    expect(
      forgeCardOf('mcp__forge__tasks__list', {}, undefined),
      'a verb with nothing to say before it answers',
    ).toBeNull();
    const creating = forgeCardOf(
      'mcp__forge__tasks__create',
      { subject: 'Draft the cron card copy', status: 'pending' },
      undefined,
    );
    expect(creating?.title, 'a call still out says what it is making').toBe(
      'Draft the cron card copy',
    );
    expect(creating?.chips, 'and the state it is making it in').toEqual([
      { text: 'pending', tone: 'dim' },
    ]);
  });

  it('says a refused despawn on the row, since the call itself answered cleanly', () => {
    // The blocked shape is a RESULT, not a tool error: nothing failed, and the
    // reason is still the one thing a reader acts on.
    const card = forgeCardOf(
      'mcp__forge__agents__despawn',
      { label: 'implementer' },
      result(JSON.stringify({ status: 'blocked', reason: '3 uncommitted files' })),
    );
    expect(card?.title).toBe("thread 'implementer' still live");
    expect(card?.tail, 'the reason rides the row').toEqual({
      text: '3 uncommitted files',
      tone: 'warn',
    });
    expect(card?.figure, 'no figures for a refusal').toBeNull();
    expect(card?.pieces[0], 'and the body keeps it in words').toMatchObject({
      kind: 'warnline',
      label: 'blocked',
    });
  });
});

describe('the voice card', () => {
  it('titles the row by the utterance and says what became of it', () => {
    const card = forgeCardOf(
      'mcp__forge__voice__say',
      { text: 'The build is green and the branch is pushed.' },
      result('spoken: queued'),
    );
    expect(card?.title, 'the words spoken, not the tool').toBe(
      'speaking \u{b7} The build is green and the branch is pushed.',
    );
    expect(card?.chips, "the result's own word").toEqual([{ text: 'spoken: queued', tone: 'ok' }]);
    expect(card?.pieces, 'and the whole utterance, which the closed row ellipsises').toEqual([
      { kind: 'quote', text: 'The build is green and the branch is pushed.' },
    ]);
  });

  it('chips a say nobody heard as the refusal it is', () => {
    const card = forgeCardOf('mcp__forge__voice__say', { text: 'Hello.' }, result('no listener'));
    expect(card?.chips).toEqual([{ text: 'no listener', tone: 'warn' }]);
  });

  it('titles a say still out by the utterance it is speaking', () => {
    expect(
      forgeRowTitle('mcp__forge__voice__say', { text: 'One moment.' }, 'pending'),
      'a call still out names what it is saying',
    ).toBe('speaking \u{b7} One moment.');
  });
});
