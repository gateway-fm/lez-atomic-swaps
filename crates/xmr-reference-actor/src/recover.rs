//! An operator's recovery of a swap's Monero without the adaptor journal
//! (`xmr-reference-actor recover-monero`).
//!
//! The shared spend key is rebuilt from what a role root keeps (its Monero
//! share and the shared view key), Stage A, Stage B and the public LEZ
//! signature that reveals the other share: the Maker's tag-15 claim
//! signature for the Taker (with the claim partial tag 14 published), the
//! Taker's tag-16 refund signature for the Maker. The LEZ data comes from
//! the command line, from the packet a Node kept, or from the LEZ chain
//! itself: the tool asks a sidecar of the role's Node for the swap's
//! finalized tags 14, 15 and 16 by the terms Stage A and Stage B fix, so an
//! operator whose Node files are gone needs only the role root. That is the SDK's
//! `XmrActivatedAgreementV1::recover_claim_spend_key` and
//! `recover_refund_spend_key`; no adaptor journal is read. With the role's
//! monerod and wallet-rpc the tool then reconciles the shared output on the
//! chain by its key image (`status`), and sweeps it to the role wallet only
//! when it is proven unspent with nothing in the pool (`sweep`). No private
//! key is ever printed.

use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context as _, Result, bail, ensure};
use clap::ValueEnum;
use lez_adaptor_role_runner::{ValidatedSession, read_final_signature_packet_bytes};
use lez_bridge_adapter::XmrLezBridgeBindingV3;
use lez_bridge_client::{BridgeClient, BridgeClientConfig, SidecarCapability};
use lez_bridge_protocol::{
    ClassifyFinalizedNativeXmrEffectV3Request, DiscoveryWindow, FinalizedNativeXmrEffectFactsV3,
    FinalizedNativeXmrScanOutcomeV3, FinalizedNativeXmrTransactionTargetV3, Hex32,
    MAX_DISCOVERY_BLOCKS, MessageContext, ObserveFinalizedClockRequest, Participant, RequestId,
    RunId, RuntimeCompatibility, RuntimeDescriptor, XmrNativeEffectV3, XmrNativeEscrowTermsV3,
};
use lez_xmr_monero_adapter::{
    LoopbackRpcEndpoint, MoneroChainIdentityAttestor, MoneroRegtestMining,
    MoneroRegtestWalletEffects, MoneroWalletRpcLock, SharedSweepReconciliation,
    SubmittedMoneroSweep,
};
use lez_xmr_swap_sdk::{
    CrossCurveScalar, MAX_XMR_ACTIVATION_WIRE_BYTES, MAX_XMR_AGREEMENT_WIRE_BYTES,
    MoneroPrivateViewKey, ReconstructedMoneroSpendKey, XmrActivatedAgreementV1, XmrAgreementV1,
};
use serde_json::json;
use sha2::{Digest as _, Sha256};
use zeroize::Zeroizing;

use crate::{
    ActorRole, VIEW_KEY_FILE, XMR_SHARE_FILE, XMR_STAGE_A_FILE, XMR_STAGE_B_FILE,
    agreement_monero_identity, agreement_monero_network, agreement_restore_height,
    open_private_directory, read_private_manifest_at, read_secret_hex_at,
};

/// How long the tool waits for the role's wallet-rpc lock.
const WALLET_LOCK_WAIT: Duration = Duration::from_mins(1);
const MAX_LOGIN_BYTES: u64 = 256;
const MAX_PACKET_BYTES: usize = 4 * 1024;
const MAX_SIDECAR_RECORD_BYTES: u64 = 16 * 1024;
const MAX_RUNTIME_BYTES: u64 = 16 * 1024;
const LEZ_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// Finalized blocks one classification request scans by default.
pub const DEFAULT_LEZ_SCAN_WINDOW_BLOCKS: u32 = 512;

/// What `recover-monero` does.
#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
pub enum RecoverMoneroMode {
    /// Rebuild the spend key and check it opens the shared address; no RPC.
    Key,
    /// Also reconcile the shared output on the chain; sends nothing.
    Status,
    /// Reconcile, and sweep to the role wallet only if the output is proven
    /// unspent with nothing in the pool.
    Sweep,
}

/// The role's monerod and wallet-rpc, for `status` and `sweep`.
#[derive(Clone, Debug)]
pub struct RecoverMoneroRpc {
    pub monerod_url: String,
    pub monerod_login_file: PathBuf,
    pub wallet_rpc_url: String,
    pub wallet_rpc_login_file: PathBuf,
    pub role_wallet: String,
    pub role_wallet_password_file: Option<PathBuf>,
    pub wallet_name: String,
    pub wallet_password_file: Option<PathBuf>,
    pub restore_height: Option<u64>,
    pub wallet_lock_file: Option<PathBuf>,
}

/// A LEZ sidecar of the role's Node, through which the tool reads the swap's
/// finalized tags 14, 15 and 16. Any sidecar the Node runs for this role
/// answers for any of its swaps: classification is by the terms Stage A and
/// Stage B fix, not by the sidecar's own swap.
#[derive(Clone, Debug)]
pub struct RecoverLezSidecar {
    /// The sidecar's literal loopback URL.
    pub url: String,
    /// Its bearer capability file.
    pub capability_file: PathBuf,
    /// Its bridge run id.
    pub run_id: String,
    /// The runtime descriptor the sidecar runs under; derived from Stage A
    /// and the role's account in the terms when not given.
    pub runtime_file: Option<PathBuf>,
    /// The first finalized height scanned.
    pub scan_from: u64,
    /// Finalized blocks one classification request scans.
    pub window_blocks: u32,
}

/// What the Node records about a swap's sidecar (`<swap>/sidecar.json`).
#[derive(serde::Deserialize)]
struct SidecarRecord {
    port: u16,
    run_id: String,
    capability_file: PathBuf,
    state_directory: PathBuf,
}

/// The LEZ section of a Node's role configuration (`btc-role.json`): what a
/// sidecar of the role needs to start.
#[derive(serde::Deserialize)]
struct NodeLezConfig {
    #[serde(default)]
    sequencer_route: Option<String>,
    authenticated_transfer_program_id: String,
    sidecar_program: PathBuf,
    sequencer_url: String,
    indexer_url: String,
    #[serde(default)]
    signer_key_file: Option<PathBuf>,
    #[serde(default)]
    wallet_signer: Option<NodeWalletSigner>,
}

#[derive(serde::Deserialize)]
struct NodeWalletSigner {
    socket: PathBuf,
    account_id: String,
}

#[derive(serde::Deserialize)]
struct NodeRoleConfig {
    lez: NodeLezConfig,
}

/// How long a sidecar the tool starts may take to report readiness (it
/// checks the sequencer and the indexer's finalized tip first).
const SIDECAR_READY_WAIT: Duration = Duration::from_mins(2);

/// A sidecar this tool started from a Node's role configuration, for one
/// run: its own state directory, capability and loopback port. Dropped, it is
/// stopped and its directory removed.
pub struct SpawnedLezSidecar {
    child: std::process::Child,
    state: PathBuf,
    sidecar: RecoverLezSidecar,
}

impl std::fmt::Debug for SpawnedLezSidecar {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SpawnedLezSidecar")
            .field("url", &self.sidecar.url)
            .field("state", &self.state)
            .finish_non_exhaustive()
    }
}

impl Drop for SpawnedLezSidecar {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_dir_all(&self.state);
    }
}

impl SpawnedLezSidecar {
    /// Starts the role's sidecar program as the Node would (its LEZ endpoints,
    /// route and signer from `node_config`, the Node's `btc-role.json`), under
    /// the runtime Stage A and the role's account give, in a new owner-only
    /// directory under `work_root`. It reads only: the tool prepares and
    /// sends nothing through it.
    ///
    /// # Errors
    ///
    /// Fails when the configuration is unreadable, no loopback port is free,
    /// or the sidecar does not report readiness in time.
    #[allow(
        clippy::too_many_lines,
        reason = "the sidecar's files, arguments and start stay in one auditable place"
    )]
    pub fn start(
        role: ActorRole,
        request: &RecoverMoneroRequest,
        node_config: &Path,
        work_root: &Path,
        scan_from: u64,
        window_blocks: u32,
    ) -> Result<Self> {
        use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
        let config: NodeRoleConfig = serde_json::from_slice(&read_bounded(
            node_config,
            MAX_SIDECAR_RECORD_BYTES * 4,
            "Node role configuration",
        )?)
        .context("the Node role configuration has no usable `lez` section")?;
        let lez = config.lez;
        let retained = RetainedSwap::open(
            role,
            &request.private_root,
            request.agreement_stage_a.as_deref(),
            request.activation_stage_b.as_deref(),
        )?;
        let binding = XmrLezBridgeBindingV3::new(&retained.agreement, &retained.activation)
            .context("derive the swap's LEZ escrow terms from Stage A and Stage B")?;
        let runtime = derived_runtime(role, &retained.agreement, &binding.terms());

        let mut random = [0_u8; 32];
        std::io::Read::read_exact(
            &mut fs::File::open("/dev/urandom").context("open the OS randomness")?,
            &mut random,
        )
        .context("read the OS randomness")?;
        let state = work_root.join(format!(
            "recover-monero-sidecar-{}",
            hex::encode(&random[..8])
        ));
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&state)
            .with_context(|| format!("create {}", state.display()))?;
        let write = |name: &str, bytes: &[u8]| -> Result<PathBuf> {
            let path = state.join(name);
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
                .with_context(|| format!("create {}", path.display()))?;
            std::io::Write::write_all(&mut file, bytes)?;
            Ok(path)
        };
        let capability = write(
            "sidecar-capability",
            format!("{}\n", hex::encode(Sha256::digest(random))).as_bytes(),
        )?;
        let runtime_file = write("runtime.json", &serde_json::to_vec_pretty(&runtime)?)?;
        let sidecar_state = state.join("state");
        fs::DirBuilder::new().mode(0o700).create(&sidecar_state)?;
        let log = state.join("sidecar.log");
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|listener| listener.local_addr())
            .context("find a free loopback port")?
            .port();
        let run_id = format!("recover-{}", hex::encode(&random[8..16]));
        let route = lez.sequencer_route.as_deref().unwrap_or("local");
        let mut command = std::process::Command::new(&lez.sidecar_program);
        if route != "local" {
            command.args(["--indexer-profile", "local"]);
        }
        command.args([
            "--listen-address",
            &format!("127.0.0.1:{port}"),
            "--node-profile",
            route,
            "--sequencer-url",
            &lez.sequencer_url,
            "--indexer-url",
            &lez.indexer_url,
            "--run-id",
            &run_id,
            "--runtime-file",
            &runtime_file.to_string_lossy(),
            "--capability-file",
            &capability.to_string_lossy(),
            "--state-directory",
            &sidecar_state.to_string_lossy(),
            "--authenticated-transfer-program-id",
            &lez.authenticated_transfer_program_id,
        ]);
        match (&lez.signer_key_file, &lez.wallet_signer) {
            (Some(key), _) => {
                command.arg("--private-key-file").arg(key);
            }
            (None, Some(wallet)) => {
                command
                    .arg("--wallet-signer-socket")
                    .arg(&wallet.socket)
                    .arg("--signer-account-id")
                    .arg(wallet.account_id.to_ascii_lowercase());
            }
            (None, None) => bail!("the Node role configuration names no LEZ signer"),
        }
        let log_file = fs::OpenOptions::new()
            .append(true)
            .create(true)
            .mode(0o600)
            .open(&log)?;
        let child = command
            .stdin(std::process::Stdio::null())
            .stdout(log_file.try_clone()?)
            .stderr(log_file)
            .spawn()
            .with_context(|| format!("start {}", lez.sidecar_program.display()));
        let child = match child {
            Ok(child) => child,
            Err(error) => {
                let _ = fs::remove_dir_all(&state);
                return Err(error);
            }
        };
        let mut spawned = Self {
            child,
            state,
            sidecar: RecoverLezSidecar {
                url: format!("http://127.0.0.1:{port}/"),
                capability_file: capability,
                run_id,
                runtime_file: Some(runtime_file),
                scan_from,
                window_blocks,
            },
        };
        spawned.wait_ready(&log)?;
        Ok(spawned)
    }

    fn wait_ready(&mut self, log: &Path) -> Result<()> {
        let deadline = std::time::Instant::now() + SIDECAR_READY_WAIT;
        loop {
            let text = fs::read_to_string(log).unwrap_or_default();
            if text.contains("\"event\":\"ready\"") {
                return Ok(());
            }
            if let Some(status) = self.child.try_wait()? {
                bail!(
                    "the LEZ sidecar stopped ({status}): {}",
                    text.lines().last().unwrap_or("")
                );
            }
            ensure!(
                std::time::Instant::now() < deadline,
                "the LEZ sidecar did not report readiness in {} s: {}",
                SIDECAR_READY_WAIT.as_secs(),
                text.lines().last().unwrap_or("")
            );
            std::thread::sleep(Duration::from_millis(200));
        }
    }

    /// The running sidecar, to read through.
    #[must_use]
    pub const fn sidecar(&self) -> &RecoverLezSidecar {
        &self.sidecar
    }
}

impl RecoverLezSidecar {
    /// The sidecar a Node recorded in `<swap>/sidecar.json`: its port, run
    /// id, capability file and `runtime.json` in its state directory. Any
    /// swap's record of the same Node and role will do.
    ///
    /// # Errors
    ///
    /// Fails when the record is unreadable or malformed.
    pub fn from_record(record: &Path, scan_from: u64, window_blocks: u32) -> Result<Self> {
        let bytes = read_bounded(record, MAX_SIDECAR_RECORD_BYTES, "sidecar record")?;
        let record: SidecarRecord =
            serde_json::from_slice(&bytes).context("the sidecar record is malformed")?;
        let runtime_file = record.state_directory.join("runtime.json");
        Ok(Self {
            url: format!("http://127.0.0.1:{}/", record.port),
            capability_file: record.capability_file,
            run_id: record.run_id,
            runtime_file: runtime_file.is_file().then_some(runtime_file),
            scan_from,
            window_blocks,
        })
    }
}

/// One `recover-monero` invocation.
#[derive(Clone, Debug)]
pub struct RecoverMoneroRequest {
    pub role: ActorRole,
    pub private_root: PathBuf,
    pub agreement_stage_a: Option<PathBuf>,
    pub activation_stage_b: Option<PathBuf>,
    pub lez_signature: Option<String>,
    pub lez_signature_packet: Option<PathBuf>,
    pub published_claim_partial: Option<String>,
    /// Where the LEZ data the command line does not give is read from.
    pub lez_sidecar: Option<RecoverLezSidecar>,
    pub mode: RecoverMoneroMode,
    pub rpc: Option<RecoverMoneroRpc>,
}

/// The password of the Taker Node's claim wallet files
/// (`xmr-<swap>-claim-<attempt>`), derived from the Taker's own share, which
/// the Maker never learns. The Taker Node and this tool derive it the same
/// way, so the tool opens the wallet files the Node made.
#[must_use]
pub fn xmr_taker_claim_wallet_password(share: &[u8; 32]) -> Zeroizing<String> {
    let digest = Sha256::new()
        .chain_update(b"lez-xmr-taker-claim-wallet-password/v1\0")
        .chain_update(share)
        .finalize();
    Zeroizing::new(hex::encode(digest))
}

/// What the retained files give: the agreement, its activation, the view key
/// and the share.
pub(crate) struct RetainedSwap {
    pub(crate) agreement: XmrAgreementV1,
    pub(crate) activation: XmrActivatedAgreementV1,
    view: Zeroizing<[u8; 32]>,
    share: Zeroizing<[u8; 32]>,
}

impl RetainedSwap {
    /// Reads the role root's share and view key and the two stages; nothing
    /// else, and never the adaptor journal.
    pub(crate) fn open(
        role: ActorRole,
        private_root: &Path,
        stage_a: Option<&Path>,
        stage_b: Option<&Path>,
    ) -> Result<Self> {
        let root = open_private_directory(private_root, "private role root")?;
        ensure!(
            read_private_manifest_at(&root)?.role() == role,
            "the private role root is not the {role:?}'s"
        );
        let view = read_secret_hex_at(&root, VIEW_KEY_FILE, "Monero view key")?;
        let share = read_secret_hex_at(&root, XMR_SHARE_FILE, "Monero share")?;
        let read = |path: Option<&Path>, name: &str, max: usize, label: &str| -> Result<Vec<u8>> {
            let path = path.map_or_else(|| private_root.join(name), Path::to_path_buf);
            let bytes =
                fs::read(&path).with_context(|| format!("read {label} {}", path.display()))?;
            ensure!(bytes.len() <= max, "{label} is oversized");
            Ok(bytes)
        };
        let agreement = XmrAgreementV1::from_wire(&read(
            stage_a,
            XMR_STAGE_A_FILE,
            MAX_XMR_AGREEMENT_WIRE_BYTES,
            "Stage A",
        )?)
        .context("Stage A is invalid")?;
        let activation = XmrActivatedAgreementV1::from_wire(
            &agreement,
            &read(
                stage_b,
                XMR_STAGE_B_FILE,
                MAX_XMR_ACTIVATION_WIRE_BYTES,
                "Stage B",
            )?,
            &MoneroPrivateViewKey::from_monero_little_endian(*view)
                .context("the Monero view key is invalid")?,
        )
        .context("Stage B is invalid or not this view key's")?;
        Ok(Self {
            agreement,
            activation,
            view,
            share,
        })
    }

    fn view_key(&self) -> Result<MoneroPrivateViewKey> {
        MoneroPrivateViewKey::from_monero_little_endian(*self.view)
            .context("the Monero view key is invalid")
    }

    /// The shared spend key: the Taker's after the Maker's claim (its tag-15
    /// `signature` and the claim `partial` tag 14 published), the Maker's
    /// after the Taker's refund (its tag-16 `signature`).
    pub(crate) fn spend_key(
        &self,
        role: ActorRole,
        signature: [u8; 64],
        partial: Option<[u8; 32]>,
    ) -> Result<ReconstructedMoneroSpendKey> {
        let share = CrossCurveScalar::from_monero_little_endian(*self.share)
            .context("the Monero share is invalid")?;
        match role {
            ActorRole::Taker => self
                .activation
                .recover_claim_spend_key(
                    &self.agreement,
                    share,
                    partial.context(
                        "the Taker's key needs --published-claim-partial (tag 14's partial)",
                    )?,
                    signature,
                )
                .context(
                    "the tag-15 signature and the published partial do not open the shared address",
                ),
            ActorRole::Maker => {
                ensure!(
                    partial.is_none(),
                    "the Maker's key needs no claim partial: only the Taker's tag-16 signature"
                );
                self.activation
                    .recover_refund_spend_key(&self.agreement, share, signature)
                    .context("the tag-16 signature does not open the shared address")
            }
        }
    }
}

fn hex_array<const N: usize>(text: &str, label: &str) -> Result<[u8; N]> {
    let mut bytes = [0_u8; N];
    hex::decode_to_slice(text.trim(), &mut bytes)
        .with_context(|| format!("{label} is not {N} bytes of hex"))?;
    Ok(bytes)
}

fn endpoint(url: &str, login_file: &Path, label: &str) -> Result<LoopbackRpcEndpoint> {
    let login = read_login(login_file, label)?;
    let (user, password) = login
        .split_once(':')
        .with_context(|| format!("the {label} login is not user:password"))?;
    LoopbackRpcEndpoint::new(url, user, password)
        .with_context(|| format!("the {label} endpoint is invalid"))
}

/// Reads an operator-named login or password file. A path with a `..`
/// component is refused; the rest is canonicalised and must name a regular
/// file, so a directory, a device or a FIFO is refused before anything is
/// read from it.
fn read_login(path: &Path, label: &str) -> Result<Zeroizing<String>> {
    ensure!(
        !path
            .components()
            .any(|component| component == std::path::Component::ParentDir),
        "the {label} file {} has a `..` component",
        path.display()
    );
    let path = fs::canonicalize(path)
        .with_context(|| format!("resolve the {label} file {}", path.display()))?;
    let metadata = fs::metadata(&path)
        .with_context(|| format!("inspect the {label} file {}", path.display()))?;
    ensure!(
        metadata.is_file(),
        "the {label} file {} is not a regular file",
        path.display()
    );
    let bytes = Zeroizing::new(
        fs::read(&path).with_context(|| format!("read the {label} file {}", path.display()))?,
    );
    ensure!(
        u64::try_from(bytes.len()).unwrap_or(u64::MAX) <= MAX_LOGIN_BYTES,
        "the {label} file is oversized"
    );
    let text = std::str::from_utf8(&bytes).with_context(|| format!("the {label} is not text"))?;
    Ok(Zeroizing::new(
        text.trim_end_matches(['\n', '\r']).to_owned(),
    ))
}

/// Runs `recover-monero` and prints its secret-free report.
///
/// # Errors
///
/// Fails when a retained file is missing or not this swap's, the signature
/// (or the partial) does not open the shared address, or an RPC fails.
pub fn recover_monero(request: &RecoverMoneroRequest) -> Result<()> {
    let report = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("start the runtime")?
        .block_on(recover_monero_report(request))?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

/// The report `recover-monero` prints.
///
/// # Errors
///
/// As [`recover_monero`].
pub async fn recover_monero_report(request: &RecoverMoneroRequest) -> Result<serde_json::Value> {
    let retained = RetainedSwap::open(
        request.role,
        &request.private_root,
        request.agreement_stage_a.as_deref(),
        request.activation_stage_b.as_deref(),
    )?;
    let mut partial = request
        .published_claim_partial
        .as_deref()
        .map(|text| hex_array::<32>(text, "--published-claim-partial"))
        .transpose()?;
    let mut lez_report = None;
    let signature = match (
        &request.lez_signature,
        &request.lez_signature_packet,
        &request.lez_sidecar,
    ) {
        (Some(text), None, _) => hex_array::<64>(text, "--lez-signature")?,
        (None, Some(packet), _) => {
            let agreement = &retained.agreement;
            let descriptor = match request.role {
                ActorRole::Taker => agreement.claim_session_descriptor(),
                ActorRole::Maker => agreement.refund_session_descriptor(),
            };
            let session = ValidatedSession::from_untweaked_context(
                descriptor.context().context("the session descriptor")?,
            )
            .context("the session")?;
            let bytes = fs::read(packet)
                .with_context(|| format!("read the signature packet {}", packet.display()))?;
            ensure!(
                bytes.len() <= MAX_PACKET_BYTES,
                "the signature packet is oversized"
            );
            read_final_signature_packet_bytes(&bytes, &session)
                .context("the signature packet is not this swap's")?
        }
        (None, None, Some(sidecar)) => {
            let found = read_from_lez(request.role, &retained, sidecar).await?;
            if partial.is_none() {
                partial = found.partial;
            }
            lez_report = Some(found.report);
            found.signature
        }
        _ => bail!(
            "give exactly one of --lez-signature and --lez-signature-packet, or neither and a LEZ sidecar to read it from"
        ),
    };
    // The Taker's partial is public once tag 14 is final: read it from LEZ
    // when the command line gives the signature but not the partial.
    if request.role == ActorRole::Taker
        && partial.is_none()
        && lez_report.is_none()
        && let Some(sidecar) = &request.lez_sidecar
    {
        let found = read_claim_partial_from_lez(&retained, sidecar).await?;
        partial = Some(found.0);
        lez_report = Some(found.1);
    }
    let key = retained.spend_key(request.role, signature, partial)?;
    let agreement = &retained.agreement;
    let mut report = json!({
        "role": format!("{:?}", request.role).to_lowercase(),
        "swap_id": hex::encode(agreement.body().swap_id()),
        "shared_address": agreement.shared_address().address_string(),
        "public_spend_key": hex::encode(key.public_key()),
        "key_opens_shared_address":
            key.public_key() == agreement.shared_address().public_spend_key(),
        "adaptor_journal_read": false,
    });
    if let Some(lez) = lez_report {
        report["lez"] = lez;
    }
    if request.mode == RecoverMoneroMode::Key {
        return Ok(report);
    }
    let rpc = request
        .rpc
        .as_ref()
        .context("status and sweep need the role's monerod and wallet-rpc")?;
    report["monero"] =
        reconcile_and_sweep(request, rpc, &retained, key, signature, partial).await?;
    Ok(report)
}

/// The password of the wallet the sweep restores: the file's when given,
/// otherwise the Taker's claim wallet password derived from its share; the
/// Maker's has no such default.
fn sweep_wallet_password(
    rpc: &RecoverMoneroRpc,
    role: ActorRole,
    retained: &RetainedSwap,
) -> Result<Zeroizing<String>> {
    match (&rpc.wallet_password_file, role) {
        (Some(path), _) => read_login(path, "wallet password"),
        (None, ActorRole::Taker) => Ok(xmr_taker_claim_wallet_password(&retained.share)),
        (None, ActorRole::Maker) => {
            bail!("the Maker's sweep wallet needs --wallet-password-file")
        }
    }
}

fn sweep_report(state: &str, sweep: &SubmittedMoneroSweep) -> serde_json::Value {
    json!({
        "state": state,
        "transaction_id": hex::encode(sweep.transaction_id().0),
        "received_piconero": sweep.received_amount_piconero(),
        "fee_piconero": sweep.fee_piconero(),
    })
}

async fn reconcile_and_sweep(
    request: &RecoverMoneroRequest,
    rpc: &RecoverMoneroRpc,
    retained: &RetainedSwap,
    key: ReconstructedMoneroSpendKey,
    signature: [u8; 64],
    partial: Option<[u8; 32]>,
) -> Result<serde_json::Value> {
    let agreement = &retained.agreement;
    let daemon = endpoint(&rpc.monerod_url, &rpc.monerod_login_file, "monerod login")?;
    let wallet = endpoint(
        &rpc.wallet_rpc_url,
        &rpc.wallet_rpc_login_file,
        "wallet-rpc login",
    )?;
    let network = agreement_monero_network(agreement);
    let attestor = MoneroChainIdentityAttestor::new(network, &daemon)?;
    attestor
        .verify_daemon_current()
        .await
        .context("the role's Monero daemon")?;
    let restore_height = match rpc.restore_height {
        Some(height) => height,
        None => agreement_restore_height(agreement, &attestor).await?,
    };
    let wallet_password = sweep_wallet_password(rpc, request.role, retained)?;
    let role_password = rpc
        .role_wallet_password_file
        .as_deref()
        .map(|path| read_login(path, "role wallet password"))
        .transpose()?
        .unwrap_or_default();
    let _lock = rpc
        .wallet_lock_file
        .as_deref()
        .map(|path| MoneroWalletRpcLock::acquire_within(path, WALLET_LOCK_WAIT))
        .transpose()
        .context("lock the role's wallet-rpc")?;
    let effects = MoneroRegtestWalletEffects::new(&daemon, &wallet)?
        .with_role_wallet(rpc.role_wallet.clone(), role_password.to_string())?;
    let destination = effects.primary_standard_address().await?;
    ensure!(
        network.admits_address(&destination),
        "the role wallet's address is not on the swap's Monero network"
    );
    let amount = agreement.body().monero().amount_piconero();
    let reconciled = effects
        .reconcile_shared_sweep(
            agreement.shared_address(),
            key,
            retained.view_key()?,
            rpc.wallet_name.clone(),
            wallet_password.to_string(),
            restore_height,
            amount,
        )
        .await;
    let outcome = match reconciled {
        Ok(SharedSweepReconciliation::Unspent) if request.mode == RecoverMoneroMode::Sweep => {
            let swept = effects
                .restore_shared_and_sweep_once(
                    agreement.shared_address(),
                    retained.spend_key(request.role, signature, partial)?,
                    retained.view_key()?,
                    rpc.wallet_name.clone(),
                    wallet_password.to_string(),
                    restore_height,
                    amount,
                    destination,
                )
                .await;
            match swept {
                Ok(sweep) => {
                    // Regtest only: nothing else mines there.
                    if let Some(mining) = MoneroRegtestMining::where_the_role_mines(
                        agreement_monero_identity(agreement)?,
                        &daemon,
                    )
                    .await?
                    {
                        effects.mine_confirmations(&mining, destination).await?;
                    }
                    Ok(sweep_report("swept", &sweep))
                }
                Err(error) => Err(anyhow::Error::new(error).context(
                    "the sweep failed; run `status` with the same --wallet-name before anything else",
                )),
            }
        }
        Ok(SharedSweepReconciliation::Unspent) => Ok(json!({ "state": "unspent" })),
        Ok(SharedSweepReconciliation::SpendPending) => Ok(json!({ "state": "spend_pending" })),
        Ok(SharedSweepReconciliation::OutputNotFound) => Ok(json!({ "state": "output_not_found" })),
        Ok(SharedSweepReconciliation::Spent(sweep)) => Ok(sweep_report("spent", &sweep)),
        Err(error) => Err(anyhow::Error::new(error).context("reconcile the shared output")),
    };
    // The role wallet is what every other user of this wallet-rpc expects.
    let _ = effects.open_role_wallet().await;
    let mut outcome = outcome?;
    outcome["wallet_name"] = rpc.wallet_name.clone().into();
    outcome["restore_height"] = restore_height.into();
    outcome["destination_address"] = destination.to_string().into();
    Ok(outcome)
}

/// Reads a bounded regular file named by the operator.
fn read_bounded(path: &Path, max: u64, label: &str) -> Result<Vec<u8>> {
    let metadata =
        fs::metadata(path).with_context(|| format!("inspect the {label} {}", path.display()))?;
    ensure!(
        metadata.is_file() && metadata.len() <= max,
        "the {label} {} is not a regular file of at most {max} bytes",
        path.display()
    );
    fs::read(path).with_context(|| format!("read the {label} {}", path.display()))
}

/// What the LEZ chain gave: the signature, the Taker's partial and a
/// secret-free account of where they were found.
struct LezFound {
    signature: [u8; 64],
    partial: Option<[u8; 32]>,
    report: serde_json::Value,
}

/// The role's sidecar, bound to this swap's terms.
struct LezReader<'a> {
    client: BridgeClient,
    runtime: RuntimeDescriptor,
    run_id: RunId,
    terms: XmrNativeEscrowTermsV3,
    sidecar: &'a RecoverLezSidecar,
    nonce: String,
    requests: std::cell::Cell<u32>,
}

/// One finalized effect as found, and the scan that found it.
struct FoundEffect {
    facts: FinalizedNativeXmrEffectFactsV3,
}

/// The outcome of scanning finalized LEZ history for one effect.
enum Scanned {
    Found(Box<FoundEffect>),
    /// Not found from the start to the finalized tip `tip`; `uncertain` when
    /// the sidecar could not classify some window.
    Absent {
        tip: u64,
        uncertain: bool,
    },
}

impl<'a> LezReader<'a> {
    fn connect(
        role: ActorRole,
        retained: &RetainedSwap,
        sidecar: &'a RecoverLezSidecar,
    ) -> Result<Self> {
        ensure!(
            (1..=MAX_DISCOVERY_BLOCKS).contains(&sidecar.window_blocks),
            "the LEZ scan window must be 1 to {MAX_DISCOVERY_BLOCKS} blocks"
        );
        let binding = XmrLezBridgeBindingV3::new(&retained.agreement, &retained.activation)
            .context("derive the swap's LEZ escrow terms from Stage A and Stage B")?;
        let terms = binding.terms();
        let runtime = match &sidecar.runtime_file {
            Some(path) => {
                serde_json::from_slice(&read_bounded(path, MAX_RUNTIME_BYTES, "runtime file")?)
                    .context("the runtime file is malformed")?
            }
            None => derived_runtime(role, &retained.agreement, &terms),
        };
        ensure!(
            runtime.sidecar_role == participant(role),
            "the sidecar runtime is not the {role:?}'s"
        );
        let run_id = RunId::new(sidecar.run_id.clone()).context("the sidecar run id")?;
        let capability = read_login(&sidecar.capability_file, "sidecar capability")?;
        let client = BridgeClient::connect(BridgeClientConfig::new(
            sidecar.url.clone(),
            SidecarCapability::new(capability.trim().to_owned())
                .context("the sidecar capability")?,
            run_id.clone(),
            runtime.clone(),
            LEZ_REQUEST_TIMEOUT,
        ))
        .context("connect the LEZ sidecar")?;
        let nonce = hex::encode(Sha256::digest(
            format!(
                "recover-monero/{}/{}/{:?}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_nanos(),
                role
            )
            .as_bytes(),
        ));
        Ok(Self {
            client,
            runtime,
            run_id,
            terms,
            sidecar,
            nonce,
            requests: std::cell::Cell::new(0),
        })
    }

    fn context(&self) -> Result<MessageContext> {
        let count = self.requests.get();
        self.requests.set(count + 1);
        let id = hex::encode(Sha256::digest(format!("{}/{count}", self.nonce).as_bytes()));
        Ok(MessageContext::new(
            self.run_id.clone(),
            RequestId::new(id).context("request id")?,
            self.runtime.sidecar_role,
        ))
    }

    async fn finalized_tip(&self) -> Result<u64> {
        Ok(self
            .client
            .observe_finalized_clock(ObserveFinalizedClockRequest::new(
                self.context()?,
                self.runtime.clone(),
            ))
            .await
            .context("observe the finalized LEZ clock")?
            .clock
            .height)
    }

    /// Scans finalized history from `from` to the finalized tip for the
    /// swap's `effect`.
    async fn scan(&self, effect: XmrNativeEffectV3, from: u64) -> Result<Scanned> {
        let tip = self.finalized_tip().await?;
        let mut cursor = from.max(1);
        let mut uncertain = false;
        while cursor <= tip {
            let blocks =
                u32::try_from((tip - cursor + 1).min(u64::from(self.sidecar.window_blocks)))?;
            let window = DiscoveryWindow::new(cursor, blocks).context("the scan window")?;
            let result = self
                .client
                .classify_finalized_native_xmr_effect_v3(
                    ClassifyFinalizedNativeXmrEffectV3Request::new(
                        self.context()?,
                        self.runtime.clone(),
                        self.terms,
                        effect,
                        FinalizedNativeXmrTransactionTargetV3::DiscoverByTerms {},
                        window,
                    ),
                )
                .await
                .with_context(|| format!("classify finalized LEZ blocks from {cursor}"))?;
            match result.outcome {
                FinalizedNativeXmrScanOutcomeV3::Found { facts, .. } => {
                    ensure!(
                        facts.instruction.effect == effect
                            && facts.instruction.swap_id == self.terms.to_input().swap_id,
                        "the sidecar found another effect or swap"
                    );
                    return Ok(Scanned::Found(Box::new(FoundEffect { facts: *facts })));
                }
                FinalizedNativeXmrScanOutcomeV3::Absent { scanned_window, .. } => {
                    cursor = window_end(scanned_window);
                }
                FinalizedNativeXmrScanOutcomeV3::Uncertain { scanned_window, .. } => {
                    uncertain = true;
                    cursor = window_end(scanned_window);
                }
                FinalizedNativeXmrScanOutcomeV3::Unavailable { reason } => {
                    bail!("finalized LEZ history is unavailable: {reason:?}")
                }
            }
        }
        Ok(Scanned::Absent { tip, uncertain })
    }

    /// The effect, or an error that says how far the chain was searched.
    async fn require(
        &self,
        effect: XmrNativeEffectV3,
        tag: &str,
        from: u64,
    ) -> Result<FoundEffect> {
        match self.scan(effect, from).await? {
            Scanned::Found(found) => Ok(*found),
            Scanned::Absent { tip, uncertain } => bail!(
                "no finalized {tag} of this swap on LEZ from block {from} to the finalized tip {tip}{}",
                if uncertain {
                    " (the sidecar could not classify some blocks: run again)"
                } else {
                    ""
                }
            ),
        }
    }

    fn base_report(&self) -> serde_json::Value {
        json!({
            "sidecar": self.sidecar.url,
            "run_id": self.run_id.as_str(),
            "scanned_from": self.sidecar.scan_from.max(1),
            "effects": [],
        })
    }
}

fn window_end(window: DiscoveryWindow) -> u64 {
    window
        .start_height()
        .saturating_add(u64::from(window.max_blocks()))
}

fn effect_report(tag: &str, facts: &FinalizedNativeXmrEffectFactsV3) -> serde_json::Value {
    json!({
        "tag": tag,
        "transaction_id": hex::encode(facts.transaction.transaction_id.as_bytes()),
        "block": facts.containing_block.block_id,
    })
}

const fn participant(role: ActorRole) -> Participant {
    match role {
        ActorRole::Maker => Participant::Maker,
        ActorRole::Taker => Participant::Taker,
    }
}

/// The runtime a sidecar of the role's Node runs under: the LEZ channel
/// (also its chain id) and genesis Stage A names, the escrow program, and the
/// role's own account in the terms (the Taker deposits, the Maker claims).
fn derived_runtime(
    role: ActorRole,
    agreement: &XmrAgreementV1,
    terms: &XmrNativeEscrowTermsV3,
) -> RuntimeDescriptor {
    let lez = agreement.body().lez();
    let input = terms.to_input();
    RuntimeDescriptor::new(
        participant(role),
        RuntimeCompatibility::LeeV0_2_0,
        Hex32::from_bytes(lez.channel_id()),
        Hex32::from_bytes(lez.channel_id()),
        Hex32::from_bytes(lez.genesis_hash()),
        input.escrow_program_id,
        match role {
            ActorRole::Maker => input.claimant_account_id,
            ActorRole::Taker => input.depositor_account_id,
        },
    )
}

/// The signature that reveals the other share, read from LEZ: for the Taker
/// the Maker's finalized claim (tag 15) and the partial its finalized claim
/// authorization (tag 14) published; for the Maker the Taker's finalized
/// refund (tag 16).
async fn read_from_lez(
    role: ActorRole,
    retained: &RetainedSwap,
    sidecar: &RecoverLezSidecar,
) -> Result<LezFound> {
    let reader = LezReader::connect(role, retained, sidecar)?;
    let mut report = reader.base_report();
    match role {
        ActorRole::Taker => {
            let authorized = reader
                .require(
                    XmrNativeEffectV3::AuthorizeClaim,
                    "claim authorization (tag 14)",
                    sidecar.scan_from,
                )
                .await?;
            let partial = *authorized
                .facts
                .instruction
                .published_claim_partial
                .context("the finalized tag-14 facts omit the published claim partial")?
                .as_bytes();
            let claim = reader
                .require(
                    XmrNativeEffectV3::Claim,
                    "Maker claim (tag 15)",
                    authorized.facts.containing_block.block_id,
                )
                .await?;
            let signature = *claim
                .facts
                .aggregate_signature
                .context("the finalized tag-15 facts omit the aggregate signature")?
                .as_bytes();
            report["effects"] = json!([
                effect_report("tag14", &authorized.facts),
                effect_report("tag15", &claim.facts),
            ]);
            Ok(LezFound {
                signature,
                partial: Some(partial),
                report,
            })
        }
        ActorRole::Maker => {
            let refund = reader
                .require(
                    XmrNativeEffectV3::Refund,
                    "Taker refund (tag 16)",
                    sidecar.scan_from,
                )
                .await?;
            let signature = *refund
                .facts
                .aggregate_signature
                .context("the finalized tag-16 facts omit the aggregate signature")?
                .as_bytes();
            report["effects"] = json!([effect_report("tag16", &refund.facts)]);
            Ok(LezFound {
                signature,
                partial: None,
                report,
            })
        }
    }
}

/// The Taker's published claim partial alone, from its finalized tag 14.
async fn read_claim_partial_from_lez(
    retained: &RetainedSwap,
    sidecar: &RecoverLezSidecar,
) -> Result<([u8; 32], serde_json::Value)> {
    let reader = LezReader::connect(ActorRole::Taker, retained, sidecar)?;
    let authorized = reader
        .require(
            XmrNativeEffectV3::AuthorizeClaim,
            "claim authorization (tag 14)",
            sidecar.scan_from,
        )
        .await?;
    let partial = *authorized
        .facts
        .instruction
        .published_claim_partial
        .context("the finalized tag-14 facts omit the published claim partial")?
        .as_bytes();
    let mut report = reader.base_report();
    report["effects"] = json!([effect_report("tag14", &authorized.facts)]);
    Ok((partial, report))
}

#[cfg(test)]
mod tests {
    use lez_adaptor_role_runner::{
        Role, ValidatedSession, accept_published_peer_partial_and_adapt,
        read_final_signature_packet,
    };

    use super::*;
    use crate::{
        XMR_ADAPTOR_JOURNAL_FILE, XmrMakerCeremony, XmrTakerCeremony,
        reserve::{accept_xmr_maker_stage_a, tests::reserve},
    };

    #[test]
    fn a_login_path_that_is_not_a_regular_file_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let refused = read_login(dir.path(), "monerod login").unwrap_err();
        assert!(
            refused.to_string().contains("is not a regular file"),
            "{refused:#}"
        );
        let missing = read_login(&dir.path().join("absent"), "monerod login").unwrap_err();
        assert!(
            missing
                .to_string()
                .contains("resolve the monerod login file"),
            "{missing:#}"
        );

        let login = dir.path().join("login");
        fs::write(&login, "user:password\n").unwrap();
        assert_eq!(
            read_login(&login, "monerod login").unwrap().as_str(),
            "user:password"
        );
        fs::create_dir(dir.path().join("sub")).unwrap();
        let through_parent = dir.path().join("sub").join("..").join("login");
        let traversal = read_login(&through_parent, "monerod login").unwrap_err();
        assert!(
            traversal.to_string().contains("has a `..` component"),
            "{traversal:#}"
        );
    }

    fn share_of(root: &Path) -> Zeroizing<[u8; 32]> {
        let root = open_private_directory(root, "role root").unwrap();
        read_secret_hex_at(&root, XMR_SHARE_FILE, "share").unwrap()
    }

    /// Both roles of one activated swap, with the Maker's tag-15 claim
    /// signature (completed from the Taker's published partial) and the
    /// Taker's tag-16 refund signature; then both adaptor journals are
    /// deleted.
    #[allow(clippy::type_complexity)]
    fn activated_swap_without_journals()
    -> (crate::reserve::tests::Round, [u8; 32], [u8; 64], [u8; 64]) {
        let round = reserve();
        let stage_a = round
            .check(&round.maker, &crate::reserve::tests::taker_check())
            .unwrap();
        accept_xmr_maker_stage_a(&round.maker_root, &stage_a).unwrap();
        let mut taker = XmrTakerCeremony::open(&round.taker_root).unwrap();
        let mut maker = XmrMakerCeremony::open(&round.maker_root).unwrap();
        let taker_commitments = taker.commitments().unwrap();
        let maker_commitments = maker.reserve_round(&taker_commitments).unwrap();
        taker.accept_maker_commitments(&maker_commitments).unwrap();
        let taker_nonces = taker.nonces().unwrap();
        let (maker_nonces, maker_partials) = maker.nonce_round(&taker_nonces).unwrap();
        let taker_refund_partial = taker.sign(&maker_nonces).unwrap();
        let stage_b = taker.finish(&maker_partials).unwrap();
        let (presignature, maker_signature) = maker
            .partial_round(
                &taker_refund_partial,
                &stage_b.unsigned_stage_b_wire,
                stage_b.taker_stage_b_signature,
            )
            .unwrap();
        let activated_wire = taker.activate(presignature, maker_signature).unwrap();
        let activated = maker.accept_activation(&activated_wire).unwrap();
        let partial = *taker.claim_partial().unwrap();
        let agreement =
            XmrAgreementV1::from_wire(&fs::read(round.taker_root.join(XMR_STAGE_A_FILE)).unwrap())
                .unwrap();

        // Tag 15: the Maker completes the claim from the published partial.
        let claim = ValidatedSession::from_untweaked_context(
            agreement.claim_session_descriptor().context().unwrap(),
        )
        .unwrap();
        let packet = round.maker_root.join("claim-final-signature.json");
        accept_published_peer_partial_and_adapt(
            &round.maker_root.join(XMR_ADAPTOR_JOURNAL_FILE),
            &claim,
            Role::Maker,
            partial,
            CrossCurveScalar::from_monero_little_endian(*share_of(&round.maker_root))
                .unwrap()
                .adaptor_scalar_big_endian(),
            &packet,
        )
        .unwrap();
        let claim_signature = read_final_signature_packet(&packet, &claim).unwrap();
        // Tag 16: the Taker completes Stage B's refund pre-signature.
        let refund_signature = lez_adaptor_signature::adapt_presignature(
            &agreement.refund_session_descriptor().context().unwrap(),
            activated.body().refund_presignature(),
            CrossCurveScalar::from_monero_little_endian(*share_of(&round.taker_root))
                .unwrap()
                .adaptor_scalar_big_endian(),
        )
        .unwrap();
        drop((taker, maker));
        for root in [&round.taker_root, &round.maker_root] {
            fs::remove_file(root.join(XMR_ADAPTOR_JOURNAL_FILE)).unwrap();
        }
        (round, partial, claim_signature, refund_signature)
    }

    fn request(
        role: ActorRole,
        root: &Path,
        signature: [u8; 64],
        partial: Option<[u8; 32]>,
    ) -> RecoverMoneroRequest {
        RecoverMoneroRequest {
            role,
            private_root: root.to_path_buf(),
            agreement_stage_a: None,
            activation_stage_b: None,
            lez_signature: Some(hex::encode(signature)),
            lez_signature_packet: None,
            published_claim_partial: partial.map(hex::encode),
            lez_sidecar: None,
            mode: RecoverMoneroMode::Key,
            rpc: None,
        }
    }

    /// With the adaptor journals gone, each role rebuilds the shared spend
    /// key from its role root (share, view key, Stage A, Stage B) and the
    /// public LEZ data alone; a wrong partial, the other session's signature
    /// or a missing partial opens nothing, and no journal is made again.
    #[tokio::test]
    async fn each_role_rebuilds_the_spend_key_from_its_retained_files_alone() {
        let (round, partial, claim_signature, refund_signature) = activated_swap_without_journals();
        for (role, root, signature, partial) in [
            (
                ActorRole::Taker,
                &round.taker_root,
                claim_signature,
                Some(partial),
            ),
            (ActorRole::Maker, &round.maker_root, refund_signature, None),
        ] {
            let report = recover_monero_report(&request(role, root, signature, partial))
                .await
                .unwrap();
            assert_eq!(report["key_opens_shared_address"], true, "{role:?}");
            assert_eq!(report["adaptor_journal_read"], false);
            let agreement =
                XmrAgreementV1::from_wire(&fs::read(root.join(XMR_STAGE_A_FILE)).unwrap()).unwrap();
            assert_eq!(
                report["public_spend_key"],
                hex::encode(agreement.shared_address().public_spend_key())
            );
            assert!(!report.to_string().contains(&hex::encode(*share_of(root))));
            assert!(!root.join(XMR_ADAPTOR_JOURNAL_FILE).exists());
        }
        let mut other = partial;
        other[0] ^= 1;
        for refused in [
            request(
                ActorRole::Taker,
                &round.taker_root,
                claim_signature,
                Some(other),
            ),
            request(ActorRole::Taker, &round.taker_root, claim_signature, None),
            request(
                ActorRole::Taker,
                &round.taker_root,
                refund_signature,
                Some(partial),
            ),
            request(ActorRole::Maker, &round.maker_root, claim_signature, None),
            // A role root is only its own role's.
            request(ActorRole::Maker, &round.taker_root, refund_signature, None),
        ] {
            assert!(recover_monero_report(&refused).await.is_err());
        }
        // The signature as the Node keeps it, a final-signature packet of
        // the right session only.
        let packet = round.maker_root.join("claim-final-signature.json");
        let mut from_packet = request(
            ActorRole::Taker,
            &round.taker_root,
            claim_signature,
            Some(partial),
        );
        from_packet.lez_signature = None;
        from_packet.lez_signature_packet = Some(packet.clone());
        assert_eq!(
            recover_monero_report(&from_packet).await.unwrap()["key_opens_shared_address"],
            true
        );
        let mut crossed = request(ActorRole::Maker, &round.maker_root, refund_signature, None);
        crossed.lez_signature = None;
        crossed.lez_signature_packet = Some(packet);
        assert!(recover_monero_report(&crossed).await.is_err());
        // status and sweep need the role's RPC.
        let mut status = request(ActorRole::Maker, &round.maker_root, refund_signature, None);
        status.mode = RecoverMoneroMode::Status;
        assert!(recover_monero_report(&status).await.is_err());
    }

    /// A finalized result of the swap's `effect` in block `height`, as the
    /// role's sidecar classifies it: canonical facts the protocol and the
    /// bridge client accept.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn finalized_effect(
        terms: &XmrNativeEscrowTermsV3,
        observer: Participant,
        run_id: &str,
        effect: XmrNativeEffectV3,
        height: u64,
        window: DiscoveryWindow,
        tip: u64,
        signature: Option<[u8; 64]>,
        partial: Option<[u8; 32]>,
    ) -> lez_bridge_protocol::ClassifyFinalizedNativeXmrEffectV3Result {
        use lez_bridge_protocol::{
            AccountIds, AggregateBip340Signature, ChainClock, ChainPosition,
            ClassifyFinalizedNativeXmrEffectV3Result, ExactTransactionBytes,
            FinalizedBlockIdentity, NativeCustodyFacts, ObservedTransactionFacts, TransactionId,
            XmrNativeEscrowMetadataFactsV3, XmrNativeEscrowStateV3, XmrNativeInstructionFactsV3,
        };
        let input = terms.to_input();
        let (accounts, signer, state, message, balance) = match effect {
            XmrNativeEffectV3::AuthorizeClaim => (
                vec![input.metadata_account_id, input.depositor_account_id],
                input.depositor_account_id,
                XmrNativeEscrowStateV3::ClaimAuthorized,
                Hex32::from_bytes([0x14; 32]),
                input.amount,
            ),
            XmrNativeEffectV3::Claim => (
                vec![
                    input.metadata_account_id,
                    input.custody_account_id,
                    input.claimant_account_id,
                    input.claim_authority_account_id,
                ],
                input.claim_authority_account_id,
                XmrNativeEscrowStateV3::Claimed,
                input.claim_message_hash,
                0,
            ),
            XmrNativeEffectV3::Refund => (
                vec![
                    input.metadata_account_id,
                    input.custody_account_id,
                    input.depositor_account_id,
                    input.refund_authority_account_id,
                ],
                input.refund_authority_account_id,
                XmrNativeEscrowStateV3::Refunded,
                input.refund_message_hash,
                0,
            ),
            _ => unreachable!("recovery reads tags 14, 15 and 16 only"),
        };
        let block_hash = Hex32::from_bytes([u8::try_from(height % 251).unwrap() + 1; 32]);
        let timestamp = input.punish_at_ms + height;
        let facts = FinalizedNativeXmrEffectFactsV3::new(
            ObservedTransactionFacts::new(
                TransactionId::from_bytes([u8::try_from(height % 251).unwrap() + 2; 32]),
                ExactTransactionBytes::new(vec![0x5a; 16]).unwrap(),
                ChainPosition::new(block_hash, height, 0),
                AccountIds::new(vec![signer]).unwrap(),
                true,
            ),
            XmrNativeInstructionFactsV3::new(
                effect,
                input.escrow_program_id,
                AccountIds::new(accounts).unwrap(),
                input.swap_id,
                message,
                partial.map(Hex32::from_bytes),
            )
            .unwrap(),
            signature.map(AggregateBip340Signature::from_bytes),
            FinalizedBlockIdentity::new(height, block_hash, timestamp),
            XmrNativeEscrowMetadataFactsV3::from_terms(*terms, state),
            NativeCustodyFacts::new(
                input.custody_account_id,
                input.authenticated_transfer_program_id,
                balance,
            ),
        );
        ClassifyFinalizedNativeXmrEffectV3Result::new(
            MessageContext::new(
                RunId::new(run_id.to_owned()).unwrap(),
                RequestId::new("finalized-effect-fixture").unwrap(),
                observer,
            ),
            *terms,
            effect,
            FinalizedNativeXmrTransactionTargetV3::DiscoverByTerms {},
            FinalizedNativeXmrScanOutcomeV3::found(
                ChainClock::new(Hex32::from_bytes([0x7c; 32]), tip, input.punish_at_ms + tip),
                window,
                facts,
            ),
        )
        .unwrap()
    }

    /// One effect a fake LEZ chain finalized: its tag, block and witness.
    #[derive(Clone, Copy)]
    struct ChainEffect {
        effect: XmrNativeEffectV3,
        height: u64,
        signature: Option<[u8; 64]>,
        partial: Option<[u8; 32]>,
    }

    /// A fake sidecar of one role over a finalized LEZ chain of `tip` blocks
    /// holding `effects` of the swap with `terms`: it answers the finalized
    /// clock and classifies windows, as the role's Node sidecar does. It
    /// counts the classification requests it served.
    async fn fake_sidecar(
        terms: &XmrNativeEscrowTermsV3,
        tip: u64,
        effects: Vec<ChainEffect>,
    ) -> (
        String,
        std::sync::Arc<std::sync::atomic::AtomicUsize>,
        jsonrpsee::server::ServerHandle,
    ) {
        use lez_bridge_protocol::{
            ChainClock, ClassifyFinalizedNativeXmrEffectV3Result,
            METHOD_CLASSIFY_FINALIZED_NATIVE_XMR_EFFECT_V3, METHOD_OBSERVE_FINALIZED_CLOCK,
            ObserveFinalizedClockResult,
        };
        let terms = *terms;
        let classified = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = std::sync::Arc::clone(&classified);
        let clock = move || {
            ChainClock::new(
                Hex32::from_bytes([0x7c; 32]),
                tip,
                terms.to_input().punish_at_ms + tip,
            )
        };
        let mut module = jsonrpsee::RpcModule::new(());
        module
            .register_method(METHOD_OBSERVE_FINALIZED_CLOCK, move |params, (), _| {
                let request: ObserveFinalizedClockRequest = params.one()?;
                Ok::<_, jsonrpsee::types::ErrorObjectOwned>(ObserveFinalizedClockResult::new(
                    request.context,
                    request.runtime,
                    clock(),
                ))
            })
            .unwrap();
        module
            .register_method(
                METHOD_CLASSIFY_FINALIZED_NATIVE_XMR_EFFECT_V3,
                move |params, (), _| {
                    let request: ClassifyFinalizedNativeXmrEffectV3Request = params.one()?;
                    counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    assert_eq!(request.terms, terms, "classification by the swap's terms");
                    let start = request.window.start_height();
                    let end = start + u64::from(request.window.max_blocks()) - 1;
                    let found = effects.iter().find(|effect| {
                        effect.effect == request.effect && (start..=end).contains(&effect.height)
                    });
                    let result = match found {
                        Some(effect) => {
                            let mut result = finalized_effect(
                                &terms,
                                request.runtime.sidecar_role,
                                request.context.run_id.as_str(),
                                effect.effect,
                                effect.height,
                                request.window,
                                tip,
                                effect.signature,
                                effect.partial,
                            );
                            result.context = request.context;
                            result
                        }
                        None => ClassifyFinalizedNativeXmrEffectV3Result::new(
                            request.context,
                            request.terms,
                            request.effect,
                            request.target,
                            FinalizedNativeXmrScanOutcomeV3::Absent {
                                finalized_clock: clock(),
                                scanned_window: request.window,
                            },
                        )
                        .unwrap(),
                    };
                    Ok::<_, jsonrpsee::types::ErrorObjectOwned>(result)
                },
            )
            .unwrap();
        let server = jsonrpsee::server::ServerBuilder::default()
            .build("127.0.0.1:0")
            .await
            .unwrap();
        let url = format!("http://{}/", server.local_addr().unwrap());
        (url, classified, server.start(module))
    }

    fn sidecar_at(url: &str, root: &Path, scan_from: u64) -> RecoverLezSidecar {
        let capability = root.join("sidecar-capability");
        if !capability.exists() {
            fs::write(&capability, format!("{}\n", "ab".repeat(32))).unwrap();
        }
        RecoverLezSidecar {
            url: url.to_owned(),
            capability_file: capability,
            run_id: "swap-recover-test".to_owned(),
            runtime_file: None,
            scan_from,
            window_blocks: 64,
        }
    }

    fn swap_terms(root: &Path) -> XmrNativeEscrowTermsV3 {
        let agreement =
            XmrAgreementV1::from_wire(&fs::read(root.join(XMR_STAGE_A_FILE)).unwrap()).unwrap();
        let view = MoneroPrivateViewKey::from_monero_little_endian(
            *read_secret_hex_at(
                &open_private_directory(root, "role root").unwrap(),
                crate::VIEW_KEY_FILE,
                "view",
            )
            .unwrap(),
        )
        .unwrap();
        let activation = XmrActivatedAgreementV1::from_wire(
            &agreement,
            &fs::read(root.join(XMR_STAGE_B_FILE)).unwrap(),
            &view,
        )
        .unwrap();
        XmrLezBridgeBindingV3::new(&agreement, &activation)
            .unwrap()
            .terms()
    }

    /// With the adaptor journals and every Node file but the role root gone,
    /// each role reads the LEZ signature (and the Taker its claim partial)
    /// from the swap's finalized tags on LEZ through a sidecar of its Node,
    /// across several scan windows, and rebuilds the key that opens the
    /// shared address. A chain with no such tag says how far it searched.
    #[tokio::test]
    #[allow(clippy::too_many_lines)]
    async fn each_role_reads_what_reveals_the_key_from_the_lez_chain() {
        let (round, partial, claim_signature, refund_signature) = activated_swap_without_journals();
        let terms = swap_terms(&round.taker_root);
        assert_eq!(terms, swap_terms(&round.maker_root));
        let claimed = vec![
            ChainEffect {
                effect: XmrNativeEffectV3::AuthorizeClaim,
                height: 120,
                signature: None,
                partial: Some(partial),
            },
            ChainEffect {
                effect: XmrNativeEffectV3::Claim,
                height: 131,
                signature: Some(claim_signature),
                partial: None,
            },
        ];
        let refunded = vec![ChainEffect {
            effect: XmrNativeEffectV3::Refund,
            height: 177,
            signature: Some(refund_signature),
            partial: None,
        }];
        let (claimed_url, claimed_served, _claimed) = fake_sidecar(&terms, 200, claimed).await;
        let (refunded_url, _, _refunded) = fake_sidecar(&terms, 200, refunded).await;

        // The Taker after the Maker's claim: tag 14 and tag 15 from LEZ.
        let mut taker = request(ActorRole::Taker, &round.taker_root, claim_signature, None);
        taker.lez_signature = None;
        taker.lez_sidecar = Some(sidecar_at(&claimed_url, &round.taker_root, 1));
        let report = recover_monero_report(&taker).await.unwrap();
        assert_eq!(report["key_opens_shared_address"], true, "{report:#}");
        assert_eq!(report["adaptor_journal_read"], false);
        assert_eq!(report["lez"]["effects"][0]["tag"], "tag14");
        assert_eq!(report["lez"]["effects"][0]["block"], 120);
        assert_eq!(report["lez"]["effects"][1]["tag"], "tag15");
        assert_eq!(report["lez"]["effects"][1]["block"], 131);
        // Tag 14 in the second 64-block window, tag 15 scanned from tag 14's block.
        assert_eq!(claimed_served.load(std::sync::atomic::Ordering::SeqCst), 3);
        assert!(
            !report
                .to_string()
                .contains(&hex::encode(*share_of(&round.taker_root)))
        );

        // The Taker with the signature it kept but not the partial.
        let mut kept = request(ActorRole::Taker, &round.taker_root, claim_signature, None);
        kept.lez_sidecar = Some(sidecar_at(&claimed_url, &round.taker_root, 100));
        let report = recover_monero_report(&kept).await.unwrap();
        assert_eq!(report["key_opens_shared_address"], true);
        assert_eq!(report["lez"]["effects"][0]["tag"], "tag14");

        // The Maker after the Taker's refund: tag 16 from LEZ.
        let mut maker = request(ActorRole::Maker, &round.maker_root, refund_signature, None);
        maker.lez_signature = None;
        maker.lez_sidecar = Some(sidecar_at(&refunded_url, &round.maker_root, 1));
        let report = recover_monero_report(&maker).await.unwrap();
        assert_eq!(report["key_opens_shared_address"], true, "{report:#}");
        assert_eq!(report["lez"]["effects"][0]["tag"], "tag16");
        assert_eq!(report["lez"]["effects"][0]["block"], 177);

        // No refund on a claimed chain, no claim on a refunded one.
        maker.lez_sidecar = Some(sidecar_at(&claimed_url, &round.maker_root, 1));
        let error = recover_monero_report(&maker).await.unwrap_err();
        assert!(
            format!("{error:#}")
                .contains("no finalized Taker refund (tag 16) of this swap on LEZ from block 1 to the finalized tip 200"),
            "{error:#}"
        );
        taker.lez_sidecar = Some(sidecar_at(&refunded_url, &round.taker_root, 1));
        assert!(
            format!("{:#}", recover_monero_report(&taker).await.unwrap_err())
                .contains("no finalized claim authorization (tag 14)")
        );
        // Another role's root is refused before any LEZ read.
        let mut crossed = maker.clone();
        crossed.private_root.clone_from(&round.taker_root);
        crossed.lez_sidecar = Some(sidecar_at(&refunded_url, &round.taker_root, 1));
        assert!(recover_monero_report(&crossed).await.is_err());
    }

    /// The sidecar a Node recorded for any of its swaps: port, run id,
    /// capability file and the runtime file in its state directory.
    #[test]
    fn a_nodes_sidecar_record_names_the_sidecar() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("sidecar-state");
        fs::create_dir(&state).unwrap();
        let record = dir.path().join("sidecar.json");
        fs::write(
            &record,
            serde_json::to_vec(&json!({
                "schema_version": 1,
                "port": 47_311,
                "run_id": "swap-abc",
                "capability_file": dir.path().join("sidecar-capability"),
                "state_directory": state,
                "log_file": dir.path().join("sidecar.log"),
            }))
            .unwrap(),
        )
        .unwrap();
        let sidecar = RecoverLezSidecar::from_record(&record, 5, 32).unwrap();
        assert_eq!(sidecar.url, "http://127.0.0.1:47311/");
        assert_eq!(sidecar.run_id, "swap-abc");
        assert_eq!(
            sidecar.capability_file,
            dir.path().join("sidecar-capability")
        );
        assert_eq!(sidecar.runtime_file, None);
        fs::write(state.join("runtime.json"), b"{}").unwrap();
        let sidecar = RecoverLezSidecar::from_record(&record, 5, 32).unwrap();
        assert_eq!(sidecar.runtime_file, Some(state.join("runtime.json")));
        assert_eq!((sidecar.scan_from, sidecar.window_blocks), (5, 32));
    }

    /// A Maker whose adaptor journal is gone still ingests the Taker's
    /// finalized refund and completes its own claim from tag 14: both
    /// presignatures come from Stage B. A signature that does not complete
    /// Stage B's presignature is refused.
    #[test]
    #[allow(clippy::too_many_lines)]
    fn a_maker_without_its_journal_ingests_the_refund_and_completes_its_claim() {
        let (round, partial, claim_signature, refund_signature) = activated_swap_without_journals();
        let root = &round.maker_root;
        let terms = swap_terms(root);
        let window = DiscoveryWindow::new(100, 64).unwrap();
        let write = |name: &str, effect, signature, partial| {
            let path = round.directory.path().join(name);
            let result = finalized_effect(
                &terms,
                Participant::Maker,
                "swap-maker-run",
                effect,
                120,
                window,
                200,
                signature,
                partial,
            );
            fs::write(
                &path,
                crate::canonical_json_bytes(&result, "finalized fixture").unwrap(),
            )
            .unwrap();
            path
        };
        let tag16 = write(
            "tag16-finalized.json",
            XmrNativeEffectV3::Refund,
            Some(refund_signature),
            None,
        );
        let tag14 = write(
            "tag14-finalized.json",
            XmrNativeEffectV3::AuthorizeClaim,
            None,
            Some(partial),
        );
        let packets = (
            root.join(crate::XMR_MAKER_PACKET_FILE),
            root.join(crate::XMR_TAKER_PACKET_FILE),
        );
        let (stage_a, stage_b) = (root.join(XMR_STAGE_A_FILE), root.join(XMR_STAGE_B_FILE));
        let agreement = XmrAgreementV1::from_wire(&fs::read(&stage_a).unwrap()).unwrap();
        let evidence = round.directory.path().join("evidence");
        {
            use std::os::unix::fs::DirBuilderExt as _;
            fs::DirBuilder::new().mode(0o700).create(&evidence).unwrap();
        }

        let refund_packet = evidence.join("maker-refund-observed-signature.json");
        crate::ingest_finalized_refund_signature(
            root,
            &packets.0,
            &packets.1,
            &stage_a,
            &stage_b,
            "swap-maker-run",
            &tag16,
            &refund_packet,
        )
        .unwrap();
        let refund_session = ValidatedSession::from_untweaked_context(
            agreement.refund_session_descriptor().context().unwrap(),
        )
        .unwrap();
        assert_eq!(
            read_final_signature_packet(&refund_packet, &refund_session).unwrap(),
            refund_signature
        );

        let claim_packet = evidence.join("maker-claim-completed-signature.json");
        crate::complete_claim_from_finalized_authorization(
            root,
            &packets.0,
            &packets.1,
            &stage_a,
            &stage_b,
            "swap-maker-run",
            &tag14,
            &claim_packet,
        )
        .unwrap();
        let claim_session = ValidatedSession::from_untweaked_context(
            agreement.claim_session_descriptor().context().unwrap(),
        )
        .unwrap();
        assert_eq!(
            read_final_signature_packet(&claim_packet, &claim_session).unwrap(),
            claim_signature,
            "the claim completed from Stage B is the one the journal gave"
        );
        assert!(!root.join(XMR_ADAPTOR_JOURNAL_FILE).exists());

        // A refund witness that is not Stage B's completed presignature.
        let mut forged = refund_signature;
        forged[63] ^= 1;
        let forged = write(
            "tag16-forged.json",
            XmrNativeEffectV3::Refund,
            Some(forged),
            None,
        );
        assert!(
            crate::ingest_finalized_refund_signature(
                root,
                &packets.0,
                &packets.1,
                &stage_a,
                &stage_b,
                "swap-maker-run",
                &forged,
                &evidence.join("forged-packet.json"),
            )
            .is_err()
        );
    }

    /// The tool starts a sidecar of the role from the Node's role
    /// configuration: the Node's program, endpoints, route and signer, the
    /// runtime Stage A gives, a new capability and owner-only directory;
    /// dropped, the sidecar is stopped and its directory removed. A sidecar
    /// that stops before it is ready is reported with its last log line.
    #[test]
    fn the_tool_starts_and_stops_a_read_sidecar_from_the_node_config() {
        use std::os::unix::fs::PermissionsExt as _;
        let (round, _, _, _) = activated_swap_without_journals();
        let work = round.directory.path().join("work");
        fs::create_dir(&work).unwrap();
        let argv = round.directory.path().join("sidecar-argv");
        let program = round.directory.path().join("fake-sidecar");
        fs::write(
            &program,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\nprintf '{{\"event\":\"ready\"}}\\n'\nexec sleep 60\n",
                argv.display()
            ),
        )
        .unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
        let config = round.directory.path().join("btc-role.json");
        let node_config = |program: &Path| {
            fs::write(
                &config,
                serde_json::to_vec(&json!({
                    "schema_version": 1,
                    "swaps_root": "/var/lib/lez/maker/btc/swaps",
                    "lez": {
                        "sequencer_route": "local",
                        "channel_id": "11".repeat(32),
                        "authenticated_transfer_program_id": "22".repeat(32),
                        "sidecar_program": program,
                        "sequencer_url": "http://127.0.0.1:3040/",
                        "indexer_url": "http://127.0.0.1:8779/",
                        "signer_key_file": "/var/lib/lez/maker/btc/lez-signer.key",
                    },
                }))
                .unwrap(),
            )
            .unwrap();
        };
        node_config(&program);
        let request = request(ActorRole::Maker, &round.maker_root, [0; 64], None);
        let started =
            SpawnedLezSidecar::start(ActorRole::Maker, &request, &config, &work, 7, 128).unwrap();
        let sidecar = started.sidecar().clone();
        assert!(sidecar.url.starts_with("http://127.0.0.1:"));
        assert_eq!((sidecar.scan_from, sidecar.window_blocks), (7, 128));
        let recorded = fs::read_to_string(&argv).unwrap();
        let arguments: Vec<&str> = recorded.lines().collect();
        let value =
            |flag: &str| arguments[arguments.iter().position(|arg| *arg == flag).unwrap() + 1];
        assert_eq!(value("--node-profile"), "local");
        assert_eq!(value("--sequencer-url"), "http://127.0.0.1:3040/");
        assert_eq!(value("--run-id"), sidecar.run_id);
        assert_eq!(
            value("--private-key-file"),
            "/var/lib/lez/maker/btc/lez-signer.key"
        );
        assert!(!arguments.contains(&"--indexer-profile"));
        let runtime: RuntimeDescriptor =
            serde_json::from_slice(&fs::read(value("--runtime-file")).unwrap()).unwrap();
        let retained = RetainedSwap::open(ActorRole::Maker, &round.maker_root, None, None).unwrap();
        let terms = XmrLezBridgeBindingV3::new(&retained.agreement, &retained.activation)
            .unwrap()
            .terms();
        assert_eq!(
            runtime,
            derived_runtime(ActorRole::Maker, &retained.agreement, &terms)
        );
        assert_eq!(
            runtime.signer_account_id,
            terms.to_input().claimant_account_id
        );
        let state = PathBuf::from(value("--state-directory"));
        assert_eq!(
            fs::metadata(&state).unwrap().permissions().mode() & 0o777,
            0o700
        );
        drop(started);
        assert_eq!(
            fs::read_dir(&work).unwrap().count(),
            0,
            "its directory is removed"
        );

        let failing = round.directory.path().join("failing-sidecar");
        fs::write(
            &failing,
            "#!/bin/sh\necho 'LEZ v0.2 bridge PoC failed: runtime signer does not match' >&2\nexit 1\n",
        )
        .unwrap();
        fs::set_permissions(&failing, fs::Permissions::from_mode(0o700)).unwrap();
        node_config(&failing);
        let error = SpawnedLezSidecar::start(ActorRole::Maker, &request, &config, &work, 1, 64)
            .unwrap_err();
        assert!(
            format!("{error:#}").contains("runtime signer does not match"),
            "{error:#}"
        );
        assert_eq!(fs::read_dir(&work).unwrap().count(), 0);
    }

    #[test]
    fn the_cli_takes_the_documented_flags() {
        use clap::Parser as _;
        let cli = crate::Cli::try_parse_from([
            "xmr-reference-actor",
            "recover-monero",
            "taker",
            "--private-root",
            "/var/lib/lez/taker/swaps/s/xmr",
            "--lez-signature",
            &"11".repeat(64),
            "--published-claim-partial",
            &"22".repeat(32),
            "--mode",
            "sweep",
            "--monerod-url",
            "http://127.0.0.1:18081/",
            "--monerod-login-file",
            "/run/daemon.login",
            "--wallet-rpc-url",
            "http://127.0.0.1:18083/",
            "--wallet-rpc-login-file",
            "/run/wallet.login",
            "--role-wallet",
            "taker",
            "--wallet-name",
            "xmr-s-claim-1",
            "--wallet-lock-file",
            "/var/lib/lez/taker/monero-rpc/wallet.lock",
        ])
        .unwrap();
        assert!(matches!(
            cli.action,
            crate::Action::RecoverMonero {
                mode: RecoverMoneroMode::Sweep,
                ..
            }
        ));
        // Everything from LEZ: no signature on the command line.
        for source in [
            vec!["--lez-node-config", "/var/lib/lez/maker/btc/btc-role.json"],
            vec![
                "--lez-sidecar-record",
                "/var/lib/lez/maker/btc/swaps/r/sidecar.json",
            ],
            vec![
                "--lez-sidecar-url",
                "http://127.0.0.1:47000/",
                "--lez-sidecar-capability-file",
                "/var/lib/lez/maker/btc/swaps/r/sidecar-capability",
                "--lez-run-id",
                "swap-r",
            ],
        ] {
            let mut arguments = vec![
                "xmr-reference-actor",
                "recover-monero",
                "maker",
                "--private-root",
                "/var/lib/lez/maker/btc/swaps/r/xmr",
                "--lez-scan-from",
                "40",
            ];
            arguments.extend(source);
            let cli = crate::Cli::try_parse_from(arguments).unwrap();
            assert!(matches!(
                cli.action,
                crate::Action::RecoverMonero {
                    lez_signature: None,
                    lez_scan_from: 40,
                    ..
                }
            ));
        }
        // Without a signature or a LEZ source there is nothing to rebuild from.
        assert!(
            crate::Cli::try_parse_from([
                "xmr-reference-actor",
                "recover-monero",
                "maker",
                "--private-root",
                "/r",
            ])
            .is_err()
        );
        // A sidecar URL needs its capability and run id.
        assert!(
            crate::Cli::try_parse_from([
                "xmr-reference-actor",
                "recover-monero",
                "maker",
                "--private-root",
                "/r",
                "--lez-sidecar-url",
                "http://127.0.0.1:47000/",
            ])
            .is_err()
        );
    }
}
