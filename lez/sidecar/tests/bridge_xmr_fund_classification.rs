//! The native-XMR (v3) effects classified in finalized history through the
//! authenticated bridge server on LEZ v0.4.1, and the escrow read at the
//! sequencer tip.

#![cfg(any(target_os = "linux", target_os = "macos"))]

mod support;

use std::{path::Path, sync::Arc};

use lee::{AccountId, PublicTransaction};
use lez_bridge_client::BridgeClientError;
use lez_bridge_protocol::{
    AggregateBip340Signature, ClassifyFinalizedNativeXmrEffectV3Request,
    ClassifyFinalizedNativeXmrEffectV3Result, CompleteNativeXmrClaimV3Request,
    CompleteNativeXmrRefundV3Request, DiscoveryWindow, ErrorCode, FinalizedNativeXmrScanOutcomeV3,
    FinalizedNativeXmrTransactionTargetV3, FinalizedNativeXmrUnavailableReasonV3, Hex32,
    ObserveNativeXmrEscrowTipV3Request, Participant, PrepareNativeXmrClaimAuthorizationV3Request,
    PrepareNativeXmrClaimV3Request, PrepareNativeXmrEscrowV3Request,
    PrepareNativeXmrPunishV3Request, PrepareNativeXmrRefundV3Request, PreparedTransaction,
    XmrClaimPartialV3, XmrNativeEffectV3, XmrNativeEscrowMetadataFactsV3, XmrNativeEscrowStateV3,
    XmrNativeEscrowTermsV3, XmrNativeEscrowTermsV3Input,
};
use lez_escrow::{
    ClaimAuthority, ESCROW_STATE_VERSION, EscrowState, EscrowStatus, WITNESSED_FEE_BUDGET,
};
use lez_sidecar::{
    NativeEscrowPlanner, decode_official_public_transaction, prepared_from_transaction,
    transactions::{EscrowAddress, message_hash},
};
use support::{
    NOT_FOUND, PROGRAM, XMR_CLAIM_PARTIAL, XMR_SWAP, account_of, aggregate_key, bip340,
    bridge::{self, Parts},
    context,
    fake_indexer::FakeIndexer,
    fake_sequencer::FakeSequencer,
    private_directory, signed, xmr_terms,
};

const TAKER: u8 = 21;
const MAKER: u8 = 22;
const CLAIM: u8 = 23;
const REFUND: u8 = 24;
/// The block every effect is included in, and the window's last block.
const EFFECT_BLOCK: u64 = 10;
const FINALIZED_END: u64 = 11;
/// The nonce the terms commit the punishment at.
const COMMITTED_PUNISH_NONCE: u128 = 41;

fn terms() -> XmrNativeEscrowTermsV3 {
    xmr_terms(
        TAKER,
        MAKER,
        aggregate_key(CLAIM).0,
        aggregate_key(REFUND).0,
        COMMITTED_PUNISH_NONCE,
    )
}

fn escrow() -> EscrowAddress {
    EscrowAddress::new(PROGRAM, XMR_SWAP)
}

fn window() -> DiscoveryWindow {
    DiscoveryWindow::new(EFFECT_BLOCK, 2).unwrap()
}

/// The escrow state the terms leave in `status`.
fn state(status: EscrowStatus) -> EscrowState {
    let input = terms().to_input();
    let account = |value: Hex32| AccountId::new(*value.as_bytes());
    EscrowState {
        version: ESCROW_STATE_VERSION,
        swap_id: XMR_SWAP,
        terms_hash: *input.activation_commitment.as_bytes(),
        claim_authority: ClaimAuthority::XmrDualAdaptor {
            claim_aggregate_x_only_public_key: *input.claim_aggregate_x_only_public_key.as_bytes(),
            claim_aggregate_account_id: account(input.claim_authority_account_id),
            refund_aggregate_x_only_public_key: *input
                .refund_aggregate_x_only_public_key
                .as_bytes(),
            refund_aggregate_account_id: account(input.refund_authority_account_id),
            maker_dleq_transcript_commitment: *input.maker_dleq_transcript_commitment.as_bytes(),
            taker_dleq_transcript_commitment: *input.taker_dleq_transcript_commitment.as_bytes(),
            claim_partial_context_binding: *input.claim_partial_context_binding.as_bytes(),
            claim_partial_commitment: *input.claim_partial_commitment.as_bytes(),
            punish_at: input.punish_at_ms,
            claim_fee_budget: WITNESSED_FEE_BUDGET,
            refund_fee_budget: WITNESSED_FEE_BUDGET,
        },
        depositor: account(input.depositor_account_id),
        claimant: account(input.claimant_account_id),
        amount: input.amount,
        refund_at: input.refund_at_ms,
        status,
    }
}

fn transaction(prepared: &PreparedTransaction) -> PublicTransaction {
    decode_official_public_transaction(prepared.exact_bytes.as_slice()).unwrap()
}

/// The finalized chain: the escrow in `before` from block 2 on, `effect`
/// in block 10 (stamped `timestamp_ms`) with `success`, the escrow
/// `after` it holding `balance`.
fn indexer(
    effect: &PublicTransaction,
    success: bool,
    timestamp_ms: u64,
    before: Option<EscrowStatus>,
    after: Option<EscrowStatus>,
    balance: u128,
) -> Arc<FakeIndexer> {
    let indexer = FakeIndexer::new(FINALIZED_END);
    let account = escrow().account();
    if let Some(before) = before {
        indexer.set_escrow(2, account, PROGRAM, Some(&state(before)), 5_000);
    }
    let mut block = indexer.chain().blocks[&EFFECT_BLOCK].clone();
    block.header.timestamp = timestamp_ms;
    indexer.replace_block(block);
    indexer.include(EFFECT_BLOCK, effect, success);
    indexer.set_escrow(
        EFFECT_BLOCK,
        account,
        PROGRAM,
        after.map(state).as_ref(),
        balance,
    );
    Arc::new(indexer)
}

/// The planner of `role` (secret `byte`) over `sequencer`, with its durable
/// state in `directory`.
fn planner(
    role: Participant,
    byte: u8,
    sequencer: &FakeSequencer,
    directory: &Path,
) -> Arc<NativeEscrowPlanner> {
    bridge::parts(
        role,
        byte,
        sequencer,
        Arc::new(FakeIndexer::new(1)),
        directory,
    )
    .planner
}

/// What one classification asks.
struct Ask<'a> {
    role: Participant,
    byte: u8,
    directory: &'a Path,
    request_id: &'a str,
    terms: XmrNativeEscrowTermsV3,
    effect: XmrNativeEffectV3,
    target: FinalizedNativeXmrTransactionTargetV3,
}

/// Classifies through a freshly started authenticated server of the asking
/// role over `indexer`.
async fn classify(
    sequencer: &FakeSequencer,
    indexer: Arc<FakeIndexer>,
    ask: Ask<'_>,
) -> Result<ClassifyFinalizedNativeXmrEffectV3Result, BridgeClientError> {
    let Parts {
        descriptor,
        runtime,
        ..
    } = bridge::parts(ask.role, ask.byte, sequencer, indexer, ask.directory);
    let server = bridge::serve(Arc::new(runtime), ask.directory).await;
    let result = bridge::client(server.endpoint(), descriptor.clone())
        .classify_finalized_native_xmr_effect_v3(ClassifyFinalizedNativeXmrEffectV3Request::new(
            context(bridge::RUN, ask.request_id, ask.role),
            descriptor,
            ask.terms,
            ask.effect,
            ask.target,
            window(),
        ))
        .await;
    server.stop().await.unwrap();
    result
}

fn assert_remote_code<T: std::fmt::Debug>(
    result: Result<T, BridgeClientError>,
    expected: ErrorCode,
) {
    let Err(BridgeClientError::Remote(error)) = result else {
        panic!("expected remote {expected:?}, got {result:?}");
    };
    assert_eq!(error.code(), expected);
}

fn found(
    result: ClassifyFinalizedNativeXmrEffectV3Result,
) -> lez_bridge_protocol::FinalizedNativeXmrEffectFactsV3 {
    let FinalizedNativeXmrScanOutcomeV3::Found {
        finalized_clock,
        scanned_window,
        facts,
    } = result.outcome
    else {
        panic!("a found effect: {:?}", result.outcome)
    };
    assert_eq!(finalized_clock.height, FINALIZED_END);
    assert_eq!(scanned_window, window());
    *facts
}

/// The Taker's escrow pair, prepared by its durable planner at nonces 17
/// and 18, and recovered byte for byte after a restart.
async fn taker_pair(
    sequencer: &FakeSequencer,
    directory: &Path,
) -> lez_bridge_protocol::PrepareNativeXmrEscrowV3Result {
    bridge::set_signer(sequencer, TAKER, 17, 1_000_000_000);
    let request = PrepareNativeXmrEscrowV3Request::new(
        context(bridge::RUN, "xmr-escrow-prepare", Participant::Taker),
        support::runtime(Participant::Taker, account_of(TAKER), PROGRAM),
        terms(),
    );
    let prepared = planner(Participant::Taker, TAKER, sequencer, directory)
        .prepare_native_xmr_escrow_v3(&request)
        .await
        .unwrap();
    // Restarted on its state at another live nonce, the planner answers the
    // same bytes without planning them again.
    bridge::set_signer(sequencer, TAKER, 999, 1_000_000_000);
    assert_eq!(
        planner(Participant::Taker, TAKER, sequencer, directory)
            .prepare_native_xmr_escrow_v3(&request)
            .await
            .unwrap(),
        prepared
    );
    bridge::set_signer(sequencer, TAKER, 17, 1_000_000_000);
    prepared
}

#[tokio::test]
#[allow(
    clippy::too_many_lines,
    reason = "one actor-authenticated journey keeps durable Found and fail-closed classifications joined"
)]
async fn authenticated_exact_persisted_fund_requires_stable_finalized_history() {
    let sequencer = bridge::sequencer().await;
    let taker_state = private_directory();
    let maker_state = private_directory();
    let prepared = taker_pair(&sequencer, taker_state.path()).await;
    let input = terms().to_input();
    let taker = |request_id, effect, target| Ask {
        role: Participant::Taker,
        byte: TAKER,
        directory: taker_state.path(),
        request_id,
        terms: terms(),
        effect,
        target,
    };
    let exact_fund = || FinalizedNativeXmrTransactionTargetV3::exact(prepared.funding.clone());
    let exact_initialization =
        || FinalizedNativeXmrTransactionTargetV3::exact(prepared.initialization.clone());

    // The exact persisted funding, applied: found with its finalized facts.
    let funding = transaction(&prepared.funding);
    let funded = indexer(
        &funding,
        true,
        5_000,
        Some(EscrowStatus::Empty),
        Some(EscrowStatus::Funded),
        5_000,
    );
    let facts = found(
        classify(
            &sequencer,
            Arc::clone(&funded),
            taker("xmr-fund-classify", XmrNativeEffectV3::Fund, exact_fund()),
        )
        .await
        .unwrap(),
    );
    assert_eq!(
        facts.transaction.transaction_id,
        prepared.funding.transaction_id
    );
    assert_eq!(facts.transaction.exact_bytes, prepared.funding.exact_bytes);
    assert_eq!(
        facts.transaction.signer_account_ids.as_slice(),
        [input.depositor_account_id]
    );
    assert_eq!(facts.instruction.effect, XmrNativeEffectV3::Fund);
    assert_eq!(facts.instruction.swap_id, Hex32::from_bytes(XMR_SWAP));
    assert_eq!(
        facts.instruction.message_hash,
        Hex32::from_bytes(message_hash(funding.message()))
    );
    assert_eq!(facts.containing_block.block_id, EFFECT_BLOCK);
    assert_eq!(facts.aggregate_signature, None);
    assert_eq!(
        facts.metadata,
        XmrNativeEscrowMetadataFactsV3::from_terms(terms(), XmrNativeEscrowStateV3::Funded)
    );
    assert_eq!(facts.custody.balance.as_u128(), 5_000);

    // The exact persisted initialization: the escrow is Empty after it.
    let initialization = transaction(&prepared.initialization);
    let facts = found(
        classify(
            &sequencer,
            indexer(
                &initialization,
                true,
                5_000,
                None,
                Some(EscrowStatus::Empty),
                0,
            ),
            taker(
                "xmr-initialize-classify",
                XmrNativeEffectV3::Initialize,
                exact_initialization(),
            ),
        )
        .await
        .unwrap(),
    );
    assert_eq!(facts.instruction.effect, XmrNativeEffectV3::Initialize);
    assert_eq!(
        facts.instruction.ordered_account_ids.as_slice(),
        [
            input.metadata_account_id,
            input.custody_account_id,
            input.depositor_account_id,
            input.claimant_account_id,
            input.claim_authority_account_id,
            input.refund_authority_account_id,
        ]
    );
    assert_eq!(facts.metadata.state, XmrNativeEscrowStateV3::Empty);
    assert_eq!(facts.custody.balance.as_u128(), 0);

    // TM-0032: a stranger's credit after the initialization is observed as
    // it is; the escrow is still Empty, never taken for the funding.
    let facts = found(
        classify(
            &sequencer,
            indexer(
                &initialization,
                true,
                5_000,
                None,
                Some(EscrowStatus::Empty),
                input.amount,
            ),
            taker(
                "xmr-initialize-credited",
                XmrNativeEffectV3::Initialize,
                exact_initialization(),
            ),
        )
        .await
        .unwrap(),
    );
    assert_eq!(facts.metadata.state, XmrNativeEscrowStateV3::Empty);
    assert_eq!(facts.custody.balance.as_u128(), input.amount);

    // The funding included and reverted: terminal, never found. (Asked of
    // the runtime: the bridge client does not accept a Reverted outcome of
    // this method yet.)
    let reverted = bridge::parts(
        Participant::Taker,
        TAKER,
        &sequencer,
        indexer(
            &funding,
            false,
            5_000,
            Some(EscrowStatus::Empty),
            Some(EscrowStatus::Empty),
            0,
        ),
        taker_state.path(),
    )
    .runtime
    .classify_finalized_native_xmr_effect_v3(&ClassifyFinalizedNativeXmrEffectV3Request::new(
        context(bridge::RUN, "xmr-fund-reverted", Participant::Taker),
        support::runtime(Participant::Taker, account_of(TAKER), PROGRAM),
        terms(),
        XmrNativeEffectV3::Fund,
        exact_fund(),
        window(),
    ))
    .await
    .unwrap();
    assert!(matches!(
        reverted.outcome,
        FinalizedNativeXmrScanOutcomeV3::Reverted { transaction_id, position, .. }
            if transaction_id == prepared.funding.transaction_id
                && position.height == EFFECT_BLOCK
    ));

    // Not in the complete window: not proven absent, uncertain.
    let missing = Arc::new(FakeIndexer::new(FINALIZED_END));
    missing.set_escrow(
        2,
        escrow().account(),
        PROGRAM,
        Some(&state(EscrowStatus::Empty)),
        0,
    );
    let uncertain = classify(
        &sequencer,
        missing,
        taker("xmr-fund-uncertain", XmrNativeEffectV3::Fund, exact_fund()),
    )
    .await
    .unwrap();
    assert!(matches!(
        uncertain.outcome,
        FinalizedNativeXmrScanOutcomeV3::Uncertain { .. }
    ));

    // The window is not finalized yet.
    let short = classify(
        &sequencer,
        Arc::new(FakeIndexer::new(EFFECT_BLOCK)),
        taker("xmr-fund-short", XmrNativeEffectV3::Fund, exact_fund()),
    )
    .await
    .unwrap();
    assert_eq!(
        short.outcome,
        FinalizedNativeXmrScanOutcomeV3::unavailable(
            FinalizedNativeXmrUnavailableReasonV3::FinalityUnavailable
        )
    );

    // A funded state whose custody does not hold the amount is no funding.
    assert_remote_code(
        classify(
            &sequencer,
            indexer(
                &funding,
                true,
                5_000,
                Some(EscrowStatus::Empty),
                Some(EscrowStatus::Funded),
                input.amount - 1,
            ),
            taker(
                "xmr-fund-short-custody",
                XmrNativeEffectV3::Fund,
                exact_fund(),
            ),
        )
        .await,
        ErrorCode::InvalidTransaction,
    );

    // Bytes the planner does not own are refused before the indexer is read.
    let foreign = prepared_from_transaction(&signed(
        escrow().fund(
            account_of(TAKER),
            30,
            &[aggregate_key(CLAIM).0, aggregate_key(REFUND).0],
        ),
        TAKER,
    ))
    .unwrap();
    let untouched = Arc::new(FakeIndexer::new(FINALIZED_END));
    assert_remote_code(
        classify(
            &sequencer,
            Arc::clone(&untouched),
            taker(
                "xmr-fund-unowned",
                XmrNativeEffectV3::Fund,
                FinalizedNativeXmrTransactionTargetV3::exact(foreign),
            ),
        )
        .await,
        ErrorCode::InvalidTransaction,
    );
    assert_eq!(untouched.total_calls(), 0);

    // The Maker owns no funding: its exact target is refused, nothing read.
    let maker = |request_id, target| Ask {
        role: Participant::Maker,
        byte: MAKER,
        directory: maker_state.path(),
        request_id,
        terms: terms(),
        effect: XmrNativeEffectV3::Fund,
        target,
    };
    let maker_indexer = Arc::new(FakeIndexer::new(FINALIZED_END));
    assert_remote_code(
        classify(
            &sequencer,
            Arc::clone(&maker_indexer),
            maker("xmr-fund-maker-exact", exact_fund()),
        )
        .await,
        ErrorCode::InvalidTransaction,
    );
    assert_eq!(maker_indexer.total_calls(), 0);
    // The Maker discovers the Taker's funding by terms.
    let facts = found(
        classify(
            &sequencer,
            funded,
            maker(
                "xmr-fund-maker-discovery",
                FinalizedNativeXmrTransactionTargetV3::DiscoverByTerms {},
            ),
        )
        .await
        .unwrap(),
    );
    assert_eq!(facts.transaction.exact_bytes, prepared.funding.exact_bytes);

    // Classification never submits.
    assert_eq!(sequencer.calls("sendTransaction"), 0);
}

/// The Taker's authorization and refund and the Maker's claim and
/// punishment, prepared by their planners.
struct LaterEffects {
    authorization: PreparedTransaction,
    claim: PreparedTransaction,
    claim_signature: AggregateBip340Signature,
    refund: PreparedTransaction,
    refund_signature: AggregateBip340Signature,
    punish: PreparedTransaction,
}

async fn later_effects(taker: &NativeEscrowPlanner, maker: &NativeEscrowPlanner) -> LaterEffects {
    let taker_runtime = support::runtime(Participant::Taker, account_of(TAKER), PROGRAM);
    let maker_runtime = support::runtime(Participant::Maker, account_of(MAKER), PROGRAM);
    let authorization = taker
        .prepare_native_xmr_claim_authorization_v3(
            &PrepareNativeXmrClaimAuthorizationV3Request::new(
                context(bridge::RUN, "xmr-authorize-prepare", Participant::Taker),
                taker_runtime.clone(),
                terms(),
                XmrClaimPartialV3::new(XMR_CLAIM_PARTIAL).unwrap(),
            ),
        )
        .await
        .unwrap()
        .authorization;
    let (_, claim_key) = aggregate_key(CLAIM);
    let claim = maker
        .prepare_native_xmr_claim_v3(&PrepareNativeXmrClaimV3Request::new(
            context(bridge::RUN, "xmr-claim-prepare", Participant::Maker),
            maker_runtime.clone(),
            terms(),
        ))
        .await
        .unwrap()
        .claim;
    let claim_signature =
        AggregateBip340Signature::from_bytes(bip340(&claim_key, claim.message_hash.as_bytes()));
    let claim = maker
        .complete_native_xmr_claim_v3(
            &CompleteNativeXmrClaimV3Request::new(
                context(bridge::RUN, "xmr-claim-complete", Participant::Maker),
                maker_runtime.clone(),
                terms(),
                claim,
                claim_signature,
            )
            .unwrap(),
        )
        .await
        .unwrap()
        .claim;
    let (_, refund_key) = aggregate_key(REFUND);
    let refund = taker
        .prepare_native_xmr_refund_v3(&PrepareNativeXmrRefundV3Request::new(
            context(bridge::RUN, "xmr-refund-prepare", Participant::Taker),
            taker_runtime.clone(),
            terms(),
        ))
        .await
        .unwrap()
        .refund;
    let refund_signature =
        AggregateBip340Signature::from_bytes(bip340(&refund_key, refund.message_hash.as_bytes()));
    let refund = taker
        .complete_native_xmr_refund_v3(
            &CompleteNativeXmrRefundV3Request::new(
                context(bridge::RUN, "xmr-refund-complete", Participant::Taker),
                taker_runtime,
                terms(),
                refund,
                refund_signature,
            )
            .unwrap(),
        )
        .await
        .unwrap()
        .refund;
    let punish = maker
        .prepare_native_xmr_punish_v3(&PrepareNativeXmrPunishV3Request::new(
            context(bridge::RUN, "xmr-punish-prepare", Participant::Maker),
            maker_runtime,
            terms(),
        ))
        .await
        .unwrap()
        .punish;
    LaterEffects {
        authorization,
        claim,
        claim_signature,
        refund,
        refund_signature,
        punish,
    }
}

#[tokio::test]
#[allow(
    clippy::too_many_lines,
    reason = "both role sidecars classify every later effect in one journey"
)]
async fn tag_14_through_tag_17_are_classified_by_owner_and_counterparty() {
    let sequencer = bridge::sequencer().await;
    let taker_state = private_directory();
    let maker_state = private_directory();
    let _ = taker_pair(&sequencer, taker_state.path()).await;
    bridge::set_signer(&sequencer, MAKER, 7, 1_000_000_000);
    let input = terms().to_input();
    let effects = later_effects(
        &planner(Participant::Taker, TAKER, &sequencer, taker_state.path()),
        &planner(Participant::Maker, MAKER, &sequencer, maker_state.path()),
    )
    .await;

    for (effect, prepared, owner, timestamp, before, after, balance, signature) in [
        (
            XmrNativeEffectV3::AuthorizeClaim,
            &effects.authorization,
            Participant::Taker,
            5_000,
            EscrowStatus::Funded,
            EscrowStatus::XmrClaimAuthorized,
            input.amount,
            None,
        ),
        (
            XmrNativeEffectV3::Claim,
            &effects.claim,
            Participant::Maker,
            5_000,
            EscrowStatus::XmrClaimAuthorized,
            EscrowStatus::Claimed,
            0,
            Some(effects.claim_signature),
        ),
        (
            XmrNativeEffectV3::Refund,
            &effects.refund,
            Participant::Taker,
            input.refund_at_ms,
            EscrowStatus::Funded,
            EscrowStatus::Refunded,
            0,
            Some(effects.refund_signature),
        ),
        (
            XmrNativeEffectV3::Punish,
            &effects.punish,
            Participant::Maker,
            input.punish_at_ms,
            EscrowStatus::Funded,
            EscrowStatus::Claimed,
            0,
            None,
        ),
    ] {
        let included = transaction(prepared);
        let chain = || {
            indexer(
                &included,
                true,
                timestamp,
                Some(before),
                Some(after),
                balance,
            )
        };
        let (owner_byte, owner_state, other, other_byte, other_state) = match owner {
            Participant::Taker => (
                TAKER,
                taker_state.path(),
                Participant::Maker,
                MAKER,
                maker_state.path(),
            ),
            Participant::Maker => (
                MAKER,
                maker_state.path(),
                Participant::Taker,
                TAKER,
                taker_state.path(),
            ),
        };
        let owner_id = format!("xmr-{effect:?}-owner").to_lowercase();
        let owned = found(
            classify(
                &sequencer,
                chain(),
                Ask {
                    role: owner,
                    byte: owner_byte,
                    directory: owner_state,
                    request_id: &owner_id,
                    terms: terms(),
                    effect,
                    target: FinalizedNativeXmrTransactionTargetV3::exact(prepared.clone()),
                },
            )
            .await
            .unwrap_or_else(|error| panic!("{effect:?} by its owner: {error:?}")),
        );
        assert_eq!(owned.transaction.transaction_id, prepared.transaction_id);
        assert_eq!(owned.transaction.exact_bytes, prepared.exact_bytes);
        assert_eq!(owned.instruction.effect, effect);
        assert_eq!(owned.aggregate_signature, signature);
        let expected_state = match after {
            EscrowStatus::XmrClaimAuthorized => XmrNativeEscrowStateV3::ClaimAuthorized,
            EscrowStatus::Claimed => XmrNativeEscrowStateV3::Claimed,
            _ => XmrNativeEscrowStateV3::Refunded,
        };
        assert_eq!(
            owned.metadata,
            XmrNativeEscrowMetadataFactsV3::from_terms(terms(), expected_state)
        );
        match effect {
            XmrNativeEffectV3::AuthorizeClaim => assert_eq!(
                owned.instruction.published_claim_partial,
                Some(Hex32::from_bytes(XMR_CLAIM_PARTIAL))
            ),
            XmrNativeEffectV3::Claim => {
                assert_eq!(owned.instruction.message_hash, input.claim_message_hash);
            }
            XmrNativeEffectV3::Refund => {
                assert_eq!(owned.instruction.message_hash, input.refund_message_hash);
            }
            _ => {}
        }

        // The counterparty discovers it by terms where it may: the Maker
        // every effect of the Taker, the Taker the claim and the punishment.
        let other_id = format!("xmr-{effect:?}-counterparty").to_lowercase();
        let discovered = classify(
            &sequencer,
            chain(),
            Ask {
                role: other,
                byte: other_byte,
                directory: other_state,
                request_id: &other_id,
                terms: terms(),
                effect,
                target: FinalizedNativeXmrTransactionTargetV3::DiscoverByTerms {},
            },
        )
        .await;
        let facts = found(
            discovered.unwrap_or_else(|error| panic!("{effect:?} by its counterparty: {error:?}")),
        );
        assert_eq!(facts.transaction.exact_bytes, prepared.exact_bytes);
    }

    // The Taker owns no claim: its exact target is refused.
    assert_remote_code(
        classify(
            &sequencer,
            Arc::new(FakeIndexer::new(FINALIZED_END)),
            Ask {
                role: Participant::Taker,
                byte: TAKER,
                directory: taker_state.path(),
                request_id: "xmr-claim-taker-exact",
                terms: terms(),
                effect: XmrNativeEffectV3::Claim,
                target: FinalizedNativeXmrTransactionTargetV3::exact(effects.claim.clone()),
            },
        )
        .await,
        ErrorCode::InvalidTransaction,
    );
    // Nor does the Taker discover its own refund: it owns it.
    assert_remote_code(
        classify(
            &sequencer,
            Arc::new(FakeIndexer::new(FINALIZED_END)),
            Ask {
                role: Participant::Taker,
                byte: TAKER,
                directory: taker_state.path(),
                request_id: "xmr-refund-taker-discovery",
                terms: terms(),
                effect: XmrNativeEffectV3::Refund,
                target: FinalizedNativeXmrTransactionTargetV3::DiscoverByTerms {},
            },
        )
        .await,
        ErrorCode::InvalidTransaction,
    );
    assert_eq!(sequencer.calls("sendTransaction"), 0);
}

#[tokio::test]
#[allow(
    clippy::too_many_lines,
    reason = "one Maker sidecar keeps the live-nonce punishment and every drift case joined"
)]
async fn maker_classifies_its_own_tag_17_at_a_live_nonce_and_nothing_else() {
    let sequencer = bridge::sequencer().await;
    let maker_state = private_directory();
    // The terms commit the punishment at nonce 41; the shared Maker owner is
    // at nonce 7 by the punish time.
    bridge::set_signer(&sequencer, MAKER, 7, 1_000_000_000);
    let maker = planner(Participant::Maker, MAKER, &sequencer, maker_state.path());
    let input = terms().to_input();
    let punish_request = PrepareNativeXmrPunishV3Request::new(
        context(bridge::RUN, "tag17-live-nonce-prepare", Participant::Maker),
        support::runtime(Participant::Maker, account_of(MAKER), PROGRAM),
        terms(),
    );
    let punish = maker
        .prepare_native_xmr_punish_v3(&punish_request)
        .await
        .unwrap()
        .punish;
    let chain = |included: &PublicTransaction| {
        indexer(
            included,
            true,
            input.punish_at_ms,
            Some(EscrowStatus::Funded),
            Some(EscrowStatus::Claimed),
            0,
        )
    };
    let ask = |request_id, terms, target| Ask {
        role: Participant::Maker,
        byte: MAKER,
        directory: maker_state.path(),
        request_id,
        terms,
        effect: XmrNativeEffectV3::Punish,
        target,
    };

    for (id, target) in [
        (
            "tag17-live-nonce-discovery",
            FinalizedNativeXmrTransactionTargetV3::DiscoverByTerms {},
        ),
        (
            "tag17-live-nonce-exact",
            FinalizedNativeXmrTransactionTargetV3::exact(punish.clone()),
        ),
    ] {
        let facts = found(
            classify(
                &sequencer,
                chain(&transaction(&punish)),
                ask(id, terms(), target),
            )
            .await
            .unwrap(),
        );
        assert_eq!(facts.transaction.exact_bytes, punish.exact_bytes);
        assert_ne!(facts.instruction.message_hash, input.punish_message_hash);
        assert_eq!(facts.metadata.state, XmrNativeEscrowStateV3::Claimed);
    }

    // Re-planned after another transaction of the owner took nonce 7: the
    // re-plan is found by its terms, and owned as an exact target.
    bridge::set_signer(&sequencer, MAKER, 8, 1_000_000_000);
    let replanned = maker
        .supersede_native_xmr_punish_v3(&punish_request, punish.transaction_id, 8, NOT_FOUND)
        .await
        .unwrap()
        .punish;
    for (id, target) in [
        (
            "tag17-replanned-discovery",
            FinalizedNativeXmrTransactionTargetV3::DiscoverByTerms {},
        ),
        (
            "tag17-replanned-exact",
            FinalizedNativeXmrTransactionTargetV3::exact(replanned.clone()),
        ),
    ] {
        let facts = found(
            classify(
                &sequencer,
                chain(&transaction(&replanned)),
                ask(id, terms(), target),
            )
            .await
            .unwrap(),
        );
        assert_eq!(facts.transaction.exact_bytes, replanned.exact_bytes);
    }

    // Nothing else is the Maker's punishment.
    let maker_account = account_of(MAKER);
    let other_amount = XmrNativeEscrowTermsV3::new(XmrNativeEscrowTermsV3Input {
        amount: input.amount + 1,
        ..input
    })
    .unwrap();
    for (id, drifted_terms, included) in [
        (
            "tag17-drift-signer",
            terms(),
            signed(escrow().punish_xmr(account_of(TAKER), 7), TAKER),
        ),
        (
            "tag17-drift-swap-id",
            terms(),
            signed(
                EscrowAddress::new(PROGRAM, [52; 32]).punish_xmr(maker_account, 7),
                MAKER,
            ),
        ),
        (
            "tag17-drift-message",
            terms(),
            signed(escrow().refund(maker_account, maker_account, 7), MAKER),
        ),
        ("tag17-drift-amount", other_amount, transaction(&punish)),
    ] {
        let result = classify(
            &sequencer,
            chain(&included),
            ask(
                id,
                drifted_terms,
                FinalizedNativeXmrTransactionTargetV3::DiscoverByTerms {},
            ),
        )
        .await;
        assert!(
            !matches!(
                result,
                Ok(ClassifyFinalizedNativeXmrEffectV3Result {
                    outcome: FinalizedNativeXmrScanOutcomeV3::Found { .. },
                    ..
                })
            ),
            "{id} must not classify as the Maker's punishment: {result:?}"
        );
    }
}

/// Before its refund reveals its share the Taker reads the escrow at the
/// sequencer tip, beyond what is final: the state there is answered from the
/// escrow state the terms bind (none while it is not initialized), and a
/// state the terms do not bind is refused.
#[tokio::test]
async fn the_escrow_is_read_at_the_sequencer_tip() {
    let sequencer = bridge::sequencer().await;
    let state_directory = private_directory();
    let sidecar = bridge::start(
        Participant::Taker,
        TAKER,
        &sequencer,
        Arc::new(FakeIndexer::new(3)),
        state_directory.path(),
    )
    .await;
    let ask = |request_id: &str| {
        ObserveNativeXmrEscrowTipV3Request::new(
            context(bridge::RUN, request_id, Participant::Taker),
            sidecar.descriptor.clone(),
            terms(),
        )
    };
    let at = |escrow_state: &EscrowState| {
        lee::Account::funded(5_000)
            .with_actor_state(PROGRAM, borsh::to_vec(escrow_state).unwrap().into())
    };
    let head = sequencer.chain().head;

    let absent = sidecar
        .client()
        .observe_native_xmr_escrow_tip_v3(ask("xmr-tip-absent"))
        .await
        .unwrap();
    assert_eq!((absent.tip_height, absent.state), (head, None));
    assert_eq!(absent.terms, terms());
    // A credit alone (anyone can make one) is no escrow state.
    sequencer.set_account(escrow().account(), lee::Account::funded(9));
    let credited = sidecar
        .client()
        .observe_native_xmr_escrow_tip_v3(ask("xmr-tip-credited"))
        .await
        .unwrap();
    assert_eq!(credited.state, None);
    for (request_id, status, expected) in [
        (
            "xmr-tip-funded",
            EscrowStatus::Funded,
            XmrNativeEscrowStateV3::Funded,
        ),
        (
            "xmr-tip-authorized",
            EscrowStatus::XmrClaimAuthorized,
            XmrNativeEscrowStateV3::ClaimAuthorized,
        ),
        (
            "xmr-tip-claimed",
            EscrowStatus::Claimed,
            XmrNativeEscrowStateV3::Claimed,
        ),
        (
            "xmr-tip-refunded",
            EscrowStatus::Refunded,
            XmrNativeEscrowStateV3::Refunded,
        ),
    ] {
        sequencer.set_account(escrow().account(), at(&state(status)));
        let observed = sidecar
            .client()
            .observe_native_xmr_escrow_tip_v3(ask(request_id))
            .await
            .unwrap();
        assert_eq!(observed.state, Some(expected), "{request_id}");
    }

    let mut foreign = state(EscrowStatus::Funded);
    foreign.amount += 1;
    sequencer.set_account(escrow().account(), at(&foreign));
    assert_remote_code(
        sidecar
            .client()
            .observe_native_xmr_escrow_tip_v3(ask("xmr-tip-foreign"))
            .await,
        ErrorCode::InvalidTransaction,
    );
    sidecar.stop().await;
}
