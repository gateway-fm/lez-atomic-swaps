//! The finalized v2 witnessed-asset (BTC) observer on LEZ v0.4.1: native
//! only, one escrow account per swap.

mod support;

use std::sync::{Arc, OnceLock};

use indexer_service_protocol::HashType;
use lee::{PublicTransaction, public_transaction::Message};
use lez_bridge_protocol::{
    ClassifyFinalizedWitnessedAssetClaimV2Request, ClassifyFinalizedWitnessedAssetFundingV2Request,
    ClassifyFinalizedWitnessedAssetInitializationV2Request, DiscoveryWindow, ExactMessageBytes,
    ExactTransactionBytes, FinalizedWitnessedAssetScanOutcomeV2,
    FinalizedWitnessedAssetUnavailableReasonV2, Hex32, MessageContext,
    NativeRefundObservationTarget, ObserveWitnessedAssetRefundV2Request, Participant,
    PrepareWitnessedAssetEscrowV2Request, PreparedTransaction, PreparedWitnessedClaim, RequestId,
    RuntimeDescriptor, TransactionId, WitnessedAssetRefundObservationV2, WitnessedLezAssetTermsV2,
    WitnessedNativeEscrowTerms, WitnessedNativeEscrowTermsInput,
};
use lez_escrow::{
    ClaimAuthority, EscrowState, EscrowStatus, Message as EscrowMessage, WITNESSED_FEE_BUDGET,
};
use lez_sidecar::{
    FinalizedAssetObserver, FinalizedIndexerApi, NativeEscrowPlanner, ObservationError,
    decode_prepared_for_signer,
    transactions::{EscrowAddress, aggregate_signed_digest, genesis_zone},
};
use support::{
    ChainNonces, PROGRAM, account_of, aggregate_key, aggregate_signed, aggregate_signed_in,
    context,
    fake_indexer::{AfterAccountRead, FakeIndexer, empty_block},
    h, hex32, prepared, runtime, secret, signed, signed_in, witnessed_state, witnessed_terms, zone,
};

const DEPOSITOR: u8 = 71;
const CLAIMANT: u8 = 72;
const THIRD_PARTY: u8 = 73;
const KEY: u8 = 74;
const RUN: &str = "asset-finalized-run-0001";

const INITIALIZATION_BLOCK: u64 = 10;
const FUNDING_BLOCK: u64 = 11;
const ENDING_BLOCK: u64 = 12;
const TIP: u64 = 13;

type Outcome<T> = FinalizedWitnessedAssetScanOutcomeV2<T>;
type Reason = FinalizedWitnessedAssetUnavailableReasonV2;

/// The Maker deposits from the account of `DEPOSITOR`, the Taker claims to
/// the account of `CLAIMANT`, under the aggregate key of `KEY`.
struct Fixture {
    terms: WitnessedNativeEscrowTerms,
    escrow: EscrowAddress,
    x_only: [u8; 32],
    key: lee::PrivateKey,
    /// Signing is randomized: each transaction is signed once.
    initialization: OnceLock<PublicTransaction>,
    funding: OnceLock<PublicTransaction>,
    claim: OnceLock<PublicTransaction>,
}

fn fixture() -> Fixture {
    let (x_only, key) = aggregate_key(KEY);
    let terms = witnessed_terms(Participant::Maker, DEPOSITOR, CLAIMANT, x_only);
    let escrow = EscrowAddress::new(PROGRAM, *terms.swap_id().as_bytes());
    Fixture {
        terms,
        escrow,
        x_only,
        key,
        initialization: OnceLock::new(),
        funding: OnceLock::new(),
        claim: OnceLock::new(),
    }
}

impl Fixture {
    fn asset_terms(&self) -> WitnessedLezAssetTermsV2 {
        WitnessedLezAssetTermsV2::native(self.terms.clone())
    }

    fn state(&self, status: EscrowStatus) -> EscrowState {
        witnessed_state(&self.terms, status)
    }

    fn initialization_message(&self, nonce: u128) -> Message {
        let depositor = account_of(DEPOSITOR);
        self.escrow.initialize(
            &EscrowMessage::InitializeNativeWitnessed {
                swap_id: self.escrow.swap_id,
                terms_hash: *self.terms.terms_hash().as_bytes(),
                aggregate_x_only_public_key: self.x_only,
                depositor,
                claimant: account_of(CLAIMANT),
                amount: self.terms.amount().as_u128(),
                refund_at: self.terms.refund_at_ms(),
                claim_fee_budget: WITNESSED_FEE_BUDGET,
            },
            depositor,
            nonce,
        )
    }

    fn initialization(&self) -> PublicTransaction {
        self.initialization
            .get_or_init(|| signed(self.initialization_message(0), DEPOSITOR))
            .clone()
    }

    fn funding_message(&self, nonce: u128) -> Message {
        self.escrow
            .fund(account_of(DEPOSITOR), nonce, &[self.x_only])
    }

    fn funding_at(&self, nonce: u128) -> PublicTransaction {
        signed(self.funding_message(nonce), DEPOSITOR)
    }

    fn funding(&self) -> PublicTransaction {
        self.funding.get_or_init(|| self.funding_at(1)).clone()
    }

    fn claim_message(&self) -> Message {
        self.escrow.aggregate_ending(
            &EscrowMessage::ClaimNativeWitnessed {
                swap_id: self.escrow.swap_id,
            },
            &self.x_only,
            account_of(CLAIMANT),
        )
    }

    fn transcript_in(&self, zone: &[u8; 32]) -> PreparedWitnessedClaim {
        let message = self.claim_message();
        PreparedWitnessedClaim::new(
            RequestId::new("asset-prepare-claim-0001").unwrap(),
            Hex32::from_bytes(aggregate_signed_digest(&message, zone, &self.x_only)),
            ExactMessageBytes::new(message.to_bytes()).unwrap(),
        )
    }

    fn transcript(&self) -> PreparedWitnessedClaim {
        self.transcript_in(&zone())
    }

    fn claim(&self) -> PublicTransaction {
        self.claim
            .get_or_init(|| aggregate_signed(self.claim_message(), &self.x_only, &self.key))
            .clone()
    }

    /// `RefundNative` sent by the account of `byte` at `nonce`.
    fn refund_by(&self, byte: u8, nonce: u128) -> PublicTransaction {
        signed(
            self.escrow
                .refund(account_of(byte), account_of(DEPOSITOR), nonce),
            byte,
        )
    }

    /// A chain finalized up to `TIP`: the initialization in block 10, the
    /// funding in block 11 (with `funding_success`), and the escrow after
    /// block 11 `funded` with `balance`.
    fn chain_with(
        &self,
        funding_success: bool,
        funded: Option<&EscrowState>,
        balance: u128,
    ) -> Arc<FakeIndexer> {
        let indexer = FakeIndexer::new(TIP);
        let account = self.escrow.account();
        indexer.include(INITIALIZATION_BLOCK, &self.initialization(), true);
        indexer.set_escrow(
            INITIALIZATION_BLOCK,
            account,
            PROGRAM,
            Some(&self.state(EscrowStatus::Empty)),
            0,
        );
        indexer.include(FUNDING_BLOCK, &self.funding(), funding_success);
        indexer.set_escrow(FUNDING_BLOCK, account, PROGRAM, funded, balance);
        Arc::new(indexer)
    }

    fn chain(&self) -> Arc<FakeIndexer> {
        self.chain_with(true, Some(&self.state(EscrowStatus::Funded)), 991)
    }

    /// [`Self::chain`] with `ending` in block 12 (with `success`) and the
    /// escrow `after` it with `balance`.
    fn ended_chain(
        &self,
        ending: &PublicTransaction,
        success: bool,
        after: EscrowStatus,
        balance: u128,
    ) -> Arc<FakeIndexer> {
        let indexer = self.chain();
        indexer.include(ENDING_BLOCK, ending, success);
        indexer.set_escrow(
            ENDING_BLOCK,
            self.escrow.account(),
            PROGRAM,
            Some(&self.state(after)),
            balance,
        );
        indexer
    }

    fn initialization_request(
        &self,
        transaction: &PublicTransaction,
        window: DiscoveryWindow,
    ) -> ClassifyFinalizedWitnessedAssetInitializationV2Request {
        ClassifyFinalizedWitnessedAssetInitializationV2Request::new(
            depositor_context("asset-classify-initialization-0001"),
            depositor_runtime(),
            self.asset_terms(),
            prepared(transaction),
            window,
        )
    }

    fn initialization_discovery(
        &self,
        window: DiscoveryWindow,
    ) -> ClassifyFinalizedWitnessedAssetInitializationV2Request {
        ClassifyFinalizedWitnessedAssetInitializationV2Request::discover_by_terms(
            depositor_context("asset-discover-initialization-0001"),
            depositor_runtime(),
            self.asset_terms(),
            window,
        )
    }

    fn funding_request(
        &self,
        transaction: &PublicTransaction,
        window: DiscoveryWindow,
    ) -> ClassifyFinalizedWitnessedAssetFundingV2Request {
        ClassifyFinalizedWitnessedAssetFundingV2Request::new(
            depositor_context("asset-classify-funding-0001"),
            depositor_runtime(),
            self.asset_terms(),
            prepared(transaction),
            window,
        )
    }

    fn funding_discovery(
        &self,
        window: DiscoveryWindow,
    ) -> ClassifyFinalizedWitnessedAssetFundingV2Request {
        ClassifyFinalizedWitnessedAssetFundingV2Request::discover_by_terms(
            depositor_context("asset-discover-funding-0001"),
            depositor_runtime(),
            self.asset_terms(),
            window,
        )
    }

    fn claim_request(
        &self,
        transaction: &PublicTransaction,
        window: DiscoveryWindow,
    ) -> ClassifyFinalizedWitnessedAssetClaimV2Request {
        ClassifyFinalizedWitnessedAssetClaimV2Request::new(
            claimant_context("asset-classify-claim-0001"),
            claimant_runtime(),
            self.asset_terms(),
            self.transcript(),
            prepared(transaction),
            window,
        )
    }

    fn claim_discovery(
        &self,
        window: DiscoveryWindow,
    ) -> ClassifyFinalizedWitnessedAssetClaimV2Request {
        ClassifyFinalizedWitnessedAssetClaimV2Request::discover_by_terms(
            claimant_context("asset-discover-claim-0001"),
            claimant_runtime(),
            self.asset_terms(),
            self.transcript(),
            window,
        )
    }

    fn refund_request(
        &self,
        target: NativeRefundObservationTarget,
    ) -> ObserveWitnessedAssetRefundV2Request {
        ObserveWitnessedAssetRefundV2Request::new(
            depositor_context("asset-observe-refund-0001"),
            depositor_runtime(),
            self.asset_terms(),
            target,
        )
    }
}

fn depositor_runtime() -> RuntimeDescriptor {
    runtime(Participant::Maker, account_of(DEPOSITOR), PROGRAM)
}

fn claimant_runtime() -> RuntimeDescriptor {
    runtime(Participant::Taker, account_of(CLAIMANT), PROGRAM)
}

fn depositor_context(request: &str) -> MessageContext {
    context(RUN, request, Participant::Maker)
}

fn claimant_context(request: &str) -> MessageContext {
    context(RUN, request, Participant::Taker)
}

fn depositor_observer(indexer: Arc<dyn FinalizedIndexerApi>) -> FinalizedAssetObserver {
    FinalizedAssetObserver::new(depositor_runtime(), indexer)
}

fn claimant_observer(indexer: Arc<dyn FinalizedIndexerApi>) -> FinalizedAssetObserver {
    FinalizedAssetObserver::new(claimant_runtime(), indexer)
}

fn window(start: u64, blocks: u32) -> DiscoveryWindow {
    DiscoveryWindow::new(start, blocks).unwrap()
}

fn id(transaction: &PublicTransaction) -> TransactionId {
    TransactionId::from_bytes(transaction.hash())
}

/// A transaction identity and bytes the chain does not hold.
fn unknown_transaction() -> PreparedTransaction {
    PreparedTransaction::new(
        TransactionId::from_bytes([201; 32]),
        ExactTransactionBytes::new(vec![1]).unwrap(),
    )
}

/// `terms` with another terms hash.
fn terms_with_hash(
    terms: &WitnessedNativeEscrowTerms,
    terms_hash: Hex32,
) -> WitnessedNativeEscrowTerms {
    WitnessedNativeEscrowTerms::new(WitnessedNativeEscrowTermsInput {
        swap_id: terms.swap_id(),
        terms_hash,
        depositor: terms.depositor(),
        depositor_account_id: terms.depositor_account_id(),
        claimant: terms.claimant(),
        claimant_account_id: terms.claimant_account_id(),
        aggregate_authority_account_id: terms.aggregate_authority_account_id(),
        aggregate_x_only_public_key: terms.aggregate_x_only_public_key(),
        amount: terms.amount().as_u128(),
        refund_at_ms: terms.refund_at_ms(),
        authenticated_transfer_program_id: terms.authenticated_transfer_program_id(),
    })
    .unwrap()
}

fn assert_found<T>(outcome: &Outcome<T>) {
    assert!(
        matches!(outcome, Outcome::Found { .. }),
        "a found effect: {:?}",
        std::mem::discriminant(outcome)
    );
}

// ---- ported from the v0.2 module's tests ---------------------------------

#[tokio::test]
async fn missing_asset_effect_requires_exact_stable_predecessor_state() {
    let fixture = fixture();
    let end = window(10, 1);
    let account = fixture.escrow.account();

    // No escrow state at the window's end: the initialization is absent.
    let empty = Arc::new(FakeIndexer::new(10));
    let result = depositor_observer(empty)
        .classify_initialization(&fixture.initialization_discovery(end))
        .await
        .unwrap();
    assert!(
        matches!(result.outcome, Outcome::Absent { finalized_clock, scanned_window }
        if finalized_clock.height == 10 && scanned_window == end)
    );

    // An escrow initialized before the window: not absent, uncertain.
    let initialized = Arc::new(FakeIndexer::new(10));
    initialized.set_escrow(
        5,
        account,
        PROGRAM,
        Some(&fixture.state(EscrowStatus::Empty)),
        0,
    );
    let result = depositor_observer(initialized.clone())
        .classify_initialization(&fixture.initialization_discovery(end))
        .await
        .unwrap();
    assert!(matches!(result.outcome, Outcome::Uncertain { .. }));

    // The terms' Empty escrow at the window's end: the funding is absent,
    // for an exact target as for a discovery.
    let mut exact = fixture.funding_discovery(end);
    exact.target = lez_bridge_protocol::FinalizedWitnessedAssetTransactionTargetV2::exact(
        unknown_transaction(),
    );
    for request in [fixture.funding_discovery(end), exact] {
        let result = depositor_observer(initialized.clone())
            .classify_funding(&request)
            .await
            .unwrap();
        assert!(matches!(result.outcome, Outcome::Absent { .. }));
    }

    // The terms' funded escrow at the window's end: the claim is absent, the
    // funding is not.
    let funded = Arc::new(FakeIndexer::new(10));
    funded.set_escrow(
        5,
        account,
        PROGRAM,
        Some(&fixture.state(EscrowStatus::Funded)),
        991,
    );
    let result = claimant_observer(funded.clone())
        .classify_claim(&fixture.claim_discovery(end))
        .await
        .unwrap();
    assert!(matches!(result.outcome, Outcome::Absent { .. }));
    let result = depositor_observer(funded)
        .classify_funding(&fixture.funding_discovery(end))
        .await
        .unwrap();
    assert!(matches!(result.outcome, Outcome::Uncertain { .. }));

    // A funded state below the amount proves nothing.
    let short = Arc::new(FakeIndexer::new(10));
    short.set_escrow(
        5,
        account,
        PROGRAM,
        Some(&fixture.state(EscrowStatus::Funded)),
        990,
    );
    let result = claimant_observer(short)
        .classify_claim(&fixture.claim_discovery(end))
        .await
        .unwrap();
    assert!(matches!(result.outcome, Outcome::Uncertain { .. }));
}

#[tokio::test]
async fn missing_effect_is_anchored_to_requested_end_while_live_tip_advances() {
    let fixture = fixture();
    let base = Arc::new(FakeIndexer::new(10));
    base.set_escrow(
        5,
        fixture.escrow.account(),
        PROGRAM,
        Some(&fixture.state(EscrowStatus::Empty)),
        0,
    );
    let indexer = Arc::new(AfterAccountRead::advance_tip(base.clone(), 11));
    let result = depositor_observer(indexer.clone())
        .classify_funding(&fixture.funding_discovery(window(10, 1)))
        .await
        .unwrap();
    let Outcome::Absent {
        finalized_clock,
        scanned_window,
    } = result.outcome
    else {
        panic!("a fixed finalized snapshot proves bounded absence: {result:?}");
    };
    assert_eq!(scanned_window, window(10, 1));
    assert_eq!(finalized_clock.height, 10);
    assert_eq!(
        finalized_clock.block_hash.as_bytes(),
        &support::fake_indexer::block_hash(10)
    );
    assert!(indexer.changed());
    assert_eq!(base.last_finalized_block_id().await.unwrap(), Some(11));
}

#[tokio::test]
async fn missing_effect_fails_closed_when_requested_end_identity_drifts() {
    let fixture = fixture();
    let base = Arc::new(FakeIndexer::new(10));
    base.set_escrow(
        5,
        fixture.escrow.account(),
        PROGRAM,
        Some(&fixture.state(EscrowStatus::Empty)),
        0,
    );
    let indexer = Arc::new(AfterAccountRead::replace_block(base, 10));
    let result = depositor_observer(indexer.clone())
        .classify_funding(&fixture.funding_discovery(window(10, 1)))
        .await
        .unwrap();
    assert!(indexer.changed());
    assert_eq!(
        result.outcome,
        Outcome::Unavailable {
            reason: Reason::MovingTip
        }
    );
}

#[tokio::test]
async fn asset_scan_ignores_unrequested_finalized_descendants() {
    let fixture = fixture();
    let initialization = fixture.initialization();
    let result = depositor_observer(fixture.chain())
        .classify_initialization(
            &fixture.initialization_request(&initialization, window(INITIALIZATION_BLOCK, 1)),
        )
        .await
        .unwrap();
    let Outcome::Found {
        finalized_clock,
        facts,
        ..
    } = result.outcome
    else {
        panic!("a found initialization: {:?}", result.outcome);
    };
    assert_eq!(finalized_clock.height, INITIALIZATION_BLOCK);
    assert_eq!(facts.transaction.transaction_id, id(&initialization));
}

#[tokio::test]
#[allow(
    clippy::too_many_lines,
    reason = "one official planner-to-indexer journey keeps both ordered effects and the post-state moves in view"
)]
async fn official_native_plan_is_found_across_stable_finalized_blocks() {
    let fixture = fixture();
    let depositor = account_of(DEPOSITOR);
    let planner = NativeEscrowPlanner::new(
        Participant::Maker,
        secret(DEPOSITOR),
        PROGRAM,
        depositor_runtime(),
        Arc::new(ChainNonces::new(41, &[DEPOSITOR])),
    )
    .unwrap();
    let plan = planner
        .prepare_witnessed_asset_escrow_v2(&PrepareWitnessedAssetEscrowV2Request::new(
            depositor_context("asset-prepare-escrow-0001"),
            depositor_runtime(),
            fixture.asset_terms(),
        ))
        .await
        .unwrap();
    let [initialization, funding] = plan.effects.as_slice() else {
        panic!("exactly two effects");
    };
    let chain = || {
        let indexer = FakeIndexer::new(TIP);
        for (block, effect) in [
            (INITIALIZATION_BLOCK, initialization),
            (FUNDING_BLOCK, funding),
        ] {
            let transaction =
                decode_prepared_for_signer(&effect.transaction, depositor, &zone()).unwrap();
            indexer.include(block, &transaction, true);
        }
        let account = fixture.escrow.account();
        indexer.set_escrow(
            INITIALIZATION_BLOCK,
            account,
            PROGRAM,
            Some(&fixture.state(EscrowStatus::Empty)),
            0,
        );
        indexer.set_escrow(
            FUNDING_BLOCK,
            account,
            PROGRAM,
            Some(&fixture.state(EscrowStatus::Funded)),
            991,
        );
        Arc::new(indexer)
    };
    let observer = depositor_observer(chain());
    let span = window(INITIALIZATION_BLOCK, 4);
    let exact_initialization = ClassifyFinalizedWitnessedAssetInitializationV2Request::new(
        depositor_context("asset-classify-initialization-0001"),
        depositor_runtime(),
        fixture.asset_terms(),
        initialization.transaction.clone(),
        span,
    );

    let result = observer
        .classify_initialization(&exact_initialization)
        .await
        .unwrap();
    let Outcome::Found { facts, .. } = &result.outcome else {
        panic!("a found initialization: {:?}", result.outcome);
    };
    let escrow = hex32(fixture.escrow.account());
    assert_eq!(
        facts.instruction.ordered_account_ids.as_slice(),
        [
            escrow,
            escrow,
            fixture.terms.depositor_account_id(),
            fixture.terms.claimant_account_id(),
            fixture.terms.aggregate_authority_account_id(),
        ]
    );
    assert_eq!(facts.containing_block.block_id, INITIALIZATION_BLOCK);
    assert!(facts.transaction.succeeded);

    let result = observer
        .classify_funding(&ClassifyFinalizedWitnessedAssetFundingV2Request::new(
            depositor_context("asset-classify-funding-0001"),
            depositor_runtime(),
            fixture.asset_terms(),
            funding.transaction.clone(),
            span,
        ))
        .await
        .unwrap();
    let Outcome::Found { facts, .. } = &result.outcome else {
        panic!("a found funding: {:?}", result.outcome);
    };
    assert_eq!(facts.custody.native().balance.as_u128(), 991);
    assert_eq!(
        facts.metadata.status,
        lez_bridge_protocol::EscrowState::Funded
    );

    let discovered = observer
        .classify_funding(&fixture.funding_discovery(span))
        .await
        .expect("valid earlier steps for the same swap are not funding conflicts");
    assert!(matches!(&discovered.outcome, Outcome::Found { facts, .. }
        if facts.transaction.transaction_id == funding.transaction.transaction_id));

    // Other terms for the same swap: the applied initialization conflicts.
    let mut conflicting = fixture.initialization_discovery(span);
    conflicting.terms = WitnessedLezAssetTermsV2::native(terms_with_hash(&fixture.terms, h(204)));
    assert_eq!(
        observer
            .classify_initialization(&conflicting)
            .await
            .unwrap_err(),
        ObservationError::ConflictingDiscovery
    );

    // The finalized tip advances after the state read: still found.
    let advancing = Arc::new(AfterAccountRead::advance_tip(chain(), 14));
    let moved = depositor_observer(advancing.clone())
        .classify_initialization(&exact_initialization)
        .await
        .unwrap();
    assert_found(&moved.outcome);
    assert!(advancing.changed());

    // The containing block changes after the state read: a moving tip.
    let replaced = depositor_observer(Arc::new(AfterAccountRead::replace_block(
        chain(),
        INITIALIZATION_BLOCK,
    )))
    .classify_initialization(&exact_initialization)
    .await
    .unwrap();
    assert_eq!(
        replaced.outcome,
        Outcome::Unavailable {
            reason: Reason::MovingTip
        }
    );

    // The containing block is no longer served: history unavailable.
    let missing = depositor_observer(Arc::new(AfterAccountRead::drop_block(
        chain(),
        INITIALIZATION_BLOCK,
    )))
    .classify_initialization(&exact_initialization)
    .await
    .unwrap();
    assert_eq!(
        missing.outcome,
        Outcome::Unavailable {
            reason: Reason::HistoryUnavailable
        }
    );
}

#[tokio::test]
async fn refund_fork_between_scan_and_state_is_never_reported_found() {
    let fixture = fixture();
    let refund = fixture.refund_by(DEPOSITOR, 2);
    let indexer = Arc::new(AfterAccountRead::replace_block(
        fixture.ended_chain(&refund, true, EscrowStatus::Refunded, 0),
        TIP,
    ));
    let outcome = depositor_observer(indexer.clone())
        .observe_refund(
            &fixture.refund_request(NativeRefundObservationTarget::DiscoverByTerms {
                window: window(ENDING_BLOCK, 2),
            }),
        )
        .await
        .unwrap();
    assert!(indexer.changed());
    assert_eq!(
        outcome.refund,
        WitnessedAssetRefundObservationV2::UnknownOrPending
    );
    assert_eq!(
        outcome.metadata.status,
        lez_bridge_protocol::EscrowState::Refunded
    );
}

#[tokio::test]
async fn refund_state_only_remains_transaction_free_and_not_requested() {
    let fixture = fixture();
    let refund = fixture.refund_by(DEPOSITOR, 2);
    let indexer = fixture.ended_chain(&refund, true, EscrowStatus::Refunded, 0);
    let outcome = depositor_observer(indexer)
        .observe_refund(&fixture.refund_request(NativeRefundObservationTarget::StateOnly))
        .await
        .unwrap();
    assert_eq!(
        outcome.refund,
        WitnessedAssetRefundObservationV2::NotRequested
    );
    assert_eq!(outcome.clock_before.height, TIP);
    assert_eq!(
        outcome.metadata.status,
        lez_bridge_protocol::EscrowState::Refunded
    );
}

#[tokio::test]
async fn exact_missing_refund_is_pending_not_definitively_absent() {
    let fixture = fixture();
    let outcome = depositor_observer(fixture.chain())
        .observe_refund(
            &fixture.refund_request(NativeRefundObservationTarget::Exact {
                refund_transaction_id: TransactionId::from_bytes([99; 32]),
                window: window(ENDING_BLOCK, 2),
            }),
        )
        .await
        .unwrap();
    assert_eq!(
        outcome.refund,
        WitnessedAssetRefundObservationV2::UnknownOrPending
    );
    assert_eq!(
        outcome.metadata.status,
        lez_bridge_protocol::EscrowState::Funded
    );

    // The same window searched by terms is complete: the refund is absent.
    let outcome = depositor_observer(fixture.chain())
        .observe_refund(
            &fixture.refund_request(NativeRefundObservationTarget::DiscoverByTerms {
                window: window(ENDING_BLOCK, 2),
            }),
        )
        .await
        .unwrap();
    assert_eq!(outcome.refund, WitnessedAssetRefundObservationV2::Absent);
}

// ---- receipts: included and reverted -------------------------------------

#[tokio::test]
async fn a_reverted_initialization_is_reported_reverted_not_found() {
    let fixture = fixture();
    let initialization = fixture.initialization();
    let indexer = FakeIndexer::new(TIP);
    indexer.include(INITIALIZATION_BLOCK, &initialization, false);
    let result = depositor_observer(Arc::new(indexer))
        .classify_initialization(
            &fixture.initialization_request(&initialization, window(INITIALIZATION_BLOCK, 4)),
        )
        .await
        .unwrap();
    let Outcome::Reverted {
        finalized_clock,
        transaction_id,
        position,
        ..
    } = result.outcome
    else {
        panic!("a reverted initialization: {:?}", result.outcome);
    };
    assert_eq!(transaction_id, id(&initialization));
    assert_eq!(position.height, INITIALIZATION_BLOCK);
    assert_eq!(position.transaction_index, 0);
    assert_eq!(finalized_clock.height, TIP);
}

#[tokio::test]
async fn a_reverted_funding_is_terminal_and_a_replanned_one_is_found() {
    let fixture = fixture();
    let funding = fixture.funding();
    let reverted = fixture.chain_with(false, Some(&fixture.state(EscrowStatus::Empty)), 0);
    let span = window(FUNDING_BLOCK, 3);
    for request in [
        fixture.funding_request(&funding, span),
        fixture.funding_discovery(span),
    ] {
        let result = depositor_observer(reverted.clone())
            .classify_funding(&request)
            .await
            .unwrap();
        assert!(
            matches!(result.outcome, Outcome::Reverted { transaction_id, position, .. }
                if transaction_id == id(&funding) && position.height == FUNDING_BLOCK),
            "{:?}",
            result.outcome
        );
    }

    // The depositor planned the funding again at its next nonce.
    let replanned = fixture.funding_at(2);
    reverted.include(ENDING_BLOCK, &replanned, true);
    reverted.set_escrow(
        ENDING_BLOCK,
        fixture.escrow.account(),
        PROGRAM,
        Some(&fixture.state(EscrowStatus::Funded)),
        991,
    );
    let result = depositor_observer(reverted)
        .classify_funding(&fixture.funding_discovery(span))
        .await
        .unwrap();
    assert!(matches!(&result.outcome, Outcome::Found { facts, .. }
        if facts.transaction.transaction_id == id(&replanned)
            && facts.containing_block.block_id == ENDING_BLOCK));
}

#[tokio::test]
async fn discovery_skips_a_reverted_funding_of_another_signer_and_refuses_an_applied_one() {
    let fixture = fixture();
    let other = signed(
        fixture
            .escrow
            .fund(account_of(THIRD_PARTY), 0, &[fixture.x_only]),
        THIRD_PARTY,
    );
    let indexer = FakeIndexer::new(TIP);
    indexer.set_escrow(
        5,
        fixture.escrow.account(),
        PROGRAM,
        Some(&fixture.state(EscrowStatus::Empty)),
        0,
    );
    indexer.include(FUNDING_BLOCK, &other, false);
    let result = depositor_observer(Arc::new(indexer))
        .classify_funding(&fixture.funding_discovery(window(FUNDING_BLOCK, 3)))
        .await
        .unwrap();
    assert!(
        matches!(result.outcome, Outcome::Absent { .. }),
        "{:?}",
        result.outcome
    );

    let indexer = FakeIndexer::new(TIP);
    indexer.include(FUNDING_BLOCK, &other, true);
    assert_eq!(
        depositor_observer(Arc::new(indexer))
            .classify_funding(&fixture.funding_discovery(window(FUNDING_BLOCK, 3)))
            .await
            .unwrap_err(),
        ObservationError::ConflictingDiscovery
    );
}

#[tokio::test]
async fn two_applied_fundings_are_conflicting_matches() {
    let fixture = fixture();
    let indexer = fixture.chain();
    indexer.include(ENDING_BLOCK, &fixture.funding_at(2), true);
    let result = depositor_observer(indexer)
        .classify_funding(&fixture.funding_discovery(window(FUNDING_BLOCK, 3)))
        .await
        .unwrap();
    assert_eq!(
        result.outcome,
        Outcome::Unavailable {
            reason: Reason::ConflictingMatches
        }
    );
}

#[tokio::test]
async fn a_claim_is_found_with_its_signature_and_a_reverted_one_is_terminal() {
    let fixture = fixture();
    let claim = fixture.claim();
    let span = window(ENDING_BLOCK, 2);
    let indexer = fixture.ended_chain(&claim, true, EscrowStatus::Claimed, 0);
    for request in [
        fixture.claim_request(&claim, span),
        fixture.claim_discovery(span),
    ] {
        let result = claimant_observer(indexer.clone())
            .classify_claim(&request)
            .await
            .unwrap();
        let Outcome::Found { facts, .. } = &result.outcome else {
            panic!("a found claim: {:?}", result.outcome);
        };
        assert_eq!(
            facts.aggregate_signature.as_bytes().as_slice(),
            &claim.witness_set().entries()[0].auth_data[33..97]
        );
        assert_eq!(facts.instruction.claim, fixture.transcript());
        assert_eq!(
            facts.transaction.signer_account_ids.as_slice(),
            [fixture.terms.aggregate_authority_account_id()]
        );
    }

    // A claim that reverted spent the aggregate account's only nonce.
    let reverted = fixture.ended_chain(&claim, false, EscrowStatus::Funded, 991);
    for request in [
        fixture.claim_request(&claim, span),
        fixture.claim_discovery(span),
    ] {
        let result = claimant_observer(reverted.clone())
            .classify_claim(&request)
            .await
            .unwrap();
        assert!(
            matches!(result.outcome, Outcome::Reverted { transaction_id, .. }
                if transaction_id == id(&claim)),
            "{:?}",
            result.outcome
        );
    }

    // A claim whose post-state is not Claimed is refused.
    let unapplied = fixture.ended_chain(&claim, true, EscrowStatus::Funded, 991);
    assert_eq!(
        claimant_observer(unapplied)
            .classify_claim(&fixture.claim_request(&claim, span))
            .await
            .unwrap_err(),
        ObservationError::InvalidObservation
    );
}

// ---- the fee budget, the amount, the zone and the genesis -----------------

#[tokio::test]
async fn funded_needs_the_constant_fee_budget_and_at_least_the_amount() {
    let fixture = fixture();
    let funding = fixture.funding();
    let span = window(FUNDING_BLOCK, 3);
    let mut budget = fixture.state(EscrowStatus::Funded);
    if let ClaimAuthority::AggregateWitness { fee_budget, .. } = &mut budget.claim_authority {
        *fee_budget += 1;
    }
    for indexer in [
        fixture.chain_with(true, Some(&budget), 991),
        fixture.chain_with(true, Some(&fixture.state(EscrowStatus::Funded)), 990),
    ] {
        assert_eq!(
            depositor_observer(indexer)
                .classify_funding(&fixture.funding_request(&funding, span))
                .await
                .unwrap_err(),
            ObservationError::InvalidObservation
        );
    }

    // A third party's credit on top of the amount stays on the account.
    let credited = fixture.chain_with(true, Some(&fixture.state(EscrowStatus::Funded)), 1_500);
    let result = depositor_observer(credited)
        .classify_funding(&fixture.funding_request(&funding, span))
        .await
        .unwrap();
    assert!(matches!(&result.outcome, Outcome::Found { facts, .. }
        if facts.custody.native().balance.as_u128() == 1_500));

    // A missing claim is absent only before a funded escrow with the budget.
    let indexer = FakeIndexer::new(10);
    indexer.set_escrow(5, fixture.escrow.account(), PROGRAM, Some(&budget), 991);
    let result = claimant_observer(Arc::new(indexer))
        .classify_claim(&fixture.claim_discovery(window(10, 1)))
        .await
        .unwrap();
    assert!(matches!(result.outcome, Outcome::Uncertain { .. }));
}

#[tokio::test]
async fn effects_are_checked_in_the_descriptor_zone() {
    let fixture = fixture();
    let other_zone = genesis_zone(&[2; 32], &[9; 32]);
    let span = window(FUNDING_BLOCK, 3);

    // A funding signed in another zone is not the depositor's funding.
    let foreign = signed_in(fixture.funding_message(1), DEPOSITOR, &other_zone);
    let indexer = fixture.chain();
    indexer.include(ENDING_BLOCK, &foreign, true);
    assert_eq!(
        depositor_observer(indexer.clone())
            .classify_funding(&fixture.funding_request(&foreign, span))
            .await
            .unwrap_err(),
        ObservationError::InvalidObservation
    );
    // Found by terms, it is an applied funding of other bytes: a conflict.
    assert_eq!(
        depositor_observer(indexer)
            .classify_funding(&fixture.funding_discovery(span))
            .await
            .unwrap_err(),
        ObservationError::ConflictingDiscovery
    );

    // A claim transcript whose hash is the digest in another zone.
    let claim = fixture.claim();
    let claim_span = window(ENDING_BLOCK, 2);
    let mut request = fixture.claim_request(&claim, claim_span);
    request.claim = fixture.transcript_in(&other_zone);
    assert_eq!(
        claimant_observer(fixture.ended_chain(&claim, true, EscrowStatus::Claimed, 0))
            .classify_claim(&request)
            .await
            .unwrap_err(),
        ObservationError::InvalidObservation
    );

    // The transcript's message completed by the aggregate key in another
    // zone.
    let foreign_claim = aggregate_signed_in(
        fixture.claim_message(),
        &fixture.x_only,
        &fixture.key,
        &other_zone,
    );
    assert_eq!(
        claimant_observer(fixture.ended_chain(&foreign_claim, true, EscrowStatus::Claimed, 0))
            .classify_claim(&fixture.claim_request(&foreign_claim, claim_span))
            .await
            .unwrap_err(),
        ObservationError::InvalidObservation
    );
}

#[tokio::test]
async fn an_indexer_of_another_genesis_is_refused() {
    let fixture = fixture();
    let funding = fixture.funding();
    let indexer = fixture.chain();
    let mut genesis = empty_block(1);
    genesis.header.hash = HashType([9; 32]);
    indexer.replace_block(genesis);
    let observer = depositor_observer(indexer);
    assert_eq!(
        observer
            .classify_funding(&fixture.funding_request(&funding, window(FUNDING_BLOCK, 3)))
            .await
            .unwrap_err(),
        ObservationError::InvalidObservation
    );
    assert_eq!(
        observer
            .observe_refund(&fixture.refund_request(NativeRefundObservationTarget::StateOnly))
            .await
            .unwrap_err(),
        ObservationError::InvalidObservation
    );
}

// ---- refunds ---------------------------------------------------------------

#[tokio::test]
async fn anyone_may_refund_and_only_the_depositors_reverted_refund_counts() {
    let fixture = fixture();
    let span = window(ENDING_BLOCK, 2);
    let discover = NativeRefundObservationTarget::DiscoverByTerms { window: span };

    // A third party's refund that succeeded is found, signed by it.
    let by_third_party = fixture.refund_by(THIRD_PARTY, 0);
    let indexer = fixture.ended_chain(&by_third_party, true, EscrowStatus::Refunded, 0);
    let outcome = depositor_observer(indexer)
        .observe_refund(&fixture.refund_request(discover))
        .await
        .unwrap();
    let WitnessedAssetRefundObservationV2::Found(facts) = &outcome.refund else {
        panic!("a found refund: {:?}", outcome.refund);
    };
    assert_eq!(facts.transaction.transaction_id, id(&by_third_party));
    assert_eq!(
        facts.transaction.signer_account_ids.as_slice(),
        [hex32(account_of(THIRD_PARTY))]
    );

    // A third party's refund that reverted changed nothing.
    let indexer = fixture.ended_chain(&by_third_party, false, EscrowStatus::Funded, 991);
    let outcome = depositor_observer(indexer)
        .observe_refund(&fixture.refund_request(discover))
        .await
        .unwrap();
    assert_eq!(outcome.refund, WitnessedAssetRefundObservationV2::Absent);

    // The depositor's own refund that reverted is terminal for its bytes,
    // for an exact lookup as for a discovery.
    let own = fixture.refund_by(DEPOSITOR, 2);
    let indexer = fixture.ended_chain(&own, false, EscrowStatus::Funded, 991);
    for target in [
        discover,
        NativeRefundObservationTarget::Exact {
            refund_transaction_id: id(&own),
            window: span,
        },
    ] {
        let outcome = depositor_observer(indexer.clone())
            .observe_refund(&fixture.refund_request(target))
            .await
            .unwrap();
        assert!(
            matches!(&outcome.refund, WitnessedAssetRefundObservationV2::Reverted(facts)
                if facts.transaction_id == id(&own) && facts.position.height == ENDING_BLOCK),
            "{:?}",
            outcome.refund
        );
        assert_eq!(
            outcome.metadata.status,
            lez_bridge_protocol::EscrowState::Funded
        );
    }

    // An exact lookup that finds another applied refund conflicts.
    let indexer = fixture.ended_chain(&by_third_party, true, EscrowStatus::Refunded, 0);
    assert_eq!(
        depositor_observer(indexer)
            .observe_refund(
                &fixture.refund_request(NativeRefundObservationTarget::Exact {
                    refund_transaction_id: id(&own),
                    window: span,
                })
            )
            .await
            .unwrap_err(),
        ObservationError::ConflictingDiscovery
    );
}

#[tokio::test]
async fn a_refund_paying_someone_else_is_a_conflict() {
    let fixture = fixture();
    let elsewhere = signed(
        fixture
            .escrow
            .refund(account_of(THIRD_PARTY), account_of(THIRD_PARTY), 0),
        THIRD_PARTY,
    );
    let indexer = fixture.ended_chain(&elsewhere, true, EscrowStatus::Refunded, 0);
    assert_eq!(
        depositor_observer(indexer)
            .observe_refund(&fixture.refund_request(
                NativeRefundObservationTarget::DiscoverByTerms {
                    window: window(ENDING_BLOCK, 2),
                },
            ))
            .await
            .unwrap_err(),
        ObservationError::ConflictingDiscovery
    );
}

// ---- request binding -------------------------------------------------------

#[tokio::test]
async fn requests_of_another_role_signer_or_runtime_are_refused_before_indexer_reads() {
    let fixture = fixture();
    let indexer = Arc::new(FakeIndexer::new(TIP));
    let funding = fixture.funding();
    let span = window(FUNDING_BLOCK, 3);

    // The depositor's request sent to the claimant's observer.
    let mut wrong_role = fixture.funding_request(&funding, span);
    wrong_role.context = claimant_context("asset-classify-funding-0002");
    // A runtime whose signer is neither party's account.
    let stranger = runtime(Participant::Maker, account_of(THIRD_PARTY), PROGRAM);
    let observers: [(
        FinalizedAssetObserver,
        ClassifyFinalizedWitnessedAssetFundingV2Request,
    ); 3] = [
        (
            claimant_observer(indexer.clone()),
            fixture.funding_request(&funding, span),
        ),
        (depositor_observer(indexer.clone()), wrong_role),
        (
            FinalizedAssetObserver::new(stranger.clone(), indexer.clone()),
            {
                let mut request = fixture.funding_request(&funding, span);
                request.runtime = stranger;
                request
            },
        ),
    ];
    for (observer, request) in observers {
        assert_eq!(
            observer.classify_funding(&request).await.unwrap_err(),
            ObservationError::Planner
        );
    }
    assert_eq!(indexer.total_calls(), 0);

    // The claimant observes the depositor's escrow just as well.
    let result = claimant_observer(fixture.chain())
        .classify_funding(&ClassifyFinalizedWitnessedAssetFundingV2Request::new(
            claimant_context("asset-classify-funding-0003"),
            claimant_runtime(),
            fixture.asset_terms(),
            prepared(&funding),
            span,
        ))
        .await
        .unwrap();
    assert_found(&result.outcome);
}
