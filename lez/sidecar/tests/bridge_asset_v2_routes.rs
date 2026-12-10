//! The v2 witnessed-asset routes (native only) through the authenticated
//! bridge server: the escrow plan and the refund are the v1 planner's,
//! wrapped in the v2 envelope, durable across a restart; the finalized
//! classifiers report an unavailable indexer as such.

#![cfg(any(target_os = "linux", target_os = "macos"))]

mod support;

use std::{path::Path, sync::Arc};

use lee_core::signing_key::signature_program_id;
use lez_bridge_protocol::{
    ClassifyFinalizedWitnessedAssetFundingV2Request,
    ClassifyFinalizedWitnessedAssetInitializationV2Request, DiscoveryWindow,
    FinalizedWitnessedAssetScanOutcomeV2, FinalizedWitnessedAssetUnavailableReasonV2,
    MessageContext, NativeRefundObservationTarget, ObserveWitnessedAssetEscrowV2Request,
    ObserveWitnessedAssetRefundV2Request, Participant, PrepareWitnessedAssetEscrowV2Request,
    PrepareWitnessedAssetRefundV2Request, WitnessedAssetPrepareStepV2, WitnessedLezAssetTermsV2,
};
use support::{
    aggregate_key,
    bridge::{self, Sidecar},
    context,
    fake_indexer::FakeIndexer,
    fake_sequencer::FakeSequencer,
    private_directory, witnessed_terms,
};

const DEPOSITOR: u8 = 31;
const CLAIMANT: u8 = 32;
const AGGREGATE: u8 = 33;

fn message_context(request: &str) -> MessageContext {
    context(bridge::RUN, request, Participant::Maker)
}

fn asset_terms() -> WitnessedLezAssetTermsV2 {
    WitnessedLezAssetTermsV2::native(witnessed_terms(
        Participant::Maker,
        DEPOSITOR,
        CLAIMANT,
        aggregate_key(AGGREGATE).0,
    ))
}

/// An indexer that answers nothing: every finalized classification has no
/// history to read.
fn unavailable_indexer() -> Arc<FakeIndexer> {
    let indexer = Arc::new(FakeIndexer::new(3));
    indexer.chain().unavailable.extend([
        "getLastFinalizedBlockId",
        "getBlockById",
        "getBlockByHash",
        "getBlocks",
        "getAccountViewAtBlock",
    ]);
    indexer
}

async fn start(sequencer: &FakeSequencer, state: &Path) -> Sidecar {
    bridge::start(
        Participant::Maker,
        DEPOSITOR,
        sequencer,
        unavailable_indexer(),
        state,
    )
    .await
}

/// How many times a planner read the depositor's signing state.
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

fn unavailable_history<T: std::fmt::Debug>(
    outcome: &FinalizedWitnessedAssetScanOutcomeV2<T>,
) -> bool {
    matches!(
        outcome,
        FinalizedWitnessedAssetScanOutcomeV2::Unavailable {
            reason: FinalizedWitnessedAssetUnavailableReasonV2::HistoryUnavailable
        }
    )
}

#[tokio::test]
#[allow(
    clippy::too_many_lines,
    reason = "one real client journey proves authenticated routes, typed indexer outages, and durable process restart"
)]
async fn authenticated_native_asset_routes_map_to_the_planner_and_survive_a_restart() {
    let sequencer = bridge::sequencer().await;
    let state = private_directory();
    let sidecar = start(&sequencer, state.path()).await;
    let client = sidecar.client();
    let request = PrepareWitnessedAssetEscrowV2Request::new(
        message_context("asset-v2-route-prepare-0001"),
        sidecar.descriptor.clone(),
        asset_terms(),
    );

    let result = client
        .prepare_witnessed_asset_escrow_v2(request.clone())
        .await
        .unwrap();
    assert_eq!(
        result
            .effects
            .iter()
            .map(|effect| effect.step)
            .collect::<Vec<_>>(),
        [
            WitnessedAssetPrepareStepV2::InitializeWitnessed,
            WitnessedAssetPrepareStepV2::Fund
        ]
    );
    let reads = signing_reads(&sequencer);
    assert_eq!(reads, 1, "one signing-state read for the pair");

    let window = DiscoveryWindow::new(1, 1).unwrap();
    let initialization = client
        .classify_finalized_witnessed_asset_initialization_v2(
            ClassifyFinalizedWitnessedAssetInitializationV2Request::new(
                message_context("asset-v2-route-classify-init-0001"),
                sidecar.descriptor.clone(),
                request.terms.clone(),
                result.effects[0].transaction.clone(),
                window,
            ),
        )
        .await
        .unwrap();
    assert!(unavailable_history(&initialization.outcome));
    let funding = client
        .classify_finalized_witnessed_asset_funding_v2(
            ClassifyFinalizedWitnessedAssetFundingV2Request::new(
                message_context("asset-v2-route-classify-funding-0001"),
                sidecar.descriptor.clone(),
                request.terms.clone(),
                result.effects[1].transaction.clone(),
                window,
            ),
        )
        .await
        .unwrap();
    assert!(unavailable_history(&funding.outcome));

    let observe_escrow = ObserveWitnessedAssetEscrowV2Request::new(
        message_context("asset-v2-route-observe-escrow-0001"),
        sidecar.descriptor.clone(),
        request.terms.clone(),
        result.effects.clone(),
        window,
    )
    .unwrap();
    assert!(
        client
            .observe_witnessed_asset_escrow_v2(observe_escrow)
            .await
            .is_err()
    );

    let refund_request = PrepareWitnessedAssetRefundV2Request::new(
        message_context("asset-v2-route-refund-0001"),
        sidecar.descriptor.clone(),
        request.terms.clone(),
    );
    let refund = client
        .prepare_witnessed_asset_refund_v2(refund_request.clone())
        .await
        .unwrap();
    let observe_refund = ObserveWitnessedAssetRefundV2Request::new(
        message_context("asset-v2-route-observe-refund-0001"),
        sidecar.descriptor.clone(),
        request.terms.clone(),
        NativeRefundObservationTarget::StateOnly,
    );
    assert!(
        client
            .observe_witnessed_asset_refund_v2(observe_refund)
            .await
            .is_err()
    );
    let reads = signing_reads(&sequencer);
    sidecar.stop().await;

    let restarted = start(&sequencer, state.path()).await;
    let client = restarted.client();
    let replayed = client
        .prepare_witnessed_asset_escrow_v2(request)
        .await
        .unwrap();
    assert_eq!(replayed, result);
    let replayed_refund = client
        .prepare_witnessed_asset_refund_v2(refund_request)
        .await
        .unwrap();
    assert_eq!(replayed_refund, refund);
    assert_eq!(
        signing_reads(&sequencer),
        reads,
        "the restarted planner signed nothing anew"
    );
    restarted.stop().await;
}
