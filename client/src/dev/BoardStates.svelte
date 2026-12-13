<script lang="ts">
  /**
   * The board's window drawn from the server's own fixture, for the by-width
   * page: the five regions - needs you, in flight, blocked, next, the folded
   * backlog - with sample rows in every state.
   *
   * Test support for the width check; nothing the app ships imports it.
   */
  import Board from '../board/Board.svelte';
  import { boardWire, homeWire } from './fixture.data';

  // The fixture is the shape the server writes; the page's own clock starts
  // at mount, so the ages draw as the fixture states them.
  const readAt = Date.now();
</script>

<div class="board-specimen">
  <Board
    wire={homeWire}
    board={{ wire: boardWire, refused: null, readAt }}
    org="TestOrg"
    project="proj"
    dictation={false}
  />
</div>
