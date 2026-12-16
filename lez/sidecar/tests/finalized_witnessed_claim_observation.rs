//! The finalized witnessed (BTC) claim observer on LEZ v0.4.1.

mod support;

use std::sync::Arc;

use indexer_service_protocol::{BedrockStatus, HashType, Transaction};
use lee::{PublicTransaction, public_transaction::Message};
use lez_bridge_protocol::{
    DiscoveryWindow, ExactMessageBytes, FinalizedWitnessedClaimObservationTarget,
    FinalizedWitnessedClaimScanOutcome, Hex32, ObserveFinalizedWitnessedClaimRequest, Participant,
    PreparedWitnessedClaim, RequestId, RuntimeDescriptor, TransactionId,
};
use lez_escrow::{ClaimAuthority, EscrowState, EscrowStatus, Message as EscrowMessage};
use lez_sidecar::{
    FinalizedIndexerApi, FinalizedWitnessedClaimObserver, ObservationError,
    transactions::{EscrowAddress, aggregate_signed_digest},
};
use support::{
    PROGRAM, account_of, aggregate_key, aggregate_signed, aggregate_signed_in, context,
    fake_indexer::{FakeIndexer, HashDisagrees, ReplacedBlock, empty_block, indexed_public},
    h, runtime, witnessed_state, witnessed_terms, zone,
};

const DEPOSITOR: u8 = 11;
const CLAIMANT: u8 = 12;
const KEY: u8 = 21;

struct Fixture {
    runtime: RuntimeDescriptor,
    request: ObserveFinalizedWitnessedClaimRequest,
    claim: PublicTransaction,
    escrow: EscrowAddress,
}

impl Fixture {
    fn claimed(&self) -> EscrowState {
        witnessed_state(&self.request.terms, EscrowStatus::Claimed)
    }

    fn transaction_id(&self) -> TransactionId {
        TransactionId::from_bytes(self.claim.hash())
    }

    /// A finalized chain up to block 11: the escrow funded from block 2 on,
    /// the claim in block 10 with `success`, and the escrow `after` it.
    fn indexer_with(
        &self,
        success: bool,
        after: Option<&EscrowState>,
        balance: u128,
    ) -> FakeIndexer {
        let indexer = FakeIndexer::new(11);
        let funded = witnessed_state(&self.request.terms, EscrowStatus::Funded);
        let account = self.escrow.account();
        indexer.set_escrow(2, account, PROGRAM, Some(&funded), 991);
        indexer.include(10, &self.claim, success);
        indexer.set_escrow(10, account, PROGRAM, after, balance);
        indexer
    }

    fn indexer(&self) -> Arc<FakeIndexer> {
        Arc::new(self.indexer_with(true, Some(&self.claimed()), 0))
    }

    fn observer(&self, indexer: Arc<dyn FinalizedIndexerApi>) -> FinalizedWitnessedClaimObserver {
        FinalizedWitnessedClaimObserver::new(self.runtime.clone(), indexer)
    }

    fn peerless(&self) -> ObserveFinalizedWitnessedClaimRequest {
        let mut request = self.request.clone();
        request.target = FinalizedWitnessedClaimObservationTarget::DiscoverByTerms;
        request
    }

    async fn refused(&self, indexer: Arc<dyn FinalizedIndexerApi>) -> ObservationError {
        self.observer(indexer)
            .observe(&self.request)
            .await
            .unwrap_err()
    }
}

fn claim_message(escrow: EscrowAddress, x_only: &[u8; 32], recipient: u8) -> Message {
    escrow.aggregate_ending(
        &EscrowMessage::ClaimNativeWitnessed {
            swap_id: escrow.swap_id,
        },
        x_only,
        account_of(recipient),
    )
}

/// The Maker claims from the Taker's escrow; the claim is in block 10 and
/// the window is blocks 10 and 11.
fn fixture() -> Fixture {
    let (x_only, key) = aggregate_key(KEY);
    let terms = witnessed_terms(Participant::Taker, DEPOSITOR, CLAIMANT, x_only);
    let runtime = runtime(Participant::Maker, account_of(CLAIMANT), PROGRAM);
    let escrow = EscrowAddress::new(PROGRAM, *terms.swap_id().as_bytes());
    let message = claim_message(escrow, &x_only, CLAIMANT);
    let prepared = PreparedWitnessedClaim::new(
        RequestId::new("prepare-witnessed-claim-0001").unwrap(),
        Hex32::from_bytes(aggregate_signed_digest(&message, &zone(), &x_only)),
        ExactMessageBytes::new(message.to_bytes()).unwrap(),
    );
    let claim = aggregate_signed(message, &x_only, &key);
    let request = ObserveFinalizedWitnessedClaimRequest::new(
        context(
            "witnessed-claim-run-0001",
            "observe-witnessed-claim-0001",
            Participant::Maker,
        ),
        runtime.clone(),
        terms,
        prepared,
        TransactionId::from_bytes(claim.hash()),
        DiscoveryWindow::new(10, 2).unwrap(),
    );
    Fixture {
        runtime,
        request,
        claim,
        escrow,
    }
}

#[tokio::test]
async fn exact_claim_is_returned_only_after_sequential_dual_lookup_and_stable_finalized_tip() {
    let fixture = fixture();
    let indexer = fixture.indexer();
    let result = fixture
        .observer(indexer.clone())
        .observe(&fixture.request)
        .await
        .unwrap();
    let claim = &result.claim;
    assert_eq!(claim.transaction.transaction_id, fixture.transaction_id());
    assert!(claim.transaction.succeeded);
    assert_eq!(claim.instruction.claim, fixture.request.claim);
    assert_eq!(
        claim.instruction.claimant_account_id,
        fixture.request.terms.claimant_account_id()
    );
    let escrow = Hex32::from_bytes(fixture.escrow.account().into_value());
    assert_eq!(
        claim.instruction.ordered_account_ids.as_slice(),
        [
            escrow,
            escrow,
            fixture.request.terms.claimant_account_id(),
            fixture.request.terms.aggregate_authority_account_id()
        ]
    );
    assert_eq!(claim.containing_block.block_id, 10);
    assert_eq!(
        claim.metadata.status,
        lez_bridge_protocol::EscrowState::Claimed
    );
    assert_eq!(claim.metadata.account_id, escrow);
    assert_eq!(claim.custody.account_id, escrow);
    assert_eq!(claim.custody.owner_program_id, h(0));
    assert_eq!(claim.custody.balance.as_u128(), 0);
    assert_eq!(result.finalized_tip.height, 11);
    // The escrow state and the custody are read as two views at the
    // containing block; the tip is read before the scan and after it.
    assert_eq!(indexer.calls("getAccountViewAtBlock"), 2);
    assert_eq!(indexer.calls("getLastFinalizedBlockId"), 3);
}

#[tokio::test]
async fn exact_presence_and_stable_complete_absence_are_distinct_successes() {
    let fixture = fixture();
    let classified = fixture
        .observer(fixture.indexer())
        .classify(&fixture.request)
        .await
        .unwrap();
    assert!(matches!(
        classified.outcome,
        FinalizedWitnessedClaimScanOutcome::PresentExact { ref claim }
            if claim.transaction.transaction_id == fixture.transaction_id()
    ));
    assert_eq!(classified.scanned_window, fixture.request.window);

    let indexer = Arc::new(FakeIndexer::new(11));
    let not_found = fixture
        .observer(indexer.clone())
        .classify(&fixture.request)
        .await
        .unwrap();
    assert_eq!(
        not_found.outcome,
        FinalizedWitnessedClaimScanOutcome::NotFound
    );
    assert_eq!(not_found.scanned_window, fixture.request.window);
    assert_eq!(not_found.finalized_tip.height, 11);
    assert_eq!(
        indexer.calls("getLastFinalizedBlockId"),
        3,
        "absence is definitive only after the pinned prefix is confirmed"
    );
}

#[tokio::test]
async fn a_reverted_claim_is_terminal_and_never_found() {
    let fixture = fixture();
    // The claim is included and reverted: the escrow stays Funded.
    let funded = witnessed_state(&fixture.request.terms, EscrowStatus::Funded);
    let observer = fixture.observer(Arc::new(fixture.indexer_with(false, Some(&funded), 991)));
    let classified = observer.classify(&fixture.request).await.unwrap();
    let FinalizedWitnessedClaimScanOutcome::Reverted {
        transaction_id,
        position,
    } = classified.outcome
    else {
        panic!("a reverted claim: {:?}", classified.outcome);
    };
    assert_eq!(transaction_id, fixture.transaction_id());
    assert_eq!(position.height, 10);
    assert_eq!(position.transaction_index, 0);
    assert_eq!(
        observer.observe(&fixture.request).await.unwrap_err(),
        ObservationError::Reverted
    );
    // Discovery by terms reports it the same way.
    let discovered = observer.classify(&fixture.peerless()).await.unwrap();
    assert!(matches!(
        discovered.outcome,
        FinalizedWitnessedClaimScanOutcome::Reverted { transaction_id: id, .. }
            if id == fixture.transaction_id()
    ));
}

#[tokio::test]
async fn a_succeeded_receipt_without_the_claimed_state_is_not_a_claim() {
    let fixture = fixture();
    let funded = witnessed_state(&fixture.request.terms, EscrowStatus::Funded);
    let indexer = Arc::new(fixture.indexer_with(true, Some(&funded), 991));
    assert_eq!(
        fixture.refused(indexer).await,
        ObservationError::InvalidObservation
    );
}

#[tokio::test]
async fn a_transaction_without_its_receipt_is_refused() {
    let fixture = fixture();
    let indexer = fixture.indexer();
    let mut block = indexer.chain().blocks[&10].clone();
    block.body.receipts.clear();
    indexer.replace_block(block);
    assert_eq!(
        fixture.refused(indexer).await,
        ObservationError::InvalidObservation
    );
}

#[tokio::test]
async fn strict_finalized_prefix_can_prove_exact_presence() {
    let mut fixture = fixture();
    fixture.request.window = DiscoveryWindow::new(10, 4).unwrap();
    let result = fixture
        .observer(fixture.indexer())
        .classify(&fixture.request)
        .await
        .unwrap();
    assert_eq!(result.scanned_window, DiscoveryWindow::new(10, 2).unwrap());
    assert!(matches!(
        result.outcome,
        FinalizedWitnessedClaimScanOutcome::PresentExact { claim }
            if claim.transaction.transaction_id == fixture.transaction_id()
    ));
}

#[tokio::test]
async fn strict_finalized_prefix_miss_is_uncertain_not_absence() {
    let mut fixture = fixture();
    fixture.request.window = DiscoveryWindow::new(10, 4).unwrap();
    let result = fixture
        .observer(Arc::new(FakeIndexer::new(11)))
        .classify(&fixture.request)
        .await
        .unwrap();
    assert_eq!(result.scanned_window, DiscoveryWindow::new(10, 2).unwrap());
    assert_eq!(
        result.outcome,
        FinalizedWitnessedClaimScanOutcome::Uncertain {}
    );
}

#[tokio::test]
async fn unavailable_before_authorized_start_never_becomes_not_found() {
    let fixture = fixture();
    assert_eq!(
        fixture
            .observer(Arc::new(FakeIndexer::new(9)))
            .classify(&fixture.request)
            .await
            .unwrap_err(),
        ObservationError::Unavailable
    );
}

#[tokio::test]
async fn an_indexer_of_another_genesis_is_refused() {
    let fixture = fixture();
    let indexer = fixture.indexer();
    let mut genesis = empty_block(1);
    genesis.header.hash = HashType([0x77; 32]);
    indexer.replace_block(genesis);
    assert_eq!(
        fixture
            .observer(indexer)
            .classify(&fixture.request)
            .await
            .unwrap_err(),
        ObservationError::InvalidObservation
    );
}

#[tokio::test]
async fn caller_can_advance_to_a_fresh_finalized_window() {
    let fixture = fixture();
    let observer = fixture.observer(Arc::new(FakeIndexer::new(11)));
    let mut first = fixture.request.clone();
    first.window = DiscoveryWindow::new(10, 1).unwrap();
    let mut fresh = fixture.request.clone();
    fresh.context.request_id = RequestId::new("fresh-finalized-presence-window").unwrap();
    fresh.window = DiscoveryWindow::new(11, 1).unwrap();
    let first_result = observer.classify(&first).await.unwrap();
    let fresh_result = observer.classify(&fresh).await.unwrap();
    assert_eq!(first_result.scanned_window, first.window);
    assert_eq!(fresh_result.scanned_window, fresh.window);
    assert_eq!(
        first_result.outcome,
        FinalizedWitnessedClaimScanOutcome::NotFound
    );
    assert_eq!(
        fresh_result.outcome,
        FinalizedWitnessedClaimScanOutcome::NotFound
    );
}

#[tokio::test]
async fn unique_claim_is_discovered_from_terms_without_peer_transaction_id() {
    let fixture = fixture();
    let request = fixture.peerless();
    let result = fixture
        .observer(fixture.indexer())
        .observe(&request)
        .await
        .unwrap();
    assert_eq!(result.claim.instruction.claim, request.claim);
    assert_eq!(result.claim.containing_block.block_id, 10);
    assert_eq!(result.claim.custody.balance.as_u128(), 0);
}

#[tokio::test]
async fn peerless_discovery_distinguishes_ambiguity_conflict_and_absence() {
    let fixture = fixture();
    let request = fixture.peerless();

    let ambiguous = fixture.indexer();
    ambiguous.include(11, &fixture.claim, true);
    assert_eq!(
        fixture
            .observer(ambiguous)
            .observe(&request)
            .await
            .unwrap_err(),
        ObservationError::AmbiguousDiscovery
    );

    // An applied claim of the same escrow that pays someone else.
    let (x_only, key) = aggregate_key(KEY);
    let other = aggregate_signed(claim_message(fixture.escrow, &x_only, 77), &x_only, &key);
    let conflicting = Arc::new(FakeIndexer::new(11));
    conflicting.include(10, &other, true);
    assert_eq!(
        fixture
            .observer(conflicting)
            .observe(&request)
            .await
            .unwrap_err(),
        ObservationError::ConflictingDiscovery
    );

    assert_eq!(
        fixture
            .observer(Arc::new(FakeIndexer::new(11)))
            .observe(&request)
            .await
            .unwrap_err(),
        ObservationError::Unavailable
    );
}

#[tokio::test]
async fn a_reverted_claim_of_other_bytes_changes_nothing_for_discovery() {
    let fixture = fixture();
    let (x_only, key) = aggregate_key(KEY);
    let other = aggregate_signed(claim_message(fixture.escrow, &x_only, 77), &x_only, &key);
    let indexer = fixture.indexer();
    indexer.include(11, &other, false);
    let result = fixture
        .observer(indexer)
        .observe(&fixture.peerless())
        .await
        .unwrap();
    assert_eq!(
        result.claim.transaction.transaction_id,
        fixture.transaction_id()
    );
}

#[tokio::test]
async fn a_claim_signed_in_another_zone_is_not_the_transcript() {
    let fixture = fixture();
    let (x_only, key) = aggregate_key(KEY);
    let foreign = aggregate_signed_in(
        claim_message(fixture.escrow, &x_only, CLAIMANT),
        &x_only,
        &key,
        &[0x99; 32],
    );
    let indexer = Arc::new(FakeIndexer::new(11));
    indexer.include(10, &foreign, true);
    indexer.set_escrow(
        10,
        fixture.escrow.account(),
        PROGRAM,
        Some(&fixture.claimed()),
        0,
    );
    let mut request = fixture.request.clone();
    request.target = FinalizedWitnessedClaimObservationTarget::Exact {
        claim_transaction_id: TransactionId::from_bytes(foreign.hash()),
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

#[tokio::test]
async fn pending_or_strict_prefix_miss_fails_closed_for_found_only_observation() {
    let fixture = fixture();
    let pending = fixture.indexer();
    let mut block = pending.chain().blocks[&10].clone();
    block.bedrock_status = BedrockStatus::Pending;
    pending.replace_block(block);
    assert_eq!(
        fixture.refused(pending).await,
        ObservationError::InvalidObservation
    );

    assert_eq!(
        fixture.refused(Arc::new(FakeIndexer::new(10))).await,
        ObservationError::Unavailable
    );
}

#[tokio::test]
async fn advancing_tip_preserves_pinned_prefix_but_by_id_hash_disagreement_fails_closed() {
    let fixture = fixture();
    let indexer = fixture.indexer();
    indexer.replace_block(empty_block(12));
    indexer.set_tips([Some(11), Some(11), Some(12)]);
    let result = fixture
        .observer(indexer)
        .observe(&fixture.request)
        .await
        .unwrap();
    assert_eq!(result.finalized_tip.height, 11);
    assert_eq!(result.claim.containing_block.block_id, 10);

    assert_eq!(
        fixture
            .refused(Arc::new(HashDisagrees::new(fixture.indexer(), 11)))
            .await,
        ObservationError::InvalidObservation
    );
}

#[tokio::test]
async fn finalized_claim_must_be_ancestral_to_the_stable_tip() {
    let fixture = fixture();
    let disconnected = fixture.indexer();
    let mut tip = disconnected.chain().blocks[&11].clone();
    tip.header.prev_block_hash = HashType([99; 32]);
    disconnected.replace_block(tip);
    assert_eq!(
        fixture.refused(disconnected).await,
        ObservationError::InvalidObservation
    );

    let mut unanchored = fixture.request.clone();
    unanchored.window = DiscoveryWindow::new(10, 1).unwrap();
    let result = fixture
        .observer(fixture.indexer())
        .observe(&unanchored)
        .await
        .unwrap();
    assert_eq!(result.finalized_tip.height, 10);
    assert_eq!(result.claim.containing_block.block_id, 10);

    let far_advanced = fixture.indexer();
    far_advanced.set_tips([Some(10 + 4_096)]);
    let result = fixture
        .observer(far_advanced)
        .observe(&fixture.request)
        .await
        .unwrap();
    assert_eq!(result.finalized_tip.height, 11);
}

#[tokio::test]
async fn same_height_tip_with_changed_consistent_block_identity_fails_closed() {
    let fixture = fixture();
    for change_from in [1, 2] {
        // Block by block, so that block 11 is read by id three times.
        let base = fixture.indexer();
        base.chain().batch = false;
        let indexer = Arc::new(ReplacedBlock::new(base, 11, change_from));
        assert_eq!(
            fixture.refused(indexer).await,
            ObservationError::MovingTip,
            "change from read {change_from}"
        );
    }
}

#[tokio::test]
async fn multiple_occurrences_or_mutated_noncanonical_transaction_fails_closed() {
    let fixture = fixture();
    let duplicate = fixture.indexer();
    duplicate.include(11, &fixture.claim, true);
    assert_eq!(
        fixture.refused(duplicate).await,
        ObservationError::AmbiguousDiscovery
    );

    // The indexer lists the claim's hash over other bytes.
    let mutated = Arc::new(FakeIndexer::new(11));
    let mut listing = indexed_public(&fixture.claim);
    listing.message.root.message.push(99);
    mutated.include_indexed(10, listing, true);
    assert_eq!(
        fixture.refused(mutated).await,
        ObservationError::InvalidObservation
    );

    // A privacy-preserving transaction under the claim's identity.
    let private = fixture.indexer();
    let mut block = private.chain().blocks[&10].clone();
    let Transaction::Public(public) = block.body.transactions[0].clone() else {
        panic!("a public fixture");
    };
    block.body.transactions[0] =
        Transaction::PrivacyPreserving(indexer_service_protocol::PrivacyPreservingTransaction {
            hash: public.hash,
            message: serde_json::from_value(serde_json::json!({
                "public_context": {
                    "actors": [], "authorized_accounts": [], "promotions": [],
                    "private_signers": []
                },
                "boundary": [], "async_messages": [], "recovery_bindings": [],
                "public_root": null, "nonces": [], "private_actions": [],
                "block_validity_window": [null, null],
                "timestamp_validity_window": [null, null], "admission_evidence": [],
                "proven_fee": null, "fee": null
            }))
            .unwrap(),
            witness_set: public.witness_set,
        });
    private.replace_block(block);
    assert_eq!(
        fixture.refused(private).await,
        ObservationError::InvalidObservation
    );
}

/// TM-0032: anyone can credit the escrow account, in the claim's own block
/// too, so a claimed escrow is recognised whatever its custody holds.
#[tokio::test]
async fn claimed_escrow_is_recognised_with_a_credited_custody() {
    let fixture = fixture();
    let indexer = Arc::new(fixture.indexer_with(true, Some(&fixture.claimed()), 1));
    let result = fixture
        .observer(indexer)
        .observe(&fixture.request)
        .await
        .unwrap();
    assert_eq!(
        result.claim.metadata.status,
        lez_bridge_protocol::EscrowState::Claimed
    );
    assert_eq!(result.claim.custody.balance.as_u128(), 1);
}

#[tokio::test]
async fn mutated_terminal_state_fails_closed() {
    let fixture = fixture();
    let mutations: [fn(&mut EscrowState); 7] = [
        |state| state.amount += 1,
        |state| state.refund_at += 1,
        |state| state.depositor = lee::AccountId::new([88; 32]),
        |state| state.terms_hash = [89; 32],
        |state| state.status = EscrowStatus::Funded,
        |state| state.version += 1,
        |state| {
            if let ClaimAuthority::AggregateWitness { fee_budget, .. } = &mut state.claim_authority
            {
                *fee_budget -= 1;
            }
        },
    ];
    for mutate in mutations {
        let mut state = fixture.claimed();
        mutate(&mut state);
        let indexer = Arc::new(fixture.indexer_with(true, Some(&state), 0));
        assert_eq!(
            fixture.refused(indexer).await,
            ObservationError::InvalidObservation
        );
    }
    // No escrow state at all after the claim's block.
    let indexer = Arc::new(fixture.indexer_with(true, None, 0));
    assert_eq!(
        fixture.refused(indexer).await,
        ObservationError::InvalidObservation
    );
}

#[tokio::test]
async fn either_bound_actor_can_observe_but_cross_role_signer_is_rejected() {
    let fixture = fixture();
    let mut runtime = fixture.runtime.clone();
    runtime.sidecar_role = Participant::Taker;
    runtime.signer_account_id = fixture.request.terms.depositor_account_id();
    let mut request = fixture.peerless();
    request.context.sidecar_role = Participant::Taker;
    request.runtime = runtime.clone();
    let observed = FinalizedWitnessedClaimObserver::new(runtime.clone(), fixture.indexer())
        .observe(&request)
        .await
        .unwrap();
    assert_eq!(observed.claim.containing_block.block_id, 10);

    runtime.signer_account_id = h(99);
    request.runtime = runtime.clone();
    let indexer = fixture.indexer();
    assert_eq!(
        FinalizedWitnessedClaimObserver::new(runtime, indexer.clone())
            .observe(&request)
            .await
            .unwrap_err(),
        ObservationError::Planner
    );
    assert_eq!(indexer.total_calls(), 0);
}

#[tokio::test]
async fn authenticated_bridge_server_peerless_observation_is_repeatable_and_never_submits() {
    let fixture = fixture();
    let sequencer = support::bridge::sequencer().await;
    let state = support::private_directory();
    let indexer = fixture.indexer();
    let sidecar = support::bridge::start(
        Participant::Maker,
        CLAIMANT,
        &sequencer,
        indexer.clone(),
        state.path(),
    )
    .await;
    let mut request = fixture.peerless();
    request.context = context(
        support::bridge::RUN,
        "authenticated-finalized-claim",
        Participant::Maker,
    );
    assert_eq!(
        request.target,
        FinalizedWitnessedClaimObservationTarget::DiscoverByTerms
    );

    let first = sidecar
        .client()
        .observe_finalized_witnessed_claim(request.clone())
        .await
        .unwrap();
    let tips = indexer.calls("getLastFinalizedBlockId");
    let second = sidecar
        .client()
        .observe_finalized_witnessed_claim(request.clone())
        .await
        .unwrap();
    assert!(
        indexer.calls("getLastFinalizedBlockId") > tips,
        "a repeated observation reads a fresh stable tip"
    );
    let mut presence_request = request;
    presence_request.context.request_id =
        RequestId::new("authenticated-finalized-presence").unwrap();
    let presence = sidecar
        .client()
        .classify_finalized_witnessed_claim(presence_request)
        .await
        .unwrap();

    assert_eq!(first, second);
    assert_eq!(
        first.claim.transaction.transaction_id,
        fixture.transaction_id()
    );
    assert!(matches!(
        presence,
        lez_bridge_client::FinalizedWitnessedClaimPresence::PresentExact { ref claim, .. }
            if claim.transaction.transaction_id == fixture.transaction_id()
    ));
    assert!(!presence.authorizes_initial_submission());
    assert_eq!(sequencer.calls("sendTransaction"), 0);
    sidecar.stop().await;
}
