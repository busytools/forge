import { describe, expect, it } from 'vitest';

import { vaultVerb } from './vault-verbs';

describe('vaultVerb', () => {
  const table: [string, string, boolean][] = [
    ['vault__search', 'search', false],
    ['vault__get', 'read', false],
    ['vault__create', 'create', false],
    ['vault__update', 'update', false],
    ['vault__trash', 'trash', true],
    ['vault__restore', 'restore', false],
    ['vault__fill', 'fill', false],
    ['vault__attachment_get', 'save file', false],
    ['vault__attachment_put', 'upload', false],
    ['vault__folder_list', 'list folders', false],
    ['vault__folder_create', 'new folder', false],
    ['vault__folder_update', 'rename folder', false],
    ['vault__folder_delete', 'delete folder', true],
  ];
  it('gives every vault tool a human word and its tone', () => {
    for (const [tool, label, destructive] of table) {
      expect(vaultVerb(tool), tool).toEqual({ label, destructive });
    }
  });
  it('reads an unknown tool as its own words, never the wire prefix', () => {
    expect(vaultVerb('vault__totp_code')).toEqual({ label: 'totp code', destructive: false });
  });
  it('draws no word for an empty tool name', () => {
    expect(vaultVerb('')).toEqual({ label: '', destructive: false });
  });
  it('never reads a prototype key as a tool word', () => {
    const cases: [string, string][] = [
      ['constructor', 'constructor'],
      ['toString', 'toString'],
      ['__proto__', 'proto'],
      ['hasOwnProperty', 'hasOwnProperty'],
    ];
    for (const [tool, label] of cases) {
      expect(vaultVerb(tool), tool).toEqual({ label, destructive: false });
    }
  });
  it('trims a padded tool name before the lookup and the prefix strip', () => {
    expect(vaultVerb(' vault__get ')).toEqual({ label: 'read', destructive: false });
    expect(vaultVerb(' vault__trash ')).toEqual({ label: 'trash', destructive: true });
    expect(vaultVerb('   ')).toEqual({ label: '', destructive: false });
  });
});
