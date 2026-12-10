mod support;

use std::sync::Arc;

use lee::{Actor, Authority, PublicAccountEvidence};
use lez_bridge_protocol::{Participant, PrepareWitnessedEscrowRequest};
use lez_escrow::{
    Message as EscrowMessage, WITNESSED_FEE_BUDGET, witnessed_account_id, witnessed_key_state,
};
use lez_sidecar::{
    NativeEscrowPlanner, NativePrepareError, decode_prepared_for_signer,
    transactions::{EscrowAddress, escrow_message_of},
};
use support::{
    ChainNonces, PROGRAM, account_of, aggregate_key, context, h, nonce_of, private_directory,
    runtime, secret, witnessed_terms,
};

const DEPOSITOR: u8 = 151;
const CLAIMANT: u8 = 152;
const AGGREGATE: u8 = 153;
const SWAP: [u8; 32] = [4; 32];

fn request(request_id: &str) -> PrepareWitnessedEscrowRequest {
    PrepareWitnessedEscrowRequest::new(
        context("witnessed-escrow-run-0001", request_id, Participant::Maker),
        runtime(Participant::Maker, account_of(DEPOSITOR), PROGRAM),
        witnessed_terms(
            Participant::Maker,
            DEPOSITOR,
            CLAIMANT,
            aggregate_key(AGGREGATE).0,
        ),
    )
}

fn planner(nonces: &Arc<ChainNonces>, directory: Option<&std::path::Path>) -> NativeEscrowPlanner {
    let runtime = runtime(Participant::Maker, account_of(DEPOSITOR), PROGRAM);
    match directory {
        Some(directory) => NativeEscrowPlanner::new_durable(
            Participant::Maker,
            secret(DEPOSITOR),
            PROGRAM,
            runtime,
            Arc::clone(nonces),
            directory,
        ),
        None => NativeEscrowPlanner::new(
            Participant::Maker,
            secret(DEPOSITOR),
            PROGRAM,
            runtime,
            Arc::clone(nonces),
        ),
    }
    .unwrap()
}

#[tokio::test]
async fn prepares_exact_witnessed_initialization_and_funding_pair() {
    let depositor = account_of(DEPOSITOR);
    let (x_only, _) = aggregate_key(AGGREGATE);
    let aggregate = witnessed_account_id(&x_only);
    let nonces = Arc::new(ChainNonces::new(61, &[DEPOSITOR]));
    let planner = planner(&nonces, None);
    let request = request("witnessed-escrow-prepare-0001");

    let prepared = planner.prepare_witnessed_escrow(&request).await.unwrap();
    assert_eq!(nonces.calls(), 1);
    planner
        .validate_prepared_witnessed_escrow(&request, &prepared)
        .unwrap();
    let initialization =
        decode_prepared_for_signer(&prepared.initialization, depositor, &support::zone()).unwrap();
    let funding =
        decode_prepared_for_signer(&prepared.funding, depositor, &support::zone()).unwrap();
    assert_eq!(nonce_of(&initialization, depositor), 61);
    assert_eq!(nonce_of(&funding, depositor), 62);
    // The claim fee budget is the program's constant, never a term.
    assert_eq!(
        escrow_message_of(&initialization, PROGRAM),
        Some(EscrowMessage::InitializeNativeWitnessed {
            swap_id: SWAP,
            terms_hash: [5; 32],
            aggregate_x_only_public_key: x_only,
            depositor,
            claimant: account_of(CLAIMANT),
            amount: 991,
            refund_at: 1_850_000_000_123,
            claim_fee_budget: WITNESSED_FEE_BUDGET,
        })
    );
    assert_eq!(
        escrow_message_of(&funding, PROGRAM),
        Some(EscrowMessage::FundNative { swap_id: SWAP })
    );
    // Funding credits the escrow account and pays the aggregate account its
    // budget: both balances are declared, and the aggregate account, which
    // does not exist yet, is admitted by its key.
    let address = EscrowAddress::new(PROGRAM, SWAP);
    let actors = &funding.message().public_context.actors;
    assert_eq!(
        actors.get(&Actor::native_balance(depositor)),
        Some(&Authority::Signer)
    );
    assert_eq!(actors.get(&address.custody_actor()), Some(&Authority::None));
    assert_eq!(
        actors.get(&Actor::native_balance(aggregate)),
        Some(&Authority::None)
    );
    assert_eq!(
        funding.message().admission_evidence,
        vec![
            address.evidence(),
            PublicAccountEvidence::Key(witnessed_key_state(&x_only))
        ]
    );

    assert_eq!(
        planner.prepare_witnessed_escrow(&request).await.unwrap(),
        prepared
    );
    assert_eq!(nonces.calls(), 1);
    planner
        .validate_owned_submission(&prepared.funding)
        .await
        .unwrap();
}

#[tokio::test]
async fn rejects_cross_wired_role_and_aggregate_authority_before_nonce_read() {
    let nonces = Arc::new(ChainNonces::new(61, &[DEPOSITOR]));
    let planner = planner(&nonces, None);
    let valid = request("witnessed-escrow-prepare-0001");
    let (x_only, _) = aggregate_key(AGGREGATE);

    let mut wrong_role = valid.clone();
    wrong_role.context.sidecar_role = Participant::Taker;
    let mut wrong_runtime = valid.clone();
    wrong_runtime.runtime.chain_id = h(66);
    let mut foreign_deposit = valid.clone();
    foreign_deposit.terms = witnessed_terms(Participant::Taker, CLAIMANT, DEPOSITOR, x_only);
    let mut foreign_depositor = valid.clone();
    foreign_depositor.terms = witnessed_terms(Participant::Maker, 154, CLAIMANT, x_only);
    for (request, error) in [
        (wrong_role, NativePrepareError::WrongRole),
        (wrong_runtime, NativePrepareError::WrongRuntime),
        (foreign_deposit, NativePrepareError::WrongSigner),
        (foreign_depositor, NativePrepareError::WrongSigner),
    ] {
        assert_eq!(
            planner
                .prepare_witnessed_escrow(&request)
                .await
                .unwrap_err(),
            error
        );
    }
    // Terms whose aggregate account is not the account of the aggregate key.
    let mut wrong_authority = valid.clone();
    wrong_authority.terms = lez_bridge_protocol::WitnessedNativeEscrowTerms::new(
        lez_bridge_protocol::WitnessedNativeEscrowTermsInput {
            swap_id: h(4),
            terms_hash: h(5),
            depositor: Participant::Maker,
            depositor_account_id: support::hex32(account_of(DEPOSITOR)),
            claimant: Participant::Taker,
            claimant_account_id: support::hex32(account_of(CLAIMANT)),
            aggregate_authority_account_id: h(77),
            aggregate_x_only_public_key: lez_bridge_protocol::Hex32::from_bytes(x_only),
            amount: 991,
            refund_at_ms: 1_850_000_000_123,
            authenticated_transfer_program_id: h(0),
        },
    )
    .unwrap();
    assert_eq!(
        planner
            .prepare_witnessed_escrow(&wrong_authority)
            .await
            .unwrap_err(),
        NativePrepareError::WrongAggregateAuthority
    );
    assert_eq!(nonces.calls(), 0);

    // One signer's nonce pair is reserved once.
    let _ = planner.prepare_witnessed_escrow(&valid).await.unwrap();
    assert_eq!(
        planner
            .prepare_witnessed_escrow(&request("witnessed-escrow-prepare-0002"))
            .await
            .unwrap_err(),
        NativePrepareError::ActiveWitnessedEscrowPrepare
    );
}

#[tokio::test]
async fn fresh_process_recovers_exact_pair_without_rereading_nonce() {
    let directory = private_directory();
    let nonces = Arc::new(ChainNonces::new(61, &[DEPOSITOR]));
    let request = request("witnessed-escrow-prepare-0001");
    let prepared = planner(&nonces, Some(directory.path()))
        .prepare_witnessed_escrow(&request)
        .await
        .unwrap();
    assert_eq!(nonces.calls(), 1);
    // The chain moved on; the reserved bytes are answered all the same.
    nonces.set(account_of(DEPOSITOR), 70);
    let restarted = planner(&nonces, Some(directory.path()));
    assert_eq!(
        restarted.prepare_witnessed_escrow(&request).await.unwrap(),
        prepared
    );
    assert_eq!(nonces.calls(), 1);
    assert_eq!(
        planner(&nonces, Some(directory.path()))
            .prepare_witnessed_escrow(&self::request("witnessed-escrow-prepare-0002"))
            .await
            .unwrap_err(),
        NativePrepareError::ActiveWitnessedEscrowPrepare
    );
}
