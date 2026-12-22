# ah-cli

An unofficial Albert Heijn client for your terminal: search products, browse bonus offers and manage your cart.
Uses the undocumented mobile API at `api.ah.nl`. Written in Rust (clap, ureq, crossterm).

> **Not affiliated with Albert Heijn.** ah-cli is a solo hobby project. It is not made, maintained,
> endorsed or sponsored by Albert Heijn, and it is not related to Albert Heijn B.V. or Ahold Delhaize in
> any way. Don't contact AH's customer service about it; open an issue at the source repository instead: [git.clovercloud.cc](https://git.clovercloud.cc/JordyDevrix/ah-cli).
> See [Disclaimer](#disclaimer).

**Documentation:** [architecture](docs/ARCHITECTURE.md) · [use of the AH API](docs/API_USAGE.md) (endpoints,
requests per action, caching and throttling) · [security and privacy](docs/SECURITY_PRIVACY.md) ·
[design decisions](docs/DECISIONS.md). Start at [docs/](docs/README.md).

## Install

```sh
git clone ssh://git@git.clovercloud.cc:443/JordyDevrix/ah-cli.git
cd ah-cli && ./install.sh
```

That's all, on macOS and Linux. The installer sets up whatever is missing and can be rerun at any time
(also to update after a `git pull`):

1. build tools: the Xcode command line tools on macOS, a C compiler on Linux (may ask for your password)
2. Rust, via rustup, if there's none or it's older than the `rust-version` in `Cargo.toml`
3. builds and installs `ah` to `~/.cargo/bin` and adds that to your PATH
4. Tab completion for your shell (bash, zsh or fish)

It ends by starting a fresh shell, so `ah` works right away.

On macOS, settings live in `~/Library/Application Support/ah-cli` and caches in `~/Library/Caches/ah-cli`.

### Updates

ah keeps itself up to date. When you use it in a terminal, it looks for a new release at most once a day, in
a separate background process, so no command waits for it. On Linux (x86-64) and macOS (Apple Silicon and Intel) it installs
the new version by itself and says so the next time you start it. Elsewhere, and when automatic updates are
off, it tells you a new version is there.

```sh
ah update              # install the newest release now
ah update --check      # only say whether there's a newer one
ah update --auto off   # no automatic installs (`on` to turn them back on); AH_NO_UPDATE=1 skips the check
```

A new version is only installed if its SHA-256 matches the checksum published with the release, and if it
starts and reports the expected version. Only then does it replace the old file, in one step, so a failed
update leaves the old `ah` untouched. Builds from a source checkout (`target/…`) are left to cargo: rerun
`./install.sh` after a `git pull`.

## Development

```sh
cargo run -- search hagelslag
cargo test        # unit tests plus end-to-end tests of the binary; no network or AH account needed
```

`src/api.rs` HTTP/GraphQL client · `src/ui.rs` tables, panels, colours · `src/commands.rs` search, product,
bonus, cart, card · `src/tui.rs` full-screen views · `src/login.rs` · `src/complete.rs` shell completion ·
`src/app.rs` the full-screen app · `src/splash.rs` welcome animation · `src/barcode.rs` EAN-13 · `src/main.rs` CLI definition.
The welcome screen is drawn in `src/splash.rs` (original lettering of the name, no AH artwork). See
[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for how it fits together.

### Releases

Every push to `main`, including a merged pull request, is released automatically by
`.forgejo/workflows/release.yml`. The workflow runs the tests, picks the next [semver](https://semver.org)
version from the commits since the last `vX.Y.Z` tag, sets it in `Cargo.toml` with a `Release vX.Y.Z [skip ci]`
commit, tags it, and publishes a release with the commit list and a Linux x86-64 binary.

| Commits since the last release | Version |
|---|---|
| A `BREAKING CHANGE:` line, a `type!:` subject (`feat!: …`), or `[major]` anywhere | major: 1.4.2 → 2.0.0 |
| A subject starting with `feat:` or `feat(scope):`, or `[minor]` anywhere | minor: 1.4.2 → 1.5.0 |
| Anything else | patch: 1.4.2 → 1.4.3 |

`sh scripts/next-version.sh` prints what the next push would release. Pull requests get the tests and
clippy (`.forgejo/workflows/test.yml`). If `main` is a protected branch, the release needs a repository secret
`RELEASE_TOKEN` with permission to push to it.

## Usage

```sh
ah                                  # the full-screen app: views on 1–9, : for commands, ? for help (see below)
ah search hagelslag                 # (alias: ah s) opens the app at a live search; arrow keys, + to add
ah search kaas --bonus --sort price # sort: relevance | price | price-desc | unit-price | name
ah search pindakaas --vegan -n 20   # also --organic, --vegetarian, -c <category id>
ah product 1607                     # product details (--open for ah.nl, --json for raw)
ah bonus                            # this week's offers; `ah bonus koffie`, `ah bonus -c kaas`
ah bonus --mine                     # your own offers: personal ones + products you buy that are on offer
ah bought                           # products you bought before ("Eerder gekocht"), to buy again
ah recipe lasagne                   # Allerhande recipes; `ah recipe 1202418` shows one with its steps
ah store 3584AA                     # stores nearest to a postal code, with opening hours (remembered)
ah map                              # every store on a map; `ah map utrecht` starts at Utrecht
ah categories brood                 # category ids for `search -c`
ah suggest hagel                    # search suggestions

ah login                            # log in with your AH account (your own cart)
ah whoami / ah logout

ah card                             # your Bonuskaart as a barcode, to scan at the till (alias: bonuskaart)
ah card --number <13 digits>       # without logging in: give the 13 digits on the back once

ah cart                             # your cart, editable with the keyboard
ah cart add brood --bonus           # picks the best match (with a discount)
ah cart add 2x melk, kaas, hagelslag x3, 1607
ah cart add brood --pick            # choose from the results yourself
ah cart remove melk                 # (alias: rm) by name, row number or id; -q 1 removes just one
ah cart set hagelslag 4
ah cart clear
ah cart open                        # open ah.nl to check out

ah help cart add                    # help for any command (or: ah cart add --help)
```

### The app

`ah` with no arguments opens a full-screen app, keyboard-driven in the style of k9s: a header with your
account, your cart total and the bonus week, one view at a time in a frame, and the keys for that view at
the bottom.

| Key | |
|---|---|
| 1 – 9 | Search, Offers, Cart, Categories, Bonuskaart, Account, Bought, Recipes, Stores (0: home) |
| m | the store map (on the Home screen; `:map` from anywhere, `m` in the Stores list) |
| : | a command, with Tab completion: `:search kaas`, `:add 2x melk, kaas`, `:product 1607`, `:offers koffie`, `:mine`, `:recipes lasagne`, `:stores 3584AA`, `:cart`, `:card`, `:q` |
| / | search |
| ? | all keys |
| Esc | back (q too; q at a top-level view quits) |
| Ctrl-C | quit |

Commands typed in your shell go straight to the matching view, kubectl style: `ah search "bananen brood"`,
`ah bonus koffie`, `ah cart`, `ah card` and `ah product 1607` open the app there, and the number keys and
`:` work from that point on. On a terminal smaller than 84 × 22 the header is left out.

### Lists

In a terminal, search results, offers, the cart, product pages and `--pick` open full-screen.

`ah search` has a search bar at the top: just type, and the results update when you pause (from 2 letters on, at most one search a second). Results are cached (searches for an hour, until the next
bonus week at most), so paging back or repeating a search is instant and doesn't ask AH again; Ctrl-R or
`--fresh` gets fresh results. `AH_LOG_REQUESTS=<file>` logs every request ah makes
(`ah search` without a term starts with an empty bar). Filters such as `--bonus`, `--vegan` or `--sort`
stay on while you type.

| Key | |
|---|---|
| ↑ ↓ | select a row; continues onto the next or previous page |
| ← → / PgUp PgDn | previous / next page (Home, End: first, last) |
| Enter | product page (offers: the offer's products; `--pick`: choose) |
| + / − | add one of the selected product to your cart / take one out (also while typing a search). Quick presses add up and go to AH as one change after a short pause |
| a | add to cart (in the cart: add something by name) |
| d | cart: remove the item |
| o | open on ah.nl |
| Tab | search: switch between the search bar and the list keys (`/` also goes back to the bar) |
| Esc / q | back (q at a top-level view quits the app) |

The product page (Enter, or `ah product <id>`) takes + / a, − and o too, and shows how many are in your cart.

Pages fill the terminal's height. Piped or with `AH_NO_INTERACTIVE=1` the commands just print one page.

`ah` opens with a short animation; any key skips it, `AH_NO_SPLASH=1` turns it off.

### Your offers, bought before, recipes and stores

- **Your offers** (`m` in Offers, `ah bonus --mine`): the personal offers AH put on your Bonuskaart, and one
  entry with the products you bought before that are on offer this week. Your personal offers also come
  first in the normal offer list. Needs a login.
- **Bought before** (7, `ah bought`): every product you bought, to add again with `+`. Needs a login. Kept in
  memory only, never on disk.
- **Recipes** (8, `ah recipe …`): Allerhande recipes. Enter shows the ingredients; on an ingredient, `+` adds
  the best matching product to your cart and Enter shows all products for it; `p` shows the preparation.
- **Stores** (9, `ah store 3584AA`): the AH stores nearest to a postal code, with today's hours and two weeks
  of opening hours (holidays included). The postal code is remembered in `~/.config/ah-cli/store.json`
  (mode 600); `ah store --forget` removes it. `c` in the list picks another one.

### Store map

`ah map` (or `m` on the Home screen, `:map`, or `m` in the Stores list) shows all 1,100 AH stores on a map of the
Netherlands, with motorways, N-roads, main roads and every town's through roads and main streets, rivers, canals
and lakes, and the names of cities, towns, villages and streets. More detail appears as you zoom in, and road
numbers look like their signs (A2 on red, N201 on yellow).
It's drawn with braille characters, so it works in any terminal with a Unicode font:

| Key / mouse | Does |
|---|---|
| `+` `-`, mouse wheel | zoom (the wheel zooms where the pointer is) |
| arrow keys, `hjkl`, drag | move the map |
| `/` | find a city, town, village, street, postal code or store; Enter or a click jumps there (for a village without an AH, to the nearest one) |
| click, `Tab` / `Shift-Tab` | select a store; the status line shows its address and today's hours |
| `Enter`, click again | the store's address and opening hours |
| `f` / `o` | only supermarkets, AH to go or AH XL / only the stores open now |
| `w` | the whole country again |

Supermarkets are blue, AH to go green, AH XL orange. Zoomed in, stores get their names. The whole store list is
fetched in one request and kept for a day, so moving around the map sends nothing to AH. A full postal code
(`3584AA`) asks AH for the nearest store; everything else is found in that list or in the built-in map data.

Map data: roads, water and places © [OpenStreetMap contributors](https://www.openstreetmap.org/copyright), under
the ODbL; coast and borders from Natural Earth (public domain). The map data is built into ah (about 1.4 MB) by
`scripts/osm-map.py`, so using the map sends nothing to OpenStreetMap.

Not available: activating personal offers (no documented call; AH assigns them to your card itself) and stock or
shelf location per store (not found in the API).

### Bonuskaart barcode

`ah card` shows your Bonuskaart as an EAN-13 barcode, black on white whatever your terminal's colours,
as large as the window allows, so the scanner at the till can read it off your laptop or phone screen
(a terminal of 117 columns or wider draws one character per bar, which reads best; turn the brightness up).
When you're logged in the number comes from your account; it's also kept in `~/.config/ah-cli/card.json`
(mode 600) so the barcode works offline. `ah card --forget` or `ah logout` removes it.

Every command takes `--fresh` (skip the cache) and every listing command `--json`. Set `AH_NO_INTERACTIVE=1` to disable the interactive views, `NO_COLOR=1`
to disable colours. Short aliases: `s` (search), `b` (bonus), `c` (cart), `c a` (cart add), `c ls`, `c rm`.

## Login

`ah login` opens the AH login page. After you log in, AH redirects to an `appie://login-exit?code=…`
link, which `ah` registers itself to receive, so the terminal continues on its own (allow the browser
to open the link when it asks):

- Linux: a hidden `ah-cli-login.desktop` entry, made the default for `x-scheme-handler/appie`.
- macOS: a small background app, `ah-cli login.app` in `~/Library/Application Support/ah-cli`, built
  with `osacompile` and registered as the `appie://` handler. (Only app bundles can claim link schemes on
  macOS, and they receive the link as an Apple Event, so a plain command can't.)

If that doesn't work, open DevTools → Network before logging in, find the `appie://login-exit?code=…`
request and paste it into the terminal. Tokens are stored in `~/.config/ah-cli/session.json` (mode 600) and refreshed automatically.

Without logging in, the cart commands use a temporary anonymous cart.

## How the API was mapped

More detail, including how many requests each action makes, is in [docs/API_USAGE.md](docs/API_USAGE.md).

GraphQL introspection is disabled at `https://api.ah.nl/graphql`, but validation errors still give away
argument types, so the schema was mapped by probing it from the outside. The AH app was not decompiled,
and no AH source code or internal documentation was used. What's used:

| Purpose | Call |
|---|---|
| Anonymous token | `POST /mobile-auth/v1/auth/token/anonymous` `{"clientId":"appie"}` |
| Login / refresh | `POST /mobile-auth/v1/auth/token` `{clientId, code}`, `…/token/refresh` `{clientId, refreshToken}` |
| Search | `productSearch(input: {query, page, size, bonus: ALL, taxonomyId, properties})` |
| Product(s) | `product(id: Int!)`, `products(productsInput: [{id}])` |
| Cart | `basket { items summary }`, `basketItemsAdd(items: [{id, quantity}])` (adds), `basketItemsUpdate` (sets; 0 removes) |
| Offers | `bonusSegments`, `bonusCategories` |
| Account | `member { name { first last } emailAddress }` |
| Bonuskaart | `member { cards { bonus } }` (13 digits, EAN-13) |
| Suggestions / categories | REST `GET /mobile-services/product/search/v2/suggestions?query=`, facets of `…/search/v2` |

The response is always gzipped. The price subgraph fails on very large pages, so sorted searches
fetch results in chunks of 200.

## Disclaimer

ah-cli is an independent, unofficial project by one person. It is **not** made, maintained, endorsed or
sponsored by Albert Heijn, and it is not affiliated with Albert Heijn B.V. or Ahold Delhaize. "Albert
Heijn", "AH", "Appie" and the AH logo are trademarks of their owners; they are named here only to say what
the program works with. This repository contains no AH logo, artwork, source code or documentation.

ah-cli talks to the same endpoints the AH app uses, as a client for your own account. That API is
undocumented and can change or stop working at any time, and AH may not like it being used by other
clients (see AH's terms and conditions). Use it for your own shopping, keep the request rate low, and
use it at your own risk. You log in on AH's own website; ah-cli never sees your password, and your
tokens stay on your machine.

## License

Copyright (C) 2026 Jordy (JordyDevrix). ah-cli is free software under the
[GNU Affero General Public License v3.0 or later](LICENSE), with the additional terms in [NOTICE](NOTICE).
In short:

- Use, change and share it freely, for any purpose.
- You may make money with it, but your version (including your changes) must stay open source under the
  same license, also when you offer it as a network service. Closed-source versions are not allowed.
- Keep the copyright and author notices, don't claim you made it, and mark modified versions as such.
