//! Finalized classification of the native-XMR (v3) escrow's effects through
//! the LEZ v0.4.1 indexer.
//!
//! Every effect is one transaction to the swap's escrow actor. The
//! initialization, funding, claim authorization and punishment are
//! role-signed (depositor, depositor, depositor, claimant); the claim and the
//! refund are signed by their aggregate key at nonce 0 and must be the
//! transcripts the terms commit to (`claim_message_hash`,
//! `refund_message_hash`: the aggregate-signed digests in the descriptor's
//! zone). An effect is found only when its receipt says success and the
//! escrow account's state after its block is the one it leaves; an included
//! effect that reverted is reported as reverted.

use std::sync::Arc;

use indexer_service_protocol::{Block, Transaction as IndexedTransaction};
use lee::{AccountId, public_transaction::Message};
use lez_bridge_protocol::{
    AccountIds, AggregateBip340Signature, ChainClock, ClassifyFinalizedNativeXmrEffectV3Request,
    ClassifyFinalizedNativeXmrEffectV3Result, DiscoveryWindow, FinalizedNativeXmrEffectFactsV3,
    FinalizedNativeXmrScanOutcomeV3, FinalizedNativeXmrTransactionTargetV3,
    FinalizedNativeXmrUnavailableReasonV3, Hex32, NativeCustodyFacts, RuntimeDescriptor,
    XmrNativeEffectV3, XmrNativeEscrowMetadataFactsV3, XmrNativeEscrowStateV3,
    XmrNativeEscrowTermsV3, XmrNativeInstructionFactsV3,
};
use lez_escrow::{
    ClaimAuthority, ESCROW_STATE_VERSION, EscrowState, EscrowStatus, Message as EscrowMessage,
    WITNESSED_FEE_BUDGET,
};

use crate::{
    NativeEscrowPlanner, NativePrepareError, decode_prepared_for_signer, descriptor_zone,
    finalized_claim_observation::{
        FinalizedEscrow, FinalizedIndexerApi, IncludedTransaction, Matches, ObservationError,
        Scan as Matched, account, block_clock, escrow_message_to, is_role_signed,
        read_escrow_at_block, read_finalized_block, read_finalized_run, receipted_public,
        require_genesis,
    },
    native_prepare::xmr_claim_partial_matches_terms,
    transactions::{EscrowAddress, aggregate_signed_digest, aggregate_witness, message_hash},
};

enum ClassifiedFailure {
    Outcome(FinalizedNativeXmrUnavailableReasonV3),
    Runtime(ObservationError),
}

type Classified<T> = Result<T, ClassifiedFailure>;

const INVALID: ClassifiedFailure = ClassifiedFailure::Runtime(ObservationError::InvalidObservation);

fn finality_failure(error: ObservationError) -> ClassifiedFailure {
    match error {
        ObservationError::MovingTip => {
            ClassifiedFailure::Outcome(FinalizedNativeXmrUnavailableReasonV3::MovingTip)
        }
        ObservationError::Unavailable => {
            ClassifiedFailure::Outcome(FinalizedNativeXmrUnavailableReasonV3::FinalityUnavailable)
        }
        error => ClassifiedFailure::Runtime(error),
    }
}

fn history_failure(error: ObservationError) -> ClassifiedFailure {
    match error {
        ObservationError::MovingTip => {
            ClassifiedFailure::Outcome(FinalizedNativeXmrUnavailableReasonV3::MovingTip)
        }
        ObservationError::Unavailable => {
            ClassifiedFailure::Outcome(FinalizedNativeXmrUnavailableReasonV3::HistoryUnavailable)
        }
        error => ClassifiedFailure::Runtime(error),
    }
}

/// The planner refused the request: a durable store that could not be read
/// decided nothing and is unavailable; anything else is a refusal.
fn planner_failure(error: NativePrepareError) -> ObservationError {
    match error {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        NativePrepareError::DurableReservation(
            crate::durable_reservation::DurableReservationError::Filesystem,
        ) => ObservationError::Unavailable,
        _ => ObservationError::Planner,
    }
}

struct StableXmrWindow {
    blocks: Vec<Block>,
    requested_end: u64,
    finalized_clock: ChainClock,
}

impl StableXmrWindow {
    fn block(&self, block_id: u64) -> Classified<&Block> {
        self.blocks
            .iter()
            .find(|block| block.header.block_id == block_id)
            .ok_or(INVALID)
    }

    async fn confirm_block(
        &self,
        observer: &FinalizedNativeXmrEffectObserver,
        block_id: u64,
    ) -> Classified<()> {
        let expected = self.block(block_id)?;
        let reread = read_finalized_block(observer.indexer.as_ref(), block_id)
            .await
            .map_err(history_failure)?;
        if &reread != expected {
            return Err(ClassifiedFailure::Outcome(
                FinalizedNativeXmrUnavailableReasonV3::MovingTip,
            ));
        }
        Ok(())
    }

    async fn confirm_finalized_coverage(
        &self,
        observer: &FinalizedNativeXmrEffectObserver,
    ) -> Classified<()> {
        let finalized_tip = observer
            .indexer
            .last_finalized_block_id()
            .await
            .map_err(finality_failure)?
            .ok_or(ClassifiedFailure::Outcome(
                FinalizedNativeXmrUnavailableReasonV3::FinalityUnavailable,
            ))?;
        if finalized_tip < self.requested_end {
            return Err(ClassifiedFailure::Outcome(
                FinalizedNativeXmrUnavailableReasonV3::FinalityUnavailable,
            ));
        }
        self.confirm_block(observer, self.requested_end).await
    }

    /// Confirms the containing block and the window's coverage again.
    async fn confirm(
        &self,
        observer: &FinalizedNativeXmrEffectObserver,
        block_id: u64,
    ) -> Classified<()> {
        self.confirm_block(observer, block_id).await?;
        self.confirm_finalized_coverage(observer).await
    }
}

struct EffectCandidate {
    included: IncludedTransaction,
    instruction: XmrNativeInstructionFactsV3,
    aggregate_signature: Option<AggregateBip340Signature>,
    signer: Hex32,
    effect_window_valid: bool,
}

enum Scan {
    Found(Box<EffectCandidate>, Box<StableXmrWindow>),
    Reverted(Box<EffectCandidate>, Box<StableXmrWindow>),
    Missing(Box<StableXmrWindow>),
}

/// Read-only finalized classifier for durable and counterparty native-XMR effects.
#[derive(Debug)]
pub struct FinalizedNativeXmrEffectObserver {
    planner: Arc<NativeEscrowPlanner>,
    indexer: Arc<dyn FinalizedIndexerApi>,
}

impl FinalizedNativeXmrEffectObserver {
    /// Binds one planner (the role's owned effects and terms checks) to a
    /// finalized indexer.
    #[must_use]
    pub fn new(planner: Arc<NativeEscrowPlanner>, indexer: Arc<dyn FinalizedIndexerApi>) -> Self {
        Self { planner, indexer }
    }

    /// Classifies one effect in a fixed finalized window: found, reverted,
    /// absent, uncertain, or unavailable with its reason.
    ///
    /// # Errors
    ///
    /// Fails closed on role/runtime/terms drift and on malformed or
    /// contradictory finalized facts; finality that cannot be established is
    /// an `Unavailable` outcome, not an error.
    pub async fn classify(
        &self,
        request: &ClassifyFinalizedNativeXmrEffectV3Request,
    ) -> Result<ClassifyFinalizedNativeXmrEffectV3Result, ObservationError> {
        self.validate_request(request)?;
        match self.classify_outcome(request).await {
            Ok(outcome) => Self::result(request, outcome),
            Err(ClassifiedFailure::Outcome(reason)) => Self::result(
                request,
                FinalizedNativeXmrScanOutcomeV3::unavailable(reason),
            ),
            Err(ClassifiedFailure::Runtime(error)) => Err(error),
        }
    }

    fn validate_request(
        &self,
        request: &ClassifyFinalizedNativeXmrEffectV3Request,
    ) -> Result<(), ObservationError> {
        self.planner
            .validate_xmr_terms_v3_binding(&request.context, &request.runtime, &request.terms)
            .map_err(planner_failure)?;
        match &request.target {
            FinalizedNativeXmrTransactionTargetV3::Exact { transaction } => {
                self.planner.validate_owned_xmr_effect_v3(
                    &request.context,
                    &request.runtime,
                    &request.terms,
                    request.effect,
                    transaction,
                )
            }
            FinalizedNativeXmrTransactionTargetV3::DiscoverByTerms {} => {
                self.planner.validate_xmr_effect_discovery_v3(
                    &request.context,
                    &request.runtime,
                    &request.terms,
                    request.effect,
                )
            }
        }
        .map_err(planner_failure)
    }

    async fn classify_outcome(
        &self,
        request: &ClassifyFinalizedNativeXmrEffectV3Request,
    ) -> Classified<FinalizedNativeXmrScanOutcomeV3> {
        match self.scan_effect(request).await? {
            Scan::Found(candidate, stable) => {
                let block_id = candidate.included.header.block_id;
                if let Some(excluding_state) = terminal_state_excluding(request.effect)
                    && self
                        .terminal_state_at_candidate_and_end(
                            &request.terms,
                            block_id,
                            stable.requested_end,
                            excluding_state,
                        )
                        .await?
                {
                    stable.confirm(self, block_id).await?;
                    return Ok(FinalizedNativeXmrScanOutcomeV3::absent(
                        stable.finalized_clock,
                        request.window,
                    ));
                }
                if !candidate.effect_window_valid {
                    return Err(INVALID);
                }
                let (metadata, custody) = self
                    .read_effect_state(&request.terms, request.effect, block_id)
                    .await?;
                stable.confirm(self, block_id).await?;
                let EffectCandidate {
                    included,
                    instruction,
                    aggregate_signature,
                    signer,
                    ..
                } = *candidate;
                let facts = FinalizedNativeXmrEffectFactsV3::new(
                    included
                        .facts(vec![signer])
                        .map_err(ClassifiedFailure::Runtime)?,
                    instruction,
                    aggregate_signature,
                    included.containing_block(),
                    metadata,
                    custody,
                );
                Ok(FinalizedNativeXmrScanOutcomeV3::found(
                    stable.finalized_clock,
                    request.window,
                    facts,
                ))
            }
            Scan::Reverted(candidate, stable) => {
                stable
                    .confirm(self, candidate.included.header.block_id)
                    .await?;
                Ok(FinalizedNativeXmrScanOutcomeV3::reverted(
                    stable.finalized_clock,
                    request.window,
                    candidate.included.transaction_id(),
                    candidate.included.position(),
                ))
            }
            Scan::Missing(stable) => {
                let state = self
                    .validate_missing_state(&request.terms, stable.requested_end)
                    .await?;
                stable.confirm_finalized_coverage(self).await?;
                Ok(
                    if terminal_state_excluding(request.effect)
                        .is_some_and(|excluding| state == Some(excluding))
                    {
                        FinalizedNativeXmrScanOutcomeV3::absent(
                            stable.finalized_clock,
                            request.window,
                        )
                    } else {
                        FinalizedNativeXmrScanOutcomeV3::uncertain(
                            stable.finalized_clock,
                            request.window,
                        )
                    },
                )
            }
        }
    }

    fn result(
        request: &ClassifyFinalizedNativeXmrEffectV3Request,
        outcome: FinalizedNativeXmrScanOutcomeV3,
    ) -> Result<ClassifyFinalizedNativeXmrEffectV3Result, ObservationError> {
        ClassifyFinalizedNativeXmrEffectV3Result::new(
            request.context.clone(),
            request.terms,
            request.effect,
            request.target.clone(),
            outcome,
        )
        .map_err(|_| ObservationError::InvalidObservation)
    }

    async fn scan_effect(
        &self,
        request: &ClassifyFinalizedNativeXmrEffectV3Request,
    ) -> Classified<Scan> {
        require_genesis(self.indexer.as_ref(), request.runtime.genesis_block_hash)
            .await
            .map_err(history_failure)?;
        let stable = self.read_window(request.window).await?;
        let address = escrow_address(&request.terms);
        let mut matches = Matches::default();
        for block in &stable.blocks {
            for (index, indexed) in block.body.transactions.iter().enumerate() {
                match &request.target {
                    FinalizedNativeXmrTransactionTargetV3::Exact { transaction } => {
                        if indexed.hash().0 != *transaction.transaction_id.as_bytes() {
                            continue;
                        }
                        let IndexedTransaction::Public(public) = indexed else {
                            return Err(INVALID);
                        };
                        let included = IncludedTransaction::read(block, index, public)
                            .map_err(ClassifiedFailure::Runtime)?;
                        if &included.prepared != transaction {
                            return Err(INVALID);
                        }
                        effect_candidate(
                            &request.runtime,
                            &request.terms,
                            request.effect,
                            &included,
                        )?;
                        matches.add(included).map_err(|_| {
                            ClassifiedFailure::Outcome(
                                FinalizedNativeXmrUnavailableReasonV3::ConflictingMatches,
                            )
                        })?;
                    }
                    FinalizedNativeXmrTransactionTargetV3::DiscoverByTerms {} => {
                        let Some(public) = receipted_public(block, index, indexed)
                            .map_err(ClassifiedFailure::Runtime)?
                        else {
                            continue;
                        };
                        let included = IncludedTransaction::read(block, index, public)
                            .map_err(ClassifiedFailure::Runtime)?;
                        if !escrow_message_to(&included.transaction, address)
                            .is_some_and(|message| is_effect_message(request.effect, &message))
                        {
                            continue;
                        }
                        match effect_candidate(
                            &request.runtime,
                            &request.terms,
                            request.effect,
                            &included,
                        ) {
                            Ok(_) => matches.add(included).map_err(|_| {
                                ClassifiedFailure::Outcome(
                                    FinalizedNativeXmrUnavailableReasonV3::ConflictingMatches,
                                )
                            })?,
                            // A reverted transaction of other bytes or of
                            // another signer changed nothing.
                            Err(_) if !included.succeeded => {}
                            Err(failure) => return Err(failure),
                        }
                    }
                }
            }
        }
        match matches.resolve() {
            Matched::Found(included) => {
                let candidate =
                    effect_candidate(&request.runtime, &request.terms, request.effect, &included)?;
                stable.confirm_block(self, included.header.block_id).await?;
                Ok(Scan::Found(Box::new(candidate), Box::new(stable)))
            }
            Matched::Reverted(included) => {
                let candidate =
                    effect_candidate(&request.runtime, &request.terms, request.effect, &included)?;
                Ok(Scan::Reverted(Box::new(candidate), Box::new(stable)))
            }
            Matched::None => Ok(Scan::Missing(Box::new(stable))),
        }
    }

    async fn read_window(&self, window: DiscoveryWindow) -> Classified<StableXmrWindow> {
        let finalized_tip = self
            .indexer
            .last_finalized_block_id()
            .await
            .map_err(finality_failure)?
            .ok_or(ClassifiedFailure::Outcome(
                FinalizedNativeXmrUnavailableReasonV3::FinalityUnavailable,
            ))?;
        let requested_end = window
            .start_height()
            .checked_add(u64::from(window.max_blocks().saturating_sub(1)))
            .ok_or(INVALID)?;
        if requested_end > finalized_tip {
            return Err(ClassifiedFailure::Outcome(
                FinalizedNativeXmrUnavailableReasonV3::FinalityUnavailable,
            ));
        }
        let blocks = read_finalized_run(
            self.indexer.as_ref(),
            window.start_height(),
            requested_end,
            None,
        )
        .await
        .map_err(history_failure)?;
        let requested_end_block = blocks.last().ok_or(INVALID)?;
        let confirmed_end = read_finalized_block(self.indexer.as_ref(), requested_end)
            .await
            .map_err(history_failure)?;
        if &confirmed_end != requested_end_block {
            return Err(ClassifiedFailure::Outcome(
                FinalizedNativeXmrUnavailableReasonV3::MovingTip,
            ));
        }
        Ok(StableXmrWindow {
            finalized_clock: block_clock(&requested_end_block.header),
            blocks,
            requested_end,
        })
    }

    async fn read_escrow(
        &self,
        terms: &XmrNativeEscrowTermsV3,
        block_id: u64,
    ) -> Classified<FinalizedEscrow> {
        read_escrow_at_block(self.indexer.as_ref(), escrow_address(terms), block_id)
            .await
            .map_err(history_failure)
    }

    async fn read_effect_state(
        &self,
        terms: &XmrNativeEscrowTermsV3,
        effect: XmrNativeEffectV3,
        block_id: u64,
    ) -> Classified<(XmrNativeEscrowMetadataFactsV3, NativeCustodyFacts)> {
        let input = terms.to_input();
        let escrow = self.read_escrow(terms, block_id).await?;
        let (expected_state, minimum_balance) = match effect {
            XmrNativeEffectV3::Initialize => (XmrNativeEscrowStateV3::Empty, 0),
            XmrNativeEffectV3::Fund => (XmrNativeEscrowStateV3::Funded, input.amount),
            XmrNativeEffectV3::AuthorizeClaim => {
                (XmrNativeEscrowStateV3::ClaimAuthorized, input.amount)
            }
            XmrNativeEffectV3::Claim | XmrNativeEffectV3::Punish => {
                (XmrNativeEscrowStateV3::Claimed, 0)
            }
            XmrNativeEffectV3::Refund => (XmrNativeEscrowStateV3::Refunded, 0),
        };
        let state = xmr_metadata_state(terms, escrow.state.as_ref().ok_or(INVALID)?)
            .map_err(ClassifiedFailure::Runtime)?;
        // At least: anyone can credit the escrow account (TM-0032), before an
        // ending as after it.
        if state != expected_state || escrow.balance < minimum_balance {
            return Err(INVALID);
        }
        Ok((
            XmrNativeEscrowMetadataFactsV3::from_terms(*terms, state),
            NativeCustodyFacts::new(
                input.custody_account_id,
                input.authenticated_transfer_program_id,
                escrow.balance,
            ),
        ))
    }

    /// The escrow's state after `block_id`, `None` before its initialization.
    async fn validate_missing_state(
        &self,
        terms: &XmrNativeEscrowTermsV3,
        block_id: u64,
    ) -> Classified<Option<XmrNativeEscrowStateV3>> {
        let input = terms.to_input();
        let escrow = self.read_escrow(terms, block_id).await?;
        let Some(state) = escrow.state.as_ref() else {
            return Ok(None);
        };
        let state = xmr_metadata_state(terms, state).map_err(ClassifiedFailure::Runtime)?;
        let minimum_balance = match state {
            XmrNativeEscrowStateV3::Empty
            | XmrNativeEscrowStateV3::Claimed
            | XmrNativeEscrowStateV3::Refunded => 0,
            XmrNativeEscrowStateV3::Funded | XmrNativeEscrowStateV3::ClaimAuthorized => {
                input.amount
            }
        };
        if escrow.balance < minimum_balance {
            return Err(INVALID);
        }
        Ok(Some(state))
    }

    async fn terminal_state_at_candidate_and_end(
        &self,
        terms: &XmrNativeEscrowTermsV3,
        candidate_block_id: u64,
        requested_end: u64,
        expected_state: XmrNativeEscrowStateV3,
    ) -> Classified<bool> {
        let candidate = self
            .validate_missing_state(terms, candidate_block_id)
            .await?;
        if candidate != Some(expected_state) {
            return Ok(false);
        }
        let end = if candidate_block_id == requested_end {
            candidate
        } else {
            self.validate_missing_state(terms, requested_end).await?
        };
        Ok(end == Some(expected_state))
    }
}

fn escrow_address(terms: &XmrNativeEscrowTermsV3) -> EscrowAddress {
    let input = terms.to_input();
    EscrowAddress::new(account(input.escrow_program_id), *input.swap_id.as_bytes())
}

/// Whether an escrow message is this effect's message (any swap, any field).
const fn is_effect_message(effect: XmrNativeEffectV3, message: &EscrowMessage) -> bool {
    matches!(
        (effect, message),
        (
            XmrNativeEffectV3::Initialize,
            EscrowMessage::InitializeNativeXmr { .. }
        ) | (XmrNativeEffectV3::Fund, EscrowMessage::FundNative { .. })
            | (
                XmrNativeEffectV3::AuthorizeClaim,
                EscrowMessage::AuthorizeNativeXmrClaim { .. }
            )
            | (
                XmrNativeEffectV3::Claim,
                EscrowMessage::ClaimNativeXmr { .. }
            )
            | (
                XmrNativeEffectV3::Refund,
                EscrowMessage::RefundNativeXmr { .. }
            )
            | (
                XmrNativeEffectV3::Punish,
                EscrowMessage::PunishNativeXmr { .. }
            )
    )
}

/// The role-signed message of `effect` at `nonce`, or `None` for an
/// aggregate-signed effect. The authorization carries the published claim
/// partial.
fn role_signed_message(
    terms: &XmrNativeEscrowTermsV3,
    effect: XmrNativeEffectV3,
    claim_partial: [u8; 32],
    nonce: u128,
) -> Option<Message> {
    let input = terms.to_input();
    let address = escrow_address(terms);
    let depositor = account(input.depositor_account_id);
    let claimant = account(input.claimant_account_id);
    let claim_key = *input.claim_aggregate_x_only_public_key.as_bytes();
    let refund_key = *input.refund_aggregate_x_only_public_key.as_bytes();
    Some(match effect {
        XmrNativeEffectV3::Initialize => address.initialize(
            &EscrowMessage::InitializeNativeXmr {
                swap_id: *input.swap_id.as_bytes(),
                terms_hash: *input.activation_commitment.as_bytes(),
                claim_aggregate_x_only_public_key: claim_key,
                refund_aggregate_x_only_public_key: refund_key,
                maker_dleq_transcript_commitment: *input
                    .maker_dleq_transcript_commitment
                    .as_bytes(),
                taker_dleq_transcript_commitment: *input
                    .taker_dleq_transcript_commitment
                    .as_bytes(),
                claim_partial_context_binding: *input.claim_partial_context_binding.as_bytes(),
                claim_partial_commitment: *input.claim_partial_commitment.as_bytes(),
                depositor,
                claimant,
                amount: input.amount,
                refund_at: input.refund_at_ms,
                punish_at: input.punish_at_ms,
                claim_fee_budget: WITNESSED_FEE_BUDGET,
                refund_fee_budget: WITNESSED_FEE_BUDGET,
            },
            depositor,
            nonce,
        ),
        XmrNativeEffectV3::Fund => address.fund(depositor, nonce, &[claim_key, refund_key]),
        XmrNativeEffectV3::AuthorizeClaim => {
            address.authorize_xmr_claim(claim_partial, depositor, nonce)
        }
        XmrNativeEffectV3::Punish => address.punish_xmr(claimant, nonce),
        XmrNativeEffectV3::Claim | XmrNativeEffectV3::Refund => return None,
    })
}

/// Checks one included transaction as `effect` of `terms` and returns its
/// facts: the exact message the terms name (at the transaction's own nonce
/// for a role-signed effect), signed by the effect's signer in the
/// descriptor's zone; for the claim and the refund, the committed
/// aggregate-signed transcript.
fn effect_candidate(
    runtime: &RuntimeDescriptor,
    terms: &XmrNativeEscrowTermsV3,
    effect: XmrNativeEffectV3,
    included: &IncludedTransaction,
) -> Classified<EffectCandidate> {
    let input = terms.to_input();
    let zone = descriptor_zone(runtime);
    let message = included.transaction.message();
    let block_timestamp = included.header.timestamp;
    // Tag 16 is valid from R with no end, tag 17 from P (ADR 0218).
    let effect_window_valid = !((effect == XmrNativeEffectV3::Refund
        && block_timestamp < input.refund_at_ms)
        || (effect == XmrNativeEffectV3::Punish && block_timestamp < input.punish_at_ms));
    let published_claim_partial = if effect == XmrNativeEffectV3::AuthorizeClaim {
        let Some(EscrowMessage::AuthorizeNativeXmrClaim {
            swap_id,
            claim_partial,
        }) = escrow_message_to(&included.transaction, escrow_address(terms))
        else {
            return Err(INVALID);
        };
        if swap_id != *input.swap_id.as_bytes()
            || !xmr_claim_partial_matches_terms(terms, &claim_partial)
        {
            return Err(INVALID);
        }
        Some(Hex32::from_bytes(claim_partial))
    } else {
        None
    };
    let (signer, message_digest, aggregate_signature) = match effect {
        XmrNativeEffectV3::Claim | XmrNativeEffectV3::Refund => {
            aggregate_effect(terms, effect, &zone, included)?
        }
        _ => {
            let signer = if effect == XmrNativeEffectV3::Punish {
                input.claimant_account_id
            } else {
                input.depositor_account_id
            };
            let partial = published_claim_partial.map_or([0; 32], |partial| *partial.as_bytes());
            if !is_role_signed(included, account(signer), &zone, |nonce| {
                role_signed_message(terms, effect, partial, nonce)
                    .expect("a role-signed effect has a message")
            }) {
                return Err(INVALID);
            }
            (signer, message_hash(message), None)
        }
    };
    let instruction = XmrNativeInstructionFactsV3::new(
        effect,
        input.escrow_program_id,
        AccountIds::new(effect_accounts(terms, effect)).map_err(|_| INVALID)?,
        input.swap_id,
        Hex32::from_bytes(message_digest),
        published_claim_partial,
    )
    .map_err(|_| INVALID)?;
    Ok(EffectCandidate {
        included: included.clone(),
        instruction,
        aggregate_signature,
        signer,
        effect_window_valid,
    })
}

/// The signer, signed digest and signature of an aggregate-signed effect
/// (the claim or the refund): the committed transcript, completed by its
/// aggregate key in `zone`.
fn aggregate_effect(
    terms: &XmrNativeEscrowTermsV3,
    effect: XmrNativeEffectV3,
    zone: &[u8; 32],
    included: &IncludedTransaction,
) -> Classified<(Hex32, [u8; 32], Option<AggregateBip340Signature>)> {
    let input = terms.to_input();
    let message = included.transaction.message();
    let (key, committed, recipient, ending) = if effect == XmrNativeEffectV3::Claim {
        (
            input.claim_aggregate_x_only_public_key,
            input.claim_message_hash,
            input.claimant_account_id,
            EscrowMessage::ClaimNativeXmr {
                swap_id: *input.swap_id.as_bytes(),
            },
        )
    } else {
        (
            input.refund_aggregate_x_only_public_key,
            input.refund_message_hash,
            input.depositor_account_id,
            EscrowMessage::RefundNativeXmr {
                swap_id: *input.swap_id.as_bytes(),
            },
        )
    };
    let key = *key.as_bytes();
    let expected = escrow_address(terms).aggregate_ending(&ending, &key, account(recipient));
    let digest = aggregate_signed_digest(&expected, zone, &key);
    let signer = lez_escrow::witnessed_account_id(&key);
    if message != &expected
        || digest != *committed.as_bytes()
        || decode_prepared_for_signer(&included.prepared, signer, zone).is_err()
    {
        return Err(INVALID);
    }
    let [entry] = included.transaction.witness_set().entries() else {
        return Err(INVALID);
    };
    let signature: [u8; 64] = entry
        .auth_data
        .get(33..97)
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or(INVALID)?;
    if included.transaction.witness_set() != &aggregate_witness(&key, &signature) {
        return Err(INVALID);
    }
    Ok((
        hex(signer),
        digest,
        Some(AggregateBip340Signature::from_bytes(signature)),
    ))
}

fn hex(account_id: AccountId) -> Hex32 {
    Hex32::from_bytes(account_id.into_value())
}

/// The role-ordered accounts the protocol names for `effect`.
fn effect_accounts(terms: &XmrNativeEscrowTermsV3, effect: XmrNativeEffectV3) -> Vec<Hex32> {
    let input = terms.to_input();
    match effect {
        XmrNativeEffectV3::Initialize => vec![
            input.metadata_account_id,
            input.custody_account_id,
            input.depositor_account_id,
            input.claimant_account_id,
            input.claim_authority_account_id,
            input.refund_authority_account_id,
        ],
        XmrNativeEffectV3::Fund => vec![
            input.metadata_account_id,
            input.custody_account_id,
            input.depositor_account_id,
        ],
        XmrNativeEffectV3::AuthorizeClaim => {
            vec![input.metadata_account_id, input.depositor_account_id]
        }
        XmrNativeEffectV3::Claim => vec![
            input.metadata_account_id,
            input.custody_account_id,
            input.claimant_account_id,
            input.claim_authority_account_id,
        ],
        XmrNativeEffectV3::Refund => vec![
            input.metadata_account_id,
            input.custody_account_id,
            input.depositor_account_id,
            input.refund_authority_account_id,
        ],
        XmrNativeEffectV3::Punish => vec![
            input.metadata_account_id,
            input.custody_account_id,
            input.claimant_account_id,
        ],
    }
}

const fn terminal_state_excluding(effect: XmrNativeEffectV3) -> Option<XmrNativeEscrowStateV3> {
    match effect {
        XmrNativeEffectV3::Refund => Some(XmrNativeEscrowStateV3::Claimed),
        XmrNativeEffectV3::Punish => Some(XmrNativeEscrowStateV3::Refunded),
        XmrNativeEffectV3::Initialize
        | XmrNativeEffectV3::Fund
        | XmrNativeEffectV3::AuthorizeClaim
        | XmrNativeEffectV3::Claim => None,
    }
}

/// The state of one XMR-native escrow, after every bound field of its
/// escrow state is checked against `terms`: version, swap, activation
/// commitment, both aggregate keys and accounts, both DLEQ commitments, the
/// claim-partial binding and commitment, the punish time, both fee budgets
/// (the constant [`WITNESSED_FEE_BUDGET`]), depositor, claimant, amount and
/// refund time.
pub(crate) fn xmr_metadata_state(
    terms: &XmrNativeEscrowTermsV3,
    state: &EscrowState,
) -> Result<XmrNativeEscrowStateV3, ObservationError> {
    let input = terms.to_input();
    let expected_authority = ClaimAuthority::XmrDualAdaptor {
        claim_aggregate_x_only_public_key: *input.claim_aggregate_x_only_public_key.as_bytes(),
        claim_aggregate_account_id: account(input.claim_authority_account_id),
        refund_aggregate_x_only_public_key: *input.refund_aggregate_x_only_public_key.as_bytes(),
        refund_aggregate_account_id: account(input.refund_authority_account_id),
        maker_dleq_transcript_commitment: *input.maker_dleq_transcript_commitment.as_bytes(),
        taker_dleq_transcript_commitment: *input.taker_dleq_transcript_commitment.as_bytes(),
        claim_partial_context_binding: *input.claim_partial_context_binding.as_bytes(),
        claim_partial_commitment: *input.claim_partial_commitment.as_bytes(),
        punish_at: input.punish_at_ms,
        claim_fee_budget: WITNESSED_FEE_BUDGET,
        refund_fee_budget: WITNESSED_FEE_BUDGET,
    };
    if state.version != ESCROW_STATE_VERSION
        || state.swap_id != *input.swap_id.as_bytes()
        || state.terms_hash != *input.activation_commitment.as_bytes()
        || state.claim_authority != expected_authority
        || state.depositor != account(input.depositor_account_id)
        || state.claimant != account(input.claimant_account_id)
        || state.amount != input.amount
        || state.refund_at != input.refund_at_ms
    {
        return Err(ObservationError::InvalidObservation);
    }
    Ok(match state.status {
        EscrowStatus::Empty => XmrNativeEscrowStateV3::Empty,
        EscrowStatus::Funded => XmrNativeEscrowStateV3::Funded,
        EscrowStatus::XmrClaimAuthorized => XmrNativeEscrowStateV3::ClaimAuthorized,
        EscrowStatus::Claimed => XmrNativeEscrowStateV3::Claimed,
        EscrowStatus::Refunded => XmrNativeEscrowStateV3::Refunded,
    })
}
