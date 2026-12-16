//! Typed, effect-free handoff from finalized M4 tag-13 state to role sidecars.
//!
//! On LEZ v0.4.1 an escrow program is identified by its account id: the
//! evidence must name the deployment the caller expects, and its finalized
//! nonce snapshot must have found the pinned immutable escrow header on that
//! account. The committed claim, refund and punishment values are recomputed
//! in the zone of the evidence's LEZ runtime.

use crate::{
    DurableReservationError, M4StageAFinalizedNonces, M4StageAFutureMessageInput,
    StateDirectoryLease, StateDirectoryLeaseError, descriptor_zone,
    durable_reservation::{DurableReservationStore, ReservationKind},
    native_prepare::validate_prepared_native_xmr_escrow_v3_public,
    plan_m4_stage_a_future_messages,
};
use lee::AccountId;
use lez_bridge_protocol::{
    ChainClock, DiscoveryWindow, Hex32, MessageContext, Participant,
    PrepareNativeXmrEscrowV3Request, PrepareNativeXmrEscrowV3Result, RequestId, RunId,
    RuntimeCompatibility, RuntimeDescriptor, SubmissionOutcome, TransactionId, XmrNativeEffectV3,
    XmrNativeEscrowTermsV3,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use std::{ffi::OsStr, path::Path};

const EVIDENCE_FILE: &str = "m4-xmr-stage-a-tag13-evidence.v2.json";
const RESERVATION_FILE: &str = "xmr-native-escrow-reservation.v3.json";
/// Version 3: the LEZ v0.4.1 runtime, the escrow program account the
/// finalized snapshot checked, zone-bound claim and refund values.
const EVIDENCE_SCHEMA: &str = "lez_v02_m4_xmr_stage_a_tag13_poc_v3";
/// Version 2: the receipt binds the escrow program account in place of the
/// authenticated-transfer program, which LEZ v0.4.1 does not have.
const RECEIPT_SCHEMA: &str = "lez_v02_m4_tag13_handoff_v2";
const MAX_EVIDENCE_BYTES: u64 = 256 * 1024;
const MAX_RESERVATION_BYTES: u64 = 8 * 1024 * 1024;
const MAX_ARTIFACT_BYTES: u64 = 256 * 1024;
const SNAPSHOT_BRACKET: &str =
    "fixed_finalized_anchor_genesis_and_tip_reread_by_id_and_hash_latest_tip_monotonic";

/// Fixed owner-private Taker runtime artifact.
pub const M4_TAG13_TAKER_RUNTIME_FILE: &str = "taker-runtime.json";
/// Fixed owner-private Maker runtime artifact.
pub const M4_TAG13_MAKER_RUNTIME_FILE: &str = "maker-runtime.json";
/// Fixed owner-private activated-terms artifact.
pub const M4_TAG13_TERMS_FILE: &str = "terms.json";
/// Fixed owner-private handoff receipt.
pub const M4_TAG13_RECEIPT_FILE: &str = "tag13-handoff-receipt.json";

/// Caller-owned identities that the tag-13 handoff must reproduce.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct M4Tag13Expectation {
    run_id: RunId,
    stage_a: Hex32,
    stage_b: Hex32,
    escrow_program_id: Hex32,
}

impl M4Tag13Expectation {
    /// Constructs immutable identities supplied by the run orchestrator.
    /// `escrow_program_id` is the account id of the escrow program
    /// deployment the run uses.
    #[must_use]
    pub const fn new(
        run_id: RunId,
        stage_a: Hex32,
        stage_b: Hex32,
        escrow_program_id: Hex32,
    ) -> Self {
        Self {
            run_id,
            stage_a,
            stage_b,
            escrow_program_id,
        }
    }
}

/// Local integrity manifest whose claims require revalidating the exact source-state inode.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct M4Tag13HandoffReceipt {
    schema: String,
    run_id: RunId,
    stage_a_agreement_wire_sha256: Hex32,
    stage_b_activation_wire_sha256: Hex32,
    escrow_program_id: Hex32,
    state_device: u64,
    state_inode: u64,
    evidence_file: String,
    evidence_sha256: Hex32,
    reservation_file: String,
    reservation_sha256: Hex32,
    taker_runtime_file: String,
    taker_runtime_sha256: Hex32,
    maker_runtime_file: String,
    maker_runtime_sha256: Hex32,
    terms_file: String,
    terms_sha256: Hex32,
    initialization_transaction_id: TransactionId,
    funding_transaction_id: TransactionId,
    rpc_used: bool,
    submission_performed: bool,
}

/// Verified immutable inputs consumed before a bridge reads its private key or opens RPCs.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct M4Tag13BridgeInputs {
    runtime: RuntimeDescriptor,
    terms: XmrNativeEscrowTermsV3,
}

impl M4Tag13BridgeInputs {
    /// Returns the exact Taker runtime bound by finalized tag-13 state.
    pub const fn runtime(&self) -> &RuntimeDescriptor {
        &self.runtime
    }

    /// Returns the exact activated terms bound by finalized tag-13 state.
    pub const fn terms(&self) -> XmrNativeEscrowTermsV3 {
        self.terms
    }
}

/// Fail-closed, path-redacted handoff failures.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum M4Tag13HandoffError {
    /// State, receipt, output, or artifact storage is unsafe or malformed.
    #[error("tag-13 handoff state or artifact storage is unsafe")]
    UnsafeState,
    /// A live process owns the state directory.
    #[error("tag-13 state directory is already in use")]
    StateInUse,
    /// The exact reservation is absent.
    #[error("tag-13 native-XMR reservation is absent")]
    MissingReservation,
    /// Receipt was supplied without fixed tag-13 state, or omitted when state exists.
    #[error("tag-13 receipt presence does not match fixed tag-13 state")]
    ReceiptPresenceMismatch,
    /// Evidence, reservation, receipt, artifact, or caller identities disagree.
    #[error("tag-13 evidence, reservation, receipt, or artifact binding failed")]
    BindingMismatch,
    /// Reserved transactions do not satisfy the full keyless planner predicate.
    #[error("tag-13 reserved transaction validation failed")]
    InvalidReservation,
    /// The output directory is nonempty or a fixed artifact already exists.
    #[error("tag-13 handoff output is not empty")]
    OutputCollision,
}

#[allow(clippy::struct_field_names)]
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Effect {
    effect: XmrNativeEffectV3,
    transaction_id: TransactionId,
    submission_outcome: SubmissionOutcome,
    finalized_clock: ChainClock,
    scanned_window: DiscoveryWindow,
    containing_block_id: u64,
    containing_block_hash: Hex32,
    transaction_index: u32,
    classifier_calls: u32,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
enum Presence {
    Present,
    AbsentDefaultNonce,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AccountNonce {
    account_id: Hex32,
    nonce: u128,
    presence: Presence,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Snapshot {
    finalized_clock: ChainClock,
    genesis_block_hash: Hex32,
    escrow_program_id: Hex32,
    maker_owner: AccountNonce,
    taker_owner: AccountNonce,
    claim_authority: AccountNonce,
    refund_authority: AccountNonce,
    bracket: String,
}

#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Evidence {
    schema: String,
    role: Participant,
    run_id: RunId,
    prepare_request_id: RequestId,
    runtime: RuntimeDescriptor,
    terms: XmrNativeEscrowTermsV3,
    stage_a_agreement_wire_sha256: Hex32,
    stage_b_activation_wire_sha256: Hex32,
    finalized_nonce_snapshot: Snapshot,
    maker_xmr_funding_cutoff_ms: u64,
    cutoff_authority: String,
    agreement_source: String,
    activation_source: String,
    claim_message_hash_source: String,
    refund_message_hash_source: String,
    punish_message_hash_source: String,
    initialization: Effect,
    funding: Effect,
    execution_scope: String,
    funding_barrier: String,
    public_rpc_used: bool,
    automatic_submission_retry: bool,
    send_attempt_ceiling_per_effect_per_process: u8,
    finality_polling_is_submission_retry: bool,
    crash_atomic_submission: bool,
    public_stage_a_input_snapshot_durably_journaled: bool,
    recovery_limitation: String,
    monero_lock_observed: bool,
    swap_completed: bool,
    atomic_swap_proven: bool,
    atomicity_claim: String,
}

struct VerifiedState {
    taker_runtime: RuntimeDescriptor,
    maker_runtime: RuntimeDescriptor,
    terms: XmrNativeEscrowTermsV3,
    evidence_sha256: Hex32,
    reservation_sha256: Hex32,
    state_device: u64,
    state_inode: u64,
    initialization_transaction_id: TransactionId,
    funding_transaction_id: TransactionId,
}

/// Reports whether the leased directory contains fixed tag-13 state: the
/// evidence a tag-13 tool hands over.
///
/// The native-XMR reservation alone is a sidecar's own durable state (a Node
/// runs tag 13 through its swap's sidecar and restarts that sidecar on the
/// same directory); its planner revalidates it on every replay.
///
/// # Errors
///
/// Rejects unsafe directory entries or a lease that no longer names its original inode.
pub fn m4_tag13_state_present(lease: &StateDirectoryLease) -> Result<bool, M4Tag13HandoffError> {
    store_for_lease(lease)?
        .contains_fixed_file(EVIDENCE_FILE)
        .map_err(map_state)
}

/// Verifies exact finalized state and creates all four owner-private artifacts.
///
/// No private key, RPC client, planner, or effect submitter is constructed. The
/// state lease remains held through every file and output-directory fsync.
///
/// # Errors
///
/// Rejects unsafe or concurrent state, any semantic or exact-byte drift,
/// aliased/nonempty output, and partial or colliding fixed output files.
pub fn export_m4_tag13_handoff(
    state: impl AsRef<Path>,
    output: impl AsRef<Path>,
    expected: &M4Tag13Expectation,
) -> Result<M4Tag13HandoffReceipt, M4Tag13HandoffError> {
    let lease = StateDirectoryLease::acquire(state).map_err(map_lease)?;
    let verified = verify_state_under_lease(&lease, expected)?;
    let output = DurableReservationStore::open(output.as_ref()).map_err(map_output)?;
    if directories_overlap(lease.state_path(), output.path())
        || output.identity() == (verified.state_device, verified.state_inode)
    {
        return Err(M4Tag13HandoffError::UnsafeState);
    }

    let taker_runtime = canonical_json(&verified.taker_runtime)?;
    let maker_runtime = canonical_json(&verified.maker_runtime)?;
    let terms = canonical_json(&verified.terms)?;
    let receipt = M4Tag13HandoffReceipt {
        schema: RECEIPT_SCHEMA.to_owned(),
        run_id: expected.run_id.clone(),
        stage_a_agreement_wire_sha256: expected.stage_a,
        stage_b_activation_wire_sha256: expected.stage_b,
        escrow_program_id: expected.escrow_program_id,
        state_device: verified.state_device,
        state_inode: verified.state_inode,
        evidence_file: EVIDENCE_FILE.to_owned(),
        evidence_sha256: verified.evidence_sha256,
        reservation_file: RESERVATION_FILE.to_owned(),
        reservation_sha256: verified.reservation_sha256,
        taker_runtime_file: M4_TAG13_TAKER_RUNTIME_FILE.to_owned(),
        taker_runtime_sha256: sha256(&taker_runtime),
        maker_runtime_file: M4_TAG13_MAKER_RUNTIME_FILE.to_owned(),
        maker_runtime_sha256: sha256(&maker_runtime),
        terms_file: M4_TAG13_TERMS_FILE.to_owned(),
        terms_sha256: sha256(&terms),
        initialization_transaction_id: verified.initialization_transaction_id,
        funding_transaction_id: verified.funding_transaction_id,
        rpc_used: false,
        submission_performed: false,
    };
    let receipt_bytes = canonical_json(&receipt)?;
    output
        .create_fixed_file_set(&[
            (M4_TAG13_TAKER_RUNTIME_FILE, taker_runtime.as_slice()),
            (M4_TAG13_MAKER_RUNTIME_FILE, maker_runtime.as_slice()),
            (M4_TAG13_TERMS_FILE, terms.as_slice()),
            (M4_TAG13_RECEIPT_FILE, receipt_bytes.as_slice()),
        ])
        .map_err(map_output)?;
    drop(lease);
    Ok(receipt)
}

/// Revalidates a receipt and every fixed input while the bridge holds the state lease.
///
/// The runtime path and receipt path must name their fixed owner-private files in
/// one secure artifact directory. No secret, RPC, planner, request store, or
/// server is touched.
///
/// # Errors
///
/// Rejects absent tag-13 state, path aliases, receipt/caller drift, any state or
/// artifact mutation, and malformed public values.
pub fn verify_m4_tag13_bridge_handoff(
    lease: &StateDirectoryLease,
    receipt_path: impl AsRef<Path>,
    runtime_path: impl AsRef<Path>,
    expected_run_id: &RunId,
    expected_escrow_program_id: Hex32,
) -> Result<M4Tag13BridgeInputs, M4Tag13HandoffError> {
    if !m4_tag13_state_present(lease)? {
        return Err(M4Tag13HandoffError::ReceiptPresenceMismatch);
    }
    let receipt_parent = fixed_parent(receipt_path.as_ref(), M4_TAG13_RECEIPT_FILE)?;
    let runtime_parent = fixed_parent(runtime_path.as_ref(), M4_TAG13_TAKER_RUNTIME_FILE)?;
    let artifacts = DurableReservationStore::open(receipt_parent).map_err(map_state)?;
    let runtime_artifacts = DurableReservationStore::open(runtime_parent).map_err(map_state)?;
    if artifacts.identity() != runtime_artifacts.identity()
        || artifacts.identity() == lease.state_identity()
    {
        return Err(M4Tag13HandoffError::UnsafeState);
    }

    let receipt_bytes = artifacts
        .read_fixed_file(M4_TAG13_RECEIPT_FILE, MAX_ARTIFACT_BYTES)
        .map_err(map_state)?;
    let receipt: M4Tag13HandoffReceipt =
        serde_json::from_slice(&receipt_bytes).map_err(|_| M4Tag13HandoffError::UnsafeState)?;
    validate_receipt_shape(&receipt)?;
    if &receipt.run_id != expected_run_id || receipt.escrow_program_id != expected_escrow_program_id
    {
        return Err(M4Tag13HandoffError::BindingMismatch);
    }
    let expected = M4Tag13Expectation::new(
        receipt.run_id.clone(),
        receipt.stage_a_agreement_wire_sha256,
        receipt.stage_b_activation_wire_sha256,
        receipt.escrow_program_id,
    );
    let verified = verify_state_under_lease(lease, &expected)?;
    if receipt.state_device != verified.state_device
        || receipt.state_inode != verified.state_inode
        || receipt.evidence_sha256 != verified.evidence_sha256
        || receipt.reservation_sha256 != verified.reservation_sha256
        || receipt.initialization_transaction_id != verified.initialization_transaction_id
        || receipt.funding_transaction_id != verified.funding_transaction_id
    {
        return Err(M4Tag13HandoffError::BindingMismatch);
    }

    let taker_bytes = artifacts
        .read_fixed_file(M4_TAG13_TAKER_RUNTIME_FILE, MAX_ARTIFACT_BYTES)
        .map_err(map_state)?;
    let maker_bytes = artifacts
        .read_fixed_file(M4_TAG13_MAKER_RUNTIME_FILE, MAX_ARTIFACT_BYTES)
        .map_err(map_state)?;
    let terms_bytes = artifacts
        .read_fixed_file(M4_TAG13_TERMS_FILE, MAX_ARTIFACT_BYTES)
        .map_err(map_state)?;
    if sha256(&taker_bytes) != receipt.taker_runtime_sha256
        || sha256(&maker_bytes) != receipt.maker_runtime_sha256
        || sha256(&terms_bytes) != receipt.terms_sha256
    {
        return Err(M4Tag13HandoffError::BindingMismatch);
    }
    let taker_runtime: RuntimeDescriptor =
        serde_json::from_slice(&taker_bytes).map_err(|_| M4Tag13HandoffError::UnsafeState)?;
    let maker_runtime: RuntimeDescriptor =
        serde_json::from_slice(&maker_bytes).map_err(|_| M4Tag13HandoffError::UnsafeState)?;
    let terms: XmrNativeEscrowTermsV3 =
        serde_json::from_slice(&terms_bytes).map_err(|_| M4Tag13HandoffError::UnsafeState)?;
    if taker_runtime != verified.taker_runtime
        || maker_runtime != verified.maker_runtime
        || terms != verified.terms
    {
        return Err(M4Tag13HandoffError::BindingMismatch);
    }
    Ok(M4Tag13BridgeInputs {
        runtime: taker_runtime,
        terms,
    })
}

fn directories_overlap(left: &Path, right: &Path) -> bool {
    left.starts_with(right) || right.starts_with(left)
}

fn fixed_parent<'a>(
    path: &'a Path,
    expected_filename: &str,
) -> Result<&'a Path, M4Tag13HandoffError> {
    if path.file_name() != Some(OsStr::new(expected_filename)) {
        return Err(M4Tag13HandoffError::UnsafeState);
    }
    path.parent().ok_or(M4Tag13HandoffError::UnsafeState)
}

fn store_for_lease(
    lease: &StateDirectoryLease,
) -> Result<DurableReservationStore, M4Tag13HandoffError> {
    let store = DurableReservationStore::open(lease.state_path()).map_err(map_state)?;
    if store.identity() != lease.state_identity() {
        return Err(M4Tag13HandoffError::UnsafeState);
    }
    Ok(store)
}

fn verify_state_under_lease(
    lease: &StateDirectoryLease,
    expected: &M4Tag13Expectation,
) -> Result<VerifiedState, M4Tag13HandoffError> {
    let store = store_for_lease(lease)?;
    let evidence_bytes = store
        .read_fixed_file(EVIDENCE_FILE, MAX_EVIDENCE_BYTES)
        .map_err(map_state)?;
    let reservation_bytes = store
        .read_fixed_file(RESERVATION_FILE, MAX_RESERVATION_BYTES)
        .map_err(map_state)?;
    let evidence: Evidence =
        serde_json::from_slice(&evidence_bytes).map_err(|_| M4Tag13HandoffError::UnsafeState)?;
    let (request, result) = store
        .load::<PrepareNativeXmrEscrowV3Request, PrepareNativeXmrEscrowV3Result>(
            ReservationKind::XmrNativeEscrowV3,
        )
        .map_err(map_state)?
        .ok_or(M4Tag13HandoffError::MissingReservation)?;
    validate_evidence(&evidence, expected)?;
    validate_reservation(&evidence, &request, &result)?;
    let maker_runtime = maker_runtime(&evidence)?;
    let (state_device, state_inode) = store.identity();
    Ok(VerifiedState {
        taker_runtime: evidence.runtime,
        maker_runtime,
        terms: evidence.terms,
        evidence_sha256: sha256(&evidence_bytes),
        reservation_sha256: sha256(&reservation_bytes),
        state_device,
        state_inode,
        initialization_transaction_id: result.initialization.transaction_id,
        funding_transaction_id: result.funding.transaction_id,
    })
}

fn maker_runtime(evidence: &Evidence) -> Result<RuntimeDescriptor, M4Tag13HandoffError> {
    let terms = evidence.terms.to_input();
    let runtime = RuntimeDescriptor::new(
        Participant::Maker,
        evidence.runtime.compatibility,
        evidence.runtime.chain_id,
        evidence.runtime.channel_id,
        evidence.runtime.genesis_block_hash,
        evidence.runtime.escrow_program_id,
        terms.claimant_account_id,
    );
    let context = MessageContext::new(
        evidence.run_id.clone(),
        evidence.prepare_request_id.clone(),
        Participant::Maker,
    );
    evidence
        .terms
        .validate_runtime_binding(&context, &runtime)
        .map_err(|_| M4Tag13HandoffError::BindingMismatch)?;
    Ok(runtime)
}

fn canonical_json<T: Serialize>(value: &T) -> Result<Vec<u8>, M4Tag13HandoffError> {
    let mut bytes =
        serde_json::to_vec_pretty(value).map_err(|_| M4Tag13HandoffError::UnsafeState)?;
    bytes.push(b'\n');
    Ok(bytes)
}

fn sha256(bytes: &[u8]) -> Hex32 {
    Hex32::from_bytes(Sha256::digest(bytes).into())
}

fn map_lease(error: StateDirectoryLeaseError) -> M4Tag13HandoffError {
    match error {
        StateDirectoryLeaseError::AlreadyHeld => M4Tag13HandoffError::StateInUse,
        StateDirectoryLeaseError::UnsafeState | StateDirectoryLeaseError::Filesystem => {
            M4Tag13HandoffError::UnsafeState
        }
    }
}

fn map_state(_: DurableReservationError) -> M4Tag13HandoffError {
    M4Tag13HandoffError::UnsafeState
}

fn map_output(error: DurableReservationError) -> M4Tag13HandoffError {
    match error {
        DurableReservationError::AlreadyReserved | DurableReservationError::PartialReservation => {
            M4Tag13HandoffError::OutputCollision
        }
        _ => M4Tag13HandoffError::UnsafeState,
    }
}

fn validate_receipt_shape(receipt: &M4Tag13HandoffReceipt) -> Result<(), M4Tag13HandoffError> {
    if receipt.schema != RECEIPT_SCHEMA
        || receipt.state_device == 0
        || receipt.state_inode == 0
        || receipt.evidence_file != EVIDENCE_FILE
        || receipt.reservation_file != RESERVATION_FILE
        || receipt.taker_runtime_file != M4_TAG13_TAKER_RUNTIME_FILE
        || receipt.maker_runtime_file != M4_TAG13_MAKER_RUNTIME_FILE
        || receipt.terms_file != M4_TAG13_TERMS_FILE
        || receipt.escrow_program_id == Hex32::from_bytes([0; 32])
        || receipt.rpc_used
        || receipt.submission_performed
    {
        return Err(M4Tag13HandoffError::BindingMismatch);
    }
    Ok(())
}

#[allow(
    clippy::too_many_lines,
    reason = "one auditable exact-v2 evidence predicate"
)]
fn validate_evidence(
    evidence: &Evidence,
    expected: &M4Tag13Expectation,
) -> Result<(), M4Tag13HandoffError> {
    let terms = evidence.terms.to_input();
    let snapshot = &evidence.finalized_nonce_snapshot;
    let initialization = &evidence.initialization;
    let funding = &evidence.funding;
    let zero = Hex32::from_bytes([0; 32]);
    if evidence.schema != EVIDENCE_SCHEMA
        || evidence.role != Participant::Taker
        || evidence.run_id != expected.run_id
        || evidence.stage_a_agreement_wire_sha256 != expected.stage_a
        || evidence.stage_b_activation_wire_sha256 != expected.stage_b
        || evidence.runtime.sidecar_role != Participant::Taker
        || evidence.runtime.compatibility != RuntimeCompatibility::LeeV0_4_1
        || evidence.runtime.chain_id != evidence.runtime.channel_id
        || evidence.runtime.chain_id == zero
        || evidence.runtime.genesis_block_hash == zero
        || evidence.runtime.escrow_program_id == zero
        || evidence.runtime.escrow_program_id != expected.escrow_program_id
        || evidence.runtime.escrow_program_id != terms.escrow_program_id
        || evidence.runtime.signer_account_id != terms.depositor_account_id
        || terms.authenticated_transfer_program_id != zero
        || terms.depositor != Participant::Taker
        || terms.claimant != Participant::Maker
        || snapshot.genesis_block_hash != evidence.runtime.genesis_block_hash
        || snapshot.escrow_program_id != evidence.runtime.escrow_program_id
        || snapshot.taker_owner.account_id != evidence.runtime.signer_account_id
        || snapshot.taker_owner.presence != Presence::Present
        || snapshot.maker_owner.account_id != terms.claimant_account_id
        || snapshot.maker_owner.presence != Presence::Present
        || snapshot.claim_authority.account_id != terms.claim_authority_account_id
        || snapshot.refund_authority.account_id != terms.refund_authority_account_id
        || !valid_account_nonce(&snapshot.claim_authority)
        || !valid_account_nonce(&snapshot.refund_authority)
        || snapshot.taker_owner.nonce.checked_add(1).is_none()
        || snapshot.maker_owner.nonce == u128::MAX
        || snapshot.claim_authority.nonce == u128::MAX
        || snapshot.refund_authority.nonce == u128::MAX
        || snapshot.bracket != SNAPSHOT_BRACKET
        || snapshot.finalized_clock.height >= initialization.finalized_clock.height
        || initialization.finalized_clock.height >= funding.finalized_clock.height
        || snapshot.finalized_clock.timestamp_ms > initialization.finalized_clock.timestamp_ms
        || initialization.finalized_clock.timestamp_ms > funding.finalized_clock.timestamp_ms
        || funding.finalized_clock.timestamp_ms > evidence.maker_xmr_funding_cutoff_ms
        || evidence.maker_xmr_funding_cutoff_ms >= terms.refund_at_ms
        || terms.refund_at_ms >= terms.punish_at_ms
        || initialization.effect != XmrNativeEffectV3::Initialize
        || funding.effect != XmrNativeEffectV3::Fund
        || initialization.transaction_id == funding.transaction_id
        || !effect_final(initialization)
        || !effect_final(funding)
        || evidence.maker_xmr_funding_cutoff_ms == 0
        || evidence.cutoff_authority
            != "signed_stage_a_agreement_and_stable_finalized_lez_consensus_timestamps"
        || evidence.agreement_source != "canonical_validated_stage_a_wire"
        || evidence.activation_source
            != "canonical_validated_stage_b_wire_and_owner_private_view_key"
        || evidence.claim_message_hash_source != "generated_official_tag15_message"
        || evidence.refund_message_hash_source != "generated_official_tag16_message"
        || evidence.punish_message_hash_source != "generated_official_tag17_message"
        || evidence.execution_scope != "m4_tag13_lez_initialize_and_fund_only"
        || evidence.funding_barrier
            != "exact_initialize_found_and_initialize_and_fund_finalized_at_or_before_signed_maker_xmr_funding_cutoff"
        || evidence.public_rpc_used
        || evidence.automatic_submission_retry
        || evidence.send_attempt_ceiling_per_effect_per_process != 1
        || evidence.finality_polling_is_submission_retry
        || evidence.crash_atomic_submission
        || evidence.public_stage_a_input_snapshot_durably_journaled
        || evidence.recovery_limitation
            != "wire_files_and_raw_finalized_nonce_provenance_require_operator_reentry_after_a_crash"
        || evidence.monero_lock_observed
        || evidence.swap_completed
        || evidence.atomic_swap_proven
        || evidence.atomicity_claim != "none_tag13_only_proves_ordered_finalized_lez_escrow_funding"
    {
        return Err(M4Tag13HandoffError::BindingMismatch);
    }
    validate_committed_messages(evidence)
}

/// The terms' claim, refund and punishment values must be the ones the
/// Stage-A plan derives from the terms and the finalized snapshot, in the
/// zone of the evidence's LEZ runtime: a claim or refund committed in another
/// zone could never be included on this chain.
fn validate_committed_messages(evidence: &Evidence) -> Result<(), M4Tag13HandoffError> {
    let terms = evidence.terms.to_input();
    let snapshot = &evidence.finalized_nonce_snapshot;
    let account = |value: Hex32| AccountId::new(*value.as_bytes());
    let plan = plan_m4_stage_a_future_messages(M4StageAFutureMessageInput::new(
        descriptor_zone(&evidence.runtime),
        account(evidence.runtime.escrow_program_id),
        *terms.swap_id.as_bytes(),
        account(terms.claimant_account_id),
        account(terms.depositor_account_id),
        *terms.claim_aggregate_x_only_public_key.as_bytes(),
        *terms.refund_aggregate_x_only_public_key.as_bytes(),
        M4StageAFinalizedNonces::new(
            snapshot.maker_owner.nonce,
            snapshot.taker_owner.nonce,
            snapshot.claim_authority.nonce,
            snapshot.refund_authority.nonce,
        ),
    ))
    .map_err(|_| M4Tag13HandoffError::BindingMismatch)?;
    if *terms.claim_message_hash.as_bytes() != plan.claim_hash()
        || *terms.refund_message_hash.as_bytes() != plan.refund_hash()
        || *terms.punish_message_hash.as_bytes() != plan.punish_hash()
        || Hex32::from_bytes(plan.claim_authority().into_value())
            != terms.claim_authority_account_id
        || Hex32::from_bytes(plan.refund_authority().into_value())
            != terms.refund_authority_account_id
    {
        return Err(M4Tag13HandoffError::BindingMismatch);
    }
    Ok(())
}

fn valid_account_nonce(account: &AccountNonce) -> bool {
    match account.presence {
        Presence::Present => true,
        Presence::AbsentDefaultNonce => account.nonce == 0,
    }
}

fn effect_final(effect: &Effect) -> bool {
    let end = effect.scanned_window.start_height().checked_add(u64::from(
        effect.scanned_window.max_blocks().saturating_sub(1),
    ));
    effect.classifier_calls > 0
        && effect.containing_block_id == effect.finalized_clock.height
        && effect.containing_block_hash == effect.finalized_clock.block_hash
        && end.is_some_and(|end| {
            effect.containing_block_id >= effect.scanned_window.start_height()
                && effect.containing_block_id <= end
        })
        && matches!(
            effect.submission_outcome,
            SubmissionOutcome::Accepted | SubmissionOutcome::AlreadyKnown
        )
        && effect.transaction_index < u32::MAX
}

fn validate_reservation(
    evidence: &Evidence,
    request: &PrepareNativeXmrEscrowV3Request,
    result: &PrepareNativeXmrEscrowV3Result,
) -> Result<(), M4Tag13HandoffError> {
    if request.context.run_id != evidence.run_id
        || request.context.request_id != evidence.prepare_request_id
        || request.context.sidecar_role != Participant::Taker
        || request.runtime != evidence.runtime
        || request.terms != evidence.terms
        || result.context != request.context
        || result.terms != request.terms
        || result.initialization.transaction_id != evidence.initialization.transaction_id
        || result.funding.transaction_id != evidence.funding.transaction_id
    {
        return Err(M4Tag13HandoffError::BindingMismatch);
    }
    validate_prepared_native_xmr_escrow_v3_public(
        &evidence.runtime,
        request,
        result,
        Some(evidence.finalized_nonce_snapshot.taker_owner.nonce),
    )
    .map_err(|_| M4Tag13HandoffError::InvalidReservation)
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::large_futures,
        reason = "test-only exact planner fixtures retain key and transaction values across await"
    )]
    use super::{
        EVIDENCE_FILE, M4_TAG13_RECEIPT_FILE, M4_TAG13_TAKER_RUNTIME_FILE, M4_TAG13_TERMS_FILE,
        M4Tag13Expectation, M4Tag13HandoffError, export_m4_tag13_handoff,
        verify_m4_tag13_bridge_handoff,
    };
    use crate::{
        M4StageAFinalizedNonces, M4StageAFutureMessageInput, NativeEscrowPlanner,
        NativePrepareError, NonceSource, StateDirectoryLease, plan_m4_stage_a_future_messages,
        transactions::{EscrowAddress, genesis_zone},
    };
    use async_trait::async_trait;
    use lee::{
        AccountId, PrivateKey, PublicKey,
        signature::{PublicAccountSecret, key_state, public_account_id},
    };
    use lee_core::{
        account::Nonce,
        signing_key::{KeyType, SigningKeyState},
    };
    use lez_bridge_protocol::{
        DiscoveryWindow, Hex32, MessageContext, Participant, PrepareNativeXmrEscrowV3Request,
        PrepareNativeXmrEscrowV3Result, RequestId, RunId, RuntimeCompatibility, RuntimeDescriptor,
        XmrNativeEscrowTermsV3, XmrNativeEscrowTermsV3Input,
    };
    use serde_json::{Value, json};
    use std::{
        fs,
        os::unix::fs::{PermissionsExt as _, symlink},
        path::Path,
        sync::Arc,
    };
    use tempfile::TempDir;
    use zeroize::Zeroizing;

    const PROGRAM: AccountId = AccountId::new([0xE5; 32]);
    const SWAP_ID: [u8; 32] = [51; 32];
    const TAKER: u8 = 21;
    const MAKER: u8 = 22;
    const MAKER_NONCE: u128 = 3;

    /// The Taker's chain view: its nonce and the key it holds there.
    #[derive(Debug)]
    struct FixedNonce(u128);

    #[async_trait]
    impl NonceSource for FixedNonce {
        async fn account_nonce(&self, _: AccountId) -> Result<u128, NativePrepareError> {
            Ok(self.0)
        }

        async fn account_signing_state(
            &self,
            _: AccountId,
        ) -> Result<(u128, Option<SigningKeyState>), NativePrepareError> {
            Ok((
                self.0,
                (self.0 != 0).then(|| {
                    key_state(
                        &PublicAccountSecret::new([TAKER; 32]),
                        KeyType::Schnorr,
                        Nonce(self.0),
                    )
                }),
            ))
        }
    }

    struct Fixture {
        state: TempDir,
        output: TempDir,
        expected: M4Tag13Expectation,
        run: RunId,
        runtime: RuntimeDescriptor,
        terms: XmrNativeEscrowTermsV3,
    }

    const fn h(byte: u8) -> Hex32 {
        Hex32::from_bytes([byte; 32])
    }

    fn hex32(account: AccountId) -> Hex32 {
        Hex32::from_bytes(account.into_value())
    }

    fn account(byte: u8) -> AccountId {
        public_account_id(&PublicAccountSecret::new([byte; 32]))
    }

    fn aggregate_key(byte: u8) -> [u8; 32] {
        *PublicKey::new_from_private_key(&PrivateKey::try_new([byte; 32]).expect("key")).value()
    }

    /// The zone of the fixture runtime: channel `h(40)`, genesis `h(42)`.
    fn zone() -> [u8; 32] {
        genesis_zone(&[40; 32], &[42; 32])
    }

    fn private_dir() -> TempDir {
        let directory = TempDir::new().expect("temporary directory");
        fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o700))
            .expect("owner-only directory");
        directory
    }

    /// XMR terms whose committed values are planned in `zone`, with the
    /// punishment at the Maker's finalized nonce.
    fn make_terms(amount: u128, zone: [u8; 32]) -> XmrNativeEscrowTermsV3 {
        let (claim_key, refund_key) = (aggregate_key(23), aggregate_key(24));
        let plan = plan_m4_stage_a_future_messages(M4StageAFutureMessageInput::new(
            zone,
            PROGRAM,
            SWAP_ID,
            account(MAKER),
            account(TAKER),
            claim_key,
            refund_key,
            M4StageAFinalizedNonces::new(MAKER_NONCE, 7, 0, 0),
        ))
        .expect("a Stage-A plan");
        let escrow = EscrowAddress::new(PROGRAM, SWAP_ID).account();
        XmrNativeEscrowTermsV3::new(XmrNativeEscrowTermsV3Input {
            swap_id: Hex32::from_bytes(SWAP_ID),
            activation_commitment: h(2),
            escrow_program_id: hex32(PROGRAM),
            authenticated_transfer_program_id: h(0),
            metadata_account_id: hex32(escrow),
            custody_account_id: hex32(escrow),
            depositor: Participant::Taker,
            depositor_account_id: hex32(account(TAKER)),
            claimant: Participant::Maker,
            claimant_account_id: hex32(account(MAKER)),
            claim_aggregate_x_only_public_key: Hex32::from_bytes(claim_key),
            claim_authority_account_id: hex32(plan.claim_authority()),
            refund_aggregate_x_only_public_key: Hex32::from_bytes(refund_key),
            refund_authority_account_id: hex32(plan.refund_authority()),
            maker_dleq_transcript_commitment: h(13),
            taker_dleq_transcript_commitment: h(14),
            claim_partial_context_binding: h(15),
            claim_partial_commitment: h(16),
            amount,
            refund_at_ms: 20_000,
            punish_at_ms: 30_000,
            claim_message_hash: Hex32::from_bytes(plan.claim_hash()),
            refund_message_hash: Hex32::from_bytes(plan.refund_hash()),
            punish_message_hash: Hex32::from_bytes(plan.punish_hash()),
        })
        .expect("valid terms")
    }

    fn write_private(path: &Path, bytes: &[u8]) {
        fs::write(path, bytes).expect("write private file");
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).expect("owner-only file");
    }

    fn write_value(path: &Path, value: &Value) {
        write_private(
            path,
            &serde_json::to_vec_pretty(value).expect("serialize JSON"),
        );
    }

    fn planner(runtime: &RuntimeDescriptor, nonce: u128) -> NativeEscrowPlanner {
        NativeEscrowPlanner::new(
            Participant::Taker,
            Zeroizing::new([TAKER; 32]),
            PROGRAM,
            runtime.clone(),
            Arc::new(FixedNonce(nonce)),
        )
        .expect("planner")
    }

    async fn build_fixture(initial_nonce: u128, signed_wrong_message: bool) -> Fixture {
        build_fixture_in(initial_nonce, signed_wrong_message, zone()).await
    }

    #[allow(
        clippy::too_many_lines,
        reason = "one fixture visibly assembles the complete strict tag-13 evidence schema"
    )]
    async fn build_fixture_in(
        initial_nonce: u128,
        signed_wrong_message: bool,
        terms_zone: [u8; 32],
    ) -> Fixture {
        let taker = account(TAKER);
        let maker = account(MAKER);
        let runtime = RuntimeDescriptor::new(
            Participant::Taker,
            RuntimeCompatibility::LeeV0_4_1,
            h(40),
            h(40),
            h(42),
            hex32(PROGRAM),
            hex32(taker),
        );
        let terms = make_terms(75, terms_zone);
        let run = RunId::new("m4-tag13-handoff-test").expect("run");
        let request_id = RequestId::new("m4-tag13-prepare-test").expect("request");
        let request = PrepareNativeXmrEscrowV3Request::new(
            MessageContext::new(run.clone(), request_id.clone(), Participant::Taker),
            runtime.clone(),
            terms,
        );
        let mut prepared = planner(&runtime, initial_nonce)
            .prepare_native_xmr_escrow_v3(&request)
            .await
            .expect("prepare");
        if signed_wrong_message {
            let alternate_request = PrepareNativeXmrEscrowV3Request::new(
                request.context.clone(),
                runtime.clone(),
                make_terms(76, terms_zone),
            );
            let alternate = planner(&runtime, initial_nonce)
                .prepare_native_xmr_escrow_v3(&alternate_request)
                .await
                .expect("alternate prepare");
            prepared = PrepareNativeXmrEscrowV3Result::new(
                request.context.clone(),
                request.terms,
                alternate.initialization,
                alternate.funding,
            );
        }
        let claim_authority = terms.to_input().claim_authority_account_id;
        let refund_authority = terms.to_input().refund_authority_account_id;

        let state = private_dir();
        let output = private_dir();
        write_value(
            &state.path().join("xmr-native-escrow-reservation.v3.json"),
            &json!({
                "schema_version": 1,
                "kind": "xmr_native_escrow_v3",
                "request": request,
                "result": prepared,
            }),
        );
        let evidence = json!({
            "schema":"lez_v02_m4_xmr_stage_a_tag13_poc_v3","role":"taker",
            "run_id":run,"prepare_request_id":request_id,"runtime":runtime,"terms":terms,
            "stage_a_agreement_wire_sha256":h(31),"stage_b_activation_wire_sha256":h(32),
            "finalized_nonce_snapshot":{
                "finalized_clock":{"block_hash":h(60),"height":19,"timestamp_ms":7_000},
                "genesis_block_hash":h(42),
                "escrow_program_id":hex32(PROGRAM),
                "maker_owner":{"account_id":hex32(maker),"nonce":MAKER_NONCE,"presence":"present"},
                "taker_owner":{"account_id":hex32(taker),"nonce":7,"presence":"present"},
                "claim_authority":{"account_id":claim_authority,"nonce":0,"presence":"absent_default_nonce"},
                "refund_authority":{"account_id":refund_authority,"nonce":0,"presence":"absent_default_nonce"},
                "bracket":"fixed_finalized_anchor_genesis_and_tip_reread_by_id_and_hash_latest_tip_monotonic"
            },
            "maker_xmr_funding_cutoff_ms":10_000,
            "cutoff_authority":"signed_stage_a_agreement_and_stable_finalized_lez_consensus_timestamps",
            "agreement_source":"canonical_validated_stage_a_wire",
            "activation_source":"canonical_validated_stage_b_wire_and_owner_private_view_key",
            "claim_message_hash_source":"generated_official_tag15_message",
            "refund_message_hash_source":"generated_official_tag16_message",
            "punish_message_hash_source":"generated_official_tag17_message",
            "initialization":{"effect":"initialize","transaction_id":prepared.initialization.transaction_id,
                "submission_outcome":"accepted",
                "finalized_clock":{"block_hash":h(61),"height":20,"timestamp_ms":8_000},
                "scanned_window":DiscoveryWindow::new(20,1).expect("window"),
                "containing_block_id":20,"containing_block_hash":h(61),"transaction_index":0,"classifier_calls":1},
            "funding":{"effect":"fund","transaction_id":prepared.funding.transaction_id,
                "submission_outcome":"accepted",
                "finalized_clock":{"block_hash":h(62),"height":21,"timestamp_ms":9_000},
                "scanned_window":DiscoveryWindow::new(21,1).expect("window"),
                "containing_block_id":21,"containing_block_hash":h(62),"transaction_index":0,"classifier_calls":1},
            "execution_scope":"m4_tag13_lez_initialize_and_fund_only",
            "funding_barrier":"exact_initialize_found_and_initialize_and_fund_finalized_at_or_before_signed_maker_xmr_funding_cutoff",
            "public_rpc_used":false,"automatic_submission_retry":false,
            "send_attempt_ceiling_per_effect_per_process":1,"finality_polling_is_submission_retry":false,
            "crash_atomic_submission":false,"public_stage_a_input_snapshot_durably_journaled":false,
            "recovery_limitation":"wire_files_and_raw_finalized_nonce_provenance_require_operator_reentry_after_a_crash",
            "monero_lock_observed":false,"swap_completed":false,"atomic_swap_proven":false,
            "atomicity_claim":"none_tag13_only_proves_ordered_finalized_lez_escrow_funding"
        });
        write_value(&state.path().join(EVIDENCE_FILE), &evidence);
        Fixture {
            state,
            output,
            expected: M4Tag13Expectation::new(run.clone(), h(31), h(32), hex32(PROGRAM)),
            run,
            runtime,
            terms,
        }
    }

    fn mutate_json(path: &Path, mutate: impl FnOnce(&mut Value)) {
        let mut value: Value =
            serde_json::from_slice(&fs::read(path).expect("read JSON")).expect("parse JSON");
        mutate(&mut value);
        write_value(path, &value);
    }

    fn export(fixture: &Fixture) -> Result<super::M4Tag13HandoffReceipt, M4Tag13HandoffError> {
        export_m4_tag13_handoff(
            fixture.state.path(),
            fixture.output.path(),
            &fixture.expected,
        )
    }

    #[test]
    fn receipt_with_absent_fixed_tag13_state_fails_before_artifact_reads() {
        let state = private_dir();
        let output = private_dir();
        let lease = StateDirectoryLease::acquire(state.path()).expect("lease");
        assert_eq!(
            verify_m4_tag13_bridge_handoff(
                &lease,
                output.path().join(M4_TAG13_RECEIPT_FILE),
                output.path().join(M4_TAG13_TAKER_RUNTIME_FILE),
                &RunId::new("m4-tag13-handoff-test").expect("run"),
                hex32(PROGRAM),
            )
            .expect_err("receipt cannot introduce absent tag-13 state"),
            M4Tag13HandoffError::ReceiptPresenceMismatch
        );
    }

    #[tokio::test]
    async fn exact_state_exports_both_roles_and_bridge_revalidates_every_artifact() {
        let fixture = build_fixture(7, false).await;
        let receipt = export(&fixture).expect("export");
        let receipt_json = serde_json::to_value(&receipt).expect("receipt JSON");
        assert_eq!(receipt_json["schema"], "lez_v02_m4_tag13_handoff_v2");
        assert_eq!(receipt_json["escrow_program_id"], json!(hex32(PROGRAM)));
        assert!(
            receipt_json
                .get("authenticated_transfer_program_id")
                .is_none()
        );
        let lease = StateDirectoryLease::acquire(fixture.state.path()).expect("lease");
        let verified = verify_m4_tag13_bridge_handoff(
            &lease,
            fixture.output.path().join(M4_TAG13_RECEIPT_FILE),
            fixture.output.path().join(M4_TAG13_TAKER_RUNTIME_FILE),
            &fixture.run,
            hex32(PROGRAM),
        )
        .expect("bridge verification");
        assert_eq!(verified.runtime(), &fixture.runtime);
        assert_eq!(verified.terms(), fixture.terms);
        let maker: RuntimeDescriptor = serde_json::from_slice(
            &fs::read(fixture.output.path().join("maker-runtime.json")).expect("maker runtime"),
        )
        .expect("typed maker runtime");
        assert_eq!(maker.sidecar_role, Participant::Maker);
        assert_eq!(
            maker.signer_account_id,
            fixture.terms.to_input().claimant_account_id
        );
        assert_eq!(maker.escrow_program_id, hex32(PROGRAM));
        // A bridge configured for another escrow deployment refuses it.
        assert_eq!(
            verify_m4_tag13_bridge_handoff(
                &lease,
                fixture.output.path().join(M4_TAG13_RECEIPT_FILE),
                fixture.output.path().join(M4_TAG13_TAKER_RUNTIME_FILE),
                &fixture.run,
                h(0xE6),
            )
            .expect_err("another escrow program"),
            M4Tag13HandoffError::BindingMismatch
        );
    }

    #[tokio::test]
    async fn the_evidence_must_name_the_expected_escrow_program_checked_at_the_snapshot() {
        // The run expects another deployment of the escrow program.
        let mut fixture = build_fixture(7, false).await;
        fixture.expected = M4Tag13Expectation::new(fixture.run.clone(), h(31), h(32), h(0xE6));
        assert_eq!(
            export(&fixture).expect_err("another expected program"),
            M4Tag13HandoffError::BindingMismatch
        );

        // The finalized snapshot checked the header of another program account.
        let fixture = build_fixture(7, false).await;
        mutate_json(&fixture.state.path().join(EVIDENCE_FILE), |value| {
            value["finalized_nonce_snapshot"]["escrow_program_id"] = json!(h(0xE6));
        });
        assert_eq!(
            export(&fixture).expect_err("snapshot of another program"),
            M4Tag13HandoffError::BindingMismatch
        );

        // Evidence of the snapshot schema before the program check.
        let fixture = build_fixture(7, false).await;
        mutate_json(&fixture.state.path().join(EVIDENCE_FILE), |value| {
            value["finalized_nonce_snapshot"]
                .as_object_mut()
                .expect("snapshot")
                .remove("escrow_program_id");
            value["schema"] = json!("lez_v02_m4_xmr_stage_a_tag13_poc_v2");
        });
        assert!(export(&fixture).is_err());
    }

    #[tokio::test]
    async fn committed_values_planned_in_another_zone_fail_closed() {
        // The reservation and every other binding are consistent; only the
        // claim, refund and punishment values were planned for another chain.
        let fixture = build_fixture_in(7, false, genesis_zone(&[40; 32], &[43; 32])).await;
        assert_eq!(
            export(&fixture).expect_err("another zone"),
            M4Tag13HandoffError::BindingMismatch
        );
        // The punishment must be planned at the snapshot's Maker nonce.
        let fixture = build_fixture(7, false).await;
        mutate_json(&fixture.state.path().join(EVIDENCE_FILE), |value| {
            value["finalized_nonce_snapshot"]["maker_owner"]["nonce"] = json!(4);
        });
        assert_eq!(
            export(&fixture).expect_err("another Maker nonce"),
            M4Tag13HandoffError::BindingMismatch
        );
    }

    #[tokio::test]
    async fn a_reverted_initialization_or_funding_is_not_finalized_tag13_state() {
        for effect in ["initialization", "funding"] {
            let fixture = build_fixture(7, false).await;
            mutate_json(&fixture.state.path().join(EVIDENCE_FILE), |value| {
                value[effect]["submission_outcome"] = json!({"reverted": {"block_id": 20}});
            });
            assert!(export(&fixture).is_err(), "{effect}");
        }
    }

    #[tokio::test]
    async fn signed_wrong_nonce_and_signed_wrong_message_fail_the_shared_planner_predicate() {
        for fixture in [build_fixture(8, false).await, build_fixture(7, true).await] {
            assert_eq!(
                export(&fixture).expect_err("invalid signed reservation"),
                M4Tag13HandoffError::InvalidReservation
            );
        }
    }

    #[tokio::test]
    async fn evidence_reservation_role_and_signer_mutations_fail_closed() {
        let fixture = build_fixture(7, false).await;
        mutate_json(&fixture.state.path().join(EVIDENCE_FILE), |value| {
            value["role"] = json!("maker");
        });
        assert!(export(&fixture).is_err());

        let fixture = build_fixture(7, false).await;
        mutate_json(&fixture.state.path().join(EVIDENCE_FILE), |value| {
            value["runtime"]["signer_account_id"] = json!(h(99));
        });
        assert!(export(&fixture).is_err());

        let fixture = build_fixture(7, false).await;
        mutate_json(&fixture.state.path().join(EVIDENCE_FILE), |value| {
            value["runtime"]["compatibility"] = json!("lee_v0_2_0");
        });
        assert!(export(&fixture).is_err());

        let fixture = build_fixture(7, false).await;
        write_private(
            &fixture
                .state
                .path()
                .join("xmr-native-escrow-reservation.v3.json"),
            b"{",
        );
        assert!(export(&fixture).is_err());
    }

    #[tokio::test]
    async fn concurrent_lease_and_unsafe_or_aliased_output_are_rejected() {
        let fixture = build_fixture(7, false).await;
        let lease = StateDirectoryLease::acquire(fixture.state.path()).expect("first lease");
        assert_eq!(
            export(&fixture).expect_err("concurrent export"),
            M4Tag13HandoffError::StateInUse
        );
        drop(lease);
        assert_eq!(
            export_m4_tag13_handoff(
                fixture.state.path(),
                fixture.state.path(),
                &fixture.expected,
            )
            .expect_err("aliased output"),
            M4Tag13HandoffError::UnsafeState
        );
        let descendant = fixture.state.path().join("nested-output");
        fs::create_dir(&descendant).expect("nested output directory");
        fs::set_permissions(&descendant, fs::Permissions::from_mode(0o700))
            .expect("owner-only nested output");
        assert_eq!(
            export_m4_tag13_handoff(fixture.state.path(), &descendant, &fixture.expected,)
                .expect_err("descendant output must be rejected"),
            M4Tag13HandoffError::UnsafeState
        );

        let fixture = build_fixture(7, false).await;
        let ancestor = private_dir();
        let nested_state = ancestor.path().join("nested-state");
        fs::create_dir(&nested_state).expect("nested state directory");
        fs::set_permissions(&nested_state, fs::Permissions::from_mode(0o700))
            .expect("owner-only nested state");
        for filename in [EVIDENCE_FILE, "xmr-native-escrow-reservation.v3.json"] {
            write_private(
                &nested_state.join(filename),
                &fs::read(fixture.state.path().join(filename)).expect("source state file"),
            );
        }
        assert_eq!(
            export_m4_tag13_handoff(&nested_state, ancestor.path(), &fixture.expected,)
                .expect_err("ancestor output must be rejected"),
            M4Tag13HandoffError::UnsafeState
        );

        let fixture = build_fixture(7, false).await;
        let parent = private_dir();
        let alias = parent.path().join("alias");
        symlink(fixture.output.path(), &alias).expect("output symlink");
        assert!(export_m4_tag13_handoff(fixture.state.path(), &alias, &fixture.expected).is_err());
    }

    #[tokio::test]
    async fn output_collision_or_partial_state_creates_no_new_artifacts() {
        for name in ["occupied", ".tag13-handoff-receipt.json.partial.1"] {
            let fixture = build_fixture(7, false).await;
            write_private(&fixture.output.path().join(name), b"occupied");
            assert_eq!(
                export(&fixture).expect_err("nonempty output"),
                M4Tag13HandoffError::OutputCollision
            );
            assert!(!fixture.output.path().join(M4_TAG13_RECEIPT_FILE).exists());
            assert!(
                !fixture
                    .output
                    .path()
                    .join(M4_TAG13_TAKER_RUNTIME_FILE)
                    .exists()
            );
        }
    }

    #[tokio::test]
    async fn receipt_artifact_and_post_export_state_mutations_are_detected() {
        let verify = |fixture: &Fixture, runtime_path: &Path| {
            let lease = StateDirectoryLease::acquire(fixture.state.path()).expect("lease");
            verify_m4_tag13_bridge_handoff(
                &lease,
                fixture.output.path().join(M4_TAG13_RECEIPT_FILE),
                runtime_path,
                &fixture.run,
                hex32(PROGRAM),
            )
        };

        let fixture = build_fixture(7, false).await;
        export(&fixture).expect("export");
        mutate_json(
            &fixture.output.path().join(M4_TAG13_RECEIPT_FILE),
            |value| value["state_inode"] = json!(1),
        );
        let runtime_path = fixture.output.path().join(M4_TAG13_TAKER_RUNTIME_FILE);
        assert!(verify(&fixture, &runtime_path).is_err());

        let fixture = build_fixture(7, false).await;
        export(&fixture).expect("export");
        mutate_json(&fixture.output.path().join(M4_TAG13_TERMS_FILE), |value| {
            value["amount"] = json!("76");
        });
        let runtime_path = fixture.output.path().join(M4_TAG13_TAKER_RUNTIME_FILE);
        assert!(
            verify(&fixture, &runtime_path).is_err(),
            "otherwise-valid cross-swap terms must not satisfy the receipt"
        );

        let fixture = build_fixture(7, false).await;
        export(&fixture).expect("export");
        let runtime_path = fixture.output.path().join(M4_TAG13_TAKER_RUNTIME_FILE);
        let mut runtime = fs::read(&runtime_path).expect("runtime");
        runtime.push(b' ');
        write_private(&runtime_path, &runtime);
        assert!(verify(&fixture, &runtime_path).is_err());

        let fixture = build_fixture(7, false).await;
        export(&fixture).expect("export");
        mutate_json(&fixture.state.path().join(EVIDENCE_FILE), |value| {
            value["maker_xmr_funding_cutoff_ms"] = json!(9_500);
        });
        let runtime_path = fixture.output.path().join(M4_TAG13_TAKER_RUNTIME_FILE);
        assert!(verify(&fixture, &runtime_path).is_err());
    }
}
