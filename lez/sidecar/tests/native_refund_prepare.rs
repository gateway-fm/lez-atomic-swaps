mod support;

use std::sync::Arc;

use lee::{Actor, Authority, FeeDeclaration};
use lez_bridge_protocol::{
    NativeEscrowTerms, NativeEscrowTermsInput, Participant, PrepareNativeRefundRequest,
    PrepareNativeRefundResult, TransactionId,
};
use lez_escrow::{ESCROW_GAS_LIMIT, Message as EscrowMessage, max_fee_for};
use lez_sidecar::{
    NativeEscrowPlanner, NativePrepareError, decode_prepared_for_signer,
    transactions::{EscrowAddress, escrow_message_of},
};
use support::{
    ChainNonces, NOT_FOUND, PROGRAM, REVERTED, SUCCEEDED, account_of, aggregate_key, context, h,
    hex32, nonce_of, private_directory, runtime, secret, signed, witnessed_terms,
};

const DEPOSITOR: u8 = 131;
const CLAIMANT: u8 = 132;
const SWAP: [u8; 32] = [4; 32];

fn refund_request(request_id: &str) -> PrepareNativeRefundRequest {
    let (x_only, _) = aggregate_key(133);
    PrepareNativeRefundRequest::new_witnessed(
        context("native-refund-run-0001", request_id, Participant::Maker),
        runtime(Participant::Maker, account_of(DEPOSITOR), PROGRAM),
        witnessed_terms(Participant::Maker, DEPOSITOR, CLAIMANT, x_only),
    )
}

fn planner(nonces: &Arc<ChainNonces>) -> NativeEscrowPlanner {
    NativeEscrowPlanner::new(
        Participant::Maker,
        secret(DEPOSITOR),
        PROGRAM,
        runtime(Participant::Maker, account_of(DEPOSITOR), PROGRAM),
        Arc::clone(nonces),
    )
    .unwrap()
}

fn durable_planner(nonces: &Arc<ChainNonces>, directory: &std::path::Path) -> NativeEscrowPlanner {
    NativeEscrowPlanner::new_durable(
        Participant::Maker,
        secret(DEPOSITOR),
        PROGRAM,
        runtime(Participant::Maker, account_of(DEPOSITOR), PROGRAM),
        Arc::clone(nonces),
        directory,
    )
    .unwrap()
}

#[tokio::test]
async fn prepares_exact_witnessed_refund_signed_and_paid_by_the_depositor() {
    let depositor = account_of(DEPOSITOR);
    let nonces = Arc::new(ChainNonces::new(151, &[DEPOSITOR]));
    let planner = planner(&nonces);
    let request = refund_request("native-refund-prepare-0001");

    let prepared = planner.prepare_native_refund(&request).await.unwrap();
    // On LEZ v0.4.1 the refund has a signer who pays its fee: one nonce read.
    assert_eq!(nonces.calls(), 1);
    assert_eq!(prepared.context, request.context);
    planner
        .validate_prepared_refund(&request, &prepared)
        .unwrap();
    let refund = decode_prepared_for_signer(&prepared.refund, depositor, &support::zone()).unwrap();
    let address = EscrowAddress::new(PROGRAM, SWAP);
    assert_eq!(nonce_of(&refund, depositor), 151);
    assert_eq!(
        refund.message().fee,
        Some(FeeDeclaration::new(
            depositor,
            ESCROW_GAS_LIMIT,
            0,
            max_fee_for(ESCROW_GAS_LIMIT)
        ))
    );
    assert_eq!(refund.message().execution.root.to, address.actor());
    assert_eq!(
        escrow_message_of(&refund, PROGRAM),
        Some(EscrowMessage::RefundNative { swap_id: SWAP })
    );
    // The custody pays the depositor's balance; neither is lent authority.
    let actors = &refund.message().public_context.actors;
    assert_eq!(actors.get(&address.custody_actor()), Some(&Authority::None));
    assert_eq!(
        actors.get(&Actor::native_balance(depositor)),
        Some(&Authority::None)
    );
    assert_eq!(refund.message(), &address.refund(depositor, depositor, 151));

    // An identical request answers the same bytes without another read.
    assert_eq!(
        planner.prepare_native_refund(&request).await.unwrap(),
        prepared
    );
    assert_eq!(nonces.calls(), 1);
    planner
        .validate_owned_submission(&prepared.refund)
        .await
        .unwrap();
    assert!(planner.native_refund_submission(&prepared.refund).await);
}

#[tokio::test]
async fn hashlock_refund_is_the_same_message_as_the_witnessed_one() {
    let depositor = account_of(DEPOSITOR);
    let nonces = Arc::new(ChainNonces::new(151, &[DEPOSITOR]));
    let hashlock = PrepareNativeRefundRequest::new(
        context(
            "native-refund-run-0001",
            "native-refund-prepare-0001",
            Participant::Maker,
        ),
        runtime(Participant::Maker, depositor, PROGRAM),
        NativeEscrowTerms::new(NativeEscrowTermsInput {
            swap_id: h(4),
            terms_hash: h(5),
            secret_digest: h(6),
            depositor: Participant::Maker,
            depositor_account_id: hex32(depositor),
            claimant: Participant::Taker,
            claimant_account_id: hex32(account_of(CLAIMANT)),
            amount: 991,
            refund_at_ms: 1_850_000_000_123,
            authenticated_transfer_program_id: h(0),
        })
        .unwrap(),
    );
    let from_hashlock = planner(&nonces)
        .prepare_native_refund(&hashlock)
        .await
        .unwrap();
    let from_witnessed = planner(&nonces)
        .prepare_native_refund(&refund_request("native-refund-prepare-0001"))
        .await
        .unwrap();
    // The escrow program has one refund for both authorities. (Signatures
    // are randomized, so the messages are compared.)
    assert_eq!(
        decode_prepared_for_signer(&from_hashlock.refund, depositor, &support::zone())
            .unwrap()
            .message(),
        decode_prepared_for_signer(&from_witnessed.refund, depositor, &support::zone())
            .unwrap()
            .message()
    );
}

#[tokio::test]
async fn rejects_refund_destination_message_nonce_and_witness_mutations() {
    let depositor = account_of(DEPOSITOR);
    let nonces = Arc::new(ChainNonces::new(151, &[DEPOSITOR]));
    let planner = planner(&nonces);
    let request = refund_request("native-refund-prepare-0001");
    let prepared = planner.prepare_native_refund(&request).await.unwrap();
    let address = EscrowAddress::new(PROGRAM, SWAP);
    let with = |transaction: lee::PublicTransaction| {
        PrepareNativeRefundResult::new(prepared.context.clone(), support::prepared(&transaction))
    };

    // A validly signed refund paying another account.
    let other_destination = with(signed(
        address.refund(depositor, account_of(CLAIMANT), 151),
        DEPOSITOR,
    ));
    // A validly signed refund of another swap.
    let other_swap = with(signed(
        EscrowAddress::new(PROGRAM, [9; 32]).refund(depositor, depositor, 151),
        DEPOSITOR,
    ));
    // Another escrow message in its place.
    let other_message = with(signed(address.fund(depositor, 151, &[]), DEPOSITOR));
    for mutated in [other_destination, other_swap, other_message] {
        assert_eq!(
            planner
                .validate_prepared_refund(&request, &mutated)
                .unwrap_err(),
            NativePrepareError::InvalidTransactionBytes
        );
    }
    // The right message signed by somebody else.
    let other_signer = with(signed(address.refund(account_of(134), depositor, 151), 134));
    assert_eq!(
        planner
            .validate_prepared_refund(&request, &other_signer)
            .unwrap_err(),
        NativePrepareError::WrongSigner
    );
    // A witness of another nonce over this message.
    let refund = decode_prepared_for_signer(&prepared.refund, depositor, &support::zone()).unwrap();
    let transplanted = with(lee::PublicTransaction::new(
        refund.message().clone(),
        signed(address.refund(depositor, depositor, 152), DEPOSITOR)
            .witness_set()
            .clone(),
    ));
    assert_eq!(
        planner
            .validate_prepared_refund(&request, &transplanted)
            .unwrap_err(),
        NativePrepareError::InvalidSignature
    );
    let mut wrong_id = prepared.clone();
    wrong_id.refund.transaction_id = TransactionId::from_bytes([7; 32]);
    assert_eq!(
        planner
            .validate_prepared_refund(&request, &wrong_id)
            .unwrap_err(),
        NativePrepareError::WrongTransactionId
    );
    // The same refund at another nonce is a valid refund, but not the
    // reserved one.
    let other_nonce = with(signed(address.refund(depositor, depositor, 152), DEPOSITOR));
    planner
        .validate_prepared_refund(&request, &other_nonce)
        .unwrap();
    assert_eq!(
        planner
            .validate_owned_submission(&other_nonce.refund)
            .await
            .unwrap_err(),
        NativePrepareError::InvalidTransactionBytes
    );
}

#[tokio::test]
async fn rejects_refund_signer_program_and_authority_mutations_before_nonce_rpc() {
    let nonces = Arc::new(ChainNonces::new(151, &[DEPOSITOR]));
    let planner = planner(&nonces);
    let valid = refund_request("native-refund-prepare-0001");

    let mut wrong_role = valid.clone();
    wrong_role.context.sidecar_role = Participant::Taker;
    let mut wrong_runtime = valid.clone();
    wrong_runtime.runtime.genesis_block_hash = h(77);
    let (x_only, _) = aggregate_key(133);
    // The other role's deposit is not this sidecar's to refund.
    let foreign_deposit = PrepareNativeRefundRequest::new_witnessed(
        valid.context.clone(),
        valid.runtime.clone(),
        witnessed_terms(Participant::Taker, CLAIMANT, DEPOSITOR, x_only),
    );
    let foreign_depositor = PrepareNativeRefundRequest::new_witnessed(
        valid.context.clone(),
        valid.runtime.clone(),
        witnessed_terms(Participant::Maker, 135, CLAIMANT, x_only),
    );
    for (request, error) in [
        (wrong_role, NativePrepareError::WrongRole),
        (wrong_runtime, NativePrepareError::WrongRuntime),
        (foreign_deposit, NativePrepareError::WrongDepositorRole),
        (foreign_depositor, NativePrepareError::WrongSigner),
    ] {
        assert_eq!(
            planner.prepare_native_refund(&request).await.unwrap_err(),
            error
        );
    }
    assert_eq!(nonces.calls(), 0);
}

#[tokio::test]
async fn rejects_identity_drift_and_restores_exact_refund_without_nonce_rpc() {
    let directory = private_directory();
    let nonces = Arc::new(ChainNonces::new(151, &[DEPOSITOR]));
    let request = refund_request("native-refund-prepare-0001");
    let prepared = durable_planner(&nonces, directory.path())
        .prepare_native_refund(&request)
        .await
        .unwrap();
    assert_eq!(nonces.calls(), 1);

    // A fresh process answers the reserved bytes and reads no nonce.
    let restarted = durable_planner(&nonces, directory.path());
    assert_eq!(
        restarted.prepare_native_refund(&request).await.unwrap(),
        prepared
    );
    assert_eq!(nonces.calls(), 1);
    // A different request finds the reservation taken.
    assert_eq!(
        durable_planner(&nonces, directory.path())
            .prepare_native_refund(&refund_request("native-refund-prepare-0002"))
            .await
            .unwrap_err(),
        NativePrepareError::ActiveRefundPrepare
    );
}

#[tokio::test]
async fn a_refund_is_replanned_when_reverted_or_absent_past_its_nonce_never_when_applied() {
    let depositor = account_of(DEPOSITOR);
    let directory = private_directory();
    let nonces = Arc::new(ChainNonces::new(151, &[DEPOSITOR]));
    let planner = durable_planner(&nonces, directory.path());
    let request = refund_request("native-refund-prepare-0001");
    let original = planner.prepare_native_refund(&request).await.unwrap();
    let id = original.refund.transaction_id;

    // Applied: the refund is done.
    assert_eq!(
        planner
            .supersede_native_refund(&request, id, 152, SUCCEEDED)
            .await
            .unwrap_err(),
        NativePrepareError::SupersededAlreadySucceeded
    );
    // Not found and its nonce still live: it can still be included.
    assert_eq!(
        planner
            .supersede_native_refund(&request, id, 151, NOT_FOUND)
            .await
            .unwrap_err(),
        NativePrepareError::SupersededNonceStillLive
    );
    assert!(planner.native_refund_submission(&original.refund).await);

    // Reverted (sent before the refund time): its nonce is consumed and the
    // same refund is planned at the live nonce.
    nonces.set(depositor, 152);
    let second = planner
        .supersede_native_refund(&request, id, 152, REVERTED)
        .await
        .unwrap();
    let decoded = decode_prepared_for_signer(&second.refund, depositor, &support::zone()).unwrap();
    assert_eq!(nonce_of(&decoded, depositor), 152);
    // The superseded bytes are never admitted again; the new ones are.
    assert!(!planner.native_refund_submission(&original.refund).await);
    assert_eq!(
        planner
            .validate_owned_submission(&original.refund)
            .await
            .unwrap_err(),
        NativePrepareError::InvalidTransactionBytes
    );
    planner
        .validate_owned_submission(&second.refund)
        .await
        .unwrap();
    // Naming a refund the lineage moved past answers the current one.
    assert_eq!(
        planner
            .supersede_native_refund(&request, id, 160, NOT_FOUND)
            .await
            .unwrap(),
        second
    );

    // Not found past its nonce: another transaction of the depositor took it.
    nonces.set(depositor, 155);
    let third = planner
        .supersede_native_refund(&request, second.refund.transaction_id, 155, NOT_FOUND)
        .await
        .unwrap();
    assert_eq!(
        nonce_of(
            &decode_prepared_for_signer(&third.refund, depositor, &support::zone()).unwrap(),
            depositor
        ),
        155
    );

    // A fresh process restores the lineage and answers its current refund
    // without reading a nonce.
    let reads = nonces.calls();
    let restarted = durable_planner(&nonces, directory.path());
    assert_eq!(
        restarted.prepare_native_refund(&request).await.unwrap(),
        third
    );
    assert_eq!(nonces.calls(), reads);
    assert!(!restarted.native_refund_submission(&second.refund).await);
}
