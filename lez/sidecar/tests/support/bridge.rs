//! One role's bridge sidecar over the fake sequencer and the fake indexer:
//! the durable planner, the bridge runtime, the authenticated bridge server
//! and a bridge client of it, as the `lez-bridge-sidecar` binary composes
//! them.
//!
//! The fake sequencer is the descriptor's chain: its channel and genesis
//! block are the fixtures' runtime's (`support::runtime`), so its zone is
//! `support::zone()`, and the pinned, immutable escrow program is deployed
//! under [`PROGRAM`] ([`deploy_pinned_escrow`]).

use std::{
    net::{Ipv4Addr, SocketAddr},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

use lee::{Account, AccountId};
use lee_core::{
    program::{PROGRAM_LOADER_ACCOUNT_ID, ProgramHeader},
    signing_key::signature_program_id,
};
use lez_bridge_client::{BridgeClient, BridgeClientConfig, SidecarCapability};
use lez_bridge_protocol::{Participant, RunId, RuntimeDescriptor};
use lez_sidecar::{
    BridgeRuntime, BridgeServerCapability, BridgeServerConfig, BridgeServerHandle,
    FinalizedIndexerApi, NativeEscrowPlanner, OfficialNodeRpc, PINNED_ESCROW_IMAGE_ID,
    start_bridge_server,
};
use program_loader_core::LoaderActorState as _;

use super::{PROGRAM, fake_indexer::FakeIndexer, fake_sequencer::FakeSequencer, runtime, secret};

/// The bearer capability of every fixture server.
pub const CAPABILITY: &str = "lez-sidecar-bridge-test-capability-0001";

/// The run every fixture server serves.
pub const RUN: &str = "lez-sidecar-bridge-test-run-0001";

/// The run id of [`RUN`].
#[must_use]
pub fn run_id() -> RunId {
    RunId::new(RUN).expect("run id")
}

/// Deploys the pinned escrow program under [`PROGRAM`]: a loader header with
/// the pinned image id, immutable.
pub fn deploy_pinned_escrow(sequencer: &FakeSequencer) {
    deploy_escrow(sequencer, PINNED_ESCROW_IMAGE_ID, true);
}

/// Deploys an escrow program header under [`PROGRAM`].
pub fn deploy_escrow(sequencer: &FakeSequencer, image_id: [u32; 8], immutable: bool) {
    let header = ProgramHeader {
        image_id,
        program_first_segment: AccountId::new([0xE6; 32]),
        immutable,
    };
    sequencer.set_account(
        PROGRAM,
        Account::default().with_actor_state(
            PROGRAM_LOADER_ACCOUNT_ID,
            header.to_loader_actor_state().into(),
        ),
    );
}

/// Gives `account_id` a native balance, keeping its nonce.
pub fn fund(sequencer: &FakeSequencer, account_id: AccountId, balance: u128) {
    let mut chain = sequencer.chain();
    let nonce = chain
        .accounts
        .get(&account_id)
        .map_or(0, |account| account.nonce.0);
    let mut account = Account::funded(balance);
    account.nonce.0 = nonce;
    chain.accounts.insert(account_id, account);
}

/// Sets the account of the secret `[byte; 32]`: `balance`, at `nonce`,
/// holding the signing key of that nonce, as the chain holds it after the
/// account's `nonce` transactions.
pub fn set_signer(sequencer: &FakeSequencer, byte: u8, nonce: u128, balance: u128) {
    let mut account = Account::funded(balance);
    if let Some(key) = super::stored_key(byte, nonce) {
        account = account.with_actor_state(signature_program_id(), key.encode());
    }
    account.nonce.0 = nonce;
    sequencer.set_account(super::account_of(byte), account);
}

/// A started fixture sequencer: the descriptor's chain with the pinned
/// escrow program.
pub async fn sequencer() -> FakeSequencer {
    let sequencer = FakeSequencer::start().await;
    deploy_pinned_escrow(&sequencer);
    sequencer
}

/// One role's sidecar: its planner, runtime and server.
pub struct Sidecar {
    pub descriptor: RuntimeDescriptor,
    pub planner: Arc<NativeEscrowPlanner>,
    pub runtime: Arc<BridgeRuntime>,
    pub server: BridgeServerHandle,
    pub state: PathBuf,
}

impl std::fmt::Debug for Sidecar {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Sidecar")
            .field("descriptor", &self.descriptor)
            .finish_non_exhaustive()
    }
}

impl Sidecar {
    /// A client of this sidecar's server.
    #[must_use]
    pub fn client(&self) -> BridgeClient {
        client(self.server.endpoint(), self.descriptor.clone())
    }

    /// Stops the server.
    pub async fn stop(self) {
        self.server.stop().await.expect("server stops");
    }
}

/// A bridge client of the server at `endpoint`.
#[must_use]
pub fn client(endpoint: &str, descriptor: RuntimeDescriptor) -> BridgeClient {
    BridgeClient::connect(BridgeClientConfig::new(
        endpoint,
        SidecarCapability::new(CAPABILITY).expect("capability"),
        run_id(),
        descriptor,
        Duration::from_secs(5),
    ))
    .expect("bridge client")
}

/// The pieces of one sidecar a test builds itself.
pub struct Parts {
    pub descriptor: RuntimeDescriptor,
    pub planner: Arc<NativeEscrowPlanner>,
    pub runtime: BridgeRuntime,
}

/// The planner and runtime of `role` signing with the secret
/// `[signer; 32]`, over `sequencer` and `indexer`, with its durable state in
/// `state` (an owner-only directory).
#[must_use]
pub fn parts(
    role: Participant,
    signer: u8,
    sequencer: &FakeSequencer,
    indexer: Arc<dyn FinalizedIndexerApi>,
    state: &std::path::Path,
) -> Parts {
    let descriptor = runtime(role, super::account_of(signer), PROGRAM);
    let node = Arc::new(OfficialNodeRpc::connect_local(&sequencer.url()).expect("local node"));
    let planner = Arc::new(
        NativeEscrowPlanner::new_durable(
            role,
            secret(signer),
            PROGRAM,
            descriptor.clone(),
            Arc::clone(&node),
            state,
        )
        .expect("durable planner"),
    );
    let runtime = BridgeRuntime::new(descriptor.clone(), Arc::clone(&planner), node, indexer);
    Parts {
        descriptor,
        planner,
        runtime,
    }
}

/// Starts the server of `runtime` with its request journal in `state`.
///
/// # Panics
///
/// When the server does not start.
pub async fn serve(runtime: Arc<BridgeRuntime>, state: &std::path::Path) -> BridgeServerHandle {
    start_bridge_server(
        BridgeServerConfig::new(
            run_id(),
            BridgeServerCapability::new(CAPABILITY).expect("capability"),
            state.join("bridge-requests.v1.json"),
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
        ),
        runtime,
    )
    .await
    .expect("bridge server starts")
}

/// Starts the sidecar of `role` (secret `[signer; 32]`) over `sequencer` and
/// `indexer`, its durable state and request journal in `state`.
pub async fn start(
    role: Participant,
    signer: u8,
    sequencer: &FakeSequencer,
    indexer: Arc<FakeIndexer>,
    state: &std::path::Path,
) -> Sidecar {
    let Parts {
        descriptor,
        planner,
        runtime,
    } = parts(role, signer, sequencer, indexer, state);
    let runtime = Arc::new(runtime);
    let server = serve(Arc::clone(&runtime), state).await;
    Sidecar {
        descriptor,
        planner,
        runtime,
        server,
        state: state.to_path_buf(),
    }
}
