# A document

The viewer a handed document opens on: markdown, HTML, SVG, a PDF or plain
text, drawn in the client's own viewer rather than in the conversation. An
agent hands a document with `documents__hand_off` and the hand-off arrives
as an **ask** in the composer's dock - one shared hand-off card:
`document hand-off · <name>`, the agent's reason, the description, **Open
document**, **Approve** and **Not now**. Open lands on the viewer's own
address; a link back to the document - a review thread's deep link, an
address kept - reopens it exactly where it was. The drawing it is held
against is [web-document.html](./web-document.html), beside this page.

It lives at `/doc/{org}/{project}/{label}/{path...}`, with the document's
resolved absolute path as the trailing segments: **the document IS the
address**, so a hand-off and a deep link spell one. `reviewable` and the
parked call's id ride the ask's Open into the route rather than the address
itself - an address read back from the URL carries neither, and a
deep-linked viewer has no parked call to release. The route's `reviewable`
is the session's request flag, recorded on the pending ask: `true` is the
agent asking for comments, adds `, where the session asked for comments` to
the dock card's description, and is refused on a PDF (below). The read
answers `reviewable` for the document by kind, so a cold open draws the same
body a hand-off's Open does whoever opened it; the request flag gates no
comment chrome. The parked call is the only thing the hand-off adds. **The
viewer is a full-window shell** shared with the browser and the terminal:
the hand-off bar at the top, the document canvas filling the window between,
and a bottom slot carrying the parked ask's deck, the finish line after an
answer, or a deep link's feedback box and done row. The bar names the file
and returns to chat; the canvas is the document.

A readable markdown, text, HTML or SVG document draws as its rendered
targets and can carry comments, whoever opened it. HTML and SVG documents
draw sanitized in a shadow host and are reviewable like Markdown; an HTML
document never goes through the Markdown renderer. The read's `reviewable`
flag follows the hand-off's commentable set by kind, not the chrome the
viewer draws: it is true for markdown, text, HTML, SVG and a commentable
code extension - an extension in `crates/forge-env/src/documents.rs`'s
`TEXT_EXTENSIONS` list: `rs`, `ts`, `mts`, `cts`, `tsx`, `js`, `mjs`, `cjs`,
`jsx`, `svelte`, `py`, `go`, `json`, `toml`, `yaml`, `yml`, `sh`, `bash`,
`zsh`, `css`, `xml`, `sql`, `kt`, `kts`, `ini` (the list also carries `md`,
`markdown` and `txt`), and false for a PDF and any kind not listed. The
viewer draws comment targets and comment chrome only for markdown, text,
HTML and SVG: a kind outside the viewer's drawn set - HTML, SVG, markdown,
PDFs and text - a commentable code extension included, draws read-only as
the unrendered line - `This is a .rs document; the viewer draws HTML,
SVG, markdown, PDFs and text.` (the path's own extension in place of `.rs`),
or `This document has no extension, and the viewer draws HTML, SVG,
markdown, PDFs and text.` when the path carries no extension. A commentable
code extension therefore reads `reviewable: true` while the viewer draws it
read-only with no comment targets or chrome: the read's flag is the
hand-off's commentable set, and the drawing policy is the viewer's own. A
PDF opens read-only, with no comment affordance anywhere.

## What it draws

| Region                | Shows                                                                                                                                                                                                                                                       | Read from                                                                                                                    |
| --------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------- |
| The ask               | the dock's shared hand-off card: `document hand-off · <name>`, the reason, the description (`Open reads it in the viewer`, with the comments note when the session asked for them), **Open document**, **Approve** and **Not now**. Approve answers without opening, files any unsent comments on the document as one round first (clearing them and sending the review-ready line) and answers with the review id, with no review id when none wait or no single comment scope matches them unless an earlier press already filed one for this hand-off; while the round files the card draws `filing your comments...` in place of the card's description and actions; a refused filing keeps the drafts and draws its sentence on the dock, and a retry after a refused answer reuses the filed review id; Not now tells the session the document is not being read | the `document_hand_off_pending` update, and the seat's `pending_asks` read, for a client that attached while the ask waited |
| The shell and its bar | the shared hand-off bar: **back to chat**, the document mark, the title - `document hand-off · <name>` (the file's name, the path's last segment) when the route came from an ask's Open, else `document · <name>` - the resolved path as the subtitle, and on a reviewable HTML or SVG document with one or more comments, the `N comment` / `N comments` control: a pressable button only when at least one thread or draft is placed (it is pressed while the 340px comments rail at wide is open, which renders only when the track is open and at least one thread or draft is placed, or while the bottom comments sheet at narrow is open); with only unplaced comments it is a plain count with no pressed state | the route, the read's path, and the placed, unplaced and resolved comments |
| The canvas            | the document, filling the window between the bar and the bottom slot with its own scroll: full-bleed, no centred 1400px column, no outer margin and no rounded card; no bar on the canvas other than the theme's one scrollbar skin, its corner included. Running prose is capped at a reading measure while structured blocks span the column | the `document_read` answer: `document_kind` and the bytes                                                                    |
| The document          | markdown rendered by the chat's own renderer; plain text as text; HTML and SVG sanitized into an open shadow host; a PDF in the surface's own viewer; any other kind named as itself                                                                        | the `document_read` answer: `document_kind` and the bytes                                                                    |
| A readable markdown or text document | its rendered targets - a paragraph or heading, one item of a list, one paragraph of a quote - each one a comment target with a `+` in the left margin at its first line, revealed on hover or focus; its composer and open comment cards start at the block text start (the block's content edge), while a collapsed resolved marker (`.rv-marker`) has no inset rule and starts at the content left at 760px and below | the answer's `threads` and the page's own drafts                                                                             |
| An HTML document | one self-contained static file, parsed and sanitized, drawn inside an open shadow root: `<style>` blocks and inline SVG kept, scripts and active content removed; a reviewable one adds the margin markers, the selection pill, the floating composer under its anchor, the 340px comments rail (only when comments exist) or the bottom comments sheet at narrow, and a read-only one draws the same body with no comment chrome | the `document_read` answer: `document_kind` `html`, the bytes and the `threads` |
| An SVG document | one self-contained `.svg` parsed as XML and sanitized, with a single `<svg>` root drawn inside the same shadow host; SVG `text` and anchored groups are targets with the same comment chrome, a marked SVG target drawing its band as a rounded `data-forge-band` rect behind it; a rootless or malformed file draws its refusal and attaches no host | the `document_read` answer: `document_kind` `svg`, the bytes and the `threads` |
| An HTML or SVG target | every `[data-anchor]`, every element with an `id`, and the auto leaves (headings, paragraphs, list items, blockquotes, `pre`, `figcaption`, `dt`/`dd`, table cells and captions, links and SVG `text`) that do not sit inside a `[data-anchor]` ancestor (an auto leaf inside one is a target only when it carries its own `data-anchor` or `id`); one mark at a time (a hovered comment card beats block or focus hover, which beats the selected target) draws one instant soft neutral band (`data-forge-active`: the `--doc-s2` tint, `--doc-s3` on a target that is one of, or nested inside one of, `d-tldr`, `d-callout`, `d-kpi`, `d-step`, `d-figure`, `d-code` and `details`, a table row or cell taking the tint without the outer 4px shadow, and on SVG a rounded `data-forge-band` rect behind the target) and the target's margin marker, and a press on the target or its marker opens the composer at the anchor (a press on a link with an `href` is the link's and a press on a `<summary>` toggles its disclosure; neither opens the composer) | the rendered shadow DOM and the target's captured anchor |
| The margin marker | one `+` button per rendered target, named `comment on <label>`, starting 4px outside the target's right edge and vertically centred on its top edge; a keyboard-reachable button, drawn hidden until its target carries the mark, with no fade or transition, and always on a coarse pointer at 44px; a press opens the composer anchored to that target | the rendered targets and their measured rects |
| The selection pill | a `+ comment` button above a text selection that starts inside a rendered target; a press opens the composer anchored to that target; a scroll or opening the composer clears it, and a press on the target while the selection sits in it leaves any composer as it was - shut when none was open | the browser selection inside the shadow root and the target containing its start |
| The composer at the anchor | a floating overlay card in the document body's coordinates, 8px below the anchored target's bottom and clamped inside the body (the body bottom when the target draws no rect), spanning the main column's content width: `comment on this part...` with `comment`, `cancel` and the mic; focus enters on open and returns on cancel to the block's margin marker (a block or pill press) or the marker itself (a marker press); the anchor is captured at open, re-captured on a revision, and the composer closes only when no candidate target matches (a tie between duplicate candidates keeps the box open on its target with the draft intact). It re-clamps when it grows; opening, cancelling, switching or growing the composer inserts no spacer and changes no block position, while writing a comment that places the first card at the wide layout adds the 340px comments rail once - only with the track open (a rail closed from the bar's comment count stays closed) - narrowing the main column; once placed the canvas scrolls only enough to bring the composer into view; at narrow widths it opens at the top of the bottom comments sheet | the rendered target and the page's own composer state |
| The margin track | the margin track IS the comments rail (`.doc-html-track`), and its open state is the `trackOpen` toggle the bar's comment count flips at the wide layout. At the container's wide layout (at least 1100px), the 340px rail renders only when the track is open and at least one thread or draft is placed - with no comments the document keeps one full-width column and draws no rail; its cards in document order (a thread before a draft at the same target): thread cards with their turns, `moved from N` and the usual resolve, edit and delete acts, draft cards with `moved from N` and their edit, delete and `drafted` chip acts, a resolved thread collapsed to its marker; each card sits at its anchor's top, clamped below the card before it with a 12px gap and re-measured when the content shifts in place; hovering a card highlights its block without scrolling, a card press highlights and scrolls its anchor, and an anchor press highlights its card. An unplaced thread or draft is not in the track but in the end section | the placed threads, the drafts and the page's own `trackOpen` state |
| The comments list | at the narrow layout (below 1100px container) the bar's `N comments` control opens a fixed bottom comments sheet over the document listing every card in document order (a thread before a draft at the same target), while a block or marker press opens the sheet filtered to that target's cards with the composer at its top; the sheet's head row names its own list's count (`N comment` / `N comments`) on the left and `close` on the right, then the composer when one is open, then the cards. `close`, Escape (closing the composer first, then the sheet) and hardware Back close it and return focus to the block's margin marker for a block press, the marker itself for a marker press, the bar's comment count for a press on that control (or the focusable shell when it is gone), or - for a pill press, whose pill is gone with the selection - the bar's comment count or the focusable shell; the composer cancel returns to the block's margin marker (a block or pill press) or the marker itself (a marker press); a card press closes the sheet, opens any closed details hiding the target, and marks and scrolls it | the placed threads, the drafts and the page's own panel state |
| A sanitized notice | `viewed as a static document;` and the reasons something was removed - `scripts removed`, `active content removed`, `unsupported markup removed`, `remote fetch blocked`, `relative asset blocked`, joined with `, ` - above the host; clean HTML and SVG draw no notice | the sanitizer's `stripped` and `reasons` |
| A sideways door | a `table` or `pre` that outgrows its column gets a `scroll` button named `Scroll <label> sideways`; a press scrolls that block alone and the canvas stays vertical | the measured `scrollWidth` against `clientWidth` of a `table` or `pre` |
| A comment on a line   | for markdown and text, the `+` is the line target: hover or focus draws it, and a press opens the composer anchored at that line, the line first in its captured context, in the flow at the block text start | the target's own source line                                                                                                 |
| A comment on a section | for markdown and text, a press on the target (outside its `+`) opens the composer anchored at the target's first line, with the block's source lines captured as its context, capped at 12; the composer and its cards start at the block text start | the target's own source span                                                                                                 |
| Threads               | every turn the thread carries - the reader's words and the agent's reply beside them - drawn under the target their placed line lives in, the card starting at the block text start on markdown and text. A written comment is upserted at once with the draft's id, and the review store echoes it back as a thread carrying that id; the viewer suppresses that echo row while the draft row stands in | each thread's anchor, the answer's `resolution` or the client's re-anchor, and the page's own drafts |
| A moved thread or draft | the thread at the line or target its anchor was re-found on, or the draft at the target its anchor was re-found on, with `moved from N` naming where it was written                                                                                        | the server's `placed` landing in range, else the client's content score on the anchored identity line then positional re-anchor; for HTML/SVG the placed ordinal against the stored line |
| An outdated thread    | for markdown and text, a thread is outdated only on a content tie or when its anchor is past the end with no content match: a tie in range draws at its captured line marked `outdated`, and one past the last line collects in the end section; for HTML and SVG, an unplaced thread or draft is marked `outdated` in the end section with its quote and reason (a thread with its turns and resolve and delete, a draft with its edit and delete) | the client's placement after scoring the anchored identity line and positional re-anchoring, or for HTML/SVG the client's failed placement |
| Could not be placed   | for markdown and text, a thread whose captured line is past this version's last line and whose anchored identity line matches no row by content score (or a top tie past the last line); for HTML and SVG, every thread or draft the client could not place - a thread's quote or captured lines and its turns, a draft's quote, and the reason in words (`text not found`, `matches N places`, `no HTML anchor on this thread`) | the client's re-anchor against the document's line count, or for HTML/SVG the client's placement against the rendered DOM           |
| Editing and deleting  | `edit` on a user turn - filed or migrated with its thread - opens the page's own box over its words, mic and all, and `save` rewrites it; `delete` takes the thread or the draft away, asking first. Either way the document is re-read, so the card draws what the store now holds | `upsert_review_thread` and `delete_review_thread`; the reply, then the `document_read` re-ask                                                                 |
| Resolved              | every open thread carries `resolve` beside its `delete`, writing the same status command the review page rides; the agent's reply never resolves. A resolved comment collapses to its marker line like every other surface's, opened by a press, where `reopen` and `collapse` sit | the thread's status, and the page's own opened set                                                                          |
| The bottom slot       | one slot in the shell: while a hand-off is parked, the docked ask deck - the reason under the `ask` tag; its status line above the row - `opening the microphone...`, the take line (the take's own status line; a take is one dictation pass), a refused answer's sentence, a refused mic press's sentence (refused while another take already holds the microphone, on this or another seat), a landed take's truncation warning (`this is what fitted · part of the take is missing`); the row holding the feedback box (`feedback on the document...`, two rows; the take's card replaces it while a take runs), its mic and the **Approve**, **send feedback** and **Not now** answers; the hint under the row and the dictation settings panel when open; after an answer, the finish line; on a deep link with drafts waiting, the feedback box (`feedback on the document...`, two rows; the take's card replaces it while a take runs) with its status line above the row - `opening the microphone...`, a failed take's or a refused mic press's sentence (refused while another take already holds the microphone, on this or another seat), a landed take's truncation warning (`this is what fitted · part of the take is missing`, drawn when a landed take came back truncated: it hit the configured recording cap ([`[dictate] max_capture_minutes`](../../configuration.md#dictate)), part of the take ran out of decode budget or stopped on a repetition loop, or the engine failed after some of the take's words had landed) - stacked above the one `done` row naming the drafts it would file, with the mic at the far end of that row and the done button disabled while a take owns the box (as it does while sending); a refused `done` filing draws its `.doc-said` sentence above the box instead | the parked ask, the page's finish state and the drafts |
| The answer            | **Approve** and **send feedback**, with the one feedback box beside them in the row. Approve is the one signal the agent may proceed on; send feedback needs words and sends it back to revise and hand off again, and the row says so under the box. The box's words are the answer's note and, when the drafts file a round, the round's summary; approve or send feedback files the drafts as one round and answers the parked call. **Not now** answers the decline, and words in the box go as a prompt under that answer so nothing typed is dropped. An empty feedback press turns the hint into the warning and sends nothing | `submit_review`'s reply, then `answer_document_hand_off` with the chosen ending, the review id and the note                    |
| The done              | a deep link has no call to answer, so it keeps one `done (n)` that files the drafts with the feedback box's words as the round's summary, pushes the review-ready line and returns; the button stands disabled while a take owns the box (as it does while sending) | `submit_review`'s reply                                                                                                      |
| The chat line         | `Review #N ready on the document - scope doc:<path>. Read it back under that scope`, the page's own nudge                                                                               | the page's own dispatch after the round is filed                                                                             |
| A refusal             | the server's sentence as its own line - missing, unreadable, over the `[documents] max_size_mib` ceiling, outside the session's tree, a commentable kind (markdown, text, HTML, SVG or a commentable code extension such as `.rs` or `.toml`) that is not UTF-8 - or a standalone `.svg` whose markup does not parse or has no `<svg>` root drawing its own refusal; the parked deck still draws for a parked call; a refused deep-link read whose route's `doc:<path>` scope holds drafts still draws the feedback box and `done (n)` row, and done files those drafts under that scope; a refused deep-link read with no drafts still draws the `done` row with no count, and done sends no command and returns to the session | the `error` naming `document_read`, or the sanitizer's refusal                                                               |
| Opening               | `Opening <path>...` while the read is out                                                                                                                                                                                                                   | the page's own state                                                                                                         |
| Empty                 | its own line, before any kind is drawn                                                                                                                                                                                                                      | an answer with zero bytes                                                                                                    |

## The rules

**The hand-off is an ask, and the answer is the reader's decision, not the
open.** The raise lands as the dock's card; **Open document** is the client's
own route and answers nothing. Opening the viewer raises the docked deck in
the viewer's bottom slot, so the answer sits with the document. The call
releases on one of three endings: **approve**, **send feedback** or **Not
now**. **Not now** answers the parked call with the reader's decline - the
agent is told the document is not being read and moves on - and words in the
box go as a prompt under the decline before the call is answered. Neither
**approve** nor **send feedback** is a bare done: **a reader who presses
neither leaves the call parked**, and nothing a press on the body releases
it. Both carry the one feedback box's words, which reach the agent verbatim
with the answer, and the review the document's filing produced - the viewer's
Approve or send feedback, or the dock card's Approve with unsent comments;
approval is the one signal the agent may proceed on, and send feedback sends
the document back to be revised and handed off again. An empty press on send
feedback draws the requirement and sends nothing rather than disabling the
button. A failed **Not now** send draws `Not sent - the connection is down.`
in the deck's own line; a failed **Approve** or **send feedback** draws the
dispatch's own error text (`the socket is not open`, say) or the core's
refusal sentence. Either way the viewer and the ask stay up. A detached client
leaves the call parked, and the ask is re-readable when a client returns; the
same holds for a hand-off raised with no client attached at all. If the
agent's waiting call goes away before an answer (the waiter drops), the ask
clears - the deck leaves and the bottom slot draws the `done` row. When the
seat is stopped or released, its parked ask clears too, but the released
seat's updates no longer arrive: an open document page on that seat keeps the
deck it last held until the reader leaves or reloads, while the waiter-drop
case above still draws the `done` row; a seat with no page draws nothing.

**The dock's Approve files drafts too.** The document's scope is the scope
the viewer recorded for that hand-off when it opened from the ask, else a
match among the scopes with unsent comments waiting: the exact `doc:<path>`
scope when drafts wait there, else the one drafts-bearing scope whose path
ends with the ask path, comparing paths with a leading `/private` stripped
as the read does; more than one match files nothing. When unsent comments
wait for that scope, Approve files them as one round first, clears them,
sends the review-ready line and answers with the review id; when none wait,
or when no scope matches or more than one does, it files nothing and answers
with no review id unless an earlier press already filed one for this
hand-off, in which case the answer names the review that press filed. While
the round files the card draws `filing your comments...` in place
of the card's description and actions and the dock's Esc does nothing; a
refused filing keeps the drafts and draws its sentence on the dock, and a
retry after a refused answer names the review the first press filed.

**The loop lives in the text the agent reads.** The `documents__hand_off`
tool description and the session's system prompt both state it: feedback
means revise the document and hand it off again, and the agent keeps handing
it off until the reader approves; approval is the one signal to proceed, and
an agent never proceeds on feedback. The viewer draws no link to forge's
task board: the answer itself drives the loop, and the agent raises the next
hand-off after every feedback.

**The read's answer is matched by seat AND document.** A client holding two
seats can have two viewers' reads in flight; the `document_read` answer
names both back, and a page that matched only on the path would draw one
seat's document in the other's viewer.

**Every refusal is its own sentence.** The server is the one place that
knows why a read did not happen, so the client draws its `why` rather than
composing a reason of its own. The exception is a read the socket never
sent because the connection was closed: nothing on the wire could carry a
reason, so the page draws its own sentence, `the document could not be
opened: the connection is down`. A commentable kind - markdown, text, HTML,
SVG or a commentable code extension such as `.rs` or `.toml` - that is not
UTF-8 is refused at the read: decoding it here would draw replacement
characters as if they were the document.

**A PDF opens read-only, and asking for one reviewable is refused with the
reason.** A PDF hand-off opens read-only with `reviewable` absent or false.
`reviewable: true` on a PDF is refused before any ask is raised: the
hand-off tool answers with the read's own sentence - `a PDF opens read-only;
it cannot be handed reviewable` - and nothing asks the reader; a raw read
with `reviewable: true` on a PDF fails with the same sentence. The kind is
the path's extension, so the refusal happens on the read before any viewer
draws it: an address read back from the URL carries no `reviewable` flag,
and the viewer asks with `reviewable: true` only when the route came from an
ask's Open, which a PDF hand-off can never carry. A
PDF rides the platform's own viewer: the desktop app's WKWebView and every
browser render one natively, and the Android WebView is the one surface with
no PDF viewer of its own, where pdf.js draws the pages from the same bytes
the read answered with. Safari uses WebKit; Firefox ships its own pdf.js.

**Markdown keeps raw HTML off (`html: false`).** The chat's `markdown-it`
configuration is unchanged, so markup inside a `.md` document never reaches
the page, and an HTML document never goes through the Markdown renderer at
all - it is parsed and sanitized by the client's own sanitizer and drawn in
a shadow host.

**A markdown or text comment anchors to a source line, or to a target's
span.** A reviewable markdown or text document draws as its rendered
targets: a paragraph or heading, one item of a list, one paragraph of a quote
(a table stays one target). Each carries the source span it came from and
owns the blank lines up to the next target.
Each rendered block carries one `+` button in the left margin at its first
line: the block is the section target, and its `+` is the line target, drawn
on hover or focus (and drawn always on a finger-driven surface). A press on
the target anchors at the block's first line with the block's source lines
captured as its context, capped at 12 - the blank lines it owns up to the
next target are not in it; a press on the `+` anchors at the line pressed,
with that line FIRST in its captured context, capped at 12 lines - the line
and the ones after it. The anchored identity line is what the viewer's
re-find scores: the first captured line, except that a markdown block
opening with a code fence (three backticks or three tildes) or a table
header is scored on its first content line - a fence's first non-blank code
line, a table's first body row - so a delimiter cannot tie blocks. The lines
after the anchored line are the outdated quote and display context and are
never scored. The anchor's `content_hash` hashes the first captured line -
the fence opener or table header for those blocks - with the same FNV-1a a
code anchor hashes its line with, and the server re-finds a document thread
by that hash across a revision; the viewer's re-find scores the anchored
identity line described above: the first content line for fence and table
blocks. The highlight is a neutral ground, never an accent bar, and the
`+` is a plain mark in the margin rather than a chip. The composer and the
open comment cards under a block start at the block's text start, its content
edge: at wide the block's 12px left padding cancels its -12px margin, so the
text starts at the inset, and on a phone the block's left padding equals the
inset. One shared inset (`--doc-text-inset`: `0px` above 760px for any pointer,
a wide coarse pointer such as a tablet included; `2.1rem` at 760px and below
on a fine pointer; `3rem` at 760px and below on a coarse pointer) applies to
the composer and the open cards only - a collapsed resolved marker
(`.rv-marker`) has no inset rule and starts at the content left at 760px and
below. The files
reader's blocks keep their own rules. A
plain-text document has no blocks, so each of its source lines is a comment
target of its own, drawn as the text it is, each with its own `+`.

**An HTML or SVG document is one self-contained static file, drawn
sanitized.** The viewer's own pipeline parses the source, pulls out every
`<style>` block, and runs a client-side DOMPurify allow-list over the body
(or the SVG root) before any node is drawn: scripts, `on*` handlers,
iframes, objects, embeds, forms and their controls, `link`, `base`, `meta`
refresh, `template`, `noscript` and SVG `foreignObject`, `use` and `image`
do not survive. The URI allow-list admits `http(s)`, base64 `data:image/`
sources and relative-looking starts, so a link whose scheme fails it
(`javascript:`, `vbscript:`, `data:text/html`, `mailto:`, `tel:` and the
like) loses its `href` and is reported as `active content removed`. Images
keep only base64 `data:image/` sources; absolute
`http(s)` links are kept and open in a new tab with `target="_blank"
rel="noopener noreferrer"`, while relative, fragment and
`data:image/...;base64` links that pass the allow-list lose their `href`
silently (a protocol-relative `//` link is reported as `remote fetch
blocked`), and an `href` outside an anchor keeps only a local
`#fragment`. Inline SVG and `data:` images survive, and an SVG `<title>` is
kept. In the HTML head, `charset`, `viewport` and `title` go silently;
active `link`, `base`, `meta http-equiv="refresh"`, `template` and
`noscript` go as active content. Attribute URL checks cover only the
URL-bearing and SVG presentation attributes (`href`, `src`, `xlink:href`,
`fill`, `stroke`, `filter`, `clip-path`, `mask`, `marker-start`,
`marker-mid`, `marker-end` and `cursor`), which drop any value that
fetches: `data:image/` and local `#fragment` references are allowed, while
a remote fetch or an active scheme is removed with its reason. No inline
`style` attribute survives to be checked: the allow-list carries none, so
every `style` attribute is removed as `active content removed` (below);
benign text carrying `url(` in an attribute outside that set (a `title`,
`alt`, `class`, `id` or `data-anchor`) is kept, and so is a quoted string
inside CSS. Every
removal except the extracted `<style>` block, namespace declarations, the
silent head chrome, comments, CDATA sections, processing instructions and an
inert link (a relative, fragment or `data:image/...;base64` `href` removed
silently) sets a quiet notice above the host -
`viewed as a static document;` followed by the deduplicated reasons
`scripts removed`, `active content removed`, `unsupported markup removed`
(for disallowed markup that is not active), `remote fetch blocked` and
`relative asset blocked`, joined with `, ` - and clean HTML or SVG draws no
notice.

Author CSS travels in `<style>` blocks: they are extracted, and the selector
and at-rule checks read a decoded scan view of the raw CSS - comments
deleted, quoted strings blanked under CSS string rules (a raw newline ends
the string before it, a backslash consumes one full escape), escapes decoded
- while the URL checks scan the raw CSS with the same token rules, and clean
author CSS is injected after the viewer's own styles as the author's own raw
text unchanged. The allow-list carries no `style` attribute, so inline style
attributes are removed as `active content removed` (not `unsupported markup
removed`). A dangerous construct drops the WHOLE author style
block rather than the offending declaration, with its notice reason:
`@import`, `@namespace`, a host-targeting selector (`:host`, `:host-context`,
`::part`, `::slotted`), a decoded literal backslash, a decoded comment
delimiter, or a quoted string whose decoded value contains LF, CR or FF is
`active content removed`, while `@font-face`, every `image-set(`,
`-webkit-image-set(`, `image(` and `src(` function whatever its target, and
any `url(` whose target is not a `data:` URI or a local `#fragment`, are
`remote fetch blocked`. The app style puts `contain: layout paint` on
`:host`. An interactive page (a mockup the reader drives, a live app, a
form) is a browser hand-off, not a document.

**The shadow host carries the app's tokens.** The host is a plain `div` with
an open shadow root, reused on every re-read: the root is adopted with
`attachShadow` when absent and its children are replaced, so a reply or edit
never throws on the same host. The app style comes first and maps the
document's tokens - `--doc-text` to `--text`, `--doc-muted` to `--muted`,
`--doc-line` to `--line`, `--doc-accent` to `--accent`, `--doc-bg` to
`--s1`, and the extended set to the rest of the theme: `--doc-s2` to `--s2`,
`--doc-s3` to `--s3`, `--doc-ctl` to `--ctl`, `--doc-dim` to `--dim`,
`--doc-ok` to `--ok`, `--doc-warn` to `--warn`, `--doc-bad` to `--bad`,
`--doc-blue` to `--blue`, `--doc-teal` to `--teal` and `--doc-violet` to
`--violet`. It starts from `all: initial` and sets the base type,
`overflow-wrap: anywhere`, `max-width: 100%` on `svg`, `img`, `pre` and
`table`, and the `[data-forge-active]` band: a `--doc-s2` background and a
4px `box-shadow` (a `--doc-s3` tint on a target that is one of, or nested
inside one of, the `d-tldr`, `d-callout`, `d-kpi`, `d-step`, `d-figure`,
`d-code` and `details` surfaces, the shadow
dropped on `tr`, `td` and `th`), with an SVG `rect[data-forge-band]` filled
from the same doc tokens. The viewer also writes the band as an inline
`!important` declaration on the marked HTML target, so an author stylesheet
cannot hide it. The design style follows, then author CSS, so an author rule
of equal or greater specificity wins wherever the viewer does not write an
`!important` declaration (the band is inline `!important`, so an author rule
cannot hide it). Every style is a `<style>` element built in the
client, so any CSP over this page must allow `style-src 'unsafe-inline'` for
it.

**The viewer ships a design layer for the `d-*` vocabulary.** The style stack
is the app style, then `DESIGN_STYLE`, then the author's CSS. The design
layer's selectors are class-only - every selector names a `.d-` class, with no
bare element selector, no `url(`, no `@import`, no host selector and no
backslash - so a document using none of the classes is unaffected by it, and
the layer passes the same style-safety checks as author CSS. Author CSS
follows it and wins at equal or greater specificity.

The vocabulary, every class styled from the theme tokens with zero author CSS:

| Class | Draws |
|---|---|
| `d-doc` | the document root: base type (`15px`, 1.6 line height, `overflow-wrap: anywhere`), prose (`p`, `li`) capped at 72ch, no outer padding |
| `d-kicker`, `d-lede`, `d-meta`, `d-pill` | the header band: a mono uppercase kicker label, a muted lede sentence, a row of pills (`on` for the active one) |
| `d-tldr`, `d-eyebrow`, `d-facts` | the summary band: prose beside a `<dl class="d-facts">` fact list, under a small mono uppercase eyebrow heading |
| `d-kpis`, `d-kpi` | stat tiles, each `d-kpi` carrying a `span.n` number and a `span.l` label |
| `d-section`, `d-claim` | a section under a 1px hairline top rule, with its one-line muted claim |
| `d-cols`, `d-callout` (`info`, `warn`, `decision`, `ok`), `d-steps`, `d-step`, `d-table`, `d-figure`, `d-code`, `d-tag` | the structured blocks: two columns, tinted callouts (`info` is the base style) with a coloured left rule and a mono uppercase `span.k` label, a numbered step grid (`span.n` number, `.t` title, `p` body), a table with mono uppercase headers, a diagram frame, a code block and an inline tag |
| `d-node`, `d-node-a`, `d-arrow`, `d-arrow-head`, `d-text`, `d-label` | the SVG diagram classes inside a `d-figure`: nodes, the accented node, arrows, arrowheads, text and labels |

The shipped `forge-document` skill sets the authoring convention for these
classes, and its `references/document-template.html` writes documents in
this vocabulary with no author CSS: a content section (not the header band or
the TLDR block) opens with a one-line `d-claim`, carries at least one
structured block (`d-kpis`, `d-callout`, `d-steps`, `d-cols`, `d-table`,
`d-figure` or `d-code`), and its prose paragraphs run two sentences or fewer.
An author stylesheet is optional and wins at equal or greater specificity
where it is set.

**An HTML or SVG comment anchors to an element, by a stable key and a quote
fallback.** Every section, paragraph, list item, figure, table and SVG `<g>`
or `<text>` a reader may comment on carries `data-anchor="<stable-slug>"`,
kept stable across revisions; an element's `id` works as a key when there is
no `data-anchor`:

```html
<section data-anchor="pricing">
  <h2 data-anchor="pricing-title">Pricing</h2>
  <p data-anchor="pricing-model">The model bills per seat.</p>
</section>
```

Targets are collected from the rendered DOM in document order: every
`[data-anchor]` and every element with an `id`, plus the auto leaves
(headings, paragraphs, list items, blockquotes, `pre`, `figcaption`,
`dt`/`dd`, table cells and captions, links and SVG `text`) that do not sit
inside a `[data-anchor]` ancestor; an auto leaf inside one is a target only
when it carries its own `data-anchor` or `id`. Capturing a press
stores `key` (`data-anchor` else `id`), the normalized element text as
`quote`, a `prefix` and `suffix` of up to 32 characters cut from the stream
of target quotes around it, the 1-based `occurrence` among same-quote
targets, the
display `label` (the preceding heading, else an anchored ancestor, else
`Document`, then ` · ` and the tag, e.g. `Pricing · p`), and a display-only
`path` from the host to the element (e.g. `article:nth-of-type(1) >
p[data-anchor="pricing-model"]`). The thread's `line` is the target ordinal
and `content_hash` keys the normalized key else the quote with the same
FNV-1a `anchorHash` a code anchor uses; the wire's `html` anchor carries the
rest, survives reply, edit and serialization, and is what the client places
the next revision against.

**For HTML and SVG the client places every thread against the rendered DOM.**
The server skips line placement for these kinds and returns `resolution:
null`; the viewer resolves each thread's stored `html` anchor itself. A
non-null stored key matches only an equal non-null key on a target, so a
kept key re-attaches even when the element's words changed. When several
targets share the stored key they are scored by prefix, suffix and
occurrence the same way: only a unique highest score places, and a tie
goes stale with `matches N places`. With no key
match the viewer falls back to the stored quote: one match places it,
several candidates are scored +1 each on prefix, suffix and occurrence and
only a unique highest score places it, and anything else goes stale with
its reason - `text not found`, `matches N places`, or `no HTML anchor on
this thread` for a thread carrying none. A thread placed at a different
ordinal than its stored line draws as moved, `moved from N` naming the
ordinal it was written at; a stale thread collects in the end section
`cannot be placed in this version of the document`, keeping its quote and
reason, its turns, its resolve and delete acts, marked `outdated` - never
dropped. The placement is re-measured live when the shadow content shifts in
place - a `details` fold toggled, a font or image loaded, a resize or a
content revision - so the rail cards and markers stay aligned with their
targets. **An HTML or SVG draft is anchored and placed the same way**: key
first, then the scored quote, so a draft placed at a different ordinal draws
`moved from N` in the rail or the bottom sheet, and one with nowhere to
draw collects in the end section marked `outdated` with its quote, the
reason, and its edit and delete acts - never dropped. A stale open or
addressed thread is marked `Outdated` in the review store through the same
status command a code review thread rides; a draft's echo - matched by
draft/thread id, and on HTML/SVG by id alone, so it may be stale or moved -
is neither drawn beside its draft row, nor collected in the end section, nor
marked outdated, while a pre-existing thread on the same target stays drawn
and counted.

**The margin marker, the selection pill and the composer are the HTML
comment chrome.** Every rendered target carries one margin marker: a `+`
button named `comment on <label>`, starting 4px past the target's right edge
and left-anchored there, vertically centred on the target's top edge. It is
a keyboard-reachable button, drawn hidden until its target carries the mark
and always on a coarse pointer at 44px, with no fade or transition; the main
column reserves the marker gutter (38px, 48px on a coarse pointer, 56px below
760px) so the markers stay inside the body and unclipped. One mark is drawn
at a time: a hovered comment card beats block or focus hover, which beats the
selected target (the composer's target or a card press). The mark is a soft
neutral band inside the shadow root (`data-forge-active`) - the `--doc-s2`
tint and a 4px box-shadow, `--doc-s3` on a target that is one of, or nested
inside one of, the `d-tldr`, `d-callout`, `d-kpi`, `d-step`, `d-figure`,
`d-code` and `details` surfaces, a table row
or cell taking the tint without the outer shadow - written as an inline
`!important` declaration so an author stylesheet cannot remove it, with the
app style carrying the same base band rules. On SVG the band is a rounded
`rect[data-forge-band]` inserted as the first child of the outermost root
`<svg>`, mapped from the target's `getBBox` through its element-to-root CTM
with 8px padding in root space, removed when the mark clears and skipped
when the target has a zero bbox or no usable geometry. The mark follows real
pointer movement: a `pointermove` whose client coordinates did not change
marks nothing, touch never creates hover, a canvas scroll, a pointer leave
on the document and a window blur clear the hover, and a marker's
`focusin`/`focusout` sets and clears it. A press on the target or on its
marker opens the composer anchored to that target - a press on a link with
an `href` is the link's and a press on a `<summary>` toggles its disclosure;
neither opens the composer. **Selecting text inside a rendered target raises
a `+ comment` pill above the selection**: a press opens the composer anchored
to the target containing the selection's start, and the pill clears when the
composer opens or the canvas scrolls; a press on the target while the
selection sits inside it leaves any composer as it was - shut when none was
open - because the pill owns that press. The composer floats in the document body's coordinates: its top
is 8px below the target's bottom, clamped inside the body (the body bottom
when the target draws no rect or the box would run past it), its left and
right edges are the main column's content-box edges, and it re-clamps as it
grows. Opening, cancelling, switching or growing the composer inserts no
spacer and changes no block position; writing a comment that places the first
card at the wide layout adds the 340px comments rail once - only with the
track open, so a rail closed from the bar's comment count stays closed -
narrowing the main column. At narrow widths
the same box opens at the top of the bottom comments sheet instead: the sheet
is fixed and the textarea focuses with `preventScroll`, and no reveal scroll
runs at narrow - the nearest reveal scroll is the wide floating composer's.
Its textarea is labelled `comment on <label>` with `comment on this part...`,
`comment`, `cancel` and the mic; Enter comments and Shift+Enter is a newline.
Focus enters on open and returns on cancel to the block's margin marker (a
block or pill press) or the marker itself (a marker press), and the canvas
keeps the reader's place: the composer takes focus
with `preventScroll`, and at the wide layout once placed it
scrolls into view once with `block: 'nearest'`, so switching targets
positions from the new target and never scrolls against a stale top. A
written comment is stored at once and drawn as a draft until the answer
files it.

**Escape closes one owner at a time.** In order: the edit box's own settings
panel; a live take the open composer owns; the composer's own dictation
settings panel; an open narrow sheet, which closes the composer at its top
on the first Escape and the sheet on the next; a live take on the seat; the
feedback box's settings panel; and any remaining composer - the wide floating
HTML composer, or the in-flow markdown and text box at either layout - whose
Escape closes it; the HTML composer clears its mark and returns focus to the
block's margin marker (a block or pill press) or the marker itself (a marker
press). A held Escape repeat is ignored.

**At the wide layout the cards draw in the 340px margin track (the comments
rail) only when comments exist; below 1100px they live in the bottom sheet.**
When the body's container is at least 1100px, the track is open (`trackOpen`)
and at least one thread or draft is placed, the layout is a `minmax(0, 1fr)
340px` grid: the shadow host in the main column and the rail beside it, a
hairline between them and the rail padded `30px 16px 40px 20px`. With no
comments the layout keeps the single-column `no-rail` width and draws no rail
- the 340px column is not reserved empty - and the same holds with the track
closed from the bar's comment count. The cards list in document order - a thread before a
draft at the same target - each thread with its turns, `moved from N`,
`resolve`, `edit` and `delete`, each draft with `moved from N`, `edit`,
`delete` and its `drafted` chip, and a resolved thread collapsed to its
marker with `reopen`/`collapse`. Each card sits at its anchor's top relative
to the rail and is clamped below the card before it with a 12px gap, so two
notes on one paragraph never overlap, and the cards and markers re-measure
when the content shifts in place. Hovering a card highlights its block
without scrolling; a card press highlights its target and scrolls it into
view; an anchor press highlights its card; the margin marker and the target
band follow the same single mark. Below 1100px the cards and the composer
live in the bottom comments sheet: the bar's `N comments` control opens the
fixed sheet listing every card, a block or marker press opens the composer at
the top of the sheet and opens the sheet without reflowing the document, and
`close`, Escape - closing the composer first, then the sheet - and hardware
Back all close it and return focus to the block's margin marker for a block
press, the marker itself for a marker press, the bar's comment count for a
press on that control (or the focusable shell when it is gone), or - for a
pill press, whose pill is gone with the selection - the bar's comment count
or the focusable shell; the composer cancel returns to the block's margin
marker (a block or pill press) or the marker itself (a marker press). A card
press in the sheet closes the sheet, opens any closed details hiding the
target, and marks and scrolls it. A thread or draft card whose target sits in
a closed `details` disclosure (or draws no rect) is listed all the same,
labelled `Show <label> on the page (hidden in this view)`, with a dashed muted
left edge: no margin marker draws for it, and a press opens any closed details
hiding it, marks the target and scrolls to it. A collapsed resolved thread on
such a target draws the same dashed edge and expanding it opens only the
thread (not the target).

**A wide block earns its own sideways door, not a sideways sheet.** The
canvas stays vertical: `svg`, `img`, `pre` and `table` cap at
`max-width: 100%`, and any `table` or `pre` whose `scrollWidth`
exceeds its `clientWidth` by more than a pixel is marked `data-forge-wide`
and gets a `scroll` button at its top-left corner, named `Scroll <label>
sideways` (the target's label, else the element's tag). A press scrolls that
block alone (`overflow-x: auto`); nothing else moves and the canvas's own
scroller never gains a horizontal axis. An `svg` root is not scrollable even
when its drawing overflows, so it never earns the door.

**A markdown or text thread re-anchors across a revision by its anchored
line's content score, then by block position.** The server places each
markdown or text doc thread against the document it is read with, and a
`placed` server landing in range crosses on the read as the thread's
`resolution` and places the thread; an outdated, out-of-range or absent
landing falls to the viewer's re-anchor against the rendered rows itself. A
row is one rendered block (a paragraph, heading, list item or quote
paragraph) or one line of a plain-text document, with its source-line span
(`row.line` to `row.end`): a block row's span reaches the line before the
next block (or the document's last line), owning the intervening blank
lines; a document whose first block starts after line 1 carries a leading
blank-lines row from line 1 to the line before the first block, and an
all-blank document is one raw row over all its lines. Each row is scored on
the thread's anchored identity line only - the first captured line, except
that a markdown block opening with a code fence (three backticks or three
tildes) or a table header is scored on its first content line: a fence's
first non-blank code line, or a table's first body row, so a delimiter
cannot tie blocks. The anchor's `content_hash` is separate: it hashes the
first captured line - the fence opener or table header for those blocks -
and the server re-finds a document thread by that hash across a revision,
not by the scored identity. The captured lines after the anchored line are
the outdated quote and display context and are never scored against a row. The identity is normalized - trimmed, whitespace
collapsed, lowercased: `exact` is `1` when the normalized identity equals
one of the row's normalized source lines, and `dice` is the raw, unrounded
Dice score over the word tokens of the identity against the row's source
lines joined by a space, where a word token is a lowercased run of letters
and numbers (`[\p{L}\p{N}]+`). A row qualifies at `exact >= 1` or
`dice >= 0.5`. Two rows matching the anchored line exactly tie - ambiguous
whether in range or past the end, and block length never picks; otherwise the
unique top by `(exact, dice)` places at the row's first line (`row.line`),
recording `moved from N` when that line differs from the recorded line. A
content match may place a thread whose recorded line is past the last line
when its block moved earlier. With no qualifying row, the row whose span
contains the recorded line places the thread at the row's first line (not
stale), naming `moved from N` when that line differs from the recorded line.
A top tie - an exact tie or a tie by `(exact, dice)` - in range stays
`outdated` at the recorded line, and a top tie past the last line, or a
recorded line past the last line with no qualifying row, collects in the
end section with the reason said in words - `line N is past this version's M
lines` - never positionally and never dropped. A moved thread draws at its new line with
`moved from N` and the reply intact; `outdated` is only for a content tie or
an anchor past the end with no content match. A thread a landing or re-anchor
moved is not drift: it still sits at a line, and the viewer leaves its store
status alone. An open or addressed thread still stale after re-anchoring - a
content tie, or an unplaceable anchor - has drifted, and the viewer writes
the review store's `Outdated` status through the same status command a code
review thread rides, so the review record reads what the reader sees. A
markdown or text read carrying no landing (`resolution: null`, as an older
server returns) is not drift, so the viewer leaves its store status alone;
for HTML and SVG the server's resolution is always null, so the client's
own failed placement is the drift that marks the thread `Outdated` in the
store. `open`, `addressed`, `resolved` and
`outdated` are the review store's four states (see [the review
page](./review.md)). A draft-held echo is neither drawn nor marked while its
draft row stands in, and a draft whose line no row holds draws only as its
echo.

**A comment's words render as markdown, through the chat's own renderer** -
the same `Prose` the review page's turns draw with, the author's lines kept:
a comment carrying backticks or an emphasis reads here the way it reads in
the conversation. Every turn of a thread is drawn with `ThreadTurn`, so the
round chip and the edit act are the review page's own.

**The drafts outlive the viewer.** Unsent comments are held per document,
module-wide, so a second hand-off that raises another document does not take
the first's unsent comments with it - they wait in their own scope until an
answer files them.

**The comment box and the feedback box dictate, the way the composer's
does.** The comment box wears the composer's own mic control, and the
feedback box does too: a press starts or ends a take; a hold (or Shift+Enter
on the focused mic) opens the dictation settings panel for that box; and the
take's bar takes the box's own line while the take runs. A line a take
leaves draws in the box that began it and never in another box: the
feedback boxes draw their opening line and a take's line in the status line
above their row - a failed take's sentence, a refused mic press's sentence
(a press is refused while another take already holds the microphone, on
this or another seat - the busy sentence) or a landed take's truncation
warning (`this is what fitted · part of the take is missing`, when it hit
the configured recording cap
([`[dictate] max_capture_minutes`](../../configuration.md#dictate)), part of
the take ran out of decode budget or stopped on a repetition loop, or the
engine failed after some of the take's words had landed); while any box's
failed or refused line stands it takes the page's one status slot and hides
a record notice (a landed warning or a take's line) in the other boxes until
it clears; the block composer
draws its line in its own `.doc-dictateline` and an edit take's in its
`.rv-dictateline`, both below their acts; the opening line is the feedback
boxes' only and wins while that box's own microphone opens (a repeat take in
the same box shows the opening line, not the standing warning). A refused
`done` filing draws its `.doc-said` sentence above the box instead.
When the take settles, the words are appended to the end of the box that began it, read
off the seat's record. A dictation take whose comment box closed or moved
before its words landed - a take the reader submitted, finished with the
mic; an unsubmitted take is cancelled when its box closes or moves - reopens
the composer on the target the take began on, resolved against the current
revision: for HTML and SVG by the target's captured anchor, for markdown and
text by the taken line's row and source text. A composer still open on that
resolved target is kept as it stands, with the words appended; a composer
open on another target is replaced by the take's box, its typed text
discarded so the other box's words are not filed against the take's target.
A target a revision removed or left ambiguous drops the take's binding
explicitly - the words are dropped and not appended, and no composer is
reopened for it. The edit and feedback boxes are not reopened: a take begun
in the edit box still lands in the page's edit draft after that box closes.
An open edit box shows its words appended; with no edit box open they sit in
the page's edit draft and are not drawn anywhere, and opening another edit
box starts from its own text, replacing the draft. A take begun at the
feedback box lands in its note. Words from a take this page did
not begin - another view's take, or one from before a reload - are not
placed here at all. The push-to-talk key is honoured while a box is open,
the same press and release the composer's box reads.

**One feedback box is the summary and the note.** A single box sits when a
hand-off is parked - the docked deck, the shared `HandoffAsk`, with the reason
row above the box - or when a deep link has a review to file: on a deep link
the box (its take card replacing it while a take runs) stacks above the
`done (n)` row once a draft waits, with its status line above the box's
row, and the mic sits at the far end of the done row, with no hint line
(there is no send feedback to require words);
the done button stands disabled while a take owns the box. On a parked
hand-off its words ride the submit, when the drafts file a round, as the
round's summary (`submit_review`'s `summary`), and the
`answer_document_hand_off` as the note, so the reader's words reach
the agent on approve or send feedback - and on a **Not now** with words, as
a prompt under the answer before the decline. On a deep link the box's
words ride only the submit, as the round's summary (`submit_review`'s
`summary`), never an answer. Approve may go with it empty; send feedback
requires words, and the row says so in a hint under the box - an empty
press turns that hint into the warning and keeps the button in the tab
order. While an answer is
sending the pressed button says `approving...` or `sending...`, both disable,
and **Not now** disables too while an answer is in flight; a refused answer
draws its words in the deck's line and the buttons live again, with the
drafts and any filed review kept for the retry.

**The done files the review and leaves on a deep link.** `done (n)` submits
the drafted threads as one round through the same command a code review
uses, under the document's scope (`doc:<path>`), stamped with the asking
seat as the origin - and then holds the finish line for the short
confirmation beat before returning to the session, with no call to
answer. **The review page's finish is the model** for the line it leaves:
the same one-line `prompt_under` nudge - a prompt sent into the reviewed
seat's chat under the round - that [the review page's finish](./review.md)
sends when
it seals a round (`Review #N ready - scope <branch>. Read it back under that
scope.`), sent here as `Review #N ready on the document - scope doc:<path>.
Read it back under that scope.` - so the reader sees the line in the
conversation and the agent hears it. The line names no review tool and
promises no answer that follows. A refusal files nothing and answers nothing: a deep link has
no call to leave parked, the refusal's words are what the page draws, the
drafts stay where they were, and the `done (n)` row stays to press again.
A refused deep-link read whose route's `doc:<path>` scope holds drafts still
draws the feedback box and `done (n)` row, and done files those drafts under
that scope; a refused deep-link read with no drafts still draws the `done`
row with no count, and done sends no command and returns to the session.

## The states the page can be in

- **The ask waiting**: the dock's shared hand-off card, ahead of the other
  prompts the way the seat's own read orders them; a resolution from another
  view clears it. The seat's own mark is the ask's too - the rail reads it as
  needs-you ("a document hand-off is waiting"), and the seat's activity mark
  is Attention while it waits, exactly like a permission or a question.
- **Markdown**: rendered with the chat's renderer - raw HTML never reaches
  the page, and HTML documents never go through this renderer - as its
  rendered targets, in the full-window canvas.
- **The shell**: the shared hand-off bar at the top (`document hand-off ·
  <name>` from an ask's Open, `document · <name>` on a deep link, the path as
  its subtitle), the canvas filling the window between with its own scroll,
  and the bottom slot. The canvas is full-bleed: no centred 1400px column,
  no outer margin and no rounded card; prose is capped at a reading measure
  and structured blocks span the column. A PDF takes the window.
- **A readable markdown or text document**: its rendered targets, each one a
  comment target with a `+` in the left margin at its first line shown on
  hover or focus, its open comment cards and drafts placed under their
  targets at the block text start (the block's content edge; only the composer
  and the open `.doc-note` cards take the inset, while a collapsed resolved
  marker has no inset rule and starts at the content left at 760px and
  below), the composer opening in the flow at the block text start, its draft
  echo suppressed and the draft row standing in - a cold open included, which
  draws the same body a hand-off's Open does.
- **A comment being written**: the composer opens at the anchor - floating
  under its block for HTML and SVG, in the flow at the block text start for
  markdown and text - with its own comment and cancel pair and its mic; a
  written comment draws as `drafted` until an answer files it.
- **A take running**: the take's bar takes the box's own line - the
  composer's own reading, `ready`, `recording` and `transcribing` - and the
  words land at the end of the box when the take settles. In the deck the
  take's card replaces the box and the answer buttons are hidden while its
  feedback take runs.
- **The microphone opening**: a slow open draws `opening the microphone...`
  in the deck's line and the answers wait while it opens.
- **An answer sending**: pressing **Approve** or **send feedback** relabels
  that button `approving...` or `sending...`, and all three answer buttons
  disable while the round files and the call is answered; pressing **Not
  now** draws `sending...` in the deck's line while the three buttons stay
  disabled. After a settled **Approve**, **send feedback** or the deep
  link's `done`, the viewer holds the finish line for a short confirmation
  beat (1.2 s) and then returns to the session; **Not now** holds its
  `sending...` line for the same beat before returning.
- **A new parked ask replaces the deck**: a new hand-off parking in the
  viewer resets the deck to its own reason and an empty note, with its answers
  live at once; the old ask's refusal, deck line, finish line, filed review
  and pending answer are cleared, any unsubmitted feedback take is cancelled,
  and any running beat - the **Not now** hold or the confirmation beat - is
  cut. A press still crossing for the old ask drops its continuation: no
  further answer for the old ask goes out,
  no refusal or confirmation draws over the new deck, and it never answers the
  new ask - though a filing the old press made stands, its drafts cleared and
  the review-ready line still sent.
- **A refused answer**: the core's own words in the deck's line and all three
  buttons live again. A refused FILING keeps the drafts exactly where they
  were; a refused answer after the filing keeps the review it filed and its
  id, so the next press still names it.
- **Approved**: `approved - review left (R{n}) - the agent has it.`
- **Sent back**: `sent back - review left (R{n}) - the agent has it.`
- **Done (a deep link)**: `done - review left (R{n}).`, held for the short
  confirmation beat before the viewer returns to the session.
- **A finish with no review**: when nothing was commented the
  ` - review left (R{n})` clause is absent: `approved - the agent has it.`,
  `sent back - the agent has it.` or `done.`.
- **A resolved thread**: on markdown and text its card collapses to the
  shared `ResolvedMarker` line (the first comment's words and where it sits)
  inline under its block; on HTML and SVG it collapses to that marker in the
  rail or the bottom sheet. A press opens the full thread, where `reopen` and
  `collapse` sit.
- **A moved thread**: drawn at its new line with `moved from N` beside its
  mark, the agent's reply still in the thread - a markdown or text thread
  re-anchored by its anchored identity line's content score then block
  position after an agent edit, or placed by the server's landing, and an
  HTML or SVG thread placed by key then scored quote.
- **An edited markdown or text thread**: a thread on a block the agent
  revised re-anchors onto that block by its anchored identity line's content
  score, or onto the row whose source span contains its recorded line (at
  the row's first line), and draws with its reply and no `outdated` tag; the
  viewer writes no `Outdated` status for it.
- **An outdated thread**: for markdown and text, only a thread whose
  anchored identity line's content score ties in range (an exact tie or a
  tie by `(exact, dice)`), drawn at its captured line marked `outdated` with
  its captured lines kept; one whose recorded line is past the end and
  matches no row collects in the end section.
- **A thread with nowhere to draw**: for markdown and text, a thread whose
  recorded line is past the last line with no content match (or a top tie
  past the last line) draws in its own section at the document's end with
  its captured lines and the sentence naming the line it was written at and
  how many this version has (`line N is past this version's M lines`); for
  HTML and SVG, an unplaced thread or draft draws in the same end section
  with its quote and the reason in words (`text not found`, `matches N
  places`, `no HTML anchor on this thread`).
- **Plain text**: each source line is one comment target with its own `+`,
  wrapped to the canvas width and drawn as plain text; markup in it stays
  text.
- **A PDF**: the platform's embed over a blob of the bytes, sized to the
  window. On the phone, pdf.js renders each page to a canvas at the column's
  width; a failure in that render draws its own line rather than an empty
  page.
- **Reviewable HTML**: the sanitized document inside the open shadow host,
  its targets carrying the single soft neutral band and the margin markers
  (instant, no fade), the selection pill above a selection, the composer
  floating under its anchor in the document body's coordinates at wide or at
  the top of the bottom sheet at narrow, the 340px comments rail only when
  comments exist at wide, and the bar's `N comments` control opening the
  bottom comments sheet at narrow; a thread that moves draws at its new
  target with `moved from N`, and a resolved one collapses to its marker. A
  clean document draws no notice.
- **Reviewable SVG**: the same sanitized shadow render with one `<svg>` root
  drawn; SVG `text` and anchored groups are comment targets, the markers,
  rail and bottom sheet draw the same, a marked SVG target's band is a
  rounded `data-forge-band` rect behind it as the first child of the
  outermost root `<svg>`, and the viewport and shapes keep their attributes.
- **Read-only HTML**: the sanitized shadow render with no comment chrome -
  no margin markers, selection pill, composer, rail or bottom sheet -
  when an answer carries `reviewable: false`, with the stripped notice above
  it when anything was removed. The server reports every HTML read
  `reviewable: true`, deep links included, so the current server never
  answers this state; the viewer keeps the branch for an answer that carries
  `reviewable: false`.
- **Read-only SVG**: the same sanitized shadow render with one `<svg>` root
  and no comment chrome when an answer carries `reviewable: false`, with the
  stripped notice above it when anything was removed. The server reports
  every SVG read `reviewable: true`, deep links included, so the current
  server never answers this state; the viewer keeps the branch for an answer
  that carries `reviewable: false`.
- **A sanitized notice**: `viewed as a static document; scripts removed`
  above the host - or the reasons the sanitizer recorded, joined with `, `
  (`scripts removed`, `active content removed`, `unsupported markup removed`,
  `remote fetch blocked`, `relative asset blocked`); clean HTML and SVG draw
  no notice.
- **A relative-asset notice**: a sibling image or other relative asset is
  blocked: `viewed as a static document; relative asset blocked`, and the
  image's `src` is gone while its alt text stays.
- **An SVG refusal**: a standalone `.svg` with no `<svg>` root draws `This
  .svg document has no <svg> root, so it cannot be drawn.` and one whose
  markup does not parse draws `This .svg document could not be parsed, so it
  cannot be drawn.`; no host is attached, nothing paints, and the bottom slot
  still draws (the deck for a parked call, or the `done` row on a deep link).
- **The margin track at a wide layout**: the 340px comments rail beside the
  host renders only when at least one thread or draft is placed and the
  track is open, listing the cards in document order; with no comments, or
  with the track closed from the bar's comment count, the layout takes
  the single-column state and draws no rail. Hovering a card highlights its
  block without scrolling, a card press highlights the target and scrolls it
  into view, an anchor press highlights its card, and no sheet opens; the
  cards and markers re-measure when the content shifts in place.
- **A card for a hidden target**: a target inside a closed details
  disclosure (or one that draws no rect) draws no margin marker, and its
  rail or sheet card is still listed: a thread or draft card is
  labelled `Show <label> on the page (hidden in this view)` with a dashed
  muted left edge, and a press opens any closed details hiding it, marks the
  target and scrolls to it. A collapsed resolved thread on such a target
  draws the same dashed edge and expanding it opens only the thread (not the
  target). The bar count includes it, resolved threads included.
- **The bottom comments sheet at a narrow layout**: when the body's container
  is below 1100px - the `.doc-body` `@container` query, not the window - the
  bar's `N comments` control opens and closes a fixed bottom sheet listing
  every card in document order (a thread before a draft at the same target),
  while a block or marker press opens the sheet filtered to that target's
  cards with the composer at its top, without reflowing the document; the
  sheet's head row names its own list's count (`N comment` / `N comments`)
  on the left and `close` on the right, then the composer when one is open,
  then the cards. `close`, Escape - closing the composer first, then the
  sheet - and hardware Back close it and return focus to the block's margin
  marker for a block press, the marker itself for a marker press, the bar's
  comment count for a press on that control (or the focusable shell when it
  is gone), or - for a pill press, whose pill is gone with the selection -
  the bar's comment count or the focusable shell; the composer cancel returns
  to the block's margin marker (a block or pill press) or the marker itself
  (a marker press); a card press (or Enter or Space on it) closes the sheet,
  opens any closed details hiding the target, and marks and scrolls it;
  hovering a card never scrolls.
- **A moved HTML or SVG thread**: drawn in the rail or the bottom sheet
  with `moved from N` when its key or quote placed at a different ordinal,
  its turns intact and its margin marker at the new target.
- **A moved HTML or SVG draft**: drawn in the rail or the bottom sheet at
  the target its key or quote re-found, with `moved from N` when that ordinal
  differs from the one it was written on, and its marker at the new target.
- **An outdated HTML or SVG thread**: an unplaced thread draws in the
  `cannot be placed in this version of the document` end section, marked
  `outdated`, keeping its quote and the reason (`text not found`, `matches 2
  places`, `no HTML anchor on this thread`); it is never dropped and is
  marked `Outdated` in the store unless a draft row covers it.
- **An outdated HTML or SVG draft**: an unplaced draft draws in the same
  `cannot be placed in this version of the document` end section, marked
  `outdated`, keeping its quote, the reason (`text not found` or `matches N
  places`), and its edit and delete acts; it is never dropped and is not
  marked `Outdated` in the store.
- **A wide block**: a `table` or `pre` wider than its column draws
  the `scroll` button named `Scroll <label> sideways`; a press scrolls that
  block alone.
- **An HTML composer**: floating in the document body's coordinates 8px
  below its target and clamped inside the body at wide, or at the top of the
  bottom comments sheet at narrow; opening, cancelling, switching or growing
  it inserts no spacer and changes no block position, and writing a comment
  that places the first card at the wide layout adds the 340px comments rail
  once - only with the track open, so a rail closed from the bar's comment
  count stays closed - narrowing the main column: `comment on this part...`
  with `comment`, `cancel` and the mic; it re-clamps when it grows, Escape closes it and
  clears its mark (after any take or settings panel it owns), and a written
  comment draws as `drafted` in the rail, the bottom sheet or the end section
  until an answer files it.
  A press on a link inside the document is the link's and a press on a
  `<summary>` toggles its disclosure; neither opens a composer.
- **The feedback box**: `feedback on the document...` with `Approve`, `send
  feedback` and `Not now` in the bottom deck while a call is parked; on a
  deep link with drafts, the same box (with its take card replacing it while
  a take runs) stacks above the `done (n)` row, with the mic at the far end
  of the done row, no hint line and no answer buttons; the done button stands
  disabled while a take owns the box. The feedback box draws its status line
  above the row - the opening line, a failed take's sentence, a refused mic
  press's sentence (refused while another take already holds the microphone,
  on this or another seat), or a landed take's truncation warning
  (`this is what fitted · part of the take is missing`); a refused `done`
  filing draws its `.doc-said` sentence above the box instead; the block
  composer and the edit box draw a take's line in their own `.doc-dictateline`
  and `.rv-dictateline` below their acts, and a line a take leaves is drawn
  only in the box that began it. A take's failed or refused line clears when
  its box closes, when a new take starts, or when the ask or document it
  belonged to resets (a parked deck's line stays with the deck across a
  document change); a landed take's truncation warning draws in the box that
  received the landing while the seat's record still carries that notice: a
  later take starting clears the record notice (so a started repeat take
  that is cancelled leaves the box's words without the warning), a later
  take's own landing replaces it, that box closing clears it, an ask reset
  clears a feedback box's warning (the composer and edit boxes belong to the
  document and keep theirs across an ask change), and a document reset
  clears a deep-link feedback box's warning and the composer's and edit
  box's, while a parked deck keeps its warning across a document change.
  While any box's failed or refused line stands it takes
  the page's one status slot and hides a record notice (a landed warning or
  a take's line) in the other boxes until it clears.
- **Any other kind**: named as itself - `This is a .rs document; the viewer
  draws HTML, SVG, markdown, PDFs and text.` - and a name with no extension
  says `This document has no extension, and the viewer draws HTML, SVG,
  markdown, PDFs and text.` instead.
- **No bytes**: `The document is empty.`, before any kind is drawn.
- **A refusal**: each its own line, straight from the server's sentence -
  and the parked deck still draws for a parked call, so a refused read
  returns like any other state; a refused deep-link read whose route's
  `doc:<path>` scope holds drafts still draws the feedback box and `done (n)`
  row, and done files those drafts under that scope; a refused deep-link read
  with no drafts still draws the `done` row with no count, and done sends no
  command and returns to the session.
- **A read that could not be sent**: the connection is down, in the page's
  own words - a silence that reads as still loading is worse.
- **A connection that dropped mid-read**: the reopen asks again rather than
  leaving the page opening for good.

## The pieces it takes from the pages beside it

- The waiting line, a `p.pending` paragraph this viewer draws for its loading
  state: `Opening <path>...` while the read is out; its refusals draw a
  `p.doc-said` paragraph.
- `Prose`, `renderProse` and `renderProseTargets` are the chat's own: one
  markdown upstream (`markdown-it`, raw HTML off), one set of `.prose`
  rules, so a document and a quote from one render alike - and the targets a
  comment anchors to are rendered by the same instance the body is.
- The HTML and SVG path is the viewer's own: `client/src/doc/html.ts` holds
  the DOMPurify sanitizer, the app and design styles (the soft neutral band,
  and `markSvgBand`'s rounded `data-forge-band` geometry mapped through the
  element-to-root CTM), the shadow-host adoption, the target index, anchor
  capture, client placement and the wide-block candidates; the drawing is a
  plain open `ShadowRoot`, not a Svelte component.
- The comment path is the review page's own: `upsertCommand`,
  `submitCommand` and `statusCommand` from `review/write`, and `ThreadTurn`
  for every turn - one writer, one vocabulary, so a doc comment and a code
  comment are one kind of thing on the wire. The markdown and text placement
  (`placeThreads`: anchored-identity-line content score then block position) lives in
  `client/src/doc/comments.ts`.
- The dictation pieces are the composer's own: the `Dictation` take, the
  `DictateControl` mic, the `TakeCard` bar, the `DictationPanel` and the
  `Landing` memory, all under `composer/` - one microphone, one take, one
  reading of what a take is doing, shared with every box that takes typing.
- The bar, the deck and the dock card are the shared hand-off family's own:
  `HandoffBar` and `HandoffAsk` from `client/src/handoff/`, the same
  components the browser and terminal surfaces wear, and the dock's one
  `HandoffCard` for the ask before the viewer opens.
- The call's own chat row draws under the **documents** family: a forge tool
  name is `<family>__<verb>`, so `documents__hand_off` carries the `documents`
  family and draws the family's `handed the reader <name>` card - the file's
  leaf name - with the answer prose beside it. A transcript recorded before
  forge's tools became bare names carries the legacy
  `mcp__forge__documents__hand_off` spelling, which the client resolves to
  the same family and card.
- The page's own classes are `doc-*` under a `.doc-page` scope - the HTML and
  SVG path adds `doc-html-*` - and the designed document's classes are the
  viewer-shipped `d-*` vocabulary.

## The widths

**The viewer is a full-window shell.** `.doc-shell` is a flex column at
`100dvh` with the bar, the canvas and the bottom slot stacked; the canvas is
its own scroller (`flex: 1 1 auto`, `min-height: 0`) wearing the theme's one
scrollbar skin, its corner included. The canvas is full-bleed: no centred
1400px column, no outer margin and no rounded card. `.doc-body` stays the
inline-size container the wide layout and the client's measurement read;
padding has one owner per kind - markdown and text take `30px 38px 40px` on
the canvas body; HTML and SVG keep `.doc-html-body` at padding `0` and take
`30px 38px 40px` on `.doc-html-main` (with the marker gutter on the right)
and `30px 16px 40px 20px` on the track, so nothing gets double padding.
Running prose (`p`, `li`) is capped at `72ch`; headings, tables, code
fences, callouts and the other structured blocks span the content column.
The chat's own table rule stacks a table when its container is narrower than
760px; above that a table draws as a table. At 760px and below the markdown
and text canvas body takes `28px 20px 30px`, while `.doc-html-main` takes
`28px 56px 30px 20px` (a 20px left gutter and a 56px marker gutter) and
`.doc-html-body` keeps padding `0`; long tokens wrap (`anywhere`) - the
canvas has no sideways scroller and this page brings none.

**Markdown and text share one composer inset.** The composer and the open
comment cards under a markdown or text block start at the block's text start,
its content edge: at wide the block's 12px left padding cancels its -12px
margin, so the text starts at the inset, and on a phone the block's left
padding equals the inset. A shared `--doc-text-inset` on `.doc-blocks` is
`0px` above 760px for any pointer, a wide coarse pointer such as a tablet
included; `2.1rem` at 760px and below on a fine pointer; and `3rem` at 760px
and below on a coarse pointer; only the composer and the open `.doc-note`
cards take the inset - a collapsed resolved marker (`.rv-marker`) has no
inset rule and starts at the content left at 760px and below; the files
reader's blocks are unchanged.

**The HTML layout breaks on the body's container, not the window.**
`.doc-html-layout` is one column until `@container (min-width: 1100px)`,
where, with the track open (`trackOpen`) and at least one placed card (the
rail renders only when comments exist), it becomes `minmax(0, 1fr) 340px`:
the shadow host takes the main column and the track sits beside it with a
hairline left edge, padded `30px 16px 40px 20px`. The track mounts only when
the layout is wide, the track is open, and at least one thread or draft is
placed: with no comments, or with the track closed from the bar's comment
count, the layout takes `.no-rail` and one full-width column, and no track is
drawn. The main column always reserves the marker gutter
(`--doc-marker-gutter`: 38px at a fine pointer, 48px under
`@media (pointer: coarse)`); at 760px and below it takes
`28px 56px 30px 20px` (20px left gutter, 56px marker gutter) while
`.doc-html-body` keeps padding `0`, so the markers past a target's right
edge stay inside the body and unclipped.
Below the breakpoint the rail is hidden and the cards and composer live in
the bottom comments sheet: the bar's comments control opens the sheet, capped
at `70dvh` and scrolling itself, and a block or marker press opens the
composer at its top without reflowing the document. The notice sits above
the host; the overlay spans the body (`inset: 0`) so the markers, selection
pill, floating composer and sideways door land in the body's own
coordinates. Inside the shadow host, `svg`, `img`, `pre` and `table` cap at
`100%`, and a `table` or `pre` that still outgrows its column takes the
`scroll` door rather than widening the canvas.

## Touch

Every control the page carries takes the 44px target under
`@media (pointer: coarse)`: a rendered target (the section comment target),
the `+` at the block's first line (the line comment target), the composer's comment
and cancel pair, the margin markers, the selection pill, the sideways
`scroll` door, the answer buttons and the one done. Nothing lives on hover
alone: the `+` is drawn always on a finger-driven surface, the target's own
press opens the section composer, the `+`'s press comments on that line, and
the keyboard reaches both with a focus and Enter. On an HTML or SVG document
the margin markers, the selection pill and the sideways `scroll` door join
the 44px floor (`min-height` and `min-width` 44px; the markers and `scroll`
doors are 44x44 and drawn always for a finger). On a fine pointer the
markers are 24x24px, starting 4px outside the target's right edge and
left-anchored there, vertically centred on the target's top edge; the main
column reserves the matching gutter. Below 760px the main column reserves a 56px right gutter, keeping the markers
inside the body and unclipped. The wide-block `scroll` door keeps its own behaviour
and placement at the block's top-left corner. The composer's `comment` and
`cancel` pair, the answer and done buttons, the deck's controls and the
sheet's `close` control carry the same floor. The bottom comments sheet is
pushed onto history so hardware Back closes it; the close button and Escape
do too, Escape closing a composer at the top of the sheet first, and focus
returns to the block's margin marker for a block press, the marker itself
for a marker press, the bar's comment count for a press on that control (or
the focusable shell when it is gone), and - for a pill press, whose pill is
gone with the selection - the bar's comment count or the focusable shell. At
the narrow layout a block or marker press opens the composer at the top of
the bottom sheet with focus in its textarea, and cancel or Escape returns
focus to the block's margin marker (a block or pill press) or the marker
itself (a marker press).
The margin markers are
buttons named for their target, reached in the tab order, with Enter or
Space opening the composer on that target; cards are focusable groups whose
Enter or Space highlights and scrolls their anchor, with their inner acts on
their own buttons. The read-only states carry only the bottom slot - the
deck for a parked call, or the `done` row on a deep link (the platform PDF
viewer's own chrome is the viewer's); a read-only HTML or SVG document
draws no comment doors at all.
