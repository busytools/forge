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

function repaired(...seqs: number[]): ServerMessage {
  return {
    kind: 'seat_frames',
    slot: ORCHESTRATOR,
    epoch: null,
    frames: seqs.map((seq) => ({ seq, update: { chat_appended: { key: ORCHESTRATOR, msg: {} } } })),
  } as unknown as ServerMessage;
}

function snap(occupant: string, seq: number): ServerMessage {
  return {
    kind: 'snapshot',
    subject: { session: ORCHESTRATOR },
    data: { header: { session_id: occupant, seq } },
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
