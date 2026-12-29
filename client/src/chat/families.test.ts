import { describe, expect, it } from 'vitest';

import { familyOf, forgeToolName, iconOf, isEdit, rowOf, taskStatus } from './families';

describe('the row a call is summarised under', () => {
  it('keys a family tool on its family', () => {
    expect(rowOf('Read')).toEqual({ kind: 'family', family: 'read' });
    expect(familyOf('Grep')).toBe('search');
  });

  it('gives every mutation the one edit row', () => {
    // The wire's own answer gives each of the tools a row of its own,
    // which draws two rows both reading `edit` with the second out of order
    // behind the first.
    for (const name of ['Edit', 'Write', 'MultiEdit', 'NotebookEdit']) {
      expect(rowOf(name), `${name} is a mutation`).toEqual({ kind: 'family', family: 'edit' });
    }
  });

  /**
   * **`Move` draws the edit row without being a mutation** (#1188). The row
   * and the glyph are the edits'; the mutation predicate is not, because it
   * also decides which calls open by default and which draw a diff - and a
   * move carries a source and a destination, neither of them a body.
   */
  it('draws a Move as an edit without claiming the mutation predicate', () => {
    expect(rowOf('Move'), "the row is the edits'").toEqual({ kind: 'family', family: 'edit' });
    expect(iconOf(rowOf('Move')), 'and so is the glyph').toBe('edit');
    expect(isEdit('Move'), 'but it is not a mutation, which opens and diffs').toBe(false);
    // The worktree tools keep their own family; only `Move`'s entry was wrong.
    for (const name of ['EnterWorktree', 'ExitWorktree']) {
      expect(rowOf(name), `${name} is a worktree call`).toEqual({
        kind: 'family',
        family: 'worktree',
      });
    }
  });

  it('keys an unknown MCP call to the mcp row', () => {
    // A server's name is known only at runtime, and a row draws the mcp glyph
    // rather than the server: two servers are two rows of one kind.
    expect(rowOf('mcp__otherserver__thing')).toEqual({ kind: 'mcp' });
  });

  it('gives the browser tools their own row and globe', () => {
    // The sessions drive the server's own browser, so the row names what it
    // drives rather than the driver's server that carried it - and a browser
    // call is one whatever server the name wore.
    for (const name of [
      'mcp__playwright__browser_click',
      'mcp__playwright__browser_navigate',
      'browser_snapshot',
      'browser_hand_off',
    ]) {
      expect(rowOf(name), `${name} is a browser call`).toEqual({ kind: 'browser' });
      expect(iconOf(rowOf(name)), `${name} draws the globe`).toBe('web');
    }
    // A tool merely NAMING the browser is not one.
    expect(rowOf('mcp__otherserver__browsing')).toEqual({ kind: 'mcp' });
  });

  it('gives the systemone decisions their own row and fork', () => {
    // The three decisions are the one MCP group with a class of its own: a
    // reader scanning for what the session decided must not find them mixed
    // among the cron and peer calls that share the forge server.
    for (const name of ['systemone__ask_noul', 'systemone__ask_choice', 'systemone__ask_score']) {
      expect(rowOf(name), `${name} is a decision call`).toEqual({ kind: 'systemone' });
      expect(iconOf(rowOf(name)), `${name} draws the fork`).toBe('decide');
    }
  });

  it('keys a forge family tool to its own family and glyph', () => {
    // The family is the first segment under the server, read by name rather
    // than listed: a family the server grows arrives here by being called.
    // `agents__handoff` is the one exception, named in `forgeFamilyOf`.
    for (const [name, family, glyph] of [
      ['tasks__update', 'tasks', 'tasks'],
      ['cron__create', 'cron', 'schedules'],
      ['gotify__subscribe', 'gotify', 'gotify'],
      ['slack__post', 'slack', 'slack'],
      ['review__reply', 'review', 'review'],
      ['agents__spawn', 'agents', 'subagents'],
      ['agents__handoff', 'handoff', 'handoff'],
      ['documents__hand_off', 'documents', 'file'],
      ['settings__get', 'settings', 'settings'],
      ['settings__set', 'settings', 'settings'],
      ['terminal__open', 'terminal', 'square-terminal'],
      ['terminal__run', 'terminal', 'square-terminal'],
      ['vault__create', 'vault', 'vault'],
      ['vault__folder_list', 'vault', 'vault'],
      ['voice__say', 'voice', 'sound'],
    ] as const) {
      expect(rowOf(name), `${name} is a forge family call`).toEqual({ kind: 'forge', family });
      expect(iconOf(rowOf(name)), `${name} draws its family glyph`).toBe(glyph);
    }
    // The class is the three decision names, not the family prefix: a future
    // `systemone__*` tool that is not one of the decisions draws as a plain
    // call rather than a decision.
    expect(rowOf('systemone__something_else')).toEqual({ kind: 'family', family: 'tool' });
  });

  it('reads a legacy mcp__forge__ tool name the same way on replay', () => {
    // A transcript recorded before forge tools became bare names carries the
    // in-process MCP server prefix on every call; replay resolves it to the
    // same tool and row as the bare spelling.
    const legacy: [string, ReturnType<typeof rowOf>][] = [
      ['mcp__forge__tasks__update', { kind: 'forge', family: 'tasks' }],
      ['mcp__forge__browser_navigate', { kind: 'browser' }],
      ['mcp__forge__systemone__ask_noul', { kind: 'systemone' }],
      ['mcp__forge__agents__handoff', { kind: 'forge', family: 'handoff' }],
      ['mcp__forge__vault__folder_list', { kind: 'forge', family: 'vault' }],
      ['mcp__forge__systemone__something_else', { kind: 'mcp' }],
      ['mcp__otherserver__thing', { kind: 'mcp' }],
    ];
    for (const [name, row] of legacy) {
      expect(rowOf(name), `${name} classifies as it did before the move`).toEqual(row);
    }
    expect(forgeToolName('mcp__forge__tasks__update'), 'the legacy prefix resolves').toBe(
      'tasks__update',
    );
    expect(forgeToolName('tasks__update'), 'the bare name is its own tool name').toBe(
      'tasks__update',
    );
    expect(forgeToolName('browser_navigate'), 'the bare browser name is forge own').toBe(
      'browser_navigate',
    );
    expect(forgeToolName('mcp__otherserver__thing'), 'another server keeps its prefix').toBeNull();
    expect(forgeToolName('Read'), 'a built-in is not a forge tool').toBeNull();
  });

  it('draws a tool the table has no row for as the generic one', () => {
    expect(rowOf('brand_new_tool')).toEqual({ kind: 'family', family: 'tool' });
    expect(rowOf('Monitor')).toEqual({ kind: 'family', family: 'tool' });
  });

  it('names the sprite each row draws', () => {
    expect(iconOf(rowOf('Read'))).toBe('read');
    expect(iconOf(rowOf('Edit'))).toBe('edit');
    expect(iconOf(rowOf('mcp__otherserver__thing'))).toBe('mcp');
    expect(iconOf(rowOf('brand_new_tool'))).toBe('tool');
    // Three families draw a symbol of a nearer name than their own: the boxed
    // terminal, the settings gear and the git branch - the family words name
    // no sprite.
    expect(iconOf(rowOf('Bash'))).toBe('square-terminal');
    expect(iconOf(rowOf('Config'))).toBe('settings');
    expect(iconOf(rowOf('EnterWorktree'))).toBe('git');
  });
});

describe('the status word a task frame carries', () => {
  it('reads the words the wire sends as the statuses a row draws', () => {
    // The wire says `running` where the row says in progress, and `stopped` is
    // its word for a graceful cancel, which draws as the kill it is.
    expect(taskStatus('running')).toBe('in_progress');
    expect(taskStatus('completed')).toBe('completed');
    expect(taskStatus('failed')).toBe('failed');
    expect(taskStatus('killed')).toBe('killed');
    expect(taskStatus('stopped')).toBe('killed');
  });

  it('gives back nothing for a word it does not know, rather than a guess', () => {
    // `completed` is the guess that would look right and be wrong: the caller
    // keeps the status the call already had.
    expect(taskStatus('half-done')).toBeNull();
    expect(taskStatus(null)).toBeNull();
  });
});
