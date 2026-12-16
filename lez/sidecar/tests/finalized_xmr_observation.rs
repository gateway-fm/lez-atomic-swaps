//! The finalized native-XMR (v3) effect classifier on LEZ v0.4.1.

mod support;

use std::sync::Arc;

use indexer_service_protocol::HashType;
use lee::PublicTransaction;
use lez_bridge_protocol::{
    ClassifyFinalizedNativeXmrEffectV3Request, ClassifyFinalizedNativeXmrEffectV3Result,
    DiscoveryWindow, FinalizedNativeXmrScanOutcomeV3, FinalizedNativeXmrTransactionTargetV3,
    FinalizedNativeXmrUnavailableReasonV3, Hex32, Participant, TransactionId, XmrNativeEffectV3,
    XmrNativeEscrowStateV3, XmrNativeEscrowTermsV3,
};
use lez_escrow::{
    ClaimAuthority, ESCROW_STATE_VERSION, EscrowState, EscrowStatus, Message as EscrowMessage,
    WITNESSED_FEE_BUDGET,
};
use lez_sidecar::{
    FinalizedNativeXmrEffectObserver, NativeEscrowPlanner, ObservationError,
    transactions::{EscrowAddress, message_hash},
};
use support::{
    ChainNonces, PROGRAM, XMR_SWAP, account_of, aggregate_key, aggregate_signed,
    aggregate_signed_in, context,
    fake_indexer::{FakeIndexer, empty_block},
    runtime, secret, signed, xmr_terms,
};

const TAKER: u8 = 181;
const MAKER: u8 = 182;
const CLAIM: u8 = 183;
const REFUND: u8 = 184;
const EFFECT_BLOCK: u64 = 10;
const FINALIZED_TIP: u64 = 11;

fn terms() -> XmrNativeEscrowTermsV3 {
    xmr_terms(
        TAKER,
        MAKER,
        aggregate_key(CLAIM).0,
        aggregate_key(REFUND).0,
        0,
    )
}

fn escrow() -> EscrowAddress {
    EscrowAddress::new(PROGRAM, XMR_SWAP)
}

/// The escrow state the fixtures' terms leave in `status`.
fn state(status: EscrowStatus) -> EscrowState {
    let input = terms().to_input();
    let account = |value: Hex32| lee::AccountId::new(*value.as_bytes());
    EscrowState {
        version: ESCROW_STATE_VERSION,
        swap_id: XMR_SWAP,
        terms_hash: *input.activation_commitment.as_bytes(),
        claim_authority: ClaimAuthority::XmrDualAdaptor {
            claim_aggregate_x_only_public_key: aggregate_key(CLAIM).0,
            claim_aggregate_account_id: account(input.claim_authority_account_id),
            refund_aggregate_x_only_public_key: aggregate_key(REFUND).0,
            refund_aggregate_account_id: account(input.refund_authority_account_id),
            maker_dleq_transcript_commitment: *input.maker_dleq_transcript_commitment.as_bytes(),
            taker_dleq_transcript_commitment: *input.taker_dleq_transcript_commitment.as_bytes(),
            claim_partial_context_binding: *input.claim_partial_context_binding.as_bytes(),
            claim_partial_commitment: *input.claim_partial_commitment.as_bytes(),
            punish_at: input.punish_at_ms,
            claim_fee_budget: WITNESSED_FEE_BUDGET,
            refund_fee_budget: WITNESSED_FEE_BUDGET,
        },
        depositor: account_of(TAKER),
        claimant: account_of(MAKER),
        amount: input.amount,
        refund_at: input.refund_at_ms,
        status,
    }
}

fn funding() -> PublicTransaction {
    signed(
        escrow().fund(
            account_of(TAKER),
            1,
            &[aggregate_key(CLAIM).0, aggregate_key(REFUND).0],
        ),
        TAKER,
    )
}

fn claim_in(zone: &[u8; 32]) -> PublicTransaction {
    let (x_only, key) = aggregate_key(CLAIM);
    aggregate_signed_in(
        escrow().aggregate_ending(
            &EscrowMessage::ClaimNativeXmr { swap_id: XMR_SWAP },
            &x_only,
            account_of(MAKER),
        ),
        &x_only,
        &key,
        zone,
    )
}

fn claim() -> PublicTransaction {
    claim_in(&support::zone())
}

fn refund() -> PublicTransaction {
    let (x_only, key) = aggregate_key(REFUND);
    aggregate_signed(
        escrow().aggregate_ending(
            &EscrowMessage::RefundNativeXmr { swap_id: XMR_SWAP },
            &x_only,
            account_of(TAKER),
        ),
        &x_only,
        &key,
    )
}

/// The chain: the escrow funded from block 2 on, `effect` in block 10 with
/// `success`, the escrow `after` it with `balance`.
fn indexer(
    effect: &PublicTransaction,
    success: bool,
    after: EscrowStatus,
    balance: u128,
) -> Arc<FakeIndexer> {
    let indexer = FakeIndexer::new(FINALIZED_TIP);
    let account = escrow().account();
    indexer.set_escrow(
        2,
        account,
        PROGRAM,
        Some(&state(EscrowStatus::Funded)),
        5_000,
    );
    indexer.include(EFFECT_BLOCK, effect, success);
    indexer.set_escrow(EFFECT_BLOCK, account, PROGRAM, Some(&state(after)), balance);
    Arc::new(indexer)
}

/// The Maker's classifier, discovering `effect` by terms in blocks 10 and 11.
async fn classify(
    indexer: Arc<FakeIndexer>,
    effect: XmrNativeEffectV3,
) -> Result<ClassifyFinalizedNativeXmrEffectV3Result, ObservationError> {
    let runtime = runtime(Participant::Maker, account_of(MAKER), PROGRAM);
    let planner = Arc::new(
        NativeEscrowPlanner::new(
            Participant::Maker,
            secret(MAKER),
            PROGRAM,
            runtime.clone(),
            Arc::new(ChainNonces::new(0, &[MAKER])),
        )
        .unwrap(),
    );
    FinalizedNativeXmrEffectObserver::new(planner, indexer)
        .classify(&ClassifyFinalizedNativeXmrEffectV3Request {
            context: context(
                "xmr-finalized-run",
                "xmr-finalized-classify",
                Participant::Maker,
            ),
            runtime,
            terms: terms(),
            effect,
            target: FinalizedNativeXmrTransactionTargetV3::DiscoverByTerms {},
            window: DiscoveryWindow::new(EFFECT_BLOCK, 2).unwrap(),
        })
        .await
}

#[tokio::test]
async fn a_funding_is_found_with_the_constant_fee_budgets_and_the_custody() {
    let funding = funding();
    let result = classify(
        indexer(&funding, true, EscrowStatus::Funded, 5_000),
        XmrNativeEffectV3::Fund,
    )
    .await
    .unwrap();
    let FinalizedNativeXmrScanOutcomeV3::Found { facts, .. } = result.outcome else {
        panic!("a found funding: {:?}", result.outcome)
    };
    assert_eq!(
        facts.transaction.transaction_id,
        TransactionId::from_bytes(funding.hash())
    );
    assert_eq!(
        facts.transaction.signer_account_ids.as_slice(),
        [support::hex32(account_of(TAKER))]
    );
    assert_eq!(
        facts.instruction.message_hash,
        Hex32::from_bytes(message_hash(funding.message()))
    );
    assert_eq!(facts.metadata.state, XmrNativeEscrowStateV3::Funded);
    assert_eq!(facts.custody.balance.as_u128(), 5_000);
    assert!(facts.aggregate_signature.is_none());
}

#[tokio::test]
async fn a_funded_state_needs_the_constant_fee_budgets_and_the_amount() {
    let funding = funding();
    for balance in [4_999] {
        assert_eq!(
            classify(
                indexer(&funding, true, EscrowStatus::Funded, balance),
                XmrNativeEffectV3::Fund
            )
            .await
            .unwrap_err(),
            ObservationError::InvalidObservation
        );
    }
    let indexer = indexer(&funding, true, EscrowStatus::Funded, 5_000);
    let mut other_budget = state(EscrowStatus::Funded);
    if let ClaimAuthority::XmrDualAdaptor {
        refund_fee_budget, ..
    } = &mut other_budget.claim_authority
    {
        *refund_fee_budget -= 1;
    }
    indexer.set_escrow(
        EFFECT_BLOCK,
        escrow().account(),
        PROGRAM,
        Some(&other_budget),
        5_000,
    );
    assert_eq!(
        classify(indexer, XmrNativeEffectV3::Fund)
            .await
            .unwrap_err(),
        ObservationError::InvalidObservation
    );
}

#[tokio::test]
async fn a_reverted_funding_is_reported_reverted() {
    let funding = funding();
    let result = classify(
        indexer(&funding, false, EscrowStatus::Empty, 0),
        XmrNativeEffectV3::Fund,
    )
    .await
    .unwrap();
    let FinalizedNativeXmrScanOutcomeV3::Reverted {
        transaction_id,
        position,
        ..
    } = result.outcome
    else {
        panic!("a reverted funding: {:?}", result.outcome)
    };
    assert_eq!(transaction_id, TransactionId::from_bytes(funding.hash()));
    assert_eq!(position.height, EFFECT_BLOCK);
}

#[tokio::test]
async fn the_claim_is_the_committed_transcript_in_the_descriptor_zone() {
    let claim = claim();
    let result = classify(
        indexer(&claim, true, EscrowStatus::Claimed, 0),
        XmrNativeEffectV3::Claim,
    )
    .await
    .unwrap();
    let FinalizedNativeXmrScanOutcomeV3::Found { facts, .. } = result.outcome else {
        panic!("a found claim: {:?}", result.outcome)
    };
    assert_eq!(
        facts.instruction.message_hash,
        terms().to_input().claim_message_hash
    );
    assert!(facts.aggregate_signature.is_some());
    assert_eq!(facts.metadata.state, XmrNativeEscrowStateV3::Claimed);

    // Signed in another zone, the claim is not the transcript.
    let foreign = claim_in(&[0x99; 32]);
    assert_eq!(
        classify(
            indexer(&foreign, true, EscrowStatus::Claimed, 0),
            XmrNativeEffectV3::Claim
        )
        .await
        .unwrap_err(),
        ObservationError::InvalidObservation
    );
    // Reverted there, it changed nothing and is skipped.
    let skipped = classify(
        indexer(&foreign, false, EscrowStatus::Funded, 5_000),
        XmrNativeEffectV3::Claim,
    )
    .await
    .unwrap();
    assert!(matches!(
        skipped.outcome,
        FinalizedNativeXmrScanOutcomeV3::Uncertain { .. }
    ));
}

#[tokio::test]
async fn a_reverted_claim_is_reported_reverted() {
    let claim = claim();
    let result = classify(
        indexer(&claim, false, EscrowStatus::Funded, 5_000),
        XmrNativeEffectV3::Claim,
    )
    .await
    .unwrap();
    assert!(matches!(
        result.outcome,
        FinalizedNativeXmrScanOutcomeV3::Reverted { transaction_id, .. }
            if transaction_id == TransactionId::from_bytes(claim.hash())
    ));
}

#[tokio::test]
async fn two_applied_fundings_are_conflicting_matches() {
    let funding = funding();
    let indexer = indexer(&funding, true, EscrowStatus::Funded, 5_000);
    indexer.include(FINALIZED_TIP, &funding, true);
    let result = classify(indexer, XmrNativeEffectV3::Fund).await.unwrap();
    assert_eq!(
        result.outcome,
        FinalizedNativeXmrScanOutcomeV3::unavailable(
            FinalizedNativeXmrUnavailableReasonV3::ConflictingMatches
        )
    );
}

#[tokio::test]
async fn a_refund_from_its_refund_time_is_found_and_a_claimed_escrow_excludes_it() {
    let refund = refund();
    let input = terms().to_input();
    let indexer = indexer(&refund, true, EscrowStatus::Refunded, 0);
    let mut block = indexer.chain().blocks[&EFFECT_BLOCK].clone();
    block.header.timestamp = input.refund_at_ms;
    indexer.replace_block(block);
    let result = classify(indexer, XmrNativeEffectV3::Refund).await.unwrap();
    assert!(matches!(
        result.outcome,
        FinalizedNativeXmrScanOutcomeV3::Found { ref facts, .. }
            if facts.instruction.message_hash == input.refund_message_hash
    ));

    // Past punish_at it still is (ADR 0218: tag 16 is valid from refund_at
    // with no end).
    let result = classify(indexer_after_punish(&refund), XmrNativeEffectV3::Refund)
        .await
        .unwrap();
    assert!(matches!(
        result.outcome,
        FinalizedNativeXmrScanOutcomeV3::Found { .. }
    ));

    // Before refund_at an applied refund is not a refund.
    let early = crate::indexer(&refund, true, EscrowStatus::Refunded, 0);
    let mut block = early.chain().blocks[&EFFECT_BLOCK].clone();
    block.header.timestamp = input.refund_at_ms - 1;
    early.replace_block(block);
    assert_eq!(
        classify(early, XmrNativeEffectV3::Refund)
            .await
            .unwrap_err(),
        ObservationError::InvalidObservation
    );

    // The escrow claimed by then: the refund is absent.
    let claimed = Arc::new(FakeIndexer::new(FINALIZED_TIP));
    claimed.set_escrow(
        2,
        escrow().account(),
        PROGRAM,
        Some(&state(EscrowStatus::Claimed)),
        0,
    );
    let result = classify(claimed, XmrNativeEffectV3::Refund).await.unwrap();
    assert!(matches!(
        result.outcome,
        FinalizedNativeXmrScanOutcomeV3::Absent { .. }
    ));
}

fn indexer_after_punish(refund: &PublicTransaction) -> Arc<FakeIndexer> {
    // The fake's blocks are far after the terms' punish time.
    indexer(refund, true, EscrowStatus::Refunded, 0)
}

#[tokio::test]
async fn finality_and_genesis_are_checked_before_anything_is_classified() {
    let funding = funding();
    let short = Arc::new(FakeIndexer::new(EFFECT_BLOCK));
    let result = classify(short, XmrNativeEffectV3::Fund).await.unwrap();
    assert_eq!(
        result.outcome,
        FinalizedNativeXmrScanOutcomeV3::unavailable(
            FinalizedNativeXmrUnavailableReasonV3::FinalityUnavailable
        )
    );

    let other_chain = indexer(&funding, true, EscrowStatus::Funded, 5_000);
    let mut genesis = empty_block(1);
    genesis.header.hash = HashType([0x55; 32]);
    other_chain.replace_block(genesis);
    assert_eq!(
        classify(other_chain, XmrNativeEffectV3::Fund)
            .await
            .unwrap_err(),
        ObservationError::InvalidObservation
    );
}
