# Provenance: Monero abandonment demo, 2026-12-08, Linux x86_64

One operator ran both parties, Maker and Taker, on one host: Linux 6.8, x86_64, 8 cores,
Docker 29.1.3, local linux/amd64 dev-profile images. It used the Docker devnet of `deploy/` with
the Monero regtest chain up (`LEZ_MONERO=1`) and the devnet test hooks built in
(`LEZ_TEST_HOOKS=1`). The timing profile was `fast`: the funding cutoff, the refund time and the
punish time are C = +320 s, R = +720 s and P = +1,000 s after the take. No second operator, no
second host and no public network took part.

## Images

Every image except the Taker Node's is the build of `c0e7fe66`, the commit of the full regression
[regression-0.4.2-m4-review-2026-12-07-linux-x86_64](../regression-0.4.2-m4-review-2026-12-07-linux-x86_64/PROVENANCE.md).
That set's PROVENANCE says how they were built on x86_64. Here they were retagged `fix211`
without a rebuild:

- `m4fix-maker-node` `sha256:79b8b503d90f88c4fee007e911848c97311b47f831919e88ee43bba567aba413`
- `m4fix-basecamp-ui` `sha256:0d74a9ebec73ff32686a9dd577c3e16f9ab6a6de3a16f1fb4670f621416213b3`
- `m4fix-wallet-module` `sha256:979de020b03851f7ea6ee063ea9b06bdb966d7ee9bc2808fdd339752bf7e897f`
- `m4fix-monerod` `sha256:5b0e6f39905a06cccd2a7dc700bc59ce1e8077d156f913d738d63a0183de0f48`
- `m4fix-network-module` `sha256:2121dcfa4263c546a5f37c34136cdda81b8f31d1a9ea71db18c4be317ca66bb3`
- `m4fix-zebra-module` `sha256:9e9d9c24b8406a7de7fd82449b037bd697e69198eb4ae598fa6f3c081cff2f79`
- `m4fix-services` `sha256:bc9d7ce6bbcb5dc60cee3f39c9c6205dcd3da1b73d092bae855febe20a39b314`
- `m4fix-bitcoin-core` `sha256:5bd4068e8b1ca6825fe3b80d79f1503ba741e3c45f5b24a0bee88effe38f1391`
- `m4fix-btc-miner` `sha256:4889ae960702ad439c91a078834b513993fe709623c622fba7ab34ca400f32bd`

The Taker Node is `m4fix-taker-node:fix211`
`sha256:dcbd78a5521751125d23454463d87d1eb484536b35a8cbe7fec0a43300248578`, built from `40b431bb`.
`40b431bb` is `c0e7fe66` plus the Taker Node fix that keeps a refund sent past P in flight; it
changes nothing under `deploy/` and no Maker, desk or sidecar code. The image was built with the
same steps as `from-scratch.sh`, limited to the Taker:

1. The Taker binaries of the `rust` phase (`rust:1.96.0-bookworm`, the same cargo command and
   features, test hooks on).
2. `--only build:sidecar` (sidecar tree `c167ad46`, the same as `c0e7fe66`).
3. Stage's Taker lines and `scripts/package-role-node.sh taker`.
4. `docker build` of `images/taker-node` with the `basecamp` context set to the image
   `m4fix-basecamp-ui` above.

The one difference from a full `stage` is that the Nix release step, which pins the role
package's dependencies to the release set, was skipped, as `LEZ_STAGE_SKIP_BASECAMP_UI=1` does.
The Dockerfile reduces those dependencies to their names when it installs the package.

Read in the running containers before the run (`/usr/local/share/lez/build-source.txt`):

- `m4fix-maker-node`: `c0e7fe66543f7be0d6b2bdda8312ed90fbce357d`
- `m4fix-taker-node`: `40b431bb01da26bede5357203962295efb31dc86`

The Taker image's package (`payload.json`) carries build source and sidecar source `40b431bb`
and sidecar tree `c167ad46f6ef06dc0aad72d707a36fcf2b5f06f8`. The LEZ escrow is ImageID
`c3aee02ee5cdaae31daf74623fe73c84a10cfdeb132d7e2e1d93854ad8673743`.

**The final code.** The branch's last code commit, `294d103b`, differs from `40b431bb` only in the
Taker Node's view past P with no refund sent (`refund_available` instead of
`attention_required`). This journey refunds between R and P and never reaches that view, so the
D1 path it shows is the same code in both.

## Chain

The stack's LEZ chain was the one in use since the full regression's last new chain
(`up.sh --fresh-lez`, genesis 2026-12-08 02:34:07Z). `up.sh` with `LEZ_IMAGE_TAG=fix211`
recreated the Nodes on it at 02:39Z. The invocation began at LEZ finalized height 231 and ended
at 2,438.

## Harness

The stack's checkout was `40b431bb`, clean (`regress.log`: "3 tests at 40b431bb (tree dirty:
0)"). The command was:

```sh
LEZ_REGRESS_RECORD=1 LEZ_LANES=1 LEZ_MONERO=1 LEZ_IMAGE_TAG=fix211 LEZ_IMAGES=present \
  scripts/regress.sh run node:xmr:xmr-refund-after-punish-time:TakerSellsLez \
  node:xmr:xmr-maker-never-funds-late-refund:TakerSellsLez ui:xmr:xmr-maker-never-funds:TakerSellsLez
```

It ran from 02:39:55Z to 03:30:52Z on 2026-12-08. This journey ran from 03:16:55Z to 03:30:51Z.

## Files

- `run/`: `regress.log`, `results.tsv`, `chain.tsv` and
  `logs/ui-xmr-xmr-maker-never-funds-TakerSellsLez-1.log`, colour codes removed. They were checked
  for local paths and key material and hold none.
- `videos-kept-outside-git.sha256`: the SHA-256 of the video, which is not in git.
- `SHA256SUMS`: every other file of this folder.
