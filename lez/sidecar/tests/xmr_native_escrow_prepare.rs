mod support;

use std::sync::Arc;

use lee::{Actor, Authority, PublicAccountEvidence};
use lez_bridge_protocol::{
    AggregateBip340Signature, ChainClock, CompleteNativeXmrRefundV3Request,
    CurrentProfileClockAccountSnapshot, Participant, PrepareCurrentProfileClockRequest,
    PrepareNativeXmrClaimAuthorizationV3Request, PrepareNativeXmrEscrowV3Request,
    PrepareNativeXmrPunishV3Request, PrepareNativeXmrRefundV3Request, RuntimeDescriptor,
    SubmitNativeXmrClaimAuthorizationV3Request, XmrClaimPartialV3, XmrNativeEscrowTermsV3,
};
use lez_escrow::{
    Message as EscrowMessage, WITNESSED_FEE_BUDGET, witnessed_account_id, witnessed_key_state,
};
use lez_sidecar::{
    NativeEscrowPlanner, NativePrepareError, decode_prepared_for_signer,
    transactions::{EscrowAddress, escrow_message_of, native_transfer},
};
use support::{
    ChainNonces, NOT_FOUND, PROGRAM, REVERTED, SUCCEEDED, XMR_CLAIM_PARTIAL, XMR_SWAP, account_of,
    aggregate_key, bip340, context, h, hex32, nonce_of, private_directory, runtime, secret,
    stored_key, xmr_terms,
};

const TAKER: u8 = 171;
const MAKER: u8 = 172;
const CLAIM: u8 = 173;
const REFUND: u8 = 174;
const RUN: &str = "xmr-native-escrow-run";

fn terms() -> XmrNativeEscrowTermsV3 {
    xmr_terms(
        TAKER,
        MAKER,
        aggregate_key(CLAIM).0,
        aggregate_key(REFUND).0,
        0,
    )
}

fn taker_runtime() -> RuntimeDescriptor {
    runtime(Participant::Taker, account_of(TAKER), PROGRAM)
}

fn maker_runtime() -> RuntimeDescriptor {
    runtime(Participant::Maker, account_of(MAKER), PROGRAM)
}

fn planner(
    role: Participant,
    byte: u8,
    nonces: &Arc<ChainNonces>,
    directory: &std::path::Path,
) -> NativeEscrowPlanner {
    NativeEscrowPlanner::new_durable(
        role,
        secret(byte),
        PROGRAM,
        runtime(role, account_of(byte), PROGRAM),
        Arc::clone(nonces),
        directory,
    )
    .unwrap()
}

fn escrow_request() -> PrepareNativeXmrEscrowV3Request {
    PrepareNativeXmrEscrowV3Request::new(
        context(RUN, "xmr-native-escrow-prepare", Participant::Taker),
        taker_runtime(),
        terms(),
    )
}

fn authorization_request(
    claim_partial: [u8; 32],
    request_id: &str,
) -> PrepareNativeXmrClaimAuthorizationV3Request {
    PrepareNativeXmrClaimAuthorizationV3Request::new(
        context(RUN, request_id, Participant::Taker),
        taker_runtime(),
        terms(),
        XmrClaimPartialV3::new(claim_partial).expect("claim partial"),
    )
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn xmr_native_pair_is_exact_durable_and_recovered_without_nonce_or_submission() {
    let taker = account_of(TAKER);
    let (claim_key, refund_key) = (aggregate_key(CLAIM).0, aggregate_key(REFUND).0);
    let directory = private_directory();
    let nonces = Arc::new(ChainNonces::new(17, &[TAKER]));
    let planner = planner(Participant::Taker, TAKER, &nonces, directory.path());
    let request = escrow_request();

    let prepared = planner
        .prepare_native_xmr_escrow_v3(&request)
        .await
        .unwrap();
    assert_eq!(nonces.calls(), 1);
    planner
        .validate_prepared_native_xmr_escrow_v3(&request, &prepared)
        .unwrap();
    let initialization =
        decode_prepared_for_signer(&prepared.initialization, taker, &support::zone()).unwrap();
    let funding = decode_prepared_for_signer(&prepared.funding, taker, &support::zone()).unwrap();
    assert_eq!(nonce_of(&initialization, taker), 17);
    assert_eq!(nonce_of(&funding, taker), 18);
    let input = terms().to_input();
    assert_eq!(
        escrow_message_of(&initialization, PROGRAM),
        Some(EscrowMessage::InitializeNativeXmr {
            swap_id: XMR_SWAP,
            terms_hash: *input.activation_commitment.as_bytes(),
            claim_aggregate_x_only_public_key: claim_key,
            refund_aggregate_x_only_public_key: refund_key,
            maker_dleq_transcript_commitment: [13; 32],
            taker_dleq_transcript_commitment: [14; 32],
            claim_partial_context_binding: [15; 32],
            claim_partial_commitment: *input.claim_partial_commitment.as_bytes(),
            depositor: taker,
            claimant: account_of(MAKER),
            amount: 5_000,
            refund_at: 10_000,
            punish_at: 20_000,
            // Both budgets are the program's constant, never a term.
            claim_fee_budget: WITNESSED_FEE_BUDGET,
            refund_fee_budget: WITNESSED_FEE_BUDGET,
        })
    );
    // Funding pays the amount to the escrow account and a budget to each
    // aggregate account: all three balances are declared, and the two
    // aggregate accounts are admitted by their keys, claim then refund.
    let address = EscrowAddress::new(PROGRAM, XMR_SWAP);
    let actors = &funding.message().public_context.actors;
    for credited in [
        address.account(),
        witnessed_account_id(&claim_key),
        witnessed_account_id(&refund_key),
    ] {
        assert_eq!(
            actors.get(&Actor::native_balance(credited)),
            Some(&Authority::None)
        );
    }
    assert_eq!(
        funding.message().admission_evidence,
        vec![
            address.evidence(),
            PublicAccountEvidence::Key(witnessed_key_state(&claim_key)),
            PublicAccountEvidence::Key(witnessed_key_state(&refund_key)),
        ]
    );

    // A fresh process answers the reserved bytes without a nonce read, and
    // refuses a different request.
    nonces.set(taker, 30);
    let restarted = self::planner(Participant::Taker, TAKER, &nonces, directory.path());
    assert_eq!(
        restarted
            .prepare_native_xmr_escrow_v3(&request)
            .await
            .unwrap(),
        prepared
    );
    assert_eq!(nonces.calls(), 1);
    assert!(restarted.xmr_escrow_submission(&prepared.funding).await);
    let mut other = request.clone();
    other.context = context(RUN, "xmr-native-escrow-prepare-2", Participant::Taker);
    assert_eq!(
        restarted
            .prepare_native_xmr_escrow_v3(&other)
            .await
            .unwrap_err(),
        NativePrepareError::ActivePrepare
    );

    // Terms naming two different accounts for the state and the custody, or
    // an account that is not the swap's escrow account, are refused: there
    // is one account per swap.
    for (metadata, custody) in [
        (hex32(address.account()), h(8)),
        (h(8), hex32(address.account())),
        (h(8), h(8)),
    ] {
        let mut drifted = terms().to_input();
        drifted.metadata_account_id = metadata;
        drifted.custody_account_id = custody;
        let Ok(drifted) = XmrNativeEscrowTermsV3::new(drifted) else {
            // The protocol already refuses the two unequal ones.
            continue;
        };
        let fresh = private_directory();
        assert_eq!(
            self::planner(Participant::Taker, TAKER, &nonces, fresh.path())
                .prepare_native_xmr_escrow_v3(&PrepareNativeXmrEscrowV3Request::new(
                    context(RUN, "xmr-native-escrow-prepare", Participant::Taker),
                    taker_runtime(),
                    drifted,
                ))
                .await
                .unwrap_err(),
            NativePrepareError::InvalidTransactionBytes
        );
    }
    // The Maker's sidecar prepares no escrow.
    let fresh = private_directory();
    assert_eq!(
        self::planner(Participant::Maker, MAKER, &nonces, fresh.path())
            .prepare_native_xmr_escrow_v3(&request)
            .await
            .unwrap_err(),
        NativePrepareError::WrongRole
    );
}

#[tokio::test]
async fn authorization_requires_durable_escrow_and_reserves_nothing_on_wrong_partial() {
    let taker = account_of(TAKER);
    let directory = private_directory();
    let nonces = Arc::new(ChainNonces::new(17, &[TAKER]));
    let planner = planner(Participant::Taker, TAKER, &nonces, directory.path());
    let request = authorization_request(XMR_CLAIM_PARTIAL, "xmr-authorize-prepare");

    // No escrow reservation: nothing to authorize.
    assert_eq!(
        planner
            .prepare_native_xmr_claim_authorization_v3(&request)
            .await
            .unwrap_err(),
        NativePrepareError::InvalidTransactionBytes
    );
    let escrow = planner
        .prepare_native_xmr_escrow_v3(&escrow_request())
        .await
        .unwrap();
    // A partial that does not open the committed value.
    assert_eq!(
        planner
            .prepare_native_xmr_claim_authorization_v3(&authorization_request(
                [78; 32],
                "xmr-authorize-prepare"
            ))
            .await
            .unwrap_err(),
        NativePrepareError::WrongXmrClaimPartial
    );

    // The funding is not included yet (the live nonce is still its own or
    // lower): the authorization follows the funding, and is checked against
    // the key the funding rotates to, not against a key read from the chain.
    let prepared = planner
        .prepare_native_xmr_claim_authorization_v3(&request)
        .await
        .unwrap();
    let authorization =
        decode_prepared_for_signer(&prepared.authorization, taker, &support::zone()).unwrap();
    assert_eq!(nonce_of(&authorization, taker), 19);
    assert_eq!(
        authorization.message(),
        &EscrowAddress::new(PROGRAM, XMR_SWAP).authorize_xmr_claim(XMR_CLAIM_PARTIAL, taker, 19)
    );
    let funding = decode_prepared_for_signer(&escrow.funding, taker, &support::zone()).unwrap();
    assert_eq!(
        Some(funding.witness_set().entries()[0].next),
        stored_key(TAKER, 19)
    );
    planner
        .validate_owned_xmr_claim_authorization_submission_v3(
            &SubmitNativeXmrClaimAuthorizationV3Request::new(
                context(RUN, "xmr-authorize-submit", Participant::Taker),
                taker_runtime(),
                terms(),
                prepared.authorization.clone(),
            ),
        )
        .await
        .unwrap();
    // Tag 14 is not admitted by the generic submission boundary.
    assert_eq!(
        planner
            .validate_owned_submission(&prepared.authorization)
            .await
            .unwrap_err(),
        NativePrepareError::InvalidTransactionBytes
    );
}

#[tokio::test]
async fn authorization_after_another_transaction_of_the_owner_carries_the_live_nonce() {
    let taker = account_of(TAKER);
    let directory = private_directory();
    let nonces = Arc::new(ChainNonces::new(17, &[TAKER]));
    let planner = planner(Participant::Taker, TAKER, &nonces, directory.path());
    let _ = planner
        .prepare_native_xmr_escrow_v3(&escrow_request())
        .await
        .unwrap();
    // Initialization (17), funding (18) and two transactions of the Taker's
    // other swaps were included since.
    nonces.set(taker, 21);
    let request = authorization_request(XMR_CLAIM_PARTIAL, "xmr-authorize-prepare");
    let prepared = planner
        .prepare_native_xmr_claim_authorization_v3(&request)
        .await
        .unwrap();
    let authorization =
        decode_prepared_for_signer(&prepared.authorization, taker, &support::zone()).unwrap();
    assert_eq!(nonce_of(&authorization, taker), 21);

    // The reservation is answered again after a restart, at the same nonce.
    nonces.set(taker, 25);
    let restarted = self::planner(Participant::Taker, TAKER, &nonces, directory.path());
    assert_eq!(
        restarted
            .prepare_native_xmr_claim_authorization_v3(&request)
            .await
            .unwrap(),
        prepared
    );
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn refund_is_aggregate_signed_and_punishment_is_replanned_by_inclusion() {
    let maker = account_of(MAKER);
    let (refund_key, refund_secret) = aggregate_key(REFUND);
    let refund_authority = witnessed_account_id(&refund_key);

    // The Taker's tag-16 refund: the refund aggregate account alone, nonce 0.
    let taker_directory = private_directory();
    let taker_nonces = Arc::new(ChainNonces::new(0, &[TAKER]));
    let taker_planner = planner(
        Participant::Taker,
        TAKER,
        &taker_nonces,
        taker_directory.path(),
    );
    let refund_request = PrepareNativeXmrRefundV3Request::new(
        context(RUN, "xmr-refund-prepare", Participant::Taker),
        taker_runtime(),
        terms(),
    );
    let refund = taker_planner
        .prepare_native_xmr_refund_v3(&refund_request)
        .await
        .unwrap();
    assert_eq!(
        refund.refund.message_hash,
        terms().to_input().refund_message_hash
    );
    let completion = CompleteNativeXmrRefundV3Request::new(
        context(RUN, "xmr-refund-complete", Participant::Taker),
        taker_runtime(),
        terms(),
        refund.refund.clone(),
        AggregateBip340Signature::from_bytes(bip340(
            &refund_secret,
            refund.refund.message_hash.as_bytes(),
        )),
    )
    .unwrap();
    let completed = taker_planner
        .complete_native_xmr_refund_v3(&completion)
        .await
        .unwrap();
    let transaction =
        decode_prepared_for_signer(&completed.refund, refund_authority, &support::zone()).unwrap();
    assert_eq!(nonce_of(&transaction, refund_authority), 0);
    assert_eq!(
        escrow_message_of(&transaction, PROGRAM),
        Some(EscrowMessage::RefundNativeXmr { swap_id: XMR_SWAP })
    );
    assert!(
        taker_planner
            .xmr_recovery_submission(&completed.refund)
            .await
    );
    // A spent refund aggregate account prepares nothing.
    let spent = Arc::new(ChainNonces::new(0, &[]));
    spent.set(refund_authority, 1);
    let fresh = private_directory();
    assert_eq!(
        planner(Participant::Taker, TAKER, &spent, fresh.path())
            .prepare_native_xmr_refund_v3(&refund_request)
            .await
            .unwrap_err(),
        NativePrepareError::AggregateNonceSpent
    );

    // The Maker's tag-17 punishment: role-signed at the Maker's live nonce.
    let maker_directory = private_directory();
    let maker_nonces = Arc::new(ChainNonces::new(6, &[MAKER]));
    let maker_planner = planner(
        Participant::Maker,
        MAKER,
        &maker_nonces,
        maker_directory.path(),
    );
    let punish_request = PrepareNativeXmrPunishV3Request::new(
        context(RUN, "xmr-punish-prepare", Participant::Maker),
        maker_runtime(),
        terms(),
    );
    let punish = maker_planner
        .prepare_native_xmr_punish_v3(&punish_request)
        .await
        .unwrap();
    let id = punish.punish.transaction_id;
    assert_eq!(
        decode_prepared_for_signer(&punish.punish, maker, &support::zone())
            .unwrap()
            .message(),
        &EscrowAddress::new(PROGRAM, XMR_SWAP).punish_xmr(maker, 6)
    );
    assert!(
        !maker_planner
            .native_xmr_punish_nonce_passed(&punish.punish, 6)
            .unwrap()
    );
    assert!(
        maker_planner
            .native_xmr_punish_nonce_passed(&punish.punish, 7)
            .unwrap()
    );
    // The nonce passed because the punishment itself was included and
    // applied: it is not planned again.
    assert_eq!(
        maker_planner
            .supersede_native_xmr_punish_v3(&punish_request, id, 7, SUCCEEDED)
            .await
            .unwrap_err(),
        NativePrepareError::SupersededAlreadySucceeded
    );
    assert_eq!(
        maker_planner
            .supersede_native_xmr_punish_v3(&punish_request, id, 6, NOT_FOUND)
            .await
            .unwrap_err(),
        NativePrepareError::SupersededNonceStillLive
    );
    // Reverted (included before the punish time): planned again at the
    // live nonce.
    maker_nonces.set(maker, 7);
    let second = maker_planner
        .supersede_native_xmr_punish_v3(&punish_request, id, 7, REVERTED)
        .await
        .unwrap();
    assert_eq!(
        nonce_of(
            &decode_prepared_for_signer(&second.punish, maker, &support::zone()).unwrap(),
            maker
        ),
        7
    );
    // Not found past its nonce: another transaction of the owner took it.
    maker_nonces.set(maker, 9);
    let third = maker_planner
        .supersede_native_xmr_punish_v3(&punish_request, second.punish.transaction_id, 9, NOT_FOUND)
        .await
        .unwrap();
    assert!(maker_planner.xmr_recovery_submission(&third.punish).await);
    assert!(!maker_planner.xmr_recovery_submission(&second.punish).await);
    // A live nonce the chain does not confirm gives no stored key: nothing
    // is signed.
    assert_eq!(
        maker_planner
            .supersede_native_xmr_punish_v3(
                &punish_request,
                third.punish.transaction_id,
                12,
                NOT_FOUND
            )
            .await
            .unwrap_err(),
        NativePrepareError::SigningKeyUnavailable
    );
    // The lineage is restored at startup, current punishment last.
    let restarted = planner(
        Participant::Maker,
        MAKER,
        &maker_nonces,
        maker_directory.path(),
    );
    restarted
        .restore_native_xmr_punish_v3(&punish_request, &punish)
        .await
        .unwrap();
    assert!(restarted.xmr_recovery_submission(&third.punish).await);
}

#[test]
fn current_profile_clock_reservation_is_create_once_under_concurrency() {
    let taker = account_of(TAKER);
    let directory = private_directory();
    let nonces = Arc::new(ChainNonces::new(17, &[TAKER]));
    let planner = Arc::new(planner(
        Participant::Taker,
        TAKER,
        &nonces,
        directory.path(),
    ));
    let input = terms().to_input();
    let request = PrepareCurrentProfileClockRequest::new(
        context(RUN, "xmr-current-clock-prepare", Participant::Taker),
        taker_runtime(),
        terms(),
        input.claimant_account_id,
        input.punish_at_ms,
    );
    let clock = ChainClock::new(h(30), 5, 1_000);
    let sender =
        CurrentProfileClockAccountSnapshot::new(input.depositor_account_id, 100, 17, h(0), h(31));
    let recipient =
        CurrentProfileClockAccountSnapshot::new(input.claimant_account_id, 25, 3, h(0), h(32));
    let prepare = |planner: &NativeEscrowPlanner, request: &PrepareCurrentProfileClockRequest| {
        planner.prepare_current_profile_clock(
            request,
            sender.nonce,
            stored_key(TAKER, sender.nonce),
            clock,
            sender,
            recipient,
            h(33),
            h(33),
        )
    };
    let results: Vec<_> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..8)
            .map(|_| scope.spawn(|| prepare(&planner, &request).unwrap()))
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect()
    });
    assert!(results.windows(2).all(|pair| pair[0] == pair[1]));
    let transaction =
        decode_prepared_for_signer(&results[0].transaction, taker, &support::zone()).unwrap();
    // One unit from the Taker to the claimant, a plain native transfer.
    assert_eq!(
        transaction.message(),
        &native_transfer(taker, account_of(MAKER), 1, 17, None)
    );
    planner
        .validate_durable_current_profile_clock(&results[0])
        .unwrap();
    // Without the sender's stored key nothing is signed at nonce 17.
    let fresh = private_directory();
    assert_eq!(
        self::planner(Participant::Taker, TAKER, &nonces, fresh.path())
            .prepare_current_profile_clock(
                &request,
                17,
                None,
                clock,
                sender,
                recipient,
                h(33),
                h(33)
            )
            .unwrap_err(),
        NativePrepareError::SigningKeyUnavailable
    );
    // A second, different clock request for the swap is refused.
    let mut distinct = request.clone();
    distinct.context = context(RUN, "xmr-current-clock-prepare-2", Participant::Taker);
    assert_eq!(
        prepare(&planner, &distinct).unwrap_err(),
        NativePrepareError::ActivePrepare
    );
}
