import { readFileSync } from 'node:fs';

import { render } from 'svelte/server';
import { writable } from 'svelte/store';
import { describe, expect, it } from 'vitest';

import { homeWire } from '../dev/fixture.data';
import { PROTOCOL_VERSION } from '../protocol';
import type { ServerMessage } from '../protocol';
import type { Connection } from '../socket';
import type { AgentRow, ChipState, HomeWire } from '../wire/home';
import type { SessionSlot } from '../wire/types';
import { closeSeat, forgetClosed, watchReleases } from './close';
import Rail from './Rail.svelte';

/**
 * The rail's own surface, and the rules it draws by.
 *
 * **Where each check can look, and why.** A gap between two figures in a row is
 * a question about TEXT, so it is asserted against the rendered row, which is
 * the artifact the defect is in. Which way a summary aligns its items is a
 * DECLARATION, and jsdom performs no layout, so no rendered assertion can see
 * it: that one is read off the sheet by name. Neither claims anything about
 * what a browser paints - the by-width measurement in the pull request does.
 */

const sheet = readFileSync(new URL('../assets/web.css', import.meta.url), 'utf8');

const ORCHESTRATOR: SessionSlot = { org: 'TestOrg', project: 'proj', label: 'orchestrator' };

/** The rail's clock, as the production page hands it down: the fixture's
 *  stamps are measured from epoch zero, so this stays there to keep the ages
 *  the assertions name. */
const NOW = writable(0);

/**
 * A connection this sheet never reaches.
 *
 * A row's close chip only acts when it is pressed, and every assertion here
 * is over rendered markup - so this satisfies the prop and throws on any
 * use, which would mean the render had started acting rather than drawing.
 */
function untouched(): Connection {
  const refuse = (): never => {
    throw new Error('the render reached the connection');
  };
  return {
    subscribe: refuse,
    unsubscribe: refuse,
    holds: refuse,
    refresh: refuse,
    showing: refuse,
    claimVaultEnrolment: refuse,
    relist: refuse,
    declare: refuse,
    release: refuse,
    dispatch: refuse,
    more: refuse,
    commitDiff: refuse,
    fileContent: refuse,
    readDocument: refuse,
    seatRange: refuse,
    frame: refuse,
    sendChunk: refuse,
    watchCallOutput: refuse,
    browserInput: refuse,
    browserFileAnswer: refuse,
    onBrowserFrame: refuse,
    onMessage: refuse,
    onStatus: refuse,
    onAsk: refuse,
    store: refuse,
    settings: refuse,
    skew: refuse,
    // The footer reads the protocol pair as it RENDERS, so this one answers:
    // refusing it would be refusing the page, not the connection.
    serverProtocol: () => PROTOCOL_VERSION,
    status: refuse,
    lastHeard: () => null,
    onHeard: () => () => {},
    probe: refuse,
    close: refuse,
  };
}

const footer = render(Rail, {
  props: {
    // The fixture's own version stands in a placeholder that renders
    // escaped, so this reads the build the way the wire does.
    home: { ...homeWire, forge_version_short: '1.0.105' },
    current: ORCHESTRATOR,
    now: NOW,
    connection: untouched(),
    engine: 'cli',
  },
}).body;

/** One rule's declarations, from its selector to the brace that closes it. */
function rule(selector: string): string {
  const at = sheet.indexOf(`${selector} {`);
  expect(at, `${selector} is in the sheet`).toBeGreaterThan(-1);
  const end = sheet.indexOf('}', at);
  return sheet.slice(at, end);
}

describe('the rail footer', () => {
  it('states the server and client protocol pair above the CLI it binds', () => {
    // **The pair is the fact the footer draws** (`socket.ts` records both
    // sides' numbers), so both read here rather than only inside a notice's
    // own words.
    expect(footer, 'the server build').toContain('v1.0.105');
    expect(footer.split(`socket v${PROTOCOL_VERSION}`).length - 1, 'both sides state it').toBe(2);
    expect(footer.indexOf('server'), 'the pair leads the versions').toBeLessThan(
      footer.indexOf('claude CLI v'),
    );
    expect(footer, 'the build must elide so the socket keeps its lane').toContain('class="vt"');
  });

  it('names the engine the seat is running, beside the build stamps', () => {
    // The stamp is the server's own value, drawn as the engine's own name -
    // `CLI`, never the vendor's name standing in for the engine.
    expect(footer, 'the engine is stated with the build facts').toContain('engine CLI');
    expect(footer.indexOf('engine CLI'), 'and sits above the CLI the engine binds').toBeLessThan(
      footer.indexOf('claude CLI v'),
    );
    expect(footer, 'the engine is labelled by its own name').not.toContain('engine claude');

    // **A seat that has reported no engine draws no stamp**, rather than
    // guessing the default the config would resolve.
    const unstarted = render(Rail, {
      props: {
        home: { ...homeWire, forge_version_short: '1.0.105' },
        current: ORCHESTRATOR,
        now: NOW,
        connection: untouched(),
      },
    }).body;
    expect(unstarted, 'the footer itself drew').toContain('claude CLI v');
    expect(unstarted, 'nothing reported an engine, so no stamp is drawn').not.toMatch(/>engine /);
  });

  it('separates the installed version from the one it moves to', () => {
    // The fixture answers 1.0.0 installed against 1.1.0 published, so the row
    // draws both halves and the separator between them is the whole subject.
    // Read as TEXT rather than as markup: the arrow and the version are two
    // nodes with nothing between them, which is what a reader saw run together.
    const row = footer.slice(footer.indexOf('claude CLI v'));
    const words = row
      .slice(0, row.indexOf('</div>'))
      .replace(/<!--.*?-->/g, '')
      .replace(/<[^>]*>/g, '');
    expect(words, 'the row reads as two figures, not as one').toContain(
      'claude CLI v1.0.0 \u{2192} v1.1.0',
    );
  });

  /**
   * **The row is a transition, and the notice is the half that carries the
   * colour.** The arrow opens the notice span rather than standing between the
   * two versions as a mark of its own: a side arrow is what says the pair is
   * one version moving to another, where the up arrow it replaced read as a
   * badge on the second one. The installed half stays `--muted`; the colour is
   * what says which half is the notice.
   *
   * Read as markup, because whether the arrow sits inside the coloured span is
   * a question about the tree, and no text assertion can see it.
   */
  it('opens the notice with the side arrow, and colours that half alone', () => {
    expect(footer, 'the arrow is no longer part of the notice').toContain(
      '<span class="up">\u{2192} v1.1.0</span>',
    );
    expect(rule('.rfoot .vers .up'), 'the notice lost its colour').toContain('var(--warn)');
    expect(rule('.rfoot .vers .v'), 'the installed half took the notice colour').not.toContain(
      'var(--warn)',
    );
  });
});

/** The fixture's project, chipping the account its pool already lists. */
function chipped(snapshot: unknown, state: ChipState = 'normal'): HomeWire {
  const [row] = homeWire.projects;
  if (row === undefined) throw new Error('the fixture holds no project');
  return {
    ...homeWire,
    projects: [{ ...row, chip: { account_name: 'Acct', state } }],
    accounts: { ...homeWire.accounts, usage: [{ display_name: 'Acct', snapshot }] },
  };
}

/** The fixture with no account declared on its project at all. */
function undeclared(): HomeWire {
  const [row] = homeWire.projects;
  if (row === undefined) throw new Error('the fixture holds no project');
  return {
    ...homeWire,
    projects: [{ ...row, project: { ...row.project, accounts: [], fallback_accounts: [] } }],
  };
}

describe('the footer when no account resolves', () => {
  /**
   * A footer that draws nothing for an absent account reads as "forge has no
   * account", which is not a state the page may claim. The billing kind is
   * unknown here too, so the footer states the missing usage rather than a
   * window shape it has no billing kind to choose.
   */
  it('draws the project account it knows, or the bare word, never nothing', () => {
    const drawn = render(Rail, {
      props: { home: homeWire, current: ORCHESTRATOR, now: NOW, connection: untouched() },
    }).body;
    expect(drawn, 'a project chipping no account lost the footer account line').toContain(
      '<span class="an">Acct</span>',
    );
    expect(drawn, 'the unresolved account lost its wait mark').toContain(
      '<span class="led wait"></span>',
    );
    expect(drawn, 'the unreported usage row is not stated').toContain(
      '<span class="k">usage</span>',
    );
    expect(drawn, 'the unreported usage did not read as a placeholder').toContain(
      '<span class="v none">not reported</span>',
    );
    expect(drawn, 'a billing kind nobody resolved drew plan windows').not.toContain(
      '<span class="lb">5h</span>',
    );

    const bare = render(Rail, {
      props: { home: undeclared(), current: ORCHESTRATOR, now: NOW, connection: untouched() },
    }).body;
    expect(bare, 'a project declaring no account drew no account line').toContain(
      '<span class="an">account</span>',
    );
  });
});

describe('the footer when the snapshot is absent', () => {
  it('keeps the 5h and 7d rows with the placeholder spend already uses', () => {
    const drawn = render(Rail, {
      props: { home: chipped(null), current: ORCHESTRATOR, now: NOW, connection: untouched() },
    }).body;
    expect(drawn, 'the account line went with the snapshot').toContain(
      '<span class="an">Acct</span>',
    );
    expect(drawn, 'the 5h row went missing').toContain('<span class="lb">5h</span>');
    expect(drawn, 'the 7d row went missing').toContain('<span class="lb">7d</span>');
    expect(
      drawn.match(/<span class="pc none">-<\/span>/g)?.length,
      'a window nobody reported did not read as unprobed',
    ).toBe(2);
  });
});

describe('the footer when the snapshot carries windows', () => {
  it('draws both readings and no placeholder', () => {
    const drawn = render(Rail, {
      props: {
        home: chipped({
          source: 'Oauth',
          five_hour: { utilization: 68, reset_description: '1h 48m' },
          seven_day: { utilization: 24, reset_description: '2d 6h' },
        }),
        current: ORCHESTRATOR,
        now: NOW,
        connection: untouched(),
      },
    }).body;
    expect(drawn, 'the 5h reading went missing').toContain('<span class="pc">68%</span>');
    expect(drawn, 'the 7d reading went missing').toContain('<span class="pc">24%</span>');
    expect(drawn, 'the 5h reset went missing').toContain('<span class="eta">1h 48m</span>');
    expect(drawn, 'a reading drew a placeholder').not.toContain('class="pc none"');
  });
});

describe('the footer marks a spent window', () => {
  /**
   * **The spent window says so in words.** Colour is not a carrier of state
   * on this page, so the window at its limit draws `at limit` beside the
   * percent and the reset keeps its own slot.
   */
  it('states at limit on the spent window alone, and keeps its reset', () => {
    const drawn = render(Rail, {
      props: {
        home: chipped({
          source: 'Oauth',
          five_hour: { utilization: 100, status: 'rejected', reset_description: '1h 48m' },
          seven_day: { utilization: 42, status: 'allowed', reset_description: '2d 6h' },
        }),
        current: ORCHESTRATOR,
        now: NOW,
        connection: untouched(),
      },
    }).body;
    expect(drawn, 'the spent window drew no word').toContain('<span class="lim">at limit</span>');
    expect(drawn.match(/at limit/g)?.length, 'a window under its cap claimed the mark').toBe(1);
    expect(drawn, 'the clear window drew an empty slot').toContain('<span class="lim"></span>');
    expect(drawn, 'the spent window lost its reset').toContain('<span class="eta">1h 48m</span>');
    expect(rule('.bar .lim'), 'the mark lost its amber').toContain('var(--warn)');
    expect(rule('.bar .lim'), 'the mark slot is not fixed, so the percents shift').toContain(
      'width: 60px',
    );
  });
});

describe('the footer names a rate-limited account', () => {
  /**
   * **The chip's state is the one that says rate-limited.** The dot alone is
   * colour, so the footer states the word beside the name; a chip with
   * nothing extra to state draws no word.
   */
  it('draws the chip state word beside the name, and none for a ready chip', () => {
    const drawn = render(Rail, {
      props: {
        home: chipped({ source: 'Oauth' }, 'rate_limited'),
        current: ORCHESTRATOR,
        now: NOW,
        connection: untouched(),
      },
    }).body;
    expect(drawn, 'the rate-limited account drew no state word').toContain(
      '<span class="st">rate limited</span>',
    );
    expect(rule('.rfoot .who .st'), 'the state word lost its amber').toContain('var(--warn)');

    const ready = render(Rail, {
      props: { home: chipped(null), current: ORCHESTRATOR, now: NOW, connection: untouched() },
    }).body;
    expect(ready, 'a ready account claimed a state word').not.toContain('class="st"');
  });

  /** The footer's `.win` must not reach the decision panel's winning row. */
  it('keeps the window row scoped to the footer', () => {
    expect(sheet, 'a bare .win rule leaks into the decision panel').not.toMatch(/^\.win \{/m);
    expect(rule('.rfoot .win'), 'the footer row lost its own rule').toContain('padding');
  });
});

describe('the asleep heading', () => {
  it('centres its chevron on the row rather than on the text baseline', () => {
    // `baseline` rides the icon on the label's baseline, which drew it about
    // 4px above the row's centre - the one fold on the page that did.
    const gfold = rule('details.gfold > summary');
    expect(gfold).toContain('align-items: center');
    expect(gfold, 'and not the baseline it was drawn on').not.toContain('align-items: baseline');
  });
});

describe('a project row', () => {
  /**
   * The reference the home's rows are held to: a project's row links whether
   * or not anything is behind it, because its page starts the orchestrator -
   * so a SLEEPING project keeps its link, and only the close chip gives way to
   * the age. A thread's sleeping row is the one that is text.
   */
  it('links a sleeping project, whose page starts the orchestrator', () => {
    const template = homeWire.agents[0];
    if (template === undefined) throw new Error('the fixture holds no agent');
    const drawn = render(Rail, {
      props: {
        home: { ...homeWire, agents: [{ ...template, lifecycle: 'Sleeping' }] },
        current: ORCHESTRATOR,
        now: NOW,
        connection: untouched(),
      },
    }).body;

    expect(drawn, 'a sleeping project lost its link').toContain(
      'href="/session/TestOrg/proj/orchestrator"',
    );
  });
});

describe('a closed seat', () => {
  /** A connection whose close goes; every other reach is the untouched one. */
  function closes(): Connection {
    return { ...untouched(), dispatch: () => Promise.resolve(null) };
  }

  /** A connection that hands every message to whatever is listening on it. */
  function speaking(): { open: Connection; deliver: (message: ServerMessage) => void } {
    const listeners = new Set<(message: ServerMessage) => void>();
    const open = {
      ...untouched(),
      onMessage: (fn: (message: ServerMessage) => void) => {
        listeners.add(fn);
        return () => listeners.delete(fn);
      },
    } as unknown as Connection;
    return {
      open,
      deliver: (message) => {
        for (const listener of listeners) listener(message);
      },
    };
  }

  /**
   * The same row, one door over: the close was made in ANOTHER view, so there
   * is no click here at all - the core's own release announcement is the only
   * word before the seat is gone (#1930), and the rail draws it exactly as it
   * draws a close made here.
   */
  it('draws a seat the core announces a release for as going to sleep', () => {
    const template = homeWire.agents[0];
    if (template === undefined) throw new Error('the fixture holds no agent');
    const orchestrator: AgentRow = { ...template, lifecycle: 'Running' };
    const thread: AgentRow = {
      ...template,
      slot: { ...template.slot, label: 'w1' },
      label: 'w1',
    };
    const wire = { ...homeWire, agents: [orchestrator, thread] };
    const { open, deliver } = speaking();
    const opened = (): string =>
      render(Rail, { props: { home: wire, current: ORCHESTRATOR, now: NOW, connection: open } })
        .body;

    const stop = watchReleases(open, () => {});
    try {
      expect(opened(), 'a row nobody closed was settling').not.toContain('settling');

      deliver({ kind: 'update', update: { releasing: { key: thread.slot } } });
      const drawn = opened();
      expect(drawn, 'the announced release did not fold the seat into asleep').toContain(
        '1 asleep',
      );
      const rowAt = drawn.indexOf('<div class="wk"');
      const row = drawn.slice(rowAt, drawn.indexOf('</div>', rowAt));
      expect(row, 'the wire-announced row drew no settling dot').toContain(
        '<span class="dot off settling"></span>',
      );
    } finally {
      stop();
      forgetClosed({ ...homeWire, agents: [] });
    }
  });

  /**
   * The gap #1712 named: the roster is a read that lands seconds after the
   * click. The row now reads asleep AT ONCE - folded out of the working
   * section on the click - and its dot settles until the roster catches up.
   */
  it('lands a closed row asleep at once, settling until the roster catches up', () => {
    const template = homeWire.agents[0];
    if (template === undefined) throw new Error('the fixture holds no agent');
    const orchestrator: AgentRow = { ...template, lifecycle: 'Running' };
    const thread: AgentRow = {
      ...template,
      slot: { ...template.slot, label: 'w1' },
      label: 'w1',
    };
    const wire = { ...homeWire, agents: [orchestrator, thread] };
    const opened = (): string =>
      render(Rail, {
        props: {
          home: wire,
          current: ORCHESTRATOR,
          now: NOW,
          connection: closes(),
        },
      }).body;

    try {
      expect(opened(), 'a row nobody closed was settling').not.toContain('settling');

      expect(closeSeat(closes(), wire, thread.slot, ORCHESTRATOR), 'the close never went').toBe(
        true,
      );
      const drawn = opened();
      expect(drawn, "the closed thread's row did not fold asleep").toContain('1 asleep');
      // The ROW's own dot, sliced to it: the fold's summary now wears the same
      // span, so a containment anywhere would pass on the summary alone while
      // the row sat there plain.
      const rowAt = drawn.indexOf('<div class="wk"');
      const row = drawn.slice(rowAt, drawn.indexOf('</div>', rowAt));
      expect(row, 'the settling dot is not on the closed row').toContain(
        '<span class="dot off settling"></span>',
      );
      expect(drawn, 'the settling row did not fold with the closed thread').toContain(
        '<span class="nm">w1</span>',
      );
      // And the summary carries it too: the fold is display, so the pulse
      // cannot live only under it.
      expect(
        drawn.slice(drawn.indexOf('<summary class="wk"'), drawn.indexOf('</summary>')),
        'the fold put the pulse away with the closed row',
      ).toContain('<span class="dot off settling"></span>');

      // The roster catching up is the seat ARRIVING asleep, still named
      // (a thread's label persists that way), which is when the pulse goes.
      forgetClosed({ ...wire, agents: [orchestrator, { ...thread, lifecycle: 'Sleeping' }] });
      expect(opened(), 'the pulse outlived the roster catching up').not.toContain('settling');

      // The orchestrator's own path: without the mark reaching its row, the
      // project sits under an "asleep" heading drawn as still live. Anchored
      // on the orchestrator's own row, because the fold's thread dot would
      // answer for it.
      expect(
        closeSeat(closes(), wire, orchestrator.slot, thread.slot),
        'the orchestrator close never went',
      ).toBe(true);
      const withOrchestrator = opened();
      const orchestratorRow = withOrchestrator.slice(
        withOrchestrator.indexOf('class="pr'),
        withOrchestrator.indexOf('class="wk'),
      );
      expect(orchestratorRow, 'the closed orchestrator kept a live dot').toContain(
        '<span class="dot off settling"></span>',
      );
      // The GROUP heading, not the word `asleep`: the sleeper fold's own
      // "1 asleep" would satisfy a looser assertion while the project sat in
      // the working group.
      expect(withOrchestrator, "the closed orchestrator's project stayed out of asleep").toContain(
        '<span class="gh">asleep</span>',
      );
      // The heading wears what it hides, between its own heading and its own
      // chevron: collapsing the section cannot put the seat's settling away.
      // Both anchors are asserted first, because a slice that found neither
      // runs to the end of the body and the rows' own dots would answer for
      // the heading.
      const headingAt = withOrchestrator.indexOf('<span class="gh">asleep</span>');
      const chevronAt = withOrchestrator.indexOf('<svg class="ic arw"', headingAt);
      expect(headingAt, 'the asleep fold heading went').toBeGreaterThan(-1);
      expect(chevronAt, 'the heading drew no chevron to bound it by').toBeGreaterThan(-1);
      expect(
        withOrchestrator.slice(headingAt, chevronAt),
        'the fold heading lost the mark for the settling seat behind it',
      ).toContain('<span class="dot off settling"></span>');
    } finally {
      forgetClosed({ ...homeWire, agents: [] });
    }
  });
});

describe('the sheet carries the settling pulse and the waking sweep', () => {
  /**
   * Both marks are drawn AND animated by the sheet, so a rename or an
   * "unused-looking" cleanup would take them away with every other test
   * green. And each reduced-motion arm must sit AFTER its own base: a media
   * query adds no specificity, so an arm above the rule it stills loses to
   * it by source order - which is how the sweep kept running once.
   */
  it('declares each mark, and stills each after its own base', () => {
    expect(rule('.dot.off.settling'), 'the settling pulse went').toContain('animation: pulse');
    expect(rule('.shimmer'), 'the waking sweep went').toContain('animation: shimmer 1.4s');

    const settlingBase = sheet.indexOf('.dot.off.settling {');
    const settlingArm = sheet.indexOf('.dot.off.settling { animation: none');
    expect(settlingArm, 'the settling pulse has no reduced-motion arm').toBeGreaterThan(-1);
    expect(
      settlingArm,
      'the settling arm sits above its base and loses to it by source order',
    ).toBeGreaterThan(settlingBase);

    const sweepBase = sheet.indexOf('.shimmer {');
    const sweepArm = sheet.indexOf('.shimmer { animation: none');
    expect(sweepArm, 'the waking sweep has no reduced-motion arm').toBeGreaterThan(-1);
    expect(
      sweepArm,
      'the sweep arm sits above its base and loses to it by source order',
    ).toBeGreaterThan(sweepBase);
  });
});

describe("a project row's mark", () => {
  /**
   * **One slot, whatever state the mark draws.** The idle dot is 7px and a
   * running ring 11, so a row that took each mark's own width moved the name
   * - and every cell after it - on every state change. jsdom performs no
   * layout, so the wrapper is read off the rendered row and the size off the
   * sheet; only a browser can measure the name's x across states.
   *
   * **The flex display is part of the centring.** `justify-content` is inert
   * on a non-flex box, so dropping `display` would leave the marks at the
   * slot's left edge with this test still green. The sizes are matched
   * exactly rather than as substrings, which `min-width` would satisfy.
   */
  it('sits in one fixed, centred slot', () => {
    const drawn = render(Rail, {
      props: { home: homeWire, current: ORCHESTRATOR, now: NOW, connection: untouched() },
    }).body;
    expect(drawn, 'the project row lost its fixed mark slot').toMatch(
      /<span class="dot-slot"><span class="dot [^"]+"><\/span><\/span>/,
    );
    const slot = rule('.pr .dot-slot');
    expect(slot, 'the slot lost its exact width').toMatch(/[{;]\s*width: 11px;/);
    expect(slot, 'the slot lost its exact height').toMatch(/[{;]\s*height: 11px;/);
    expect(slot, 'the slot lost its fixed basis').toContain('flex: 0 0 11px');
    expect(slot, 'the slot is not a flex box, so its centring does nothing').toContain(
      'display: inline-flex',
    );
    expect(slot, 'the mark is not centred in the slot').toContain('justify-content: center');
  });
});

describe("a thread's failure", () => {
  /**
   * **The diagnostic draws under the thread's own row**, the way the view this
   * client replaced drew it: a thread's spawn error aggregated onto the
   * project's line put it under the orchestrator's row, which read as the
   * orchestrator having failed while the thread's own row said nothing.
   */
  it("draws the reason under the thread's row, not the project's", () => {
    const template = homeWire.agents[0];
    if (template === undefined) throw new Error('the fixture holds no agent');
    const reason = 'transport closed before initialize';
    const drawn = render(Rail, {
      props: {
        home: {
          ...homeWire,
          agents: [
            { ...template, lifecycle: 'Running', pending: null },
            {
              ...template,
              slot: { ...template.slot, label: 'client-dev' },
              label: 'client-dev',
              lifecycle: 'Failed',
              pending: null,
              reason,
            },
          ],
        },
        current: ORCHESTRATOR,
        now: NOW,
        connection: untouched(),
      },
    }).body;

    // Anchored on the failed thread's OWN row rather than the document's
    // first thread row: a fixture carrying another project ahead of this one
    // would satisfy a looser anchor without the row under test being read.
    const threadAt = drawn.indexOf('href="/session/TestOrg/proj/client-dev"');
    expect(threadAt, 'the failed thread has no row').toBeGreaterThan(-1);
    expect(
      drawn.slice(0, threadAt),
      "a thread's failure drew under the project's line",
    ).not.toContain(reason);
    expect(drawn.slice(threadAt), "the thread's own row lost its dim reason line").toContain(
      `<div class="why">${reason}</div>`,
    );
    expect(drawn.split(reason).length - 1, 'the diagnostic drew more than once').toBe(1);
  });
});

describe('a row that is not a way in', () => {
  /**
   * The chrome is the other half of the claim: a row that says "information"
   * in its markup still reads as a link if it points, glows under the pointer
   * and carries the chevron. The rail's fold is scoped to div.wk so its
   * summary - drawn as a thread row, and still the fold's control - keeps its
   * own.
   */
  it('draws no pointer on the fold row', () => {
    expect(rule('details.sfold div.wk'), 'the fold row still points like a link').toContain(
      'cursor: default',
    );
  });
});

describe('the rail rows are ways in', () => {
  /**
   * **The whole row opens its session.** The name's box stretches over the
   * row (`.rail-go::after` in the sheet), so the whitespace is the link; the
   * close chip keeps a target of its own above the stretch. Both halves are
   * pinned where each lives: the door in the rendered markup, the stretch in
   * the sheet - no rendered assertion can see a pseudo-element.
   */
  it("stretches each row's link over the whole row", () => {
    const [first] = homeWire.agents;
    if (first === undefined) throw new Error('the fixture holds no agent');
    const withThread: HomeWire = {
      ...homeWire,
      agents: [
        ...homeWire.agents,
        { ...first, slot: { org: 'TestOrg', project: 'proj', label: 'w1' } },
      ],
    };
    const drawn = render(Rail, {
      props: { home: withThread, current: ORCHESTRATOR, now: NOW, connection: untouched() },
    }).body;
    expect(drawn, 'the project row links its orchestrator').toMatch(
      /class="rail-go" href="\/session\/TestOrg\/proj\/orchestrator"/,
    );
    expect(drawn, 'a thread row links its own seat').toMatch(
      /class="rail-go" href="\/session\/TestOrg\/proj\/w1"/,
    );
    expect(rule('.rail-go::after'), 'the name stretches over the row').toContain('inset: 0');
    expect(rule('.pr .x, .wk .x'), 'and the chip sits above the stretch').toContain('z-index: 1');
    expect(rule('.pr, .wk'), 'the rows are positioned at every pointer').toContain(
      'position: relative',
    );
    // **Where the rules SIT is half the fix.** The stretch lived inside the
    // coarse-pointer block before this change, and a `rule()` read is
    // media-blind - slid back under a media block, every rendered assertion
    // above still passes and the dead whitespace returns on a mouse. The
    // 560 block's own comment is the anchor: it sits just above the
    // coarse-pointer block the rules used to hide in, so clearing it clears
    // both. Each index asserts it FOUND its rule first - `-1 < anchor`
    // passes vacuously otherwise.
    const widthBlock = sheet.indexOf('A thumb, not a cursor. The by-width checks');
    expect(widthBlock, 'the 560 block is in the sheet').toBeGreaterThan(-1);
    const positioned = sheet.indexOf('.pr, .wk { position: relative; }');
    expect(positioned, 'the positioning rule is in the sheet').toBeGreaterThan(-1);
    expect(positioned, 'the positioning slid back under the 560 block').toBeLessThan(widthBlock);
    const stretched = sheet.indexOf('.rail-go::after {');
    expect(stretched, 'the stretch rule is in the sheet').toBeGreaterThan(-1);
    expect(stretched, 'the stretch slid back under the 560 block').toBeLessThan(widthBlock);
  });
});
