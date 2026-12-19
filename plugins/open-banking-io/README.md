# The open-banking.io plugin

Balances and transactions of the bank accounts you connected at
[open-banking.io](https://open-banking.io), an account-information service
(PSD2) for many European banks. Kontofux offers only this client: you need
your own open-banking.io account, and its terms and fees are between you
and open-banking.io.

- Kind `aggregator`; it reaches only `open-banking.io` (the documented API),
  through the plugin host's HTTPS.
- Credentials: your `credentials.json` from open-banking.io (its API key
  and the private key your data is encrypted to). Kontofux keeps it as the
  connection's secret in its encrypted database; the plugin sends only the
  API key, and only to the API. A bundle whose `apiBaseUrl` names another
  server (staging, self-hosted) is refused.
- Read-only: accounts, balances, booked and pending transactions.

## What it does

- **Set up**: reads your accounts once, to check the credentials.
- **Accounts**: every account of every bank you connected there. Kontofux
  knows each by its IBAN, or for a card by its bank and number, so it stays
  the same account when you connect its bank again.
- **Fetch**: asks open-banking.io to sync the accounts with their banks
  (once), then reads their balances and the transactions of the days asked
  for. Pending entries come again with every sync and are replaced each
  time; a booking keeps the bank's entry reference where the bank gives a
  real one.

What it tells Kontofux, worded by Kontofux:

- **Consent ending soon** (from 14 days before): your consent at a bank
  ends; renew it in open-banking.io's web app (the connection's "Renew
  Access" opens it).
- **Consent expired**: the accounts of that bank fail until you renew it
  there; the others go on.
- **Rate limited**: the bank or the service limits how often it may be
  asked (banks allow few unattended fetches a day). The plugin never tries
  again by itself; sync later.

Left out on purpose: scheduled payments (not bookings yet), cancelled and
rejected entries. A transaction without a known direction, amount, date or
currency is left out and the read marked incomplete; nothing is guessed.
The service names no card holder, so none is kept.

## The decryption

open-banking.io keeps amounts, names, IBANs and texts only encrypted to your
key (ECDH P-256, HKDF-SHA256, AES-256-GCM). The plugin decrypts them with
open-banking-io 3.0.0's own code, copied unchanged into
[`src/upstream/`](src/upstream/README.md) (MIT); it writes no cryptography
of its own.

## Developing

```sh
cargo test -p kontofux-plugin-open-banking-io      # against made-up answers
cargo build --release --target wasm32-wasip2 -p kontofux-plugin-open-banking-io
```

The tests replay made-up answers sealed to a made-up key
(`tests/support/`), and upstream's own interop vectors
(`tests/upstream/`). They never reach open-banking.io.

To try it with your own account, use the plugin developer's runner against
the live service (docs/plugins.md, "The runner"), with a throwaway state
directory, and answer the credential prompt with your file (`@path`):

```sh
cargo build -p kontofux-plugin-dev       # in the Kontofux checkout
target/debug/kontofux-plugin-dev run plugins/open-banking-io/manifest.toml \
    target/wasm32-wasip2/release/kontofux_plugin_open_banking_io.wasm \
    --state-dir ~/scratch/open-banking-io --live
```

Each run asks open-banking.io to sync your accounts with their banks, which
counts against the banks' few unattended fetches a day.

In Kontofux itself, a plugin outside dev mode must be signed by a developer
you trust (docs/plugins.md, "Signing and publishing"; Preferences →
Plugins → Trusted Developers); dev mode (`kontofux --dev`) never reaches a
real service.
