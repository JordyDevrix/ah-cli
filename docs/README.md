# ah-cli documentation

ah-cli is an unofficial, open-source terminal client for Albert Heijn: search products, browse the weekly
offers, manage your own cart and show your Bonuskaart at the till. It is a solo hobby project. It is not
made, maintained, endorsed or sponsored by Albert Heijn, and it is not affiliated with Albert Heijn B.V. or
Ahold Delhaize.

These documents explain how it is built and why. They are written for anyone who wants to check the project
before using or reviewing it, including people at Albert Heijn or Ahold Delhaize.

| Document | Read it for |
|---|---|
| [Architecture](ARCHITECTURE.md) | The modules, how a command flows through them, dependencies, files on disk, error handling and tests |
| [Use of the AH API](API_USAGE.md) | Which endpoints are used, how many requests each action makes, caching and throttling, and what the tool deliberately does not do |
| [Security and privacy](SECURITY_PRIVACY.md) | Login, where tokens and the card number are stored, what leaves the machine (nothing but requests to AH) |
| [Design decisions](DECISIONS.md) | A log of the choices made and the alternatives rejected, including branding, licensing and the UI |

## In short

- **Your account, your data.** ah-cli acts for one person, with their own login, like the AH app does on
  their phone. It shows AH's data to that person and does not store, republish or resell it.
- **Light on AH's servers.** The same question is not asked twice while the cached answer is still good:
  - Answers are cached in memory and on disk, with lifetimes per kind of data, and expire when a new bonus week
    starts.
  - Live search waits for a pause in typing, needs at least 2 letters and sends at most one search a second.
  - After a `429`, nothing is sent until AH's cooldown has passed.
  - Nothing retries in a loop.

  Measured: repeating six common commands sends no requests at all. See
  [Use of the AH API](API_USAGE.md#how-many-requests).
- **No AH code, documents or artwork.** The API was mapped from the outside. The app was not decompiled. The
  repository contains no AH logo, and the welcome screen is original lettering of the project's name.
- **No password handling.** You log in on AH's own website. ah-cli only receives the one-time login code that
  AH's site hands to the app, then exchanges it for tokens, which stay on your machine.
- **Open source under the AGPL-3.0-or-later**, with attribution terms; see [LICENSE](../LICENSE) and
  [NOTICE](../NOTICE).

## Contact

Questions, problems or requests, including from Albert Heijn or Ahold Delhaize: please open an issue in this
repository. Requests from Albert Heijn about how the tool uses its services (for example a different
User-Agent, lower request rates, or taking the project down) will be honoured.
