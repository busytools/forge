// @vitest-environment jsdom
/**
 * The Router's home branch across a deferred block commit.
 *
 * **Svelte 5.58.1 defers the DOM commit of an eager block rerun to the next
 * batch**, while the child Home still mounted in the leaving branch receives
 * its prop update in the current flush. `Shell.test.ts` sees that as an
 * unhandled error when a fresh connection's subscription resets the home wire
 * to the loading null; this mounts the real Router and pins the guard
 * directly: the leaving home keeps drawing the last wire it held until the
 * deferred commit removes it, and that wire follows the newest read rather
 * than the first.
 */

import { flushSync, mount, unmount } from 'svelte';
import { afterEach, expect, it, vi } from 'vitest';

import { homeWire } from '../dev/fixture.data';
import type { HomeRead } from '../home/live';
import type { HomeWire } from '../wire/home';
import HomeRouter from './testing/HomeRouter.svelte';
import { connectionStub, reading } from './testing/router-mount';

/**
 * Every wire the home's view was derived from.
 *
 * A value read during the deferred window never reaches the DOM, because the
 * commit removes the branch before Home's template effects run: the derived is
 * where the wire Router handed Home is observable there.
 */
const seen: Array<HomeWire | null> = vi.hoisted(() => []);
vi.mock('../home/view', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../home/view')>();
  return {
    ...actual,
    homeView: (wire: HomeWire, address: string) => {
      seen.push(wire);
      return actual.homeView(wire, address);
    },
  };
});

interface HomeRouterHandle {
  publish: (record: HomeRead) => void;
  leave: () => void;
  enter: () => void;
  drawnInWindow: () => string;
}

let app: Record<string, unknown> | null = null;

afterEach(async () => {
  if (app !== null) await unmount(app);
  app = null;
  document.body.innerHTML = '';
});

/** The fixture with every project-bearing field renamed. */
function wireNamed(name: string): HomeWire {
  return {
    ...homeWire,
    boot_id: `wire-${name}`,
    projects: homeWire.projects.map((entry) => ({
      ...entry,
      project: { ...entry.project, name },
    })),
    agents: homeWire.agents.map((agent) => ({
      ...agent,
      slot: { ...agent.slot, project: name },
    })),
    fleet: homeWire.fleet.map((row) => ({ ...row, project: name })),
  };
}

/** The project names the home's fleet rows draw, in order. */
function fleetNames(): string[] {
  return [...document.querySelectorAll('.fleet-name')].map((row) => row.textContent ?? '');
}

it('keeps the leaving home on its last wire until the deferred removal commits', () => {
  const column = mount(HomeRouter, {
    target: document.body,
    props: { initial: reading(wireNamed('alpha')), connection: connectionStub() },
  }) as unknown as HomeRouterHandle;
  app = column as unknown as Record<string, unknown>;
  flushSync();
  expect(fleetNames(), 'the first read drew its project').toEqual(['alpha']);

  // A second read lands and moves the home to its project.
  column.publish(reading(wireNamed('bravo')));
  flushSync();
  expect(fleetNames(), 'the second read replaced the first project').toEqual(['bravo']);

  // The reader leaves and comes back; the fresh subscription publishes its
  // loading record from inside the effect flush, so the inner `{#if}` reruns
  // eagerly and its branch removal is deferred while the leaving Home is
  // still mounted.
  column.leave();
  flushSync();
  seen.length = 0;

  expect(() => {
    column.enter();
    flushSync();
  }, 'the leaving home was handed a null wire').not.toThrow();

  expect(seen.length, 'the home derived its view at all').toBeGreaterThan(0);
  expect(
    seen.every((wire) => wire !== null && wire.boot_id === 'wire-bravo'),
    'the leaving home kept the wire it last drew, not an earlier one or null',
  ).toBe(true);
  expect(
    column.drawnInWindow(),
    'the leaving home still drew the second project through the deferred window',
  ).toBe('bravo');

  // The deferred commit removes the branch and draws the connected wait.
  expect(fleetNames(), 'the committed branch removal took the home away').toEqual([]);
  expect(document.body.textContent ?? '', 'the connected wait took its place').toContain(
    'Reading the fleet',
  );
});
