//! [`XmrNodeChainsV1`]: the chain backend of [`crate::XmrReferenceRoleActor`]
//! on real chains, over the components the Maker and Taker Nodes run.
//!
//! - **LEZ.** Each swap gets its own LEZ sidecar (`lez-v02-bridge-poc`, the
//!   program the Nodes spawn per swap: one sidecar holds one swap's durable
//!   reservations), started by this backend in the swap's own state
//!   directory and reached through [`BridgeClient`] (tags 13, 15, 16 and 17)
//!   and [`XmrReleaseClient`] (tag 14). Every preparation runs under a
//!   request id derived from the swap, the effect and its plan generation, so
//!   a call made again after a crash replays the sidecar's durable
//!   preparation: the same bytes. A submission returns once its exact
//!   transaction is final on LEZ, or once the escrow has ended another way,
//!   so the actor never sends an effect over one still in flight.
//! - **LEZ state and time.** The escrow is what the sidecar's finalized
//!   classifier finds for the swap's terms (Stage B's
//!   [`XmrLezBridgeBindingV3`]): each effect is looked for in finalized
//!   history from the height recorded when the swap was taken
//!   ([`XmrNodeChainsV1::register_swap`]), up to the finalized tip. The time
//!   is the finalized LEZ clock. Nothing is modelled.
//! - **Monero.** The role's monerod and wallet-rpc from its
//!   [`XmrRoleConfigV1`], as the Nodes use them: the Maker funds the shared
//!   address from its role wallet, the Taker finds and checks that output
//!   with a view-only wallet of the shared address (the
//!   [`MoneroOutputVerifier`] decides), and either sweeps the shared output
//!   with the rebuilt key to its role wallet. Every wallet-rpc sequence holds
//!   the role's wallet-rpc lock ([`MoneroWalletRpcLock`]), which the Node's
//!   tools on the same wallet-rpc take too. On Regtest the role mines the
//!   confirmations itself; on a public network its miners do, and the Taker's
//!   check waits for them.
//!
//! The actor names a swap to the backend with
//! [`XmrLifecycleChainsV1::open_swap`] before each step; the application
//! registers it once, at take time, with the Monero height the reservation
//! names.

use std::{
    collections::{BTreeMap, HashMap},
    fs::{self, OpenOptions},
    io::{Read as _, Write as _},
    net::{Ipv4Addr, SocketAddrV4, TcpListener, TcpStream},
    os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    str::FromStr as _,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use async_trait::async_trait;
use lez_bridge_adapter::XmrLezBridgeBindingV3;
use lez_bridge_client::{BridgeClient, BridgeClientConfig, SidecarCapability, XmrReleaseClient};
use lez_bridge_protocol::{
    AggregateBip340Signature, ClassifyFinalizedNativeXmrEffectV3Request,
    CompleteNativeXmrClaimV3Request, CompleteNativeXmrRefundV3Request, DiscoveryWindow,
    FinalizedNativeXmrEffectFactsV3, FinalizedNativeXmrScanOutcomeV3,
    FinalizedNativeXmrTransactionTargetV3, MessageContext, ObserveFinalizedClockRequest,
    ObserveNativeXmrEscrowTipV3Request, PrepareNativeXmrClaimAuthorizationV3Request,
    PrepareNativeXmrClaimV3Request, PrepareNativeXmrEscrowV3Request,
    PrepareNativeXmrPunishV3Request, PrepareNativeXmrRefundV3Request, PreparedTransaction,
    RequestId, RunId, RuntimeDescriptor, SubmissionOutcome,
    SubmitNativeXmrClaimAuthorizationV3Request, SubmitTransactionRequest, XmrClaimPartialV3,
    XmrNativeEffectV3, XmrNativeEscrowStateV3, XmrNativeEscrowTermsV3,
};
use lez_xmr_monero_adapter::{
    ExpectedMoneroOutput, MoneroAddress, MoneroChainIdentityAttestor, MoneroOutputVerifier,
    MoneroRegtestMining, MoneroRegtestWalletEffects, MoneroWalletRpcLock, SweepReconciliation,
};
use lez_xmr_swap_sdk::{
    MoneroPrivateViewKey, ReconstructedMoneroSpendKey, XmrActivatedAgreementV1, XmrAgreementV1,
    XmrLezInitializePlanV1, XmrLezLockCandidateV1, XmrLezLockStatusV1, XmrRoleV1,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use zeroize::Zeroizing;

use crate::{
    XmrEscrowObservationV1, XmrEscrowStateV1, XmrLifecycleChainsV1, XmrMoneroFundingV1,
    XmrRoleConfigV1, XmrSweepReconciliationV1, agreement_monero_identity, agreement_monero_network,
};

/// The per-swap record of the chains, in `<state root>/<swap id hex>/`.
const SWAP_RECORD_FILE: &str = "chains.json";
const SWAP_RECORD_SCHEMA_V1: u16 = 1;
const MAX_SWAP_RECORD_BYTES: u64 = 16 * 1024;
const SIDECAR_READY_TIMEOUT: Duration = Duration::from_mins(1);
const MAX_SIDECAR_LOG_SCAN_BYTES: u64 = 16 * 1024 * 1024;
/// How often a wait for an effect looks at LEZ again.
const POLL: Duration = Duration::from_secs(2);
/// How long a Monero step waits for the role's wallet-rpc lock.
const WALLET_LOCK_WAIT: Duration = Duration::from_mins(2);
/// How often one effect's plan is made again after its nonce was taken.
const MAX_PLAN_GENERATIONS: u32 = 4;

/// How the sidecar reaches LEZ, as the Nodes' `lez.sequencer_route`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum XmrLezRouteV1 {
    /// Literal-loopback sequencer and indexer (a devnet, or a local node).
    Local,
    /// The official public sequencer, with a loopback indexer.
    OfficialPublic,
}

/// One role's LEZ: the sidecar program the Nodes run, where it reaches LEZ,
/// and the role's signer and runtime identity.
#[derive(Clone, Debug)]
pub struct XmrLezSidecarConfigV1 {
    /// `lez-v02-bridge-poc`.
    pub program: PathBuf,
    pub route: XmrLezRouteV1,
    pub sequencer_url: String,
    pub indexer_url: String,
    /// The authenticated-transfer program, 64 lowercase hex.
    pub authenticated_transfer_program_id: String,
    /// The role's owner-private LEZ key (64 lowercase hex), which the sidecar
    /// signs with.
    pub signer_key_file: PathBuf,
    /// The runtime the role's sidecars run under: the role, the chain, the
    /// escrow program and the signer's account.
    pub runtime: RuntimeDescriptor,
    pub request_timeout: Duration,
    /// The largest finalized window one classification reads.
    pub discovery_max_blocks: u32,
    /// How long a submission waits for its transaction to be final before it
    /// fails (the actor drives again, and the same transaction is looked for).
    pub finality_wait: Duration,
}

/// One role's Monero: its role config (monerod, wallet-rpc, role wallet) and
/// the lock file every tool on that wallet-rpc takes.
#[derive(Clone, Debug)]
pub struct XmrMoneroRoleV1 {
    pub config: XmrRoleConfigV1,
    pub wallet_lock_file: PathBuf,
}

/// What the chains record for a swap when it is taken.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct SwapRecordV1 {
    schema_version: u16,
    /// The finalized LEZ height when the swap was taken: no effect of its
    /// escrow can be below it.
    lez_scan_from: u64,
    /// The Monero height the reservation names: the funding is above it.
    monero_restore_height: u64,
    /// The plan generation of each effect: a plan whose nonce another
    /// transaction of the signer took is made again under the next one.
    #[serde(default)]
    generations: BTreeMap<String, u32>,
    /// The role's own effects as it prepared them last, by effect: the
    /// Taker's sidecar finds its own effects (the funding, tag 14, tag 16)
    /// only by their exact transaction, and discovers by the terms only the
    /// Maker's.
    #[serde(default)]
    transactions: BTreeMap<String, PreparedTransaction>,
}

/// The production [`XmrLifecycleChainsV1`] of one role: LEZ through one
/// sidecar per swap, Monero through the role's own monerod and wallet-rpc.
pub struct XmrNodeChainsV1 {
    role: XmrRoleV1,
    state_root: PathBuf,
    lez: XmrLezSidecarConfigV1,
    monero: XmrMoneroRoleV1,
    swaps: Mutex<HashMap<[u8; 32], Arc<OpenSwap>>>,
    sidecars: Mutex<HashMap<[u8; 32], Arc<Sidecar>>>,
}

impl std::fmt::Debug for XmrNodeChainsV1 {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("XmrNodeChainsV1")
            .field("role", &self.role)
            .field("state_root", &self.state_root)
            .finish_non_exhaustive()
    }
}

/// A swap the actor opened: its escrow terms, the plan its lock follows,
/// its sidecar and what has been found of it on LEZ.
struct OpenSwap {
    swap_id: [u8; 32],
    terms: XmrNativeEscrowTermsV3,
    plan: XmrLezInitializePlanV1,
    finality_units: u32,
    sidecar: Arc<Sidecar>,
    scan: tokio::sync::Mutex<Scan>,
}

/// Each effect's finalized facts once found, else the height its look
/// resumes at.
#[derive(Default)]
struct Scan {
    found: HashMap<EffectKey, FinalizedNativeXmrEffectFactsV3>,
    cursor: HashMap<EffectKey, u64>,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum EffectKey {
    Fund,
    AuthorizeClaim,
    Claim,
    Refund,
    Punish,
}

impl EffectKey {
    const fn name(self) -> &'static str {
        match self {
            Self::Fund => "fund",
            Self::AuthorizeClaim => "authorize-claim",
            Self::Claim => "claim",
            Self::Refund => "refund",
            Self::Punish => "punish",
        }
    }

    /// Whether the role's sidecar discovers the effect by the terms; else it
    /// classifies only the exact transaction the role made.
    const fn discoverable_by(self, role: XmrRoleV1) -> bool {
        match role {
            XmrRoleV1::Maker => true,
            XmrRoleV1::Taker => matches!(self, Self::Claim | Self::Punish),
        }
    }

    const fn effect(self) -> XmrNativeEffectV3 {
        match self {
            Self::Fund => XmrNativeEffectV3::Fund,
            Self::AuthorizeClaim => XmrNativeEffectV3::AuthorizeClaim,
            Self::Claim => XmrNativeEffectV3::Claim,
            Self::Refund => XmrNativeEffectV3::Refund,
            Self::Punish => XmrNativeEffectV3::Punish,
        }
    }
}

/// One swap's running sidecar, a child of this process: it stops when this
/// process does (its standard input closes) and is started again, on its
/// durable state, by the next process that opens the swap.
struct Sidecar {
    endpoint: String,
    capability: Zeroizing<String>,
    run_id: RunId,
    child: Mutex<Option<Child>>,
}

impl Drop for Sidecar {
    fn drop(&mut self) {
        if let Ok(mut child) = self.child.lock()
            && let Some(mut child) = child.take()
        {
            // Closing stdin asks for a clean stop; the kill backs it up.
            drop(child.stdin.take());
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline {
                if matches!(child.try_wait(), Ok(Some(_))) {
                    return;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

static REQUEST_COUNTER: AtomicU64 = AtomicU64::new(0);

impl XmrNodeChainsV1 {
    /// The chains of `role`, keeping each swap's sidecar state and record
    /// under `state_root` (an owner-private directory, made if missing).
    ///
    /// # Errors
    ///
    /// Fails when the state root cannot be made, or the runtime is not the
    /// role's.
    pub fn new(
        role: XmrRoleV1,
        state_root: impl Into<PathBuf>,
        lez: XmrLezSidecarConfigV1,
        monero: XmrMoneroRoleV1,
    ) -> Result<Self> {
        let state_root = state_root.into();
        private_dir(&state_root)?;
        let expected = match role {
            XmrRoleV1::Maker => lez_bridge_protocol::Participant::Maker,
            XmrRoleV1::Taker => lez_bridge_protocol::Participant::Taker,
        };
        ensure!(
            lez.runtime.sidecar_role == expected,
            "the LEZ runtime is the {:?}'s, not the {role:?}'s",
            lez.runtime.sidecar_role
        );
        Ok(Self {
            role,
            state_root,
            lez,
            monero,
            swaps: Mutex::new(HashMap::new()),
            sidecars: Mutex::new(HashMap::new()),
        })
    }

    /// Records the swap when it is taken: the finalized LEZ height now (no
    /// effect of its escrow can be below it) and the Monero height the
    /// reservation names (`XmrMakerReservation::monero_restore_height`; the
    /// funding is above it). Starts the swap's sidecar. Registering again
    /// with the same height is a no-op.
    ///
    /// # Errors
    ///
    /// Fails when the sidecar does not start, LEZ does not answer, or the
    /// swap was registered with another Monero height.
    pub async fn register_swap(&self, swap_id: [u8; 32], monero_restore_height: u64) -> Result<()> {
        if let Some(record) = self.read_record(swap_id)? {
            ensure!(
                record.monero_restore_height == monero_restore_height,
                "the swap was registered with Monero height {}",
                record.monero_restore_height
            );
            return Ok(());
        }
        let sidecar = self.sidecar(swap_id)?;
        let height = self.finalized_clock(&sidecar).await?.height;
        self.write_record(
            swap_id,
            &SwapRecordV1 {
                schema_version: SWAP_RECORD_SCHEMA_V1,
                lez_scan_from: height,
                monero_restore_height,
                generations: BTreeMap::new(),
                transactions: BTreeMap::new(),
            },
        )
    }

    /// The finalized LEZ clock as the role's sidecars read it.
    ///
    /// # Errors
    ///
    /// Fails when no swap's sidecar is running or it does not answer.
    pub async fn finalized_lez_clock(&self) -> Result<lez_bridge_protocol::ChainClock> {
        let sidecar = self
            .sidecars
            .lock()
            .map_err(|_| anyhow!("the sidecar table is poisoned"))?
            .values()
            .next()
            .cloned()
            .context("no swap is open: register or open one first")?;
        self.finalized_clock(&sidecar).await
    }

    fn swap_dir(&self, swap_id: [u8; 32]) -> PathBuf {
        self.state_root.join(hex::encode(swap_id))
    }

    fn read_record(&self, swap_id: [u8; 32]) -> Result<Option<SwapRecordV1>> {
        let path = self.swap_dir(swap_id).join(SWAP_RECORD_FILE);
        if !path.exists() {
            return Ok(None);
        }
        let mut bytes = Vec::new();
        fs::File::open(&path)
            .and_then(|file| file.take(MAX_SWAP_RECORD_BYTES + 1).read_to_end(&mut bytes))
            .with_context(|| format!("read {}", path.display()))?;
        ensure!(
            bytes.len() as u64 <= MAX_SWAP_RECORD_BYTES,
            "the chains' swap record is oversized"
        );
        let record: SwapRecordV1 =
            serde_json::from_slice(&bytes).context("the chains' swap record is invalid")?;
        ensure!(
            record.schema_version == SWAP_RECORD_SCHEMA_V1,
            "unsupported chains' swap record"
        );
        Ok(Some(record))
    }

    fn write_record(&self, swap_id: [u8; 32], record: &SwapRecordV1) -> Result<()> {
        let dir = self.swap_dir(swap_id);
        private_dir(&dir)?;
        let staging = dir.join(format!("{SWAP_RECORD_FILE}.new"));
        let _ = fs::remove_file(&staging);
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&staging)?;
        file.write_all(&serde_json::to_vec_pretty(record)?)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&staging, dir.join(SWAP_RECORD_FILE))?;
        fs::File::open(&dir)?.sync_all()?;
        Ok(())
    }

    fn record(&self, swap_id: [u8; 32]) -> Result<SwapRecordV1> {
        self.read_record(swap_id)?.context(
            "the swap is not registered with the chains: register it when it is taken \
             (XmrNodeChainsV1::register_swap)",
        )
    }

    fn generation(&self, swap_id: [u8; 32], label: &str) -> Result<u32> {
        Ok(self
            .record(swap_id)?
            .generations
            .get(label)
            .copied()
            .unwrap_or(0))
    }

    /// The plan of `label` was taken (its nonce passed): the next one is
    /// made under a new request id.
    fn next_generation(&self, swap_id: [u8; 32], label: &str) -> Result<u32> {
        let mut record = self.record(swap_id)?;
        let next = record.generations.get(label).copied().unwrap_or(0) + 1;
        ensure!(
            next < MAX_PLAN_GENERATIONS,
            "the {label} plan was superseded {next} times: the role's LEZ account is in use \
             elsewhere"
        );
        record.generations.insert(label.to_owned(), next);
        self.write_record(swap_id, &record)?;
        Ok(next)
    }

    /// Records the exact transaction of one of the role's own effects before
    /// it is sent, so the effect is found final by its bytes.
    fn remember(
        &self,
        swap_id: [u8; 32],
        key: EffectKey,
        transaction: &PreparedTransaction,
    ) -> Result<()> {
        let mut record = self.record(swap_id)?;
        if record.transactions.get(key.name()) != Some(transaction) {
            record
                .transactions
                .insert(key.name().to_owned(), transaction.clone());
            self.write_record(swap_id, &record)?;
        }
        Ok(())
    }

    /// The swap's sidecar: the running one, or one started on its state.
    fn sidecar(&self, swap_id: [u8; 32]) -> Result<Arc<Sidecar>> {
        let mut sidecars = self
            .sidecars
            .lock()
            .map_err(|_| anyhow!("the sidecar table is poisoned"))?;
        if let Some(sidecar) = sidecars.get(&swap_id) {
            let exited = sidecar
                .child
                .lock()
                .map_err(|_| anyhow!("the sidecar handle is poisoned"))?
                .as_mut()
                .is_none_or(|child| matches!(child.try_wait(), Ok(Some(_)) | Err(_)));
            if !exited {
                return Ok(Arc::clone(sidecar));
            }
            sidecars.remove(&swap_id);
        }
        let sidecar = Arc::new(self.spawn_sidecar(swap_id)?);
        sidecars.insert(swap_id, Arc::clone(&sidecar));
        Ok(sidecar)
    }

    #[allow(clippy::too_many_lines)]
    fn spawn_sidecar(&self, swap_id: [u8; 32]) -> Result<Sidecar> {
        let dir = self.swap_dir(swap_id);
        private_dir(&dir)?;
        let state = dir.join("sidecar-state");
        private_dir(&state)?;
        let run_id = swap_run_id(swap_id)?;
        let runtime_file = dir.join("sidecar-runtime.json");
        write_private(
            &runtime_file,
            &serde_json::to_vec_pretty(&self.lez.runtime)?,
        )?;
        // A new capability per start: only this process's clients hold it.
        let mut secret = Zeroizing::new([0_u8; 32]);
        fs::File::open("/dev/urandom")
            .and_then(|mut random| random.read_exact(secret.as_mut()))
            .context("read OS randomness")?;
        let capability = Zeroizing::new(hex::encode(*secret));
        let capability_file = dir.join("sidecar-capability");
        write_private(
            &capability_file,
            Zeroizing::new(format!("{}\n", capability.as_str())).as_bytes(),
        )?;
        let port = free_loopback_port()?;
        let log_path = dir.join("sidecar.log");
        let log = OpenOptions::new()
            .append(true)
            .create(true)
            .mode(0o600)
            .open(&log_path)?;
        let started = log.metadata()?.len();
        let mut command = Command::new(&self.lez.program);
        match self.lez.route {
            XmrLezRouteV1::Local => {
                command.args(["--node-profile", "local"]);
            }
            XmrLezRouteV1::OfficialPublic => {
                command.args([
                    "--node-profile",
                    "official_public",
                    "--indexer-profile",
                    "local",
                ]);
            }
        }
        let child = command
            .arg("--listen-address")
            .arg(format!("127.0.0.1:{port}"))
            .arg("--sequencer-url")
            .arg(&self.lez.sequencer_url)
            .arg("--indexer-url")
            .arg(&self.lez.indexer_url)
            .arg("--run-id")
            .arg(run_id.as_str())
            .arg("--runtime-file")
            .arg(&runtime_file)
            .arg("--capability-file")
            .arg(&capability_file)
            .arg("--state-directory")
            .arg(&state)
            .arg("--authenticated-transfer-program-id")
            .arg(&self.lez.authenticated_transfer_program_id)
            .arg("--private-key-file")
            .arg(&self.lez.signer_key_file)
            .arg("--shutdown-on-stdin")
            .stdin(Stdio::piped())
            .stdout(Stdio::from(log.try_clone()?))
            .stderr(Stdio::from(log))
            .spawn()
            .with_context(|| format!("start {}", self.lez.program.display()))?;
        let sidecar = Sidecar {
            endpoint: format!("http://127.0.0.1:{port}/"),
            capability,
            run_id,
            child: Mutex::new(Some(child)),
        };
        let deadline = Instant::now() + SIDECAR_READY_TIMEOUT;
        loop {
            let fresh = read_log_from(&log_path, started)?;
            if fresh.contains("\"event\":\"ready\"")
                && TcpStream::connect_timeout(
                    &SocketAddrV4::new(Ipv4Addr::LOCALHOST, port).into(),
                    Duration::from_millis(300),
                )
                .is_ok()
            {
                return Ok(sidecar);
            }
            let exited = sidecar
                .child
                .lock()
                .map_err(|_| anyhow!("the sidecar handle is poisoned"))?
                .as_mut()
                .is_none_or(|child| matches!(child.try_wait(), Ok(Some(_)) | Err(_)));
            if exited || fresh.contains("failed") {
                bail!(
                    "the swap's LEZ sidecar did not start ({}): {}",
                    log_path.display(),
                    fresh.lines().last().unwrap_or("no output")
                );
            }
            ensure!(
                Instant::now() < deadline,
                "the swap's LEZ sidecar did not report readiness in time ({})",
                log_path.display()
            );
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    fn open(&self, agreement: &XmrAgreementV1) -> Result<Arc<OpenSwap>> {
        self.swaps
            .lock()
            .map_err(|_| anyhow!("the swap table is poisoned"))?
            .get(&agreement.body().swap_id())
            .cloned()
            .context("the actor did not open this swap with the chains")
    }

    fn config(&self, sidecar: &Sidecar) -> Result<BridgeClientConfig> {
        Ok(BridgeClientConfig::new(
            sidecar.endpoint.clone(),
            SidecarCapability::new(sidecar.capability.as_str().to_owned())
                .context("the sidecar capability")?,
            sidecar.run_id.clone(),
            self.lez.runtime.clone(),
            self.lez.request_timeout,
        ))
    }

    /// A fresh client: a client refuses a request id it has sent, and a
    /// replayed preparation is sent under the same one.
    fn client(&self, sidecar: &Sidecar) -> Result<BridgeClient> {
        BridgeClient::connect(self.config(sidecar)?).context("connect the swap's LEZ sidecar")
    }

    fn context(&self, sidecar: &Sidecar, request_id: RequestId) -> MessageContext {
        MessageContext::new(
            sidecar.run_id.clone(),
            request_id,
            self.lez.runtime.sidecar_role,
        )
    }

    /// The request id of one of the swap's preparations: the same for every
    /// call of the same plan generation.
    fn effect_request(&self, swap_id: [u8; 32], label: &str, generation: u32) -> Result<RequestId> {
        let digest = Sha256::new()
            .chain_update(b"lez-atomic-swaps/xmr-node-chains/v1\0")
            .chain_update(swap_id)
            .chain_update([match self.role {
                XmrRoleV1::Maker => 1,
                XmrRoleV1::Taker => 2,
            }])
            .chain_update(label.as_bytes())
            .chain_update(generation.to_be_bytes())
            .finalize();
        Ok(RequestId::new(hex::encode(digest))?)
    }

    async fn finalized_clock(&self, sidecar: &Sidecar) -> Result<lez_bridge_protocol::ChainClock> {
        Ok(self
            .client(sidecar)?
            .observe_finalized_clock(ObserveFinalizedClockRequest {
                context: self.context(sidecar, fresh_request("clock")?),
                runtime: self.lez.runtime.clone(),
            })
            .await
            .context("read the finalized LEZ clock")?
            .clock)
    }

    async fn tip_state(&self, swap: &OpenSwap) -> Result<Option<XmrNativeEscrowStateV3>> {
        Ok(self
            .client(&swap.sidecar)?
            .observe_native_xmr_escrow_tip_v3(ObserveNativeXmrEscrowTipV3Request::new(
                self.context(&swap.sidecar, fresh_request("escrow-tip")?),
                self.lez.runtime.clone(),
                swap.terms,
            ))
            .await
            .context("read the LEZ escrow at the sequencer tip")?
            .state)
    }

    /// Looks for every effect not found yet, in finalized history up to the
    /// finalized tip, and returns what is found.
    async fn scan(
        &self,
        swap: &OpenSwap,
    ) -> Result<HashMap<EffectKey, FinalizedNativeXmrEffectFactsV3>> {
        let mut scan = swap.scan.lock().await;
        let record = self.record(swap.swap_id)?;
        let from = record.lez_scan_from;
        let client = self.client(&swap.sidecar)?;
        let tip = self.finalized_clock(&swap.sidecar).await?.height;
        for key in [
            EffectKey::Fund,
            EffectKey::AuthorizeClaim,
            EffectKey::Claim,
            EffectKey::Refund,
            EffectKey::Punish,
        ] {
            if scan.found.contains_key(&key) {
                continue;
            }
            // Nothing spends or authorises an escrow that is not funded.
            if key != EffectKey::Fund && !scan.found.contains_key(&EffectKey::Fund) {
                break;
            }
            let target = if key.discoverable_by(self.role) {
                FinalizedNativeXmrTransactionTargetV3::DiscoverByTerms {}
            } else if let Some(transaction) = record.transactions.get(key.name()) {
                FinalizedNativeXmrTransactionTargetV3::exact(transaction.clone())
            } else {
                // The role has not made it: it is not there.
                continue;
            };
            let mut cursor = scan.cursor.get(&key).copied().unwrap_or(from);
            while cursor <= tip {
                let blocks = u32::try_from(
                    (tip - cursor + 1).min(u64::from(self.lez.discovery_max_blocks.max(1))),
                )?;
                let outcome = client
                    .classify_finalized_native_xmr_effect_v3(
                        ClassifyFinalizedNativeXmrEffectV3Request::new(
                            self.context(&swap.sidecar, fresh_request("scan")?),
                            self.lez.runtime.clone(),
                            swap.terms,
                            key.effect(),
                            target.clone(),
                            DiscoveryWindow::new(cursor, blocks)?,
                        ),
                    )
                    .await
                    .context("classify finalized LEZ history")?
                    .outcome;
                match outcome {
                    FinalizedNativeXmrScanOutcomeV3::Found { facts, .. } => {
                        ensure!(
                            facts.instruction.effect == key.effect(),
                            "the classifier found another effect"
                        );
                        scan.found.insert(key, *facts);
                        break;
                    }
                    FinalizedNativeXmrScanOutcomeV3::Absent { scanned_window, .. }
                    | FinalizedNativeXmrScanOutcomeV3::Uncertain { scanned_window, .. } => {
                        cursor = scanned_window
                            .start_height()
                            .saturating_add(u64::from(scanned_window.max_blocks()))
                            .max(cursor.saturating_add(1));
                    }
                    FinalizedNativeXmrScanOutcomeV3::Unavailable { reason } => {
                        bail!("finalized LEZ history is unavailable: {reason:?}");
                    }
                }
            }
            scan.cursor.insert(key, cursor.min(tip.saturating_add(1)));
        }
        Ok(scan.found.clone())
    }

    /// Submits one exact transaction through the generic route; `false` when
    /// its nonce was taken and the plan must be made again.
    async fn submit(&self, swap: &OpenSwap, transaction: &PreparedTransaction) -> Result<bool> {
        let submitted = self
            .client(&swap.sidecar)?
            .submit_transaction(SubmitTransactionRequest::new(
                self.context(
                    &swap.sidecar,
                    transaction.transaction_id.submission_request_id(),
                ),
                self.lez.runtime.clone(),
                transaction.clone(),
            ))
            .await
            .context("submit the LEZ transaction")?;
        ensure!(
            submitted.transaction_id == transaction.transaction_id,
            "the sidecar submitted another transaction"
        );
        Ok(!matches!(
            submitted.outcome,
            SubmissionOutcome::Superseded { .. }
        ))
    }

    /// Waits until `done` holds for what is final, up to the finality wait.
    async fn until_final(
        &self,
        swap: &OpenSwap,
        what: &str,
        done: impl Fn(&HashMap<EffectKey, FinalizedNativeXmrEffectFactsV3>) -> bool + Send,
    ) -> Result<()> {
        let deadline = Instant::now() + self.lez.finality_wait;
        loop {
            if done(&self.scan(swap).await?) {
                return Ok(());
            }
            ensure!(
                Instant::now() < deadline,
                "{what} is not final on LEZ after {:?}; it is looked for again on the next step",
                self.lez.finality_wait
            );
            tokio::time::sleep(POLL).await;
        }
    }

    /// Builds (prepares and, for tags 15 and 16, completes with the
    /// signature), submits and waits for one of the swap's spending effects.
    /// `build` gets a client and context for the preparation and another
    /// for the completion. A plan whose nonce was taken is made again; one
    /// that can no longer land (the escrow ended another way) ends the wait.
    async fn spend<B, BF>(
        &self,
        agreement: &XmrAgreementV1,
        key: EffectKey,
        label: &str,
        build: B,
    ) -> Result<()>
    where
        B: Fn(BridgeClient, MessageContext, BridgeClient, MessageContext) -> BF + Send + Sync,
        BF: std::future::Future<Output = Result<PreparedTransaction>> + Send,
    {
        let swap = self.open(agreement)?;
        if ended(&self.scan(&swap).await?) {
            return Ok(());
        }
        let mut generation = self.generation(swap.swap_id, label)?;
        loop {
            let transaction = build(
                self.client(&swap.sidecar)?,
                self.context(
                    &swap.sidecar,
                    self.effect_request(swap.swap_id, &format!("{label}-prepare"), generation)?,
                ),
                self.client(&swap.sidecar)?,
                self.context(
                    &swap.sidecar,
                    self.effect_request(swap.swap_id, &format!("{label}-complete"), generation)?,
                ),
            )
            .await?;
            self.remember(swap.swap_id, key, &transaction)?;
            if self.submit(&swap, &transaction).await? {
                break;
            }
            generation = self.next_generation(swap.swap_id, label)?;
        }
        self.until_final(&swap, label, |found| {
            found.contains_key(&key) || ended(found)
        })
        .await
    }

    /// Runs `work` holding the role's wallet-rpc lock.
    async fn with_wallet<T, F, Fut>(&self, work: F) -> Result<T>
    where
        F: FnOnce() -> Fut + Send,
        Fut: std::future::Future<Output = Result<T>> + Send,
        T: Send,
    {
        let path = self.monero.wallet_lock_file.clone();
        let lock = tokio::task::spawn_blocking(move || {
            MoneroWalletRpcLock::acquire_within(&path, WALLET_LOCK_WAIT)
        })
        .await
        .context("the wallet-rpc lock thread")?
        .context("take the role's wallet-rpc lock")?;
        let result = work().await;
        drop(lock);
        result
    }

    fn role_wallet(&self) -> Result<MoneroRegtestWalletEffects> {
        let config = &self.monero.config;
        Ok(
            MoneroRegtestWalletEffects::new(&config.monerod()?, &config.wallet_rpc()?)?
                .with_role_wallet(
                    config.wallet_name().to_owned(),
                    config.wallet_password()?.to_string(),
                )?,
        )
    }

    /// The role's daemon serves the swap's network and, on a public one, is
    /// current; on Regtest the capability to mine its confirmations.
    async fn daemon(&self, agreement: &XmrAgreementV1) -> Result<Option<MoneroRegtestMining>> {
        let monerod = self.monero.config.monerod()?;
        MoneroChainIdentityAttestor::new(agreement_monero_network(agreement), &monerod)?
            .verify_daemon_current()
            .await
            .context("the role's Monero daemon")?;
        Ok(MoneroRegtestMining::where_the_role_mines(
            agreement_monero_identity(agreement)?,
            &monerod,
        )
        .await?)
    }

    fn wallet_name(&self, agreement: &XmrAgreementV1, purpose: &str) -> String {
        let role = match self.role {
            XmrRoleV1::Maker => "maker",
            XmrRoleV1::Taker => "taker",
        };
        format!(
            "xmr-sdk-{}-{role}-{purpose}",
            &hex::encode(agreement.body().swap_id())[..16]
        )
    }
}

/// The wallet password of the swap's shared wallets: derived from the view
/// key, so a restarted process opens the file it made.
fn wallet_password(view: &[u8; 32]) -> Zeroizing<String> {
    Zeroizing::new(hex::encode(
        Sha256::new()
            .chain_update(b"lez-atomic-swaps/xmr-node-chains/shared-wallet/v1\0")
            .chain_update(view)
            .finalize(),
    ))
}

/// The view key, rebuilt from its bytes for each use that consumes it.
fn view_key(view: &[u8; 32]) -> Result<MoneroPrivateViewKey> {
    MoneroPrivateViewKey::from_monero_little_endian(*view).context("the swap's view key")
}

/// The escrow has ended: claimed, refunded or punished.
fn ended(found: &HashMap<EffectKey, FinalizedNativeXmrEffectFactsV3>) -> bool {
    [EffectKey::Claim, EffectKey::Refund, EffectKey::Punish]
        .iter()
        .any(|key| found.contains_key(key))
}

#[async_trait]
impl XmrLifecycleChainsV1 for XmrNodeChainsV1 {
    async fn open_swap(
        &self,
        agreement: &XmrAgreementV1,
        activation: &XmrActivatedAgreementV1,
    ) -> Result<()> {
        let swap_id = agreement.body().swap_id();
        self.record(swap_id)?;
        let binding = XmrLezBridgeBindingV3::new(agreement, activation)
            .map_err(|error| anyhow!("derive the LEZ escrow terms: {error}"))?;
        let sidecar = self.sidecar(swap_id)?;
        let mut swaps = self
            .swaps
            .lock()
            .map_err(|_| anyhow!("the swap table is poisoned"))?;
        let current = swaps
            .get(&swap_id)
            .filter(|open| open.terms == binding.terms() && Arc::ptr_eq(&open.sidecar, &sidecar));
        if current.is_none() {
            swaps.insert(
                swap_id,
                Arc::new(OpenSwap {
                    swap_id,
                    terms: binding.terms(),
                    plan: activation.lez_initialize_plan(agreement)?,
                    finality_units: agreement.body().lez().required_finality_units(),
                    sidecar,
                    scan: tokio::sync::Mutex::new(Scan::default()),
                }),
            );
        }
        Ok(())
    }

    async fn lez_time_ms(&self) -> Result<u64> {
        Ok(self.finalized_lez_clock().await?.timestamp_ms)
    }

    async fn observe_escrow(&self, agreement: &XmrAgreementV1) -> Result<XmrEscrowObservationV1> {
        let swap = self.open(agreement)?;
        let found = self.scan(&swap).await?;
        let state = if found.contains_key(&EffectKey::Punish) {
            XmrEscrowStateV1::Punished
        } else if found.contains_key(&EffectKey::Refund) {
            XmrEscrowStateV1::Refunded
        } else if found.contains_key(&EffectKey::Claim) {
            XmrEscrowStateV1::Claimed
        } else if found.contains_key(&EffectKey::AuthorizeClaim) {
            XmrEscrowStateV1::ClaimAuthorized
        } else if found.contains_key(&EffectKey::Fund) {
            XmrEscrowStateV1::Funded
        } else {
            XmrEscrowStateV1::Absent
        };
        let signature = |key| {
            found
                .get(&key)
                .and_then(|facts| facts.aggregate_signature)
                .map(|signature| *signature.as_bytes())
        };
        Ok(XmrEscrowObservationV1 {
            state,
            // The funding the classifier found final for these terms: the
            // escrow the plan initialises, funded in that block.
            lock: found.get(&EffectKey::Fund).map(|facts| {
                XmrLezLockCandidateV1::new(
                    swap.plan.clone(),
                    swap.plan.metadata_version(),
                    XmrLezLockStatusV1::Funded,
                    swap.finality_units,
                    facts.containing_block.timestamp_ms,
                    *facts.transaction.transaction_id.as_bytes(),
                    *facts.containing_block.block_hash.as_bytes(),
                )
            }),
            published_claim_partial: found
                .get(&EffectKey::AuthorizeClaim)
                .and_then(|facts| facts.instruction.published_claim_partial)
                .map(|partial| *partial.as_bytes()),
            claim_signature: signature(EffectKey::Claim),
            refund_signature: signature(EffectKey::Refund),
        })
    }

    async fn submit_lock(&self, plan: &XmrLezInitializePlanV1) -> Result<()> {
        let swap = self
            .swaps
            .lock()
            .map_err(|_| anyhow!("the swap table is poisoned"))?
            .get(&plan.swap_id())
            .cloned()
            .context("the actor did not open this swap with the chains")?;
        ensure!(*plan == swap.plan, "the lock plan is not the swap's");
        if self.scan(&swap).await?.contains_key(&EffectKey::Fund) {
            return Ok(());
        }
        let label = "tag13";
        let mut generation = self.generation(swap.swap_id, label)?;
        loop {
            let prepared = self
                .client(&swap.sidecar)?
                .prepare_native_xmr_escrow_v3(PrepareNativeXmrEscrowV3Request::new(
                    self.context(
                        &swap.sidecar,
                        self.effect_request(swap.swap_id, "tag13-prepare", generation)?,
                    ),
                    self.lez.runtime.clone(),
                    swap.terms,
                ))
                .await
                .context("prepare the LEZ escrow (tag 13)")?;
            self.remember(swap.swap_id, EffectKey::Fund, &prepared.funding)?;
            // The initialization, unless the escrow already holds it.
            if self.tip_state(&swap).await?.is_none()
                && !self.submit(&swap, &prepared.initialization).await?
            {
                generation = self.next_generation(swap.swap_id, label)?;
                continue;
            }
            // The funding goes out once the initialization is in a block: the
            // sidecar refuses a funding whose initialization is not included,
            // and the classifier needs the two in separate blocks.
            let deadline = Instant::now() + self.lez.finality_wait;
            while self.tip_state(&swap).await?.is_none() {
                ensure!(
                    Instant::now() < deadline,
                    "the LEZ escrow's initialization is not in a block after {:?}",
                    self.lez.finality_wait
                );
                tokio::time::sleep(POLL).await;
            }
            if matches!(
                self.tip_state(&swap).await?,
                Some(XmrNativeEscrowStateV3::Empty)
            ) && !self.submit(&swap, &prepared.funding).await?
            {
                bail!(
                    "the escrow's funding was superseded after its initialization landed: the \
                     Taker's LEZ account is in use elsewhere"
                );
            }
            break;
        }
        self.until_final(&swap, "the LEZ lock (tag 13)", |found| {
            found.contains_key(&EffectKey::Fund)
        })
        .await
    }

    async fn submit_claim_authorization(
        &self,
        agreement: &XmrAgreementV1,
        partial: [u8; 32],
    ) -> Result<()> {
        let swap = self.open(agreement)?;
        let found = self.scan(&swap).await?;
        if found.contains_key(&EffectKey::AuthorizeClaim) || ended(&found) {
            return Ok(());
        }
        let label = "tag14";
        let mut generation = self.generation(swap.swap_id, label)?;
        loop {
            let prepared = self
                .client(&swap.sidecar)?
                .prepare_native_xmr_claim_authorization_v3(
                    PrepareNativeXmrClaimAuthorizationV3Request::new(
                        self.context(
                            &swap.sidecar,
                            self.effect_request(swap.swap_id, "tag14-prepare", generation)?,
                        ),
                        self.lez.runtime.clone(),
                        swap.terms,
                        XmrClaimPartialV3::new(partial)
                            .map_err(|error| anyhow!("the claim partial: {error:?}"))?,
                    ),
                )
                .await
                .context("prepare the LEZ claim authorization (tag 14)")?
                .authorization;
            self.remember(swap.swap_id, EffectKey::AuthorizeClaim, &prepared)?;
            // Tag 14 has its own submission route.
            let submitted = XmrReleaseClient::connect(self.config(&swap.sidecar)?)
                .context("connect the swap's LEZ sidecar")?
                .submit_native_xmr_claim_authorization_v3(
                    SubmitNativeXmrClaimAuthorizationV3Request::new(
                        self.context(
                            &swap.sidecar,
                            prepared.transaction_id.submission_request_id(),
                        ),
                        self.lez.runtime.clone(),
                        swap.terms,
                        prepared.clone(),
                    ),
                )
                .await
                .context("submit the LEZ claim authorization (tag 14)")?;
            ensure!(
                submitted.authorization_transaction_id == prepared.transaction_id,
                "the sidecar submitted another claim authorization"
            );
            if !matches!(submitted.outcome, SubmissionOutcome::Superseded { .. }) {
                break;
            }
            generation = self.next_generation(swap.swap_id, label)?;
        }
        self.until_final(&swap, "the claim authorization (tag 14)", |found| {
            found.contains_key(&EffectKey::AuthorizeClaim) || ended(found)
        })
        .await
    }

    async fn submit_claim(&self, agreement: &XmrAgreementV1, signature: [u8; 64]) -> Result<()> {
        let terms = self.open(agreement)?.terms;
        let runtime = &self.lez.runtime;
        self.spend(
            agreement,
            EffectKey::Claim,
            "tag15",
            |client, context, completer, completion| async move {
                let claim = client
                    .prepare_native_xmr_claim_v3(PrepareNativeXmrClaimV3Request::new(
                        context,
                        runtime.clone(),
                        terms,
                    ))
                    .await
                    .context("prepare the LEZ claim (tag 15)")?
                    .claim;
                Ok(completer
                    .complete_native_xmr_claim_v3(
                        CompleteNativeXmrClaimV3Request::new(
                            completion,
                            runtime.clone(),
                            terms,
                            claim,
                            AggregateBip340Signature::from_bytes(signature),
                        )
                        .map_err(|error| anyhow!("the claim completion: {error:?}"))?,
                    )
                    .await
                    .context("complete the LEZ claim (tag 15)")?
                    .claim)
            },
        )
        .await
    }

    async fn submit_refund(&self, agreement: &XmrAgreementV1, signature: [u8; 64]) -> Result<()> {
        let terms = self.open(agreement)?.terms;
        let runtime = &self.lez.runtime;
        self.spend(
            agreement,
            EffectKey::Refund,
            "tag16",
            |client, context, completer, completion| async move {
                let refund = client
                    .prepare_native_xmr_refund_v3(PrepareNativeXmrRefundV3Request::new(
                        context,
                        runtime.clone(),
                        terms,
                    ))
                    .await
                    .context("prepare the LEZ refund (tag 16)")?
                    .refund;
                Ok(completer
                    .complete_native_xmr_refund_v3(
                        CompleteNativeXmrRefundV3Request::new(
                            completion,
                            runtime.clone(),
                            terms,
                            refund,
                            AggregateBip340Signature::from_bytes(signature),
                        )
                        .map_err(|error| anyhow!("the refund completion: {error:?}"))?,
                    )
                    .await
                    .context("complete the LEZ refund (tag 16)")?
                    .refund)
            },
        )
        .await
    }

    async fn submit_punish(&self, agreement: &XmrAgreementV1) -> Result<()> {
        let terms = self.open(agreement)?.terms;
        let runtime = &self.lez.runtime;
        self.spend(
            agreement,
            EffectKey::Punish,
            "tag17",
            |client, context, _, _| async move {
                Ok(client
                    .prepare_native_xmr_punish_v3(PrepareNativeXmrPunishV3Request::new(
                        context,
                        runtime.clone(),
                        terms,
                    ))
                    .await
                    .context("prepare the LEZ punishment (tag 17)")?
                    .punish)
            },
        )
        .await
    }

    async fn fund_monero(&self, agreement: &XmrAgreementV1) -> Result<XmrMoneroFundingV1> {
        let restore_height = self
            .record(agreement.body().swap_id())?
            .monero_restore_height;
        self.with_wallet(|| async {
            let mining = self.daemon(agreement).await?;
            let wallet = self.role_wallet()?;
            let shared = agreement.shared_address();
            let amount = agreement.body().monero().amount_piconero();
            let transaction = match &mining {
                // On Regtest the role mines its funding's confirmations.
                Some(mining) => wallet
                    .fund_shared_exact_and_confirm(mining, shared, amount)
                    .await?
                    .transaction_id(),
                // Elsewhere the network's miners confirm it, and the Taker's
                // check waits for them.
                None => wallet.fund_shared_exact_once(shared, amount).await?,
            };
            Ok(XmrMoneroFundingV1 {
                transaction: hex::encode(AsRef::<[u8]>::as_ref(&transaction)),
                restore_height,
            })
        })
        .await
    }

    async fn find_monero_funding(
        &self,
        agreement: &XmrAgreementV1,
        view: MoneroPrivateViewKey,
    ) -> Result<Option<XmrMoneroFundingV1>> {
        let restore_height = self
            .record(agreement.body().swap_id())?
            .monero_restore_height;
        let view_bytes = view.into_monero_little_endian();
        self.with_wallet(move || async move {
            self.daemon(agreement).await?;
            let config = &self.monero.config;
            let (monerod, wallet_rpc) = (config.monerod()?, config.wallet_rpc()?);
            let role = self.role_wallet()?;
            let name = self.wallet_name(agreement, "view");
            let password = wallet_password(&view_bytes);
            let shared = MoneroRegtestWalletEffects::new(&monerod, &wallet_rpc)?
                .with_role_wallet(name.clone(), password.to_string())?;
            let found = async {
                // A wallet made by an earlier step is opened instead.
                if role
                    .restore_shared_view_only(
                        agreement.shared_address(),
                        view_key(&view_bytes)?,
                        name,
                        password.to_string(),
                        restore_height,
                    )
                    .await
                    .is_err()
                {
                    shared.open_role_wallet().await?;
                }
                shared.refresh_from_height(restore_height).await?;
                let amount = agreement.body().monero().amount_piconero();
                let verifier = MoneroOutputVerifier::new(
                    agreement_monero_identity(agreement)?,
                    &monerod,
                    &wallet_rpc,
                )?;
                let Some(transaction) = verifier.find_incoming(amount).await? else {
                    return Ok::<_, anyhow::Error>(None);
                };
                let destination =
                    MoneroAddress::from_str(&agreement.shared_address().address_string())
                        .context("the shared address")?;
                // Exact, final and unlocked, or not yet.
                Ok(verifier
                    .verify(&ExpectedMoneroOutput::new(
                        transaction,
                        destination,
                        amount,
                    )?)
                    .await
                    .ok()
                    .map(|_| XmrMoneroFundingV1 {
                        transaction: hex::encode(AsRef::<[u8]>::as_ref(&transaction)),
                        restore_height,
                    }))
            }
            .await;
            // The role wallet is what every other user of the wallet-rpc expects.
            let _ = role.open_role_wallet().await;
            found
        })
        .await
    }

    async fn sweep_monero(
        &self,
        agreement: &XmrAgreementV1,
        funding: &XmrMoneroFundingV1,
        key: ReconstructedMoneroSpendKey,
        view: MoneroPrivateViewKey,
        attempt: u32,
    ) -> Result<String> {
        let view_bytes = view.into_monero_little_endian();
        self.with_wallet(move || async move {
            let mining = self.daemon(agreement).await?;
            let role = self.role_wallet()?;
            role.open_role_wallet().await?;
            let destination = role.primary_standard_address().await?;
            // A fresh wallet file per attempt: a file holding a failed
            // transaction is never reused.
            let name = self.wallet_name(agreement, &format!("sweep-{attempt}"));
            let password = wallet_password(&view_bytes);
            let amount = agreement.body().monero().amount_piconero();
            let swept = match &mining {
                Some(mining) => role
                    .restore_shared_and_sweep(
                        mining,
                        agreement.shared_address(),
                        key,
                        view_key(&view_bytes)?,
                        name,
                        password.to_string(),
                        funding.restore_height,
                        amount,
                        destination,
                        destination,
                    )
                    .await
                    .map(|sweep| {
                        format!(
                            "tx {} received {} piconero (fee {}), confirmed at height {}",
                            hex::encode(AsRef::<[u8]>::as_ref(&sweep.transaction_id())),
                            sweep.received_amount_piconero(),
                            sweep.fee_piconero(),
                            sweep.confirmation_tip_height()
                        )
                    }),
                None => role
                    .restore_shared_and_sweep_once(
                        agreement.shared_address(),
                        key,
                        view_key(&view_bytes)?,
                        name,
                        password.to_string(),
                        funding.restore_height,
                        amount,
                        destination,
                    )
                    .await
                    .map(|sweep| {
                        format!(
                            "tx {} sent {} piconero (fee {})",
                            hex::encode(AsRef::<[u8]>::as_ref(&sweep.transaction_id())),
                            sweep.received_amount_piconero(),
                            sweep.fee_piconero()
                        )
                    }),
            };
            let _ = role.open_role_wallet().await;
            Ok(swept?)
        })
        .await
    }

    async fn reconcile_monero_sweep(
        &self,
        agreement: &XmrAgreementV1,
        funding: &XmrMoneroFundingV1,
        key: ReconstructedMoneroSpendKey,
        view: MoneroPrivateViewKey,
        attempt: u32,
    ) -> Result<XmrSweepReconciliationV1> {
        let view_bytes = view.into_monero_little_endian();
        self.with_wallet(move || async move {
            let mining = self.daemon(agreement).await?;
            let role = self.role_wallet()?;
            let reconciled = role
                .reconcile_shared_sweep(
                    agreement.shared_address(),
                    key,
                    view_key(&view_bytes)?,
                    self.wallet_name(agreement, &format!("sweep-{attempt}")),
                    wallet_password(&view_bytes).to_string(),
                    funding.restore_height,
                    agreement.body().monero().amount_piconero(),
                )
                .await;
            let reopened = role.open_role_wallet().await;
            let reconciled = reconciled?;
            reopened?;
            // On Regtest the role mines a spend in the pool; elsewhere the
            // network's miners do.
            if let (SweepReconciliation::SpendPending, Some(mining)) = (&reconciled, &mining) {
                role.mine_confirmations(mining, role.primary_standard_address().await?)
                    .await?;
            }
            Ok(reconciled.map_spent(|sweep| {
                format!(
                    "tx {} received {} piconero (fee {}), confirmed: found spent on the chain \
                     by its key image",
                    hex::encode(AsRef::<[u8]>::as_ref(&sweep.transaction_id())),
                    sweep.received_amount_piconero(),
                    sweep.fee_piconero()
                )
            }))
        })
        .await
    }
}

/// The bridge run id of one swap's sidecar.
fn swap_run_id(swap_id: [u8; 32]) -> Result<RunId> {
    Ok(RunId::new(format!(
        "xmr-sdk-{}",
        &hex::encode(swap_id)[..48]
    ))?)
}

/// A request id used once: an observation.
fn fresh_request(label: &str) -> Result<RequestId> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos());
    let count = REQUEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    Ok(RequestId::new(hex::encode(Sha256::digest(
        format!(
            "xmr-node-chains/{label}/{}/{nanos}/{count}",
            std::process::id()
        )
        .as_bytes(),
    )))?)
}

/// An owner-only directory, made if missing: the sidecar refuses a state
/// directory under a group- or other-writable ancestor (one not sticky).
fn private_dir(path: &Path) -> Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .with_context(|| format!("make {}", path.display()))?;
    fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(0o700))
        .with_context(|| format!("make {} owner-only", path.display()))
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    let _ = fs::remove_file(path);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .with_context(|| format!("write {}", path.display()))?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

fn free_loopback_port() -> Result<u16> {
    let listener = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0))
        .context("find a free loopback port")?;
    Ok(listener.local_addr()?.port())
}

fn read_log_from(path: &Path, offset: u64) -> Result<String> {
    let mut file = fs::File::open(path)?;
    let length = file.metadata()?.len();
    let start = offset.max(length.saturating_sub(MAX_SIDECAR_LOG_SCAN_BYTES));
    std::io::Seek::seek(&mut file, std::io::SeekFrom::Start(start))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use lez_bridge_protocol::{Hex32, Participant, RuntimeCompatibility};

    use super::*;

    fn runtime(participant: Participant) -> RuntimeDescriptor {
        RuntimeDescriptor::new(
            participant,
            RuntimeCompatibility::LeeV0_2_0,
            Hex32::from_bytes([1; 32]),
            Hex32::from_bytes([1; 32]),
            Hex32::from_bytes([2; 32]),
            Hex32::from_bytes([3; 32]),
            Hex32::from_bytes([4; 32]),
        )
    }

    fn lez(participant: Participant) -> XmrLezSidecarConfigV1 {
        XmrLezSidecarConfigV1 {
            program: PathBuf::from("/nonexistent/lez-v02-bridge-poc"),
            route: XmrLezRouteV1::Local,
            sequencer_url: "http://127.0.0.1:3040/".into(),
            indexer_url: "http://127.0.0.1:8779/".into(),
            authenticated_transfer_program_id: "00".repeat(32),
            signer_key_file: PathBuf::from("/nonexistent/key"),
            runtime: runtime(participant),
            request_timeout: Duration::from_secs(5),
            discovery_max_blocks: 300,
            finality_wait: Duration::from_secs(5),
        }
    }

    fn monero(directory: &Path) -> XmrMoneroRoleV1 {
        fs::write(directory.join("daemon.login"), "daemon:test\n").unwrap();
        fs::write(directory.join("wallet.login"), "wallet:test\n").unwrap();
        fs::write(directory.join("planner"), "#!/bin/sh\nexit 1\n").unwrap();
        for name in ["daemon.login", "wallet.login", "planner"] {
            fs::set_permissions(
                directory.join(name),
                std::os::unix::fs::PermissionsExt::from_mode(0o600),
            )
            .unwrap();
        }
        let config = serde_json::json!({
            "schema_version": 1,
            "profile": "accelerated-regtest",
            "monerod_endpoint": "http://127.0.0.1:18081/",
            "monerod_login_file": directory.join("daemon.login"),
            "wallet_rpc_endpoint": "http://127.0.0.1:18083/",
            "wallet_rpc_login_file": directory.join("wallet.login"),
            "wallet_name": "test",
            "funding_cutoff_seconds": 320,
            "refund_seconds": 720,
            "punish_seconds": 1000,
            "stage_a_planner": directory.join("planner"),
        });
        let path = directory.join("xmr-role.json");
        write_private(&path, &serde_json::to_vec(&config).unwrap()).unwrap();
        XmrMoneroRoleV1 {
            config: XmrRoleConfigV1::load(&path).unwrap(),
            wallet_lock_file: directory.join("wallet.lock"),
        }
    }

    fn chains(role: XmrRoleV1, participant: Participant) -> (tempfile::TempDir, XmrNodeChainsV1) {
        let directory = tempfile::TempDir::new().unwrap();
        let root = fs::canonicalize(directory.path()).unwrap();
        let chains =
            XmrNodeChainsV1::new(role, root.join("chains"), lez(participant), monero(&root))
                .unwrap();
        (directory, chains)
    }

    #[test]
    fn the_runtime_must_be_the_roles() {
        let directory = tempfile::TempDir::new().unwrap();
        let root = fs::canonicalize(directory.path()).unwrap();
        let refused = XmrNodeChainsV1::new(
            XmrRoleV1::Maker,
            root.join("chains"),
            lez(Participant::Taker),
            monero(&root),
        );
        assert!(refused.is_err());
    }

    #[test]
    fn a_preparation_is_named_the_same_for_the_same_plan_only() {
        let (_maker_dir, maker) = chains(XmrRoleV1::Maker, Participant::Maker);
        let (_taker_dir, taker) = chains(XmrRoleV1::Taker, Participant::Taker);
        let swap = [9; 32];
        let first = maker.effect_request(swap, "tag15-prepare", 0).unwrap();
        assert_eq!(
            first,
            maker.effect_request(swap, "tag15-prepare", 0).unwrap()
        );
        assert_ne!(
            first,
            maker.effect_request(swap, "tag15-prepare", 1).unwrap()
        );
        assert_ne!(
            first,
            maker.effect_request(swap, "tag15-complete", 0).unwrap()
        );
        assert_ne!(
            first,
            maker.effect_request([8; 32], "tag15-prepare", 0).unwrap()
        );
        assert_ne!(
            first,
            taker.effect_request(swap, "tag15-prepare", 0).unwrap()
        );
        assert_ne!(
            fresh_request("clock").unwrap(),
            fresh_request("clock").unwrap()
        );
        let run = swap_run_id(swap).unwrap();
        assert!(run.as_str().len() <= 64);
    }

    #[test]
    fn an_unregistered_swap_is_refused_and_a_superseded_plan_moves_on_a_bounded_number_of_times() {
        let (_directory, chains) = chains(XmrRoleV1::Taker, Participant::Taker);
        let swap = [5; 32];
        assert!(
            chains
                .record(swap)
                .unwrap_err()
                .to_string()
                .contains("not registered")
        );
        chains
            .write_record(
                swap,
                &SwapRecordV1 {
                    schema_version: SWAP_RECORD_SCHEMA_V1,
                    lez_scan_from: 40,
                    monero_restore_height: 7,
                    generations: BTreeMap::new(),
                    transactions: BTreeMap::new(),
                },
            )
            .unwrap();
        assert_eq!(chains.generation(swap, "tag13").unwrap(), 0);
        for expected in 1..MAX_PLAN_GENERATIONS {
            assert_eq!(chains.next_generation(swap, "tag13").unwrap(), expected);
            // Durable: a new read sees it.
            assert_eq!(chains.generation(swap, "tag13").unwrap(), expected);
        }
        assert!(chains.next_generation(swap, "tag13").is_err());
        assert_eq!(chains.generation(swap, "tag16").unwrap(), 0);
        let record = chains.record(swap).unwrap();
        assert_eq!(
            (record.lez_scan_from, record.monero_restore_height),
            (40, 7)
        );
    }

    #[test]
    fn a_sidecar_that_cannot_start_says_so() {
        let (_directory, chains) = chains(XmrRoleV1::Maker, Participant::Maker);
        let error = chains.sidecar([1; 32]).err().unwrap().to_string();
        assert!(error.contains("lez-v02-bridge-poc"), "{error}");
    }
}
