import { describe, expect, it } from 'vitest';

import { chosenAfterPop, railEntry, railOnTop } from './rail-history';

describe('the covering rail takes a history step', () => {
  it('pushes its side over whatever the entry held', () => {
    expect(railEntry({ scroll: 12 })).toEqual({ scroll: 12, forgeRail: 'left' });
    expect(railEntry(null)).toEqual({ forgeRail: 'left' });
    expect(railEntry({}, 'palette'), 'the palette rides the same channel').toEqual({
      forgeRail: 'palette',
    });
    expect(railOnTop({ forgeRail: 'palette' })).toBe('palette');
  });

  it('drops the file prompt history keys while keeping the rest', () => {
    expect(
      railEntry({
        scroll: 12,
        forgeFilePrompt: true,
        forgeFilePromptToken: 4,
      }),
      'the rail entry copied the file prompt history keys forward',
    ).toEqual({ scroll: 12, forgeRail: 'left' });
  });

  it('reads back only its own side', () => {
    expect(railOnTop({ forgeRail: 'left' })).toBe('left');
    // A route entry, a foreign flag and a malformed one are all "not ours".
    expect(railOnTop({ forgeRail: 'top' })).toBeNull();
    expect(railOnTop({ other: true })).toBeNull();
    expect(railOnTop(null)).toBeNull();
  });

  it('says what a pop leaves the rail showing', () => {
    const cases: {
      name: string;
      entry: Record<string, unknown>;
      prev: 'left' | null;
      next: 'left' | null;
      expected: { left: boolean } | null;
    }[] = [
      {
        name: 'lands on the rail by showing it',
        entry: { forgeRail: 'left' },
        prev: null,
        next: null,
        expected: { left: true },
      },
      {
        name: 'keeps a closed rail closed as a press walks past its entry',
        entry: { forgeRail: 'left' },
        prev: 'left',
        next: 'left',
        expected: { left: false },
      },
      {
        name: 'closes it when the pop leaves the entry it opened',
        entry: {},
        prev: 'left',
        next: null,
        expected: { left: false },
      },
      {
        name: 'says nothing for a pop that landed on someone else entirely',
        entry: {},
        prev: null,
        next: null,
        expected: null,
      },
    ];
    for (const c of cases) {
      expect(chosenAfterPop(c.entry, c.prev, c.next), c.name).toEqual(c.expected);
    }
    // A route entry with no rail of ours left: the rail is already away.
    expect(chosenAfterPop({ other: true }, null, null), 'a foreign entry').toBeNull();
  });
});
