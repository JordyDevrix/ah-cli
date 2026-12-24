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
| Account | GraphQL `member { name emailAddress }` (only for `ah whoami`, the login message and the name in the app's header, once per start) |
| Bonuskaart | GraphQL `member { cards { bonus } }` |
| Bought before | GraphQL `productSearch(input: {previouslyBought: true, page, size})` |
| Your offers | Personal offers come with `bonusSegments` (segment type `PERSONAL_BONUS`). Products you bought that are on offer: REST `GET /mobile-services/bonuspage/v2/section/previously-bought?application=AHWEBSHOP&date=<bonus week start>` |
| Recipes | GraphQL `recipeSearch(query: {searchText, start, size}) { result page { total } }`, `recipe(id) { ingredients preparation { steps } … }` |
| Stores | GraphQL `storesSearch(filter: {postalCode}, limit) { result { name address distance openingDays … } }` |
| Store map | GraphQL `storesSearch(filter: {location: {latitude, longitude}}, limit: 5000)` with `geoLocation`: every store (1,096) in one answer, about 270 KB compressed |
| Suggestions, categories | REST `GET /mobile-services/product/search/v2/suggestions?query=…`, facets of `…/search/v2` |

The client identifies itself with the same headers as the Android app (`User-Agent: Appie/…`,
`x-client-name: appie-android`, `x-application: AHWEBSHOP`), so the API serves it the responses the app gets.
If Albert Heijn would rather see a distinct User-Agent for ah-cli, that is a one-line change.

## How many requests

Per user action. A "request" is one HTTPS call to `api.ah.nl`. "Cached" means it was asked before within the
lifetime in [Caching](#caching), by this or any other `ah` process on the machine.

| Action | Requests |
|---|---|
| Any command, first time in a while | +1 for a token: an anonymous token (reused until it expires) or a refresh of the login (only when it is within a minute of expiring) |
| `ah search kaas` (default order) | 1 per page viewed; 0 when cached |
| Live search while typing | Nothing until 2 letters and a 0.5 s pause; then at most 1 per second while typing continues, and 1 when typing stops; 0 for any search already cached. Never two at a time: while one runs, typing goes on, and only the newest text is searched when it's in |
| `ah search kaas --sort price` | To sort across all results: up to 5 pages of 200 products (at most 1000), at most 2 requests at a time; 0 when cached |
| Open a product | 1 for the details, 0 when cached; the "2 in your cart" note uses the cart this process last saw (up to 5 minutes old) |
| `ah bonus` | 1 for all offers (filtering is done locally), 0 when cached |
| `ah categories` | 0 most of the time: a 24-hour disk cache |
| View the cart | 1, or 0 right after a change (the change returned the new cart) |
| Change the cart | 1 (adding, or setting a quantity, returns the new cart, which is then reused); taking one out reuses a cart seen in the last 20 seconds, else 1 more to read the quantity first |
| `ah bought`, Bought view | 1 per page viewed, 0 when looked at earlier in the same run (memory only: it's personal) |
| Your offers (`m`, `--mine`) | The offers (0 when cached) plus 1 for the products you bought that are on offer (not cached: personal) |
| `ah recipe lasagne`, Recipes view | 1 for up to 60 recipes, 0 when cached; opening a recipe 1, 0 when cached |
| `+` on a recipe ingredient | 1 search to find the best match (0 when cached), then the batched cart change below |
| `ah store 3584AA`, Stores view | 1 for 20 stores with their hours, 0 when cached; opening a store 0 |
| `ah map`, the store map | 1 for every store, once a day (cached on disk); zooming, moving, filtering and finding a town, street or store 0. Finding a whole postal code 1 (cached 12 h) |
| `+` / `-` in the app, pressed quickly | 1 for the whole burst: the presses add up on screen, and 0.6 s after the last one a single request sets the final quantities. Measured: 5 × `+` sends one `basketItemsAdd` of 5, and `+ + -` sends one `basketItemsUpdate`. Plus 1 cart read first when the cart wasn't seen in the last 20 seconds, made when the change is sent (the presses show at once). `+` then `-` sends no change (and nothing at all when the cart wasn't known) |
| `ah cart add 2x melk` | 1–2 searches to find the best match (2 with `--bonus`), 0 when cached; then 1 to add |
| The app's header (cart total) | 1 small cart-total request when the app starts (0 when the cart was seen in the last 5 minutes); after that it shows the cart from the last cart change, without asking again |
| The app's header (account name) | 1 request when the app starts, logged in only |
| Switching views (1–9, Esc) | Nothing beyond what the view itself loads, which goes through the same caches |
| Tab completion of a product name | 1 suggestions request (2 s timeout), only from 2 letters; 0 when cached (7 days) |
| `ah card` | 1, or 0 offline (the number is kept locally) |

### Measured

These counts come from the request log (`AH_LOG_REQUESTS`, see below), in a clean, anonymous profile:

| Scenario | Without the cache (`AH_NO_CACHE=1`) | With the cache |
|---|---|---|
| Six common commands (`search`, `search --sort price`, `product`, `bonus`, `suggest`, `categories kaas`), each run twice | 13 requests | 7 requests: the first round plus the token; the second round sends nothing |
| Live search: type "hagelslag" slowly, page forward and back, backspace to "hagel" and retype; later search "hagelslag" again in a new `ah` | 16 searches | 7 searches |

## Caching

All caching is in one module, `src/cache.rs`. Answers are kept in memory for the running process and, for
public data, on disk, so separate `ah` commands and the app share them.

| What | Where | How long | Why that long |
|---|---|---|---|
| Search results (each query, filter, page and size) | Memory + disk | 1 hour, and never past the start of a new bonus week | Prices rarely change within the hour; offers change with the bonus week |
| Product details, the products of an offer | Memory + disk | 6 hours, never past a new bonus week | Details change rarely; prices and offers with the week |
| This week's offers | Memory + disk, per account scope | 6 hours, never past a new bonus week | The offers are set per bonus week |
| Category facets of a search | Memory + disk | 24 hours | They rarely change |
| Recipes (searches and details) | Memory + disk | 24 hours | Recipes rarely change |
| Stores near a postal code, with opening hours | Memory + disk | 12 hours | Holiday hours are announced days ahead |
| Every store, for the map | Memory + disk | 24 hours | Stores rarely open or close; "today" is worked out from the dates, so a day-old answer still shows the right hours |
| Products you bought before | Memory only | 10 minutes, this run only | Personal: never written to disk |
| Search suggestions (completion) | Memory + disk | 7 days | Product words hardly change |
| Product and offer category lists | Disk | 24 h and 6 h | They rarely change |
| The cart | Memory only | Reused for up to 20 s before a change, 5 min for display | Every change returns the new cart. It is personal, and may change in the app at any moment, so it never goes to disk and is never trusted for long |
| Anonymous token, login tokens | Disk | Until (shortly before) they expire | Avoid a token request per command |
| Bonuskaart number | Disk | Until forgotten | So the barcode works without a connection in the store |

Details:

- **Bonus week:** it starts on Monday at 00:00 local time, when prices and offers change. Anything cached
  before that is not used after it.
- **Cache keys** include whether the user is logged in. Letter case and extra spaces in searches don't matter,
  so "Hagelslag " and "hagelslag" share one entry.
- **Size limits:** at most 500 entries in memory and 3000 files on disk. Files older than a week are deleted.
- **Login and logout** clear the cache, because offers can be personal.
- **Disk files** have mode 600.
- **Only what you looked at is cached.** Nothing is fetched ahead, so the cache never holds more than the user
  viewed.
- **Cached prices are labelled.** When a list or product page shows prices that are more than a couple of
  minutes old, its title bar says so ("prices from 14:05 (cached)").
- **Getting fresh data:** Ctrl-R or F5 in a list (r in the cart), `--fresh` on any command, or
  `AH_NO_CACHE=1` fetch from AH again.

## Throttling

Live search has three limits:

- **A 0.5 s pause:** no search until typing stops for that long.
- **A 1 s gap:** never two searches less than a second apart while typing.
- **A minimum of 2 letters:** one letter matches nearly everything.

Enter searches right away, because the user explicitly asked for it. Sorted searches send at most 2 requests
at a time.

All requests of a process share one HTTPS connection (keep-alive), instead of a new TLS handshake per request.

## When AH says "slow down" or can't be reached

- **On `429 Too Many Requests`,** ah-cli writes a cooldown time (from `Retry-After`, otherwise 60 s, at most 15
  minutes) to its cache directory. Until then, no `ah` process sends anything to AH.
- **While AH can't be reached** (cooling down, network errors, `5xx` answers), cached data up to a week old is
  shown instead, labelled "offline: showing data from …". With nothing cached, the user sees the error.
- **No background retries.** Nothing retries in a loop or in the background. The only retry is one, after
  refreshing the token, on `401 Unauthorized`.
- **Timeouts** on every request: 2–20 s, see [Architecture](ARCHITECTURE.md#error-handling).

## Seeing every request

Set `AH_LOG_REQUESTS` to a file name, and every request is appended to it: method, endpoint or GraphQL field,
status and duration. Cache hits, stale answers and requests held back during a cooldown are logged too. Tokens
and request bodies are never logged.

```
$ AH_LOG_REQUESTS=requests.log ah search hagelslag
$ cat requests.log
1766430101.204 POST /graphql productSearch 200 312ms
```

## What ah-cli does not do

- It does not crawl, mirror or export the catalogue, prices or offers, and it has no feature to do that. The
  cache only holds what the user looked at, for hours at most.
- It does not run unattended, on a schedule or in the background.
- It does not check out, pick delivery slots or pay. `ah cart open` hands over to ah.nl.
- It does not handle passwords. The login happens on AH's own site, see
  [Security and privacy](SECURITY_PRIVACY.md).
- It does not use other people's accounts or share accounts between users.
- It does not try to get around blocks, rate limits or other technical measures. If the API refuses, the
  tool stops.

## Known limitations

- Separate `ah` commands each open their own connection; only requests within one process share one.
- The API is undocumented and can change at any time. When a query starts failing, the fix is made by hand.
  Nothing tries to work around failures on its own.

Albert Heijn can ask for changes to any of this by opening an issue in this repository, for example for lower
limits, a different User-Agent, or taking the project down.
