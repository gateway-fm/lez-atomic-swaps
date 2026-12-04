use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use jsonrpsee::{RpcModule, types::ErrorObjectOwned};
use lez_bridge_client::{
    BridgeClient, BridgeClientConfig, BridgeClientError, BridgeOperation,
    METHOD_CLASSIFY_FINALIZED_WITNESSED_ASSET_CLAIM_V2,
    METHOD_CLASSIFY_FINALIZED_WITNESSED_ASSET_FUNDING_V2,
    METHOD_CLASSIFY_FINALIZED_WITNESSED_ASSET_INITIALIZATION_V2,
    METHOD_COMPLETE_WITNESSED_ASSET_CLAIM_V2, METHOD_OBSERVE_FINALIZED_WITNESSED_ASSET_CLAIM_V2,
    METHOD_OBSERVE_WITNESSED_ASSET_ESCROW_V2, METHOD_OBSERVE_WITNESSED_ASSET_REFUND_V2,
    METHOD_PREPARE_WITNESSED_ASSET_CLAIM_V2, METHOD_PREPARE_WITNESSED_ASSET_ESCROW_V2,
    METHOD_PREPARE_WITNESSED_ASSET_REFUND_V2, RUN_ID_HEADER, SIDECAR_ROLE_HEADER,
    SidecarCapability,
};
use lez_bridge_protocol::{
    AccountIds, AggregateBip340Signature, ChainClock, ChainPosition, ChainTip,
    ClassifyFinalizedWitnessedAssetClaimV2Request, ClassifyFinalizedWitnessedAssetClaimV2Result,
    ClassifyFinalizedWitnessedAssetFundingV2Request,
    ClassifyFinalizedWitnessedAssetFundingV2Result,
    ClassifyFinalizedWitnessedAssetInitializationV2Request,
    ClassifyFinalizedWitnessedAssetInitializationV2Result, CompleteWitnessedAssetClaimV2Request,
    CompleteWitnessedAssetClaimV2Result, DiscoveryWindow, EscrowState, ExactMessageBytes,
    ExactTransactionBytes, FinalizedBlockIdentity, FinalizedWitnessedAssetClaimFactsV2,
    FinalizedWitnessedAssetInitializationFactsV2, FinalizedWitnessedAssetScanOutcomeV2,
    FinalizedWitnessedAssetTransactionTargetV2, FinalizedWitnessedAssetUnavailableReasonV2, Hex32,
    MessageContext, NativeCustodyFacts, NativeRefundObservationTarget,
    ObserveFinalizedWitnessedAssetClaimV2Request, ObserveFinalizedWitnessedAssetClaimV2Result,
    ObserveWitnessedAssetEscrowV2Request, ObserveWitnessedAssetEscrowV2Result,
    ObserveWitnessedAssetRefundV2Request, ObserveWitnessedAssetRefundV2Result,
    ObservedTransactionFacts, Participant, PrepareWitnessedAssetClaimV2Request,
    PrepareWitnessedAssetClaimV2Result, PrepareWitnessedAssetEscrowV2Request,
    PrepareWitnessedAssetEscrowV2Result, PrepareWitnessedAssetRefundV2Request,
    PrepareWitnessedAssetRefundV2Result, PreparedTransaction, PreparedWitnessedClaim, RequestId,
    RunId, RuntimeCompatibility, RuntimeDescriptor, TransactionId,
    WitnessedAssetClaimInstructionFactsV2, WitnessedAssetCustodyFactsV2,
    WitnessedAssetEffectInstructionFactsV2, WitnessedAssetInitializationCustodyFactsV2,
    WitnessedAssetObservedPrepareEffectV2, WitnessedAssetPrepareStepV2,
    WitnessedAssetPreparedEffectV2, WitnessedAssetRefundFoundFactsV2,
    WitnessedAssetRefundInstructionFactsV2, WitnessedAssetRefundObservationV2,
    WitnessedEscrowMetadataFacts, WitnessedLezAssetTermsV2, WitnessedNativeEscrowTerms,
    WitnessedNativeEscrowTermsInput, lez_aggregate_signed_digest,
};
use serde_json::json;
use tower::ServiceBuilder;
use tower_http::validate_request::ValidateRequestHeaderLayer;

const CAPABILITY: &str = "asset-v2-capability-0000000000000001";
const TEST_RUN: &str = "vvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvvv";
const SLOW_DELAY: Duration = Duration::from_millis(300);
const CLIENT_TIMEOUT: Duration = Duration::from_millis(50);
/// The one escrow account of a swap: its state and its native balance.
const ESCROW: u8 = 141;
/// The native token program id of LEZ v0.4.1.
const NATIVE_TOKEN_PROGRAM_ID: Hex32 = Hex32::from_bytes([0; 32]);
const METHODS: [&str; 10] = [
    METHOD_PREPARE_WITNESSED_ASSET_ESCROW_V2,
    METHOD_OBSERVE_WITNESSED_ASSET_ESCROW_V2,
    METHOD_PREPARE_WITNESSED_ASSET_CLAIM_V2,
    METHOD_COMPLETE_WITNESSED_ASSET_CLAIM_V2,
    METHOD_OBSERVE_FINALIZED_WITNESSED_ASSET_CLAIM_V2,
    METHOD_PREPARE_WITNESSED_ASSET_REFUND_V2,
    METHOD_OBSERVE_WITNESSED_ASSET_REFUND_V2,
    METHOD_CLASSIFY_FINALIZED_WITNESSED_ASSET_INITIALIZATION_V2,
    METHOD_CLASSIFY_FINALIZED_WITNESSED_ASSET_FUNDING_V2,
    METHOD_CLASSIFY_FINALIZED_WITNESSED_ASSET_CLAIM_V2,
];

#[derive(Clone, Copy, Debug, Default)]
enum Behavior {
    #[default]
    Happy,
    SlowPrepare,
    WrongContext,
    WrongTerms,
    WrongTarget,
    MovingEscrowTip,
    StateOnlyRefundMismatch,
    ExactRefundWrongId,
    NonPublicRefund,
}

#[derive(Clone, Debug)]
struct Fixture {
    behavior: Behavior,
    calls: Arc<Mutex<BTreeMap<&'static str, usize>>>,
}

impl Fixture {
    fn record(&self, method: &'static str) {
        *self
            .calls
            .lock()
            .expect("call recorder")
            .entry(method)
            .or_default() += 1;
    }

    fn calls(&self, method: &'static str) -> usize {
        *self
            .calls
            .lock()
            .expect("call recorder")
            .get(method)
            .unwrap_or(&0)
    }
}

struct MockSidecar {
    endpoint: String,
    fixture: Fixture,
    _handle: jsonrpsee::server::ServerHandle,
}

async fn spawn_sidecar(role: Participant, behavior: Behavior) -> MockSidecar {
    let fixture = Fixture {
        behavior,
        calls: Arc::default(),
    };
    let authorization = format!("Bearer {CAPABILITY}");
    let middleware = ServiceBuilder::new()
        .layer(
            ValidateRequestHeaderLayer::has_header_value("authorization", &authorization)
                .expect("authorization header"),
        )
        .layer(
            ValidateRequestHeaderLayer::has_header_value(RUN_ID_HEADER, TEST_RUN)
                .expect("run header"),
        )
        .layer(
            ValidateRequestHeaderLayer::has_header_value(
                SIDECAR_ROLE_HEADER,
                match role {
                    Participant::Maker => "maker",
                    Participant::Taker => "taker",
                },
            )
            .expect("role header"),
        );
    let server = jsonrpsee::server::ServerBuilder::default()
        .set_http_middleware(middleware)
        .build("127.0.0.1:0")
        .await
        .expect("mock sidecar binds loopback");
    let address = server.local_addr().expect("mock sidecar address");
    let mut module = RpcModule::new(fixture.clone());
    register_methods(&mut module);
    let handle = server.start(module);
    MockSidecar {
        endpoint: format!("http://{address}"),
        fixture,
        _handle: handle,
    }
}

// Keep the complete external v2 surface visibly registered in one mock sidecar.
#[allow(clippy::too_many_lines)]
fn register_methods(module: &mut RpcModule<Fixture>) {
    module
        .register_async_method(
            METHOD_PREPARE_WITNESSED_ASSET_ESCROW_V2,
            |params, fixture, _| async move {
                let request: PrepareWitnessedAssetEscrowV2Request = params.one()?;
                fixture.record(METHOD_PREPARE_WITNESSED_ASSET_ESCROW_V2);
                if matches!(fixture.behavior, Behavior::SlowPrepare) {
                    tokio::time::sleep(SLOW_DELAY).await;
                }
                let context = response_context(&request.context, fixture.behavior);
                let terms = response_terms(&request.terms, fixture.behavior);
                let result = PrepareWitnessedAssetEscrowV2Result::new(
                    context,
                    terms.clone(),
                    prepared_effects(),
                )
                .expect("valid prepared effects");
                Ok::<_, ErrorObjectOwned>(result)
            },
        )
        .expect("prepare asset escrow method");
    module
        .register_method(
            METHOD_OBSERVE_WITNESSED_ASSET_ESCROW_V2,
            |params, fixture, _| {
                let request: ObserveWitnessedAssetEscrowV2Request = params.one()?;
                fixture.record(METHOD_OBSERVE_WITNESSED_ASSET_ESCROW_V2);
                let (metadata, custody) = asset_state(&request.terms, EscrowState::Funded, true);
                let effects = observed_prepare_effects(&request.terms, metadata.account_id);
                let mut value = serde_json::to_value(
                    ObserveWitnessedAssetEscrowV2Result::new(
                        request.context,
                        request.terms,
                        tip(92),
                        effects,
                        metadata,
                        custody,
                        tip(92),
                    )
                    .expect("valid asset observation"),
                )
                .expect("serializable observation");
                if matches!(fixture.behavior, Behavior::MovingEscrowTip) {
                    value["tip_after"]["block_hash"] = json!(h(199));
                }
                Ok::<_, ErrorObjectOwned>(value)
            },
        )
        .expect("observe asset escrow method");
    module
        .register_method(
            METHOD_PREPARE_WITNESSED_ASSET_CLAIM_V2,
            |params, fixture, _| {
                let request: PrepareWitnessedAssetClaimV2Request = params.one()?;
                fixture.record(METHOD_PREPARE_WITNESSED_ASSET_CLAIM_V2);
                Ok::<_, ErrorObjectOwned>(PrepareWitnessedAssetClaimV2Result::new(
                    request.context,
                    request.terms,
                    claim_transcript(),
                ))
            },
        )
        .expect("prepare asset claim method");
    module
        .register_method(
            METHOD_COMPLETE_WITNESSED_ASSET_CLAIM_V2,
            |params, fixture, _| {
                let request: CompleteWitnessedAssetClaimV2Request = params.one()?;
                fixture.record(METHOD_COMPLETE_WITNESSED_ASSET_CLAIM_V2);
                Ok::<_, ErrorObjectOwned>(CompleteWitnessedAssetClaimV2Result::new(
                    request.context,
                    request.terms,
                    tx(124),
                ))
            },
        )
        .expect("complete asset claim method");
    module
        .register_method(
            METHOD_OBSERVE_FINALIZED_WITNESSED_ASSET_CLAIM_V2,
            |params, fixture, _| {
                let request: ObserveFinalizedWitnessedAssetClaimV2Request = params.one()?;
                fixture.record(METHOD_OBSERVE_FINALIZED_WITNESSED_ASSET_CLAIM_V2);
                let facts = finalized_claim_facts(&request.terms, request.claim);
                Ok::<_, ErrorObjectOwned>(
                    ObserveFinalizedWitnessedAssetClaimV2Result::new(
                        request.context,
                        request.terms,
                        tip(92),
                        facts,
                    )
                    .expect("valid finalized claim"),
                )
            },
        )
        .expect("observe finalized asset claim method");
    module
        .register_method(
            METHOD_PREPARE_WITNESSED_ASSET_REFUND_V2,
            |params, fixture, _| {
                let request: PrepareWitnessedAssetRefundV2Request = params.one()?;
                fixture.record(METHOD_PREPARE_WITNESSED_ASSET_REFUND_V2);
                Ok::<_, ErrorObjectOwned>(PrepareWitnessedAssetRefundV2Result::new(
                    request.context,
                    request.terms,
                    tx(129),
                ))
            },
        )
        .expect("prepare asset refund method");
    module
        .register_method(
            METHOD_OBSERVE_WITNESSED_ASSET_REFUND_V2,
            |params, fixture, _| {
                let request: ObserveWitnessedAssetRefundV2Request = params.one()?;
                fixture.record(METHOD_OBSERVE_WITNESSED_ASSET_REFUND_V2);
                let found = matches!(
                    fixture.behavior,
                    Behavior::ExactRefundWrongId | Behavior::NonPublicRefund
                );
                let (metadata, custody) = asset_state(
                    &request.terms,
                    if found {
                        EscrowState::Refunded
                    } else {
                        EscrowState::Funded
                    },
                    !found,
                );
                let refund = match fixture.behavior {
                    Behavior::StateOnlyRefundMismatch => {
                        WitnessedAssetRefundObservationV2::UnknownOrPending
                    }
                    Behavior::ExactRefundWrongId => WitnessedAssetRefundObservationV2::found(
                        refund_facts(&request.terms, &metadata, 130),
                    ),
                    Behavior::NonPublicRefund => WitnessedAssetRefundObservationV2::found(
                        refund_facts(&request.terms, &metadata, 129),
                    ),
                    _ => WitnessedAssetRefundObservationV2::NotRequested,
                };
                let mut value = serde_json::to_value(
                    ObserveWitnessedAssetRefundV2Result::new(
                        request.context,
                        request.terms,
                        clock(92),
                        metadata,
                        custody,
                        refund,
                        clock(92),
                    )
                    .expect("valid refund state"),
                )
                .expect("serializable refund observation");
                if matches!(fixture.behavior, Behavior::NonPublicRefund) {
                    value["refund"]["facts"]["transaction"]["is_public"] = json!(false);
                }
                Ok::<_, ErrorObjectOwned>(value)
            },
        )
        .expect("observe asset refund method");
    register_classifier_methods(module);
}

fn register_classifier_methods(module: &mut RpcModule<Fixture>) {
    module
        .register_method(
            METHOD_CLASSIFY_FINALIZED_WITNESSED_ASSET_INITIALIZATION_V2,
            |params, fixture, _| {
                let request: ClassifyFinalizedWitnessedAssetInitializationV2Request =
                    params.one()?;
                fixture.record(METHOD_CLASSIFY_FINALIZED_WITNESSED_ASSET_INITIALIZATION_V2);
                let facts = finalized_native_initialization_facts();
                let mut value = serde_json::to_value(
                    ClassifyFinalizedWitnessedAssetInitializationV2Result::found(
                        request.context,
                        request.terms,
                        request.target,
                        finalized_clock(),
                        request.window,
                        facts,
                    )
                    .expect("valid found initialization"),
                )
                .expect("serializable result");
                if matches!(fixture.behavior, Behavior::WrongContext) {
                    value["context"]["sidecar_role"] = json!("taker");
                }
                Ok::<_, ErrorObjectOwned>(value)
            },
        )
        .expect("classify asset initialization method");
    module
        .register_method(
            METHOD_CLASSIFY_FINALIZED_WITNESSED_ASSET_FUNDING_V2,
            |params, fixture, _| {
                let request: ClassifyFinalizedWitnessedAssetFundingV2Request = params.one()?;
                fixture.record(METHOD_CLASSIFY_FINALIZED_WITNESSED_ASSET_FUNDING_V2);
                let target = if matches!(fixture.behavior, Behavior::WrongTarget) {
                    FinalizedWitnessedAssetTransactionTargetV2::DiscoverByTerms {}
                } else {
                    request.target
                };
                Ok::<_, ErrorObjectOwned>(
                    ClassifyFinalizedWitnessedAssetFundingV2Result::uncertain(
                        request.context,
                        request.terms,
                        target,
                        finalized_clock(),
                        request.window,
                    )
                    .expect("valid uncertain funding"),
                )
            },
        )
        .expect("classify asset funding method");
    module
        .register_method(
            METHOD_CLASSIFY_FINALIZED_WITNESSED_ASSET_CLAIM_V2,
            |params, fixture, _| {
                let request: ClassifyFinalizedWitnessedAssetClaimV2Request = params.one()?;
                fixture.record(METHOD_CLASSIFY_FINALIZED_WITNESSED_ASSET_CLAIM_V2);
                Ok::<_, ErrorObjectOwned>(
                    ClassifyFinalizedWitnessedAssetClaimV2Result::unavailable(
                        request.context,
                        request.terms,
                        request.claim,
                        request.target,
                        FinalizedWitnessedAssetUnavailableReasonV2::HistoryUnavailable,
                    ),
                )
            },
        )
        .expect("classify asset claim method");
}

#[tokio::test]
// One contiguous flow makes the exactly-once assertion cover every v2 method together.
#[allow(clippy::too_many_lines)]
async fn all_v2_methods_are_single_call_and_preserve_asset_specific_wire_contracts() {
    let maker_sidecar = spawn_sidecar(Participant::Maker, Behavior::Happy).await;
    let taker_sidecar = spawn_sidecar(Participant::Taker, Behavior::Happy).await;
    let run = run_id();
    let maker_runtime = runtime(Participant::Maker);
    let taker_runtime = runtime(Participant::Taker);
    let maker_client = client(
        &maker_sidecar.endpoint,
        &run,
        maker_runtime.clone(),
        Duration::from_secs(1),
    );
    let taker_client = client(
        &taker_sidecar.endpoint,
        &run,
        taker_runtime.clone(),
        Duration::from_secs(1),
    );
    let native = native_asset();
    let second = second_native_asset();
    let window = window();

    let prepared = maker_client
        .prepare_witnessed_asset_escrow_v2(PrepareWitnessedAssetEscrowV2Request::new(
            context(&run, Participant::Maker, "prepare-escrow"),
            maker_runtime.clone(),
            second.clone(),
        ))
        .await
        .expect("escrow prepares");
    assert_eq!(
        prepared
            .effects
            .iter()
            .map(|effect| effect.step)
            .collect::<Vec<_>>(),
        vec![
            WitnessedAssetPrepareStepV2::InitializeWitnessed,
            WitnessedAssetPrepareStepV2::Fund,
        ]
    );
    let _ = maker_client
        .observe_witnessed_asset_escrow_v2(
            ObserveWitnessedAssetEscrowV2Request::new(
                context(&run, Participant::Maker, "observe-escrow"),
                maker_runtime.clone(),
                second.clone(),
                prepared.effects,
                window,
            )
            .expect("ordered observation request"),
        )
        .await
        .expect("escrow observes");
    let _ = taker_client
        .prepare_witnessed_asset_claim_v2(PrepareWitnessedAssetClaimV2Request::new(
            context(&run, Participant::Taker, "prepare-claim"),
            taker_runtime.clone(),
            second.clone(),
            TransactionId::from_bytes([107; 32]),
        ))
        .await
        .expect("claim prepares");
    let claim = claim_transcript();
    let _ = taker_client
        .complete_witnessed_asset_claim_v2(CompleteWitnessedAssetClaimV2Request::new(
            context(&run, Participant::Taker, "complete-claim"),
            taker_runtime.clone(),
            native.clone(),
            claim.clone(),
            AggregateBip340Signature::from_bytes([123; 64]),
        ))
        .await
        .expect("native claim completes");
    let _ = taker_client
        .observe_finalized_witnessed_asset_claim_v2(
            ObserveFinalizedWitnessedAssetClaimV2Request::new(
                context(&run, Participant::Taker, "observe-claim"),
                taker_runtime.clone(),
                second.clone(),
                claim.clone(),
                TransactionId::from_bytes([124; 32]),
                window,
            ),
        )
        .await
        .expect("claim observes");
    let _ = taker_client
        .prepare_witnessed_asset_refund_v2(PrepareWitnessedAssetRefundV2Request::new(
            context(&run, Participant::Taker, "prepare-refund"),
            taker_runtime.clone(),
            native.clone(),
        ))
        .await
        .expect("native refund prepares");
    let _ = maker_client
        .observe_witnessed_asset_refund_v2(ObserveWitnessedAssetRefundV2Request::new(
            context(&run, Participant::Maker, "observe-refund"),
            maker_runtime.clone(),
            second.clone(),
            NativeRefundObservationTarget::StateOnly,
        ))
        .await
        .expect("refund state observes");

    let initialization = maker_client
        .classify_finalized_witnessed_asset_initialization_v2(
            ClassifyFinalizedWitnessedAssetInitializationV2Request::new(
                context(&run, Participant::Maker, "classify-init"),
                maker_runtime.clone(),
                native,
                tx(132),
                window,
            ),
        )
        .await
        .expect("exact native initialization classifies");
    assert!(matches!(
        initialization.outcome,
        FinalizedWitnessedAssetScanOutcomeV2::Found { .. }
    ));
    let funding = maker_client
        .classify_finalized_witnessed_asset_funding_v2(
            ClassifyFinalizedWitnessedAssetFundingV2Request::new(
                context(&run, Participant::Maker, "classify-funding"),
                maker_runtime.clone(),
                second.clone(),
                tx(107),
                window,
            ),
        )
        .await
        .expect("exact funding classifies");
    assert!(matches!(
        funding.outcome,
        FinalizedWitnessedAssetScanOutcomeV2::Uncertain { .. }
    ));
    let claim_presence = maker_client
        .classify_finalized_witnessed_asset_claim_v2(
            ClassifyFinalizedWitnessedAssetClaimV2Request::discover_by_terms(
                context(&run, Participant::Maker, "classify-claim"),
                maker_runtime,
                second,
                claim,
                window,
            ),
        )
        .await
        .expect("claim discovery classifies");
    assert!(matches!(
        claim_presence.outcome,
        FinalizedWitnessedAssetScanOutcomeV2::Unavailable { .. }
    ));

    for method in METHODS {
        assert_eq!(
            maker_sidecar.fixture.calls(method) + taker_sidecar.fixture.calls(method),
            1,
            "{method} must be called once"
        );
    }
}

#[tokio::test]
async fn v2_prepare_timeout_is_not_retried() {
    let sidecar = spawn_sidecar(Participant::Maker, Behavior::SlowPrepare).await;
    let run = run_id();
    let runtime = runtime(Participant::Maker);
    let result = client(&sidecar.endpoint, &run, runtime.clone(), CLIENT_TIMEOUT)
        .prepare_witnessed_asset_escrow_v2(PrepareWitnessedAssetEscrowV2Request::new(
            context(&run, Participant::Maker, "timeout"),
            runtime,
            native_asset(),
        ))
        .await;
    assert!(matches!(
        result,
        Err(BridgeClientError::Timeout {
            operation: BridgeOperation::PrepareWitnessedAssetEscrowV2
        })
    ));
    assert_eq!(
        sidecar
            .fixture
            .calls(METHOD_PREPARE_WITNESSED_ASSET_ESCROW_V2),
        1
    );
}

#[tokio::test]
async fn v2_wrong_context_terms_and_target_are_rejected_after_one_call() {
    let run = run_id();
    let runtime = runtime(Participant::Maker);
    for (behavior, expected) in [
        (
            Behavior::WrongContext,
            BridgeOperation::ClassifyFinalizedWitnessedAssetInitializationV2,
        ),
        (
            Behavior::WrongTerms,
            BridgeOperation::PrepareWitnessedAssetEscrowV2,
        ),
        (
            Behavior::WrongTarget,
            BridgeOperation::ClassifyFinalizedWitnessedAssetFundingV2,
        ),
    ] {
        let sidecar = spawn_sidecar(Participant::Maker, behavior).await;
        let client = client(
            &sidecar.endpoint,
            &run,
            runtime.clone(),
            Duration::from_secs(1),
        );
        let error = match behavior {
            Behavior::WrongContext => client
                .classify_finalized_witnessed_asset_initialization_v2(
                    ClassifyFinalizedWitnessedAssetInitializationV2Request::new(
                        context(&run, Participant::Maker, "wrong-context"),
                        runtime.clone(),
                        native_asset(),
                        tx(132),
                        window(),
                    ),
                )
                .await
                .unwrap_err(),
            Behavior::WrongTerms => client
                .prepare_witnessed_asset_escrow_v2(PrepareWitnessedAssetEscrowV2Request::new(
                    context(&run, Participant::Maker, "wrong-terms"),
                    runtime.clone(),
                    native_asset(),
                ))
                .await
                .unwrap_err(),
            Behavior::WrongTarget => client
                .classify_finalized_witnessed_asset_funding_v2(
                    ClassifyFinalizedWitnessedAssetFundingV2Request::new(
                        context(&run, Participant::Maker, "wrong-target"),
                        runtime.clone(),
                        second_native_asset(),
                        tx(107),
                        window(),
                    ),
                )
                .await
                .unwrap_err(),
            _ => unreachable!(),
        };
        assert!(
            matches!(
                error,
                BridgeClientError::ResponseContextMismatch { operation }
                    | BridgeClientError::MalformedObservation { operation }
                    if operation == expected
            ),
            "unexpected error: {error:?}"
        );
        assert_eq!(
            sidecar.fixture.calls(match behavior {
                Behavior::WrongContext => {
                    METHOD_CLASSIFY_FINALIZED_WITNESSED_ASSET_INITIALIZATION_V2
                }
                Behavior::WrongTerms => METHOD_PREPARE_WITNESSED_ASSET_ESCROW_V2,
                Behavior::WrongTarget => METHOD_CLASSIFY_FINALIZED_WITNESSED_ASSET_FUNDING_V2,
                _ => unreachable!(),
            }),
            1
        );
    }
}

#[tokio::test]
async fn v2_observations_reject_unstable_or_target_mismatched_evidence_once() {
    let run = run_id();
    let runtime = runtime(Participant::Maker);
    for behavior in [
        Behavior::MovingEscrowTip,
        Behavior::StateOnlyRefundMismatch,
        Behavior::ExactRefundWrongId,
        Behavior::NonPublicRefund,
    ] {
        let sidecar = spawn_sidecar(Participant::Maker, behavior).await;
        let client = client(
            &sidecar.endpoint,
            &run,
            runtime.clone(),
            Duration::from_secs(1),
        );
        let operation = match behavior {
            Behavior::MovingEscrowTip => {
                let request = ObserveWitnessedAssetEscrowV2Request::new(
                    context(&run, Participant::Maker, "moving-escrow-tip"),
                    runtime.clone(),
                    native_asset(),
                    prepared_effects(),
                    window(),
                )
                .expect("ordered observation request");
                assert!(matches!(
                    client.observe_witnessed_asset_escrow_v2(request).await,
                    Err(BridgeClientError::MalformedObservation {
                        operation: BridgeOperation::ObserveWitnessedAssetEscrowV2
                    })
                ));
                METHOD_OBSERVE_WITNESSED_ASSET_ESCROW_V2
            }
            Behavior::StateOnlyRefundMismatch
            | Behavior::ExactRefundWrongId
            | Behavior::NonPublicRefund => {
                let target = if matches!(behavior, Behavior::StateOnlyRefundMismatch) {
                    NativeRefundObservationTarget::StateOnly
                } else {
                    NativeRefundObservationTarget::Exact {
                        refund_transaction_id: TransactionId::from_bytes([129; 32]),
                        window: window(),
                    }
                };
                let request = ObserveWitnessedAssetRefundV2Request::new(
                    context(&run, Participant::Maker, "invalid-refund-evidence"),
                    runtime.clone(),
                    native_asset(),
                    target,
                );
                assert!(matches!(
                    client.observe_witnessed_asset_refund_v2(request).await,
                    Err(BridgeClientError::MalformedObservation {
                        operation: BridgeOperation::ObserveWitnessedAssetRefundV2
                    })
                ));
                METHOD_OBSERVE_WITNESSED_ASSET_REFUND_V2
            }
            _ => unreachable!(),
        };
        assert_eq!(sidecar.fixture.calls(operation), 1);
    }
}

#[tokio::test]
async fn v2_refund_rejects_an_outsider_signer_before_transport() {
    let sidecar = spawn_sidecar(Participant::Maker, Behavior::Happy).await;
    let run = run_id();
    let mut outsider_runtime = runtime(Participant::Maker);
    outsider_runtime.signer_account_id = h(200);
    let result = client(
        &sidecar.endpoint,
        &run,
        outsider_runtime.clone(),
        Duration::from_secs(1),
    )
    .prepare_witnessed_asset_refund_v2(PrepareWitnessedAssetRefundV2Request::new(
        context(&run, Participant::Maker, "outsider-refund"),
        outsider_runtime,
        native_asset(),
    ))
    .await;
    assert!(matches!(
        result,
        Err(BridgeClientError::MalformedObservation {
            operation: BridgeOperation::PrepareWitnessedAssetRefundV2
        })
    ));
    assert_eq!(
        sidecar
            .fixture
            .calls(METHOD_PREPARE_WITNESSED_ASSET_REFUND_V2),
        0
    );
}

fn response_context(context: &MessageContext, behavior: Behavior) -> MessageContext {
    if matches!(behavior, Behavior::WrongContext) {
        MessageContext::new(
            context.run_id.clone(),
            context.request_id.clone(),
            Participant::Taker,
        )
    } else {
        context.clone()
    }
}

fn response_terms(
    terms: &WitnessedLezAssetTermsV2,
    behavior: Behavior,
) -> WitnessedLezAssetTermsV2 {
    if matches!(behavior, Behavior::WrongTerms) {
        second_native_asset()
    } else {
        terms.clone()
    }
}

fn run_id() -> RunId {
    RunId::new(TEST_RUN).expect("run id")
}

fn context(run: &RunId, role: Participant, suffix: &str) -> MessageContext {
    MessageContext::new(
        run.clone(),
        RequestId::new(format!("asset-v2-{suffix}")).expect("request id"),
        role,
    )
}

fn client(
    endpoint: &str,
    run: &RunId,
    runtime: RuntimeDescriptor,
    timeout: Duration,
) -> BridgeClient {
    BridgeClient::connect(BridgeClientConfig::new(
        endpoint,
        SidecarCapability::new(CAPABILITY).expect("capability"),
        run.clone(),
        runtime,
        timeout,
    ))
    .expect("client configuration")
}

fn runtime(role: Participant) -> RuntimeDescriptor {
    RuntimeDescriptor::new(
        role,
        RuntimeCompatibility::LeeV0_4_1,
        h(101),
        h(102),
        h(104),
        h(103),
        match role {
            Participant::Maker => h(73),
            Participant::Taker => h(75),
        },
    )
}

fn native_asset() -> WitnessedLezAssetTermsV2 {
    native_asset_for(h(40), h(41))
}

/// Different native terms of the same roles: another swap.
fn second_native_asset() -> WitnessedLezAssetTermsV2 {
    native_asset_for(h(80), h(81))
}

fn native_asset_for(swap_id: Hex32, terms_hash: Hex32) -> WitnessedLezAssetTermsV2 {
    WitnessedLezAssetTermsV2::native(
        WitnessedNativeEscrowTerms::new(WitnessedNativeEscrowTermsInput {
            swap_id,
            terms_hash,
            depositor: Participant::Maker,
            depositor_account_id: h(73),
            claimant: Participant::Taker,
            claimant_account_id: h(75),
            aggregate_authority_account_id: h(78),
            aggregate_x_only_public_key: h(79),
            amount: 75,
            refund_at_ms: 1_850_000_000_123,
            authenticated_transfer_program_id: NATIVE_TOKEN_PROGRAM_ID,
        })
        .expect("native terms"),
    )
}

fn prepared_effects() -> Vec<WitnessedAssetPreparedEffectV2> {
    vec![
        WitnessedAssetPreparedEffectV2::new(
            WitnessedAssetPrepareStepV2::InitializeWitnessed,
            tx(105),
        ),
        WitnessedAssetPreparedEffectV2::new(WitnessedAssetPrepareStepV2::Fund, tx(107)),
    ]
}

/// The role-ordered accounts of the two steps: the escrow account stands in
/// both the metadata and the custody slot.
fn observed_prepare_effects(
    terms: &WitnessedLezAssetTermsV2,
    escrow: Hex32,
) -> Vec<WitnessedAssetObservedPrepareEffectV2> {
    let terms = terms.asset().native();
    vec![
        observed_effect(
            WitnessedAssetPrepareStepV2::InitializeWitnessed,
            105,
            vec![
                escrow,
                escrow,
                terms.depositor_account_id(),
                terms.claimant_account_id(),
                terms.aggregate_authority_account_id(),
            ],
        ),
        observed_effect(
            WitnessedAssetPrepareStepV2::Fund,
            107,
            vec![escrow, escrow, terms.depositor_account_id()],
        ),
    ]
}

fn observed_effect(
    step: WitnessedAssetPrepareStepV2,
    byte: u8,
    accounts: Vec<Hex32>,
) -> WitnessedAssetObservedPrepareEffectV2 {
    let (block_hash, height) = match step {
        WitnessedAssetPrepareStepV2::InitializeWitnessed => (h(140), 90),
        WitnessedAssetPrepareStepV2::Fund => (h(92), 92),
    };
    WitnessedAssetObservedPrepareEffectV2::new(
        step,
        observed_tx(byte, block_hash, height, h(73)),
        h(103),
        AccountIds::new(accounts).expect("account order"),
    )
}

/// State and native balance of the one escrow account `ESCROW`.
fn asset_state(
    terms: &WitnessedLezAssetTermsV2,
    status: EscrowState,
    funded: bool,
) -> (WitnessedEscrowMetadataFacts, WitnessedAssetCustodyFactsV2) {
    let terms = terms.asset().native();
    let metadata = WitnessedEscrowMetadataFacts::from_witnessed_native_terms(
        h(ESCROW),
        h(103),
        h(ESCROW),
        terms,
        status,
    );
    let balance = if funded { terms.amount().as_u128() } else { 0 };
    (
        metadata,
        WitnessedAssetCustodyFactsV2::Native(NativeCustodyFacts::new(
            h(ESCROW),
            terms.authenticated_transfer_program_id(),
            balance,
        )),
    )
}

fn refund_facts(
    terms: &WitnessedLezAssetTermsV2,
    metadata: &WitnessedEscrowMetadataFacts,
    transaction_byte: u8,
) -> WitnessedAssetRefundFoundFactsV2 {
    let terms = terms.asset().native();
    WitnessedAssetRefundFoundFactsV2::new(
        observed_tx(transaction_byte, h(143), 91, terms.depositor_account_id()),
        WitnessedAssetRefundInstructionFactsV2::new(
            h(103),
            AccountIds::new(vec![
                metadata.account_id,
                metadata.custody_account_id,
                terms.depositor_account_id(),
            ])
            .expect("refund accounts"),
            terms.swap_id(),
        ),
    )
}

fn finalized_claim_facts(
    terms: &WitnessedLezAssetTermsV2,
    claim: PreparedWitnessedClaim,
) -> FinalizedWitnessedAssetClaimFactsV2 {
    let (metadata, custody) = asset_state(terms, EscrowState::Claimed, false);
    let terms = terms.asset().native();
    FinalizedWitnessedAssetClaimFactsV2::new(
        observed_tx(124, h(143), 91, terms.aggregate_authority_account_id()),
        WitnessedAssetClaimInstructionFactsV2::new(
            h(103),
            AccountIds::new(vec![
                metadata.account_id,
                metadata.custody_account_id,
                terms.claimant_account_id(),
                terms.aggregate_authority_account_id(),
            ])
            .expect("claim accounts"),
            terms.swap_id(),
            claim,
        ),
        AggregateBip340Signature::from_bytes([123; 64]),
        FinalizedBlockIdentity::new(91, h(143), 1_850_000_001_750),
        metadata,
        custody,
    )
}

fn finalized_native_initialization_facts() -> FinalizedWitnessedAssetInitializationFactsV2 {
    let terms = native_asset().asset().native().clone();
    let metadata = WitnessedEscrowMetadataFacts::from_witnessed_native_terms(
        h(ESCROW),
        h(103),
        h(ESCROW),
        &terms,
        EscrowState::Empty,
    );
    FinalizedWitnessedAssetInitializationFactsV2::new(
        observed_tx(132, h(147), 90, terms.depositor_account_id()),
        WitnessedAssetEffectInstructionFactsV2::new(
            WitnessedAssetPrepareStepV2::InitializeWitnessed,
            h(103),
            AccountIds::new(vec![
                metadata.account_id,
                metadata.custody_account_id,
                terms.depositor_account_id(),
                terms.claimant_account_id(),
                terms.aggregate_authority_account_id(),
            ])
            .expect("initialization accounts"),
            terms.swap_id(),
        ),
        FinalizedBlockIdentity::new(90, h(147), 1_850_000_001_700),
        metadata,
        WitnessedAssetInitializationCustodyFactsV2::native(NativeCustodyFacts::new(
            h(ESCROW),
            terms.authenticated_transfer_program_id(),
            0,
        )),
    )
}

fn claim_transcript() -> PreparedWitnessedClaim {
    let bytes = vec![121; 128];
    // The value the terms' aggregate key signs in the runtime's zone.
    let message_hash = lez_aggregate_signed_digest(
        &bytes,
        &runtime(Participant::Maker).zone(),
        h(79).as_bytes(),
    );
    PreparedWitnessedClaim::new(
        RequestId::new("asset-v2-claim-transcript").expect("request id"),
        Hex32::from_bytes(message_hash),
        ExactMessageBytes::new(bytes).expect("message bytes"),
    )
}

fn tx(byte: u8) -> PreparedTransaction {
    PreparedTransaction::new(
        TransactionId::from_bytes([byte; 32]),
        ExactTransactionBytes::new(vec![byte; 128]).expect("transaction bytes"),
    )
}

fn observed_tx(
    byte: u8,
    block_hash: Hex32,
    height: u64,
    signer: Hex32,
) -> ObservedTransactionFacts {
    ObservedTransactionFacts::new(
        TransactionId::from_bytes([byte; 32]),
        ExactTransactionBytes::new(vec![byte; 128]).expect("observed bytes"),
        ChainPosition::new(block_hash, height, 0),
        AccountIds::new(vec![signer]).expect("signer"),
        true,
        true,
    )
}

fn window() -> DiscoveryWindow {
    DiscoveryWindow::new(90, 3).expect("window")
}

fn finalized_clock() -> ChainClock {
    ChainClock::new(h(150), 92, 1_850_000_001_900)
}

fn tip(height: u8) -> ChainTip {
    ChainTip::new(h(height), u64::from(height))
}

fn clock(height: u8) -> ChainClock {
    ChainClock::new(h(height), u64::from(height), 1_850_000_001_900)
}

fn h(byte: u8) -> Hex32 {
    Hex32::from_bytes([byte; 32])
}
