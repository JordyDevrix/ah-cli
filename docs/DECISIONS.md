# Design decisions

Each entry gives the choice, the reason, and the alternatives that were considered. Newest first.

---

## 11. Live search: a pause, a gap and a minimum length (December 2026)

**Choice.** Search 0.5 s after the last key press, never sooner than 1 s after the previous search, and only
from 2 letters. Enter searches right away.

**Why.** The first version searched after a 0.3 s pause. That is fine for fast typists, but someone who types
slowly sent a request for almost every letter. With the gap, slow typing of a 9-letter word sends 5 searches,
measured in a pseudo-terminal, down from 8–9. Fast typing sends 1.

**Rejected.** A longer pause alone (makes search feel slow for everyone). Filtering earlier results locally
while typing (AH's search ranks and matches words in ways a substring filter can't reproduce, so the results
would be wrong).

## 10. An in-memory search cache, not a disk cache (December 2026)

**Choice.** Cache search results in memory for 5 minutes, at most 300 entries, keyed on the normalised query,
filters, page and size.

**Why.** Nearly all repeat searches happen within one session: paging back, backspacing, re-sorting. Memory
covers that without leaving files around. A short lifetime keeps prices and offers current.

**Rejected.** A disk cache for searches (stale prices across days, files to clean up). Caching the cart (the
user may change it in the app at the same moment).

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

**Choice.** A ~1.3 s animation when the interactive shell starts.

**Why.** A small touch of character for a tool people open often, kept polite:

- Any key skips it, and the key isn't passed on to the shell.
- `AH_NO_SPLASH=1` turns it off.
- It only plays in a colour terminal that is large enough. Otherwise the static banner appears.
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
- the shell's welcome screen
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

**Choice.** Rust, a blocking HTTP client with rustls, and no async runtime or background process. All data
stays between the user's machine and AH.

**Why.** Easy to install (`install.sh` or `cargo install`) and quick to start. There is nothing to host, so
nothing collects users' data. The request pattern is one request at a time, so async would add complexity
without benefit.
