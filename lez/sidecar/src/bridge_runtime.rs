//! The bridge runtime: one role's planner, its sequencer and its indexer,
//! composed behind the bridge protocol's methods.
//!
//! # Receipts
//!
//! A LEZ v0.4.1 transaction whose action fails is included: its receipt
//! reports failure, its fee is charged and its signer's nonce is consumed.
//! Every path that looks a transaction up therefore classifies it three ways
//! ([`TransactionInclusion`]): not found, included and applied, included and
//! reverted. A reverted transaction is terminal for its bytes: a submission
//! of them answers [`SubmissionOutcome::Reverted`] and never sends them, an
//! observation reports `Reverted`, never `Found`. A role-signed step may be
//! planned again at the live nonce; an aggregate-signed one cannot (its
//! account's only nonce is 0).
//!
//! "Live nonce above the planned nonce" alone does not prove that another
//! transaction took the nonce: the planned transaction consumes it itself
//! when it is included, applied or reverted. The planned transaction is
//! looked up by hash first, and only a miss with an advanced nonce (read
//! before the lookup) is a supersession.
//!
//! # Trust in the chain
//!
//! Every planning path and the server's start first check the sequencer:
//! healthy, the descriptor's channel, the zone of the descriptor's channel
//! and genesis block (what this sidecar signs would not verify in another
//! zone), and the escrow program deployed under the descriptor's program id
//! with the pinned image id and an immutable header
//! ([`OfficialNodeRpc::verify_pinned_escrow_program`]). An aggregate-signed
//! transaction is sent only after the finalized escrow state allows it
//! ([`aggregate_submission_is_safe`]).

use std::{
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use lee::{Account, AccountId, Actor, PublicTransaction};
use lez_bridge_protocol::{
    AccountIds, ChainClock, ChainPosition, ChainTip, ClassifyFinalizedWitnessedClaimResult,
    ClassifyFinalizedWitnessedFundingResult, ClassifyFinalizedWitnessedInitializationRequest,
    ClassifyFinalizedWitnessedInitializationResult, CompleteWitnessedClaimRequest,
    CompleteWitnessedClaimResult, CurrentProfileClockAccountSnapshot, DiscoveryWindow,
    EscrowMetadataFacts, EscrowObservationTarget, EscrowState as StateFacts,
    FinalizedWitnessedInitializationScanOutcome, FundingFoundFacts, FundingObservation, Hex32,
    InitializationFoundFacts, InitializationObservation, NativeClaimInstructionFacts,
    NativeCustodyFacts, NativeFundInstructionFacts, NativeInitializeInstructionFacts,
    ObserveCurrentClockRequest, ObserveCurrentClockResult, ObserveEscrowRequest,
    ObserveEscrowResult, ObserveFinalizedClockRequest, ObserveFinalizedClockResult,
    ObserveFinalizedWitnessedClaimRequest, ObserveFinalizedWitnessedClaimResult,
    ObserveFinalizedWitnessedFundingRequest, ObserveFinalizedWitnessedFundingResult,
    ObserveRevealingClaimRequest, ObserveRevealingClaimResult, ObserveWitnessedEscrowRequest,
    ObserveWitnessedEscrowResult, ObservedTransactionFacts, PrepareCurrentProfileClockRequest,
    PrepareCurrentProfileClockResult, PrepareWitnessedClaimRequest, PrepareWitnessedClaimResult,
    PreparedTransaction, RevealingClaimFoundFacts, RevealingClaimObservation,
    RevealingClaimObservationTarget, RevealingPreimage, RuntimeDescriptor, SubmissionOutcome,
    SubmitTransactionRequest, SubmitTransactionResult, VerifyCurrentProfileClockRequest,
    VerifyCurrentProfileClockResult, WitnessedEscrowMetadataFacts, WitnessedFundingFoundFacts,
    WitnessedFundingObservation, WitnessedInitializationFoundFacts,
    WitnessedInitializationObservation, WitnessedNativeInitializeInstructionFacts,
};
use lez_escrow::{
    ClaimAuthority, ESCROW_STATE_VERSION, EscrowState, EscrowStatus, Message as EscrowMessage,
    WITNESSED_FEE_BUDGET, witnessed_account_id,
};
use sha2::{Digest as _, Sha256};

use crate::{
    FinalizedIndexerApi, FinalizedWitnessedClaimObserver, FinalizedWitnessedFundingObserver,
    FinalizedWitnessedInitializationObserver, FinalizedWitnessedRefundObserver, HealthProbe as _,
    NativeEscrowPlanner, NativePrepareError, NonceSource as _, ObservationError,
    OfficialNativeEscrowFacts, OfficialNodeRpc, RuntimeBoundaryError, decode_prepared_for_signer,
    descriptor_zone,
    finalized_asset_observation::FinalizedAssetObserver,
    finalized_claim_observation::{HistoricalAccount, read_escrow_at_block, read_finalized_block},
    finalized_xmr_observation::{FinalizedNativeXmrEffectObserver, xmr_metadata_state},
    native_prepare::OwnedSubmission,
    prepared_from_transaction, read_genesis_bound_finalized_clock,
    runtime::decode_official_public_transaction,
    sequencer_client::{SequencerBlock, TransactionInclusion},
    transactions::{
        AggregateSubmissionFacts, AggregateSubmissionRefusal, EscrowAddress,
        aggregate_submission_is_safe, depositor_funding_requirement, escrow_message_of,
    },
};

/// The first block of a LEZ v0.4.1 chain.
const GENESIS_BLOCK_ID: u64 = lee::GENESIS_BLOCK_ID;

/// Fail-closed failures at the bridge observation and submission boundary.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum BridgeRuntimeError {
    /// The planner rejected role, runtime, terms, key, nonce, or exact bytes,
    /// or the chain is not the descriptor's (channel, zone, escrow program).
    #[error("the LEZ v0.4.1 planner rejected the bridge operation")]
    Planner,
    /// A required sequencer or indexer fact was unavailable.
    #[error("a LEZ v0.4.1 sequencer or indexer fact is unavailable")]
    Unavailable,
    /// The tip moved while a multi-RPC observation was assembled.
    #[error("the LEZ v0.4.1 tip moved during observation")]
    MovingTip,
    /// Block, transaction, receipt, or account facts were invalid.
    #[error("the LEZ v0.4.1 node returned invalid observation facts")]
    InvalidObservation,
    /// More than one included transaction matched a terms-based slot.
    #[error("the LEZ v0.4.1 terms discovery was ambiguous")]
    AmbiguousDiscovery,
    /// One included terms match conflicted with the expected signed transcript.
    #[error("the LEZ v0.4.1 terms discovery conflicted with the signed transcript")]
    ConflictingDiscovery,
    /// A found-only observation found its transaction included and reverted:
    /// terminal for those bytes.
    #[error("the observed transaction is included and reverted")]
    Reverted,
    /// Submission could have reached the sequencer but no acknowledgement is known.
    #[error("the LEZ v0.4.1 transaction submission outcome is unknown")]
    UnknownSubmissionOutcome,
    /// The depositor's native balance cannot cover the escrow amount and the
    /// fees of the initialization and the funding.
    #[error("LEZ depositor balance is below the native escrow amount and fees")]
    DepositorBalanceInsufficient,
    /// The native escrow pair was re-planned the maximum number of times.
    #[error("the native escrow pair was re-planned the maximum number of times")]
    ReplanExhausted,
    /// A native escrow initialization whose escrow account already carries
    /// an escrow state while no initialization of its lineage is included:
    /// it could only revert, so it is not sent.
    #[error("the native escrow account already exists, initialized by another transaction")]
    EscrowAlreadyInitialized,
    /// The kept initialization is not applied (step `Fund`) or the superseded
    /// initialization is already applied (step `Initialize`).
    #[error("native escrow initialization inclusion does not match the superseded step")]
    SupersessionInclusionMismatch,
    /// An aggregate-signed transaction was not sent: the finalized escrow
    /// state does not allow it now ([`aggregate_submission_is_safe`]). A
    /// revert would burn the aggregate account's only nonce.
    #[error("the aggregate-signed transaction is not safe to submit: {0}")]
    AggregateSubmissionRefused(AggregateSubmissionRefusal),
}

impl From<NativePrepareError> for BridgeRuntimeError {
    fn from(value: NativePrepareError) -> Self {
        match value {
            NativePrepareError::ReplanExhausted => Self::ReplanExhausted,
            NativePrepareError::NonceUnavailable => Self::Unavailable,
            // The planner's durable store could not be read or written (an
            // I/O failure: no descriptor, an interrupted read). Nothing was
            // decided about the bytes, so it is the class of a node that did
            // not answer: `unavailable`, which the request journal tries again
            // under the same request id (issue #187), not an invalid
            // transaction replayed for good. A store that holds something
            // else, a corrupt or a foreign entry stays a refusal.
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            NativePrepareError::DurableReservation(
                crate::durable_reservation::DurableReservationError::Filesystem,
            ) => Self::Unavailable,
            _ => Self::Planner,
        }
    }
}

impl From<RuntimeBoundaryError> for BridgeRuntimeError {
    fn from(value: RuntimeBoundaryError) -> Self {
        match value {
            RuntimeBoundaryError::InconsistentSnapshot => Self::MovingTip,
            RuntimeBoundaryError::NodeUnavailable => Self::Unavailable,
            RuntimeBoundaryError::WrongIncludedTransaction
            | RuntimeBoundaryError::WrongTransactionId
            | RuntimeBoundaryError::InvalidOfficialTransaction
            | RuntimeBoundaryError::InvalidAccountState => Self::InvalidObservation,
            RuntimeBoundaryError::TransactionRefused => Self::UnknownSubmissionOutcome,
            RuntimeBoundaryError::WrongCompatibility
            | RuntimeBoundaryError::WrongRole
            | RuntimeBoundaryError::WrongSigner
            | RuntimeBoundaryError::InvalidRuntimeIdentity
            | RuntimeBoundaryError::InvalidNodeEndpoint
            | RuntimeBoundaryError::WrongChannel
            | RuntimeBoundaryError::WrongZone
            | RuntimeBoundaryError::EscrowProgramAbsent
            | RuntimeBoundaryError::EscrowProgramNotAHeader
            | RuntimeBoundaryError::EscrowProgramImageMismatch
            | RuntimeBoundaryError::EscrowProgramMutable => Self::Planner,
        }
    }
}

impl From<ObservationError> for BridgeRuntimeError {
    fn from(value: ObservationError) -> Self {
        match value {
            ObservationError::Planner => Self::Planner,
            ObservationError::Unavailable => Self::Unavailable,
            ObservationError::MovingTip => Self::MovingTip,
            ObservationError::InvalidObservation => Self::InvalidObservation,
            ObservationError::AmbiguousDiscovery => Self::AmbiguousDiscovery,
            ObservationError::ConflictingDiscovery => Self::ConflictingDiscovery,
            ObservationError::Reverted => Self::Reverted,
        }
    }
}

/// One transaction a sequencer block includes, with its receipt's outcome.
#[derive(Clone, Debug)]
struct FoundTransaction {
    facts: ObservedTransactionFacts,
    ordered_account_ids: AccountIds,
}

impl FoundTransaction {
    const fn succeeded(&self) -> bool {
        self.facts.succeeded
    }

    fn reverted_facts(&self) -> lez_bridge_protocol::RevertedTransactionFacts {
        lez_bridge_protocol::RevertedTransactionFacts::new(
            self.facts.transaction_id,
            self.facts.position,
        )
    }
}

struct PairScan {
    tip: ChainTip,
    initialization: Option<FoundTransaction>,
    funding: Option<FoundTransaction>,
    fully_covered: bool,
}

struct ClaimScan {
    tip: ChainTip,
    claim: Option<(FoundTransaction, [u8; 32])>,
    fully_covered: bool,
}

/// What a discovery by terms reports found of the counterparty's escrow pair:
/// only what the indexer holds finalized. The scan reads the sequencer, which
/// serves a transaction as soon as it includes it, and a party that locks
/// second on that would lock on a first leg it has not seen final (R1). A
/// found transaction whose block the indexer has not finalized, or finalized
/// as another block, is withheld as pending, never absent; so is everything
/// when the indexer cannot be read. A depositor's exact observation of its
/// own pair is not filtered.
async fn withhold_unfinalized(indexer: &dyn FinalizedIndexerApi, scan: &mut PairScan) {
    if scan.initialization.is_none() && scan.funding.is_none() {
        return;
    }
    let finalized = indexer.last_finalized_block_id().await.ok().flatten();
    let mut withheld = false;
    for found in [&mut scan.initialization, &mut scan.funding] {
        let Some(position) = found.as_ref().map(|found| found.facts.position) else {
            continue;
        };
        let final_there = finalized.is_some_and(|finalized| position.height <= finalized)
            && read_finalized_block(indexer, position.height)
                .await
                .is_ok_and(|block| block.header.hash.0 == *position.block_hash.as_bytes());
        if !final_there {
            *found = None;
            withheld = true;
        }
    }
    if withheld {
        scan.fully_covered = false;
    }
}

/// One LEZ v0.4.1 planner, sequencer and indexer composed for the bridge server.
pub struct BridgeRuntime {
    runtime: RuntimeDescriptor,
    planner: Arc<NativeEscrowPlanner>,
    node: Arc<OfficialNodeRpc>,
    activated_xmr_terms: Option<lez_bridge_protocol::XmrNativeEscrowTermsV3>,
    finalized_asset_observer: FinalizedAssetObserver,
    finalized_xmr_observer: FinalizedNativeXmrEffectObserver,
    finalized_claim_observer: FinalizedWitnessedClaimObserver,
    finalized_funding_observer: FinalizedWitnessedFundingObserver,
    finalized_initialization_observer: FinalizedWitnessedInitializationObserver,
    finalized_refund_observer: FinalizedWitnessedRefundObserver,
    indexer: Arc<dyn FinalizedIndexerApi>,
    clock_driver_lock: tokio::sync::Mutex<()>,
}

impl std::fmt::Debug for BridgeRuntime {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("BridgeRuntime")
            .field("runtime", &self.runtime)
            .finish_non_exhaustive()
    }
}

impl BridgeRuntime {
    /// Binds the immutable runtime descriptor to its planner, sequencer and indexer.
    #[must_use]
    pub fn new(
        runtime: RuntimeDescriptor,
        planner: Arc<NativeEscrowPlanner>,
        node: Arc<OfficialNodeRpc>,
        indexer: Arc<dyn FinalizedIndexerApi>,
    ) -> Self {
        let finalized_asset_observer =
            FinalizedAssetObserver::new(runtime.clone(), Arc::clone(&indexer));
        let finalized_xmr_observer =
            FinalizedNativeXmrEffectObserver::new(Arc::clone(&planner), Arc::clone(&indexer));
        let finalized_claim_observer =
            FinalizedWitnessedClaimObserver::new(runtime.clone(), Arc::clone(&indexer));
        let finalized_refund_observer = FinalizedWitnessedRefundObserver::new(
            runtime.clone(),
            Arc::clone(&planner),
            Arc::clone(&indexer),
        );
        let finalized_funding_observer =
            FinalizedWitnessedFundingObserver::new(runtime.clone(), Arc::clone(&indexer));
        let finalized_initialization_observer =
            FinalizedWitnessedInitializationObserver::new(runtime.clone(), Arc::clone(&indexer));
        Self {
            runtime,
            planner,
            node,
            activated_xmr_terms: None,
            finalized_asset_observer,
            finalized_xmr_observer,
            finalized_claim_observer,
            finalized_funding_observer,
            finalized_initialization_observer,
            finalized_refund_observer,
            indexer,
            clock_driver_lock: tokio::sync::Mutex::new(()),
        }
    }

    /// Binds exact immutable activated XMR terms during runtime construction.
    #[must_use]
    pub fn with_activated_xmr_terms(
        mut self,
        terms: lez_bridge_protocol::XmrNativeEscrowTermsV3,
    ) -> Self {
        self.activated_xmr_terms = Some(terms);
        self
    }

    /// Returns the immutable descriptor used by every request.
    pub const fn descriptor(&self) -> &RuntimeDescriptor {
        &self.runtime
    }

    /// The escrow program's account id named by the descriptor.
    fn escrow_program(&self) -> AccountId {
        AccountId::new(*self.runtime.escrow_program_id.as_bytes())
    }

    fn address(&self, swap_id: Hex32) -> EscrowAddress {
        EscrowAddress::new(self.escrow_program(), *swap_id.as_bytes())
    }

    /// The zone every signature of this runtime is bound to.
    fn zone(&self) -> [u8; 32] {
        descriptor_zone(&self.runtime)
    }

    /// Proves the sequencer is the descriptor's chain before anything is
    /// planned or trusted: healthy, the descriptor's channel, the zone of the
    /// descriptor's channel and genesis block, and the pinned, immutable
    /// escrow program under the descriptor's program id.
    ///
    /// # Errors
    ///
    /// `Unavailable` when the sequencer does not answer; `Planner` for a
    /// different channel or zone, or an escrow program that is absent, not
    /// the pinned image, or not immutable.
    pub async fn verify_health(&self) -> Result<(), BridgeRuntimeError> {
        let health = self.node.check_health().await?;
        if health.channel_id() != self.runtime.channel_id.as_bytes() {
            return Err(RuntimeBoundaryError::WrongChannel.into());
        }
        if *health.zone_id() != self.zone() {
            return Err(RuntimeBoundaryError::WrongZone.into());
        }
        self.node
            .verify_pinned_escrow_program(self.escrow_program())
            .await?;
        Ok(())
    }

    /// Observes one stable current consensus clock from the sequencer.
    ///
    /// This is deliberately independent of the finalized indexer clock.
    ///
    /// # Errors
    ///
    /// Rejects role/runtime identity drift, moving tips, zero block identities or timestamps, and
    /// unavailable or contradictory sequencer facts.
    pub async fn observe_current_clock(
        &self,
        request: &ObserveCurrentClockRequest,
    ) -> Result<ObserveCurrentClockResult, BridgeRuntimeError> {
        if request.runtime != self.runtime
            || request.context.sidecar_role != self.runtime.sidecar_role
        {
            return Err(BridgeRuntimeError::Planner);
        }
        let facts = self.node.stable_current_clock().await?;
        if facts.channel_id() != *self.runtime.channel_id.as_bytes()
            || facts.genesis_block_hash() != *self.runtime.genesis_block_hash.as_bytes()
            || facts.clock().block_hash.as_bytes() == &[0; 32]
            || facts.clock().timestamp_ms == 0
        {
            return Err(BridgeRuntimeError::InvalidObservation);
        }
        Ok(ObserveCurrentClockResult::new(
            request.context.clone(),
            self.runtime.clone(),
            facts.clock(),
        ))
    }

    /// Observes one stable genesis-bound finalized consensus clock.
    ///
    /// # Errors
    ///
    /// Rejects role/runtime identity drift, moving finalized facts, zero block
    /// identities or timestamps, and unavailable or contradictory indexer facts.
    pub async fn observe_finalized_clock(
        &self,
        request: &ObserveFinalizedClockRequest,
    ) -> Result<ObserveFinalizedClockResult, BridgeRuntimeError> {
        if request.runtime != self.runtime
            || request.context.sidecar_role != self.runtime.sidecar_role
        {
            return Err(BridgeRuntimeError::Planner);
        }
        let clock = read_genesis_bound_finalized_clock(
            self.indexer.as_ref(),
            self.runtime.genesis_block_hash,
        )
        .await?;
        Ok(ObserveFinalizedClockResult::new(
            request.context.clone(),
            self.runtime.clone(),
            clock,
        ))
    }

    /// Durably prepares one harmless local-profile clock transaction.
    ///
    /// # Errors
    ///
    /// Fails closed unless live funded escrow state exactly matches the
    /// launcher-sealed activated terms and run-owned local node identity.
    pub async fn prepare_current_profile_clock(
        &self,
        request: &PrepareCurrentProfileClockRequest,
    ) -> Result<PrepareCurrentProfileClockResult, BridgeRuntimeError> {
        let _guard = self.clock_driver_lock.lock().await;
        let terms = request.terms.to_input();
        request
            .terms
            .validate_runtime_binding(&request.context, &request.runtime)
            .map_err(|_| BridgeRuntimeError::Planner)?;
        if !self.node.is_local_profile()
            || request.runtime != self.runtime
            || request.context.sidecar_role != lez_bridge_protocol::Participant::Taker
            || self.activated_xmr_terms != Some(request.terms)
            || request.recipient_account_id != terms.claimant_account_id
            || request.exclusive_punish_at_ms != terms.punish_at_ms
        {
            return Err(BridgeRuntimeError::Planner);
        }
        self.verify_health().await?;
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| BridgeRuntimeError::Unavailable)?
            .as_millis();
        let cutoff_guard = u128::from(request.exclusive_punish_at_ms)
            .checked_sub(Duration::from_secs(30).as_millis())
            .ok_or(BridgeRuntimeError::Planner)?;
        if now_ms >= cutoff_guard {
            return Err(BridgeRuntimeError::Planner);
        }

        let sender = AccountId::new(*terms.depositor_account_id.as_bytes());
        let recipient = AccountId::new(*terms.claimant_account_id.as_bytes());
        let before = self
            .node
            .native_escrow_facts(self.address(terms.swap_id), sender, recipient)
            .await?;
        validate_clock_driver_identity(&self.runtime, &before)?;
        validate_funded_xmr_clock_state(&request.terms, &before)?;
        let clock_before = ChainClock::new(
            Hex32::from_bytes(before.tip_block_hash()),
            before.sequencer_tip(),
            before.tip_timestamp_ms(),
        );
        if clock_before.timestamp_ms >= request.exclusive_punish_at_ms {
            return Err(BridgeRuntimeError::Planner);
        }
        let sender_account = before.depositor_account().cloned().unwrap_or_default();
        let (nonce, stored_key) = self
            .node
            .account_signing_state(sender)
            .await
            .map_err(BridgeRuntimeError::from)?;
        if nonce != sender_account.nonce.0 {
            return Err(BridgeRuntimeError::MovingTip);
        }
        let escrow_hash = account_sha256(before.escrow_account())?;
        self.planner
            .prepare_current_profile_clock(
                request,
                nonce,
                stored_key,
                clock_before,
                account_snapshot(sender, before.depositor_account())?,
                account_snapshot(recipient, before.claimant_account())?,
                escrow_hash,
                escrow_hash,
            )
            .map_err(Into::into)
    }

    /// Verifies one canonical clock submission without resubmitting it.
    ///
    /// The sender pays the transfer and the fee its receipt reports; the
    /// recipient receives the transfer; the escrow state is unchanged (its
    /// custody may have been credited by anyone and is only required to
    /// still hold the amount).
    ///
    /// # Errors
    ///
    /// Fails closed on non-local routing, reservation or acknowledgement drift,
    /// a missing or reverted inclusion, or any balance, nonce, escrow, clock,
    /// or cutoff mismatch.
    #[allow(
        clippy::too_many_lines,
        reason = "one exact before/after verification keeps every safety invariant co-located"
    )]
    pub async fn verify_current_profile_clock(
        &self,
        request: &VerifyCurrentProfileClockRequest,
    ) -> Result<VerifyCurrentProfileClockResult, BridgeRuntimeError> {
        let _guard = self.clock_driver_lock.lock().await;
        let preparation = &request.preparation;
        let terms = preparation.terms.to_input();
        if !self.node.is_local_profile()
            || self.activated_xmr_terms != Some(preparation.terms)
            || request.runtime != self.runtime
            || request.context.run_id != preparation.context.run_id
            || request.context.sidecar_role != lez_bridge_protocol::Participant::Taker
            || preparation.runtime != self.runtime
            || preparation.recipient_account_id != terms.claimant_account_id
            || preparation.exclusive_punish_at_ms != terms.punish_at_ms
            || request.submission.context.run_id != request.context.run_id
            || request.submission.context.sidecar_role != lez_bridge_protocol::Participant::Taker
            || request.submission.context.request_id
                != preparation
                    .transaction
                    .transaction_id
                    .submission_request_id()
            || request.submission.transaction_id != preparation.transaction.transaction_id
            || !matches!(
                request.submission.outcome,
                SubmissionOutcome::Accepted | SubmissionOutcome::AlreadyKnown
            )
        {
            return Err(BridgeRuntimeError::Planner);
        }
        preparation
            .terms
            .validate_runtime_binding(&preparation.context, &preparation.runtime)
            .map_err(|_| BridgeRuntimeError::Planner)?;
        self.planner
            .validate_durable_current_profile_clock(preparation)?;
        let TransactionInclusion::Succeeded { receipt, .. } = self
            .node
            .wait_prepared_transaction_inclusion(&preparation.transaction)
            .await?
        else {
            return Err(BridgeRuntimeError::Reverted);
        };

        let sender = AccountId::new(*terms.depositor_account_id.as_bytes());
        let recipient = AccountId::new(*terms.claimant_account_id.as_bytes());
        let after = self
            .node
            .native_escrow_facts(self.address(terms.swap_id), sender, recipient)
            .await?;
        validate_clock_driver_identity(&self.runtime, &after)?;
        validate_funded_xmr_clock_state(&preparation.terms, &after)?;
        let clock_after = ChainClock::new(
            Hex32::from_bytes(after.tip_block_hash()),
            after.sequencer_tip(),
            after.tip_timestamp_ms(),
        );
        let expected_sender_balance = preparation
            .sender_before
            .balance
            .checked_sub(1)
            .and_then(|balance| balance.checked_sub(receipt.fee.paid()))
            .ok_or(BridgeRuntimeError::InvalidObservation)?;
        let expected_recipient_balance = preparation
            .recipient_before
            .balance
            .checked_add(1)
            .ok_or(BridgeRuntimeError::InvalidObservation)?;
        let expected_sender_nonce = preparation
            .sender_before
            .nonce
            .checked_add(1)
            .ok_or(BridgeRuntimeError::InvalidObservation)?;
        let sender_after = account_snapshot(sender, after.depositor_account())?;
        let recipient_after = account_snapshot(recipient, after.claimant_account())?;
        let escrow_hash_after = account_sha256(after.escrow_account())?;
        if sender_after.balance != expected_sender_balance
            || sender_after.nonce != expected_sender_nonce
            || recipient_after.balance != expected_recipient_balance
            || recipient_after.nonce != preparation.recipient_before.nonce
            || clock_after.height <= preparation.clock_before.height
            || clock_after.timestamp_ms >= preparation.exclusive_punish_at_ms
        {
            return Err(BridgeRuntimeError::InvalidObservation);
        }
        Ok(VerifyCurrentProfileClockResult {
            context: request.context.clone(),
            runtime: self.runtime.clone(),
            terms: preparation.terms,
            recipient_account_id: preparation.recipient_account_id,
            exclusive_punish_at_ms: preparation.exclusive_punish_at_ms,
            transaction_id: preparation.transaction.transaction_id,
            submission_request_id: request.submission.context.request_id.clone(),
            submission_outcome: request.submission.outcome,
            node_submission_attempts: u8::from(
                request.submission.outcome == SubmissionOutcome::Accepted,
            ),
            transfer_amount: 1,
            clock_before: preparation.clock_before,
            clock_after,
            sender_before: preparation.sender_before,
            sender_after,
            recipient_before: preparation.recipient_before,
            recipient_after,
            metadata_account_sha256_before: preparation.metadata_account_sha256_before,
            metadata_account_sha256_after: escrow_hash_after,
            custody_account_sha256_before: preparation.custody_account_sha256_before,
            custody_account_sha256_after: escrow_hash_after,
            escrow_accounts_byte_identical: escrow_hash_after
                == preparation.metadata_account_sha256_before,
            accounting_verified: true,
            local_only: true,
            retry_policy: "one_node_submission_attempt_no_retry_poll_only".to_owned(),
        })
    }

    /// Prepares one exact native initialization/funding pair.
    ///
    /// A depositor that cannot pay the amount and the two transactions'
    /// declared fees gets a named refusal here, before any plan is reserved:
    /// the escrow program would only revert the funding, after the
    /// initialization had been included and paid for.
    ///
    /// # Errors
    ///
    /// Preserves every exact planner validation and durable-reservation error.
    pub async fn prepare_native_escrow(
        &self,
        request: lez_bridge_protocol::PrepareNativeEscrowRequest,
    ) -> Result<lez_bridge_protocol::PrepareNativeEscrowResult, BridgeRuntimeError> {
        self.verify_health().await?;
        let balance = self
            .node
            .native_balance(AccountId::new(
                *request.terms.depositor_account_id().as_bytes(),
            ))
            .await?;
        let required = depositor_funding_requirement(request.terms.amount().as_u128(), 0)
            .ok_or(BridgeRuntimeError::Planner)?;
        if balance < required {
            return Err(BridgeRuntimeError::DepositorBalanceInsufficient);
        }
        self.planner.prepare(request).await.map_err(Into::into)
    }

    /// Restores the durable native pair at start without a node call: the
    /// depositor's balance after funding no longer covers the amount, so the
    /// check of [`Self::prepare_native_escrow`] does not apply to a pair
    /// that is already reserved.
    ///
    /// # Errors
    ///
    /// Preserves the planner's durable-state and drift failures.
    pub async fn restore_native_escrow(
        &self,
        request: lez_bridge_protocol::PrepareNativeEscrowRequest,
    ) -> Result<lez_bridge_protocol::PrepareNativeEscrowResult, BridgeRuntimeError> {
        self.planner.prepare(request).await.map_err(Into::into)
    }

    /// Re-plans the native escrow pair after [`SubmissionOutcome::Superseded`]
    /// or [`SubmissionOutcome::Reverted`].
    ///
    /// A request naming an already superseded pair with the same step is
    /// answered from the durable lineage without a node call (idempotent
    /// replay). A fresh supersession reads the signer's live nonce, then
    /// classifies both transactions of the current pair by hash, and the
    /// planner decides ([`crate::replan_allowed`]): the kept initialization
    /// must be applied (step `Fund`), the superseded one must not be (step
    /// `Initialize`).
    ///
    /// # Errors
    ///
    /// Preserves the planner's drift, bound and reservation failures; adds
    /// `SupersessionInclusionMismatch` and `Unavailable` for node facts.
    pub async fn supersede_native_escrow_prepare(
        &self,
        request: lez_bridge_protocol::SupersedeNativeEscrowPrepareRequest,
    ) -> Result<lez_bridge_protocol::SupersedeNativeEscrowPrepareResult, BridgeRuntimeError> {
        if let Some(replayed) = self.planner.replayed_supersession(&request).await? {
            return Ok(replayed);
        }
        self.verify_health().await?;
        let (initialization, funding) =
            self.planner.current_pair_for_supersession(&request).await?;
        let initialization = self
            .node
            .prepared_transaction_inclusion(&initialization)
            .await?;
        let funding = self.node.prepared_transaction_inclusion(&funding).await?;
        let initialization_applied =
            matches!(initialization, TransactionInclusion::Succeeded { .. });
        let keeps_initialization =
            matches!(request.step, lez_bridge_protocol::NativeEscrowStep::Fund);
        if initialization_applied != keeps_initialization {
            return Err(BridgeRuntimeError::SupersessionInclusionMismatch);
        }
        self.planner
            .supersede(request, initialization, funding)
            .await
            .map_err(Into::into)
    }

    /// Re-plans the owned revealing claim after [`SubmissionOutcome::Superseded`]
    /// or [`SubmissionOutcome::Reverted`] (FINDINGS 24). A request naming an
    /// already superseded claim is answered from the durable lineage without
    /// a node call; a fresh supersession classifies the named claim by hash
    /// (an applied claim is never re-planned), then the planner re-plans at
    /// the live nonce.
    ///
    /// # Errors
    ///
    /// Preserves the planner's drift, bound and reservation failures; adds
    /// `SupersessionInclusionMismatch` for an applied claim and `Unavailable`
    /// for node facts.
    pub async fn supersede_revealing_claim(
        &self,
        request: lez_bridge_protocol::SupersedeRevealingClaimRequest,
    ) -> Result<lez_bridge_protocol::SupersedeRevealingClaimResult, BridgeRuntimeError> {
        if let Some(replayed) = self.planner.replayed_claim_supersession(&request).await? {
            return Ok(replayed);
        }
        self.verify_health().await?;
        let current = self
            .planner
            .current_claim_for_supersession(&request)
            .await?;
        let inclusion = self.node.prepared_transaction_inclusion(&current).await?;
        if matches!(inclusion, TransactionInclusion::Succeeded { .. }) {
            return Err(BridgeRuntimeError::SupersessionInclusionMismatch);
        }
        self.planner
            .supersede_revealing_claim(request, inclusion)
            .await
            .map_err(Into::into)
    }

    /// Prepares one exact XMR-native initialization/funding pair without submission.
    ///
    /// # Errors
    ///
    /// Preserves every strict v3 request, nonce, signature, and
    /// durable-reservation validation failure from the isolated Taker planner.
    pub async fn prepare_native_xmr_escrow_v3(
        &self,
        request: &lez_bridge_protocol::PrepareNativeXmrEscrowV3Request,
    ) -> Result<lez_bridge_protocol::PrepareNativeXmrEscrowV3Result, BridgeRuntimeError> {
        self.verify_health().await?;
        self.planner
            .prepare_native_xmr_escrow_v3(request)
            .await
            .map_err(Into::into)
    }

    /// Restores the durable XMR-native pair at start (the same planner call
    /// as [`Self::prepare_native_xmr_escrow_v3`]; nothing is planned anew for
    /// a reserved pair).
    ///
    /// # Errors
    ///
    /// Preserves the planner's durable-state and drift failures.
    pub async fn restore_native_xmr_escrow_v3(
        &self,
        request: &lez_bridge_protocol::PrepareNativeXmrEscrowV3Request,
    ) -> Result<lez_bridge_protocol::PrepareNativeXmrEscrowV3Result, BridgeRuntimeError> {
        self.planner
            .prepare_native_xmr_escrow_v3(request)
            .await
            .map_err(Into::into)
    }

    /// Prepares one exact Taker claim-partial publication without submission.
    ///
    /// # Errors
    ///
    /// Preserves every strict v3 request, commitment, durable escrow,
    /// signature, canonical-byte, and reservation failure from the planner.
    pub async fn prepare_native_xmr_claim_authorization_v3(
        &self,
        request: &lez_bridge_protocol::PrepareNativeXmrClaimAuthorizationV3Request,
    ) -> Result<lez_bridge_protocol::PrepareNativeXmrClaimAuthorizationV3Result, BridgeRuntimeError>
    {
        self.verify_health().await?;
        self.planner
            .prepare_native_xmr_claim_authorization_v3(request)
            .await
            .map_err(Into::into)
    }

    /// Reserves one exact unsigned aggregate-signed XMR claim message.
    ///
    /// # Errors
    ///
    /// Preserves strict Maker role, runtime, terms, authority, nonce, and
    /// durable-reservation failures from the planner.
    pub async fn prepare_native_xmr_claim_v3(
        &self,
        request: &lez_bridge_protocol::PrepareNativeXmrClaimV3Request,
    ) -> Result<lez_bridge_protocol::PrepareNativeXmrClaimV3Result, BridgeRuntimeError> {
        // TEST-ONLY (feature `test-hooks`, the devnet's xmr-kill-maker kill
        // point "claim preparation held"): while `hold-claim-preparations`
        // holds a count, the Maker's claim preparation waits here, before
        // anything of it is durable, for the kill that comes for it.
        #[cfg(feature = "test-hooks")]
        if crate::test_hooks::take("hold-claim-preparations") {
            std::future::pending::<()>().await;
        }
        self.verify_health().await?;
        self.planner
            .prepare_native_xmr_claim_v3(request)
            .await
            .map_err(Into::into)
    }

    /// Completes one exact durable XMR claim reservation without submission.
    ///
    /// # Errors
    ///
    /// Preserves transcript, role/runtime/terms, aggregate signature, canonical
    /// transaction, and durable-completion failures from the planner.
    pub async fn complete_native_xmr_claim_v3(
        &self,
        request: &lez_bridge_protocol::CompleteNativeXmrClaimV3Request,
    ) -> Result<lez_bridge_protocol::CompleteNativeXmrClaimV3Result, BridgeRuntimeError> {
        self.verify_health().await?;
        self.planner
            .complete_native_xmr_claim_v3(request)
            .await
            .map_err(Into::into)
    }

    /// Restores an exact XMR claim preparation without generating missing state.
    ///
    /// # Errors
    ///
    /// Preserves missing, corrupt, conflicting, and noncanonical durable-state
    /// failures from the planner.
    pub async fn restore_native_xmr_claim_v3(
        &self,
        request: &lez_bridge_protocol::PrepareNativeXmrClaimV3Request,
        expected: &lez_bridge_protocol::PrepareNativeXmrClaimV3Result,
    ) -> Result<(), BridgeRuntimeError> {
        self.planner
            .restore_native_xmr_claim_v3(request, expected)
            .await
            .map_err(Into::into)
    }

    /// Restores an exact XMR claim completion without recreating missing state.
    ///
    /// # Errors
    ///
    /// Preserves missing preparation/completion, signature, canonical-byte, and
    /// conflicting durable-state failures from the planner.
    pub async fn restore_completed_native_xmr_claim_v3(
        &self,
        request: &lez_bridge_protocol::CompleteNativeXmrClaimV3Request,
        expected: &lez_bridge_protocol::CompleteNativeXmrClaimV3Result,
    ) -> Result<(), BridgeRuntimeError> {
        self.planner
            .restore_completed_native_xmr_claim_v3(request, expected)
            .await
            .map_err(Into::into)
    }

    /// Reserves one exact unsigned aggregate-signed XMR refund message.
    ///
    /// # Errors
    ///
    /// Preserves strict Taker role, runtime, terms, authority, nonce, and
    /// durable-reservation failures from the planner.
    pub async fn prepare_native_xmr_refund_v3(
        &self,
        request: &lez_bridge_protocol::PrepareNativeXmrRefundV3Request,
    ) -> Result<lez_bridge_protocol::PrepareNativeXmrRefundV3Result, BridgeRuntimeError> {
        self.verify_health().await?;
        self.planner
            .prepare_native_xmr_refund_v3(request)
            .await
            .map_err(Into::into)
    }

    /// Completes one exact durable XMR refund reservation without submission.
    ///
    /// # Errors
    ///
    /// Preserves transcript, role/runtime/terms, aggregate signature, canonical
    /// transaction, and durable-completion failures from the planner.
    pub async fn complete_native_xmr_refund_v3(
        &self,
        request: &lez_bridge_protocol::CompleteNativeXmrRefundV3Request,
    ) -> Result<lez_bridge_protocol::CompleteNativeXmrRefundV3Result, BridgeRuntimeError> {
        self.verify_health().await?;
        self.planner
            .complete_native_xmr_refund_v3(request)
            .await
            .map_err(Into::into)
    }

    /// Restores an exact XMR refund preparation without generating missing state.
    ///
    /// # Errors
    ///
    /// Preserves missing, corrupt, conflicting, and noncanonical durable-state
    /// failures from the planner.
    pub async fn restore_native_xmr_refund_v3(
        &self,
        request: &lez_bridge_protocol::PrepareNativeXmrRefundV3Request,
        expected: &lez_bridge_protocol::PrepareNativeXmrRefundV3Result,
    ) -> Result<(), BridgeRuntimeError> {
        self.planner
            .restore_native_xmr_refund_v3(request, expected)
            .await
            .map_err(Into::into)
    }

    /// Restores an exact XMR refund completion without recreating missing state.
    ///
    /// # Errors
    ///
    /// Preserves missing preparation/completion, signature, canonical-byte, and
    /// conflicting durable-state failures from the planner.
    pub async fn restore_completed_native_xmr_refund_v3(
        &self,
        request: &lez_bridge_protocol::CompleteNativeXmrRefundV3Request,
        expected: &lez_bridge_protocol::CompleteNativeXmrRefundV3Result,
    ) -> Result<(), BridgeRuntimeError> {
        self.planner
            .restore_completed_native_xmr_refund_v3(request, expected)
            .await
            .map_err(Into::into)
    }

    /// Prepares one exact signed XMR punishment without submission.
    ///
    /// The Maker's LEZ owner signs every pair's transactions at its live
    /// nonce, so another one may take the punishment's nonce first; the
    /// punishment can then never be included, and after the punish time
    /// nobody else can move the escrow. The current punishment is therefore
    /// classified: the signer's nonce is read first, then the punishment is
    /// looked up by hash. Applied, or not found while its nonce is still
    /// live: it is the answer. Not found with the nonce passed (another
    /// transaction took it), or included and reverted (sent before the
    /// punish time): the punishment is planned again at the live nonce.
    ///
    /// # Errors
    ///
    /// Preserves strict Maker role, runtime, terms, claimant, nonce, message
    /// hash, signature, re-plan bound and durable-reservation failures
    /// from the planner; `Unavailable` for node facts.
    pub async fn prepare_native_xmr_punish_v3(
        &self,
        request: &lez_bridge_protocol::PrepareNativeXmrPunishV3Request,
    ) -> Result<lez_bridge_protocol::PrepareNativeXmrPunishV3Result, BridgeRuntimeError> {
        self.verify_health().await?;
        let prepared = self.planner.prepare_native_xmr_punish_v3(request).await?;
        let Some((live_nonce, inclusion)) = self.replan_facts(&prepared.punish).await? else {
            return Ok(prepared);
        };
        self.planner
            .supersede_native_xmr_punish_v3(
                request,
                prepared.punish.transaction_id,
                live_nonce,
                inclusion,
            )
            .await
            .map_err(Into::into)
    }

    /// Restores the durable punishment lineage at startup without a node call.
    ///
    /// # Errors
    ///
    /// Preserves the planner's durable-state and drift failures.
    pub async fn restore_native_xmr_punish_v3(
        &self,
        request: &lez_bridge_protocol::PrepareNativeXmrPunishV3Request,
        expected: &lez_bridge_protocol::PrepareNativeXmrPunishV3Result,
    ) -> Result<(), BridgeRuntimeError> {
        self.planner
            .restore_native_xmr_punish_v3(request, expected)
            .await
            .map_err(Into::into)
    }

    /// The facts a role-signed step is planned again on, or `None` when the
    /// current transaction stays the answer.
    ///
    /// The live nonce is read before the lookup by hash: a transaction
    /// included in between is then seen as included, never as superseded.
    /// `Some` for a reverted transaction and for one not found whose nonce
    /// the account passed; `None` for an applied one and for one not found
    /// whose nonce is still live.
    async fn replan_facts(
        &self,
        current: &PreparedTransaction,
    ) -> Result<Option<(u128, TransactionInclusion)>, BridgeRuntimeError> {
        let live_nonce = self.planner.live_signer_nonce().await?;
        let inclusion = self.node.prepared_transaction_inclusion(current).await?;
        Ok(match inclusion {
            TransactionInclusion::Succeeded { .. } => None,
            TransactionInclusion::Reverted { .. } => Some((live_nonce, inclusion)),
            TransactionInclusion::NotFound => {
                let planned = planned_nonce(current, self.signer(), &self.zone())?;
                (live_nonce > planned).then_some((live_nonce, inclusion))
            }
        })
    }

    fn signer(&self) -> AccountId {
        AccountId::new(*self.runtime.signer_account_id.as_bytes())
    }

    /// Reads one XMR-native escrow's state at the sequencer tip, under one
    /// unchanged tip (read again, a bounded number of times, when it moved).
    /// The tip is not finalized: this is what the sequencer holds now, which
    /// a refund must not race. It performs no submission.
    ///
    /// # Errors
    ///
    /// `MovingTip` when the tip moved under every read, `Unavailable` for node
    /// facts, `InvalidObservation` for a state the terms do not bind.
    pub async fn observe_native_xmr_escrow_tip_v3(
        &self,
        request: &lez_bridge_protocol::ObserveNativeXmrEscrowTipV3Request,
    ) -> Result<lez_bridge_protocol::ObserveNativeXmrEscrowTipV3Result, BridgeRuntimeError> {
        let input = request.terms.to_input();
        let address = self.address(input.swap_id);
        if address.account() != AccountId::new(*input.metadata_account_id.as_bytes()) {
            return Err(BridgeRuntimeError::InvalidObservation);
        }
        for _ in 0..3 {
            let before = self.node.sequencer_tip().await?;
            let account = self.node.native_account(address.account()).await?;
            if self.node.sequencer_tip().await? != before {
                continue;
            }
            let state = match escrow_state_of(account.as_ref(), address)? {
                None => None,
                Some(state) => Some(xmr_metadata_state(&request.terms, &state)?),
            };
            return Ok(lez_bridge_protocol::ObserveNativeXmrEscrowTipV3Result::new(
                request.context.clone(),
                request.terms,
                before,
                state,
            ));
        }
        Err(BridgeRuntimeError::MovingTip)
    }

    /// Classifies one exact persisted XMR-native effect in stable finalized history.
    ///
    /// # Errors
    ///
    /// Fails closed on request, transaction, finality, history, state,
    /// custody, canonicality, or post-read pinning drift. This performs no submission.
    pub async fn classify_finalized_native_xmr_effect_v3(
        &self,
        request: &lez_bridge_protocol::ClassifyFinalizedNativeXmrEffectV3Request,
    ) -> Result<lez_bridge_protocol::ClassifyFinalizedNativeXmrEffectV3Result, BridgeRuntimeError>
    {
        Ok(self.finalized_xmr_observer.classify(request).await?)
    }

    /// Prepares one exact witnessed initialization/funding pair.
    ///
    /// # Errors
    ///
    /// Preserves every exact planner validation and durable-reservation error.
    pub async fn prepare_witnessed_escrow(
        &self,
        request: &lez_bridge_protocol::PrepareWitnessedEscrowRequest,
    ) -> Result<lez_bridge_protocol::PrepareWitnessedEscrowResult, BridgeRuntimeError> {
        self.verify_health().await?;
        self.planner
            .prepare_witnessed_escrow(request)
            .await
            .map_err(Into::into)
    }

    /// Prepares one exact v2 witnessed-asset escrow plan (native only): the
    /// witnessed pair of the v1 planner, wrapped in the v2 envelope.
    ///
    /// # Errors
    ///
    /// Preserves every planner, role, runtime, nonce, and durable-state error.
    pub async fn prepare_witnessed_asset_escrow_v2(
        &self,
        request: &lez_bridge_protocol::PrepareWitnessedAssetEscrowV2Request,
    ) -> Result<lez_bridge_protocol::PrepareWitnessedAssetEscrowV2Result, BridgeRuntimeError> {
        self.verify_health().await?;
        let native_request = lez_bridge_protocol::PrepareWitnessedEscrowRequest::new(
            request.context.clone(),
            request.runtime.clone(),
            request.terms.asset().native().clone(),
        );
        let native = self
            .planner
            .prepare_witnessed_escrow(&native_request)
            .await?;
        lez_bridge_protocol::PrepareWitnessedAssetEscrowV2Result::new(
            request.context.clone(),
            request.terms.clone(),
            vec![
                lez_bridge_protocol::WitnessedAssetPreparedEffectV2::new(
                    lez_bridge_protocol::WitnessedAssetPrepareStepV2::InitializeWitnessed,
                    native.initialization,
                ),
                lez_bridge_protocol::WitnessedAssetPreparedEffectV2::new(
                    lez_bridge_protocol::WitnessedAssetPrepareStepV2::Fund,
                    native.funding,
                ),
            ],
        )
        .map_err(|_| BridgeRuntimeError::InvalidObservation)
    }

    /// Prepares one exact native revealing claim.
    ///
    /// # Errors
    ///
    /// Preserves every exact planner validation and durable-reservation error.
    pub async fn prepare_revealing_claim(
        &self,
        request: &lez_bridge_protocol::PrepareRevealingClaimRequest,
    ) -> Result<lez_bridge_protocol::PrepareRevealingClaimResult, BridgeRuntimeError> {
        // TEST-ONLY (feature `test-hooks`, the devnet's zec-kill-maker-claim
        // kill point "claim preparation held"): while
        // `hold-claim-preparations` holds a count, the revealing claim's
        // preparation waits here, before anything of it is durable, for the
        // kill that comes for it.
        #[cfg(feature = "test-hooks")]
        if crate::test_hooks::take("hold-claim-preparations") {
            std::future::pending::<()>().await;
        }
        self.verify_health().await?;
        self.planner
            .prepare_revealing_claim(request)
            .await
            .map_err(Into::into)
    }

    /// Prepares one exact native refund without submitting it.
    ///
    /// On LEZ v0.4.1 the refund is signed by the depositor's account at its
    /// live nonce, which the account's other transactions also consume. The
    /// current refund is classified as the punishment is
    /// ([`Self::prepare_native_xmr_punish_v3`]): a refund not found whose
    /// nonce the account passed, or one included and reverted (sent before
    /// the refund time), is planned again at the live nonce.
    ///
    /// # Errors
    ///
    /// Preserves every exact planner validation and durable-reservation error.
    pub async fn prepare_native_refund(
        &self,
        request: &lez_bridge_protocol::PrepareNativeRefundRequest,
    ) -> Result<lez_bridge_protocol::PrepareNativeRefundResult, BridgeRuntimeError> {
        self.verify_health().await?;
        let prepared = self.planner.prepare_native_refund(request).await?;
        let Some((live_nonce, inclusion)) = self.replan_facts(&prepared.refund).await? else {
            return Ok(prepared);
        };
        self.planner
            .supersede_native_refund(
                request,
                prepared.refund.transaction_id,
                live_nonce,
                inclusion,
            )
            .await
            .map_err(Into::into)
    }

    /// Restores the durable refund at start without a node call. The request
    /// journal holds the last refund it answered; a re-plan reserved after
    /// that answer leaves a later member of the lineage current, which is
    /// accepted when it is signed at a later nonce for the same request.
    ///
    /// # Errors
    ///
    /// Preserves the planner's durable-state and drift failures;
    /// `InvalidObservation` for a current refund that is not a later re-plan
    /// of `expected`.
    pub async fn restore_native_refund(
        &self,
        request: &lez_bridge_protocol::PrepareNativeRefundRequest,
        expected: &lez_bridge_protocol::PrepareNativeRefundResult,
    ) -> Result<(), BridgeRuntimeError> {
        let current = self.planner.prepare_native_refund(request).await?;
        if &current == expected {
            return Ok(());
        }
        let zone = self.zone();
        if planned_nonce(&current.refund, self.signer(), &zone)?
            > planned_nonce(&expected.refund, self.signer(), &zone)?
        {
            Ok(())
        } else {
            Err(BridgeRuntimeError::InvalidObservation)
        }
    }

    /// Observes canonical witnessed native-refund state and finalized effects.
    ///
    /// # Errors
    ///
    /// Preserves finalized observer identity, finality, deadline, and canonical-fact errors.
    pub async fn observe_native_refund(
        &self,
        request: &lez_bridge_protocol::ObserveNativeRefundRequest,
    ) -> Result<lez_bridge_protocol::ObserveNativeRefundResult, BridgeRuntimeError> {
        Ok(self.finalized_refund_observer.observe(request).await?)
    }

    /// Reserves one exact unsigned witnessed-claim message.
    ///
    /// # Errors
    ///
    /// Returns the planner's typed validation, nonce, encoding, or durable-state error.
    pub async fn prepare_witnessed_claim(
        &self,
        request: &PrepareWitnessedClaimRequest,
    ) -> Result<PrepareWitnessedClaimResult, BridgeRuntimeError> {
        self.verify_health().await?;
        self.planner
            .prepare_witnessed_claim(request)
            .await
            .map_err(Into::into)
    }

    /// Completes one exact witnessed reservation without submitting it.
    ///
    /// # Errors
    ///
    /// Returns a typed error for transcript drift, invalid signatures, encoding,
    /// or durable-state conflicts.
    pub async fn complete_witnessed_claim(
        &self,
        request: &CompleteWitnessedClaimRequest,
    ) -> Result<CompleteWitnessedClaimResult, BridgeRuntimeError> {
        self.verify_health().await?;
        self.planner
            .complete_witnessed_claim(request)
            .await
            .map_err(Into::into)
    }

    /// Reserves one exact v2 witnessed-asset claim transcript (native only):
    /// the v1 witnessed claim, wrapped in the v2 envelope.
    ///
    /// # Errors
    ///
    /// Preserves every planner, role, runtime, nonce, and durable-state error.
    pub async fn prepare_witnessed_asset_claim_v2(
        &self,
        request: &lez_bridge_protocol::PrepareWitnessedAssetClaimV2Request,
    ) -> Result<lez_bridge_protocol::PrepareWitnessedAssetClaimV2Result, BridgeRuntimeError> {
        self.verify_health().await?;
        let native_request = PrepareWitnessedClaimRequest::new(
            request.context.clone(),
            request.runtime.clone(),
            request.terms.asset().native().clone(),
            request.funding_transaction_id,
        );
        let native = self
            .planner
            .prepare_witnessed_claim(&native_request)
            .await?;
        Ok(
            lez_bridge_protocol::PrepareWitnessedAssetClaimV2Result::new(
                request.context.clone(),
                request.terms.clone(),
                native.claim,
            ),
        )
    }

    /// Completes one exact v2 witnessed-asset claim (native only).
    ///
    /// # Errors
    ///
    /// Preserves transcript, aggregate-signature, canonical-byte, and durable errors.
    pub async fn complete_witnessed_asset_claim_v2(
        &self,
        request: &lez_bridge_protocol::CompleteWitnessedAssetClaimV2Request,
    ) -> Result<lez_bridge_protocol::CompleteWitnessedAssetClaimV2Result, BridgeRuntimeError> {
        self.verify_health().await?;
        let native_request = CompleteWitnessedClaimRequest::new(
            request.context.clone(),
            request.runtime.clone(),
            request.claim.clone(),
            request.aggregate_signature,
        );
        let native = self
            .planner
            .complete_witnessed_claim(&native_request)
            .await?;
        Ok(
            lez_bridge_protocol::CompleteWitnessedAssetClaimV2Result::new(
                request.context.clone(),
                request.terms.clone(),
                native.claim,
            ),
        )
    }

    /// Prepares one exact fixed-destination v2 witnessed-asset refund
    /// (native only): the native refund of the witnessed terms, in the slot
    /// the BTC actor's v1 witnessed refund shares, re-planned as
    /// [`Self::prepare_native_refund`] re-plans it.
    ///
    /// # Errors
    ///
    /// Preserves role, runtime, destination, canonical-byte, and durable errors.
    pub async fn prepare_witnessed_asset_refund_v2(
        &self,
        request: &lez_bridge_protocol::PrepareWitnessedAssetRefundV2Request,
    ) -> Result<lez_bridge_protocol::PrepareWitnessedAssetRefundV2Result, BridgeRuntimeError> {
        let native = self
            .prepare_native_refund(&Self::native_refund_request(request))
            .await?;
        Ok(
            lez_bridge_protocol::PrepareWitnessedAssetRefundV2Result::new(
                request.context.clone(),
                request.terms.clone(),
                native.refund,
            ),
        )
    }

    /// Restores the durable v2 refund at start without a node call, as
    /// [`Self::restore_native_refund`] restores the native one.
    ///
    /// # Errors
    ///
    /// As [`Self::restore_native_refund`].
    pub async fn restore_witnessed_asset_refund_v2(
        &self,
        request: &lez_bridge_protocol::PrepareWitnessedAssetRefundV2Request,
        expected: &lez_bridge_protocol::PrepareWitnessedAssetRefundV2Result,
    ) -> Result<(), BridgeRuntimeError> {
        let native_request = Self::native_refund_request(request);
        self.restore_native_refund(
            &native_request,
            &lez_bridge_protocol::PrepareNativeRefundResult::new(
                request.context.clone(),
                expected.refund.clone(),
            ),
        )
        .await
    }

    fn native_refund_request(
        request: &lez_bridge_protocol::PrepareWitnessedAssetRefundV2Request,
    ) -> lez_bridge_protocol::PrepareNativeRefundRequest {
        lez_bridge_protocol::PrepareNativeRefundRequest::new_witnessed(
            request.context.clone(),
            request.runtime.clone(),
            request.terms.asset().native().clone(),
        )
    }

    /// Observes one exact witnessed claim in a stable, fully finalized indexer window.
    ///
    /// # Errors
    ///
    /// Fails closed on role/runtime/message/terms drift, incomplete finality,
    /// missing or contradictory indexer facts, duplicate occurrence, a
    /// reverted claim, or tip movement.
    pub async fn observe_finalized_witnessed_claim(
        &self,
        request: &ObserveFinalizedWitnessedClaimRequest,
    ) -> Result<ObserveFinalizedWitnessedClaimResult, BridgeRuntimeError> {
        Ok(self.finalized_claim_observer.observe(request).await?)
    }

    /// Classifies exact witnessed-claim presence in a stable finalized window.
    ///
    /// # Errors
    ///
    /// Fails closed on role/runtime/message/terms drift, incomplete finality,
    /// missing or contradictory indexer facts, duplicate occurrence, or tip
    /// movement. Only a complete stable scan may return definitive absence.
    pub async fn classify_finalized_witnessed_claim(
        &self,
        request: &ObserveFinalizedWitnessedClaimRequest,
    ) -> Result<ClassifyFinalizedWitnessedClaimResult, BridgeRuntimeError> {
        Ok(self.finalized_claim_observer.classify(request).await?)
    }

    /// Classifies witnessed funding in a stable, fully finalized indexer window.
    ///
    /// # Errors
    ///
    /// Fails closed on role/runtime/terms drift, incomplete finality, missing or
    /// contradictory indexer facts, duplicate occurrence, invalid historical funded
    /// state, or tip movement. Only a complete stable scan returns absence.
    pub async fn classify_finalized_witnessed_funding(
        &self,
        request: &ObserveFinalizedWitnessedFundingRequest,
    ) -> Result<ClassifyFinalizedWitnessedFundingResult, BridgeRuntimeError> {
        Ok(self.finalized_funding_observer.classify(request).await?)
    }

    /// Classifies one owned exact witnessed initialization without inventing absence.
    ///
    /// Stable finalized ancestry is checked first; a finalized found or
    /// reverted initialization is the answer. On a miss, the owned
    /// initialization and funding bytes are checked against the planner's,
    /// then the current sequencer state is read by their hashes. A lookup by
    /// hash cannot prove absence (a sent transaction may still be pending),
    /// so a miss stays `Uncertain`, as does an initialization the sequencer
    /// already includes and the indexer has not finalized.
    ///
    /// # Errors
    ///
    /// Fails closed on finalized instability, unavailable current state,
    /// unowned or substituted bytes, and every signer/message/account or
    /// current canonical conflict. No error is mapped to absence.
    pub async fn classify_finalized_witnessed_initialization(
        &self,
        request: &ClassifyFinalizedWitnessedInitializationRequest,
    ) -> Result<ClassifyFinalizedWitnessedInitializationResult, BridgeRuntimeError> {
        let finalized = self
            .finalized_initialization_observer
            .classify(request)
            .await?;
        if matches!(
            finalized.outcome,
            FinalizedWitnessedInitializationScanOutcome::Found { .. }
                | FinalizedWitnessedInitializationScanOutcome::Reverted { .. }
        ) {
            return Ok(finalized);
        }
        let current_request = ObserveWitnessedEscrowRequest::new(
            request.context.clone(),
            request.runtime.clone(),
            request.terms.clone(),
            EscrowObservationTarget::Exact {
                initialization_transaction_id: request.initialization.transaction_id,
                funding_transaction_id: request.funding_transaction_id,
            },
        );
        let owned = self
            .planner
            .owned_witnessed_pair(
                &current_request,
                request.initialization.transaction_id,
                request.funding_transaction_id,
            )
            .await?;
        if owned.initialization != request.initialization
            || owned.funding.transaction_id != request.funding_transaction_id
        {
            return Err(BridgeRuntimeError::InvalidObservation);
        }
        let _current = self.observe_witnessed_escrow(&current_request).await?;
        Ok(ClassifyFinalizedWitnessedInitializationResult::uncertain(
            finalized.context,
            finalized.finalized_clock,
            finalized.scanned_window,
        ))
    }

    /// Conservatively classifies finalized v2 initialization evidence.
    ///
    /// # Errors
    ///
    /// Fails closed on invalid terms, unstable or unavailable history, malformed
    /// chain facts, conflicting matches, and every state or identity mismatch.
    pub async fn classify_finalized_witnessed_asset_initialization_v2(
        &self,
        request: &lez_bridge_protocol::ClassifyFinalizedWitnessedAssetInitializationV2Request,
    ) -> Result<
        lez_bridge_protocol::ClassifyFinalizedWitnessedAssetInitializationV2Result,
        BridgeRuntimeError,
    > {
        Ok(self
            .finalized_asset_observer
            .classify_initialization(request)
            .await?)
    }

    /// Conservatively classifies finalized v2 funding evidence.
    ///
    /// # Errors
    ///
    /// Fails closed on invalid terms, unstable or unavailable history, malformed
    /// chain facts, conflicting matches, and every state or identity mismatch.
    pub async fn classify_finalized_witnessed_asset_funding_v2(
        &self,
        request: &lez_bridge_protocol::ClassifyFinalizedWitnessedAssetFundingV2Request,
    ) -> Result<
        lez_bridge_protocol::ClassifyFinalizedWitnessedAssetFundingV2Result,
        BridgeRuntimeError,
    > {
        Ok(self
            .finalized_asset_observer
            .classify_funding(request)
            .await?)
    }

    /// Conservatively classifies finalized v2 witnessed-claim evidence.
    ///
    /// # Errors
    ///
    /// Fails closed on invalid terms, unstable or unavailable history, malformed
    /// chain facts, conflicting matches, and every state or identity mismatch.
    pub async fn classify_finalized_witnessed_asset_claim_v2(
        &self,
        request: &lez_bridge_protocol::ClassifyFinalizedWitnessedAssetClaimV2Request,
    ) -> Result<lez_bridge_protocol::ClassifyFinalizedWitnessedAssetClaimV2Result, BridgeRuntimeError>
    {
        Ok(self
            .finalized_asset_observer
            .classify_claim(request)
            .await?)
    }

    /// Observes both exact finalized effects of one v2 escrow plan.
    ///
    /// # Errors
    ///
    /// Requires both prepared effects to be found applied, the funding's
    /// finalized clock extending the initialization's; a reverted effect is
    /// `Reverted`, a missing one `Unavailable`, and conflicting evidence fails
    /// closed.
    pub async fn observe_witnessed_asset_escrow_v2(
        &self,
        request: &lez_bridge_protocol::ObserveWitnessedAssetEscrowV2Request,
    ) -> Result<lez_bridge_protocol::ObserveWitnessedAssetEscrowV2Result, BridgeRuntimeError> {
        let _ = lez_bridge_protocol::PrepareWitnessedAssetEscrowV2Result::new(
            request.context.clone(),
            request.terms.clone(),
            request.prepared_effects.clone(),
        )
        .map_err(|_| BridgeRuntimeError::InvalidObservation)?;
        let initialization_request =
            lez_bridge_protocol::ClassifyFinalizedWitnessedAssetInitializationV2Request::new(
                request.context.clone(),
                request.runtime.clone(),
                request.terms.clone(),
                request.prepared_effects[0].transaction.clone(),
                request.window,
            );
        let initialization = self
            .finalized_asset_observer
            .classify_initialization(&initialization_request)
            .await?;
        let (finalized_clock, initialization) = found_asset_effect(initialization.outcome)?;
        let funding_request =
            lez_bridge_protocol::ClassifyFinalizedWitnessedAssetFundingV2Request::new(
                request.context.clone(),
                request.runtime.clone(),
                request.terms.clone(),
                request.prepared_effects[1].transaction.clone(),
                request.window,
            );
        let funding = self
            .finalized_asset_observer
            .classify_funding(&funding_request)
            .await?;
        let (funding_clock, funding) = found_asset_effect(funding.outcome)?;
        self.confirm_extends(
            ChainTip::new(finalized_clock.block_hash, finalized_clock.height),
            ChainTip::new(funding_clock.block_hash, funding_clock.height),
        )
        .await?;
        let effects = vec![
            lez_bridge_protocol::WitnessedAssetObservedPrepareEffectV2::new(
                lez_bridge_protocol::WitnessedAssetPrepareStepV2::InitializeWitnessed,
                initialization.transaction.clone(),
                initialization.instruction.program_id,
                initialization.instruction.ordered_account_ids.clone(),
            ),
            lez_bridge_protocol::WitnessedAssetObservedPrepareEffectV2::new(
                lez_bridge_protocol::WitnessedAssetPrepareStepV2::Fund,
                funding.transaction.clone(),
                funding.instruction.program_id,
                funding.instruction.ordered_account_ids.clone(),
            ),
        ];
        let tip = ChainTip::new(finalized_clock.block_hash, finalized_clock.height);
        lez_bridge_protocol::ObserveWitnessedAssetEscrowV2Result::new(
            request.context.clone(),
            request.terms.clone(),
            tip,
            effects,
            funding.metadata.clone(),
            funding.custody.clone(),
            tip,
        )
        .map_err(|_| BridgeRuntimeError::InvalidObservation)
    }

    /// Observes one exact or uniquely discovered finalized v2 witnessed claim.
    ///
    /// # Errors
    ///
    /// Missing, conflicting, transcript-drifted, or unavailable finalized
    /// evidence fails closed; a reverted claim is `Reverted`.
    pub async fn observe_finalized_witnessed_asset_claim_v2(
        &self,
        request: &lez_bridge_protocol::ObserveFinalizedWitnessedAssetClaimV2Request,
    ) -> Result<lez_bridge_protocol::ObserveFinalizedWitnessedAssetClaimV2Result, BridgeRuntimeError>
    {
        let classified_request =
            lez_bridge_protocol::ClassifyFinalizedWitnessedAssetClaimV2Request::discover_by_terms(
                request.context.clone(),
                request.runtime.clone(),
                request.terms.clone(),
                request.claim.clone(),
                request.window,
            );
        let classified = self
            .finalized_asset_observer
            .classify_claim(&classified_request)
            .await?;
        let (finalized_clock, facts) = found_asset_effect(classified.outcome)?;
        if let lez_bridge_protocol::FinalizedWitnessedClaimObservationTarget::Exact {
            claim_transaction_id,
        } = request.target
            && facts.transaction.transaction_id != claim_transaction_id
        {
            return Err(BridgeRuntimeError::ConflictingDiscovery);
        }
        lez_bridge_protocol::ObserveFinalizedWitnessedAssetClaimV2Result::new(
            request.context.clone(),
            request.terms.clone(),
            ChainTip::new(finalized_clock.block_hash, finalized_clock.height),
            facts,
        )
        .map_err(|_| BridgeRuntimeError::InvalidObservation)
    }

    /// Observes finalized v2 refund state and optional exact/discovered effect.
    ///
    /// # Errors
    ///
    /// Rejects role/runtime/terms drift and unavailable or contradictory finalized facts.
    pub async fn observe_witnessed_asset_refund_v2(
        &self,
        request: &lez_bridge_protocol::ObserveWitnessedAssetRefundV2Request,
    ) -> Result<lez_bridge_protocol::ObserveWitnessedAssetRefundV2Result, BridgeRuntimeError> {
        Ok(self
            .finalized_asset_observer
            .observe_refund(request)
            .await?)
    }

    /// Observes one witnessed funding effect in a stable, fully finalized indexer window.
    ///
    /// # Errors
    ///
    /// Fails closed on role/runtime/terms drift, incomplete finality, missing or
    /// contradictory indexer facts, duplicate occurrence, invalid historical funded
    /// state, a reverted funding, or tip movement.
    pub async fn observe_finalized_witnessed_funding(
        &self,
        request: &ObserveFinalizedWitnessedFundingRequest,
    ) -> Result<ObserveFinalizedWitnessedFundingResult, BridgeRuntimeError> {
        Ok(self.finalized_funding_observer.observe(request).await?)
    }

    /// Submits only the exact durable XMR claim authorization owned by the
    /// Taker planner.
    ///
    /// The exact transaction is looked up first: applied is `already_known`,
    /// reverted is `reverted` (never sent again); otherwise exactly one send
    /// is attempted. Admission does not prove finality.
    ///
    /// # Errors
    ///
    /// Rejects every generic, unowned, malformed, or drifted transaction and
    /// reports an ambiguous one-attempt node result as unknown.
    /// [`BridgeRuntimeError::Unavailable`] comes only from the lookups before
    /// the send: the request journal tries such a request again.
    pub async fn submit_native_xmr_claim_authorization_v3(
        &self,
        request: &lez_bridge_protocol::SubmitNativeXmrClaimAuthorizationV3Request,
    ) -> Result<lez_bridge_protocol::SubmitNativeXmrClaimAuthorizationV3Result, BridgeRuntimeError>
    {
        self.planner
            .validate_owned_xmr_claim_authorization_submission_v3(request)
            .await?;
        self.verify_health().await?;
        let outcome = match self
            .node
            .prepared_transaction_inclusion(&request.authorization)
            .await?
        {
            TransactionInclusion::Succeeded { .. } => SubmissionOutcome::AlreadyKnown,
            TransactionInclusion::Reverted { block_id, .. } => {
                SubmissionOutcome::Reverted { block_id }
            }
            TransactionInclusion::NotFound => {
                self.send(&request.authorization).await?;
                SubmissionOutcome::Accepted
            }
        };
        Ok(
            lez_bridge_protocol::SubmitNativeXmrClaimAuthorizationV3Result::new(
                request.context.clone(),
                request.terms,
                request.authorization.transaction_id,
                outcome,
            ),
        )
    }

    /// One send of exact bytes; any failure is an unknown outcome.
    async fn send(&self, prepared: &PreparedTransaction) -> Result<(), BridgeRuntimeError> {
        self.node
            .submit_prepared_transaction(prepared)
            .await
            .map_err(|_| BridgeRuntimeError::UnknownSubmissionOutcome)
    }

    /// Whether these exact bytes are one of the native escrow pair's
    /// transactions this sidecar planned (the original pair or a re-plan).
    pub async fn native_escrow_lineage_member(&self, prepared: &PreparedTransaction) -> bool {
        matches!(
            self.planner.native_escrow_planned_nonce(prepared).await,
            Ok(Some(_))
        )
    }

    /// Whether these exact bytes are one of the owned revealing claims this
    /// sidecar planned (the original claim or a re-plan).
    pub async fn revealing_claim_lineage_member(&self, prepared: &PreparedTransaction) -> bool {
        matches!(
            self.planner.revealing_claim_planned_nonce(prepared).await,
            Ok(Some(_))
        )
    }

    /// Whether these exact bytes are an owned XMR recovery the request journal
    /// decides again on every submission (the completed XMR refund and the
    /// current punishment).
    pub async fn xmr_recovery_submission(&self, prepared: &PreparedTransaction) -> bool {
        self.planner.xmr_recovery_submission(prepared).await
    }

    /// Whether these exact bytes are the Maker's completed XMR claim, which
    /// the request journal decides again on every submission as well.
    pub async fn xmr_claim_submission(&self, prepared: &PreparedTransaction) -> bool {
        self.planner.xmr_claim_submission(prepared).await
    }

    /// Whether an unknown outcome, or the in-flight marker of a submission
    /// whose sidecar stopped mid-send, that the request journal holds for
    /// these exact bytes is decided on the chain again (looked up, then sent
    /// once more) instead of replayed: every owned submission whose caller
    /// sends the same request id again, only after it observed the
    /// transaction absent and inside its own window. That is the XMR escrow
    /// pair, claim, refund and punishment, the native escrow pair and its
    /// re-plans, the revealing claim and its re-plans (also the Maker's
    /// follow-up claim), the BTC actor's completed witnessed claim and the
    /// native refund (the ZEC `lez_refund` and the BTC actor's witnessed
    /// refund alike). Identical bytes carry one transaction id and one nonce
    /// and are included at most once.
    pub async fn submission_unknown_decided_again(&self, prepared: &PreparedTransaction) -> bool {
        self.submission_success_decided_again(prepared).await
            || self.planner.xmr_escrow_submission(prepared).await
    }

    /// Whether a success the request journal holds for these exact bytes is
    /// decided on the chain again as well: those asked for again only once
    /// observed absent although accepted (a sequencer that admitted them and
    /// dropped them), and those whose nonce can be taken and re-planned. The
    /// native refund is one: replayed as accepted, a refund the sequencer
    /// dropped would hold the LEZ in its escrow for good. The BTC actor's
    /// completed witnessed claim is another: the actor asks for it again only
    /// when its own journal holds no acceptance and the claim is still
    /// absent (a reply lost on the way back, or a stop mid-call), and an
    /// acceptance replayed then would never reach the node. The XMR escrow
    /// pair is not: its supervisor submits it on every lock step until it is
    /// final without first finding it absent, so a decided-again acceptance
    /// would re-broadcast it in every send-to-inclusion gap, while one the
    /// sequencer dropped ends the swap cleanly at C with nothing locked.
    pub async fn submission_success_decided_again(&self, prepared: &PreparedTransaction) -> bool {
        self.xmr_recovery_submission(prepared).await
            || self.xmr_claim_submission(prepared).await
            || self.native_escrow_lineage_member(prepared).await
            || self.revealing_claim_lineage_member(prepared).await
            || self.planner.witnessed_claim_submission(prepared).await
            || self.planner.native_refund_submission(prepared).await
    }

    /// Submits only exact bytes owned by this actor's active durable planner.
    ///
    /// The exact transaction is looked up by hash first. Applied: answered
    /// `already_known`. Included and reverted: answered `reverted` with its
    /// block, and the bytes are never sent again. Not found: a role-signed
    /// lineage member whose nonce the account passed (the nonce read before
    /// the lookup) is answered `superseded` and not sent; an aggregate-signed
    /// transaction is sent only once the finalized escrow state allows it
    /// ([`aggregate_submission_is_safe`]); everything else is sent once.
    ///
    /// # Errors
    ///
    /// Rejects unowned bytes, malformed transactions, a sequencer that is not
    /// the descriptor's chain, node failure, an aggregate-signed transaction
    /// the finalized state does not allow, or an unknown one-attempt
    /// submission outcome. [`BridgeRuntimeError::Unavailable`] comes only
    /// from the reads before the send: the request journal tries such a
    /// request again.
    #[allow(
        clippy::too_many_lines,
        reason = "every submission class meets its checks on the one submission path"
    )]
    pub async fn submit_transaction(
        &self,
        request: &SubmitTransactionRequest,
    ) -> Result<SubmitTransactionResult, BridgeRuntimeError> {
        let ownership = self.planner.validate_submission_request(request).await?;
        #[cfg(feature = "test-hooks")]
        self.claim_test_hooks(&request.transaction).await?;
        self.verify_health().await?;
        let answer = |outcome| {
            Ok(SubmitTransactionResult::new(
                request.context.clone(),
                request.transaction.transaction_id,
                outcome,
            ))
        };
        if let OwnedSubmission::XmrFunding { initialization } = &ownership
            && !matches!(
                self.node
                    .prepared_transaction_inclusion(initialization)
                    .await?,
                TransactionInclusion::Succeeded { .. }
            )
        {
            return Err(BridgeRuntimeError::Planner);
        }
        // A role-signed lineage member: its planned nonce, and the live
        // nonce read before the lookup by hash.
        let planned = match self
            .planner
            .native_escrow_planned_nonce(&request.transaction)
            .await?
        {
            Some(planned) if matches!(ownership, OwnedSubmission::Legacy) => Some(planned),
            _ => {
                self.planner
                    .revealing_claim_planned_nonce(&request.transaction)
                    .await?
            }
        };
        let live_nonce = match planned {
            Some(_) => Some(self.planner.live_signer_nonce().await?),
            None => None,
        };
        match self
            .node
            .prepared_transaction_inclusion(&request.transaction)
            .await?
        {
            TransactionInclusion::Succeeded { .. } => {
                return answer(SubmissionOutcome::AlreadyKnown);
            }
            TransactionInclusion::Reverted { block_id, .. } => {
                return answer(SubmissionOutcome::Reverted { block_id });
            }
            TransactionInclusion::NotFound => {}
        }
        #[cfg(feature = "test-hooks")]
        if matches!(ownership, OwnedSubmission::XmrPunish)
            && crate::test_hooks::take("punish-nonce-thefts")
        {
            return self.steal_punish_nonce(request).await;
        }
        // A role-signed transaction not included whose nonce the account
        // passed can never be included: named instead of broadcast, so the
        // caller re-plans at the live nonce (D1, FINDINGS 24).
        if let (Some(planned_nonce), Some(live_nonce)) = (planned, live_nonce)
            && live_nonce > planned_nonce
        {
            return answer(SubmissionOutcome::Superseded {
                planned_nonce,
                live_nonce,
            });
        }
        // A native escrow initialization whose escrow account another
        // transaction already initialized could only revert, paying its fee
        // and consuming its nonce: named instead of broadcast, so the caller
        // can stop by name. Only when no initialization of this lineage is
        // applied: the account is then not this swap's own.
        if matches!(ownership, OwnedSubmission::Legacy)
            && let Some((swap_id, lineage)) = self
                .planner
                .native_escrow_initialization(&request.transaction)
                .await
            && self.escrow_initialized(swap_id).await?
        {
            let mut lineage_applied = false;
            for initialization in &lineage {
                lineage_applied |= matches!(
                    self.node
                        .prepared_transaction_inclusion(initialization)
                        .await?,
                    TransactionInclusion::Succeeded { .. }
                );
            }
            if !lineage_applied {
                return Err(BridgeRuntimeError::EscrowAlreadyInitialized);
            }
        }
        #[cfg(feature = "test-hooks")]
        if planned.is_some()
            && self
                .revealing_claim_lineage_member(&request.transaction)
                .await
            && crate::test_hooks::take("claim-nonce-thefts")
        {
            return self.steal_claim_nonce(request).await;
        }
        self.require_aggregate_submission_safe(&request.transaction)
            .await?;
        self.send(&request.transaction).await?;
        answer(SubmissionOutcome::Accepted)
    }

    /// Checks an aggregate-signed transaction (the witnessed claim, the XMR
    /// claim and refund) against the finalized escrow before it is sent: a
    /// revert would burn the aggregate account's only nonce and with it the
    /// presigned path. Any other transaction passes.
    ///
    /// The escrow state, its custody and the aggregate account's balance and
    /// nonce are read after the indexer's last finalized block; the window
    /// is checked against the newest block the sequencer holds.
    async fn require_aggregate_submission_safe(
        &self,
        prepared: &PreparedTransaction,
    ) -> Result<(), BridgeRuntimeError> {
        let transaction = decode_official_public_transaction(prepared.exact_bytes.as_slice())?;
        let Some(message) = escrow_message_of(&transaction, self.escrow_program()) else {
            return Ok(());
        };
        let (EscrowMessage::ClaimNativeWitnessed { swap_id }
        | EscrowMessage::ClaimNativeXmr { swap_id }
        | EscrowMessage::RefundNativeXmr { swap_id }) = message
        else {
            return Ok(());
        };
        let address = EscrowAddress::new(self.escrow_program(), swap_id);
        let mut signers = transaction.message().nonces.keys();
        let (Some(aggregate), None) = (signers.next(), signers.next()) else {
            return Err(BridgeRuntimeError::InvalidObservation);
        };
        let finalized = self
            .indexer
            .last_finalized_block_id()
            .await?
            .ok_or(BridgeRuntimeError::Unavailable)?;
        let escrow = read_escrow_at_block(self.indexer.as_ref(), address, finalized).await?;
        let aggregate_account = self
            .indexer
            .account_view_at_block(Actor::native_balance(*aggregate), finalized)
            .await?;
        let aggregate_balance = match &aggregate_account {
            HistoricalAccount::Absent => 0,
            HistoricalAccount::Present(account) => account
                .data
                .native_balance()
                .map_err(|_| BridgeRuntimeError::InvalidObservation)?,
        };
        let newest = self.node.tip_block().await?;
        let Some(state) = escrow.state.as_ref() else {
            return Err(BridgeRuntimeError::AggregateSubmissionRefused(
                AggregateSubmissionRefusal::WrongState,
            ));
        };
        aggregate_submission_is_safe(
            &message,
            &AggregateSubmissionFacts {
                state,
                custody_balance: escrow.balance,
                aggregate_balance,
                aggregate_nonce: aggregate_account.nonce(),
                newest_block_timestamp_ms: newest.header.timestamp,
            },
        )
        .map_err(BridgeRuntimeError::AggregateSubmissionRefused)
    }

    /// TEST-ONLY (feature `test-hooks`, the devnet's kill points "claim
    /// submission in flight" of zec-kill-maker-claim and "claim tool running"
    /// of xmr-kill-maker): while `hold-claim-submissions` holds a count, a
    /// revealing claim's submission or the Maker's XMR claim submission
    /// waits here for good, its in-flight marker journaled and nothing looked
    /// up or sent, for the kill that comes for it.
    #[cfg(feature = "test-hooks")]
    async fn hold_claim_submission(&self, prepared: &PreparedTransaction) {
        if (self.revealing_claim_lineage_member(prepared).await
            || self.planner.xmr_claim_submission(prepared).await)
            && crate::test_hooks::take("hold-claim-submissions")
        {
            std::future::pending::<()>().await;
        }
    }

    /// TEST-ONLY (feature `test-hooks`, the devnet's claim-send-fails
    /// scenario): while `fail-claim-submissions` holds a count, the BTC
    /// actor's completed witnessed claim is refused as unavailable before
    /// anything is looked up or sent, as a sequencer that does not answer the
    /// inclusion lookup refuses it.
    #[cfg(feature = "test-hooks")]
    async fn fail_witnessed_claim_submission(&self, prepared: &PreparedTransaction) -> bool {
        self.planner.witnessed_claim_submission(prepared).await
            && crate::test_hooks::take("fail-claim-submissions")
    }

    /// TEST-ONLY (feature `test-hooks`): the hooks a claim's submission meets
    /// before anything is looked up or sent, the hold first, then the refusal.
    #[cfg(feature = "test-hooks")]
    async fn claim_test_hooks(
        &self,
        prepared: &PreparedTransaction,
    ) -> Result<(), BridgeRuntimeError> {
        self.hold_claim_submission(prepared).await;
        if self.fail_witnessed_claim_submission(prepared).await {
            return Err(BridgeRuntimeError::Unavailable);
        }
        Ok(())
    }

    /// TEST-ONLY (feature `test-hooks`, the devnet's punish re-plan
    /// scenario): while `punish-nonce-thefts` holds a count, another
    /// transaction of the signer takes the punishment's nonce first and the
    /// punishment itself is not sent, as if the sequencer dropped it; the
    /// next drive re-plans it.
    #[cfg(feature = "test-hooks")]
    async fn steal_punish_nonce(
        &self,
        request: &SubmitTransactionRequest,
    ) -> Result<SubmitTransactionResult, BridgeRuntimeError> {
        let theft = self
            .planner
            .punish_nonce_theft(&request.transaction)
            .await?;
        self.send_theft(&theft).await?;
        Ok(SubmitTransactionResult::new(
            request.context.clone(),
            request.transaction.transaction_id,
            SubmissionOutcome::Accepted,
        ))
    }

    /// TEST-ONLY (feature `test-hooks`, the devnet's
    /// zec-maker-claim-collision scenario): while `claim-nonce-thefts` holds
    /// a count, another transaction of the signer takes the owned LEZ claim's
    /// nonce first and the claim itself is not sent, as when a competing
    /// transaction of the account is included ahead of it; the next
    /// submission is answered `Superseded` and the caller re-plans.
    #[cfg(feature = "test-hooks")]
    async fn steal_claim_nonce(
        &self,
        request: &SubmitTransactionRequest,
    ) -> Result<SubmitTransactionResult, BridgeRuntimeError> {
        let theft = self
            .planner
            .revealing_claim_nonce_theft(&request.transaction)
            .await?;
        self.send_theft(&theft).await?;
        Ok(SubmitTransactionResult::new(
            request.context.clone(),
            request.transaction.transaction_id,
            SubmissionOutcome::Accepted,
        ))
    }

    /// TEST-ONLY (feature `test-hooks`): sends a nonce thief and waits, a
    /// bounded time, for its inclusion.
    #[cfg(feature = "test-hooks")]
    async fn send_theft(&self, theft: &PreparedTransaction) -> Result<(), BridgeRuntimeError> {
        self.send(theft).await?;
        for _ in 0..60 {
            if !matches!(
                self.node.prepared_transaction_inclusion(theft).await?,
                TransactionInclusion::NotFound
            ) {
                break;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
        Ok(())
    }

    /// Whether the escrow account of `swap_id` already carries an escrow
    /// state: an initialization of it could then only revert. A native
    /// balance alone (anyone can credit the account) does not count.
    async fn escrow_initialized(&self, swap_id: Hex32) -> Result<bool, BridgeRuntimeError> {
        let address = self.address(swap_id);
        Ok(self
            .node
            .native_account(address.account())
            .await?
            .is_some_and(|account| !account.data.actor_state(address.program).is_empty()))
    }

    /// Looks one exact owned transaction up by hash on the sequencer: `None`
    /// when no block includes it; otherwise its facts at its position, with
    /// the receipt's outcome. The bytes must decode for `signer`.
    async fn find_exact(
        &self,
        prepared: &PreparedTransaction,
        signer: AccountId,
    ) -> Result<Option<FoundTransaction>, BridgeRuntimeError> {
        let block_id = match self.node.prepared_transaction_inclusion(prepared).await? {
            TransactionInclusion::NotFound => return Ok(None),
            TransactionInclusion::Succeeded { block_id, .. }
            | TransactionInclusion::Reverted { block_id, .. } => block_id,
        };
        let block = self.node.block_at(block_id).await?;
        let index = block
            .transactions
            .iter()
            .position(|transaction| transaction.hash().0 == *prepared.transaction_id.as_bytes())
            .ok_or(BridgeRuntimeError::InvalidObservation)?;
        let public = block.transactions[index]
            .as_public()
            .ok_or(BridgeRuntimeError::InvalidObservation)?;
        let found = self.found_transaction(public, &block, index, signer)?;
        if found.facts.transaction_id != prepared.transaction_id
            || found.facts.exact_bytes != prepared.exact_bytes
        {
            return Err(BridgeRuntimeError::InvalidObservation);
        }
        Ok(Some(found))
    }

    /// Observes an exact owned pair or discovers a counterparty pair by terms.
    ///
    /// The owned pair is looked up by hash: an applied transaction is found,
    /// a reverted one reported `Reverted`, a miss `UnknownOrPending` (a
    /// pending transaction is not absent). A discovery scans the window and
    /// reports only what the indexer holds finalized.
    ///
    /// # Errors
    ///
    /// Fails closed on role/runtime drift, moving tips, unavailable node facts,
    /// invalid canonical facts, or ambiguous terms discovery.
    #[allow(
        clippy::too_many_lines,
        reason = "the complete pair and snapshot are validated under one auditable tip bracket"
    )]
    pub async fn observe_escrow(
        &self,
        request: &ObserveEscrowRequest,
    ) -> Result<ObserveEscrowResult, BridgeRuntimeError> {
        let signer = self.runtime.signer_account_id;
        let depositor = AccountId::new(*request.terms.depositor_account_id().as_bytes());
        let mut scan = match request.target {
            EscrowObservationTarget::Exact {
                initialization_transaction_id,
                funding_transaction_id,
            } => {
                if request.terms.depositor() != self.runtime.sidecar_role
                    || request.terms.depositor_account_id() != signer
                {
                    return Err(BridgeRuntimeError::Planner);
                }
                let expected = self
                    .planner
                    .owned_native_pair(
                        request,
                        initialization_transaction_id,
                        funding_transaction_id,
                    )
                    .await?;
                let tip = self.read_tip().await?;
                PairScan {
                    tip,
                    initialization: self.find_exact(&expected.initialization, depositor).await?,
                    funding: self.find_exact(&expected.funding, depositor).await?,
                    fully_covered: false,
                }
            }
            EscrowObservationTarget::DiscoverByTerms { window } => {
                if request.terms.claimant() != self.runtime.sidecar_role
                    || request.terms.claimant_account_id() != signer
                    || request.terms.depositor() == self.runtime.sidecar_role
                {
                    return Err(BridgeRuntimeError::Planner);
                }
                self.verify_health().await?;
                let address = self.address(request.terms.swap_id());
                let terms = &request.terms;
                let initialization = address.initialize(
                    &EscrowMessage::InitializeNative {
                        swap_id: *terms.swap_id().as_bytes(),
                        terms_hash: *terms.terms_hash().as_bytes(),
                        secret_digest: *terms.secret_digest().as_bytes(),
                        depositor,
                        claimant: AccountId::new(*terms.claimant_account_id().as_bytes()),
                        amount: terms.amount().as_u128(),
                        refund_at: terms.refund_at_ms(),
                    },
                    depositor,
                    0,
                );
                let funding = address.fund(depositor, 0, &[]);
                let mut scan = self
                    .scan_pair(window, address, depositor, &initialization, &funding)
                    .await?;
                withhold_unfinalized(self.indexer.as_ref(), &mut scan).await;
                scan
            }
        };
        let accounts = native_account_ids(&request.terms, self.address(request.terms.swap_id()));
        for (found, expected) in [
            (scan.initialization.as_mut(), &accounts.0),
            (scan.funding.as_mut(), &accounts.1),
        ] {
            if let Some(found) = found {
                found.ordered_account_ids = expected.clone();
            }
        }
        order_pair(&scan)?;
        let snapshot = if scan
            .initialization
            .as_ref()
            .is_some_and(FoundTransaction::succeeded)
            || scan
                .funding
                .as_ref()
                .is_some_and(FoundTransaction::succeeded)
        {
            Some(self.read_snapshot(&request.terms).await?)
        } else {
            None
        };
        let tip_after = self.confirm_tip_extends(scan.tip).await?;
        if let Some((_, _, snapshot_tip)) = snapshot.as_ref() {
            self.confirm_extends(scan.tip, *snapshot_tip).await?;
        }
        let missing_is_absent = matches!(
            request.target,
            EscrowObservationTarget::DiscoverByTerms { .. }
        ) && scan.fully_covered;
        let initialization = match scan.initialization {
            Some(found) if found.succeeded() => {
                let (metadata, _, _) = snapshot
                    .as_ref()
                    .ok_or(BridgeRuntimeError::InvalidObservation)?;
                InitializationObservation::found(InitializationFoundFacts::new(
                    found.facts,
                    NativeInitializeInstructionFacts::new(
                        self.runtime.escrow_program_id,
                        found.ordered_account_ids,
                        request.terms.clone(),
                    ),
                    metadata.clone(),
                ))
            }
            Some(found) => InitializationObservation::Reverted(found.reverted_facts()),
            None if missing_is_absent => InitializationObservation::Absent,
            None => InitializationObservation::UnknownOrPending,
        };
        let funding = match scan.funding {
            Some(found) if found.succeeded() => {
                let (metadata, custody, _) = snapshot
                    .as_ref()
                    .ok_or(BridgeRuntimeError::InvalidObservation)?;
                FundingObservation::found(FundingFoundFacts::new(
                    found.facts,
                    NativeFundInstructionFacts::new(
                        self.runtime.escrow_program_id,
                        found.ordered_account_ids,
                        request.terms.swap_id(),
                    ),
                    metadata.clone(),
                    custody.clone(),
                ))
            }
            Some(found) => FundingObservation::Reverted(found.reverted_facts()),
            None if missing_is_absent => FundingObservation::Absent,
            None => FundingObservation::UnknownOrPending,
        };
        Ok(ObserveEscrowResult::new(
            request.context.clone(),
            scan.tip,
            initialization,
            funding,
            tip_after,
        ))
    }

    /// Observes an exact owned witnessed pair or discovers a counterparty pair by terms.
    ///
    /// As [`Self::observe_escrow`]: the owned pair by hash, a discovery
    /// by a window scan reporting only what the indexer finalized; the
    /// escrow state of a found transaction is read at the sequencer tip.
    ///
    /// # Errors
    ///
    /// Fails closed on role/runtime/authority drift, moving tips, unavailable
    /// node facts, invalid canonical facts, or ambiguous terms discovery.
    #[allow(
        clippy::too_many_lines,
        reason = "the witnessed pair and same-tip account effects remain auditable together"
    )]
    pub async fn observe_witnessed_escrow(
        &self,
        request: &ObserveWitnessedEscrowRequest,
    ) -> Result<ObserveWitnessedEscrowResult, BridgeRuntimeError> {
        validate_witnessed_authority(&request.terms)?;
        let signer = self.runtime.signer_account_id;
        let terms = &request.terms;
        let depositor = AccountId::new(*terms.depositor_account_id().as_bytes());
        let address = self.address(terms.swap_id());
        let x_only = *terms.aggregate_x_only_public_key().as_bytes();
        let mut scan = match request.target {
            EscrowObservationTarget::Exact {
                initialization_transaction_id,
                funding_transaction_id,
            } => {
                if terms.depositor() != self.runtime.sidecar_role
                    || terms.depositor_account_id() != signer
                {
                    return Err(BridgeRuntimeError::Planner);
                }
                let expected = self
                    .planner
                    .owned_witnessed_pair(
                        request,
                        initialization_transaction_id,
                        funding_transaction_id,
                    )
                    .await?;
                let tip = self.read_tip().await?;
                PairScan {
                    tip,
                    initialization: self.find_exact(&expected.initialization, depositor).await?,
                    funding: self.find_exact(&expected.funding, depositor).await?,
                    fully_covered: false,
                }
            }
            EscrowObservationTarget::DiscoverByTerms { window } => {
                if terms.claimant() != self.runtime.sidecar_role
                    || terms.claimant_account_id() != signer
                    || terms.depositor() == self.runtime.sidecar_role
                {
                    return Err(BridgeRuntimeError::Planner);
                }
                self.verify_health().await?;
                let initialization = address.initialize(
                    &EscrowMessage::InitializeNativeWitnessed {
                        swap_id: *terms.swap_id().as_bytes(),
                        terms_hash: *terms.terms_hash().as_bytes(),
                        aggregate_x_only_public_key: x_only,
                        depositor,
                        claimant: AccountId::new(*terms.claimant_account_id().as_bytes()),
                        amount: terms.amount().as_u128(),
                        refund_at: terms.refund_at_ms(),
                        claim_fee_budget: WITNESSED_FEE_BUDGET,
                    },
                    depositor,
                    0,
                );
                let funding = address.fund(depositor, 0, &[x_only]);
                let mut scan = self
                    .scan_pair(window, address, depositor, &initialization, &funding)
                    .await?;
                withhold_unfinalized(self.indexer.as_ref(), &mut scan).await;
                scan
            }
        };
        let accounts = witnessed_account_ids(terms, address);
        for (found, expected) in [
            (scan.initialization.as_mut(), &accounts.0),
            (scan.funding.as_mut(), &accounts.1),
        ] {
            if let Some(found) = found {
                found.ordered_account_ids = expected.clone();
            }
        }
        order_pair(&scan)?;
        let snapshot = if scan
            .initialization
            .as_ref()
            .is_some_and(FoundTransaction::succeeded)
            || scan
                .funding
                .as_ref()
                .is_some_and(FoundTransaction::succeeded)
        {
            Some(self.read_witnessed_snapshot(terms).await?)
        } else {
            None
        };
        let tip_after = self.confirm_tip_extends(scan.tip).await?;
        if let Some((_, _, snapshot_tip)) = snapshot.as_ref() {
            self.confirm_extends(scan.tip, *snapshot_tip).await?;
        }
        let missing_is_absent = matches!(
            request.target,
            EscrowObservationTarget::DiscoverByTerms { .. }
        ) && scan.fully_covered;
        let initialization = match scan.initialization {
            Some(found) if found.succeeded() => {
                let (metadata, _, _) = snapshot
                    .as_ref()
                    .ok_or(BridgeRuntimeError::InvalidObservation)?;
                WitnessedInitializationObservation::found(WitnessedInitializationFoundFacts::new(
                    found.facts,
                    WitnessedNativeInitializeInstructionFacts::new(
                        self.runtime.escrow_program_id,
                        found.ordered_account_ids,
                        terms.clone(),
                    ),
                    metadata.clone(),
                ))
            }
            Some(found) => WitnessedInitializationObservation::Reverted(found.reverted_facts()),
            None if missing_is_absent => WitnessedInitializationObservation::Absent,
            None => WitnessedInitializationObservation::UnknownOrPending,
        };
        let funding = match scan.funding {
            Some(found) if found.succeeded() => {
                let (metadata, custody, _) = snapshot
                    .as_ref()
                    .ok_or(BridgeRuntimeError::InvalidObservation)?;
                WitnessedFundingObservation::found(WitnessedFundingFoundFacts::new(
                    found.facts,
                    NativeFundInstructionFacts::new(
                        self.runtime.escrow_program_id,
                        found.ordered_account_ids,
                        terms.swap_id(),
                    ),
                    metadata.clone(),
                    custody.clone(),
                ))
            }
            Some(found) => WitnessedFundingObservation::Reverted(found.reverted_facts()),
            None if missing_is_absent => WitnessedFundingObservation::Absent,
            None => WitnessedFundingObservation::UnknownOrPending,
        };
        Ok(ObserveWitnessedEscrowResult::new(
            request.context.clone(),
            scan.tip,
            initialization,
            funding,
            tip_after,
        ))
    }

    /// Observes an exact owned revealing claim or discovers one by terms.
    ///
    /// The owned claim (its current re-plan included) is looked up by hash:
    /// applied is found, reverted is `Reverted`, a miss is `Absent` (the
    /// sequencer holds every transaction it included). A discovery scans
    /// the window: a reverted claim reveals nothing and is reported only
    /// when nothing succeeded.
    ///
    /// # Errors
    ///
    /// Fails closed on role/runtime drift, moving tips, unavailable node facts,
    /// invalid canonical facts, or ambiguous terms discovery.
    pub async fn observe_revealing_claim(
        &self,
        request: &ObserveRevealingClaimRequest,
    ) -> Result<ObserveRevealingClaimResult, BridgeRuntimeError> {
        let signer = self.runtime.signer_account_id;
        let claimant = AccountId::new(*request.terms.claimant_account_id().as_bytes());
        let scan = match request.target {
            RevealingClaimObservationTarget::Exact {
                claim_transaction_id,
            } => {
                if request.terms.claimant() != self.runtime.sidecar_role
                    || request.terms.claimant_account_id() != signer
                {
                    return Err(BridgeRuntimeError::Planner);
                }
                let (prepared, preimage) = self
                    .planner
                    .owned_revealing_claim(request, claim_transaction_id)
                    .await?;
                let tip = self.read_tip().await?;
                ClaimScan {
                    tip,
                    claim: self
                        .find_exact(&prepared, claimant)
                        .await?
                        .map(|found| (found, preimage)),
                    fully_covered: true,
                }
            }
            RevealingClaimObservationTarget::DiscoverByTerms { window } => {
                if request.terms.depositor() != self.runtime.sidecar_role
                    || request.terms.depositor_account_id() != signer
                    || request.terms.claimant() == self.runtime.sidecar_role
                {
                    return Err(BridgeRuntimeError::Planner);
                }
                self.verify_health().await?;
                self.scan_claim(request, window).await?
            }
        };
        let claim = match scan.claim {
            Some((mut found, preimage)) if found.succeeded() => {
                let (metadata, custody, snapshot_tip) = self.read_snapshot(&request.terms).await?;
                self.confirm_extends(scan.tip, snapshot_tip).await?;
                if metadata.status != StateFacts::Claimed {
                    return Err(BridgeRuntimeError::MovingTip);
                }
                found.ordered_account_ids =
                    claim_account_ids(&request.terms, self.address(request.terms.swap_id()));
                RevealingClaimObservation::found(RevealingClaimFoundFacts::new(
                    found.facts,
                    NativeClaimInstructionFacts::new(
                        self.runtime.escrow_program_id,
                        found.ordered_account_ids,
                        request.terms.swap_id(),
                        RevealingPreimage::new(preimage),
                    ),
                    metadata,
                    custody,
                ))
            }
            Some((found, _)) => RevealingClaimObservation::Reverted(found.reverted_facts()),
            None if scan.fully_covered => RevealingClaimObservation::Absent,
            None => RevealingClaimObservation::UnknownOrPending,
        };
        let tip_after = self.confirm_tip_extends(scan.tip).await?;
        Ok(ObserveRevealingClaimResult::new(
            request.context.clone(),
            scan.tip,
            claim,
            tip_after,
        ))
    }

    /// Scans a window for the depositor-signed initialization and funding
    /// of one escrow. A transaction matches when its message is `expected`
    /// at the transaction's own nonce and the depositor signed it in this
    /// runtime's zone. An applied match answers its slot (two are
    /// ambiguous); a reverted match only when nothing applied.
    async fn scan_pair(
        &self,
        window: DiscoveryWindow,
        address: EscrowAddress,
        depositor: AccountId,
        initialization: &lee::public_transaction::Message,
        funding: &lee::public_transaction::Message,
    ) -> Result<PairScan, BridgeRuntimeError> {
        let (tip, blocks, fully_covered) = self.blocks_in_window(window).await?;
        let mut found_initialization = Slot::default();
        let mut found_funding = Slot::default();
        for block in &blocks {
            for (index, transaction) in block.transactions.iter().enumerate() {
                let Some(public) = transaction.as_public() else {
                    continue;
                };
                if public.message().execution.root.to != address.actor() {
                    continue;
                }
                let (slot, expected) = match escrow_message_of(public, address.program) {
                    Some(
                        EscrowMessage::InitializeNative { .. }
                        | EscrowMessage::InitializeNativeWitnessed { .. },
                    ) => (&mut found_initialization, initialization),
                    Some(EscrowMessage::FundNative { .. }) => (&mut found_funding, funding),
                    _ => continue,
                };
                if !same_message_at_own_nonce(public, expected) {
                    continue;
                }
                let Ok(found) = self.found_transaction(public, block, index, depositor) else {
                    continue;
                };
                slot.add(found)?;
            }
        }
        Ok(PairScan {
            tip,
            initialization: found_initialization.resolve(),
            funding: found_funding.resolve(),
            fully_covered,
        })
    }

    async fn scan_claim(
        &self,
        request: &ObserveRevealingClaimRequest,
        window: DiscoveryWindow,
    ) -> Result<ClaimScan, BridgeRuntimeError> {
        let (tip, blocks, fully_covered) = self.blocks_in_window(window).await?;
        let address = self.address(request.terms.swap_id());
        let claimant = AccountId::new(*request.terms.claimant_account_id().as_bytes());
        let mut slot = Slot::default();
        let mut preimages = Vec::new();
        for block in &blocks {
            for (index, transaction) in block.transactions.iter().enumerate() {
                let Some(public) = transaction.as_public() else {
                    continue;
                };
                if public.message().execution.root.to != address.actor() {
                    continue;
                }
                let Some(EscrowMessage::ClaimNative { swap_id, preimage }) =
                    escrow_message_of(public, address.program)
                else {
                    continue;
                };
                if swap_id != *request.terms.swap_id().as_bytes()
                    || <[u8; 32]>::from(Sha256::digest(preimage))
                        != *request.terms.secret_digest().as_bytes()
                {
                    continue;
                }
                let nonce = sole_nonce(public).ok_or(BridgeRuntimeError::InvalidObservation)?;
                if public.message() != &address.claim_with_preimage(preimage, claimant, nonce) {
                    continue;
                }
                let Ok(found) = self.found_transaction(public, block, index, claimant) else {
                    continue;
                };
                preimages.push((found.facts.transaction_id, preimage));
                slot.add(found)?;
            }
        }
        let claim = slot.resolve().map(|found| {
            let preimage = preimages
                .iter()
                .find(|(id, _)| *id == found.facts.transaction_id)
                .map(|(_, preimage)| *preimage)
                .unwrap_or_default();
            (found, preimage)
        });
        Ok(ClaimScan {
            tip,
            claim,
            fully_covered,
        })
    }

    /// The facts of the public transaction at `index` of `block`, after its
    /// bytes decode for `signer` in this runtime's zone. The ordered
    /// accounts are filled in by the caller, which knows the step.
    fn found_transaction(
        &self,
        public: &PublicTransaction,
        block: &SequencerBlock,
        index: usize,
        signer: AccountId,
    ) -> Result<FoundTransaction, BridgeRuntimeError> {
        let prepared = prepared_from_transaction(public)?;
        decode_prepared_for_signer(&prepared, signer, &self.zone())?;
        let receipt = block
            .receipt(index)
            .ok_or(BridgeRuntimeError::InvalidObservation)?;
        let signers = AccountIds::new(vec![Hex32::from_bytes(signer.into_value())])
            .map_err(|_| BridgeRuntimeError::InvalidObservation)?;
        Ok(FoundTransaction {
            facts: ObservedTransactionFacts::new(
                prepared.transaction_id,
                prepared.exact_bytes,
                ChainPosition::new(
                    Hex32::from_bytes(block.header.hash),
                    block.header.block_id,
                    u32::try_from(index).map_err(|_| BridgeRuntimeError::InvalidObservation)?,
                ),
                signers.clone(),
                true,
                receipt.success,
            ),
            ordered_account_ids: signers,
        })
    }

    async fn blocks_in_window(
        &self,
        window: DiscoveryWindow,
    ) -> Result<(ChainTip, Vec<SequencerBlock>, bool), BridgeRuntimeError> {
        let tip = self.read_tip().await?;
        let declared_end = window
            .start_height()
            .checked_add(u64::from(window.max_blocks() - 1))
            .ok_or(BridgeRuntimeError::InvalidObservation)?;
        if window.start_height() > tip.height || declared_end < GENESIS_BLOCK_ID {
            return Ok((tip, Vec::new(), tip.height >= declared_end));
        }
        let start = window.start_height().max(GENESIS_BLOCK_ID);
        let end = declared_end.min(tip.height);
        let anchor = start.saturating_sub(1).max(GENESIS_BLOCK_ID);
        let blocks = self.node.block_range(anchor, end).await?;
        validate_block_range(&blocks, anchor, end, self.runtime.genesis_block_hash)?;
        let blocks = blocks
            .into_iter()
            .skip(usize::from(anchor < start))
            .collect();
        let _later = self.confirm_tip_extends(tip).await?;
        Ok((tip, blocks, tip.height >= declared_end))
    }

    /// Accepts a later view that merely extends the pinned one: the pinned block
    /// is still the block at its height and the chain has not shortened. A
    /// different block there is a moving tip. Slots are seconds apart on the
    /// devnet, so a scan that outlives one slot must not fail for that alone.
    async fn confirm_extends(
        &self,
        pinned: ChainTip,
        later: ChainTip,
    ) -> Result<(), BridgeRuntimeError> {
        if later == pinned {
            return Ok(());
        }
        if later.height <= pinned.height {
            return Err(BridgeRuntimeError::MovingTip);
        }
        let block = self.node.block_at(pinned.height).await?;
        if !pinned_block_still_canonical(pinned, block.header.block_id, block.header.hash) {
            return Err(BridgeRuntimeError::MovingTip);
        }
        Ok(())
    }

    /// Re-reads the tip and accepts it when it extends `pinned`; returns it.
    async fn confirm_tip_extends(&self, pinned: ChainTip) -> Result<ChainTip, BridgeRuntimeError> {
        let later = self.read_tip().await?;
        self.confirm_extends(pinned, later).await?;
        Ok(later)
    }

    async fn read_tip(&self) -> Result<ChainTip, BridgeRuntimeError> {
        let block = self.node.tip_block().await?;
        let height = block.header.block_id;
        if height == GENESIS_BLOCK_ID
            && block.header.hash != *self.runtime.genesis_block_hash.as_bytes()
        {
            return Err(BridgeRuntimeError::InvalidObservation);
        }
        Ok(ChainTip::new(Hex32::from_bytes(block.header.hash), height))
    }

    async fn read_escrow_facts(
        &self,
        swap_id: Hex32,
        depositor: Hex32,
        claimant: Hex32,
    ) -> Result<(EscrowAddress, OfficialNativeEscrowFacts), BridgeRuntimeError> {
        let address = self.address(swap_id);
        let facts = self
            .node
            .native_escrow_facts(
                address,
                AccountId::new(*depositor.as_bytes()),
                AccountId::new(*claimant.as_bytes()),
            )
            .await?;
        if facts.channel_id() != *self.runtime.channel_id.as_bytes()
            || facts.genesis_block_hash() != *self.runtime.genesis_block_hash.as_bytes()
        {
            return Err(BridgeRuntimeError::InvalidObservation);
        }
        Ok((address, facts))
    }

    async fn read_snapshot(
        &self,
        terms: &lez_bridge_protocol::NativeEscrowTerms,
    ) -> Result<(EscrowMetadataFacts, NativeCustodyFacts, ChainTip), BridgeRuntimeError> {
        let (address, facts) = self
            .read_escrow_facts(
                terms.swap_id(),
                terms.depositor_account_id(),
                terms.claimant_account_id(),
            )
            .await?;
        let state = facts.escrow_state()?;
        let balance = facts.custody_balance()?;
        let status = state
            .as_ref()
            .map(|state| state.status)
            .ok_or(BridgeRuntimeError::InvalidObservation)?;
        if state != Some(hashlock_state(terms, status)) {
            return Err(BridgeRuntimeError::InvalidObservation);
        }
        // Anyone can credit the custody (TM-0032): a funded escrow holds at
        // least the amount, and any other state may hold a stranger's credit.
        if status == EscrowStatus::Funded && balance < terms.amount().as_u128() {
            return Err(BridgeRuntimeError::InvalidObservation);
        }
        let escrow = Hex32::from_bytes(address.account().into_value());
        Ok((
            EscrowMetadataFacts::from_native_terms(
                escrow,
                self.runtime.escrow_program_id,
                escrow,
                terms,
                state_facts(status)?,
            ),
            NativeCustodyFacts::new(escrow, Hex32::from_bytes([0; 32]), balance),
            ChainTip::new(
                Hex32::from_bytes(facts.tip_block_hash()),
                facts.sequencer_tip(),
            ),
        ))
    }

    async fn read_witnessed_snapshot(
        &self,
        terms: &lez_bridge_protocol::WitnessedNativeEscrowTerms,
    ) -> Result<(WitnessedEscrowMetadataFacts, NativeCustodyFacts, ChainTip), BridgeRuntimeError>
    {
        let (address, facts) = self
            .read_escrow_facts(
                terms.swap_id(),
                terms.depositor_account_id(),
                terms.claimant_account_id(),
            )
            .await?;
        let state = facts.escrow_state()?;
        let balance = facts.custody_balance()?;
        let status = state
            .as_ref()
            .map(|state| state.status)
            .ok_or(BridgeRuntimeError::InvalidObservation)?;
        if state != Some(witnessed_state(terms, status)) {
            return Err(BridgeRuntimeError::InvalidObservation);
        }
        if status == EscrowStatus::Funded && balance < terms.amount().as_u128() {
            return Err(BridgeRuntimeError::InvalidObservation);
        }
        let escrow = Hex32::from_bytes(address.account().into_value());
        Ok((
            WitnessedEscrowMetadataFacts::from_witnessed_native_terms(
                escrow,
                self.runtime.escrow_program_id,
                escrow,
                terms,
                state_facts(status)?,
            ),
            NativeCustodyFacts::new(escrow, Hex32::from_bytes([0; 32]), balance),
            ChainTip::new(
                Hex32::from_bytes(facts.tip_block_hash()),
                facts.sequencer_tip(),
            ),
        ))
    }
}

/// The finalized clock and facts of a found v2 effect: a reverted effect is
/// `Reverted`, every other outcome `Unavailable`.
fn found_asset_effect<T>(
    outcome: lez_bridge_protocol::FinalizedWitnessedAssetScanOutcomeV2<T>,
) -> Result<(ChainClock, T), BridgeRuntimeError> {
    match outcome {
        lez_bridge_protocol::FinalizedWitnessedAssetScanOutcomeV2::Found {
            finalized_clock,
            facts,
            ..
        } => Ok((finalized_clock, *facts)),
        lez_bridge_protocol::FinalizedWitnessedAssetScanOutcomeV2::Reverted { .. } => {
            Err(BridgeRuntimeError::Reverted)
        }
        _ => Err(BridgeRuntimeError::Unavailable),
    }
}

/// The matches of one slot of a discovery: an applied match is the answer
/// and two are ambiguous; a reverted match counts only when nothing applied
/// (a role-signed step may have been planned again after a revert). The
/// last reverted match is kept.
#[derive(Default)]
struct Slot {
    succeeded: Option<FoundTransaction>,
    reverted: Option<FoundTransaction>,
}

impl Slot {
    fn add(&mut self, found: FoundTransaction) -> Result<(), BridgeRuntimeError> {
        if found.succeeded() {
            if self.succeeded.replace(found).is_some() {
                return Err(BridgeRuntimeError::AmbiguousDiscovery);
            }
        } else {
            self.reverted = Some(found);
        }
        Ok(())
    }

    fn resolve(self) -> Option<FoundTransaction> {
        self.succeeded.or(self.reverted)
    }
}

/// The one nonce a transaction names, if it names exactly one signer.
fn sole_nonce(transaction: &PublicTransaction) -> Option<u128> {
    let mut nonces = transaction.message().nonces.values();
    match (nonces.next(), nonces.next()) {
        (Some(nonce), None) => Some(nonce.0),
        _ => None,
    }
}

/// Whether `transaction`'s message is `expected` (built at nonce 0) rebuilt
/// at the transaction's own nonce: the same signer, actors, fee and
/// evidence. Only the nonce of a role-signed message is not committed to.
fn same_message_at_own_nonce(
    transaction: &PublicTransaction,
    expected: &lee::public_transaction::Message,
) -> bool {
    let Some(nonce) = sole_nonce(transaction) else {
        return false;
    };
    let mut expected = expected.clone();
    for value in expected.nonces.values_mut() {
        value.0 = nonce;
    }
    transaction.message() == &expected
}

/// The nonce `prepared` is signed at, for `signer` in `zone`.
fn planned_nonce(
    prepared: &PreparedTransaction,
    signer: AccountId,
    zone: &[u8; 32],
) -> Result<u128, BridgeRuntimeError> {
    let transaction = decode_prepared_for_signer(prepared, signer, zone)?;
    sole_nonce(&transaction).ok_or(BridgeRuntimeError::InvalidObservation)
}

/// An initialization found after its funding cannot be: refused.
fn order_pair(scan: &PairScan) -> Result<(), BridgeRuntimeError> {
    if let (Some(initialization), Some(funding)) =
        (scan.initialization.as_ref(), scan.funding.as_ref())
        && position_key(&initialization.facts.position) >= position_key(&funding.facts.position)
    {
        return Err(BridgeRuntimeError::InvalidObservation);
    }
    Ok(())
}

/// The escrow program's state on an account: `None` for a missing account
/// or one the program holds nothing on.
fn escrow_state_of(
    account: Option<&Account>,
    address: EscrowAddress,
) -> Result<Option<EscrowState>, BridgeRuntimeError> {
    let Some(account) = account else {
        return Ok(None);
    };
    let bytes = account.data.actor_state(address.program);
    if bytes.is_empty() {
        return Ok(None);
    }
    borsh::from_slice(bytes)
        .map(Some)
        .map_err(|_| BridgeRuntimeError::InvalidObservation)
}

/// The escrow state hashlock `terms` leave in `status`.
fn hashlock_state(
    terms: &lez_bridge_protocol::NativeEscrowTerms,
    status: EscrowStatus,
) -> EscrowState {
    EscrowState {
        version: ESCROW_STATE_VERSION,
        swap_id: *terms.swap_id().as_bytes(),
        terms_hash: *terms.terms_hash().as_bytes(),
        claim_authority: ClaimAuthority::Sha256Preimage {
            secret_digest: *terms.secret_digest().as_bytes(),
        },
        depositor: AccountId::new(*terms.depositor_account_id().as_bytes()),
        claimant: AccountId::new(*terms.claimant_account_id().as_bytes()),
        amount: terms.amount().as_u128(),
        refund_at: terms.refund_at_ms(),
        status,
    }
}

/// The escrow state witnessed `terms` leave in `status`.
fn witnessed_state(
    terms: &lez_bridge_protocol::WitnessedNativeEscrowTerms,
    status: EscrowStatus,
) -> EscrowState {
    let x_only = *terms.aggregate_x_only_public_key().as_bytes();
    EscrowState {
        version: ESCROW_STATE_VERSION,
        swap_id: *terms.swap_id().as_bytes(),
        terms_hash: *terms.terms_hash().as_bytes(),
        claim_authority: ClaimAuthority::AggregateWitness {
            x_only_public_key: x_only,
            account_id: witnessed_account_id(&x_only),
            fee_budget: WITNESSED_FEE_BUDGET,
        },
        depositor: AccountId::new(*terms.depositor_account_id().as_bytes()),
        claimant: AccountId::new(*terms.claimant_account_id().as_bytes()),
        amount: terms.amount().as_u128(),
        refund_at: terms.refund_at_ms(),
        status,
    }
}

fn state_facts(status: EscrowStatus) -> Result<StateFacts, BridgeRuntimeError> {
    match status {
        EscrowStatus::Empty => Ok(StateFacts::Empty),
        EscrowStatus::Funded => Ok(StateFacts::Funded),
        EscrowStatus::Claimed => Ok(StateFacts::Claimed),
        EscrowStatus::Refunded => Ok(StateFacts::Refunded),
        EscrowStatus::XmrClaimAuthorized => Err(BridgeRuntimeError::InvalidObservation),
    }
}

fn hex(account_id: AccountId) -> Hex32 {
    Hex32::from_bytes(account_id.into_value())
}

/// The role-ordered accounts of a hashlock initialization and funding
/// (`[escrow, escrow, depositor, claimant]`, `[escrow, escrow, depositor]`).
fn native_account_ids(
    terms: &lez_bridge_protocol::NativeEscrowTerms,
    address: EscrowAddress,
) -> (AccountIds, AccountIds) {
    let escrow = hex(address.account());
    (
        AccountIds::new(vec![
            escrow,
            escrow,
            terms.depositor_account_id(),
            terms.claimant_account_id(),
        ])
        .expect("native account count is protocol bounded"),
        AccountIds::new(vec![escrow, escrow, terms.depositor_account_id()])
            .expect("native account count is protocol bounded"),
    )
}

fn validate_witnessed_authority(
    terms: &lez_bridge_protocol::WitnessedNativeEscrowTerms,
) -> Result<(), BridgeRuntimeError> {
    let x_only = *terms.aggregate_x_only_public_key().as_bytes();
    lee::PublicKey::try_new(x_only).map_err(|_| BridgeRuntimeError::InvalidObservation)?;
    if hex(witnessed_account_id(&x_only)) != terms.aggregate_authority_account_id()
        || terms.aggregate_authority_account_id() == terms.claimant_account_id()
        || terms.aggregate_authority_account_id() == terms.depositor_account_id()
    {
        return Err(BridgeRuntimeError::InvalidObservation);
    }
    Ok(())
}

/// The role-ordered accounts of a witnessed initialization and funding
/// (`[escrow, escrow, depositor, claimant, aggregate]`,
/// `[escrow, escrow, depositor]`).
fn witnessed_account_ids(
    terms: &lez_bridge_protocol::WitnessedNativeEscrowTerms,
    address: EscrowAddress,
) -> (AccountIds, AccountIds) {
    let escrow = hex(address.account());
    (
        AccountIds::new(vec![
            escrow,
            escrow,
            terms.depositor_account_id(),
            terms.claimant_account_id(),
            terms.aggregate_authority_account_id(),
        ])
        .expect("witnessed native account count is protocol bounded"),
        AccountIds::new(vec![escrow, escrow, terms.depositor_account_id()])
            .expect("witnessed native account count is protocol bounded"),
    )
}

/// The role-ordered accounts of a hashlock claim (`[escrow, escrow, claimant]`).
fn claim_account_ids(
    terms: &lez_bridge_protocol::NativeEscrowTerms,
    address: EscrowAddress,
) -> AccountIds {
    let escrow = hex(address.account());
    AccountIds::new(vec![escrow, escrow, terms.claimant_account_id()])
        .expect("claim account count is protocol bounded")
}

fn position_key(position: &ChainPosition) -> (u64, u32) {
    (position.height, position.transaction_index)
}

/// The block a later view holds at the pinned height is the pinned block: same
/// height, same hash. Anything else means the pinned block was replaced.
fn pinned_block_still_canonical(pinned: ChainTip, block_id: u64, block_hash: [u8; 32]) -> bool {
    block_id == pinned.height && block_hash == *pinned.block_hash.as_bytes()
}

fn validate_block_range(
    blocks: &[SequencerBlock],
    start: u64,
    end: u64,
    genesis_hash: Hex32,
) -> Result<(), BridgeRuntimeError> {
    let expected_len = end
        .checked_sub(start)
        .and_then(|distance| distance.checked_add(1))
        .and_then(|length| usize::try_from(length).ok())
        .ok_or(BridgeRuntimeError::InvalidObservation)?;
    if blocks.len() != expected_len {
        return Err(BridgeRuntimeError::InvalidObservation);
    }
    for (offset, block) in blocks.iter().enumerate() {
        let height = start
            .checked_add(u64::try_from(offset).map_err(|_| BridgeRuntimeError::InvalidObservation)?)
            .ok_or(BridgeRuntimeError::InvalidObservation)?;
        if block.header.block_id != height
            || (height == GENESIS_BLOCK_ID && block.header.hash != *genesis_hash.as_bytes())
        {
            return Err(BridgeRuntimeError::InvalidObservation);
        }
        if let Some(previous) = offset.checked_sub(1).and_then(|index| blocks.get(index))
            && block.header.prev_block_hash != previous.header.hash
        {
            return Err(BridgeRuntimeError::InvalidObservation);
        }
    }
    Ok(())
}

/// The clock driver runs only while the XMR escrow is funded exactly as the
/// activated terms say: the escrow account the terms name, its state Funded
/// under the terms, its custody at least the amount, and a depositor that
/// can pay.
fn validate_funded_xmr_clock_state(
    terms: &lez_bridge_protocol::XmrNativeEscrowTermsV3,
    facts: &OfficialNativeEscrowFacts,
) -> Result<(), BridgeRuntimeError> {
    let input = terms.to_input();
    let escrow = hex(facts.escrow().account());
    let state = facts
        .escrow_state()?
        .ok_or(BridgeRuntimeError::InvalidObservation)?;
    if escrow != input.metadata_account_id
        || escrow != input.custody_account_id
        || facts.escrow().program != AccountId::new(*input.escrow_program_id.as_bytes())
        || facts.custody_balance()? < input.amount
        || facts.depositor_balance()? == 0
        || xmr_metadata_state(terms, &state)? != lez_bridge_protocol::XmrNativeEscrowStateV3::Funded
    {
        return Err(BridgeRuntimeError::InvalidObservation);
    }
    Ok(())
}

fn validate_clock_driver_identity(
    runtime: &RuntimeDescriptor,
    facts: &OfficialNativeEscrowFacts,
) -> Result<(), BridgeRuntimeError> {
    if facts.channel_id() != *runtime.channel_id.as_bytes()
        || facts.genesis_block_hash() != *runtime.genesis_block_hash.as_bytes()
        || facts.tip_block_hash() == [0; 32]
        || facts.tip_timestamp_ms() == 0
    {
        return Err(BridgeRuntimeError::InvalidObservation);
    }
    Ok(())
}

/// SHA-256 of the borsh of an account (the default account when it does
/// not exist).
fn account_sha256(account: Option<&Account>) -> Result<Hex32, BridgeRuntimeError> {
    let bytes = borsh::to_vec(&account.cloned().unwrap_or_default())
        .map_err(|_| BridgeRuntimeError::InvalidObservation)?;
    Ok(Hex32::from_bytes(Sha256::digest(bytes).into()))
}

fn account_snapshot(
    account_id: AccountId,
    account: Option<&Account>,
) -> Result<CurrentProfileClockAccountSnapshot, BridgeRuntimeError> {
    let balance = account.map_or(Ok(0), |account| {
        account
            .data
            .native_balance()
            .map_err(|_| BridgeRuntimeError::InvalidObservation)
    })?;
    Ok(CurrentProfileClockAccountSnapshot::new(
        hex(account_id),
        balance,
        account.map_or(0, |account| account.nonce.0),
        Hex32::from_bytes([0; 32]),
        account_sha256(account)?,
    ))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use async_trait::async_trait;
    use indexer_service_protocol::{BedrockStatus, Block, BlockBody, BlockHeader, HashType};
    use lez_bridge_protocol::{ExactTransactionBytes, TransactionId};

    use super::*;

    /// The indexer as a discovery sees it: its last finalized block and the
    /// blocks it serves by id, or nothing at all (its forwarder cut).
    #[derive(Debug)]
    struct Indexer {
        finalized: Option<u64>,
        blocks: BTreeMap<u64, Block>,
    }

    impl Indexer {
        fn cut() -> Self {
            Self {
                finalized: None,
                blocks: BTreeMap::new(),
            }
        }

        fn finalized_through(height: u64) -> Self {
            Self {
                finalized: Some(height),
                blocks: (1..=height)
                    .map(|id| (id, block(id, id_byte(id))))
                    .collect(),
            }
        }
    }

    #[async_trait]
    impl FinalizedIndexerApi for Indexer {
        async fn last_finalized_block_id(&self) -> Result<Option<u64>, ObservationError> {
            self.finalized
                .map(Some)
                .ok_or(ObservationError::Unavailable)
        }

        async fn block_by_id(&self, block_id: u64) -> Result<Option<Block>, ObservationError> {
            self.finalized.ok_or(ObservationError::Unavailable)?;
            Ok(self.blocks.get(&block_id).cloned())
        }

        async fn block_by_hash(
            &self,
            block_hash: [u8; 32],
        ) -> Result<Option<Block>, ObservationError> {
            self.finalized.ok_or(ObservationError::Unavailable)?;
            Ok(self
                .blocks
                .values()
                .find(|block| block.header.hash.0 == block_hash)
                .cloned())
        }

        async fn account_view_at_block(
            &self,
            _actor: Actor,
            _block_id: u64,
        ) -> Result<HistoricalAccount, ObservationError> {
            Err(ObservationError::Unavailable)
        }
    }

    fn id_byte(height: u64) -> u8 {
        u8::try_from(height).expect("small test height")
    }

    fn block(block_id: u64, hash_byte: u8) -> Block {
        Block {
            header: BlockHeader {
                block_id,
                prev_block_hash: HashType([id_byte(block_id.saturating_sub(1)); 32]),
                hash: HashType([hash_byte; 32]),
                timestamp: 1_850_000_000_000 + block_id,
            },
            body: BlockBody {
                transactions: Vec::new(),
                receipts: Vec::new(),
            },
            bedrock_status: BedrockStatus::Finalized,
        }
    }

    /// A transaction the sequencer scan found in the block of that height.
    fn found(height: u64, transaction_byte: u8, succeeded: bool) -> FoundTransaction {
        FoundTransaction {
            facts: ObservedTransactionFacts::new(
                TransactionId::from_bytes([transaction_byte; 32]),
                ExactTransactionBytes::new(vec![transaction_byte]).expect("bytes"),
                ChainPosition::new(Hex32::from_bytes([id_byte(height); 32]), height, 0),
                AccountIds::new(vec![Hex32::from_bytes([9; 32])]).expect("signers"),
                true,
                succeeded,
            ),
            ordered_account_ids: AccountIds::new(vec![Hex32::from_bytes([8; 32])])
                .expect("accounts"),
        }
    }

    /// The counterparty's pair as the sequencer has it: initialized in block
    /// 20, funded in block 22, the tip at 24 and the window fully scanned.
    fn included_pair() -> PairScan {
        PairScan {
            tip: ChainTip::new(Hex32::from_bytes([24; 32]), 24),
            initialization: Some(found(20, 1, true)),
            funding: Some(found(22, 2, true)),
            fully_covered: true,
        }
    }

    fn reported(scan: &PairScan) -> (Option<u64>, Option<u64>, bool) {
        (
            scan.initialization
                .as_ref()
                .map(|found| found.facts.position.height),
            scan.funding
                .as_ref()
                .map(|found| found.facts.position.height),
            scan.fully_covered,
        )
    }

    // R1 (Logos review #103 item 8): the Maker selling Zcash for the Taker's
    // LEZ must not fund on a LEZ lock the indexer has not finalized. Its
    // discovery reads the sequencer, so what the sequencer included and the
    // indexer has not finalized is reported pending: never found, never absent.
    #[tokio::test]
    async fn a_counterparty_pair_the_indexer_cannot_vouch_for_is_pending() {
        let mut scan = included_pair();
        withhold_unfinalized(&Indexer::cut(), &mut scan).await;
        assert_eq!(reported(&scan), (None, None, false), "indexer unreachable");

        let mut scan = included_pair();
        withhold_unfinalized(&Indexer::finalized_through(19), &mut scan).await;
        assert_eq!(
            reported(&scan),
            (None, None, false),
            "neither block finalized"
        );

        let mut scan = included_pair();
        withhold_unfinalized(&Indexer::finalized_through(21), &mut scan).await;
        assert_eq!(
            reported(&scan),
            (Some(20), None, false),
            "only the initialization finalized"
        );

        let mut forked = Indexer::finalized_through(23);
        forked.blocks.insert(22, block(22, 0xee));
        let mut scan = included_pair();
        withhold_unfinalized(&forked, &mut scan).await;
        assert_eq!(
            reported(&scan),
            (Some(20), None, false),
            "the indexer finalized another block 22"
        );
    }

    #[tokio::test]
    async fn a_counterparty_pair_the_indexer_finalized_is_found() {
        let mut scan = included_pair();
        withhold_unfinalized(&Indexer::finalized_through(22), &mut scan).await;
        assert_eq!(reported(&scan), (Some(20), Some(22), true));

        let mut empty = PairScan {
            initialization: None,
            funding: None,
            ..included_pair()
        };
        withhold_unfinalized(&Indexer::cut(), &mut empty).await;
        assert_eq!(
            reported(&empty),
            (None, None, true),
            "nothing found needs no finality"
        );
    }

    // A later, higher tip is one view with the pinned one only while the block
    // at the pinned height is still the pinned block (issue 149).
    #[test]
    fn a_later_tip_extends_the_pinned_one_only_while_the_pinned_block_stays() {
        let pinned = ChainTip::new(Hex32::from_bytes([0x51; 32]), 40);
        assert!(pinned_block_still_canonical(pinned, 40, [0x51; 32]));
        assert!(
            !pinned_block_still_canonical(pinned, 40, [0x52; 32]),
            "pinned block replaced"
        );
        assert!(
            !pinned_block_still_canonical(pinned, 41, [0x51; 32]),
            "a block from another height"
        );
    }

    // A discovery slot answers with an applied match; a reverted one only
    // when nothing applied (a role-signed step may be planned again after a
    // revert); two applied matches are ambiguous.
    #[test]
    fn a_discovery_slot_prefers_an_applied_match_over_a_reverted_one() {
        let mut slot = Slot::default();
        slot.add(found(20, 1, false)).unwrap();
        slot.add(found(21, 2, true)).unwrap();
        slot.add(found(22, 3, false)).unwrap();
        let answer = slot.resolve().unwrap();
        assert!(answer.succeeded());
        assert_eq!(answer.facts.position.height, 21);

        let mut reverted = Slot::default();
        reverted.add(found(20, 1, false)).unwrap();
        reverted.add(found(22, 3, false)).unwrap();
        let answer = reverted.resolve().unwrap();
        assert!(!answer.succeeded());
        assert_eq!(answer.facts.position.height, 22, "the last revert");

        let mut ambiguous = Slot::default();
        ambiguous.add(found(20, 1, true)).unwrap();
        assert_eq!(
            ambiguous.add(found(21, 2, true)).unwrap_err(),
            BridgeRuntimeError::AmbiguousDiscovery
        );
    }

    #[test]
    fn every_observation_error_keeps_its_class() {
        for (observed, expected) in [
            (ObservationError::Planner, BridgeRuntimeError::Planner),
            (
                ObservationError::Unavailable,
                BridgeRuntimeError::Unavailable,
            ),
            (ObservationError::MovingTip, BridgeRuntimeError::MovingTip),
            (
                ObservationError::InvalidObservation,
                BridgeRuntimeError::InvalidObservation,
            ),
            (
                ObservationError::AmbiguousDiscovery,
                BridgeRuntimeError::AmbiguousDiscovery,
            ),
            (
                ObservationError::ConflictingDiscovery,
                BridgeRuntimeError::ConflictingDiscovery,
            ),
            (ObservationError::Reverted, BridgeRuntimeError::Reverted),
        ] {
            assert_eq!(BridgeRuntimeError::from(observed), expected);
        }
        assert_eq!(
            BridgeRuntimeError::from(RuntimeBoundaryError::WrongZone),
            BridgeRuntimeError::Planner
        );
        assert_eq!(
            BridgeRuntimeError::from(RuntimeBoundaryError::EscrowProgramMutable),
            BridgeRuntimeError::Planner
        );
    }
}
