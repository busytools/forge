<script lang="ts">
  /**
   * The board's window drawn from a client-only sample, for the by-width
   * page: the five regions - needs you, in flight, blocked, next, the folded
   * backlog - with sample rows in every state.
   *
   * **The sample is not the server's pinned `board.json`.** That copy is the
   * server's own bytes under `salvage.test.ts`; a page that needs a row in
   * every state cannot be that file. So the sample lives beside it, reached
   * only here, and the home's fleet counts are read off the same rows.
   *
   * Test support for the width check; nothing the app ships imports it.
   */
  import Board from '../board/Board.svelte';
  import { waitOnUser } from '../board/view';
  import { boardFrom, type BoardWire } from '../wire/board';
  import { homeWire } from './fixture.data';
  import sample from './fixtures/board-by-width.json';

  // The sample is the wire's shape; the narrowing answers one, and a null
  // here would be the sample going stale, which the by-width page would show.
  const boardWire: BoardWire =
    boardFrom(sample as unknown as BoardWire) ?? (sample as unknown as BoardWire);

  // **The header's counts come from the home's fleet row**, so the sample
  // derives them from its own rows rather than pleading zero beside five
  // draws: one source, no drift.
  const rows = boardWire.projects.find((entry) => entry.project.name === 'proj')?.rows ?? [];
  const wire = {
    ...homeWire,
    fleet: homeWire.fleet.map((row) =>
      row.project === 'proj'
        ? {
            ...row,
            rows: rows.length,
            waiting_on_user: rows.filter(
              (entry) => entry.task.status === 'waiting' && waitOnUser(entry.task),
            ).length,
          }
        : row,
    ),
  };

  // The fixture is the shape the server writes; the page's own clock starts
  // at mount, so the ages draw as the fixture states them.
  const readAt = Date.now();
</script>

<div class="board-specimen">
  <Board
    {wire}
    board={{ wire: boardWire, refused: null, readAt }}
    org="TestOrg"
    project="proj"
    dictation={false}
  />
</div>
