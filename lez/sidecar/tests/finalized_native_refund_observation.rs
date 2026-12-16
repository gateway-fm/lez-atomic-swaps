//! The finalized native refund observer on LEZ v0.4.1.

mod support;

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use async_trait::async_trait;
use indexer_service_protocol::{Block, HashType};
use lee::{Actor, PublicTransaction};
use lez_bridge_protocol::{
    DiscoveryWindow, MAX_DISCOVERY_BLOCKS, NativeEscrowAccountObservation, NativeEscrowTerms,
    NativeEscrowTermsInput, NativeRefundObservation, NativeRefundObservationTarget,
    NativeRefundTerms, ObserveNativeRefundRequest, ObserveNativeRefundResult, Participant,
    PrepareNativeRefundRequest, RuntimeDescriptor, TransactionId,
};
use lez_escrow::{ClaimAuthority, EscrowState, EscrowStatus};
use lez_sidecar::{
    FinalizedIndexerApi, FinalizedWitnessedRefundObserver, HistoricalAccount, NativeEscrowPlanner,
    ObservationError, transactions::EscrowAddress,
};
use support::{
    ChainNonces, PROGRAM, account_of, aggregate_key, context,
    fake_indexer::{FakeIndexer, ReplacedBlock, empty_block, indexed_public},
    h, hex32, runtime, secret, signed, witnessed_state, witnessed_terms,
};

const DEPOSITOR: u8 = 141;
const CLAIMANT: u8 = 142;
const KEY: u8 = 143;
const REFUND_BLOCK: u64 = 10;
const FINALIZED_TIP: u64 = 11;
/// `support::witnessed_terms`' refund time.
const REFUND_AT_MS: u64 = 1_850_000_000_123;

struct Fixture {
    runtime: RuntimeDescriptor,
    planner: Arc<NativeEscrowPlanner>,
    request: ObserveNativeRefundRequest,
    refund: PublicTransaction,
    escrow: EscrowAddress,
}

impl Fixture {
    fn terms(&self) -> &NativeRefundTerms {
        &self.request.terms
    }

    fn state(&self, status: EscrowStatus) -> EscrowState {
        match self.terms() {
            NativeRefundTerms::Witnessed(terms) => witnessed_state(terms, status),
            NativeRefundTerms::Hashlock(terms) => EscrowState {
                claim_authority: ClaimAuthority::Sha256Preimage {
                    secret_digest: *terms.secret_digest().as_bytes(),
                },
                ..Self::witnessed_state(status)
            },
        }
    }

    fn witnessed_state(status: EscrowStatus) -> EscrowState {
        let (x_only, _) = aggregate_key(KEY);
        witnessed_state(
            &witnessed_terms(Participant::Maker, DEPOSITOR, CLAIMANT, x_only),
            status,
        )
    }

    fn refund_id(&self) -> TransactionId {
        TransactionId::from_bytes(self.refund.hash())
    }

    /// The escrow funded from block 2 on and refunded by the owned refund
    /// in block 10 with `success`; the escrow after block 10 is `after`.
    fn indexer_with(
        &self,
        success: bool,
        after: Option<&EscrowState>,
        balance: u128,
    ) -> Arc<FakeIndexer> {
        let indexer = FakeIndexer::new(FINALIZED_TIP);
        let account = self.escrow.account();
        indexer.set_escrow(
            2,
            account,
            PROGRAM,
            Some(&self.state(EscrowStatus::Funded)),
            991,
        );
        indexer.include(REFUND_BLOCK, &self.refund, success);
        indexer.set_escrow(REFUND_BLOCK, account, PROGRAM, after, balance);
        Arc::new(indexer)
    }

    fn indexer(&self) -> Arc<FakeIndexer> {
        self.indexer_with(true, Some(&self.state(EscrowStatus::Refunded)), 0)
    }

    /// The escrow still funded, with no refund included.
    fn funded_indexer(&self) -> Arc<FakeIndexer> {
        let indexer = FakeIndexer::new(FINALIZED_TIP);
        indexer.set_escrow(
            2,
            self.escrow.account(),
            PROGRAM,
            Some(&self.state(EscrowStatus::Funded)),
            991,
        );
        Arc::new(indexer)
    }

    fn observer(&self, indexer: Arc<dyn FinalizedIndexerApi>) -> FinalizedWitnessedRefundObserver {
        FinalizedWitnessedRefundObserver::new(
            self.runtime.clone(),
            Arc::clone(&self.planner),
            indexer,
        )
    }

    async fn observe(&self, indexer: Arc<dyn FinalizedIndexerApi>) -> ObserveNativeRefundResult {
        self.observer(indexer).observe(&self.request).await.unwrap()
    }

    async fn refused(&self, indexer: Arc<dyn FinalizedIndexerApi>) -> ObservationError {
        self.observer(indexer)
            .observe(&self.request)
            .await
            .unwrap_err()
    }

    fn with_window(&mut self, start: u64, blocks: u32) {
        self.request.target = NativeRefundObservationTarget::Exact {
            refund_transaction_id: self.refund_id(),
            window: DiscoveryWindow::new(start, blocks).unwrap(),
        };
    }

    /// The claimant's observer and its discovery request.
    fn claimant(
        &self,
        window: DiscoveryWindow,
    ) -> (
        ObserveNativeRefundRequest,
        FinalizedWitnessedRefundObserver,
        RuntimeDescriptor,
    ) {
        let runtime = runtime(Participant::Taker, account_of(CLAIMANT), PROGRAM);
        let planner = Arc::new(
            NativeEscrowPlanner::new(
                Participant::Taker,
                secret(CLAIMANT),
                PROGRAM,
                runtime.clone(),
                Arc::new(ChainNonces::new(0, &[CLAIMANT])),
            )
            .unwrap(),
        );
        let request = ObserveNativeRefundRequest {
            context: context(
                "finalized-refund-run-0001",
                "finalized-refund-discover-0001",
                Participant::Taker,
            ),
            runtime: runtime.clone(),
            terms: self.request.terms.clone(),
            target: NativeRefundObservationTarget::DiscoverByTerms { window },
        };
        (
            request,
            FinalizedWitnessedRefundObserver::new(runtime.clone(), planner, self.indexer()),
            runtime,
        )
    }
}

fn accounts(result: &ObserveNativeRefundResult) -> &lez_bridge_protocol::NativeEscrowAccountFacts {
    let NativeEscrowAccountObservation::Found(accounts) = &result.accounts else {
        panic!("escrow accounts: {:?}", result.accounts)
    };
    accounts
}

async fn fixture_with(terms: NativeRefundTerms) -> Fixture {
    let runtime = runtime(Participant::Maker, account_of(DEPOSITOR), PROGRAM);
    let planner = Arc::new(
        NativeEscrowPlanner::new(
            Participant::Maker,
            secret(DEPOSITOR),
            PROGRAM,
            runtime.clone(),
            Arc::new(ChainNonces::new(7, &[DEPOSITOR])),
        )
        .unwrap(),
    );
    let prepare = PrepareNativeRefundRequest {
        context: context(
            "finalized-refund-run-0001",
            "finalized-refund-prepare-0001",
            Participant::Maker,
        ),
        runtime: runtime.clone(),
        terms: terms.clone(),
    };
    let prepared = planner.prepare_native_refund(&prepare).await.unwrap();
    let refund = PublicTransaction::from_bytes(prepared.refund.exact_bytes.as_slice()).unwrap();
    let escrow = EscrowAddress::new(PROGRAM, *terms.swap_id().as_bytes());
    assert_eq!(
        refund.message(),
        &escrow.refund(account_of(DEPOSITOR), account_of(DEPOSITOR), 7)
    );
    let request = ObserveNativeRefundRequest {
        context: context(
            "finalized-refund-run-0001",
            "finalized-refund-observe-0001",
            Participant::Maker,
        ),
        runtime: runtime.clone(),
        terms,
        target: NativeRefundObservationTarget::Exact {
            refund_transaction_id: prepared.refund.transaction_id,
            window: DiscoveryWindow::new(REFUND_BLOCK, 2).unwrap(),
        },
    };
    Fixture {
        runtime,
        planner,
        request,
        refund,
        escrow,
    }
}

async fn fixture() -> Fixture {
    let (x_only, _) = aggregate_key(KEY);
    fixture_with(NativeRefundTerms::Witnessed(witnessed_terms(
        Participant::Maker,
        DEPOSITOR,
        CLAIMANT,
        x_only,
    )))
    .await
}

fn hashlock_terms() -> NativeEscrowTerms {
    let (x_only, _) = aggregate_key(KEY);
    let witnessed = witnessed_terms(Participant::Maker, DEPOSITOR, CLAIMANT, x_only);
    NativeEscrowTerms::new(NativeEscrowTermsInput {
        swap_id: witnessed.swap_id(),
        terms_hash: witnessed.terms_hash(),
        secret_digest: h(42),
        depositor: witnessed.depositor(),
        depositor_account_id: witnessed.depositor_account_id(),
        claimant: witnessed.claimant(),
        claimant_account_id: witnessed.claimant_account_id(),
        amount: witnessed.amount().as_u128(),
        refund_at_ms: witnessed.refund_at_ms(),
        authenticated_transfer_program_id: h(0),
    })
    .unwrap()
}

async fn hashlock_fixture() -> Fixture {
    fixture_with(NativeRefundTerms::Hashlock(hashlock_terms())).await
}

/// Appends finalized empty blocks after the tip up to `tip`.
fn extend(indexer: &FakeIndexer, tip: u64) {
    for block_id in FINALIZED_TIP + 1..=tip {
        indexer.replace_block(empty_block(block_id));
    }
}

#[tokio::test]
async fn exact_owned_refund_is_returned_only_from_stable_finalized_deadline_evidence() {
    let fixture = fixture().await;
    let result = fixture.observe(fixture.indexer()).await;
    assert_eq!(result.clock_before, result.clock_after);
    assert_eq!(result.clock_before.height, FINALIZED_TIP);
    let accounts = accounts(&result);
    assert_eq!(
        accounts.metadata.status(),
        lez_bridge_protocol::EscrowState::Refunded
    );
    assert_eq!(accounts.custody.account_id, hex32(fixture.escrow.account()));
    assert_eq!(accounts.custody.balance.as_u128(), 0);
    let NativeRefundObservation::Found(refund) = &result.refund else {
        panic!("exact finalized refund")
    };
    // On LEZ v0.4.1 the refund has a signer: the depositor sent and paid it.
    assert_eq!(
        refund.transaction.signer_account_ids.as_slice(),
        [hex32(account_of(DEPOSITOR))]
    );
    assert_eq!(refund.transaction.transaction_id, fixture.refund_id());
    assert_eq!(refund.transaction.position.height, REFUND_BLOCK);
    let escrow = hex32(fixture.escrow.account());
    assert_eq!(
        refund.instruction.ordered_account_ids.as_slice(),
        [escrow, escrow, hex32(account_of(DEPOSITOR))]
    );
}

#[tokio::test]
async fn a_reverted_owned_refund_is_terminal_while_the_escrow_stays_funded() {
    let fixture = fixture().await;
    let indexer = fixture.indexer_with(false, Some(&fixture.state(EscrowStatus::Funded)), 991);
    let result = fixture.observe(indexer).await;
    let NativeRefundObservation::Reverted(reverted) = result.refund else {
        panic!("a reverted refund: {:?}", result.refund)
    };
    assert_eq!(reverted.transaction_id, fixture.refund_id());
    assert_eq!(reverted.position.height, REFUND_BLOCK);
    assert_eq!(
        accounts(&result).metadata.status(),
        lez_bridge_protocol::EscrowState::Funded
    );
}

#[tokio::test]
async fn a_succeeded_refund_receipt_without_the_refunded_state_fails_closed() {
    let fixture = fixture().await;
    let indexer = fixture.indexer_with(true, Some(&fixture.state(EscrowStatus::Funded)), 991);
    assert_eq!(
        fixture.refused(indexer).await,
        ObservationError::InvalidObservation
    );
}

#[tokio::test]
async fn an_indexer_of_another_genesis_is_refused() {
    let fixture = fixture().await;
    let indexer = fixture.indexer();
    let mut genesis = empty_block(1);
    genesis.header.hash = HashType([0x66; 32]);
    indexer.replace_block(genesis);
    assert_eq!(
        fixture.refused(indexer).await,
        ObservationError::InvalidObservation
    );
}

#[tokio::test]
async fn exact_hashlock_refund_preserves_the_legacy_zec_authority_shape() {
    let fixture = hashlock_fixture().await;
    let result = fixture.observe(fixture.indexer()).await;
    assert_eq!(
        accounts(&result).metadata.hashlock().unwrap().secret_digest,
        h(42)
    );
    assert!(matches!(result.refund, NativeRefundObservation::Found(_)));
}

#[tokio::test]
async fn exact_terminal_refund_is_found_in_the_finalized_prefix_of_its_window() {
    let mut fixture = fixture().await;
    fixture.with_window(REFUND_BLOCK, 3);
    let result = fixture.observe(fixture.indexer()).await;
    assert!(matches!(result.refund, NativeRefundObservation::Found(_)));
    assert_eq!(result.clock_after.height, FINALIZED_TIP);
}

#[tokio::test]
async fn claimant_discovers_the_unique_hashlock_refund_by_terms() {
    let fixture = hashlock_fixture().await;
    let (request, observer, _) = fixture.claimant(DiscoveryWindow::new(REFUND_BLOCK, 2).unwrap());
    let result = observer.observe(&request).await.unwrap();
    assert!(matches!(result.refund, NativeRefundObservation::Found(_)));
    assert!(accounts(&result).metadata.hashlock().is_some());
}

#[tokio::test]
async fn a_refund_anyone_sent_is_discovered_with_its_signer() {
    let fixture = fixture().await;
    let stranger = account_of(77);
    let refund = signed(
        fixture.escrow.refund(stranger, account_of(DEPOSITOR), 0),
        77,
    );
    let indexer = Arc::new(FakeIndexer::new(FINALIZED_TIP));
    indexer.include(REFUND_BLOCK, &refund, true);
    indexer.set_escrow(
        REFUND_BLOCK,
        fixture.escrow.account(),
        PROGRAM,
        Some(&fixture.state(EscrowStatus::Refunded)),
        0,
    );
    let (request, _, runtime) = fixture.claimant(DiscoveryWindow::new(REFUND_BLOCK, 2).unwrap());
    let planner = Arc::new(
        NativeEscrowPlanner::new(
            Participant::Taker,
            secret(CLAIMANT),
            PROGRAM,
            runtime.clone(),
            Arc::new(ChainNonces::new(0, &[CLAIMANT])),
        )
        .unwrap(),
    );
    let result = FinalizedWitnessedRefundObserver::new(runtime, planner, indexer)
        .observe(&request)
        .await
        .unwrap();
    let NativeRefundObservation::Found(found) = result.refund else {
        panic!("a discovered refund: {:?}", result.refund)
    };
    assert_eq!(
        found.transaction.signer_account_ids.as_slice(),
        [hex32(stranger)]
    );
}

#[tokio::test]
async fn hashlock_refund_rejects_mismatched_finalized_secret_digest() {
    let fixture = hashlock_fixture().await;
    let mut state = fixture.state(EscrowStatus::Refunded);
    state.claim_authority = ClaimAuthority::Sha256Preimage {
        secret_digest: [99; 32],
    };
    assert_eq!(
        fixture
            .refused(fixture.indexer_with(true, Some(&state), 0))
            .await,
        ObservationError::InvalidObservation
    );
}

#[tokio::test]
async fn refund_authority_variants_reject_mixed_finalized_metadata() {
    let hashlock = hashlock_fixture().await;
    let witnessed_state = Fixture::witnessed_state(EscrowStatus::Refunded);
    assert_eq!(
        hashlock
            .refused(hashlock.indexer_with(true, Some(&witnessed_state), 0))
            .await,
        ObservationError::InvalidObservation
    );

    let witnessed = fixture().await;
    let mut state = witnessed.state(EscrowStatus::Refunded);
    state.claim_authority = ClaimAuthority::Sha256Preimage {
        secret_digest: [42; 32],
    };
    assert_eq!(
        witnessed
            .refused(witnessed.indexer_with(true, Some(&state), 0))
            .await,
        ObservationError::InvalidObservation
    );
}

#[tokio::test]
async fn containing_block_one_millisecond_before_deadline_fails_even_with_later_tip() {
    let fixture = fixture().await;
    let indexer = fixture.indexer();
    let mut block = indexer.chain().blocks[&REFUND_BLOCK].clone();
    block.header.timestamp = REFUND_AT_MS - 1;
    indexer.replace_block(block);
    assert_eq!(
        fixture.refused(indexer).await,
        ObservationError::InvalidObservation
    );
}

#[tokio::test]
async fn state_only_brackets_funded_state_before_and_at_the_deadline() {
    for timestamp in [REFUND_AT_MS - 1, REFUND_AT_MS] {
        let mut fixture = fixture().await;
        fixture.request.target = NativeRefundObservationTarget::StateOnly;
        let indexer = fixture.funded_indexer();
        let mut tip = indexer.chain().blocks[&FINALIZED_TIP].clone();
        tip.header.timestamp = timestamp;
        indexer.replace_block(tip);
        let result = fixture.observe(indexer).await;
        assert_eq!(result.clock_before.timestamp_ms, timestamp);
        assert_eq!(result.refund, NativeRefundObservation::NotRequested);
        let accounts = accounts(&result);
        assert_eq!(
            accounts.metadata.status(),
            lez_bridge_protocol::EscrowState::Funded
        );
        assert_eq!(accounts.custody.balance.as_u128(), 991);
    }
}

#[tokio::test]
async fn exact_observation_skips_an_incomplete_window_while_finalized_accounts_are_funded() {
    let mut fixture = fixture().await;
    fixture.with_window(FINALIZED_TIP, 2);
    let result = fixture.observe(fixture.funded_indexer()).await;
    assert_eq!(result.refund, NativeRefundObservation::UnknownOrPending);
    assert_eq!(
        accounts(&result).metadata.status(),
        lez_bridge_protocol::EscrowState::Funded
    );
    // A window that begins after the finalized tip is not read at all.
    fixture.with_window(FINALIZED_TIP + 1, 2);
    let result = fixture.observe(fixture.funded_indexer()).await;
    assert_eq!(result.refund, NativeRefundObservation::UnknownOrPending);
}

#[tokio::test]
async fn exact_full_page_miss_is_absent_after_finalized_coverage() {
    let fixture = fixture().await;
    let indexer = Arc::new(FakeIndexer::new(FINALIZED_TIP));
    indexer.set_escrow(
        2,
        fixture.escrow.account(),
        PROGRAM,
        Some(&fixture.state(EscrowStatus::Claimed)),
        0,
    );
    let result = fixture.observe(indexer).await;
    assert_eq!(result.refund, NativeRefundObservation::Absent);
    assert_eq!(result.clock_before.height, FINALIZED_TIP);
    assert_eq!(result.clock_after.height, FINALIZED_TIP);
}

/// Counts the historical account reads in flight.
#[derive(Debug)]
struct ConcurrentViews {
    base: Arc<FakeIndexer>,
    in_flight: AtomicUsize,
    max_in_flight: AtomicUsize,
}

#[async_trait]
impl FinalizedIndexerApi for ConcurrentViews {
    async fn last_finalized_block_id(&self) -> Result<Option<u64>, ObservationError> {
        self.base.last_finalized_block_id().await
    }
    async fn block_by_id(&self, id: u64) -> Result<Option<Block>, ObservationError> {
        self.base.block_by_id(id).await
    }
    async fn block_by_hash(&self, hash: [u8; 32]) -> Result<Option<Block>, ObservationError> {
        self.base.block_by_hash(hash).await
    }
    async fn account_view_at_block(
        &self,
        actor: Actor,
        block_id: u64,
    ) -> Result<HistoricalAccount, ObservationError> {
        let now = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
        self.max_in_flight.fetch_max(now, Ordering::SeqCst);
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        self.in_flight.fetch_sub(1, Ordering::SeqCst);
        self.base.account_view_at_block(actor, block_id).await
    }
}

#[tokio::test]
async fn state_only_reads_escrow_state_and_custody_concurrently() {
    let mut fixture = fixture().await;
    fixture.request.target = NativeRefundObservationTarget::StateOnly;
    let indexer = Arc::new(ConcurrentViews {
        base: fixture.funded_indexer(),
        in_flight: AtomicUsize::new(0),
        max_in_flight: AtomicUsize::new(0),
    });
    let result = fixture.observe(indexer.clone()).await;
    assert_eq!(result.refund, NativeRefundObservation::NotRequested);
    assert_eq!(
        indexer.max_in_flight.load(Ordering::SeqCst),
        2,
        "the two independent historical views must overlap"
    );
}

/// TM-0032: anyone can credit the escrow account, after the refund as
/// before it, so a refunded escrow is recognised whatever its custody holds.
#[tokio::test]
async fn finalized_refund_is_recognised_with_a_credited_custody() {
    let fixture = fixture().await;
    let indexer = fixture.indexer_with(true, Some(&fixture.state(EscrowStatus::Refunded)), 1);
    let result = fixture.observe(indexer).await;
    assert_eq!(
        accounts(&result).metadata.status(),
        lez_bridge_protocol::EscrowState::Refunded
    );
    assert_eq!(accounts(&result).custody.balance.as_u128(), 1);
    assert!(matches!(result.refund, NativeRefundObservation::Found(_)));
}

/// TM-0032: a funded escrow holds at least the amount; a credit on top is
/// reported as it is, and less than the amount is never a funded escrow.
#[tokio::test]
async fn funded_state_accepts_a_credited_custody_and_refuses_a_short_one() {
    let mut fixture = fixture().await;
    fixture.request.target = NativeRefundObservationTarget::StateOnly;
    let funded = fixture.state(EscrowStatus::Funded);
    for (balance, accepted) in [(992, true), (991, true), (990, false)] {
        let indexer = Arc::new(FakeIndexer::new(FINALIZED_TIP));
        indexer.set_escrow(2, fixture.escrow.account(), PROGRAM, Some(&funded), balance);
        let result = fixture.observer(indexer).observe(&fixture.request).await;
        if accepted {
            assert_eq!(
                accounts(&result.unwrap()).custody.balance.as_u128(),
                balance
            );
        } else {
            assert_eq!(result.unwrap_err(), ObservationError::InvalidObservation);
        }
    }
    // The fee budget the witnessed escrow carries is the constant one.
    let mut other_budget = funded;
    if let ClaimAuthority::AggregateWitness { fee_budget, .. } = &mut other_budget.claim_authority {
        *fee_budget += 1;
    }
    let indexer = Arc::new(FakeIndexer::new(FINALIZED_TIP));
    indexer.set_escrow(
        2,
        fixture.escrow.account(),
        PROGRAM,
        Some(&other_budget),
        991,
    );
    assert_eq!(
        fixture.refused(indexer).await,
        ObservationError::InvalidObservation
    );
}

#[tokio::test]
async fn claimant_scans_finalized_prefix_but_only_complete_absence_is_terminal() {
    let fixture = fixture().await;
    let window = |blocks| DiscoveryWindow::new(REFUND_BLOCK, blocks).unwrap();
    let (request, observer, _) = fixture.claimant(window(2));
    let found = observer.observe(&request).await.unwrap();
    assert!(matches!(found.refund, NativeRefundObservation::Found(_)));

    let claimed = Arc::new(FakeIndexer::new(FINALIZED_TIP));
    claimed.set_escrow(
        2,
        fixture.escrow.account(),
        PROGRAM,
        Some(&fixture.state(EscrowStatus::Claimed)),
        0,
    );
    let (request, _, runtime) = fixture.claimant(window(2));
    let claimant_observer = |indexer: Arc<FakeIndexer>| {
        FinalizedWitnessedRefundObserver::new(
            runtime.clone(),
            Arc::new(
                NativeEscrowPlanner::new(
                    Participant::Taker,
                    secret(CLAIMANT),
                    PROGRAM,
                    runtime.clone(),
                    Arc::new(ChainNonces::new(0, &[CLAIMANT])),
                )
                .unwrap(),
            ),
            indexer,
        )
    };
    let absent = claimant_observer(claimed.clone())
        .observe(&request)
        .await
        .unwrap();
    assert_eq!(absent.refund, NativeRefundObservation::Absent);

    let (request, observer, _) = fixture.claimant(window(3));
    let incomplete = observer.observe(&request).await.unwrap();
    assert!(matches!(
        incomplete.refund,
        NativeRefundObservation::Found(_)
    ));
    assert_eq!(incomplete.clock_before.height, FINALIZED_TIP);
    assert_eq!(incomplete.clock_after.height, FINALIZED_TIP);

    let incomplete_absent = claimant_observer(claimed).observe(&request).await.unwrap();
    assert_eq!(
        incomplete_absent.refund,
        NativeRefundObservation::UnknownOrPending
    );
}

#[tokio::test]
async fn contradictory_blocks_broken_ancestry_and_tip_movement_fail_closed() {
    let fixture = fixture().await;
    let contradictory = fixture.indexer();
    let mut block = contradictory.chain().blocks[&REFUND_BLOCK].clone();
    block.bedrock_status = indexer_service_protocol::BedrockStatus::Safe;
    contradictory.replace_block(block);
    assert_eq!(
        fixture.refused(contradictory).await,
        ObservationError::InvalidObservation
    );

    let broken = fixture.indexer();
    let mut tip = broken.chain().blocks[&FINALIZED_TIP].clone();
    tip.header.prev_block_hash = HashType([99; 32]);
    broken.replace_block(tip);
    assert_eq!(
        fixture.refused(broken).await,
        ObservationError::InvalidObservation
    );

    // The tip advanced to a block the indexer does not serve.
    let moving = fixture.indexer();
    moving.set_tips([Some(FINALIZED_TIP), Some(FINALIZED_TIP + 1)]);
    assert_eq!(fixture.refused(moving).await, ObservationError::Unavailable);
}

#[tokio::test]
async fn terminal_owned_refund_accepts_bounded_finalized_descendants_and_keeps_pinned_clock() {
    let fixture = fixture().await;
    let indexer = fixture.indexer();
    extend(&indexer, FINALIZED_TIP + 3);
    indexer.set_tips([Some(FINALIZED_TIP), Some(FINALIZED_TIP + 3)]);
    let result = fixture.observe(indexer).await;
    assert!(matches!(result.refund, NativeRefundObservation::Found(_)));
    assert_eq!(result.clock_before.height, FINALIZED_TIP);
    assert_eq!(result.clock_after, result.clock_before);
}

#[tokio::test]
async fn maximum_window_accepts_a_bounded_finalized_descendant() {
    let mut fixture = fixture().await;
    fixture.with_window(REFUND_BLOCK, MAX_DISCOVERY_BLOCKS);
    let indexer = fixture.indexer();
    extend(&indexer, FINALIZED_TIP + 1);
    indexer.set_tips([Some(FINALIZED_TIP), Some(FINALIZED_TIP + 1)]);
    let result = fixture.observe(indexer).await;
    assert!(matches!(result.refund, NativeRefundObservation::Found(_)));
    assert_eq!(result.clock_after.height, FINALIZED_TIP);
}

#[tokio::test]
async fn aged_finalized_page_still_returns_its_exact_refund() {
    let fixture = fixture().await;
    let indexer = fixture.indexer();
    extend(&indexer, 200);
    indexer.set_tips([Some(200), Some(200)]);
    let result = fixture.observe(indexer).await;
    assert!(matches!(result.refund, NativeRefundObservation::Found(_)));
    assert_eq!(result.clock_after.height, 200);
}

#[tokio::test]
async fn terminal_discovered_refund_accepts_bounded_finalized_descendants_and_keeps_pinned_clock() {
    let fixture = fixture().await;
    let (request, _, runtime) = fixture.claimant(DiscoveryWindow::new(REFUND_BLOCK, 2).unwrap());
    let indexer = fixture.indexer();
    extend(&indexer, FINALIZED_TIP + 2);
    indexer.set_tips([Some(FINALIZED_TIP), Some(FINALIZED_TIP + 2)]);
    let planner = Arc::new(
        NativeEscrowPlanner::new(
            Participant::Taker,
            secret(CLAIMANT),
            PROGRAM,
            runtime.clone(),
            Arc::new(ChainNonces::new(0, &[CLAIMANT])),
        )
        .unwrap(),
    );
    let result = FinalizedWitnessedRefundObserver::new(runtime, planner, indexer)
        .observe(&request)
        .await
        .unwrap();
    assert!(matches!(result.refund, NativeRefundObservation::Found(_)));
    assert_eq!(result.clock_after.height, FINALIZED_TIP);
}

#[tokio::test]
async fn terminal_refund_rejects_broken_first_and_later_descendant_parent_links() {
    let fixture = fixture().await;
    for broken in [FINALIZED_TIP + 1, FINALIZED_TIP + 2] {
        let indexer = fixture.indexer();
        extend(&indexer, FINALIZED_TIP + 2);
        let mut block = indexer.chain().blocks[&broken].clone();
        block.header.prev_block_hash = HashType([0x42; 32]);
        indexer.replace_block(block);
        indexer.set_tips([Some(FINALIZED_TIP), Some(FINALIZED_TIP + 2)]);
        assert_eq!(
            fixture.refused(indexer).await,
            ObservationError::InvalidObservation,
            "broken link at {broken}"
        );
    }
}

#[tokio::test]
async fn terminal_refund_rejects_descendant_id_hash_disagreement() {
    let fixture = fixture().await;
    let indexer = fixture.indexer();
    extend(&indexer, FINALIZED_TIP + 2);
    indexer.set_tips([Some(FINALIZED_TIP), Some(FINALIZED_TIP + 2)]);
    let base = Arc::clone(&indexer);
    assert_eq!(
        fixture
            .refused(Arc::new(support::fake_indexer::HashDisagrees::new(
                base,
                FINALIZED_TIP + 2
            )))
            .await,
        ObservationError::InvalidObservation
    );
}

#[tokio::test]
async fn terminal_refund_rejects_pinned_block_replacement_and_aba() {
    let fixture = fixture().await;
    // The pinned tip is replaced at its height after the first reads, for
    // good (replacement) or between two reads (from its second read on).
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
            ObservationError::MovingTip,
            "replaced from read {change_from}"
        );
    }
}

#[tokio::test]
async fn terminal_refund_rejects_height_regression_and_unbounded_advance() {
    let fixture = fixture().await;
    let regressed = fixture.indexer();
    regressed.set_tips([Some(FINALIZED_TIP), Some(FINALIZED_TIP - 1)]);
    assert_eq!(
        fixture.refused(regressed).await,
        ObservationError::MovingTip
    );

    let far = fixture.indexer();
    far.set_tips([
        Some(FINALIZED_TIP),
        Some(FINALIZED_TIP + u64::from(MAX_DISCOVERY_BLOCKS) + 1),
    ]);
    assert_eq!(fixture.refused(far).await, ObservationError::Unavailable);
}

#[tokio::test]
async fn nonterminal_refund_snapshots_accept_verified_descendants_and_keep_pinned_clock() {
    let mut fixture = fixture().await;
    fixture.request.target = NativeRefundObservationTarget::StateOnly;
    let indexer = fixture.funded_indexer();
    extend(&indexer, FINALIZED_TIP + 2);
    indexer.set_tips([Some(FINALIZED_TIP), Some(FINALIZED_TIP + 2)]);
    let result = fixture.observe(indexer).await;
    assert_eq!(result.clock_after.height, FINALIZED_TIP);
    assert_eq!(
        accounts(&result).metadata.status(),
        lez_bridge_protocol::EscrowState::Funded
    );
}

#[tokio::test]
async fn nonce_mutation_unowned_refund_and_cross_role_request_fail_before_projection() {
    let fixture = fixture().await;
    // The indexer lists the owned refund's identity over a mutated nonce.
    let mutated = fixture.funded_indexer();
    let mut listing = indexed_public(&fixture.refund);
    listing.message.nonces[0].1 += 1;
    mutated.include_indexed(REFUND_BLOCK, listing, true);
    assert_eq!(
        fixture.refused(mutated).await,
        ObservationError::InvalidObservation
    );

    let indexer = fixture.indexer();
    let mut unowned = fixture.request.clone();
    unowned.target = NativeRefundObservationTarget::Exact {
        refund_transaction_id: TransactionId::from_bytes([0x13; 32]),
        window: DiscoveryWindow::new(REFUND_BLOCK, 2).unwrap(),
    };
    assert_eq!(
        fixture
            .observer(indexer.clone())
            .observe(&unowned)
            .await
            .unwrap_err(),
        ObservationError::Planner
    );
    // The depositor cannot discover; the claimant cannot observe exactly.
    let mut cross_role = fixture.request.clone();
    cross_role.target = NativeRefundObservationTarget::DiscoverByTerms {
        window: DiscoveryWindow::new(REFUND_BLOCK, 2).unwrap(),
    };
    assert_eq!(
        fixture
            .observer(indexer.clone())
            .observe(&cross_role)
            .await
            .unwrap_err(),
        ObservationError::Planner
    );
    assert_eq!(indexer.total_calls(), 0);
}

#[tokio::test]
async fn discovery_distinguishes_duplicate_conflicting_and_reverted_refunds() {
    let fixture = fixture().await;
    let (request, _, runtime) = fixture.claimant(DiscoveryWindow::new(REFUND_BLOCK, 2).unwrap());
    let observe = |indexer: Arc<FakeIndexer>| {
        let runtime = runtime.clone();
        let request = request.clone();
        async move {
            let planner = Arc::new(
                NativeEscrowPlanner::new(
                    Participant::Taker,
                    secret(CLAIMANT),
                    PROGRAM,
                    runtime.clone(),
                    Arc::new(ChainNonces::new(0, &[CLAIMANT])),
                )
                .unwrap(),
            );
            FinalizedWitnessedRefundObserver::new(runtime, planner, indexer)
                .observe(&request)
                .await
        }
    };

    let duplicate = fixture.indexer();
    duplicate.include(FINALIZED_TIP, &fixture.refund, true);
    assert_eq!(
        observe(duplicate).await.unwrap_err(),
        ObservationError::AmbiguousDiscovery
    );

    // An applied refund of the swap that pays someone other than the depositor.
    let conflicting = fixture.indexer();
    conflicting.include(
        FINALIZED_TIP,
        &signed(fixture.escrow.refund(account_of(77), account_of(77), 0), 77),
        true,
    );
    assert_eq!(
        observe(conflicting).await.unwrap_err(),
        ObservationError::ConflictingDiscovery
    );

    // A stranger's reverted refund changed nothing; the depositor's
    // reverted refund is terminal for its bytes.
    let funded = fixture.funded_indexer();
    funded.include(
        REFUND_BLOCK,
        &signed(
            fixture
                .escrow
                .refund(account_of(77), account_of(DEPOSITOR), 0),
            77,
        ),
        false,
    );
    assert_eq!(
        observe(Arc::clone(&funded)).await.unwrap().refund,
        NativeRefundObservation::Absent
    );
    funded.include(FINALIZED_TIP, &fixture.refund, false);
    assert!(matches!(
        observe(funded).await.unwrap().refund,
        NativeRefundObservation::Reverted(reverted) if reverted.transaction_id == fixture.refund_id()
    ));
}

#[tokio::test]
async fn authenticated_observation_is_repeatable_and_never_submits() {
    let fixture = fixture().await;
    let indexer = fixture.indexer();
    let sequencer = support::bridge::sequencer().await;
    let node = Arc::new(lez_sidecar::OfficialNodeRpc::connect_local(&sequencer.url()).unwrap());
    let runtime = Arc::new(lez_sidecar::BridgeRuntime::new(
        fixture.runtime.clone(),
        Arc::clone(&fixture.planner),
        node,
        Arc::clone(&indexer) as Arc<dyn FinalizedIndexerApi>,
    ));
    // The planner's refund was prepared in the fixture's run: the server
    // serves that run.
    let run_id = fixture.request.context.run_id.clone();
    let state = support::private_directory();
    let server = lez_sidecar::start_bridge_server(
        lez_sidecar::BridgeServerConfig::new(
            run_id.clone(),
            lez_sidecar::BridgeServerCapability::new(support::bridge::CAPABILITY).unwrap(),
            state.path().join("bridge-requests.v1.json"),
            std::net::SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, 0)),
        ),
        runtime,
    )
    .await
    .unwrap();
    let client = || {
        lez_bridge_client::BridgeClient::connect(lez_bridge_client::BridgeClientConfig::new(
            server.endpoint(),
            lez_bridge_client::SidecarCapability::new(support::bridge::CAPABILITY).unwrap(),
            run_id.clone(),
            fixture.runtime.clone(),
            std::time::Duration::from_secs(5),
        ))
        .unwrap()
    };

    let first = client()
        .observe_native_refund(fixture.request.clone())
        .await
        .unwrap();
    let tips = indexer.calls("getLastFinalizedBlockId");
    let second = client()
        .observe_native_refund(fixture.request.clone())
        .await
        .unwrap();

    assert_eq!(first, second);
    assert!(
        indexer.calls("getLastFinalizedBlockId") > tips,
        "a repeated observation reads a fresh stable tip"
    );
    assert_eq!(sequencer.calls("sendTransaction"), 0);
    server.stop().await.unwrap();
}
