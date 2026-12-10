import { describe, expect, it } from 'vitest';

import { settingsDocumentFrom } from './settings';

describe('the settings frame', () => {
  it('narrows a document into its areas, paths and string values', () => {
    const document = settingsDocumentFrom({
      areas: [
        {
          id: 'client',
          keys: [
            { path: 'client.mark', kind: 'string', value: 'klin' },
            { path: 'client.port', kind: 'number', value: 8790 },
          ],
        },
      ],
    });
    expect(document, 'a well-formed frame narrows').not.toBeNull();
    expect(document?.areas).toHaveLength(1);
    expect(document?.areas[0]?.keys).toEqual([{ path: 'client.mark', value: 'klin' }]);
  });

  it('drops a value that is not a string, whatever its kind names', () => {
    const document = settingsDocumentFrom({
      areas: [
        {
          id: 'a',
          keys: [
            { path: 'a.list', kind: 'list', value: ['x'] },
            { path: 'a.table', kind: 'table', value: { k: 'v' } },
            { path: 'a.unset', kind: 'string', value: null },
            { path: 'a.shape', kind: 'shape', value: { deep: 1 } },
            null,
            { kind: 'string', value: 'no path' },
          ],
        },
      ],
    });
    expect(document?.areas[0]?.keys, 'a non-string value is not a client axis').toEqual([]);
  });

  it('answers null for a frame that is not an object', () => {
    expect(settingsDocumentFrom('not a document')).toBeNull();
    expect(settingsDocumentFrom([1, 2])).toBeNull();
  });

  it('answers null for a frame whose areas cannot be read', () => {
    expect(
      settingsDocumentFrom({ areas: 'not a list' }),
      'a malformed areas list is a failed read, not a config that declares nothing',
    ).toBeNull();
    expect(
      settingsDocumentFrom({ areas: [null] }),
      'and so is an area that is not an object',
    ).toBeNull();
  });
});
