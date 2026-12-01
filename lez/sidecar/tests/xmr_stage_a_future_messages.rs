mod support;

use std::{collections::BTreeMap, sync::Arc};

use lee::{AccountId, FeeDeclaration, public_transaction::Message};
use lee_core::account::Nonce;
use lez_bridge_protocol::{
    AggregateBip340Signature, CompleteNativeXmrClaimV3Request, Hex32, Participant,
    PrepareNativeXmrClaimV3Request,
};
use lez_escrow::{
    ESCROW_GAS_LIMIT, Message as EscrowMessage, WITNESSED_FEE_BUDGET, max_fee_for,
    witnessed_account_id, witnessed_key_state,
};
use lez_sidecar::{
    M4StageAFinalizedNonces, M4StageAFutureMessageInput, M4StageAFutureMessagePlanError,
    NativeEscrowPlanner, NativePrepareError, decode_prepared_for_signer,
    plan_m4_stage_a_future_messages,
    transactions::{EscrowAddress, escrow_message_of},
};
use sha2::{Digest as _, Sha256};
use support::{
    ChainNonces, PROGRAM, XMR_SWAP, account_of, aggregate_key, bip340, context, private_directory,
    runtime, secret, xmr_terms,
};

const MAKER: u8 = 11;
const TAKER: u8 = 12;

fn input(nonces: M4StageAFinalizedNonces) -> M4StageAFutureMessageInput {
    M4StageAFutureMessageInput::new(
        support::zone(),
        PROGRAM,
        XMR_SWAP,
        account_of(MAKER),
        account_of(TAKER),
        aggregate_key(13).0,
        aggregate_key(14).0,
        nonces,
    )
}

fn sha256(parts: &[&[u8]]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update(part);
    }
    hasher.finalize().into()
}

/// The 32-byte domain `text` padded with zero bytes.
fn domain(text: &[u8]) -> [u8; 32] {
    let mut domain = [0_u8; 32];
    domain[..text.len()].copy_from_slice(text);
    domain
}

#[test]
#[allow(clippy::too_many_lines)]
fn exact_future_messages_bind_signers_planned_nonces_and_committed_values() {
    let (maker, taker) = (account_of(MAKER), account_of(TAKER));
    let (claim_key, refund_key) = (aggregate_key(13).0, aggregate_key(14).0);
    let plan = plan_m4_stage_a_future_messages(input(M4StageAFinalizedNonces::new(5, 1, 0, 0)))
        .expect("exact Stage-A future-message plan");
    let claim_authority = witnessed_account_id(&claim_key);
    let refund_authority = witnessed_account_id(&refund_key);
    assert_eq!(plan.claim_authority(), claim_authority);
    assert_eq!(plan.refund_authority(), refund_authority);
    assert_eq!(plan.nonces().maker_owner_finalized(), 5);
    assert_eq!(plan.nonces().taker_owner_finalized(), 1);
    assert_eq!(plan.nonces().initialize(), 1);
    assert_eq!(plan.nonces().fund(), 2);
    assert_eq!(plan.nonces().authorize(), 3);
    // An aggregate account signs once, at nonce 0.
    assert_eq!(plan.nonces().claim(), 0);
    assert_eq!(plan.nonces().refund(), 0);
    assert_eq!(plan.nonces().punish(), 5);

    let address = EscrowAddress::new(PROGRAM, XMR_SWAP);
    for (message, signer, nonce, max_fee) in [
        (
            plan.claim_message(),
            claim_authority,
            0,
            WITNESSED_FEE_BUDGET,
        ),
        (
            plan.refund_message(),
            refund_authority,
            0,
            WITNESSED_FEE_BUDGET,
        ),
        (
            plan.punish_message(),
            maker,
            5,
            max_fee_for(ESCROW_GAS_LIMIT),
        ),
    ] {
        // One signer, who is the fee payer.
        assert_eq!(message.nonces, BTreeMap::from([(signer, Nonce(nonce))]));
        assert_eq!(
            message.fee,
            Some(FeeDeclaration::new(signer, ESCROW_GAS_LIMIT, 0, max_fee))
        );
        assert_eq!(message.execution.root.to, address.actor());
    }
    let escrow_message = |message: &Message| {
        escrow_message_of(
            &lee::PublicTransaction::new(
                message.clone(),
                lee::public_transaction::WitnessSet::from_raw_parts(Vec::new()),
            ),
            PROGRAM,
        )
    };
    assert_eq!(
        escrow_message(plan.claim_message()),
        Some(EscrowMessage::ClaimNativeXmr { swap_id: XMR_SWAP })
    );
    assert_eq!(
        escrow_message(plan.refund_message()),
        Some(EscrowMessage::RefundNativeXmr { swap_id: XMR_SWAP })
    );
    assert_eq!(
        escrow_message(plan.punish_message()),
        Some(EscrowMessage::PunishNativeXmr { swap_id: XMR_SWAP })
    );
    assert_eq!(
        plan.claim_message(),
        &address.aggregate_ending(
            &EscrowMessage::ClaimNativeXmr { swap_id: XMR_SWAP },
            &claim_key,
            maker
        )
    );
    assert_eq!(
        plan.refund_message(),
        &address.aggregate_ending(
            &EscrowMessage::RefundNativeXmr { swap_id: XMR_SWAP },
            &refund_key,
            taker
        )
    );
    assert_eq!(plan.punish_message(), &address.punish_xmr(maker, 5));

    // Known answers, from the domains of LEZ v0.4.1 and from lee itself.
    let prefix = domain(b"/LEE/v0.3/Message/Public/");
    let keyed_prefix = domain(b"/LEE/v0.4/KeyedMessage/Public/");
    let zone = support::zone();
    let key_domain = b"/LEE/v0.3/KeyCommitment/Schnorr/";
    for (message, key, committed) in [
        (plan.claim_message(), claim_key, plan.claim_hash()),
        (plan.refund_message(), refund_key, plan.refund_hash()),
    ] {
        // SHA256(KEYED_PREFIX || zone || SHA256(PREFIX || bytes) || 0x00 ||
        // SHA256(KEY_DOMAIN || x_only)).
        let plain_hash = sha256(&[&prefix, &message.to_bytes()]);
        let expected = sha256(&[
            &keyed_prefix,
            &zone,
            &plain_hash,
            &[0],
            &sha256(&[key_domain, &key]),
        ]);
        assert_eq!(committed, expected);
        // lee computes the same value for the key the account rotates to.
        assert_eq!(
            committed,
            message.message_with_keys(&zone, &[witnessed_key_state(&key)])
        );
        // So does the XMR swap SDK, from the bytes and the zone of the
        // agreement's channel id and genesis block hash.
        assert_eq!(
            committed,
            lez_xmr_swap_sdk::lez_aggregate_signed_digest(&message.to_bytes(), &zone, &key)
        );
        assert_eq!(zone, lez_xmr_swap_sdk::lez_genesis_zone(&[2; 32], &[3; 32]));
    }
    // The punishment commits the plain hash of its planned bytes.
    assert_eq!(
        plan.punish_hash(),
        sha256(&[&prefix, &plan.punish_message().to_bytes()])
    );
    assert_ne!(plan.claim_hash(), plan.refund_hash());
    assert_ne!(plan.claim_hash(), plan.punish_hash());
    assert_ne!(plan.refund_hash(), plan.punish_hash());

    let round_trip: Message = borsh::from_slice(&plan.claim_message().to_bytes()).unwrap();
    assert_eq!(&round_trip, plan.claim_message());
    // The claim and the refund do not depend on any owner's nonce.
    let later =
        plan_m4_stage_a_future_messages(input(M4StageAFinalizedNonces::new(9, 7, 0, 0))).unwrap();
    assert_eq!(later.claim_hash(), plan.claim_hash());
    assert_eq!(later.refund_hash(), plan.refund_hash());
    assert_ne!(later.punish_hash(), plan.punish_hash());
}

#[tokio::test]
async fn tag15_prepare_and_complete_accept_the_planned_claim_value_and_message() {
    let (claim_key, claim_secret) = aggregate_key(13);
    let refund_key = aggregate_key(14).0;
    let plan =
        plan_m4_stage_a_future_messages(input(M4StageAFinalizedNonces::new(5, 1, 0, 0))).unwrap();
    let terms = xmr_terms(TAKER, MAKER, claim_key, refund_key, 5);
    assert_eq!(
        terms.to_input().claim_message_hash,
        Hex32::from_bytes(plan.claim_hash())
    );
    let directory = private_directory();
    let nonces = Arc::new(ChainNonces::new(0, &[]));
    let maker_runtime = runtime(Participant::Maker, account_of(MAKER), PROGRAM);
    let planner = NativeEscrowPlanner::new_durable(
        Participant::Maker,
        secret(MAKER),
        PROGRAM,
        maker_runtime.clone(),
        Arc::clone(&nonces),
        directory.path(),
    )
    .unwrap();
    let request = PrepareNativeXmrClaimV3Request::new(
        context("xmr-stage-a-run", "xmr-claim-prepare", Participant::Maker),
        maker_runtime.clone(),
        terms,
    );
    let prepared = planner.prepare_native_xmr_claim_v3(&request).await.unwrap();
    assert_eq!(
        prepared.claim.exact_message_bytes.as_slice(),
        plan.claim_message().to_bytes()
    );
    assert_eq!(
        prepared.claim.message_hash,
        Hex32::from_bytes(plan.claim_hash())
    );

    let completion = CompleteNativeXmrClaimV3Request::new(
        context("xmr-stage-a-run", "xmr-claim-complete", Participant::Maker),
        maker_runtime.clone(),
        terms,
        prepared.claim.clone(),
        AggregateBip340Signature::from_bytes(bip340(&claim_secret, &plan.claim_hash())),
    )
    .unwrap();
    let completed = planner
        .complete_native_xmr_claim_v3(&completion)
        .await
        .unwrap();
    let transaction =
        decode_prepared_for_signer(&completed.claim, plan.claim_authority(), &support::zone())
            .unwrap();
    assert_eq!(transaction.message(), plan.claim_message());
    planner
        .validate_owned_submission(&completed.claim)
        .await
        .unwrap();
    assert!(planner.xmr_claim_submission(&completed.claim).await);

    // Terms that commit another claim value than the one they define.
    let mut input = terms.to_input();
    input.claim_message_hash = Hex32::from_bytes([0x99; 32]);
    let mismatched = PrepareNativeXmrClaimV3Request::new(
        context("xmr-stage-a-run", "xmr-claim-prepare", Participant::Maker),
        maker_runtime,
        lez_bridge_protocol::XmrNativeEscrowTermsV3::new(input).unwrap(),
    );
    let fresh = private_directory();
    assert_eq!(
        NativeEscrowPlanner::new_durable(
            Participant::Maker,
            secret(MAKER),
            PROGRAM,
            runtime(Participant::Maker, account_of(MAKER), PROGRAM),
            Arc::clone(&nonces),
            fresh.path(),
        )
        .unwrap()
        .prepare_native_xmr_claim_v3(&mismatched)
        .await
        .unwrap_err(),
        NativePrepareError::CommittedMessageMismatch
    );
    // A claim aggregate account whose nonce 0 is spent prepares nothing.
    let spent = Arc::new(ChainNonces::new(0, &[]));
    spent.set(plan.claim_authority(), 1);
    let fresh = private_directory();
    assert_eq!(
        NativeEscrowPlanner::new_durable(
            Participant::Maker,
            secret(MAKER),
            PROGRAM,
            runtime(Participant::Maker, account_of(MAKER), PROGRAM),
            spent,
            fresh.path(),
        )
        .unwrap()
        .prepare_native_xmr_claim_v3(&request)
        .await
        .unwrap_err(),
        NativePrepareError::AggregateNonceSpent
    );
}

#[test]
fn aliases_invalid_keys_spent_aggregates_and_taker_predecessor_overflow_fail_closed() {
    let nonces = M4StageAFinalizedNonces::new(1, 1, 0, 0);
    let (maker, taker) = (account_of(MAKER), account_of(TAKER));
    let (claim_key, refund_key) = (aggregate_key(13).0, aggregate_key(14).0);
    let build = |program, swap, maker, taker, claim, refund| {
        plan_m4_stage_a_future_messages(M4StageAFutureMessageInput::new(
            support::zone(),
            program,
            swap,
            maker,
            taker,
            claim,
            refund,
            nonces,
        ))
        .unwrap_err()
    };
    let zero = AccountId::new([0; 32]);
    for error in [
        build(zero, XMR_SWAP, maker, taker, claim_key, refund_key),
        build(PROGRAM, [0; 32], maker, taker, claim_key, refund_key),
        build(PROGRAM, XMR_SWAP, zero, taker, claim_key, refund_key),
        build(PROGRAM, XMR_SWAP, maker, maker, claim_key, refund_key),
        // One aggregate key for both endings.
        build(PROGRAM, XMR_SWAP, maker, taker, claim_key, claim_key),
        // Not a point on the curve.
        build(PROGRAM, XMR_SWAP, maker, taker, [0xFF; 32], refund_key),
        // An owner that is itself an aggregate account.
        build(
            PROGRAM,
            XMR_SWAP,
            witnessed_account_id(&claim_key),
            taker,
            claim_key,
            refund_key,
        ),
    ] {
        assert_eq!(error, M4StageAFutureMessagePlanError::InvalidIdentity);
    }
    // No zone: the committed values would bind to no chain.
    assert_eq!(
        plan_m4_stage_a_future_messages(M4StageAFutureMessageInput::new(
            [0; 32], PROGRAM, XMR_SWAP, maker, taker, claim_key, refund_key, nonces,
        ))
        .unwrap_err(),
        M4StageAFutureMessagePlanError::InvalidIdentity
    );
    for spent in [
        M4StageAFinalizedNonces::new(1, 1, 1, 0),
        M4StageAFinalizedNonces::new(1, 1, 0, 1),
    ] {
        assert_eq!(
            plan_m4_stage_a_future_messages(input(spent)).unwrap_err(),
            M4StageAFutureMessagePlanError::AggregateNonceSpent
        );
    }
    for taker_nonce in [u128::MAX, u128::MAX - 1] {
        assert_eq!(
            plan_m4_stage_a_future_messages(input(M4StageAFinalizedNonces::new(
                1,
                taker_nonce,
                0,
                0
            )))
            .unwrap_err(),
            M4StageAFutureMessagePlanError::NonceOverflow
        );
    }
}
