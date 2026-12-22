# Architecture

ah-cli is a single Rust binary, `ah`, with no server component. It talks to Albert Heijn's API over HTTPS,
renders in the terminal, and keeps a few small files in the user's own config and cache directories.

```
            ┌──────────────────────── ah (one process) ────────────────────────┐
  user ───▶ │ main.rs     command line (clap)                                  │
            │   │                                                              │
            │   ├─▶ shell.rs    interactive shell (rustyline) ─┐               │
            │   │     └─ splash.rs  welcome banner / animation │               │
            │   ├─▶ commands.rs one function per command ◀─────┘               │
            │   │     ├─ tui.rs      full-screen lists, product page, card     │
            │   │     ├─ ui.rs       tables, panels, colours, formatting       │
            │   │     └─ barcode.rs  EAN-13 for the Bonuskaart                 │
            │   ├─▶ login.rs    OAuth login in the browser                     │
            │   └─▶ complete.rs shell completion + small disk caches           │
            │                                                                  │
            │ api.rs  the only module that does network I/O ─────────────────────┼──▶ api.ah.nl
            └──────────────────────────────────────────────────────────────────┘
```

## Modules

| Module | Responsibility |
|---|---|
| `main.rs` | The command-line interface (clap derive): commands, options, help text, and dispatch to `commands.rs`. |
| `api.rs` | Everything that touches the network: tokens and their refresh, GraphQL and REST calls, the in-memory search cache, the bonus card number, and small helpers that read product fields. No other module builds a request. |
| `commands.rs` | One function per command (`search`, `product`, `bonus`, `cart …`, `card`, …). Decides between full-screen and plain output, matches free text to products for `cart add`, and pages through results. |
| `tui.rs` | Full-screen, keyboard-driven views: product lists, offers, the cart, the product picker, the product page and the Bonuskaart. Owns raw mode and the alternate screen, restored on drop (also when panicking). |
| `ui.rs` | Rendering without I/O: colours (with 256-colour fallback and `NO_COLOR`), tables that fit the terminal, panels, title bars, key labels, prices in Dutch notation. |
| `shell.rs` | The interactive shell started by `ah` with no arguments: history, completion, hints, and a prompt with login state and cart total. |
| `splash.rs` | The welcome banner and its short animation (a small character canvas rendered frame by frame). |
| `barcode.rs` | EAN-13 encoding and drawing with block characters. Pure functions, fully unit-tested. |
| `login.rs` | The login flow: opens AH's login page and receives the `appie://login-exit?code=…` redirect through a small URL handler it registers (Linux: a hidden `.desktop` entry; macOS: a tiny AppleScript app). Pasting the code works too. |
| `complete.rs` | Dynamic shell completion (product words, category ids, cart items) and `ah completion --install`; disk caches for category lists. |

The split keeps I/O at the edges: `api.rs` does network I/O, `tui.rs` does terminal I/O, and `ui.rs`,
`barcode.rs` and most of `commands.rs` are plain functions over JSON values, which is what the tests target.

## How a command runs

`ah search hagelslag` in a terminal:

1. `main.rs` parses the arguments into `Cmd::Search` and calls `commands::search`.
2. `commands::search` builds `SearchParams` and a `Pages` source, sees that stdout is a terminal, and opens
   `tui::List` in search mode.
3. The list asks `Pages` for the page it needs; `Pages` calls `api::search`, which serves a cached result if
   it has one (see [caching](API_USAGE.md#caching-and-throttling)) and otherwise sends one GraphQL request.
4. `api::gql` gets a token from `api::token` (the cached one, refreshed only when it is about to expire),
   sends the request, and on a `401` refreshes once and retries once.
5. `ui::product_table` renders the rows to fit the terminal; `tui` draws the frame and waits for keys.

The same command piped (`ah search hagelslag | less`) or with `AH_NO_INTERACTIVE=1` prints one page as a plain
table instead, and `--json` prints AH's data as is. Every command works without a terminal.

## Dependencies and why

All dependencies are well-known crates. The list is kept short on purpose; each earns its place:

| Crate | Why |
|---|---|
| `clap`, `clap_complete` | Command-line parsing, help, and completion for bash, zsh and fish that calls back into `ah` for product names. |
| `ureq` + `rustls` (ring) | A small, blocking HTTP client with TLS in Rust. No OpenSSL; the `ring` backend keeps the C part of the build small, so installing works on a fresh macOS or Linux machine. |
| `serde_json` | JSON for requests, responses and the small files on disk. |
| `flate2` | The API gzips responses even when not asked to. |
| `regex` | Parsing `2x melk`, login codes, and ANSI-aware text width. |
| `dirs` | The platform's config and cache directories (XDG on Linux, `~/Library/…` on macOS). |
| `rustyline` | Line editing, history and completion in the interactive shell. |
| `crossterm` | Raw mode, the alternate screen and key events for the full-screen views. |
| `indicatif` | The spinner while a request runs. |
| `unicode-width` | Correct column widths for accented, wide and symbol characters. |
| `open` | Opening ah.nl and the login page in the browser. |
| `libc` | Terminal size and waiting on stdin during login (Unix). |

No async runtime: the tool makes one request at a time (two at most, see
[API usage](API_USAGE.md#how-many-requests)), so blocking I/O is simpler and enough.

## Files on disk

ah-cli writes only to the user's own directories. On Linux these are `~/.config/ah-cli` and
`~/.cache/ah-cli`; on macOS `~/Library/Application Support/ah-cli` and `~/Library/Caches/ah-cli`.

| File | Contents | Lifetime |
|---|---|---|
| config `session.json` | Login tokens (access, refresh, expiry). Mode 600. | Until `ah logout`. |
| config `card.json` | The Bonuskaart number, so the barcode works offline. Mode 600. | Until `ah card --forget` or `ah logout`. |
| cache `anonymous.json` | An anonymous token for use without logging in. Mode 600. | Reused until shortly before it expires. |
| cache `categories.json`, `bonus-categories.json` | Category names and ids for completion and `-c`. | Refreshed after 24 h and 6 h. |
| cache `history` | The interactive shell's command history. | Kept. |
| cache `login-callback` | The login redirect, briefly, while `ah login` waits for it. | Deleted after use. |
| Linux: `~/.local/share/applications/ah-cli-login.desktop`; macOS: `ah-cli login.app` in the config directory | The handler for `appie://login-exit` links, so the browser can hand the login code back. | Kept; harmless when unused. |

Files with secrets are written atomically (temporary file, then rename) with mode 600 from the start.

## Error handling

- Network errors, timeouts and HTTP errors become one readable line (`✗ Could not reach api.ah.nl: …`)
  and a non-zero exit status. Nothing panics on bad or unexpected data: every JSON field is read with a
  default.
- A `401` triggers one token refresh and one retry. An expired login says so and asks for `ah login`.
- No other automatic retries, so an outage or a refusal from AH never turns into repeated requests.
- Every request has a timeout: 20 s in general, 8 s for the card, 4 s for the cart total in the prompt and 2 s
  for completion suggestions, so the shell never hangs on the network.
- Full-screen views restore the terminal on every exit path, including panics, through `Drop`.

## Platforms

Linux and macOS, on x86-64 and ARM. `install.sh` installs the build tools and Rust if needed, builds the binary,
puts it on the `PATH` and installs shell completion; it is safe to run again. Terminals without 24-bit colour get
256 colours, `NO_COLOR` turns colours off, and narrow or short terminals get simpler layouts.

## Tests

`cargo test` runs about 50 tests and needs neither network access nor an AH account:

- **Unit tests** for the pure parts: login-code parsing, URL and percent encoding, product field helpers,
  prices in Dutch notation, colour conversion, text width and truncation, quantity parsing (`2x melk`), cart
  matching, sorting and paging, the search cache (keys, expiry, size limit), the search throttle (including a
  simulated slow typist), the title bar and key labels, the banner and every frame of its animation, and the
  barcode (code tables checked against the EAN-13 rules, every first digit encoded and decoded back again).
- **End-to-end tests** (`tests/cli.rs`) run the real binary with its home, config and cache directories pointed
  at a temporary directory: help and version, the disclaimer in `--help`, argument errors, completion scripts,
  and saving, reading and forgetting a card number.

Behaviour that needs a real terminal (the animation, full-screen lists, live search) was also checked by
driving the binary through a pseudo-terminal.
