# The composer

The input surface at the foot of [a session page](./session.md): one card whose top row says
what this seat is doing and whose body holds exactly one thing - the field, an ask, a take's
card, or the reason it cannot take input. The queued prompts that pile above it are [the
queue](./queue.md)'s page. The drawing it is held against is
[web-composer.html](./web-composer.html), beside this page.

**The surface is the chat column's in-flow foot.** On the session page the
composer is the last flex child of the column's `<main class="chat">`
element, below the conversation box (`.conv-body`, the box below the header
that holds the scrolling conversation and the queue pile), so the
conversation's viewport shrinks as the composer grows and restores as it
shrinks, so the conversation box ends at the composer top; with a pile drawn
the scroller ends at the pile top, otherwise at the composer top, and no chat
content draws under the composer. Its 8px right padding
matches the pile's 8px right margin and the scroller's 8px scrollbar gutter,
so the card and the pile share one right edge at the scrollbar strip's inner
edge; with a layout scrollbar (one that takes space rather than overlaying
the content) the conversation's content edge sits another 8px inside (the
scroller's own 8px right padding). When the composer alone is taller than
the room below the header - a very tall card or a short viewport - it
shrinks into the room left after the conversation box's minimum height
(`min(180px, 50dvh)`) and its body slot (the card's `.slot` below the live
row) scrolls internally, keeping its bottom on screen, with its controls
reachable by scrolling the body slot,
while the queue pile and the conversation's last rows stay alive. Layout owns
the composer's height: no script-measured composer height is reserved or
published, and the pile's height is measured only to lift the follow circle;
a seat opened straight onto a dock ask or a blocked line is right from the
first frame. The composer is its own stacking context (z-index 7), so its
floating popovers - the autocomplete menu (`.ac`) and the dictation panel
(`.pop`) - paint above the conversation and the queue pile; in flow the
composer sits below the pile and cannot overlap it. Open popovers move
nothing. The queue
pile is the conversation box's own
in-flow foot, below the scroller and above the composer: it takes its own
height and shrinks the conversation viewport by that height plus its 8px
bottom margin, capped at half the conversation box, its pile body
(`.qbody`) scrolling the card list and any ending lines under the pinned
`queued N` header (the queue page draws that). While
a pile or ending line is drawn the 44px follow circle lifts above the
pile's extent - the pile's height plus the 8px bottom margin plus the 14px
clearance - clamped 14px inside the room's top edge: the room is the clear
space below any status line standing above the conversation (a refusal,
catching-up or unread-update line), the conversation box less its 2px top inset and any such
line above the scroller: the scroller plus the pile and its 8px bottom margin.
When the pile's top reaches
the top 72px of that room (the 44px circle plus two 14px gaps) the
circle sits 14px under its top edge, or 14px above the foot for a room under
72px tall. A laid-out box leaving a room under 63px (the 44px circle, its 14px
foot gap and the 5px badge overhang), including a room collapsed to zero or
negative by status lines, hides the circle; a box reporting no layout (height
0, as in a test harness) leaves it drawn. The pile
paints over the circle (z-index 7 over 6), so a short clamped room
lets the pile cover it. So composer chrome moves the conversation's viewport: at the bottom the
column follows the foot, and scrolled up it stays on its row.

The draft is the reader's own state and this client holds it, per seat: a draft follows the
seat, comes back when the reader does, and never walks into the seat being moved to. Nothing the
card shows is a bundled default; every list it opens is a live read.

## What it draws

| Part | Shows | Read from |
|---|---|---|
| Live row | the running turn's figures (mark, clock, thinking, tokens, cached, written, cost) and the seat's segment chips, one line, never wrapping; the ask that waits, and the reader's draft chip | the seat's record, the board's project row, and the segment stores |
| Body | exactly one of: the field (with its notice and its pasted images above it), an ask's dock, a take's card, a blocked line | the host's composer store, `pending_asks`, the dictate subject |
| Menu | one popover above the card: the five lists below | the CLI's advertised commands, this seat's file index, the subagent catalogue, the bundle's emoji set, the sessions this seat can resume |
| Dialog | the dictation panel: the axes, the models each role runs, the input device | the greeting's dictate axes; `dictate_models` subject |

**The live row is the strip, moved onto the card.** It mounts the same segment components the
strip drew - browser, terminal, subagents, processes, connectors, schedules, MCPs, files, git,
review, tasks, monitors - in that fixed order, so a segment gaining a state gains it here for
free. A
turn's figure the record does not carry is dropped, never drawn as a zero or a dash. Chips that
do not fit collapse behind `+N`, which lists them in a panel; the row clips rather than wrapping
or scrolling sideways. A segment with something waiting - the review answer, a failed process -
takes its tone: the accent for attention, red for a failure.

**The row carries the ask too.** While an ask holds the body, a chip at the row's front names it
(the question's position, an approval, a held post, a document, a browser hand-off, a terminal
hand-off, a held vault call or a held configuration write) in the
attention tone. When the reader has words in their draft, a `draft N lines · show` chip sits on
the row: one click swaps the field into the body, the ask stays mounted and hidden behind it, and
the ask's chip brings it back. Nothing the reader had chosen in the ask - a toggled set, the
marked row - is lost to the swap.

**Every send is stamped.** The composer mints a uuid for the prompt and sends the words under
it, which is what makes the CLI emit the lifecycle frames [the queue page](./queue.md) reads;
without a stamp the CLI emits none.

**The press moves the words to the pile.** On Enter the field empties and the words become the
pile's `sending` card - [the queue page](./queue.md) draws them from there - so a send that
never crosses keeps its words on its own item, with the reason and a retry, rather than in the
box. A core-answered command is the one exception: it draws no card, and its own answer is the
feedback.

**An image pastes into the draft.** A paste carrying an image takes the image rather than
typing its name: a chip appears above the words with the picture's thumbnail, the name the
clipboard gave it, its size and its own way off, and the send carries it as the prompt's
attachment - [the session page](./session.md) draws it back as the picture the row opens onto.
The chip draws every state it passes - the bytes still being read, the image ready, and the
paste the box refused with the reason named on the chip - and a refusal is never silent,
because the server skips an image its own validation refuses. **An image alone is a prompt**:
with a chip on the draft the send is offered with no words at all. A send that never crossed
keeps its images in the box, and the line above the field says the pile's retry sends the
words alone.

**A paste is bounded where the wire is.** The four mime types the server's image validation
takes - png, jpeg, gif and webp - 5 MB an image, four images to one prompt, and 15 MB of
base64 across them, which is what keeps the whole command under the 16 MiB a client's message
may be. A refusal names the bound it crossed, on the chip or, for the count, on the notice
row, which is the one refusal with no chip to carry it.

## The ask's dock

While a prompt holds the body it replaces the field with its own card. A held Slack draft shows
where it would go and the words that would go out, with every mention drawn as the name the
core resolved (its id when the lookup fails), as Slack draws it, and its verbs follow what it
would do: one wording for a post, an edit, a delete, a reaction, a reaction's removal and an upload
would ask the reader to approve the wrong act. A post draws `Post` and `Do not post`; an edit
draws `Apply edit` and `Do not apply`; a delete draws `Delete` and `Keep it`; adding a reaction
draws `React` and `Do not react`, and removing one draws `Unreact` and `Do not unreact`; an
upload draws `Upload` and `Do not upload`. The destination line follows the same rule: the pill
carries the workspace and the conversation, and the segment beside it names the thread a post or
an upload replies into, or the message every other operation acts on, by its author and its
opening words, with a mention in the quote drawn as its name (its id when the lookup fails), a
link as its label or address, and bold without its stars. The people the draft tags follow as
their names. A quoted message the core could not read reads as `a thread` - `a message` for an
operation whose stamp names a message - and a tag it could not resolve draws its id, so a failed
lookup is drawn as itself rather than as a missing segment. A message that itself sits inside a
thread is not named: the read answers its thread's parent, so that card reads as `a message`
rather than naming the wrong one. A post or an upload that replies nowhere reads as `root
message`, so the card always names where the draft lands and a wrong target can be caught from
the line alone. A draft that tags nobody draws no tags segment.

A third answer, send back with feedback, opens a field on the card. Enter sends, Shift+Enter is
a newline, and Escape closes the field without sending. The words reach the agent as the blocked
call's refusal, so it revises and calls again, and the revision parks as its own card; nothing
posts until the reader approves that one. The press stands the card down, a line where it stood
says the feedback is on its way, and a refusal replaces that line with its reason.

**The send-back field takes dictation.** It wears the same `DictateControl` as every other text
box, so a reader can speak the correction rather than type it. While its take runs the take's
card replaces the field in the send-back row, and the same `DictateControl` stays beside the
card - its mic orange and the row live - so a second press finishes the take; the card's own way
out abandons it. A take begun there lands its words in the send-back field, not the composer's
draft behind the card; so does a take begun with the push-to-talk key while the field is open and
holds the caret, because the key names no box of its own. A take whose field closes before its
words land keeps them in the composer's draft instead, so nothing spoken is lost. A take that
never starts says so in the dock's refusal line at its foot, because the box's own notice row is
not on screen while a prompt holds the slot.

**A held configuration write draws like a held post, with both values.** A `settings__set` or
`settings__unset` call parks every key it would change, what that key holds now and what the
write would leave; one card carries a whole batch, because a section's mutually required keys
cannot be approved apart. The one value it does not draw is an account's token, which reads
`<masked>`: the credential never rides the card, and the approval still covers the exact write
the caller asked for. A creation write is the same card - the new account's keys and the org
list that adopts it ride one batch. The two verbs are `Write it` and `Don't write`, and the dock
stands down on the answer the way a post's does. Every write is held, whether the key belongs
to this project or another.

**A held vault call draws the act, never a secret.** The card leads with the tool's own name
and the core's one-line summary, then names the item and its id, the field or field list the
call reads or changes, where a reveal's plaintext will land, the diff with every secret value
masked, and the attachment's name and size when the call moves one. The draft carries no
secret value at all, so nothing the card draws can reveal one; a read answers with the path of
a private temp file, and the value reaches that file only after an approval. One card covers
one item read: `vault__get`'s `fields` list brings the password, the computed TOTP code and
the notes under a single approval, each answered as its own path. A card parked while the
session is locked carries what can be known without the keys - the item's id, the field or
the masked diff, the reveal's destination, an attachment read's id and destination, an
attachment put's local file name and size - and gains an existing item's name when the
unlock re-parks it. A read's vault-side attachment name and size appear only when the
session was already open as the call parked.

**The unlock is the first of two phases.** Approving a locked card unlocks the shared session
and nothing else: a fresh card comes back under a fresh id, now named with the item's
decrypted name and carrying the fields and the destination, and its own `Approve` is what runs
the operation. A decline or a send-back at either phase runs nothing, and a decline of the
operation leaves the unlock the person gave standing. Where the device holds a biometric
enrolment the locked card leads with the gesture - `Unlock with this device`, or `Unlock with
the device password` where the gate's fallback is the password - with `use the Vaultwarden
password` one link beneath it; the gesture is the first phase like any other unlock, and Enter
runs it. **A refused gesture never settles the call**: the card stands, says the platform's
own reason under the button, and the password it offers is still one click away. **A lock
frame turns an open pre-unlock card back into the unlock card**: where the device holds an
enrolment it offers the gesture again with the Vaultwarden password one link beneath, and
otherwise it asks for the password. The frame is the only announcement the idle lock makes: a
quiet session with no read in between has no frame yet, so its first approve can still answer
Locked, and an agent retry parks the call as the unlock card. An operation card the frame
reaches draws the unlock fields too; an approval carrying unlock material opens the session
in place and runs the operation, while an approval carrying none comes back as the failure
card below, because the operation's own approval already landed. Without an enrolment, or where the
platform has no gate, the card is the password one: a masked master-password field and an
optional 2FA code, with `Approve` unavailable until the password is entered, because the
approval is what performs the unlock. Its verbs are `Approve`, `Send back with a note` and
`Decline` - the gesture taking the Approve's place where it leads - and the send-back opens
the same words field a held post's does. **The card stands until the core's own read takes
it.** A press does not stand the vault card down: it stays, says the answer is on its way,
and only the seat's pending read dropping the ask takes it away, so a press whose frame never
crossed leaves the parked call on screen. A refusal, or a press that could not send, says why
on the card and the verbs answer again.

**A refused unlock re-parks the call as a failure card.** A wrong master password, a refused
device unlock, or a session that locked while the card waited, settles the spent card and
parks the call again under a fresh id: its line names the failure and asks for the unlock
again - the password field, or the device gesture where the card leads with it - so the retry
happens where the person is. The retry opens the session. When the session re-locks while an
operation card waits, the card draws the unlock fields: an approval carrying unlock material
opens the session in place and runs the operation, while an approval carrying none re-parks
the failure card naming the lock, whose retry unlock runs the operation the card approved
without a further operation-approval card. A failed write draws no such card: the card is
spent, and the conversation's
tool row carries the refusal with the words that say what ran - nothing, when nothing of the
write was applied, or that a success reply could not be read and a retry must check first.

**A held vault batch is one card for an ordered list of actions.** A `vault__batch` call parks
one card whose head reads `vault · vault__batch` and carries the action count, with the count
line - `N vault actions, applied in order`, or `1 vault action, applied in order` for one
action - as its headline; the head's chevron folds the whole card to one bar like every other
ask. The body is a bordered, read-only list of numbered rows in the agent's order, each row
carrying the tool's wire name, the core's one-line summary and the same detail lines a single
card draws - item, id, field, destination, the masked diff and the attachment. The list is
capped at about two rows and scrolls inside the card so the count, the rule line and the verbs
stay on screen; it is a tab stop, so the arrow keys, PageUp, PageDown, Home, End and Space
scroll it from the keyboard, and a touch scrolls it on a phone. The line under the list
states the order and the partial-failure rule before the person approves: every item is
attempted in this order after approval, and if one fails the rest still run and the result
names each item applied or failed. The verbs are `Approve all N` (or `Approve` when the batch
holds one action), `Send back with a note` and `Decline`; one decision covers every row, so
there is no per-row tick box, and a send-back carries one note for the whole batch. A locked
batch card draws what can be known without the keys, the unlock fields or the device gesture,
and the line that approving unlocks the shared session first; on the password form its verb
keeps the batch's approve label (`Approve all N`, or `Approve` for one action) while its press
only unlocks; where the device gesture leads, that button takes the Approve verb's place.
A batch whose action list cannot be read draws the alert `this batch carries no readable
actions` with Approve and Send back with a note unavailable; Decline and Escape still answer it
and run nothing, and the tab hints are not drawn.
The batch card returns under a fresh id whose rows gain the decrypted item names and
summaries the unlock made readable (actions with no decryptable item stay as they were),
while the headline stays the count line, and the fresh card's own approval runs the actions.
If the session locks while that card waits, the card draws the unlock fields: an approval
carrying unlock material offered on the card itself (a typed master password or the device
gesture) opens the session in place and the already-approved batch runs; an approval carrying
none re-parks the failure card naming the lock, and its retry unlock runs the batch without a
further batch-approval card. A refused unlock
re-parks the batch card as a failure card whose headline is the refusal sentence (`the master password was refused;
type it again to retry`, `the vault locked while the card waited; unlock it again to retry`,
or `the device unlock was refused; enter the master password to retry`), with the unlock
asked again where the person is. The same Svelte `Dock` component draws the card on the
desktop app, the Android app and the web client.

## The five lists

Five triggers, one popover shape, each row carrying the real icon for its kind rather than a
character-cell prefix and the matched span highlighted:

| Trigger | List | Source |
|---|---|---|
| `/` at the start of a draft | commands, forge's own leading, the CLI's advertised following under their own heading | forge's command table in the bundle; the CLI's `slash_commands` read for this seat |
| `@` | this seat's files, by path from the session's root | the file index walk |
| `&` | the subagent types the CLI names | the subagents catalogue |
| `:name` | emoji, by shortcode | the bundle's own set |
| `/resume ` and `/resume <partial>` | the sessions this seat can jump back to, newest first: the id, and the transcript's own title beside it | the record's `resume_sessions` read |

**The popover is a floating overlay, not a lane of the bar.** It was `position: static` in
the box, and an open menu took the band from 121px to 557px; it now hangs above the card, so
neither the bar's height nor the conversation's viewport moves with it.

**The `/resume` list is the set that command can actually resume.** The
argument has to be a whole word, so a second word opens nothing rather than
composing a line the core answers as a misuse. An orchestrator is offered its own
project's sessions and never its threads'; a thread is offered only the runs
carrying its own label, and only from the directory its own resume runs in.
The session the seat is already on is not offered: every row is a real jump.
A pick writes the id alone, so the send is the ordinary `/resume <id>`.

A query drops the headings and leaves the order; a list with no rows opens
nothing, because a popover holding only a header reads as a list that lost
its rows rather than as a query that matched nothing. The header states
the number of matches, and the whole ranked list is held behind the window,
which draws only the rows it scrolls over, so every match is a row a reader
can scroll to and a pick can reach. Forge's table shadows the CLI's row of
the same name - one name, one row.

## Voice

A second control sits beside the mic when `[tts] enabled` is set: the
switch for the agent's voice on the seat this client shows. It is off by
default. A click turns it on and the seat's listener count comes back; a
second click turns it off. The control draws its state as a shape, not a
colour: a struck-through speaker when off, a plain speaker when on, and a
mark beside it while a reply is sounding.
While more than one client is listening, the switch draws the listening room's count
beside the icon and its title names it; the count is the seat's own answer,
seeded from the seat read on a late attach.

**Listening is a mode on the seat's agent, not a second copy of the chat.**
While a client is listening, the agent speaks the substance of each update
as it would say it in a live conversation, phrasing it for the ear and
keeping it shorter than the page, while the written chat stays the record
that carries the detail. The first client in puts a note into the session
that tells the agent the person is listening and in what register.

**Dictation and voice are different directions.** The mic is how the user
speaks to the agent: it fills the box with text and stops there. The voice
switch is how the agent's replies are heard: it turns the seat's speech on
or off for this client and does nothing else.

**Voice is per client and per seat.** Every connection on the seat receives
its clips, and this client plays them only while its switch is on. The last
client out tells the agent the person stopped when the reader turned the
switch off themselves, and when the connection that held that client goes
away: a closed client or a dropped socket empties the seat's listener set
too. A seat change pauses the switch and a return to a seat the reader had
on reconnects it, so moving between seats does not toggle the agent. A
closed client or a dropped socket turns the switch off. The clips play in
the order the engine rendered them, each sentence following the one before,
and a reconnect discards the queue rather than playing a conversation with
holes in it, then resubscribes the switch if this client still wants voice.

## Dictation

The mic sits at the body row's end; a take runs `ready` (the capture is
open, nothing said yet), `recording` from the first real sample, and
`transcribing` after the release. The take's card draws in the body's own row in every phase - a
dot while it records, a spinner while it transcribes, the clock, the level graph or the section
bar, the counts and the way out - except a take begun in the send-back box, whose card draws in
the send-back row in place of its field. There is no second take shape anywhere, no pill or
badge on the live row. Push-to-talk is `forge.toml`'s own
binding (right or left Cmd, or off), in one of three modes: a clean
press-release under 300ms is a tap, and whether a tap keeps recording or
finishes is the mode's business. The panel opens from the mic: the three
axes - styling, structure, context - the models each role runs, and the
input device. The axes are per seat and remembered on this machine, so a
reload returns what the reader chose rather than the config's value.

**The panel hangs off the input row, not the card above it.** The live row changes height with
every turn, so a panel anchored to the card would move and re-cap as a turn starts and ends;
anchored to the row, the row grows under it and the panel stays where it is. Its models read is
held for the connection rather than remade whenever the page hands the composer its props
again, so a record frame never blinks the rows back to "reading".

**On the desktop the picked input stays open while the client is on screen
and unlocked**: the shell takes the hold as the page that takes typing
appears and again whenever the pick changes, so a press records from the
press rather than opening a device under it, and a take reuses the held
stream instead of paying the device's own start-up. The microphone
indicator stays lit while the hold is on - the accepted cost - and macOS
asks for the microphone as the page opens rather than at the first press.
In a browser the capture is the webview's own, opened per take as it always
was.

**The hold is let go when the screen goes away.** A locked screen, a
sleeping display and a hidden page all feed no take, so the shell lets the
device go there: on macOS it reads the session's lock state (locked, the
display asleep, or another user on the console - the page cannot see a
locked screen), the page reports its own visibility, and neither the hold
nor a reopen opens the device while either says away. When the screen is
back and the page is on screen again, the page re-holds from its own pick -
so the hold is only ever taken where a surface still offers dictation.

**On the phone the lock reading is the page's own**, because the shell has
none there: the app going to the background is a hidden page, so the hold
is let go when it does and taken up again when it returns. A take already
recording is never cut by any of these: it keeps the device until the page
ends it, and the hold is let go then.

**A held capture the device has stopped serving is opened again within a
budget.** The audio layer under the client changes on its own - Android
disconnects the app's input stream when the route moves, and a disconnected
stream never delivers again - so the hold and the press open the device
again when the held capture has gone half a second without a block. The
reopens are counted and spaced: three attempts with growing waits, then the
hold gives up and opens nothing until a press, another pick, or the screen
coming back starts the budget over. An unbounded retry is what a locked
screen used to feed: every open rebuilds the macOS menu bar, and a laptop
left locked overnight leaked gigabytes to it.

**A capture the device is feeding nothing says so while it is running.** The
row's chip stays `ready` and no graph draws for as long as that lasts, so past
a few seconds without a sample the take line says the capture is open and
nothing is coming through it, and that line goes the moment a sample lands.
On the phone the shell's own readers name the cause where the platform reports
one - the phone silencing this app's microphone, or the device's own mute -
and everywhere else the line asks the reader to check those and whether
another app is on the microphone.

**An open that the device never answers is reported rather than waited
on.**
The open blocks on the hardware, and a device layer that is wedged - a
permission whose prompt never surfaced, a device another process holds -
answers neither way. Past twenty seconds the line above the body says the
microphone did not come up, and the take the open began is left nobody's:
when it answers late it is ended, so the next press records rather than
being refused as busy. A device layer that fails by panicking during the
take's open is answered the same way: the shell catches it, names it on that
line (`the microphone device layer panicked during the take's open: ...`),
and writes the operation, the device and a backtrace to the client log. The
audio callback has its own guard, in the capture crate: a panic in the
pipeline body forge calls from cpal's frame is caught there before it
crosses the C boundary, and the capture stops delivering. That line is a
`tracing` record, and the shell forwards it into the client log beside its
own lines. A panic that unwinds through a foreign frame still aborts; no
catch at either layer can reach it.

**Every landing copies its words, silently.** After a take's words land in a
box - the composer's draft, the dock's words row or the send-back field - the
same text is written to the clipboard, overwriting what was there. In the
shell - the desktop and Android apps - the copy goes through Tauri's
clipboard plugin, because a landing is not a user activation and the
desktop's webview refuses an async clipboard write without one. A browser
page uses `navigator.clipboard` where its origin allows one and a copied
selection where it does not. Nothing is drawn on any path: a page with no way
to copy, or a refused write, costs the reader nothing that just landed, and a
refusal is logged at debug.

## The states the surface can be in

| State | Draws |
|---|---|
| Idle | the field row alone when the seat has nothing to report, the live row above it otherwise |
| Typing | the draft, the send joining the row; the keys as a pointer's detail |
| Running | the turn's figures leading the live row; `stop` beside the mic, and escape its key |
| A question parked | the dock in the body, its chip on the live row, the reader's draft a chip beside it |
| A send that never left | the words stay in the field with `Not sent - the connection is down.` above it, in that seat's box; the queue stays empty |
| An ask folded | every kind folds to one bar: the kind's mark, its subject, the count behind it, a refusal line |
| Sign-in needed | the field stays, with the sign-in line above it: the reader is told where, not blocked |
| A handoff | `handing this session over`, the sweep, no field |
| Compacting | `compacting this session`, the sweep, no field |
| A command in flight | `Running <name>` for the slash command the turn is still working on, the sweep |
| Waking | `Waking up agent...` while the orchestrator's seat comes up, the sweep |
| Not running | `not running` and the seat's own reason: a thread's seat has no spawn coming, and says so |
| Reading | `Reading the conversation...` while the seat's first page is still out, with the sweep, no field |
| A take that does not come up | the body stays, with the line above it: the microphone did not come up, or the device layer's own named failure |
| A take that failed | the field comes back with the notice above it, no recording band and no stop control: the take produced no words, so the reader is told to re-speak rather than discover it |
| A take that landed with a gap | the words land with the notice above the field, `this is what fitted · part of the take is missing`: the take hit its cap, a segment ran out of decode budget or stopped on a repetition loop, or a segment failed after words landed, so the reader knows part of what they said did not land rather than that they stopped speaking |
| Voice on | the voice switch beside the mic in the accent: a plain speaker, with a mark beside it while a reply is sounding |
| Voice off | the same switch, a struck-through speaker and dim, meaning this client is not listening to this seat |
| Failed | `Input disabled due to error` and what to do: quit and start forge again |

**A blocked state replaces the body entirely and always says why.** The
order the states are read in is the one a reader has to be told: a failing
seat first, then a seat nothing has started, then the more specific truth
about a turn the reader caused.

**The read wait is one of them.** A seat whose first page is still out says
`Reading the conversation...` and holds the body like every other narrative
state: there is nothing to type into until the page lands, so the line takes
the box rather than sitting above a live field - a row above the field grew
the composer and shrank it again before the chat appeared. A take in flight or
a parked ask takes the body ahead of it, because both are the reader's own
surface; while the read wait holds the box the push-to-talk key begins
nothing, since the field is not on screen to receive the words. A row the column already
holds - a send carried across a reload, or one the takeover bar sent - still
draws above as the reader's own, so those words are never lost. A command the
core answers itself draws no row: its answer is the feedback.

**Every narrative hold is one draw.** Waking, reading, a command in flight, a
compaction and a handoff all replace the body with one line and the same sweep
moving through its words - only the text changes - so a hold reads the same
wherever it comes from. The two states that are not progress carry no motion:
`not running` states a stop, and the error keeps its own tone and its sub.

**A machine turn is one the reader cannot type into.** A handoff replaces the
seat when its judgment turn ends, and a compaction is the CLI rewriting the
context; both take the field, the send and the mic away and name themselves in
the line. The push-to-talk key begins nothing there, but a take already running
still ends on it: the body draws no row to end one from, and Escape would throw
the words away. The draft is the reader's and stays on the seat, so the words
come back with the field when the machine turn ends.

**A parked prompt outranks the machine line.** Both machine turns are ordinary
tool-using turns - the judgment turn writes memory files and stops processes -
so they raise permission prompts, and this card is the only surface that answers
them. The dock draws, the line stands down, and the turn carries on once the
prompt is answered; the alternative is a seat waiting for an answer nobody can
give. A compaction still running when a handoff ends is read back off the
record, so the body does not come alive under it.

## The two widths

The card is drawn and checked on the session page's column, at 1600 and at
430. At 1600 the idle composer card measures 83px, or 46px on a seat with
nothing to report; its height comes out of the conversation's room, so the
conversation viewport takes what is left below the header. An open menu
floats above the card and moves neither the card nor the conversation
viewport. At 430 it measures 121px: every control
a finger reaches takes a 44px target under a coarse pointer, keyed on the
pointer rather than the width - the phone has no push-to-talk key, so the mic
is the only way into dictation there - and the key hints stand down because a
finger has no use for them. The live row never wraps at either width; the
figures give way first, and what still does not fit is behind `+N`.
