# Architecture

ah-cli is a single Rust binary, `ah`, with no server component. It talks to Albert Heijn's API over HTTPS,
renders in the terminal, and keeps a few small files in the user's own config and cache directories.

```
            ┌──────────────────────── ah (one process) ────────────────────────┐
  user ───▶ │ main.rs     command line (clap)                                  │
            │   │                                                              │
            │   ├─▶ commands.rs one function per command ───────┐              │
            │   │                                               ▼              │
            │   ├─▶ app.rs      full-screen app: views, keys, `:` commands     │
            │   │     ├─ splash.rs  welcome banner / animation                 │
            │   │     ├─ tui.rs      lists, product page, card, the frame      │
            │   │     ├─ ui.rs       tables, panels, colours, formatting       │
            │   │     └─ barcode.rs  EAN-13 for the Bonuskaart                 │
            │   ├─▶ login.rs    OAuth login in the browser                     │
            │   └─▶ complete.rs shell completion + small disk caches           │
            │                                                                  │
            │ api.rs  the only module that does network I/O ─────────────────────┼──▶ api.ah.nl
            │   └─ cache.rs  memory + disk cache, cooldown, request log          │
            └──────────────────────────────────────────────────────────────────┘
```

## Modules

| Module | Responsibility |
|---|---|
| `main.rs` | The command-line interface (clap derive): commands, options, help text, and dispatch to `commands.rs`. |
| `api.rs` | Everything that touches the network: one shared HTTPS connection, tokens and their refresh, GraphQL and REST calls, the remembered cart, the bonus card number, and small helpers that read product fields. No other module builds a request. |
| `cache.rs` | Caching of AH's answers in memory and on disk, with a lifetime per kind of data and expiry at the start of each bonus week; older data as a stand-in when AH can't be reached; the request log. |
| `commands.rs` | One function per command (`search`, `product`, `bonus`, `cart …`, `card`, …). Decides between the app and plain output, matches free text to products for `cart add`, and pages through results. |
| `update.rs` | Updates: finds the latest release on the project's Forgejo, checks the binary's SHA-256, tries it out (`--version`), then swaps it in with an atomic rename. In terminals, a detached `ah update --background` process does this once a day; `ah update` does it at once. |
| `map.rs` | The store map: projection, braille drawing with clipped lines, markers and labels that don't overlap, search over towns, streets and stores, keys and mouse. The coast and borders are in `map_outline.txt` (Natural Earth, public domain, simplified to about 1,000 points); roads, water and places in `map_osm.txt.gz` (© OpenStreetMap contributors, ODbL; 290,000 points and 2,458 places, about 1.4 MB), made by `scripts/osm-map.py`. Loading it takes about 30 ms when the map opens, and a frame under 3 ms. |
| `app.rs` | The full-screen app (`ah` with no arguments, or `ah search …` and friends in a terminal): the views and how to switch between them (1–9, Esc, q), the header, breadcrumbs, the `:` command line and the help screen. |
| `tui.rs` | The views themselves: product lists, offers, categories, the cart, the product picker, the product page and the Bonuskaart, and the frame they are drawn in. Every view returns how it was left (`Exit`: back, quit, or another view), so `app.rs` decides where to go next. Owns raw mode and the alternate screen, restored on drop (also when panicking). |
| `ui.rs` | Rendering without I/O: colours (with 256-colour fallback and `NO_COLOR`), tables that fit the terminal, panels, title bars, key labels, prices in Dutch notation. |
| `shell.rs` | Whether stdin and stdout are a terminal, and a plain one-line prompt (for `cart clear`). |
| `splash.rs` | The welcome screen: the name decrypting out of noise, then a boot log of local state (version, login, cached answers, bonus week). Frames are pure functions of the frame number, so they are tested without a terminal. |
| `barcode.rs` | EAN-13 encoding and drawing with block characters. Pure functions, fully unit-tested. |
| `login.rs` | The login flow: opens AH's login page and receives the `appie://login-exit?code=…` redirect through a small URL handler it registers (Linux: a hidden `.desktop` entry; macOS: a tiny AppleScript app). Pasting the code works too. |
| `job.rs` | Requests off the key loop: a view starts one on a thread, keeps drawing (with a turning spinner) and reading keys, and takes the result when it's in. `tui::busy` (Esc cancels; keys typed meanwhile are kept), `tui::wait` (for cart changes, which can't be called back) and `tui::loading` (a view's first load) are built on it. |
| `complete.rs` | Dynamic shell completion (product words, category ids, cart items) and `ah completion --install`; disk caches for category lists. |

The split keeps I/O at the edges: `api.rs` does network I/O, `tui.rs` does terminal I/O, and `ui.rs`,
`barcode.rs` and most of `commands.rs` are plain functions over JSON values, which is what the tests target.

## How a command runs

`ah search hagelslag` in a terminal:

1. `main.rs` parses the arguments into `Cmd::Search` and calls `commands::search`.
2. `commands::search` builds `SearchParams`, sees that stdout is a terminal, and starts the app with
   `app::run(View::Search(…))`, which opens `tui::List` in search mode inside the app's frame.
3. The list asks `Pages` for the page it needs; `Pages` calls `api::search`, which asks `cache::get`: a
   cached answer when there is a valid one (see [caching](API_USAGE.md#caching)), otherwise one GraphQL
   request, whose answer is then cached.
4. `api::gql` gets a token from `api::token` (the cached one, refreshed only when it is about to expire),
   sends the request, and on a `401` refreshes once and retries once.
5. `ui::product_table` renders the rows to fit the frame; `tui` draws the header, the frame and the keys,
   and waits for a key. A number key or a `:` command ends the list with `Exit::Go(view)`, and `app::run`
   opens that view next; Esc ends it with `Exit::Back`.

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
| `crossterm` | Raw mode, the alternate screen and key events for the full-screen views. |
| `indicatif` | The spinner while a request runs. |
| `unicode-width` | Correct column widths for accented, wide and symbol characters. |
| `open` | Opening ah.nl and the login page in the browser. |
| `libc` | Terminal size and waiting on stdin during login (Unix). |

No async runtime: the tool makes few requests (see [API usage](API_USAGE.md#how-many-requests)), so blocking
I/O is simpler and enough. The full-screen app runs them on plain threads (`job.rs`), so the keys never wait for
the network ([decision 19](DECISIONS.md#19-requests-run-beside-the-keys-not-in-their-way-december-2026)).

## Files on disk

ah-cli writes only to the user's own directories. On Linux these are `~/.config/ah-cli` and
`~/.cache/ah-cli`; on macOS `~/Library/Application Support/ah-cli` and `~/Library/Caches/ah-cli`.

| File | Contents | Lifetime |
|---|---|---|
| config `session.json` | Login tokens (access, refresh, expiry). Mode 600. | Until `ah logout`. |
| config `card.json` | The Bonuskaart number, so the barcode works offline. Mode 600. | Until `ah card --forget` or `ah logout`. |
| config `store.json` | The postal code last used for stores. Mode 600. | Until `ah store --forget`. |
| config `update.json` | `{"auto": false}` when automatic updates are turned off. | Until `ah update --auto on`. |
| cache `update.json` | When ah last looked for an update, the newest version, what it installed, and whether it told the user. | Overwritten at each check. |
| cache `anonymous.json` | An anonymous token for use without logging in. Mode 600. | Reused until shortly before it expires. |
| cache `api/*.json` | Cached answers: searches, product details, offers, facets, suggestions, recipes, stores. Mode 600. | Hours to 7 days by kind, see [caching](API_USAGE.md#caching); files older than a week are deleted; cleared at login and logout. |
| cache `cooldown` | The time until which nothing is sent, after AH answered `429`. | Until that time. |
| cache `categories.json`, `bonus-categories.json` | Category names and ids for completion and `-c`. | Refreshed after 24 h and 6 h. |
| cache `history` | The command history of the earlier interactive shell (versions before the app). No longer written. | Kept; safe to delete. |
| cache `login-callback` | The login redirect, briefly, while `ah login` waits for it. | Deleted after use. |
| Linux: `~/.local/share/applications/ah-cli-login.desktop`; macOS: `ah-cli login.app` in the config directory | The handler for `appie://login-exit` links, so the browser can hand the login code back. | Kept; harmless when unused. |

Files with secrets are written atomically (temporary file, then rename) with mode 600 from the start.

## Error handling

- Network errors, timeouts and HTTP errors become one readable line (`✗ Could not reach api.ah.nl: …`)
  and a non-zero exit status. Nothing panics on bad or unexpected data: every JSON field is read with a
  default.
- A `401` triggers one token refresh and one retry. An expired login says so and asks for `ah login`.
- No other automatic retries, so an outage or a refusal from AH never turns into repeated requests.
- A `429` starts a cooldown during which no `ah` process sends anything. While AH can't be reached, cached
  data up to a week old is shown instead, labelled as such
  (see [API usage](API_USAGE.md#when-ah-says-slow-down-or-cant-be-reached)).
- Every request has a timeout: 20 s in general, 8 s for the card, 4 s for the cart total in the app's header and 2 s
  for completion suggestions, so the shell never hangs on the network.
- Full-screen views restore the terminal on every exit path, including panics, through `Drop`. A panic on a
  request's thread is passed on to the view that waits for it, so it ends the same way.
- In the app, a slow or unreachable AH never freezes the keys: requests run beside them, and Esc cancels a wait.

## Platforms

Linux and macOS, on x86-64 and ARM. `install.sh` installs the build tools and Rust if needed, builds the binary,
puts it on the `PATH` and installs shell completion; it is safe to run again. Terminals without 24-bit colour get
256 colours, `NO_COLOR` turns colours off, and narrow or short terminals get simpler layouts.

## Tests

`cargo test` runs about 50 tests and needs neither network access nor an AH account:

- **Unit tests** for the pure parts: the cache (lifetimes, bonus-week expiry, stand-in data when offline,
  size limits, disk entries checking their key), login-code parsing, URL and percent encoding, product field helpers,
  prices in Dutch notation, colour conversion, text width and truncation, quantity parsing (`2x melk`), cart
  matching, sorting and paging, the search keys, the search throttle (including a
  simulated slow typist), the title bar and key labels, the welcome screen and every frame of its animation, and the
  barcode (code tables checked against the EAN-13 rules, every first digit encoded and decoded back again).
- **End-to-end tests** (`tests/cli.rs`) run the real binary with its home, config and cache directories pointed
  at a temporary directory: help and version, the disclaimer in `--help`, argument errors, completion scripts,
  and saving, reading and forgetting a card number.

Behaviour that needs a real terminal (the animation, full-screen lists, live search) was also checked by
driving the binary through a pseudo-terminal. The recipes, stores, your offers and bought-before views were checked that way
against the live API (personal data only by its shape and counts).

Pull requests run the tests and clippy in Forgejo Actions (`.forgejo/workflows/test.yml`); every push to
`main` runs them again before it is released (`.forgejo/workflows/release.yml`, see
[decision 16](DECISIONS.md#16-releases-on-every-push-to-main-versioned-by-semver-december-2026)).
