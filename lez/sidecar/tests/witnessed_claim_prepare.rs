mod support;

use std::{collections::BTreeMap, sync::Arc};

use lee::{Actor, Authority, FeeDeclaration, PublicTransaction, public_transaction::Message};
use lee_core::account::Nonce;
use lez_bridge_protocol::{
    AggregateBip340Signature, CompleteWitnessedClaimRequest, Hex32, Participant,
    PrepareWitnessedClaimRequest, PrepareWitnessedClaimResult, TransactionId,
};
use lez_escrow::{
    ESCROW_GAS_LIMIT, Message as EscrowMessage, WITNESSED_FEE_BUDGET, witnessed_account_id,
};
use lez_sidecar::{
    NativeEscrowPlanner, NativePrepareError, decode_prepared_for_signer,
    message_signer::witness_binds,
    transactions::{EscrowAddress, aggregate_signed_digest, escrow_message_of},
};
use support::{
    ChainNonces, PROGRAM, account_of, aggregate_key, bip340, context, h, private_directory,
    runtime, secret, witnessed_terms,
};

const DEPOSITOR: u8 = 141;
const CLAIMANT: u8 = 142;
const AGGREGATE: u8 = 143;
const SWAP: [u8; 32] = [4; 32];

fn prepare_request(request_id: &str) -> PrepareWitnessedClaimRequest {
    let (x_only, _) = aggregate_key(AGGREGATE);
    PrepareWitnessedClaimRequest::new(
        context("witnessed-claim-run-0001", request_id, Participant::Taker),
        runtime(Participant::Taker, account_of(CLAIMANT), PROGRAM),
        witnessed_terms(Participant::Maker, DEPOSITOR, CLAIMANT, x_only),
        TransactionId::from_bytes([7; 32]),
    )
}

fn completion(
    prepared: &PrepareWitnessedClaimResult,
    signature: [u8; 64],
    request_id: &str,
) -> CompleteWitnessedClaimRequest {
    CompleteWitnessedClaimRequest::new(
        context("witnessed-claim-run-0001", request_id, Participant::Taker),
        runtime(Participant::Taker, account_of(CLAIMANT), PROGRAM),
        prepared.claim.clone(),
        AggregateBip340Signature::from_bytes(signature),
    )
}

fn planner(nonces: &Arc<ChainNonces>, directory: Option<&std::path::Path>) -> NativeEscrowPlanner {
    let runtime = runtime(Participant::Taker, account_of(CLAIMANT), PROGRAM);
    match directory {
        Some(directory) => NativeEscrowPlanner::new_durable(
            Participant::Taker,
            secret(CLAIMANT),
            PROGRAM,
            runtime,
            Arc::clone(nonces),
            directory,
        ),
        None => NativeEscrowPlanner::new(
            Participant::Taker,
            secret(CLAIMANT),
            PROGRAM,
            runtime,
            Arc::clone(nonces),
        ),
    }
    .unwrap()
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn exact_unsigned_message_completes_to_one_aggregate_signed_public_transaction() {
    let (x_only, aggregate_secret) = aggregate_key(AGGREGATE);
    let aggregate = witnessed_account_id(&x_only);
    let claimant = account_of(CLAIMANT);
    // The claimant's own nonce is irrelevant: the claim names only the
    // aggregate account, at nonce 0.
    let nonces = Arc::new(ChainNonces::new(0, &[]));
    nonces.set(claimant, 77);
    let planner = planner(&nonces, None);
    let request = prepare_request("witnessed-claim-prepare-0001");

    let prepared = planner.prepare_witnessed_claim(&request).await.unwrap();
    assert_eq!(nonces.calls(), 1);
    planner
        .validate_prepared_witnessed_claim(&request, &prepared)
        .unwrap();
    let message: Message =
        borsh::from_slice(prepared.claim.exact_message_bytes.as_slice()).unwrap();
    let address = EscrowAddress::new(PROGRAM, SWAP);
    assert_eq!(
        message,
        address.aggregate_ending(
            &EscrowMessage::ClaimNativeWitnessed { swap_id: SWAP },
            &x_only,
            claimant
        )
    );
    assert_eq!(message.nonces, BTreeMap::from([(aggregate, Nonce(0))]));
    assert_eq!(
        message.fee,
        Some(FeeDeclaration::new(
            aggregate,
            ESCROW_GAS_LIMIT,
            0,
            WITNESSED_FEE_BUDGET
        ))
    );
    assert_eq!(
        message
            .public_context
            .actors
            .get(&Actor::native_balance(claimant)),
        Some(&Authority::None)
    );
    // `message_hash` is the value the aggregate key signs, not the plain
    // message hash.
    let digest = aggregate_signed_digest(&message, &support::zone(), &x_only);
    assert_eq!(prepared.claim.message_hash, Hex32::from_bytes(digest));
    assert_ne!(digest, lez_sidecar::transactions::message_hash(&message));

    // A signature over the plain message hash, or by another key, completes
    // nothing.
    for bad in [
        bip340(
            &aggregate_secret,
            &lez_sidecar::transactions::message_hash(&message),
        ),
        bip340(&aggregate_key(144).1, &digest),
    ] {
        assert_eq!(
            planner
                .complete_witnessed_claim(&completion(
                    &prepared,
                    bad,
                    "witnessed-claim-complete-0001"
                ))
                .await
                .unwrap_err(),
            NativePrepareError::InvalidSignature
        );
    }

    let signature = bip340(&aggregate_secret, &digest);
    let complete = completion(&prepared, signature, "witnessed-claim-complete-0001");
    let completed = planner.complete_witnessed_claim(&complete).await.unwrap();
    let transaction =
        decode_prepared_for_signer(&completed.claim, aggregate, &support::zone()).unwrap();
    assert_eq!(transaction.message(), &message);
    // The complete witness is what the sequencer checks at nonce 0.
    assert!(witness_binds(
        transaction.witness_set(),
        &message,
        &support::zone(),
        aggregate,
        None
    ));
    // In the zone of another chain the same witness does not bind.
    assert!(!witness_binds(
        transaction.witness_set(),
        &message,
        &[0x5B; 32],
        aggregate,
        None
    ));
    assert_eq!(
        escrow_message_of(&transaction, PROGRAM),
        Some(EscrowMessage::ClaimNativeWitnessed { swap_id: SWAP })
    );
    assert_eq!(
        PublicTransaction::from_bytes(completed.claim.exact_bytes.as_slice())
            .unwrap()
            .hash(),
        *completed.claim.transaction_id.as_bytes()
    );
    assert_eq!(
        planner.complete_witnessed_claim(&complete).await.unwrap(),
        completed
    );
    planner
        .validate_owned_submission(&completed.claim)
        .await
        .unwrap();
    assert!(planner.witnessed_claim_submission(&completed.claim).await);
    // A second, different completion of the same reservation is refused.
    assert_eq!(
        planner
            .complete_witnessed_claim(&completion(
                &prepared,
                bip340(&aggregate_secret, &digest),
                "witnessed-claim-complete-0002"
            ))
            .await
            .unwrap_err(),
        NativePrepareError::ActiveWitnessedClaimCompletion
    );
    assert_eq!(nonces.calls(), 1);
}

#[tokio::test]
async fn a_spent_aggregate_nonce_refuses_the_preparation() {
    let (x_only, _) = aggregate_key(AGGREGATE);
    let nonces = Arc::new(ChainNonces::new(0, &[]));
    // The aggregate account's only transaction is already included.
    nonces.set(witnessed_account_id(&x_only), 1);
    assert_eq!(
        planner(&nonces, None)
            .prepare_witnessed_claim(&prepare_request("witnessed-claim-prepare-0001"))
            .await
            .unwrap_err(),
        NativePrepareError::AggregateNonceSpent
    );
}

#[tokio::test]
async fn rejects_role_authority_and_transcript_drift_before_reserving_completion() {
    let (x_only, aggregate_secret) = aggregate_key(AGGREGATE);
    let nonces = Arc::new(ChainNonces::new(0, &[]));
    let planner = planner(&nonces, None);
    let valid = prepare_request("witnessed-claim-prepare-0001");

    let mut wrong_role = valid.clone();
    wrong_role.context.sidecar_role = Participant::Maker;
    let mut wrong_runtime = valid.clone();
    wrong_runtime.runtime.channel_id = h(88);
    let mut foreign_claim = valid.clone();
    foreign_claim.terms = witnessed_terms(Participant::Maker, DEPOSITOR, 145, x_only);
    let mut no_funding = valid.clone();
    no_funding.funding_transaction_id = TransactionId::from_bytes([0; 32]);
    // Terms in which this sidecar's role deposits give it nothing to claim.
    let mut own_deposit = valid.clone();
    own_deposit.terms = witnessed_terms(Participant::Taker, CLAIMANT, DEPOSITOR, x_only);
    for (request, error) in [
        (wrong_role, NativePrepareError::WrongRole),
        (wrong_runtime, NativePrepareError::WrongRuntime),
        (foreign_claim, NativePrepareError::WrongClaimant),
        (own_deposit, NativePrepareError::WrongClaimant),
        (no_funding, NativePrepareError::InvalidTransactionBytes),
    ] {
        assert_eq!(
            planner.prepare_witnessed_claim(&request).await.unwrap_err(),
            error
        );
    }
    assert_eq!(nonces.calls(), 0);
    // Nothing is completed before something is prepared.
    let prepared = self::planner(&nonces, None)
        .prepare_witnessed_claim(&valid)
        .await
        .unwrap();
    let digest = *prepared.claim.message_hash.as_bytes();
    let signature = bip340(&aggregate_secret, &digest);
    assert_eq!(
        planner
            .complete_witnessed_claim(&completion(
                &prepared,
                signature,
                "witnessed-claim-complete-0001"
            ))
            .await
            .unwrap_err(),
        NativePrepareError::ActiveWitnessedClaimPrepare
    );

    let _ = planner.prepare_witnessed_claim(&valid).await.unwrap();
    // A transcript whose digest or bytes were changed is not the reserved one.
    let mut wrong_digest = prepared.clone();
    wrong_digest.claim.message_hash = h(9);
    let mut wrong_bytes = prepared.clone();
    let other = EscrowAddress::new(PROGRAM, [9; 32]).aggregate_ending(
        &EscrowMessage::ClaimNativeWitnessed { swap_id: [9; 32] },
        &x_only,
        account_of(CLAIMANT),
    );
    wrong_bytes.claim.exact_message_bytes =
        lez_bridge_protocol::ExactMessageBytes::new(other.to_bytes()).unwrap();
    wrong_bytes.claim.message_hash =
        Hex32::from_bytes(aggregate_signed_digest(&other, &support::zone(), &x_only));
    for mutated in [wrong_digest, wrong_bytes] {
        assert_eq!(
            planner
                .complete_witnessed_claim(&completion(
                    &mutated,
                    signature,
                    "witnessed-claim-complete-0001"
                ))
                .await
                .unwrap_err(),
            NativePrepareError::InvalidTransactionBytes
        );
    }
    // The completion must not reuse the preparation's request id.
    assert_eq!(
        planner
            .complete_witnessed_claim(&completion(
                &prepared,
                signature,
                "witnessed-claim-prepare-0001"
            ))
            .await
            .unwrap_err(),
        NativePrepareError::InvalidTransactionBytes
    );
}

#[tokio::test]
async fn fresh_process_loads_exact_preparation_before_completion_and_never_rereads_nonce() {
    let (_, aggregate_secret) = aggregate_key(AGGREGATE);
    let directory = private_directory();
    let nonces = Arc::new(ChainNonces::new(0, &[]));
    let request = prepare_request("witnessed-claim-prepare-0001");
    let prepared = planner(&nonces, Some(directory.path()))
        .prepare_witnessed_claim(&request)
        .await
        .unwrap();
    assert_eq!(nonces.calls(), 1);

    let restarted = planner(&nonces, Some(directory.path()));
    let signature = bip340(&aggregate_secret, prepared.claim.message_hash.as_bytes());
    let complete = completion(&prepared, signature, "witnessed-claim-complete-0001");
    let completed = restarted.complete_witnessed_claim(&complete).await.unwrap();
    assert_eq!(nonces.calls(), 1);

    // A third process answers both from the durable state.
    let again = planner(&nonces, Some(directory.path()));
    assert_eq!(
        again.prepare_witnessed_claim(&request).await.unwrap(),
        prepared
    );
    assert_eq!(
        again.complete_witnessed_claim(&complete).await.unwrap(),
        completed
    );
    assert_eq!(nonces.calls(), 1);
}
