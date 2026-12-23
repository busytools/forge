# The browser surface

The server's Chromium, as a full-window takeover: the shared hand-off bar at
the top, the page canvas between, and the docked ask deck at the bottom while
a hand-off is parked. A browser hand-off's **Open** and the slot's browser
badge both open it; the sessions drive their own tabs while it is closed, and
opening one shows the tab as they left it. **A hand-off opens by its page's
id, not its tab number**: a parked ask can outlive the host that minted the
number, and the successor's first tab takes number 1 again, so a page id is
what makes Open raise the page the session prepared. The drawing it is held
against is [web-browser.html](./web-browser.html), beside this page.

**The takeover wears the shared hand-off shell.** The bar, the deck and the
dock's card come from `client/src/handoff/` and are shared with the terminal
surface and the document viewer: the **bar** (`HandoffBar`) is the top row -
**back to chat**, the kind mark, the title, an optional subtitle and state word,
and the controls; the **deck** (`HandoffAsk`) is the bottom row while an ask is
parked - the agent's reason under the `ask` tag, an optional status line, the
note row with its mic, and the answer row (**Done**, **send feedback** once
the note has words, and **Not now**), a running take's card (a take is one
dictation pass) taking the note field's place; the **card** (`HandoffCard`) is the dock's ask card - the kind
mark, the needs-you tag, the title, the agent's reason, a fixed description of
what Open does beside that reason, its verbs, and a fold control in its head
that collapses the card to one bar. The browser takeover draws this shell
itself: the client page's `TakeoverBar` renders the shared bar and deck over
the picture, with the composer behind it.

**The browser is the server's.** The server ships its own CEF host - a signed
`Forge Browser.app` beside forge's machine-local state, not in the client's
bundle - and runs one windowless host process per org profile. **Each session
that has a tab gets its own vendored Playwright driver**, speaking MCP to the
server and CDP to that host's DevTools endpoint, scoped to that session's own
page target
(the page id a `browser_tabs` listing prints): **the patched Playwright
bundle it runs** - the driver stack `install.md`'s vendoring step patches with
`scripts/patch_browser_stack.mjs` - detaches every other target before it can
become a page, so a foreign window can never mute another session's calls.
**A profile comes from `forge.toml`**: the org's `browser_profile` (default
`default`) with the project's own override, so a session's calls drive
`<org>/<name>` and no client names or picks one. The host owns the profile's
tabs and encodes each tab's painted frame as a WebP still onto a local
socket; the server relays the newest one to every viewer of that tab. The
client carries no engine, no driver and no browser profile: it is a viewer.

**Every client is a viewer, and every client draws the same canvas.** The same
frames, the same bar, the same deck and the same Take control: the page paints
each frame on a canvas on the desktop, the phone and the web alike. **The
canvas keeps the picture's shape**: a wide page in a portrait phone is scaled
to fit with the takeover's own background above and below it, and taking
control lays the page out at the phone's shape, so the bands fall away. **A
finger drives the page the way a mouse does**: a tap is a press and its
release, and a one-finger swipe is a wheel. **The phone's keyboard follows the
page's focus, not the tap alone**: the host reports the page's focused node
and whether it is editable, and the keyboard rises while a text field holds
focus and drops when one does not - so a tap on a button, a link or empty
page raises nothing on its own. **A second tap on a field that
still holds focus is the way back after a dismiss**, because no focus change
is coming to raise it again; **a tap that lands elsewhere while a field
holds focus raises the keyboard for the beat the page's report takes to
arrive**, which is the only thing that can tell the field from the button.
Its named keys, inserted text and IME compositions cross as the same key and
text events every client sends. **The bar and the deck wrap on a finger's
screen**: the bar is wider than a portrait phone, so the page label
takes a line of its own and the controls take another, and **Done**, **send
feedback** and **Not now** stay reachable at 393 and 430 points.
**There is one transport on every client.** The desktop app, Android and the
web page all hold the socket in the page and drive the server's browser over
it: attach, list, detach, control, navigate, resize, input, audio and the tab
list are the socket's own messages and binary frames, and the canvas is the
picture. The thin Tauri host adds the OS-native surfaces the browser needs
through its own commands and events: the native file picker and save dialog,
and on macOS the local key monitor (`client/src-tauri/src/chords.rs`) that
forwards the takeover's chords as a `client://browser-chord` event while the
page field holds the keyboard. No client has a WebView engine or an in-process
node any more.

## What it draws

| Region | Shows | Read from |
|---|---|---|
| The hand-off's card | one shared hand-off card: the kind mark, `browser hand-off · tab N`, the reason, the description, **Open browser**, **Done** and **Not now**. While the takeover is live on the tab the hand-off named, or when the ask named no tab, its live line replaces the description and the actions: `the browser is open over the window`; a followed person window or another tab keeps the description and the actions. **When the takeover lowers, the note field's words go to the chat's draft and the card names them here once a take has landed in that field - any words typed in the same field go with them**; words typed with no landed take stay in the field and the card names none, since the composer is behind this card until the ask is answered | the `browser_hand_off` ask, and the page's own surface state |
| The takeover's bar | **back to chat**, the browser mark, the title - `the browser · <org>/<name>` while no ask rides, `browser hand-off · tab N` with a parked hand-off (the bare `browser hand-off` appears when the pending ask names no readable tab) - the **page it shows** as the subtitle: `tab N · title`, or `window N · title` when a popup followed the surface in, and `· title` alone while the bar's title already names that tab (a row with no title and no address keeps `tab N · owner`, or `window N · owner` for a person window; an untitled row with an address shows the address after the name); while the surface is opening - and whenever the surface has no list that carries the row, a failed or unread one included - the label is the bare `tab N` until the pushed list supplies its title; the page's **back** and **forward** arrows; **take control** / **release control** while the surface is live; **try again** while the surface is in its failed state; the `Cmd Opt Down` hint and `aria-keyshortcuts` while the page field holds the keyboard (a watcher sees neither), and the arrows' chord titles `(Cmd+[)`/`(Cmd+])` only where the shell answers that its key monitor installed. **No picker**: it never lists the profile's other pages | the page's surface state, and the parked hand-off |
| The docked ask deck | this seat's parked hand-off, docked at the bottom of the window: the reason row under the `ask` tag, the opening or refusal line, the note row and its mic, and the answer row - **Done**, **send feedback** once the note has words, and **Not now**. The deck draws for this seat's parked hand-off while this seat's browser surface is up; the title names the tab the ask parked on (`browser hand-off · tab N`, or the bare `browser hand-off` when the pending ask names no readable tab), while the page label names whatever page is in front, a followed window included. **Done and Not now are offered only while the browser surface is up on the tab the hand-off named, or on a person window that tab opened (live, or failed with its host gone), or on any live or failed surface when the pending ask names no readable tab**; **send feedback joins them once the note has words**, and the note row is drawn in every phase. The answer row is hidden while the surface cannot answer, while a take is running and while the mic-open line is up. **An answer crossing draws `sending...` in the deck's line and disables its answer buttons in place until it lands**; a refusal draws its sentence in that line and releases them. **A page raised for another seat is lowered when that seat is left**, and this seat's ask does not ride it | the `browser_hand_off` ask, and the page's own surface state |
| The note row | a text field (`an optional note for the agent`) and the dock's own **mic**, open whenever the ask is parked: the note is optional for **Done** and **Not now**, and **send feedback** is offered once it has words, the words going to the agent as a prompt and the hand-off ending as *feedback* - they spoke, so nothing is recorded as a decline. A take begun at the deck's mic, or by the push-to-talk key while the browser surface can answer, lands in this field, and a take already running ends on that same key. **The row holds those words in every phase the takeover stands** - opening, failed, or showing a window the surface followed in - and showing them is not answering, so only the answers wait for the browser surface. **Lowering the takeover hands them to the chat's draft**, and the hand-off's card says so; **an answer does not** - the words left for the agent, so the field clears and the draft gets nothing. **A take replaces the field with the dock's own card**, and the card takes the line: it grows to everything the mic leaves, so its graph is the row's meter rather than a pill in an empty row. **A slow open says so in a line above the row**: one brief enough to be the press itself draws no line, and a longer one says the microphone is opening. **An answer whose note the connection never took says so in that same line**, in the refusal tone - `Not sent - the connection is down.` - and the words stay in the field: the deck does not clear what did not leave, and the hand-off stays parked for the retry. The card draws from this page's own take, which exists only once the capture has opened, and the composer's own band is behind the picture | the page's own state, and the take it is opening; the prompt rides the socket |
| The surface | the viewed tab's page, filling the window between the bar and the deck: its top follows the bar's height and its bottom the deck's height (`0` when no deck is up), safe-area insets included; no window, no browser tab strip and no browser chrome | the server's relayed frames for that tab, drawn on the page's canvas on every client |
| The download refusal | on the web, the platform's refusal words when a download carried an error or was dropped before it was read, drawn over the picture until the next download or the takeover's close; on the desktop and Android a refusal is the native alert or dialog `client_save_download` raises (`NSAlert` on macOS, the dialog plugin on Android), and the page draws no line | the platform save's answer on the web, and the native command's dialog on the desktop and Android |
| The slot's badge | the strip pill for this seat, drawn even with no tab: the person's door, and only a door - the browser icon, a mark, a state word and a go word. States are **off** / **start** (the read landed and found no tab), **reading** / **show** while the tab list has not answered, **the browser could not be read** / **show** with the bad cross when the read was refused, **idle** / **show**, **in use** / **show**, **waiting for you** / **show** (a hand-off waits), **a dialog is waiting** / **show**, and an unknown state drawn as the server's own word / **show**. **There is no hide**: the takeover covers the row, and **back to chat** lowers it. The mark is an idle dot for off, reading, idle and an unknown word; an accent ring in use; a warn dot while it waits (held, or a dialog waiting); and the bad cross for a refused read; the hover names the profile and the connection once the first list answers, adding `closing in Nm` while the host is up (a zero deadline reads `closing now`) - before that it is `the server's browser`, and a refused read's hover carries the server's sentence - and the accessible name carries the state too - `show the browser, waiting for you`, or `start the browser` on a listing with no tab; a press on **start** begins the slot's tab, or reopens the remembered page while the listing still carries it. **No page count, no list**: another session's tab and the person's windows are not pages of the slot | the slot's own status, and the profile's connection |
| The states | `opening the browser…`, the server's sentence when it failed, the host's own death sentence - `the browser host exited (signal 9; pid 1234); the next call brings it back` - when a host dies under the surface (the cause is a signal or an exit code), and the page's own error page when a load fails | the page's surface state, and the server's failure frame |
| A refusal | the server's own words: `the tab or window N is not open`, a host or driver sentence when it stopped answering or exited, or - for a hand-off - `the page the hand-off named (X) is gone from profile ...` with the tabs open now, which its **try again** reaches too. **A take the deck's mic pressed and could not open says why in the deck's own line above the note row**: the composer's own notice row is behind the picture while the takeover is up | the attach's answer, the surface's failure frame, and the take's own line |

## The rules

**One host per org profile, and the host outlives the surface.** A profile's
browser is a server process of its own, started on its first real need - the
first seat spawned under the profile, a session call, a hand-off's Open, the
slot's badge. Closing the surface ends nothing: the sessions keep driving the same
tabs, and the next Open shows one as it stands. An idle close ends the host
and its tabs and keeps the profile's cache and logins; the next call starts a
fresh host. Every page call logs its seat, tool, profile, host pid, port and cache
root, so a call's browser is answerable after the fact.

**A profile is `forge.toml`'s, not a seat's.** Its key is `<org>/<name>`: the
org's `browser_profile` (default `default`), or the project's own override.
A session's calls drive that profile and land on its own tabs. **There is no
profile verb**: no client names, closes, deletes or creates one, and no client
offers a profile to choose from.

**One session gets one tab and one driver.** A tab carries the host's number,
and the registry keeps its owner, its title and URL. **The first page-driving
call creates the tab** - a page tool, or `browser_tabs new` - or adopts the
host's own boot tab; `browser_tabs list` and `browser_close` never create
one. That call starts a driver scoped to the tab's page target;
every later call drives that tab through that driver, unless a page's own
dialog holds it (see the rule below). **A session's tools see only its own
tab**: another session's calls never land on it, another session's page id is
not selectable or closable, and its `browser_tabs` listing names its own row
alone - and no client enumerates the profile's others: the slot's badge draws
its own tab alone, with no count and no list. A second tab
for the same session is refused by name; `browser_close` releases the tab
with its driver, and the next page call opens a fresh one. Three things close
a tab with its session: the sweep of dead seats, a `/new` or `/resume` on the
slot, and the host ending - except a tab a parked hand-off still holds.
Nothing outlives the host.

**A popup or any new target the host opens under a page is the person's
window, never a session's tab.** The host opens it, and the registry lists it
as a person row under the page that raised it. No driver keeps it - the
session's own driver detaches every foreign target at once, before any page
object exists - so nothing waits on its runtime: a cross-site popup cannot
mute the session that raised it or any other. **Only a window born while a
takeover is showing its opener follows in**: the bar's label names it (`window
N · title`), closing it hands the surface back to that tab, and an ask parked
on the opener is answered from the window too. **With no takeover up, nothing
lists or counts the window, and a takeover opened later does not follow one
that was already open**; a followed window is reachable from the badge as the
remembered page, and the hand-off's **Open** raises the ask's tab, never the
window. The person drives it like any page. **The tab tools can neither name nor drive it**: a page id that names a
window is refused as the person's, the listing never prints it, and the
session stays on its own tab, where it was all along. (The unsafe-code tool
is the explicit escape hatch: it runs in the session's own driver but can
open a browser-level CDP session, and is not part of this promise.) A popup
closing changes nothing about the session's
place. **A window ends with its owner seat**: the sweep of dead seats, a
`/new` or `/resume` on the slot, and the host ending close it; closing the
tab that opened it leaves the window open, its `opener` reading the page
still there - `null` when that tab was a session's own, and a closed
window's opener chain re-pointed at the ancestor still open.
**A dialog raised in a window has no agent door**: `browser_handle_dialog`
drives only the session's own tab, so a `confirm()` there is held and the
window waits until it ends with its owner seat or the host.

**A cross-origin popup's bridge is the host's.** A top-level page's first
sign-in open on another origin gets a working window back: the host starts
that address in a browser of its own, so the engine has no popup target to
share the opener's renderer with. `window.opener` in the popup is a matching
proxy and `postMessage` is relayed in both directions with each side's own
origin checked at delivery, so an OAuth flow's result reaches the app as a
JSON payload. A `noopener` or `noreferrer` open answers null and its window
has no opener unless the page sets the shim's `window.name` marker itself. A
second cross-site popup from the same page does not commit while the first is
live (#2869), a bridged refused open answers a live proxy and the refusal
arrives later as a `refused` event (#2898), and one page may hold sixteen
popups at once. **A subframe is never given the bridge of its own**: its
`window.open` answers null for every web address but the top frame's own
origin, and a cross-origin subframe answers null for every web address. A
same-origin subframe can still reach the top window's bridge, and the engine
reports that call as the top frame's, so it acts as the page does. A
same-origin popup keeps the engine's own popup path and its real, scriptable
`window.opener`. The hand-off ask stays parked on the page it named: a window
that followed it in answers it too, because its opener chain reaches that
page, and Done and Not now are offered on the window as well.

**A same-origin popup's own document is the one the host starts.** Its target
answers no page-domain command until it has a document, so the passkey veto -
the script every other page starts with - cannot be registered on it before that
first one, and a popup an attached client holds commits exactly one navigation,
so its address cannot be preceded by a blank. The host starts the address the
popup asked for as that first document; the veto patches that document's world
as soon as its context is reported, which is the out-of-band case a tab
another client creates directly at a URL is already in. A bridged cross-origin
popup does not need this: the host creates a browser of its own and starts the
address once the bridge role is in place.

**The browser offers no WebAuthn**: its pages expose no `PublicKeyCredential`,
so passkey and security-key sign-in stop working and a site that checks for the
API asks for a password instead.

**The old profile trees go once.** The first server that finds no marker
deletes the client's old in-process CEF caches - `browser/cef-profile` and
`browser/profiles/<name>/cef` under its bundle identifier - and the server's
own pre-org `shared/` and per-seat `profiles/<name>/cef` trees, then writes
`legacy-profiles-deleted` beside the root; a later boot does nothing. Org
profiles live one level deeper, at `profiles/<org>/<name>/cef`, and a stray
file under `profiles/` is not a profile.

**A hand-off names a tab.** `browser_hand_off` requires the page id of one of
the session's own tabs, as `browser_tabs` prints it, and **Open** raises that
tab. A page id no tab carries is refused with the tabs as they stand. The tab
is held while the ask is parked: the idle clock and the dead-seat sweep both
leave it alone, the slot's badge reads **waiting for you**, and the hand-off's
card names it. Any answer releases it - Done, Not now or feedback - and a session that
went while the tab was held takes it with it when the ask resolves: a
`/new` or `/resume` that replaced the occupant counts as gone, so the tab
closes at the answer and the successor keeps only its own.

**A page context that dies is rebuilt and answered in the client's words**,
never handed back as the driver's `_page` TypeError. A driver that cannot
attach within its 30 s bound is replaced; a host no fresh driver can list is
named and ended, except that a host another session's page is open on is left
running and the holder is named back instead, and a host the caller's own
person window is inside its keep window for - five minutes from the window's
birth, or while its birth still waits to be listed - is kept too, because
ending it would close a page the person may be mid sign-in on; when its
endpoint has stopped answering, the idle clock releases it, or the project
orchestrator's `browser_end_host` does when the profile is shared.

**Every viewer is a watcher until it takes the role on that tab.** A surface
attaches to one tab and receives every frame that tab paints; **exactly one
attached viewer holds the controller role on it**, and only its gestures and
history arrows reach the page. **The layout follows the role, and with nobody
holding it it belongs to the tab's longest-watching viewer** - so a page
still lays its own view out while it is the only one watching, and a
second watcher never moves the page under the first. **The browser resize
tool follows the same rule**: an agent's `browser_resize` resizes the
profile's window only while no viewer is attached and no recording is
running; while someone watches or controls a tab of that profile or a
recording runs, the call is refused and the window stays where it stands.
**The role's layout is remembered**: each
attached viewer's last requested surface is kept, so a take lays the
taker's surface out at once when it has one, while releasing the role or
a controller or longest watcher leaving puts the new owner's own
surface back when that viewer has one and no other tab holds a
controller, without waiting for it to re-measure. The exception is a
recording: while one runs, the remembered size is stored and laid out
when the take ends, because a running recording owns the layout.
**The profile's window is one window for
its tabs**: while any tab has a controller, a watcher's report, even one
that owns another tab's layout, is remembered but does not move it. The
bar's **take control** moves the role to this surface (the previous
holder becomes a watcher at that moment), and **release control** gives
it back with nobody holding it. A watcher's
arrows are drawn disabled: the move is the controller's, and the server
refuses one from anyone else. The server pushes who holds it to every viewer
of the tab, so two surfaces draw the same truth, and each knows its own viewer
id - the bar reads whose role it is rather than guessing. **The bar also names what it is
answering**: with no ask riding it is the browser it is over - the profile's
own key - so two devices driving two profiles cannot read as one browser with
a role held twice; with a hand-off parked it is `browser hand-off · tab N`,
the tab the ask named. **The bar moves this surface nowhere**: its page label
names the one page it shows (`tab N · title`, or `window N · title` for a
followed popup, and `· title` alone while the bar's title already names that
tab - a row with no title and no address keeps its name and owner, and an
untitled row with an address shows the address after the name); the surface
changes page only when a popup follows the opener in, handing back when it
closes.

**The picture is the server's own frame.** The host paints windowless and
encodes a WebP still; the server relays the newest frame for the viewed tab
to each viewer, and the client decodes it onto the page's canvas on every
client. **Every client keeps the picture's shape**: a frame laid out for
another viewer's surface is fitted with bars rather than stretched, and
taking control - or, when nobody holds it, being the tab's longest-watching
watcher, since every client lays the page out as a watcher - lays the page
out at this surface's shape so the bars fall away. There is no screen
capture anywhere, so the Screen Recording grant, the picker and its monthly
re-approval are not part of this surface.

**The page owns the takeover on every client.** It is a fixed overlay over
the page's own viewport - the bar at the top, the canvas under it, and the
ask deck docked at the bottom while a hand-off is parked - and every
browser call is a socket message: an attach names the seat and tab and its
reply says which profile and tab it took, a list is a read of the profile's
tabs, a lower is a detach, the role is a control message, the arrows are a
navigation, and the surface's size is a resize. There is no rect to report,
because the page's own box is the surface; the canvas draws only the viewed
tab, and a key or a click rides the same input messages on every client.

**The badge is the slot's door, so it is always drawn.** A listing with no
tab reads **off** with **start** as its go word; every other state reads
**show**, and a click opens the browser - at the page the slot's surface last
showed while the listing still carries that page (one remembered page, a
followed window included), else at the slot's own tab. **There is no hide in it**: the
takeover covers the row while it is up, so leaving is **back to chat**. **The
slot's first page-driving call starts the tab without the person too** - a
page tool or `browser_tabs new`; `browser_tabs list` and `browser_close` never
do. **It enumerates nothing**: no page count, no list of the profile's tabs, no
other session's tab. **A person's popup window is not a page of the slot**:
nothing lists or counts it while no takeover is up; only a window born while a
takeover is showing its opener follows in there, and the hand-off's **Open**
raises the ask's tab, never the window.

**The server names a tab's state and an unknown word is drawn as itself; this
page adds the states of its own read (`reading`, `the browser could not be
read`) and off, and the door is this client's.** The mark is an idle dot for
off, reading, idle and an unknown word; an accent ring in use; a warn dot
while it waits (held, or a dialog waiting); and the bad cross for a refused
read. **A read that has not answered says `reading`, not `off`**, because silence is not evidence that
the slot has no tab; a refused read says **the browser could not be read** and
keeps the server's sentence on its hover. A state the page does not know is the
server's own word, never an idle tab. Every state's go word is **show**, save a
listing whose read found no tab, whose door reads **start**.

**A windowless page must stay a visible page.** The host asks CEF for a
visible, focused page (`WasHidden(0)`, `SetFocus(1)`) and drives its frames
from an explicit begin-frame cadence of one every 8 ms - CEF's own scheduling
under an external message pump painted the same page at about half the
screen-refresh rate. The
sessions' tools - navigate, snapshot, click, type, evaluate - are the same
vendored Playwright battery over the same CDP connection; nothing on the
wire changed.

**A snapshot's refs belong to the snapshot that minted them.** A ref names
an element that was visible and pointer-interactive when the snapshot ran,
and it survives an ordinary re-render that keeps that DOM node. A page that
keeps replacing its elements retires refs before the next call, so it is
driven by a unique role/name selector such as `role=button[name="Save"]` -
scoped to a row when names repeat - which is resolved when the call runs; a
name shared by several elements is refused rather than guessed at. Once the
page has settled, a full-page `browser_snapshot` with no `target` and its
refs hold: it keeps the ref of an element that stayed and carries the same
role and accessible name, gives none to one that is no longer visible or
pointer-interactive, and mints a new one when the role or name changed. A
target-scoped snapshot answers with that subtree alone, so refs outside it do
not resolve until a full-page snapshot.

**Input is trusted input.** The person's mouse and wheel are mapped by the
SERVER to CEF's own mouse calls at the page's own scale, and keys and text
to CDP `Input.*` events: a click is a full pointer sequence, a wheel is a
pixel delta, a printable ASCII character is a key press that carries its
text, so a page's own key listener hears it, anything else (a longer paste
or composition, or a character with no standard key) is inserted as text,
the specials (Enter, Tab, the arrows, Escape) are key events, and the
editing chords' A, X, C and Z become Chromium's editing commands.
Every client's canvas sends the same gestures from its own pointer events. A
gesture's point is scaled from the surface's layout into the page's
viewport, which need not be the same size.
Widgets that gate on trusted input commit, which is the whole reason the
events are replayed rather than synthesised in the page. **The page canvas's
keyboard and editing chords are the remote page's once this surface holds
control.** The canvas is not focusable: a hidden text field carries the
keyboard and IME while the surface holds the controller role, and a fine
pointer's click on the picture refocuses it. From there, named keys, any key
with Control, Meta or Alt held, and printable ASCII or IME text cross as
remote key and text events **only while this surface holds control**. **The
DOM claims only the cancelable exact-Command chords**: Cmd+A, Cmd+X, Cmd+C
and Cmd+Z reach the remote page as key pairs with the Command modifier (the
server turns A, X, C and Z into Chromium's editing commands), and Cmd+V
stays the hidden field's own paste, whose text crosses on the input event.
Cmd+W, Cmd+[ and Cmd+] are not claimed in the DOM: on the web, a browser tab
keeps them for itself - Cmd+W closes the tab, and Cmd+[ and Cmd+] are the
browser's Back and Forward - so the bar's **back to chat** and history
arrows and the browser's Back are the doors there. A chord with another
modifier, and every other key, is not claimed. **On the macOS desktop shell
the app menu claims Cmd+W and the Edit menu's Cmd+A/X/C/V/Z as key
equivalents before the DOM sees them**: while the page field holds the
keyboard the page tells the shell, and a local key monitor
(`client/src-tauri/src/chords.rs`) claims exactly the eight exact-Command
chords - Cmd+W lowering the takeover, Cmd+[ and Cmd+] moving the page's
history, Cmd+A/X/C/Z as editing key pairs, and Cmd+V as the pasteboard's
text - and forwards them as a `client://browser-chord` event; everything
else passes through to the menu. **The monitor claims only while the page
field holds the keyboard and the main webview window is the key window with
no native panel or alert up**: native picker and save dialogs and alerts
keep their own Command chords, and while the bar or the composer has focus,
or the takeover is closed, Cmd+W still closes the window and the Edit chords
still edit a field. The page clears the shell's claim when the window loses
focus, on pagehide, before it opens a native picker or save dialog, and at
boot; the shell resets it when the window is destroyed or the app exits, and
on the macOS shell when the webview's content process terminates, where it
also reloads the webview. **Android is a Tauri
shell without the monitor**: its DOM path claims only the editing chords
too, and the bar's buttons and the hardware Back are the doors. The bar
advertises the chord titles `(Cmd+[)` and `(Cmd+])` only when the page asks
the shell whether its key monitor installed and the shell answers yes
(`Platform.shellBrowserChords()`, a Promise resolving that answer); a shell
that refused or never installed the monitor, and the web client, answer no.

**Two panes share one keyboard: the page canvas's hidden field and the
takeover's bar-and-deck region.** Exact Cmd+Option+Up and Cmd+Option+Down move
it between them, either key landing on the other pane, and the remote page
never sees those keys. Moving into the page needs a viewer that holds
control; a failed surface has no field to move to and keeps the keyboard in
the region. **The region takes the DOM focus when the takeover opens and
again when the surface fails, unless an open modal dialog (the web file
prompt, `aria-modal="true"`) holds the keyboard; once the prompt closes, focus
moves to the failed region**; a fine pointer's click on the canvas or page
puts the keyboard back on the hidden field, and a fine pointer's surface
effect focuses that field as soon as this surface holds the role. A coarse
pointer's tap raises the hidden field only while the page's focused node is
editable or unknown; a watcher's press, or a tap on a non-editable page,
leaves the keyboard where it is. A focus that lands in the region from the
page - the push-to-talk key's line, a take's landing - takes the keyboard
there. With the region's keyboard Tab stays inside the takeover's controls -
the bar and the deck; it wraps at both ends - its buttons take Enter and
Space, and the note field keeps its own editing keys. **While the page field
actually holds the keyboard - the surface live, this viewer holding control,
the hidden field focused and the window focused - the bar draws the
`Cmd Opt Down` hint and the region sets `aria-keyshortcuts` to
`Meta+Alt+ArrowDown Meta+Alt+ArrowUp`**; the pane chords also work from body
focus while the surface is live and controlled, and a watcher sees no hint.
Both go while the region has the keyboard, naming only a move not already
made.

**The arrows are the page's own history.** The server reads
`Page.getNavigationHistory` over the same CDP connection that carries the
input - on attach, on every re-open, and after every navigation the page
commits, including a same-document one - and pushes the two booleans to the
bar. An arrow is disabled exactly when the history has no entry that way;
back and forward call `Page.navigateToHistoryEntry` with the neighbouring
entry's id. A query that cannot be read is no news: the arrows stay exactly
as they were rather than guessing a new state. There is no URL bar: the
history is the page's own, and the arrows are its only map.

**A page's file chooser is the controlling client's picker.** The host has
no window of its own, so the page's chooser - captured by the driver's
Playwright when one is attached, or CEF's own dialog when none is - goes to
the controlling client as a `browser_file_dialog`, and the page opens its
platform's picker: on the desktop and Android the native dialog through
`client_pick_files`, and on the web an in-page prompt with a Choose button
and a hidden file input. **Each
driver is scoped to its session's one page**, so the chooser it captures is
that page's and there is no background tab to leave alone; a person window
has no driver, and its ask is CEF's own dialog, raised by the window's tab.
The chosen files' bytes travel back to the server, which writes them beside
the profile and hands them to the captured chooser. A dismissed picker cancels it, so a page never blocks
on a panel nobody can see; **only the controller is asked**, and a watcher is
not cancelled by anyone - it simply ignores the ask. **Past sixteen files or
8 MiB the whole answer is a dismiss**, and the cap is 8 rather than 32
because the answer crosses as base64 in one socket message: the socket's
inbound bound is 16 MiB, so 8 MiB of bytes is what really arrives instead of
a promise the connection tears on. The phone's keys, inserted text and IME
compositions reach the page through the same input path (above); a rich
clipboard and context menus are not part of this cut.

**A page's download is saved by the controlling client.** The host writes
the file beside the profile and announces it as a `browser_download`; the
page hands it to its platform's save door - on the desktop and Android the
native save dialog and write through `client_save_download`, and on the web a
Blob anchor download. **On the desktop and Android a refusal is the native
alert or dialog** (`NSAlert` on macOS, the dialog plugin on Android) and the
page gets `null`, so no line is drawn in the takeover; a dismissed save is
silent. **On the web the page draws the refusal line over the picture** when
the offer carried an error or was dropped before it was read, or when the
save fails: `the download was not saved: <reason>` when the offer carried the
server's reason, `the download was not saved` when the save failed or carried
no reason, and the dropped wording unchanged - `a download was dropped before
it was read`, or the plural for a count. A file past 32 MiB is refused in words
rather than handed over, and **only the controller of that tab is sent one**.
**A drop the backlog lost names the profile rather than a tab**: that notice
carries no tab, says how many finished downloads were dropped and that the
profile's backlog holds at most four at a time, and its title reads one loss
or many from the count.

**The page's sound plays at the controlling client, for the viewed tab.** The
host relays what the page plays as PCM packets beside the frames, each
carrying its tab; the server sends the viewed tab's packets only to the
controller, and the page plays each one with Web Audio on every client - the
desktop, the phone and the web alike. A watcher is looking at the page rather
than driving it, so they hear nothing.

**A recording is the agent's, and the person sees its layout.** While an
agent records the page, the page is laid out at the file's own 1280x720 and
put back when the take ends, so the file is the layout the page had rather
than a scaled copy of the surface.

**There is no external-browser door.** Every page lives in the server's
engine and nowhere else; no client hands one to another browser.

**A host that ends takes its tabs.** A restart, an idle close, a stop and an
orchestrator's `browser_end_host` all end the host, and its tabs end with it: the next
call starts a fresh host, whose boot tab the first page call adopts before
navigating. **A host restarted or ended under the same open profile comes
back on the surface the profile last held**, not the default boot size, so
a restart does not shrink the page; an idle close or a server restart
starts the profile fresh at the default boot size. A profile's
cache and logins stay, so a sign-in survives the host; a filled form does not.

**An idle browser closes on the SERVER's clock.** After `[browser]
idle_minutes` (30 unless the config says otherwise) with no call and no viewer
attached, the profile's host is closed - there is no warning and no second
grace clock. A viewer attached and a tab a parked hand-off holds keep the
profile open: the sweep skips both rather than closing a page someone is
looking at. **A lower does not reset the clock** - the next call or attach
does. The close ends the host and its tabs, not the profile's cache or
logins.

**The catalogued engine's limits are named, not hidden.** The prebuilt CEF
has no H.264 decoder (the job sites the probe exercised do not need it), it
presents plain Chromium's user agent and brands (a real browser's identity,
not an automation tell), and its frames are software-rendered (measured at 60
frames per second at the surface's size; CPU was not profiled).

**A failure is drawn where the person is looking.** The takeover's page area
carries the server's sentence and the hand-off stays parked. The deck's note
row is always open. **Done** is the only approval, and it takes the note with
it when it has words; **Not now** defers the ask and takes the note too - the
browser is as it was, and the agent asks again later if it still needs the
person on the page. **send feedback** is offered once the note has words, sends
them as a prompt and ends the park as **feedback**, which the agent reads as
"something is off": it addresses the note and hands the page off again for
another answer. **An answer whose note did not leave says so in the deck's
own line and ends nothing**: the words stay in the field, and the park waits
for the retry.

**An answer belongs to the page it answers.** The takeover is one seat's page:
leaving that seat lowers it, so it never sits over a seat whose ask is waiting.
The deck carries the ask while the page is the asking seat's, and offers Done
and Not now only while that page is up on the tab the hand-off named, or on a
person window that tab opened (its opener chain reaches it), or on any live or
failed surface when the pending ask names no readable tab, with send feedback
once the note has words; when the pending ask names a tab, a window followed in
from a tab it did not name answers nothing. The note row is drawn in every phase, with the
words held. **A failed page stays answerable**: a host that died under a
parked ask is what the note row is for.

**A page's dialog is held until someone answers it.** A `confirm`, an `alert`
or a `beforeunload` prompt takes the tab it was raised on: every call that
would drive that tab is refused by name - the tab, the dialog, its message and
the seat that owns the tab - before it reaches the driver, so nothing attaches
to a paused renderer. `browser_handle_dialog` answers or dismisses it,
`browser_tabs close` and `browser_close` dispose of it by closing the tab, and
the listing is unaffected. **A tab with a pending dialog is unusable until it
is answered**, which is the price of never answering a person's modal behind
their back. The slot's badge reads **a dialog is waiting**, so the person can
see why the page ignores input.

## The widths

The takeover is the whole window, under a bar that is one row at a mouse's
width, with the ask deck docked at the bottom while a hand-off is parked.
**A narrow window or a finger's screen gives the page label a line of its own
and wraps the bar's controls onto another** - the bar is wider than a
393-point phone - while **the deck wraps its field and actions onto rows of
their own**, so **Done**, **send feedback** and **Not now** keep their
44px targets and stay on screen; the canvas is the rest, between the measured
bar height and deck height.

**The takeover is a layer in the window the person already has**, so the
title bar and its traffic lights stay where they are and leaving is the
ordinary window. Back to chat and the phone's hardware Back both lower the
layer the same way, whatever opened it, and the strip and the dock return with
it. **On the web it is a layer over the tab's page**, fixed to
the viewport, so the chat is still under it and Back to chat returns to it
without leaving the app.
