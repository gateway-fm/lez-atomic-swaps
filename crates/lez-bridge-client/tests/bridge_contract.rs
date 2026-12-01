use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use jsonrpsee::{RpcModule, types::ErrorObjectOwned};
use lez_bridge_client::{
    BridgeClient, BridgeClientConfig, BridgeClientError, BridgeOperation,
    FinalizedWitnessedClaimPresence, FinalizedWitnessedClaimUnavailable,
    FinalizedWitnessedClaimUncertain, FinalizedWitnessedFundingPresence,
    FinalizedWitnessedInitializationPresence, MAX_RPC_BODY_BYTES,
    METHOD_CLASSIFY_FINALIZED_WITNESSED_CLAIM, METHOD_CLASSIFY_FINALIZED_WITNESSED_FUNDING,
    METHOD_CLASSIFY_FINALIZED_WITNESSED_INITIALIZATION, METHOD_COMPLETE_WITNESSED_CLAIM,
    METHOD_DESCRIBE_RUNTIME, METHOD_OBSERVE_CURRENT_CLOCK, METHOD_OBSERVE_ESCROW,
    METHOD_OBSERVE_FINALIZED_CLOCK, METHOD_OBSERVE_FINALIZED_WITNESSED_CLAIM,
    METHOD_OBSERVE_FINALIZED_WITNESSED_FUNDING, METHOD_OBSERVE_NATIVE_REFUND,
    METHOD_OBSERVE_REVEALING_CLAIM, METHOD_OBSERVE_WITNESSED_ESCROW, METHOD_PREPARE_NATIVE_ESCROW,
    METHOD_PREPARE_NATIVE_REFUND, METHOD_PREPARE_REVEALING_CLAIM, METHOD_PREPARE_WITNESSED_CLAIM,
    METHOD_PREPARE_WITNESSED_ESCROW, METHOD_SUBMIT_TRANSACTION,
    METHOD_SUPERSEDE_NATIVE_ESCROW_PREPARE, RUN_ID_HEADER, SIDECAR_ROLE_HEADER, SidecarCapability,
};
use lez_bridge_protocol::{
    AccountIds, AggregateBip340Signature, ChainClock, ChainPosition, ChainTip,
    ClassifyFinalizedWitnessedClaimResult, ClassifyFinalizedWitnessedFundingResult,
    ClassifyFinalizedWitnessedInitializationRequest,
    ClassifyFinalizedWitnessedInitializationResult, CompleteWitnessedClaimRequest,
    CompleteWitnessedClaimResult, DescribeRuntimeRequest, DescribeRuntimeResult, DiscoveryWindow,
    ErrorCode, ErrorMessage, EscrowMetadataFacts, EscrowObservationTarget, EscrowState,
    ExactMessageBytes, ExactTransactionBytes, FinalizedBlockIdentity, FinalizedWitnessedClaimFacts,
    FinalizedWitnessedFundingFacts, FinalizedWitnessedFundingObservationTarget,
    FinalizedWitnessedInitializationFacts, FundingFoundFacts, FundingObservation, Hex32,
    InitializationFoundFacts, InitializationObservation, MessageContext,
    NativeClaimInstructionFacts, NativeCustodyFacts, NativeEscrowAccountFacts,
    NativeEscrowAccountObservation, NativeEscrowStep, NativeEscrowTerms, NativeEscrowTermsInput,
    NativeFundInstructionFacts, NativeInitializeInstructionFacts, NativeRefundObservation,
    NativeRefundObservationTarget, ObserveCurrentClockRequest, ObserveCurrentClockResult,
    ObserveEscrowRequest, ObserveEscrowResult, ObserveFinalizedClockRequest,
    ObserveFinalizedClockResult, ObserveFinalizedWitnessedClaimRequest,
    ObserveFinalizedWitnessedClaimResult, ObserveFinalizedWitnessedFundingRequest,
    ObserveFinalizedWitnessedFundingResult, ObserveNativeRefundRequest, ObserveNativeRefundResult,
    ObserveRevealingClaimRequest, ObserveRevealingClaimResult, ObserveWitnessedEscrowRequest,
    ObserveWitnessedEscrowResult, ObservedTransactionFacts, Participant,
    PrepareNativeEscrowRequest, PrepareNativeEscrowResult, PrepareNativeRefundRequest,
    PrepareNativeRefundResult, PrepareRevealingClaimRequest, PrepareRevealingClaimResult,
    PrepareWitnessedClaimRequest, PrepareWitnessedClaimResult, PrepareWitnessedEscrowRequest,
    PrepareWitnessedEscrowResult, PreparedTransaction, PreparedWitnessedClaim, ProtocolErrorReply,
    RequestId, RevealingClaimFoundFacts, RevealingClaimObservation,
    RevealingClaimObservationTarget, RevealingPreimage, RunId, RuntimeCompatibility,
    RuntimeDescriptor, SubmissionOutcome, SubmitTransactionRequest, SubmitTransactionResult,
    SupersedeNativeEscrowPrepareRequest, SupersedeNativeEscrowPrepareResult, TransactionId,
    WitnessedClaimInstructionFacts, WitnessedEscrowMetadataFacts, WitnessedFundingFoundFacts,
    WitnessedFundingObservation, WitnessedInitializationFoundFacts,
    WitnessedInitializationObservation, WitnessedNativeEscrowTerms,
    WitnessedNativeEscrowTermsInput, WitnessedNativeInitializeInstructionFacts,
    lez_aggregate_signed_digest,
};
use secp256k1::{Keypair, Message, Secp256k1, SecretKey};
use serde_json::json;
use tower::ServiceBuilder;
use tower_http::validate_request::ValidateRequestHeaderLayer;

const MAKER_CAPABILITY: &str = "maker-capability-00000000000000000001";
const TAKER_CAPABILITY: &str = "taker-capability-00000000000000000001";
const TEST_RUN: &str = "rrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrr";
const MAX_TRANSACTION_BYTES: usize = 2_000_000;
/// The native token program id of LEZ v0.4.1: the asset program of every escrow.
const NATIVE_TOKEN_PROGRAM_ID: Hex32 = Hex32::from_bytes([0; 32]);
// Keep a wide scheduling margin so a loaded CI runner dispatches the request
// before the client deadline while the handler still cannot complete in time.
const TIMEOUT_TEST_CLIENT_DEADLINE: Duration = Duration::from_millis(100);
const TIMEOUT_TEST_SERVER_DELAY: Duration = Duration::from_millis(500);
const TIMEOUT_TEST_DRAIN: Duration = Duration::from_millis(520);

#[test]
fn v2_asset_operations_are_distinct_client_classifications() {
    let operations = [
        BridgeOperation::PrepareWitnessedAssetEscrowV2,
        BridgeOperation::ObserveWitnessedAssetEscrowV2,
        BridgeOperation::PrepareWitnessedAssetClaimV2,
        BridgeOperation::CompleteWitnessedAssetClaimV2,
        BridgeOperation::ObserveFinalizedWitnessedAssetClaimV2,
        BridgeOperation::PrepareWitnessedAssetRefundV2,
        BridgeOperation::ObserveWitnessedAssetRefundV2,
        BridgeOperation::ClassifyFinalizedWitnessedAssetInitializationV2,
        BridgeOperation::ClassifyFinalizedWitnessedAssetFundingV2,
        BridgeOperation::ClassifyFinalizedWitnessedAssetClaimV2,
    ];
    let names = operations.map(|operation| format!("{operation:?}"));
    assert_eq!(
        names
            .iter()
            .collect::<std::collections::BTreeSet<_>>()
            .len(),
        10
    );
}

#[derive(Clone, Copy, Debug, Default)]
enum Behavior {
    #[default]
    Happy,
    WrongEcho,
    UnknownDescribeField,
    TypedRemoteError,
    DuplicatePrepared,
    WrongSubmitId,
    SupersedeWrongEcho,
    SlowDescribe,
    SlowPrepare,
    SlowRefundPrepare,
    SlowRefundObserve,
    SlowSubmit,
    SlowPresence,
    MaximumPrepared,
    UnknownRefundField,
    MutatedFinalizedMetadata,
    FinalizedBeforeWindow,
    FinalizedAfterWindow,
    FinalizedTipHashDisagreement,
    MutatedFinalizedSignature,
    DifferentFinalizedSigningKey,
    MutatedFinalizedSignatureMessage,
    MutatedFinalizedFundingInstruction,
    MutatedFinalizedFundingMetadata,
    MutatedFinalizedFundingCustody,
    MutatedFinalizedFundingSigner,
    MutatedFinalizedFundingTransactionId,
    MutatedFinalizedFundingVisibility,
    MutatedFinalizedFundingPositionHeight,
    MutatedFinalizedFundingPositionHash,
    FinalizedFundingTipBeforeWindowEnd,
    PresenceNotFound,
    ClaimPresencePrefixFound,
    ClaimPresencePrefixUncertain,
    ClaimPresenceFullUncertain,
    ClaimPresencePrefixNotFound,
    FundingPresencePrefixFound,
    FundingPresencePrefixUncertain,
    FundingPresenceFullUncertain,
    FundingPresencePrefixAbsent,
    PresenceUnavailable,
    PresenceMovingTip,
    PresenceWrongWindow,
    FundingPresenceZeroTimestamp,
    InitializationPresenceAbsent,
    InitializationPresenceUncertain,
    InitializationPresencePrefixFound,
    InitializationPresencePrefixAbsent,
    InitializationPresencePrefixUncertain,
    MutatedFinalizedInitializationBytes,
    CurrentClockZeroTimestamp,
    CurrentClockZeroHash,
    CurrentClockWrongRuntime,
    /// The four tip observations report found facts of the one escrow account.
    EscrowFound,
    /// The shape of LEZ v0.2: the escrow state names a second account as its
    /// custody, and the custody facts are read from that second account.
    SplitEscrowAccounts,
    /// The escrow state names itself, but the custody facts are read from
    /// another account.
    CustodyAtAnotherAccount,
    /// The custody balance is reported under a program other than the native
    /// token program.
    NonNativeCustodyOwner,
    /// Found initialization facts whose escrow state names a second account
    /// as its custody.
    SplitInitializationStateAccount,
}

/// What a mock reports for the escrow account `escrow`: the account of the
/// escrow state, the custody account that state names, and the account the
/// custody facts are read from. On LEZ v0.4.1 the three are one account.
fn escrow_ids(behavior: Behavior, escrow: u8) -> (Hex32, Hex32, Hex32) {
    let escrow_id = hex32(escrow);
    let other = hex32(escrow + 1);
    match behavior {
        Behavior::SplitEscrowAccounts => (escrow_id, other, other),
        Behavior::CustodyAtAnotherAccount => (escrow_id, escrow_id, other),
        _ => (escrow_id, escrow_id, escrow_id),
    }
}

fn custody_owner(behavior: Behavior) -> Hex32 {
    if matches!(behavior, Behavior::NonNativeCustodyOwner) {
        hex32(6)
    } else {
        NATIVE_TOKEN_PROGRAM_ID
    }
}

/// Whether the tip observations report found facts rather than a pending lookup.
fn reports_found_escrow(behavior: Behavior) -> bool {
    matches!(
        behavior,
        Behavior::EscrowFound
            | Behavior::SplitEscrowAccounts
            | Behavior::CustodyAtAnotherAccount
            | Behavior::NonNativeCustodyOwner
            | Behavior::SplitInitializationStateAccount
    )
}

/// The account ids initialization facts carry: the escrow state account and
/// the custody account it names.
fn initialization_ids(behavior: Behavior, escrow: u8) -> (Hex32, Hex32) {
    if matches!(behavior, Behavior::SplitInitializationStateAccount) {
        (hex32(escrow), hex32(escrow + 1))
    } else {
        (hex32(escrow), hex32(escrow))
    }
}

fn observed_transaction(
    transaction_id: TransactionId,
    height: u64,
    signer: Hex32,
) -> ObservedTransactionFacts {
    ObservedTransactionFacts::new(
        transaction_id,
        ExactTransactionBytes::new(vec![77; 96]).unwrap(),
        ChainPosition::new(hex32(u8::try_from(height).unwrap()), height, 0),
        AccountIds::new(vec![signer]).unwrap(),
        true,
        true,
    )
}

#[derive(Clone, Debug)]
struct Fixture {
    runtime: RuntimeDescriptor,
    behavior: Behavior,
    calls: Arc<Mutex<BTreeMap<&'static str, usize>>>,
}

impl Fixture {
    fn record(&self, method: &'static str) {
        let mut calls = self.calls.lock().expect("call recorder");
        *calls.entry(method).or_default() += 1;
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
    handle: jsonrpsee::server::ServerHandle,
}

async fn spawn_sidecar(
    runtime: RuntimeDescriptor,
    capability: &'static str,
    behavior: Behavior,
) -> MockSidecar {
    let fixture = Fixture {
        runtime,
        behavior,
        calls: Arc::default(),
    };
    let authorization = format!("Bearer {capability}");
    let expected_role = match fixture.runtime.sidecar_role {
        Participant::Maker => "maker",
        Participant::Taker => "taker",
    };
    let auth = ServiceBuilder::new()
        .layer(
            ValidateRequestHeaderLayer::has_header_value("authorization", &authorization)
                .expect("valid authorization header name"),
        )
        .layer(
            ValidateRequestHeaderLayer::has_header_value(RUN_ID_HEADER, TEST_RUN)
                .expect("valid run header name"),
        )
        .layer(
            ValidateRequestHeaderLayer::has_header_value(SIDECAR_ROLE_HEADER, expected_role)
                .expect("valid role header name"),
        );
    let server_config = jsonrpsee::server::ServerConfig::builder()
        .max_request_body_size(MAX_RPC_BODY_BYTES)
        .max_response_body_size(MAX_RPC_BODY_BYTES)
        .build();
    let server = jsonrpsee::server::ServerBuilder::with_config(server_config)
        .set_http_middleware(auth)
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
        handle,
    }
}

fn register_methods(module: &mut RpcModule<Fixture>) {
    module
        .register_async_method(METHOD_DESCRIBE_RUNTIME, |params, fixture, _| async move {
            let request: DescribeRuntimeRequest = params.one()?;
            fixture.record(METHOD_DESCRIBE_RUNTIME);
            if matches!(fixture.behavior, Behavior::SlowDescribe) {
                tokio::time::sleep(TIMEOUT_TEST_SERVER_DELAY).await;
            }
            if matches!(fixture.behavior, Behavior::TypedRemoteError) {
                let reply = ProtocolErrorReply::new(
                    request.context,
                    ErrorCode::Unavailable,
                    ErrorMessage::new("secret-looking remote detail").expect("bounded message"),
                );
                return Err(ErrorObjectOwned::owned(
                    -32_010,
                    "LEZ bridge request failed",
                    Some(reply),
                ));
            }
            let context = response_context(&request.context, fixture.behavior);
            let result = DescribeRuntimeResult::new(context, fixture.runtime.clone());
            let mut value = serde_json::to_value(result).expect("serializable result");
            if matches!(fixture.behavior, Behavior::UnknownDescribeField) {
                value
                    .as_object_mut()
                    .expect("object result")
                    .insert("unexpected".to_owned(), json!(true));
            }
            Ok::<_, ErrorObjectOwned>(value)
        })
        .expect("describe method");
    module
        .register_method(METHOD_OBSERVE_CURRENT_CLOCK, |params, fixture, _| {
            let request: ObserveCurrentClockRequest = params.one()?;
            fixture.record(METHOD_OBSERVE_CURRENT_CLOCK);
            let runtime = if matches!(fixture.behavior, Behavior::CurrentClockWrongRuntime) {
                runtime(Participant::Taker, 99)
            } else {
                request.runtime
            };
            let timestamp_ms = if matches!(fixture.behavior, Behavior::CurrentClockZeroTimestamp) {
                0
            } else {
                1_850_000_000_071
            };
            let block_hash = if matches!(fixture.behavior, Behavior::CurrentClockZeroHash) {
                [0; 32]
            } else {
                [71; 32]
            };
            Ok::<_, ErrorObjectOwned>(ObserveCurrentClockResult::new(
                response_context(&request.context, fixture.behavior),
                runtime,
                ChainClock::new(Hex32::from_bytes(block_hash), 71, timestamp_ms),
            ))
        })
        .expect("observe current clock method");
    module
        .register_method(METHOD_OBSERVE_FINALIZED_CLOCK, |params, fixture, _| {
            let request: ObserveFinalizedClockRequest = params.one()?;
            fixture.record(METHOD_OBSERVE_FINALIZED_CLOCK);
            let runtime = if matches!(fixture.behavior, Behavior::CurrentClockWrongRuntime) {
                runtime(Participant::Taker, 99)
            } else {
                request.runtime
            };
            let timestamp_ms = if matches!(fixture.behavior, Behavior::CurrentClockZeroTimestamp) {
                0
            } else {
                1_850_000_000_070
            };
            let block_hash = if matches!(fixture.behavior, Behavior::CurrentClockZeroHash) {
                [0; 32]
            } else {
                [70; 32]
            };
            Ok::<_, ErrorObjectOwned>(ObserveFinalizedClockResult::new(
                response_context(&request.context, fixture.behavior),
                runtime,
                ChainClock::new(Hex32::from_bytes(block_hash), 70, timestamp_ms),
            ))
        })
        .expect("observe finalized clock method");
    register_existing_transaction_methods(module);
    register_refund_methods(module);
    register_submit_method(module);
    register_supersede_method(module);
}

#[tokio::test]
async fn supersede_prepare_echoes_the_superseded_pair_and_is_single_attempt() {
    let expected_runtime = runtime(Participant::Maker, 55);
    let run = RunId::new(TEST_RUN).expect("run id");
    let sidecar = spawn_sidecar(expected_runtime.clone(), MAKER_CAPABILITY, Behavior::Happy).await;
    let client = client(
        &sidecar.endpoint,
        MAKER_CAPABILITY,
        &run,
        expected_runtime.clone(),
        Duration::from_secs(1),
    );
    let request = SupersedeNativeEscrowPrepareRequest::new(
        context(&run, Participant::Maker, "supersede"),
        expected_runtime.clone(),
        txid(41),
        txid(42),
        NativeEscrowStep::Fund,
    );
    let result = client
        .supersede_native_escrow_prepare(request.clone())
        .await
        .expect("supersede");
    assert_eq!(result.superseded_initialization_transaction_id, txid(41));
    assert_eq!(result.superseded_funding_transaction_id, txid(42));
    assert_eq!((result.superseded_nonce, result.replanned_nonce), (12, 14));
    assert_eq!(result.replan_index, 1);
    assert_ne!(
        result.initialization.transaction_id,
        result.funding.transaction_id
    );
    assert!(matches!(
        client.supersede_native_escrow_prepare(request).await,
        Err(BridgeClientError::RequestIdReused {
            operation: BridgeOperation::SupersedeNativeEscrowPrepare
        })
    ));
    assert_eq!(
        sidecar
            .fixture
            .calls(METHOD_SUPERSEDE_NATIVE_ESCROW_PREPARE),
        1
    );
    sidecar.handle.stop().expect("stop");

    let wrong = spawn_sidecar(
        expected_runtime.clone(),
        MAKER_CAPABILITY,
        Behavior::SupersedeWrongEcho,
    )
    .await;
    let wrong_client = client_for(&wrong.endpoint, &run, expected_runtime.clone());
    assert!(matches!(
        wrong_client
            .supersede_native_escrow_prepare(SupersedeNativeEscrowPrepareRequest::new(
                context(&run, Participant::Maker, "supersede-wrong-echo"),
                expected_runtime,
                txid(41),
                txid(42),
                NativeEscrowStep::Fund,
            ))
            .await,
        Err(BridgeClientError::MalformedPreparedTransaction {
            operation: BridgeOperation::SupersedeNativeEscrowPrepare
        })
    ));
    wrong.handle.stop().expect("stop");
}

fn client_for(endpoint: &str, run: &RunId, runtime: RuntimeDescriptor) -> BridgeClient {
    client(
        endpoint,
        MAKER_CAPABILITY,
        run,
        runtime,
        Duration::from_secs(1),
    )
}

#[tokio::test]
async fn current_clock_is_runtime_bound_nonzero_and_single_attempt() {
    let expected_runtime = runtime(Participant::Maker, 55);
    let run = RunId::new(TEST_RUN).unwrap();
    for behavior in [
        Behavior::Happy,
        Behavior::CurrentClockZeroTimestamp,
        Behavior::CurrentClockZeroHash,
        Behavior::CurrentClockWrongRuntime,
    ] {
        let sidecar = spawn_sidecar(expected_runtime.clone(), MAKER_CAPABILITY, behavior).await;
        let observed = client(
            &sidecar.endpoint,
            MAKER_CAPABILITY,
            &run,
            expected_runtime.clone(),
            Duration::from_secs(1),
        )
        .observe_current_clock(ObserveCurrentClockRequest::new(
            context(&run, Participant::Maker, "observe-current-clock"),
            expected_runtime.clone(),
        ))
        .await;

        match behavior {
            Behavior::Happy => assert!(matches!(
                observed,
                Ok(ObserveCurrentClockResult {
                    clock: ChainClock {
                        height: 71,
                        timestamp_ms: 1_850_000_000_071,
                        ..
                    },
                    ..
                })
            )),
            Behavior::CurrentClockZeroTimestamp
            | Behavior::CurrentClockZeroHash
            | Behavior::CurrentClockWrongRuntime => {
                assert!(matches!(
                    observed,
                    Err(BridgeClientError::MalformedObservation {
                        operation: BridgeOperation::ObserveCurrentClock
                    })
                ));
            }
            _ => unreachable!(),
        }
        assert_eq!(sidecar.fixture.calls(METHOD_OBSERVE_CURRENT_CLOCK), 1);
        assert_eq!(sidecar.fixture.calls(METHOD_SUBMIT_TRANSACTION), 0);
    }
}

#[tokio::test]
async fn finalized_clock_is_read_only_single_attempt_and_validated() {
    let expected_runtime = runtime(Participant::Maker, 55);
    let run = RunId::new(TEST_RUN).unwrap();
    for behavior in [Behavior::Happy, Behavior::CurrentClockZeroHash] {
        let sidecar = spawn_sidecar(expected_runtime.clone(), MAKER_CAPABILITY, behavior).await;
        let observed = client(
            &sidecar.endpoint,
            MAKER_CAPABILITY,
            &run,
            expected_runtime.clone(),
            Duration::from_secs(1),
        )
        .observe_finalized_clock(ObserveFinalizedClockRequest::new(
            context(&run, Participant::Maker, "observe-finalized-clock"),
            expected_runtime.clone(),
        ))
        .await;
        match behavior {
            Behavior::Happy => assert!(matches!(
                observed,
                Ok(ObserveFinalizedClockResult {
                    clock: ChainClock { height: 70, .. },
                    ..
                })
            )),
            Behavior::CurrentClockZeroHash => assert!(matches!(
                observed,
                Err(BridgeClientError::MalformedObservation {
                    operation: BridgeOperation::ObserveFinalizedClock
                })
            )),
            _ => unreachable!(),
        }
        assert_eq!(sidecar.fixture.calls(METHOD_OBSERVE_FINALIZED_CLOCK), 1);
        assert_eq!(sidecar.fixture.calls(METHOD_SUBMIT_TRANSACTION), 0);
    }
}
fn register_existing_transaction_methods(module: &mut RpcModule<Fixture>) {
    register_witnessed_escrow_method(module);
    register_finalized_witnessed_funding_method(module);
    register_finalized_witnessed_funding_presence_method(module);
    register_finalized_witnessed_initialization_presence_method(module);
    register_finalized_witnessed_claim_method(module);
    register_finalized_witnessed_claim_presence_method(module);
    module
        .register_async_method(
            METHOD_PREPARE_NATIVE_ESCROW,
            |params, fixture, _| async move {
                let request: PrepareNativeEscrowRequest = params.one()?;
                fixture.record(METHOD_PREPARE_NATIVE_ESCROW);
                if matches!(fixture.behavior, Behavior::SlowPrepare) {
                    tokio::time::sleep(TIMEOUT_TEST_SERVER_DELAY).await;
                }
                let context = response_context(&request.context, fixture.behavior);
                let initialization = if matches!(fixture.behavior, Behavior::MaximumPrepared) {
                    prepared_sized(41, 11, MAX_TRANSACTION_BYTES)
                } else {
                    prepared(41, 11)
                };
                let funding = if matches!(fixture.behavior, Behavior::DuplicatePrepared) {
                    prepared(41, 11)
                } else if matches!(fixture.behavior, Behavior::MaximumPrepared) {
                    prepared_sized(42, 12, MAX_TRANSACTION_BYTES)
                } else {
                    prepared(42, 12)
                };
                Ok::<_, ErrorObjectOwned>(PrepareNativeEscrowResult::new(
                    context,
                    initialization,
                    funding,
                ))
            },
        )
        .expect("prepare escrow method");
    register_escrow_and_claim_methods(module);
}

fn register_escrow_and_claim_methods(module: &mut RpcModule<Fixture>) {
    module
        .register_method(METHOD_OBSERVE_ESCROW, |params, fixture, _| {
            let request: ObserveEscrowRequest = params.one()?;
            fixture.record(METHOD_OBSERVE_ESCROW);
            let (initialization, funding) = escrow_observations(&request, fixture.behavior);
            Ok::<_, ErrorObjectOwned>(ObserveEscrowResult::new(
                response_context(&request.context, fixture.behavior),
                tip(50),
                initialization,
                funding,
                tip(50),
            ))
        })
        .expect("observe escrow method");
    module
        .register_method(METHOD_PREPARE_REVEALING_CLAIM, |params, fixture, _| {
            let request: PrepareRevealingClaimRequest = params.one()?;
            fixture.record(METHOD_PREPARE_REVEALING_CLAIM);
            Ok::<_, ErrorObjectOwned>(PrepareRevealingClaimResult::new(
                response_context(&request.context, fixture.behavior),
                prepared(43, 13),
            ))
        })
        .expect("prepare claim method");
    module
        .register_method(METHOD_PREPARE_WITNESSED_CLAIM, |params, fixture, _| {
            let request: PrepareWitnessedClaimRequest = params.one()?;
            fixture.record(METHOD_PREPARE_WITNESSED_CLAIM);
            let exact_message_bytes = ExactMessageBytes::new(vec![55; 64]).unwrap();
            // The value the aggregate key signs in the runtime's zone.
            let message_hash = lez_aggregate_signed_digest(
                exact_message_bytes.as_slice(),
                &request.runtime.zone(),
                request.terms.aggregate_x_only_public_key().as_bytes(),
            );
            Ok::<_, ErrorObjectOwned>(PrepareWitnessedClaimResult::new(
                response_context(&request.context, fixture.behavior),
                PreparedWitnessedClaim::new(
                    request.context.request_id,
                    Hex32::from_bytes(message_hash),
                    exact_message_bytes,
                ),
            ))
        })
        .expect("prepare witnessed claim method");
    module
        .register_method(METHOD_COMPLETE_WITNESSED_CLAIM, |params, fixture, _| {
            let request: CompleteWitnessedClaimRequest = params.one()?;
            fixture.record(METHOD_COMPLETE_WITNESSED_CLAIM);
            Ok::<_, ErrorObjectOwned>(CompleteWitnessedClaimResult::new(
                response_context(&request.context, fixture.behavior),
                prepared(45, 15),
            ))
        })
        .expect("complete witnessed claim method");
    module
        .register_method(METHOD_OBSERVE_REVEALING_CLAIM, |params, fixture, _| {
            let request: ObserveRevealingClaimRequest = params.one()?;
            fixture.record(METHOD_OBSERVE_REVEALING_CLAIM);
            let result = ObserveRevealingClaimResult::new(
                response_context(&request.context, fixture.behavior),
                tip(51),
                revealing_claim_observation(&request, fixture.behavior),
                tip(51),
            );
            Ok::<_, ErrorObjectOwned>(serde_json::to_value(result).expect("serializable result"))
        })
        .expect("observe claim method");
}

fn escrow_target_ids(target: EscrowObservationTarget) -> (TransactionId, TransactionId) {
    match target {
        EscrowObservationTarget::Exact {
            initialization_transaction_id,
            funding_transaction_id,
        } => (initialization_transaction_id, funding_transaction_id),
        EscrowObservationTarget::DiscoverByTerms { .. } => (txid(120), txid(121)),
    }
}

fn escrow_observations(
    request: &ObserveEscrowRequest,
    behavior: Behavior,
) -> (InitializationObservation, FundingObservation) {
    if !reports_found_escrow(behavior) {
        return (
            InitializationObservation::UnknownOrPending,
            FundingObservation::UnknownOrPending,
        );
    }
    let terms = &request.terms;
    let program = request.runtime.escrow_program_id;
    let (initialization_id, funding_id) = escrow_target_ids(request.target);
    let (state, named_custody) = initialization_ids(behavior, 110);
    let initialization = InitializationObservation::found(InitializationFoundFacts::new(
        observed_transaction(initialization_id, 48, terms.depositor_account_id()),
        NativeInitializeInstructionFacts::new(
            program,
            AccountIds::new(vec![
                state,
                named_custody,
                terms.depositor_account_id(),
                terms.claimant_account_id(),
            ])
            .unwrap(),
            terms.clone(),
        ),
        EscrowMetadataFacts::from_native_terms(
            state,
            program,
            named_custody,
            terms,
            EscrowState::Funded,
        ),
    ));
    let (state, named_custody, custody_account) = escrow_ids(behavior, 110);
    let funding = FundingObservation::found(FundingFoundFacts::new(
        observed_transaction(funding_id, 49, terms.depositor_account_id()),
        NativeFundInstructionFacts::new(
            program,
            AccountIds::new(vec![state, named_custody, terms.depositor_account_id()]).unwrap(),
            terms.swap_id(),
        ),
        EscrowMetadataFacts::from_native_terms(
            state,
            program,
            named_custody,
            terms,
            EscrowState::Funded,
        ),
        NativeCustodyFacts::new(
            custody_account,
            custody_owner(behavior),
            terms.amount().as_u128(),
        ),
    ));
    (initialization, funding)
}

fn witnessed_escrow_observations(
    request: &ObserveWitnessedEscrowRequest,
    behavior: Behavior,
) -> (
    WitnessedInitializationObservation,
    WitnessedFundingObservation,
) {
    if !reports_found_escrow(behavior) {
        return (
            WitnessedInitializationObservation::UnknownOrPending,
            WitnessedFundingObservation::UnknownOrPending,
        );
    }
    let terms = &request.terms;
    let program = request.runtime.escrow_program_id;
    let (initialization_id, funding_id) = escrow_target_ids(request.target);
    let (state, named_custody) = initialization_ids(behavior, 112);
    let initialization =
        WitnessedInitializationObservation::found(WitnessedInitializationFoundFacts::new(
            observed_transaction(initialization_id, 50, terms.depositor_account_id()),
            WitnessedNativeInitializeInstructionFacts::new(
                program,
                AccountIds::new(vec![
                    state,
                    named_custody,
                    terms.depositor_account_id(),
                    terms.claimant_account_id(),
                    terms.aggregate_authority_account_id(),
                ])
                .unwrap(),
                terms.clone(),
            ),
            WitnessedEscrowMetadataFacts::from_witnessed_native_terms(
                state,
                program,
                named_custody,
                terms,
                EscrowState::Funded,
            ),
        ));
    let (state, named_custody, custody_account) = escrow_ids(behavior, 112);
    let funding = WitnessedFundingObservation::found(WitnessedFundingFoundFacts::new(
        observed_transaction(funding_id, 51, terms.depositor_account_id()),
        NativeFundInstructionFacts::new(
            program,
            AccountIds::new(vec![state, named_custody, terms.depositor_account_id()]).unwrap(),
            terms.swap_id(),
        ),
        WitnessedEscrowMetadataFacts::from_witnessed_native_terms(
            state,
            program,
            named_custody,
            terms,
            EscrowState::Funded,
        ),
        NativeCustodyFacts::new(
            custody_account,
            custody_owner(behavior),
            terms.amount().as_u128(),
        ),
    ));
    (initialization, funding)
}

fn revealing_claim_observation(
    request: &ObserveRevealingClaimRequest,
    behavior: Behavior,
) -> RevealingClaimObservation {
    if !reports_found_escrow(behavior) {
        return RevealingClaimObservation::UnknownOrPending;
    }
    let terms = &request.terms;
    let program = request.runtime.escrow_program_id;
    let claim_id = match request.target {
        RevealingClaimObservationTarget::Exact {
            claim_transaction_id,
        } => claim_transaction_id,
        RevealingClaimObservationTarget::DiscoverByTerms { .. } => txid(122),
    };
    let (state, named_custody, custody_account) = escrow_ids(behavior, 114);
    RevealingClaimObservation::found(RevealingClaimFoundFacts::new(
        observed_transaction(claim_id, 51, terms.claimant_account_id()),
        NativeClaimInstructionFacts::new(
            program,
            AccountIds::new(vec![state, named_custody, terms.claimant_account_id()]).unwrap(),
            terms.swap_id(),
            RevealingPreimage::new([7; 32]),
        ),
        EscrowMetadataFacts::from_native_terms(
            state,
            program,
            named_custody,
            terms,
            EscrowState::Claimed,
        ),
        NativeCustodyFacts::new(custody_account, custody_owner(behavior), 0),
    ))
}

fn native_escrow_account_observation(
    request: &ObserveNativeRefundRequest,
    behavior: Behavior,
) -> NativeEscrowAccountObservation {
    if !reports_found_escrow(behavior) {
        return NativeEscrowAccountObservation::Absent;
    }
    let terms = request
        .terms
        .hashlock()
        .expect("the refund fixtures use hashlock terms");
    let (state, named_custody, custody_account) = escrow_ids(behavior, 116);
    NativeEscrowAccountObservation::found(NativeEscrowAccountFacts::new(
        EscrowMetadataFacts::from_native_terms(
            state,
            request.runtime.escrow_program_id,
            named_custody,
            terms,
            EscrowState::Funded,
        ),
        NativeCustodyFacts::new(
            custody_account,
            custody_owner(behavior),
            terms.amount().as_u128(),
        ),
    ))
}

fn register_finalized_witnessed_initialization_presence_method(module: &mut RpcModule<Fixture>) {
    module
        .register_method(
            METHOD_CLASSIFY_FINALIZED_WITNESSED_INITIALIZATION,
            |params, fixture, _| {
                let request: ClassifyFinalizedWitnessedInitializationRequest = params.one()?;
                fixture.record(METHOD_CLASSIFY_FINALIZED_WITNESSED_INITIALIZATION);
                let (metadata_id, named_custody_id, custody_id) = escrow_ids(fixture.behavior, 96);
                let exact_bytes = if matches!(
                    fixture.behavior,
                    Behavior::MutatedFinalizedInitializationBytes
                ) {
                    ExactTransactionBytes::new(vec![98; 128]).unwrap()
                } else {
                    request.initialization.exact_bytes.clone()
                };
                let facts = FinalizedWitnessedInitializationFacts::new(
                    ObservedTransactionFacts::new(
                        request.initialization.transaction_id,
                        exact_bytes,
                        ChainPosition::new(Hex32::from_bytes([99; 32]), 60, 0),
                        AccountIds::new(vec![request.terms.depositor_account_id()]).unwrap(),
                        true,
                        true,
                    ),
                    WitnessedNativeInitializeInstructionFacts::new(
                        request.runtime.escrow_program_id,
                        AccountIds::new(vec![
                            metadata_id,
                            named_custody_id,
                            request.terms.depositor_account_id(),
                            request.terms.claimant_account_id(),
                            request.terms.aggregate_authority_account_id(),
                        ])
                        .unwrap(),
                        request.terms.clone(),
                    ),
                    FinalizedBlockIdentity::new(60, Hex32::from_bytes([99; 32]), 1_850_000_000_060),
                    WitnessedEscrowMetadataFacts::from_witnessed_native_terms(
                        metadata_id,
                        request.runtime.escrow_program_id,
                        named_custody_id,
                        &request.terms,
                        EscrowState::Empty,
                    ),
                    NativeCustodyFacts::new(custody_id, custody_owner(fixture.behavior), 0),
                );
                let clock = ChainClock::new(Hex32::from_bytes([100; 32]), 61, 1_850_000_000_061);
                let scanned_window = if matches!(
                    fixture.behavior,
                    Behavior::InitializationPresencePrefixFound
                        | Behavior::InitializationPresencePrefixAbsent
                        | Behavior::InitializationPresencePrefixUncertain
                ) {
                    DiscoveryWindow::new(request.window.start_height(), 1).unwrap()
                } else {
                    request.window
                };
                let result = match fixture.behavior {
                    Behavior::InitializationPresenceAbsent
                    | Behavior::InitializationPresencePrefixAbsent => {
                        ClassifyFinalizedWitnessedInitializationResult::absent(
                            response_context(&request.context, fixture.behavior),
                            clock,
                            scanned_window,
                        )
                    }
                    Behavior::InitializationPresenceUncertain
                    | Behavior::InitializationPresencePrefixUncertain => {
                        ClassifyFinalizedWitnessedInitializationResult::uncertain(
                            response_context(&request.context, fixture.behavior),
                            clock,
                            scanned_window,
                        )
                    }
                    _ => ClassifyFinalizedWitnessedInitializationResult::found(
                        response_context(&request.context, fixture.behavior),
                        clock,
                        scanned_window,
                        facts,
                    ),
                };
                Ok::<_, ErrorObjectOwned>(result)
            },
        )
        .expect("classify finalized witnessed initialization method");
}

fn finalized_witnessed_funding_block_id(
    request: &ObserveFinalizedWitnessedFundingRequest,
    behavior: Behavior,
) -> u64 {
    match behavior {
        Behavior::FinalizedBeforeWindow => request.window.start_height() - 1,
        Behavior::FinalizedAfterWindow => {
            request.window.start_height() + u64::from(request.window.max_blocks())
        }
        _ => request.window.start_height(),
    }
}

fn finalized_witnessed_funding_transaction(
    request: &ObserveFinalizedWitnessedFundingRequest,
    behavior: Behavior,
    block_id: u64,
) -> ObservedTransactionFacts {
    let transaction_id = if matches!(behavior, Behavior::MutatedFinalizedFundingTransactionId) {
        txid(99)
    } else {
        match request.target {
            FinalizedWitnessedFundingObservationTarget::Exact {
                funding_transaction_id,
            } => funding_transaction_id,
            FinalizedWitnessedFundingObservationTarget::DiscoverByTerms => txid(90),
        }
    };
    let signer = if matches!(behavior, Behavior::MutatedFinalizedFundingSigner) {
        request.terms.claimant_account_id()
    } else {
        request.terms.depositor_account_id()
    };
    let position_height = if matches!(behavior, Behavior::MutatedFinalizedFundingPositionHeight) {
        block_id + 1
    } else {
        block_id
    };
    let position_hash = if matches!(behavior, Behavior::MutatedFinalizedFundingPositionHash) {
        Hex32::from_bytes([94; 32])
    } else {
        Hex32::from_bytes([93; 32])
    };
    ObservedTransactionFacts::new(
        transaction_id,
        ExactTransactionBytes::new(vec![90; 128]).unwrap(),
        ChainPosition::new(position_hash, position_height, 0),
        AccountIds::new(vec![signer]).unwrap(),
        !matches!(behavior, Behavior::MutatedFinalizedFundingVisibility),
        true,
    )
}

fn finalized_witnessed_funding_escrow_facts(
    request: &ObserveFinalizedWitnessedFundingRequest,
    behavior: Behavior,
) -> (
    NativeFundInstructionFacts,
    WitnessedEscrowMetadataFacts,
    NativeCustodyFacts,
) {
    let (metadata_id, named_custody_id, custody_id) = escrow_ids(behavior, 91);
    let instruction_program = if matches!(behavior, Behavior::MutatedFinalizedFundingInstruction) {
        Hex32::from_bytes([94; 32])
    } else {
        request.runtime.escrow_program_id
    };
    let instruction = NativeFundInstructionFacts::new(
        instruction_program,
        AccountIds::new(vec![
            metadata_id,
            named_custody_id,
            request.terms.depositor_account_id(),
        ])
        .unwrap(),
        request.terms.swap_id(),
    );
    let metadata_status = if matches!(behavior, Behavior::MutatedFinalizedFundingMetadata) {
        EscrowState::Claimed
    } else {
        EscrowState::Funded
    };
    let metadata = WitnessedEscrowMetadataFacts::from_witnessed_native_terms(
        metadata_id,
        request.runtime.escrow_program_id,
        named_custody_id,
        &request.terms,
        metadata_status,
    );
    let custody_balance = if matches!(behavior, Behavior::MutatedFinalizedFundingCustody) {
        0
    } else {
        request.terms.amount().as_u128()
    };
    let custody = NativeCustodyFacts::new(custody_id, custody_owner(behavior), custody_balance);
    (instruction, metadata, custody)
}

fn finalized_witnessed_funding_result(
    request: &ObserveFinalizedWitnessedFundingRequest,
    behavior: Behavior,
) -> ObserveFinalizedWitnessedFundingResult {
    let block_id = finalized_witnessed_funding_block_id(request, behavior);
    let transaction = finalized_witnessed_funding_transaction(request, behavior, block_id);
    let (instruction, metadata, custody) =
        finalized_witnessed_funding_escrow_facts(request, behavior);
    let (finalized_hash, finalized_height) = match behavior {
        Behavior::FinalizedTipHashDisagreement => (Hex32::from_bytes([95; 32]), block_id),
        Behavior::FinalizedFundingTipBeforeWindowEnd => (Hex32::from_bytes([93; 32]), block_id),
        _ => (
            Hex32::from_bytes([95; 32]),
            request.window.start_height() + u64::from(request.window.max_blocks()),
        ),
    };
    ObserveFinalizedWitnessedFundingResult::new(
        response_context(&request.context, behavior),
        ChainTip::new(finalized_hash, finalized_height),
        FinalizedWitnessedFundingFacts::new(
            transaction,
            instruction,
            FinalizedBlockIdentity::new(block_id, Hex32::from_bytes([93; 32]), 1_850_000_000_050),
            metadata,
            custody,
        ),
    )
}

fn register_finalized_witnessed_funding_method(module: &mut RpcModule<Fixture>) {
    module
        .register_method(
            METHOD_OBSERVE_FINALIZED_WITNESSED_FUNDING,
            |params, fixture, _| {
                let request: ObserveFinalizedWitnessedFundingRequest = params.one()?;
                fixture.record(METHOD_OBSERVE_FINALIZED_WITNESSED_FUNDING);
                Ok::<_, ErrorObjectOwned>(finalized_witnessed_funding_result(
                    &request,
                    fixture.behavior,
                ))
            },
        )
        .expect("observe finalized witnessed funding method");
}

fn register_finalized_witnessed_funding_presence_method(module: &mut RpcModule<Fixture>) {
    module
        .register_async_method(
            METHOD_CLASSIFY_FINALIZED_WITNESSED_FUNDING,
            |params, fixture, _| async move {
                let request: ObserveFinalizedWitnessedFundingRequest = params.one()?;
                fixture.record(METHOD_CLASSIFY_FINALIZED_WITNESSED_FUNDING);
                if matches!(fixture.behavior, Behavior::SlowPresence) {
                    tokio::time::sleep(TIMEOUT_TEST_SERVER_DELAY).await;
                }
                if matches!(fixture.behavior, Behavior::PresenceUnavailable) {
                    return Err(typed_remote_error(request.context));
                }
                if matches!(fixture.behavior, Behavior::PresenceMovingTip) {
                    return Err(ErrorObjectOwned::owned(
                        -32_010,
                        "LEZ bridge request failed",
                        Some(ProtocolErrorReply::new(
                            request.context,
                            ErrorCode::MovingTip,
                            ErrorMessage::new("stable finalized tip moved").unwrap(),
                        )),
                    ));
                }
                let observed = finalized_witnessed_funding_result(&request, fixture.behavior);
                let scanned_window = if matches!(fixture.behavior, Behavior::PresenceWrongWindow) {
                    DiscoveryWindow::new(request.window.start_height() + 1, 1).unwrap()
                } else if matches!(
                    fixture.behavior,
                    Behavior::FundingPresencePrefixFound
                        | Behavior::FundingPresencePrefixUncertain
                        | Behavior::FundingPresencePrefixAbsent
                ) {
                    DiscoveryWindow::new(request.window.start_height(), 1).unwrap()
                } else {
                    request.window
                };
                let finalized_clock = ChainClock::new(
                    observed.finalized_tip.block_hash,
                    observed.finalized_tip.height,
                    if matches!(fixture.behavior, Behavior::FundingPresenceZeroTimestamp) {
                        0
                    } else {
                        1_850_000_000_062
                    },
                );
                let result = if matches!(
                    fixture.behavior,
                    Behavior::FundingPresencePrefixUncertain
                        | Behavior::FundingPresenceFullUncertain
                ) {
                    ClassifyFinalizedWitnessedFundingResult::uncertain(
                        observed.context,
                        finalized_clock,
                        scanned_window,
                    )
                } else if matches!(
                    fixture.behavior,
                    Behavior::PresenceNotFound | Behavior::FundingPresencePrefixAbsent
                ) {
                    ClassifyFinalizedWitnessedFundingResult::absent(
                        observed.context,
                        finalized_clock,
                        scanned_window,
                    )
                } else {
                    ClassifyFinalizedWitnessedFundingResult::found(
                        observed.context,
                        finalized_clock,
                        scanned_window,
                        observed.funding,
                    )
                };
                Ok::<_, ErrorObjectOwned>(result)
            },
        )
        .expect("classify finalized witnessed funding method");
}

fn register_finalized_witnessed_claim_method(module: &mut RpcModule<Fixture>) {
    module
        .register_method(
            METHOD_OBSERVE_FINALIZED_WITNESSED_CLAIM,
            |params, fixture, _| {
                let request: ObserveFinalizedWitnessedClaimRequest = params.one()?;
                fixture.record(METHOD_OBSERVE_FINALIZED_WITNESSED_CLAIM);
                Ok::<_, ErrorObjectOwned>(finalized_witnessed_claim_result(
                    &request,
                    fixture.behavior,
                ))
            },
        )
        .expect("observe finalized witnessed claim method");
}

fn finalized_witnessed_claim_result(
    request: &ObserveFinalizedWitnessedClaimRequest,
    behavior: Behavior,
) -> ObserveFinalizedWitnessedClaimResult {
    let prepared = prepared(45, 15);
    let block_id = match behavior {
        Behavior::FinalizedBeforeWindow => request.window.start_height() - 1,
        Behavior::FinalizedAfterWindow => {
            request.window.start_height() + u64::from(request.window.max_blocks())
        }
        _ => request.window.start_height(),
    };
    let transaction = lez_bridge_protocol::ObservedTransactionFacts::new(
        prepared.transaction_id,
        prepared.exact_bytes,
        ChainPosition::new(Hex32::from_bytes([80; 32]), block_id, 0),
        AccountIds::new(vec![request.terms.aggregate_authority_account_id()]).unwrap(),
        true,
        true,
    );
    let (metadata_id, named_custody_id, custody_id) = escrow_ids(behavior, 82);
    let mut metadata = WitnessedEscrowMetadataFacts::from_witnessed_native_terms(
        metadata_id,
        request.runtime.escrow_program_id,
        named_custody_id,
        &request.terms,
        EscrowState::Claimed,
    );
    if matches!(behavior, Behavior::MutatedFinalizedMetadata) {
        metadata.status = EscrowState::Funded;
    }
    let custody = NativeCustodyFacts::new(custody_id, custody_owner(behavior), 0);
    let aggregate_signature = finalized_signature(request, behavior);
    let finalized_height = if matches!(behavior, Behavior::FinalizedTipHashDisagreement) {
        block_id
    } else {
        61
    };
    ObserveFinalizedWitnessedClaimResult::new(
        response_context(&request.context, behavior),
        ChainTip::new(Hex32::from_bytes([81; 32]), finalized_height),
        FinalizedWitnessedClaimFacts::new(
            transaction,
            WitnessedClaimInstructionFacts::new(
                request.runtime.escrow_program_id,
                AccountIds::new(vec![
                    metadata_id,
                    named_custody_id,
                    request.terms.claimant_account_id(),
                    request.terms.aggregate_authority_account_id(),
                ])
                .unwrap(),
                request.terms.swap_id(),
                request.terms.claimant_account_id(),
                request.terms.aggregate_authority_account_id(),
                request.claim.clone(),
            ),
            aggregate_signature,
            FinalizedBlockIdentity::new(block_id, Hex32::from_bytes([80; 32]), 1_850_000_000_060),
            metadata,
            custody,
        ),
    )
}

fn register_finalized_witnessed_claim_presence_method(module: &mut RpcModule<Fixture>) {
    module
        .register_async_method(
            METHOD_CLASSIFY_FINALIZED_WITNESSED_CLAIM,
            |params, fixture, _| async move {
                let request: ObserveFinalizedWitnessedClaimRequest = params.one()?;
                fixture.record(METHOD_CLASSIFY_FINALIZED_WITNESSED_CLAIM);
                if matches!(fixture.behavior, Behavior::SlowPresence) {
                    tokio::time::sleep(TIMEOUT_TEST_SERVER_DELAY).await;
                }
                if matches!(fixture.behavior, Behavior::PresenceUnavailable) {
                    return Err(typed_remote_error(request.context));
                }
                if matches!(fixture.behavior, Behavior::PresenceMovingTip) {
                    return Err(ErrorObjectOwned::owned(
                        -32_010,
                        "LEZ bridge request failed",
                        Some(ProtocolErrorReply::new(
                            request.context,
                            ErrorCode::MovingTip,
                            ErrorMessage::new("stable finalized tip moved").unwrap(),
                        )),
                    ));
                }
                let observed = finalized_witnessed_claim_result(&request, fixture.behavior);
                let scanned_window = if matches!(fixture.behavior, Behavior::PresenceWrongWindow) {
                    DiscoveryWindow::new(request.window.start_height() + 1, 1).unwrap()
                } else if matches!(
                    fixture.behavior,
                    Behavior::ClaimPresencePrefixFound
                        | Behavior::ClaimPresencePrefixUncertain
                        | Behavior::ClaimPresencePrefixNotFound
                ) {
                    DiscoveryWindow::new(request.window.start_height(), 1).unwrap()
                } else {
                    request.window
                };
                let result = if matches!(
                    fixture.behavior,
                    Behavior::ClaimPresencePrefixUncertain | Behavior::ClaimPresenceFullUncertain
                ) {
                    ClassifyFinalizedWitnessedClaimResult::uncertain(
                        observed.context,
                        observed.finalized_tip,
                        scanned_window,
                    )
                } else if matches!(
                    fixture.behavior,
                    Behavior::PresenceNotFound | Behavior::ClaimPresencePrefixNotFound
                ) {
                    ClassifyFinalizedWitnessedClaimResult::not_found(
                        observed.context,
                        observed.finalized_tip,
                        scanned_window,
                    )
                } else {
                    ClassifyFinalizedWitnessedClaimResult::present_exact(
                        observed.context,
                        observed.finalized_tip,
                        scanned_window,
                        observed.claim,
                    )
                };
                Ok::<_, ErrorObjectOwned>(result)
            },
        )
        .expect("classify finalized witnessed claim method");
}

fn finalized_signature(
    request: &ObserveFinalizedWitnessedClaimRequest,
    behavior: Behavior,
) -> AggregateBip340Signature {
    let secret_byte = if matches!(behavior, Behavior::DifferentFinalizedSigningKey) {
        12
    } else {
        11
    };
    let digest = if matches!(behavior, Behavior::MutatedFinalizedSignatureMessage) {
        [99; 32]
    } else {
        *request.claim.message_hash.as_bytes()
    };
    let secp = Secp256k1::new();
    let secret = SecretKey::from_slice(&[secret_byte; 32]).expect("fixture secret");
    let keypair = Keypair::from_secret_key(&secp, &secret);
    let mut signature = secp
        .sign_schnorr_no_aux_rand(&Message::from_digest(digest), &keypair)
        .serialize();
    if matches!(behavior, Behavior::MutatedFinalizedSignature) {
        signature[0] ^= 1;
    }
    AggregateBip340Signature::from_bytes(signature)
}

fn register_witnessed_escrow_method(module: &mut RpcModule<Fixture>) {
    module
        .register_method(METHOD_PREPARE_WITNESSED_ESCROW, |params, fixture, _| {
            let request: PrepareWitnessedEscrowRequest = params.one()?;
            fixture.record(METHOD_PREPARE_WITNESSED_ESCROW);
            Ok::<_, ErrorObjectOwned>(PrepareWitnessedEscrowResult::new(
                response_context(&request.context, fixture.behavior),
                prepared(46, 16),
                prepared(47, 17),
            ))
        })
        .expect("prepare witnessed escrow method");
    module
        .register_method(METHOD_OBSERVE_WITNESSED_ESCROW, |params, fixture, _| {
            let request: ObserveWitnessedEscrowRequest = params.one()?;
            fixture.record(METHOD_OBSERVE_WITNESSED_ESCROW);
            let (initialization, funding) =
                witnessed_escrow_observations(&request, fixture.behavior);
            Ok::<_, ErrorObjectOwned>(ObserveWitnessedEscrowResult::new(
                response_context(&request.context, fixture.behavior),
                tip(52),
                initialization,
                funding,
                tip(52),
            ))
        })
        .expect("observe witnessed escrow method");
}

fn register_refund_methods(module: &mut RpcModule<Fixture>) {
    module
        .register_async_method(
            METHOD_PREPARE_NATIVE_REFUND,
            |params, fixture, _| async move {
                let request: PrepareNativeRefundRequest = params.one()?;
                fixture.record(METHOD_PREPARE_NATIVE_REFUND);
                if matches!(fixture.behavior, Behavior::SlowRefundPrepare) {
                    tokio::time::sleep(TIMEOUT_TEST_SERVER_DELAY).await;
                }
                if matches!(fixture.behavior, Behavior::TypedRemoteError) {
                    return Err(typed_remote_error(request.context));
                }
                let result = PrepareNativeRefundResult::new(
                    response_context(&request.context, fixture.behavior),
                    if matches!(fixture.behavior, Behavior::MaximumPrepared) {
                        prepared_sized(44, 14, MAX_TRANSACTION_BYTES)
                    } else {
                        prepared(44, 14)
                    },
                );
                Ok::<_, ErrorObjectOwned>(result)
            },
        )
        .expect("prepare refund method");
    module
        .register_async_method(
            METHOD_OBSERVE_NATIVE_REFUND,
            |params, fixture, _| async move {
                let request: ObserveNativeRefundRequest = params.one()?;
                fixture.record(METHOD_OBSERVE_NATIVE_REFUND);
                if matches!(fixture.behavior, Behavior::SlowRefundObserve) {
                    tokio::time::sleep(TIMEOUT_TEST_SERVER_DELAY).await;
                }
                if matches!(fixture.behavior, Behavior::TypedRemoteError) {
                    return Err(typed_remote_error(request.context));
                }
                let result = ObserveNativeRefundResult::new(
                    response_context(&request.context, fixture.behavior),
                    clock(52),
                    native_escrow_account_observation(&request, fixture.behavior),
                    NativeRefundObservation::UnknownOrPending,
                    clock(52),
                );
                let mut value = serde_json::to_value(result).expect("serializable result");
                if matches!(fixture.behavior, Behavior::UnknownRefundField) {
                    value
                        .as_object_mut()
                        .expect("object result")
                        .insert("unexpected".to_owned(), json!(true));
                }
                Ok::<_, ErrorObjectOwned>(value)
            },
        )
        .expect("observe refund method");
}

fn typed_remote_error(context: MessageContext) -> ErrorObjectOwned {
    ErrorObjectOwned::owned(
        -32_010,
        "LEZ bridge request failed",
        Some(ProtocolErrorReply::new(
            context,
            ErrorCode::Unavailable,
            ErrorMessage::new("secret-looking remote detail").expect("bounded message"),
        )),
    )
}

fn register_supersede_method(module: &mut RpcModule<Fixture>) {
    module
        .register_method(
            METHOD_SUPERSEDE_NATIVE_ESCROW_PREPARE,
            |params, fixture, _| {
                let request: SupersedeNativeEscrowPrepareRequest = params.one()?;
                fixture.record(METHOD_SUPERSEDE_NATIVE_ESCROW_PREPARE);
                let superseded_funding = if matches!(fixture.behavior, Behavior::SupersedeWrongEcho)
                {
                    txid(98)
                } else {
                    request.superseded_funding_transaction_id
                };
                Ok::<_, ErrorObjectOwned>(SupersedeNativeEscrowPrepareResult::new(
                    response_context(&request.context, fixture.behavior),
                    request.superseded_initialization_transaction_id,
                    superseded_funding,
                    12,
                    14,
                    1,
                    prepared(41, 11),
                    prepared(48, 18),
                ))
            },
        )
        .expect("supersede method");
}

fn register_submit_method(module: &mut RpcModule<Fixture>) {
    module
        .register_async_method(METHOD_SUBMIT_TRANSACTION, |params, fixture, _| async move {
            let request: SubmitTransactionRequest = params.one()?;
            fixture.record(METHOD_SUBMIT_TRANSACTION);
            if matches!(fixture.behavior, Behavior::SlowSubmit) {
                tokio::time::sleep(TIMEOUT_TEST_SERVER_DELAY).await;
            }
            let transaction_id = if matches!(fixture.behavior, Behavior::WrongSubmitId) {
                txid(99)
            } else {
                request.transaction.transaction_id
            };
            Ok::<_, ErrorObjectOwned>(SubmitTransactionResult::new(
                response_context(&request.context, fixture.behavior),
                transaction_id,
                SubmissionOutcome::Accepted,
            ))
        })
        .expect("submit method");
}

fn response_context(context: &MessageContext, behavior: Behavior) -> MessageContext {
    if matches!(behavior, Behavior::WrongEcho) {
        MessageContext::new(
            context.run_id.clone(),
            RequestId::new("wrong-response-id").expect("request id"),
            context.sidecar_role,
        )
    } else {
        context.clone()
    }
}

fn hex32(byte: u8) -> Hex32 {
    Hex32::from_bytes([byte; 32])
}

fn txid(byte: u8) -> TransactionId {
    TransactionId::from_bytes([byte; 32])
}

fn prepared(id: u8, body: u8) -> PreparedTransaction {
    prepared_sized(id, body, 64)
}

fn prepared_sized(id: u8, body: u8, size: usize) -> PreparedTransaction {
    PreparedTransaction::new(
        txid(id),
        ExactTransactionBytes::new(vec![body; size]).expect("bounded transaction"),
    )
}

fn tip(byte: u8) -> ChainTip {
    ChainTip::new(hex32(byte), u64::from(byte))
}

fn clock(byte: u8) -> ChainClock {
    ChainClock::new(
        hex32(byte),
        u64::from(byte),
        1_800_000_000_000 + u64::from(byte),
    )
}

fn runtime(role: Participant, byte: u8) -> RuntimeDescriptor {
    RuntimeDescriptor::new(
        role,
        RuntimeCompatibility::LeeV0_4_1,
        hex32(byte),
        hex32(byte + 1),
        hex32(byte + 2),
        hex32(byte + 3),
        hex32(byte + 4),
    )
}

fn terms() -> NativeEscrowTerms {
    NativeEscrowTerms::new(NativeEscrowTermsInput {
        swap_id: hex32(1),
        terms_hash: hex32(2),
        secret_digest: hex32(3),
        depositor: Participant::Maker,
        depositor_account_id: hex32(4),
        claimant: Participant::Taker,
        claimant_account_id: hex32(5),
        amount: 10,
        refund_at_ms: 1_800_000_000_000,
        authenticated_transfer_program_id: NATIVE_TOKEN_PROGRAM_ID,
    })
    .expect("valid terms")
}

fn witnessed_terms(runtime: &RuntimeDescriptor) -> WitnessedNativeEscrowTerms {
    WitnessedNativeEscrowTerms::new(WitnessedNativeEscrowTermsInput {
        swap_id: hex32(7),
        terms_hash: hex32(8),
        depositor: Participant::Taker,
        depositor_account_id: hex32(9),
        claimant: Participant::Maker,
        claimant_account_id: runtime.signer_account_id,
        aggregate_authority_account_id: hex32(10),
        aggregate_x_only_public_key: aggregate_x_only_public_key(11),
        amount: 20,
        refund_at_ms: 1_800_000_000_001,
        authenticated_transfer_program_id: NATIVE_TOKEN_PROGRAM_ID,
    })
    .expect("valid witnessed terms")
}

fn aggregate_x_only_public_key(secret_byte: u8) -> Hex32 {
    let secp = Secp256k1::new();
    let secret = SecretKey::from_slice(&[secret_byte; 32]).expect("fixture secret");
    let keypair = Keypair::from_secret_key(&secp, &secret);
    Hex32::from_bytes(keypair.x_only_public_key().0.serialize())
}

fn witnessed_deposit_terms(runtime: &RuntimeDescriptor) -> WitnessedNativeEscrowTerms {
    WitnessedNativeEscrowTerms::new(WitnessedNativeEscrowTermsInput {
        swap_id: hex32(17),
        terms_hash: hex32(18),
        depositor: Participant::Maker,
        depositor_account_id: runtime.signer_account_id,
        claimant: Participant::Taker,
        claimant_account_id: hex32(19),
        aggregate_authority_account_id: hex32(20),
        aggregate_x_only_public_key: hex32(21),
        amount: 30,
        refund_at_ms: 1_800_000_000_002,
        authenticated_transfer_program_id: NATIVE_TOKEN_PROGRAM_ID,
    })
    .expect("valid witnessed deposit terms")
}

fn context(run: &RunId, role: Participant, suffix: &str) -> MessageContext {
    MessageContext::new(
        run.clone(),
        RequestId::new(format!("request-{suffix}")).expect("request id"),
        role,
    )
}

fn client(
    endpoint: &str,
    capability: &str,
    run: &RunId,
    runtime: RuntimeDescriptor,
    timeout: Duration,
) -> BridgeClient {
    BridgeClient::connect(BridgeClientConfig::new(
        endpoint,
        SidecarCapability::new(capability).expect("valid capability"),
        run.clone(),
        runtime,
        timeout,
    ))
    .expect("valid bridge client")
}

async fn round_trip_refund(
    client: &BridgeClient,
    run: &RunId,
    expected_runtime: &RuntimeDescriptor,
) {
    let refund = client
        .prepare_native_refund(PrepareNativeRefundRequest::new(
            context(run, Participant::Maker, "prepare-refund"),
            expected_runtime.clone(),
            terms(),
        ))
        .await
        .expect("prepare refund");
    let _ = client
        .observe_native_refund(ObserveNativeRefundRequest::new(
            context(run, Participant::Maker, "observe-refund"),
            expected_runtime.clone(),
            terms(),
            NativeRefundObservationTarget::Exact {
                refund_transaction_id: refund.refund.transaction_id,
                window: DiscoveryWindow::new(40, 20).expect("bounded caller window"),
            },
        ))
        .await
        .expect("observe refund");
}

async fn round_trip_witnessed_claim(
    client: &BridgeClient,
    run: &RunId,
    expected_runtime: &RuntimeDescriptor,
    funding_transaction_id: TransactionId,
) -> (PreparedWitnessedClaim, PreparedTransaction) {
    let witnessed = client
        .prepare_witnessed_claim(PrepareWitnessedClaimRequest::new(
            context(run, Participant::Maker, "prepare-witnessed"),
            expected_runtime.clone(),
            witnessed_terms(expected_runtime),
            funding_transaction_id,
        ))
        .await
        .expect("prepare witnessed claim");
    let transcript = witnessed.claim.clone();
    let completed = client
        .complete_witnessed_claim(CompleteWitnessedClaimRequest::new(
            context(run, Participant::Maker, "complete-witnessed"),
            expected_runtime.clone(),
            witnessed.claim,
            AggregateBip340Signature::from_bytes([12; 64]),
        ))
        .await
        .expect("complete witnessed claim")
        .claim;
    (transcript, completed)
}

async fn round_trip_finalized_witnessed_claim(
    client: &BridgeClient,
    run: &RunId,
    expected_runtime: &RuntimeDescriptor,
    transcript: PreparedWitnessedClaim,
    completed: &PreparedTransaction,
) {
    let presence_transcript = transcript.clone();
    let finalized = client
        .observe_finalized_witnessed_claim(ObserveFinalizedWitnessedClaimRequest::new(
            context(run, Participant::Maker, "observe-finalized-witnessed"),
            expected_runtime.clone(),
            witnessed_terms(expected_runtime),
            transcript,
            completed.transaction_id,
            DiscoveryWindow::new(60, 1).unwrap(),
        ))
        .await
        .expect("observe finalized witnessed claim");
    assert_eq!(
        finalized.claim.transaction.transaction_id,
        completed.transaction_id
    );
    let presence = client
        .classify_finalized_witnessed_claim(ObserveFinalizedWitnessedClaimRequest::new(
            context(run, Participant::Maker, "classify-finalized-witnessed"),
            expected_runtime.clone(),
            witnessed_terms(expected_runtime),
            presence_transcript,
            completed.transaction_id,
            DiscoveryWindow::new(60, 1).unwrap(),
        ))
        .await
        .expect("classify finalized witnessed claim");
    assert!(matches!(
        presence,
        FinalizedWitnessedClaimPresence::PresentExact { ref claim, .. }
            if claim.transaction.transaction_id == completed.transaction_id
    ));
    assert!(!presence.authorizes_initial_submission());
}

async fn round_trip_finalized_witnessed_funding_presence(
    client: &BridgeClient,
    run: &RunId,
    expected_runtime: &RuntimeDescriptor,
) {
    let presence = client
        .classify_finalized_witnessed_funding(
            ObserveFinalizedWitnessedFundingRequest::discover_by_terms(
                context(run, Participant::Maker, "classify-finalized-funding"),
                expected_runtime.clone(),
                witnessed_deposit_terms(expected_runtime),
                DiscoveryWindow::new(60, 1).unwrap(),
            ),
        )
        .await
        .expect("classify finalized funding");
    assert!(matches!(
        presence,
        FinalizedWitnessedFundingPresence::Found { .. }
    ));
}

async fn round_trip_finalized_witnessed_funding(
    client: &BridgeClient,
    run: &RunId,
    expected_runtime: &RuntimeDescriptor,
) {
    let finalized = client
        .observe_finalized_witnessed_funding(ObserveFinalizedWitnessedFundingRequest::new(
            context(run, Participant::Maker, "observe-finalized-funding"),
            expected_runtime.clone(),
            witnessed_deposit_terms(expected_runtime),
            txid(90),
            DiscoveryWindow::new(60, 1).unwrap(),
        ))
        .await
        .expect("observe finalized funding");
    assert_eq!(finalized.funding.transaction.transaction_id, txid(90));
}

async fn round_trip_witnessed_escrow(
    client: &BridgeClient,
    run: &RunId,
    expected_runtime: &RuntimeDescriptor,
) -> PrepareWitnessedEscrowResult {
    let prepared = client
        .prepare_witnessed_escrow(PrepareWitnessedEscrowRequest::new(
            context(run, Participant::Maker, "prepare-witnessed-escrow"),
            expected_runtime.clone(),
            witnessed_deposit_terms(expected_runtime),
        ))
        .await
        .expect("prepare witnessed escrow");
    let observed = client
        .observe_witnessed_escrow(ObserveWitnessedEscrowRequest::new(
            context(run, Participant::Maker, "observe-witnessed-escrow"),
            expected_runtime.clone(),
            witnessed_deposit_terms(expected_runtime),
            EscrowObservationTarget::Exact {
                initialization_transaction_id: prepared.initialization.transaction_id,
                funding_transaction_id: prepared.funding.transaction_id,
            },
        ))
        .await
        .expect("observe witnessed escrow");
    assert_eq!(observed.tip_before, observed.tip_after);
    prepared
}

#[tokio::test]
async fn finalized_witnessed_claim_discovers_by_terms_without_peer_transaction_id() {
    let expected_runtime = runtime(Participant::Maker, 31);
    let sidecar = spawn_sidecar(expected_runtime.clone(), MAKER_CAPABILITY, Behavior::Happy).await;
    let run = RunId::new(TEST_RUN).expect("run id");
    let client = client(
        &sidecar.endpoint,
        MAKER_CAPABILITY,
        &run,
        expected_runtime.clone(),
        Duration::from_secs(1),
    );
    let (transcript, completed) =
        round_trip_witnessed_claim(&client, &run, &expected_runtime, txid(30)).await;
    let request = ObserveFinalizedWitnessedClaimRequest::discover_by_terms(
        context(&run, Participant::Maker, "discover-finalized-witnessed"),
        expected_runtime.clone(),
        witnessed_terms(&expected_runtime),
        transcript,
        DiscoveryWindow::new(60, 1).unwrap(),
    );
    let encoded = serde_json::to_string(&request).unwrap();
    assert!(!encoded.contains("claim_transaction_id"));

    let observed = client
        .observe_finalized_witnessed_claim(request)
        .await
        .expect("peerless finalized witnessed claim discovery");

    assert_eq!(
        observed.claim.transaction.transaction_id,
        completed.transaction_id
    );
    assert_eq!(
        sidecar
            .fixture
            .calls(METHOD_OBSERVE_FINALIZED_WITNESSED_CLAIM),
        1
    );
    assert_eq!(sidecar.fixture.calls(METHOD_SUBMIT_TRANSACTION), 0);
}

#[tokio::test]
async fn finalized_witnessed_funding_validates_exact_and_peerless_results_without_submission() {
    let expected_runtime = runtime(Participant::Maker, 32);
    let sidecar = spawn_sidecar(expected_runtime.clone(), MAKER_CAPABILITY, Behavior::Happy).await;
    let run = RunId::new(TEST_RUN).expect("run id");
    let client = client(
        &sidecar.endpoint,
        MAKER_CAPABILITY,
        &run,
        expected_runtime.clone(),
        Duration::from_secs(1),
    );
    let terms = witnessed_deposit_terms(&expected_runtime);
    let exact = client
        .observe_finalized_witnessed_funding(ObserveFinalizedWitnessedFundingRequest::new(
            context(&run, Participant::Maker, "observe-finalized-funding-exact"),
            expected_runtime.clone(),
            terms.clone(),
            txid(90),
            DiscoveryWindow::new(60, 1).unwrap(),
        ))
        .await
        .expect("exact finalized funding");
    assert_eq!(exact.funding.transaction.transaction_id, txid(90));

    let discovered = client
        .observe_finalized_witnessed_funding(
            ObserveFinalizedWitnessedFundingRequest::discover_by_terms(
                context(
                    &run,
                    Participant::Maker,
                    "observe-finalized-funding-discover",
                ),
                expected_runtime,
                terms,
                DiscoveryWindow::new(60, 1).unwrap(),
            ),
        )
        .await
        .expect("peerless finalized funding");
    assert_eq!(discovered.funding.transaction.transaction_id, txid(90));
    assert_eq!(
        sidecar
            .fixture
            .calls(METHOD_OBSERVE_FINALIZED_WITNESSED_FUNDING),
        2
    );
    assert_eq!(sidecar.fixture.calls(METHOD_SUBMIT_TRANSACTION), 0);
}

async fn assert_finalized_funding_rejected(behavior: Behavior, suffix: &str) {
    let expected_runtime = runtime(Participant::Maker, 32);
    let sidecar = spawn_sidecar(expected_runtime.clone(), MAKER_CAPABILITY, behavior).await;
    let run = RunId::new(TEST_RUN).expect("run id");
    let client = client(
        &sidecar.endpoint,
        MAKER_CAPABILITY,
        &run,
        expected_runtime.clone(),
        Duration::from_secs(1),
    );
    let max_blocks = if matches!(behavior, Behavior::FinalizedFundingTipBeforeWindowEnd) {
        2
    } else {
        1
    };
    let error = client
        .observe_finalized_witnessed_funding(ObserveFinalizedWitnessedFundingRequest::new(
            context(&run, Participant::Maker, suffix),
            expected_runtime.clone(),
            witnessed_deposit_terms(&expected_runtime),
            txid(90),
            DiscoveryWindow::new(60, max_blocks).unwrap(),
        ))
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        BridgeClientError::MalformedObservation {
            operation: BridgeOperation::ObserveFinalizedWitnessedFunding,
        }
    ));
}

#[tokio::test]
async fn finalized_witnessed_funding_rejects_mutated_or_incoherent_facts() {
    for (behavior, suffix) in [
        (
            Behavior::MutatedFinalizedFundingInstruction,
            "funding-instruction",
        ),
        (
            Behavior::MutatedFinalizedFundingMetadata,
            "funding-metadata",
        ),
        (Behavior::MutatedFinalizedFundingCustody, "funding-custody"),
        (Behavior::MutatedFinalizedFundingSigner, "funding-signer"),
        (
            Behavior::MutatedFinalizedFundingTransactionId,
            "funding-transaction-id",
        ),
        (
            Behavior::MutatedFinalizedFundingVisibility,
            "funding-visibility",
        ),
        (
            Behavior::MutatedFinalizedFundingPositionHeight,
            "funding-position-height",
        ),
        (
            Behavior::MutatedFinalizedFundingPositionHash,
            "funding-position-hash",
        ),
        (
            Behavior::FinalizedFundingTipBeforeWindowEnd,
            "funding-tip-before-window-end",
        ),
        (Behavior::FinalizedBeforeWindow, "funding-before-window"),
        (Behavior::FinalizedAfterWindow, "funding-after-window"),
        (Behavior::FinalizedTipHashDisagreement, "funding-tip-hash"),
    ] {
        assert_finalized_funding_rejected(behavior, suffix).await;
    }
}

#[tokio::test]
async fn finalized_witnessed_funding_rejects_cross_wired_observer_before_transport() {
    let expected_runtime = runtime(Participant::Maker, 32);
    let terms = witnessed_deposit_terms(&expected_runtime);
    let sidecar = spawn_sidecar(expected_runtime, MAKER_CAPABILITY, Behavior::Happy).await;
    let mut cross_wired_runtime = sidecar.fixture.runtime.clone();
    cross_wired_runtime.signer_account_id = terms.claimant_account_id();
    let run = RunId::new(TEST_RUN).expect("run id");
    let client = client(
        &sidecar.endpoint,
        MAKER_CAPABILITY,
        &run,
        cross_wired_runtime.clone(),
        Duration::from_secs(1),
    );

    let error = client
        .observe_finalized_witnessed_funding(ObserveFinalizedWitnessedFundingRequest::new(
            context(&run, Participant::Maker, "funding-cross-wired-observer"),
            cross_wired_runtime,
            terms,
            txid(90),
            DiscoveryWindow::new(60, 1).unwrap(),
        ))
        .await
        .unwrap_err();

    assert!(matches!(
        error,
        BridgeClientError::MalformedObservation {
            operation: BridgeOperation::ObserveFinalizedWitnessedFunding,
        }
    ));
    assert_eq!(
        sidecar
            .fixture
            .calls(METHOD_OBSERVE_FINALIZED_WITNESSED_FUNDING),
        0
    );
}

#[tokio::test]
async fn witnessed_escrow_prepare_is_role_correct_typed_and_does_not_submit() {
    let expected_runtime = runtime(Participant::Maker, 30);
    let sidecar = spawn_sidecar(expected_runtime.clone(), MAKER_CAPABILITY, Behavior::Happy).await;
    let run = RunId::new(TEST_RUN).expect("run id");
    let client = client(
        &sidecar.endpoint,
        MAKER_CAPABILITY,
        &run,
        expected_runtime.clone(),
        Duration::from_secs(1),
    );

    let prepared = round_trip_witnessed_escrow(&client, &run, &expected_runtime).await;

    assert_ne!(
        prepared.initialization.transaction_id,
        prepared.funding.transaction_id
    );
    assert_eq!(sidecar.fixture.calls(METHOD_PREPARE_WITNESSED_ESCROW), 1);
    assert_eq!(sidecar.fixture.calls(METHOD_SUBMIT_TRANSACTION), 0);

    assert_eq!(sidecar.fixture.calls(METHOD_OBSERVE_WITNESSED_ESCROW), 1);
    assert_eq!(sidecar.fixture.calls(METHOD_SUBMIT_TRANSACTION), 0);
}

async fn assert_finalized_observation_rejected(behavior: Behavior, suffix: &str) {
    let expected_runtime = runtime(Participant::Maker, 31);
    let sidecar = spawn_sidecar(expected_runtime.clone(), MAKER_CAPABILITY, behavior).await;
    let run = RunId::new(TEST_RUN).expect("run id");
    let client = client(
        &sidecar.endpoint,
        MAKER_CAPABILITY,
        &run,
        expected_runtime.clone(),
        Duration::from_secs(1),
    );
    let (transcript, completed) =
        round_trip_witnessed_claim(&client, &run, &expected_runtime, txid(30)).await;
    let error = client
        .observe_finalized_witnessed_claim(ObserveFinalizedWitnessedClaimRequest::new(
            context(&run, Participant::Maker, suffix),
            expected_runtime.clone(),
            witnessed_terms(&expected_runtime),
            transcript,
            completed.transaction_id,
            DiscoveryWindow::new(60, 1).unwrap(),
        ))
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        BridgeClientError::MalformedObservation {
            operation: BridgeOperation::ObserveFinalizedWitnessedClaim,
        }
    ));
}

#[tokio::test]
async fn finalized_witnessed_claim_rejects_mutated_terminal_facts() {
    assert_finalized_observation_rejected(
        Behavior::MutatedFinalizedMetadata,
        "observe-mutated-finalized",
    )
    .await;
}

#[tokio::test]
async fn finalized_witnessed_claim_rejects_containing_block_outside_requested_window() {
    assert_finalized_observation_rejected(Behavior::FinalizedBeforeWindow, "observe-before-window")
        .await;
    assert_finalized_observation_rejected(Behavior::FinalizedAfterWindow, "observe-after-window")
        .await;
}

#[tokio::test]
async fn finalized_witnessed_claim_rejects_same_height_tip_hash_disagreement() {
    assert_finalized_observation_rejected(
        Behavior::FinalizedTipHashDisagreement,
        "observe-tip-hash-disagreement",
    )
    .await;
}

#[tokio::test]
async fn finalized_witnessed_claim_rejects_signature_key_and_message_mutations() {
    for (behavior, suffix) in [
        (
            Behavior::MutatedFinalizedSignature,
            "observe-mutated-signature",
        ),
        (
            Behavior::DifferentFinalizedSigningKey,
            "observe-different-signing-key",
        ),
        (
            Behavior::MutatedFinalizedSignatureMessage,
            "observe-mutated-signature-message",
        ),
    ] {
        assert_finalized_observation_rejected(behavior, suffix).await;
    }
}

async fn classify_funding_for_behavior(
    behavior: Behavior,
    suffix: &str,
) -> Result<FinalizedWitnessedFundingPresence, BridgeClientError> {
    let expected_runtime = runtime(Participant::Maker, 32);
    let sidecar = spawn_sidecar(expected_runtime.clone(), MAKER_CAPABILITY, behavior).await;
    let run = RunId::new(TEST_RUN).expect("run id");
    let timeout = if matches!(behavior, Behavior::SlowPresence) {
        TIMEOUT_TEST_CLIENT_DEADLINE
    } else {
        Duration::from_secs(1)
    };
    let client = client(
        &sidecar.endpoint,
        MAKER_CAPABILITY,
        &run,
        expected_runtime.clone(),
        timeout,
    );
    let result = client
        .classify_finalized_witnessed_funding(
            ObserveFinalizedWitnessedFundingRequest::discover_by_terms(
                context(&run, Participant::Maker, suffix),
                expected_runtime.clone(),
                witnessed_deposit_terms(&expected_runtime),
                DiscoveryWindow::new(60, 2).unwrap(),
            ),
        )
        .await;
    if matches!(behavior, Behavior::SlowPresence) {
        tokio::time::sleep(TIMEOUT_TEST_DRAIN).await;
    }
    result
}

async fn classify_initialization_for_behavior(
    behavior: Behavior,
    suffix: &str,
) -> Result<FinalizedWitnessedInitializationPresence, BridgeClientError> {
    let expected_runtime = runtime(Participant::Maker, 32);
    let sidecar = spawn_sidecar(expected_runtime.clone(), MAKER_CAPABILITY, behavior).await;
    let run = RunId::new(TEST_RUN).expect("run id");
    let client = client(
        &sidecar.endpoint,
        MAKER_CAPABILITY,
        &run,
        expected_runtime.clone(),
        Duration::from_secs(1),
    );
    client
        .classify_finalized_witnessed_initialization(
            ClassifyFinalizedWitnessedInitializationRequest::new(
                context(&run, Participant::Maker, suffix),
                expected_runtime.clone(),
                witnessed_deposit_terms(&expected_runtime),
                PreparedTransaction::new(
                    txid(101),
                    ExactTransactionBytes::new(vec![102; 128]).unwrap(),
                ),
                txid(103),
                DiscoveryWindow::new(60, 2).unwrap(),
            ),
        )
        .await
}

#[tokio::test]
async fn finalized_witnessed_initialization_classifier_preserves_three_way_semantics() {
    assert!(matches!(
        classify_initialization_for_behavior(Behavior::Happy, "initialization-found")
            .await
            .unwrap(),
        FinalizedWitnessedInitializationPresence::Found { initialization, .. }
            if initialization.transaction.transaction_id == txid(101)
                && initialization.transaction.exact_bytes.as_slice() == [102; 128]
    ));
    assert!(matches!(
        classify_initialization_for_behavior(
            Behavior::InitializationPresenceAbsent,
            "initialization-absent",
        )
        .await
        .unwrap(),
        FinalizedWitnessedInitializationPresence::Absent { .. }
    ));
    assert!(matches!(
        classify_initialization_for_behavior(
            Behavior::InitializationPresenceUncertain,
            "initialization-uncertain",
        )
        .await
        .unwrap(),
        FinalizedWitnessedInitializationPresence::Uncertain { .. }
    ));
}

#[tokio::test]
async fn finalized_witnessed_initialization_accepts_honest_prefixes_but_not_prefix_absence() {
    assert!(matches!(
        classify_initialization_for_behavior(
            Behavior::InitializationPresencePrefixFound,
            "initialization-prefix-found",
        )
        .await
        .unwrap(),
        FinalizedWitnessedInitializationPresence::Found { scanned_window, .. }
            if scanned_window == DiscoveryWindow::new(60, 1).unwrap()
    ));
    assert!(matches!(
        classify_initialization_for_behavior(
            Behavior::InitializationPresencePrefixUncertain,
            "initialization-prefix-uncertain",
        )
        .await
        .unwrap(),
        FinalizedWitnessedInitializationPresence::Uncertain { scanned_window, .. }
            if scanned_window == DiscoveryWindow::new(60, 1).unwrap()
    ));
    assert!(matches!(
        classify_initialization_for_behavior(
            Behavior::InitializationPresencePrefixAbsent,
            "initialization-prefix-absent",
        )
        .await
        .unwrap_err(),
        BridgeClientError::MalformedObservation {
            operation: BridgeOperation::ClassifyFinalizedWitnessedInitialization,
        }
    ));
}
#[tokio::test]
async fn finalized_witnessed_initialization_never_turns_malformed_facts_into_absence() {
    assert!(matches!(
        classify_initialization_for_behavior(
            Behavior::MutatedFinalizedInitializationBytes,
            "initialization-mutated-bytes",
        )
        .await
        .unwrap_err(),
        BridgeClientError::MalformedObservation {
            operation: BridgeOperation::ClassifyFinalizedWitnessedInitialization,
        }
    ));
}

#[tokio::test]
async fn finalized_witnessed_funding_full_window_has_found_or_affirmative_absent_successes() {
    let found = classify_funding_for_behavior(Behavior::Happy, "funding-presence-found")
        .await
        .unwrap();
    assert!(matches!(
        found,
        FinalizedWitnessedFundingPresence::Found {
            finalized_clock: ChainClock {
                height: 62,
                timestamp_ms: 1_850_000_000_062,
                ..
            },
            scanned_window,
            funding,
            ..
        } if scanned_window == DiscoveryWindow::new(60, 2).unwrap()
            && funding.transaction.transaction_id == txid(90)
    ));

    let absent =
        classify_funding_for_behavior(Behavior::PresenceNotFound, "funding-presence-absent")
            .await
            .unwrap();
    assert!(matches!(
        absent,
        FinalizedWitnessedFundingPresence::Absent {
            finalized_clock: ChainClock {
                height: 62,
                timestamp_ms: 1_850_000_000_062,
                ..
            },
            scanned_window,
            ..
        } if scanned_window == DiscoveryWindow::new(60, 2).unwrap()
    ));
}

#[tokio::test]
async fn finalized_witnessed_funding_accepts_prefix_found_and_uncertain_but_not_absence() {
    assert!(matches!(
        classify_funding_for_behavior(
            Behavior::FundingPresencePrefixFound,
            "funding-prefix-found",
        )
        .await
        .unwrap(),
        FinalizedWitnessedFundingPresence::Found { scanned_window, .. }
            if scanned_window == DiscoveryWindow::new(60, 1).unwrap()
    ));
    assert!(matches!(
        classify_funding_for_behavior(
            Behavior::FundingPresencePrefixUncertain,
            "funding-prefix-uncertain",
        )
        .await
        .unwrap(),
        FinalizedWitnessedFundingPresence::Uncertain { scanned_window, .. }
            if scanned_window == DiscoveryWindow::new(60, 1).unwrap()
    ));
    assert!(matches!(
        classify_funding_for_behavior(
            Behavior::FundingPresencePrefixAbsent,
            "funding-prefix-absent",
        )
        .await
        .unwrap_err(),
        BridgeClientError::MalformedObservation {
            operation: BridgeOperation::ClassifyFinalizedWitnessedFunding,
        }
    ));
    assert!(matches!(
        classify_funding_for_behavior(
            Behavior::FundingPresenceFullUncertain,
            "funding-full-uncertain",
        )
        .await
        .unwrap_err(),
        BridgeClientError::MalformedObservation {
            operation: BridgeOperation::ClassifyFinalizedWitnessedFunding,
        }
    ));
}
#[tokio::test]
async fn finalized_witnessed_funding_classifier_keeps_failures_typed_and_fail_closed() {
    for (behavior, suffix, expected_code) in [
        (
            Behavior::PresenceUnavailable,
            "funding-presence-unavailable",
            ErrorCode::Unavailable,
        ),
        (
            Behavior::PresenceMovingTip,
            "funding-presence-moving",
            ErrorCode::MovingTip,
        ),
    ] {
        let error = classify_funding_for_behavior(behavior, suffix)
            .await
            .unwrap_err();
        assert!(matches!(
            error,
            BridgeClientError::Remote(remote) if remote.code() == expected_code
        ));
    }

    assert!(matches!(
        classify_funding_for_behavior(Behavior::SlowPresence, "funding-presence-timeout")
            .await
            .unwrap_err(),
        BridgeClientError::Timeout {
            operation: BridgeOperation::ClassifyFinalizedWitnessedFunding,
        }
    ));

    for (behavior, suffix) in [
        (Behavior::PresenceWrongWindow, "funding-presence-window"),
        (
            Behavior::MutatedFinalizedFundingMetadata,
            "funding-presence-malformed",
        ),
        (
            Behavior::FundingPresenceZeroTimestamp,
            "funding-presence-zero-clock",
        ),
    ] {
        assert!(matches!(
            classify_funding_for_behavior(behavior, suffix)
                .await
                .unwrap_err(),
            BridgeClientError::MalformedObservation {
                operation: BridgeOperation::ClassifyFinalizedWitnessedFunding,
            }
        ));
    }

    assert!(matches!(
        classify_funding_for_behavior(Behavior::WrongEcho, "funding-presence-correlation")
            .await
            .unwrap_err(),
        BridgeClientError::ResponseContextMismatch {
            operation: BridgeOperation::ClassifyFinalizedWitnessedFunding,
        }
    ));

    let expected_runtime = runtime(Participant::Maker, 32);
    let stopped = spawn_sidecar(expected_runtime.clone(), MAKER_CAPABILITY, Behavior::Happy).await;
    let endpoint = stopped.endpoint.clone();
    stopped.handle.stop().expect("stop mock sidecar");
    stopped.handle.stopped().await;
    let run = RunId::new(TEST_RUN).expect("run id");
    let stopped_client = client(
        &endpoint,
        MAKER_CAPABILITY,
        &run,
        expected_runtime.clone(),
        Duration::from_millis(50),
    );
    assert!(matches!(
        stopped_client
            .classify_finalized_witnessed_funding(
                ObserveFinalizedWitnessedFundingRequest::discover_by_terms(
                    context(&run, Participant::Maker, "funding-presence-transport",),
                    expected_runtime.clone(),
                    witnessed_deposit_terms(&expected_runtime),
                    DiscoveryWindow::new(60, 2).unwrap(),
                ),
            )
            .await
            .unwrap_err(),
        BridgeClientError::Transport {
            operation: BridgeOperation::ClassifyFinalizedWitnessedFunding,
        }
    ));
}

async fn classify_presence_for_behavior(
    behavior: Behavior,
    suffix: &str,
) -> Result<FinalizedWitnessedClaimPresence, BridgeClientError> {
    let expected_runtime = runtime(Participant::Maker, 31);
    let sidecar = spawn_sidecar(expected_runtime.clone(), MAKER_CAPABILITY, behavior).await;
    let run = RunId::new(TEST_RUN).expect("run id");
    let timeout = if matches!(behavior, Behavior::SlowPresence) {
        TIMEOUT_TEST_CLIENT_DEADLINE
    } else {
        Duration::from_secs(1)
    };
    let client = client(
        &sidecar.endpoint,
        MAKER_CAPABILITY,
        &run,
        expected_runtime.clone(),
        timeout,
    );
    let (transcript, completed) =
        round_trip_witnessed_claim(&client, &run, &expected_runtime, txid(30)).await;
    let result = client
        .classify_finalized_witnessed_claim(ObserveFinalizedWitnessedClaimRequest::new(
            context(&run, Participant::Maker, suffix),
            expected_runtime.clone(),
            witnessed_terms(&expected_runtime),
            transcript,
            completed.transaction_id,
            DiscoveryWindow::new(60, 2).unwrap(),
        ))
        .await;
    if matches!(behavior, Behavior::SlowPresence) {
        tokio::time::sleep(TIMEOUT_TEST_DRAIN).await;
    }
    result
}

#[tokio::test]
async fn finalized_witnessed_claim_presence_distinguishes_exact_present_and_definitive_absence() {
    let present = classify_presence_for_behavior(Behavior::Happy, "presence-present")
        .await
        .unwrap();
    let FinalizedWitnessedClaimPresence::PresentExact {
        finalized_tip,
        scanned_window,
        claim,
        ..
    } = present
    else {
        panic!("canonical exact claim must classify as present")
    };
    assert_eq!(finalized_tip.height, 61);
    assert_eq!(scanned_window, DiscoveryWindow::new(60, 2).unwrap());
    assert_eq!(claim.transaction.transaction_id, txid(45));

    let absent = classify_presence_for_behavior(Behavior::PresenceNotFound, "presence-absent")
        .await
        .unwrap();
    assert!(absent.authorizes_initial_submission());
    assert!(matches!(
        absent,
        FinalizedWitnessedClaimPresence::NotFound {
            finalized_tip: ChainTip { height: 61, .. },
            scanned_window,
            ..
        } if scanned_window == DiscoveryWindow::new(60, 2).unwrap()
    ));
}

#[tokio::test]
async fn finalized_witnessed_claim_accepts_prefix_present_and_typed_uncertainty() {
    let present =
        classify_presence_for_behavior(Behavior::ClaimPresencePrefixFound, "claim-prefix-present")
            .await
            .unwrap();
    assert!(matches!(
        present,
        FinalizedWitnessedClaimPresence::PresentExact {
            scanned_window,
            ..
        } if scanned_window == DiscoveryWindow::new(60, 1).unwrap()
    ));

    let uncertain = classify_presence_for_behavior(
        Behavior::ClaimPresencePrefixUncertain,
        "claim-prefix-uncertain",
    )
    .await
    .unwrap();
    assert!(!uncertain.authorizes_initial_submission());
    assert!(matches!(
        uncertain,
        FinalizedWitnessedClaimPresence::PrefixUncertain {
            finalized_tip: ChainTip { height: 61, .. },
            scanned_window,
            ..
        } if scanned_window == DiscoveryWindow::new(60, 1).unwrap()
    ));
}

#[tokio::test]
async fn finalized_witnessed_claim_rejects_prefix_not_found_and_full_uncertainty() {
    for (behavior, suffix) in [
        (
            Behavior::ClaimPresencePrefixNotFound,
            "claim-prefix-not-found",
        ),
        (Behavior::ClaimPresenceFullUncertain, "claim-full-uncertain"),
    ] {
        assert!(matches!(
            classify_presence_for_behavior(behavior, suffix)
                .await
                .unwrap_err(),
            BridgeClientError::MalformedObservation {
                operation: BridgeOperation::ClassifyFinalizedWitnessedClaim,
            }
        ));
    }
}

#[tokio::test]
async fn finalized_witnessed_claim_presence_never_collapses_failures_into_not_found() {
    assert_eq!(
        classify_presence_for_behavior(Behavior::PresenceUnavailable, "presence-unavailable")
            .await
            .unwrap(),
        FinalizedWitnessedClaimPresence::Unavailable(
            FinalizedWitnessedClaimUnavailable::NodeFinalityOrHistory,
        )
    );
    assert_eq!(
        classify_presence_for_behavior(Behavior::PresenceMovingTip, "presence-moving")
            .await
            .unwrap(),
        FinalizedWitnessedClaimPresence::Unavailable(FinalizedWitnessedClaimUnavailable::MovingTip,)
    );
    assert_eq!(
        classify_presence_for_behavior(Behavior::SlowPresence, "presence-timeout")
            .await
            .unwrap(),
        FinalizedWitnessedClaimPresence::Uncertain(FinalizedWitnessedClaimUncertain::Timeout)
    );
}

#[tokio::test]
async fn finalized_witnessed_claim_presence_rejects_substituted_scan_window() {
    for (behavior, suffix) in [
        (Behavior::PresenceWrongWindow, "presence-wrong-window"),
        (
            Behavior::MutatedFinalizedMetadata,
            "presence-mutated-metadata",
        ),
    ] {
        assert!(matches!(
            classify_presence_for_behavior(behavior, suffix)
                .await
                .unwrap_err(),
            BridgeClientError::MalformedObservation {
                operation: BridgeOperation::ClassifyFinalizedWitnessedClaim,
            }
        ));
    }
}

/// What one tip observation returned for the escrow facts it asked for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TipOutcome {
    /// The client returned found facts.
    Found,
    /// The client refused the response as a malformed observation.
    Refused(BridgeOperation),
}

fn tip_outcome<T>(result: Result<T, BridgeClientError>, found: impl Fn(&T) -> bool) -> TipOutcome {
    match result {
        Ok(value) => {
            assert!(found(&value), "the mock reports found facts");
            TipOutcome::Found
        }
        Err(BridgeClientError::MalformedObservation { operation }) => {
            TipOutcome::Refused(operation)
        }
        Err(error) => panic!("unexpected error class: {error:?}"),
    }
}

/// Runs the four v1 tip observations (hashlock escrow, witnessed escrow,
/// revealing claim, escrow account state) against one mock, one call each.
async fn tip_observation_outcomes(behavior: Behavior) -> [TipOutcome; 4] {
    let expected_runtime = runtime(Participant::Maker, 33);
    let sidecar = spawn_sidecar(expected_runtime.clone(), MAKER_CAPABILITY, behavior).await;
    let run = RunId::new(TEST_RUN).expect("run id");
    let client = client_for(&sidecar.endpoint, &run, expected_runtime.clone());
    let escrow = client
        .observe_escrow(ObserveEscrowRequest::new(
            context(&run, Participant::Maker, "tip-escrow"),
            expected_runtime.clone(),
            terms(),
            EscrowObservationTarget::Exact {
                initialization_transaction_id: txid(41),
                funding_transaction_id: txid(42),
            },
        ))
        .await;
    let witnessed = client
        .observe_witnessed_escrow(ObserveWitnessedEscrowRequest::new(
            context(&run, Participant::Maker, "tip-witnessed-escrow"),
            expected_runtime.clone(),
            witnessed_deposit_terms(&expected_runtime),
            EscrowObservationTarget::Exact {
                initialization_transaction_id: txid(46),
                funding_transaction_id: txid(47),
            },
        ))
        .await;
    let claim = client
        .observe_revealing_claim(ObserveRevealingClaimRequest::new(
            context(&run, Participant::Maker, "tip-claim"),
            expected_runtime.clone(),
            terms(),
            RevealingClaimObservationTarget::Exact {
                claim_transaction_id: txid(43),
            },
        ))
        .await;
    let accounts = client
        .observe_native_refund(ObserveNativeRefundRequest::new(
            context(&run, Participant::Maker, "tip-accounts"),
            expected_runtime,
            terms(),
            NativeRefundObservationTarget::StateOnly,
        ))
        .await;
    for method in [
        METHOD_OBSERVE_ESCROW,
        METHOD_OBSERVE_WITNESSED_ESCROW,
        METHOD_OBSERVE_REVEALING_CLAIM,
        METHOD_OBSERVE_NATIVE_REFUND,
    ] {
        assert_eq!(sidecar.fixture.calls(method), 1, "method {method}");
    }
    [
        tip_outcome(escrow, |result| {
            matches!(result.initialization, InitializationObservation::Found(_))
                && matches!(result.funding, FundingObservation::Found(_))
        }),
        tip_outcome(witnessed, |result| {
            matches!(
                result.initialization,
                WitnessedInitializationObservation::Found(_)
            ) && matches!(result.funding, WitnessedFundingObservation::Found(_))
        }),
        tip_outcome(claim, |result| {
            matches!(result.claim, RevealingClaimObservation::Found(_))
        }),
        tip_outcome(accounts, |result| {
            matches!(result.accounts, NativeEscrowAccountObservation::Found(_))
        }),
    ]
}

#[tokio::test]
async fn tip_observations_accept_found_facts_of_the_one_escrow_account() {
    assert_eq!(
        tip_observation_outcomes(Behavior::EscrowFound).await,
        [TipOutcome::Found; 4]
    );
}

#[tokio::test]
async fn tip_observations_refuse_a_custody_that_is_not_the_escrow_account() {
    for behavior in [
        Behavior::SplitEscrowAccounts,
        Behavior::CustodyAtAnotherAccount,
        Behavior::NonNativeCustodyOwner,
    ] {
        assert_eq!(
            tip_observation_outcomes(behavior).await,
            [
                TipOutcome::Refused(BridgeOperation::ObserveEscrow),
                TipOutcome::Refused(BridgeOperation::ObserveWitnessedEscrow),
                TipOutcome::Refused(BridgeOperation::ObserveRevealingClaim),
                TipOutcome::Refused(BridgeOperation::ObserveNativeRefund),
            ],
            "{behavior:?}"
        );
    }
}

#[tokio::test]
async fn found_initializations_refuse_an_escrow_state_that_names_another_custody_account() {
    assert_eq!(
        tip_observation_outcomes(Behavior::SplitInitializationStateAccount).await,
        [
            TipOutcome::Refused(BridgeOperation::ObserveEscrow),
            TipOutcome::Refused(BridgeOperation::ObserveWitnessedEscrow),
            TipOutcome::Found,
            TipOutcome::Found,
        ]
    );
}

#[tokio::test]
async fn finalized_witnessed_facts_refuse_a_custody_that_is_not_the_escrow_account() {
    for (behavior, name) in [
        (Behavior::SplitEscrowAccounts, "split"),
        (Behavior::CustodyAtAnotherAccount, "elsewhere"),
        (Behavior::NonNativeCustodyOwner, "owner"),
    ] {
        assert!(
            matches!(
                classify_initialization_for_behavior(behavior, &format!("one-account-init-{name}"))
                    .await
                    .unwrap_err(),
                BridgeClientError::MalformedObservation {
                    operation: BridgeOperation::ClassifyFinalizedWitnessedInitialization,
                }
            ),
            "{behavior:?}"
        );
        assert_finalized_funding_rejected(behavior, &format!("one-account-funding-{name}")).await;
        assert!(
            matches!(
                classify_funding_for_behavior(
                    behavior,
                    &format!("one-account-funding-presence-{name}")
                )
                .await
                .unwrap_err(),
                BridgeClientError::MalformedObservation {
                    operation: BridgeOperation::ClassifyFinalizedWitnessedFunding,
                }
            ),
            "{behavior:?}"
        );
        assert_finalized_observation_rejected(behavior, &format!("one-account-claim-{name}")).await;
        assert!(
            matches!(
                classify_presence_for_behavior(
                    behavior,
                    &format!("one-account-claim-presence-{name}")
                )
                .await
                .unwrap_err(),
                BridgeClientError::MalformedObservation {
                    operation: BridgeOperation::ClassifyFinalizedWitnessedClaim,
                }
            ),
            "{behavior:?}"
        );
    }
}

fn assert_all_method_calls(fixture: &Fixture) {
    for method in [
        METHOD_DESCRIBE_RUNTIME,
        METHOD_PREPARE_NATIVE_ESCROW,
        METHOD_PREPARE_WITNESSED_ESCROW,
        METHOD_OBSERVE_ESCROW,
        METHOD_OBSERVE_WITNESSED_ESCROW,
        METHOD_PREPARE_REVEALING_CLAIM,
        METHOD_OBSERVE_REVEALING_CLAIM,
        METHOD_PREPARE_WITNESSED_CLAIM,
        METHOD_COMPLETE_WITNESSED_CLAIM,
        METHOD_OBSERVE_FINALIZED_WITNESSED_FUNDING,
        METHOD_CLASSIFY_FINALIZED_WITNESSED_FUNDING,
        METHOD_OBSERVE_FINALIZED_WITNESSED_CLAIM,
        METHOD_CLASSIFY_FINALIZED_WITNESSED_CLAIM,
        METHOD_PREPARE_NATIVE_REFUND,
        METHOD_OBSERVE_NATIVE_REFUND,
        METHOD_SUBMIT_TRANSACTION,
    ] {
        assert_eq!(fixture.calls(method), 1, "method {method}");
        assert!(method.starts_with("lez_bridge.v1."));
    }
}

#[tokio::test]
async fn all_versioned_methods_round_trip_typed_protocol_values_once() {
    let expected_runtime = runtime(Participant::Maker, 10);
    let sidecar = spawn_sidecar(expected_runtime.clone(), MAKER_CAPABILITY, Behavior::Happy).await;
    let run = RunId::new(TEST_RUN).expect("run id");
    let client = client(
        &sidecar.endpoint,
        MAKER_CAPABILITY,
        &run,
        expected_runtime.clone(),
        Duration::from_secs(1),
    );

    let described = client
        .describe_runtime(DescribeRuntimeRequest::new(context(
            &run,
            Participant::Maker,
            "describe",
        )))
        .await
        .expect("describe");
    assert_eq!(described.runtime, expected_runtime);

    let escrow = client
        .prepare_native_escrow(PrepareNativeEscrowRequest::new(
            context(&run, Participant::Maker, "prepare-escrow"),
            expected_runtime.clone(),
            terms(),
        ))
        .await
        .expect("prepare escrow");
    assert_ne!(
        escrow.initialization.transaction_id,
        escrow.funding.transaction_id
    );

    let _ = client
        .observe_escrow(ObserveEscrowRequest::new(
            context(&run, Participant::Maker, "observe-escrow"),
            expected_runtime.clone(),
            terms(),
            EscrowObservationTarget::Exact {
                initialization_transaction_id: escrow.initialization.transaction_id,
                funding_transaction_id: escrow.funding.transaction_id,
            },
        ))
        .await
        .expect("observe escrow");

    let _ = round_trip_witnessed_escrow(&client, &run, &expected_runtime).await;

    let claim = client
        .prepare_revealing_claim(PrepareRevealingClaimRequest::new(
            context(&run, Participant::Maker, "prepare-claim"),
            expected_runtime.clone(),
            terms(),
            escrow.funding.transaction_id,
            RevealingPreimage::new([7; 32]),
        ))
        .await
        .expect("prepare claim");

    let _ = client
        .observe_revealing_claim(ObserveRevealingClaimRequest::new(
            context(&run, Participant::Maker, "observe-claim"),
            expected_runtime.clone(),
            terms(),
            RevealingClaimObservationTarget::Exact {
                claim_transaction_id: claim.claim.transaction_id,
            },
        ))
        .await
        .expect("observe claim");

    let (witnessed_transcript, completed_witnessed) = round_trip_witnessed_claim(
        &client,
        &run,
        &expected_runtime,
        escrow.funding.transaction_id,
    )
    .await;

    round_trip_finalized_witnessed_funding(&client, &run, &expected_runtime).await;

    round_trip_finalized_witnessed_funding_presence(&client, &run, &expected_runtime).await;

    round_trip_finalized_witnessed_claim(
        &client,
        &run,
        &expected_runtime,
        witnessed_transcript,
        &completed_witnessed,
    )
    .await;

    round_trip_refund(&client, &run, &expected_runtime).await;

    let expected_submission_id = completed_witnessed.transaction_id;
    let submitted = client
        .submit_transaction(SubmitTransactionRequest::new(
            context(&run, Participant::Maker, "submit"),
            expected_runtime.clone(),
            completed_witnessed,
        ))
        .await
        .expect("submit");
    assert_eq!(submitted.transaction_id, expected_submission_id);
    assert_eq!(submitted.outcome, SubmissionOutcome::Accepted);

    assert_all_method_calls(&sidecar.fixture);
}

#[tokio::test]
async fn distinct_actor_capabilities_roles_and_contexts_fail_closed_when_cross_wired() {
    let maker_runtime = runtime(Participant::Maker, 20);
    let taker_runtime = runtime(Participant::Taker, 40);
    let maker = spawn_sidecar(maker_runtime.clone(), MAKER_CAPABILITY, Behavior::Happy).await;
    let taker = spawn_sidecar(taker_runtime.clone(), TAKER_CAPABILITY, Behavior::Happy).await;
    let run = RunId::new(TEST_RUN).expect("run id");
    let maker_client = client(
        &maker.endpoint,
        MAKER_CAPABILITY,
        &run,
        maker_runtime.clone(),
        Duration::from_secs(1),
    );
    let taker_client = client(
        &taker.endpoint,
        TAKER_CAPABILITY,
        &run,
        taker_runtime,
        Duration::from_secs(1),
    );

    let _ = maker_client
        .describe_runtime(DescribeRuntimeRequest::new(context(
            &run,
            Participant::Maker,
            "maker-ok",
        )))
        .await
        .expect("maker isolated");
    let _ = taker_client
        .describe_runtime(DescribeRuntimeRequest::new(context(
            &run,
            Participant::Taker,
            "taker-ok",
        )))
        .await
        .expect("taker isolated");

    let cross_capability = client(
        &maker.endpoint,
        TAKER_CAPABILITY,
        &run,
        maker_runtime.clone(),
        Duration::from_secs(1),
    );
    assert!(matches!(
        cross_capability
            .describe_runtime(DescribeRuntimeRequest::new(context(
                &run,
                Participant::Maker,
                "wrong-cap",
            )))
            .await,
        Err(BridgeClientError::Transport { .. })
    ));
}

#[tokio::test]
async fn run_role_and_complete_runtime_cross_wiring_fails_closed() {
    let maker_runtime = runtime(Participant::Maker, 20);
    let maker = spawn_sidecar(maker_runtime.clone(), MAKER_CAPABILITY, Behavior::Happy).await;
    let run = RunId::new(TEST_RUN).expect("run id");
    let maker_client = client(
        &maker.endpoint,
        MAKER_CAPABILITY,
        &run,
        maker_runtime.clone(),
        Duration::from_secs(1),
    );

    let wrong_run = RunId::new("wrong-isolated-run").expect("run id");
    let run_crosswire = client(
        &maker.endpoint,
        MAKER_CAPABILITY,
        &wrong_run,
        maker_runtime.clone(),
        Duration::from_secs(1),
    );
    assert!(matches!(
        run_crosswire
            .describe_runtime(DescribeRuntimeRequest::new(context(
                &wrong_run,
                Participant::Maker,
                "wrong-run",
            )))
            .await,
        Err(BridgeClientError::Transport { .. })
    ));

    let role_crosswire = client(
        &maker.endpoint,
        MAKER_CAPABILITY,
        &run,
        runtime(Participant::Taker, 40),
        Duration::from_secs(1),
    );
    assert!(matches!(
        role_crosswire
            .describe_runtime(DescribeRuntimeRequest::new(context(
                &run,
                Participant::Taker,
                "wrong-role-header",
            )))
            .await,
        Err(BridgeClientError::Transport { .. })
    ));

    let wrong_runtime = runtime(Participant::Maker, 21);
    let runtime_crosswire = client(
        &maker.endpoint,
        MAKER_CAPABILITY,
        &run,
        wrong_runtime,
        Duration::from_secs(1),
    );
    assert!(matches!(
        runtime_crosswire
            .describe_runtime(DescribeRuntimeRequest::new(context(
                &run,
                Participant::Maker,
                "wrong-runtime",
            )))
            .await,
        Err(BridgeClientError::RuntimeMismatch)
    ));

    let before = maker.fixture.calls(METHOD_DESCRIBE_RUNTIME);
    assert!(matches!(
        maker_client
            .describe_runtime(DescribeRuntimeRequest::new(context(
                &run,
                Participant::Taker,
                "wrong-role",
            )))
            .await,
        Err(BridgeClientError::RequestContextMismatch { .. })
    ));
    assert_eq!(maker.fixture.calls(METHOD_DESCRIBE_RUNTIME), before);
}

#[tokio::test]
async fn wrong_echo_replay_unknown_fields_and_invalid_prepared_results_are_rejected() {
    let expected_runtime = runtime(Participant::Maker, 60);
    let run = RunId::new(TEST_RUN).expect("run id");

    let wrong_echo = spawn_sidecar(
        expected_runtime.clone(),
        MAKER_CAPABILITY,
        Behavior::WrongEcho,
    )
    .await;
    let wrong_echo_client = client(
        &wrong_echo.endpoint,
        MAKER_CAPABILITY,
        &run,
        expected_runtime.clone(),
        Duration::from_secs(1),
    );
    assert!(matches!(
        wrong_echo_client
            .describe_runtime(DescribeRuntimeRequest::new(context(
                &run,
                Participant::Maker,
                "wrong-echo",
            )))
            .await,
        Err(BridgeClientError::ResponseContextMismatch { .. })
    ));

    let strict = spawn_sidecar(
        expected_runtime.clone(),
        MAKER_CAPABILITY,
        Behavior::UnknownDescribeField,
    )
    .await;
    let strict_client = client(
        &strict.endpoint,
        MAKER_CAPABILITY,
        &run,
        expected_runtime.clone(),
        Duration::from_secs(1),
    );
    assert!(matches!(
        strict_client
            .describe_runtime(DescribeRuntimeRequest::new(context(
                &run,
                Participant::Maker,
                "unknown-field",
            )))
            .await,
        Err(BridgeClientError::InvalidResponse { .. })
    ));

    let duplicate = spawn_sidecar(
        expected_runtime.clone(),
        MAKER_CAPABILITY,
        Behavior::DuplicatePrepared,
    )
    .await;
    let duplicate_client = client(
        &duplicate.endpoint,
        MAKER_CAPABILITY,
        &run,
        expected_runtime.clone(),
        Duration::from_secs(1),
    );
    assert!(matches!(
        duplicate_client
            .prepare_native_escrow(PrepareNativeEscrowRequest::new(
                context(&run, Participant::Maker, "duplicate-prepared"),
                expected_runtime.clone(),
                terms(),
            ))
            .await,
        Err(BridgeClientError::MalformedPreparedTransaction { .. })
    ));

    let replay = spawn_sidecar(expected_runtime.clone(), MAKER_CAPABILITY, Behavior::Happy).await;
    let replay_client = client(
        &replay.endpoint,
        MAKER_CAPABILITY,
        &run,
        expected_runtime,
        Duration::from_secs(1),
    );
    let replay_context = context(&run, Participant::Maker, "same-request");
    let _ = replay_client
        .describe_runtime(DescribeRuntimeRequest::new(replay_context.clone()))
        .await
        .expect("first request");
    assert!(matches!(
        replay_client
            .describe_runtime(DescribeRuntimeRequest::new(replay_context))
            .await,
        Err(BridgeClientError::RequestIdReused { .. })
    ));
    assert_eq!(replay.fixture.calls(METHOD_DESCRIBE_RUNTIME), 1);
}

#[tokio::test]
async fn refund_echo_and_strict_response_checks_fail_closed() {
    let expected_runtime = runtime(Participant::Maker, 70);
    let run = RunId::new(TEST_RUN).expect("run id");
    let wrong_echo = spawn_sidecar(
        expected_runtime.clone(),
        MAKER_CAPABILITY,
        Behavior::WrongEcho,
    )
    .await;
    let wrong_echo_client = client(
        &wrong_echo.endpoint,
        MAKER_CAPABILITY,
        &run,
        expected_runtime.clone(),
        Duration::from_secs(1),
    );
    assert!(matches!(
        wrong_echo_client
            .prepare_native_refund(PrepareNativeRefundRequest::new(
                context(&run, Participant::Maker, "refund-wrong-echo"),
                expected_runtime.clone(),
                terms(),
            ))
            .await,
        Err(BridgeClientError::ResponseContextMismatch {
            operation: BridgeOperation::PrepareNativeRefund,
        })
    ));
    assert!(matches!(
        wrong_echo_client
            .observe_native_refund(ObserveNativeRefundRequest::new(
                context(&run, Participant::Maker, "observe-refund-wrong-echo"),
                expected_runtime.clone(),
                terms(),
                NativeRefundObservationTarget::StateOnly,
            ))
            .await,
        Err(BridgeClientError::ResponseContextMismatch {
            operation: BridgeOperation::ObserveNativeRefund,
        })
    ));
    assert_eq!(wrong_echo.fixture.calls(METHOD_PREPARE_NATIVE_REFUND), 1);
    assert_eq!(wrong_echo.fixture.calls(METHOD_OBSERVE_NATIVE_REFUND), 1);

    let strict = spawn_sidecar(
        expected_runtime.clone(),
        MAKER_CAPABILITY,
        Behavior::UnknownRefundField,
    )
    .await;
    let strict_client = client(
        &strict.endpoint,
        MAKER_CAPABILITY,
        &run,
        expected_runtime.clone(),
        Duration::from_secs(1),
    );
    assert!(matches!(
        strict_client
            .observe_native_refund(ObserveNativeRefundRequest::new(
                context(&run, Participant::Maker, "refund-unknown-field"),
                expected_runtime.clone(),
                terms(),
                NativeRefundObservationTarget::StateOnly,
            ))
            .await,
        Err(BridgeClientError::InvalidResponse {
            operation: BridgeOperation::ObserveNativeRefund,
        })
    ));
    assert_eq!(strict.fixture.calls(METHOD_OBSERVE_NATIVE_REFUND), 1);
}

#[tokio::test]
async fn refund_runtime_role_and_request_id_checks_fail_before_transport() {
    let expected_runtime = runtime(Participant::Maker, 70);
    let run = RunId::new(TEST_RUN).expect("run id");
    let happy = spawn_sidecar(expected_runtime.clone(), MAKER_CAPABILITY, Behavior::Happy).await;
    let happy_client = client(
        &happy.endpoint,
        MAKER_CAPABILITY,
        &run,
        expected_runtime.clone(),
        Duration::from_secs(1),
    );
    let shared = context(&run, Participant::Maker, "refund-shared-id");
    let _ = happy_client
        .prepare_native_refund(PrepareNativeRefundRequest::new(
            shared.clone(),
            expected_runtime.clone(),
            terms(),
        ))
        .await
        .expect("first request id use");
    assert!(matches!(
        happy_client
            .observe_native_refund(ObserveNativeRefundRequest::new(
                shared,
                expected_runtime.clone(),
                terms(),
                NativeRefundObservationTarget::StateOnly,
            ))
            .await,
        Err(BridgeClientError::RequestIdReused {
            operation: BridgeOperation::ObserveNativeRefund,
        })
    ));
    assert_eq!(happy.fixture.calls(METHOD_PREPARE_NATIVE_REFUND), 1);
    assert_eq!(happy.fixture.calls(METHOD_OBSERVE_NATIVE_REFUND), 0);

    assert!(matches!(
        happy_client
            .prepare_native_refund(PrepareNativeRefundRequest::new(
                context(&run, Participant::Maker, "refund-wrong-runtime"),
                runtime(Participant::Maker, 71),
                terms(),
            ))
            .await,
        Err(BridgeClientError::RequestContextMismatch {
            operation: BridgeOperation::PrepareNativeRefund,
        })
    ));
    assert!(matches!(
        happy_client
            .observe_native_refund(ObserveNativeRefundRequest::new(
                context(&run, Participant::Taker, "refund-wrong-role"),
                expected_runtime,
                terms(),
                NativeRefundObservationTarget::StateOnly,
            ))
            .await,
        Err(BridgeClientError::RequestContextMismatch {
            operation: BridgeOperation::ObserveNativeRefund,
        })
    ));
    assert_eq!(happy.fixture.calls(METHOD_PREPARE_NATIVE_REFUND), 1);
    assert_eq!(happy.fixture.calls(METHOD_OBSERVE_NATIVE_REFUND), 0);
}

#[tokio::test]
async fn refund_typed_remote_failures_are_single_attempt() {
    let expected_runtime = runtime(Participant::Maker, 75);
    let run = RunId::new(TEST_RUN).expect("run id");
    let remote = spawn_sidecar(
        expected_runtime.clone(),
        MAKER_CAPABILITY,
        Behavior::TypedRemoteError,
    )
    .await;
    let remote_client = client(
        &remote.endpoint,
        MAKER_CAPABILITY,
        &run,
        expected_runtime.clone(),
        Duration::from_secs(1),
    );
    for error in [
        remote_client
            .prepare_native_refund(PrepareNativeRefundRequest::new(
                context(&run, Participant::Maker, "refund-remote"),
                expected_runtime.clone(),
                terms(),
            ))
            .await
            .expect_err("typed refund preparation error"),
        remote_client
            .observe_native_refund(ObserveNativeRefundRequest::new(
                context(&run, Participant::Maker, "observe-refund-remote"),
                expected_runtime.clone(),
                terms(),
                NativeRefundObservationTarget::StateOnly,
            ))
            .await
            .expect_err("typed refund observation error"),
    ] {
        let BridgeClientError::Remote(remote_error) = error else {
            panic!("wrong error class");
        };
        assert_eq!(remote_error.code(), ErrorCode::Unavailable);
    }
    assert_eq!(remote.fixture.calls(METHOD_PREPARE_NATIVE_REFUND), 1);
    assert_eq!(remote.fixture.calls(METHOD_OBSERVE_NATIVE_REFUND), 1);
}

#[tokio::test]
async fn refund_timeouts_are_single_attempt() {
    let expected_runtime = runtime(Participant::Maker, 75);
    let run = RunId::new(TEST_RUN).expect("run id");
    let slow_prepare = spawn_sidecar(
        expected_runtime.clone(),
        MAKER_CAPABILITY,
        Behavior::SlowRefundPrepare,
    )
    .await;
    let slow_prepare_client = client(
        &slow_prepare.endpoint,
        MAKER_CAPABILITY,
        &run,
        expected_runtime.clone(),
        TIMEOUT_TEST_CLIENT_DEADLINE,
    );
    assert!(matches!(
        slow_prepare_client
            .prepare_native_refund(PrepareNativeRefundRequest::new(
                context(&run, Participant::Maker, "refund-timeout"),
                expected_runtime.clone(),
                terms(),
            ))
            .await,
        Err(BridgeClientError::Timeout {
            operation: BridgeOperation::PrepareNativeRefund,
        })
    ));
    tokio::time::sleep(TIMEOUT_TEST_DRAIN).await;
    assert_eq!(slow_prepare.fixture.calls(METHOD_PREPARE_NATIVE_REFUND), 1);

    let slow_observe = spawn_sidecar(
        expected_runtime.clone(),
        MAKER_CAPABILITY,
        Behavior::SlowRefundObserve,
    )
    .await;
    let slow_observe_client = client(
        &slow_observe.endpoint,
        MAKER_CAPABILITY,
        &run,
        expected_runtime.clone(),
        TIMEOUT_TEST_CLIENT_DEADLINE,
    );
    assert!(matches!(
        slow_observe_client
            .observe_native_refund(ObserveNativeRefundRequest::new(
                context(&run, Participant::Maker, "observe-refund-timeout"),
                expected_runtime.clone(),
                terms(),
                NativeRefundObservationTarget::StateOnly,
            ))
            .await,
        Err(BridgeClientError::Timeout {
            operation: BridgeOperation::ObserveNativeRefund,
        })
    ));
    tokio::time::sleep(TIMEOUT_TEST_DRAIN).await;
    assert_eq!(slow_observe.fixture.calls(METHOD_OBSERVE_NATIVE_REFUND), 1);
}

#[tokio::test]
async fn refund_stopped_transport_is_not_retried() {
    let expected_runtime = runtime(Participant::Maker, 75);
    let run = RunId::new(TEST_RUN).expect("run id");
    let stopped = spawn_sidecar(expected_runtime.clone(), MAKER_CAPABILITY, Behavior::Happy).await;
    let endpoint = stopped.endpoint.clone();
    let fixture = stopped.fixture.clone();
    stopped.handle.stop().expect("stop mock sidecar");
    stopped.handle.stopped().await;
    let stopped_client = client(
        &endpoint,
        MAKER_CAPABILITY,
        &run,
        expected_runtime.clone(),
        Duration::from_millis(50),
    );
    let stopped_context = context(&run, Participant::Maker, "refund-transport");
    assert!(matches!(
        stopped_client
            .prepare_native_refund(PrepareNativeRefundRequest::new(
                stopped_context.clone(),
                expected_runtime.clone(),
                terms(),
            ))
            .await,
        Err(BridgeClientError::Transport {
            operation: BridgeOperation::PrepareNativeRefund,
        })
    ));
    assert!(matches!(
        stopped_client
            .prepare_native_refund(PrepareNativeRefundRequest::new(
                stopped_context,
                expected_runtime,
                terms(),
            ))
            .await,
        Err(BridgeClientError::RequestIdReused {
            operation: BridgeOperation::PrepareNativeRefund,
        })
    ));
    assert_eq!(fixture.calls(METHOD_PREPARE_NATIVE_REFUND), 0);
}

#[tokio::test]
async fn timeout_remote_error_and_unknown_submit_outcome_remain_distinct_without_retries() {
    let expected_runtime = runtime(Participant::Maker, 80);
    let run = RunId::new(TEST_RUN).expect("run id");

    let slow = spawn_sidecar(
        expected_runtime.clone(),
        MAKER_CAPABILITY,
        Behavior::SlowDescribe,
    )
    .await;
    let slow_client = client(
        &slow.endpoint,
        MAKER_CAPABILITY,
        &run,
        expected_runtime.clone(),
        TIMEOUT_TEST_CLIENT_DEADLINE,
    );
    assert!(matches!(
        slow_client
            .describe_runtime(DescribeRuntimeRequest::new(context(
                &run,
                Participant::Maker,
                "timeout",
            )))
            .await,
        Err(BridgeClientError::Timeout { .. })
    ));
    tokio::time::sleep(TIMEOUT_TEST_DRAIN).await;
    assert_eq!(slow.fixture.calls(METHOD_DESCRIBE_RUNTIME), 1);

    let remote = spawn_sidecar(
        expected_runtime.clone(),
        MAKER_CAPABILITY,
        Behavior::TypedRemoteError,
    )
    .await;
    let remote_client = client(
        &remote.endpoint,
        MAKER_CAPABILITY,
        &run,
        expected_runtime.clone(),
        Duration::from_secs(1),
    );
    let error = remote_client
        .describe_runtime(DescribeRuntimeRequest::new(context(
            &run,
            Participant::Maker,
            "remote",
        )))
        .await
        .expect_err("typed remote error");
    let BridgeClientError::Remote(remote) = &error else {
        panic!("wrong error class: {error:?}");
    };
    assert_eq!(remote.code(), ErrorCode::Unavailable);
    assert_eq!(remote.message().as_str(), "secret-looking remote detail");
    assert!(!format!("{error:?} {error}").contains("secret-looking"));

    let wrong_submit = spawn_sidecar(
        expected_runtime.clone(),
        MAKER_CAPABILITY,
        Behavior::WrongSubmitId,
    )
    .await;
    let submit_client = client(
        &wrong_submit.endpoint,
        MAKER_CAPABILITY,
        &run,
        expected_runtime.clone(),
        Duration::from_secs(1),
    );
    assert!(matches!(
        submit_client
            .submit_transaction(SubmitTransactionRequest::new(
                context(&run, Participant::Maker, "wrong-submit-id"),
                expected_runtime,
                prepared(43, 13),
            ))
            .await,
        Err(BridgeClientError::SubmitTransactionIdMismatch)
    ));
    assert_eq!(wrong_submit.fixture.calls(METHOD_SUBMIT_TRANSACTION), 1);
}

#[tokio::test]
async fn randomized_prepare_and_exact_submit_timeouts_are_single_attempt_unknown_outcomes() {
    let expected_runtime = runtime(Participant::Maker, 90);
    let run = RunId::new(TEST_RUN).expect("run id");

    let slow_prepare = spawn_sidecar(
        expected_runtime.clone(),
        MAKER_CAPABILITY,
        Behavior::SlowPrepare,
    )
    .await;
    let prepare_client = client(
        &slow_prepare.endpoint,
        MAKER_CAPABILITY,
        &run,
        expected_runtime.clone(),
        TIMEOUT_TEST_CLIENT_DEADLINE,
    );
    assert!(matches!(
        prepare_client
            .prepare_native_escrow(PrepareNativeEscrowRequest::new(
                context(&run, Participant::Maker, "prepare-timeout"),
                expected_runtime.clone(),
                terms(),
            ))
            .await,
        Err(BridgeClientError::Timeout { .. })
    ));
    tokio::time::sleep(TIMEOUT_TEST_DRAIN).await;
    assert_eq!(slow_prepare.fixture.calls(METHOD_PREPARE_NATIVE_ESCROW), 1);

    let slow_submit = spawn_sidecar(
        expected_runtime.clone(),
        MAKER_CAPABILITY,
        Behavior::SlowSubmit,
    )
    .await;
    let submit_client = client(
        &slow_submit.endpoint,
        MAKER_CAPABILITY,
        &run,
        expected_runtime.clone(),
        TIMEOUT_TEST_CLIENT_DEADLINE,
    );
    assert!(matches!(
        submit_client
            .submit_transaction(SubmitTransactionRequest::new(
                context(&run, Participant::Maker, "submit-timeout"),
                expected_runtime,
                prepared(44, 14),
            ))
            .await,
        Err(BridgeClientError::Timeout { .. })
    ));
    tokio::time::sleep(TIMEOUT_TEST_DRAIN).await;
    assert_eq!(slow_submit.fixture.calls(METHOD_SUBMIT_TRANSACTION), 1);
}

#[tokio::test]
async fn maximum_prepare_pair_fits_transport_while_over_protocol_bytes_are_rejected() {
    assert_eq!(TEST_RUN.len(), 64);
    let expected_runtime = runtime(Participant::Maker, 95);
    let sidecar = spawn_sidecar(
        expected_runtime.clone(),
        MAKER_CAPABILITY,
        Behavior::MaximumPrepared,
    )
    .await;
    let run = RunId::new(TEST_RUN).expect("maximum-width run id");
    let client = client(
        &sidecar.endpoint,
        MAKER_CAPABILITY,
        &run,
        expected_runtime.clone(),
        Duration::from_secs(10),
    );
    let maximum_request_id =
        RequestId::new("qqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqqq")
            .expect("maximum-width request id");
    let result = client
        .prepare_native_escrow(PrepareNativeEscrowRequest::new(
            MessageContext::new(run, maximum_request_id, Participant::Maker),
            expected_runtime.clone(),
            terms(),
        ))
        .await
        .expect("two maximum protocol transactions fit the transport bound");

    assert_eq!(
        result.initialization.exact_bytes.as_slice().len(),
        MAX_TRANSACTION_BYTES
    );
    assert_eq!(
        result.funding.exact_bytes.as_slice().len(),
        MAX_TRANSACTION_BYTES
    );
    let maximum_envelope = serde_json::to_vec(&json!({
        "jsonrpc": "2.0",
        "result": &result,
        "id": u64::MAX,
    }))
    .expect("maximum response envelope serializes");
    assert_eq!(maximum_envelope.len(), 5_333_829);
    assert!(maximum_envelope.len() > 5_333_336);
    assert!(maximum_envelope.len() <= MAX_RPC_BODY_BYTES as usize);
    assert_eq!(MAX_RPC_BODY_BYTES, 5_500_000);

    let maximum_refund = client
        .prepare_native_refund(PrepareNativeRefundRequest::new(
            context(
                &RunId::new(TEST_RUN).expect("run id"),
                Participant::Maker,
                "maximum-refund",
            ),
            expected_runtime,
            terms(),
        ))
        .await
        .expect("one maximum refund transaction fits the transport bound");
    assert_eq!(
        maximum_refund.refund.exact_bytes.as_slice().len(),
        MAX_TRANSACTION_BYTES
    );

    assert!(ExactTransactionBytes::new(vec![0; MAX_TRANSACTION_BYTES + 1]).is_err());
}

#[test]
fn endpoint_and_capability_configuration_is_loopback_only_bounded_and_redacted() {
    let expected_runtime = runtime(Participant::Maker, 100);
    let run = RunId::new("config-run-00001").expect("run id");
    for endpoint in [
        "http://localhost:1234",
        "http://192.0.2.1:1234",
        "https://127.0.0.1:1234",
        "http://127.0.0.1",
        "http://127.0.0.1:0",
        "http://user@127.0.0.1:1234",
        "http://127.0.0.1:1234/path",
        "http://127.0.0.1:1234?proxy=elsewhere",
        "http://127.0.0.1:1234#fragment",
    ] {
        let result = BridgeClient::connect(BridgeClientConfig::new(
            endpoint,
            SidecarCapability::new(MAKER_CAPABILITY).expect("valid capability"),
            run.clone(),
            expected_runtime.clone(),
            Duration::from_secs(1),
        ));
        assert!(result.is_err(), "accepted endpoint {endpoint}");
    }

    assert!(SidecarCapability::new("short").is_err());
    assert!(SidecarCapability::new("capability with whitespace 00000000000000").is_err());
    let capability = SidecarCapability::new(MAKER_CAPABILITY).expect("valid capability");
    assert_eq!(format!("{capability:?}"), "SidecarCapability([REDACTED])");
    let config = BridgeClientConfig::new(
        "http://127.0.0.1:1234",
        capability,
        run,
        expected_runtime,
        Duration::from_secs(1),
    );
    assert!(!format!("{config:?}").contains(MAKER_CAPABILITY));
}

#[test]
fn request_timeout_accepts_actor_deadline_and_rejects_larger_values() {
    let expected_runtime = runtime(Participant::Maker, 100);
    let run = RunId::new("timeout-config-run-00001").expect("run id");

    let accepted = BridgeClient::connect(BridgeClientConfig::new(
        "http://127.0.0.1:1234",
        SidecarCapability::new(MAKER_CAPABILITY).expect("valid capability"),
        run.clone(),
        expected_runtime.clone(),
        Duration::from_mins(2),
    ));
    assert!(accepted.is_ok(), "the actor's exact 120-second deadline");

    let rejected = BridgeClient::connect(BridgeClientConfig::new(
        "http://127.0.0.1:1234",
        SidecarCapability::new(MAKER_CAPABILITY).expect("valid capability"),
        run,
        expected_runtime,
        Duration::from_secs(121),
    ));
    assert!(rejected.is_err(), "timeouts above 120 seconds must fail");
}

#[test]
fn sensitive_protocol_values_are_not_exposed_by_debug() {
    let request = PrepareRevealingClaimRequest::new(
        MessageContext::new(
            RunId::new("redaction-run-01").expect("run id"),
            RequestId::new("redaction-request").expect("request id"),
            Participant::Maker,
        ),
        runtime(Participant::Maker, 110),
        terms(),
        txid(4),
        RevealingPreimage::new([0xab; 32]),
    );
    let prepared = prepared(9, 0xcd);
    assert!(!format!("{request:?}").contains(&"ab".repeat(32)));
    assert!(!format!("{prepared:?}").contains(&"cd".repeat(64)));
}
