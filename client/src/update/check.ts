import { platform } from '../platform';

/**
 * The version an update check found, or `null` when this build is current.
 *
 * Outside the shell a browser answers the newer release it published, or
 * `null` when none is newer. A check that could not run is not a current
 * build - the shell's words are raised so the header can draw them, because
 * "no update" and "could not check" must not draw the same line.
 */
export function checkForUpdate(): Promise<string | null> {
  return platform().checkUpdate();
}

/**
 * Act on the found update, answering with the stage that finishes it.
 *
 * This is the one place the wire's value narrows, in the platform that owns
 * the command, and it refuses rather than guessing: a stage with no words
 * would otherwise become a restart whose control the platform may not even
 * answer.
 */
export function installUpdate(): Promise<'restart' | 'browser'> {
  return platform().installUpdate();
}

/** Restart into the installed update. */
export function restartApp(): Promise<void> {
  return platform().restartApp();
}
