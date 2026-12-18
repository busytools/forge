import { describe, expect, it, vi } from 'vitest';

import type { ServerMessage, SnapshotProvenance } from '../protocol';
import type { SessionSlot } from '../wire/types';
import { StreamGate } from './stream';

const ORCHESTRATOR: SessionSlot = { org: 'TestOrg', project: 'proj', label: 'orchestrator' };

function update(seq: number | null, span = 1, text = 'x'): ServerMessage {
  return {
    kind: 'update',
    seq,
    span,
    update: {
      chat_appended: {
        key: ORCHESTRATOR,
        msg: { type: 'user', uuid: `u${seq}-${text}`, message: { role: 'user', content: text } },
      },
    },
  } as unknown as ServerMessage;
}

function seal(occupant: string, seq: number): ServerMessage {
  return {
    kind: 'update',
    seq,
    span: 1,
    update: {
      session_replaced: {
        key: ORCHESTRATOR,
        session_id: occupant,
        cwd: '/tmp',
        current_model: null,
        available_models: [],
        mode: null,
        history: [],
        dropped: 0,
        compaction_count: 0,
      },
    },
  } as unknown as ServerMessage;
}

function connected(occupant: string, seq: number): ServerMessage {
  return {
    kind: 'update',
    seq,
    span: 1,
    update: {
      connected: {
        key: ORCHESTRATOR,
        session_id: occupant,
        cwd: '/tmp',
        current_model: null,
        available_models: [],
        mode: null,
        history: [],
        dropped: 0,
        compaction_count: 0,
      },
    },
  } as unknown as ServerMessage;
}

function seqlessSeal(name: 'connected' | 'session_replaced', occupant: string): ServerMessage {
  return {
    kind: 'update',
    update: {
      [name]: {
        key: ORCHESTRATOR,
        session_id: occupant,
        cwd: '/tmp',
        current_model: null,
        available_models: [],
        mode: null,
        history: [],
        dropped: 0,
        compaction_count: 0,
      },
    },
  } as unknown as ServerMessage;
}

function spawning(seq: number, occupant: string): ServerMessage {
  return {
    kind: 'update',
    seq,
    span: 1,
    update: {
      spawning: {
        key: ORCHESTRATOR,
        session_id: occupant,
        cwd: '/tmp',
        current_model: null,
        available_models: [],
        mode: null,
        history: [],
        dropped: 0,
        compaction_count: 0,
      },
    },
  } as unknown as ServerMessage;
}

function repaired(...seqs: number[]): ServerMessage {
  return {
    kind: 'seat_frames',
    slot: ORCHESTRATOR,
    epoch: null,
    frames: seqs.map((seq) => ({ seq, update: { chat_appended: { key: ORCHESTRATOR, msg: {} } } })),
    ask: 0,
  } as unknown as ServerMessage;
}

function snap(
  occupant: string | null,
  seq: number | null,
  options: { ask?: number; provenance?: SnapshotProvenance } = {},
): ServerMessage {
  return {
    kind: 'snapshot',
    subject: { session: ORCHESTRATOR },
    ask: options.ask ?? 0,
    ...(options.provenance === undefined ? {} : { provenance: options.provenance }),
    data: { header: { session_id: occupant, seq } },
  } as unknown as ServerMessage;
}

function anchors(sessionId: string | null, seq: number): ServerMessage {
  return {
    kind: 'seat_anchors',
    seats: [{ slot: ORCHESTRATOR, session_id: sessionId, seq }],
  };
}

function refusal(ask?: number): ServerMessage {
  return {
    kind: 'error',
    what: 'seat_range',
    why: "the seat's occupant has changed since those numbers were minted",
    seat: ORCHESTRATOR,
    ...(ask === undefined ? {} : { ask }),
  } as unknown as ServerMessage;
}

function settled(seq: number, reread = false): ServerMessage {
  return {
    kind: 'settled_turns',
    slot: ORCHESTRATOR,
    turns: [],
    seq,
    reread,
  } as unknown as ServerMessage;
}

function aGate(): {
  gate: StreamGate;
  asked: { from: number; to: number }[];
  epochs: (string | null)[];
  emitted: ServerMessage[][];
} {
  const asked: { from: number; to: number }[] = [];
  const epochs: (string | null)[] = [];
  const emitted: ServerMessage[][] = [];
  const gate = new StreamGate({
    ask: (_slot, epoch, from, to) => {
      asked.push({ from, to });
      epochs.push(epoch);
      return true;
    },
    emit: (messages) => emitted.push(messages),
    follows: () => true,
  });
  return { gate, asked, epochs, emitted };
}

describe('the stream gate', () => {
  it('passes a successor straight through and advances by its span', () => {
    const { gate } = aGate();
    gate.inbound(snap('occ', 1));
    expect(gate.inbound(update(1))).toHaveLength(1);
    expect(gate.inbound(update(2, 3))).toHaveLength(1); // stands for 2, 3, 4
    expect(gate.inbound(update(5))).toHaveLength(1);
  });

  it('holds the frames above a hole, asks for the gap, and releases in order', () => {
    const { gate, asked, emitted } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    expect(gate.inbound(update(3)), 'the frame above the hole is held').toHaveLength(0);
    expect(gate.inbound(update(4))).toHaveLength(0);
    expect(asked, 'the gap is asked for exactly').toEqual([{ from: 2, to: 2 }]);

    const released = gate.inbound(repaired(2));
    expect(released, 'the answer first, then the frames it released').toHaveLength(3);
    expect((released[0] as { kind: string }).kind).toBe('seat_frames');
    expect(released.slice(1).map((m) => (m as { seq: number }).seq)).toEqual([3, 4]);
    expect(emitted, 'nothing needed the deferred path').toHaveLength(0);
  });

  it('a second hole inside the held run gets its own ask, and the run lands in order', () => {
    const { gate, asked } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    // 3 opens the hole [2,2]; 6 opens a second one, [4,5], inside the held run.
    expect(gate.inbound(update(3)), 'the first frame above a hole waits').toHaveLength(0);
    expect(gate.inbound(update(6)), 'and so does one above a second').toHaveLength(0);
    expect(asked, 'each hole gets its own ask').toEqual([
      { from: 2, to: 2 },
      { from: 4, to: 5 },
    ]);

    const first = gate.inbound(repaired(2));
    expect(first.map((m) => (m as { kind: string }).kind)).toEqual(['seat_frames', 'update']);
    expect((first[1] as { seq: number }).seq, 'the held successor follows its repair').toBe(3);

    const second = gate.inbound(repaired(3, 4, 5));
    expect(second.map((m) => (m as { kind: string }).kind)).toEqual(['seat_frames', 'update']);
    const repairedSeqs = (second[0] as { frames: { seq: number }[] }).frames.map(
      (frame) => frame.seq,
    );
    expect(repairedSeqs, 'the repaired stretch lands in sequence').toEqual([4, 5]);
    expect((second[1] as { seq: number }).seq, 'and the held frame follows it').toBe(6);
  });

  it('frames that filled a hole leave nothing missing behind them', () => {
    const { gate } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    gate.inbound(update(4)); // the hole [2,3] opens
    gate.inbound(update(2)); // out of order: drains through the update path
    gate.inbound(update(3));
    gate.askSent(ORCHESTRATOR, 1);
    // The answer says the stream restarted at 1 with no frame moved since the
    // ask, so the run resets at 1.
    gate.inbound(snap('occ', 1, { ask: 1 }));
    expect(gate.inbound(update(1)), 'the restarted run counts from one').toHaveLength(1);
    expect(gate.inbound(update(3)), 'and a hole in it is held').toHaveLength(0);
  });

  it('a repair for numbers already delivered is not queued again', () => {
    vi.useFakeTimers();
    const { gate, emitted } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    gate.inbound(update(4)); // the hole [2,3] opens
    const first = gate.inbound(repaired(2));
    expect((first[0] as { kind: string }).kind).toBe('seat_frames');
    const again = gate.inbound(repaired(2)); // the range answered twice
    expect(again, 'the duplicate repair has nothing to drain').toHaveLength(0);
    vi.advanceTimersByTime(5001);
    for (const batch of emitted) {
      for (const message of batch) {
        expect(
          (message as { seq?: number }).seq,
          'the duplicate repair was never handed out',
        ).not.toBe(2);
      }
    }
    vi.useRealTimers();
  });

  it('a frame behind the newest number still passes (the readers dedupe)', () => {
    const { gate } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    expect(gate.inbound(update(1))).toHaveLength(1);
  });

  it('an unnumbered frame passes untouched and uncounted', () => {
    const { gate } = aGate();
    gate.inbound(snap('occ', 1));
    expect(gate.inbound(update(null))).toHaveLength(1);
    expect(gate.inbound(update(null))).toHaveLength(1);
    // Still expecting 1: the unnumbered frames consumed no numbers.
    expect(gate.inbound(update(1))).toHaveLength(1);
  });

  it('a numbered seal under the same occupant restarts the count and bumps the generation', () => {
    const { gate, asked, emitted } = aGate();
    gate.inbound(snap('occ', 1));
    const before = gate.generation(ORCHESTRATOR);
    gate.inbound(seal('occ', 1));
    expect(gate.generation(ORCHESTRATOR), 'the numbered seal resets the run').toBe(before + 1);
    gate.inbound(update(1));
    gate.inbound(update(2, 5)); // stands for 2..6; expecting is 7
    // The same occupant seals again - a restart, which the server also mints
    // from 1 - and the gate must count from 1 with it.
    gate.inbound(seal('occ', 7));
    expect(gate.inbound(update(1)), 'the restarted run counts from one').toHaveLength(1);
    expect(gate.inbound(update(3)), 'and a hole in it is held').toHaveLength(0);
    expect(asked, 'the hole in the restarted run is asked for').toEqual([{ from: 2, to: 2 }]);
    expect(emitted, 'nothing released early').toHaveLength(0);
  });

  it('a snapshot naming another occupant resets the run', () => {
    const { gate } = aGate();
    gate.inbound(snap('A', 1));
    gate.inbound(update(1));
    gate.askSent(ORCHESTRATOR, 1);
    const before = gate.generation(ORCHESTRATOR);
    gate.inbound(snap('B', 1, { ask: 1 }));
    expect(gate.generation(ORCHESTRATOR), 'the occupant change is a run reset').toBe(before + 1);
    expect(gate.inbound(update(1)), 'the new occupant counts from one').toHaveLength(1);
    expect(gate.inbound(update(3)), 'and a hole in the new epoch is held').toHaveLength(0);
  });

  it('a current-generation outrun answer is stale and does not rewind the count', () => {
    const { gate, asked } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    gate.inbound(update(2));
    gate.askSent(ORCHESTRATOR, 1);
    // The answer's travel is the outrun: live frames land while it is out.
    gate.inbound(update(3));
    gate.inbound(snap('occ', 2, { ask: 1 }));
    expect(gate.inbound(update(4)), 'the next frame is a successor').toHaveLength(1);
    expect(asked, 'and no range is asked for').toEqual([]);
  });

  it('a current-generation lowering answer with no frame moved is a restart', () => {
    const { gate } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    gate.inbound(update(2));
    gate.askSent(ORCHESTRATOR, 1);
    const before = gate.generation(ORCHESTRATOR);
    // Nothing arrived after the ask, so the lower answer is the stream
    // restarting under the same occupant.
    gate.inbound(snap('occ', 1, { ask: 1 }));
    expect(gate.generation(ORCHESTRATOR), 'the restart is a run reset').toBe(before + 1);
    expect(gate.inbound(update(1)), 'the restarted run counts from one').toHaveLength(1);
    expect(gate.inbound(update(3)), 'and 3 opens a hole').toHaveLength(0);
    expect(gate.inbound(repaired(2)).length).toBeGreaterThan(0);
  });

  it('two answers in flight are judged one ask each by ask id', () => {
    // Two asks can be out at once (a read bound retries while the first
    // answer travels). Each answer is judged by the mark carrying its own id.
    const { gate, asked } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    gate.inbound(update(2));
    gate.askSent(ORCHESTRATOR, 11);
    gate.inbound(update(3));
    gate.askSent(ORCHESTRATOR, 12);
    // The first answer was encoded before frame 3, the second after it.
    gate.inbound(snap('occ', 2, { ask: 11 }));
    gate.inbound(snap('occ', 4, { ask: 12 }));
    expect(gate.inbound(update(4)), 'the next frame is a successor').toHaveLength(1);
    expect(asked, 'and no range is asked for').toEqual([]);
  });

  it('a fresh subscribe adopts a busy seat answer', () => {
    // Production order: the ask goes out before the seat's state exists, and
    // the answer names a number far above 1. Refusing it would ask for the
    // whole history - the cost the gate exists to close.
    const { gate, asked } = aGate();
    gate.askSent(ORCHESTRATOR, 1);
    gate.inbound(snap('occ', 4000, { ask: 1 }));
    expect(gate.inbound(update(4000)), 'the first live frame is a successor').toHaveLength(1);
    expect(asked, 'and nothing is asked for').toEqual([]);
  });

  it('a revisit after a release adopts the seat answer', () => {
    const { gate, asked } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    gate.releaseSeat(ORCHESTRATOR);
    gate.askSent(ORCHESTRATOR, 1);
    gate.inbound(snap('occ', 900, { ask: 1 }));
    expect(gate.inbound(update(900)), 'the seat continues from its answer').toHaveLength(1);
    expect(asked, 'and nothing is asked for').toEqual([]);
  });

  it('an answer that outlived a numbered seal is refused as pre-reset', () => {
    // The ask went out, the run restarted, and the answer - encoded under the
    // old numbering - lands after the new run. Its mark is an older
    // generation, so it cannot anchor the new run.
    const { gate, asked } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    gate.askSent(ORCHESTRATOR, 1);
    gate.inbound(seal('occ', 2));
    gate.inbound(update(1));
    gate.inbound(update(2));
    gate.inbound(snap('occ', 50, { ask: 1 }));
    expect(gate.inbound(update(9)), 'a frame above the new count is held').toHaveLength(0);
    expect(asked, 'and its range is asked for').toEqual([{ from: 3, to: 8 }]);
  });

  it('an answer from before a seal is refused with no frames after it', () => {
    const { gate, asked } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    gate.askSent(ORCHESTRATOR, 1);
    gate.inbound(seal('occ', 2));
    gate.inbound(snap('occ', 50, { ask: 1 }));
    expect(gate.inbound(update(9)), 'the restarted run owes its numbers from one').toHaveLength(0);
    expect(asked, 'and the gap is asked for').toEqual([{ from: 1, to: 8 }]);
  });

  it('a mark is recorded at ask-sent and consumed by its ask id', () => {
    const { gate, asked } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    gate.inbound(update(2));
    gate.askSent(ORCHESTRATOR, 7);
    // The answer carrying another ask id is untracked and ignored on an
    // anchored seat: it neither adopts nor consumes mark 7.
    gate.inbound(snap('occ', 10, { ask: 99 }));
    expect(gate.inbound(update(4)), 'the untracked answer did not move the count').toHaveLength(0);
    expect(asked, 'the hole from 3 is asked for').toEqual([{ from: 3, to: 3 }]);
    // The answer carrying ask 7 is consumed by its own id.
    gate.inbound(snap('occ', 12, { ask: 7 }));
    expect(gate.inbound(update(12)), 'the tracked answer adopted its count').toHaveLength(1);
  });

  it('an untracked snapshot on an anchored seat is ignored', () => {
    const { gate, asked } = aGate();
    gate.inbound(snap('occ', 5));
    gate.inbound(update(5));
    gate.inbound(snap('occ', 20));
    expect(gate.inbound(update(7)), 'the ignored snapshot did not adopt 20').toHaveLength(0);
    expect(asked, 'the hole above the anchor is asked for').toEqual([{ from: 6, to: 6 }]);
  });

  it('an untracked snapshot anchors an unanchored seat without bumping the generation', () => {
    const { gate } = aGate();
    const before = gate.generation(ORCHESTRATOR);
    gate.inbound(snap('occ', 9));
    expect(gate.generation(ORCHESTRATOR), 'an initial anchor is not a run reset').toBe(before);
    expect(gate.inbound(update(9)), 'the anchored successor passes').toHaveLength(1);
  });

  it('an unknown ask is ignored on an anchored seat', () => {
    const { gate, asked } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    gate.askSent(ORCHESTRATOR, 5);
    gate.inbound(snap('occ', 8, { ask: 6 }));
    expect(gate.inbound(update(3)), 'the unknown ask did not adopt 8').toHaveLength(0);
    expect(asked, 'the hole from 2 is asked for').toEqual([{ from: 2, to: 2 }]);
  });

  it('askLost drops only the mark with that ask id', () => {
    const { gate } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    gate.inbound(update(2));
    gate.askSent(ORCHESTRATOR, 1);
    gate.askSent(ORCHESTRATOR, 2);
    gate.inbound(update(3));
    gate.askLost(ORCHESTRATOR, 1);
    // Ask 1 was lost; ask 2 remains current-generation at frames 3 and judges
    // the answer to it.
    gate.inbound(snap('occ', 2, { ask: 1 }));
    expect(gate.inbound(update(4)), 'the lost ask was not tracked').toHaveLength(1);
    gate.askLost(ORCHESTRATOR, 2);
    gate.askSent(ORCHESTRATOR, 3);
    gate.inbound(snap('occ', 10, { ask: 3 }));
    expect(gate.inbound(update(10)), 'the live ask adopted its answer').toHaveLength(1);
  });

  it('askLost drops a lost range ask so its refusal is spent', () => {
    const { gate, asked } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    gate.rangeAskSent(ORCHESTRATOR, 21);
    gate.askLost(ORCHESTRATOR, 21);
    const before = gate.generation(ORCHESTRATOR);
    gate.inbound(refusal(21));
    expect(gate.generation(ORCHESTRATOR), 'the lost range ask is spent').toBe(before);
    expect(gate.inbound(update(2)), 'the seat stayed anchored').toHaveLength(1);
    expect(asked, 'the lost ask opened no ask').toEqual([]);
  });

  it('a new ask does not clear an older pre-reset mark judgment', () => {
    // C2: marks queue per ask id; a newer ask never makes an older mark look
    // current.
    const { gate } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    gate.askSent(ORCHESTRATOR, 1);
    gate.inbound(seal('occ', 5)); // bumps the generation
    gate.inbound(update(1));
    gate.inbound(update(2));
    gate.askSent(ORCHESTRATOR, 2);
    // The older mark's answer is pre-reset even though a newer ask is out.
    gate.inbound(snap('occ', 9, { ask: 1 }));
    expect(gate.inbound(update(3)), 'the pre-reset answer did not adopt 9').toHaveLength(1);
    // The current-generation mark still adopts.
    gate.inbound(snap('occ', 6, { ask: 2 }));
    expect(gate.inbound(update(6)), 'the current mark adopted 6').toHaveLength(1);
  });

  it('askLost with no pending mark leaves the state alone', () => {
    const { gate, asked } = aGate();
    gate.askLost(ORCHESTRATOR, 1);
    gate.asksLost();
    gate.inbound(anchors('occ', 6));
    gate.askLost(ORCHESTRATOR, 2);
    gate.askSent(ORCHESTRATOR, 3);
    gate.inbound(snap('occ', 1, { ask: 3 }));
    expect(gate.inbound(update(2)), 'a frame above the restarted count is held').toHaveLength(0);
    expect(asked, 'the mark pushed after the no-ops was consumed intact').toEqual([
      { from: 1, to: 1 },
    ]);
  });

  it('asksLost clears every pending mark so an answer is untracked', () => {
    const { gate } = aGate();
    gate.inbound(anchors('occ', 6));
    gate.askSent(ORCHESTRATOR, 1);
    // The socket dropped: no answer can arrive on it, so its marks go.
    gate.asksLost();
    gate.inbound(snap('occ', 1, { ask: 1 }));
    // Untracked on an anchored seat: the anchored count stays at 6.
    expect(gate.inbound(update(6)), 'the anchored successor passes').toHaveLength(1);
    expect(gate.inbound(update(8)), 'the hole above the anchor is held').toHaveLength(0);
  });

  it('asksLost clears range-ask entries so a later refusal is spent', () => {
    const { gate, asked } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    gate.rangeAskSent(ORCHESTRATOR, 21);
    gate.asksLost();
    const before = gate.generation(ORCHESTRATOR);
    gate.inbound(refusal(21));
    expect(gate.generation(ORCHESTRATOR), 'the dropped range ask is spent').toBe(before);
    expect(gate.inbound(update(2)), 'the seat stayed anchored').toHaveLength(1);
    expect(asked, 'the dropped ask opened no ask').toEqual([]);
  });

  it('a repair that lands while settled advances the count', () => {
    const { gate, asked } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    gate.inbound(update(2));
    expect(gate.inbound(repaired(3)), 'the repair still reaches the readers').toHaveLength(1);
    // A duplicate repair for numbers already delivered must not rewind the
    // count either, or the next live frame waits on a phantom gap.
    expect(gate.inbound(repaired(2)), 'the duplicate passes through').toHaveLength(1);
    expect(gate.inbound(update(4)), 'the next frame is a successor').toHaveLength(1);
    expect(asked, 'no phantom ask').toEqual([]);
  });

  it('a numbered seal passes at once, bumps the generation and starts the count over', () => {
    const { gate, emitted } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    gate.inbound(update(3)); // held, asking
    const before = gate.generation(ORCHESTRATOR);
    const sealFrame = seal('new-occupant', 4);
    expect(gate.inbound(sealFrame), 'the seal goes out at once').toHaveLength(1);
    expect(gate.generation(ORCHESTRATOR)).toBe(before + 1);
    // The hold died with the old epoch, and the new count is 1.
    expect(emitted).toHaveLength(0);
    expect(gate.inbound(update(1))).toHaveLength(1);
  });

  it('a spawning frame resets nothing', () => {
    const { gate, epochs } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    const before = gate.generation(ORCHESTRATOR);
    expect(gate.inbound(spawning(2, 'new'))).toHaveLength(1);
    expect(gate.generation(ORCHESTRATOR), 'spawning is not a run reset').toBe(before);
    // The epoch is still the old occupant: a hole after the spawning frame
    // asks under it.
    expect(gate.inbound(update(4))).toHaveLength(0);
    expect(epochs, 'spawning did not move the epoch').toEqual(['occ']);
  });

  it('a seq-less seal resets nothing', () => {
    for (const name of ['session_replaced', 'connected'] as const) {
      const { gate, asked, epochs } = aGate();
      gate.inbound(snap('occ', 1));
      gate.inbound(update(1));
      gate.inbound(anchors('occ', 7));
      const before = gate.generation(ORCHESTRATOR);
      expect(
        gate.inbound(seqlessSeal(name, 'new')),
        'the unnumbered seal passes through',
      ).toHaveLength(1);
      expect(gate.generation(ORCHESTRATOR), `${name} seq-less seal resets nothing`).toBe(before);
      expect(gate.inbound(update(7)), 'the anchored successor still applies').toHaveLength(1);
      expect(gate.inbound(update(9)), 'a hole after the anchored frame is held').toHaveLength(0);
      expect(asked, 'the seq-less seal reset the count').toEqual([{ from: 8, to: 8 }]);
      expect(epochs, 'the seq-less seal changed the epoch').toEqual(['occ']);
    }
  });

  it('a handoff snapshot resets the run to its epoch and seq', () => {
    const { gate, emitted } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    expect(gate.inbound(update(3)), 'the frame above the hole is held').toHaveLength(0);
    const before = gate.generation(ORCHESTRATOR);
    expect(
      gate.inbound(snap('next', 10, { provenance: { kind: 'handoff' } })),
      'the handoff passes through',
    ).toHaveLength(1);
    expect(gate.generation(ORCHESTRATOR), 'the handoff is a run reset').toBe(before + 1);
    expect(emitted, 'the pre-handoff hold was dropped, not released').toHaveLength(0);
    expect(gate.inbound(update(10)), 'the handoff successor applies').toHaveLength(1);
    expect(gate.inbound(update(12)), 'a hole above the handoff is held').toHaveLength(0);
  });

  it('a fresh replacement or catch_up snapshot resets the run, a stale one leaves it alone', () => {
    for (const kind of ['replacement', 'catch_up'] as const) {
      const fresh = aGate();
      fresh.gate.inbound(snap('A', 1));
      fresh.gate.inbound(update(1));
      fresh.gate.inbound(update(2));
      const before = fresh.gate.generation(ORCHESTRATOR);
      fresh.gate.inbound(snap('B', 1, { provenance: { kind, fresh: true } }));
      expect(fresh.gate.generation(ORCHESTRATOR), `${kind} fresh resets`).toBe(before + 1);
      expect(fresh.gate.inbound(update(1)), `${kind} fresh adopted its count`).toHaveLength(1);

      const stale = aGate();
      stale.gate.inbound(snap('A', 10));
      stale.gate.inbound(update(10));
      stale.gate.inbound(update(11));
      const staleBefore = stale.gate.generation(ORCHESTRATOR);
      stale.gate.inbound(snap('A', 2, { provenance: { kind, fresh: false } }));
      expect(stale.gate.generation(ORCHESTRATOR), `${kind} stale leaves the run`).toBe(staleBefore);
      expect(stale.gate.inbound(update(12)), `${kind} stale did not rewind the count`).toHaveLength(
        1,
      );
      expect(stale.asked, `${kind} stale opened no ask`).toEqual([]);
    }
  });

  it('an ahead answer clears the hold and adopts its count', () => {
    vi.useFakeTimers();
    try {
      const { gate, emitted } = aGate();
      gate.inbound(snap('occ', 1));
      gate.inbound(update(1));
      expect(gate.inbound(update(3)), 'the frame above the hole is held').toHaveLength(0);
      gate.askSent(ORCHESTRATOR, 1);
      expect(
        gate.inbound(snap('occ', 5, { ask: 1 })),
        'the ahead answer passes through',
      ).toHaveLength(1);
      // The hold is gone: no deadline release and no re-ask.
      vi.advanceTimersByTime(5001);
      expect(emitted, 'the cleared hold was released late').toHaveLength(0);
      expect(gate.inbound(update(5)), 'the successor of the adopted count passes').toHaveLength(1);
      expect(gate.inbound(update(7)), 'a new hole above it is held').toHaveLength(0);
    } finally {
      vi.useRealTimers();
    }
  });

  it('a lowering restart resets the whole run to its baseline', () => {
    vi.useFakeTimers();
    try {
      const { gate, asked, emitted } = aGate();
      gate.inbound(anchors('occ', 6));
      gate.inbound(update(6));
      expect(gate.inbound(update(8)), 'the frame above the hole is held').toHaveLength(0);
      gate.rangeAskSent(ORCHESTRATOR, 1);
      gate.askSent(ORCHESTRATOR, 2);
      // No frame arrived after ask 2; a lower seq is a server restart.
      gate.inbound(snap('occ', 3, { ask: 2 }));
      vi.advanceTimersByTime(5001);
      expect(emitted, 'the pre-restart hold was dropped, not released').toHaveLength(0);
      expect(gate.inbound(update(3)), 'the restarted run counts from 3').toHaveLength(1);
      expect(gate.inbound(update(4)), 'and its successor applies').toHaveLength(1);
      // The range ask from before the restart is cleared: its refusal is spent.
      const askedBefore = asked.length;
      gate.inbound(refusal(1));
      expect(gate.inbound(update(5)), 'the restart kept the seat anchored').toHaveLength(1);
      expect(asked.length, 'the pre-restart refusal unanchored the seat').toBe(askedBefore);
    } finally {
      vi.useRealTimers();
    }
  });

  it('an active seat_range refusal clears the hold and unanchors the seat', () => {
    const { gate, emitted, asked } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    expect(gate.inbound(update(4))).toHaveLength(0);
    const before = gate.generation(ORCHESTRATOR);
    gate.rangeAskSent(ORCHESTRATOR, 21);
    expect(gate.inbound(refusal(21))).toHaveLength(1);
    expect(gate.generation(ORCHESTRATOR), 'the active refusal resets the run').toBe(before + 1);
    expect(emitted, 'a refused hold is dropped, not released').toHaveLength(0);
    expect(gate.inbound(update(5)), 'an unanchored frame passes through').toHaveLength(1);
    expect(asked, 'the cleared seat opened no ask').toEqual([{ from: 2, to: 3 }]);
  });

  it('a pre-reset seat_range refusal is spent', () => {
    const { gate, asked } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    gate.inbound(update(3));
    expect(asked, 'precondition: the hole is asked for').toEqual([{ from: 2, to: 2 }]);
    gate.rangeAskSent(ORCHESTRATOR, 1);
    gate.inbound(anchors('occ', 6));
    const before = gate.generation(ORCHESTRATOR);
    gate.inbound(refusal(1));
    expect(gate.generation(ORCHESTRATOR), 'a spent refusal resets nothing').toBe(before);
    expect(gate.inbound(update(6)), 'the anchor kept its count').toHaveLength(1);
    expect(gate.inbound(update(8)), 'the hole above the anchor is held').toHaveLength(0);
    expect(asked, 'only the hole above the anchor was asked').toEqual([
      { from: 2, to: 2 },
      { from: 7, to: 7 },
    ]);
  });

  it('a refusal with an unknown or absent ask is spent', () => {
    const { gate } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    const before = gate.generation(ORCHESTRATOR);
    gate.inbound(refusal());
    gate.inbound(refusal(99));
    expect(gate.generation(ORCHESTRATOR), 'unknown asks reset nothing').toBe(before);
    expect(gate.inbound(update(2)), 'the seat stayed anchored').toHaveLength(1);
  });

  it('the first active refusal bumps the generation so a second in-flight refusal is spent', () => {
    const { gate, asked } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    gate.rangeAskSent(ORCHESTRATOR, 1);
    gate.rangeAskSent(ORCHESTRATOR, 2);
    const before = gate.generation(ORCHESTRATOR);
    gate.inbound(refusal(1));
    expect(gate.generation(ORCHESTRATOR), 'the first refusal bumped once').toBe(before + 1);
    gate.inbound(refusal(2));
    expect(gate.generation(ORCHESTRATOR), 'the second refusal was spent').toBe(before + 1);
    // Unanchored, so a frame passes through and asks nothing.
    expect(gate.inbound(update(5))).toHaveLength(1);
    expect(asked, 'no extra ask').toEqual([]);
  });

  it('seat_frames removes the range ask entry it answers', () => {
    const { gate, asked } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    gate.inbound(update(3));
    gate.rangeAskSent(ORCHESTRATOR, 1);
    gate.inbound({ ...repaired(2), ask: 1 } as unknown as ServerMessage);
    const before = gate.generation(ORCHESTRATOR);
    // The ask was answered, so a later refusal for it is spent.
    gate.inbound(refusal(1));
    expect(gate.generation(ORCHESTRATOR)).toBe(before);
    expect(asked).toEqual([{ from: 2, to: 2 }]);
  });

  it('the generation bumps on each of the seven run-reset events', () => {
    // The shared lockstep table: the same seven events bump the generation in
    // both the gate and the seat store.
    const cases: { name: string; run: (gate: StreamGate) => void }[] = [
      {
        name: 'numbered connected/session_replaced seal',
        run: (gate) => {
          gate.inbound(snap('occ', 1));
          gate.inbound(seal('occ', 5));
        },
      },
      {
        name: 'seat_anchors entry',
        run: (gate) => {
          gate.inbound(snap('occ', 1));
          gate.inbound(anchors('occ', 5));
        },
      },
      {
        name: 'handoff snapshot',
        run: (gate) => {
          gate.inbound(snap('occ', 1));
          gate.inbound(snap('occ', 5, { provenance: { kind: 'handoff' } }));
        },
      },
      {
        name: 'fresh replacement snapshot',
        run: (gate) => {
          gate.inbound(snap('occ', 1));
          gate.inbound(snap('occ', 5, { provenance: { kind: 'replacement', fresh: true } }));
        },
      },
      {
        name: 'fresh catch_up snapshot',
        run: (gate) => {
          gate.inbound(snap('occ', 1));
          gate.inbound(snap('occ', 5, { provenance: { kind: 'catch_up', fresh: true } }));
        },
      },
      {
        name: 'adopted answer that changes the occupant',
        run: (gate) => {
          gate.inbound(snap('occ', 1));
          gate.askSent(ORCHESTRATOR, 1);
          gate.inbound(snap('other', 1, { ask: 1 }));
        },
      },
      {
        name: 'adopted answer that restarts the run',
        run: (gate) => {
          gate.inbound(snap('occ', 5));
          gate.inbound(update(5));
          gate.askSent(ORCHESTRATOR, 1);
          gate.inbound(snap('occ', 1, { ask: 1 }));
        },
      },
      {
        name: 'active seat_range refusal',
        run: (gate) => {
          gate.inbound(snap('occ', 1));
          gate.rangeAskSent(ORCHESTRATOR, 1);
          gate.inbound(refusal(1));
        },
      },
    ];
    for (const entry of cases) {
      const { gate } = aGate();
      entry.run(gate);
      expect(gate.generation(ORCHESTRATOR), entry.name).toBeGreaterThan(0);
    }
  });

  it('the generation is 0 for an unseen seat', () => {
    const { gate } = aGate();
    expect(gate.generation(ORCHESTRATOR)).toBe(0);
  });

  it('releases the hold when the cap is reached', () => {
    const { gate, emitted } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    for (let n = 3; n < 3 + 256; n += 1) gate.inbound(update(n));
    expect(emitted, 'the cap released the frames').toHaveLength(1);
    const released = emitted[0] ?? [];
    expect(released[0]).toMatchObject({ seq: 3 });
  });

  it('releases the hold when the socket cannot ask', () => {
    const emitted: ServerMessage[][] = [];
    const gate = new StreamGate({
      ask: () => false,
      emit: (m) => emitted.push(m),
      follows: () => true,
    });
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    expect(gate.inbound(update(3))).toHaveLength(0);
    expect(emitted, 'no answer is coming, so nothing waits').toHaveLength(1);
  });

  it('releases the hold when the answer never comes', () => {
    vi.useFakeTimers();
    const { gate, emitted } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    gate.inbound(update(3));
    vi.advanceTimersByTime(5001);
    expect(emitted, 'the deadline released the frames').toHaveLength(1);
    vi.useRealTimers();
  });

  it('answers a snapshot by adopting its header', () => {
    const { gate } = aGate();
    const snapshot = {
      kind: 'snapshot',
      subject: { session: ORCHESTRATOR },
      ask: 0,
      data: { header: { session_id: 'occupant', seq: 5 } },
    } as unknown as ServerMessage;
    gate.inbound(snapshot);
    // The answer names the next number: 5. A frame at 5 is a successor.
    expect(gate.inbound(update(5))).toHaveLength(1);
  });

  it('a seat nothing has vouched for passes through, and asks for nothing', () => {
    const { gate, asked } = aGate();
    // Fleet news riding a coarser watch (the home's): numbered on a stream
    // this connection never subscribed to. Asking for the stretch below it
    // demands a whole history nobody opened - and an awake seat refuses the
    // ask outright, which reappears on the next fleet frame and loops
    // (measured live, 2026-10-15).
    expect(gate.inbound(update(6957))).toHaveLength(1);
    expect(asked, 'a seat nothing follows opens no ask').toEqual([]);
    // Once a snapshot vouches for the seat, its numbers are held as usual.
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    expect(gate.inbound(update(3)), 'a hole in a followed seat is still held').toHaveLength(0);
    expect(asked, 'and it is asked for').toEqual([{ from: 2, to: 2 }]);
  });

  it('a seat the connection lets go stops being sequenced, handing over what it held', () => {
    const { gate, asked, emitted } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    expect(gate.inbound(update(3)), 'held above the hole').toHaveLength(0);
    const askedBefore = asked.length;
    gate.releaseSeat(ORCHESTRATOR);
    const handed = emitted.flat().map((m) => (m as { seq?: number }).seq);
    expect(handed, 'the held frame is handed over, not dropped').toContain(3);
    // Fleet news for a seat nobody follows passes through and asks nothing
    // (the review's finding: an anchor that outlived its subscription asked
    // for the whole missed stretch on every next news frame).
    expect(gate.inbound(update(6957))).toHaveLength(1);
    expect(asked.length, 'a left seat opens no ask').toBe(askedBefore);
    // A later subscribe anchors it again from its own snapshot.
    gate.inbound(snap('occ', 9));
    expect(gate.inbound(update(20)), 'a hole in the re-anchored seat is held').toHaveLength(0);
    expect(asked.at(-1), 'and asked for, from the snapshot own number').toEqual({
      from: 9,
      to: 19,
    });
  });

  it('releaseSeat clears marks and range asks', () => {
    const { gate } = aGate();
    gate.inbound(snap('occ', 1));
    gate.askSent(ORCHESTRATOR, 1);
    gate.rangeAskSent(ORCHESTRATOR, 2);
    gate.releaseSeat(ORCHESTRATOR);
    const before = gate.generation(ORCHESTRATOR);
    gate.inbound(refusal(2));
    expect(gate.generation(ORCHESTRATOR), 'the released range ask is gone').toBe(before);
    // The released ask's mark is gone too: on re-anchor its answer is untracked.
    gate.inbound(snap('occ', 1));
    gate.inbound(snap('occ', 8, { ask: 1 }));
    expect(gate.inbound(update(1)), 'the untracked answer did not move the count').toHaveLength(1);
    expect(gate.inbound(update(3)), 'and the anchored count holds its hole').toHaveLength(0);
  });

  it('a snapshot for a seat the connection has let go anchors nothing', () => {
    const asked: { from: number; to: number }[] = [];
    const gate = new StreamGate({
      ask: (_slot, _epoch, from, to) => {
        asked.push({ from, to });
        return true;
      },
      emit: () => {},
      follows: () => false,
    });
    // The tail of a subscription already over: it passes through (nothing is
    // dropped), and the fleet news that follows is not sequenced.
    expect(gate.inbound(snap('occ', 1)), 'the late snapshot passes through').toHaveLength(1);
    expect(gate.inbound(update(6957))).toHaveLength(1);
    expect(asked, 'nothing is sequenced, nothing is asked').toEqual([]);
  });

  it('a released seat re-anchors without the old occupant', () => {
    const { gate, epochs, asked } = aGate();
    gate.inbound(snap('occA', 1));
    gate.inbound(update(1));
    gate.releaseSeat(ORCHESTRATOR);
    // A later subscribe whose answer names no occupant (a seat between
    // occupants): the released epoch must not survive into asks - a stale one
    // is refused and re-opens the hole on every next news frame.
    gate.inbound({
      kind: 'snapshot',
      subject: { session: ORCHESTRATOR },
      ask: 0,
      data: { header: { seq: 9 } },
    } as unknown as ServerMessage);
    expect(gate.inbound(update(20)), 'a hole in the re-anchored seat is held').toHaveLength(0);
    expect(asked.at(-1), 'and asked for').toEqual({ from: 9, to: 19 });
    expect(epochs.at(-1), 'the ask carries no occupant, not the released one').toBeNull();
  });

  it('an anchor resumes a followed seat without asking for the parked stretch', () => {
    const { gate, asked } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    expect(gate.inbound(anchors('occ', 6)), 'the anchor passes through').toHaveLength(1);
    expect(gate.inbound(update(6))).toHaveLength(1);
    expect(asked, 'nothing is asked for the parked stretch').toEqual([]);
  });

  it('an anchor clears an open hold and lets the next number continue', () => {
    vi.useFakeTimers();
    try {
      const { gate, asked, emitted } = aGate();
      gate.inbound(snap('occ', 1));
      gate.inbound(update(1));
      expect(gate.inbound(update(3)), 'the frame above the hole is held').toHaveLength(0);
      expect(asked, 'precondition: the hole is asked for').toEqual([{ from: 2, to: 2 }]);
      expect(gate.inbound(anchors('occ', 6)), 'the anchor passes at once').toHaveLength(1);
      // The held frame's deadline must be gone, not merely quiet: past it,
      // nothing is released and no second ask goes out.
      vi.advanceTimersByTime(5001);
      expect(emitted, 'the held frame was dropped, not released').toHaveLength(0);
      expect(asked, 'the cleared hold asked again').toEqual([{ from: 2, to: 2 }]);
      expect(gate.inbound(update(6))).toHaveLength(1);
      expect(asked, 'only the pre-anchor ask went out').toEqual([{ from: 2, to: 2 }]);
    } finally {
      vi.useRealTimers();
    }
  });

  it('an anchor anchors a followed seat that has never snapshotted', () => {
    const { gate, asked, epochs } = aGate();
    expect(gate.inbound(anchors('next', 5)), 'the anchor passes through').toHaveLength(1);
    expect(gate.inbound(update(5)), 'the anchored successor passes').toHaveLength(1);
    expect(gate.inbound(update(7)), 'a frame above the anchored number is held').toHaveLength(0);
    expect(asked, 'the hole above the anchored frame is asked for').toEqual([{ from: 6, to: 6 }]);
    expect(epochs, 'the ask carries the anchor occupant').toEqual(['next']);
  });

  it('a stale snapshot answer behind an anchor does not adopt a lower number', () => {
    const { gate, asked } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    gate.askSent(ORCHESTRATOR, 1);
    gate.inbound(anchors('occ', 10));
    gate.inbound(snap('occ', 3, { ask: 1 }));
    expect(gate.inbound(update(10)), 'the anchored number still passes').toHaveLength(1);
    expect(asked, 'the stale answer rewound the count').toEqual([]);
  });

  it('a snapshot answer naming no tracked ask mark is ignored on an anchored seat', () => {
    const { gate, asked } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    gate.inbound(anchors('occ', 10));
    // No mark exists for the answer's ask id, so it cannot judge this run:
    // the anchored count stays where the anchor put it.
    gate.inbound(snap('occ', 3));
    expect(gate.inbound(update(10)), 'the anchored number still passes').toHaveLength(1);
    expect(asked, 'the untracked answer rewound the count').toEqual([]);
  });

  it('an anchor for an unfollowed seat leaves it unsequenced', () => {
    const asked: { from: number; to: number }[] = [];
    const gate = new StreamGate({
      ask: (_slot, _epoch, from, to) => {
        asked.push({ from, to });
        return true;
      },
      emit: () => {},
      follows: () => false,
    });
    expect(gate.inbound(anchors('occ', 6)), 'the anchor still passes through').toHaveLength(1);
    expect(gate.inbound(update(20)), 'the unfollowed seat passes through').toHaveLength(1);
    expect(asked, 'nothing is sequenced, nothing is asked').toEqual([]);
  });

  it('an active refusal leaves the seat unanchored until a tracked snapshot', () => {
    const { gate, asked } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    expect(gate.inbound(update(3)), 'the frame above the hole is held').toHaveLength(0);
    expect(asked, 'precondition: the hole is asked for').toEqual([{ from: 2, to: 2 }]);
    gate.rangeAskSent(ORCHESTRATOR, 1);
    expect(gate.inbound(refusal(1))).toHaveLength(1);
    expect(gate.inbound(update(5)), 'an unanchored frame passes through').toHaveLength(1);
    expect(asked, 'and opens no ask').toEqual([{ from: 2, to: 2 }]);
    gate.askSent(ORCHESTRATOR, 22);
    gate.inbound(snap('occ', 8, { ask: 22 }));
    expect(gate.inbound(update(8)), 'the anchored successor passes').toHaveLength(1);
    expect(asked, 'and asks nothing').toEqual([{ from: 2, to: 2 }]);
  });

  it('an answer anchoring a refused seat owes the frames frozen above its count', () => {
    const { gate, asked } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    gate.inbound(update(3));
    expect(asked, 'precondition: the hole asked for its range').toEqual([{ from: 2, to: 2 }]);
    gate.rangeAskSent(ORCHESTRATOR, 21);
    gate.inbound(refusal(21));
    gate.askSent(ORCHESTRATOR, 22);

    // Frame 4 passes through unanchored, uncounted and unasked.
    expect(gate.inbound(update(4))).toHaveLength(1);
    expect(asked, 'an unanchored frame opened an ask').toEqual([{ from: 2, to: 2 }]);

    // The tracked answer anchors at seq 3 and asks for 3..4 above its count.
    expect(gate.inbound(snap('occ', 3, { ask: 22 }))).toHaveLength(1);
    expect(asked, 'the stretch above the anchoring answer was not asked').toEqual([
      { from: 2, to: 2 },
      { from: 3, to: 4 },
    ]);

    // The repair drains in order for the readers.
    const released = gate.inbound(repaired(3, 4));
    expect(released).toHaveLength(1);
    const batch = released[0] as { kind: string; frames: { seq: number }[] };
    expect(batch.kind).toBe('seat_frames');
    expect(batch.frames.map((frame) => frame.seq)).toEqual([3, 4]);
  });

  it('a post-refusal tracked answer anchors the seat at its own count', () => {
    const { gate, asked } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    expect(gate.inbound(update(3)), 'the frame above the hole is held').toHaveLength(0);
    expect(asked, 'precondition: the hole was asked for').toEqual([{ from: 2, to: 2 }]);
    gate.askSent(ORCHESTRATOR, 1);
    gate.rangeAskSent(ORCHESTRATOR, 2);
    gate.inbound(update(4));
    gate.inbound(refusal(2));
    // A refusal keeps the old marks as pre-reset: an answer to the
    // pre-refusal ask id cannot anchor the refused seat.
    const beforeGen = gate.generation(ORCHESTRATOR);
    expect(gate.inbound(snap('occ', 8, { ask: 1 }))).toHaveLength(1);
    expect(gate.generation(ORCHESTRATOR), 'the pre-reset answer reset the run').toBe(beforeGen);
    const askedBefore = asked.length;
    // A frame above the pre-reset answer's count passes unanchored. An answer
    // that anchored at 8 would hold it above the hole 8..8 and ask for it.
    expect(
      gate.inbound(update(9)),
      'an unanchored frame above the pre-reset count passes',
    ).toHaveLength(1);
    expect(asked, 'the pre-reset answer opened a range ask').toHaveLength(askedBefore);
    expect(gate.inbound(update(7)), 'an unanchored frame passes through').toHaveLength(1);
    expect(asked, 'the pre-reset answer anchored the refused seat').toHaveLength(askedBefore);
    // A fresh tracked ask after the refusal is current generation; the old
    // pre-reset mark does not block it.
    gate.askSent(ORCHESTRATOR, 22);
    gate.inbound(snap('occ', 8, { ask: 22 }));
    expect(gate.inbound(update(8)), 'the fresh snapshot anchored the seat at 8').toHaveLength(1);
    expect(gate.inbound(update(10)), 'the frame above the anchored count is held').toHaveLength(0);
    // The frame at 9 that passed while unanchored is owed above the
    // anchoring answer's count at 8.
    expect(asked, 'the old ask mark made the snapshot anchor at one').toEqual([
      { from: 2, to: 2 },
      { from: 8, to: 9 },
    ]);
  });

  it('a null-occupant anchor anchors the followed seat and asks with a null epoch', () => {
    const { gate, asked, epochs } = aGate();
    expect(gate.inbound(anchors(null, 5)), 'the anchor passes through').toHaveLength(1);
    expect(gate.inbound(update(5)), 'the anchored successor passes').toHaveLength(1);
    expect(gate.inbound(update(7)), 'a frame above the anchored number is held').toHaveLength(0);
    expect(asked, 'the hole above the anchored frame is asked for').toEqual([{ from: 6, to: 6 }]);
    expect(epochs, 'the ask carries the null epoch').toEqual([null]);
  });

  it('a snapshot naming a previous occupant after a null anchor is dropped', () => {
    const { gate, asked, epochs } = aGate();
    gate.inbound(snap('A', 1));
    gate.inbound(update(1));
    gate.inbound(anchors(null, 5));
    expect(gate.inbound(snap('A', 2)), 'the stale snapshot still passes through').toHaveLength(1);
    expect(gate.inbound(update(5)), 'the null anchor kept its count').toHaveLength(1);
    expect(gate.inbound(update(7)), 'a hole above the anchor is held').toHaveLength(0);
    expect(asked, 'the stale snapshot opened an ask').toEqual([{ from: 6, to: 6 }]);
    expect(epochs, 'the ask carries the null epoch').toEqual([null]);
  });

  it('a null-epoch snapshot behind a named anchor keeps the anchor epoch', () => {
    const { gate, asked, epochs } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    gate.inbound(anchors('occ', 6));
    expect(gate.inbound(snap(null, 2)), 'the stale snapshot passes through').toHaveLength(1);
    expect(gate.inbound(update(6)), 'the anchor kept its count and epoch').toHaveLength(1);
    expect(gate.inbound(update(8)), 'a hole above the anchor is held').toHaveLength(0);
    expect(asked, 'the null-epoch snapshot opened a phantom ask').toEqual([{ from: 7, to: 7 }]);
    expect(epochs, 'the null-epoch snapshot reverted the epoch').toEqual(['occ']);
  });

  it('a null-epoch snapshot naming no tracked ask mark above the anchor is ignored', () => {
    const { gate, asked, epochs } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    gate.inbound(anchors('occ', 6));
    expect(gate.inbound(snap(null, 8)), 'the untracked snapshot passes through').toHaveLength(1);
    expect(gate.inbound(update(8)), 'the anchor count is kept').toHaveLength(0);
    expect(asked, 'the hole above the anchor is asked under the anchor epoch').toEqual([
      { from: 6, to: 7 },
    ]);
    expect(epochs, 'the anchor epoch is kept').toEqual(['occ']);
  });

  it('a null-epoch snapshot naming no tracked ask mark below the anchor is ignored', () => {
    const { gate, asked, epochs } = aGate();
    gate.inbound(anchors(null, 5));
    expect(gate.inbound(snap(null, 2)), 'the untracked snapshot passes through').toHaveLength(1);
    expect(gate.inbound(update(5)), 'the anchor kept its count').toHaveLength(1);
    expect(gate.inbound(update(7)), 'a hole above the anchor is held').toHaveLength(0);
    expect(asked, 'the untracked snapshot opened a phantom ask').toEqual([{ from: 6, to: 6 }]);
    expect(epochs, 'the ask carries the null epoch').toEqual([null]);
  });

  /**
   * **An untracked provenance-less snapshot does not anchor a refused seat.**
   * It names no tracked ask and no shell provenance, so it is a cancelled or
   * raced answer: the gate stays unanchored and opens no ask from it until a
   * tracked fresh answer arrives.
   */
  it('an untracked provenance-less snapshot does not anchor a refused seat', () => {
    const { gate, asked } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    gate.rangeAskSent(ORCHESTRATOR, 21);
    gate.inbound(refusal(21));
    gate.askSent(ORCHESTRATOR, 22);
    expect(
      gate.inbound(snap('occ', 8, { ask: 999 })),
      'the untracked snapshot passes through',
    ).toHaveLength(1);
    expect(gate.inbound(update(9)), 'an unanchored frame passes through').toHaveLength(1);
    expect(asked, 'the untracked snapshot anchored the refused seat').toEqual([]);

    // A tracked fresh answer anchors the seat and owes the frame it passed.
    gate.askSent(ORCHESTRATOR, 23);
    expect(gate.inbound(snap('occ', 8, { ask: 23 }))).toHaveLength(1);
    expect(asked, 'the tracked answer did not owe the frozen frame').toEqual([{ from: 8, to: 9 }]);
    expect(gate.inbound(update(8)), 'the anchored successor passes').toHaveLength(1);
    expect(gate.inbound(update(10)), 'a hole above the anchored count is held').toHaveLength(0);
  });

  /**
   * **A numbered seal anchors a refused seat at one and restarts the run.**
   * The seal counted on the old run's counter lands while a refusal has the
   * seat unanchored: it resets the run on an anchored or refused seat, so the
   * generation bumps, the seat sequences from one again, and the seal's
   * old-run number is not counted into the owed stretch.
   */
  it('a numbered seal on a refused seat resets the run anchored at one', () => {
    for (const [name, numbered] of [
      ['session_replaced', seal('A', 4)],
      ['connected', connected('A', 4)],
    ] as const) {
      const { gate, asked } = aGate();
      gate.inbound(snap('A', 1));
      gate.inbound(update(1));
      gate.inbound(update(3));
      expect(asked, `${name}: precondition: the hole asked for its range`).toEqual([
        { from: 2, to: 2 },
      ]);
      gate.rangeAskSent(ORCHESTRATOR, 21);
      gate.inbound(refusal(21));
      const refused = gate.generation(ORCHESTRATOR);
      // A subscribe ask sent after the refusal, before the seal.
      gate.askSent(ORCHESTRATOR, 22);

      expect(gate.inbound(numbered), `${name}: the seal passes through`).toHaveLength(1);
      expect(gate.generation(ORCHESTRATOR), `${name}: the seal bumps the generation`).toBe(
        refused + 1,
      );
      // New-run frames sequence from one: 1 applies, 4 opens [2,3].
      expect(gate.inbound(update(1)), `${name}: the new-run successor applies`).toHaveLength(1);
      // The pre-seal ask's answer at seq 2 is pre-reset: ignored, no phantom
      // range from the seal's old-run number.
      expect(
        gate.inbound(snap('A', 2, { ask: 22 })),
        `${name}: the pre-seal answer passes through`,
      ).toHaveLength(1);
      expect(asked, `${name}: the pre-seal answer asked a phantom range`).toEqual([
        { from: 2, to: 2 },
      ]);
      // A fresh tracked answer anchors at the seal's run and asks nothing.
      gate.askSent(ORCHESTRATOR, 23);
      expect(gate.inbound(snap('A', 2, { ask: 23 }))).toHaveLength(1);
      expect(asked, `${name}: the fresh answer asked a phantom range`).toEqual([
        { from: 2, to: 2 },
      ]);
      expect(gate.inbound(update(2)), `${name}: the answer's successor applies`).toHaveLength(1);
      expect(gate.inbound(update(4)), `${name}: the hole above it is held`).toHaveLength(0);
      expect(asked, `${name}: the new-run hole asked exactly`).toEqual([
        { from: 2, to: 2 },
        { from: 3, to: 3 },
      ]);
    }
  });

  /**
   * **A numbered seal on a never-anchored seat is fleet news, not an anchor.**
   * A client holding the home watch sees the seat's numbered seal on its own
   * stream; anchoring there would open the whole history below the next fleet
   * frame for a seat this connection never subscribed to.
   */
  it('a numbered seal on a never-anchored seat anchors nothing and passes frames as news', () => {
    for (const [name, numbered] of [
      ['session_replaced', seal('A', 4)],
      ['connected', connected('A', 4)],
    ] as const) {
      const { gate, asked } = aGate();
      const before = gate.generation(ORCHESTRATOR);
      expect(gate.inbound(numbered), `${name}: the seal passes through`).toHaveLength(1);
      expect(gate.generation(ORCHESTRATOR), `${name}: the seal bumped the generation`).toBe(before);
      // Fleet news for the seat passes through in arrival order and asks for
      // nothing; an anchor at the seal's old-run number would ask 1..11 here.
      expect(gate.inbound(update(12)), `${name}: fleet news passes through`).toHaveLength(1);
      expect(asked, `${name}: the never-anchored seat opened a range ask`).toEqual([]);
      expect(gate.inbound(update(20)), `${name}: a later fleet frame passes through`).toHaveLength(
        1,
      );
      expect(asked, `${name}: a later fleet frame opened a range ask`).toEqual([]);
    }
  });

  /**
   * **A numbered seal does not re-anchor a released seat.** The seat was let
   * go and its state cleared; the seal on the old stream is fleet news, so
   * frames keep passing through and no range ask opens.
   */
  it('a numbered seal on a released seat anchors nothing and passes frames as news', () => {
    for (const [name, numbered] of [
      ['session_replaced', seal('occ', 4)],
      ['connected', connected('occ', 4)],
    ] as const) {
      const { gate, asked } = aGate();
      gate.inbound(snap('occ', 1));
      gate.inbound(update(1));
      gate.releaseSeat(ORCHESTRATOR);
      const before = gate.generation(ORCHESTRATOR);
      expect(asked, `${name}: precondition: no asks before the seal`).toEqual([]);
      expect(gate.inbound(numbered), `${name}: the seal passes through`).toHaveLength(1);
      expect(gate.generation(ORCHESTRATOR), `${name}: the seal bumped the generation`).toBe(before);
      expect(gate.inbound(update(12)), `${name}: fleet news passes through`).toHaveLength(1);
      expect(asked, `${name}: the released seat opened a range ask`).toEqual([]);
    }
  });

  it('a seq-less seal on a refused seat leaves it unanchored', () => {
    const { gate, asked } = aGate();
    gate.inbound(snap('A', 1));
    gate.inbound(update(1));
    gate.inbound(update(3));
    gate.rangeAskSent(ORCHESTRATOR, 21);
    gate.inbound(refusal(21));
    const before = gate.generation(ORCHESTRATOR);
    expect(
      gate.inbound(seqlessSeal('connected', 'A')),
      'the parked seal passes through',
    ).toHaveLength(1);
    expect(gate.generation(ORCHESTRATOR), 'the parked seal reset nothing').toBe(before);
    // Still unanchored: a number passes through and opens no ask.
    expect(gate.inbound(update(9))).toHaveLength(1);
    expect(asked, 'the parked seal anchored the refused seat').toEqual([{ from: 2, to: 2 }]);
  });

  it('a never-anchored seat does not count frames towards an owed stretch', () => {
    const { gate, asked } = aGate();
    // Fleet news for a seat this connection has never followed.
    gate.inbound(update(5));
    gate.askSent(ORCHESTRATOR, 1);
    gate.inbound(snap(null, 2, { ask: 1 }));
    expect(asked, 'a never-anchored seat owed its fleet news').toEqual([]);
  });

  /**
   * **A page answer the shell judged stale anchors nothing.** An unanchored
   * gate whose tracked page ask comes back with `provenance.fresh === false`
   * keeps waiting for a fresh answer: the stale frame passes through, and
   * frames in the gap open no ask until a tracked fresh answer arrives.
   */
  it('a stale page answer leaves an unanchored gate unanchored', () => {
    const { gate, asked } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    gate.inbound(update(3));
    expect(asked, 'precondition: the hole asked for its range').toEqual([{ from: 2, to: 2 }]);
    gate.rangeAskSent(ORCHESTRATOR, 21);
    gate.inbound(refusal(21));
    gate.askSent(ORCHESTRATOR, 22);
    expect(gate.inbound(update(4)), 'an unanchored frame passes through').toHaveLength(1);
    expect(
      gate.inbound(snap('occ', 1, { ask: 22, provenance: { kind: 'page', fresh: false } })),
      'the stale page answer passes through',
    ).toHaveLength(1);
    expect(gate.inbound(update(5)), 'the stale answer anchored the gate').toHaveLength(1);
    expect(asked, 'the stale page answer opened an ask').toEqual([{ from: 2, to: 2 }]);

    // A tracked fresh answer still anchors and owes the frames frozen above it.
    gate.askSent(ORCHESTRATOR, 23);
    expect(gate.inbound(snap('occ', 3, { ask: 23 }))).toHaveLength(1);
    expect(asked, 'the fresh answer did not owe the frozen stretch').toEqual([
      { from: 2, to: 2 },
      { from: 3, to: 5 },
    ]);
    expect(gate.inbound(update(3)), 'the anchored successor passes').toHaveLength(1);
  });

  it('a handoff on a refused seat anchors at its count and owes the frozen stretch', () => {
    const { gate, asked } = aGate();
    gate.inbound(snap('A', 1));
    gate.inbound(update(1));
    gate.inbound(update(3));
    expect(asked, 'precondition: the hole asked for its range').toEqual([{ from: 2, to: 2 }]);
    gate.rangeAskSent(ORCHESTRATOR, 21);
    gate.inbound(refusal(21));
    expect(gate.inbound(update(6)), 'the frozen frame passes through').toHaveLength(1);

    expect(
      gate.inbound(snap('A', 3, { provenance: { kind: 'handoff' } })),
      'the handoff passes through',
    ).toHaveLength(1);
    expect(asked, 'the handoff did not owe the frozen stretch').toEqual([
      { from: 2, to: 2 },
      { from: 3, to: 6 },
    ]);
    const released = gate.inbound(repaired(3, 4, 5, 6));
    expect(released).toHaveLength(1);
    const batch = released[0] as { kind: string; frames: { seq: number }[] };
    expect(
      batch.frames.map((frame) => frame.seq),
      'the repaired stretch landed',
    ).toEqual([3, 4, 5, 6]);
  });

  it('a fresh replacement or catch_up on a refused seat anchors and owes the frozen stretch', () => {
    for (const kind of ['replacement', 'catch_up'] as const) {
      const { gate, asked } = aGate();
      gate.inbound(snap('A', 1));
      gate.inbound(update(1));
      gate.inbound(update(3));
      expect(asked, `${kind}: precondition`).toEqual([{ from: 2, to: 2 }]);
      gate.rangeAskSent(ORCHESTRATOR, 21);
      gate.inbound(refusal(21));
      expect(gate.inbound(update(6)), `${kind}: the frozen frame passes`).toHaveLength(1);

      // A stale shell answer leaves the run alone.
      expect(
        gate.inbound(snap('A', 3, { provenance: { kind, fresh: false } })),
        `${kind} stale passes through`,
      ).toHaveLength(1);
      expect(asked, `${kind}: the stale answer owed a range`).toEqual([{ from: 2, to: 2 }]);

      expect(
        gate.inbound(snap('A', 3, { provenance: { kind, fresh: true } })),
        `${kind} fresh passes through`,
      ).toHaveLength(1);
      expect(asked, `${kind}: the fresh answer did not owe the frozen stretch`).toEqual([
        { from: 2, to: 2 },
        { from: 3, to: 6 },
      ]);
    }
  });

  it('a seat anchor on a refused seat anchors and owes the frozen stretch', () => {
    const { gate, asked } = aGate();
    gate.inbound(snap('A', 1));
    gate.inbound(update(1));
    gate.inbound(update(3));
    gate.rangeAskSent(ORCHESTRATOR, 21);
    gate.inbound(refusal(21));
    expect(gate.inbound(update(6)), 'the frozen frame passes through').toHaveLength(1);

    expect(gate.inbound(anchors('A', 3)), 'the anchor passes through').toHaveLength(1);
    expect(asked, 'the anchor did not owe the frozen stretch').toEqual([
      { from: 2, to: 2 },
      { from: 3, to: 6 },
    ]);
    const released = gate.inbound(repaired(3, 4, 5, 6));
    expect(released).toHaveLength(1);
    const batch = released[0] as { kind: string; frames: { seq: number }[] };
    expect(
      batch.frames.map((frame) => frame.seq),
      'the repaired stretch landed',
    ).toEqual([3, 4, 5, 6]);
  });

  it('seat_frames repairs seen while a refused seat is unanchored count towards the owed stretch', () => {
    const { gate, asked } = aGate();
    gate.inbound(snap('A', 1));
    gate.inbound(update(1));
    gate.inbound(update(3));
    expect(asked, 'precondition: the hole asked for its range').toEqual([{ from: 2, to: 2 }]);
    gate.rangeAskSent(ORCHESTRATOR, 21);
    gate.inbound(refusal(21));
    // A repair lands while unanchored: passed through unsequenced, its
    // numbers counted towards the stretch the anchoring answer owes.
    expect(
      gate.inbound({ ...repaired(4, 5), ask: 0 } as unknown as ServerMessage),
      'the repair passes through',
    ).toHaveLength(1);
    expect(asked, 'the unanchored repair opened an ask').toEqual([{ from: 2, to: 2 }]);

    gate.askSent(ORCHESTRATOR, 22);
    expect(gate.inbound(snap('A', 3, { ask: 22 }))).toHaveLength(1);
    expect(asked, 'the repair numbers were not owed').toEqual([
      { from: 2, to: 2 },
      { from: 3, to: 5 },
    ]);
  });

  it('an anchoring answer naming another epoch drops the frozen stretch', () => {
    const { gate, asked } = aGate();
    gate.inbound(snap('A', 1));
    gate.inbound(update(1));
    gate.inbound(update(3));
    gate.rangeAskSent(ORCHESTRATOR, 21);
    gate.inbound(refusal(21));
    expect(gate.inbound(update(6)), 'the frozen frame passes through').toHaveLength(1);
    gate.askSent(ORCHESTRATOR, 22);
    expect(gate.inbound(snap('B', 2, { ask: 22 }))).toHaveLength(1);
    expect(asked, 'the epoch-mismatched answer owed the old epoch frames').toEqual([
      { from: 2, to: 2 },
    ]);
    expect(gate.inbound(update(2)), 'the new epoch sequences from its own count').toHaveLength(1);
  });

  it('a seat anchor naming another epoch drops the frozen stretch', () => {
    const { gate, asked } = aGate();
    gate.inbound(snap('A', 1));
    gate.inbound(update(1));
    gate.inbound(update(3));
    gate.rangeAskSent(ORCHESTRATOR, 21);
    gate.inbound(refusal(21));
    expect(gate.inbound(update(6)), 'the frozen frame passes through').toHaveLength(1);
    expect(gate.inbound(anchors('B', 1)), 'the anchor passes through').toHaveLength(1);
    expect(asked, 'the epoch-mismatched anchor owed the old epoch frames').toEqual([
      { from: 2, to: 2 },
    ]);
  });

  it('a settled-turn delta behind a seq hole waits for the held updates and lands after them', () => {
    const { gate, asked } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    expect(gate.inbound(update(3)), 'the update above the hole waits').toHaveLength(0);
    expect(asked, 'the hole is asked for').toEqual([{ from: 2, to: 2 }]);
    expect(gate.inbound(settled(3)), 'the delta following it waits too').toHaveLength(0);
    expect(asked, 'no second ask for the same hole').toEqual([{ from: 2, to: 2 }]);

    const released = gate.inbound(repaired(2));
    expect(released.map((message) => message.kind)).toEqual([
      'seat_frames',
      'update',
      'settled_turns',
    ]);
    expect((released[1] as { seq: number }).seq, 'the update drains in order').toBe(3);
    expect((released[2] as { seq: number }).seq, 'then the delta it precedes').toBe(3);
  });

  it('a settled-turn delta for an in-order seat passes immediately', () => {
    const { gate, asked } = aGate();
    gate.inbound(snap('occ', 1));
    expect(gate.inbound(update(1))).toHaveLength(1);
    expect(gate.inbound(settled(1)), 'the followed update is delivered').toHaveLength(1);
    expect(asked, 'nothing was asked for').toEqual([]);
  });

  it('a settled-turn delta does not overtake earlier updates', () => {
    const { gate } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    expect(gate.inbound(update(3)), 'held behind the hole').toHaveLength(0);
    expect(gate.inbound(settled(3)), 'the delta is held with it').toHaveLength(0);
    const released = gate.inbound(update(2));
    expect(released.map((message) => message.kind)).toEqual(['update', 'update', 'settled_turns']);
    expect(released.slice(0, 2).map((message) => (message as { seq: number }).seq)).toEqual([2, 3]);
  });

  it('a reread delta is ordered behind its update like any other', () => {
    const { gate } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    gate.inbound(update(3));
    expect(gate.inbound(settled(3, true)), 'the reread delta waits').toHaveLength(0);
    const released = gate.inbound(repaired(2));
    expect(released.map((message) => message.kind)).toEqual([
      'seat_frames',
      'update',
      'settled_turns',
    ]);
    expect((released[2] as { reread: boolean }).reread).toBe(true);
  });

  it('a settled-turn delta ahead of the seen stream waits for its update through the hole', () => {
    const { gate, asked } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    expect(gate.inbound(settled(3)), 'a delta above the seen stream waits').toHaveLength(0);
    expect(asked, 'the implied stretch through it is asked for').toEqual([{ from: 2, to: 3 }]);
    expect(gate.inbound(update(3)), 'the update it follows waits behind the hole').toHaveLength(0);
    expect(asked, 'no second ask for the same stretch').toEqual([{ from: 2, to: 3 }]);
    const released = gate.inbound(repaired(2));
    expect(released.map((message) => message.kind)).toEqual([
      'seat_frames',
      'update',
      'settled_turns',
    ]);
  });

  it('a settled-turn delta ahead of the seen stream opens a repair ask', () => {
    const { gate, asked } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    expect(gate.inbound(settled(5)), 'held until the missing stretch lands').toHaveLength(0);
    expect(asked, 'the stretch through the delta number is asked for').toEqual([
      { from: 2, to: 5 },
    ]);
    const released = gate.inbound(repaired(2, 3, 4, 5));
    expect(released.map((message) => message.kind)).toEqual(['seat_frames', 'settled_turns']);
    expect((released[1] as { seq: number }).seq).toBe(5);
  });

  it('a released delta does not leave the next in-order update behind it', () => {
    vi.useFakeTimers();
    const { gate, asked, emitted } = aGate();
    gate.inbound(snap('occ', 1));
    expect(gate.inbound(update(1))).toHaveLength(1);
    expect(gate.inbound(settled(5)), 'the delta ahead of the seen stream is held').toHaveLength(0);
    expect(asked, 'the implied stretch through it is asked for').toEqual([{ from: 2, to: 5 }]);
    vi.advanceTimersByTime(5001);
    expect(emitted, 'the deadline released the held delta').toHaveLength(1);
    expect(emitted[0]?.[0]?.kind, 'the delta itself is handed over').toBe('settled_turns');
    expect(
      gate.inbound(update(6)),
      'the next update is a successor and flows at once',
    ).toHaveLength(1);
    expect(gate.inbound(update(7)), 'and so is the one after it').toHaveLength(1);
    expect(asked, 'no further hole is asked beyond the original').toEqual([{ from: 2, to: 5 }]);
    vi.useRealTimers();
  });

  it('a settled-turn delta for an unanchored seat passes through and asks nothing', () => {
    const { gate, asked } = aGate();
    expect(gate.inbound(settled(6957)), 'no snapshot has anchored the seat').toHaveLength(1);
    expect(asked, 'and no history is demanded').toEqual([]);
  });
});
