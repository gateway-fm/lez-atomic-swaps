//! The LEZ v0.4.1 sidecar: transaction builders, signer, sequencer client,
//! planner and runtime boundary of one swap role.

#![forbid(unsafe_code)]

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod actor_identity;
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[allow(
    dead_code,
    reason = "STAGE-3: the bridge runtime and server that call these are not re-enabled yet"
)]
mod durable_reservation;
pub mod heartbeat;
pub mod message_signer;
#[allow(
    dead_code,
    reason = "STAGE-3: the bridge runtime and server that call these are not re-enabled yet"
)]
mod native_prepare;
#[allow(
    dead_code,
    reason = "STAGE-3: the bridge runtime and server that call these are not re-enabled yet"
)]
mod runtime;
pub mod sequencer_client;
mod server;
#[cfg(feature = "test-hooks")]
#[allow(
    dead_code,
    reason = "STAGE-3: the bridge runtime and server that call these are not re-enabled yet"
)]
mod test_hooks;
pub mod transactions;
mod xmr_stage_a_future_messages;

mod finalized_asset_observation;
#[allow(
    dead_code,
    reason = "STAGE-3: the bridge runtime that reads the finalized windows' ends is not re-enabled yet"
)]
mod finalized_claim_observation;
mod finalized_refund_observation;
mod finalized_xmr_observation;
mod m4_finalized_facts;

pub use finalized_asset_observation::FinalizedAssetObserver;
pub use finalized_claim_observation::{
    FinalizedIndexerApi, FinalizedWitnessedClaimObserver, FinalizedWitnessedFundingObserver,
    FinalizedWitnessedInitializationObserver, HistoricalAccount, ObservationError,
    OfficialIndexerRpc, decode_indexed_public, indexed_actor, read_genesis_bound_finalized_clock,
};
pub use finalized_refund_observation::FinalizedWitnessedRefundObserver;
pub use finalized_xmr_observation::FinalizedNativeXmrEffectObserver;
pub use m4_finalized_facts::{
    M4FinalizedAccountIds, M4FinalizedAccountNonce, M4FinalizedAccountPresence,
    StableM4FinalizedNonceSnapshot, read_stable_m4_finalized_nonce_snapshot,
    verify_finalized_escrow_program,
};

// STAGE-3 (bridge runtime, server, m4): the bridge runtime, the bridge
// server and the M4 composers are not ported to LEZ v0.4.1 yet. Re-enable
// exactly these lines once they are, and remove the four
// `#[allow(dead_code, reason = "STAGE-3: ...")]` attributes above:
//
// mod bridge_runtime;
// mod bridge_server;
// #[cfg(any(target_os = "linux", target_os = "macos"))]
// mod m4_stage_a_composer;
// #[cfg(any(target_os = "linux", target_os = "macos"))]
// mod m4_tag13_handoff;
//
// pub use bridge_runtime::{BridgeRuntime, BridgeRuntimeError};
// pub use bridge_server::{
//     BridgeServerCapability, BridgeServerCapabilityError, BridgeServerConfig, BridgeServerError,
//     BridgeServerHandle, start_bridge_server,
// };
// #[cfg(any(target_os = "linux", target_os = "macos"))]
// pub use m4_stage_a_composer::{
//     ActualLocalM4StageAConfig, M4_STAGE_A_DEPLOYMENT_RESIDUAL, M4StageAComposeReceipt,
//     M4StageAParameters, compose_m4_stage_a_actual_local, plan_m4_stage_a_unsigned_wire,
// };
// #[cfg(any(target_os = "linux", target_os = "macos"))]
// pub use m4_tag13_handoff::{
//     M4_TAG13_MAKER_RUNTIME_FILE, M4_TAG13_RECEIPT_FILE, M4_TAG13_TAKER_RUNTIME_FILE,
//     M4_TAG13_TERMS_FILE, M4Tag13BridgeInputs, M4Tag13Expectation, M4Tag13HandoffError,
//     M4Tag13HandoffReceipt, export_m4_tag13_handoff, m4_tag13_state_present,
//     verify_m4_tag13_bridge_handoff,
// };

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub use durable_reservation::{
    DurableReservationError, StateDirectoryLease, StateDirectoryLeaseError,
};
pub use native_prepare::{
    NativeEscrowPlanner, NativePrepareError, NonceSource, PlannedSigner,
    decode_prepared_for_signer, prepared_from_transaction, replan_allowed,
};
pub use runtime::{
    HealthProbe, OfficialNativeEscrowFacts, OfficialNodeRpc, PINNED_ESCROW_IMAGE_ID,
    RuntimeBoundary, RuntimeBoundaryError, RuntimeHealth, decode_official_public_transaction,
    descriptor_zone, validate_loopback_http_endpoint,
};
pub use server::{
    DescribeServerCapability, DescribeServerCapabilityError, DescribeServerConfig,
    DescribeServerError, DescribeServerHandle, start_describe_server,
};
pub use xmr_stage_a_future_messages::{
    M4StageAFinalizedNonces, M4StageAFutureMessageInput, M4StageAFutureMessagePlan,
    M4StageAFutureMessagePlanError, M4StageAPlannedNonces, plan_m4_stage_a_future_messages,
};
