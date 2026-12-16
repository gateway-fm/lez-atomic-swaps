//! The finalized witnessed (BTC) initialization and funding observers on
//! LEZ v0.4.1.

mod support;

use std::sync::Arc;

use indexer_service_protocol::{BedrockStatus, HashType};
use lee::PublicTransaction;
use lez_bridge_protocol::{
    ClassifyFinalizedWitnessedInitializationRequest, DiscoveryWindow, ExactTransactionBytes,
    FinalizedWitnessedFundingObservationTarget, FinalizedWitnessedFundingScanOutcome,
    FinalizedWitnessedInitializationScanOutcome, Hex32, ObserveFinalizedWitnessedFundingRequest,
    Participant, RuntimeDescriptor, TransactionId,
};
use lez_escrow::{
    ClaimAuthority, EscrowState, EscrowStatus, Message as EscrowMessage, WITNESSED_FEE_BUDGET,
};
use lez_sidecar::{
    FinalizedIndexerApi, FinalizedWitnessedFundingObserver,
    FinalizedWitnessedInitializationObserver, ObservationError, transactions::EscrowAddress,
};
use support::{
    PROGRAM, account_of, aggregate_key, context,
    fake_indexer::{FakeIndexer, HashDisagrees, ReplacedBlock, empty_block, indexed_public},
    h, hex32, prepared, runtime, signed, witnessed_state, witnessed_terms,
};

const DEPOSITOR: u8 = 11;
const CLAIMANT: u8 = 12;
const KEY: u8 = 21;
const INITIALIZATION_BLOCK: u64 = 9;
const FUNDING_BLOCK: u64 = 10;
const FINALIZED_TIP: u64 = 11;

struct Fixture {
    runtime: RuntimeDescriptor,
    terms: lez_bridge_protocol::WitnessedNativeEscrowTerms,
    escrow: EscrowAddress,
    initialization: PublicTransaction,
    funding: PublicTransaction,
}

fn fixture() -> Fixture {
    let (x_only, _) = aggregate_key(KEY);
    let terms = witnessed_terms(Participant::Taker, DEPOSITOR, CLAIMANT, x_only);
    let escrow = EscrowAddress::new(PROGRAM, *terms.swap_id().as_bytes());
    let depositor = account_of(DEPOSITOR);
    let initialization = signed(
        escrow.initialize(
            &EscrowMessage::InitializeNativeWitnessed {
                swap_id: escrow.swap_id,
                terms_hash: *terms.terms_hash().as_bytes(),
                aggregate_x_only_public_key: x_only,
                depositor,
                claimant: account_of(CLAIMANT),
                amount: terms.amount().as_u128(),
                refund_at: terms.refund_at_ms(),
                claim_fee_budget: WITNESSED_FEE_BUDGET,
            },
            depositor,
            0,
        ),
        DEPOSITOR,
    );
    let funding = signed(escrow.fund(depositor, 1, &[x_only]), DEPOSITOR);
    Fixture {
        runtime: runtime(Participant::Taker, depositor, PROGRAM),
        terms,
        escrow,
        initialization,
        funding,
    }
}

impl Fixture {
    fn state(&self, status: EscrowStatus) -> EscrowState {
        witnessed_state(&self.terms, status)
    }

    fn funding_id(&self) -> TransactionId {
        TransactionId::from_bytes(self.funding.hash())
    }

    /// The initialization in block 9 and the funding in block 10, both with
    /// `success`; the escrow after block 10 is `funded` with `balance`.
    fn indexer_with(
        &self,
        success: bool,
        funded: Option<&EscrowState>,
        balance: u128,
    ) -> Arc<FakeIndexer> {
        let indexer = FakeIndexer::new(FINALIZED_TIP);
        let account = self.escrow.account();
        indexer.include(INITIALIZATION_BLOCK, &self.initialization, true);
        indexer.set_escrow(
            INITIALIZATION_BLOCK,
            account,
            PROGRAM,
            Some(&self.state(EscrowStatus::Empty)),
            0,
        );
        indexer.include(FUNDING_BLOCK, &self.funding, success);
        indexer.set_escrow(FUNDING_BLOCK, account, PROGRAM, funded, balance);
        Arc::new(indexer)
    }

    fn indexer(&self) -> Arc<FakeIndexer> {
        self.indexer_with(true, Some(&self.state(EscrowStatus::Funded)), 991)
    }

    fn request(&self) -> ObserveFinalizedWitnessedFundingRequest {
        ObserveFinalizedWitnessedFundingRequest::new(
            context(
                "witnessed-funding-run-0001",
                "observe-witnessed-funding-0001",
                self.runtime.sidecar_role,
            ),
            self.runtime.clone(),
            self.terms.clone(),
            self.funding_id(),
            DiscoveryWindow::new(FUNDING_BLOCK, 2).unwrap(),
        )
    }

    fn peerless(&self) -> ObserveFinalizedWitnessedFundingRequest {
        let mut request = self.request();
        request.target = FinalizedWitnessedFundingObservationTarget::DiscoverByTerms;
        request
    }

    fn observer(&self, indexer: Arc<dyn FinalizedIndexerApi>) -> FinalizedWitnessedFundingObserver {
        FinalizedWitnessedFundingObserver::new(self.runtime.clone(), indexer)
    }

    async fn refused(&self, indexer: Arc<dyn FinalizedIndexerApi>) -> ObservationError {
        self.observer(indexer)
            .observe(&self.request())
            .await
            .unwrap_err()
    }

    fn initialization_request(&self) -> ClassifyFinalizedWitnessedInitializationRequest {
        ClassifyFinalizedWitnessedInitializationRequest::new(
            context(
                "witnessed-funding-run-0001",
                "classify-initialization-0001",
                Participant::Taker,
            ),
            self.runtime.clone(),
            self.terms.clone(),
            prepared(&self.initialization),
            self.funding_id(),
            DiscoveryWindow::new(INITIALIZATION_BLOCK, 2).unwrap(),
        )
    }

    fn initialization_observer(
        &self,
        indexer: Arc<dyn FinalizedIndexerApi>,
    ) -> FinalizedWitnessedInitializationObserver {
        FinalizedWitnessedInitializationObserver::new(self.runtime.clone(), indexer)
    }
}

// ---- initialization -----------------------------------------------------

#[tokio::test]
async fn finalized_initialization_classifier_returns_exact_decoded_empty_state() {
    let fixture = fixture();
    let request = fixture.initialization_request();
    let result = fixture
        .initialization_observer(fixture.indexer())
        .classify(&request)
        .await
        .unwrap();
    let FinalizedWitnessedInitializationScanOutcome::Found { initialization } = result.outcome
    else {
        panic!("a found initialization: {:?}", result.outcome);
    };
    assert_eq!(
        initialization.transaction.transaction_id,
        request.initialization.transaction_id
    );
    assert_eq!(
        initialization.transaction.exact_bytes,
        request.initialization.exact_bytes
    );
    assert_eq!(initialization.instruction.terms, request.terms);
    let escrow = hex32(fixture.escrow.account());
    assert_eq!(
        initialization.instruction.ordered_account_ids.as_slice(),
        [
            escrow,
            escrow,
            request.terms.depositor_account_id(),
            request.terms.claimant_account_id(),
            request.terms.aggregate_authority_account_id()
        ]
    );
    assert_eq!(
        initialization.metadata.status,
        lez_bridge_protocol::EscrowState::Empty
    );
    assert_eq!(initialization.custody.balance.as_u128(), 0);
    assert_eq!(
        initialization.containing_block.block_id,
        INITIALIZATION_BLOCK
    );
}

#[tokio::test]
async fn finalized_initialization_miss_is_uncertain_not_absent() {
    let fixture = fixture();
    let result = fixture
        .initialization_observer(Arc::new(FakeIndexer::new(FINALIZED_TIP)))
        .classify(&fixture.initialization_request())
        .await
        .unwrap();
    assert_eq!(
        result.outcome,
        FinalizedWitnessedInitializationScanOutcome::Uncertain {}
    );
}

#[tokio::test]
async fn finalized_initialization_scans_available_prefix_before_authorized_window_end() {
    let fixture = fixture();
    let mut request = fixture.initialization_request();
    request.window = DiscoveryWindow::new(INITIALIZATION_BLOCK, 5).unwrap();
    let result = fixture
        .initialization_observer(fixture.indexer())
        .classify(&request)
        .await
        .unwrap();
    assert_eq!(
        result.scanned_window,
        DiscoveryWindow::new(INITIALIZATION_BLOCK, 3).unwrap()
    );
    assert!(matches!(
        result.outcome,
        FinalizedWitnessedInitializationScanOutcome::Found { initialization }
            if initialization.transaction.transaction_id == request.initialization.transaction_id
    ));
}

#[tokio::test]
async fn incomplete_finalized_initialization_prefix_is_uncertain_not_absent() {
    let fixture = fixture();
    let mut request = fixture.initialization_request();
    request.window = DiscoveryWindow::new(INITIALIZATION_BLOCK, 5).unwrap();
    let result = fixture
        .initialization_observer(Arc::new(FakeIndexer::new(FINALIZED_TIP)))
        .classify(&request)
        .await
        .unwrap();
    assert_eq!(
        result.outcome,
        FinalizedWitnessedInitializationScanOutcome::Uncertain {}
    );
}

#[tokio::test]
async fn finalized_initialization_never_treats_wrong_exact_bytes_as_absence() {
    let fixture = fixture();
    let mut request = fixture.initialization_request();
    request.initialization.exact_bytes = ExactTransactionBytes::new(vec![1, 2, 3]).unwrap();
    assert_eq!(
        fixture
            .initialization_observer(fixture.indexer())
            .classify(&request)
            .await
            .unwrap_err(),
        ObservationError::InvalidObservation
    );
}

#[tokio::test]
async fn a_reverted_initialization_is_reported_not_found_or_missed() {
    let fixture = fixture();
    let indexer = Arc::new(FakeIndexer::new(FINALIZED_TIP));
    indexer.include(INITIALIZATION_BLOCK, &fixture.initialization, false);
    let result = fixture
        .initialization_observer(indexer)
        .classify(&fixture.initialization_request())
        .await
        .unwrap();
    assert_eq!(
        result.outcome,
        FinalizedWitnessedInitializationScanOutcome::Reverted {
            transaction_id: TransactionId::from_bytes(fixture.initialization.hash()),
            position: lez_bridge_protocol::ChainPosition::new(
                Hex32::from_bytes(support::fake_indexer::block_hash(INITIALIZATION_BLOCK)),
                INITIALIZATION_BLOCK,
                0,
            ),
        }
    );
}

#[tokio::test]
async fn an_applied_initialization_of_the_same_swap_by_other_bytes_conflicts() {
    let fixture = fixture();
    let (x_only, _) = aggregate_key(KEY);
    let depositor = account_of(DEPOSITOR);
    // The same swap initialized at another nonce: other bytes.
    let other = signed(
        fixture.escrow.initialize(
            &EscrowMessage::InitializeNativeWitnessed {
                swap_id: fixture.escrow.swap_id,
                terms_hash: *fixture.terms.terms_hash().as_bytes(),
                aggregate_x_only_public_key: x_only,
                depositor,
                claimant: account_of(CLAIMANT),
                amount: fixture.terms.amount().as_u128(),
                refund_at: fixture.terms.refund_at_ms(),
                claim_fee_budget: WITNESSED_FEE_BUDGET,
            },
            depositor,
            5,
        ),
        DEPOSITOR,
    );
    let indexer = Arc::new(FakeIndexer::new(FINALIZED_TIP));
    indexer.include(INITIALIZATION_BLOCK, &other, true);
    assert_eq!(
        fixture
            .initialization_observer(indexer.clone())
            .classify(&fixture.initialization_request())
            .await
            .unwrap_err(),
        ObservationError::ConflictingDiscovery
    );
    // Reverted, it changed nothing.
    let indexer = Arc::new(FakeIndexer::new(FINALIZED_TIP));
    indexer.include(INITIALIZATION_BLOCK, &other, false);
    let result = fixture
        .initialization_observer(indexer)
        .classify(&fixture.initialization_request())
        .await
        .unwrap();
    assert_eq!(
        result.outcome,
        FinalizedWitnessedInitializationScanOutcome::Uncertain {}
    );
}

// ---- funding ------------------------------------------------------------

#[tokio::test]
async fn exact_funding_is_returned_only_after_dual_lookup_and_stable_finalized_tip() {
    let fixture = fixture();
    let indexer = fixture.indexer();
    let result = fixture
        .observer(indexer.clone())
        .observe(&fixture.request())
        .await
        .unwrap();
    let funding = &result.funding;
    assert_eq!(funding.transaction.transaction_id, fixture.funding_id());
    assert!(funding.transaction.succeeded);
    assert_eq!(
        funding.transaction.signer_account_ids.as_slice(),
        [fixture.terms.depositor_account_id()]
    );
    let escrow = hex32(fixture.escrow.account());
    assert_eq!(
        funding.instruction.ordered_account_ids.as_slice(),
        [escrow, escrow, fixture.terms.depositor_account_id()]
    );
    assert_eq!(funding.containing_block.block_id, FUNDING_BLOCK);
    assert_eq!(
        funding.metadata.status,
        lez_bridge_protocol::EscrowState::Funded
    );
    assert_eq!(funding.custody.balance.as_u128(), 991);
    assert_eq!(result.finalized_tip.height, FINALIZED_TIP);
    assert_eq!(indexer.calls("getAccountViewAtBlock"), 2);
    assert_eq!(indexer.calls("getLastFinalizedBlockId"), 3);
}

#[tokio::test]
async fn unique_funding_is_discovered_from_terms_without_peer_transaction_id() {
    let fixture = fixture();
    let result = fixture
        .observer(fixture.indexer())
        .observe(&fixture.peerless())
        .await
        .unwrap();
    assert_eq!(
        result.funding.transaction.transaction_id,
        fixture.funding_id()
    );
    assert_eq!(result.funding.containing_block.block_id, FUNDING_BLOCK);
}

#[tokio::test]
async fn discovery_skips_the_trailing_transactions_without_receipts() {
    // LEZ v0.4.1's indexer lists every block's fee and clock transactions
    // after its user transactions, with no receipt and no witness entry (the
    // lez04 devnet: two per block). Discovery skips them.
    let fixture = fixture();
    let indexer = fixture.indexer();
    for block_id in [FUNDING_BLOCK, FINALIZED_TIP] {
        indexer.append_unreceipted(block_id, &fixture.initialization, true);
        indexer.append_unreceipted(block_id, &fixture.initialization, true);
    }
    let result = fixture
        .observer(indexer)
        .observe(&fixture.peerless())
        .await
        .unwrap();
    assert_eq!(
        result.funding.transaction.transaction_id,
        fixture.funding_id()
    );
}

#[tokio::test]
async fn discovery_refuses_a_witnessed_transaction_without_its_receipt() {
    // A user transaction always carries its fee payer's witness: one past
    // the receipts is not a fee or clock transaction, and is never skipped.
    let fixture = fixture();
    let indexer = fixture.indexer();
    indexer.append_unreceipted(FUNDING_BLOCK, &fixture.initialization, false);
    let error = fixture
        .observer(indexer)
        .classify(&fixture.peerless())
        .await
        .unwrap_err();
    assert_eq!(error, ObservationError::InvalidObservation);
}

#[tokio::test]
async fn classifier_distinguishes_exact_funding_from_affirmative_stable_absence() {
    let fixture = fixture();
    let found = fixture
        .observer(fixture.indexer())
        .classify(&fixture.request())
        .await
        .unwrap();
    assert!(matches!(
        found.outcome,
        FinalizedWitnessedFundingScanOutcome::Found { ref funding }
            if funding.transaction.transaction_id == fixture.funding_id()
    ));
    let absent = fixture
        .observer(Arc::new(FakeIndexer::new(FINALIZED_TIP)))
        .classify(&fixture.request())
        .await
        .unwrap();
    assert_eq!(
        absent.outcome,
        FinalizedWitnessedFundingScanOutcome::Absent {}
    );
    assert_eq!(absent.scanned_window, fixture.request().window);
    assert_eq!(absent.finalized_clock.height, FINALIZED_TIP);
}

#[tokio::test]
async fn a_reverted_funding_is_terminal_and_a_replanned_one_is_found() {
    let fixture = fixture();
    let indexer = fixture.indexer_with(false, Some(&fixture.state(EscrowStatus::Empty)), 0);
    let observer = fixture.observer(indexer.clone());
    let classified = observer.classify(&fixture.request()).await.unwrap();
    assert!(matches!(
        classified.outcome,
        FinalizedWitnessedFundingScanOutcome::Reverted { transaction_id, position }
            if transaction_id == fixture.funding_id() && position.height == FUNDING_BLOCK
    ));
    assert_eq!(
        observer.observe(&fixture.request()).await.unwrap_err(),
        ObservationError::Reverted
    );
    let discovered = observer.classify(&fixture.peerless()).await.unwrap();
    assert!(matches!(
        discovered.outcome,
        FinalizedWitnessedFundingScanOutcome::Reverted { transaction_id, .. }
            if transaction_id == fixture.funding_id()
    ));

    // The step planned again at the next nonce is applied in block 11:
    // discovery answers with it, not with the reverted one.
    let (x_only, _) = aggregate_key(KEY);
    let replanned = signed(
        fixture.escrow.fund(account_of(DEPOSITOR), 2, &[x_only]),
        DEPOSITOR,
    );
    indexer.include(FINALIZED_TIP, &replanned, true);
    indexer.set_escrow(
        FINALIZED_TIP,
        fixture.escrow.account(),
        PROGRAM,
        Some(&fixture.state(EscrowStatus::Funded)),
        991,
    );
    let found = observer.observe(&fixture.peerless()).await.unwrap();
    assert_eq!(
        found.funding.transaction.transaction_id,
        TransactionId::from_bytes(replanned.hash())
    );
}

#[tokio::test]
async fn a_reverted_funding_by_someone_else_changes_nothing() {
    let fixture = fixture();
    let (x_only, _) = aggregate_key(KEY);
    // Someone sends a funding of the swap from their own account; it reverts.
    let stranger = signed(fixture.escrow.fund(account_of(55), 0, &[x_only]), 55);
    let indexer = fixture.indexer();
    indexer.include(FINALIZED_TIP, &stranger, false);
    let result = fixture
        .observer(indexer)
        .observe(&fixture.peerless())
        .await
        .unwrap();
    assert_eq!(
        result.funding.transaction.transaction_id,
        fixture.funding_id()
    );
}

#[tokio::test]
async fn finalized_funding_scans_available_prefix_before_authorized_window_end() {
    let fixture = fixture();
    let mut request = fixture.request();
    request.window = DiscoveryWindow::new(FUNDING_BLOCK, 4).unwrap();
    let result = fixture
        .observer(fixture.indexer())
        .classify(&request)
        .await
        .unwrap();
    assert_eq!(
        result.scanned_window,
        DiscoveryWindow::new(FUNDING_BLOCK, 2).unwrap()
    );
    assert!(matches!(
        result.outcome,
        FinalizedWitnessedFundingScanOutcome::Found { .. }
    ));
}

#[tokio::test]
async fn incomplete_finalized_funding_prefix_never_proves_absence() {
    let fixture = fixture();
    let mut request = fixture.request();
    request.window = DiscoveryWindow::new(FUNDING_BLOCK, 4).unwrap();
    let result = fixture
        .observer(Arc::new(FakeIndexer::new(FINALIZED_TIP)))
        .classify(&request)
        .await
        .unwrap();
    assert_eq!(
        result.outcome,
        FinalizedWitnessedFundingScanOutcome::Uncertain {}
    );
}

#[tokio::test]
async fn classifier_never_collapses_unavailable_moving_or_malformed_evidence_into_absence() {
    let fixture = fixture();
    let unavailable = Arc::new(FakeIndexer::new(FINALIZED_TIP));
    unavailable.chain().unavailable.insert("getBlockByHash");
    assert_eq!(
        fixture
            .observer(unavailable)
            .classify(&fixture.request())
            .await
            .unwrap_err(),
        ObservationError::Unavailable
    );

    let no_tip = Arc::new(FakeIndexer::new(FINALIZED_TIP));
    no_tip.set_tips([None]);
    assert_eq!(
        fixture
            .observer(no_tip)
            .classify(&fixture.request())
            .await
            .unwrap_err(),
        ObservationError::Unavailable
    );

    let regressed = Arc::new(FakeIndexer::new(FINALIZED_TIP));
    regressed.set_tips([
        Some(FINALIZED_TIP),
        Some(FINALIZED_TIP),
        Some(FUNDING_BLOCK),
    ]);
    assert_eq!(
        fixture
            .observer(regressed)
            .classify(&fixture.request())
            .await
            .unwrap_err(),
        ObservationError::MovingTip
    );

    let malformed = Arc::new(FakeIndexer::new(FINALIZED_TIP));
    let mut block = malformed.chain().blocks[&FUNDING_BLOCK].clone();
    block.header.block_id += 1;
    malformed.replace_block(block);
    assert_eq!(
        fixture
            .observer(malformed)
            .classify(&fixture.request())
            .await
            .unwrap_err(),
        ObservationError::InvalidObservation
    );
}

#[tokio::test]
async fn pending_fails_closed_but_finalized_prefix_found_is_accepted() {
    let fixture = fixture();
    let pending = fixture.indexer();
    let mut block = pending.chain().blocks[&FUNDING_BLOCK].clone();
    block.bedrock_status = BedrockStatus::Pending;
    pending.replace_block(block);
    assert_eq!(
        fixture.refused(pending).await,
        ObservationError::InvalidObservation
    );

    let mut request = fixture.request();
    request.window = DiscoveryWindow::new(FUNDING_BLOCK, 8).unwrap();
    let result = fixture
        .observer(fixture.indexer())
        .observe(&request)
        .await
        .unwrap();
    assert_eq!(result.funding.containing_block.block_id, FUNDING_BLOCK);
}

#[tokio::test]
async fn forward_finality_is_safe_but_by_id_hash_disagreement_fails_closed() {
    let fixture = fixture();
    let indexer = fixture.indexer();
    indexer.replace_block(empty_block(FINALIZED_TIP + 1));
    indexer.set_tips([
        Some(FINALIZED_TIP),
        Some(FINALIZED_TIP),
        Some(FINALIZED_TIP + 1),
    ]);
    let result = fixture
        .observer(indexer)
        .observe(&fixture.request())
        .await
        .unwrap();
    assert_eq!(result.finalized_tip.height, FINALIZED_TIP);

    assert_eq!(
        fixture
            .refused(Arc::new(HashDisagrees::new(
                fixture.indexer(),
                FINALIZED_TIP
            )))
            .await,
        ObservationError::InvalidObservation
    );
}

#[tokio::test]
async fn finalized_funding_must_be_ancestral_to_the_stable_tip() {
    let fixture = fixture();
    let disconnected = fixture.indexer();
    let mut tip = disconnected.chain().blocks[&FINALIZED_TIP].clone();
    tip.header.prev_block_hash = HashType([99; 32]);
    disconnected.replace_block(tip);
    assert_eq!(
        fixture.refused(disconnected).await,
        ObservationError::InvalidObservation
    );
}

#[tokio::test]
async fn same_height_tip_with_changed_consistent_block_identity_fails_closed() {
    let fixture = fixture();
    for change_from in [1, 2] {
        let base = fixture.indexer();
        base.chain().batch = false;
        assert_eq!(
            fixture
                .refused(Arc::new(ReplacedBlock::new(
                    base,
                    FINALIZED_TIP,
                    change_from
                )))
                .await,
            ObservationError::MovingTip
        );
    }
}

#[tokio::test]
async fn discovery_distinguishes_duplicate_conflicting_and_absent_funding() {
    let fixture = fixture();
    let duplicate = fixture.indexer();
    duplicate.include(FINALIZED_TIP, &fixture.funding, true);
    assert_eq!(
        fixture
            .observer(duplicate)
            .observe(&fixture.peerless())
            .await
            .unwrap_err(),
        ObservationError::AmbiguousDiscovery
    );

    // An applied funding of the swap that names no aggregate account.
    let conflicting = Arc::new(FakeIndexer::new(FINALIZED_TIP));
    conflicting.include(
        FUNDING_BLOCK,
        &signed(
            fixture.escrow.fund(account_of(DEPOSITOR), 1, &[]),
            DEPOSITOR,
        ),
        true,
    );
    assert_eq!(
        fixture
            .observer(conflicting)
            .observe(&fixture.peerless())
            .await
            .unwrap_err(),
        ObservationError::ConflictingDiscovery
    );

    let absent = fixture
        .observer(Arc::new(FakeIndexer::new(FINALIZED_TIP)))
        .classify(&fixture.peerless())
        .await
        .unwrap();
    assert_eq!(
        absent.outcome,
        FinalizedWitnessedFundingScanOutcome::Absent {}
    );
}

#[tokio::test]
async fn malformed_transaction_signature_or_account_order_fails_closed() {
    let fixture = fixture();
    // Other bytes under the funding's identity.
    let mutated = Arc::new(FakeIndexer::new(FINALIZED_TIP));
    let mut listing = indexed_public(&fixture.funding);
    listing.message.nonces[0].1 += 1;
    mutated.include_indexed(FUNDING_BLOCK, listing, true);
    assert_eq!(
        fixture.refused(mutated).await,
        ObservationError::InvalidObservation
    );

    // A damaged signature: the transaction hashes to its own identity, but
    // its signature does not verify.
    let mut damaged = fixture.funding.clone();
    let mut entries = damaged.witness_set().entries().to_vec();
    let last = entries[0].auth_data.len() - 40;
    entries[0].auth_data[last] ^= 1;
    damaged = PublicTransaction::new(
        damaged.message().clone(),
        lee::public_transaction::WitnessSet::from_raw_parts(entries),
    );
    let indexer = Arc::new(FakeIndexer::new(FINALIZED_TIP));
    indexer.include(FUNDING_BLOCK, &damaged, true);
    let mut request = fixture.request();
    request.target = FinalizedWitnessedFundingObservationTarget::Exact {
        funding_transaction_id: TransactionId::from_bytes(damaged.hash()),
    };
    assert_eq!(
        fixture
            .observer(indexer)
            .observe(&request)
            .await
            .unwrap_err(),
        ObservationError::InvalidObservation
    );

    // The actors in another order are other bytes: the funding the
    // depositor signed with the escrow's actors swapped is not the planned one.
    let (x_only, _) = aggregate_key(KEY);
    let mut message = fixture.escrow.fund(account_of(DEPOSITOR), 1, &[x_only]);
    message.admission_evidence.reverse();
    let reordered = signed(message, DEPOSITOR);
    let indexer = Arc::new(FakeIndexer::new(FINALIZED_TIP));
    indexer.include(FUNDING_BLOCK, &reordered, true);
    request.target = FinalizedWitnessedFundingObservationTarget::Exact {
        funding_transaction_id: TransactionId::from_bytes(reordered.hash()),
    };
    assert_eq!(
        fixture
            .observer(indexer)
            .observe(&request)
            .await
            .unwrap_err(),
        ObservationError::InvalidObservation
    );
}

/// TM-0032: anyone can credit the escrow account, so a funding is
/// recognised with more than the amount in custody, and an initialization
/// with a credited custody.
#[tokio::test]
async fn funding_and_initialization_accept_a_credited_custody() {
    let fixture = fixture();
    let credited = fixture.indexer_with(true, Some(&fixture.state(EscrowStatus::Funded)), 2_000);
    let result = fixture
        .observer(credited)
        .observe(&fixture.request())
        .await
        .unwrap();
    assert_eq!(result.funding.custody.balance.as_u128(), 2_000);

    let indexer = fixture.indexer();
    indexer.set_escrow(
        INITIALIZATION_BLOCK,
        fixture.escrow.account(),
        PROGRAM,
        Some(&fixture.state(EscrowStatus::Empty)),
        5,
    );
    let result = fixture
        .initialization_observer(indexer)
        .classify(&fixture.initialization_request())
        .await
        .unwrap();
    assert!(matches!(
        result.outcome,
        FinalizedWitnessedInitializationScanOutcome::Found { initialization }
            if initialization.custody.balance.as_u128() == 5
    ));
}

#[tokio::test]
async fn historical_state_must_be_funded_with_at_least_the_amount_at_containing_block() {
    let fixture = fixture();
    let funded = fixture.state(EscrowStatus::Funded);
    // The custody is one short of the amount.
    assert_eq!(
        fixture
            .refused(fixture.indexer_with(true, Some(&funded), 990))
            .await,
        ObservationError::InvalidObservation
    );
    // The state is not Funded, or not this swap's, or carries another fee budget.
    let mutations: [fn(&mut EscrowState); 6] = [
        |state| state.status = EscrowStatus::Empty,
        |state| state.status = EscrowStatus::Claimed,
        |state| state.amount -= 1,
        |state| state.claimant = lee::AccountId::new([90; 32]),
        |state| state.swap_id = [91; 32],
        |state| {
            if let ClaimAuthority::AggregateWitness { fee_budget, .. } = &mut state.claim_authority
            {
                *fee_budget += 1;
            }
        },
    ];
    for mutate in mutations {
        let mut state = funded.clone();
        mutate(&mut state);
        assert_eq!(
            fixture
                .refused(fixture.indexer_with(true, Some(&state), 991))
                .await,
            ObservationError::InvalidObservation
        );
    }
    assert_eq!(
        fixture.refused(fixture.indexer_with(true, None, 991)).await,
        ObservationError::InvalidObservation
    );
}

#[tokio::test]
async fn either_bound_actor_can_observe_but_cross_role_signer_is_rejected_before_indexer_reads() {
    let fixture = fixture();
    let mut runtime = fixture.runtime.clone();
    runtime.sidecar_role = Participant::Maker;
    runtime.signer_account_id = fixture.terms.claimant_account_id();
    let mut request = fixture.request();
    request.context.sidecar_role = Participant::Maker;
    request.runtime = runtime.clone();
    let observed = FinalizedWitnessedFundingObserver::new(runtime.clone(), fixture.indexer())
        .observe(&request)
        .await
        .unwrap();
    assert_eq!(
        observed.funding.transaction.transaction_id,
        fixture.funding_id()
    );

    runtime.signer_account_id = h(99);
    request.runtime = runtime.clone();
    let indexer = fixture.indexer();
    assert_eq!(
        FinalizedWitnessedFundingObserver::new(runtime, indexer.clone())
            .observe(&request)
            .await
            .unwrap_err(),
        ObservationError::Planner
    );
    assert_eq!(indexer.total_calls(), 0);
}

// ---- through the bridge runtime and server ------------------------------

/// The fixture with the depositor's own planner: the pair it prepared (in
/// run `run`) replaces the fixture's transactions, so the initialization
/// request names owned bytes. Returns the planner's runtime too, over
/// `sequencer` and `indexer`.
async fn owned_fixture(
    run: &str,
    sequencer: &support::fake_sequencer::FakeSequencer,
    indexer: Arc<dyn FinalizedIndexerApi>,
    state: &std::path::Path,
) -> (Fixture, lez_sidecar::BridgeRuntime) {
    let mut fixture = fixture();
    let parts = support::bridge::parts(Participant::Taker, DEPOSITOR, sequencer, indexer, state);
    let prepared = parts
        .planner
        .prepare_witnessed_escrow(&lez_bridge_protocol::PrepareWitnessedEscrowRequest::new(
            context(run, "witnessed-escrow-prepare-0001", Participant::Taker),
            fixture.runtime.clone(),
            fixture.terms.clone(),
        ))
        .await
        .unwrap();
    let decode = |prepared: &lez_bridge_protocol::PreparedTransaction| {
        lez_sidecar::decode_official_public_transaction(prepared.exact_bytes.as_slice()).unwrap()
    };
    fixture.initialization = decode(&prepared.initialization);
    fixture.funding = decode(&prepared.funding);
    (fixture, parts.runtime)
}

fn owned_initialization_request(
    fixture: &Fixture,
    run: &str,
) -> ClassifyFinalizedWitnessedInitializationRequest {
    let mut request = fixture.initialization_request();
    request.context = context(run, "classify-initialization-0001", Participant::Taker);
    request
}

// On a finalized miss the owned pair is looked up on the sequencer by hash.
// A sequencer that does not answer is an error, never absence; one that
// answers a miss leaves it uncertain (a sent transaction may be pending).
#[tokio::test]
async fn current_lookup_transport_failure_is_an_error_not_initialization_absence() {
    let sequencer = support::bridge::sequencer().await;
    let state = support::private_directory();
    let run = "witnessed-funding-run-0001";
    let (fixture, runtime) = owned_fixture(
        run,
        &sequencer,
        Arc::new(FakeIndexer::new(FINALIZED_TIP)),
        state.path(),
    )
    .await;
    let request = owned_initialization_request(&fixture, run);

    sequencer.fail_next("getTransaction", usize::MAX);
    assert_eq!(
        runtime
            .classify_finalized_witnessed_initialization(&request)
            .await
            .unwrap_err(),
        lez_sidecar::BridgeRuntimeError::Unavailable
    );

    sequencer.fail_next("getTransaction", 0);
    let uncertain = runtime
        .classify_finalized_witnessed_initialization(&request)
        .await
        .unwrap();
    assert_eq!(
        uncertain.outcome,
        FinalizedWitnessedInitializationScanOutcome::Uncertain {}
    );
    assert_eq!(sequencer.calls("sendTransaction"), 0);
}

#[tokio::test]
async fn finalized_miss_rejects_changed_owned_initialization_bytes_before_live_read() {
    let sequencer = support::bridge::sequencer().await;
    let state = support::private_directory();
    let run = "witnessed-funding-run-0001";
    let (fixture, runtime) = owned_fixture(
        run,
        &sequencer,
        Arc::new(FakeIndexer::new(FINALIZED_TIP)),
        state.path(),
    )
    .await;
    let mut request = owned_initialization_request(&fixture, run);
    request.initialization.exact_bytes = ExactTransactionBytes::new(vec![1, 2, 3]).unwrap();
    let reads = sequencer.requests().len();

    assert_eq!(
        runtime
            .classify_finalized_witnessed_initialization(&request)
            .await
            .unwrap_err(),
        lez_sidecar::BridgeRuntimeError::InvalidObservation
    );
    assert_eq!(
        sequencer.requests().len(),
        reads,
        "refused before the sequencer was read"
    );
}

#[tokio::test]
async fn authenticated_initialization_classifier_is_repeatable_and_never_submits() {
    let sequencer = support::bridge::sequencer().await;
    let state = support::private_directory();
    let run = support::bridge::RUN;
    // The indexer is built from the owned pair: a first fixture gives the
    // bytes, the sidecar then runs over the finalized chain holding them.
    let (owned, _) =
        owned_fixture(run, &sequencer, Arc::new(FakeIndexer::new(1)), state.path()).await;
    let indexer = owned.indexer();
    let parts = support::bridge::parts(
        Participant::Taker,
        DEPOSITOR,
        &sequencer,
        indexer.clone(),
        state.path(),
    );
    let server = support::bridge::serve(Arc::new(parts.runtime), state.path()).await;
    let request = owned_initialization_request(&owned, run);
    let classify = || async {
        support::bridge::client(server.endpoint(), parts.descriptor.clone())
            .classify_finalized_witnessed_initialization(request.clone())
            .await
    };
    let first = classify().await.unwrap();
    let second = classify().await.unwrap();

    assert_eq!(first, second);
    assert!(matches!(
        first,
        lez_bridge_client::FinalizedWitnessedInitializationPresence::Found { ref initialization, .. }
            if initialization.transaction.transaction_id
                == request.initialization.transaction_id
                && initialization.transaction.exact_bytes
                    == request.initialization.exact_bytes
    ));
    assert_eq!(sequencer.calls("sendTransaction"), 0);
    server.stop().await.unwrap();
}

#[tokio::test]
async fn authenticated_bridge_server_observation_is_repeatable_and_never_submits() {
    let fixture = fixture();
    let sequencer = support::bridge::sequencer().await;
    let state = support::private_directory();
    let indexer = fixture.indexer();
    let sidecar = support::bridge::start(
        Participant::Taker,
        DEPOSITOR,
        &sequencer,
        indexer.clone(),
        state.path(),
    )
    .await;
    let mut request = fixture.peerless();
    request.context = context(
        support::bridge::RUN,
        "finalized-funding-observe-0001",
        Participant::Taker,
    );
    assert_eq!(
        request.target,
        FinalizedWitnessedFundingObservationTarget::DiscoverByTerms
    );
    let mut classify_request = request.clone();
    classify_request.context.request_id =
        lez_bridge_protocol::RequestId::new("finalized-funding-classify-0001").unwrap();

    let first = sidecar
        .client()
        .observe_finalized_witnessed_funding(request.clone())
        .await
        .unwrap();
    let tips = indexer.calls("getLastFinalizedBlockId");
    let second = sidecar
        .client()
        .observe_finalized_witnessed_funding(request)
        .await
        .unwrap();
    assert!(
        indexer.calls("getLastFinalizedBlockId") > tips,
        "a repeated observation reads a fresh stable tip"
    );
    let classified = sidecar
        .client()
        .classify_finalized_witnessed_funding(classify_request)
        .await
        .unwrap();

    assert_eq!(first, second);
    assert_eq!(
        first.funding.transaction.transaction_id,
        fixture.funding_id()
    );
    assert!(matches!(
        classified,
        lez_bridge_client::FinalizedWitnessedFundingPresence::Found { ref funding, .. }
            if funding.transaction.transaction_id == fixture.funding_id()
    ));
    assert_eq!(sequencer.calls("sendTransaction"), 0);
    sidecar.stop().await;
}
