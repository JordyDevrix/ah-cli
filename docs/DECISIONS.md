# Design decisions

Each entry gives the choice, the reason, and the alternatives that were considered. Newest first.

---

## 19. Requests run beside the keys, not in their way (December 2026)

**Choice.** In the full-screen app, requests to AH run on their own thread (`job.rs`) while the view keeps
drawing and reading keys. A list fetches its pages that way, `+` and `-` are sent that way, and the header's
account name and cart load that way at startup. Opening something that has to wait for AH (a view, an offer, a
recipe, a product) shows a turning spinner: Esc cancels it, and other keys pressed meanwhile are played back
afterwards. A cart change can't be called back once it's sent, so it can't be cancelled; it shows the spinner
until AH has it. A list sends one request at a time: what's asked for while one runs (more typing, another page)
waits for it, and only the newest wish goes out.

**Why.** Each request used to block the key loop. On a slow connection (a phone's hotspot, a train) a search
after a pause took 5–10 s: ureq closes idle connections after 15 s and AH's DNS answers expire within 20 s, so
DNS, TCP, TLS and the request each cost a round trip. Measured at 1.3 s per round trip: one key press took
7.5 s to appear before this, and 10 ms after.

**Also.** `+` no longer reads the cart before it shows anything. When the cart wasn't seen in the last 20 seconds,
the press is kept as "one more", and the sum is made with the cart read when the change is sent: the same
requests as before, only later. Refreshing the login token is serialized, because two threads refreshing at once
would both spend the same refresh token.

**Rejected.** An async runtime: a few threads do it, without changing `api.rs`. Keeping connections open longer
(`max_idle_age`): it helps only after short pauses, and the screen would still freeze for every request.

## 18. ah updates itself (December 2026)

**Choice.** In a terminal, ah looks for a new release at most once a day and installs it unless the user turned
that off. `ah update` does it on request. The daily work runs in a detached process (`ah update --background`, in
its own process group). A thread would die with a quick command like `ah cart`, and Ctrl-C in the terminal would
stop it halfway. The detached process runs silently and records what happened; the next run tells the user.

**Why automatic.** The API is undocumented: when AH changes it, the old versions break. Users then need a fix
quickly, and many won't follow the repository.

**Safety.**
- The download must match the release's SHA-256 checksum.
- The new binary must run here and report the expected version before it replaces anything (this catches a
  binary that doesn't fit the system's libraries).
- The swap is one atomic rename in the binary's own folder, so ah is never half-replaced.
- Development builds (inside a Cargo `target` folder) and platforms without a release binary are never
  touched.
- The check runs only in a terminal, never in scripts or pipes, so a scripted `ah … --json` stays predictable.
- A failed check or install is retried after an hour, a successful check after a day. Temp files left by an
  update that was cut short (the machine turned off) are removed the next time.

**Privacy.** The check goes only to the project's own release server, named by `repository` in Cargo.toml.
That way a fork updates from itself. It sends no account or usage data (see
[Security and privacy](SECURITY_PRIVACY.md)). `AH_NO_UPDATE=1` turns it off entirely.

**Platforms.** Releases carry binaries for Linux x86-64 and macOS, both Apple Silicon (macOS 11 and later)
and Intel (10.12 and later). There is no Mac runner, so the macOS ones are cross-compiled on the Linux runner
with cargo-zigbuild, which uses Zig as the linker:
- Apple's SDK isn't needed and isn't used (its license allows it only on Apple hardware). For that, ah links
  no Apple frameworks: the one place that calls them, making ah the handler for `appie://` logins, loads
  CoreFoundation and CoreServices at runtime with `dlopen`, as Rust's standard library does itself.
- Apple Silicon runs only signed code. Zig signs the binary ad hoc. Stripping is off for these builds, because
  it would change the file after signing, and `scripts/check-macos-signature.py` recomputes the signature's
  page hashes, so a broken signature stops the release.
- The updater signs each new binary ad hoc once more with the Mac's own `codesign` before trying it out.

Building and signing are checked in CI; running on a real Mac isn't, as there is none.

**Still open.** Signed releases (minisign or similar), so that even a compromised release server couldn't push
a binary; and binaries for Linux on ARM.

---

## 17. A store map drawn in braille, with the mouse (December 2026)

**Choice.** `ah map` draws all AH stores on a map of the Netherlands in braille characters (2 × 4 dots per
character), with a public-domain outline (Natural Earth, simplified to about 1,000 points and built into the
binary). Keys and the mouse zoom and move it. A search over the store list finds towns, streets, postal codes
and stores.

**Why not real map tiles.** Street maps from OpenStreetMap or similar would mean a second outside service
that sees where the user looks, under its own usage rules. Pictures in the terminal (sixel, kitty) work only
in some terminals. Braille works in every terminal with a Unicode font and fits the rest of the app.

**Requests.** All stores come in one request (about 270 KB compressed), cached for a day. Moving, zooming,
filtering and searching use that list and send nothing. Only a full postal code asks AH for the nearest store,
because AH has no call to look up a postal code's location. "Today" and "open now" are worked out from the
dates in the answer, not from AH's own today marker, so a cached answer from yesterday still shows the right
hours.

**Roads, water and places (added later the same month).** The map is easier to follow with roads, rivers and
place names, so these come from OpenStreetMap:
- motorways, trunk, primary, secondary and tertiary roads (the last two with their street names), rivers,
  shipping canals and lakes;
- every city, town and village.

`scripts/osm-map.py` fetches them once from the Overpass API and simplifies the lines to 10–20 m. It writes them
delta-encoded and gzipped (about 1.4 MB) into the binary. Segments of the same road with the same name are
joined into one line, which keeps the 200,000 secondary and tertiary roads small.

Local streets (residential and rural roads, about 616,000 in OpenStreetMap) are left out: they'd add about 10 MB
to the binary and to every update, and over 100 MB of memory while the map is open.

Natural Earth was considered and rejected: it is public domain, but at this scale it has only the big rivers and
a rough motorway network. OpenStreetMap's ODbL asks for attribution, so the map always shows "© OpenStreetMap
contributors". The data file is a derived database under the ODbL, which is noted in NOTICE and in the file
itself. Using the map still sends nothing anywhere: no tiles, no requests to OpenStreetMap.

Detail grows with zoom: motorways and lakes always, rivers from the first zoom step, N-roads, canals and main
roads further in, then secondary and tertiary roads, and street names at the 500 m scale. Water is a darker blue than the supermarkets, so the stores stay visible.

**Mouse.** Mouse reporting is switched on only while the map is shown, and switched off when leaving it, also
on a crash, so the terminal's own selection and scrolling work everywhere else.

---

## 16. Releases on every push to main, versioned by semver (December 2026)

**Choice.** A Forgejo Actions workflow releases every push to `main`: tests first, then the next version
from the commits since the last tag (`feat:` → minor, `BREAKING CHANGE` / `type!:` → major, otherwise patch;
`[minor]` / `[major]` work in any message), a version commit, a tag and a release with a Linux binary.

**Why.** Users of a client for an undocumented API need to know which version they run when AH changes
something: `ah --version` and the release list must match. Deciding the version from the commits means a
release needs no manual step and no one forgets to bump `Cargo.toml`.

**How it is kept safe.**
- Nothing is released unless `cargo test` and clippy pass on that exact commit.
- The version commit carries `[skip ci]` and is skipped by the workflow, so a release never triggers another.
- If `main` moves on during a release, the push is refused and nothing is tagged; the next push releases both.
- The workflow uses no third-party actions, only git, cargo, curl and jq in the official Rust image, so
  nothing outside this repository runs with its token.
- The version rules live in `scripts/next-version.sh`, so anyone can run them locally.

---

## 15. Your offers, bought before, recipes and stores (December 2026)

**Choice.** Four features from the AH app, each a view in the app and a plain command: your own offers
(`m` in Offers, `ah bonus --mine`), products you bought before (`ah bought`), Allerhande recipes with their
ingredients (`ah recipe`), and stores with opening hours (`ah store`).

**How the calls were found.** Other open-source AH clients document the purchase-history search, the
personal bonus page and the recipe queries. The store search wasn't documented anywhere, and AH has switched
off GraphQL introspection. It was found from the API's own error messages ("Cannot query field …", "Did you
mean …"), with read-only queries only. Every call was then checked against the live API before code was
written.

**Left out on purpose.**
- *Activating personal offers.* No documented call, and the personal offers AH returns are already
  assigned to the card. Calls that change an account are not guessed.
- *Stock and shelf location per store.* Not found in any source or error message.
- *Adding a whole recipe to the cart at once.* Recipes list pantry items (salt, oil, water) and amounts in
  kitchen units. Per ingredient, `+` adds the best match and Enter shows the choices, so the user decides.

**Privacy.** Purchase history and the products-you-buy-on-offer list are personal, so they are never written
to disk (decision 12). Recipes and stores are public and cached on disk. The postal code for stores is kept
only because the user typed it, in a file only they can read, and `ah store --forget` removes it.

---

## 14. + and - in the app are batched (December 2026)

**Choice.** Pressing `+` or `-` updates the screen at once, but the change goes to AH only 0.6 s after the
last press, as one request with the final quantity: `basketItemsUpdate` for products already in the cart,
`basketItemsAdd` for new ones. Changes still waiting are sent before anything that reads the cart or leaves
the view (Enter, Esc, another view, quitting). Moving the selection doesn't send them, so a few products can
go together in one request.

**Why.** Pressing `+` five times used to send five requests one after another, each waiting for the last.
Both cart mutations take a list of products with quantities (verified against the live API), so one
request does the same. Sending the final quantity instead of "one more" also means a repeated request
can't add anything twice.

**Trade-off.** A change that fails (out of stock, offline) is reported after the pause instead of on the key
press. The message then says the cart was not updated, and the cart view goes back to what AH has.

**Alternatives considered.**
- *Send each press but don't wait for it.* Still one request per press, and the answers could arrive out of
  order.
- *A longer pause.* Fewer requests for slow pressers, but a slower confirmation for everyone. 0.6 s is about
  the search pause (decision 11).

---

## 13. A full-screen app instead of a line-based shell (December 2026)

**Choice.** `ah` with no arguments opens a full-screen app in the style of k9s instead of a shell where
you type commands. Views (search, offers, cart, categories, Bonuskaart, account) sit on the number keys,
Esc goes back, `:` opens a short command line for the few things that are quicker to type
(`:add 2x melk, kaas`), and `?` lists every key. Commands typed in your own shell (`ah search "bananen
brood"`, `ah cart`, …) open the app at that view, the way `kubectl` and `k9s -c` relate.

**Why.**
- Shopping is mostly browsing: moving through results, offers and the cart. That works better with arrow
  keys than with retyped commands, and the full-screen lists already existed.
- One way in for everything. The typed commands didn't go away. They are the same commands as before, and
  scripts and pipes still get plain text (decision 2).
- A header that is always visible shows what a shell prompt used to (login state, cart total) plus the
  bonus week, without asking AH again on every redraw: the cart total comes from the last cart answer
  (decision 12).

**How.** Every view returns an `Exit` (back, quit, or another view), and `app::run` is the only place that
decides what opens next. Views don't call each other, apart from nested ones (an offer's products, a
product page), which add a breadcrumb. The header is left out on terminals under 84 × 22 so that small
windows still have room for the list.

**Alternatives considered.**
- *Keep the shell next to the app.* Two interactive modes to learn and maintain, for little gain: typed
  commands are covered by `:` and by the plain `ah …` commands.
- *A TUI framework (ratatui).* More capable, but the views already draw with a few small functions, and a
  framework would have meant rewriting all of them for a mostly visual change.

---

## 12. Cache everything that is public, nothing that is personal (December 2026)

**Choice.** A cache layer (`src/cache.rs`) in memory and on disk, shared by every `ah` process. Each kind of
data has its own lifetime (search 1 h, products and offers 6 h, suggestions 7 days), and everything with
prices or offers also expires when a new bonus week starts. The cart lives in memory only and is reused
from the answer of the last cart change.

Other parts of the same change:

- One HTTPS connection per process.
- A shared cooldown after `429`.
- Older cached data, labelled, when AH can't be reached.
- `--fresh`, Ctrl-R, and a request log anyone can switch on.

**Why.** The aim is that nothing is asked twice. Measured in a clean profile:

- Six common commands run twice: 13 requests without the cache, 7 with it. The second round sends none.
- A live-search session plus a repeat later: 16 searches without the cache, 7 with it.

Labelling cached prices and offering Ctrl-R keeps it honest for the user.

**Rejected:**

- **Prefetching likely pages:** fewer waits, but more requests.
- **Caching the cart on disk:** personal, and it changes in the app.
- **A shared cache across users:** a server, and personal data in it.
- **Caching past the bonus week:** wrong prices for the new week.

## 11. Live search: a pause, a gap and a minimum length (December 2026)

**Choice.** Search 0.5 s after the last key press, never sooner than 1 s after the previous search, and only
from 2 letters. Enter searches right away.

**Why.** The first version searched after a 0.3 s pause. That is fine for fast typists, but someone who types
slowly sent a request for almost every letter. With the gap, slow typing of a 9-letter word sends 5 searches,
measured in a pseudo-terminal, down from 8–9. Fast typing sends 1.

**Rejected.** A longer pause alone (makes search feel slow for everyone). Filtering earlier results locally
while typing (AH's search ranks and matches words in ways a substring filter can't reproduce, so the results
would be wrong).

## 10. An in-memory search cache (December 2026, replaced by 12)

**Choice.** Cache search results in memory for 5 minutes. Superseded by the general cache of decision 12,
which added disk, the bonus-week expiry that made a longer lifetime safe, and cached-price labels.

## 9. At most 2 requests in flight (December 2026)

**Choice.** Sorting by price across all results fetches up to 5 pages of 200 products, 2 at a time.

**Why.** ah-cli sorts on the client (by price, price per unit or name), so it needs the result set. Fetching
it all at once was a burst of 5 parallel requests. 2 at a time is gentler, for a slightly longer wait. The
result set is then cached, so re-sorting and paging are free.

## 8. The Bonuskaart as an on-screen EAN-13 (December 2026)

**Choice.** `ah card` draws the card's own EAN-13 barcode with block characters, black on a forced white
background, as wide as the window allows. Scale steps are 2 characters per bar, 1, or ½ with half-blocks.

**Why.** The account's card number is a standard EAN-13. Scanners need dark bars on a light background
whatever the terminal's theme, and wider bars read more reliably. The number is kept locally (mode 600) so
the barcode works without a connection in the store.

**How it is checked.** The code tables are tested against the EAN-13 rules: R codes are the complement of
the L codes, G codes are the reversed R codes, and the parities and bar counts follow the standard. Every
first digit is encoded and then decoded back again.

## 7. An animated welcome that stays out of the way (December 2026)

**Choice.** A ~1.2 s animation when the app starts (`ah` with no arguments), centred on the screen, with the
last frame held for under a second. The first version rolled the shopping cart of decision 6 across the
screen. It was replaced by a more technical look: "AH-CLI" in a block font decrypts out of hex noise in a
cyan-to-violet gradient, then a short boot log types out real local state (version and licence, logged in or
not, how many answers are cached, the bonus week). The log reads only local files and sends no requests.
It reports facts, not made-up checks.

**Why.** A small touch of character for a tool people open often, kept polite:

- Any key skips it, and the key isn't passed on to the app; Ctrl-C or q quits instead of opening it.
- `AH_NO_SPLASH=1` turns it off.
- It only plays in a colour terminal that is large enough. Otherwise the app opens straight away.
- Every frame has the same height, so it redraws in place without scrolling.
- The terminal is always restored, even on a panic.

## 6. Original artwork, no AH logo (December 2026)

**Choice.** The first banner was an ASCII rendering of the Albert Heijn logo. It was replaced with an
original drawing of a shopping cart, and the welcome screen no longer opens with the name "Albert Heijn".

**Why.** The AH logo is AH's trademark and copyright. AH's terms of use name logos among its intellectual
property. A logo in the tool suggests it is official, which it is not. Of five comparable open-source AH
projects that were checked, four show no AH logo.

## 5. Clear "unofficial" notices everywhere a user meets the tool (December 2026)

**Choice.** The notice that ah-cli is a solo project, not made, maintained, endorsed or sponsored by Albert
Heijn, appears in:

- the README and the documentation
- `ah --help`
- the welcome screen
- the app's header ("unofficial" next to the version, on every screen)
- the login steps
- the installer
- the package metadata
- `NOTICE`

**Why.** Nobody should mistake the tool for an AH product, or contact AH's customer service about it.

## 4. AGPL-3.0-or-later with attribution terms (December 2026)

**Choice.** GNU AGPL v3 or later, plus additional terms under its section 7:

- keep the author attribution
- don't misrepresent the origin, and mark modified versions
- no rights to the author's name or to AH's trademarks

**Why.** Anyone may use, change and share it, and also make money with it, as long as their version stays open
source, including when it is offered as a network service. The extra terms keep credit where it belongs and
keep AH's marks out of the license.

**Rejected.** MIT or Apache-2.0 (they allow closed-source derivatives). GPL-3.0 (it doesn't cover offering
a modified version as a web service).

## 3. Login through AH's own website (December 2026)

**Choice.** Use the app's OAuth flow. The user logs in on `login.ah.nl`, and ah-cli receives the one-time code
from the `appie://` redirect. It registers a small link handler so that this happens without copy and paste.

**Why.** ah-cli never handles passwords, and the user sees AH's real login page, two-factor checks included.

**Rejected.** Asking for the email address and password in the terminal (handles credentials, bypasses AH's
login page, and teaches users to type their password into third-party tools).

## 2. Plain output whenever there is no terminal (December 2026)

**Choice.** Full-screen, keyboard-driven views only when stdin and stdout are a terminal. Otherwise, or with
`AH_NO_INTERACTIVE=1`, commands print one page as plain text, and `--json` prints raw data. `NO_COLOR` is
respected.

**Why.** The tool should work in scripts and pipes as well as it does interactively.

## 1. One small native binary, no server (December 2026)

**Choice.** Rust, a blocking HTTP client with rustls, and no async runtime or background process (the app runs
requests on plain threads beside the keys, see [decision 19](#19-requests-run-beside-the-keys-not-in-their-way-december-2026)). All data
stays between the user's machine and AH.

**Why.** Easy to install (`install.sh` or `cargo install`) and quick to start. There is nothing to host, so
nothing collects users' data. The request pattern is one request at a time, so async would add complexity
without benefit.
