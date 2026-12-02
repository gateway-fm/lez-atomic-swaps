//! Finalized classification of the v2 witnessed-asset (BTC) escrow's effects
//! through the LEZ v0.4.1 indexer.
//!
//! The asset is native only: one escrow account per swap carries the escrow
//! program's state and the custody (its native balance). The initialization
//! and the funding are role-signed by the depositor; the claim is the
//! aggregate-signed transcript of the request, checked in the descriptor's
//! zone; a refund may be sent by anyone from the refund time and pays the
//! depositor.
//!
//! An effect is found only when its receipt says success and the escrow
//! account's state after its block is the one the effect leaves (a funded
//! escrow: Funded, with the constant fee budget and a balance of at least
//! the amount). An included effect whose receipt says failure is reported as
//! reverted: terminal for its bytes. Absence is reported only for a complete
//! finalized window whose end state proves the effect has not happened;
//! anything else that is not found is uncertain or unavailable.

use std::{fmt, sync::Arc};

use indexer_service_protocol::Transaction as IndexedTransaction;
use lee::{AccountId, public_transaction::Message};
use lez_bridge_protocol::{
    AccountIds, AggregateBip340Signature, ChainClock, ChainPosition,
    ClassifyFinalizedWitnessedAssetClaimV2Request, ClassifyFinalizedWitnessedAssetClaimV2Result,
    ClassifyFinalizedWitnessedAssetFundingV2Request,
    ClassifyFinalizedWitnessedAssetFundingV2Result,
    ClassifyFinalizedWitnessedAssetInitializationV2Request,
    ClassifyFinalizedWitnessedAssetInitializationV2Result, DiscoveryWindow,
    FinalizedWitnessedAssetClaimFactsV2, FinalizedWitnessedAssetFundingFactsV2,
    FinalizedWitnessedAssetInitializationFactsV2, FinalizedWitnessedAssetTransactionTargetV2,
    FinalizedWitnessedAssetUnavailableReasonV2 as Reason, Hex32, NativeCustodyFacts,
    NativeRefundObservationTarget, ObserveWitnessedAssetRefundV2Request,
    ObserveWitnessedAssetRefundV2Result, PreparedTransaction, PreparedWitnessedClaim,
    RuntimeDescriptor, TransactionId, WitnessedAssetClaimInstructionFactsV2,
    WitnessedAssetCustodyFactsV2, WitnessedAssetEffectInstructionFactsV2,
    WitnessedAssetInitializationCustodyFactsV2, WitnessedAssetPrepareStepV2,
    WitnessedAssetRefundFoundFactsV2, WitnessedAssetRefundInstructionFactsV2,
    WitnessedAssetRefundObservationV2, WitnessedEscrowMetadataFacts, WitnessedNativeEscrowTerms,
};
use lez_escrow::{EscrowStatus, Message as EscrowMessage, witnessed_account_id};

use crate::{
    descriptor_zone,
    finalized_claim_observation::{
        FinalizedIndexerApi, IncludedTransaction, Matches, ObservationError, Scan,
        StableFinalizedWindow, account, escrow_message_to, exact_public, hex, is_role_signed,
        read_escrow_at_block, read_fixed_finalized_window, receipted_public, require_genesis,
        validate_witnessed_party, witnessed_address, witnessed_claim_message,
        witnessed_claim_signature, witnessed_escrow_facts, witnessed_funding,
        witnessed_initialization,
    },
};

/// The unavailable outcome a failure to read stable finalized history is;
/// every other failure stays an error.
fn unavailable(error: ObservationError) -> Result<Reason, ObservationError> {
    match error {
        ObservationError::MovingTip => Ok(Reason::MovingTip),
        ObservationError::Unavailable => Ok(Reason::HistoryUnavailable),
        error => Err(error),
    }
}

/// One effect of the witnessed escrow.
#[derive(Clone, Copy)]
enum Effect<'a> {
    Initialization,
    Funding,
    /// The claim of the request's transcript, whose exact message is
    /// `message`.
    Claim {
        message: &'a Message,
        claim: &'a PreparedWitnessedClaim,
    },
    Refund,
}

impl Effect<'_> {
    /// Whether an escrow message is this effect's message (any swap, any
    /// field).
    const fn is_message(self, message: &EscrowMessage) -> bool {
        matches!(
            (self, message),
            (
                Self::Initialization,
                EscrowMessage::InitializeNativeWitnessed { .. }
            ) | (Self::Funding, EscrowMessage::FundNative { .. })
                | (
                    Self::Claim { .. },
                    EscrowMessage::ClaimNativeWitnessed { .. }
                )
                | (Self::Refund, EscrowMessage::RefundNative { .. })
        )
    }
}

/// How the transactions of a stable finalized window answer one effect.
enum Scanned {
    Found(Box<IncludedTransaction>, Box<StableFinalizedWindow>),
    Reverted(Box<IncludedTransaction>, Box<StableFinalizedWindow>),
    Missing(Box<StableFinalizedWindow>),
    Unavailable(Reason),
}

/// A classification, before it is put into the request's result type.
enum Outcome<T> {
    Found(ChainClock, T),
    Absent(ChainClock),
    Uncertain(ChainClock),
    Reverted(ChainClock, TransactionId, ChainPosition),
    Unavailable(Reason),
}

const fn exact_target(
    target: &FinalizedWitnessedAssetTransactionTargetV2,
) -> Option<&PreparedTransaction> {
    match target {
        FinalizedWitnessedAssetTransactionTargetV2::Exact { transaction } => Some(transaction),
        FinalizedWitnessedAssetTransactionTargetV2::DiscoverByTerms {} => None,
    }
}

/// Stable finalized classifier of the v2 witnessed-asset escrow's effects.
pub struct FinalizedAssetObserver {
    runtime: RuntimeDescriptor,
    indexer: Arc<dyn FinalizedIndexerApi>,
}

impl fmt::Debug for FinalizedAssetObserver {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FinalizedAssetObserver")
            .field("runtime", &self.runtime)
            .finish_non_exhaustive()
    }
}

impl FinalizedAssetObserver {
    /// Binds one immutable actor/runtime identity to one read-only indexer source.
    #[must_use]
    pub fn new(runtime: RuntimeDescriptor, indexer: Arc<dyn FinalizedIndexerApi>) -> Self {
        Self { runtime, indexer }
    }

    /// Classifies the initialization (exact or discovered by terms) in a
    /// fixed finalized window: found (receipt success, escrow left Empty),
    /// reverted, absent (no escrow state at the window's end), uncertain, or
    /// unavailable with its reason.
    ///
    /// # Errors
    ///
    /// Fails closed on role/runtime/signer drift, an indexer of another
    /// genesis, exact bytes that are not the depositor's initialization in
    /// the descriptor's zone, a conflicting succeeded initialization of the
    /// same escrow, or a post-state other than the terms' Empty escrow.
    pub async fn classify_initialization(
        &self,
        request: &ClassifyFinalizedWitnessedAssetInitializationV2Request,
    ) -> Result<ClassifyFinalizedWitnessedAssetInitializationV2Result, ObservationError> {
        let terms = request.terms.asset().native();
        validate_witnessed_party(
            &self.runtime,
            &request.runtime,
            request.context.sidecar_role,
            terms,
        )?;
        let outcome = self
            .classify(
                terms,
                exact_target(&request.target),
                request.window,
                Effect::Initialization,
                async |included: &IncludedTransaction| {
                    self.initialization_facts(terms, included).await
                },
            )
            .await?;
        let (context, asset_terms, target) = (
            request.context.clone(),
            request.terms.clone(),
            request.target.clone(),
        );
        let window = request.window;
        match outcome {
            Outcome::Found(clock, facts) => {
                ClassifyFinalizedWitnessedAssetInitializationV2Result::found(
                    context,
                    asset_terms,
                    target,
                    clock,
                    window,
                    facts,
                )
            }
            Outcome::Absent(clock) => {
                ClassifyFinalizedWitnessedAssetInitializationV2Result::absent(
                    context,
                    asset_terms,
                    target,
                    clock,
                    window,
                )
            }
            Outcome::Uncertain(clock) => {
                ClassifyFinalizedWitnessedAssetInitializationV2Result::uncertain(
                    context,
                    asset_terms,
                    target,
                    clock,
                    window,
                )
            }
            Outcome::Reverted(clock, transaction_id, position) => {
                ClassifyFinalizedWitnessedAssetInitializationV2Result::reverted(
                    context,
                    asset_terms,
                    target,
                    clock,
                    window,
                    transaction_id,
                    position,
                )
            }
            Outcome::Unavailable(reason) => Ok(
                ClassifyFinalizedWitnessedAssetInitializationV2Result::unavailable(
                    context,
                    asset_terms,
                    target,
                    reason,
                ),
            ),
        }
        .map_err(|_| ObservationError::InvalidObservation)
    }

    /// Classifies the funding (exact or discovered by terms) in a fixed
    /// finalized window. Found needs a succeeded receipt and, after its
    /// block, the escrow Funded with the constant fee budget and a custody of
    /// at least the amount; absent needs the terms' Empty escrow at the
    /// window's end. A reverted funding by the depositor is reported as
    /// reverted; a reverted transaction of other bytes changed nothing.
    ///
    /// # Errors
    ///
    /// Fails closed as [`Self::classify_initialization`] does, for the
    /// funding.
    pub async fn classify_funding(
        &self,
        request: &ClassifyFinalizedWitnessedAssetFundingV2Request,
    ) -> Result<ClassifyFinalizedWitnessedAssetFundingV2Result, ObservationError> {
        let terms = request.terms.asset().native();
        validate_witnessed_party(
            &self.runtime,
            &request.runtime,
            request.context.sidecar_role,
            terms,
        )?;
        let outcome = self
            .classify(
                terms,
                exact_target(&request.target),
                request.window,
                Effect::Funding,
                async |included: &IncludedTransaction| self.funding_facts(terms, included).await,
            )
            .await?;
        let (context, asset_terms, target) = (
            request.context.clone(),
            request.terms.clone(),
            request.target.clone(),
        );
        let window = request.window;
        match outcome {
            Outcome::Found(clock, facts) => ClassifyFinalizedWitnessedAssetFundingV2Result::found(
                context,
                asset_terms,
                target,
                clock,
                window,
                facts,
            ),
            Outcome::Absent(clock) => ClassifyFinalizedWitnessedAssetFundingV2Result::absent(
                context,
                asset_terms,
                target,
                clock,
                window,
            ),
            Outcome::Uncertain(clock) => ClassifyFinalizedWitnessedAssetFundingV2Result::uncertain(
                context,
                asset_terms,
                target,
                clock,
                window,
            ),
            Outcome::Reverted(clock, transaction_id, position) => {
                ClassifyFinalizedWitnessedAssetFundingV2Result::reverted(
                    context,
                    asset_terms,
                    target,
                    clock,
                    window,
                    transaction_id,
                    position,
                )
            }
            Outcome::Unavailable(reason) => {
                Ok(ClassifyFinalizedWitnessedAssetFundingV2Result::unavailable(
                    context,
                    asset_terms,
                    target,
                    reason,
                ))
            }
        }
        .map_err(|_| ObservationError::InvalidObservation)
    }

    /// Classifies the claim of the request's aggregate-signed transcript
    /// (checked in the descriptor's zone) in a fixed finalized window. Found
    /// needs a succeeded receipt and the escrow left Claimed; absent needs
    /// the terms' funded escrow at the window's end. A reverted claim is
    /// reported as reverted: the aggregate account's only nonce is spent.
    ///
    /// # Errors
    ///
    /// Fails closed on role/runtime drift, a transcript that is not the
    /// terms' claim in the descriptor's zone, an indexer of another genesis,
    /// an included claim that is not the transcript completed by the
    /// aggregate key, a conflicting succeeded claim, or a post-state other
    /// than Claimed.
    pub async fn classify_claim(
        &self,
        request: &ClassifyFinalizedWitnessedAssetClaimV2Request,
    ) -> Result<ClassifyFinalizedWitnessedAssetClaimV2Result, ObservationError> {
        let terms = request.terms.asset().native();
        validate_witnessed_party(
            &self.runtime,
            &request.runtime,
            request.context.sidecar_role,
            terms,
        )?;
        let message = witnessed_claim_message(&self.runtime, terms, &request.claim)?;
        let effect = Effect::Claim {
            message: &message,
            claim: &request.claim,
        };
        let outcome = self
            .classify(
                terms,
                exact_target(&request.target),
                request.window,
                effect,
                async |included: &IncludedTransaction| {
                    self.claim_facts(terms, &request.claim, included).await
                },
            )
            .await?;
        let (context, asset_terms, claim, target) = (
            request.context.clone(),
            request.terms.clone(),
            request.claim.clone(),
            request.target.clone(),
        );
        let window = request.window;
        match outcome {
            Outcome::Found(clock, facts) => ClassifyFinalizedWitnessedAssetClaimV2Result::found(
                context,
                asset_terms,
                claim,
                target,
                clock,
                window,
                facts,
            ),
            Outcome::Absent(clock) => ClassifyFinalizedWitnessedAssetClaimV2Result::absent(
                context,
                asset_terms,
                claim,
                target,
                clock,
                window,
            ),
            Outcome::Uncertain(clock) => ClassifyFinalizedWitnessedAssetClaimV2Result::uncertain(
                context,
                asset_terms,
                claim,
                target,
                clock,
                window,
            ),
            Outcome::Reverted(clock, transaction_id, position) => {
                ClassifyFinalizedWitnessedAssetClaimV2Result::reverted(
                    context,
                    asset_terms,
                    claim,
                    target,
                    clock,
                    window,
                    transaction_id,
                    position,
                )
            }
            Outcome::Unavailable(reason) => {
                Ok(ClassifyFinalizedWitnessedAssetClaimV2Result::unavailable(
                    context,
                    asset_terms,
                    claim,
                    target,
                    reason,
                ))
            }
        }
        .map_err(|_| ObservationError::InvalidObservation)
    }

    /// Observes the escrow's finalized state and, when asked, its refund.
    ///
    /// Anyone may send the refund. A succeeded refund (included at or after
    /// the refund time) is found; a reverted refund by the depositor is
    /// reported as reverted, while a reverted refund of anyone else changed
    /// nothing. A miss of an exact refund is pending, never absence; a
    /// window that is not stable leaves the refund unknown and reports the
    /// latest finalized state.
    ///
    /// # Errors
    ///
    /// Fails closed on role/runtime drift, an indexer of another genesis, a
    /// conflicting succeeded refund, a refund other than the exact one asked
    /// for, or an escrow state other than the terms'.
    pub async fn observe_refund(
        &self,
        request: &ObserveWitnessedAssetRefundV2Request,
    ) -> Result<ObserveWitnessedAssetRefundV2Result, ObservationError> {
        let terms = request.terms.asset().native();
        validate_witnessed_party(
            &self.runtime,
            &request.runtime,
            request.context.sidecar_role,
            terms,
        )?;
        let (window, exact_id) = match request.target {
            NativeRefundObservationTarget::StateOnly => (None, None),
            NativeRefundObservationTarget::Exact {
                refund_transaction_id,
                window,
            } => (Some(window), Some(refund_transaction_id)),
            NativeRefundObservationTarget::DiscoverByTerms { window } => (Some(window), None),
        };
        let scanned = match window {
            None => None,
            Some(window) => Some(self.scan(terms, None, window, Effect::Refund).await?),
        };
        let (refund, stable) = match scanned {
            None => (WitnessedAssetRefundObservationV2::NotRequested, None),
            Some(Scanned::Unavailable(_)) => {
                (WitnessedAssetRefundObservationV2::UnknownOrPending, None)
            }
            Some(Scanned::Missing(stable)) => (
                if exact_id.is_some() {
                    // A bounded exact-ID miss cannot prove that no matching
                    // refund exists outside this window. Preserve
                    // uncertainty while still returning its stable state and
                    // clock for deadline-gated owner reconciliation.
                    WitnessedAssetRefundObservationV2::UnknownOrPending
                } else {
                    WitnessedAssetRefundObservationV2::Absent
                },
                Some(stable),
            ),
            Some(Scanned::Found(included, stable)) => {
                if exact_id.is_some_and(|expected| included.transaction_id() != expected) {
                    return Err(ObservationError::ConflictingDiscovery);
                }
                (
                    WitnessedAssetRefundObservationV2::found(self.refund_facts(terms, &included)?),
                    Some(stable),
                )
            }
            Some(Scanned::Reverted(included, stable)) => (
                if exact_id.is_some_and(|expected| included.transaction_id() != expected) {
                    // An earlier refund reverted; the exact one is not
                    // included in this window.
                    WitnessedAssetRefundObservationV2::UnknownOrPending
                } else {
                    WitnessedAssetRefundObservationV2::reverted(
                        included.transaction_id(),
                        included.position(),
                    )
                },
                Some(stable),
            ),
        };
        let (clock, metadata, custody, refund) = if let Some(stable) = stable {
            match self.state_at_stable_end(terms, &stable).await {
                Ok((clock, metadata, custody)) => (clock, metadata, custody, refund),
                Err(ObservationError::MovingTip | ObservationError::Unavailable) => {
                    let (clock, metadata, custody) = self.latest_state(terms).await?;
                    (
                        clock,
                        metadata,
                        custody,
                        WitnessedAssetRefundObservationV2::UnknownOrPending,
                    )
                }
                Err(error) => return Err(error),
            }
        } else {
            let (clock, metadata, custody) = self.latest_state(terms).await?;
            (clock, metadata, custody, refund)
        };
        ObserveWitnessedAssetRefundV2Result::new(
            request.context.clone(),
            request.terms.clone(),
            clock,
            metadata,
            custody,
            refund,
            clock,
        )
        .map_err(|_| ObservationError::InvalidObservation)
    }

    /// Scans the window for `effect` and completes the classification:
    /// `facts` builds the found facts from the escrow state at the found
    /// transaction's block, which is then confirmed again.
    async fn classify<T>(
        &self,
        terms: &WitnessedNativeEscrowTerms,
        exact: Option<&PreparedTransaction>,
        window: DiscoveryWindow,
        effect: Effect<'_>,
        facts: impl AsyncFnOnce(&IncludedTransaction) -> Result<T, ObservationError>,
    ) -> Result<Outcome<T>, ObservationError> {
        Ok(match self.scan(terms, exact, window, effect).await? {
            Scanned::Unavailable(reason) => Outcome::Unavailable(reason),
            Scanned::Found(included, stable) => {
                let facts = facts(&included).await?;
                if let Err(error) = stable
                    .confirm_block(self.indexer.as_ref(), included.header.block_id)
                    .await
                {
                    return Ok(Outcome::Unavailable(unavailable(error)?));
                }
                Outcome::Found(stable.finalized_clock, facts)
            }
            Scanned::Reverted(included, stable) => {
                if let Err(error) = stable
                    .confirm_block(self.indexer.as_ref(), included.header.block_id)
                    .await
                {
                    return Ok(Outcome::Unavailable(unavailable(error)?));
                }
                Outcome::Reverted(
                    stable.finalized_clock,
                    included.transaction_id(),
                    included.position(),
                )
            }
            Scanned::Missing(stable) => self.classify_missing(terms, effect, &stable).await?,
        })
    }

    /// A window without the effect proves its absence only when the escrow
    /// state at the window's end is the effect's exact predecessor state.
    async fn classify_missing<T>(
        &self,
        terms: &WitnessedNativeEscrowTerms,
        effect: Effect<'_>,
        stable: &StableFinalizedWindow,
    ) -> Result<Outcome<T>, ObservationError> {
        let clock = stable.requested_end_clock()?;
        let escrow = match read_escrow_at_block(
            self.indexer.as_ref(),
            witnessed_address(&self.runtime, terms),
            stable.requested_end,
        )
        .await
        {
            Ok(escrow) => escrow,
            Err(error) => return Ok(Outcome::Unavailable(unavailable(error)?)),
        };
        let predecessor = |status| witnessed_escrow_facts(&self.runtime, terms, &escrow, status);
        let proves_absence = match effect {
            Effect::Initialization => escrow.state.is_none(),
            Effect::Funding => predecessor(EscrowStatus::Empty).is_ok(),
            Effect::Claim { .. } => predecessor(EscrowStatus::Funded).is_ok(),
            Effect::Refund => false,
        };
        if !proves_absence {
            return Ok(Outcome::Uncertain(clock));
        }
        Ok(
            match stable.confirm_requested_end(self.indexer.as_ref()).await {
                Ok(()) => Outcome::Absent(clock),
                Err(error) => Outcome::Unavailable(unavailable(error)?),
            },
        )
    }

    /// Reads the whole window from an indexer of the descriptor's chain.
    async fn read_window(
        &self,
        window: DiscoveryWindow,
    ) -> Result<StableFinalizedWindow, ObservationError> {
        require_genesis(self.indexer.as_ref(), self.runtime.genesis_block_hash).await?;
        read_fixed_finalized_window(self.indexer.as_ref(), window).await
    }

    async fn scan(
        &self,
        terms: &WitnessedNativeEscrowTerms,
        exact: Option<&PreparedTransaction>,
        window: DiscoveryWindow,
        effect: Effect<'_>,
    ) -> Result<Scanned, ObservationError> {
        let stable = match self.read_window(window).await {
            Ok(stable) => stable,
            Err(error) => return Ok(Scanned::Unavailable(unavailable(error)?)),
        };
        let address = witnessed_address(&self.runtime, terms);
        let owner = match effect {
            Effect::Claim { .. } => {
                witnessed_account_id(terms.aggregate_x_only_public_key().as_bytes())
            }
            _ => account(terms.depositor_account_id()),
        };
        let mut matches = Matches::default();
        for block in &stable.blocks {
            for (index, transaction) in block.body.transactions.iter().enumerate() {
                let included = if let Some(expected) = exact {
                    let Some(public) = exact_public(transaction, expected.transaction_id)? else {
                        continue;
                    };
                    let included = IncludedTransaction::read(block, index, public)?;
                    if &included.prepared != expected
                        || self.signer(terms, effect, &included).is_none()
                    {
                        return Err(ObservationError::InvalidObservation);
                    }
                    included
                } else {
                    let Some(public) = receipted_public(block, index, transaction)? else {
                        continue;
                    };
                    let included = IncludedTransaction::read(block, index, public)?;
                    if !escrow_message_to(&included.transaction, address)
                        .is_some_and(|message| effect.is_message(&message))
                    {
                        continue;
                    }
                    match self.signer(terms, effect, &included) {
                        Some(signer) if included.succeeded || signer == owner => included,
                        None if included.succeeded => {
                            return Err(ObservationError::ConflictingDiscovery);
                        }
                        // A reverted transaction of other bytes or of
                        // another signer changed nothing.
                        Some(_) | None => continue,
                    }
                };
                if matches.add(included).is_err() {
                    return Ok(Scanned::Unavailable(Reason::ConflictingMatches));
                }
            }
        }
        Ok(match matches.resolve() {
            Scan::Found(included) => {
                if let Err(error) = stable
                    .confirm_block(self.indexer.as_ref(), included.header.block_id)
                    .await
                {
                    return Ok(Scanned::Unavailable(unavailable(error)?));
                }
                Scanned::Found(Box::new(included), Box::new(stable))
            }
            Scan::Reverted(included) => Scanned::Reverted(Box::new(included), Box::new(stable)),
            Scan::None => Scanned::Missing(Box::new(stable)),
        })
    }

    /// The signer of an included transaction when it is exactly `effect` of
    /// `terms`, signed in the descriptor's zone: the depositor's
    /// initialization or funding at its own nonce, the transcript completed
    /// by the aggregate key, or anyone's refund paying the depositor.
    fn signer(
        &self,
        terms: &WitnessedNativeEscrowTerms,
        effect: Effect<'_>,
        included: &IncludedTransaction,
    ) -> Option<AccountId> {
        let zone = descriptor_zone(&self.runtime);
        let depositor = account(terms.depositor_account_id());
        match effect {
            Effect::Initialization => is_role_signed(included, depositor, &zone, |nonce| {
                witnessed_initialization(&self.runtime, terms, nonce)
            })
            .then_some(depositor),
            Effect::Funding => is_role_signed(included, depositor, &zone, |nonce| {
                witnessed_funding(&self.runtime, terms, nonce)
            })
            .then_some(depositor),
            Effect::Claim { message, claim } => (included.transaction.message() == message
                && witnessed_claim_signature(&self.runtime, terms, claim, included).is_ok())
            .then(|| witnessed_account_id(terms.aggregate_x_only_public_key().as_bytes())),
            Effect::Refund => {
                let signer = *included.transaction.message().nonces.keys().next()?;
                is_role_signed(included, signer, &zone, |nonce| {
                    witnessed_address(&self.runtime, terms).refund(signer, depositor, nonce)
                })
                .then_some(signer)
            }
        }
    }

    /// The escrow account's facts after `block_id`, which must be the state
    /// `terms` leave in `status`.
    async fn escrow_facts(
        &self,
        terms: &WitnessedNativeEscrowTerms,
        block_id: u64,
        status: EscrowStatus,
    ) -> Result<(WitnessedEscrowMetadataFacts, NativeCustodyFacts), ObservationError> {
        let escrow = read_escrow_at_block(
            self.indexer.as_ref(),
            witnessed_address(&self.runtime, terms),
            block_id,
        )
        .await?;
        witnessed_escrow_facts(&self.runtime, terms, &escrow, status)
    }

    /// `[escrow, escrow, accounts...]`: the escrow account is both the
    /// metadata and the custody account.
    fn ordered_accounts(
        &self,
        terms: &WitnessedNativeEscrowTerms,
        accounts: &[Hex32],
    ) -> Result<AccountIds, ObservationError> {
        let escrow = hex(witnessed_address(&self.runtime, terms).account());
        AccountIds::new(
            [escrow, escrow]
                .into_iter()
                .chain(accounts.iter().copied())
                .collect(),
        )
        .map_err(|_| ObservationError::InvalidObservation)
    }

    async fn initialization_facts(
        &self,
        terms: &WitnessedNativeEscrowTerms,
        included: &IncludedTransaction,
    ) -> Result<FinalizedWitnessedAssetInitializationFactsV2, ObservationError> {
        let (metadata, custody) = self
            .escrow_facts(terms, included.header.block_id, EscrowStatus::Empty)
            .await?;
        Ok(FinalizedWitnessedAssetInitializationFactsV2::new(
            included.facts(vec![terms.depositor_account_id()])?,
            WitnessedAssetEffectInstructionFactsV2::new(
                WitnessedAssetPrepareStepV2::InitializeWitnessed,
                self.runtime.escrow_program_id,
                self.ordered_accounts(
                    terms,
                    &[
                        terms.depositor_account_id(),
                        terms.claimant_account_id(),
                        terms.aggregate_authority_account_id(),
                    ],
                )?,
                terms.swap_id(),
            ),
            included.containing_block(),
            metadata,
            WitnessedAssetInitializationCustodyFactsV2::native(custody),
        ))
    }

    async fn funding_facts(
        &self,
        terms: &WitnessedNativeEscrowTerms,
        included: &IncludedTransaction,
    ) -> Result<FinalizedWitnessedAssetFundingFactsV2, ObservationError> {
        let (metadata, custody) = self
            .escrow_facts(terms, included.header.block_id, EscrowStatus::Funded)
            .await?;
        Ok(FinalizedWitnessedAssetFundingFactsV2::new(
            included.facts(vec![terms.depositor_account_id()])?,
            WitnessedAssetEffectInstructionFactsV2::new(
                WitnessedAssetPrepareStepV2::Fund,
                self.runtime.escrow_program_id,
                self.ordered_accounts(terms, &[terms.depositor_account_id()])?,
                terms.swap_id(),
            ),
            included.containing_block(),
            metadata,
            WitnessedAssetCustodyFactsV2::Native(custody),
        ))
    }

    async fn claim_facts(
        &self,
        terms: &WitnessedNativeEscrowTerms,
        claim: &PreparedWitnessedClaim,
        included: &IncludedTransaction,
    ) -> Result<FinalizedWitnessedAssetClaimFactsV2, ObservationError> {
        let signature = witnessed_claim_signature(&self.runtime, terms, claim, included)?;
        let (metadata, custody) = self
            .escrow_facts(terms, included.header.block_id, EscrowStatus::Claimed)
            .await?;
        Ok(FinalizedWitnessedAssetClaimFactsV2::new(
            included.facts(vec![terms.aggregate_authority_account_id()])?,
            WitnessedAssetClaimInstructionFactsV2::new(
                self.runtime.escrow_program_id,
                self.ordered_accounts(
                    terms,
                    &[
                        terms.claimant_account_id(),
                        terms.aggregate_authority_account_id(),
                    ],
                )?,
                terms.swap_id(),
                claim.clone(),
            ),
            AggregateBip340Signature::from_bytes(signature),
            included.containing_block(),
            metadata,
            WitnessedAssetCustodyFactsV2::Native(custody),
        ))
    }

    /// The facts of a found refund: signed by its one signer in the
    /// descriptor's zone, paying the depositor, included at or after the
    /// refund time.
    fn refund_facts(
        &self,
        terms: &WitnessedNativeEscrowTerms,
        included: &IncludedTransaction,
    ) -> Result<WitnessedAssetRefundFoundFactsV2, ObservationError> {
        let signer = self
            .signer(terms, Effect::Refund, included)
            .ok_or(ObservationError::InvalidObservation)?;
        if included.header.timestamp < terms.refund_at_ms() {
            return Err(ObservationError::InvalidObservation);
        }
        Ok(WitnessedAssetRefundFoundFactsV2::new(
            included.facts(vec![hex(signer)])?,
            WitnessedAssetRefundInstructionFactsV2::new(
                self.runtime.escrow_program_id,
                self.ordered_accounts(terms, &[terms.depositor_account_id()])?,
                terms.swap_id(),
            ),
        ))
    }

    /// The escrow's state at the latest finalized block.
    async fn latest_state(
        &self,
        terms: &WitnessedNativeEscrowTerms,
    ) -> Result<
        (
            ChainClock,
            WitnessedEscrowMetadataFacts,
            WitnessedAssetCustodyFactsV2,
        ),
        ObservationError,
    > {
        require_genesis(self.indexer.as_ref(), self.runtime.genesis_block_hash).await?;
        let tip = self
            .indexer
            .last_finalized_block_id()
            .await?
            .ok_or(ObservationError::Unavailable)?;
        let window =
            DiscoveryWindow::new(tip, 1).map_err(|_| ObservationError::InvalidObservation)?;
        let stable = read_fixed_finalized_window(self.indexer.as_ref(), window).await?;
        self.state_at_stable_end(terms, &stable).await
    }

    /// The escrow's state at the end of a stable window, whatever its
    /// status, after which the window's end is confirmed again.
    async fn state_at_stable_end(
        &self,
        terms: &WitnessedNativeEscrowTerms,
        stable: &StableFinalizedWindow,
    ) -> Result<
        (
            ChainClock,
            WitnessedEscrowMetadataFacts,
            WitnessedAssetCustodyFactsV2,
        ),
        ObservationError,
    > {
        let escrow = read_escrow_at_block(
            self.indexer.as_ref(),
            witnessed_address(&self.runtime, terms),
            stable.requested_end,
        )
        .await?;
        let status = escrow
            .state
            .as_ref()
            .ok_or(ObservationError::InvalidObservation)?
            .status;
        let (metadata, custody) = witnessed_escrow_facts(&self.runtime, terms, &escrow, status)?;
        stable
            .confirm_pinned_snapshot(self.indexer.as_ref())
            .await?;
        Ok((
            stable.finalized_clock,
            metadata,
            WitnessedAssetCustodyFactsV2::Native(custody),
        ))
    }
}
