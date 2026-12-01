#![forbid(unsafe_code)]
//! TEST-ONLY: a stranger credits a funded escrow's custody (TM-0032).
//!
//! LEZ lets anyone raise the native balance of an existing account, so a
//! third party holding LEZ can send units to the escrow account of a funded
//! swap (on LEZ v0.4.1 the one account that carries the escrow state and the
//! custody, `PDA(escrow program, swap_id)`) with a plain native transfer it
//! signs and pays alone. The escrow program pays exactly the escrowed amount
//! on claim or refund; a credit stays on the escrow account. The devnet
//! scenarios `btc-custody-credit`, `zec-custody-credit`, `xmr-custody-credit`
//! and their `-refund` variants (deploy/scripts/node-e2e.py) run this inside
//! the Maker's container with the key of a funded account that is neither
//! party's, while the swap runs, and then check that the swap still settles.
//!
//! The probe finds the escrow either by its on-chain swap ID (`--swap-id`) or
//! by following the sequencer's new blocks for an escrow transaction of
//! `--depositor` (an initialization naming it as the depositor, or a
//! `FundNative` it signs), and waits until that escrow is `Funded`. It checks
//! that the escrow program's account carries the pinned, immutable escrow
//! image, builds the transfer with `lez_sidecar::transactions::native_transfer`
//! (the role fee policy), signs it in the sequencer's zone (every read checks
//! that `getZoneId` is the zone of the sequencer's channel and genesis block),
//! sends it, classifies its inclusion by its receipt and reads the escrow
//! again.
//!
//! It holds no durable state. It is not part of any role package: the devnet
//! Maker image carries it beside the package, as it carries
//! `lez-escrow-claim-probe`.
//!
//! The JSON evidence on stdout names the escrow, the custody and sender
//! balances before and after, the sequencer's answer and the transfer's
//! inclusion (`not_found`, `succeeded`, or `reverted`: included, not applied,
//! terminal for these bytes). Exit status: 0 when the credit landed (the
//! transfer succeeded, the custody grew by exactly the amount and the escrow
//! is still `Funded`), 3 when it did not, 1 on any other failure.

use std::{
    collections::BTreeSet,
    fs,
    os::unix::fs::{MetadataExt as _, PermissionsExt as _},
    path::{Path, PathBuf},
    str::FromStr as _,
    time::{Duration, Instant},
};

use anyhow::{Context as _, Result, bail, ensure};
use clap::Parser;
use lee::{AccountId, PublicTransaction};
use lez_bridge_protocol::Hex32;
use lez_escrow::{ESCROW_STATE_VERSION, EscrowState, EscrowStatus, Message};
use lez_sidecar::{
    NonceSource as _, OfficialNodeRpc,
    message_signer::{KeyFileSigner, MessageSigner as _, sole_signer_nonce, witness_binds},
    sequencer_client::{
        LeeTransaction, SequencerApi, SequencerError, TransactionHash, TransactionInclusion,
    },
    transactions::{EscrowAddress, escrow_message_of, genesis_zone, native_transfer, role_fee},
};
use serde::Serialize;
use zeroize::Zeroizing;

const EVIDENCE_SCHEMA: &str = "lez_custody_credit_probe_v2";
const POLL_INTERVAL: Duration = Duration::from_millis(500);
const EXIT_CREDIT_NOT_LANDED: i32 = 3;

/// Credit a funded escrow's custody from a stranger's key (TEST-ONLY).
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
    /// The escrow's on-chain swap ID (the escrow account's seed), 64 hex
    /// characters. Without it the escrow is found by `--depositor`.
    #[arg(long)]
    swap_id: Option<String>,
    /// The escrow depositor's LEZ account (base58), used to find the escrow
    /// in the blocks made after the probe started.
    #[arg(long)]
    depositor: Option<String>,
    /// Owner-only file holding the stranger's 32-byte LEZ account secret as
    /// 64 hex characters (the key file `lez-local-actor-identity` writes).
    #[arg(long)]
    private_key_file: PathBuf,
    /// Units to send to the escrow account.
    #[arg(long, default_value_t = 1)]
    amount: u128,
    /// How long to wait for the escrow to be `Funded`.
    #[arg(long, default_value_t = 1800)]
    wait_funded_seconds: u64,
    /// How long to look for the transfer in the sequencer's blocks.
    #[arg(long, default_value_t = 30)]
    observe_seconds: u64,
}

#[derive(Debug, Serialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    sequencer_tip: u64,
    status: String,
    custody_balance: u128,
    sender_balance: u128,
}

#[derive(Debug, Serialize)]
#[serde(deny_unknown_fields)]
struct SubmissionEvidence {
    /// `accepted`, `rejected` (a JSON-RPC error) or `transport_error`.
    decision: &'static str,
    error_code: Option<i32>,
    error_message: Option<String>,
}

/// How the chain holds the transfer.
#[derive(Debug, Serialize)]
#[serde(deny_unknown_fields)]
struct InclusionEvidence {
    /// `not_found`, `succeeded`, or `reverted` (included, its action not
    /// applied; terminal for these bytes).
    outcome: &'static str,
    block_id: Option<u64>,
    /// The fee the sender paid, from the receipt of an included transfer.
    fee_paid: Option<u128>,
}

#[derive(Debug, Serialize)]
#[serde(deny_unknown_fields)]
struct ProbeEvidence {
    schema: &'static str,
    test_only: bool,
    escrow_program_id: Hex32,
    swap_id: Hex32,
    escrow_account: Hex32,
    zone: Hex32,
    depositor_account: Hex32,
    claimant_account: Hex32,
    sender_account: Hex32,
    sender_is_party: bool,
    escrow_amount: u128,
    credit_amount: u128,
    found_by: &'static str,
    found_in_block: Option<u64>,
    transaction_id: Hex32,
    submission: SubmissionEvidence,
    inclusion: InclusionEvidence,
    observed_seconds: u64,
    before: Snapshot,
    after: Snapshot,
    credit_landed: bool,
}

/// The swap ID of an escrow transaction under `program` that `depositor`
/// made: an initialization naming it as the depositor, or a `FundNative` it
/// alone signs. The transaction must be sent to that swap's escrow actor.
fn escrow_candidate(
    transaction: &PublicTransaction,
    program: AccountId,
    depositor: AccountId,
) -> Option<[u8; 32]> {
    let message = transaction.message();
    let swap_id = match escrow_message_of(transaction, program)? {
        Message::InitializeNative {
            swap_id,
            depositor: named,
            ..
        }
        | Message::InitializeNativeWitnessed {
            swap_id,
            depositor: named,
            ..
        }
        | Message::InitializeNativeXmr {
            swap_id,
            depositor: named,
            ..
        } if named == depositor => swap_id,
        Message::FundNative { swap_id } if sole_signer_nonce(message, depositor).is_ok() => swap_id,
        _ => return None,
    };
    (message.execution.root.to == EscrowAddress::new(program, swap_id).actor()).then_some(swap_id)
}

/// Whether `state` is the funded escrow of `swap_id`, holding its amount.
fn is_funded_escrow(state: &EscrowState, swap_id: &[u8; 32], custody: u128) -> bool {
    state.version == ESCROW_STATE_VERSION
        && state.swap_id == *swap_id
        && state.status == EscrowStatus::Funded
        && custody >= state.amount
}

/// The credit landed: the transfer was applied, the custody grew by exactly
/// `amount`, and the escrow did not move.
fn credit_landed(
    inclusion: TransactionInclusion,
    custody: (u128, u128),
    amount: u128,
    status: (EscrowStatus, EscrowStatus),
) -> bool {
    matches!(inclusion, TransactionInclusion::Succeeded { .. })
        && custody.0.checked_add(amount) == Some(custody.1)
        && status == (EscrowStatus::Funded, EscrowStatus::Funded)
}

#[tokio::main]
async fn main() {
    match execute(Arguments::parse()).await {
        Ok(evidence) => {
            let landed = evidence.credit_landed;
            match serde_json::to_string(&evidence) {
                Ok(json) => println!("{json}"),
                Err(error) => {
                    eprintln!("custody credit probe evidence encoding failed: {error}");
                    std::process::exit(1);
                }
            }
            if !landed {
                std::process::exit(EXIT_CREDIT_NOT_LANDED);
            }
        }
        Err(error) => {
            eprintln!("custody credit probe failed: {error:#}");
            std::process::exit(1);
        }
    }
}

struct Found {
    escrow: EscrowAddress,
    state: EscrowState,
    by: &'static str,
    block: Option<u64>,
}

struct Read {
    snapshot: Snapshot,
    state: EscrowState,
    zone: [u8; 32],
}

#[allow(
    clippy::too_many_lines,
    reason = "the probe keeps the search, the before read, the transfer, the inclusion poll and the after read in one linear flow"
)]
async fn execute(arguments: Arguments) -> Result<ProbeEvidence> {
    let node = OfficialNodeRpc::connect_local(&arguments.sequencer_url)
        .context("the sequencer URL must be literal-loopback HTTP with a port")?;
    ensure!(arguments.amount > 0, "the credit amount must be nonzero");
    let program_hex = parse_nonzero_hex(&arguments.escrow_program_id, "escrow program ID")?;
    let program = AccountId::new(*program_hex.as_bytes());
    let swap_id = arguments
        .swap_id
        .as_deref()
        .map(|value| parse_nonzero_hex(value, "swap ID"))
        .transpose()?;
    let depositor = arguments
        .depositor
        .as_deref()
        .map(|value| AccountId::from_str(value).context("invalid depositor account (base58)"))
        .transpose()?;
    ensure!(
        swap_id.is_some() || depositor.is_some(),
        "name the escrow by --swap-id or --depositor"
    );
    let signer = KeyFileSigner::new(read_account_secret(&arguments.private_key_file)?);
    let sender = signer.account_id();
    node.verify_pinned_escrow_program(program)
        .await
        .context("the escrow program account does not carry the pinned, immutable escrow")?;

    let found = find_funded_escrow(
        &node,
        program,
        swap_id.map(|swap_id| *swap_id.as_bytes()),
        depositor,
        sender,
        Duration::from_secs(arguments.wait_funded_seconds),
    )
    .await?;
    let state = &found.state;
    if let Some(depositor) = depositor {
        ensure!(
            state.depositor == depositor,
            "the escrow's depositor is not --depositor"
        );
    }
    let sender_is_party = sender == state.depositor || sender == state.claimant;
    ensure!(
        !sender_is_party,
        "the key is a party of the swap: the probe tests a stranger's credit"
    );

    let before = read_escrow(&node, found.escrow, sender).await?;
    ensure!(
        before.state.status == EscrowStatus::Funded,
        "the escrow left Funded before the credit"
    );
    let fee = role_fee(sender);
    ensure!(
        before
            .snapshot
            .sender_balance
            .checked_sub(fee.max_fee)
            .is_some_and(|spendable| spendable >= arguments.amount),
        "the stranger's account holds {} units, less than the credit and its {} maximum fee",
        before.snapshot.sender_balance,
        fee.max_fee
    );
    let zone = before.zone;

    let (nonce, stored_key) = node
        .account_signing_state(sender)
        .await
        .context("could not read the sender's nonce and signing key")?;
    let message = native_transfer(
        sender,
        found.escrow.account(),
        arguments.amount,
        nonce,
        None,
    );
    let witness = signer
        .witness(&message, &zone)
        .context("the signer produced no witness")?;
    ensure!(
        witness_binds(&witness, &message, &zone, sender, stored_key),
        "the witness does not authenticate the sender in the sequencer's zone"
    );
    let transaction = LeeTransaction::Public(PublicTransaction::new(message, witness));
    let transaction_id = transaction.hash();
    let submission = match node.sequencer().send_transaction(transaction).await {
        Ok(hash) if hash == transaction_id => SubmissionEvidence {
            decision: "accepted",
            error_code: None,
            error_message: None,
        },
        Ok(hash) => bail!("the sequencer acknowledged another hash ({hash}) than the transfer's"),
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

    let after = read_escrow(&node, found.escrow, sender).await?;
    let landed = credit_landed(
        inclusion,
        (
            before.snapshot.custody_balance,
            after.snapshot.custody_balance,
        ),
        arguments.amount,
        (before.state.status, after.state.status),
    );
    Ok(ProbeEvidence {
        schema: EVIDENCE_SCHEMA,
        test_only: true,
        escrow_program_id: program_hex,
        swap_id: Hex32::from_bytes(state.swap_id),
        escrow_account: Hex32::from_bytes(found.escrow.account().into_value()),
        zone: Hex32::from_bytes(zone),
        depositor_account: Hex32::from_bytes(state.depositor.into_value()),
        claimant_account: Hex32::from_bytes(state.claimant.into_value()),
        sender_account: Hex32::from_bytes(sender.into_value()),
        sender_is_party,
        escrow_amount: state.amount,
        credit_amount: arguments.amount,
        found_by: found.by,
        found_in_block: found.block,
        transaction_id: Hex32::from_bytes(transaction_id.0),
        submission,
        inclusion: inclusion_evidence(inclusion),
        observed_seconds: started.elapsed().as_secs(),
        before: before.snapshot,
        after: after.snapshot,
        credit_landed: landed,
    })
}

/// The escrow named by `swap_id`, or the one an escrow transaction made after
/// the probe started names `depositor` of, once it is `Funded`.
async fn find_funded_escrow(
    node: &OfficialNodeRpc,
    program: AccountId,
    swap_id: Option<[u8; 32]>,
    depositor: Option<AccountId>,
    sender: AccountId,
    wait: Duration,
) -> Result<Found> {
    let started = Instant::now();
    let sequencer = node.sequencer();
    let mut candidates = BTreeSet::new();
    let mut next_block = node
        .sequencer_tip()
        .await
        .context("could not read the sequencer tip")?;
    if let Some(swap_id) = swap_id {
        candidates.insert((swap_id, None));
    }
    loop {
        if swap_id.is_none()
            && let Some(depositor) = depositor
        {
            let tip = node
                .sequencer_tip()
                .await
                .context("could not read the sequencer tip")?;
            while next_block <= tip {
                if let Some(block) = sequencer
                    .block(next_block)
                    .await
                    .context("could not read a block")?
                {
                    for transaction in &block.transactions {
                        if let Some(public) = transaction.as_public()
                            && let Some(swap_id) = escrow_candidate(public, program, depositor)
                        {
                            candidates.insert((swap_id, Some(next_block)));
                        }
                    }
                }
                next_block += 1;
            }
        }
        let mut funded: Vec<Found> = Vec::new();
        for &(candidate, block) in &candidates {
            let escrow = EscrowAddress::new(program, candidate);
            let read = read_escrow(node, escrow, sender).await;
            let Ok(read) = read else {
                continue;
            };
            if is_funded_escrow(&read.state, &candidate, read.snapshot.custody_balance)
                && !funded.iter().any(|found| found.escrow == escrow)
            {
                funded.push(Found {
                    escrow,
                    state: read.state,
                    by: if swap_id.is_some() {
                        "swap_id"
                    } else {
                        "depositor"
                    },
                    block,
                });
            }
        }
        match funded.len() {
            0 => {}
            1 => return Ok(funded.remove(0)),
            more => bail!("{more} funded escrows name the depositor: name the swap with --swap-id"),
        }
        if started.elapsed() >= wait {
            bail!(
                "no funded native escrow {} within {} s",
                if swap_id.is_some() {
                    "for the swap ID"
                } else {
                    "names the depositor"
                },
                wait.as_secs()
            );
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

/// The escrow, its custody and the sender's balance under one sequencer tip
/// whose zone is the zone of its channel and genesis block.
async fn read_escrow(
    node: &OfficialNodeRpc,
    escrow: EscrowAddress,
    sender: AccountId,
) -> Result<Read> {
    // The sender fills both account slots of the snapshot.
    let facts = node
        .native_escrow_facts(escrow, sender, sender)
        .await
        .context("could not read the escrow from the sequencer")?;
    let state = facts
        .escrow_state()
        .context("the escrow state does not decode")?
        .context("no escrow for this swap ID under the escrow program")?;
    Ok(Read {
        snapshot: Snapshot {
            sequencer_tip: facts.sequencer_tip(),
            status: format!("{:?}", state.status),
            custody_balance: facts
                .custody_balance()
                .context("the custody does not decode")?,
            sender_balance: facts
                .depositor_balance()
                .context("the sender's balance does not decode")?,
        },
        state,
        zone: genesis_zone(&facts.channel_id(), &facts.genesis_block_hash()),
    })
}

/// Polls the transfer's inclusion until a block includes it or `window` has
/// passed. An included transfer is final either way.
async fn observe_inclusion(
    sequencer: &dyn SequencerApi,
    hash: TransactionHash,
    window: Duration,
) -> Result<TransactionInclusion> {
    let started = Instant::now();
    loop {
        let inclusion = TransactionInclusion::read(sequencer, hash)
            .await
            .context("could not query the sequencer for the transfer")?;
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
    use lee::public_transaction::WitnessSet;
    use lez_escrow::ClaimAuthority;
    use lez_sidecar::sequencer_client::{FeeReceipt, TransactionReceipt};

    use super::*;

    const PROGRAM: AccountId = AccountId::new([7; 32]);
    const SWAP: [u8; 32] = [9; 32];

    fn id(byte: u8) -> AccountId {
        AccountId::new([byte; 32])
    }

    fn unsigned(message: lee::public_transaction::Message) -> PublicTransaction {
        PublicTransaction::new(message, WitnessSet::from_raw_parts(Vec::new()))
    }

    fn initialize(depositor: AccountId) -> Message {
        Message::InitializeNative {
            swap_id: SWAP,
            terms_hash: [1; 32],
            secret_digest: [2; 32],
            depositor,
            claimant: id(4),
            amount: 75,
            refund_at: 1_000,
        }
    }

    fn state(status: EscrowStatus) -> EscrowState {
        EscrowState {
            version: ESCROW_STATE_VERSION,
            swap_id: SWAP,
            terms_hash: [1; 32],
            claim_authority: ClaimAuthority::Sha256Preimage {
                secret_digest: [2; 32],
            },
            depositor: id(3),
            claimant: id(4),
            amount: 75,
            refund_at: 1_000,
            status,
        }
    }

    const RECEIPT: TransactionReceipt = TransactionReceipt {
        success: true,
        fee: FeeReceipt {
            gas_exec: 100_000,
            gas_stor: 300,
            fee_base: 802_400,
            tip: 0,
            refund: 0,
        },
    };

    #[test]
    fn an_escrow_transaction_of_the_depositor_is_a_candidate() {
        let depositor = id(3);
        let escrow = EscrowAddress::new(PROGRAM, SWAP);
        assert_eq!(
            escrow_candidate(
                &unsigned(escrow.initialize(&initialize(depositor), depositor, 0)),
                PROGRAM,
                depositor
            ),
            Some(SWAP)
        );
        assert_eq!(
            escrow_candidate(
                &unsigned(escrow.fund(depositor, 1, &[])),
                PROGRAM,
                depositor
            ),
            Some(SWAP),
            "the funding the depositor signs"
        );
        assert_eq!(
            escrow_candidate(
                &unsigned(escrow.initialize(&initialize(depositor), depositor, 0)),
                id(8),
                depositor
            ),
            None,
            "another program's transaction"
        );
        assert_eq!(
            escrow_candidate(&unsigned(escrow.fund(id(5), 1, &[])), PROGRAM, depositor),
            None,
            "a funding another account signs"
        );
        assert_eq!(
            escrow_candidate(
                &unsigned(escrow.claim_with_preimage([0; 32], depositor, 2)),
                PROGRAM,
                depositor
            ),
            None,
            "a claim, even one the depositor signs"
        );
        // An initialization sent to another swap's escrow actor.
        let other = EscrowAddress::new(PROGRAM, [10; 32]);
        let mut misrouted = escrow.initialize(&initialize(depositor), depositor, 0);
        misrouted.execution.root.to = other.actor();
        assert_eq!(
            escrow_candidate(&unsigned(misrouted), PROGRAM, depositor),
            None
        );
    }

    #[test]
    fn only_a_funded_escrow_of_the_swap_holding_its_amount_is_accepted() {
        let funded = state(EscrowStatus::Funded);
        assert!(is_funded_escrow(&funded, &SWAP, 75));
        assert!(is_funded_escrow(&funded, &SWAP, 76));
        assert!(!is_funded_escrow(&funded, &SWAP, 74));
        assert!(!is_funded_escrow(&funded, &[10; 32], 75));
        assert!(!is_funded_escrow(&state(EscrowStatus::Empty), &SWAP, 75));
    }

    #[test]
    fn the_credit_landed_only_when_the_transfer_applied_and_custody_grew_by_the_amount() {
        let funded = (EscrowStatus::Funded, EscrowStatus::Funded);
        let applied = TransactionInclusion::Succeeded {
            block_id: 4,
            receipt: RECEIPT,
        };
        assert!(credit_landed(applied, (75, 76), 1, funded));
        assert!(!credit_landed(applied, (75, 75), 1, funded));
        assert!(!credit_landed(applied, (75, 77), 1, funded));
        assert!(!credit_landed(
            applied,
            (75, 0),
            1,
            (EscrowStatus::Funded, EscrowStatus::Claimed)
        ));
        assert!(!credit_landed(applied, (u128::MAX, 0), 1, funded));
        // A reverted transfer is included but credited nothing, whatever the
        // custody did meanwhile.
        let reverted = TransactionInclusion::Reverted {
            block_id: 4,
            receipt: TransactionReceipt {
                success: false,
                ..RECEIPT
            },
        };
        assert!(!credit_landed(reverted, (75, 76), 1, funded));
        assert!(!credit_landed(
            TransactionInclusion::NotFound,
            (75, 76),
            1,
            funded
        ));
        assert_eq!(inclusion_evidence(reverted).outcome, "reverted");
        assert_eq!(inclusion_evidence(reverted).fee_paid, Some(802_400));
    }
}

/// The probe against a real LEZ v0.4.1 standalone sequencer, started as
/// `tests/standalone_sequencer.rs` starts one: the escrow program is
/// deployed pinned and immutable, a hashlock escrow is initialized and
/// funded, and the probe credits it from a stranger's key. Ignored unless
/// `LEZ_SEQUENCER_SERVICE_BIN` (`sequencer_service` of LEZ v0.4.1 built with
/// the `standalone` feature) and `LEZ_ESCROW_PROGRAM_BIN` (`lez_escrow.bin`)
/// name the two files.
#[cfg(test)]
mod standalone {
    use std::{
        borrow::Cow,
        collections::BTreeMap,
        net::TcpListener,
        process::{Child, Command, Stdio},
        sync::Arc,
    };

    use lee::{
        Actor, Authority, FeeDeclaration, PublicAccountEvidence,
        program::Program,
        public_transaction::{Message as TransactionMessage, WitnessSet},
        signature::{PublicAccountSecret, Signer, initial_key, public_account_id},
    };
    use lee_core::{account::Nonce, program::PROGRAM_LOADER_ACCOUNT_ID, signing_key::KeyType};
    use lez_sidecar::sequencer_client::{HttpSequencer, SequencerStatus};
    use program_loader_core::{build_segments, segment_count};
    use sha2::{Digest as _, Sha256};

    use super::*;

    const DEPOSITOR: [u8; 32] = [0x51; 32];
    const CLAIMANT: [u8; 32] = [0x52; 32];
    const STRANGER: [u8; 32] = [0x53; 32];
    const DEPLOYER: [u8; 32] = [0x54; 32];
    const HEADER: [u8; 32] = [0x5A; 32];
    const AMOUNT: u128 = 1_000_000;

    struct Sequencer {
        child: Child,
        home: tempfile::TempDir,
        url: String,
    }

    impl Drop for Sequencer {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    fn account(secret: [u8; 32]) -> AccountId {
        public_account_id(&PublicAccountSecret::new(secret))
    }

    fn free_port() -> u16 {
        TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port()
    }

    async fn start_sequencer(binary: &str, funded: &[[u8; 32]]) -> Sequencer {
        let home = tempfile::tempdir().unwrap();
        let actions: Vec<serde_json::Value> = funded
            .iter()
            .map(|secret| {
                serde_json::json!({"supply_account": {
                    "recipient": {"identified": {
                        "key": initial_key(&PublicAccountSecret::new(*secret)).to_string()}},
                    "balance": 10_000_000_000_u64,
                }})
            })
            .collect();
        let config = serde_json::json!({
            "home": ".",
            "max_num_tx_in_block": 20,
            "mempool_max_size": 1000,
            "block_create_timeout": "1s",
            "retry_pending_blocks_timeout": "5s",
            "bedrock_config": {"channel_id": "01".repeat(32), "node_url": "http://127.0.0.1:1"},
            "genesis": {
                "channel_params": {
                    "minimum_sequencer_stake": 149,
                    "posting_timeframe": 300,
                    "posting_timeout": 25,
                    "max_block_size": 1_048_576,
                    "finality_depth": 35,
                },
                "salt": "12".repeat(32),
                "actions": actions,
            },
        });
        let config_path = home.path().join("network.json");
        fs::write(&config_path, serde_json::to_vec(&config).unwrap()).unwrap();
        let node_home = home.path().join("home");
        let setup = Command::new(binary)
            .arg("setup")
            .arg(&node_home)
            .arg("--config")
            .arg(&config_path)
            .args(["--funding-public-key", &"2e".repeat(32), "--create-channel"])
            .output()
            .unwrap();
        assert!(
            setup.status.success(),
            "{}",
            String::from_utf8_lossy(&setup.stderr)
        );
        let port = free_port();
        let log = fs::File::create(home.path().join("sequencer.log")).unwrap();
        let child = Command::new(binary)
            .arg("start")
            .arg(&node_home)
            .args(["--rpc-listen-address", &format!("127.0.0.1:{port}")])
            .args([
                "--metrics-listen-address",
                &format!("127.0.0.1:{}", free_port()),
            ])
            .stdout(Stdio::from(log.try_clone().unwrap()))
            .stderr(Stdio::from(log))
            .spawn()
            .unwrap();
        let url = format!("http://127.0.0.1:{port}/");
        let client = HttpSequencer::new(&url.parse().unwrap()).unwrap();
        for _ in 0..120 {
            if matches!(client.status().await, Ok(SequencerStatus::Online { .. })) {
                return Sequencer { child, home, url };
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        panic!("the standalone sequencer did not come online");
    }

    async fn included(node: &OfficialNodeRpc, transaction: PublicTransaction) {
        let transaction = LeeTransaction::Public(transaction);
        let hash = node
            .sequencer()
            .send_transaction(transaction)
            .await
            .expect("admitted");
        let inclusion = observe_inclusion(node.sequencer().as_ref(), hash, Duration::from_secs(60))
            .await
            .unwrap();
        assert!(
            matches!(inclusion, TransactionInclusion::Succeeded { .. }),
            "{inclusion:?}"
        );
    }

    /// The loader client of `tests/standalone_sequencer.rs`: segments tail
    /// to head, then the immutable header pinning the image id.
    async fn deploy(node: &OfficialNodeRpc, zone: &[u8; 32], program: &Program) -> AccountId {
        let user_elf = program.user_elf().unwrap();
        let segment_secrets: Vec<[u8; 32]> = (0..segment_count(&user_elf))
            .map(|index| [0x70 + u8::try_from(index).unwrap(); 32])
            .collect();
        let segment_ids: Vec<AccountId> = segment_secrets.iter().map(|s| account(*s)).collect();
        let chain = build_segments(&user_elf, &segment_ids).unwrap();
        let payer = PublicAccountSecret::new(DEPLOYER);
        let payer_id = public_account_id(&payer);
        let send = |target: [u8; 32],
                    message: program_loader_core::Message,
                    reads: Vec<AccountId>,
                    payer_nonce: u128| {
            let target = PublicAccountSecret::new(target);
            let target_id = public_account_id(&target);
            let mut actors = vec![(
                Actor::new(target_id, PROGRAM_LOADER_ACCOUNT_ID),
                Authority::Signer,
            )];
            actors.extend(
                reads
                    .into_iter()
                    .map(|id| (Actor::new(id, PROGRAM_LOADER_ACCOUNT_ID), Authority::None)),
            );
            let body = borsh::to_vec(&message).unwrap();
            let gas_limit = 2_000_000;
            let max_fee = (u128::from(gas_limit) + body.len() as u128 + 2_048) * 64;
            let message = TransactionMessage::new(
                Actor::new(target_id, PROGRAM_LOADER_ACCOUNT_ID),
                body,
                actors,
                BTreeMap::from([(target_id, Nonce(0)), (payer_id, Nonce(payer_nonce))]),
                Some(FeeDeclaration::new(payer_id, gas_limit, 0, max_fee)),
                vec![PublicAccountEvidence::Key(initial_key(&target))],
            );
            let witness = WitnessSet::sign(
                &message,
                zone,
                &[
                    Signer::new(&target, Nonce(0), KeyType::Schnorr, KeyType::Schnorr),
                    Signer::new(
                        &payer,
                        Nonce(payer_nonce),
                        KeyType::Schnorr,
                        KeyType::Schnorr,
                    ),
                ],
            );
            PublicTransaction::new(message, witness)
        };
        let nonce = async || node.account_signing_state(payer_id).await.unwrap().0;
        for (index, segment) in chain.into_iter().enumerate().rev() {
            let transaction = send(
                segment_secrets[index],
                program_loader_core::Message::WriteSegment {
                    bytecode: segment.bytecode,
                    next_segment: segment.next_segment,
                },
                segment.next_segment.into_iter().collect(),
                nonce().await,
            );
            included(node, transaction).await;
        }
        let transaction = send(
            HEADER,
            program_loader_core::Message::CreateHeaderOf {
                first_segment: segment_ids[0],
                image_id: program.id(),
                immutable: true,
            },
            segment_ids,
            nonce().await,
        );
        included(node, transaction).await;
        account(HEADER)
    }

    async fn role_signed(
        node: &OfficialNodeRpc,
        zone: &[u8; 32],
        secret: [u8; 32],
        build: impl FnOnce(AccountId, u128) -> TransactionMessage,
    ) -> PublicTransaction {
        let signer = KeyFileSigner::new(Zeroizing::new(secret));
        let (nonce, _) = node
            .account_signing_state(signer.account_id())
            .await
            .unwrap();
        let message = build(signer.account_id(), nonce);
        let witness = signer.witness(&message, zone).unwrap();
        PublicTransaction::new(message, witness)
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs LEZ_SEQUENCER_SERVICE_BIN and LEZ_ESCROW_PROGRAM_BIN"]
    async fn a_strangers_credit_lands_on_a_funded_escrow() {
        let sequencer_binary = std::env::var("LEZ_SEQUENCER_SERVICE_BIN").expect("binary");
        let program = Program::new(Cow::Owned(
            fs::read(std::env::var("LEZ_ESCROW_PROGRAM_BIN").expect("program")).unwrap(),
        ))
        .unwrap();
        let sequencer = start_sequencer(
            &sequencer_binary,
            &[DEPOSITOR, CLAIMANT, STRANGER, DEPLOYER],
        )
        .await;
        let node = OfficialNodeRpc::from_sequencer(
            Arc::new(HttpSequencer::new(&sequencer.url.parse().unwrap()).unwrap()),
            true,
        );
        let zone = node.sequencer().zone_id().await.unwrap();
        let program_id = deploy(&node, &zone, &program).await;
        let escrow = EscrowAddress::new(program_id, [0xA1; 32]);
        let (depositor, claimant) = (account(DEPOSITOR), account(CLAIMANT));
        let initialize = Message::InitializeNative {
            swap_id: escrow.swap_id,
            terms_hash: [13; 32],
            secret_digest: Sha256::digest([12; 32]).into(),
            depositor,
            claimant,
            amount: AMOUNT,
            refund_at: u64::MAX / 2,
        };
        included(
            &node,
            role_signed(&node, &zone, DEPOSITOR, |id, n| {
                escrow.initialize(&initialize, id, n)
            })
            .await,
        )
        .await;
        included(
            &node,
            role_signed(&node, &zone, DEPOSITOR, |id, n| escrow.fund(id, n, &[])).await,
        )
        .await;

        let key_file = sequencer.home.path().join("stranger.key");
        fs::write(&key_file, format!("{}\n", hex::encode(STRANGER))).unwrap();
        fs::set_permissions(&key_file, fs::Permissions::from_mode(0o600)).unwrap();
        let arguments = |swap_id: Option<String>, depositor: Option<String>| Arguments {
            sequencer_url: sequencer.url.clone(),
            escrow_program_id: hex::encode(program_id.value()),
            swap_id,
            depositor,
            private_key_file: key_file.clone(),
            amount: 7,
            wait_funded_seconds: 5,
            observe_seconds: 30,
        };
        let evidence = execute(arguments(Some(hex::encode(escrow.swap_id)), None))
            .await
            .expect("the probe runs");
        println!("{}", serde_json::to_string(&evidence).unwrap());
        assert!(evidence.credit_landed);
        assert_eq!(evidence.inclusion.outcome, "succeeded");
        assert_eq!(evidence.before.custody_balance, AMOUNT);
        assert_eq!(evidence.after.custody_balance, AMOUNT + 7);
        assert_eq!(
            evidence.before.sender_balance - evidence.after.sender_balance,
            7 + evidence.inclusion.fee_paid.unwrap()
        );
        assert_eq!(evidence.zone, Hex32::from_bytes(zone));

        // A program account without the pinned escrow header is refused
        // before anything is signed.
        let mut wrong = arguments(Some(hex::encode(escrow.swap_id)), None);
        wrong.escrow_program_id = hex::encode(depositor.value());
        assert!(execute(wrong).await.is_err());

        // Found by the depositor: the probe follows the blocks made after it
        // started for the depositor's initialization and funding.
        let mut by_depositor = arguments(None, Some(depositor.to_string()));
        by_depositor.wait_funded_seconds = 120;
        let probe = tokio::spawn(execute(by_depositor));
        tokio::time::sleep(Duration::from_secs(3)).await;
        let second = EscrowAddress::new(program_id, [0xA2; 32]);
        let initialize = Message::InitializeNative {
            swap_id: second.swap_id,
            terms_hash: [13; 32],
            secret_digest: Sha256::digest([12; 32]).into(),
            depositor,
            claimant,
            amount: AMOUNT,
            refund_at: u64::MAX / 2,
        };
        included(
            &node,
            role_signed(&node, &zone, DEPOSITOR, |id, n| {
                second.initialize(&initialize, id, n)
            })
            .await,
        )
        .await;
        included(
            &node,
            role_signed(&node, &zone, DEPOSITOR, |id, n| second.fund(id, n, &[])).await,
        )
        .await;
        let evidence = probe.await.unwrap().expect("the probe finds the escrow");
        assert_eq!(evidence.found_by, "depositor");
        assert!(evidence.found_in_block.is_some());
        assert_eq!(evidence.swap_id, Hex32::from_bytes(second.swap_id));
        assert!(evidence.credit_landed);
    }
}
