/**
 * The platform authenticator's own words, as the card quotes them.
 *
 * A leaf so the barrier index and the Tauri platform share one wording
 * without importing each other.
 */
export function reasonOf(why: unknown): string {
  if (typeof why === 'string' && why !== '') return why;
  if (why instanceof Error && why.message !== '') return why.message;
  return 'the platform authenticator did not answer';
}
