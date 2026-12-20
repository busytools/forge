# A document

The viewer a handed document opens on: markdown, HTML, SVG, a PDF or plain
text, drawn in the client's own viewer rather than in the conversation. An
agent hands a document with `documents__hand_off` and the hand-off arrives
as an **ask** in
the composer's dock - the document's resolved path, and two verbs, **Open**
and **Not now**. Open lands on the viewer's own address; a link back to the
document - a review thread's deep link, an address kept - reopens it exactly
where it was. The drawing it is held against is
[web-document.html](./web-document.html), beside this page.

It lives at `/doc/{org}/{project}/{label}/{path...}`, with the document's
resolved absolute path as the trailing segments: **the document IS the
address**, so a hand-off and a deep link spell one. `reviewable` and the
parked call's id ride the ask's Open into the route rather than the address
itself - an address read back from the URL carries neither, and a
deep-linked viewer has no parked call to release. Neither changes what the
page draws: the read answers whether the DOCUMENT is reviewable, so a cold
open draws the same body a hand-off's Open does, and the parked call is the
only thing the hand-off adds. The page draws no header: the tab names the
file, and the document is the whole of what is on screen.

A readable markdown, text, HTML or SVG document draws as its rendered
targets and can carry comments, whoever opened it. HTML and SVG documents
draw sanitized in a shadow host and are reviewable like Markdown; an HTML
document never goes through the Markdown renderer. The read's `reviewable`
flag follows the hand-off's commentable set rather than the chrome the
viewer draws: it is true for markdown, text, HTML, SVG and a commentable
code extension - an extension in `crates/forge-env/src/documents.rs`'s
`TEXT_EXTENSIONS` list: `rs`, `ts`, `mts`, `cts`, `tsx`, `js`, `mjs`, `cjs`,
`jsx`, `svelte`, `py`, `go`, `json`, `toml`, `yaml`, `yml`, `sh`, `bash`,
`zsh`, `css`, `xml`, `sql`, `kt`, `kts`, `ini` (the list also carries `md`,
`markdown` and `txt`). The viewer draws comment targets and comment chrome
only for markdown, text, HTML and SVG: any other kind, a commentable code
extension included, draws read-only as the unrendered line - `This is a
.rs document; the viewer draws HTML, SVG, markdown, PDFs and text.` (the
path's own extension in place of `.rs`), or `This document has no extension,
and the viewer draws HTML, SVG, markdown, PDFs and text.` when the path
carries no extension. A PDF opens read-only, with no comment affordance
anywhere.

## What it draws

| Region                | Shows                                                                                                                                                                                                                                                       | Read from                                                                                                                    |
| --------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------- |
| The ask               | the dock's card: `document hand-off`, the resolved path, **Open** and **Not now**                                                                                                                                                                           | the `document_hand_off_pending` update (and the seat's `pending_asks` read, for a client that attached while the ask waited) |
| The document          | markdown rendered by the chat's own renderer; plain text as text; HTML and SVG sanitized into an open shadow host; a PDF in the surface's own viewer; any other kind named as itself                                                                        | the `document_read` answer: `document_kind` and the bytes                                                                    |
| A readable markdown or text document | its rendered targets - a paragraph or heading, one item of a list, one paragraph of a quote - each one a comment target with a `+` on its own line revealed on hover or focus                                                    | the answer's `threads` and the page's own drafts                                                                             |
| An HTML document | one self-contained static file, parsed and sanitized, drawn inside an open shadow root in `.doc-body`: `<style>` blocks and inline SVG kept, scripts and active content removed; a reviewable one adds the targets, badges, doors and rail or panel, and a read-only one draws the same body with no comment chrome | the `document_read` answer: `document_kind` `html`, the bytes and the `threads` |
| An SVG document | one self-contained `.svg` parsed as XML and sanitized, with a single `<svg>` root drawn inside the same shadow host; SVG `text` and anchored groups are targets; a rootless or malformed file draws its refusal and attaches no host | the `document_read` answer: `document_kind` `svg`, the bytes and the `threads` |
| An HTML or SVG target | every `[data-anchor]`, every element with an `id`, and the auto leaves (headings, paragraphs, list items, blockquotes, `pre`, `figcaption`, `dt`/`dd`, table cells and captions, links and SVG `text`) unless inside a `[data-anchor]` ancestor; hover or focus draws the `data-forge-active` outline and the `+` door, and a press on the target or its `+` opens the composer under the host, anchored to that element (a press on a link with an `href` is the link's and a press on a `<summary>` toggles its disclosure; neither opens the composer) | the rendered shadow DOM and the target's captured anchor |
| Numbered badges | one button per target holding at least one thread or draft, numbered in document order; named `Comment on <label>` or `<N> comments on <label>`, the active one accent-filled; a wide press highlights the target and scrolls its rail card, a narrow press opens the panel on that target | the answer's `threads`, the page's own drafts and the target index |
| The comment rail | a sticky 320px column beside the host when the sheet's container is at least 1100px wide and at least one thread or draft is placed: thread cards and drafts in target order, a thread before a draft at the same target, each thread with its turns, `moved from N` and the usual resolve, edit and delete acts, each draft with `moved from N` and its edit and delete acts; a resolved thread collapses to its marker; an unplaced thread or draft is not in the rail but in the end section | the placed threads, the drafts and the page's own opened set |
| The narrow panel | when the sheet's content box is below 1100px the rail collapses to a fixed bottom sheet opened by the fixed `N comments` control or a badge; `close`, Escape and hardware Back close it and return focus to the opener | the placed threads, the drafts and the page's own panel state |
| A sanitized notice | `viewed as a static document;` and the reasons something was removed - `scripts removed`, `active content removed`, `unsupported markup removed`, `remote fetch blocked`, `relative asset blocked`, joined with `, ` - above the host; clean HTML and SVG draw no notice | the sanitizer's `stripped` and `reasons` |
| A sideways door | a `table` or `pre` that outgrows its column gets a `scroll` button named `Scroll <label> sideways`; a press scrolls that block alone and the sheet stays vertical | the measured `scrollWidth` against `clientWidth` of a `table` or `pre` |
| A comment on a line   | for markdown and text, the target's `+` is the target: hover or focus draws it, and a press opens the composer anchored at that line, the line first in its captured context                                                                               | the target's own source line                                                                                                 |
| A comment on a section | for markdown and text, a press on the target (outside its `+`) opens the composer anchored at the target's first line, its whole span captured                                                                                                             | the target's own source span                                                                                                 |
| Threads               | every turn the thread carries - the reader's words and the agent's reply beside them - drawn under the target their placed line lives in; a draft-held echo draws neither, its draft row standing in | each thread's anchor and the answer's `resolution` |
| A moved thread or draft | the thread at the line or target its anchor was re-found on, or the draft at the target its anchor was re-found on, with `moved from N` naming where it was written                                                                                        | the landing's `line` and `moved_from`, or for HTML/SVG the placed ordinal against the stored line                            |
| An outdated thread    | for markdown and text, the thread at its captured line, marked `outdated` and drawn inline; for HTML and SVG, an unplaced thread or draft is marked `outdated` in the end section with its quote and reason (a thread with its turns and resolve and delete, a draft with its edit and delete) | the landing's `outdated` state, or the client's failed placement                                                            |
| Could not be placed   | for markdown and text, only a thread whose captured line is past this version's last line; for HTML and SVG, every thread or draft the client could not place - a thread's quote or captured lines and its turns, a draft's quote, and the reason in words (`text not found`, `matches N places`, `no HTML anchor on this thread`) | the anchor's line against the document's line count, or for HTML/SVG the client's placement against the rendered DOM           |
| Editing and deleting  | `edit` on a user turn - filed or migrated with its thread - opens the page's own box over its words, mic and all, and `save` rewrites it; `delete` takes the thread or the draft away, asking first. Either way the document is re-read, so the card draws what the store now holds | `upsert_review_thread` and `delete_review_thread`; the reply, then the `document_read` re-ask                                                                 |
| Resolved              | every open thread carries `resolve` beside its `delete`, writing the same status command the review page rides; the agent's reply never resolves. A resolved comment collapses to its marker line like every other surface's, opened by a press, where `reopen` and `collapse` sit | the thread's status, and the page's own opened set                                                                          |
| The answer            | **approve** and **send feedback**, with one feedback box above them. Approve is the one signal the agent may proceed on; send feedback needs words and sends it back to revise and hand off again, and the row says so under the box. The box's words are the answer's note and the review's description; either answer files the drafts as one round and answers the parked call | `submit_review`'s reply, then `answer_document_hand_off` with the chosen ending, the review id and the note                    |
| The done              | a deep link has no call to answer, so it keeps one `done (n)` that files the drafts, pushes the review-ready line and returns                                                                                                                               | `submit_review`'s reply                                                                                                      |
| The chat line         | `Review #N ready on the document - scope doc:<path>. Read it back under that scope`, the page's own nudge                                                                               | the page's own dispatch after the round is filed                                                                             |
| A refusal             | the server's sentence as its own line - missing, unreadable, over the ceiling, outside the session's tree, a commentable kind (markdown, text, HTML, SVG or a commentable code extension such as `.rs` or `.toml`) that is not UTF-8 - or a standalone `.svg` whose markup does not parse or has no `<svg>` root drawing its own refusal; the two answers still draw for a parked call | the `error` naming `document_read`, or the sanitizer's refusal                                                               |
| Opening               | `Opening <path>...` while the read is out                                                                                                                                                                                                                   | the page's own state                                                                                                         |
| Empty                 | its own line, before any kind is drawn                                                                                                                                                                                                                      | an answer with zero bytes                                                                                                    |

## The rules

**The hand-off is an ask, and the answer is the reader's decision, not the
open.** The raise lands as the dock's card; **Not now** answers the parked
call - the agent is told the reader declined and moves on - while **Open** is
the client's own route and answers nothing. The call releases on one of two
explicit outcomes: **approve** or **send feedback**. Neither is a bare
done: **a reader who chooses neither leaves the call parked**, and nothing a
press on the body does releases it. Both carry the one feedback box's words,
which reach the agent verbatim with the answer, and the review the finish
filed; an empty press on send feedback draws the requirement and sends
nothing rather than disabling the button.
A detached client leaves the call parked, and the ask is re-readable when a
client returns; the same holds for a hand-off raised with no client
attached at all. Only the waiter's own drop abandons it.

**The loop is the shipped text's.** The tool description and the session
conduct block both state it: feedback means revise the document and hand it
off again, and the agent keeps handing it off until the reader approves;
approval is the one signal to proceed, and an agent never proceeds on
feedback. The page needs no board link for it - the answer itself drives the
loop, and the agent raises the next hand-off after every feedback.

**The answer is matched by seat AND document.** A client holding two seats
can have two viewers' reads in flight; the answer names both back, and a
page that matched only on the path would draw one seat's document in the
other's viewer.

**Every refusal is its own sentence.** The server is the one place that
knows why a read did not happen, so the client draws its `why` rather than
composing a reason of its own - including the connection being down, which
is the page's own sentence because nothing on the wire could carry it. A
commentable kind - markdown, text, HTML, SVG or a commentable code extension
such as `.rs` or `.toml` - that is not UTF-8 is refused at the READ:
decoding it here would draw replacement characters as if they were the
document.

**A PDF opens read-only, and the reviewable flag on one is refused with the
reason.** The refusal is the read's own and happens before any raise: the
hand-off tool answers with the sentence and nothing asks the reader, and an
address read back from the URL carries no hand-off, so the viewer never asks
for one reviewable - the sentence reaches a reader as the tool's answer and
as a raw read's error, never as a drawn line, because the kind is the path's
extension and a `.pdf` path is refused at the hand-off itself. A
PDF rides the platform's own viewer: WKWebView renders one natively (the
desktop app; measured), every browser does (Chromium measured), and the
Android WebView is the one surface with no PDF viewer of its own, where
pdf.js draws the pages from the same bytes the read answered with. Safari
is the same WebKit engine that was measured; Firefox ships its own pdf.js.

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
There is no always-visible numbering: the target is the section target, and a
`+` on its own line is the line target, drawn on hover or focus (and drawn
always on a finger-driven surface). A press on the target anchors at its
first line with the span captured as its context; a press on the `+` anchors
at that exact line with the line FIRST in its captured context, capped at 12
lines - the line and the ones after it. That first captured line is the
thread's identity across a revision. The anchor also carries the line's own
hash, the same FNV-1a a code anchor hashes its line with. The highlight is a
neutral ground, never an accent bar, and the `+` is a plain mark in the
margin rather than a chip. A plain-text document has no blocks, so its rows
are its own lines, drawn as the text they are, each with its own `+`.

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
`style`, `fill`, `stroke`, `filter`, `clip-path`, `mask`, `marker-start`,
`marker-mid`, `marker-end` and `cursor`), which drop any value that
fetches: `data:image/` and local `#fragment` references are allowed, while
a remote fetch or an active scheme is removed with its reason; benign text
carrying `url(` in an attribute outside that set (a `title`, `alt`, `class`,
`id` or `data-anchor`) and a string literal inside CSS are kept. Every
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
author CSS is injected after the app style as the author's own raw text
unchanged. The allow-list carries no `style` attribute, so inline style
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
`:host`. An interactive page stays a browser hand-off, not a document.

**The shadow host carries the app's tokens.** The host is a plain `div` with
an open shadow root, reused on every re-read: the root is adopted with
`attachShadow` when absent and its children are replaced, so a reply or edit
never throws on the same host. The app style comes first and maps the
document's tokens - `--doc-text` to `--text`, `--doc-muted` to `--muted`,
`--doc-line` to `--line`, `--doc-accent` to `--accent` and `--doc-bg` to
`--s1`. It starts from `all: initial` and sets the base type,
`overflow-wrap: anywhere`, `max-width: 100%` on `svg`, `img`, `pre` and
`table`, and the `[data-forge-active]` outline (2px solid `--doc-accent`,
2px offset). Author CSS follows, so its equal-specificity rules win. Both
styles are `<style>` elements built in the client, so a future web CSP needs
`style-src 'unsafe-inline'` for this surface.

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
`dt`/`dd`, table cells and captions, links and SVG `text`), unless they sit
inside a `[data-anchor]` ancestor without their own. Capturing a press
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
dropped. **An HTML or SVG draft is anchored and placed the same way**: key
first, then the scored quote, so a draft placed at a different ordinal draws
`moved from N` in the rail or panel, and one with nowhere to draw collects
in the end section marked `outdated` with its quote, the reason, and its
edit and delete acts - never dropped. Stale open or addressed threads age to
`Outdated` through the same
status command a code thread rides; a draft's pending echo - matched by
draft/thread id, and on HTML/SVG by id alone, so it may be stale or moved -
is neither drawn beside its draft row, nor collected in the end section, nor
aged, while a pre-existing thread on the same target stays drawn and
counted.

**Numbered badges, a rail and a panel are the HTML comment chrome.** One
numbered badge sits on every target holding at least one thread or draft,
numbered in document order from 1; its name is `Comment on <label>` for one
or `<N> comments on <label>` for several. The markers start 4px outside the
target's right edge and are left-anchored there: the `+` door is vertically
centred on the target's top edge, and the badge is centred 28px below it (on
a coarse pointer the 44px boxes step the badge 20px further down, centres
48px apart). Hover or focus draws the accent outline inside the shadow root
(`data-forge-active`), and a press on the target or on `+` opens the composer
under the host - a press on a link with an `href` is the link's and a press
on a `<summary>` toggles its disclosure; neither opens the composer. The
composer is the Markdown composer's: `comment on this
part...`, `comment`, `cancel` and the mic, and a written comment is stored
at once and drawn as a draft until the answer files it. At a wide sheet a
sticky rail shows the cards in target order - a thread before a draft at the
same target - each thread with its turns, `moved from N` and the usual
`resolve`, `edit` and `delete` acts, and each draft with `moved from N` and
its `edit` and `delete` acts; a resolved thread collapses to its marker and
`reopen`/`collapse`, and an unplaced thread or draft is not in the rail but
in the end section. The rail mounts only when at least one thread or draft
is placed; with none the layout stays one full-width column and reserves no
marker gutter. A thread or draft card whose target sits in a closed `details`
disclosure (or draws no rect) is listed all the same, labelled `Show <label>
on the page (hidden in this view)`, with a dashed muted left edge: no badge
or `+` door draws for it, and a press opens any closed details hiding it,
marks the target and scrolls to it. A collapsed resolved thread on such a
target draws the same dashed edge and expanding it opens only the thread
(not the target). Pressing a badge
highlights the target and scrolls its rail card; pressing a card highlights
the target in the body.
When the sheet's content box is below the wide breakpoint the rail collapses
behind the fixed `N comments`
control: a badge press opens the panel on that target, the same badge press
toggles it closed, and the panel lists the cards in a fixed bottom sheet
with `close`, Escape and hardware Back all closing it and returning focus to
the control or badge that opened it.

**A wide block earns its own sideways door, not a sideways sheet.** The sheet
and page stay vertical: `svg`, `img`, `pre` and `table` cap at
`max-width: 100%`, and any `table` or `pre` whose `scrollWidth`
exceeds its `clientWidth` by more than a pixel is marked `data-forge-wide`
and gets a `scroll` button at its top-left corner, named `Scroll <label>
sideways` (the target's label, else the element's tag). A press scrolls that
block alone (`overflow-x: auto`); nothing else moves and the page's own
scroller never gains a horizontal axis. An `svg` root is not scrollable even
when its drawing overflows, so it never earns the door.

**A markdown or text thread re-anchors across a revision the way a code
thread does.** The server resolves each markdown or text doc thread against
the document it is read with: the
first captured line's content is looked for - in place at the recorded line,
otherwise one unique match moves it - and the landing crosses on the read.
A moved thread draws at its new line with `moved from N`; a thread the
revision left nowhere draws at its captured line, marked `outdated` and
still inline, because collecting it below the document would hide what it
was about. Only a thread whose captured line is past this version's last
line collects at the end, with the reason said in words. A thread the
landing MOVED is not drift and is not aged in the store; one with no landing
is, so the review record reads what the reader sees - except a draft-held
echo: it is not drawn and not aged while its draft row stands in, and a
draft whose line no row holds draws only as its echo.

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
feedback box does too: a press starts a take, a hold opens what dictation is
set to, and the take's bar takes the box's own line while it runs. The words
land at the end of the box that was open when the take settled, read off the
seat's record. The comment composer is the exception to a closed box: words
submitted before the reader closed it reopen the box at the row and line
that began the take, where the reader sees them. The edit and feedback boxes
no longer draw once closed, so their words are dropped rather than written
where the reader is not, and a notice about a take this page never watched
is not placed at all. The push-to-talk key is honoured while a box is open,
the same press and release the composer's box reads.

**One feedback box is the description and the note.** A single box sits
above the answers when a hand-off is parked or there is a review to file.
Its words ride the submit as the round's summary and the
`answer_document_hand_off` as the note, so the reader's words reach the
agent on either ending. Approve may go with it empty;
send feedback requires words, and the row says so in a hint under the box -
an empty press turns that hint into the warning and keeps the button in the
tab order.

**The done is the review-left event on a deep link.** `done (n)` submits the
drafted threads as one round through the same command a code review uses,
under the document's scope (`doc:<path>`), stamped with the asking seat as
the origin - and then returns to the session, with no call to answer. **The
terminal's own drop is the model** for the line it leaves: the same one-line
drop, `Review #N ready on the document`, goes into the chat, with the
document's scope named - so the reader sees the drop in the conversation and
the agent hears it. The line names no review tool and promises no answer
that follows. A refusal files nothing and answers nothing: the call stays
parked, the drafts stay where they were, and the refusal's words are what
the page draws.

## The states the page can be in

- **The ask waiting**: the dock's card, ahead of the other prompts the way
  the seat's own read orders them; a resolution from another view clears it.
  The seat's own mark is the ask's too - the rail reads it as needs-you
  ("a document hand-off is waiting"), and the seat's activity mark is
  Attention while it waits, exactly like a permission or a question.
- **Markdown**: rendered with the chat's renderer - raw HTML never reaches
  the page, and HTML documents never go through this renderer - as its
  rendered targets, on the sheet below.
- **The sheet**: the document rests on the app like a page on a desk - one
  wide centred panel that uses the window's width, a hairline over every
  section, the reading scale the drawing beside this page carries. The page
  background stays the window's width. A PDF is the exception: it takes the
  window. An HTML or SVG document sits on the same sheet, its shadow host in
  the main column, with the rail beside it when the sheet is wide.
- **A readable markdown or text document**: its rendered targets, each one a
  comment target with a `+` on its own line shown on hover or focus, its
  comments placed under their targets and its drafts under theirs, a
  draft-held echo drawn by its draft row instead - a cold open included,
  which draws the same body a hand-off's Open does.
- **A comment being written**: the composer opens under the target, with its
  own comment and cancel pair and its mic; a written comment draws as
  `drafted` until an answer files it.
- **A take running**: the take's bar takes the box's own line - the
  composer's own reading, `ready`, `recording` and `transcribing` - and the
  words land at the end of the box when the take settles.
- **An answer sending**: the pressed button says `approving...` or
  `sending...` and both disable while the round files and the call is
  answered.
- **A refused answer**: the core's own words beside the answer row and both
  buttons live again. A refused FILING keeps the drafts exactly where they
  were; a refused answer after the filing keeps the review it filed and its
  id, so the next press still names it.
- **Approved**: `approved - review left (R{n}) - the agent has it.`
- **Sent back**: `sent back - review left (R{n}) - the agent has it.`
- **Done (a deep link)**: `done - review left (R{n}).`
- **A finish with no review**: when nothing was commented the
  ` - review left (R{n})` clause is absent: `approved - the agent has it.`,
  `sent back - the agent has it.` or `done.`.
- **A resolved thread**: its card collapses to the shared `ResolvedMarker`
  line (the first comment's words and where it sits) in the rail, panel or
  inline; a press opens the full thread, where `reopen` and `collapse` sit.
- **A moved thread**: drawn at its new line with `moved from N` beside its
  mark, the agent's reply still in the thread.
- **An outdated thread**: drawn at its captured line, marked `outdated`, its
  captured lines kept.
- **A thread with nowhere to draw**: its own section at the document's end,
  with the captured lines and the sentence naming the line it was written at
  and how many this version has.
- **Plain text**: wrapping rows, decoded once and each one a comment target
  with its own `+`; markup in it stays text.
- **A PDF**: the platform's embed over a blob of the bytes, sized to the
  page. On the phone, pdf.js renders each page to a canvas at the column's
  width; a failure in that render draws its own line rather than an empty
  page.
- **Reviewable HTML**: the sanitized document inside the open shadow host,
  its targets carrying the hover/focus band and `+` doors, numbered badges
  on every target holding a thread or draft, the sticky rail at wide or the
  `N comments` control and fixed panel at narrow; a press on a target or its
  `+` opens the composer under the host; a thread that moves draws at its
  new target with `moved from N`, and a resolved one collapses to its
  marker. A clean document draws no notice.
- **Reviewable SVG**: the same sanitized shadow render with one `<svg>` root
  drawn; SVG `text` and anchored groups are comment targets, badges and the
  rail or panel draw the same, and the viewport and shapes keep their
  attributes.
- **Read-only HTML**: the sanitized shadow render with no comment chrome -
  no badges, `+` doors, rail, panel, composer or press handling - whenever an
  answer carries `reviewable: false`; the stripped notice still sits above it
  when anything was removed. The server reports HTML as reviewable, so a
  deep-link read answers `reviewable: true` and draws the reviewable chrome.
- **Read-only SVG**: the same sanitized shadow render with one `<svg>` root
  and no comment chrome whenever an answer carries `reviewable: false`; the
  stripped notice sits above it when anything was removed. The server reports
  SVG as reviewable, so a deep-link read answers `reviewable: true` and draws
  the reviewable chrome.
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
  cannot be drawn.`; no host is attached, nothing paints, and the answer row
  still draws.
- **The rail at a wide sheet**: a sticky 320px rail beside the host lists
  the cards in target order whenever at least one thread or draft is placed;
  with none the layout is one full-width column with no rail and no marker
  gutter. A badge press highlights the target and scrolls its card, a card
  press highlights the target in the body, and no panel opens.
- **A card for a hidden target**: a target inside a closed details
  disclosure (or one that draws no rect) draws no badge or `+` door, and its
  rail or panel card is still listed: a thread or draft card is labelled
  `Show <label> on the page (hidden in this view)` with a dashed muted left
  edge, and a press opens any closed details hiding it, marks the target and
  scrolls to it. A collapsed resolved thread on such a target draws the same
  dashed edge and expanding it opens only the thread (not the target). The
  narrow `N comments` count includes it, resolved threads included.
- **The 430 panel**: when the sheet's content box is below 1100px - the
  `.doc-body` `@container` query, not the window - the `N comments` control
  (or a badge press) opens a fixed bottom panel: the selected target's cards
  or every card; `close`, Escape and hardware Back close it and return focus
  to the opener.
- **A moved HTML or SVG thread**: drawn in the rail or panel with `moved
  from N` when its key or quote placed at a different ordinal, its turns
  intact and its badge at the new target.
- **A moved HTML or SVG draft**: drawn in the rail or panel at the target
  its key or quote re-found, with `moved from N` when that ordinal differs
  from the one it was written on, and its badge at the new target.
- **An outdated HTML or SVG thread**: an unplaced thread draws in the
  `cannot be placed in this version of the document` end section, marked
  `outdated`, keeping its quote and the reason (`text not found`, `matches 2
  places`, `no HTML anchor on this thread`); it is never dropped and ages
  `Outdated` in the store unless a draft row covers it.
- **An outdated HTML or SVG draft**: an unplaced draft draws in the same
  `cannot be placed in this version of the document` end section, marked
  `outdated`, keeping its quote, the reason (`text not found` or `matches N
  places`), and its edit and delete acts; it is never dropped and is not
  aged.
- **A wide block**: a `table` or `pre` wider than its column draws
  the `scroll` button named `Scroll <label> sideways`; a press scrolls that
  block alone.
- **An HTML composer**: under the host, `comment on this part...` with
  `comment`, `cancel` and the mic; a written comment draws as `drafted` in
  the rail, panel or end section until an answer files it, and a press on a link inside
  the document is the link's and a press on a `<summary>` toggles its
  disclosure; neither opens a composer.
- **Any other kind**: named as itself - `This is a .rs document; the viewer
  draws HTML, SVG, markdown, PDFs and text.` - and a name with no extension
  says `This document has no extension, and the viewer draws HTML, SVG,
  markdown, PDFs and text.` instead.
- **No bytes**: `The document is empty.`, before any kind is drawn.
- **A refusal**: each its own line, straight from the server's sentence -
  and the answer row still draws for a parked call, so a refused read
  returns like any other state.
- **A read that could not be sent**: the connection is down, in the page's
  own words - a silence that reads as still loading is worse.
- **A connection that dropped mid-read**: the reopen asks again rather than
  leaving the page opening for good.

## The pieces it takes from the pages beside it

- The `.wrap` column and the shared `.pending` line, from every page.
- `Prose`, `renderProse` and `renderProseTargets` are the chat's own: one
  markdown upstream (`markdown-it`, raw HTML off), one set of `.prose`
  rules, so a document and a quote from one render alike - and the targets a
  comment anchors to are rendered by the same instance the body is.
- The HTML and SVG path is the viewer's own: `client/src/doc/html.ts` holds
  the DOMPurify sanitizer, the shadow-host adoption, the target index, anchor
  capture, client placement and the wide-block candidates; the drawing is a
  plain open `ShadowRoot`, not a Svelte component.
- The comment path is the review page's own: `upsertCommand`,
  `submitCommand` and `statusCommand` from `review/write`, and `ThreadTurn`
  for every turn - one writer, one vocabulary, so a doc comment and a code
  comment are one kind of thing on the wire.
- The dictation pieces are the composer's own: the `Dictation` take, the
  `DictateControl` mic, the `TakeCard` bar, the `DictationPanel` and the
  `Landing` memory, all under `composer/` - one microphone, one take, one
  reading of what a take is doing, shared with every box that takes typing.
- The ask's card is the dock's own machinery: the same `pending_asks` read,
  the same parked/resolved pair, and the same command-bus answer a browser
  hand-off rides.
- The call's own chat row draws under the **documents** family - the name's
  first segment is the family, so `mcp__forge__documents__hand_off` gets
  its glyph and its row line like every other forge tool.
- The page's own classes are `doc-*` under a `.doc-page` scope - the HTML and
  SVG path adds `doc-html-*` - a new component takes its own stem rather than
  reusing a bare name the sheet already styles.

## The widths

**The sheet is a wide centred page and the page background is the window's.**
`.doc-body` is capped at 1400px and centred with `margin-inline: auto`, so
the document uses the space rather than reading as a narrow column with a
desk of empty room beside it; the answer row is capped to the same width.
**Prose runs the sheet's whole width** - a paragraph, a list and a heading
fill it - and code fences, tables and long unbroken tokens take it too. The
chat's own table rule stacks a table when its column is narrower than 760px;
above that a table draws as a table, and the phone's sheet keeps the stack.
The document route is its own scroller and wears the theme's one scrollbar
skin, its corner included, so the platform's white block no longer shows at
the bottom-right. At 430 the sheet takes the page's padding, a Markdown
table stacks at its container width, and long tokens wrap (`anywhere`) - the
sheet has no sideways scroller and this page brings none.

**The HTML layout breaks on the sheet's container, not the window.**
`.doc-html-layout` is one column until `@container (min-width: 1100px)`,
where it becomes `minmax(0, 1fr) 320px`: the shadow host takes the main
column and the rail is sticky beside it, max-height `calc(100dvh - 32px)`
with its own scroll. The rail mounts only when at least one thread or draft
is placed: with no comments the layout keeps `.no-rail` - one full-width
column - and draws no rail. While the rail is shown the main column reserves
the wide marker gutter (`--doc-marker-gutter`, 4px beyond the target's right
edge plus the marker) so the door and badge stop at the column edge and the
grid gap keeps them clear of the rail: 28px on a fine pointer (the 24px
marker) and 48px under `@media (pointer: coarse)` (the 44px marker); with
no rail the main column's `padding-right` is 0. Below the breakpoint the
rail is hidden and the fixed `N comments` control and bottom panel stand in;
the panel is capped at `70dvh` and scrolls itself. The notice sits above
the host; the overlay spans the body (`inset: 0`) so badges, `+` doors and
the sideways door land in the body's own coordinates. Inside the shadow
host, `svg`, `img`, `pre` and `table` cap at `100%`, and a `table` or `pre`
that still outgrows its column takes the `scroll` door rather than widening
the page.

## Touch

Every control the page carries takes the 44px target under
`@media (pointer: coarse)`: a rendered target (the section comment target),
the `+` on its own line (the line comment target), the composer's comment
and cancel pair, the answer buttons and the one done. Nothing lives on hover
alone: the `+` is drawn always on a finger-driven surface, the target's own
press opens the section composer, the `+`'s press comments on
that line, and the keyboard reaches both with a focus and Enter. On an HTML
or SVG document the numbered badges, the `+` doors, the sideways `scroll`
door and the narrow `N comments` control join the 44px floor (`min-height`
and `min-width` 44px; the `+` and `scroll` doors 44x44 and drawn always for
a finger). On a fine pointer the HTML badge and `+` hit boxes are at least
24x24px, starting 4px outside the target's right edge and left-anchored,
with the `+` vertically centred on the target's top edge and its badge
centred 28px below it; on a coarse pointer the badge steps 20px further
down, so the 44px boxes' centres sit 48px apart, and the wide main column's
marker gutter widens to 48px (4px + the 44px box) so the coarse markers
stay clear of the rail, while a fine pointer reserves 28px and a no-rail
layout reserves 0. Below 760px a narrow HTML body whose overlay is present
reserves a 56px right gutter, keeping the markers inside the body and
unclipped. The wide-block `scroll` door keeps its own behaviour and
placement at the block's top-left corner. The composer's `comment` and
`cancel` pair, the answer and done buttons, and the panel's `close` control
carry the same floor. The
narrow panel is pushed onto history so
hardware Back closes it; the close button and Escape do too, and focus
returns to the control or badge that opened it. Badges are buttons named
for their target, reached in the tab order, with Enter or Space highlighting
the target and scrolling its rail card at wide and opening the panel at
narrow. The read-only states carry only the answer row (the platform PDF
viewer's own chrome is the viewer's); a read-only HTML or SVG document draws
no comment doors at all.
