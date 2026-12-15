import { describe, expect, it, vi } from 'vitest';

import type { ServerMessage } from '../protocol';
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

function repaired(...seqs: number[]): ServerMessage {
  return {
    kind: 'seat_frames',
    slot: ORCHESTRATOR,
    epoch: null,
    frames: seqs.map((seq) => ({ seq, update: { chat_appended: { key: ORCHESTRATOR, msg: {} } } })),
  } as unknown as ServerMessage;
}

function snap(
  occupant: string | null,
  seq: number,
  flags: { reconciled?: boolean; restarted?: boolean } = {},
): ServerMessage {
  return {
    kind: 'snapshot',
    subject: { session: ORCHESTRATOR },
    ...flags,
    data: { header: { session_id: occupant, seq } },
  } as unknown as ServerMessage;
}

function anchors(sessionId: string | null, seq: number): ServerMessage {
  return {
    kind: 'seat_anchors',
    seats: [{ slot: ORCHESTRATOR, session_id: sessionId, seq }],
  };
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
    // 3 opens the hole [2,2]; 6 opens a second one, [3,5], inside the held run.
    expect(gate.inbound(update(3)), 'the first frame above a hole waits').toHaveLength(0);
    expect(gate.inbound(update(6)), 'and so does one above a second').toHaveLength(0);
    expect(asked, 'each hole gets its own ask').toEqual([
      { from: 2, to: 2 },
      { from: 4, to: 5 },
    ]);

    const first = gate.inbound(repaired(2));
    // 2 arrives, so 3 - held all along - is contiguous with it and follows.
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
    // The answer says the stream restarted at 1; adopting it needs nothing
    // left missing, which the two frames above already filled.
    gate.inbound(snap('occ', 1));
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

  it('a seal under the same occupant also restarts the count', () => {
    const { gate, asked, emitted } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(seal('occ', 1));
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

  it('a snapshot lowers the count when the stream has restarted', () => {
    const { gate } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    gate.inbound(update(2));
    const restarted = {
      kind: 'snapshot',
      subject: { session: ORCHESTRATOR },
      data: { header: { session_id: 'occupant', seq: 1 } },
    } as unknown as ServerMessage;
    gate.inbound(restarted);
    // Expecting 1 again: a frame at 1 is a successor, and one at 3 is a hole.
    expect(gate.inbound(update(1))).toHaveLength(1);
    expect(gate.inbound(update(3))).toHaveLength(0);
  });

  it('a stale answer does not rewind the count', () => {
    // An answer encoded before frames this gate already delivered says where
    // the stream stood at encode time, not now. Adopting it rewinds the count
    // onto numbers every reader holds, and the next live frame opens a hole
    // over them.
    const { gate, asked } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    gate.inbound(update(2));
    gate.askSent(ORCHESTRATOR);
    // The answer's travel is the outrun: live frames land while it is out.
    gate.inbound(update(3));
    gate.inbound(snap('occ', 2));
    expect(gate.inbound(update(4)), 'the next frame is a successor').toHaveLength(1);
    expect(asked, 'and no range is asked for').toEqual([]);
  });

  it('two answers in flight are judged one ask each', () => {
    // Two asks can be out at once (a read bound retries while the first
    // answer travels). Each answer is judged by the ask it answers, not by
    // the newest one.
    const { gate, asked } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    gate.inbound(update(2));
    gate.askSent(ORCHESTRATOR);
    gate.inbound(update(3));
    gate.askSent(ORCHESTRATOR);
    // The first answer was encoded before frame 3, the second after it, so
    // each must be judged by the ask it answers - oldest first.
    gate.inbound(snap('occ', 2));
    gate.inbound(snap('occ', 4));
    expect(gate.inbound(update(4)), 'the next frame is a successor').toHaveLength(1);
    expect(asked, 'and no range is asked for').toEqual([]);
  });

  it('a fresh subscribe adopts a busy seat answer', () => {
    // Production order: the ask goes out before the seat's state exists, and
    // the answer names a number far above 1. Refusing it would ask for the
    // whole history - the cost the gate exists to close.
    const { gate, asked } = aGate();
    gate.askSent(ORCHESTRATOR);
    gate.inbound(snap('occ', 4000));
    expect(gate.inbound(update(4000)), 'the first live frame is a successor').toHaveLength(1);
    expect(asked, 'and nothing is asked for').toEqual([]);
  });

  it('a revisit after a release adopts the seat answer', () => {
    const { gate, asked } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    gate.releaseSeat(ORCHESTRATOR);
    gate.askSent(ORCHESTRATOR);
    gate.inbound(snap('occ', 900));
    expect(gate.inbound(update(900)), 'the seat continues from its answer').toHaveLength(1);
    expect(asked, 'and nothing is asked for').toEqual([]);
  });

  it('an answer that outlived a seal is not the new run first number', () => {
    // The ask went out, the run restarted, and the answer - encoded under the
    // old numbering - lands after the new run has already delivered. Taking
    // it as the anchor would hide every frame below its number.
    const { gate, asked } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    gate.askSent(ORCHESTRATOR);
    gate.inbound(seal('occ', 2));
    gate.inbound(update(1));
    gate.inbound(update(2));
    gate.inbound(snap('occ', 50));
    expect(gate.inbound(update(9)), 'a frame above the new count is held').toHaveLength(0);
    expect(asked, 'and its range is asked for').toEqual([{ from: 3, to: 8 }]);
  });

  it('an answer from before a seal is refused with no frames after it', () => {
    // The refusal must not lean on frames landing since the ask: here the
    // answer lands before any frame of the restarted run, so only the
    // generation mark can tell it from the new run's own first answer.
    const { gate, asked } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    gate.askSent(ORCHESTRATOR);
    gate.inbound(seal('occ', 2));
    gate.inbound(snap('occ', 50));
    expect(gate.inbound(update(9)), 'the restarted run owes its numbers from one').toHaveLength(0);
    expect(asked, 'and the gap is asked for').toEqual([{ from: 1, to: 8 }]);
  });

  it('an ask sent before the first frame still judges its answer', () => {
    // Two readers can ask before the seat's first frame lands; both marks
    // have to survive, or the second answer is taken for a fresh anchor.
    const { gate, asked } = aGate();
    gate.askSent(ORCHESTRATOR);
    gate.askSent(ORCHESTRATOR);
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    gate.inbound(update(2));
    gate.inbound(snap('occ', 2));
    expect(gate.inbound(update(3)), 'the next frame is a successor').toHaveLength(1);
    expect(asked, 'and no phantom range').toEqual([]);
  });

  it('a refused ask mark dropped with askLost lets a later retry admit a restarted snapshot', () => {
    const { gate, asked } = aGate();
    gate.inbound(anchors('occ', 6));
    // An ask goes out and gets no snapshot (a refused subscribe or a failed
    // send): its mark stays pending though nothing will answer it.
    gate.askSent(ORCHESTRATOR);
    // A later reset bumps the generation past that orphan mark.
    gate.inbound(anchors('occ', 6));
    // The transport drops the refused ask's old-generation mark, and the
    // retry's mark is current-generation at the current framesSeen.
    gate.askLost(ORCHESTRATOR);
    gate.askSent(ORCHESTRATOR);
    expect(
      gate.inbound(snap('occ', 1, { restarted: true })),
      'the restarted answer passes through',
    ).toHaveLength(1);
    expect(gate.inbound(update(2)), 'a frame above the restarted count is held').toHaveLength(0);
    expect(asked, 'the adopted count counts from one').toEqual([{ from: 1, to: 1 }]);
  });

  it('a refused ask mark left pending keeps a later restarted snapshot refused', () => {
    const { gate, asked } = aGate();
    gate.inbound(anchors('occ', 6));
    gate.askSent(ORCHESTRATOR);
    gate.inbound(anchors('occ', 6));
    gate.askSent(ORCHESTRATOR);
    expect(
      gate.inbound(snap('occ', 1, { restarted: true })),
      'the restarted answer passes through',
    ).toHaveLength(1);
    // The old-generation mark at the head of the queue refused it fresh: the
    // count stays at 6, so the frame at 2 is a repeat rather than a hole.
    expect(gate.inbound(update(2)), 'the frame behind the old count passes').toHaveLength(1);
    expect(asked, 'the restarted count was not adopted').toEqual([]);
  });

  it('asksLost clears every pending mark so a restart judges with no mark', () => {
    const { gate, asked } = aGate();
    gate.inbound(anchors('occ', 6));
    gate.askSent(ORCHESTRATOR);
    gate.inbound(anchors('occ', 6));
    // The socket dropped: no answer can arrive on it, so its marks go.
    gate.asksLost();
    expect(
      gate.inbound(snap('occ', 1, { restarted: true })),
      'the restarted answer passes through',
    ).toHaveLength(1);
    expect(gate.inbound(update(2)), 'a frame above the restarted count is held').toHaveLength(0);
    expect(asked, 'the adopted count counts from one').toEqual([{ from: 1, to: 1 }]);
  });

  it('with every mark dropped a restarted snapshot needs the baseline unmoved', () => {
    const { gate, asked } = aGate();
    gate.inbound(anchors('occ', 6));
    gate.inbound(update(6));
    gate.inbound(update(7));
    gate.asksLost();
    expect(
      gate.inbound(snap('occ', 2, { restarted: true })),
      'the restarted answer passes through',
    ).toHaveLength(1);
    expect(gate.inbound(update(8)), 'the successor passes').toHaveLength(1);
    expect(asked, 'a restarted answer with frames moved stays stale').toEqual([]);
  });

  it('askLost with no pending mark leaves the queue and state alone', () => {
    const { gate, asked } = aGate();
    gate.askLost(ORCHESTRATOR);
    gate.asksLost();
    gate.inbound(anchors('occ', 6));
    gate.askLost(ORCHESTRATOR);
    gate.askSent(ORCHESTRATOR);
    expect(
      gate.inbound(snap('occ', 1, { restarted: true })),
      'the restarted answer passes through',
    ).toHaveLength(1);
    expect(gate.inbound(update(2)), 'a frame above the restarted count is held').toHaveLength(0);
    expect(asked, 'the mark pushed after the no-ops was consumed intact').toEqual([
      { from: 1, to: 1 },
    ]);
  });

  it('askLost drops the oldest pending mark so a current-generation answer adopts', () => {
    // Two marks at different framesSeen: the first at 2, the second at 3. The
    // lost ask is the OLDEST, so dropping it leaves the current-generation
    // mark at the current framesSeen to judge the restarted answer; dropping
    // the newest instead would leave the older mark to refuse it.
    const { gate, asked } = aGate();
    gate.inbound(anchors('occ', 6));
    gate.inbound(update(6));
    gate.inbound(update(7));
    gate.askSent(ORCHESTRATOR);
    gate.inbound(update(8));
    gate.askSent(ORCHESTRATOR);
    gate.askLost(ORCHESTRATOR);
    expect(
      gate.inbound(snap('occ', 1, { restarted: true })),
      'the restarted answer passes through',
    ).toHaveLength(1);
    expect(gate.inbound(update(1)), 'the restarted run counts from one').toHaveLength(1);
    expect(gate.inbound(update(3)), 'a frame above the restarted count is held').toHaveLength(0);
    expect(asked, 'the hole in the restarted run is asked for').toEqual([{ from: 2, to: 2 }]);
  });

  it('an answer to a quiet ask still restarts the count', () => {
    const { gate, asked } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    gate.inbound(update(2));
    gate.askSent(ORCHESTRATOR);
    // Nothing arrived after the ask, so the answer is the authority.
    gate.inbound(snap('occ', 1));
    expect(gate.inbound(update(1)), 'a frame at 1 passes').toHaveLength(1);
    expect(gate.inbound(update(3)), 'and 3 opens a hole').toHaveLength(0);
    expect(asked, 'over the restarted count').toEqual([{ from: 2, to: 2 }]);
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

  it('a seal passes at once and starts the count over', () => {
    const { gate, emitted } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    gate.inbound(update(3)); // held, asking
    const sealFrame = seal('new-occupant', 4);
    expect(gate.inbound(sealFrame), 'the seal goes out at once').toHaveLength(1);
    // The hold died with the old epoch, and the new count is 1.
    expect(emitted).toHaveLength(0);
    expect(gate.inbound(update(1))).toHaveLength(1);
  });

  it('a refusal clears the hold and the readers reread', () => {
    const { gate, emitted } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    expect(gate.inbound(update(4))).toHaveLength(0);
    const refusal = {
      kind: 'error',
      what: 'seat_range',
      why: "the seat's occupant has changed",
      seat: ORCHESTRATOR,
    } as unknown as ServerMessage;
    expect(gate.inbound(refusal)).toHaveLength(1);
    expect(emitted, 'a refused hold is dropped, not released').toHaveLength(0);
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
    gate.askSent(ORCHESTRATOR);
    gate.inbound(anchors('occ', 10));
    gate.inbound(snap('occ', 3));
    expect(gate.inbound(update(10)), 'the anchored number still passes').toHaveLength(1);
    expect(asked, 'the stale answer rewound the count').toEqual([]);
  });

  it('a snapshot answer behind an anchor floor is not adopted without an ask mark', () => {
    const { gate, asked } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    gate.inbound(anchors('occ', 10));
    // An answer encoded before the anchor carries no ask mark from this gate:
    // the shell sent the ask, not this gate.
    gate.inbound(snap('occ', 3));
    expect(gate.inbound(update(10)), 'the anchored number still passes').toHaveLength(1);
    expect(asked, 'the stale answer rewound the count').toEqual([]);
  });

  it('a seq-less seal passes through without restarting an anchored count', () => {
    for (const name of ['session_replaced', 'connected'] as const) {
      const { gate, asked, epochs } = aGate();
      gate.inbound(snap('occ', 1));
      gate.inbound(update(1));
      gate.inbound(anchors('occ', 7));
      expect(
        gate.inbound(seqlessSeal(name, 'new')),
        'the unnumbered seal passes through',
      ).toHaveLength(1);
      expect(gate.inbound(update(7)), 'the anchored successor still applies').toHaveLength(1);
      expect(gate.inbound(update(9)), 'a hole after the anchored frame is held').toHaveLength(0);
      expect(asked, 'the seq-less seal reset the count').toEqual([{ from: 8, to: 8 }]);
      expect(epochs, 'the seq-less seal changed the epoch').toEqual(['occ']);
    }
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

  it('a refusal voids the old ask marks so the next snapshot anchors freely', () => {
    const { gate, asked } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    expect(gate.inbound(update(3)), 'the frame above the hole is held').toHaveLength(0);
    expect(asked, 'precondition: the hole was asked for').toEqual([{ from: 2, to: 2 }]);
    gate.askSent(ORCHESTRATOR);
    gate.inbound(update(4));
    const refusal = {
      kind: 'error',
      what: 'seat_range',
      why: "the seat's occupant has changed",
      seat: ORCHESTRATOR,
    } as unknown as ServerMessage;
    gate.inbound(refusal);
    gate.inbound(snap('occ', 8));
    expect(gate.inbound(update(8)), 'the fresh snapshot anchored the seat at 8').toHaveLength(1);
    expect(gate.inbound(update(10)), 'the frame above the anchored count is held').toHaveLength(0);
    expect(asked, 'the old ask mark made the snapshot anchor at one').toEqual([
      { from: 2, to: 2 },
      { from: 9, to: 9 },
    ]);
  });

  it('a seat_range refusal leaves the seat unanchored until a snapshot', () => {
    const { gate, asked } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    expect(gate.inbound(update(3)), 'the frame above the hole is held').toHaveLength(0);
    expect(asked, 'precondition: the hole is asked for').toEqual([{ from: 2, to: 2 }]);
    const refusal = {
      kind: 'error',
      what: 'seat_range',
      why: "the seat's occupant has changed",
      seat: ORCHESTRATOR,
    } as unknown as ServerMessage;
    expect(gate.inbound(refusal)).toHaveLength(1);
    expect(gate.inbound(update(5)), 'an unanchored frame passes through').toHaveLength(1);
    expect(asked, 'and opens no ask').toEqual([{ from: 2, to: 2 }]);
    gate.inbound(snap('occ', 8));
    expect(gate.inbound(update(8)), 'the anchored successor passes').toHaveLength(1);
    expect(asked, 'and asks nothing').toEqual([{ from: 2, to: 2 }]);
  });

  it('a reconciled snapshot after an anchor adopts the restarted count', () => {
    const { gate, asked } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    gate.inbound(anchors('occ', 6));
    expect(
      gate.inbound(snap('occ', 1, { reconciled: true })),
      'the fresh answer passes through',
    ).toHaveLength(1);
    expect(gate.inbound(update(1)), 'the restarted run counts from one').toHaveLength(1);
    expect(asked, 'the fresh answer is authority, not a hole').toEqual([]);
  });

  it('a reconciled catch-up consumes no ask mark', () => {
    const { gate, asked } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    gate.inbound(update(2));
    gate.askSent(ORCHESTRATOR);
    // The shell's catch-up is not the answer to the ask: the mark stays.
    gate.inbound(snap('occ', 1, { reconciled: true }));
    gate.inbound(update(1));
    // The real answer is still judged by that mark, whose generation predates
    // the catch-up's reset, so it cannot rewind the count.
    gate.inbound(snap('occ', 1));
    expect(gate.inbound(update(2)), 'the judged answer held the restarted count').toHaveLength(1);
    expect(asked, 'the stale answer opened a phantom ask').toEqual([]);
  });

  it('a restarted snapshot after an anchor adopts the restarted count', () => {
    const { gate, asked } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    gate.inbound(anchors('occ', 6));
    expect(
      gate.inbound(snap('occ', 1, { restarted: true })),
      'the fresh answer passes through',
    ).toHaveLength(1);
    expect(gate.inbound(update(1)), 'the restarted run counts from one').toHaveLength(1);
    expect(gate.inbound(update(3)), 'a hole in the restarted run is held').toHaveLength(0);
    expect(asked, 'the hole is asked over the restarted count').toEqual([{ from: 2, to: 2 }]);
  });

  it('a restarted snapshot below the anchor floor with no frames since adopts fresh', () => {
    const { gate, asked } = aGate();
    gate.inbound(anchors('occ', 6));
    expect(
      gate.inbound(snap('occ', 1, { restarted: true })),
      'the restarted answer passes through',
    ).toHaveLength(1);
    expect(gate.inbound(update(2)), 'a frame above the restarted count is held').toHaveLength(0);
    expect(asked, 'the hole from one is asked for').toEqual([{ from: 1, to: 1 }]);
    const released = gate.inbound(update(1));
    expect(released, 'the frame at one delivers and releases the held successor').toHaveLength(2);
    expect(released.map((m) => (m as { seq: number }).seq)).toEqual([1, 2]);
    expect(asked, 'filling the hole opened no new ask').toEqual([{ from: 1, to: 1 }]);
  });

  it('a restarted snapshot the frames outran behind an anchor is dropped', () => {
    const { gate, asked } = aGate();
    gate.inbound(anchors('occ', 6));
    gate.inbound(update(6));
    gate.inbound(update(7));
    expect(
      gate.inbound(snap('occ', 6, { restarted: true })),
      'the outrun restarted answer passes through',
    ).toHaveLength(1);
    expect(gate.inbound(update(8)), 'the successor passes').toHaveLength(1);
    expect(asked, 'the outrun restarted answer opened a phantom ask').toEqual([]);
  });

  it('a seq-less parked seal lets a restarted snapshot adopt after frames were delivered', () => {
    const { gate, asked } = aGate();
    gate.inbound(anchors('occ', 6));
    gate.inbound(seqlessSeal('connected', 'occ'));
    gate.inbound(update(6));
    gate.inbound(update(7));
    expect(
      gate.inbound(snap('occ', 1, { restarted: true })),
      'the restarted answer passes through',
    ).toHaveLength(1);
    expect(gate.inbound(update(1)), 'the restarted run counts from one').toHaveLength(1);
    expect(gate.inbound(update(3)), 'a hole in the restarted run is held').toHaveLength(0);
    expect(asked, 'the hole is asked over the restarted count').toEqual([{ from: 2, to: 2 }]);
  });

  it('a same-epoch restarted snapshot below the delivered count stays stale', () => {
    const { gate, asked } = aGate();
    gate.inbound(anchors('occ', 6));
    gate.inbound(update(6));
    gate.inbound(update(7));
    expect(
      gate.inbound(snap('occ', 2, { restarted: true })),
      'the rewound restarted answer passes through',
    ).toHaveLength(1);
    expect(gate.inbound(update(8)), 'the successor passes').toHaveLength(1);
    expect(asked, 'the stale restarted answer asked for rewound numbers').toEqual([]);
  });

  it('a same-epoch restarted snapshot the frames outran does not rewind the stream', () => {
    const { gate, asked } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    gate.inbound(anchors('occ', 6));
    gate.inbound(update(6));
    gate.inbound(update(7));
    expect(
      gate.inbound(snap('occ', 6, { restarted: true })),
      'the outrun restarted answer passes through',
    ).toHaveLength(1);
    expect(gate.inbound(update(8)), 'the successor passes').toHaveLength(1);
    expect(asked, 'the outrun restarted answer rewound the count into a phantom ask').toEqual([]);
  });

  it('a restarted snapshot answering an ask the frames outran yields to stale judgement', () => {
    const { gate, asked } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    gate.inbound(anchors('occ', 6));
    gate.askSent(ORCHESTRATOR);
    gate.inbound(update(6));
    gate.inbound(update(7));
    gate.inbound(snap('occ', 6, { restarted: true }));
    expect(gate.inbound(update(8)), 'the successor passes').toHaveLength(1);
    expect(asked, 'the stale-marked restarted answer opened a phantom ask').toEqual([]);
  });

  it('a parked-seal witness lets a restarted snapshot adopt even with a stale ask mark', () => {
    const { gate, asked } = aGate();
    gate.inbound(anchors('occ', 6));
    gate.inbound(seqlessSeal('connected', 'occ'));
    gate.askSent(ORCHESTRATOR);
    gate.inbound(update(6));
    gate.inbound(update(7));
    expect(
      gate.inbound(snap('occ', 1, { restarted: true })),
      'the restarted answer passes through',
    ).toHaveLength(1);
    expect(gate.inbound(update(1)), 'the restarted run counts from one').toHaveLength(1);
    expect(gate.inbound(update(3)), 'a hole in the restarted run is held').toHaveLength(0);
    expect(asked, 'the hole is asked over the restarted count').toEqual([{ from: 2, to: 2 }]);
  });

  it('a pre-anchor pending ask mark keeps a restarted snapshot below the floor refused', () => {
    const { gate, asked } = aGate();
    gate.askSent(ORCHESTRATOR);
    gate.inbound(anchors('occ', 6));
    expect(
      gate.inbound(snap('occ', 1, { restarted: true })),
      'the restarted answer passes through',
    ).toHaveLength(1);
    expect(gate.inbound(update(9)), 'a frame above the anchor count is held').toHaveLength(0);
    expect(asked, 'the anchor count is kept and the hole above it is asked').toEqual([
      { from: 6, to: 8 },
    ]);
  });

  it('two restarted answers in flight are judged one ask each', () => {
    // The oldest mark's ask predates frame 8; judging by the newest mark would
    // take the stale answer for fresh and rewind the count onto delivered
    // numbers.
    const { gate, asked } = aGate();
    gate.inbound(anchors('occ', 6));
    gate.inbound(update(6));
    gate.inbound(update(7));
    gate.askSent(ORCHESTRATOR);
    gate.inbound(update(8));
    gate.askSent(ORCHESTRATOR);
    expect(
      gate.inbound(snap('occ', 2, { restarted: true })),
      'the restarted answer passes through',
    ).toHaveLength(1);
    expect(gate.inbound(update(9)), 'the successor passes').toHaveLength(1);
    expect(asked, 'the stale restarted answer opened a phantom ask').toEqual([]);
  });

  it('an ask with no frames since lets a same-epoch restarted snapshot adopt after earlier frames moved', () => {
    const { gate, asked } = aGate();
    gate.inbound(anchors('occ', 6));
    gate.inbound(update(6));
    gate.inbound(update(7));
    gate.askSent(ORCHESTRATOR);
    expect(
      gate.inbound(snap('occ', 6, { restarted: true })),
      'the restarted answer passes through',
    ).toHaveLength(1);
    expect(gate.inbound(update(8)), 'a frame above the restarted count is held').toHaveLength(0);
    expect(asked, 'the hole below the restarted frame is asked').toEqual([{ from: 6, to: 7 }]);
  });

  it('an ordinary snapshot adoption clears the parked-seal witness', () => {
    const { gate, asked } = aGate();
    gate.inbound(anchors('occ', 6));
    gate.inbound(seqlessSeal('connected', 'occ'));
    expect(gate.inbound(snap('occ', 7)), 'the ordinary snapshot passes through').toHaveLength(1);
    expect(gate.inbound(update(7)), 'the adopted snapshot delivers its successor').toHaveLength(1);
    expect(
      gate.inbound(snap('occ', 6, { restarted: true })),
      'the stale restarted answer passes through',
    ).toHaveLength(1);
    expect(gate.inbound(update(8)), 'the successor passes').toHaveLength(1);
    expect(asked, 'the stale restarted answer opened a phantom ask').toEqual([]);
  });

  it('a numbered seal then a restarted snapshot adopts the restarted count', () => {
    const { gate, asked } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    gate.inbound(anchors('occ', 6));
    gate.inbound(seal('occ', 6));
    expect(
      gate.inbound(snap('occ', 1, { restarted: true })),
      'the restarted answer passes through',
    ).toHaveLength(1);
    expect(gate.inbound(update(1)), 'the restarted run counts from one').toHaveLength(1);
    expect(gate.inbound(update(3)), 'a hole in the restarted run is held').toHaveLength(0);
    expect(asked, 'the hole is asked over the restarted count').toEqual([{ from: 2, to: 2 }]);
  });

  it('a seq-less parked seal lets a restarted snapshot below the anchor adopt', () => {
    const { gate, asked } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    gate.inbound(anchors('occ', 6));
    gate.inbound(seqlessSeal('connected', 'occ'));
    expect(
      gate.inbound(snap('occ', 1, { restarted: true })),
      'the restarted answer passes through',
    ).toHaveLength(1);
    expect(gate.inbound(update(1)), 'the restarted run counts from one').toHaveLength(1);
    expect(gate.inbound(update(3)), 'a hole in the restarted run is held').toHaveLength(0);
    expect(asked, 'the hole is asked over the restarted count').toEqual([{ from: 2, to: 2 }]);
  });

  it('a second same-epoch restarted snapshot after a parked-seal adoption is dropped', () => {
    const { gate, asked } = aGate();
    gate.inbound(anchors('occ', 6));
    gate.inbound(seqlessSeal('connected', 'occ'));
    expect(
      gate.inbound(snap('occ', 1, { restarted: true })),
      'the restarted answer passes through',
    ).toHaveLength(1);
    gate.inbound(update(1));
    gate.inbound(update(2));
    expect(
      gate.inbound(snap('occ', 1, { restarted: true })),
      'the second outrun restarted answer passes through',
    ).toHaveLength(1);
    expect(gate.inbound(update(3)), 'the successor passes').toHaveLength(1);
    expect(asked, 'the second restarted answer opened a phantom ask').toEqual([]);
  });

  it('an epoch-changing restarted snapshot stays fresh after frames were delivered', () => {
    const { gate, asked } = aGate();
    gate.inbound(snap('A', 1));
    gate.inbound(update(1));
    gate.inbound(anchors('A', 6));
    gate.inbound(update(6));
    gate.inbound(update(7));
    expect(
      gate.inbound(snap('B', 1, { restarted: true })),
      'the new-epoch answer passes through',
    ).toHaveLength(1);
    expect(gate.inbound(update(1)), 'the new epoch counts from one').toHaveLength(1);
    expect(gate.inbound(update(3)), 'a hole in the new epoch is held').toHaveLength(0);
    expect(asked, 'the hole is asked over the new epoch').toEqual([{ from: 2, to: 2 }]);
  });

  it('a reconciled snapshot stays fresh after frames were delivered', () => {
    const { gate, asked } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    gate.inbound(anchors('occ', 6));
    gate.inbound(update(6));
    gate.inbound(update(7));
    expect(
      gate.inbound(snap('occ', 1, { reconciled: true })),
      'the reconciled answer passes through',
    ).toHaveLength(1);
    expect(gate.inbound(update(1)), 'the restarted run counts from one').toHaveLength(1);
    expect(gate.inbound(update(3)), 'a hole in the restarted run is held').toHaveLength(0);
    expect(asked, 'the hole is asked over the restarted count').toEqual([{ from: 2, to: 2 }]);
  });

  it('raises the floor when an adopted snapshot advances the stream', () => {
    const { gate, asked } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    gate.inbound(anchors('occ', 6));
    gate.inbound(update(6));
    gate.inbound(update(7));
    // The answer advances past the anchor floor and is adopted.
    expect(gate.inbound(snap('occ', 8)), 'the advancing answer passes through').toHaveLength(1);
    // A later answer below the raised floor is stale and dropped.
    expect(gate.inbound(snap('occ', 7)), 'the below-floor answer passes through').toHaveLength(1);
    expect(gate.inbound(update(8)), 'the successor passes').toHaveLength(1);
    expect(asked, 'the below-floor answer rewound the stream into a phantom ask').toEqual([]);
  });

  it('an anchor keeps its epoch against a stale snapshot of the previous occupant', () => {
    const { gate, asked, epochs } = aGate();
    gate.inbound(snap('A', 1));
    gate.inbound(update(1));
    gate.inbound(anchors('B', 5));
    expect(gate.inbound(snap('A', 2)), 'the stale snapshot still passes through').toHaveLength(1);
    expect(gate.inbound(update(5)), 'the anchored epoch continues').toHaveLength(1);
    expect(asked, 'the stale snapshot opened an ask or reverted the epoch').toEqual([]);
    expect(gate.inbound(update(7)), 'a hole above the anchor is held').toHaveLength(0);
    expect(asked, 'the hole is asked for under the anchored epoch').toEqual([{ from: 6, to: 6 }]);
    expect(epochs, 'the ask carries the anchor occupant').toEqual(['B']);
  });

  it('a seat_range refusal that predates the anchor keeps its floor', () => {
    const { gate, asked } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    gate.inbound(anchors('occ', 6));
    const refusal = {
      kind: 'error',
      what: 'seat_range',
      why: "the seat's occupant has changed",
      seat: ORCHESTRATOR,
    } as unknown as ServerMessage;
    expect(gate.inbound(refusal), 'the refusal still passes through').toHaveLength(1);
    gate.inbound(snap('occ', 2));
    expect(gate.inbound(update(6)), 'the anchor kept its count').toHaveLength(1);
    expect(asked, 'the stale refusal and snapshot opened a phantom ask').toEqual([]);
  });

  it('a post-anchor ask seen by the shared count makes a refusal current', () => {
    let count = 0;
    const asked: { from: number; to: number }[] = [];
    const gate = new StreamGate({
      ask: (_slot, _epoch, from, to) => {
        asked.push({ from, to });
        return true;
      },
      emit: () => {},
      follows: () => true,
      rangeAsks: () => count,
    });
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    gate.inbound(anchors('occ', 6));
    // Another ordering layer asked after the anchor.
    count += 1;
    const refusal = {
      kind: 'error',
      what: 'seat_range',
      why: "the seat's occupant has changed",
      seat: ORCHESTRATOR,
    } as unknown as ServerMessage;
    gate.inbound(refusal);
    expect(gate.inbound(update(9)), 'the refusal cleared the anchor').toHaveLength(1);
    expect(asked, 'the cleared seat asked for a range').toEqual([]);
  });

  it('a refusal whose shared count is unchanged since the anchor is spent', () => {
    const asked: { from: number; to: number }[] = [];
    const gate = new StreamGate({
      ask: (_slot, _epoch, from, to) => {
        asked.push({ from, to });
        return true;
      },
      emit: () => {},
      follows: () => true,
      rangeAsks: () => 0,
    });
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    gate.inbound(anchors('occ', 6));
    const refusal = {
      kind: 'error',
      what: 'seat_range',
      why: "the seat's occupant has changed",
      seat: ORCHESTRATOR,
    } as unknown as ServerMessage;
    gate.inbound(refusal);
    expect(gate.inbound(update(6)), 'the anchor kept its count').toHaveLength(1);
    expect(gate.inbound(update(8)), 'the hole above the anchor is held').toHaveLength(0);
    expect(asked, 'the hole above the anchor was not asked exactly').toEqual([{ from: 7, to: 7 }]);
  });

  it('a first-snapshot anchor captures the shared range-ask baseline', () => {
    let count = 0;
    const asked: { from: number; to: number }[] = [];
    const gate = new StreamGate({
      ask: (_slot, _epoch, from, to) => {
        asked.push({ from, to });
        return true;
      },
      emit: () => {},
      follows: () => true,
      rangeAsks: () => count,
    });
    gate.inbound(snap('occ', 1));
    // The seat store asked on the same connection after the snapshot anchored.
    count += 1;
    const refusal = {
      kind: 'error',
      what: 'seat_range',
      why: "the seat's occupant has changed",
      seat: ORCHESTRATOR,
    } as unknown as ServerMessage;
    gate.inbound(refusal);
    expect(gate.inbound(update(5)), 'the refusal unanchored the seat').toHaveLength(1);
    expect(asked, 'the cleared seat opened no ask').toEqual([]);
  });

  it('a refusal after a first-snapshot anchor with an unchanged shared count is spent', () => {
    const asked: { from: number; to: number }[] = [];
    const gate = new StreamGate({
      ask: (_slot, _epoch, from, to) => {
        asked.push({ from, to });
        return true;
      },
      emit: () => {},
      follows: () => true,
      rangeAsks: () => 0,
    });
    gate.inbound(snap('occ', 1));
    const refusal = {
      kind: 'error',
      what: 'seat_range',
      why: "the seat's occupant has changed",
      seat: ORCHESTRATOR,
    } as unknown as ServerMessage;
    gate.inbound(refusal);
    expect(gate.inbound(update(1)), 'the anchor kept its count').toHaveLength(1);
    expect(gate.inbound(update(3)), 'a hole above it is held').toHaveLength(0);
    expect(asked, 'only the hole above the anchor was asked').toEqual([{ from: 2, to: 2 }]);
  });

  it('a seq-less first snapshot without an occupant captures the shared range-ask baseline', () => {
    const count = 0;
    const asked: { from: number; to: number }[] = [];
    const gate = new StreamGate({
      ask: (_slot, _epoch, from, to) => {
        asked.push({ from, to });
        return true;
      },
      emit: () => {},
      follows: () => true,
      rangeAsks: () => count,
    });
    // No occupant and no numeric seq: neither the occupant wipe nor the
    // settled-adoption block runs, so only the anchor's own capture sets the
    // baseline.
    gate.inbound({
      kind: 'snapshot',
      subject: { session: ORCHESTRATOR },
      data: { header: {} },
    } as unknown as ServerMessage);
    const refusal = {
      kind: 'error',
      what: 'seat_range',
      why: "the seat's occupant has changed",
      seat: ORCHESTRATOR,
    } as unknown as ServerMessage;
    gate.inbound(refusal);
    expect(gate.inbound(update(1)), 'the anchor kept its count').toHaveLength(1);
    expect(gate.inbound(update(3)), 'a hole above it is held').toHaveLength(0);
    expect(asked, 'only the hole above the anchor was asked').toEqual([{ from: 2, to: 2 }]);
  });

  it('an occupant wipe captures the shared range-ask baseline', () => {
    let count = 0;
    const asked: { from: number; to: number }[] = [];
    const gate = new StreamGate({
      ask: (_slot, _epoch, from, to) => {
        asked.push({ from, to });
        return true;
      },
      emit: () => {},
      follows: () => true,
      rangeAsks: () => count,
    });
    gate.inbound(snap('occ', 1));
    count = 1;
    // Another occupant with no numeric seq: the wipe runs, and the
    // settled-adoption block is skipped.
    gate.inbound({
      kind: 'snapshot',
      subject: { session: ORCHESTRATOR },
      data: { header: { session_id: 'other' } },
    } as unknown as ServerMessage);
    const refusal = {
      kind: 'error',
      what: 'seat_range',
      why: "the seat's occupant has changed",
      seat: ORCHESTRATOR,
    } as unknown as ServerMessage;
    gate.inbound(refusal);
    expect(gate.inbound(update(1)), 'the anchor kept its count').toHaveLength(1);
    expect(gate.inbound(update(3)), 'a hole above it is held').toHaveLength(0);
    expect(asked, 'only the hole above the anchor was asked').toEqual([{ from: 2, to: 2 }]);
  });

  it('a settled snapshot adoption captures the shared range-ask baseline', () => {
    let count = 0;
    const asked: { from: number; to: number }[] = [];
    const gate = new StreamGate({
      ask: (_slot, _epoch, from, to) => {
        asked.push({ from, to });
        return true;
      },
      emit: () => {},
      follows: () => true,
      rangeAsks: () => count,
    });
    gate.inbound(anchors('occ', 6));
    count = 1;
    // Same epoch, non-fresh and settled: the adoption re-captures the
    // baseline.
    gate.inbound(snap('occ', 7));
    const refusal = {
      kind: 'error',
      what: 'seat_range',
      why: "the seat's occupant has changed",
      seat: ORCHESTRATOR,
    } as unknown as ServerMessage;
    gate.inbound(refusal);
    expect(gate.inbound(update(7)), 'the raised floor kept its count').toHaveLength(1);
    expect(gate.inbound(update(9)), 'a hole above the raised floor is held').toHaveLength(0);
    expect(asked, 'the hole above the raised floor was asked').toEqual([{ from: 8, to: 8 }]);
  });

  it('a refusal after a post-anchor range ask still unanchors the seat', () => {
    const { gate, asked } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    gate.inbound(anchors('occ', 6));
    expect(gate.inbound(update(9)), 'the frame above the anchor is held').toHaveLength(0);
    expect(asked, 'precondition: the hole was asked for').toEqual([{ from: 6, to: 8 }]);
    const refusal = {
      kind: 'error',
      what: 'seat_range',
      why: "the seat's occupant has changed",
      seat: ORCHESTRATOR,
    } as unknown as ServerMessage;
    gate.inbound(refusal);
    expect(gate.inbound(update(10)), 'the refusal cleared the anchor').toHaveLength(1);
    expect(asked, 'the refusal opened a new ask').toEqual([{ from: 6, to: 8 }]);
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

  it('a null-epoch snapshot at or above a named anchor floor is dropped', () => {
    const { gate, asked, epochs } = aGate();
    gate.inbound(snap('occ', 1));
    gate.inbound(update(1));
    gate.inbound(anchors('occ', 6));
    expect(gate.inbound(snap(null, 8)), 'the stale snapshot passes through').toHaveLength(1);
    expect(gate.inbound(update(8)), 'the anchor count is kept').toHaveLength(0);
    expect(asked, 'the hole above the anchor is asked under the anchor epoch').toEqual([
      { from: 6, to: 7 },
    ]);
    expect(epochs, 'the anchor epoch is kept').toEqual(['occ']);
  });

  it('a null-epoch snapshot behind a null anchor floor is dropped', () => {
    const { gate, asked, epochs } = aGate();
    gate.inbound(anchors(null, 5));
    expect(gate.inbound(snap(null, 2)), 'the below-floor snapshot passes through').toHaveLength(1);
    expect(gate.inbound(update(5)), 'the anchor kept its count').toHaveLength(1);
    expect(gate.inbound(update(7)), 'a hole above the anchor is held').toHaveLength(0);
    expect(asked, 'the below-floor snapshot opened a phantom ask').toEqual([{ from: 6, to: 6 }]);
    expect(epochs, 'the ask carries the null epoch').toEqual([null]);
  });
});
