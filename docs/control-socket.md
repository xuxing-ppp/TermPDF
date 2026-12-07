# External control socket

TermPDF can expose an optional, editor-independent control socket so external
tools can navigate the open viewer and receive document cursor and click
events. The interface is deliberately small and does not know about Typst,
LaTeX, SyncTeX, Neovim, reference managers, or any other consumer.

The socket is disabled by default and never opens a network port.

## Use cases

- LaTeX/SyncTeX or other source editors that map source positions to PDF points.
- Document search and indexing tools that reveal a match in an open viewer.
- Annotation and review tools that jump to a page region.
- Reference managers and reading-list tools that open a cited passage.
- Scripted QA and document inspection tools that need the native text cursor or
  a page click in PDF coordinates.

These are examples, not supported integrations. The protocol exposes generic
document navigation, not source-code semantics.

## Invocation

```sh
termpdf document.pdf --control-socket /run/user/1000/termpdf.sock
```

Use `--watch` as well to receive `reload` events while the PDF is replaced:

```sh
termpdf document.pdf --watch --control-socket /run/user/1000/termpdf.sock
```

The socket is available on Unix platforms. On other platforms, passing
`--control-socket` reports that the control socket is unsupported and exits;
omitting it leaves ordinary viewer behavior unchanged.

The socket path must be at most 100 bytes after resolving the parent directory.
The parent directory must be owned by the current user and must not grant group
or world permissions. Use a private runtime directory such as
`$XDG_RUNTIME_DIR`, not a shared sticky directory such as `/tmp`.

TermPDF resolves the parent directory before binding and cleanup, so the socket
actually used is the canonical path. The filename component is preserved.

## Protocol

The protocol is newline-delimited JSON over a Unix domain socket. Every
message is one JSON object on one line. The schema identifier is
`termpdf.control.v1`; every command response and event includes it.

There is exactly one client connection at a time. A second connection receives
a `busy` error and is closed. Command and event lines are independent; a client
may send several commands before reading events.

### Commands

```json
{"command": "state"}
{"command": "ping"}
{"command": "goto", "page_index": 0, "x": 100.0, "y": 200.0}
{"command": "goto", "page_index": 0, "x": 100.0, "y": 200.0,
 "expected_generation": "6f1c..."}
```

- `state` returns the current document and viewport state.
- `ping` returns `pong`.
- `goto` navigates to PDF point `(x, y)` on `page_index`. With snapping enabled,
  it may also move the native text cursor to a glyph near that point.

`page_index` is zero-based. `expected_generation` is optional. When present and
different from the generation of the loaded document, the request is rejected
with a `stale` event and the viewport does not move.

Coordinates are PDF points measured from the bottom-left corner of the
displayed page. Page rotation and nonzero page-box origins are normalized so
that the coordinates match the rendered page. The `state` event reports each
page's displayed bounding box, so clients do not need to assume a page size.

### Optional navigation settings

`goto` accepts six optional fields. They are per-request preferences, not
global configuration, and default to the values shown here:

| Field | Default | Range | Meaning |
| --- | ---: | ---: | --- |
| `anchor` | `0.40` | `0..1` | Vertical viewport anchor from the top. |
| `dead_zone` | `0.06` | `0..0.5` | Half-height of the no-scroll zone around the anchor, as a fraction of the usable viewport. |
| `feedback_ms` | `1000` | `0..10000` | Destination indicator lifetime. `0` disables visual feedback. |
| `indicator_px` | `44` | `8..64` | Indicator diameter in screen pixels. |
| `indicator_opacity` | `0.45` | `0..1` | Peak indicator opacity. |
| `snap` | `true` | boolean | Snap to a nearby text glyph. If `false`, navigate to the exact page point. |

Invalid types, non-finite values, or out-of-range values produce an `error`
event and leave the viewer unchanged. Clients that do not use these fields get
the preferred defaults. The values are deliberately not global settings: the
protocol does not impose one editor's interaction policy on every consumer.

### Events

```json
{"event": "pong", "schema": "termpdf.control.v1"}
{"event": "error", "schema": "termpdf.control.v1", "message": "unknown command: ..."}
{"event": "goto", "schema": "termpdf.control.v1", "ok": true, "generation": "6f1c...",
 "page_index": 0, "x": 100.0, "y": 200.0, "text_cursor": true}
{"event": "stale", "schema": "termpdf.control.v1", "generation": "6f1c..."}
{"event": "reload", "schema": "termpdf.control.v1", "generation": "6f1c...", "page_count": 6}
{"event": "click", "schema": "termpdf.control.v1", "generation": "6f1c...",
 "page_index": 2, "x": 120.5, "y": 300.25,
 "page_width": 595.0, "page_height": 842.0}
{"event": "cursor", "schema": "termpdf.control.v1", "generation": "6f1c...",
 "page_index": 2, "x": 120.5, "y": 300.25,
 "page_width": 595.0, "page_height": 842.0}
```

The successful `goto` response reports the resolved page position and whether
a native text cursor was found. On a glyph-free page, `text_cursor` is `false`
and the position is the requested page point; the destination indicator is
still shown at that point when feedback is enabled.

The `state` response includes:

```json
{"event": "state", "schema": "termpdf.control.v1",
 "path": "/path/to/document.pdf", "generation": "6f1c...",
 "page_count": 6,
 "pages": [{"index": 0, "x": 0.0, "y": 0.0, "width": 595.0, "height": 842.0}],
 "current_page": 0, "visible_page": 0, "zoom": 100,
 "viewport": {"area": {"x": 0, "y": 1, "width": 118, "height": 35},
              "cell": {"width": 8, "height": 20},
              "x": 0, "y": 0, "width": 944, "height": 700}}
```

`generation` is the lowercase SHA-256 of the exact PDF bytes that PDFium
parsed for the currently loaded document. It is not a source-code hash.

### Input events

`click` is emitted for a left-button press in TermPDF Normal mode when the
pointer is over a page. Clicks on page gaps, the status bar, or other
non-document regions emit nothing.

`cursor` is emitted when `s` is pressed in TermPDF Normal mode. It reports the
current native text cursor position. No other Normal-mode binding uses `s`.

Both events use the same bottom-left page coordinate convention as `goto`, and
both carry the generation of the loaded document. They report document
positions; consumers decide what those positions mean. They are dropped when
no client is connected. The control interface does not change native scrolling,
selection, link following, or presentation behavior.

## Navigation behavior

A successful external `goto` is accepted only in Normal mode. If TermPDF is in
Search, Command, Outline, Follow, Set Mark, Jump Mark, Visual, or Presentation
mode, the request is declined with an `error` event. The active interaction,
selection, and input buffer are preserved. Clients should leave the viewer in
Normal mode or retry after the interaction ends.

In Normal mode, external navigation:

- optionally moves the native text cursor to a glyph within the snap radius;
- leaves the cursor's normal highlight independent from the destination marker;
- places the resolved position near the vertical anchor when it is outside the
  dead zone;
- keeps the viewport when the position is already inside the dead zone;
- clamps scrolling at document boundaries;
- preserves zoom;
- scrolls horizontally only when the target is outside the horizontal viewport.

The destination indicator is a single soft translucent circle in the same blue
as the native cursor. It has no contrasting border and no second decorative
layer. The inner half of its radius uses the requested peak opacity; the outer
half fades smoothly to zero. It is centered on the resolved glyph or on the
exact requested page point.

Cursor snapping is optional. With the default `snap: true`, a glyph is selected
only when its center is within 24 screen pixels of the requested point. A
request over whitespace, a figure, or a remote page position keeps the exact
coordinates and clears the native text cursor instead of jumping to a distant
glyph. `snap: false` always keeps the exact requested position.

The circle diameter is measured in screen pixels and defaults to 44 px, so it
remains approximately the same apparent size at different PDF zoom levels. The indicator does not
select text and does not highlight an entire line. A new navigation replaces
it; expiry, document reload, and viewer exit clear it.

The current implementation is intentionally static. Animating the pulse would
require repeated overlay-frame rebuilds and Kitty image updates; the static
circle provides clear feedback at one overlay update per navigation.

## Generation and reload semantics

In watch mode TermPDF polls the PDF path, reads a complete candidate file, and
compares its SHA-256 with the last loaded generation. A reload replaces the
document and session before the `reload` event is sent, so a client never sees
a new generation for a document that is not already loaded.

Atomic replacement is recommended. A partially written PDF fails to open and
is retried on the next poll; the previous document remains active. If a file is
replaced twice quickly, each successfully loaded generation is reported in
order.

A `goto` without `expected_generation` is always evaluated against the
currently loaded document. Clients that require a specific revision should
send `expected_generation` and treat `stale` as a retry signal.

## Socket lifecycle and security

- The parent directory must be private to the current user (no group or world
  permission bits). Socket permissions are set to `0600` and the initial bind
  runs under a restrictive umask. Directory permissions are the primary access
  control; socket mode is defense in depth.
- The socket is bound and later removed at its canonical parent path.
- A regular file or a socket owned by another user at the path is never
  removed; startup fails closed.
- If a same-user socket already exists, TermPDF performs a bounded
  nonblocking probe. An active socket is reported as in use.
- A stale same-user socket is **not** unlinked automatically. The error names
  the path; remove it only after confirming that no viewer is running. This
  avoids validation/probe/unlink races and accidental removal of a concurrently
  started viewer.
- Cleanup removes the path only when its device/inode still matches the socket
  this process bound.
- Reads and writes are nonblocking.
- At most 8 pending connections are accepted per event-loop pass.
- The read buffer is bounded to 1 MiB. A client that sends an oversized line is
  disconnected.
- At most 64 complete protocol lines are processed per poll, including malformed
  JSON. Exceeding the line or command bound disconnects the client instead of
  buffering or processing without bound.
- A slow client that fills the 1 MiB write buffer is disconnected; events are
  never allowed to grow without bound.
- Malformed JSON, invalid fields, and unknown commands produce an `error` event
  without closing the connection.
- Client disconnect and reconnect are supported. Commands read from a connection
  that has already closed are discarded; events emitted while no client is
  connected are discarded.

Same-user processes can still interfere with a private directory. The design
does not claim protection against a malicious same-user process.

## Compatibility

When `--control-socket` is omitted, TermPDF creates no socket and behaves as
before. The protocol is versioned by the `schema` field and is expected to
remain additive within `termpdf.control.v1`.
