# Use of the AH API

ah-cli uses the same API as the Albert Heijn app, at `https://api.ah.nl`. AH does not publish documentation for
it. This page describes exactly what ah-cli sends, how often, and the limits it puts on itself.

## Principles

1. **Act for one person, like the app does.** Every request is caused by something the user does: a
   search, opening a product, changing their cart. There are no background jobs, no prefetching, no crawling of
   the catalogue, and no bulk export.
2. **Send as few requests as the task allows.** Throttle typing, cache what was just fetched, fetch whole lists
   in one request where the API allows it, and never retry in a loop.
3. **Read only what is needed.** Queries ask for the fields that are shown, not whole objects.
4. **Leave the important actions to AH.** ah-cli fills a cart. Checkout, delivery slots and payment happen
   on ah.nl (`ah cart open`), and the tool never touches them.

## How the API was mapped

GraphQL introspection is disabled at `/graphql`, but validation errors name the types of arguments and fields,
so the queries were built by sending small queries and reading the errors. The AH app was not decompiled
or reverse engineered, and no AH source code or internal documentation was used. Other open-source clients for this API exist too,
such as appie-go, albert-heijn-wrapper and AppiePy.

## Endpoints and queries

| Purpose | Call |
|---|---|
| Anonymous token | `POST /mobile-auth/v1/auth/token/anonymous` `{"clientId":"appie"}` |
| Login, refresh | `POST /mobile-auth/v1/auth/token` `{clientId, code}`, `…/token/refresh` `{clientId, refreshToken}` |
| Search | GraphQL `productSearch(input: {query, page, size, bonus, taxonomyId, properties})` |
| Product, products | GraphQL `product(id)`, `products(productsInput: [{id}])` |
| Cart | GraphQL `basket { items summary }`, `basketItemsAdd`, `basketItemsUpdate` |
| Offers | GraphQL `bonusSegments`, `bonusCategories` |
| Account | GraphQL `member { name emailAddress }` (only for `ah whoami` and the login message) |
| Bonuskaart | GraphQL `member { cards { bonus } }` |
| Suggestions, categories | REST `GET /mobile-services/product/search/v2/suggestions?query=…`, facets of `…/search/v2` |

The client identifies itself with the same headers as the Android app (`User-Agent: Appie/…`,
`x-client-name: appie-android`, `x-application: AHWEBSHOP`), so the API serves it the responses the app gets.
If Albert Heijn would rather see a distinct User-Agent for ah-cli, that is a one-line change.

## How many requests

Typical use, per user action. A "request" is one HTTPS call to `api.ah.nl`.

| Action | Requests |
|---|---|
| Any command, first time in a while | +1 for a token: an anonymous token (reused until it expires) or a refresh of the login (only when it is within a minute of expiring) |
| `ah search kaas` (default order) | 1 per page viewed; pages already seen in this session: 0 |
| Live search while typing | Nothing until 2 letters and a 0.5 s pause; then at most 1 per second while typing continues, and 1 when typing stops. Measured: typing "hagelslag" at 600 ms a letter sends 5 searches, typing it at normal speed sends 1. Repeating a search, or backspacing to an earlier one, sends 0. |
| `ah search kaas --sort price` | To sort across all results: up to 5 pages of 200 products (at most 1000), at most 2 requests at a time; then 0 for paging and re-sorting in the session |
| Open a product | 1 for the details, 1 for the cart (to show "2 in your cart") |
| `ah bonus` | 1 for all offers (filtering is done locally); the category list comes from a 6-hour disk cache |
| `ah categories` | 0 most of the time: a 24-hour disk cache |
| View the cart | 1 |
| Change the cart | 1 (adding, or setting a quantity, returns the new cart); taking one out from a product page: 2 (read the quantity, then set it) |
| `ah cart add 2x melk` | 1–2 searches to find the best match (2 with `--bonus`), then 1 to add |
| Interactive shell | 1 small cart-total request after each command, for the prompt |
| Tab completion of a product name | 1 suggestions request (2 s timeout), only from 2 letters |
| `ah card` | 1, or 0 offline (the number is kept locally) |

## Caching and throttling

| What | Where | How long | Why that long |
|---|---|---|---|
| Search results (each query, filter, page and size) | Memory | 5 minutes, at most 300 entries, oldest dropped first | Long enough for paging back and retyping; short enough that prices and offers stay current |
| Anonymous token | Disk | Until 1 minute before it expires | Avoid a token request per command |
| Login tokens | Disk | Refreshed only when about to expire | Same |
| Product categories | Disk | 24 hours | They rarely change |
| Offer categories | Disk | 6 hours | They change with the bonus week |
| Bonuskaart number | Disk | Until forgotten | So the barcode works without a connection in the store |

Search keys ignore letter case and extra spaces, so "Hagelslag " and "hagelslag" share one cache entry.

Deliberately **not** cached: the cart, because the user may change it in the app at the same moment, and
product details beyond one view, because prices and availability change.

The search throttle has three parts:

- **A 0.5 s pause:** no search until typing stops for that long.
- **A 1 s gap:** never two searches less than a second apart while typing.
- **A minimum of 2 letters:** one letter matches nearly everything.

Enter searches right away, because the user explicitly asked for it.

## Failure behaviour

- One retry, after refreshing the token, on `401 Unauthorized`. No other retries.
- Timeouts on every request (2–20 s, see [Architecture](ARCHITECTURE.md#error-handling)).
- When AH is unreachable or refuses, the user sees the error and decides what to do. The tool does not keep
  trying in the background.

## What ah-cli does not do

- It does not crawl, mirror or export the catalogue, prices or offers, and it has no feature to do that.
- It does not run unattended, on a schedule or in the background.
- It does not check out, pick delivery slots or pay. `ah cart open` hands over to ah.nl.
- It does not handle passwords. The login happens on AH's own site, see
  [Security and privacy](SECURITY_PRIVACY.md).
- It does not use other people's accounts or share accounts between users.
- It does not try to get around blocks, rate limits or other technical measures. If the API refuses, the
  tool stops.

## Known limitations

- A new HTTPS connection is made per request (no keep-alive between calls). This is simpler, and the request
  rate is low enough that it hardly matters, but connection reuse would be kinder to both ends.
- The API is undocumented and can change at any time. When a query starts failing, the fix is made by hand.
  Nothing tries to work around failures on its own.

Albert Heijn can ask for changes to any of this by opening an issue in this repository, for example for lower
limits, a different User-Agent, or taking the project down.
