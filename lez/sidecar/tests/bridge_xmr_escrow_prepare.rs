//! The XMR-native escrow pair and claim authorization through the
//! authenticated bridge server: exact, durable, replayed after a restart
//! and never submitted by their preparation.

#![cfg(any(target_os = "linux", target_os = "macos"))]

mod support;

use std::{path::Path, sync::Arc};

use lee_core::signing_key::signature_program_id;
use lez_bridge_client::BridgeClientError;
use lez_bridge_protocol::{
    ErrorCode, Participant, PrepareNativeXmrClaimAuthorizationV3Request,
    PrepareNativeXmrEscrowV3Request, RuntimeDescriptor, XmrClaimPartialV3, XmrNativeEscrowTermsV3,
};
use support::{
    XMR_CLAIM_PARTIAL, aggregate_key,
    bridge::{self, Sidecar},
    context,
    fake_indexer::FakeIndexer,
    fake_sequencer::FakeSequencer,
    private_directory, xmr_terms,
};

const TAKER: u8 = 21;
const MAKER: u8 = 22;

fn terms() -> XmrNativeEscrowTermsV3 {
    xmr_terms(TAKER, MAKER, aggregate_key(23).0, aggregate_key(24).0, 0)
}

/// The same terms with another amount.
fn terms_with_amount(amount: u128) -> XmrNativeEscrowTermsV3 {
    let mut input = terms().to_input();
    input.amount = amount;
    XmrNativeEscrowTermsV3::new(input).expect("valid XMR terms")
}

fn request(
    descriptor: RuntimeDescriptor,
    terms: &XmrNativeEscrowTermsV3,
    request_id: &str,
) -> PrepareNativeXmrEscrowV3Request {
    PrepareNativeXmrEscrowV3Request::new(
        context(bridge::RUN, request_id, Participant::Taker),
        descriptor,
        *terms,
    )
}

fn authorization_request(
    descriptor: RuntimeDescriptor,
) -> PrepareNativeXmrClaimAuthorizationV3Request {
    PrepareNativeXmrClaimAuthorizationV3Request::new(
        context(bridge::RUN, "xmr-claim-authorization", Participant::Taker),
        descriptor,
        terms(),
        XmrClaimPartialV3::new(XMR_CLAIM_PARTIAL).expect("claim partial"),
    )
}

async fn start(sequencer: &FakeSequencer, state: &Path) -> Sidecar {
    bridge::start(
        Participant::Taker,
        TAKER,
        sequencer,
        Arc::new(FakeIndexer::new(3)),
        state,
    )
    .await
}

/// How many times a planner read the Taker's signing state.
fn signing_reads(sequencer: &FakeSequencer) -> usize {
    let program = signature_program_id().to_string();
    sequencer
        .requests()
        .iter()
        .filter(|(method, params)| {
            method == "getAccountView"
                && params[0]["program_account_id"].as_str() == Some(program.as_str())
        })
        .count()
}

#[tokio::test]
async fn authenticated_route_recovers_after_fresh_server_and_never_submits() {
    let sequencer = bridge::sequencer().await;
    bridge::set_signer(&sequencer, TAKER, 41, 10_000_000);
    let state = private_directory();
    let sidecar = start(&sequencer, state.path()).await;
    let descriptor = sidecar.descriptor.clone();
    let prepare = request(descriptor.clone(), &terms(), "xmr-escrow-prepare");
    let authorize = authorization_request(descriptor.clone());
    let first = sidecar
        .client()
        .prepare_native_xmr_escrow_v3(prepare.clone())
        .await
        .expect("first exact plan");
    let first_authorization = sidecar
        .client()
        .prepare_native_xmr_claim_authorization_v3(authorize.clone())
        .await
        .expect("first exact authorization");
    // The pair and the authorization each read the live nonce once.
    assert_eq!(signing_reads(&sequencer), 2);
    assert_eq!(sequencer.calls("sendTransaction"), 0);
    sidecar.stop().await;

    // Other transactions of the Taker's account were included meanwhile.
    bridge::set_signer(&sequencer, TAKER, 999, 10_000_000);
    let restarted = start(&sequencer, state.path()).await;
    let recovered = restarted
        .client()
        .prepare_native_xmr_escrow_v3(prepare)
        .await
        .expect("server replay");
    assert_eq!(recovered, first);
    let recovered_authorization = restarted
        .client()
        .prepare_native_xmr_claim_authorization_v3(authorize)
        .await
        .expect("server restores escrow before exact authorization");
    assert_eq!(recovered_authorization, first_authorization);
    assert_eq!(signing_reads(&sequencer), 2, "nothing is planned anew");
    assert_eq!(sequencer.calls("sendTransaction"), 0);

    let collision = request(
        descriptor.clone(),
        &terms_with_amount(5_001),
        "xmr-escrow-prepare",
    );
    let Err(BridgeClientError::Remote(collision_error)) = restarted
        .client()
        .prepare_native_xmr_escrow_v3(collision)
        .await
    else {
        panic!("request-id collision must fail closed");
    };
    assert_eq!(collision_error.code(), ErrorCode::InvalidRequest);

    let distinct = request(descriptor, &terms_with_amount(5_001), "xmr-escrow-distinct");
    let Err(BridgeClientError::Remote(distinct_error)) = restarted
        .client()
        .prepare_native_xmr_escrow_v3(distinct)
        .await
    else {
        panic!("durable terms drift must fail closed");
    };
    assert_eq!(distinct_error.code(), ErrorCode::InvalidTransaction);
    assert_eq!(sequencer.calls("sendTransaction"), 0);
    restarted.stop().await;
}

// The planner signs in the zone of the runtime descriptor: a sequencer that
// verifies signatures in another zone is refused before anything is planned
// or reserved.
#[tokio::test]
async fn a_sequencer_of_another_zone_is_refused_before_anything_is_planned() {
    let sequencer = bridge::sequencer().await;
    let state = private_directory();
    let sidecar = start(&sequencer, state.path()).await;
    sequencer.chain().zone_id = Some([9; 32]);
    let prepare = request(sidecar.descriptor.clone(), &terms(), "xmr-escrow-prepare");
    let Err(BridgeClientError::Remote(error)) = sidecar
        .client()
        .prepare_native_xmr_escrow_v3(prepare.clone())
        .await
    else {
        panic!("another zone must fail closed");
    };
    assert_eq!(error.code(), ErrorCode::InvalidTransaction);
    assert_eq!(signing_reads(&sequencer), 0, "nothing was planned");

    // The descriptor's zone again: the same request id plans (the refusal
    // is not journaled as an answer).
    sequencer.chain().zone_id = None;
    let _planned = sidecar
        .client()
        .prepare_native_xmr_escrow_v3(prepare)
        .await
        .expect("planned in the descriptor's zone");
    sidecar.stop().await;
}
