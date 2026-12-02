//! Finalized observation of a native (hashlock or witnessed) escrow's refund
//! through the LEZ v0.4.1 indexer.
//!
//! On LEZ v0.4.1 a refund is a role-signed transaction: anyone may send
//! `RefundNative` from the refund time and pay its fee, and it pays the
//! depositor. The observer reports the escrow account's finalized state and,
//! when asked, the refund: found (included, receipt success, escrow left
//! Refunded), reverted (included, receipt failure: terminal for its bytes),
//! absent, or unknown while the window is not finalized.

use std::{fmt, sync::Arc};

use indexer_service_protocol::{Block, Transaction as IndexedTransaction};
use lee::AccountId;
use lez_bridge_protocol::{
    AccountIds, DiscoveryWindow, EscrowMetadataFacts, EscrowState as StateFacts,
    MAX_DISCOVERY_BLOCKS, NativeCustodyFacts, NativeEscrowAccountFacts,
    NativeEscrowAccountObservation, NativeRefundFoundFacts, NativeRefundInstructionFacts,
    NativeRefundObservation, NativeRefundObservationTarget, NativeRefundTerms,
    ObserveNativeRefundRequest, ObserveNativeRefundResult, PreparedTransaction,
    RuntimeCompatibility, RuntimeDescriptor, WitnessedEscrowMetadataFacts,
};
use lez_escrow::{
    ClaimAuthority, ESCROW_STATE_VERSION, EscrowState, EscrowStatus, Message as EscrowMessage,
};

use crate::{
    NativeEscrowPlanner, decode_prepared_for_signer, descriptor_zone,
    finalized_claim_observation::{
        FinalizedEscrow, FinalizedIndexerApi, IncludedTransaction, Matches, NATIVE_PROGRAM,
        ObservationError, Scan, account, block_clock, escrow_message_to, exact_public, hex,
        read_escrow_at_block, read_finalized_block, read_finalized_run, receipted_public,
        require_genesis, sole_nonce, witnessed_state,
    },
    transactions::EscrowAddress,
};

/// Fail-closed observer of native refunds in one stable finalized window.
pub struct FinalizedWitnessedRefundObserver {
    runtime: RuntimeDescriptor,
    planner: Arc<NativeEscrowPlanner>,
    indexer: Arc<dyn FinalizedIndexerApi>,
}

impl fmt::Debug for FinalizedWitnessedRefundObserver {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FinalizedWitnessedRefundObserver")
            .field("runtime", &self.runtime)
            .finish_non_exhaustive()
    }
}

/// The escrow state hashlock or witnessed refund terms leave in `status`.
fn refund_terms_state(terms: &NativeRefundTerms, status: EscrowStatus) -> EscrowState {
    match terms {
        NativeRefundTerms::Witnessed(terms) => witnessed_state(terms, status),
        NativeRefundTerms::Hashlock(terms) => EscrowState {
            version: ESCROW_STATE_VERSION,
            swap_id: *terms.swap_id().as_bytes(),
            terms_hash: *terms.terms_hash().as_bytes(),
            claim_authority: ClaimAuthority::Sha256Preimage {
                secret_digest: *terms.secret_digest().as_bytes(),
            },
            depositor: account(terms.depositor_account_id()),
            claimant: account(terms.claimant_account_id()),
            amount: terms.amount().as_u128(),
            refund_at: terms.refund_at_ms(),
            status,
        },
    }
}

impl FinalizedWitnessedRefundObserver {
    /// Binds one immutable actor/runtime and planner identity to a finalized indexer.
    #[must_use]
    pub fn new(
        runtime: RuntimeDescriptor,
        planner: Arc<NativeEscrowPlanner>,
        indexer: Arc<dyn FinalizedIndexerApi>,
    ) -> Self {
        Self {
            runtime,
            planner,
            indexer,
        }
    }

    fn address(&self, terms: &NativeRefundTerms) -> EscrowAddress {
        EscrowAddress::new(
            account(self.runtime.escrow_program_id),
            *terms.swap_id().as_bytes(),
        )
    }

    /// Observes the escrow's state, an exact owned refund, or a
    /// terms-discovered counterparty refund.
    ///
    /// # Errors
    ///
    /// Fails closed on actor/runtime/authority drift, an indexer of another
    /// genesis, incomplete finality, contradictory block lookups, broken
    /// finalized ancestry, refund bytes other than the owned ones, early
    /// inclusion, ambiguous or conflicting discovery, or an invalid
    /// finalized escrow state.
    pub async fn observe(
        &self,
        request: &ObserveNativeRefundRequest,
    ) -> Result<ObserveNativeRefundResult, ObservationError> {
        let terms = self.validate_request(request)?;
        let expected = match request.target {
            NativeRefundObservationTarget::Exact {
                refund_transaction_id,
                ..
            } => Some(
                self.planner
                    .owned_native_refund(request, refund_transaction_id)
                    .await
                    .map_err(|_| ObservationError::Planner)?,
            ),
            NativeRefundObservationTarget::StateOnly
            | NativeRefundObservationTarget::DiscoverByTerms { .. } => None,
        };
        require_genesis(self.indexer.as_ref(), self.runtime.genesis_block_hash).await?;
        let finalized_before = self
            .indexer
            .last_finalized_block_id()
            .await?
            .ok_or(ObservationError::Unavailable)?;
        let tip_before = read_finalized_block(self.indexer.as_ref(), finalized_before).await?;
        let clock = block_clock(&tip_before.header);
        let funded_exact_accounts =
            if matches!(request.target, NativeRefundObservationTarget::Exact { .. }) {
                let accounts = self.read_accounts(terms, finalized_before, None).await?;
                (accounts.metadata.status() == StateFacts::Funded).then_some(accounts)
            } else {
                None
            };
        let (refund, expected_terminal) = self
            .observe_refund(
                request,
                terms,
                expected.as_ref(),
                funded_exact_accounts.is_some(),
                &tip_before,
            )
            .await?;
        let accounts = if let Some(accounts) = funded_exact_accounts {
            accounts
        } else {
            self.read_accounts(terms, finalized_before, expected_terminal)
                .await?
        };
        if accounts.metadata.status() == StateFacts::Refunded
            && clock.timestamp_ms < terms.refund_at_ms()
        {
            return Err(ObservationError::InvalidObservation);
        }
        self.ensure_snapshot(finalized_before, &tip_before).await?;
        Ok(ObserveNativeRefundResult::new(
            request.context.clone(),
            clock,
            NativeEscrowAccountObservation::found(accounts),
            refund,
            clock,
        ))
    }

    async fn observe_refund(
        &self,
        request: &ObserveNativeRefundRequest,
        terms: &NativeRefundTerms,
        expected: Option<&PreparedTransaction>,
        funded_exact: bool,
        tip_before: &Block,
    ) -> Result<(NativeRefundObservation, Option<StateFacts>), ObservationError> {
        let window = match request.target {
            NativeRefundObservationTarget::StateOnly => {
                return Ok((NativeRefundObservation::NotRequested, None));
            }
            NativeRefundObservationTarget::Exact { window, .. }
            | NativeRefundObservationTarget::DiscoverByTerms { window } => window,
        };
        // While the escrow is still funded an owned refund is not applied.
        // The finalized part of its window is read all the same: an
        // included, reverted refund leaves the escrow funded and is terminal.
        if funded_exact && tip_before.header.block_id < window.start_height() {
            return Ok((NativeRefundObservation::UnknownOrPending, None));
        }
        let scan = self
            .scan_refund(request, window, expected, tip_before)
            .await?;
        let window_end = window
            .start_height()
            .checked_add(u64::from(window.max_blocks() - 1))
            .ok_or(ObservationError::InvalidObservation)?;
        match scan {
            Scan::Found(_) if funded_exact => Err(ObservationError::InvalidObservation),
            Scan::Found(included) => {
                let facts = self.validate_refund(terms, &included)?;
                self.read_accounts(terms, included.header.block_id, Some(StateFacts::Refunded))
                    .await
                    .map(drop)?;
                Ok((
                    NativeRefundObservation::found(facts),
                    Some(StateFacts::Refunded),
                ))
            }
            Scan::Reverted(included) => Ok((
                NativeRefundObservation::reverted(included.transaction_id(), included.position()),
                None,
            )),
            Scan::None if !funded_exact && tip_before.header.block_id >= window_end => {
                Ok((NativeRefundObservation::Absent, None))
            }
            Scan::None => Ok((NativeRefundObservation::UnknownOrPending, None)),
        }
    }

    fn validate_request<'a>(
        &self,
        request: &'a ObserveNativeRefundRequest,
    ) -> Result<&'a NativeRefundTerms, ObservationError> {
        if request.runtime != self.runtime
            || request.context.sidecar_role != self.runtime.sidecar_role
            || request.runtime.compatibility != RuntimeCompatibility::LeeV0_4_1
        {
            return Err(ObservationError::Planner);
        }
        let terms = &request.terms;
        let expected_signer = match request.target {
            NativeRefundObservationTarget::StateOnly
            | NativeRefundObservationTarget::Exact { .. } => {
                if terms.depositor() != self.runtime.sidecar_role {
                    return Err(ObservationError::Planner);
                }
                terms.depositor_account_id()
            }
            NativeRefundObservationTarget::DiscoverByTerms { .. } => {
                if terms.claimant() != self.runtime.sidecar_role
                    || terms.depositor() == self.runtime.sidecar_role
                {
                    return Err(ObservationError::Planner);
                }
                terms.claimant_account_id()
            }
        };
        if self.runtime.signer_account_id != expected_signer {
            return Err(ObservationError::Planner);
        }
        if let Some(witnessed) = terms.witnessed() {
            let x_only = *witnessed.aggregate_x_only_public_key().as_bytes();
            lee::PublicKey::try_new(x_only).map_err(|_| ObservationError::InvalidObservation)?;
            if hex(lez_escrow::witnessed_account_id(&x_only))
                != witnessed.aggregate_authority_account_id()
            {
                return Err(ObservationError::InvalidObservation);
            }
        }
        Ok(terms)
    }

    /// The signer of an included refund of this escrow, when it is a
    /// well-formed `RefundNative` paying the depositor, signed by its one
    /// signer in the descriptor's zone.
    fn refund_signer(
        &self,
        terms: &NativeRefundTerms,
        included: &IncludedTransaction,
    ) -> Option<AccountId> {
        let message = included.transaction.message();
        let nonce = sole_nonce(message)?;
        let signer = *message.nonces.keys().next()?;
        let expected =
            self.address(terms)
                .refund(signer, account(terms.depositor_account_id()), nonce);
        (message == &expected
            && decode_prepared_for_signer(
                &included.prepared,
                signer,
                &descriptor_zone(&self.runtime),
            )
            .is_ok())
        .then_some(signer)
    }

    async fn scan_refund(
        &self,
        request: &ObserveNativeRefundRequest,
        window: DiscoveryWindow,
        expected: Option<&PreparedTransaction>,
        finalized_tip: &Block,
    ) -> Result<Scan, ObservationError> {
        let terms = &request.terms;
        let finalized_height = finalized_tip.header.block_id;
        let window_end = window
            .start_height()
            .checked_add(u64::from(window.max_blocks() - 1))
            .ok_or(ObservationError::InvalidObservation)?;
        if finalized_height < window.start_height() {
            return Err(ObservationError::Unavailable);
        }
        let scan_end = finalized_height.min(window_end);
        let address = self.address(terms);
        let depositor = account(terms.depositor_account_id());
        let mut matches = Matches::default();
        let blocks =
            read_finalized_run(self.indexer.as_ref(), window.start_height(), scan_end, None)
                .await?;
        for block in &blocks {
            if block.header.block_id == finalized_height && block != finalized_tip {
                return Err(ObservationError::MovingTip);
            }
            for (index, transaction) in block.body.transactions.iter().enumerate() {
                if let Some(expected) = expected {
                    let Some(public) = exact_public(transaction, expected.transaction_id)? else {
                        continue;
                    };
                    let included = IncludedTransaction::read(block, index, public)?;
                    if &included.prepared != expected
                        || self.refund_signer(terms, &included).is_none()
                    {
                        return Err(ObservationError::InvalidObservation);
                    }
                    matches
                        .add(included)
                        .map_err(|_| ObservationError::InvalidObservation)?;
                    continue;
                }
                let Some(public) = receipted_public(block, index, transaction)? else {
                    continue;
                };
                let included = IncludedTransaction::read(block, index, public)?;
                if !matches!(
                    escrow_message_to(&included.transaction, address),
                    Some(EscrowMessage::RefundNative { .. })
                ) {
                    continue;
                }
                match self.refund_signer(terms, &included) {
                    // Anyone may send the refund; a reverted one counts only
                    // when the depositor sent it (it may plan it again).
                    Some(signer) if included.succeeded || signer == depositor => {
                        matches.add(included)?;
                    }
                    None if included.succeeded => {
                        return Err(ObservationError::ConflictingDiscovery);
                    }
                    Some(_) | None => {}
                }
            }
        }
        Ok(matches.resolve())
    }

    fn validate_refund(
        &self,
        terms: &NativeRefundTerms,
        included: &IncludedTransaction,
    ) -> Result<NativeRefundFoundFacts, ObservationError> {
        let signer = self
            .refund_signer(terms, included)
            .ok_or(ObservationError::InvalidObservation)?;
        if included.header.timestamp < terms.refund_at_ms() {
            return Err(ObservationError::InvalidObservation);
        }
        let escrow = hex(self.address(terms).account());
        Ok(NativeRefundFoundFacts::new(
            included.facts(vec![hex(signer)])?,
            NativeRefundInstructionFacts::new(
                self.runtime.escrow_program_id,
                AccountIds::new(vec![escrow, escrow, terms.depositor_account_id()])
                    .map_err(|_| ObservationError::InvalidObservation)?,
                terms.swap_id(),
            ),
        ))
    }

    async fn read_accounts(
        &self,
        terms: &NativeRefundTerms,
        block_id: u64,
        expected_status: Option<StateFacts>,
    ) -> Result<NativeEscrowAccountFacts, ObservationError> {
        let address = self.address(terms);
        let FinalizedEscrow { state, balance } =
            read_escrow_at_block(self.indexer.as_ref(), address, block_id).await?;
        let state = state.ok_or(ObservationError::InvalidObservation)?;
        let (status, minimum_balance) = match state.status {
            EscrowStatus::Funded => (StateFacts::Funded, terms.amount().as_u128()),
            // A claimed escrow is a valid current state of a funded escrow: the
            // depositor's lock landed and the claimant took it. It is reported
            // as such rather than refused, so a depositor that observes its own
            // lock late still sees a completed funding.
            EscrowStatus::Claimed => (StateFacts::Claimed, 0),
            EscrowStatus::Refunded => (StateFacts::Refunded, 0),
            EscrowStatus::Empty | EscrowStatus::XmrClaimAuthorized => {
                return Err(ObservationError::InvalidObservation);
            }
        };
        if expected_status.is_some_and(|expected| expected != status)
            || state != refund_terms_state(terms, state.status)
            // At least: anyone can credit the escrow account (TM-0032),
            // before an ending as after it.
            || balance < minimum_balance
        {
            return Err(ObservationError::InvalidObservation);
        }
        let escrow = hex(address.account());
        let custody = NativeCustodyFacts::new(escrow, NATIVE_PROGRAM, balance);
        Ok(match terms {
            NativeRefundTerms::Hashlock(terms) => NativeEscrowAccountFacts::new(
                EscrowMetadataFacts::from_native_terms(
                    escrow,
                    self.runtime.escrow_program_id,
                    escrow,
                    terms,
                    status,
                ),
                custody,
            ),
            NativeRefundTerms::Witnessed(terms) => NativeEscrowAccountFacts::new_witnessed(
                WitnessedEscrowMetadataFacts::from_witnessed_native_terms(
                    escrow,
                    self.runtime.escrow_program_id,
                    escrow,
                    terms,
                    status,
                ),
                custody,
            ),
        })
    }

    async fn ensure_snapshot(
        &self,
        finalized_before: u64,
        tip_before: &Block,
    ) -> Result<(), ObservationError> {
        let indexer = self.indexer.as_ref();
        let finalized_after = indexer
            .last_finalized_block_id()
            .await?
            .ok_or(ObservationError::Unavailable)?;
        if finalized_after < finalized_before {
            return Err(ObservationError::MovingTip);
        }
        if finalized_after == finalized_before {
            let tip_after = read_finalized_block(indexer, finalized_after).await?;
            return if &tip_after == tip_before {
                Ok(())
            } else {
                Err(ObservationError::MovingTip)
            };
        }
        let descendant_count = finalized_after
            .checked_sub(finalized_before)
            .ok_or(ObservationError::MovingTip)?;
        if descendant_count > u64::from(MAX_DISCOVERY_BLOCKS) {
            return Err(ObservationError::Unavailable);
        }
        let pinned_again = read_finalized_block(indexer, finalized_before).await?;
        if &pinned_again != tip_before {
            return Err(ObservationError::MovingTip);
        }
        let previous = read_finalized_run(
            indexer,
            finalized_before + 1,
            finalized_after,
            Some(pinned_again.header.hash),
        )
        .await?
        .pop()
        .ok_or(ObservationError::Unavailable)?;
        let tip_again = read_finalized_block(indexer, finalized_after).await?;
        if tip_again != previous {
            return Err(ObservationError::MovingTip);
        }
        let pinned_last = read_finalized_block(indexer, finalized_before).await?;
        if &pinned_last != tip_before {
            return Err(ObservationError::MovingTip);
        }
        Ok(())
    }
}
