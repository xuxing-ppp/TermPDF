# External control socket

TermPDF can expose an optional, editor-independent control socket so external
tools can navigate the open viewer and receive cursor and click events. The
interface is deliberately small: it does not know about Typst, Tinymist,
Neovim, or any other editor.

The socket is disabled by default and never opens a network port.

## Invocation

```sh
termpdf document.pdf --control-socket /tmp/termpdf.sock
```

Use `--watch` as well to receive `reload` events while the PDF is replaced:

```sh
termpdf document.pdf --watch --control-socket /tmp/termpdf.sock
```

The socket is available on Unix platforms. On other platforms, passing
`--control-socket` reports that the control socket is unsupported and exits;
omitting it leaves ordinary viewer behavior unchanged.

The socket path must be at most 100 bytes. Its parent directory must exist, be
owned by the current user, and must not be group- or world-writable unless it
is a sticky directory such as `/tmp`.

## Protocol

The protocol is newline-delimited JSON over a Unix domain socket. Every
message is one JSON object on one line. The schema identifier is
`termpdf.control.v1`.

There is exactly one client connection at a time. A second connection receives
a `busy` error and is closed. Command and event lines are independent; a
client may send several commands before reading events.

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
- `goto` moves the native text cursor to the nearest glyph on
  `page_index` at PDF point `(x, y)`.

`page_index` is zero-based. `expected_generation` is optional. When present and
different from the generation of the loaded document, the request is rejected
with a `stale` event and the viewport does not move.

Coordinates are PDF points measured from the bottom-left corner of the
displayed page. Page rotation and nonzero page-box origins are normalized so
that the coordinates match the rendered page. The `state` event reports each
page's displayed bounding box, so clients do not need to assume a page size.

### Events

```json
{"event": "pong", "schema": "termpdf.control.v1"}
{"event": "error", "schema": "termpdf.control.v1", "message": "unknown command: ..."}
{"event": "goto", "schema": "termpdf.control.v1", "ok": true, "generation": "6f1c...", "page_index": 0}
{"event": "stale", "schema": "termpdf.control.v1", "generation": "6f1c..."}
{"event": "reload", "schema": "termpdf.control.v1", "generation": "6f1c...", "page_count": 6}
{"event": "click", "schema": "termpdf.control.v1", "generation": "6f1c...",
 "page_index": 2, "x": 120.5, "y": 300.25,
 "page_width": 595.0, "page_height": 842.0}
{"event": "cursor", "schema": "termpdf.control.v1", "generation": "6f1c...",
 "page_index": 2, "x": 120.5, "y": 300.25,
 "page_width": 595.0, "page_height": 842.0}
```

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
both carry the generation of the loaded document. They are dropped when no
client is connected. The control interface does not change native scrolling,
selection, link following, or presentation behavior.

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

## External navigation feedback

A successful external `goto` moves the native text cursor, not a separate
cursor system. It then:

- highlights the destination glyph for about one second with a small margin;
- replaces any previous transient highlight;
- leaves text selection state untouched;
- restores the normal cursor appearance after the highlight expires;
- invalidates the highlight when the document reloads.

Viewport positioning uses a vertical anchor at roughly 35% of the usable PDF
viewport with a dead zone of roughly 7% above and below it. A target outside
the dead zone is scrolled to the anchor even when it was already visible.
A target inside the dead zone keeps the current viewport and relies on the
cursor and highlight for feedback. Page boundaries are respected, zoom is
preserved, and horizontal scrolling only happens when the target is outside
the horizontal viewport.

These numeric defaults are intentionally internal. The protocol does not expose
per-request viewport tuning; the behavior is consistent for every integration.

## Socket lifecycle and limits

- The socket file is created with mode `0600` and is unlinked on normal exit.
- An existing path is never unlinked unless it is a socket owned by the current
  user and connecting to it fails with a stale-socket error.
- If the path was replaced after binding, normal cleanup leaves the replacement
  untouched.
- A killed process may leave a stale socket; the next viewer recovers it.
- Reads and writes are nonblocking.
- The read buffer is bounded to 1 MiB. A client that sends an oversized line is
  disconnected.
- At most 64 complete commands are processed per poll. Exceeding the queue
  disconnects the client instead of buffering without bound.
- A slow client that fills the 1 MiB write buffer is disconnected; events are
  never allowed to grow without bound.
- Malformed JSON and unknown commands produce an `error` event without closing
  the connection.
- Client disconnect and reconnect are supported; events emitted while no client
  is connected are discarded.

## Compatibility

When `--control-socket` is omitted, TermPDF creates no socket and behaves
exactly as before. The protocol is versioned by the `schema` field and is
expected to remain additive within `termpdf.control.v1`.
