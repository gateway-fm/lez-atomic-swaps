//! The current clock (the sequencer's head block between unchanged height
//! reads) and the finalized clock (the indexer's, bound to the runtime's
//! genesis) through the bridge runtime and its authenticated server. Neither
//! reads the other's source, and neither submits anything.

mod support;

use std::{
    net::{Ipv4Addr, SocketAddr},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use async_trait::async_trait;
use indexer_service_protocol::{
    BedrockStatus as IndexedBedrockStatus, Block as IndexedBlock, BlockBody as IndexedBlockBody,
    BlockHeader as IndexedBlockHeader, HashType as IndexedHashType,
};
use jsonrpsee::{RpcModule, server::ServerBuilder, types::ErrorObjectOwned};
use lee::{Account, Actor};
use lee_core::program::{PROGRAM_LOADER_ACCOUNT_ID, ProgramHeader};
use lez_bridge_client::{BridgeClient, BridgeClientConfig, SidecarCapability};
use lez_bridge_protocol::{
    ChainClock, Hex32, MessageContext, ObserveCurrentClockRequest, ObserveFinalizedClockRequest,
    Participant, RequestId, RunId, RuntimeDescriptor,
};
use lez_sidecar::{
    BridgeRuntime, BridgeRuntimeError, BridgeServerCapability, BridgeServerConfig,
    FinalizedIndexerApi, HistoricalAccount, NativeEscrowPlanner, ObservationError, OfficialNodeRpc,
    PINNED_ESCROW_IMAGE_ID,
    sequencer_client::{BedrockStatus, BlockHeader, SequencerBlock, TransactionHash},
    start_bridge_server,
    transactions::genesis_zone,
};
use program_loader_core::LoaderActorState as _;
use support::{ChainNonces, PROGRAM, account_of, runtime, secret};

const CAPABILITY: &str = "current-clock-capability-00000001";
const CURRENT_HEIGHT: u64 = 71;
const CURRENT_TIMESTAMP_MS: u64 = 1_850_000_000_071;
const SIGNER: u8 = 6;
const GENESIS_BLOCK_ID: u64 = lee::GENESIS_BLOCK_ID;

#[derive(Clone, Copy, Debug)]
enum NodeBehavior {
    Stable,
    /// The tip advances once, during the first bracket only.
    HeightMovesOnce,
    /// The tip advances on every height read.
    HeightMovement,
    /// The current block is replaced between every two reads of it.
    SameHeightReplacement,
    ZeroTimestamp,
    ZeroHash,
    /// Another chain: its genesis block (and so its zone) is another one.
    WrongGenesis,
}

#[derive(Debug)]
struct NodeState {
    behavior: NodeBehavior,
    last_block_reads: AtomicUsize,
    current_block_reads: AtomicUsize,
    submission_calls: AtomicUsize,
}

impl NodeState {
    fn genesis_hash(&self) -> [u8; 32] {
        if matches!(self.behavior, NodeBehavior::WrongGenesis) {
            [9; 32]
        } else {
            [3; 32]
        }
    }
}

#[derive(Debug)]
struct NeverIndexer {
    calls: AtomicUsize,
}

#[async_trait]
impl FinalizedIndexerApi for NeverIndexer {
    async fn last_finalized_block_id(&self) -> Result<Option<u64>, ObservationError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Err(ObservationError::InvalidObservation)
    }

    async fn block_by_id(&self, _block_id: u64) -> Result<Option<IndexedBlock>, ObservationError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Err(ObservationError::InvalidObservation)
    }

    async fn block_by_hash(
        &self,
        _block_hash: [u8; 32],
    ) -> Result<Option<IndexedBlock>, ObservationError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Err(ObservationError::InvalidObservation)
    }

    async fn account_view_at_block(
        &self,
        _actor: Actor,
        _block_id: u64,
    ) -> Result<HistoricalAccount, ObservationError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Err(ObservationError::InvalidObservation)
    }
}

fn h(byte: u8) -> Hex32 {
    Hex32::from_bytes([byte; 32])
}

fn block(block_id: u64, hash: [u8; 32], timestamp: u64) -> SequencerBlock {
    SequencerBlock {
        header: BlockHeader {
            block_id,
            prev_block_hash: [u8::try_from(block_id.saturating_sub(1)).unwrap(); 32],
            hash,
            timestamp,
        },
        transactions: Vec::new(),
        receipts: Vec::new(),
        bedrock_status: BedrockStatus::Pending,
    }
}

fn descriptor() -> RuntimeDescriptor {
    runtime(Participant::Maker, account_of(SIGNER), PROGRAM)
}

/// The pinned, immutable escrow program's header account.
fn escrow_program_header() -> Account {
    Account::default().with_actor_state(
        PROGRAM_LOADER_ACCOUNT_ID,
        ProgramHeader {
            image_id: PINNED_ESCROW_IMAGE_ID,
            program_first_segment: lee::AccountId::new([0xE6; 32]),
            immutable: true,
        }
        .to_loader_actor_state()
        .into(),
    )
}

#[allow(clippy::too_many_lines, reason = "one registration per RPC method")]
async fn node(
    behavior: NodeBehavior,
) -> (
    Arc<NodeState>,
    OfficialNodeRpc,
    jsonrpsee::server::ServerHandle,
) {
    let state = Arc::new(NodeState {
        behavior,
        last_block_reads: AtomicUsize::new(0),
        current_block_reads: AtomicUsize::new(0),
        submission_calls: AtomicUsize::new(0),
    });
    let server = ServerBuilder::default().build("127.0.0.1:0").await.unwrap();
    let address = server.local_addr().unwrap();
    let mut module = RpcModule::new(Arc::clone(&state));
    module
        .register_method("checkHealth", |_, _, _| Ok::<_, ErrorObjectOwned>(()))
        .unwrap();
    module
        .register_method("getChannelId", |_, _, _| {
            Ok::<_, ErrorObjectOwned>(hex::encode([2_u8; 32]))
        })
        .unwrap();
    // The zone of the chain the node serves: its channel and its genesis.
    module
        .register_method("getZoneId", |_, state, _| {
            Ok::<_, ErrorObjectOwned>(hex::encode(genesis_zone(&[2; 32], &state.genesis_hash())))
        })
        .unwrap();
    module
        .register_method("getAccountView", |params, _, _| {
            let actor: Actor = params.one()?;
            Ok::<_, ErrorObjectOwned>((actor.account_id == PROGRAM).then(escrow_program_header))
        })
        .unwrap();
    module
        .register_method("getLastBlockId", |_, state, _| {
            let read = state.last_block_reads.fetch_add(1, Ordering::SeqCst);
            let height = match state.behavior {
                NodeBehavior::HeightMovesOnce if read > 0 => CURRENT_HEIGHT + 1,
                NodeBehavior::HeightMovement => CURRENT_HEIGHT + u64::try_from(read).unwrap(),
                _ => CURRENT_HEIGHT,
            };
            Ok::<_, ErrorObjectOwned>(height)
        })
        .unwrap();
    module
        .register_method("getBlock", |params, state, _| {
            let block_id: u64 = params.one()?;
            let observed = if block_id == GENESIS_BLOCK_ID {
                block(GENESIS_BLOCK_ID, state.genesis_hash(), 1_800_000_000_001)
            } else {
                let read = state.current_block_reads.fetch_add(1, Ordering::SeqCst);
                let hash = if matches!(state.behavior, NodeBehavior::ZeroHash) {
                    [0; 32]
                } else if matches!(state.behavior, NodeBehavior::SameHeightReplacement)
                    && read % 2 == 1
                {
                    [72; 32]
                } else {
                    [71; 32]
                };
                let timestamp = if matches!(state.behavior, NodeBehavior::ZeroTimestamp) {
                    0
                } else {
                    CURRENT_TIMESTAMP_MS
                };
                block(block_id, hash, timestamp)
            };
            Ok::<_, ErrorObjectOwned>(Some(observed))
        })
        .unwrap();
    module
        .register_method("sendTransaction", |_, state, _| {
            state.submission_calls.fetch_add(1, Ordering::SeqCst);
            Ok::<_, ErrorObjectOwned>(TransactionHash([0; 32]))
        })
        .unwrap();
    let handle = server.start(module);
    let node = OfficialNodeRpc::connect(&format!("http://{address}/")).unwrap();
    (state, node, handle)
}

fn bridge_runtime<I: FinalizedIndexerApi + 'static>(
    descriptor: RuntimeDescriptor,
    node: OfficialNodeRpc,
    indexer: Arc<I>,
) -> BridgeRuntime {
    let planner = NativeEscrowPlanner::new(
        Participant::Maker,
        secret(SIGNER),
        PROGRAM,
        descriptor.clone(),
        Arc::new(ChainNonces::new(0, &[])),
    )
    .unwrap();
    BridgeRuntime::new(descriptor, Arc::new(planner), Arc::new(node), indexer)
}

fn request(run_id: &RunId, descriptor: &RuntimeDescriptor) -> ObserveCurrentClockRequest {
    ObserveCurrentClockRequest::new(
        MessageContext::new(
            run_id.clone(),
            RequestId::new("observe-current-clock-0001").unwrap(),
            Participant::Maker,
        ),
        descriptor.clone(),
    )
}

#[tokio::test]
async fn authenticated_current_clock_is_repeatable_current_and_never_submits() {
    let descriptor = descriptor();
    let run_id = RunId::new("current-clock-run-0000000000000000000000000001").unwrap();
    let (node_state, node, node_handle) = node(NodeBehavior::Stable).await;
    let indexer = Arc::new(NeverIndexer {
        calls: AtomicUsize::new(0),
    });
    let runtime = Arc::new(bridge_runtime(
        descriptor.clone(),
        node,
        Arc::clone(&indexer),
    ));
    let state_directory = tempfile::tempdir().unwrap();
    let bridge = start_bridge_server(
        BridgeServerConfig::new(
            run_id.clone(),
            BridgeServerCapability::new(CAPABILITY).unwrap(),
            state_directory.path().join("idempotency.json"),
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
        ),
        runtime,
    )
    .await
    .unwrap();

    let observe = || async {
        BridgeClient::connect(BridgeClientConfig::new(
            bridge.endpoint(),
            SidecarCapability::new(CAPABILITY).unwrap(),
            run_id.clone(),
            descriptor.clone(),
            Duration::from_secs(2),
        ))
        .unwrap()
        .observe_current_clock(request(&run_id, &descriptor))
        .await
    };
    let first = observe().await.unwrap();
    let second = observe().await.unwrap();

    assert_eq!(first, second);
    assert_eq!(
        first.clock,
        ChainClock::new(h(71), CURRENT_HEIGHT, CURRENT_TIMESTAMP_MS)
    );
    assert_eq!(first.runtime, descriptor);
    assert_eq!(node_state.last_block_reads.load(Ordering::SeqCst), 6);
    assert_eq!(node_state.current_block_reads.load(Ordering::SeqCst), 4);
    assert_eq!(node_state.submission_calls.load(Ordering::SeqCst), 0);
    assert_eq!(indexer.calls.load(Ordering::SeqCst), 0);

    bridge.stop().await.unwrap();
    node_handle.stop().unwrap();
    node_handle.stopped().await;
}

#[tokio::test]
async fn current_clock_reads_a_fresh_bracket_after_the_tip_moved_once() {
    let descriptor = descriptor();
    let run_id = RunId::new("current-clock-run-0000000000000000000000000001").unwrap();
    let (node_state, node, node_handle) = node(NodeBehavior::HeightMovesOnce).await;
    let indexer = Arc::new(NeverIndexer {
        calls: AtomicUsize::new(0),
    });
    let runtime = bridge_runtime(descriptor.clone(), node, Arc::clone(&indexer));

    let observed = runtime
        .observe_current_clock(&request(&run_id, &descriptor))
        .await
        .unwrap();

    assert_eq!(
        observed.clock,
        ChainClock::new(h(71), CURRENT_HEIGHT + 1, CURRENT_TIMESTAMP_MS)
    );
    // The first bracket stops at its second height read; the second is whole.
    assert_eq!(node_state.last_block_reads.load(Ordering::SeqCst), 5);
    assert_eq!(node_state.submission_calls.load(Ordering::SeqCst), 0);
    node_handle.stop().unwrap();
    node_handle.stopped().await;
}

#[tokio::test]
async fn current_clock_rejects_movement_replacement_zero_time_and_identity_drift() {
    for (behavior, expected) in [
        (NodeBehavior::HeightMovement, BridgeRuntimeError::MovingTip),
        (
            NodeBehavior::SameHeightReplacement,
            BridgeRuntimeError::MovingTip,
        ),
        (
            NodeBehavior::ZeroTimestamp,
            BridgeRuntimeError::InvalidObservation,
        ),
        (
            NodeBehavior::ZeroHash,
            BridgeRuntimeError::InvalidObservation,
        ),
        (
            NodeBehavior::WrongGenesis,
            BridgeRuntimeError::InvalidObservation,
        ),
    ] {
        let descriptor = descriptor();
        let run_id = RunId::new("current-clock-run-0000000000000000000000000001").unwrap();
        let (node_state, node, node_handle) = node(behavior).await;
        let indexer = Arc::new(NeverIndexer {
            calls: AtomicUsize::new(0),
        });
        let runtime = bridge_runtime(descriptor.clone(), node, Arc::clone(&indexer));

        assert_eq!(
            runtime
                .observe_current_clock(&request(&run_id, &descriptor))
                .await
                .unwrap_err(),
            expected,
            "{behavior:?}"
        );
        assert_eq!(node_state.submission_calls.load(Ordering::SeqCst), 0);
        assert_eq!(indexer.calls.load(Ordering::SeqCst), 0);
        node_handle.stop().unwrap();
        node_handle.stopped().await;
    }
}

#[derive(Debug)]
struct AdvancingFinalizedIndexer {
    last_finalized_reads: AtomicUsize,
    block_reads: AtomicUsize,
}

impl AdvancingFinalizedIndexer {
    fn tip_for_read(read: usize) -> u64 {
        if read < 2 { 70 } else { 71 }
    }

    fn indexed_block(block_id: u64) -> IndexedBlock {
        let hash_byte = if block_id == GENESIS_BLOCK_ID {
            3_u8
        } else {
            u8::try_from(block_id).unwrap()
        };
        IndexedBlock {
            header: IndexedBlockHeader {
                block_id,
                prev_block_hash: IndexedHashType([hash_byte.saturating_sub(1); 32]),
                hash: IndexedHashType([hash_byte; 32]),
                timestamp: 1_850_000_000_000 + block_id,
            },
            body: IndexedBlockBody {
                transactions: Vec::new(),
                receipts: Vec::new(),
            },
            bedrock_status: IndexedBedrockStatus::Finalized,
        }
    }
}

#[async_trait]
impl FinalizedIndexerApi for AdvancingFinalizedIndexer {
    async fn last_finalized_block_id(&self) -> Result<Option<u64>, ObservationError> {
        let read = self.last_finalized_reads.fetch_add(1, Ordering::SeqCst);
        Ok(Some(Self::tip_for_read(read)))
    }

    async fn block_by_id(&self, block_id: u64) -> Result<Option<IndexedBlock>, ObservationError> {
        self.block_reads.fetch_add(1, Ordering::SeqCst);
        Ok(Some(Self::indexed_block(block_id)))
    }

    async fn block_by_hash(
        &self,
        block_hash: [u8; 32],
    ) -> Result<Option<IndexedBlock>, ObservationError> {
        self.block_reads.fetch_add(1, Ordering::SeqCst);
        let block_id = if block_hash == [3; 32] {
            GENESIS_BLOCK_ID
        } else {
            u64::from(block_hash[0])
        };
        Ok(Some(Self::indexed_block(block_id)))
    }

    async fn account_view_at_block(
        &self,
        _actor: Actor,
        _block_id: u64,
    ) -> Result<HistoricalAccount, ObservationError> {
        Err(ObservationError::InvalidObservation)
    }
}

fn finalized_request(
    run_id: &RunId,
    descriptor: &RuntimeDescriptor,
    request_id: &str,
) -> ObserveFinalizedClockRequest {
    ObserveFinalizedClockRequest::new(
        MessageContext::new(
            run_id.clone(),
            RequestId::new(request_id).unwrap(),
            Participant::Maker,
        ),
        descriptor.clone(),
    )
}

#[tokio::test]
async fn authenticated_finalized_clock_advances_independently_of_fixed_effect_windows() {
    let descriptor = descriptor();
    let run_id = RunId::new("finalized-clock-run-00000000000000000000000001").unwrap();
    let (node_state, node, node_handle) = node(NodeBehavior::Stable).await;
    let indexer = Arc::new(AdvancingFinalizedIndexer {
        last_finalized_reads: AtomicUsize::new(0),
        block_reads: AtomicUsize::new(0),
    });
    let runtime = Arc::new(bridge_runtime(
        descriptor.clone(),
        node,
        Arc::clone(&indexer),
    ));
    let state_directory = tempfile::tempdir().unwrap();
    let bridge = start_bridge_server(
        BridgeServerConfig::new(
            run_id.clone(),
            BridgeServerCapability::new(CAPABILITY).unwrap(),
            state_directory.path().join("idempotency.json"),
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
        ),
        runtime,
    )
    .await
    .unwrap();
    let client = BridgeClient::connect(BridgeClientConfig::new(
        bridge.endpoint(),
        SidecarCapability::new(CAPABILITY).unwrap(),
        run_id.clone(),
        descriptor.clone(),
        Duration::from_secs(2),
    ))
    .unwrap();

    let first = client
        .observe_finalized_clock(finalized_request(
            &run_id,
            &descriptor,
            "finalized-clock-0001",
        ))
        .await
        .unwrap();
    let second = client
        .observe_finalized_clock(finalized_request(
            &run_id,
            &descriptor,
            "finalized-clock-0002",
        ))
        .await
        .unwrap();

    assert_eq!(first.clock.height, 70);
    assert_eq!(second.clock.height, 71);
    assert_eq!(node_state.submission_calls.load(Ordering::SeqCst), 0);
    assert_eq!(node_state.last_block_reads.load(Ordering::SeqCst), 0);
    assert_eq!(indexer.last_finalized_reads.load(Ordering::SeqCst), 4);
    assert_eq!(indexer.block_reads.load(Ordering::SeqCst), 16);

    bridge.stop().await.unwrap();
    node_handle.stop().unwrap();
    node_handle.stopped().await;
}
