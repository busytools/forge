import { describe, expect, it } from 'vitest';

import {
  bodyPayload,
  bucketOf,
  isToolSearch,
  keywordSuffix,
  loadedNames,
  queryHeadline,
  selectTitle,
  shortName,
  type ToolSearchBody,
} from './toolsearch';

describe('whether a call is the deferred tool search', () => {
  const cases: { why: string; name: string; expected: boolean }[] = [
    { why: 'ToolSearch is the tool-search name', name: 'ToolSearch', expected: true },
    {
      why: 'the regex tool name is a tool search',
      name: 'tool_search_tool_regex',
      expected: true,
    },
    {
      why: 'the bm25 tool name is a tool search',
      name: 'tool_search_tool_bm25',
      expected: true,
    },
    { why: 'Read is not a tool search', name: 'Read', expected: false },
    { why: 'advisor is not a tool search', name: 'advisor', expected: false },
    {
      why: 'an MCP tool name is not a tool search',
      name: 'mcp__forge__vault__get',
      expected: false,
    },
  ];

  it.each(cases)('$why', ({ why, name, expected }) => {
    expect(isToolSearch(name), why).toBe(expected);
  });
});

describe('short tool names and the buckets a long list counts them under', () => {
  const cases: { why: string; wire: string; short: string; bucket: string }[] = [
    {
      why: 'a forge family and its verb',
      wire: 'mcp__forge__vault__get',
      short: 'vault get',
      bucket: 'vault',
    },
    {
      why: 'a forge family outside the card set',
      wire: 'mcp__forge__peers__list',
      short: 'peers list',
      bucket: 'peers',
    },
    {
      why: 'systemone keeps its own family',
      wire: 'mcp__forge__systemone__ask_noul',
      short: 'systemone ask_noul',
      bucket: 'systemone',
    },
    {
      why: 'the underscore browser spelling',
      wire: 'mcp__forge__browser_navigate',
      short: 'browser navigate',
      bucket: 'browser',
    },
    {
      why: 'the older double-underscore browser spelling',
      wire: 'mcp__forge__browser__navigate',
      short: 'browser navigate',
      bucket: 'browser',
    },
    {
      why: 'another server keeps its own name',
      wire: 'mcp__busymail__search',
      short: 'busymail search',
      bucket: 'busymail',
    },
    {
      why: 'a bare tool name is unchanged',
      wire: 'SendMessage',
      short: 'SendMessage',
      bucket: 'SendMessage',
    },
    {
      why: 'a forge tool with no family segment reads under forge',
      wire: 'mcp__forge__odd',
      short: 'forge odd',
      bucket: 'forge',
    },
    {
      why: 'a forge tool with an empty segment before its verb falls back to the wire name',
      wire: 'mcp__forge____get',
      short: 'mcp__forge____get',
      bucket: 'mcp__forge____get',
    },
    {
      why: 'another server with an empty tool segment falls back to the wire name',
      wire: 'mcp__busymail____',
      short: 'mcp__busymail____',
      bucket: 'mcp__busymail____',
    },
    {
      why: 'a forge family with an empty verb falls back to the wire name',
      wire: 'mcp__forge__vault__',
      short: 'mcp__forge__vault__',
      bucket: 'mcp__forge__vault__',
    },
    {
      why: 'a forge tool with no tool segment falls back to the wire name',
      wire: 'mcp__forge__',
      short: 'mcp__forge__',
      bucket: 'mcp__forge__',
    },
  ];

  it.each(cases)('$why', ({ why, wire, short, bucket }) => {
    expect(shortName(wire), why).toBe(short);
    expect(bucketOf(wire), why).toBe(bucket);
  });
});

describe('the row title a tool-search query gives', () => {
  const cases: { why: string; query: string; title: string }[] = [
    {
      why: 'one select tool is singular',
      query: 'select:mcp__forge__vault__get',
      title: 'select 1 tool \u{b7} vault get',
    },
    {
      why: 'two vault tools group under one family in query order',
      query: 'select:mcp__forge__vault__get,mcp__forge__vault__search',
      title: 'select 2 tools \u{b7} vault get, search',
    },
    {
      why: 'an agents pair groups under its family',
      query: 'select:mcp__forge__agents__send_message,mcp__forge__agents__whoami',
      title: 'select 2 tools \u{b7} agents send_message, whoami',
    },
    {
      why: 'three tasks verbs stay in query order',
      query: 'select:mcp__forge__tasks__list,mcp__forge__tasks__get,mcp__forge__tasks__update',
      title: 'select 3 tools \u{b7} tasks list, get, update',
    },
    {
      why: 'bare tools join as one comma group',
      query: 'select:SendMessage,WebSearch',
      title: 'select 2 tools \u{b7} SendMessage, WebSearch',
    },
    {
      why: 'two groups join with a middle dot',
      query: 'select:mcp__busymail__search,mcp__forge__vault__get',
      title: 'select 2 tools \u{b7} busymail search \u{b7} vault get',
    },
    {
      why: 'six tools across two families show both groups by name',
      query:
        'select:mcp__forge__vault__search,mcp__forge__vault__get,mcp__forge__vault__fill,mcp__forge__browser_navigate,mcp__forge__browser__snapshot,mcp__forge__browser_hand_off',
      title:
        'select 6 tools \u{b7} vault search, get, fill \u{b7} browser navigate, snapshot, hand_off',
    },
    {
      why: 'a family that reappears merges into its first group',
      query: 'select:mcp__forge__tasks__list,mcp__forge__vault__get,mcp__forge__tasks__get',
      title: 'select 3 tools \u{b7} tasks list, get \u{b7} vault get',
    },
    {
      why: 'a bare group before a family stays in first-appearance order',
      query: 'select:SendMessage,mcp__forge__vault__get,WebSearch',
      title: 'select 3 tools \u{b7} SendMessage, WebSearch \u{b7} vault get',
    },
    {
      why: 'six tools is still the name list',
      query:
        'select:mcp__forge__vault__get,mcp__forge__vault__search,mcp__forge__vault__fill,mcp__forge__tasks__list,mcp__forge__tasks__get,mcp__forge__tasks__update',
      title: 'select 6 tools \u{b7} vault get, search, fill \u{b7} tasks list, get, update',
    },
    {
      why: 'seven tools crosses to bucket counts',
      query:
        'select:mcp__forge__vault__get,mcp__forge__vault__search,mcp__forge__vault__fill,mcp__forge__tasks__list,mcp__forge__tasks__get,mcp__forge__tasks__update,mcp__forge__tasks__approve',
      title: 'select 7 tools \u{b7} vault 3, tasks 4',
    },
    {
      why: 'the seven-tool mock row counts tasks, cron and agents in first-appearance order',
      query:
        'select:mcp__forge__tasks__list,mcp__forge__tasks__get,mcp__forge__tasks__update,mcp__forge__cron__list,mcp__forge__agents__list,mcp__forge__agents__send_message,mcp__forge__agents__despawn',
      title: 'select 7 tools \u{b7} tasks 3, cron 1, agents 3',
    },
    {
      why: 'the eight-tool mock row counts tasks, agents and cron',
      query:
        'select:mcp__forge__tasks__list,mcp__forge__tasks__get,mcp__forge__tasks__update,mcp__forge__tasks__approve,mcp__forge__agents__list,mcp__forge__agents__send_message,mcp__forge__agents__despawn,mcp__forge__cron__list',
      title: 'select 8 tools \u{b7} tasks 4, agents 3, cron 1',
    },
    {
      why: 'the thirteen-tool mock row counts cron, tasks, agents and systemone',
      query:
        'select:mcp__forge__cron__create,mcp__forge__cron__list,mcp__forge__tasks__list,mcp__forge__tasks__get,mcp__forge__tasks__update,mcp__forge__tasks__approve,mcp__forge__agents__list,mcp__forge__agents__send_message,mcp__forge__agents__despawn,mcp__forge__agents__whoami,mcp__forge__systemone__ask_noul,mcp__forge__systemone__ask_choice,mcp__forge__systemone__ask_score',
      title: 'select 13 tools \u{b7} cron 2, tasks 4, agents 4, systemone 3',
    },
    {
      why: 'the fourteen-tool mock row counts systemone, browser and vault',
      query:
        'select:mcp__forge__systemone__ask_noul,mcp__forge__systemone__ask_choice,mcp__forge__systemone__ask_score,mcp__forge__browser_navigate,mcp__forge__browser__snapshot,mcp__forge__browser_hand_off,mcp__forge__browser_click,mcp__forge__browser_type,mcp__forge__browser_scroll,mcp__forge__browser_tabs,mcp__forge__browser_screenshot,mcp__forge__browser__wait,mcp__forge__vault__get,mcp__forge__vault__search',
      title: 'select 14 tools \u{b7} systemone 3, browser 9, vault 2',
    },
    {
      why: 'a long list counts bare and other-server buckets by their own names',
      query:
        'select:mcp__forge__vault__get,mcp__forge__vault__search,SendMessage,mcp__busymail__search,WebFetch,Read,Bash',
      title: 'select 7 tools \u{b7} vault 2, SendMessage 1, busymail 1, WebFetch 1, Read 1, Bash 1',
    },
    {
      why: 'a padded select query trims its edges',
      query: '  select:mcp__forge__vault__get,mcp__forge__vault__search  ',
      title: 'select 2 tools \u{b7} vault get, search',
    },
    {
      why: 'a keyword search quotes the query as typed',
      query: 'busymail',
      title: "tool search \u{b7} 'busymail'",
    },
    {
      why: 'a padded keyword search trims its edges',
      query: '  busymail  ',
      title: "tool search \u{b7} 'busymail'",
    },
    {
      why: 'a multi-word keyword search keeps its inner spacing',
      query: '  tasks  update  ',
      title: "tool search \u{b7} 'tasks  update'",
    },
    {
      why: 'a required term keeps its plus',
      query: '+forge vault fill vault search',
      title: "tool search \u{b7} '+forge vault fill vault search'",
    },
    {
      why: 'a quote inside the query is drawn as typed without escaping',
      query: "don't",
      title: "tool search \u{b7} 'don't'",
    },
    {
      why: 'an empty query falls back to the tool name',
      query: '',
      title: 'ToolSearch',
    },
    {
      why: 'a whitespace query falls back to the tool name',
      query: '   ',
      title: 'ToolSearch',
    },
    {
      why: 'a select: with no names draws the keyword form',
      query: 'select:',
      title: "tool search \u{b7} 'select:'",
    },
    {
      why: 'a select: naming only empty entries draws the keyword form',
      query: 'select: , ,',
      title: "tool search \u{b7} 'select: , ,'",
    },
  ];

  it.each(cases)('$why', ({ why, query, title }) => {
    expect(queryHeadline(query), why).toBe(title);
  });
});

describe('the row title a settled select call gives', () => {
  const cases: { why: string; asked: string[]; loaded: string[]; title: string }[] = [
    {
      why: 'all loaded reads the loaded names in result order',
      asked: ['mcp__forge__vault__get', 'mcp__forge__vault__search'],
      loaded: ['mcp__forge__vault__search', 'mcp__forge__vault__get'],
      title: 'loaded 2 tools \u{b7} vault search, get',
    },
    {
      why: 'one loaded is singular',
      asked: ['mcp__forge__vault__get'],
      loaded: ['mcp__forge__vault__get'],
      title: 'loaded 1 tool \u{b7} vault get',
    },
    {
      why: 'a partial load reads loaded of asked',
      asked: ['mcp__forge__tasks__approve', 'mcp__forge__tasks__list'],
      loaded: ['mcp__forge__tasks__list'],
      title: 'loaded 1 of 2 tools \u{b7} tasks list',
    },
    {
      why: 'two of three loaded counts both sides',
      asked: ['mcp__forge__tasks__list', 'mcp__forge__tasks__get', 'mcp__forge__tasks__update'],
      loaded: ['mcp__forge__tasks__list', 'mcp__forge__tasks__get'],
      title: 'loaded 2 of 3 tools \u{b7} tasks list, get',
    },
    {
      why: 'none loaded names what was asked',
      asked: ['mcp__forge__tasks__approve', 'mcp__forge__tasks__list'],
      loaded: [],
      title: 'nothing loaded \u{b7} asked tasks approve, list',
    },
    {
      why: 'none loaded for one asked names it',
      asked: ['mcp__forge__vault__get'],
      loaded: [],
      title: 'nothing loaded \u{b7} asked vault get',
    },
    {
      why: 'loaded more than asked reads the loaded names',
      asked: ['mcp__forge__vault__get'],
      loaded: ['mcp__forge__vault__get', 'mcp__forge__vault__search'],
      title: 'loaded 2 tools \u{b7} vault get, search',
    },
    {
      why: 'a partial past six counts loaded buckets against the asked total',
      asked: [
        'mcp__forge__vault__get',
        'mcp__forge__vault__search',
        'mcp__forge__vault__fill',
        'mcp__forge__tasks__list',
        'mcp__forge__tasks__get',
        'mcp__forge__tasks__update',
        'mcp__forge__tasks__approve',
      ],
      loaded: [
        'mcp__forge__vault__get',
        'mcp__forge__vault__search',
        'mcp__forge__tasks__list',
        'mcp__forge__tasks__get',
        'mcp__forge__tasks__update',
      ],
      title: 'loaded 5 of 7 tools \u{b7} vault 2, tasks 3',
    },
    {
      why: 'none loaded past six counts asked buckets',
      asked: [
        'mcp__forge__vault__get',
        'mcp__forge__vault__search',
        'mcp__forge__vault__fill',
        'mcp__forge__vault__create',
        'mcp__forge__agents__list',
        'mcp__forge__agents__whoami',
        'mcp__forge__agents__spawn',
      ],
      loaded: [],
      title: 'nothing loaded \u{b7} asked vault 4, agents 3',
    },
    {
      why: 'six loaded stays a name list',
      asked: [
        'mcp__forge__vault__search',
        'mcp__forge__vault__get',
        'mcp__forge__vault__fill',
        'mcp__forge__browser_navigate',
        'mcp__forge__browser__snapshot',
        'mcp__forge__browser_hand_off',
      ],
      loaded: [
        'mcp__forge__vault__search',
        'mcp__forge__vault__get',
        'mcp__forge__vault__fill',
        'mcp__forge__browser_navigate',
        'mcp__forge__browser__snapshot',
        'mcp__forge__browser_hand_off',
      ],
      title:
        'loaded 6 tools \u{b7} vault search, get, fill \u{b7} browser navigate, snapshot, hand_off',
    },
    {
      why: 'seven loaded counts buckets',
      asked: [
        'mcp__forge__vault__get',
        'mcp__forge__vault__search',
        'mcp__forge__vault__fill',
        'mcp__forge__tasks__list',
        'mcp__forge__tasks__get',
        'mcp__forge__tasks__update',
        'mcp__forge__tasks__approve',
      ],
      loaded: [
        'mcp__forge__vault__get',
        'mcp__forge__vault__search',
        'mcp__forge__vault__fill',
        'mcp__forge__tasks__list',
        'mcp__forge__tasks__get',
        'mcp__forge__tasks__update',
        'mcp__forge__tasks__approve',
      ],
      title: 'loaded 7 tools \u{b7} vault 3, tasks 4',
    },
    {
      why: 'eight loaded counts buckets in first-appearance order',
      asked: [
        'mcp__forge__tasks__list',
        'mcp__forge__tasks__get',
        'mcp__forge__tasks__update',
        'mcp__forge__tasks__approve',
        'mcp__forge__agents__list',
        'mcp__forge__agents__send_message',
        'mcp__forge__agents__despawn',
        'mcp__forge__cron__list',
      ],
      loaded: [
        'mcp__forge__tasks__list',
        'mcp__forge__tasks__get',
        'mcp__forge__tasks__update',
        'mcp__forge__tasks__approve',
        'mcp__forge__agents__list',
        'mcp__forge__agents__send_message',
        'mcp__forge__agents__despawn',
        'mcp__forge__cron__list',
      ],
      title: 'loaded 8 tools \u{b7} tasks 4, agents 3, cron 1',
    },
    {
      why: 'loaded past six collapses by the loaded list when fewer were asked',
      asked: ['mcp__forge__vault__get'],
      loaded: [
        'mcp__forge__vault__get',
        'mcp__forge__vault__search',
        'mcp__forge__vault__fill',
        'mcp__forge__tasks__list',
        'mcp__forge__tasks__get',
        'mcp__forge__tasks__update',
        'mcp__forge__tasks__approve',
      ],
      title: 'loaded 7 tools \u{b7} vault 3, tasks 4',
    },
  ];

  it.each(cases)('$why', ({ why, asked, loaded, title }) => {
    expect(selectTitle(asked, loaded), why).toBe(title);
  });
});

describe('what a settled keyword search adds to its title', () => {
  const cases: { why: string; loaded: number; suffix: string }[] = [
    { why: 'no match says so', loaded: 0, suffix: ' \u{b7} no match' },
    { why: 'one match is counted', loaded: 1, suffix: ' \u{b7} 1 matched' },
    { why: 'many matches are counted', loaded: 8, suffix: ' \u{b7} 8 matched' },
  ];

  it.each(cases)('$why', ({ why, loaded, suffix }) => {
    expect(keywordSuffix(loaded), why).toBe(suffix);
  });
});

describe('the tool names a tool-search result loaded', () => {
  const refs = (...names: string[]) =>
    names.map((tool_name) => ({ type: 'tool_reference', tool_name }));

  const cases: { why: string; content: unknown; record: unknown; expected: string[] }[] = [
    {
      why: 'reads tool_reference blocks in content order',
      content: refs('mcp__forge__vault__search', 'mcp__forge__vault__get'),
      record: undefined,
      expected: ['mcp__forge__vault__search', 'mcp__forge__vault__get'],
    },
    {
      why: 'falls back to record.matches when content is a string',
      content: 'Deferred tools loaded.',
      record: { matches: ['mcp__forge__vault__get', 'mcp__forge__vault__search'] },
      expected: ['mcp__forge__vault__get', 'mcp__forge__vault__search'],
    },
    {
      why: 'falls back to record.matches when content carries no tool_reference block',
      content: [{ type: 'text', text: 'Deferred tools loaded.' }],
      record: { matches: ['mcp__forge__tasks__list'] },
      expected: ['mcp__forge__tasks__list'],
    },
    {
      why: 'content wins when both content and record name tools',
      content: refs('mcp__forge__tasks__list'),
      record: { matches: ['mcp__forge__vault__get', 'mcp__forge__vault__search'] },
      expected: ['mcp__forge__tasks__list'],
    },
    {
      why: 'a content tool_reference block with an empty name still beats the record',
      content: refs(''),
      record: { matches: ['mcp__forge__vault__get'] },
      expected: [],
    },
    {
      why: 'object content matches load the non-empty string names',
      content: { matches: ['mcp__forge__vault__get', 42, '', 'mcp__forge__tasks__list'] },
      record: undefined,
      expected: ['mcp__forge__vault__get', 'mcp__forge__tasks__list'],
    },
    {
      why: 'object content matches beat record.matches',
      content: { matches: ['mcp__forge__vault__get'] },
      record: { matches: ['mcp__forge__tasks__list'] },
      expected: ['mcp__forge__vault__get'],
    },
    {
      why: 'object content with a non-array matches loads nothing',
      content: { matches: 'x' },
      record: undefined,
      expected: [],
    },
    {
      why: 'object content without matches falls back to record.matches',
      content: { total: 1 },
      record: { matches: ['mcp__forge__tasks__list'] },
      expected: ['mcp__forge__tasks__list'],
    },
    {
      why: 'a capped record carries no matches',
      content: 'No matching deferred tools found',
      record: { omitted: true, bytes: 5_200_000 },
      expected: [],
    },
    {
      why: 'a non-array matches record is ignored',
      content: 'No matching deferred tools found',
      record: { matches: 'mcp__forge__vault__get' },
      expected: [],
    },
    {
      why: 'a non-object record is ignored',
      content: 'No matching deferred tools found',
      record: 'capped',
      expected: [],
    },
    {
      why: 'a no-match string with an empty record loads nothing',
      content: 'No matching deferred tools found',
      record: {},
      expected: [],
    },
    {
      why: 'an empty content array with no record loads nothing',
      content: [],
      record: undefined,
      expected: [],
    },
    {
      why: 'keeps only the non-empty string entries in record.matches',
      content: [],
      record: { matches: ['mcp__forge__vault__get', 42, '', 'mcp__forge__tasks__list'] },
      expected: ['mcp__forge__vault__get', 'mcp__forge__tasks__list'],
    },
  ];

  it.each(cases)('$why', ({ why, content, record, expected }) => {
    expect(loadedNames(content, record), why).toEqual(expected);
  });
});

describe('the open body payload a tool-search call carries', () => {
  const cases: {
    why: string;
    query: string;
    content: unknown;
    record: unknown;
    expected: ToolSearchBody;
  }[] = [
    {
      why: 'a tool_reference list becomes short and wire pairs in result order',
      query: 'select:mcp__forge__vault__get,mcp__forge__vault__search',
      content: [
        { type: 'tool_reference', tool_name: 'mcp__forge__vault__search' },
        { type: 'tool_reference', tool_name: 'mcp__forge__vault__get' },
      ],
      record: undefined,
      expected: {
        query: 'select:mcp__forge__vault__get,mcp__forge__vault__search',
        loaded: [
          { short: 'vault search', wire: 'mcp__forge__vault__search' },
          { short: 'vault get', wire: 'mcp__forge__vault__get' },
        ],
        note: null,
      },
    },
    {
      why: 'a no-match string becomes the note with no loaded tools',
      query: 'SendMessage',
      content: 'No matching deferred tools found',
      record: undefined,
      expected: {
        query: 'SendMessage',
        loaded: [],
        note: 'No matching deferred tools found',
      },
    },
    {
      why: 'text blocks beside tool_reference blocks join into the note',
      query: 'busymail',
      content: [
        { type: 'text', text: 'Loaded 1 tool' },
        { type: 'tool_reference', tool_name: 'mcp__busymail__search' },
        { type: 'text', text: 'and stopped at the result cap' },
      ],
      record: undefined,
      expected: {
        query: 'busymail',
        loaded: [{ short: 'busymail search', wire: 'mcp__busymail__search' }],
        note: 'Loaded 1 tool\nand stopped at the result cap',
      },
    },
    {
      why: 'a text block beside record-only matches still lands in the note',
      query: 'busymail',
      content: [{ type: 'text', text: 'Loaded 1 tool' }],
      record: { matches: ['mcp__busymail__search'] },
      expected: {
        query: 'busymail',
        loaded: [{ short: 'busymail search', wire: 'mcp__busymail__search' }],
        note: 'Loaded 1 tool',
      },
    },
    {
      why: 'an unknown block is drawn as its JSON so nothing is dropped',
      query: 'tasks',
      content: [
        { type: 'tool_reference', tool_name: 'mcp__forge__tasks__list' },
        { type: 'mystery', nested: { a: 1 } },
      ],
      record: undefined,
      expected: {
        query: 'tasks',
        loaded: [{ short: 'tasks list', wire: 'mcp__forge__tasks__list' }],
        note: '{"type":"mystery","nested":{"a":1}}',
      },
    },
    {
      why: 'object-shaped content matches load and its other keys stay as the note',
      query: 'tasks',
      content: { matches: ['mcp__forge__tasks__list'], total: 1 },
      record: undefined,
      expected: {
        query: 'tasks',
        loaded: [{ short: 'tasks list', wire: 'mcp__forge__tasks__list' }],
        note: '{"total":1}',
      },
    },
    {
      why: 'object-shaped content matches alone leave no note',
      query: 'tasks',
      content: { matches: ['mcp__forge__tasks__list'] },
      record: undefined,
      expected: {
        query: 'tasks',
        loaded: [{ short: 'tasks list', wire: 'mcp__forge__tasks__list' }],
        note: null,
      },
    },
    {
      why: 'empty object-shaped content matches load nothing and keep the other key as the note',
      query: 'tasks',
      content: { matches: [], total: 1 },
      record: undefined,
      expected: { query: 'tasks', loaded: [], note: '{"total":1}' },
    },
    {
      why: 'empty object-shaped content matches with no other key leave no note',
      query: 'tasks',
      content: { matches: [] },
      record: undefined,
      expected: { query: 'tasks', loaded: [], note: null },
    },
    {
      why: 'a non-array object matches stays an opaque JSON note',
      query: 'tasks',
      content: { matches: 'x', total: 1 },
      record: undefined,
      expected: { query: 'tasks', loaded: [], note: '{"matches":"x","total":1}' },
    },
    {
      why: 'malformed entries inside object-shaped content matches stay as a note',
      query: 'tasks',
      content: { matches: ['mcp__forge__tasks__list', 42, ''], total: 1 },
      record: undefined,
      expected: {
        query: 'tasks',
        loaded: [{ short: 'tasks list', wire: 'mcp__forge__tasks__list' }],
        note: '{"total":1}\n{"matches":[42,""]}',
      },
    },
    {
      why: 'object-shaped content matches with only malformed entries keep the whole matches list as the note',
      query: 'tasks',
      content: { matches: [42] },
      record: undefined,
      expected: { query: 'tasks', loaded: [], note: '{"matches":[42]}' },
    },
    {
      why: 'non-object entries in content are kept as their text',
      query: 'tasks',
      content: [null, 'stray'],
      record: undefined,
      expected: { query: 'tasks', loaded: [], note: 'null\nstray' },
    },
    {
      why: 'a blank string entry in content is not a note',
      query: 'tasks',
      content: [''],
      record: undefined,
      expected: { query: 'tasks', loaded: [], note: null },
    },
    {
      why: 'a whitespace-only string entry in content is not a note',
      query: 'tasks',
      content: ['  '],
      record: undefined,
      expected: { query: 'tasks', loaded: [], note: null },
    },
    {
      why: 'an image block is left to the image piece, not repeated in the note',
      query: 'select:mcp__forge__vault__get',
      content: [
        { type: 'tool_reference', tool_name: 'mcp__forge__vault__get' },
        { type: 'image', source: { media_type: 'image/png', data: 'eA==' } },
      ],
      record: undefined,
      expected: {
        query: 'select:mcp__forge__vault__get',
        loaded: [{ short: 'vault get', wire: 'mcp__forge__vault__get' }],
        note: null,
      },
    },
    {
      why: 'a text block with a non-string text keeps its JSON in the note',
      query: 'tasks',
      content: [{ type: 'text', text: 7 }],
      record: undefined,
      expected: {
        query: 'tasks',
        loaded: [],
        note: '{"type":"text","text":7}',
      },
    },
    {
      why: 'a tool_reference with a non-string name keeps its JSON in the note',
      query: 'tasks',
      content: [{ type: 'tool_reference', tool_name: 42 }],
      record: undefined,
      expected: {
        query: 'tasks',
        loaded: [],
        note: '{"type":"tool_reference","tool_name":42}',
      },
    },
    {
      why: 'a tool_reference with an empty name stays visible and loads nothing',
      query: 'tasks',
      content: [{ type: 'tool_reference', tool_name: '' }],
      record: undefined,
      expected: {
        query: 'tasks',
        loaded: [],
        note: '{"type":"tool_reference","tool_name":""}',
      },
    },
    {
      why: 'a whitespace-only string content is not a note',
      query: 'SendMessage',
      content: '   ',
      record: undefined,
      expected: { query: 'SendMessage', loaded: [], note: null },
    },
    {
      why: 'the query is trimmed at its edges',
      query: '  select:mcp__forge__vault__get  ',
      content: [{ type: 'tool_reference', tool_name: 'mcp__forge__vault__get' }],
      record: undefined,
      expected: {
        query: 'select:mcp__forge__vault__get',
        loaded: [{ short: 'vault get', wire: 'mcp__forge__vault__get' }],
        note: null,
      },
    },
  ];

  it.each(cases)('$why', ({ why, query, content, record, expected }) => {
    expect(bodyPayload(query, content, record), why).toEqual(expected);
  });
});
