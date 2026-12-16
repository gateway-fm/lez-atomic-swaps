//! The v2 witnessed-asset envelope, native only: the BTC product path.

mod support;

use std::sync::Arc;

use lee::public_transaction::Message;
use lez_bridge_protocol::{
    AggregateBip340Signature, CompleteWitnessedAssetClaimV2Request, Hex32, Participant,
    PrepareWitnessedAssetClaimV2Request, PrepareWitnessedAssetEscrowV2Request,
    PrepareWitnessedAssetRefundV2Request, TransactionId, WitnessedAssetPrepareStepV2,
    WitnessedLezAssetTermsV2,
};
use lez_escrow::{Message as EscrowMessage, WITNESSED_FEE_BUDGET, witnessed_account_id};
use lez_sidecar::{
    NativeEscrowPlanner, NativePrepareError, decode_prepared_for_signer,
    transactions::{EscrowAddress, aggregate_signed_digest, escrow_message_of},
};
use support::{
    ChainNonces, NOT_FOUND, PROGRAM, REVERTED, SUCCEEDED, account_of, aggregate_key, bip340,
    context, h, nonce_of, private_directory, runtime, secret, witnessed_terms,
};

const DEPOSITOR: u8 = 161;
const CLAIMANT: u8 = 162;
const AGGREGATE: u8 = 163;
const SWAP: [u8; 32] = [4; 32];
const RUN: &str = "witnessed-asset-run-0001";

fn terms() -> WitnessedLezAssetTermsV2 {
    WitnessedLezAssetTermsV2::native(witnessed_terms(
        Participant::Maker,
        DEPOSITOR,
        CLAIMANT,
        aggregate_key(AGGREGATE).0,
    ))
}

fn planner(
    role: Participant,
    byte: u8,
    nonces: &Arc<ChainNonces>,
    directory: Option<&std::path::Path>,
) -> NativeEscrowPlanner {
    let runtime = runtime(role, account_of(byte), PROGRAM);
    match directory {
        Some(directory) => NativeEscrowPlanner::new_durable(
            role,
            secret(byte),
            PROGRAM,
            runtime,
            Arc::clone(nonces),
            directory,
        ),
        None => NativeEscrowPlanner::new(role, secret(byte), PROGRAM, runtime, Arc::clone(nonces)),
    }
    .unwrap()
}

fn escrow_request(request_id: &str) -> PrepareWitnessedAssetEscrowV2Request {
    PrepareWitnessedAssetEscrowV2Request::new(
        context(RUN, request_id, Participant::Maker),
        runtime(Participant::Maker, account_of(DEPOSITOR), PROGRAM),
        terms(),
    )
}

fn claim_request(request_id: &str) -> PrepareWitnessedAssetClaimV2Request {
    PrepareWitnessedAssetClaimV2Request::new(
        context(RUN, request_id, Participant::Taker),
        runtime(Participant::Taker, account_of(CLAIMANT), PROGRAM),
        terms(),
        TransactionId::from_bytes([7; 32]),
    )
}

fn refund_request(request_id: &str) -> PrepareWitnessedAssetRefundV2Request {
    PrepareWitnessedAssetRefundV2Request::new(
        context(RUN, request_id, Participant::Maker),
        runtime(Participant::Maker, account_of(DEPOSITOR), PROGRAM),
        terms(),
    )
}

#[tokio::test]
async fn exact_native_plan_is_initialize_then_fund_at_consecutive_depositor_nonces() {
    let depositor = account_of(DEPOSITOR);
    let nonces = Arc::new(ChainNonces::new(31, &[DEPOSITOR]));
    let planner = planner(Participant::Maker, DEPOSITOR, &nonces, None);
    let request = escrow_request("witnessed-asset-escrow-0001");

    let plan = planner
        .prepare_witnessed_asset_escrow_v2(&request)
        .await
        .unwrap();
    assert_eq!(nonces.calls(), 1);
    planner
        .validate_prepared_witnessed_asset_escrow_v2(&request, &plan)
        .unwrap();
    let [initialization, funding] = plan.effects.as_slice() else {
        panic!("exactly two effects")
    };
    assert_eq!(
        (initialization.step, funding.step),
        (
            WitnessedAssetPrepareStepV2::InitializeWitnessed,
            WitnessedAssetPrepareStepV2::Fund
        )
    );
    let initialization =
        decode_prepared_for_signer(&initialization.transaction, depositor, &support::zone())
            .unwrap();
    let funding =
        decode_prepared_for_signer(&funding.transaction, depositor, &support::zone()).unwrap();
    assert_eq!(nonce_of(&initialization, depositor), 31);
    assert_eq!(nonce_of(&funding, depositor), 32);
    assert!(matches!(
        escrow_message_of(&initialization, PROGRAM),
        Some(EscrowMessage::InitializeNativeWitnessed {
            swap_id: SWAP,
            amount: 991,
            claim_fee_budget: WITNESSED_FEE_BUDGET,
            ..
        })
    ));
    assert_eq!(
        funding.message(),
        &EscrowAddress::new(PROGRAM, SWAP).fund(depositor, 32, &[aggregate_key(AGGREGATE).0])
    );
    for effect in &plan.effects {
        planner
            .validate_owned_submission(&effect.transaction)
            .await
            .unwrap();
    }
    assert_eq!(
        planner
            .prepare_witnessed_asset_escrow_v2(&request)
            .await
            .unwrap(),
        plan
    );
    assert_eq!(nonces.calls(), 1);
}

#[tokio::test]
async fn exact_native_claim_transcript_completes_with_only_the_aggregate_account() {
    let (x_only, aggregate_secret) = aggregate_key(AGGREGATE);
    let aggregate = witnessed_account_id(&x_only);
    let nonces = Arc::new(ChainNonces::new(0, &[]));
    let planner = planner(Participant::Taker, CLAIMANT, &nonces, None);
    let request = claim_request("witnessed-asset-claim-0001");

    let prepared = planner
        .prepare_witnessed_asset_claim_v2(&request)
        .await
        .unwrap();
    planner
        .validate_prepared_witnessed_asset_claim_v2(&request, &prepared)
        .unwrap();
    let message: Message =
        borsh::from_slice(prepared.claim.exact_message_bytes.as_slice()).unwrap();
    assert_eq!(
        message,
        EscrowAddress::new(PROGRAM, SWAP).aggregate_ending(
            &EscrowMessage::ClaimNativeWitnessed { swap_id: SWAP },
            &x_only,
            account_of(CLAIMANT)
        )
    );
    let digest = aggregate_signed_digest(&message, &support::zone(), &x_only);
    assert_eq!(prepared.claim.message_hash, Hex32::from_bytes(digest));

    let complete = |signature, request_id| {
        CompleteWitnessedAssetClaimV2Request::new(
            context(RUN, request_id, Participant::Taker),
            runtime(Participant::Taker, account_of(CLAIMANT), PROGRAM),
            terms(),
            prepared.claim.clone(),
            AggregateBip340Signature::from_bytes(signature),
        )
    };
    assert_eq!(
        planner
            .complete_witnessed_asset_claim_v2(&complete(
                bip340(&aggregate_key(164).1, &digest),
                "witnessed-asset-complete-0001"
            ))
            .await
            .unwrap_err(),
        NativePrepareError::InvalidSignature
    );
    let request = complete(
        bip340(&aggregate_secret, &digest),
        "witnessed-asset-complete-0001",
    );
    let completed = planner
        .complete_witnessed_asset_claim_v2(&request)
        .await
        .unwrap();
    let transaction =
        decode_prepared_for_signer(&completed.claim, aggregate, &support::zone()).unwrap();
    assert_eq!(transaction.message(), &message);
    assert_eq!(nonce_of(&transaction, aggregate), 0);
    planner
        .validate_owned_submission(&completed.claim)
        .await
        .unwrap();
    assert!(planner.witnessed_claim_submission(&completed.claim).await);

    // An aggregate account whose nonce 0 is spent has nothing to prepare.
    let spent = Arc::new(ChainNonces::new(0, &[]));
    spent.set(aggregate, 1);
    assert_eq!(
        self::planner(Participant::Taker, CLAIMANT, &spent, None)
            .prepare_witnessed_asset_claim_v2(&claim_request("witnessed-asset-claim-0001"))
            .await
            .unwrap_err(),
        NativePrepareError::AggregateNonceSpent
    );
}

#[tokio::test]
async fn exact_native_refund_is_signed_by_the_depositor_and_replanned_by_inclusion() {
    let depositor = account_of(DEPOSITOR);
    let nonces = Arc::new(ChainNonces::new(40, &[DEPOSITOR]));
    let planner = planner(Participant::Maker, DEPOSITOR, &nonces, None);
    let request = refund_request("witnessed-asset-refund-0001");

    let prepared = planner
        .prepare_witnessed_asset_refund_v2(&request)
        .await
        .unwrap();
    planner
        .validate_prepared_witnessed_asset_refund_v2(&request, &prepared)
        .unwrap();
    let refund = decode_prepared_for_signer(&prepared.refund, depositor, &support::zone()).unwrap();
    assert_eq!(
        refund.message(),
        &EscrowAddress::new(PROGRAM, SWAP).refund(depositor, depositor, 40)
    );
    let id = prepared.refund.transaction_id;
    assert_eq!(
        planner
            .supersede_witnessed_asset_refund_v2(&request, id, 41, SUCCEEDED)
            .await
            .unwrap_err(),
        NativePrepareError::SupersededAlreadySucceeded
    );
    assert_eq!(
        planner
            .supersede_witnessed_asset_refund_v2(&request, id, 40, NOT_FOUND)
            .await
            .unwrap_err(),
        NativePrepareError::SupersededNonceStillLive
    );
    nonces.set(depositor, 41);
    let replanned = planner
        .supersede_witnessed_asset_refund_v2(&request, id, 41, REVERTED)
        .await
        .unwrap();
    assert_eq!(
        nonce_of(
            &decode_prepared_for_signer(&replanned.refund, depositor, &support::zone()).unwrap(),
            depositor
        ),
        41
    );
    planner
        .validate_owned_submission(&replanned.refund)
        .await
        .unwrap();
    assert_eq!(
        planner
            .validate_owned_submission(&prepared.refund)
            .await
            .unwrap_err(),
        NativePrepareError::InvalidTransactionBytes
    );
}

#[tokio::test]
async fn rejects_role_runtime_signer_authority_and_conflict_drift_fail_closed() {
    let nonces = Arc::new(ChainNonces::new(31, &[DEPOSITOR]));
    let planner = planner(Participant::Maker, DEPOSITOR, &nonces, None);
    let valid = escrow_request("witnessed-asset-escrow-0001");
    let (x_only, _) = aggregate_key(AGGREGATE);

    let mut wrong_role = valid.clone();
    wrong_role.context.sidecar_role = Participant::Taker;
    let mut wrong_runtime = valid.clone();
    wrong_runtime.runtime.chain_id = h(66);
    let mut foreign_depositor = valid.clone();
    foreign_depositor.terms = WitnessedLezAssetTermsV2::native(witnessed_terms(
        Participant::Maker,
        165,
        CLAIMANT,
        x_only,
    ));
    for (request, error) in [
        (wrong_role, NativePrepareError::WrongRole),
        (wrong_runtime, NativePrepareError::WrongRuntime),
        (foreign_depositor, NativePrepareError::WrongSigner),
    ] {
        assert_eq!(
            planner
                .prepare_witnessed_asset_escrow_v2(&request)
                .await
                .unwrap_err(),
            error
        );
    }
    // The depositor's sidecar prepares no claim, the claimant's no refund.
    assert_eq!(
        planner
            .prepare_witnessed_asset_claim_v2(&claim_request("witnessed-asset-claim-0001"))
            .await
            .unwrap_err(),
        NativePrepareError::WrongRole
    );
    assert_eq!(nonces.calls(), 0);

    let plan = planner
        .prepare_witnessed_asset_escrow_v2(&valid)
        .await
        .unwrap();
    assert_eq!(
        planner
            .prepare_witnessed_asset_escrow_v2(&escrow_request("witnessed-asset-escrow-0002"))
            .await
            .unwrap_err(),
        NativePrepareError::ActiveWitnessedAssetEscrowPrepare
    );
    // A plan with its effects swapped is not the reserved plan.
    let mut swapped = plan.clone();
    swapped.effects.swap(0, 1);
    assert_eq!(
        planner
            .validate_prepared_witnessed_asset_escrow_v2(&valid, &swapped)
            .unwrap_err(),
        NativePrepareError::InvalidTransactionBytes
    );
}

#[tokio::test]
async fn exact_native_plan_is_durable_before_exposure_and_restart_never_regenerates() {
    let directory = private_directory();
    let nonces = Arc::new(ChainNonces::new(31, &[DEPOSITOR]));
    let request = escrow_request("witnessed-asset-escrow-0001");
    let plan = planner(
        Participant::Maker,
        DEPOSITOR,
        &nonces,
        Some(directory.path()),
    )
    .prepare_witnessed_asset_escrow_v2(&request)
    .await
    .unwrap();
    assert!(
        directory
            .path()
            .join("witnessed-asset-escrow-reservation.v2.json")
            .is_file()
    );
    nonces.set(account_of(DEPOSITOR), 50);
    let restarted = planner(
        Participant::Maker,
        DEPOSITOR,
        &nonces,
        Some(directory.path()),
    );
    assert_eq!(
        restarted
            .prepare_witnessed_asset_escrow_v2(&request)
            .await
            .unwrap(),
        plan
    );
    assert_eq!(nonces.calls(), 1);
}

#[tokio::test]
async fn native_claim_completion_and_refund_restart_from_distinct_v2_files_without_regeneration() {
    let (_, aggregate_secret) = aggregate_key(AGGREGATE);
    let claim_directory = private_directory();
    let nonces = Arc::new(ChainNonces::new(0, &[]));
    let request = claim_request("witnessed-asset-claim-0001");
    let prepared = planner(
        Participant::Taker,
        CLAIMANT,
        &nonces,
        Some(claim_directory.path()),
    )
    .prepare_witnessed_asset_claim_v2(&request)
    .await
    .unwrap();
    let complete = CompleteWitnessedAssetClaimV2Request::new(
        context(RUN, "witnessed-asset-complete-0001", Participant::Taker),
        runtime(Participant::Taker, account_of(CLAIMANT), PROGRAM),
        terms(),
        prepared.claim.clone(),
        AggregateBip340Signature::from_bytes(bip340(
            &aggregate_secret,
            prepared.claim.message_hash.as_bytes(),
        )),
    );
    let completed = planner(
        Participant::Taker,
        CLAIMANT,
        &nonces,
        Some(claim_directory.path()),
    )
    .complete_witnessed_asset_claim_v2(&complete)
    .await
    .unwrap();
    let restarted = planner(
        Participant::Taker,
        CLAIMANT,
        &nonces,
        Some(claim_directory.path()),
    );
    assert_eq!(
        restarted
            .complete_witnessed_asset_claim_v2(&complete)
            .await
            .unwrap(),
        completed
    );
    assert_eq!(nonces.calls(), 1);
    for file in [
        "witnessed-asset-claim-reservation.v2.json",
        "witnessed-asset-claim-completion.v2.json",
    ] {
        assert!(claim_directory.path().join(file).is_file());
    }

    let refund_directory = private_directory();
    let nonces = Arc::new(ChainNonces::new(40, &[DEPOSITOR]));
    let request = refund_request("witnessed-asset-refund-0001");
    let depositor = account_of(DEPOSITOR);
    let first = planner(
        Participant::Maker,
        DEPOSITOR,
        &nonces,
        Some(refund_directory.path()),
    );
    let original = first
        .prepare_witnessed_asset_refund_v2(&request)
        .await
        .unwrap();
    nonces.set(depositor, 44);
    let replanned = first
        .supersede_witnessed_asset_refund_v2(
            &request,
            original.refund.transaction_id,
            44,
            NOT_FOUND,
        )
        .await
        .unwrap();
    for file in [
        "witnessed-asset-refund-reservation.v2.json",
        "witnessed-asset-refund-supersession.1.v2.json",
    ] {
        assert!(refund_directory.path().join(file).is_file());
    }
    let reads = nonces.calls();
    let restarted = planner(
        Participant::Maker,
        DEPOSITOR,
        &nonces,
        Some(refund_directory.path()),
    );
    assert_eq!(
        restarted
            .prepare_witnessed_asset_refund_v2(&request)
            .await
            .unwrap(),
        replanned
    );
    assert_eq!(nonces.calls(), reads);
}
