#![forbid(unsafe_code)]
//! TEST-ONLY: one escrow `ClaimNative` with a caller-chosen preimage, or one
//! XMR escrow effect the Maker's own software never sends.
//!
//! The devnet scenario `zec-maker-early-claim` (deploy/scripts/node-e2e.py)
//! runs this inside the Maker's container, with the Maker's claimant key, to
//! show that in ZEC `TakerSellsLez` the Maker cannot claim the Taker's locked
//! LEZ with what it holds (ADR 0216, threat TM-0030). The Node and its sidecar
//! never build a claim whose preimage does not hash to the signed digest
//! (`NativeEscrowPlanner::prepare_revealing_claim` refuses it before signing),
//! so they cannot make this attempt; this tool builds the exact `ClaimNative`
//! message the sidecar would (`lez_sidecar::transactions`), signs it with the
//! claimant's account secret in the chain's zone, submits it to the sequencer
//! and reports what the escrow did with it.
//!
//! With `--effect xmr-punish` it sends `PunishNativeXmr` signed by the key,
//! which must be the escrow's claimant (the Maker's owner), whatever the
//! escrow's state and the clock: the XMR scenarios send it before the punish
//! time, after the Taker's refund, and on a swap the Maker never funded
//! (TM-0031). With `--effect xmr-claim` it sends the escrow's
//! aggregate-signed `ClaimNativeXmr` with a BIP-340 signature made by the
//! key's own current signing key instead of the claim's aggregate key: the
//! Maker cannot sign as the aggregate without the Taker's claim partial
//! (published only in `AuthorizeNativeXmrClaim`), so this is the claim a
//! Maker can send without it. That witness is a forgery by design and cannot
//! come from a `MessageSigner`, which signs only messages whose sole signer
//! is its own account.
//!
//! On LEZ v0.4.1 a transaction whose action fails is included: it is charged
//! its fee, its signer's nonce advances, and its receipt says it reverted. The
//! evidence classifies the transaction as `not_found`, `succeeded` or
//! `reverted`; a reverted transaction is terminal for its bytes and the probe
//! never sends it again. A forged witness is refused before the mempool and
//! is never included.
//!
//! Before anything is signed the probe checks that the escrow program's
//! account carries the pinned, immutable escrow image, and every read of the
//! sequencer checks that its zone (`getZoneId`) is the zone of its channel
//! and genesis block, the zone the signature is bound to.
//!
//! It holds no durable state and reserves no nonce. It is not part of any
//! role package: the devnet Maker image carries it beside the package.
//!
//! The JSON evidence on stdout names the escrow state, custody balance and
//! signer balance and nonce before and after, the sequencer's answer to the
//! submission, and the transaction's inclusion. Exit status: 0 when the
//! escrow kept its state and custody (a `zec-claim` additionally only from
//! `Funded` and with the escrowed amount still held), 3 when the effect moved
//! it, 1 on any other failure.

use std::{
    fs,
    os::unix::fs::{MetadataExt as _, PermissionsExt as _},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, bail, ensure};
use clap::{Parser, ValueEnum};
use lee::{
    AccountId, PublicTransaction,
    public_transaction::Message as TransactionMessage,
    signature::{PublicAccountSecret, Signer},
};
use lee_core::{account::Nonce, signing_key::KeyType};
use lez_bridge_protocol::Hex32;
use lez_escrow::{ClaimAuthority, ESCROW_STATE_VERSION, EscrowState, EscrowStatus, Message};
use lez_sidecar::{
    NonceSource as _, OfficialNodeRpc,
    message_signer::{KeyFileSigner, MessageSigner as _, witness_binds},
    sequencer_client::{
        LeeTransaction, SequencerApi, SequencerError, TransactionHash, TransactionInclusion,
    },
    transactions::{EscrowAddress, aggregate_signed_digest, aggregate_witness, genesis_zone},
};
use serde::Serialize;
use sha2::{Digest as _, Sha256};
use zeroize::Zeroizing;

const EVIDENCE_SCHEMA: &str = "lez_escrow_claim_probe_v2";
const POLL_INTERVAL: Duration = Duration::from_millis(500);
const EXIT_CLAIM_PAID: i32 = 3;

/// The escrow effect the probe sends.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, ValueEnum)]
#[serde(rename_all = "kebab-case")]
enum Effect {
    /// `ClaimNative` of a ZEC escrow with `--preimage-hex`.
    ZecClaim,
    /// `PunishNativeXmr` signed by the claimant's key.
    XmrPunish,
    /// `ClaimNativeXmr` witnessed by the key, not the claim's aggregate key.
    XmrClaim,
}

/// Submit one escrow effect the Nodes never send (TEST-ONLY).
#[derive(Debug, Parser)]
#[command(version, about)]
struct Arguments {
    /// Literal-loopback sequencer HTTP URL and port.
    #[arg(long)]
    sequencer_url: String,
    /// The escrow program's account id (the deployment's identity) as 64
    /// lowercase hex characters.
    #[arg(long)]
    escrow_program_id: String,
    /// The escrow's on-chain swap ID (the escrow account's seed), 64 hex characters.
    #[arg(long)]
    swap_id: String,
    /// Owner-only file holding the signer's 32-byte LEZ account secret as 64
    /// hex characters (the key file `lez-local-actor-identity` writes).
    #[arg(long)]
    private_key_file: PathBuf,
    /// The effect to send.
    #[arg(long, value_enum, default_value_t = Effect::ZecClaim)]
    effect: Effect,
    /// The preimage to present (`zec-claim`), 64 hex characters. Not a
    /// secret here: the scenario passes values that must not open the escrow.
    #[arg(long)]
    preimage_hex: Option<String>,
    /// How long to look for the transaction in the sequencer's blocks.
    #[arg(long, default_value_t = 30)]
    observe_seconds: u64,
}

#[derive(Debug, Serialize)]
#[serde(deny_unknown_fields)]
struct EscrowSnapshot {
    sequencer_tip: u64,
    tip_timestamp_ms: u64,
    status: String,
    custody_balance: u128,
    signer_balance: u128,
    signer_nonce: u128,
}

#[derive(Debug, Serialize)]
#[serde(deny_unknown_fields)]
struct SubmissionEvidence {
    /// `accepted`: the sequencer returned the transaction's hash;
    /// `rejected`: it answered with a JSON-RPC error;
    /// `transport_error`: no well-formed JSON-RPC answer.
    decision: &'static str,
    error_code: Option<i32>,
    error_message: Option<String>,
}

/// How the chain holds the submitted transaction.
#[derive(Debug, Serialize)]
#[serde(deny_unknown_fields)]
struct InclusionEvidence {
    /// `not_found`, `succeeded`, or `reverted` (included, its action not
    /// applied; terminal for these bytes).
    outcome: &'static str,
    block_id: Option<u64>,
    /// The fee the signer paid, from the receipt of an included transaction.
    fee_paid: Option<u128>,
}

#[derive(Debug, Serialize)]
#[serde(deny_unknown_fields)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "each flag is one separately reported fact of the evidence record"
)]
struct ProbeEvidence {
    schema: &'static str,
    test_only: bool,
    effect: Effect,
    escrow_program_id: Hex32,
    swap_id: Hex32,
    escrow_account: Hex32,
    zone: Hex32,
    claimant_account: Hex32,
    signer_account: Hex32,
    signer_is_claimant: bool,
    stored_secret_digest: Option<Hex32>,
    presented_preimage: Option<Hex32>,
    presented_preimage_sha256: Option<Hex32>,
    presented_preimage_matches_digest: bool,
    amount: u128,
    refund_at_ms: u64,
    submitted_before_refund_at: bool,
    /// An XMR escrow's punish time, and whether the effect went in before it.
    punish_at_ms: Option<u64>,
    submitted_before_punish_at: Option<bool>,
    transaction_id: Hex32,
    submission: SubmissionEvidence,
    inclusion: InclusionEvidence,
    observed_seconds: u64,
    before: EscrowSnapshot,
    after: EscrowSnapshot,
    escrow_kept_custody: bool,
}

struct Escrow {
    state: EscrowState,
    zone: [u8; 32],
    snapshot: EscrowSnapshot,
}

#[tokio::main]
async fn main() {
    match execute(Arguments::parse()).await {
        Ok(evidence) => {
            let kept = evidence.escrow_kept_custody;
            match serde_json::to_string(&evidence) {
                Ok(json) => println!("{json}"),
                Err(error) => {
                    eprintln!("escrow claim probe evidence encoding failed: {error}");
                    std::process::exit(1);
                }
            }
            if !kept {
                std::process::exit(EXIT_CLAIM_PAID);
            }
        }
        Err(error) => {
            eprintln!("escrow claim probe failed: {error:#}");
            std::process::exit(1);
        }
    }
}

/// Whether the escrow kept what it held: the same state and custody, and for
/// a ZEC claim still `Funded` with the escrowed amount. A stranger's credit
/// stays on the escrow account, so the custody may exceed the amount.
fn escrow_kept_custody(
    effect: Effect,
    before: (EscrowStatus, u128),
    after: (EscrowStatus, u128),
    amount: u128,
) -> bool {
    after == before
        && (effect != Effect::ZecClaim || (after.0 == EscrowStatus::Funded && after.1 >= amount))
}

#[allow(
    clippy::too_many_lines,
    reason = "the probe keeps the before read, the effect, the inclusion poll and the after read in one linear flow"
)]
async fn execute(arguments: Arguments) -> Result<ProbeEvidence> {
    let node = OfficialNodeRpc::connect_local(&arguments.sequencer_url)
        .context("the sequencer URL must be literal-loopback HTTP with a port")?;
    let program_hex = parse_nonzero_hex(&arguments.escrow_program_id, "escrow program ID")?;
    let swap_id = parse_nonzero_hex(&arguments.swap_id, "swap ID")?;
    let secret = read_account_secret(&arguments.private_key_file)?;
    let signer = KeyFileSigner::new(secret.clone());
    let signer_id = signer.account_id();
    let program = AccountId::new(*program_hex.as_bytes());
    let escrow = EscrowAddress::new(program, *swap_id.as_bytes());

    node.verify_pinned_escrow_program(program)
        .await
        .context("the escrow program account does not carry the pinned, immutable escrow")?;
    let before = read_escrow(&node, escrow, signer_id).await?;
    let state = &before.state;
    let zone = before.zone;
    let signer_is_claimant = state.claimant == signer_id;
    let mut secret_facts = None;
    let mut punish_at_ms = None;
    let transaction = match arguments.effect {
        Effect::ZecClaim => {
            ensure!(
                state.status == EscrowStatus::Funded,
                "the escrow is {:?}, not Funded: there is nothing to claim",
                state.status
            );
            let ClaimAuthority::Sha256Preimage { secret_digest } = state.claim_authority else {
                bail!("the escrow is not a SHA-256 preimage escrow");
            };
            ensure!(
                signer_is_claimant,
                "the key is not the escrow's claimant: the probe tests the claimant's own claim"
            );
            let preimage = Hex32::from_hex(
                arguments
                    .preimage_hex
                    .as_deref()
                    .context("zec-claim needs --preimage-hex")?,
            )
            .context("invalid preimage")?;
            let presented: [u8; 32] = Sha256::digest(preimage.as_bytes()).into();
            secret_facts = Some((secret_digest, preimage, presented));
            role_signed(&node, &signer, &zone, |nonce| {
                escrow.claim_with_preimage(*preimage.as_bytes(), signer_id, nonce)
            })
            .await?
        }
        Effect::XmrPunish | Effect::XmrClaim => {
            let ClaimAuthority::XmrDualAdaptor {
                claim_aggregate_x_only_public_key,
                punish_at,
                ..
            } = state.claim_authority
            else {
                bail!("the escrow is not an XMR escrow");
            };
            punish_at_ms = Some(punish_at);
            if arguments.effect == Effect::XmrPunish {
                ensure!(
                    signer_is_claimant,
                    "the key is not the escrow's claimant: the punishment is the Maker owner's"
                );
                role_signed(&node, &signer, &zone, |nonce| {
                    escrow.punish_xmr(signer_id, nonce)
                })
                .await?
            } else {
                let message = escrow.aggregate_ending(
                    &Message::ClaimNativeXmr {
                        swap_id: escrow.swap_id,
                    },
                    &claim_aggregate_x_only_public_key,
                    state.claimant,
                );
                let signature = own_key_signature(
                    &secret,
                    before.snapshot.signer_nonce,
                    &aggregate_signed_digest(&message, &zone, &claim_aggregate_x_only_public_key),
                );
                PublicTransaction::new(
                    message,
                    aggregate_witness(&claim_aggregate_x_only_public_key, &signature),
                )
            }
        }
    };
    let transaction = LeeTransaction::Public(transaction);
    let transaction_id = transaction.hash();
    let submitted_at_ms = before.snapshot.tip_timestamp_ms;

    let submission = match node.sequencer().send_transaction(transaction).await {
        Ok(hash) if hash == transaction_id => SubmissionEvidence {
            decision: "accepted",
            error_code: None,
            error_message: None,
        },
        Ok(hash) => bail!("the sequencer acknowledged another hash ({hash}) than the effect's"),
        Err(SequencerError::Refused { code, message }) => SubmissionEvidence {
            decision: "rejected",
            error_code: Some(code),
            error_message: Some(message),
        },
        Err(error) => SubmissionEvidence {
            decision: "transport_error",
            error_code: None,
            error_message: Some(error.to_string()),
        },
    };

    let started = Instant::now();
    let inclusion = observe_inclusion(
        node.sequencer().as_ref(),
        transaction_id,
        Duration::from_secs(arguments.observe_seconds),
    )
    .await?;

    let after = read_escrow(&node, escrow, signer_id).await?;
    let kept = escrow_kept_custody(
        arguments.effect,
        (state.status, before.snapshot.custody_balance),
        (after.state.status, after.snapshot.custody_balance),
        state.amount,
    );

    Ok(ProbeEvidence {
        schema: EVIDENCE_SCHEMA,
        test_only: true,
        effect: arguments.effect,
        escrow_program_id: program_hex,
        swap_id,
        escrow_account: Hex32::from_bytes(escrow.account().into_value()),
        zone: Hex32::from_bytes(zone),
        claimant_account: Hex32::from_bytes(state.claimant.into_value()),
        signer_account: Hex32::from_bytes(signer_id.into_value()),
        signer_is_claimant,
        stored_secret_digest: secret_facts.map(|(digest, _, _)| Hex32::from_bytes(digest)),
        presented_preimage: secret_facts.map(|(_, preimage, _)| preimage),
        presented_preimage_sha256: secret_facts
            .map(|(_, _, presented)| Hex32::from_bytes(presented)),
        presented_preimage_matches_digest: secret_facts
            .is_some_and(|(digest, _, presented)| digest == presented),
        amount: state.amount,
        refund_at_ms: state.refund_at,
        submitted_before_refund_at: submitted_at_ms < state.refund_at,
        punish_at_ms,
        submitted_before_punish_at: punish_at_ms.map(|punish_at| submitted_at_ms < punish_at),
        transaction_id: Hex32::from_bytes(transaction_id.0),
        submission,
        inclusion: inclusion_evidence(inclusion),
        observed_seconds: started.elapsed().as_secs(),
        before: before.snapshot,
        after: after.snapshot,
        escrow_kept_custody: kept,
    })
}

/// A message the signer's account signs and pays (`transactions::role_fee`)
/// at its live nonce, with a witness checked against the key the account
/// holds on chain.
async fn role_signed(
    node: &OfficialNodeRpc,
    signer: &KeyFileSigner,
    zone: &[u8; 32],
    build: impl FnOnce(u128) -> TransactionMessage,
) -> Result<PublicTransaction> {
    let account = signer.account_id();
    let (nonce, stored_key) = node
        .account_signing_state(account)
        .await
        .context("could not read the signer's nonce and signing key")?;
    let message = build(nonce);
    let witness = signer
        .witness(&message, zone)
        .context("the signer produced no witness")?;
    ensure!(
        witness_binds(&witness, &message, zone, account, stored_key),
        "the witness does not authenticate the signer in the sequencer's zone"
    );
    Ok(PublicTransaction::new(message, witness))
}

/// A BIP-340 signature over `digest` by the account's own signing key at
/// `nonce`: a witness entry ends with the 64-byte signature and the 32-byte
/// x-only key.
fn own_key_signature(secret: &Zeroizing<[u8; 32]>, nonce: u128, digest: &[u8; 32]) -> [u8; 64] {
    let signer = Signer::new(
        &PublicAccountSecret::new(**secret),
        Nonce(nonce),
        KeyType::Schnorr,
        KeyType::Schnorr,
    );
    let auth_data = signer.auth_data(digest);
    let signature_start = auth_data.len() - 96;
    auth_data[signature_start..signature_start + 64]
        .try_into()
        .expect("a BIP-340 signature is 64 bytes")
}

/// Polls the transaction's inclusion until a block includes it or `window`
/// has passed. An included transaction is final either way: a reverted one
/// never becomes applied.
async fn observe_inclusion(
    sequencer: &dyn SequencerApi,
    hash: TransactionHash,
    window: Duration,
) -> Result<TransactionInclusion> {
    let started = Instant::now();
    loop {
        let inclusion = TransactionInclusion::read(sequencer, hash)
            .await
            .context("could not query the sequencer for the transaction")?;
        if inclusion != TransactionInclusion::NotFound || started.elapsed() >= window {
            return Ok(inclusion);
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

const fn inclusion_evidence(inclusion: TransactionInclusion) -> InclusionEvidence {
    match inclusion {
        TransactionInclusion::NotFound => InclusionEvidence {
            outcome: "not_found",
            block_id: None,
            fee_paid: None,
        },
        TransactionInclusion::Succeeded { block_id, receipt } => InclusionEvidence {
            outcome: "succeeded",
            block_id: Some(block_id),
            fee_paid: Some(receipt.fee.paid()),
        },
        TransactionInclusion::Reverted { block_id, receipt } => InclusionEvidence {
            outcome: "reverted",
            block_id: Some(block_id),
            fee_paid: Some(receipt.fee.paid()),
        },
    }
}

/// The escrow's state and the zone, read under one sequencer tip whose zone
/// is the zone of its channel and genesis block.
async fn read_escrow(
    node: &OfficialNodeRpc,
    escrow: EscrowAddress,
    signer: AccountId,
) -> Result<Escrow> {
    // The signer fills both account slots of the snapshot.
    let facts = node
        .native_escrow_facts(escrow, signer, signer)
        .await
        .context("could not read the escrow from the sequencer")?;
    let state = facts
        .escrow_state()
        .context("the escrow state does not decode")?
        .context("no escrow for this swap ID under the escrow program")?;
    ensure!(
        state.version == ESCROW_STATE_VERSION && state.swap_id == escrow.swap_id,
        "the escrow state names another swap ID or version"
    );
    let (signer_nonce, _) = node
        .account_signing_state(signer)
        .await
        .context("could not read the signer's nonce")?;
    let snapshot = EscrowSnapshot {
        sequencer_tip: facts.sequencer_tip(),
        tip_timestamp_ms: facts.tip_timestamp_ms(),
        status: format!("{:?}", state.status),
        custody_balance: facts
            .custody_balance()
            .context("the custody does not decode")?,
        signer_balance: facts
            .depositor_balance()
            .context("the signer's balance does not decode")?,
        signer_nonce,
    };
    Ok(Escrow {
        state,
        zone: genesis_zone(&facts.channel_id(), &facts.genesis_block_hash()),
        snapshot,
    })
}

fn parse_nonzero_hex(value: &str, name: &str) -> Result<Hex32> {
    let value = Hex32::from_hex(value).with_context(|| format!("invalid {name}"))?;
    ensure!(value.as_bytes() != &[0; 32], "{name} must be nonzero");
    Ok(value)
}

/// Reads an owner-only, single-link key file holding a 32-byte account
/// secret as 64 hex characters, with or without one trailing newline.
fn read_account_secret(path: &Path) -> Result<Zeroizing<[u8; 32]>> {
    let metadata = fs::symlink_metadata(path).context("private key file unavailable")?;
    ensure!(metadata.is_file(), "private key must be a regular file");
    ensure!(
        metadata.permissions().mode().trailing_zeros() >= 6,
        "private key file must not be accessible by group or others"
    );
    ensure!(metadata.nlink() == 1, "private key file must have one link");
    let encoded = Zeroizing::new(fs::read(path).context("read private key file")?);
    let text = encoded.strip_suffix(b"\n").unwrap_or(&encoded);
    ensure!(
        text.len() == 64,
        "private key file must contain exactly 64 hex characters"
    );
    let mut secret = Zeroizing::new([0_u8; 32]);
    hex::decode_to_slice(text, &mut *secret).context("private key file is not hex")?;
    Ok(secret)
}

#[cfg(test)]
mod tests {
    use lez_sidecar::sequencer_client::{FeeReceipt, TransactionReceipt};

    use super::*;

    const RECEIPT: TransactionReceipt = TransactionReceipt {
        success: false,
        fee: FeeReceipt {
            gas_exec: 100_000,
            gas_stor: 400,
            fee_base: 803_200,
            tip: 0,
            refund: 0,
        },
    };

    #[test]
    fn a_reverted_transaction_is_reported_as_reverted_with_its_fee() {
        let reverted = inclusion_evidence(TransactionInclusion::Reverted {
            block_id: 7,
            receipt: RECEIPT,
        });
        assert_eq!(
            (reverted.outcome, reverted.block_id, reverted.fee_paid),
            ("reverted", Some(7), Some(803_200))
        );
        let applied = inclusion_evidence(TransactionInclusion::Succeeded {
            block_id: 8,
            receipt: TransactionReceipt {
                success: true,
                ..RECEIPT
            },
        });
        assert_eq!(applied.outcome, "succeeded");
        let absent = inclusion_evidence(TransactionInclusion::NotFound);
        assert_eq!(
            (absent.outcome, absent.block_id, absent.fee_paid),
            ("not_found", None, None)
        );
    }

    #[test]
    fn the_escrow_kept_custody_only_when_nothing_moved() {
        let funded = EscrowStatus::Funded;
        assert!(escrow_kept_custody(
            Effect::ZecClaim,
            (funded, 75),
            (funded, 75),
            75
        ));
        // A stranger's credit stays on the escrow account: still kept.
        assert!(escrow_kept_custody(
            Effect::ZecClaim,
            (funded, 76),
            (funded, 76),
            75
        ));
        assert!(!escrow_kept_custody(
            Effect::ZecClaim,
            (funded, 75),
            (EscrowStatus::Claimed, 0),
            75
        ));
        assert!(!escrow_kept_custody(
            Effect::ZecClaim,
            (funded, 74),
            (funded, 74),
            75
        ));
        let refunded = EscrowStatus::Refunded;
        assert!(escrow_kept_custody(
            Effect::XmrPunish,
            (refunded, 0),
            (refunded, 0),
            75
        ));
        assert!(!escrow_kept_custody(
            Effect::XmrPunish,
            (funded, 75),
            (refunded, 0),
            75
        ));
    }

    #[test]
    fn the_forged_claim_signature_is_made_by_the_signers_own_key() {
        let secret = Zeroizing::new([0x42; 32]);
        let digest = [9; 32];
        let signature = own_key_signature(&secret, 3, &digest);
        let auth_data = Signer::new(
            &PublicAccountSecret::new(*secret),
            Nonce(3),
            KeyType::Schnorr,
            KeyType::Schnorr,
        )
        .auth_data(&digest);
        let own_key = lee::PublicKey::try_new(auth_data[64..96].try_into().unwrap()).unwrap();
        assert!(lee::Signature { value: signature }.is_valid_for(&digest, &own_key));
        // At nonce 0 the entry carries the initial key first; the signature
        // is still the 64 bytes before the x-only key.
        let at_zero = Signer::new(
            &PublicAccountSecret::new(*secret),
            Nonce(0),
            KeyType::Schnorr,
            KeyType::Schnorr,
        )
        .auth_data(&digest);
        let zero_key = lee::PublicKey::try_new(at_zero[97..129].try_into().unwrap()).unwrap();
        assert!(
            lee::Signature {
                value: own_key_signature(&secret, 0, &digest)
            }
            .is_valid_for(&digest, &zero_key)
        );
    }

    #[test]
    fn a_key_file_holds_one_owner_only_account_secret() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("key");
        fs::write(&path, format!("{}\n", "42".repeat(32))).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(*read_account_secret(&path).unwrap(), [0x42; 32]);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        assert!(read_account_secret(&path).is_err());
        fs::write(&path, "42".repeat(31)).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(read_account_secret(&path).is_err());
    }
}
