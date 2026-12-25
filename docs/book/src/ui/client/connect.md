# Connect

The client's first screen, and the one whose look was picked from four drawn
directions rather than carried over from the terminal UI this client replaced.
The drawing beside this page is
[web-connect.html](./web-connect.html), and the home it leads to is
[Home](./home.md).

## The direction, chosen

Four were drawn and the maintainer picked this one, 2026-09-29: *"I kind of like the
webconnect.html vibe more than the prompt spine, or type. Let's stick
with that webconnect.html."* The other three are kept beside it as the
record of the choice, the way `docs/mockups/web-logo-options-2.html`
keeps the mark's.

| Direction | Kept as | Why it lost |
|---|---|---|
| `web-connect-prompt.html` | the record | its own vernacular was the point, and it read as a shell pretending to be a form once a button had to be reachable by pointer as well as by Enter |
| `web-connect-spine.html` | the record | the three-step block is honest but it spends the screen's whole top on a process where the common case is one press |
| `web-connect-type.html` | the record | the most minimal of the four, and the address at the sheet's largest step is thinner than the wordmark beside it, so the page has no first thing to read |

## What it is for

One developer, on their own machine, who has either just started `forge`
or has not. The screen's job is to get them to a running forge in one
press when the default is right, which is almost always, and to give a
legible reason when it is not.

**The common case is not reaching it at all.** The app keeps the last
address it connected on and opens on it, so this screen is what a
first launch meets and what the launch meets when the remembered address
does not answer - and in that second case it opens with that address in the
field and the failure already on it, not blank. A failed launch is not
forgotten, either: the address stays remembered, because that is the one
the reader is about to correct.

**A launch may also name a server outright.** `?server=<address>` - a bare
`host:port`, or a full `ws://` URL - pre-fills the field and is tried at
launch, which is how a client is opened already pointed at one forge: a
scratch stack, a second machine. It outranks the remembered address, and
the parameter stays in the URL through every move the app makes - a tab
that has been navigated still opens on the forge it was launched at when
it reloads. A connection taken on another address moves the parameter onto
it.

**A launch moves the page only from the root**, so a deep link is the one
place it takes the connection and leaves the route alone. That makes this
screen reachable three ways: a first launch, a launch that did not answer,
and navigating here. On `/connect` itself the door is already drawn when the
attempt lands, so the reason arrives on it rather than opening it.
**A submit wins over a launch, whichever lands first.** A launch that lands
after a submit has taken a connection yields rather than closing the socket
that submit opened, and a launch that lands before it is replaced by the
submit when it takes. Either way the page draws the forge the reader asked
for, not the one the app guessed at.

## The design plan

**Colour.** The theme's own tokens, unchanged: `--bg`, `--s1`, `--s2`,
`--line`, `--ctl`, `--text`, `--muted`, `--dim`, `--accent`, `--bad`. **This
screen carries no palette of its own**, because one theme is the project's
hard scope rule and the server owns the palette. That is a decision rather
than a constraint worked around: a first screen is exactly where an identity
is usually invented, and here the identity is already the mark and the
palette every later page draws with.

**Type.** Fira Code throughout. The address is data; the text box sets it
in the mono face at 14px (`--fs-data`), 16px under 560px so iOS Safari does
not zoom. The label above it is the 12.5px uppercase `--fs-label` step.

**Layout.** One centred column: brand, lede, the notice above the form when
present, labelled address row, and the failure block below when present.

```
  |  mark forge
  |
  |  This app connects to a forge that is already running.   lede, --muted
  |
  |  THE ADDRESS FORGE IS SERVING ON          label, uppercase, --dim
  |  [ 127.0.0.1:8790           ] [ Connect ]  boxed Field, mono 14px + button
  |
  |  the reason nothing answered               failure block, --bad rail
```

**Principles.**

1. **The address is a boxed field, the shared `Field`.** The composer, dock,
   share, document, handoff and review surfaces draw it; here it carries a
   label above, the `--ctl` border, and the mono data face.
2. **One action.** A single button beside the field reads `Connect` and, in
   flight, `Connecting` (disabled). There is no second control or retry
   verb: the button returns to `Connect` when the attempt ends, and the
   reason stands below the form.
3. **Only the button's width moves between states.** The wider `Connecting`
   label widens the button and narrows the field; a failure turns the
   field's border `--bad` and puts the reason below the form.
4. **No decoration that is not the theme's.** The mark is the only graphic,
   the brand mark the home, session, models and connect screens draw.

## The states it draws

| State | The field | The block below it | Button |
|---|---|---|---|
| Idle | boxed, `--ctl` border | none | Connect |
| Connecting | boxed, narrower beside `Connecting` | the failed launch's block, if still showing | Connecting, disabled |
| Failed | border `--bad` | the reason, and the `forge.toml` hint for an unreachable address | Connect |

**Two failures, two reasons.** An address this client cannot use says what
is wrong with it (`:::: is not an address...`); a well-formed address nothing
answered names the address it tried and that nothing greeted it, and points
at `[server] enabled` in `forge.toml`:
a forge whose owner turned the socket off refuses in silence, with nothing
wrong at either end. The reason is `--bad`, the hint `--muted`.

**A forge that answers and speaks a different protocol raises the notice,
not a failure.** The connection is live, so the unreachable hint would send
the reader to their network and their `forge.toml` for a problem that is
neither. The line is the skew sentence itself: the command that
updates the stale half, this client's build, and the answering build where
the server sent it in its greeting - a newer server includes it, and an
older server may predate the greeting's release fields
(`forge_version`, `forge_version_short`).

**The connect presses through to the home either way, and the door keeps
the skew notice up.** Nothing is refused over a version, so a connect to
another protocol lands on the home; while `/connect` is up over a skewed
connection it draws a one-line notice above the form: the skew sentence
described above. The same block draws a settings frame this client could
not read. It takes the failure block's shape with the alarm taken out
rather than the `--bad` rail: nothing has to be fixed for the page to keep
working.

## What the first pass got wrong

The first attempt drew the mark large and centred with the address in a
boxed field below it, and a "use a different address" link that revealed
the field on demand: the landing-page reflex of a big logo and progressive
disclosure. The mark shrank back to its every-page size and the field
stayed visible.

The earlier version of this page's drawing made the address borderless
with a hairline carrying the states, and this page described that shape.
The app has boxed the field since the screen landed; it draws the shared
`Field` with the label above, one `Connect` button beside it and the `--ctl`
border, and page and drawing follow the app.

## What the audit found

All four directions were put through the UX checklist before they went
anywhere, and two findings came out of it. Both were in the sheet rather
than in a drawing, so both are fixed there and every surface gets them.

**No focus ring anywhere.** The sheet defined no `:focus-visible` at all,
and the one rule that touched focus removed it outright, so a keyboard
user could not see where they were. It now carries one accent ring with an
offset on every control it can reach. The composer's field is the one
control that draws none of its own: focus takes the box's own ring, which
is the accent while the keyboard is in it and the box is at rest, so a
keyboard user still sees where they are. Checked by tabbing through a real
page rather than by reading the rule: a row's link draws a 2px accent
outline at a 2px offset.

**No minimum touch target.** The by-width checks measured the layout and
never the reach, and the smallest controls were 20 to 28px tall against
the 44 a finger needs. Every form control now takes 44px at the phone
breakpoint, where before nothing did.

The contrast pair was measured rather than trusted to the token's name,
and it found a third: **`--dim` carried 12.5 and 13.5px labels in about
fifty places while measuring 3.51:1 on the page and 3.03:1 on a raised
card**, under the 4.5:1 that normal text needs. The uses were not wrong,
the value was, so the value changed: `#788294`, which is the **darkest**
step that clears AA on every ground the sheet puts text on, so the change
is the smallest one available rather than a comfortable one.

**Measured from the rendered page rather than from the two hex values**,
because the ground is a composite: the body carries a radial gradient over
`--bg` and a card carries one over `--s1`. Sampling the painted pixels and
reading the text colour the browser paints with:

| Pair, as rendered | Ratio |
|---|---|
| `--dim` on the page | 5.26:1 |
| `--dim` at the gradient's edge | 5.25:1 |
| `--dim` on a card | 4.98:1 |
| `--dim` at a card's deepest | 4.87:1 |
| `--muted` on the page | 7.01:1 |
| `--text` on a card | 12.23:1 |

**And looked at, because the number is not the whole test.** The three text
tokens still rank as a ranking: text, then muted, then dim, at both widths
on the home and on the connect screen. The gap between muted and dim is
narrower than it was - which is what passing costs - and there is no darker
step available, because a darker one fails on the raised card. The two
constraints meet at this value.

The keyboard and touch checks were clean on all four directions once the
ring and the target size were in, and every direction used the theme's own
tokens, so none needed a palette of its own.
