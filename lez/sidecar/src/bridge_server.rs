use std::{
    collections::BTreeMap,
    fmt,
    fs::{self, File},
    future::Future,
    io::{self, Write as _},
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::Arc,
};

use jsonrpsee::{RpcModule, server::ServerBuilder, types::ErrorObjectOwned};
use lez_bridge_protocol::{
    ClassifyFinalizedNativeXmrEffectV3Request, METHOD_CLASSIFY_FINALIZED_NATIVE_XMR_EFFECT_V3,
    METHOD_COMPLETE_NATIVE_XMR_CLAIM_V3, METHOD_COMPLETE_NATIVE_XMR_REFUND_V3,
    METHOD_OBSERVE_NATIVE_XMR_ESCROW_TIP_V3, METHOD_PREPARE_NATIVE_XMR_CLAIM_AUTHORIZATION_V3,
    METHOD_PREPARE_NATIVE_XMR_CLAIM_V3, METHOD_PREPARE_NATIVE_XMR_ESCROW_V3,
    METHOD_PREPARE_NATIVE_XMR_PUNISH_V3, METHOD_PREPARE_NATIVE_XMR_REFUND_V3,
    METHOD_SUBMIT_NATIVE_XMR_CLAIM_AUTHORIZATION_V3, ObserveNativeXmrEscrowTipV3Request,
    XmrNativeEscrowTermsV3,
};
use lez_bridge_protocol::{
    ClassifyFinalizedWitnessedInitializationRequest, CompleteWitnessedClaimRequest,
    CompleteWitnessedClaimResult, DescribeRuntimeRequest, DescribeRuntimeResult, ErrorCode,
    ErrorMessage, MAX_RPC_BODY_BYTES, METHOD_CLASSIFY_FINALIZED_WITNESSED_CLAIM,
    METHOD_CLASSIFY_FINALIZED_WITNESSED_FUNDING,
    METHOD_CLASSIFY_FINALIZED_WITNESSED_INITIALIZATION, METHOD_COMPLETE_WITNESSED_CLAIM,
    METHOD_DESCRIBE_RUNTIME, METHOD_OBSERVE_CURRENT_CLOCK, METHOD_OBSERVE_ESCROW,
    METHOD_OBSERVE_FINALIZED_CLOCK, METHOD_OBSERVE_FINALIZED_WITNESSED_CLAIM,
    METHOD_OBSERVE_FINALIZED_WITNESSED_FUNDING, METHOD_OBSERVE_NATIVE_REFUND,
    METHOD_OBSERVE_REVEALING_CLAIM, METHOD_OBSERVE_WITNESSED_ESCROW,
    METHOD_PREPARE_CURRENT_PROFILE_CLOCK, METHOD_PREPARE_NATIVE_ESCROW,
    METHOD_PREPARE_NATIVE_REFUND, METHOD_PREPARE_REVEALING_CLAIM,
    METHOD_PREPARE_WITNESSED_ASSET_ESCROW_V2, METHOD_PREPARE_WITNESSED_CLAIM,
    METHOD_PREPARE_WITNESSED_ESCROW, METHOD_SUBMIT_TRANSACTION,
    METHOD_SUPERSEDE_NATIVE_ESCROW_PREPARE, METHOD_SUPERSEDE_REVEALING_CLAIM,
    METHOD_VERIFY_CURRENT_PROFILE_CLOCK, MessageContext, ObserveCurrentClockRequest,
    ObserveEscrowRequest, ObserveFinalizedClockRequest, ObserveFinalizedWitnessedClaimRequest,
    ObserveFinalizedWitnessedFundingRequest, ObserveNativeRefundRequest,
    ObserveRevealingClaimRequest, ObserveWitnessedEscrowRequest, Participant,
    PrepareCurrentProfileClockRequest, PrepareNativeEscrowRequest, PrepareNativeEscrowResult,
    PrepareNativeRefundRequest, PrepareNativeRefundResult, PrepareRevealingClaimRequest,
    PrepareRevealingClaimResult, PrepareWitnessedClaimRequest, PrepareWitnessedClaimResult,
    PrepareWitnessedEscrowRequest, PrepareWitnessedEscrowResult, ProtocolErrorReply, RUN_ID_HEADER,
    RunId, SIDECAR_ROLE_HEADER, SubmitTransactionRequest, SupersedeNativeEscrowPrepareRequest,
    SupersedeNativeEscrowPrepareResult, VerifyCurrentProfileClockRequest,
};
use lez_bridge_protocol::{
    METHOD_CLASSIFY_FINALIZED_WITNESSED_ASSET_CLAIM_V2,
    METHOD_CLASSIFY_FINALIZED_WITNESSED_ASSET_FUNDING_V2,
    METHOD_CLASSIFY_FINALIZED_WITNESSED_ASSET_INITIALIZATION_V2,
    METHOD_COMPLETE_WITNESSED_ASSET_CLAIM_V2, METHOD_OBSERVE_FINALIZED_WITNESSED_ASSET_CLAIM_V2,
    METHOD_OBSERVE_WITNESSED_ASSET_ESCROW_V2, METHOD_OBSERVE_WITNESSED_ASSET_REFUND_V2,
    METHOD_PREPARE_WITNESSED_ASSET_CLAIM_V2, METHOD_PREPARE_WITNESSED_ASSET_REFUND_V2,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use tokio::sync::Mutex;
use tower::ServiceBuilder;
use tower_http::validate_request::ValidateRequestHeaderLayer;
use zeroize::Zeroize as _;

use crate::{BridgeRuntime, BridgeRuntimeError, transactions::AggregateSubmissionRefusal};

const MIN_CAPABILITY_BYTES: usize = 32;
const MAX_CAPABILITY_BYTES: usize = 128;
const STORE_SCHEMA_VERSION: u16 = 1;
const MAX_STORE_BYTES: u64 = 64 * 1024 * 1024;
const MAX_STORE_ENTRIES: usize = 4_096;
const PROTOCOL_ERROR_NUMBER: i32 = -32_010;
const PROTOCOL_ERROR_SUMMARY: &str = "LEZ bridge request failed";
const MAX_REQUEST_ERROR_EVENT_BYTES: usize = 256;

/// A bounded bearer capability dedicated to one local sidecar.
pub struct BridgeServerCapability(String);

impl BridgeServerCapability {
    /// Creates a capability in the bridge client's safe HTTP-header grammar.
    ///
    /// # Errors
    ///
    /// Rejects values outside 32..=128 bytes or the bounded header grammar.
    pub fn new(value: impl Into<String>) -> Result<Self, BridgeServerCapabilityError> {
        let mut value = value.into();
        if (MIN_CAPABILITY_BYTES..=MAX_CAPABILITY_BYTES).contains(&value.len())
            && value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
        {
            Ok(Self(value))
        } else {
            value.zeroize();
            Err(BridgeServerCapabilityError)
        }
    }
}

impl Drop for BridgeServerCapability {
    fn drop(&mut self) {
        self.0.zeroize();
    }
}

impl fmt::Debug for BridgeServerCapability {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("BridgeServerCapability([REDACTED])")
    }
}

/// A server capability failed its bounded grammar.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
#[error("sidecar capability must be 32..=128 ASCII characters from [A-Za-z0-9._-]")]
pub struct BridgeServerCapabilityError;

/// Immutable composed-run, authentication, and durable-cache configuration.
pub struct BridgeServerConfig {
    run_id: RunId,
    capability: BridgeServerCapability,
    idempotency_path: PathBuf,
    listen_address: SocketAddr,
}

impl BridgeServerConfig {
    /// Binds one run and one owner-only durable actor state file.
    /// A zero loopback port requests an OS-assigned collision-free port.
    #[must_use]
    pub const fn new(
        run_id: RunId,
        capability: BridgeServerCapability,
        idempotency_path: PathBuf,
        listen_address: SocketAddr,
    ) -> Self {
        Self {
            run_id,
            capability,
            idempotency_path,
            listen_address,
        }
    }
}

impl fmt::Debug for BridgeServerConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("BridgeServerConfig")
            .field("run_id", &self.run_id)
            .field("capability", &self.capability)
            .field("idempotency_path", &"[REDACTED]")
            .field("listen_address", &self.listen_address)
            .finish()
    }
}

/// Durable state, listener, runtime-health, or shutdown failure.
#[derive(Debug, thiserror::Error)]
pub enum BridgeServerError {
    /// Durable request state could not be safely read or replaced.
    #[error("durable bridge request state is unavailable")]
    DurableState(#[source] io::Error),
    /// Existing state is malformed or belongs to another run/runtime.
    #[error("durable bridge request state does not match this sidecar")]
    InvalidDurableState,
    /// The official runtime health gate failed before binding.
    #[error("official runtime health gate failed")]
    Runtime,
    /// The authenticated loopback listener could not be constructed.
    #[error("authenticated loopback bridge listener is unavailable")]
    Bind,
    /// The running listener could not be stopped cleanly.
    #[error("bridge server could not be stopped")]
    Stop,
}

/// Running authenticated loopback bridge server.
pub struct BridgeServerHandle {
    endpoint: String,
    handle: jsonrpsee::server::ServerHandle,
}

impl fmt::Debug for BridgeServerHandle {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("BridgeServerHandle")
            .field("endpoint", &self.endpoint)
            .finish_non_exhaustive()
    }
}

impl BridgeServerHandle {
    /// Returns the literal-loopback ephemeral HTTP endpoint.
    #[must_use]
    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    /// Stops the listener and waits for all server tasks.
    ///
    /// # Errors
    ///
    /// Returns an error if the listener was already stopped elsewhere.
    pub async fn stop(self) -> Result<(), BridgeServerError> {
        self.handle.stop().map_err(|_| BridgeServerError::Stop)?;
        self.handle.stopped().await;
        Ok(())
    }
}

#[derive(Clone)]
struct ServerState {
    run_id: RunId,
    runtime: Arc<BridgeRuntime>,
    store: Arc<Mutex<DurableStore>>,
}

impl fmt::Debug for ServerState {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ServerState")
            .field("run_id", &self.run_id)
            .field("runtime", &self.runtime)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PersistedStore {
    schema_version: u16,
    run_id: RunId,
    runtime: lez_bridge_protocol::RuntimeDescriptor,
    entries: BTreeMap<String, PersistedEntry>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PersistedEntry {
    method: String,
    request_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    replay_request: Option<Value>,
    outcome: PersistedOutcome,
    /// Earlier decisions of the same request, oldest first: a submission that
    /// is decided on the chain again keeps its first acceptance here, so the
    /// journal is history, never an overwrite, and a crash between a decision
    /// and its record replays deterministically.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    earlier_outcomes: Vec<PersistedOutcome>,
    /// When the request id was first recorded, in the store's own order
    /// (older stores lack it and read as zero, the oldest): the capacity
    /// rule evicts settled submissions oldest first.
    #[serde(default)]
    sequence: u64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
enum PersistedOutcome {
    Success(Value),
    Error(ProtocolErrorReply),
    SubmissionInFlight(ProtocolErrorReply),
    Repeatable,
}

#[derive(Debug)]
struct DurableStore {
    path: PathBuf,
    persisted: PersistedStore,
}

type RestoredRequests = (
    Option<(PrepareNativeEscrowRequest, PrepareNativeEscrowResult)>,
    Option<(PrepareWitnessedEscrowRequest, PrepareWitnessedEscrowResult)>,
    Option<(PrepareRevealingClaimRequest, PrepareRevealingClaimResult)>,
    Option<(PrepareWitnessedClaimRequest, PrepareWitnessedClaimResult)>,
    Option<(CompleteWitnessedClaimRequest, CompleteWitnessedClaimResult)>,
    Option<(PrepareNativeRefundRequest, PrepareNativeRefundResult)>,
    Option<(
        lez_bridge_protocol::PrepareWitnessedAssetEscrowV2Request,
        lez_bridge_protocol::PrepareWitnessedAssetEscrowV2Result,
    )>,
    Option<(
        lez_bridge_protocol::PrepareWitnessedAssetClaimV2Request,
        lez_bridge_protocol::PrepareWitnessedAssetClaimV2Result,
    )>,
    Option<(
        lez_bridge_protocol::CompleteWitnessedAssetClaimV2Request,
        lez_bridge_protocol::CompleteWitnessedAssetClaimV2Result,
    )>,
    Option<(
        lez_bridge_protocol::PrepareWitnessedAssetRefundV2Request,
        lez_bridge_protocol::PrepareWitnessedAssetRefundV2Result,
    )>,
    Option<(
        lez_bridge_protocol::PrepareNativeXmrEscrowV3Request,
        lez_bridge_protocol::PrepareNativeXmrEscrowV3Result,
    )>,
    Option<(
        lez_bridge_protocol::PrepareNativeXmrClaimAuthorizationV3Request,
        lez_bridge_protocol::PrepareNativeXmrClaimAuthorizationV3Result,
    )>,
    Option<
        Box<(
            lez_bridge_protocol::PrepareNativeXmrClaimV3Request,
            lez_bridge_protocol::PrepareNativeXmrClaimV3Result,
        )>,
    >,
    Option<
        Box<(
            lez_bridge_protocol::CompleteNativeXmrClaimV3Request,
            lez_bridge_protocol::CompleteNativeXmrClaimV3Result,
        )>,
    >,
    Option<
        Box<(
            lez_bridge_protocol::PrepareNativeXmrRefundV3Request,
            lez_bridge_protocol::PrepareNativeXmrRefundV3Result,
        )>,
    >,
    Option<
        Box<(
            lez_bridge_protocol::CompleteNativeXmrRefundV3Request,
            lez_bridge_protocol::CompleteNativeXmrRefundV3Result,
        )>,
    >,
    Option<(
        lez_bridge_protocol::PrepareNativeXmrPunishV3Request,
        lez_bridge_protocol::PrepareNativeXmrPunishV3Result,
    )>,
    Vec<(
        SupersedeNativeEscrowPrepareRequest,
        SupersedeNativeEscrowPrepareResult,
    )>,
);

impl DurableStore {
    fn open(
        path: PathBuf,
        run_id: &RunId,
        runtime: &lez_bridge_protocol::RuntimeDescriptor,
    ) -> Result<Self, BridgeServerError> {
        let persisted = if path.exists() {
            let link = fs::symlink_metadata(&path).map_err(BridgeServerError::DurableState)?;
            if link.file_type().is_symlink() {
                return Err(BridgeServerError::InvalidDurableState);
            }
            let metadata = fs::metadata(&path).map_err(BridgeServerError::DurableState)?;
            if !metadata.is_file() || metadata.len() == 0 || metadata.len() > MAX_STORE_BYTES {
                return Err(BridgeServerError::InvalidDurableState);
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                if metadata.permissions().mode() & 0o077 != 0 {
                    return Err(BridgeServerError::InvalidDurableState);
                }
            }
            serde_json::from_slice(&fs::read(&path).map_err(BridgeServerError::DurableState)?)
                .map_err(|_| BridgeServerError::InvalidDurableState)?
        } else {
            PersistedStore {
                schema_version: STORE_SCHEMA_VERSION,
                run_id: run_id.clone(),
                runtime: runtime.clone(),
                entries: BTreeMap::new(),
            }
        };
        if persisted.schema_version != STORE_SCHEMA_VERSION
            || &persisted.run_id != run_id
            || &persisted.runtime != runtime
            || persisted.entries.len() > MAX_STORE_ENTRIES
            || !persisted.entries.iter().all(|(request_id, entry)| {
                lez_bridge_protocol::RequestId::new(request_id).is_ok()
                    && valid_method(&entry.method)
                    && entry.request_sha256.len() == 64
                    && entry
                        .request_sha256
                        .bytes()
                        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
                    && entry.replay_request.as_ref().is_none_or(|_| {
                        matches!(
                            entry.method.as_str(),
                            METHOD_PREPARE_CURRENT_PROFILE_CLOCK
                                | METHOD_PREPARE_NATIVE_ESCROW
                                | METHOD_SUPERSEDE_NATIVE_ESCROW_PREPARE
                                | METHOD_SUPERSEDE_REVEALING_CLAIM
                                | METHOD_PREPARE_WITNESSED_ESCROW
                                | METHOD_PREPARE_REVEALING_CLAIM
                                | METHOD_PREPARE_WITNESSED_CLAIM
                                | METHOD_COMPLETE_WITNESSED_CLAIM
                                | METHOD_PREPARE_NATIVE_REFUND
                                | METHOD_PREPARE_WITNESSED_ASSET_ESCROW_V2
                                | METHOD_PREPARE_WITNESSED_ASSET_CLAIM_V2
                                | METHOD_COMPLETE_WITNESSED_ASSET_CLAIM_V2
                                | METHOD_PREPARE_WITNESSED_ASSET_REFUND_V2
                                | METHOD_PREPARE_NATIVE_XMR_ESCROW_V3
                                | METHOD_PREPARE_NATIVE_XMR_CLAIM_AUTHORIZATION_V3
                                | METHOD_PREPARE_NATIVE_XMR_CLAIM_V3
                                | METHOD_COMPLETE_NATIVE_XMR_CLAIM_V3
                                | METHOD_PREPARE_NATIVE_XMR_REFUND_V3
                                | METHOD_COMPLETE_NATIVE_XMR_REFUND_V3
                                | METHOD_PREPARE_NATIVE_XMR_PUNISH_V3
                        )
                    })
            })
        {
            return Err(BridgeServerError::InvalidDurableState);
        }
        let store = Self { path, persisted };
        if !store.path.exists() {
            store.persist()?;
        }
        Ok(store)
    }

    fn persist(&self) -> Result<(), BridgeServerError> {
        let parent = self
            .path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        if !parent.is_dir() {
            return Err(BridgeServerError::InvalidDurableState);
        }
        let mut temporary =
            tempfile::NamedTempFile::new_in(parent).map_err(BridgeServerError::DurableState)?;
        serde_json::to_writer(&mut temporary, &self.persisted)
            .map_err(io::Error::other)
            .map_err(BridgeServerError::DurableState)?;
        temporary.flush().map_err(BridgeServerError::DurableState)?;
        temporary
            .as_file()
            .sync_all()
            .map_err(BridgeServerError::DurableState)?;
        if temporary
            .as_file()
            .metadata()
            .map_err(BridgeServerError::DurableState)?
            .len()
            > MAX_STORE_BYTES
        {
            return Err(BridgeServerError::InvalidDurableState);
        }
        temporary
            .persist(&self.path)
            .map_err(|error| BridgeServerError::DurableState(error.error))?;
        File::open(parent)
            .and_then(|directory| directory.sync_all())
            .map_err(BridgeServerError::DurableState)
    }

    fn replay(
        &self,
        request_id: &str,
        method: &str,
        request_sha256: &str,
    ) -> Result<Option<PersistedOutcome>, OperationFailure> {
        let Some(entry) = self.persisted.entries.get(request_id) else {
            return Ok(None);
        };
        if entry.method != method || entry.request_sha256 != request_sha256 {
            return Err(OperationFailure::invalid_request(
                "request id was already used for a different request",
            ));
        }
        if matches!(entry.outcome, PersistedOutcome::Repeatable) {
            Ok(None)
        } else {
            Ok(Some(entry.outcome.clone()))
        }
    }

    fn reserve_submission(
        &mut self,
        method: &'static str,
        context: &MessageContext,
        request_sha256: &str,
    ) -> Result<(), OperationFailure> {
        // A submission decided again keeps every earlier decision of its
        // request id behind the new in-flight marker.
        let earlier_outcomes =
            if let Some(previous) = self.persisted.entries.get(context.request_id.as_str()) {
                let mut earlier = previous.earlier_outcomes.clone();
                if !matches!(previous.outcome, PersistedOutcome::Repeatable) {
                    earlier.push(previous.outcome.clone());
                }
                earlier
            } else {
                self.ensure_capacity()?;
                Vec::new()
            };
        let sequence = self.sequence_of(context.request_id.as_str());
        self.persisted.entries.insert(
            context.request_id.as_str().to_owned(),
            PersistedEntry {
                method: method.to_owned(),
                request_sha256: request_sha256.to_owned(),
                replay_request: None,
                outcome: PersistedOutcome::SubmissionInFlight(protocol_reply(
                    context,
                    OperationFailure {
                        code: ErrorCode::UnknownSubmissionOutcome,
                        message: "official node submission outcome is unknown",
                    },
                )),
                earlier_outcomes,
                sequence,
            },
        );
        self.persist().map_err(|_| OperationFailure::internal())
    }

    fn finish(
        &mut self,
        method: &str,
        context: &MessageContext,
        request_sha256: String,
        replay_request: Option<Value>,
        outcome: PersistedOutcome,
    ) -> Result<(), OperationFailure> {
        if !self
            .persisted
            .entries
            .contains_key(context.request_id.as_str())
        {
            self.ensure_capacity()?;
        }
        // The in-flight marker a submission reserved carries the earlier
        // decisions; the final outcome replaces the marker and keeps them.
        let earlier_outcomes = self
            .persisted
            .entries
            .get(context.request_id.as_str())
            .map(|previous| {
                let mut earlier = previous.earlier_outcomes.clone();
                if !matches!(previous.outcome, PersistedOutcome::SubmissionInFlight(_)) {
                    earlier.push(previous.outcome.clone());
                }
                earlier
            })
            .unwrap_or_default();
        let sequence = self.sequence_of(context.request_id.as_str());
        self.persisted.entries.insert(
            context.request_id.as_str().to_owned(),
            PersistedEntry {
                method: method.to_owned(),
                request_sha256,
                replay_request,
                outcome,
                earlier_outcomes,
                sequence,
            },
        );
        self.persist().map_err(|_| OperationFailure::internal())
    }

    /// The sequence of `request_id`: its own when recorded, else the next.
    fn sequence_of(&self, request_id: &str) -> u64 {
        self.persisted.entries.get(request_id).map_or_else(
            || {
                self.persisted
                    .entries
                    .values()
                    .map(|entry| entry.sequence)
                    .max()
                    .map_or(1, |latest| latest.saturating_add(1))
            },
            |entry| entry.sequence,
        )
    }

    /// Makes room for one more request id. A full store evicts, in order:
    /// one repeatable entry (a read, which keeps no outcome: only its id's
    /// binding to its request goes, and a read is safe to run again), then
    /// the oldest settled submission (a superseded transaction's: every
    /// re-plan of a claim or punishment is a new transaction with a request
    /// id of its own, and the current one is the newest). Preparations,
    /// which the store restores at start, and submissions in flight are
    /// never evicted; a store full of them refuses the request.
    ///
    /// Without eviction, reads with fresh ids (the Taker's clock and scan
    /// watch) or a long run of re-plans filled the store's 4,096 entries,
    /// and every later request of the swap was refused.
    fn ensure_capacity(&mut self) -> Result<(), OperationFailure> {
        if self.persisted.entries.len() < MAX_STORE_ENTRIES {
            return Ok(());
        }
        let repeatable = self
            .persisted
            .entries
            .iter()
            .find(|(_, entry)| matches!(entry.outcome, PersistedOutcome::Repeatable))
            .map(|(id, _)| id.clone());
        let evicted = repeatable.or_else(|| {
            self.persisted
                .entries
                .iter()
                .filter(|(_, entry)| {
                    is_submission_method(&entry.method)
                        && matches!(
                            entry.outcome,
                            PersistedOutcome::Success(_) | PersistedOutcome::Error(_)
                        )
                })
                .min_by_key(|(_, entry)| entry.sequence)
                .map(|(id, _)| id.clone())
        });
        let Some(evicted) = evicted else {
            return Err(OperationFailure::internal());
        };
        self.persisted.entries.remove(&evicted);
        Ok(())
    }

    #[allow(
        clippy::too_many_lines,
        reason = "every durable protocol method is restored through one exhaustive typed match"
    )]
    fn restore_requests(&self) -> Result<RestoredRequests, BridgeServerError> {
        let mut prepare = None;
        let mut witnessed_escrow = None;
        let mut claim = None;
        let mut witnessed = None;
        let mut completed_witnessed = None;
        let mut refund = None;
        let mut asset_escrow_v2 = None;
        let mut asset_claim_v2 = None;
        let mut completed_asset_claim_v2 = None;
        let mut asset_refund_v2 = None;
        let mut xmr_escrow_v3 = None;
        let mut xmr_claim_authorization_v3 = None;
        let mut xmr_claim_v3 = None;
        let mut completed_xmr_claim_v3 = None;
        let mut xmr_refund_v3 = None;
        let mut completed_xmr_refund_v3 = None;
        let mut xmr_punish_v3 = None;
        let mut supersessions = Vec::new();
        for entry in self.persisted.entries.values() {
            let PersistedOutcome::Success(value) = &entry.outcome else {
                continue;
            };
            let Some(request) = entry.replay_request.clone() else {
                continue;
            };
            if hex::encode(Sha256::digest(
                serde_json::to_vec(&request).map_err(|_| BridgeServerError::InvalidDurableState)?,
            )) != entry.request_sha256
            {
                return Err(BridgeServerError::InvalidDurableState);
            }
            match entry.method.as_str() {
                // Every supersession replays (idempotent by the superseded
                // identities), so the journal's key order does not matter.
                METHOD_SUPERSEDE_NATIVE_ESCROW_PREPARE => {
                    supersessions.push((
                        serde_json::from_value(request)
                            .map_err(|_| BridgeServerError::InvalidDurableState)?,
                        serde_json::from_value(value.clone())
                            .map_err(|_| BridgeServerError::InvalidDurableState)?,
                    ));
                }
                METHOD_PREPARE_NATIVE_ESCROW if prepare.is_none() => {
                    prepare = Some((
                        serde_json::from_value(request)
                            .map_err(|_| BridgeServerError::InvalidDurableState)?,
                        serde_json::from_value(value.clone())
                            .map_err(|_| BridgeServerError::InvalidDurableState)?,
                    ));
                }
                METHOD_PREPARE_WITNESSED_ESCROW if witnessed_escrow.is_none() => {
                    witnessed_escrow = Some((
                        serde_json::from_value(request)
                            .map_err(|_| BridgeServerError::InvalidDurableState)?,
                        serde_json::from_value(value.clone())
                            .map_err(|_| BridgeServerError::InvalidDurableState)?,
                    ));
                }
                METHOD_PREPARE_REVEALING_CLAIM if claim.is_none() => {
                    claim = Some((
                        serde_json::from_value(request)
                            .map_err(|_| BridgeServerError::InvalidDurableState)?,
                        serde_json::from_value(value.clone())
                            .map_err(|_| BridgeServerError::InvalidDurableState)?,
                    ));
                }
                METHOD_PREPARE_WITNESSED_CLAIM if witnessed.is_none() => {
                    witnessed = Some((
                        serde_json::from_value(request)
                            .map_err(|_| BridgeServerError::InvalidDurableState)?,
                        serde_json::from_value(value.clone())
                            .map_err(|_| BridgeServerError::InvalidDurableState)?,
                    ));
                }
                METHOD_COMPLETE_WITNESSED_CLAIM if completed_witnessed.is_none() => {
                    completed_witnessed = Some((
                        serde_json::from_value(request)
                            .map_err(|_| BridgeServerError::InvalidDurableState)?,
                        serde_json::from_value(value.clone())
                            .map_err(|_| BridgeServerError::InvalidDurableState)?,
                    ));
                }
                METHOD_PREPARE_NATIVE_REFUND if refund.is_none() => {
                    refund = Some((
                        serde_json::from_value(request)
                            .map_err(|_| BridgeServerError::InvalidDurableState)?,
                        serde_json::from_value(value.clone())
                            .map_err(|_| BridgeServerError::InvalidDurableState)?,
                    ));
                }
                METHOD_PREPARE_WITNESSED_ASSET_ESCROW_V2 if asset_escrow_v2.is_none() => {
                    asset_escrow_v2 = Some((
                        serde_json::from_value(request)
                            .map_err(|_| BridgeServerError::InvalidDurableState)?,
                        serde_json::from_value(value.clone())
                            .map_err(|_| BridgeServerError::InvalidDurableState)?,
                    ));
                }
                METHOD_PREPARE_WITNESSED_ASSET_CLAIM_V2 if asset_claim_v2.is_none() => {
                    asset_claim_v2 = Some((
                        serde_json::from_value(request)
                            .map_err(|_| BridgeServerError::InvalidDurableState)?,
                        serde_json::from_value(value.clone())
                            .map_err(|_| BridgeServerError::InvalidDurableState)?,
                    ));
                }
                METHOD_COMPLETE_WITNESSED_ASSET_CLAIM_V2 if completed_asset_claim_v2.is_none() => {
                    completed_asset_claim_v2 = Some((
                        serde_json::from_value(request)
                            .map_err(|_| BridgeServerError::InvalidDurableState)?,
                        serde_json::from_value(value.clone())
                            .map_err(|_| BridgeServerError::InvalidDurableState)?,
                    ));
                }
                METHOD_PREPARE_WITNESSED_ASSET_REFUND_V2 if asset_refund_v2.is_none() => {
                    asset_refund_v2 = Some((
                        serde_json::from_value(request)
                            .map_err(|_| BridgeServerError::InvalidDurableState)?,
                        serde_json::from_value(value.clone())
                            .map_err(|_| BridgeServerError::InvalidDurableState)?,
                    ));
                }
                METHOD_PREPARE_NATIVE_XMR_ESCROW_V3 if xmr_escrow_v3.is_none() => {
                    xmr_escrow_v3 = Some((
                        serde_json::from_value(request)
                            .map_err(|_| BridgeServerError::InvalidDurableState)?,
                        serde_json::from_value(value.clone())
                            .map_err(|_| BridgeServerError::InvalidDurableState)?,
                    ));
                }
                METHOD_PREPARE_NATIVE_XMR_CLAIM_AUTHORIZATION_V3
                    if xmr_claim_authorization_v3.is_none() =>
                {
                    xmr_claim_authorization_v3 = Some((
                        serde_json::from_value(request)
                            .map_err(|_| BridgeServerError::InvalidDurableState)?,
                        serde_json::from_value(value.clone())
                            .map_err(|_| BridgeServerError::InvalidDurableState)?,
                    ));
                }
                METHOD_PREPARE_NATIVE_XMR_CLAIM_V3 if xmr_claim_v3.is_none() => {
                    xmr_claim_v3 = Some(Box::new((
                        serde_json::from_value(request)
                            .map_err(|_| BridgeServerError::InvalidDurableState)?,
                        serde_json::from_value(value.clone())
                            .map_err(|_| BridgeServerError::InvalidDurableState)?,
                    )));
                }
                METHOD_COMPLETE_NATIVE_XMR_CLAIM_V3 if completed_xmr_claim_v3.is_none() => {
                    completed_xmr_claim_v3 = Some(Box::new((
                        serde_json::from_value(request)
                            .map_err(|_| BridgeServerError::InvalidDurableState)?,
                        serde_json::from_value(value.clone())
                            .map_err(|_| BridgeServerError::InvalidDurableState)?,
                    )));
                }
                METHOD_PREPARE_NATIVE_XMR_REFUND_V3 if xmr_refund_v3.is_none() => {
                    xmr_refund_v3 = Some(Box::new((
                        serde_json::from_value(request)
                            .map_err(|_| BridgeServerError::InvalidDurableState)?,
                        serde_json::from_value(value.clone())
                            .map_err(|_| BridgeServerError::InvalidDurableState)?,
                    )));
                }
                METHOD_COMPLETE_NATIVE_XMR_REFUND_V3 if completed_xmr_refund_v3.is_none() => {
                    completed_xmr_refund_v3 = Some(Box::new((
                        serde_json::from_value(request)
                            .map_err(|_| BridgeServerError::InvalidDurableState)?,
                        serde_json::from_value(value.clone())
                            .map_err(|_| BridgeServerError::InvalidDurableState)?,
                    )));
                }
                METHOD_PREPARE_NATIVE_XMR_PUNISH_V3 if xmr_punish_v3.is_none() => {
                    xmr_punish_v3 = Some((
                        serde_json::from_value(request)
                            .map_err(|_| BridgeServerError::InvalidDurableState)?,
                        serde_json::from_value(value.clone())
                            .map_err(|_| BridgeServerError::InvalidDurableState)?,
                    ));
                }
                METHOD_PREPARE_NATIVE_ESCROW
                | METHOD_PREPARE_WITNESSED_ESCROW
                | METHOD_PREPARE_REVEALING_CLAIM
                | METHOD_PREPARE_WITNESSED_CLAIM
                | METHOD_COMPLETE_WITNESSED_CLAIM
                | METHOD_PREPARE_NATIVE_REFUND
                | METHOD_PREPARE_WITNESSED_ASSET_ESCROW_V2
                | METHOD_PREPARE_WITNESSED_ASSET_CLAIM_V2
                | METHOD_COMPLETE_WITNESSED_ASSET_CLAIM_V2
                | METHOD_PREPARE_WITNESSED_ASSET_REFUND_V2
                | METHOD_PREPARE_NATIVE_XMR_ESCROW_V3
                | METHOD_PREPARE_NATIVE_XMR_CLAIM_AUTHORIZATION_V3
                | METHOD_PREPARE_NATIVE_XMR_CLAIM_V3
                | METHOD_COMPLETE_NATIVE_XMR_CLAIM_V3
                | METHOD_PREPARE_NATIVE_XMR_REFUND_V3
                | METHOD_COMPLETE_NATIVE_XMR_REFUND_V3
                | METHOD_PREPARE_NATIVE_XMR_PUNISH_V3 => {
                    return Err(BridgeServerError::InvalidDurableState);
                }
                _ => {}
            }
        }
        Ok((
            prepare,
            witnessed_escrow,
            claim,
            witnessed,
            completed_witnessed,
            refund,
            asset_escrow_v2,
            asset_claim_v2,
            completed_asset_claim_v2,
            asset_refund_v2,
            xmr_escrow_v3,
            xmr_claim_authorization_v3,
            xmr_claim_v3,
            completed_xmr_claim_v3,
            xmr_refund_v3,
            completed_xmr_refund_v3,
            xmr_punish_v3,
            supersessions,
        ))
    }
}

#[derive(Clone, Copy, Debug)]
struct OperationFailure {
    code: ErrorCode,
    message: &'static str,
}

#[derive(Serialize)]
struct RequestErrorEvent<'a> {
    event: &'static str,
    method: &'a str,
    sidecar_role: Participant,
    error_code: ErrorCode,
}

impl OperationFailure {
    const fn invalid_request(message: &'static str) -> Self {
        Self {
            code: ErrorCode::InvalidRequest,
            message,
        }
    }

    const fn internal() -> Self {
        Self {
            code: ErrorCode::Internal,
            message: "durable bridge request outcome is unavailable",
        }
    }
}

impl From<BridgeRuntimeError> for OperationFailure {
    fn from(value: BridgeRuntimeError) -> Self {
        match value {
            BridgeRuntimeError::Planner | BridgeRuntimeError::InvalidObservation => Self {
                code: ErrorCode::InvalidTransaction,
                message: "LEZ v0.4.1 bridge validation failed",
            },
            BridgeRuntimeError::Reverted => Self {
                code: ErrorCode::InvalidTransaction,
                message: "the observed LEZ v0.4.1 transaction is included and reverted",
            },
            BridgeRuntimeError::Unavailable => Self {
                code: ErrorCode::Unavailable,
                message: "a required LEZ v0.4.1 operation is unavailable",
            },
            // The finalized escrow does not allow the aggregate-signed
            // transaction yet (its state, custody or fee budget is not
            // finalized): nothing was sent, and the request may be tried again.
            BridgeRuntimeError::AggregateSubmissionRefused(
                AggregateSubmissionRefusal::WrongState
                | AggregateSubmissionRefusal::CustodyShort
                | AggregateSubmissionRefusal::BudgetShort,
            ) => Self {
                code: ErrorCode::Unavailable,
                message: "the finalized escrow does not allow the aggregate-signed transaction yet",
            },
            // The aggregate account's nonce is spent or the window closes
            // within the margin: sent now, the transaction could only revert.
            BridgeRuntimeError::AggregateSubmissionRefused(
                AggregateSubmissionRefusal::NonceSpent | AggregateSubmissionRefusal::WindowMargin,
            ) => Self {
                code: ErrorCode::InvalidTransaction,
                message: "the aggregate-signed transaction could only revert and is not sent",
            },
            BridgeRuntimeError::MovingTip => Self {
                code: ErrorCode::MovingTip,
                message: "the LEZ v0.4.1 tip moved during observation",
            },
            BridgeRuntimeError::AmbiguousDiscovery => Self {
                code: ErrorCode::AmbiguousDiscovery,
                message: "LEZ v0.4.1 discovery matched more than once",
            },
            BridgeRuntimeError::ConflictingDiscovery => Self {
                code: ErrorCode::ConflictingDiscovery,
                message: "LEZ v0.4.1 discovery conflicted with the signed transcript",
            },
            BridgeRuntimeError::UnknownSubmissionOutcome => Self {
                code: ErrorCode::UnknownSubmissionOutcome,
                message: "official node submission outcome is unknown",
            },
            BridgeRuntimeError::DepositorBalanceInsufficient => Self {
                code: ErrorCode::DepositorBalanceInsufficient,
                message: "LEZ depositor balance is below the native escrow amount and fees",
            },
            BridgeRuntimeError::ReplanExhausted => Self {
                code: ErrorCode::ReplanExhausted,
                message: "the native escrow pair was re-planned the maximum number of times",
            },
            BridgeRuntimeError::EscrowAlreadyInitialized => Self {
                code: ErrorCode::EscrowAlreadyInitialized,
                message: "the native escrow account already exists, initialized by another transaction; this initialization could only revert",
            },
            BridgeRuntimeError::SupersessionInclusionMismatch => Self::invalid_request(
                "native escrow initialization inclusion does not match the superseded step",
            ),
        }
    }
}

/// Starts one health-gated, authenticated, durable, single-flight sidecar.
///
/// # Errors
///
/// Fails before readiness on runtime health, durable-state, authentication,
/// explicit-loopback bind, method registration, or restoration failure.
pub async fn start_bridge_server(
    mut config: BridgeServerConfig,
    runtime: Arc<BridgeRuntime>,
) -> Result<BridgeServerHandle, BridgeServerError> {
    runtime
        .verify_health()
        .await
        .map_err(|_| BridgeServerError::Runtime)?;
    if !config.listen_address.ip().is_loopback() {
        return Err(BridgeServerError::Bind);
    }
    let store = DurableStore::open(
        config.idempotency_path,
        &config.run_id,
        runtime.descriptor(),
    )?;
    Box::pin(restore_runtime_requests(
        &runtime,
        store.restore_requests()?,
    ))
    .await?;

    let role = match runtime.descriptor().sidecar_role {
        Participant::Maker => "maker",
        Participant::Taker => "taker",
    };
    let mut authorization = String::with_capacity("Bearer ".len() + config.capability.0.len());
    authorization.push_str("Bearer ");
    authorization.push_str(&config.capability.0);
    let middleware = ServiceBuilder::new()
        .layer(
            ValidateRequestHeaderLayer::has_header_value("authorization", &authorization)
                .map_err(|_| BridgeServerError::Bind)?,
        )
        .layer(
            ValidateRequestHeaderLayer::has_header_value(RUN_ID_HEADER, config.run_id.as_str())
                .map_err(|_| BridgeServerError::Bind)?,
        )
        .layer(
            ValidateRequestHeaderLayer::has_header_value(SIDECAR_ROLE_HEADER, role)
                .map_err(|_| BridgeServerError::Bind)?,
        );
    authorization.zeroize();
    config.capability.0.zeroize();

    let server_config = jsonrpsee::server::ServerConfig::builder()
        .max_request_body_size(MAX_RPC_BODY_BYTES)
        .max_response_body_size(MAX_RPC_BODY_BYTES)
        .max_connections(1)
        .build();
    let server = ServerBuilder::with_config(server_config)
        .set_http_middleware(middleware)
        .build(config.listen_address)
        .await
        .map_err(|_| BridgeServerError::Bind)?;
    let address = server.local_addr().map_err(|_| BridgeServerError::Bind)?;
    if !address.ip().is_loopback() || address.port() == 0 {
        return Err(BridgeServerError::Bind);
    }
    let state = ServerState {
        run_id: config.run_id,
        runtime,
        store: Arc::new(Mutex::new(store)),
    };
    let mut module = RpcModule::new(state);
    register_methods(&mut module).map_err(|_| BridgeServerError::Bind)?;
    Ok(BridgeServerHandle {
        endpoint: format!("http://{address}"),
        handle: server.start(module),
    })
}

#[allow(
    clippy::too_many_lines,
    reason = "each restored planner result is rederived and compared in explicit dependency order"
)]
async fn restore_runtime_requests(
    runtime: &Arc<BridgeRuntime>,
    restored: RestoredRequests,
) -> Result<(), BridgeServerError> {
    let (
        restored_prepare,
        restored_witnessed_escrow,
        restored_claim,
        restored_witnessed,
        restored_completion,
        restored_refund,
        restored_asset_escrow_v2,
        restored_asset_claim_v2,
        restored_asset_completion_v2,
        restored_asset_refund_v2,
        restored_xmr_escrow_v3,
        restored_xmr_claim_authorization_v3,
        restored_xmr_claim_v3,
        restored_xmr_claim_completion_v3,
        restored_xmr_refund_v3,
        restored_xmr_refund_completion_v3,
        restored_xmr_punish_v3,
        restored_supersessions,
    ) = restored;
    if let Some((request, expected)) = restored_prepare {
        let observed = runtime
            .restore_native_escrow(request)
            .await
            .map_err(|_| BridgeServerError::InvalidDurableState)?;
        if observed != expected {
            return Err(BridgeServerError::InvalidDurableState);
        }
    }
    for (request, expected) in restored_supersessions {
        let observed = runtime
            .supersede_native_escrow_prepare(request)
            .await
            .map_err(|_| BridgeServerError::InvalidDurableState)?;
        if observed != expected {
            return Err(BridgeServerError::InvalidDurableState);
        }
    }
    if let Some((request, expected)) = restored_witnessed_escrow {
        let observed = runtime
            .prepare_witnessed_escrow(&request)
            .await
            .map_err(|_| BridgeServerError::InvalidDurableState)?;
        if observed != expected {
            return Err(BridgeServerError::InvalidDurableState);
        }
    }
    if let Some((request, expected)) = restored_claim {
        let observed = runtime
            .prepare_revealing_claim(&request)
            .await
            .map_err(|_| BridgeServerError::InvalidDurableState)?;
        if observed != expected {
            return Err(BridgeServerError::InvalidDurableState);
        }
    }
    if let Some((request, expected)) = restored_witnessed {
        let observed = runtime
            .prepare_witnessed_claim(&request)
            .await
            .map_err(|_| BridgeServerError::InvalidDurableState)?;
        if observed != expected {
            return Err(BridgeServerError::InvalidDurableState);
        }
    }
    if let Some((request, expected)) = restored_completion {
        let observed = runtime
            .complete_witnessed_claim(&request)
            .await
            .map_err(|_| BridgeServerError::InvalidDurableState)?;
        if observed != expected {
            return Err(BridgeServerError::InvalidDurableState);
        }
    }
    if let Some((request, expected)) = restored_refund {
        runtime
            .restore_native_refund(&request, &expected)
            .await
            .map_err(|_| BridgeServerError::InvalidDurableState)?;
    }
    if let Some((request, expected)) = restored_asset_escrow_v2 {
        let observed = runtime
            .prepare_witnessed_asset_escrow_v2(&request)
            .await
            .map_err(|_| BridgeServerError::InvalidDurableState)?;
        if observed != expected {
            return Err(BridgeServerError::InvalidDurableState);
        }
    }
    if let Some((request, expected)) = restored_asset_claim_v2 {
        let observed = runtime
            .prepare_witnessed_asset_claim_v2(&request)
            .await
            .map_err(|_| BridgeServerError::InvalidDurableState)?;
        if observed != expected {
            return Err(BridgeServerError::InvalidDurableState);
        }
    }
    if let Some((request, expected)) = restored_asset_completion_v2 {
        let observed = runtime
            .complete_witnessed_asset_claim_v2(&request)
            .await
            .map_err(|_| BridgeServerError::InvalidDurableState)?;
        if observed != expected {
            return Err(BridgeServerError::InvalidDurableState);
        }
    }
    if let Some((request, expected)) = restored_asset_refund_v2 {
        runtime
            .restore_witnessed_asset_refund_v2(&request, &expected)
            .await
            .map_err(|_| BridgeServerError::InvalidDurableState)?;
    }
    if let Some((request, expected)) = restored_xmr_escrow_v3 {
        let observed = runtime
            .restore_native_xmr_escrow_v3(&request)
            .await
            .map_err(|_| BridgeServerError::InvalidDurableState)?;
        if observed != expected {
            return Err(BridgeServerError::InvalidDurableState);
        }
    }
    if let Some((request, expected)) = restored_xmr_claim_authorization_v3 {
        let observed = runtime
            .prepare_native_xmr_claim_authorization_v3(&request)
            .await
            .map_err(|_| BridgeServerError::InvalidDurableState)?;
        if observed != expected {
            return Err(BridgeServerError::InvalidDurableState);
        }
    }
    if let Some(restored) = restored_xmr_claim_v3 {
        let (request, expected) = *restored;
        runtime
            .restore_native_xmr_claim_v3(&request, &expected)
            .await
            .map_err(|_| BridgeServerError::InvalidDurableState)?;
    }
    if let Some(restored) = restored_xmr_claim_completion_v3 {
        let (request, expected) = *restored;
        runtime
            .restore_completed_native_xmr_claim_v3(&request, &expected)
            .await
            .map_err(|_| BridgeServerError::InvalidDurableState)?;
    }
    if let Some(restored) = restored_xmr_refund_v3 {
        let (request, expected) = *restored;
        runtime
            .restore_native_xmr_refund_v3(&request, &expected)
            .await
            .map_err(|_| BridgeServerError::InvalidDurableState)?;
    }
    if let Some(restored) = restored_xmr_refund_completion_v3 {
        let (request, expected) = *restored;
        runtime
            .restore_completed_native_xmr_refund_v3(&request, &expected)
            .await
            .map_err(|_| BridgeServerError::InvalidDurableState)?;
    }
    if let Some((request, expected)) = restored_xmr_punish_v3 {
        runtime
            .restore_native_xmr_punish_v3(&request, &expected)
            .await
            .map_err(|_| BridgeServerError::InvalidDurableState)?;
    }
    Ok(())
}

#[allow(
    clippy::too_many_lines,
    reason = "all protocol methods remain visibly registered at one authenticated boundary"
)]
fn register_methods(
    module: &mut RpcModule<ServerState>,
) -> Result<(), jsonrpsee::core::RegisterMethodError> {
    module.register_async_method(METHOD_DESCRIBE_RUNTIME, |params, state, _| async move {
        let request: DescribeRuntimeRequest = params.one()?;
        let context = request.context.clone();
        let runtime = state.runtime.descriptor().clone();
        state
            .execute(
                METHOD_DESCRIBE_RUNTIME,
                &request.context,
                &request,
                || async { to_value(DescribeRuntimeResult::new(context, runtime)) },
            )
            .await
    })?;
    module.register_async_method(
        METHOD_OBSERVE_CURRENT_CLOCK,
        |params, state, _| async move {
            let request: ObserveCurrentClockRequest = params.one()?;
            state.validate_runtime(&request.context, &request.runtime)?;
            let operation = request.clone();
            let runtime = Arc::clone(&state.runtime);
            state
                .execute(
                    METHOD_OBSERVE_CURRENT_CLOCK,
                    &request.context,
                    &request,
                    || async move {
                        runtime
                            .observe_current_clock(&operation)
                            .await
                            .map_err(Into::into)
                            .and_then(to_value)
                    },
                )
                .await
        },
    )?;
    module.register_async_method(
        METHOD_OBSERVE_FINALIZED_CLOCK,
        |params, state, _| async move {
            let request: ObserveFinalizedClockRequest = params.one()?;
            state.validate_runtime(&request.context, &request.runtime)?;
            let operation = request.clone();
            let runtime = Arc::clone(&state.runtime);
            state
                .execute(
                    METHOD_OBSERVE_FINALIZED_CLOCK,
                    &request.context,
                    &request,
                    || async move {
                        runtime
                            .observe_finalized_clock(&operation)
                            .await
                            .map_err(Into::into)
                            .and_then(to_value)
                    },
                )
                .await
        },
    )?;
    module.register_async_method(
        METHOD_PREPARE_CURRENT_PROFILE_CLOCK,
        |params, state, _| async move {
            let request: PrepareCurrentProfileClockRequest = params.one()?;
            state.validate_xmr_v3_request(
                &request.context,
                &request.runtime,
                &request.terms,
                Participant::Taker,
            )?;
            let operation = request.clone();
            let runtime = Arc::clone(&state.runtime);
            state
                .execute(
                    METHOD_PREPARE_CURRENT_PROFILE_CLOCK,
                    &request.context,
                    &request,
                    || async move {
                        runtime
                            .prepare_current_profile_clock(&operation)
                            .await
                            .map_err(Into::into)
                            .and_then(to_value)
                    },
                )
                .await
        },
    )?;
    module.register_async_method(
        METHOD_VERIFY_CURRENT_PROFILE_CLOCK,
        |params, state, _| async move {
            let request: VerifyCurrentProfileClockRequest = params.one()?;
            state.validate_runtime(&request.context, &request.runtime)?;
            let operation = request.clone();
            let runtime = Arc::clone(&state.runtime);
            state
                .execute(
                    METHOD_VERIFY_CURRENT_PROFILE_CLOCK,
                    &request.context,
                    &request,
                    || async move {
                        runtime
                            .verify_current_profile_clock(&operation)
                            .await
                            .map_err(Into::into)
                            .and_then(to_value)
                    },
                )
                .await
        },
    )?;
    module.register_async_method(
        METHOD_PREPARE_NATIVE_ESCROW,
        |params, state, _| async move {
            let request: PrepareNativeEscrowRequest = params.one()?;
            state.validate_runtime(&request.context, &request.runtime)?;
            let operation = request.clone();
            let runtime = Arc::clone(&state.runtime);
            state
                .execute(
                    METHOD_PREPARE_NATIVE_ESCROW,
                    &request.context,
                    &request,
                    || async move {
                        runtime
                            .prepare_native_escrow(operation)
                            .await
                            .map_err(Into::into)
                            .and_then(to_value)
                    },
                )
                .await
        },
    )?;
    module.register_async_method(
        METHOD_SUPERSEDE_NATIVE_ESCROW_PREPARE,
        |params, state, _| async move {
            let request: SupersedeNativeEscrowPrepareRequest = params.one()?;
            state.validate_runtime(&request.context, &request.runtime)?;
            let operation = request.clone();
            let runtime = Arc::clone(&state.runtime);
            state
                .execute(
                    METHOD_SUPERSEDE_NATIVE_ESCROW_PREPARE,
                    &request.context,
                    &request,
                    || async move {
                        runtime
                            .supersede_native_escrow_prepare(operation)
                            .await
                            .map_err(Into::into)
                            .and_then(to_value)
                    },
                )
                .await
        },
    )?;
    module.register_async_method(
        METHOD_SUPERSEDE_REVEALING_CLAIM,
        |params, state, _| async move {
            let request: lez_bridge_protocol::SupersedeRevealingClaimRequest = params.one()?;
            state.validate_runtime(&request.context, &request.runtime)?;
            let operation = request.clone();
            let runtime = Arc::clone(&state.runtime);
            state
                .execute(
                    METHOD_SUPERSEDE_REVEALING_CLAIM,
                    &request.context,
                    &request,
                    || async move {
                        runtime
                            .supersede_revealing_claim(operation)
                            .await
                            .map_err(Into::into)
                            .and_then(to_value)
                    },
                )
                .await
        },
    )?;
    module.register_async_method(
        METHOD_PREPARE_WITNESSED_ASSET_ESCROW_V2,
        |params, state, _| async move {
            let request = Arc::new(
                params.one::<lez_bridge_protocol::PrepareWitnessedAssetEscrowV2Request>()?,
            );
            state.validate_runtime(&request.context, &request.runtime)?;
            let operation = Arc::clone(&request);
            let runtime = Arc::clone(&state.runtime);
            state
                .execute(
                    METHOD_PREPARE_WITNESSED_ASSET_ESCROW_V2,
                    &request.context,
                    request.as_ref(),
                    || async move {
                        runtime
                            .prepare_witnessed_asset_escrow_v2(operation.as_ref())
                            .await
                            .map_err(Into::into)
                            .and_then(to_value)
                    },
                )
                .await
        },
    )?;
    module.register_async_method(
        METHOD_PREPARE_WITNESSED_ESCROW,
        |params, state, _| async move {
            let request = Arc::new(params.one::<PrepareWitnessedEscrowRequest>()?);
            state.validate_runtime(&request.context, &request.runtime)?;
            let operation = Arc::clone(&request);
            let runtime = Arc::clone(&state.runtime);
            state
                .execute(
                    METHOD_PREPARE_WITNESSED_ESCROW,
                    &request.context,
                    request.as_ref(),
                    || async move {
                        runtime
                            .prepare_witnessed_escrow(operation.as_ref())
                            .await
                            .map_err(Into::into)
                            .and_then(to_value)
                    },
                )
                .await
        },
    )?;
    module.register_async_method(METHOD_OBSERVE_ESCROW, |params, state, _| async move {
        let request: ObserveEscrowRequest = params.one()?;
        state.validate_runtime(&request.context, &request.runtime)?;
        let operation = request.clone();
        let runtime = Arc::clone(&state.runtime);
        state
            .execute(
                METHOD_OBSERVE_ESCROW,
                &request.context,
                &request,
                || async move {
                    runtime
                        .observe_escrow(&operation)
                        .await
                        .map_err(Into::into)
                        .and_then(to_value)
                },
            )
            .await
    })?;
    module.register_async_method(
        METHOD_OBSERVE_WITNESSED_ESCROW,
        |params, state, _| async move {
            let request: ObserveWitnessedEscrowRequest = params.one()?;
            state.validate_runtime(&request.context, &request.runtime)?;
            let operation = request.clone();
            let runtime = Arc::clone(&state.runtime);
            state
                .execute(
                    METHOD_OBSERVE_WITNESSED_ESCROW,
                    &request.context,
                    &request,
                    || async move {
                        runtime
                            .observe_witnessed_escrow(&operation)
                            .await
                            .map_err(Into::into)
                            .and_then(to_value)
                    },
                )
                .await
        },
    )?;
    module.register_async_method(
        METHOD_PREPARE_REVEALING_CLAIM,
        |params, state, _| async move {
            let request = Arc::new(params.one::<PrepareRevealingClaimRequest>()?);
            state.validate_runtime(&request.context, &request.runtime)?;
            let operation = Arc::clone(&request);
            let runtime = Arc::clone(&state.runtime);
            state
                .execute(
                    METHOD_PREPARE_REVEALING_CLAIM,
                    &request.context,
                    request.as_ref(),
                    || async move {
                        runtime
                            .prepare_revealing_claim(operation.as_ref())
                            .await
                            .map_err(Into::into)
                            .and_then(to_value)
                    },
                )
                .await
        },
    )?;
    module.register_async_method(
        METHOD_PREPARE_WITNESSED_CLAIM,
        |params, state, _| async move {
            let request = Arc::new(params.one::<PrepareWitnessedClaimRequest>()?);
            state.validate_runtime(&request.context, &request.runtime)?;
            let operation = Arc::clone(&request);
            let runtime = Arc::clone(&state.runtime);
            state
                .execute(
                    METHOD_PREPARE_WITNESSED_CLAIM,
                    &request.context,
                    request.as_ref(),
                    || async move {
                        runtime
                            .prepare_witnessed_claim(operation.as_ref())
                            .await
                            .map_err(Into::into)
                            .and_then(to_value)
                    },
                )
                .await
        },
    )?;
    module.register_async_method(
        METHOD_COMPLETE_WITNESSED_CLAIM,
        |params, state, _| async move {
            let request = Arc::new(params.one::<CompleteWitnessedClaimRequest>()?);
            state.validate_runtime(&request.context, &request.runtime)?;
            let operation = Arc::clone(&request);
            let runtime = Arc::clone(&state.runtime);
            state
                .execute(
                    METHOD_COMPLETE_WITNESSED_CLAIM,
                    &request.context,
                    request.as_ref(),
                    || async move {
                        runtime
                            .complete_witnessed_claim(operation.as_ref())
                            .await
                            .map_err(Into::into)
                            .and_then(to_value)
                    },
                )
                .await
        },
    )?;
    module.register_async_method(
        METHOD_OBSERVE_FINALIZED_WITNESSED_CLAIM,
        |params, state, _| async move {
            let request: ObserveFinalizedWitnessedClaimRequest = params.one()?;
            state.validate_runtime(&request.context, &request.runtime)?;
            let operation = request.clone();
            let runtime = Arc::clone(&state.runtime);
            state
                .execute(
                    METHOD_OBSERVE_FINALIZED_WITNESSED_CLAIM,
                    &request.context,
                    &request,
                    || async move {
                        runtime
                            .observe_finalized_witnessed_claim(&operation)
                            .await
                            .map_err(Into::into)
                            .and_then(to_value)
                    },
                )
                .await
        },
    )?;
    module.register_async_method(
        METHOD_CLASSIFY_FINALIZED_WITNESSED_CLAIM,
        |params, state, _| async move {
            let request: ObserveFinalizedWitnessedClaimRequest = params.one()?;
            state.validate_runtime(&request.context, &request.runtime)?;
            let operation = request.clone();
            let runtime = Arc::clone(&state.runtime);
            state
                .execute(
                    METHOD_CLASSIFY_FINALIZED_WITNESSED_CLAIM,
                    &request.context,
                    &request,
                    || async move {
                        runtime
                            .classify_finalized_witnessed_claim(&operation)
                            .await
                            .map_err(Into::into)
                            .and_then(to_value)
                    },
                )
                .await
        },
    )?;
    module.register_async_method(
        METHOD_CLASSIFY_FINALIZED_WITNESSED_FUNDING,
        |params, state, _| async move {
            let request: ObserveFinalizedWitnessedFundingRequest = params.one()?;
            state.validate_runtime(&request.context, &request.runtime)?;
            let operation = request.clone();
            let runtime = Arc::clone(&state.runtime);
            state
                .execute(
                    METHOD_CLASSIFY_FINALIZED_WITNESSED_FUNDING,
                    &request.context,
                    &request,
                    || async move {
                        runtime
                            .classify_finalized_witnessed_funding(&operation)
                            .await
                            .map_err(Into::into)
                            .and_then(to_value)
                    },
                )
                .await
        },
    )?;
    module.register_async_method(
        METHOD_CLASSIFY_FINALIZED_WITNESSED_INITIALIZATION,
        |params, state, _| async move {
            let request: ClassifyFinalizedWitnessedInitializationRequest = params.one()?;
            state.validate_runtime(&request.context, &request.runtime)?;
            let operation = request.clone();
            let runtime = Arc::clone(&state.runtime);
            state
                .execute(
                    METHOD_CLASSIFY_FINALIZED_WITNESSED_INITIALIZATION,
                    &request.context,
                    &request,
                    || async move {
                        runtime
                            .classify_finalized_witnessed_initialization(&operation)
                            .await
                            .map_err(Into::into)
                            .and_then(to_value)
                    },
                )
                .await
        },
    )?;
    module.register_async_method(
        METHOD_OBSERVE_FINALIZED_WITNESSED_FUNDING,
        |params, state, _| async move {
            let request: ObserveFinalizedWitnessedFundingRequest = params.one()?;
            state.validate_runtime(&request.context, &request.runtime)?;
            let operation = request.clone();
            let runtime = Arc::clone(&state.runtime);
            state
                .execute(
                    METHOD_OBSERVE_FINALIZED_WITNESSED_FUNDING,
                    &request.context,
                    &request,
                    || async move {
                        runtime
                            .observe_finalized_witnessed_funding(&operation)
                            .await
                            .map_err(Into::into)
                            .and_then(to_value)
                    },
                )
                .await
        },
    )?;
    module.register_async_method(
        METHOD_OBSERVE_REVEALING_CLAIM,
        |params, state, _| async move {
            let request: ObserveRevealingClaimRequest = params.one()?;
            state.validate_runtime(&request.context, &request.runtime)?;
            let operation = request.clone();
            let runtime = Arc::clone(&state.runtime);
            state
                .execute(
                    METHOD_OBSERVE_REVEALING_CLAIM,
                    &request.context,
                    &request,
                    || async move {
                        runtime
                            .observe_revealing_claim(&operation)
                            .await
                            .map_err(Into::into)
                            .and_then(to_value)
                    },
                )
                .await
        },
    )?;
    module.register_async_method(METHOD_SUBMIT_TRANSACTION, |params, state, _| async move {
        let request: SubmitTransactionRequest = params.one()?;
        state.validate_runtime(&request.context, &request.runtime)?;
        let operation = request.clone();
        let runtime = Arc::clone(&state.runtime);
        // A native escrow pair transaction is asked for again only after the
        // caller observed it absent, so its journaled acceptance is decided on
        // the chain again: landed (already known), nonce taken (superseded,
        // D1) or sent again. A replayed "accepted" never reached the node
        // (chain 35, 2026-10-29). The same for an owned revealing claim
        // (FINDINGS 24): a claim whose nonce another claim of this signer
        // took is named Superseded; and for the XMR recoveries (tags 16 and
        // 17) and the Maker's tag-15 claim.
        // An unknown outcome, or the in-flight marker a sidecar killed
        // mid-submission leaves, is no answer either: replayed, it would
        // answer `unknown_submission_outcome` to every later attempt under
        // the same request id, until the caller's window closed
        // (node:xmr:xmr-kill-maker, "claim tool running"). Every owned
        // submission whose caller sends its request id again, only after it
        // observed the transaction absent and inside its own window, decides
        // it again (BridgeRuntime::submission_unknown_decided_again); a
        // definite refusal stays replayed. The recoveries (tags 16 and 17)
        // decide every outcome again: a refusal of them can lift with time
        // (a tag 16 dropped before R lands from R). Sending
        // identical bytes again is harmless: one transaction id, one nonce,
        // included at most once. The native refund is in that class on both
        // paths: the ZEC SDK's `lez_refund` and the BTC actor's witnessed
        // refund share one planner slot (a resend of a refund is always
        // wanted; the BTC actor never asks again after an unknown outcome).
        // The BTC actor's completed witnessed claim, native or token, is in
        // that class too (#174): its actor asks for the same bytes again
        // while its journal holds no acceptance and the claim is still
        // absent, and a replayed answer would strand a claim that never
        // reached the sequencer.
        // The others (the BTC actor's witnessed escrow and its token escrow
        // and refund effects, which its own journal sends once and never asks
        // for again, and the reference clock transaction) keep their one
        // attempt.
        let decide_success_again = runtime
            .submission_success_decided_again(&request.transaction)
            .await;
        let failures = if runtime.xmr_recovery_submission(&request.transaction).await {
            FailureReplay::DecideAgain
        } else if runtime
            .submission_unknown_decided_again(&request.transaction)
            .await
        {
            FailureReplay::DecideUnknownAgain
        } else {
            FailureReplay::Replay
        };
        state
            .execute_with_policy(
                METHOD_SUBMIT_TRANSACTION,
                &request.context,
                &request,
                decide_success_again,
                failures,
                || async move {
                    runtime
                        .submit_transaction(&operation)
                        .await
                        .map_err(Into::into)
                        .and_then(to_value)
                },
            )
            .await
    })?;
    register_refund_methods(module)
}

fn register_refund_methods(
    module: &mut RpcModule<ServerState>,
) -> Result<(), jsonrpsee::core::RegisterMethodError> {
    module.register_async_method(
        METHOD_PREPARE_NATIVE_REFUND,
        |params, state, _| async move {
            let request: PrepareNativeRefundRequest = params.one()?;
            state.validate_runtime(&request.context, &request.runtime)?;
            let operation = request.clone();
            let runtime = Arc::clone(&state.runtime);
            state
                .execute(
                    METHOD_PREPARE_NATIVE_REFUND,
                    &request.context,
                    &request,
                    || async move {
                        runtime
                            .prepare_native_refund(&operation)
                            .await
                            .map_err(Into::into)
                            .and_then(to_value)
                    },
                )
                .await
        },
    )?;
    module.register_async_method(
        METHOD_OBSERVE_NATIVE_REFUND,
        |params, state, _| async move {
            let request: ObserveNativeRefundRequest = params.one()?;
            state.validate_runtime(&request.context, &request.runtime)?;
            let operation = request.clone();
            let runtime = Arc::clone(&state.runtime);
            state
                .execute(
                    METHOD_OBSERVE_NATIVE_REFUND,
                    &request.context,
                    &request,
                    || async move {
                        runtime
                            .observe_native_refund(&operation)
                            .await
                            .map_err(Into::into)
                            .and_then(to_value)
                    },
                )
                .await
        },
    )?;
    register_asset_v2_methods(module)
}

fn register_asset_v2_methods(
    module: &mut RpcModule<ServerState>,
) -> Result<(), jsonrpsee::core::RegisterMethodError> {
    macro_rules! register {
        ($method:expr, $request:ty, $operation:ident) => {
            module.register_async_method($method, |params, state, _| async move {
                let request = Arc::new(params.one::<$request>()?);
                state.validate_runtime(&request.context, &request.runtime)?;
                let operation = Arc::clone(&request);
                let runtime = Arc::clone(&state.runtime);
                state
                    .execute($method, &request.context, request.as_ref(), || async move {
                        runtime
                            .$operation(operation.as_ref())
                            .await
                            .map_err(Into::into)
                            .and_then(to_value)
                    })
                    .await
            })?;
        };
    }

    register!(
        METHOD_OBSERVE_WITNESSED_ASSET_ESCROW_V2,
        lez_bridge_protocol::ObserveWitnessedAssetEscrowV2Request,
        observe_witnessed_asset_escrow_v2
    );
    register!(
        METHOD_PREPARE_WITNESSED_ASSET_CLAIM_V2,
        lez_bridge_protocol::PrepareWitnessedAssetClaimV2Request,
        prepare_witnessed_asset_claim_v2
    );
    register!(
        METHOD_COMPLETE_WITNESSED_ASSET_CLAIM_V2,
        lez_bridge_protocol::CompleteWitnessedAssetClaimV2Request,
        complete_witnessed_asset_claim_v2
    );
    register!(
        METHOD_OBSERVE_FINALIZED_WITNESSED_ASSET_CLAIM_V2,
        lez_bridge_protocol::ObserveFinalizedWitnessedAssetClaimV2Request,
        observe_finalized_witnessed_asset_claim_v2
    );
    register!(
        METHOD_PREPARE_WITNESSED_ASSET_REFUND_V2,
        lez_bridge_protocol::PrepareWitnessedAssetRefundV2Request,
        prepare_witnessed_asset_refund_v2
    );
    register!(
        METHOD_OBSERVE_WITNESSED_ASSET_REFUND_V2,
        lez_bridge_protocol::ObserveWitnessedAssetRefundV2Request,
        observe_witnessed_asset_refund_v2
    );
    register!(
        METHOD_CLASSIFY_FINALIZED_WITNESSED_ASSET_INITIALIZATION_V2,
        lez_bridge_protocol::ClassifyFinalizedWitnessedAssetInitializationV2Request,
        classify_finalized_witnessed_asset_initialization_v2
    );
    register!(
        METHOD_CLASSIFY_FINALIZED_WITNESSED_ASSET_FUNDING_V2,
        lez_bridge_protocol::ClassifyFinalizedWitnessedAssetFundingV2Request,
        classify_finalized_witnessed_asset_funding_v2
    );
    register!(
        METHOD_CLASSIFY_FINALIZED_WITNESSED_ASSET_CLAIM_V2,
        lez_bridge_protocol::ClassifyFinalizedWitnessedAssetClaimV2Request,
        classify_finalized_witnessed_asset_claim_v2
    );
    register_xmr_v3_methods(module)
}

#[allow(
    clippy::too_many_lines,
    reason = "all nine additive v3 methods remain visibly registered at one authenticated boundary"
)]
fn register_xmr_v3_methods(
    module: &mut RpcModule<ServerState>,
) -> Result<(), jsonrpsee::core::RegisterMethodError> {
    module.register_async_method(
        METHOD_PREPARE_NATIVE_XMR_CLAIM_V3,
        |params, state, _| async move {
            let request: lez_bridge_protocol::PrepareNativeXmrClaimV3Request = params.one()?;
            state.validate_xmr_v3_request(
                &request.context,
                &request.runtime,
                &request.terms,
                Participant::Maker,
            )?;
            let operation = request.clone();
            let runtime = Arc::clone(&state.runtime);
            state
                .execute(
                    METHOD_PREPARE_NATIVE_XMR_CLAIM_V3,
                    &request.context,
                    &request,
                    || async move {
                        runtime
                            .prepare_native_xmr_claim_v3(&operation)
                            .await
                            .map_err(OperationFailure::from)
                            .and_then(to_value)
                    },
                )
                .await
        },
    )?;
    module.register_async_method(
        METHOD_COMPLETE_NATIVE_XMR_CLAIM_V3,
        |params, state, _| async move {
            let request: lez_bridge_protocol::CompleteNativeXmrClaimV3Request = params.one()?;
            state.validate_xmr_v3_request(
                &request.context,
                &request.runtime,
                &request.terms,
                Participant::Maker,
            )?;
            let operation = request.clone();
            let runtime = Arc::clone(&state.runtime);
            state
                .execute(
                    METHOD_COMPLETE_NATIVE_XMR_CLAIM_V3,
                    &request.context,
                    &request,
                    || async move {
                        runtime
                            .complete_native_xmr_claim_v3(&operation)
                            .await
                            .map_err(OperationFailure::from)
                            .and_then(to_value)
                    },
                )
                .await
        },
    )?;
    module.register_async_method(
        METHOD_PREPARE_NATIVE_XMR_REFUND_V3,
        |params, state, _| async move {
            let request: lez_bridge_protocol::PrepareNativeXmrRefundV3Request = params.one()?;
            state.validate_xmr_v3_request(
                &request.context,
                &request.runtime,
                &request.terms,
                Participant::Taker,
            )?;
            let operation = request.clone();
            let runtime = Arc::clone(&state.runtime);
            state
                .execute(
                    METHOD_PREPARE_NATIVE_XMR_REFUND_V3,
                    &request.context,
                    &request,
                    || async move {
                        runtime
                            .prepare_native_xmr_refund_v3(&operation)
                            .await
                            .map_err(OperationFailure::from)
                            .and_then(to_value)
                    },
                )
                .await
        },
    )?;
    module.register_async_method(
        METHOD_COMPLETE_NATIVE_XMR_REFUND_V3,
        |params, state, _| async move {
            let request: lez_bridge_protocol::CompleteNativeXmrRefundV3Request = params.one()?;
            state.validate_xmr_v3_request(
                &request.context,
                &request.runtime,
                &request.terms,
                Participant::Taker,
            )?;
            let operation = request.clone();
            let runtime = Arc::clone(&state.runtime);
            state
                .execute(
                    METHOD_COMPLETE_NATIVE_XMR_REFUND_V3,
                    &request.context,
                    &request,
                    || async move {
                        runtime
                            .complete_native_xmr_refund_v3(&operation)
                            .await
                            .map_err(OperationFailure::from)
                            .and_then(to_value)
                    },
                )
                .await
        },
    )?;
    module.register_async_method(
        METHOD_PREPARE_NATIVE_XMR_PUNISH_V3,
        |params, state, _| async move {
            let request: lez_bridge_protocol::PrepareNativeXmrPunishV3Request = params.one()?;
            state.validate_xmr_v3_request(
                &request.context,
                &request.runtime,
                &request.terms,
                Participant::Maker,
            )?;
            let operation = request.clone();
            let runtime = Arc::clone(&state.runtime);
            state
                .execute(
                    METHOD_PREPARE_NATIVE_XMR_PUNISH_V3,
                    &request.context,
                    &request,
                    || async move {
                        runtime
                            .prepare_native_xmr_punish_v3(&operation)
                            .await
                            .map_err(OperationFailure::from)
                            .and_then(to_value)
                    },
                )
                .await
        },
    )?;
    module.register_async_method(
        METHOD_PREPARE_NATIVE_XMR_ESCROW_V3,
        |params, state, _| async move {
            let request: lez_bridge_protocol::PrepareNativeXmrEscrowV3Request = params.one()?;
            state.validate_xmr_v3_request(
                &request.context,
                &request.runtime,
                &request.terms,
                Participant::Taker,
            )?;
            let operation = request.clone();
            let runtime = Arc::clone(&state.runtime);
            state
                .execute(
                    METHOD_PREPARE_NATIVE_XMR_ESCROW_V3,
                    &request.context,
                    &request,
                    || async move {
                        let result = runtime
                            .prepare_native_xmr_escrow_v3(&operation)
                            .await
                            .map_err(OperationFailure::from)?;
                        to_value(result)
                    },
                )
                .await
        },
    )?;
    module.register_async_method(
        METHOD_PREPARE_NATIVE_XMR_CLAIM_AUTHORIZATION_V3,
        |params, state, _| async move {
            let request: lez_bridge_protocol::PrepareNativeXmrClaimAuthorizationV3Request =
                params.one()?;
            state.validate_xmr_v3_request(
                &request.context,
                &request.runtime,
                &request.terms,
                Participant::Taker,
            )?;
            let operation = request.clone();
            let runtime = Arc::clone(&state.runtime);
            state
                .execute(
                    METHOD_PREPARE_NATIVE_XMR_CLAIM_AUTHORIZATION_V3,
                    &request.context,
                    &request,
                    || async move {
                        let result = runtime
                            .prepare_native_xmr_claim_authorization_v3(&operation)
                            .await
                            .map_err(OperationFailure::from)?;
                        to_value(result)
                    },
                )
                .await
        },
    )?;
    module.register_async_method(
        METHOD_SUBMIT_NATIVE_XMR_CLAIM_AUTHORIZATION_V3,
        |params, state, _| async move {
            let request: lez_bridge_protocol::SubmitNativeXmrClaimAuthorizationV3Request =
                params.one()?;
            state.validate_xmr_v3_request(
                &request.context,
                &request.runtime,
                &request.terms,
                Participant::Taker,
            )?;
            let operation = request.clone();
            let runtime = Arc::clone(&state.runtime);
            state
                .execute(
                    METHOD_SUBMIT_NATIVE_XMR_CLAIM_AUTHORIZATION_V3,
                    &request.context,
                    &request,
                    || async move {
                        runtime
                            .submit_native_xmr_claim_authorization_v3(&operation)
                            .await
                            .map_err(OperationFailure::from)
                            .and_then(to_value)
                    },
                )
                .await
        },
    )?;
    module.register_async_method(
        METHOD_CLASSIFY_FINALIZED_NATIVE_XMR_EFFECT_V3,
        |params, state, _| async move {
            let request: ClassifyFinalizedNativeXmrEffectV3Request = params.one()?;
            state.validate_xmr_v3_request(
                &request.context,
                &request.runtime,
                &request.terms,
                request.context.sidecar_role,
            )?;
            let operation = request.clone();
            let runtime = Arc::clone(&state.runtime);
            state
                .execute(
                    METHOD_CLASSIFY_FINALIZED_NATIVE_XMR_EFFECT_V3,
                    &request.context,
                    &request,
                    || async move {
                        runtime
                            .classify_finalized_native_xmr_effect_v3(&operation)
                            .await
                            .map_err(OperationFailure::from)
                            .and_then(to_value)
                    },
                )
                .await
        },
    )?;
    module.register_async_method(
        METHOD_OBSERVE_NATIVE_XMR_ESCROW_TIP_V3,
        |params, state, _| async move {
            let request: ObserveNativeXmrEscrowTipV3Request = params.one()?;
            state.validate_xmr_v3_request(
                &request.context,
                &request.runtime,
                &request.terms,
                request.context.sidecar_role,
            )?;
            let operation = request.clone();
            let runtime = Arc::clone(&state.runtime);
            state
                .execute(
                    METHOD_OBSERVE_NATIVE_XMR_ESCROW_TIP_V3,
                    &request.context,
                    &request,
                    || async move {
                        runtime
                            .observe_native_xmr_escrow_tip_v3(&operation)
                            .await
                            .map_err(OperationFailure::from)
                            .and_then(to_value)
                    },
                )
                .await
        },
    )?;
    Ok(())
}

impl ServerState {
    fn validate_context(&self, context: &MessageContext) -> Result<(), ErrorObjectOwned> {
        if context.run_id != self.run_id {
            return Err(protocol_error(
                context,
                OperationFailure::invalid_request("request targets the wrong composed run"),
            ));
        }
        if context.sidecar_role != self.runtime.descriptor().sidecar_role {
            return Err(protocol_error(
                context,
                OperationFailure {
                    code: ErrorCode::WrongSidecarRole,
                    message: "request targets the wrong sidecar role",
                },
            ));
        }
        Ok(())
    }

    fn validate_runtime(
        &self,
        context: &MessageContext,
        runtime: &lez_bridge_protocol::RuntimeDescriptor,
    ) -> Result<(), ErrorObjectOwned> {
        self.validate_context(context)?;
        if runtime != self.runtime.descriptor() {
            return Err(protocol_error(
                context,
                OperationFailure::invalid_request("request targets the wrong runtime identity"),
            ));
        }
        Ok(())
    }

    fn validate_xmr_v3_request(
        &self,
        context: &MessageContext,
        runtime: &lez_bridge_protocol::RuntimeDescriptor,
        terms: &XmrNativeEscrowTermsV3,
        required_role: Participant,
    ) -> Result<(), ErrorObjectOwned> {
        self.validate_runtime(context, runtime)?;
        if runtime.sidecar_role != required_role {
            return Err(protocol_error(
                context,
                OperationFailure {
                    code: ErrorCode::WrongSidecarRole,
                    message: "XMR request targets the wrong sidecar role",
                },
            ));
        }
        if terms.validate_runtime_binding(context, runtime).is_err() {
            return Err(protocol_error(
                context,
                OperationFailure::invalid_request(
                    "XMR terms do not match the exact runtime identity",
                ),
            ));
        }
        Ok(())
    }

    async fn execute<Request, Operation, Fut>(
        &self,
        method: &'static str,
        context: &MessageContext,
        request: &Request,
        operation: Operation,
    ) -> Result<Value, ErrorObjectOwned>
    where
        Request: Serialize,
        Operation: FnOnce() -> Fut,
        Fut: Future<Output = Result<Value, OperationFailure>>,
    {
        // The XMR claim authorization's node facts move, and a punishment or
        // a refund whose nonce was taken, or which reverted, is re-planned:
        // their journaled successes are decided again. The Taker's tag 14 is sent again under
        // its request id only before R, after its supervisor re-read the
        // Monero funding: an unknown or in-flight outcome of it is decided on
        // the chain again (looked up, then sent once more), as for the
        // submissions of `submit_transaction`. Everything else replays.
        self.execute_with_policy(
            method,
            context,
            request,
            matches!(
                method,
                METHOD_PREPARE_NATIVE_XMR_CLAIM_AUTHORIZATION_V3
                    | METHOD_PREPARE_NATIVE_XMR_PUNISH_V3
                    | METHOD_PREPARE_NATIVE_REFUND
                    | METHOD_PREPARE_WITNESSED_ASSET_REFUND_V2
            ),
            if method == METHOD_SUBMIT_NATIVE_XMR_CLAIM_AUTHORIZATION_V3 {
                FailureReplay::DecideUnknownAgain
            } else {
                FailureReplay::Replay
            },
            operation,
        )
        .await
    }

    /// As [`Self::execute`]; `decide_success_again` re-runs the operation for
    /// a journaled success instead of replaying it, and `failures` says which
    /// journaled failures of a submission are decided again (a submission
    /// refused as `unavailable` before its send is always tried again).
    async fn execute_with_policy<Request, Operation, Fut>(
        &self,
        method: &'static str,
        context: &MessageContext,
        request: &Request,
        decide_success_again: bool,
        failures: FailureReplay,
        operation: Operation,
    ) -> Result<Value, ErrorObjectOwned>
    where
        Request: Serialize,
        Operation: FnOnce() -> Fut,
        Fut: Future<Output = Result<Value, OperationFailure>>,
    {
        self.validate_context(context)?;
        let (request_sha256, replay_request) =
            encode_request(method, request).map_err(|failure| protocol_error(context, failure))?;
        let mut decided_before = None;
        {
            let mut store = self.store.lock().await;
            if let Some(outcome) = store
                .replay(context.request_id.as_str(), method, &request_sha256)
                .map_err(|failure| protocol_error(context, failure))?
            {
                match &outcome {
                    PersistedOutcome::Success(value) if decide_success_again => {
                        decided_before = Some(value.clone());
                    }
                    PersistedOutcome::SubmissionInFlight(_)
                        if failures != FailureReplay::Replay && is_submission_method(method) => {}
                    PersistedOutcome::Error(reply)
                        if is_submission_method(method)
                            && (failures == FailureReplay::DecideAgain
                                || (failures == FailureReplay::DecideUnknownAgain
                                    && reply.code == ErrorCode::UnknownSubmissionOutcome)) => {}
                    _ => return outcome.into_rpc_result(),
                }
            }
            if is_submission_method(method) {
                store
                    .reserve_submission(method, context, &request_sha256)
                    .map_err(|failure| protocol_error(context, failure))?;
            }
        }
        let mut refused_before_send = false;
        let outcome = match operation().await {
            Ok(value) => PersistedOutcome::Success(value),
            Err(failure) => {
                report_request_error(method, self.runtime.descriptor().sidecar_role, failure.code);
                // A submission answers `unavailable` only from the node
                // lookups before its one send (a send that fails or times
                // out is `unknown_submission_outcome`): nothing was sent, so
                // the same request id is tried again instead of replaying
                // this answer forever.
                refused_before_send =
                    is_submission_method(method) && failure.code == ErrorCode::Unavailable;
                PersistedOutcome::Error(protocol_reply(context, failure))
            }
        };
        // A preparation decided again that answers as before changes nothing
        // durable (a punishment is decided again on every drive of it).
        if let (Some(before), PersistedOutcome::Success(value)) = (&decided_before, &outcome)
            && before == value
            && !is_submission_method(method)
        {
            return outcome.into_rpc_result();
        }
        let prepare = matches!(
            method,
            METHOD_PREPARE_CURRENT_PROFILE_CLOCK
                | METHOD_PREPARE_NATIVE_ESCROW
                | METHOD_SUPERSEDE_NATIVE_ESCROW_PREPARE
                | METHOD_SUPERSEDE_REVEALING_CLAIM
                | METHOD_PREPARE_WITNESSED_ESCROW
                | METHOD_PREPARE_REVEALING_CLAIM
                | METHOD_PREPARE_WITNESSED_CLAIM
                | METHOD_COMPLETE_WITNESSED_CLAIM
                | METHOD_PREPARE_NATIVE_REFUND
                | METHOD_PREPARE_WITNESSED_ASSET_ESCROW_V2
                | METHOD_PREPARE_WITNESSED_ASSET_CLAIM_V2
                | METHOD_COMPLETE_WITNESSED_ASSET_CLAIM_V2
                | METHOD_PREPARE_WITNESSED_ASSET_REFUND_V2
                | METHOD_PREPARE_NATIVE_XMR_ESCROW_V3
                | METHOD_PREPARE_NATIVE_XMR_CLAIM_AUTHORIZATION_V3
                | METHOD_PREPARE_NATIVE_XMR_CLAIM_V3
                | METHOD_COMPLETE_NATIVE_XMR_CLAIM_V3
                | METHOD_PREPARE_NATIVE_XMR_REFUND_V3
                | METHOD_COMPLETE_NATIVE_XMR_REFUND_V3
                | METHOD_PREPARE_NATIVE_XMR_PUNISH_V3
        );
        let repeatable = refused_before_send
            || (!is_submission_method(method)
                && (!prepare || matches!(&outcome, PersistedOutcome::Error(_))));
        self.store
            .lock()
            .await
            .finish(
                method,
                context,
                request_sha256,
                replay_request,
                if repeatable {
                    PersistedOutcome::Repeatable
                } else {
                    outcome.clone()
                },
            )
            .map_err(|failure| protocol_error(context, failure))?;
        outcome.into_rpc_result()
    }
}
/// Which journaled failures of a submission are decided on the chain again
/// instead of replayed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FailureReplay {
    /// Every failure is replayed (one attempt).
    Replay,
    /// An unknown outcome and an in-flight marker are decided again; a
    /// definite refusal is replayed.
    DecideUnknownAgain,
    /// Every failure is decided again.
    DecideAgain,
}

fn is_submission_method(method: &str) -> bool {
    matches!(
        method,
        METHOD_SUBMIT_TRANSACTION | METHOD_SUBMIT_NATIVE_XMR_CLAIM_AUTHORIZATION_V3
    )
}

impl PersistedOutcome {
    fn into_rpc_result(self) -> Result<Value, ErrorObjectOwned> {
        match self {
            Self::Success(value) => Ok(value),
            Self::Error(reply) | Self::SubmissionInFlight(reply) => Err(error_object(reply)),
            Self::Repeatable => unreachable!("repeatable request outcomes are never replayed"),
        }
    }
}

fn to_value<T: Serialize>(value: T) -> Result<Value, OperationFailure> {
    serde_json::to_value(value).map_err(|_| OperationFailure::internal())
}

fn report_request_error(method: &'static str, sidecar_role: Participant, error_code: ErrorCode) {
    let event = RequestErrorEvent {
        event: "request_error",
        method,
        sidecar_role,
        error_code,
    };
    if let Ok(line) = serde_json::to_string(&event)
        && line.len() <= MAX_REQUEST_ERROR_EVENT_BYTES
    {
        let _ = writeln!(io::stderr().lock(), "{line}");
    }
}

fn encode_request<Request: Serialize>(
    method: &str,
    request: &Request,
) -> Result<(String, Option<Value>), OperationFailure> {
    let request_value = serde_json::to_value(request)
        .map_err(|_| OperationFailure::invalid_request("request cannot be encoded canonically"))?;
    let request_sha256 = hex::encode(Sha256::digest(serde_json::to_vec(&request_value).map_err(
        |_| OperationFailure::invalid_request("request cannot be encoded canonically"),
    )?));
    let replay_request = matches!(
        method,
        METHOD_PREPARE_NATIVE_ESCROW
            | METHOD_SUPERSEDE_NATIVE_ESCROW_PREPARE
            | METHOD_SUPERSEDE_REVEALING_CLAIM
            | METHOD_PREPARE_WITNESSED_ESCROW
            | METHOD_PREPARE_REVEALING_CLAIM
            | METHOD_PREPARE_WITNESSED_CLAIM
            | METHOD_COMPLETE_WITNESSED_CLAIM
            | METHOD_PREPARE_NATIVE_REFUND
            | METHOD_PREPARE_WITNESSED_ASSET_ESCROW_V2
            | METHOD_PREPARE_WITNESSED_ASSET_CLAIM_V2
            | METHOD_COMPLETE_WITNESSED_ASSET_CLAIM_V2
            | METHOD_PREPARE_WITNESSED_ASSET_REFUND_V2
            | METHOD_PREPARE_NATIVE_XMR_ESCROW_V3
            | METHOD_PREPARE_NATIVE_XMR_CLAIM_AUTHORIZATION_V3
            | METHOD_PREPARE_NATIVE_XMR_CLAIM_V3
            | METHOD_COMPLETE_NATIVE_XMR_CLAIM_V3
            | METHOD_PREPARE_NATIVE_XMR_REFUND_V3
            | METHOD_COMPLETE_NATIVE_XMR_REFUND_V3
            | METHOD_PREPARE_NATIVE_XMR_PUNISH_V3
    )
    .then_some(request_value);
    Ok((request_sha256, replay_request))
}

fn protocol_reply(context: &MessageContext, failure: OperationFailure) -> ProtocolErrorReply {
    ProtocolErrorReply::new(
        context.clone(),
        failure.code,
        ErrorMessage::new(failure.message).expect("static bridge error is protocol bounded"),
    )
}

fn protocol_error(context: &MessageContext, failure: OperationFailure) -> ErrorObjectOwned {
    error_object(protocol_reply(context, failure))
}

fn error_object(reply: ProtocolErrorReply) -> ErrorObjectOwned {
    ErrorObjectOwned::owned(PROTOCOL_ERROR_NUMBER, PROTOCOL_ERROR_SUMMARY, Some(reply))
}

fn valid_method(method: &str) -> bool {
    matches!(
        method,
        METHOD_DESCRIBE_RUNTIME
            | METHOD_OBSERVE_CURRENT_CLOCK
            | METHOD_OBSERVE_FINALIZED_CLOCK
            | METHOD_VERIFY_CURRENT_PROFILE_CLOCK
            | METHOD_PREPARE_CURRENT_PROFILE_CLOCK
            | METHOD_PREPARE_NATIVE_ESCROW
            | METHOD_SUPERSEDE_NATIVE_ESCROW_PREPARE
            | METHOD_SUPERSEDE_REVEALING_CLAIM
            | METHOD_PREPARE_WITNESSED_ESCROW
            | METHOD_OBSERVE_ESCROW
            | METHOD_OBSERVE_WITNESSED_ESCROW
            | METHOD_PREPARE_REVEALING_CLAIM
            | METHOD_PREPARE_WITNESSED_CLAIM
            | METHOD_COMPLETE_WITNESSED_CLAIM
            | METHOD_OBSERVE_FINALIZED_WITNESSED_CLAIM
            | METHOD_CLASSIFY_FINALIZED_WITNESSED_CLAIM
            | METHOD_CLASSIFY_FINALIZED_WITNESSED_FUNDING
            | METHOD_CLASSIFY_FINALIZED_WITNESSED_INITIALIZATION
            | METHOD_OBSERVE_FINALIZED_WITNESSED_FUNDING
            | METHOD_OBSERVE_REVEALING_CLAIM
            | METHOD_PREPARE_NATIVE_REFUND
            | METHOD_OBSERVE_NATIVE_REFUND
            | METHOD_SUBMIT_TRANSACTION
            | METHOD_PREPARE_WITNESSED_ASSET_ESCROW_V2
            | METHOD_OBSERVE_WITNESSED_ASSET_ESCROW_V2
            | METHOD_PREPARE_WITNESSED_ASSET_CLAIM_V2
            | METHOD_COMPLETE_WITNESSED_ASSET_CLAIM_V2
            | METHOD_OBSERVE_FINALIZED_WITNESSED_ASSET_CLAIM_V2
            | METHOD_PREPARE_WITNESSED_ASSET_REFUND_V2
            | METHOD_OBSERVE_WITNESSED_ASSET_REFUND_V2
            | METHOD_CLASSIFY_FINALIZED_WITNESSED_ASSET_INITIALIZATION_V2
            | METHOD_CLASSIFY_FINALIZED_WITNESSED_ASSET_FUNDING_V2
            | METHOD_CLASSIFY_FINALIZED_WITNESSED_ASSET_CLAIM_V2
            | METHOD_PREPARE_NATIVE_XMR_CLAIM_V3
            | METHOD_COMPLETE_NATIVE_XMR_CLAIM_V3
            | METHOD_PREPARE_NATIVE_XMR_REFUND_V3
            | METHOD_COMPLETE_NATIVE_XMR_REFUND_V3
            | METHOD_PREPARE_NATIVE_XMR_PUNISH_V3
            | METHOD_PREPARE_NATIVE_XMR_ESCROW_V3
            | METHOD_SUBMIT_NATIVE_XMR_CLAIM_AUTHORIZATION_V3
            | METHOD_PREPARE_NATIVE_XMR_CLAIM_AUTHORIZATION_V3
            | METHOD_CLASSIFY_FINALIZED_NATIVE_XMR_EFFECT_V3
            | METHOD_OBSERVE_NATIVE_XMR_ESCROW_TIP_V3
    )
}

#[cfg(test)]
mod store_capacity_tests {
    use super::{
        BTreeMap, DurableStore, MAX_STORE_ENTRIES, METHOD_OBSERVE_FINALIZED_CLOCK,
        METHOD_PREPARE_NATIVE_XMR_PUNISH_V3, METHOD_SUBMIT_TRANSACTION, PersistedEntry,
        PersistedOutcome, PersistedStore, STORE_SCHEMA_VERSION,
    };
    use lez_bridge_protocol::{Hex32, Participant, RunId, RuntimeCompatibility, RuntimeDescriptor};

    fn seq(index: usize) -> u64 {
        u64::try_from(index).expect("small index")
    }

    fn entry(method: &str, outcome: PersistedOutcome, sequence: u64) -> PersistedEntry {
        PersistedEntry {
            method: method.to_owned(),
            request_sha256: "0".repeat(64),
            replay_request: None,
            outcome,
            earlier_outcomes: Vec::new(),
            sequence,
        }
    }

    fn store(entries: BTreeMap<String, PersistedEntry>) -> DurableStore {
        DurableStore {
            path: std::env::temp_dir().join("lez-sidecar-capacity-unused.json"),
            persisted: PersistedStore {
                schema_version: STORE_SCHEMA_VERSION,
                run_id: RunId::new("capacity-test".to_owned()).expect("run id"),
                runtime: RuntimeDescriptor::new(
                    Participant::Taker,
                    RuntimeCompatibility::LeeV0_4_1,
                    Hex32::from_bytes([1; 32]),
                    Hex32::from_bytes([2; 32]),
                    Hex32::from_bytes([3; 32]),
                    Hex32::from_bytes([4; 32]),
                    Hex32::from_bytes([5; 32]),
                ),
                entries,
            },
        }
    }

    /// A store filled with reads (the Taker's clock and scan watch, a fresh
    /// request id each) used to refuse every later request of the swap. A
    /// full store now evicts a read; one full of settled submissions (a long
    /// run of re-plans) evicts the oldest; preparations and submissions in
    /// flight are kept, and a store of only those still refuses.
    #[test]
    fn a_full_request_store_evicts_reads_then_old_submissions_never_preparations() {
        let mut entries = BTreeMap::new();
        entries.insert(
            "prepare".to_owned(),
            entry(
                METHOD_PREPARE_NATIVE_XMR_PUNISH_V3,
                PersistedOutcome::Success(serde_json::json!({})),
                1,
            ),
        );
        for index in 1..MAX_STORE_ENTRIES {
            entries.insert(
                format!("read-{index:05}"),
                entry(
                    METHOD_OBSERVE_FINALIZED_CLOCK,
                    PersistedOutcome::Repeatable,
                    1 + seq(index),
                ),
            );
        }
        let mut reads = store(entries);
        assert_eq!(reads.persisted.entries.len(), MAX_STORE_ENTRIES);
        reads.ensure_capacity().expect("a read is evicted");
        assert_eq!(reads.persisted.entries.len(), MAX_STORE_ENTRIES - 1);
        assert!(reads.persisted.entries.contains_key("prepare"));

        let settled = PersistedOutcome::Success(serde_json::json!({}));
        let mut entries = BTreeMap::new();
        entries.insert(
            "prepare".to_owned(),
            entry(METHOD_PREPARE_NATIVE_XMR_PUNISH_V3, settled.clone(), 1),
        );
        for index in 1..MAX_STORE_ENTRIES {
            entries.insert(
                format!("submit-{index:05}"),
                entry(METHOD_SUBMIT_TRANSACTION, settled.clone(), 10 + seq(index)),
            );
        }
        let mut replans = store(entries);
        replans
            .ensure_capacity()
            .expect("the oldest submission is evicted");
        assert!(!replans.persisted.entries.contains_key("submit-00001"));
        assert!(replans.persisted.entries.contains_key("submit-00002"));
        assert!(replans.persisted.entries.contains_key("prepare"));
        assert_eq!(replans.sequence_of("new"), 10 + seq(MAX_STORE_ENTRIES));

        let mut entries = BTreeMap::new();
        for index in 0..MAX_STORE_ENTRIES {
            entries.insert(
                format!("prepare-{index:05}"),
                entry(
                    METHOD_PREPARE_NATIVE_XMR_PUNISH_V3,
                    settled.clone(),
                    seq(index),
                ),
            );
        }
        assert!(store(entries).ensure_capacity().is_err());
    }
}
