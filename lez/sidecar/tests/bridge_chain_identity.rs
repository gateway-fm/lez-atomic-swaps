//! The bridge sidecar plans and trusts nothing on a sequencer that is not
//! the descriptor's chain: its channel, the zone of the descriptor's channel
//! and genesis block, and the pinned, immutable escrow program under the
//! descriptor's program id. A depositor that cannot pay the amount and the
//! fees is refused before anything is planned, and a sidecar restarted after
//! funding restores its pair.

#![cfg(any(target_os = "linux", target_os = "macos"))]

mod support;

use std::{path::Path, sync::Arc};

use lez_bridge_client::BridgeClientError;
use lez_bridge_protocol::{
    ErrorCode, NativeEscrowTerms, NativeEscrowTermsInput, Participant, PrepareNativeEscrowRequest,
    PrepareWitnessedEscrowRequest,
};
use lez_sidecar::{BridgeServerError, transactions::depositor_funding_requirement};
use support::{
    account_of, aggregate_key, bridge, context, fake_indexer::FakeIndexer,
    fake_sequencer::FakeSequencer, h, hex32, private_directory, witnessed_terms,
};

const DEPOSITOR: u8 = 61;
const CLAIMANT: u8 = 62;
const AMOUNT: u128 = 5_000;

fn hashlock_request(
    descriptor: &lez_bridge_protocol::RuntimeDescriptor,
) -> PrepareNativeEscrowRequest {
    PrepareNativeEscrowRequest::new(
        context(
            bridge::RUN,
            "chain-identity-native-escrow-0001",
            Participant::Taker,
        ),
        descriptor.clone(),
        NativeEscrowTerms::new(NativeEscrowTermsInput {
            swap_id: h(4),
            terms_hash: h(5),
            secret_digest: h(6),
            depositor: Participant::Taker,
            depositor_account_id: hex32(account_of(DEPOSITOR)),
            claimant: Participant::Maker,
            claimant_account_id: hex32(account_of(CLAIMANT)),
            amount: AMOUNT,
            refund_at_ms: 1_850_000_000_123,
            authenticated_transfer_program_id: h(0),
        })
        .expect("hashlock terms"),
    )
}

fn witnessed_request(
    descriptor: &lez_bridge_protocol::RuntimeDescriptor,
) -> PrepareWitnessedEscrowRequest {
    PrepareWitnessedEscrowRequest::new(
        context(
            bridge::RUN,
            "chain-identity-witnessed-0001",
            Participant::Taker,
        ),
        descriptor.clone(),
        witnessed_terms(Participant::Taker, DEPOSITOR, CLAIMANT, aggregate_key(63).0),
    )
}

async fn try_start(
    sequencer: &FakeSequencer,
    state: &Path,
) -> Result<bridge::Sidecar, BridgeServerError> {
    let parts = bridge::parts(
        Participant::Taker,
        DEPOSITOR,
        sequencer,
        Arc::new(FakeIndexer::new(3)),
        state,
    );
    let runtime = Arc::new(parts.runtime);
    let server = lez_sidecar::start_bridge_server(
        lez_sidecar::BridgeServerConfig::new(
            bridge::run_id(),
            lez_sidecar::BridgeServerCapability::new(bridge::CAPABILITY).unwrap(),
            state.join("bridge-requests.v1.json"),
            std::net::SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, 0)),
        ),
        Arc::clone(&runtime),
    )
    .await?;
    Ok(bridge::Sidecar {
        descriptor: parts.descriptor,
        planner: parts.planner,
        runtime,
        server,
        state: state.to_path_buf(),
    })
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

#[tokio::test]
async fn the_server_does_not_start_on_a_sequencer_of_another_zone() {
    let sequencer = bridge::sequencer().await;
    // The same channel and genesis block, but the sequencer verifies
    // signatures in another zone: nothing this sidecar signs would verify.
    sequencer.chain().zone_id = Some([9; 32]);
    let state = private_directory();
    assert!(matches!(
        try_start(&sequencer, state.path()).await,
        Err(BridgeServerError::Runtime)
    ));
    sequencer.chain().zone_id = None;
    try_start(&sequencer, state.path())
        .await
        .expect("the descriptor's zone")
        .stop()
        .await;
}

#[tokio::test]
async fn the_server_does_not_start_without_the_pinned_immutable_escrow_program() {
    let state = private_directory();
    // No program at the descriptor's program id.
    let sequencer = FakeSequencer::start().await;
    assert!(matches!(
        try_start(&sequencer, state.path()).await,
        Err(BridgeServerError::Runtime)
    ));
    // Another image, then the pinned image under a header that can change.
    bridge::deploy_escrow(&sequencer, [7; 8], true);
    assert!(matches!(
        try_start(&sequencer, state.path()).await,
        Err(BridgeServerError::Runtime)
    ));
    bridge::deploy_escrow(&sequencer, lez_sidecar::PINNED_ESCROW_IMAGE_ID, false);
    assert!(matches!(
        try_start(&sequencer, state.path()).await,
        Err(BridgeServerError::Runtime)
    ));
    bridge::deploy_pinned_escrow(&sequencer);
    try_start(&sequencer, state.path())
        .await
        .expect("the pinned, immutable escrow program")
        .stop()
        .await;
}

#[tokio::test]
async fn nothing_is_planned_once_the_sequencer_is_not_the_descriptors_chain() {
    let sequencer = bridge::sequencer().await;
    let state = private_directory();
    let sidecar = bridge::start(
        Participant::Taker,
        DEPOSITOR,
        &sequencer,
        Arc::new(FakeIndexer::new(3)),
        state.path(),
    )
    .await;
    bridge::fund(&sequencer, account_of(DEPOSITOR), 1_000_000_000);

    // The sequencer now serves another zone (a chain recreated on the same
    // channel): the preparation is refused before the planner reads a nonce
    // or signs.
    sequencer.chain().zone_id = Some([9; 32]);
    let sends_before = sequencer.requests().len();
    assert_remote_code(
        sidecar
            .client()
            .prepare_witnessed_escrow(witnessed_request(&sidecar.descriptor))
            .await,
        ErrorCode::InvalidTransaction,
    );
    let signature_program = lee_core::signing_key::signature_program_id().to_string();
    assert!(
        sequencer.requests()[sends_before..]
            .iter()
            .all(|(method, params)| {
                method != "getAccountView"
                    || params[0]["program_account_id"].as_str() != Some(signature_program.as_str())
            }),
        "no signing state was read"
    );
    // A failed preparation is not journaled: once the sequencer is the
    // descriptor's chain again, the same request plans.
    sequencer.chain().zone_id = None;
    let planned = sidecar
        .client()
        .prepare_witnessed_escrow(witnessed_request(&sidecar.descriptor))
        .await
        .expect("planned on the descriptor's chain");
    assert_ne!(planned.initialization, planned.funding);

    // The escrow program is replaced by a mutable one: refused again.
    bridge::deploy_escrow(&sequencer, lez_sidecar::PINNED_ESCROW_IMAGE_ID, false);
    assert_remote_code(
        sidecar
            .client()
            .prepare_native_escrow(hashlock_request(&sidecar.descriptor))
            .await,
        ErrorCode::InvalidTransaction,
    );
    sidecar.stop().await;
}

#[tokio::test]
async fn a_depositor_that_cannot_pay_the_amount_and_the_fees_is_refused_by_name() {
    let sequencer = bridge::sequencer().await;
    let state = private_directory();
    let sidecar = bridge::start(
        Participant::Taker,
        DEPOSITOR,
        &sequencer,
        Arc::new(FakeIndexer::new(3)),
        state.path(),
    )
    .await;
    let required = depositor_funding_requirement(AMOUNT, 0).unwrap();
    assert!(required > AMOUNT, "the two transactions' fees are included");

    // The amount alone does not cover the fees of the initialization and the
    // funding: the funding would revert after the initialization was paid.
    bridge::fund(&sequencer, account_of(DEPOSITOR), required - 1);
    assert_remote_code(
        sidecar
            .client()
            .prepare_native_escrow(hashlock_request(&sidecar.descriptor))
            .await,
        ErrorCode::DepositorBalanceInsufficient,
    );
    bridge::fund(&sequencer, account_of(DEPOSITOR), required);
    let prepared = sidecar
        .client()
        .prepare_native_escrow(hashlock_request(&sidecar.descriptor))
        .await
        .expect("a depositor that can pay");
    sidecar.stop().await;

    // Funded, the depositor's balance no longer covers the amount; a
    // restarted sidecar still restores its pair (nothing is planned anew).
    bridge::fund(&sequencer, account_of(DEPOSITOR), 0);
    let restarted = bridge::start(
        Participant::Taker,
        DEPOSITOR,
        &sequencer,
        Arc::new(FakeIndexer::new(3)),
        state.path(),
    )
    .await;
    assert_eq!(
        restarted
            .client()
            .prepare_native_escrow(hashlock_request(&restarted.descriptor))
            .await
            .unwrap(),
        prepared
    );
    restarted.stop().await;
}
