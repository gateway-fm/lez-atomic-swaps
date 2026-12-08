# Monero abandonment demo (D1, issue #215), 2026-12-08, Linux x86_64

D1 asks for a happy, an abandonment/refund and a concurrent-swap recording for each pair. For
Monero, [demos-0.4.0-2026-11-25-macos-arm64](../demos-0.4.0-2026-11-25-macos-arm64/) holds the
happy, refund, concurrent and punish journeys and the spend-key recovery. That set's refund
journey has the Maker fund its Monero and the Taker not claim. This recording adds the
abandonment case: the Maker takes the swap and never funds its Monero, and the Taker gets its LEZ
back through its desk.

The recording is `ui:xmr:xmr-maker-never-funds:TakerSellsLez`, recorded while it passed on its
first try (836 s) on the Docker devnet with the Monero regtest chain up. The Taker Node ran the
image built from `40b431bb`, every other image the build of `c0e7fe66` ([PROVENANCE.md](PROVENANCE.md)).

**Result: passed while recorded, on its first try.**

## Recording

The video file is not in git. `videos-kept-outside-git.sha256` holds its SHA-256. It is silent
H.264, 1680×1050. As in the 0.4.0 set, it is a by-product of the test that passed while it was
recorded: `LEZ_REGRESS_RECORD=1 scripts/regress.sh run …` passes `--record` to `ui-e2e.sh`, and
every desk step is screen-grabbed in its party's own Basecamp with the desk's narration burned in
as subtitles.

| file | bytes | length | test, try | what it shows |
|---|---:|---|---|---|
| `TakerSellsLez-xmr-maker-never-funds.mp4` | 1,305,048 | 1 min 35 s | `ui:xmr:xmr-maker-never-funds:TakerSellsLez`, passed on try 1 (836 s) | See below. |

What it shows, at about these times into the video:

- **0 to 8 s:** the Maker desk publishes two Monero offers (1 XMR for 50,000 LEZ) from its form.
- **8 to 24 s:** the Taker desk lists them and takes one. Its row reads "LEZ lock pending", and
  the Taker Node locks its LEZ by itself; there is no Lock button.
- **The Maker abandons the swap.** The harness stops the Maker's Basecamp (desk, signer and Node)
  before it funds the Monero. It stays down past its funding cutoff.
- **24 to 45 s:** the Taker row reads "Waiting for the Maker's Monero".
- **About 48 s:** past the refund time (720 s after the take) the Taker row reads "Refund window
  open" with "Refund 50,000 LEZ", and the desk presses it.
- **56 to 70 s:** "LEZ refund sent".
- **72 to 88 s:** "Refunded": the Taker's LEZ refund (tag 16) is final.
- **About 88 s to the end:** the Maker's Basecamp is started again. Its row reads "Expired": the
  funding cutoff passed with nothing funded, and none of its Monero moved.

The 11 minutes from the take to the refund time are the host's wait, not on the video.

`run/` is the run this recording comes from: `regress.log`, `results.tsv` and `chain.tsv` (LEZ
finality sampled during the run) of the whole `regress.sh run` invocation, and this test's log in
`logs/` as the runner kept it, colour codes removed: every desk step, its captions and the labels
it asserted ("Waiting for the Maker's Monero", "Refund window open", "refunded", "Expired").

The invocation ran three tests one after the other. The other two, both `node:` tests of ADR 0218
with no recording, belong to the full regression's evidence. The first,
`node:xmr:xmr-refund-after-punish-time`, failed on that try (its `results.tsv` line is kept).
That failure was in the Taker view past the punish time, a path this journey never reaches: it
refunds between R and P. It was fixed in `294d103b`.

How the video was checked: frames every 8 s, tiled and read, and the last frame alone. Nothing
private is on screen: wallet labels ("Munich Vault 01 · Maker Node", "Zurich Wallet 01 · Taker
Node"), the devnet accounts' LEZ and BTC balances, offer and swap ids, the offer form and the
activity list. No key, seed, login or host path is visible.

What the recording does not show:

- **The Node's own refund.** As in the 0.4.0 refund journey, the journey switches the Taker
  Node's own refund off ("the Taker Node refunds by itself: false" in the log) so that the desk's
  Refund button appears, and switches it back on afterwards. With it on, the Taker Node refunds by
  itself at R. That case is `node:xmr:xmr-maker-never-funds`, which passed on its first try in the
  full regression of `c0e7fe66` ([regression-0.4.2-m4-review-2026-12-07-linux-x86_64](../regression-0.4.2-m4-review-2026-12-07-linux-x86_64/)).
- **A late refund.** The Taker refunding after the punish time on a swap the Maker never funded
  is `node:xmr:xmr-maker-never-funds-late-refund` (ADR 0218). It is not recorded.
- **Monero and LEZ balances.** The journey asserts the desks only. The LEZ settling to the unit
  and no Monero moving are asserted by `node:xmr:xmr-maker-never-funds`.

## Files

- `README.md`: this index.
- `PROVENANCE.md`: images, host, chain and command.
- `run/`: the invocation's `regress.log`, `results.tsv`, `chain.tsv` and this test's log.
- `videos-kept-outside-git.sha256`: the SHA-256 of the video, which is not in git.
- `SHA256SUMS`: every other file of this folder.
