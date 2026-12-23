/**
 * The fixture as the DEVELOPMENT route reads it, and nothing the shipped app
 * reads at all.
 *
 * **The dynamic import behind the DEV guard is what keeps it out of the
 * production bundle.** A static import defeats tree-shaking, so a dev-only
 * route guarded any other way would still ship the fixture - and the app's
 * only input is the server URL, so bundled data it could fall back to is the
 * failure `fixture.test.ts` exists to catch.
 *
 * The typed constant the tests use is in `fixture.data.ts`, which IS a
 * static import and must not be reachable from anything the app builds.
 */

import { homeFrom, type HomeWire } from '../wire/home';

/** The fixture home, or `null` in a production build. */
export async function loadFixtureHome(): Promise<HomeWire | null> {
  if (!import.meta.env.DEV) return null;
  const module = await import('./fixtures/home.json');
  // The fixture's literals widen to `string` through `resolveJsonModule`, and
  // `homeFrom` narrows every union member straight afterwards.
  return homeFrom(module.default as unknown as HomeWire);
}

/**
 * The composer drawn in every state it takes, or `null` in a production build.
 *
 * Deferred for the same reason the fixture is, and one more: the specimens are
 * mock data, so the component carrying them is imported behind the guard rather
 * than at the top of the page that draws it.
 */
export async function loadComposerStates(): Promise<
  (typeof import('./ComposerStates.svelte'))['default'] | null
> {
  if (!import.meta.env.DEV) return null;
  const module = await import('./ComposerStates.svelte');
  return module.default;
}

/**
 * The board's window drawn from the fixture, for the by-width page.
 *
 * Deferred exactly as the composer's specimens are: the fixture is mock data,
 * and only the DEV guard may reach the component that draws it.
 */
export async function loadBoardStates(): Promise<
  (typeof import('./BoardStates.svelte'))['default'] | null
> {
  if (!import.meta.env.DEV) return null;
  const module = await import('./BoardStates.svelte');
  return module.default;
}

/**
 * The models page drawn in every state it takes, for the by-width page.
 *
 * Deferred exactly as the composer's specimens are: the fixture is mock data,
 * and only the DEV guard may reach the component that draws it.
 */
export async function loadModelsStates(): Promise<
  (typeof import('./ModelsStates.svelte'))['default'] | null
> {
  if (!import.meta.env.DEV) return null;
  const module = await import('./ModelsStates.svelte');
  return module.default;
}
