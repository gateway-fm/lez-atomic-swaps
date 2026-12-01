# lez-genesis-identity

`lez-genesis-identity` is the one tool that mints the devnet's account
identities (the market wallets, the heartbeat's two accounts, the escrow
deployment's payer, the regression lanes' wallets: `from-scratch.sh
build:identities`, `start.sh`, `lanes.sh mint`, the last two from the tools
image), and it prints what the devnet's genesis needs to know about a
LEZ v0.4.1 public account, from the account's 32-byte secret: the account id
and the account's initial key state.

A LEZ v0.4.1 sequencer funds a public account at genesis by its *initial key*
(`supply_account.recipient.identified.key`, the 33 bytes of the account's
nonce-0 key state in hex), not by its account id: the id is derived from that
key, and the genesis also installs the key so the account can sign its first
transaction. `scripts/gen-config.sh` therefore reads `initial_key` from every
identity it funds.

```sh
lez-genesis-identity --secret-file <file>     # the identity of the secret in <file>
lez-genesis-identity --mint <directory>       # a new secret and its identity
```

The secret file holds the 64 hex digits of the secret, the value the LEZ
wallet takes as `wallet account import public --secret`. The identity is one
JSON object on stdout:

```json
{"account_id":"<base58>","account_id_hex":"<64 hex>","initial_key":"<66 hex>"}
```

The files are, exactly:

- `lez-signer.key`: mode 0600, the 64 lower-case hex digits of the secret and
  one newline (what the LEZ wallet imports, `lez_core`'s
  `import_public_account`, and what the sidecar's key-file signer reads);
- `identity.json`: the one-line JSON object above and one newline, with
  `account_id` the base58 account id, `account_id_hex` the same 32 bytes as
  64 lower-case hex digits, and `initial_key` the 66 hex digits of the
  account's nonce-0 key state. `gen-config.sh` reads `initial_key`, the Nodes
  and the bootstrap read `account_id` and `account_id_hex`. The sidecar's
  `lez-local-actor-identity` example writes the same two files for an
  operator outside the devnet; its record must use these field names.

`account_id` is `lee::signature::public_account_id(secret)` and `initial_key`
is `lee::signature::initial_key(secret)`, both from the `lee` crate of the
pinned LEZ tag. `--mint` writes `<directory>/lez-signer.key` (the secret, mode
0600) and `<directory>/identity.json` (the object above) and refuses a
directory that already holds either. The secret is never printed and never
taken from the command line.

`scripts/from-scratch.sh --only build:genesis-identity` builds it in the
builder image (`cargo +1.98.1 --locked`, its own `Cargo.lock`), runs its unit
tests first, and puts it into the provision directory
(`genesis-identity/lez-genesis-identity`). One test holds it to LEZ's own
example: the secret `10a26a9a…dc487c4d` of
`examples/program_deployment/README.md` there is the account
`7VDm7YRPvimbZgCzuFqCGf6RwPsTV3XY5W9DzT71oain`.
