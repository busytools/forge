# Vault

The page at `/vault` that draws the shared vault session, this client's own
enrolment and the clients the core holds with their purposes. It is drawn
from the home wire the route hands over - `vault` (`locked` and
`idle_minutes`) and `biometric` (the enrolment list, or the reason it could
not be read) - and from the client's own device gate read (`readDeviceGate`:
whether this platform can hold a key, which gesture answers it, and whether
this machine already minted an enrolment record). It asks for no read of its
own: `vault_lock_changed` and `biometric_enrolments_changed` dirty the home
subject, and the page follows the home wire as it moves. The drawing it is
held against is [web-vault.html](./web-vault.html), beside this page.

**A page of its own, not a settings surface.** The vault surface is a route
like the [models page](./models.md): the Dock's existing unlock block stays
as it is and gains no link, and the retired settings page is not revived.
Nothing here is a [host tool](../../architecture.md#the-host-native-tool-families)
either (one of forge's own tools, declared to the engine and answered by
the host): enrolling, the clients list and revoke stay in the client UI,
and the wire commands behind them are described on the
[socket page](../../socket.md).

**Enrolment is a person's press.** Nothing enrols on a lock frame or on a
start; pressing the enrol action while the vault is open is the only door
that writes a row. The client's rotation rewrite (`biometric_rewrite`,
which replaces an existing row's blob) is update-only, so a revoked device
cannot rewrite itself back into the list. A vault-purpose or whole-device
revoke does not rotate the session's refresh token, though, so a device
that already holds released material from before the revoke (the session's
current refresh token and the account's user key) can still unlock with it,
earn a grant and `biometric_enrol` its vault row back until that token next
rotates. Enrolled devices are trusted clients; the security model assumes a
single trusted user. An enrolled device unlocks with its gesture; a device
that never enrolled, or was revoked and holds no usable released material,
falls back to the Vaultwarden master password and its optional 2FA code.

**The person-present unlock.** Enrolment material - the shared session's
current refresh token and the account's user key (the account's symmetric
key that unlocks its vault data) - is handed only to a
connection that holds a person-present grant: the connection-scoped grant a
connection earns by proving a person is present, either the master password
verified at the vault server or the material a platform authenticator
released from this device's sealed blob (the wrapped blob), which proves the
unlock by matching the session's held refresh token and user key when the
session is already unlocked, or by redeeming the released refresh token at
the vault server and unlocking with the released user key when it is locked
(the vault server does not verify the user key). A connection *claims* an
enrolment by sending `vault_enrolment_claim` with the device id and purpose
it sealed, and *releases* the enrolment by reading its sealed blob with
`biometric_release`. The grant belongs to the connection. A successful
vault-purpose enrolment consumes it; an enrolment or revoke for another
purpose is ungated and neither needs nor spends a grant. Every grant is
bound to the session instance its unlock proved, the session lock generation
it proved there and a workspace epoch (a counter bumped whenever every grant
is cleared): every lock of the session - a manual lock, the idle timeout, a
token-refresh or key-decryption failure - invalidates earlier grants through
its generation, and an unlock proof in flight across a clear is refused. An
explicit lock, a config reload that rebuilds the `[vault]` session, a
revoke that removes a vault purpose of an enrolment this connection claimed,
released or enrolled, and a connection close also clear grants, while an
unrelated config reload that reuses the session does not. An
unlocked press from a connection that has not proved the unlock receives no
material and opens the enrol form asking for the master password. A
vault-purpose revoke or a whole-device revoke (purpose omitted) without the
grant is refused by the core with `the vault must be unlocked on this
connection first: lock and unlock it here with the master password or an
enrolled device's gesture, then revoke`; a revoke of another purpose is
ungated and neither needs nor spends a grant. The refusal's lock-first
wording is advice for this page,
since a `vault_unlock` with the master password on an already-unlocked
session also verifies and grants, so a client calling `vault_unlock` need
not lock first. While a revoke waits, the core's refusal arrives on
the wire as a `{kind: 'error', what: 'dispatch', seat: null}` frame and is
drawn in the bad tone under the clients card with its reason in every list
state; a dispatch error carrying a numeric `dispatch_id` (a prompt refusal)
is ignored by the pending-revoke listener; a dispatch
that throws or rejects - such as `the socket is not open` - is reported to
the console (`the revoke was not sent`) and drawn as a bad-tone line under
the clients card carrying the dispatch error's reason.

The page root is `<main class="wrap vault-page">` on every branch.

## What it draws

| Region | Shows | Read from |
|---|---|---|
| Header | the brand mark and `forge`, the page's name `vault` over the subtitle `the shared session and the clients enrolled against it` (the short `this client · clients` under 760), and the way back to the home (`← home`) | `ClientSettings.mark` from the greeting; the route |
| Session row | the shared session's state as a word and a disc: `unlocked` (`ok`) or `locked` (`warn`), the idle bound `locks after N minutes without use` or `no idle lock`, the locked line `the next vault call asks for a device gesture or the Vaultwarden password`, and a `lock` press while unlocked | `vault` |
| This-client row | this client's own gate and enrolment state - its word, its lines and its one action - and the inline form it opens | `biometric`; `readDeviceGate()`; the stored enrolment id |
| Clients block | the heading `clients` with the count and the tail `every device the core holds; revoke drops one purpose's blob`, then the clients card, the empty box or the read-failure line | `biometric`; the stored enrolment id |
| Inline forms | the enrol form and the unlock form, expanded inside the this-client row card under a hairline | the row's action; the gate read |

**The session row.** `unlocked` draws the ok disc and the idle bound; `lock`
dispatches `vault_lock` and moves the home wire through `vault_lock_changed`.
A `lock` press whose dispatch throws or rejects is caught, reported to the
console (`the vault lock was not sent`) and drawn as a bad-tone line under
the session row carrying the dispatch error's reason; it never throws out of
the click handler, and the refusal clears when the home wire's vault lock
state changes. `locked` draws the
warn disc, the next-call sentence
`the next vault call asks for a device gesture or the Vaultwarden password`
and no lock press. A bound reads `locks after 15 minutes without use`
(singular `1 minute`), and an absent bound reads `no idle lock`.

**This client's row and every state it can draw.**

| State | Word and lines | Action |
|---|---|---|
| Reading | `checking this client` before the local gate read resolves | none |
| Not enrolled | `not enrolled`, `no key for the vault is held on this device yet` | `enrol this client` |
| Enrolled | `enrolled`, `the gesture unlocks the vault here`, and the device name - the matching clients row's `device` when the list carries one, else `platform().biometricDeviceName(id)` | `unlock` only while the session is locked |
| Server row gone | `enrolled here`, `the server has no row - enrol again`, drawn only when the enrolment list read succeeded and no row carries this client's id with the `vault` purpose | `enrol again` |
| Unavailable | `unavailable`, `cannot use this device's gesture: <reason>` | `unlock` only while locked; its unlock form has no gesture button |
| Enrolling | `enrolling`, `enrolling this client` | the action is disabled in flight |
| Failed | `not enrolled`, the bad-tone line `the enrolment did not land: <reason>` | `enrol again` |
| Failed, no refresh token | `not enrolled`, the bad-tone line `the enrolment did not land: the unlocked vault session holds no refresh token to enrol this client with` (a form submit that unlocked this connection and got no material while the wire still reads unlocked) | `enrol again` |
| Focus refusal | an already-enrolled client keeps `enrolled` (or `enrolled here`) and a `role="status"` note beside the row carries the platform's own sentence, such as `the page was not focused when the passkey prompt opened; click again with this page focused`; a first press from `not enrolled` lands in the `failed` state with `the enrolment did not land: <reason>` | retry the press; `enrol again` after a first-press refusal |

An enrolment list that could not be read never claims the server row is
gone: an enrolled client's row stays the plain `enrolled` state with its
gesture line and device name.

**Pressing the row's action.** While the vault is unlocked, `enrol this
client` or `enrol again` runs the enrol flow at once, with no form: the
client mints a wrapping key, stores it behind the platform gate, reads the
vault material with `vault_enrolment_material`, seals the material under the
key and sends `biometric_enrol`; on success the row moves to `enrolled`, the
minted id is kept on this machine, the connection claims it, and the
vault-purpose enrolment consumes the connection's unlock grant. While the
vault is locked,
the same action opens the enrol form inside the row card, whose submit
unlocks the session through `vault_unlock` (proving the person-present
unlock) and then runs the same flow. An unlocked press that answers no
enrolment material - a connection that has not proved the unlock - opens
the enrol form asking for the master password with the refusal `this
connection has not unlocked the vault: enter the master password to enrol
this client` when the wire still reads unlocked, or `the vault locked again;
unlock it to enrol` when it locked again in the meantime.
The outcomes the row draws: a core that answers no enrolment material opens
the enrol form with `this connection has not unlocked the vault: enter the
master password to enrol this client` when the wire still reads unlocked,
or `the vault locked again; unlock it to enrol` when the wire says the
session locked again in the meantime (keeping a form already open); a form
submit that has just unlocked this connection and then gets no material
moves the row to `failed` with `the enrolment did not land: the unlocked
vault session holds no refresh token to enrol this client with` and closes
the form when the wire still reads unlocked, so a
session that holds no refresh token does not loop, and otherwise keeps the
form with `the vault locked again; unlock it to enrol` rather than the
no-refresh-token failed row; a focus refusal keeps an
already-enrolled client's `enrolled` (or `enrolled here`) state and draws
its note, while a first press from `not enrolled` moves the row to `failed`
with `the enrolment did not land: <reason>`; any other failure moves the row
to `failed` with the reason (including an ungranted `biometric_enrol`
refusal, whose core sentence becomes the reason); a device that cannot hold
a key moves it to `unavailable` with the reason.

**The enrol form.** It opens inside the this-client row card when the vault
is locked and the action is `enrol this client` or `enrol again`, or when an
unlocked press gets no material; the locked opening carries no refusal, and
the unlocked one carries `the vault locked again; unlock it to enrol` when
the session locked again before the answer and `this connection has not
unlocked the vault: enter the master password to enrol this client`
otherwise. Its
title is `unlock to enrol this client` and its body is `Enrolling binds a
key to this device, and the vault must be open to read its material. Enter
the Vaultwarden master password; add the 2FA code when your account asks for
one.` Its two labelled fields are `master password` (a password input,
placeholder `master password`) and `2FA code (optional)` (placeholder `6
digits`, numeric input mode); its actions are the primary `Unlock and enrol`
and the link `cancel`. The submit verifies the master password at the vault
server (proving the connection's person-present unlock and granting the
enrolment material) and then enrols. A refused unlock draws its reason in
the bad tone under the form and leaves the form open; while the press runs
the submit reads `unlocking...` and is disabled.

**The unlock form.** It opens from the `unlock` action inside the
this-client row card. With an answering gate, its title is `unlock the
vault`, its body is `The vault is locked. Release it with this device, or
enter the Vaultwarden password.`, its gesture button is `Unlock with this
device` (`Unlock with the device password` when the gate is available but
its gesture is the device password rather than a biometric one), and the
link `use the Vaultwarden password` reveals the same two labelled fields
with the primary `Unlock` action and `cancel`. The gesture press calls
`releaseVaultMaterial` (`biometric_release` through the gate, then opening
the sealed bytes) and sends `vault_unlock { released }`; a release that
finds nothing enrolled draws `this device has nothing enrolled; use the
password`, and a refused unlock draws its reason. The password submit sends
`vault_unlock { password, two_factor }`. On `unlocked` the form closes. With
the gate `unavailable`, the form draws no gesture button, opens directly on
the password fields with the body `This device has no gesture to offer, so
enter the Vaultwarden password.`, and submits through the same `Unlock`
action. While a press runs, each control shows its own in-flight label: the
submit reads `unlocking...` while its own unlock or enrol press runs, and the
gesture button reads `waiting for this device...` (`waiting for the device
password...` on the fallback) during its gesture press. The other control is
disabled and keeps its resting label, and with an answering gate and the
password fields not yet revealed no submit is drawn at all.

**The two inline forms.** Both expand inside the this-client row card, full
width and capped at 640px on desktop, under a hairline. Each carries a
`cancel` link because an inline form has no backdrop to dismiss it, and
Enter submits the active form. Opening a form moves the keyboard to its
first control - the gesture button on an available unlock form, else the
master password field; revealing the password fields by the link moves focus
to the password field. Closing the form, or cancelling it, returns the
keyboard to the button that opened it. A refusal draws in the bad tone under
the form; a focus refusal draws as the status note beside the client row for
an already-enrolled client, and as the failed row's bad-tone line on a first
press.

**The field layout.** `.fields` is a flex row with `align-items: flex-end`,
so the columns share one baseline and a longer label cannot move its input.
Each `.field` is a flex column holding its label above its input, and labels
stay on one line (`white-space: nowrap`); the master-password column flexes
and the 2FA column is `flex: 0 0 200px`. Under 760px the fields stack full
width (`flex: 0 0 auto; width: 100%`) with 44px inputs, and the actions sit
under them.

**The clients block.** The heading `clients` carries its count - omitted
when the list read failed - and the tail `every device the core holds;
revoke drops one purpose's blob`. A failed list draws the bad-tone line `The
enrolment list could not be read: <reason>` in place of the card. An empty
list draws the dashed box: the ring lock mark, `No client has enrolled`, and
`Enrol this client while the vault is unlocked; later starts can unlock the
vault with this device's gesture instead of the password.` Otherwise one
clients card holds a block per device: the device name, a `this client` chip
when its id is this client's stored id, and `enrolled {ago} ago`; each
purpose line carries the raw purpose string in a pill, the stamp `last used
{ago} ago` or `never used` when it has none, and a bordered `revoke` button
whose label is `revoke <purpose> on <device>`. Under the card the note reads
`A revoked device falls back to the Vaultwarden password on its next start
until someone enrols it again. The list is the core's runtime state, not a
forge.toml key.` The note describes a client whose row is gone: a release
attempt (`biometric_release`) answers `null`, the client drops its minted
enrolment id and the local gate record and falls back to the password;
before that attempt, when the enrolment list read succeeded, the this-client
row reads `the server has no row - enrol again`. It is not a guarantee that
revocation invalidates material already released, which stays usable until
the session's refresh token next rotates (see "Enrolment is a person's
press" above). Ages are recomputed on a 30-second clock, so a sitting page
re-ages its rows without a new wire and agrees with a fresh mount.

**Revoke.** Pressing `revoke` dispatches `biometric_revoke { enrolment,
purpose }` and holds a pending press until the wire answers: while it waits,
that purpose's button reads `revoking...` with `aria-busy="true"` and a busy
accessible name (`revoking <purpose> on <device>`), and every other revoke
press and the this-client row action are marked `aria-disabled` and ignore
presses - the pressed button is not `disabled`, so it keeps the keyboard.
While a revoke is pending and the clients list cannot draw the pressed row
(the read failed or the list is empty), a status line
(`revoking <purpose>...`, `role="status"`) names the pending revoke inside
the clients block, under the read-failure line or empty box, rather than as
the centered pending line. The wait ends on one of three
signals: the home wire's readable enrolment list no longer carries that
enrolment with that purpose (success, which folds the row away); a
`{kind: 'error', what: 'dispatch', seat: null}` frame (the core's refusal,
drawn in the bad tone with its reason); or a 15-second fallback that clears
the wait and draws `the revoke did not answer` in the bad tone. A dispatch
error carrying a numeric `dispatch_id` is a prompt refusal, not this
revoke's, and the pending-revoke listener ignores it. The revoke refusal
alert draws in the clients section in every list state - failed, empty or
readable. When the pushed revoke is this client's own `vault` purpose - the
enrolment id is the stored id and the purpose is `vault`, read before the
dispatch - the page runs the local cleanup once a readable wire list no
longer carries that enrolment with that purpose and never on a throw or
refusal: it forgets the stored material and rotated token it held
(`forgetVaultMaterial`, `forgetVaultRotation`), forgets the minted
enrolment id and the local gate record (`forgetVaultDevice`), sets `myId` to
null and re-reads the device gate, so the this-client row moves to `not
enrolled` with `enrol this client`; the clients row is removed by the wire's
own update (a row that stays because the device has other purposes loses
its `this client` chip because the stored id is gone). A 15-second fallback
leaves that cleanup owed for an own-device revoke, and it runs when a later
readable list drops the row - never while the row is present, and never on
a throw or refusal. Each accepted revoke press creates a press record (a
press ignored while a revoke waits or an enrol, gesture or unlock request
is in flight creates none), and
`revokePress` tracks that record and the pressed control for the focus
handoff. A refusal that matches the pending wait or an owed cleanup, or a
throw for the press's request, clears that press's tracking. A
successful wire fold of the waiting press, or of its owed cleanup, clears
the record too; for an own-device press that runs the cleanup, the fold
also clears any standing owed own-device record so the cleanup runs once
(rather than the owed record's own fold running it a second time), while a
row-dropping fold after a non-own timeout clears the record only through
the focus handoff. A new press replaces `revokePress` - only one press is
pending at a time, and a timed-out press may be followed by a new press.
The 15-second fallback clears the pending wait and not the press record:
an own-device press keeps the record past the fallback through its owed
cleanup only until a refusal, a new press, or a throw for that press
clears it - a refusal arriving then clears the owed record so a later
fold runs no cleanup, while a throw for that press clears only its
tracking and leaves the owed cleanup standing for the later fold. A
rejection after the fallback is defensive-only: the shipped socket resolves or
throws a revoke dispatch synchronously, so that branch serves only a
non-shipped `Connection`, and it suppresses the later fold's focus
handoff because the press's tracking is already gone. A seatless
refusal frame arriving after a non-own timeout matches no pending wait
and leaves the non-own tracking standing; when an owed own-device
cleanup stands, it clears that owed record instead. A non-own press that timed out keeps its record until
the focus handoff consumes it, a new press replaces it, or a throw for
that press clears it; its row leaving with the keyboard elsewhere leaves
the record standing. While the press
record still tracks the press, if the keyboard sat on the pressed revoke
button as its row left - the readable list dropping that enrolment purpose
(including an owed cleanup's post-timeout fold or a timed-out non-own
press's later row removal), or the list turning unreadable and unmounting
the clients card - focus moves to the `clients` heading (made focusable
with `tabindex="-1"`), or to the home link when the heading is gone.
Once a refusal or throw clears the press's tracking, no handoff runs.
Revoking
another device, or another purpose on this client, leaves the local record
alone. The revoke refusal clears when the home wire's enrolment list
changes.

A revoke press whose dispatch throws synchronously or rejects - a closed
socket's `the socket is not open` - is caught, reported to the console
(`the revoke was not sent`) and drawn as a bad-tone line under the clients
card carrying the dispatch error's reason; the minted id and gate record
are kept for a retry. A revoke the core refuses (for example without the
connection's person-present unlock grant, with the sentence above) arrives
as the `{kind: 'error', what: 'dispatch', seat: null}` frame while the
revoke waits and is drawn in the bad tone under the clients card; the
pending wait clears and no local cleanup runs.

## The states the page can be in

- **Loading**: `wire === null` draws `<p class="pending">Reading the
  vault...</p>` in the page root, with no header and no blocks.
- **No vault configured**: `vault === null` draws the header and `No [vault]
  is configured, so there is no session to enrol against.` in place of the
  blocks.
- **Ordinary**: the session row, the this-client row in its gate state, and
  the clients list.
- **Unreadable list**: the clients block draws `The enrolment list could
  not be read: <reason>` in the bad tone, the count is omitted, and no
  row-gone claim is made on the this-client row.
- **Empty list**: the dashed box with `No client has enrolled` and its
  sentence.
- **A form open**: the enrol or unlock form inside the this-client row card.
- **Revoke in flight**: the purpose's button reads `revoking...` with
  `aria-busy="true"` and a busy accessible name; every other revoke press
  and the this-client row action are `aria-disabled` and ignore presses;
  when the clients list cannot draw the pressed row (read failed or empty),
  a status line `revoking <purpose>...` names the pending revoke inside the
  clients block, under the read-failure line or empty box.
- **Refusals**: a refused unlock draws in the bad tone under its form; an
  enrolment failure is the row's bad-tone line; a web focus refusal on an
  already-enrolled client is a status note beside the row, and on a first
  press it is the failed row's bad-tone line; a lock or revoke press the
  handler sees fail draws its reason in the bad tone - under the session row
  for `lock`, under the clients card for `revoke`; a pending revoke the core
  refuses draws the refusal frame's reason under the clients card in every
  list state, and a revoke that never answers draws `the revoke did not
  answer` after 15 seconds (an own-device cleanup stays owed and runs when a
  later readable list drops the row). A dispatch error carrying a numeric
  `dispatch_id` (a prompt refusal) is ignored by the pending-revoke listener.

## The pieces it takes from the pages beside it

- The header - the brand lockup, the page root's padding and the shared
  `header.top.pagetop` title-and-back chrome - from the home and the pages
  beside it.
- The `hd4` heading with its mono tail from the models page, and the band
  card's ground as the row and clients card surfaces.
- The dashed empty box from the models page's own empty treatment.
- The flat dot discs from the band's state vocabulary.
- The one-line pending treatment for the reading and no-vault lines; the
  pending-revoke status line takes its colour and size and draws left-aligned
  inside the clients block, under the read-failure line or empty box.
- The page's rules are one `.vault-page` block in `client/src/assets/web.css`,
  scoped under the root and reading existing tokens only; the component adds
  the aria-disabled dimming for its action and revoke controls and the
  pending-status line's left-aligned placement rule.

## The two widths

The page is checked at **1600** and at **430**, against the drawing beside
it. At 760 the row cards put the role and the action on one line with the
facts beneath, the clients card and its meta stack, the header subtitle
switches to `this client · clients`, the `hd4` tails hide, and the form
fields stack full width at 44px; on desktop the fields share one baseline
side by side. Nothing overflows horizontally at either width.

## Touch

Every button, revoke press, form field, gesture button and the back link
takes the 44px target under `@media (pointer: coarse)`. No affordance lives
on hover alone: the revoke button is bordered at rest and only reddens on
hover. The inline forms are not overlays and push no history entry; the page
is its own route entry, the back link returns to the home, and backward
navigation returns to the page before it.
