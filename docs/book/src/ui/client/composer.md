# The composer

The input surface at the foot of [a session page](./session.md): one card whose top row says
what this seat is doing and whose body holds exactly one thing - the field, an ask, a take's
card (a take is one dictation pass), or the reason it cannot take input. The queued prompts
that pile above it are [the queue](./queue.md)'s page. The drawing it is held against is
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
| Dialog | the dictation panel: the model each dictation role runs read-only (naming its `forge.toml` key when set), the axes, the input device | the greeting's dictate axes; `dictate_models` subject |

**The live row is the strip, moved onto the card.** It mounts the same segment components the
strip drew - browser, terminal, subagents, processes, connectors, schedules, MCPs, files, git,
review, tasks, monitors - in that fixed order, so a segment gaining a state gains it here for
free. A
turn's figure the record does not carry is dropped, never drawn as a zero or a dash. Chips that
do not fit collapse behind `+N`, which lists them in a panel; the row clips rather than wrapping
or scrolling sideways. A segment with something waiting - the review answer, a failed process -
takes its tone: the accent for attention, red for a failure.

**The row carries the ask too.** While an ask holds the body, a chip at the row's front names it
(the question's position, an approval, a held post, a document hand-off, a browser hand-off, a
terminal hand-off, a held vault call or a held configuration write) in the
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

**Both send-back boxes take dictation through the one shared row.** The held post's feedback box
and the vault/vault_batch note draw the same send-back row: its field, the same `DictateControl`
beside it as every other text box, and the Send back button. While a box's take runs the take's
card replaces the field in the row, and the same `DictateControl` stays beside the card - its mic
orange and the send-back row goes live - so a second press finishes the take; the card's own way
out abandons it. A take begun there lands its words in the box that began it - the held post's
feedback box or the vault note - not the composer's draft behind the card; so does a take begun
with the push-to-talk key while either box is open and holds the caret, because the key names no
box of its own. A take whose box closes before its words land keeps them in the composer's
draft instead, so nothing spoken is lost. A take that never starts draws its refusal line in the
dock's own line under the card, because the composer's notice row is not on screen while a
prompt holds the slot.

**A hand-off draws the one shared card, and its raised surface wears the
shared shell.** The card, the bar and the deck are the shell family in
`client/src/handoff/`, shared by the browser, terminal and document
hand-offs. The card is one `HandoffCard`: the kind mark, the needs-you tag,
the title (`browser hand-off · tab N`, `terminal hand-off · terminal N`,
`document hand-off · <name>`), the agent's reason, the card's fixed
description of what Open does beside it, and the verbs - **Open browser** /
**Open terminal** / **Open document**, **Done** on browser and terminal or
**Approve** on the document, and **Not now**. Every kind folds to its bar:
the fold control in the card's head - its top row of kind mark, tag, title and
chevron - collapses the whole card to one bar carrying the kind mark, the
subject and a chevron that unfolds it. Once the terminal surface is live, or
the browser surface is live on the tab the hand-off named (or when the ask
named no tab), the live line replaces the description and the actions - `the
terminal is open over the window`, `the browser is open over the window` -
while a followed person window or another tab keeps the description and the
actions; when the browser takeover lowers, the note field's words go to the
chat's draft and the card names them instead once a take has landed in that
field - any words typed in the same field go with them - since the composer is
behind it, while words typed with no landed take stay in the field and the
card names none. Each card's answer verb - **Done** on browser and terminal,
**Approve** on the document - answers from the dock without opening;
**Approve** on the document files any unsent comments on the document as one
round first, showing `filing your comments...` in place of the card's
description and actions while it files, and answers with the review the
filing returned; when no comments wait, or no single comment scope on the
document matches them (see [the document page](./document.md)), it answers
with no review id unless an earlier press filed one for this hand-off, which
the retry names. Once
the browser takeover is up, the composer's
`TakeoverBar` draws the shared hand-off shell for it: `HandoffBar` at the top
(back to chat, the kind mark, the title, the page label as its subtitle, and
the controls) and the docked `HandoffAsk` deck at the bottom while the ask is
parked (the agent's reason under the `ask` tag, an optional status line, the
note row with its mic, and the answer row - **Done**, **send feedback** once
the note has words, and **Not now**), a running take's card taking the note
field's place. `Terminal.svelte` draws the same two components for the
terminal surface, and `Document.svelte` draws the same two shared components
for the document viewer; the shell is described on [the browser surface](./browser.md) and
[the terminal surface](./terminal.md).

**A held configuration write draws like a held post, with both values.** A `settings__set` or
`settings__unset` call parks every key it would change, what that key holds now and what the
write would leave; one card carries a whole batch, because a section's mutually required keys
cannot be approved apart. The one value the catalogue marks secret is an account's flat `token`,
which reads `<masked>`: the credential never rides the card, and the approval still covers the
exact write the caller asked for. A creation write is the same card - the new account's keys
and the org list that adopts it ride one batch. An account removal is the same card: the
removed record (its `token` masked, and the gateway credential env keys under its `env` table
- `ANTHROPIC_AUTH_TOKEN`, `CLAUDE_CODE_OAUTH_TOKEN`, `ANTHROPIC_API_KEY` - masked too by an
extra rule applied when the record is read from the file's own table) and the org lists that
named it ride one batch, and the removed row reads removed from the configuration rather than
cleared to its default. A leaf key names one concrete configuration value; an account env key
such as `accounts.<name>.env.<KEY>` is one, and a `settings__set` or leaf `settings__unset` on
it draws that value verbatim, because the catalogue marks no env key secret (only the flat
account `token` is catalogue-secret).
The two verbs are `Write it` and `Don't write`, and the dock stands
down on the answer the way a post's does. Every write is held, whether the key belongs to
this project or another.

**A held vault call draws the act, never a secret.** The card leads with the tool's own name
and the core's one-line summary, then names the item and its id on an open-session card (a
locked card shows the id in place of the decrypted name for a card naming an existing item
or folder, its summary naming the id; a create or folder-create card draws the
caller-supplied name, a folder-update card the folder id and the new name, and a search card
its query, since none of those needs decrypted metadata), the field or field list the
call reads or changes, where a reveal's plaintext will land, the diff with every secret value
masked, and the attachment's name and size when the call moves one. The draft carries no
secret value at all, so nothing the card draws can reveal one; a read answers with the path of
a private temp file, and the value reaches that file only after an approval. One card covers
one item read: `vault__get`'s `fields` list brings the password, the computed TOTP code and
the notes under a single approval, each answered as its own path. A card parked while the
session is locked carries only what can be known without the keys - for an existing item or
folder the id in place of the decrypted name, the field or the masked diff, the reveal's
destination, an attachment read's id and destination, an attachment put's local file name and
size, and a fill's tab origin (create and folder-create carry the caller-supplied name,
folder-update the folder id and new name, and search the query) - and draws no decrypted
name. The item's name is decrypted after the unlock: it reaches the audit JSONL
line in `item_name` (the line's fields are `at`, `caller`, `tool`, `item_id`, `item_name`,
`field`, `decision` and `result`, with `query` added on a search line, so a non-search line
keeps exactly those eight base keys; `decision` is `approve`, `cached`, `decline` or
`send_back` and `result` is `ok` (`ok: remembered <origin>` when an unlocked
fill appended the origin to the item's URIs), `not run` or a failure string, so
the line records the decrypted name, never a summary) and
the operation's own result where the tool returns an item name (for example `vault__get`,
`vault__update`, `vault__trash`, `vault__restore`, `vault__search`, `vault__folder_list` and
`vault__folder_delete` carry names; `vault__fill` returns `{filled, field}` (a
locked fill never remembers; the `{filled, field, remembered_origin}` shape
belongs to the unlocked login mismatch fill),
`vault__attachment_get` `{path, size, sha256}` and `vault__attachment_put` the attachment
file's own name only, so none of those three carries the item name); a batch result row's
`summary` carries the refilled summary. A read's vault-side
attachment name and size appear only when the session was already open as the call parked.
A cached repeat read draws no card: the same seat repeating an identical read while the vault
session stays unlocked reuses its approval, runs live, and the conversation's tool row carries
the result with no dock card, ask frame or pending bump (the seat's `pending_request_seq`
counter rises for every parked ask; a cached read adds no pending entry
and does not move it). Identity is per key: search by normalized query (trimmed and
lowercased), effective limit (default 20, clamped 1 to 100) and
`detail`; folder list one per seat; get metadata and each field separately; fill by item,
field and a tab origin among the item's URI origins (a mismatch fill is never cached);
attachment_get by item, attachment and destination (the
caller's spelling together with the resolved destination path the card draws, which shows
the resolved path with ` (given as <spelling>)` when the spelling differs: two spellings of
the same path are distinct keys, and a changed resolved path re-approves). Approving a
`vault__get` with `fields` records the metadata approval as well as each
requested field, so a metadata-only read afterwards is cardless. A partly cached single
`vault__get` cards only the uncached fields, and its summary and field list name only those,
while the result and the audit `field` still carry every requested field; a `vault__get` row
in a batch keeps its full requested field list on the card, since approval covers every field
of the row. A cached read whose approval becomes invalid while it is running - the vault
locks, the seat is cleared, or a write clears the item or search - aborts without typing,
writing or returning decrypted content, audited `cached` with a `failed:` result.

**The card's two doors are distinct.** The card's password form asks for the Vaultwarden
master password (with its optional 2FA code). The platform's biometric gate is the client's
own authenticator that releases the wrapping key - the desktop's macOS Touch ID, Android's
platform biometric gate, or the web client's passkey/platform gate - and where the platform
offers one, that authenticator's own user-presence fallback is the device password (the Mac
login password on macOS), never the Vaultwarden master password. Android's strong-biometric
gate and the web passkey gate have no device-password fallback and offer the password form
when their gesture is unavailable. The gate's
enrolment, the release of the wrapping key and its wire are described on the
[socket page](../../socket.md).

**Approving a locked card unlocks the shared session and runs the operation in one step.**
The answer carries the unlock material - the master password and its optional 2FA code, or
the refresh token and user key a device gesture released - and the blocked call waits for that
one answer; when the unlock succeeds the operation runs directly, with no second card. The
locked card carries only key-free facts (for an existing item or folder the id in place of
the decrypted name; a create or folder-create name, a folder-update id and new name, and a
search query; the field, masked diff, destination, attachment local name and size, and a
fill's tab origin), and the item's name is decrypted
after the unlock for the audit line (its JSONL fields are `at`, `caller`, `tool`, `item_id`,
`item_name`, `field`, `decision` and `result`, with `query` added on a search line, so a
non-search line keeps exactly those eight base keys; `decision` is `approve`, `cached`,
`decline` or `send_back` and `result` is `ok` (`ok: remembered <origin>` when an
unlocked fill appended the origin to the item's URIs), `not run` or a failure
string, so the decrypted name reaches the audit line, never a summary) and the
operation's own result where
the tool returns an item name (for
example `vault__get`, `vault__update`, `vault__trash`, `vault__restore`, `vault__search`,
`vault__folder_list` and `vault__folder_delete` carry names; `vault__fill` returns
`{filled, field}` (a locked fill never remembers; the `{filled, field,
remembered_origin}` shape belongs to the unlocked login mismatch fill),
`vault__attachment_get` `{path, size, sha256}` and `vault__attachment_put` the
attachment file's own name only, so none of those three carries the item name); a batch
result row's `summary` carries the refilled summary (a
fill row's summary then also carries the item's URI origins as `(the item's URI is X)` for one
distinct origin or `(the item's URIs are X, Y)` for several). An unlocked
fill on an origin outside the item's URI origins parks its card with the
mismatch called out: the summary reads `type <field> for <item> into <tab> -
origin mismatch: the item's URI is X; approving also adds <tab> to the item's
URIs` (`the item's URIs are X, Y` for several, `the item has no URI` for
none; a non-login item, which cannot store a URI, omits the approving
clause), where `<item>` is the item's quoted name or `item <id>`, `<field>`
is the field name, `<tab>` is the tab's origin, and X and Y are the item's
distinct URI origins (scheme, host and port), and approving types the value
and appends the tab origin to a login item's URI list so a later fill on
that origin is a matched fill (the primary URI stays; a login with no URI at
all gains the origin as its primary), answering `{filled: true, field,
remembered_origin}` (that origin string; an origin already listed skips the
write and still answers it, and a non-login item (a card or note, or a login
that stopped being one before the run) adds no URI and answers `{filled,
field}`); a matched fill's card carries the ordinary summary
`type <field> for <item> into <tab> (the item's URI is X)` (`the item's URIs
are X, Y` for several) and returns `{filled, field}`, and a mismatch fill is
never cached and seeds no cached approval. The remember write runs before
the typing: a failed key check before the write or a failed write returns
the write error (`the operation did not run: ...`, or `the server answered
but the reply could not be read; check before retrying: ...` when the
write's success reply could not be read) and types nothing; a typing failure
after the write returns an error naming the origin added and the typing
failure (`was added to the item's URIs`, or `was already among the item's
URIs` when the origin was already listed and the write was skipped); the
value typed is read from the item as the remember step left it, and when
that read fails the call types nothing and returns `the origin <tab> was
added to the item's URIs, but the value could not be read: ...` if the write
added it, or the plain read error otherwise (a decrypt failure there locks
the session). vault__update rewrites the primary URI and the URI-list entry
that held it, so a remembered origin that became the item's primary is
replaced by `vault__update patch.uri`; an origin appended beside an existing
primary is removed in the Vaultwarden web interface. A carded fill whose tab
moved away from the origin the card named refuses without typing and
remembers nothing: `the tab's origin changed; nothing was typed` on a
mismatch card or when the tab moved to another of the item's origins, while
a matched or locked card's move to an origin outside the item's URIs keeps
the mismatch answer (`the tab is on X but the item's URI is Y; nothing was
typed`, or the no-URI refusal). A locked session defers the check until
unlock and runs it before typing: a mismatch refuses with `the tab is on X
but the item's URI is Y; nothing was typed` when the item has one distinct
origin, or `the tab is on X but the item's URIs are Y, Z; nothing was typed`
when it has several (origins are deduplicated, so URIs naming the same
origin count once); an item with no URI whose key the session holds refuses
with `the item has no URI, so there is nothing to check the tab against`; it
types nothing, appends nothing, leaves the session unlocked and draws no
retry card; a later vault__fill call on an origin outside the item's URIs
parks the mismatch card (or the no-URI card for an item with no URI). An
unlocked fill on an item whose organization key the session does not hold
refuses before any card: with a URI it answers `the item's URI could not be
read, so there is nothing to check the tab against`, and with no URI it
answers with the vault's missing-key error; a URI that fails to decrypt (a
corrupt value or a rotated key) refuses before any card with the crypto
error and locks the session. On a locked session the key-free card parks
first and the item fails at run after unlock with the vault's missing-key
error when the item's organization key is missing (with or without a URI),
or with the crypto error and locks the session when a URI fails to decrypt,
typing and remembering nothing. Where the
device holds a biometric enrolment the locked card leads with the gesture - `Unlock and
approve with this device`, or `Unlock and approve with the device password` where the gate's
fallback is the password - with `use the Vaultwarden password` one link beneath it; the
helper line under the unlock block reads `Unlocking approves and runs this call.` and Enter
runs the gesture, its hint reading `Enter unlocks and approves with this device` (or `the
device password` on that fallback). **A locally refused platform gesture never settles the
call**: the platform authenticator's cancellation or unavailability sends nothing, the card
stands, says the platform's own reason inside the unlock block, under the control and its
link and before the helper line, and the password it offers is still
one click away. On a card that draws no unlock block a refusal or failed send draws its
alert above the card's verbs. A released-material refusal by the server is a different stage: the answer
crossed, so the spent card settles approved and a retry card re-parks with `the device
unlock was refused; enter the master password to retry`. **A lock frame turns a waiting card
into the unlock card**: where the device
holds an enrolment it offers the gesture again with the Vaultwarden password one link beneath,
and otherwise it asks for the password. The frame is the only announcement the idle lock
makes: a quiet session with no read in between has no frame yet, so a quiet session's first
approve on a card parked on an open session can still arrive with the session already locked;
an approval carrying no material then re-parks the failure card naming the lock (`the vault
locked while the card waited; unlock it again to retry`), whose retry unlock runs the
operation. A card parked locked answered with no material still answers with the `Locked`
error (`the vault session is locked; the next call asks for the master password`) and
parks nothing. A card the frame
reaches draws the unlock fields too; an approval carrying unlock material opens the session
in place and runs the operation, while an approval carrying none on a card parked unlocked
re-parks the failure card below, because the card's approval of the operation already landed;
on a card parked locked, an approval carrying none answers with the same `Locked` error and
runs nothing. Without
an enrolment, or where the platform has no gate, the card is the password one: a masked
master-password field and an optional 2FA code, with `Approve` unavailable until the password
is entered, because the approval is what performs the unlock. Its verbs are `Approve`, `Send
back with a note` and `Decline` - the gesture taking the Approve's place where it leads - and
the send-back opens the shared send-back row a held post's does: its field with the mic beside
it, the take's card in the field's place while a take runs, and the take's words landing back
in the note. **The card stands until the
core's own read takes it.** A press does not stand the vault card down: it stays, says the
answer is on its way, and only the seat's pending read dropping the ask takes it away, so a
press whose frame never crossed leaves the parked call on screen. A refusal, or a press that
could not send, says why on the card and the verbs answer again.

**A refused unlock that a retype fixes re-parks the call as a failure card.** Only the
`LoginRefused` (a wrong master password, or a 2FA code the server would not take), the
`ReleaseRefused` (a refused device unlock), and the `Locked` (the lock overtaking the
unlock's own network work) refusals settle the spent card as approved, record the failure
class in the audit, and park the call again under a fresh id:
its line names the failure (`the master password was refused; type it again to retry`, `the
device unlock was refused; enter the master password to retry`, or `the vault locked while
the card waited; unlock it again to retry`), and that refusal sentence becomes the card's
headline `summary`; it asks for the unlock again - the password
field, or the device gesture where the card leads with it - so the retry happens where the
person is. Any other unlock failure (prelogin, sync, key or transport) ends the call with
the tool row's error and parks no retry card. The retry card re-parks from the draft as it was
parked, never from the refilled draft, so it carries no name or summary the unlock refilled;
a card parked on an open session keeps the item name it already showed (its old summary is
replaced by the refusal sentence), and only
a card parked while locked stays key-free. Its unlock runs the already-approved operation
with no further approval card. A second relock after that retry fails the call with the
`Locked` error (`the vault session is locked; the next call asks for the master password`)
rather than looping; the refusal class `Locked` is distinct from that terminal `Locked`
error. A single `vault__get` whose requested fields had none already approved and whose
reveal root a lock cleared while the card waited is not re-prepared: the write fails with
`the vault locked while the card waited; nothing was written`; batch reveal slots are
re-prepared and confirmed. A partly cached reveal card is the exception: when it was parked
while unlocked and the session locked while it waited (whether it is still locked or an
unlock opened it again in the meantime), or a write to the item or a changed revision or
deleted state invalidated its cached fields while it waited, the gate discards the answer,
including any unlock material it carried, without running, re-parks a fresh full-field card
against a fresh reveal destination, and only that card's approval runs the operation and
caches all fields; the discard appends its own audit line (`approve` with a `failed:` result
saying it re-parks a full reveal card) beside the fresh card's line. A cardless cached reveal
cannot cross a lock because the lock clears the cache. A cached read whose approval becomes
invalid while it is running (the vault locks, the seat is cleared, or a write clears the item
or search) aborts without typing, writing or returning decrypted content, audited `cached`
with a `failed:` result. A `[vault]` reload during or after the unlock fails the call with `the
vault configuration changed while the call was parked; nothing ran` (the `SESSION_CHANGED`
error) and runs nothing; a card id is spent as its answer lands, so a late or duplicate
answer is refused. A
decline or a send-back runs nothing. A failed write draws no failure card: the card is spent,
and the conversation's
tool row carries the refusal with the words that say what ran - nothing, when nothing of the
write was applied, or that a success reply could not be read and a retry must check first.

**A held vault batch is one card for an ordered list of actions.** A `vault__batch` call parks
one card whose head carries the needs-you tag, the title `Vault batch`, the action count and
the fold chevron, with the count line - `N vault actions, applied in order`, or `1 vault
action, applied in order` for one action - as its headline; the head's chevron folds the
whole card to one bar like every other ask. A batch whose every action is an already-cached
read by the same seat while the session stays unlocked draws no card, runs directly and
audits every row `cached`; any other batch parks a card listing every action. An
unlocked fill row whose tab origin is outside the item's URIs (or an item with
no URI) still parks the batch card, with that row's summary carrying the origin
mismatch callout and, for a login item, `; approving also adds <tab> to the
item's URIs`; approving runs the fill and appends the tab origin to the item's
URIs like the single tool (the row's result adds `remembered_origin`, whether
the fill wrote the origin or found it already listed; a non-login item adds no
URI and answers `{filled, field}`), and a mismatch fill is never cached.
Approving it
runs the actions in order, caches each read action that ran and succeeded under the lock
generation captured at its prepare (a card whose wait crossed a lock runs its reads but
seeds nothing) and never a write, and audits every row `approve`; a decline or send-back
runs nothing and audits every row `decline` or `send_back` with result `not run`. The body
is a bordered, read-only list of numbered rows in the agent's order, each row carrying a
human verb chip for the action's tool (`search`, `read`, `update`, `trash`, `upload`, `save
file`, `new folder`, `rename folder`, `delete folder`, `list folders`, `create`, `fill`,
`restore`; the destructive chips `trash` and `delete folder` draw in the failure tone; a
tool not in the list draws its name with the `vault__` prefix dropped and underscores read
as spaces, and an empty tool name draws no chip), the core's one-line summary and the same
detail lines a single card draws - item and id on an open-session card (a locked card's row
shows the id in place
of the decrypted name for an existing item or folder, its summary naming the id; create and
folder-create rows draw the caller-supplied name, folder-update the folder id and new name,
and a search row its query, with field, destination, masked diff and fill origin still
drawn), field, destination,
the masked diff and the attachment. The list is
capped at about two rows and scrolls inside the card so the count, the rule line and the verbs
stay on screen; it is a tab stop, so the arrow keys, PageUp, PageDown, Home, End and Space
scroll it from the keyboard, and a touch scrolls it on a phone. The line under the list
states the order and the partial-failure rule before the person approves: every item is
attempted in this order after approval, and if one fails the rest still run and the result
names each item applied or failed. The verbs are `Approve all N` (or `Approve` when the batch
holds one action), `Send back with a note` and `Decline`; one decision covers every row, so
there is no per-row tick box, and a send-back carries one note for the whole batch. A locked
batch card draws key-free rows (for an existing item or folder the row shows the id in place
of the decrypted name, each row's summary naming its item id; a create or folder-create row
draws the caller-supplied name, folder-update the folder id and new name, and a search row
its query; a fill row still names the tab's origin, and field, destination and masked diff
still draw) and the unlock fields or the device gesture; the helper line under
the unlock block reads `Unlocking approves and runs every action, in this order.` and, where
the device gesture leads, that button takes the Approve verb's place and reads `Unlock and
approve with this device` (`Unlock and approve with the device password` on the password
fallback), with the Enter hint `Enter unlocks and approves with this device`. On the password
form its verb keeps the batch's approve label (`Approve all N`, or `Approve` for one action),
unavailable until the password is entered, because approving unlocks the shared session and
runs every action in this order. That one-step rule holds after either unlock door - the
password form or the device gesture - with no second batch card, except a destination
confirmation when a reveal destination moved. The trigger is any lock or cleared reveal root
that makes the vault ask gate re-prepare a batch `get`'s stale reveal directory (including a
lock during or after the post-unlock refill), not only a lock during the batch card's wait.
When that
happens, the vault ask gate parks a second `vault_batch_ask_pending` card under a fresh `id` whose
headline `summary` is
`the reveal destination moved; approving runs the batch at the new destination`; the blocked
call waits for `respond_vault_ask { key, id, answer }` addressed to
that new `id` (not the original batch id). Its rows carry the refreshed destinations, names
and summaries; the card parks on an unlocked session. Nothing has run before this card:
the `get` runs only after the confirmation is approved, and when no destination changed
there is no second card. A decline or send-back at the confirmation card runs nothing (the
whole batch is audited `not run`). A retry card from it re-parks from the as-parked rows with
the confirmed destinations, never the names or summaries the unlock refilled. A lock that
leaves the session locked before the confirmation card can park fails the batch with the
`Locked` error (`the vault session is locked; the next call asks for the master password`)
before any action runs and parks no confirmation card. A lock during the confirmation
card's wait that clears the root re-parks a failure card naming the lock (`the vault locked
while the card waited; unlock it again to retry`) when the confirmation's approval carries
no unlock material, and fails the batch with `the reveal destination moved again; nothing
ran` when the card's own unlock opens the session but the refreshed destination moved
again, the audit recording the same. After unlock the rows' decrypted
item names appear in the result rows' `summary` (which carries the refilled summary) and in
the audit JSONL lines' `item_name` fields (a fill row's summary also carries the item's URI
origins as `(the item's URI is X)` for one distinct origin or `(the item's URIs are X, Y)` for
several; an item with no URI fails with `the item has no URI, so there is nothing to check
the tab against`; actions with no decryptable item stay as they were), while the headline
stays the count line; a fill that fails at run - a
tab origin that does not match the item's distinct URI origins after unlock, a tab whose
origin moved to another of the item's origins than the card named (`the
tab's origin changed; nothing was typed`), or an item with no URI - fails only that item
while the rest still run and remembers nothing. A locally refused platform gesture
(cancelled or unavailable) sends nothing and leaves the batch card standing with the reason
inside the unlock block, under the control and its link and before the helper line, and the
password one link away; on a card that draws no unlock block a refusal or failed send
draws its alert above the verbs (an empty batch keeps the standalone line); only a
released-material refusal the server answers settles the spent card. As on a
single call, a refused unlock that a retype fixes settles the spent card as
approved, records the failure class in the audit, and re-parks the batch card as a failure
card whose headline summary is the refusal sentence (`the master password was refused; type it again
to retry`, `the vault locked while the card waited; unlock it again to retry` (the refusal
class `Locked`, the lock overtaking the unlock's own network work), or `the device
unlock was refused; enter the master password to retry`), with the unlock asked again where
the person is; the retry card re-parks from the rows as they were parked, never from the
refilled rows, so it carries no name or summary the unlock refilled; a card parked on an open
session keeps its rows' item names and summaries, while its headline summary becomes the
refusal sentence, and only a card parked while locked is key-free. Its retry
unlock runs the batch with no further approval card. Any other unlock failure (prelogin,
sync, key or transport) ends the batch with the tool row's error and parks no retry card.
If the session locks while the card waits, the card draws the
unlock fields: an approval carrying unlock material offered on the card itself (a typed
master password or the device gesture) opens the session in place and the already-approved
batch runs; a quiet session's first approve on a card parked on an open session can still
arrive with the session already locked; an approval carrying no unlock material then
re-parks the failure card naming the lock (`the vault locked while the card waited; unlock it
again to retry`), whose retry unlock runs the batch, and the same holds for a card drawn
unlocked that locked while it waited. A card parked locked answered with no unlock material
answers with the `Locked` error (`the vault session is locked; the next call asks for the
master password`) and runs nothing and parks no failure card. A second relock after that
retry fails the batch with the same `Locked` error. A `[vault]` reload during or after the
unlock fails the batch with `the vault configuration changed while the call was parked;
nothing ran` (the `SESSION_CHANGED` error) and runs nothing; a decline or a send-back runs
nothing, and a card id is spent as its answer lands,
so a late or duplicate answer is refused.
A batch whose action list cannot be read draws the alert `this batch carries no readable
actions` with Approve and Send back with a note unavailable; Decline and Escape still answer it
and run nothing, and the tab hints are not drawn. The same Svelte `Dock` component draws the
card on the desktop app (macOS), the Android app and the web client. The desktop (macOS
Touch ID) and Android platform-biometric gate lead with the gesture where the device is
enrolled; the web client uses its passkey/platform gate where available and enrolled, and
falls back to the password form otherwise (no device gesture where the platform has no
gate).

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
`transcribing` after the release. The take's card draws in every phase - a
dot while it records, a spinner while it transcribes, the clock, the level graph or section
bar, the counts and the way out - in the body's own row for the composer's draft, in the dock's
words row in place of its field, in the send-back row in place of its field for a send-back
take, in the hand-off note row in place of its field, and in the palette's search row in place
of its search input, the composer's body row then drawing its field. There is no second take
shape anywhere, no pill or badge on the live row. Push-to-talk is `forge.toml`'s own
binding (right or left Cmd, or off), in one of three modes: a clean
press-release under 300ms is a tap, and whether a tap keeps recording or
finishes is the mode's business. The panel opens from the mic: the three
axes - styling, structure, context - the model each dictation role runs,
read-only (naming its `forge.toml` key when set), and the input device. A
refused models read draws the server's refusal in the models block instead,
and with no connection the panel omits that block. The axes are per seat and
remembered on this machine, so a reload returns the reader's choice rather
than the config's value.

**The panel hangs off the input row, not the card above.** The live row changes height with
every turn, so a panel anchored to the card would move and re-cap as a turn starts and ends;
anchored to the row, the row grows under it and the panel stays put. Its models read is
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
box - the composer's draft, the dock's words row, the hand-off note row, the
send-back field or the palette's query - the same text is written to the
clipboard, overwriting what was there. In the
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
| Reading | `Reading the conversation...` while the seat's first page is still out or an empty tail window's older history is still to be read (a below-floor read from the transcript; [the session page](./session.md) defines the tail window, its floor and the read), with the sweep, no field; it ends when rows land, the read is refused, or the floor ends - an empty below-floor read (no rows) answers no cursor or repeats the cursor it was asked with. A repeated-cursor page that carries rows does not end the floor |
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
state: there is nothing to type into until the page lands or the read is
refused, so the line takes the box rather than sitting above a live field - a
row above the field grew the composer and shrank it again before the chat
appeared. It holds the same way while an empty tail window's older history is
still being read from the transcript through its floor cursor (a below-floor
read; [the session page](./session.md) defines the tail window, its floor and
the read). The column walks the window's cursor, and the line ends when rows
land, the read is refused, or the floor ends - an empty below-floor read (no
rows) answers no cursor or repeats the cursor it was asked with. A
repeated-cursor page that carries rows does not end the floor. A take in flight
or a parked ask takes the body ahead of it, because
both are the reader's own surface; while the read wait holds the box the
push-to-talk key begins nothing, since the field is not on screen to receive
the words. A row the column already
holds - a send carried across a reload, or one the shared hand-off deck sent - still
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
