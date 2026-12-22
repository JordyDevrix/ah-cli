# Security and privacy

## Logging in

ah-cli uses the same login as the AH app: OAuth with AH's own login page.

1. `ah login` opens `https://login.ah.nl/secure/oauth/authorize?client_id=appie&…` in the user's browser.
2. The user logs in on AH's website. **ah-cli never sees the email address or password**, and it has no
   prompt that asks for them.
3. AH's site redirects to `appie://login-exit?code=…`. ah-cli registers itself as the handler for that link,
   or the user pastes it, and so receives a one-time authorisation code.
4. ah-cli exchanges the code for an access token and a refresh token at
   `/mobile-auth/v1/auth/token`, as the app does.

Without logging in, ah-cli uses an anonymous token. That gives search, offers and a temporary anonymous
cart, but nothing from anyone's account.

## What is stored, and where

| What | Where | Protection |
|---|---|---|
| Access and refresh token | `~/.config/ah-cli/session.json` (macOS: `~/Library/Application Support/ah-cli`) | File mode 600, written atomically |
| Bonuskaart number | `~/.config/ah-cli/card.json` | File mode 600, written atomically |
| Postal code for stores (only if you used `ah store`) | `~/.config/ah-cli/store.json` | File mode 600; `ah store --forget` removes it |
| Anonymous token | `~/.cache/ah-cli/anonymous.json` | File mode 600 |
| Shell history (older versions only; no longer written) | `~/.cache/ah-cli/history` | The user's cache directory |
| Category lists | `~/.cache/ah-cli/*.json` | Public data |
| Update setting (only if changed with `ah update --auto`) | `~/.config/ah-cli/update.json` | File mode 600 |
| When ah last looked for an update, what it found and installed | `~/.cache/ah-cli/update.json` | File mode 600; no personal data |
| Cached answers: searches, products, offers, suggestions | `~/.cache/ah-cli/api/` | File mode 600. Offers can be personal when logged in (your personal offer is part of the offer list), so the cache is cleared at login and logout. The cart, account data, your purchase history and the products-you-buy-on-offer list are never cached on disk. |

`ah logout` deletes the login tokens, the card number and the cached answers. `ah card --forget` deletes only the card number.
Nothing is stored anywhere else, and the repository contains no tokens, keys or personal data.

## What leaves the machine

HTTPS requests to Albert Heijn: `api.ah.nl` for data, plus the user's own browser visiting `login.ah.nl` and
`www.ah.nl` when they log in or open a page.

The one exception is the update check: at most once a day, and only when ah runs in a terminal, it asks the
project's own Forgejo (`git.clovercloud.cc`, the `repository` in `Cargo.toml`) for the latest release. That request
carries nothing but `User-Agent: ah-cli/<version> (updater)`: no account, token, card number or search. When a
newer version is installed, it downloads the release binary and its checksum from the same server. Turn installs
off with `ah update --auto off`, or skip the check entirely with `AH_NO_UPDATE=1`.

**How updates are protected.**
- They come only over verified TLS, from the repository the binary was built from.
- The download must match the SHA-256 published with the release.
- The new binary must start and report the release's version.
- Only then does it replace the old one, with an atomic rename. Until then, nothing changes.

The checksum protects against broken or tampered downloads, not against a compromised release server. Signed
releases would close that gap; they are on the list for later.

- **No telemetry, analytics or crash reporting.**
- **No third-party services.** No data goes to the author: the update check above asks the project's release page
  for its newest version, and sends nothing about the user.
- **TLS is always verified**, with rustls and the Mozilla root certificates (`webpki-roots`).
- **Tokens are only sent to `api.ah.nl`,** in the `Authorization` header.

## The Bonuskaart barcode

`ah card` shows the user's own Bonuskaart number as an EAN-13 barcode, as the app does, so it can be scanned at
the till. The number comes from the user's own account (`member { cards { bonus } }`) or is typed in by the user,
and it is validated with the EAN-13 check digit. The barcode is only drawn in the user's terminal. It is never
written to an image, uploaded or shared.

## Reporting a problem

Please report security problems by opening an issue in this repository, without including any secrets.
