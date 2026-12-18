//! The SDK facade `XmrPairSdk` wired to the actor layer: two LEZ/XMR swaps,
//! one completed and one refunded, each driven for both roles through
//! `publish_offer`, `discover_offers`, `negotiate`, `activate`, `resume`,
//! `advance`, `claim` and `refund`, with `XmrReferenceRoleActor` as each
//! role's `XmrRoleActorPort`.
//!
//! ```sh
//! # on the model chains, in seconds
//! LEZ_XMR_EXAMPLE_MONERO=off cargo run -p xmr-reference-actor --example lifecycle-wiring
//! # on the devnet's LEZ and Monero regtest (`LEZ_MONERO=1 scripts/up.sh`)
//! LEZ_XMR_EXAMPLE_CHAINS=devnet \
//!   LEZ_XMR_SIDECAR_PROGRAM=/path/to/lez-v02-bridge-poc \
//!   cargo run -p xmr-reference-actor --example lifecycle-wiring
//! ```
//!
//! What runs for real, on the types the Nodes run: Delivery hands the Taker
//! the Maker's offer; Chat runs the take-time rounds R1 to R6 between two
//! role roots on the actor layer's own functions (`begin_xmr_taker_role`,
//! `reserve_xmr_maker_role`, `check_xmr_taker_role`, both ceremonies, the
//! Taker's claim partial withheld in its adaptor journal) and hands both
//! roles the same negotiation envelope; each role's actor validates Stage A
//! and Stage B against its role root and view key, keeps the swap's
//! lifecycle record there, and computes every signature and key itself: the
//! Taker's tag-14 partial and tag-16 signature, the Maker's tag-15 signature
//! from Stage B and the published partial, and the Monero spend key with
//! `recover_claim_spend_key` (Taker) or `recover_refund_spend_key` (Maker).
//! Before it recovers, each recovering role restarts (a new actor and new
//! chains, resumed from the identity the application kept) and its adaptor
//! journal is deleted: the actor reads no journal after tag 14.
//!
//! The chains, `LEZ_XMR_EXAMPLE_CHAINS` \[`model`\]:
//!
//! - `devnet`: each role's actor runs on `XmrNodeChainsV1`, the library's
//!   chain backend over the components the Nodes run: one LEZ sidecar per
//!   swap and role (`lez-v02-bridge-poc`) on the devnet's sequencer and
//!   indexer, signing with the role's devnet LEZ key, and the devnet's
//!   Monero regtest. Stage A comes from the `lez-v02-xmr-stage-a-plan`
//!   program on the chain's runtime; the windows run on the chain's
//!   finalized clock, so the refunded swap waits for its refund time `R`
//!   (12 minutes on the devnet's `fast` profile). The Monero leg is live.
//!   Endpoints and files, with their defaults: `LEZ_XMR_EXAMPLE_RUNTIME`
//!   (`deploy/runtime`: its `runtime.env`, `market-bootstrap.env`,
//!   `lez/<role>/lez-signer.key` and `identity.json`, and `monero/*.login`;
//!   a regression lane's keys and logins from `LEZ_XMR_EXAMPLE_LANE_RUNTIME`),
//!   `LEZ_XMR_SIDECAR_PROGRAM` (required), `LEZ_XMR_STAGE_A_PLANNER` (beside
//!   the sidecar), `LEZ_SEQUENCER_URL` (`http://127.0.0.1:3040/`),
//!   `LEZ_INDEXER_URL` (`http://127.0.0.1:8779/`), and the Monero endpoints
//!   below. `LEZ_XMR_EXAMPLE_SWAPS` (`claim,refund`) picks the swaps;
//!   `refund-after-claim` runs a third one alone: the Taker authorises the
//!   claim, the Maker stays idle past its deadline, and the Taker refunds
//!   from `ClaimAuthorized` while the Maker sweeps back.
//! - `model`: the LEZ escrow (tags 13 to 17) and its clock are the
//!   in-memory model of `examples/support/model_escrow.rs` (shared with
//!   `full-lifecycle`), and the Stage-A planner composes from fixed LEZ facts
//!   (`examples/support/take.rs`).
//!
//! Delivery and Chat are function calls in both.
//!
//! The Monero leg, `LEZ_XMR_EXAMPLE_MONERO` \[`live`\]: `live` funds the
//! shared address from the devnet regtest's funding wallet, checks the output
//! with a view-only wallet and sweeps it with the rebuilt key, against
//! `LEZ_XMR_MONEROD_URL`, `LEZ_XMR_FUNDING_WALLET_URL`, `LEZ_XMR_MONERO_LOGINS`,
//! `LEZ_XMR_FUNDING_WALLET` and `LEZ_XMR_FUNDING_WALLET_PASSWORD_FILE` (regtest
//! only); `off` skips the funding, check and sweep and says so (model chains
//! only).

use std::{
    collections::HashMap,
    env, fs,
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use async_trait::async_trait;
use lez_bridge_protocol::{
    Hex32, Participant as LezParticipant, RuntimeCompatibility, RuntimeDescriptor,
};
use lez_swap_core::Participant;
use lez_swap_sdk_core::{NegotiationChannel, OfferDiscovery};
use lez_xmr_swap_sdk::{
    ActiveXmrSwap, MoneroPrivateViewKey, ReconstructedMoneroSpendKey, XmrActivatedAgreementV1,
    XmrAgreementV1, XmrLezInitializePlanV1, XmrLifecycleIdentityV1, XmrLifecyclePhaseV1,
    XmrNegotiationEnvelopeV1, XmrPairSdk, XmrRoleV1,
};
use sha2::{Digest as _, Sha256};
use xmr_reference_actor::{
    XMR_ADAPTOR_JOURNAL_FILE, XmrEscrowObservationV1, XmrLezRole, XmrLezRouteV1,
    XmrLezSidecarConfigV1, XmrLifecycleChainsV1, XmrMoneroChainView, XmrMoneroFundingV1,
    XmrMoneroRoleV1, XmrNodeChainsV1, XmrProcessStageAPlanner, XmrReferenceActorError,
    XmrReferenceRoleActor, XmrReservationTerms, XmrRoleConfigV1, XmrStageAPlanner,
    XmrSweepReconciliationV1,
};
use zeroize::Zeroizing;

#[path = "support/model_chains.rs"]
mod model_chains;
#[allow(dead_code)]
#[path = "support/model_escrow.rs"]
mod model_escrow;
#[path = "support/take.rs"]
mod take;

use model_chains::{ExampleChains, Ledger, Monero};
use take::{MAKER_ACCOUNT, TAKER_ACCOUNT};

/// The model LEZ clock's anchor (the take), Unix seconds.
const MODEL_ANCHOR_S: u64 = 1_900_000_000;
const MAKER_AGREEMENT_KEY: [u8; 32] = [7; 32];
/// How often a devnet step is driven again while its chains move.
const DEVNET_POLL: Duration = Duration::from_secs(3);
/// How long one devnet step may take to reach its phase.
const DEVNET_STEP_DEADLINE: Duration = Duration::from_mins(10);

type Actor = XmrReferenceRoleActor<WiringChains>;
type Sdk = XmrPairSdk<Board, Chat, Actor>;

fn main() -> Result<()> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(run())
}

async fn run() -> Result<()> {
    // LEZ_XMR_EXAMPLE_KEEP=1 keeps the role roots and the sidecars' state and
    // logs after the run.
    let workdir = tempfile::TempDir::new()?;
    let (root, _workdir) = if env::var("LEZ_XMR_EXAMPLE_KEEP").as_deref() == Ok("1") {
        let kept = workdir.keep();
        println!("work directory kept: {}", kept.display());
        (kept, None)
    } else {
        (workdir.path().to_path_buf(), Some(workdir))
    };
    let root = fs::canonicalize(&root)?;
    // Owner-only whatever the umask: the sidecars refuse a state directory
    // with a group- or other-writable ancestor.
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700))?;
    let devnet = match env::var("LEZ_XMR_EXAMPLE_CHAINS")
        .unwrap_or_else(|_| "model".into())
        .as_str()
    {
        "model" => None,
        "devnet" => Some(Devnet::from_env(&root)?),
        other => bail!("LEZ_XMR_EXAMPLE_CHAINS is `model` or `devnet`, not `{other}`"),
    };
    let monero =
        Monero::from_env_with_logins(devnet.as_ref().map(|devnet| devnet.monero_logins.clone()))
            .await?;
    match (&monero, &devnet) {
        (Monero::Off, None) => println!(
            "Monero leg: OFF (LEZ_XMR_EXAMPLE_MONERO=off); no funding, check or sweep is sent"
        ),
        (Monero::Off, Some(_)) => bail!("the devnet chains run with the Monero leg live"),
        (Monero::Live(_), Some(devnet)) => println!(
            "Chains: the devnet's LEZ (a sidecar per swap and role on {}) and Monero regtest, \
             through XmrNodeChainsV1",
            devnet.sequencer_url
        ),
        (Monero::Live(_), None) => {}
    }
    monero.ensure_funds(300_000_000_000).await?;
    let branches = match env::var("LEZ_XMR_EXAMPLE_SWAPS")
        .unwrap_or_else(|_| "claim,refund".into())
        .as_str()
    {
        "claim,refund" => vec![(1, Branch::Claim), (2, Branch::Refund)],
        "claim" => vec![(1, Branch::Claim)],
        "refund" => vec![(2, Branch::Refund)],
        "refund-after-claim" => vec![(3, Branch::RefundAfterClaim)],
        other => {
            bail!(
                "LEZ_XMR_EXAMPLE_SWAPS is `claim,refund`, `claim`, `refund` or \
                 `refund-after-claim`, not `{other}`"
            )
        }
    };
    let world = World::new(&root, monero, devnet).await?;
    let mut outcomes = Vec::new();
    for (index, branch) in branches {
        outcomes.push(world.run_swap(index, branch).await?);
    }
    world.ledger.monero().finish().await?;
    println!();
    for outcome in &outcomes {
        println!("{outcome}");
    }
    println!("private_key_bytes_printed=false");
    Ok(())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Branch {
    Claim,
    Refund,
    /// The Taker authorises the claim (tag 14), the Maker stays idle past its
    /// claim deadline, and the Taker refunds from `ClaimAuthorized` (#226).
    RefundAfterClaim,
}

// ---------------------------------------------------------------- chains

/// Each role's chains: the model ledger, or the library's backend on the
/// devnet.
enum WiringChains {
    Model(ExampleChains),
    Node(Box<XmrNodeChainsV1>),
}

#[async_trait]
impl XmrLifecycleChainsV1 for WiringChains {
    async fn open_swap(
        &self,
        agreement: &XmrAgreementV1,
        activation: &XmrActivatedAgreementV1,
    ) -> Result<()> {
        match self {
            Self::Model(chains) => chains.open_swap(agreement, activation).await,
            Self::Node(chains) => chains.open_swap(agreement, activation).await,
        }
    }

    async fn lez_time_ms(&self) -> Result<u64> {
        match self {
            Self::Model(chains) => chains.lez_time_ms().await,
            Self::Node(chains) => chains.lez_time_ms().await,
        }
    }

    async fn observe_escrow(&self, agreement: &XmrAgreementV1) -> Result<XmrEscrowObservationV1> {
        match self {
            Self::Model(chains) => chains.observe_escrow(agreement).await,
            Self::Node(chains) => chains.observe_escrow(agreement).await,
        }
    }

    async fn submit_lock(&self, plan: &XmrLezInitializePlanV1) -> Result<()> {
        match self {
            Self::Model(chains) => chains.submit_lock(plan).await,
            Self::Node(chains) => chains.submit_lock(plan).await,
        }
    }

    async fn submit_claim_authorization(
        &self,
        agreement: &XmrAgreementV1,
        partial: [u8; 32],
    ) -> Result<()> {
        match self {
            Self::Model(chains) => chains.submit_claim_authorization(agreement, partial).await,
            Self::Node(chains) => chains.submit_claim_authorization(agreement, partial).await,
        }
    }

    async fn submit_claim(&self, agreement: &XmrAgreementV1, signature: [u8; 64]) -> Result<()> {
        match self {
            Self::Model(chains) => chains.submit_claim(agreement, signature).await,
            Self::Node(chains) => chains.submit_claim(agreement, signature).await,
        }
    }

    async fn submit_refund(&self, agreement: &XmrAgreementV1, signature: [u8; 64]) -> Result<()> {
        match self {
            Self::Model(chains) => chains.submit_refund(agreement, signature).await,
            Self::Node(chains) => chains.submit_refund(agreement, signature).await,
        }
    }

    async fn submit_punish(&self, agreement: &XmrAgreementV1) -> Result<()> {
        match self {
            Self::Model(chains) => chains.submit_punish(agreement).await,
            Self::Node(chains) => chains.submit_punish(agreement).await,
        }
    }

    async fn fund_monero(&self, agreement: &XmrAgreementV1) -> Result<XmrMoneroFundingV1> {
        match self {
            Self::Model(chains) => chains.fund_monero(agreement).await,
            Self::Node(chains) => chains.fund_monero(agreement).await,
        }
    }

    async fn find_monero_funding(
        &self,
        agreement: &XmrAgreementV1,
        view: MoneroPrivateViewKey,
    ) -> Result<Option<XmrMoneroFundingV1>> {
        match self {
            Self::Model(chains) => chains.find_monero_funding(agreement, view).await,
            Self::Node(chains) => chains.find_monero_funding(agreement, view).await,
        }
    }

    async fn sweep_monero(
        &self,
        agreement: &XmrAgreementV1,
        funding: &XmrMoneroFundingV1,
        key: ReconstructedMoneroSpendKey,
        view: MoneroPrivateViewKey,
        attempt: u32,
    ) -> Result<String> {
        match self {
            Self::Model(chains) => {
                chains
                    .sweep_monero(agreement, funding, key, view, attempt)
                    .await
            }
            Self::Node(chains) => {
                chains
                    .sweep_monero(agreement, funding, key, view, attempt)
                    .await
            }
        }
    }

    async fn reconcile_monero_sweep(
        &self,
        agreement: &XmrAgreementV1,
        funding: &XmrMoneroFundingV1,
        key: ReconstructedMoneroSpendKey,
        view: MoneroPrivateViewKey,
        attempt: u32,
    ) -> Result<XmrSweepReconciliationV1> {
        match self {
            Self::Model(chains) => {
                chains
                    .reconcile_monero_sweep(agreement, funding, key, view, attempt)
                    .await
            }
            Self::Node(chains) => {
                chains
                    .reconcile_monero_sweep(agreement, funding, key, view, attempt)
                    .await
            }
        }
    }
}

// ---------------------------------------------------------------- devnet

/// The devnet's endpoints and each role's LEZ facts and key.
struct Devnet {
    sequencer_url: String,
    indexer_url: String,
    sidecar: PathBuf,
    planner: PathBuf,
    authenticated_transfer_program_id: String,
    maker: RuntimeDescriptor,
    taker: RuntimeDescriptor,
    maker_key: PathBuf,
    taker_key: PathBuf,
    monero: take::MoneroRoute,
    /// The lane's `monero/` logins directory.
    monero_logins: PathBuf,
    windows: (u64, u64, u64),
}

impl Devnet {
    /// Reads the devnet from the environment and its runtime directory; each
    /// role's LEZ key is copied into `root` owner-private, as the sidecar
    /// takes it.
    #[allow(clippy::too_many_lines)]
    fn from_env(root: &Path) -> Result<Self> {
        let runtime = env::var_os("LEZ_XMR_EXAMPLE_RUNTIME").map_or_else(
            || Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/runtime"),
            PathBuf::from,
        );
        let runtime = fs::canonicalize(&runtime)
            .with_context(|| format!("the devnet runtime {}", runtime.display()))?;
        // A regression lane's own keys and Monero logins (runtime/lanes/<k>);
        // the chain and its runtime.env are the stack's.
        let lane = match env::var_os("LEZ_XMR_EXAMPLE_LANE_RUNTIME") {
            Some(lane) => fs::canonicalize(&lane)
                .with_context(|| format!("the lane runtime {}", lane.to_string_lossy()))?,
            None => runtime.clone(),
        };
        let runtime_env = env_file(&runtime.join("runtime.env"))?;
        let manifest = env_file(&runtime.join("market-bootstrap.env"))?;
        let value = |file: &HashMap<String, String>, key: &str| -> Result<String> {
            file.get(key)
                .cloned()
                .with_context(|| format!("the devnet runtime names no {key}"))
        };
        let channel = hex32(
            &value(&runtime_env, "LEZ_V02_CHANNEL_ID")?,
            "the channel id",
        )?;
        let genesis = hex32(
            &value(&manifest, "M3_POC_LEZ_GENESIS_BLOCK_HASH")?,
            "the LEZ genesis hash",
        )?;
        let escrow = hex32(
            &value(&manifest, "M3_POC_LEZ_ESCROW_PROGRAM_ID")?,
            "the escrow program id",
        )?;
        let keys = take::private_dir(&root.join("lez-keys"))?;
        let role = |name: &str, participant| -> Result<(RuntimeDescriptor, PathBuf)> {
            let directory = lane.join("lez").join(name);
            let identity: serde_json::Value =
                serde_json::from_slice(&fs::read(directory.join("identity.json"))?)?;
            let account = hex32(
                identity["account_id_hex"]
                    .as_str()
                    .with_context(|| format!("the {name}'s identity names no account"))?,
                "the account id",
            )?;
            let key = Zeroizing::new(
                fs::read_to_string(directory.join("lez-signer.key"))
                    .with_context(|| format!("read the {name}'s LEZ key"))?,
            );
            let path = keys.join(format!("{name}.key"));
            fs::write(&path, key.trim())?;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
            Ok((
                RuntimeDescriptor::new(
                    participant,
                    RuntimeCompatibility::LeeV0_2_0,
                    channel,
                    channel,
                    genesis,
                    escrow,
                    account,
                ),
                path,
            ))
        };
        let (maker, maker_key) = role("maker", LezParticipant::Maker)?;
        let (taker, taker_key) = role("taker", LezParticipant::Taker)?;
        let sidecar = PathBuf::from(env::var("LEZ_XMR_SIDECAR_PROGRAM").context(
            "LEZ_XMR_SIDECAR_PROGRAM names the LEZ sidecar the Nodes run (lez-v02-bridge-poc)",
        )?);
        let sidecar = fs::canonicalize(&sidecar)
            .with_context(|| format!("the sidecar {}", sidecar.display()))?;
        let planner = env::var_os("LEZ_XMR_STAGE_A_PLANNER").map_or_else(
            || sidecar.with_file_name("lez-v02-xmr-stage-a-plan"),
            PathBuf::from,
        );
        let planner = fs::canonicalize(&planner)
            .with_context(|| format!("the Stage-A planner {}", planner.display()))?;
        let logins = fs::canonicalize(
            env::var_os("LEZ_XMR_MONERO_LOGINS").map_or_else(|| lane.join("monero"), PathBuf::from),
        )?;
        let window = |key: &str, default: u64| -> Result<u64> {
            runtime_env
                .get(key)
                .map_or(Ok(default), |text| text.parse().context("a Monero window"))
        };
        Ok(Self {
            sequencer_url: env::var("LEZ_SEQUENCER_URL")
                .unwrap_or_else(|_| "http://127.0.0.1:3040/".into()),
            indexer_url: env::var("LEZ_INDEXER_URL")
                .unwrap_or_else(|_| "http://127.0.0.1:8779/".into()),
            sidecar,
            planner,
            authenticated_transfer_program_id: value(
                &manifest,
                "M3_POC_LEZ_AUTH_TRANSFER_PROGRAM_ID",
            )?,
            maker,
            taker,
            maker_key,
            taker_key,
            monero: take::MoneroRoute {
                monerod_url: env::var("LEZ_XMR_MONEROD_URL")
                    .unwrap_or_else(|_| "http://127.0.0.1:18081/".into()),
                monerod_login: logins.join("daemon.login"),
                wallet_url: env::var("LEZ_XMR_FUNDING_WALLET_URL")
                    .unwrap_or_else(|_| "http://127.0.0.1:18083/".into()),
                wallet_login: logins.join("funding.login"),
                wallet_name: env::var("LEZ_XMR_FUNDING_WALLET")
                    .unwrap_or_else(|_| "funding".into()),
                wallet_password_file: env::var_os("LEZ_XMR_FUNDING_WALLET_PASSWORD_FILE")
                    .map(PathBuf::from),
            },
            monero_logins: logins.clone(),
            windows: (
                window("LEZ_XMR_MAKER_FUNDING_CUTOFF_SECONDS", take::WINDOWS_S.0)?,
                window("LEZ_XMR_REFUND_SECONDS", take::WINDOWS_S.1)?,
                window("LEZ_XMR_PUNISH_SECONDS", take::WINDOWS_S.2)?,
            ),
        })
    }

    /// A role's chains over its own sidecars, their state under `root`.
    fn chains(
        &self,
        role: XmrRoleV1,
        root: &Path,
        config: XmrRoleConfigV1,
    ) -> Result<XmrNodeChainsV1> {
        let (runtime, key) = match role {
            XmrRoleV1::Maker => (&self.maker, &self.maker_key),
            XmrRoleV1::Taker => (&self.taker, &self.taker_key),
        };
        XmrNodeChainsV1::new(
            role,
            root.join(format!("{}-chains", role_name(role))),
            XmrLezSidecarConfigV1 {
                program: self.sidecar.clone(),
                route: XmrLezRouteV1::Local,
                sequencer_url: self.sequencer_url.clone(),
                indexer_url: self.indexer_url.clone(),
                authenticated_transfer_program_id: self.authenticated_transfer_program_id.clone(),
                signer_key_file: key.clone(),
                runtime: runtime.clone(),
                request_timeout: Duration::from_mins(2),
                discovery_max_blocks: 300,
                finality_wait: Duration::from_mins(5),
            },
            // Both roles use the devnet's one wallet-rpc on the host, so they
            // share its lock.
            XmrMoneroRoleV1 {
                config,
                wallet_lock_file: root.join("monero-wallet-rpc.lock"),
            },
        )
    }
}

fn hex32(text: &str, what: &str) -> Result<Hex32> {
    let mut bytes = [0_u8; 32];
    hex::decode_to_slice(text, &mut bytes).with_context(|| format!("{what} is not hex"))?;
    Ok(Hex32::from_bytes(bytes))
}

/// `KEY=value` lines.
fn env_file(path: &Path) -> Result<HashMap<String, String>> {
    Ok(fs::read_to_string(path)
        .with_context(|| format!("read {}", path.display()))?
        .lines()
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| (key.trim().to_owned(), value.trim().to_owned()))
        .collect())
}

fn unix_now_s() -> Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}

// ----------------------------------------------------------------- world

/// Both roles' places: their swaps' role roots, the shared ledger (the
/// model's LEZ, and the Monero leg) or the devnet, each role's chains, and
/// the adapters.
struct World {
    root: PathBuf,
    ledger: Arc<Ledger>,
    devnet: Option<Devnet>,
    config: XmrRoleConfigV1,
    chains: Mutex<HashMap<&'static str, Arc<WiringChains>>>,
    board: Board,
    chat: Chat,
}

impl World {
    async fn new(root: &Path, monero: Monero, devnet: Option<Devnet>) -> Result<Self> {
        let monero_view = XmrMoneroChainView {
            genesis: monero.genesis(),
            tip_height: monero.tip_height().await?,
        };
        let config = take::role_config_with(
            &root.join("config"),
            &take::RoleConfigInput {
                planner: devnet.as_ref().map(|devnet| devnet.planner.clone()),
                monero: devnet.as_ref().map(|devnet| devnet.monero.clone()),
                windows: devnet
                    .as_ref()
                    .map_or(take::WINDOWS_S, |devnet| devnet.windows),
            },
        )?;
        let maker_swaps = take::private_dir(&root.join("maker"))?;
        let taker_swaps = take::private_dir(&root.join("taker"))?;
        let (planner, maker_lez, taker_lez) = match &devnet {
            Some(devnet) => (
                Planner::Process(config.stage_a_planner()),
                take::lez_role(devnet.maker.clone()),
                take::lez_role(devnet.taker.clone()),
            ),
            None => (
                Planner::Model,
                take::model_role(LezParticipant::Maker),
                take::model_role(LezParticipant::Taker),
            ),
        };
        let world = Self {
            root: root.to_path_buf(),
            ledger: Ledger::new(MODEL_ANCHOR_S * 1_000, monero),
            devnet,
            config: config.clone(),
            chains: Mutex::new(HashMap::new()),
            board: Board::default(),
            chat: Chat {
                inner: Arc::new(ChatInner {
                    config,
                    planner,
                    maker_lez,
                    taker_lez,
                    maker_swaps,
                    taker_swaps,
                    monero: monero_view,
                    takes: Mutex::new(HashMap::new()),
                }),
            },
        };
        for role in [XmrRoleV1::Maker, XmrRoleV1::Taker] {
            world.restart_chains(role)?;
        }
        Ok(world)
    }

    /// A role's chains as a new process makes them: the model's account on
    /// the shared ledger, or new devnet chains, whose sidecars start again on
    /// their durable state.
    fn restart_chains(&self, role: XmrRoleV1) -> Result<()> {
        let mut chains = self.chains.lock().map_err(|_| anyhow!("chains"))?;
        // The old chains stop their sidecars first.
        drop(chains.remove(role_name(role)));
        let made = match &self.devnet {
            Some(devnet) => WiringChains::Node(Box::new(devnet.chains(
                role,
                &self.root,
                self.config.clone(),
            )?)),
            None => WiringChains::Model(ExampleChains::new(
                match role {
                    XmrRoleV1::Maker => MAKER_ACCOUNT,
                    XmrRoleV1::Taker => TAKER_ACCOUNT,
                },
                Arc::clone(&self.ledger),
            )),
        };
        chains.insert(role_name(role), Arc::new(made));
        Ok(())
    }

    fn role_chains(&self, role: XmrRoleV1) -> Result<Arc<WiringChains>> {
        self.chains
            .lock()
            .map_err(|_| anyhow!("chains"))?
            .get(role_name(role))
            .cloned()
            .context("no chains for the role")
    }

    /// A role's SDK over a new actor instance: what an application builds
    /// when it starts, and again after a restart.
    fn sdk(&self, role: XmrRoleV1) -> Result<Sdk> {
        Ok(XmrPairSdk::new(
            role,
            self.board.clone(),
            self.chat.clone(),
            self.actor(role)?,
        ))
    }

    /// A new actor instance of `role` over its swaps' role roots.
    fn actor(&self, role: XmrRoleV1) -> Result<Actor> {
        Ok(XmrReferenceRoleActor::new(
            role,
            self.root.join(role_name(role)),
            self.role_chains(role)?,
        ))
    }

    /// Sets the model clock to `offset_s` after the take; on the devnet,
    /// waits until the finalized LEZ time is there (or past it).
    async fn at(&self, anchor_s: u64, offset_s: u64) -> Result<()> {
        let target_ms = (anchor_s + offset_s) * 1_000;
        if self.devnet.is_none() {
            self.ledger.set_time_ms(target_ms);
            return Ok(());
        }
        let chains = self.role_chains(XmrRoleV1::Taker)?;
        let WiringChains::Node(chains) = &*chains else {
            bail!("the devnet runs on the node chains");
        };
        let mut said = false;
        loop {
            let now = chains.finalized_lez_clock().await?.timestamp_ms;
            if now >= target_ms {
                return Ok(());
            }
            if !said {
                println!(
                    "  (waiting {} s for the finalized LEZ time to reach take + {offset_s} s)",
                    (target_ms - now).div_ceil(1_000)
                );
                said = true;
            }
            tokio::time::sleep(DEVNET_POLL).await;
        }
    }

    /// Drives `swap` with `command` until it reaches `target`: once on the
    /// model chains, which move only when the example sets their clock; on
    /// the devnet again every few seconds while the chains move.
    async fn until(
        &self,
        swap: &mut ActiveXmrSwap<Actor>,
        command: Command,
        target: XmrLifecyclePhaseV1,
    ) -> Result<XmrLifecyclePhaseV1> {
        let deadline = Instant::now() + DEVNET_STEP_DEADLINE;
        loop {
            let phase = match command {
                Command::Advance => swap.advance().await?.phase(),
                Command::Claim => swap.claim().await?.phase(),
                Command::Refund => swap.refund().await?.phase(),
            };
            if phase == target || self.devnet.is_none() {
                return Ok(phase);
            }
            ensure!(
                Instant::now() < deadline,
                "{command:?} did not reach {target:?} in {DEVNET_STEP_DEADLINE:?} (at {phase:?})"
            );
            tokio::time::sleep(DEVNET_POLL).await;
        }
    }

    #[allow(clippy::too_many_lines)]
    async fn run_swap(&self, index: u8, branch: Branch) -> Result<String> {
        let label = format!("swap {index} {branch:?}");
        let say = |line: &str| println!("[{label}] {line}");
        println!();
        // On the devnet every run takes new swaps: an escrow is per swap id.
        let run_nonce = if self.devnet.is_some() {
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        } else {
            0
        };
        let offer = Offer {
            id: format!("offer-{index}"),
            swap_id: Sha256::new()
                .chain_update(b"lez-xmr-wiring-swap\0")
                .chain_update([index])
                .chain_update(run_nonce.to_be_bytes())
                .finalize()
                .into(),
            amount_piconero: 100_000_000_000 * u64::from(index),
            lez_amount: 250 * u128::from(index),
        };
        if self.devnet.is_none() {
            self.ledger.set_time_ms(MODEL_ANCHOR_S * 1_000);
        }

        // Delivery and Chat, before any lock.
        let maker = self.sdk(XmrRoleV1::Maker)?;
        let taker = self.sdk(XmrRoleV1::Taker)?;
        let published = maker.publish_offer(offer.clone()).await?;
        let found = taker
            .discover_offers(&())
            .await?
            .into_iter()
            .find(|candidate| candidate.id == published.id)
            .context("the Taker does not find the offer")?;
        let taker_candidate = taker.negotiate(&found, ()).await?;
        let maker_candidate = maker.negotiate(&published, ()).await?;
        ensure!(
            taker_candidate == maker_candidate,
            "the roles negotiated different stages"
        );
        let take = self.chat.take_of(&offer.id)?;
        say(&format!(
            "Delivery: offer {} found; Chat: R1 to R6 done, Stage A {}…, Stage B {} B",
            found.id,
            &hex::encode(taker_candidate.agreement_commitment())[..16],
            taker_candidate.activation_wire().len()
        ));
        // At take time each role's chains record the swap (on the devnet the
        // finalized LEZ height and the reservation's Monero height).
        for role in [XmrRoleV1::Maker, XmrRoleV1::Taker] {
            if let WiringChains::Node(chains) = &*self.role_chains(role)? {
                chains
                    .register_swap(offer.swap_id, take.monero_restore_height)
                    .await?;
            }
        }
        let mut taker_swap = taker.activate(taker_candidate).await?;
        let mut maker_swap = maker.activate(maker_candidate).await?;
        let taker_identity = taker_swap.snapshot().identity();
        let maker_identity = maker_swap.snapshot().identity();
        say("both actors activated: Stage B validated with each role's view key, revision 0");

        // Tag 13, the Maker's check of it, the Monero funding and its check.
        self.at(take.anchor_s, 30).await?;
        let phase = self
            .until(
                &mut taker_swap,
                Command::Advance,
                XmrLifecyclePhaseV1::LezLocked,
            )
            .await?;
        say(&format!("Taker advance: tag 13 + fund -> {phase:?}"));
        let phase = self
            .until(
                &mut maker_swap,
                Command::Advance,
                XmrLifecyclePhaseV1::LezLocked,
            )
            .await?;
        say(&format!("Maker advance: lock final before C -> {phase:?}"));
        self.at(take.anchor_s, 60).await?;
        let phase = self
            .until(
                &mut maker_swap,
                Command::Advance,
                XmrLifecyclePhaseV1::BothLocked,
            )
            .await?;
        say(&format!("Maker advance: Monero funded -> {phase:?}"));
        let phase = self
            .until(
                &mut taker_swap,
                Command::Advance,
                XmrLifecyclePhaseV1::BothLocked,
            )
            .await?;
        say(&format!(
            "Taker advance: Monero output checked -> {phase:?}"
        ));
        ensure!(phase == XmrLifecyclePhaseV1::BothLocked);

        let outcome = match branch {
            Branch::RefundAfterClaim => {
                self.refund_after_claim(
                    &label,
                    take.anchor_s,
                    taker_swap,
                    maker_swap,
                    maker_identity,
                )
                .await?
            }
            Branch::Claim => {
                if self.devnet.is_none() {
                    self.at(take.anchor_s, 400).await?;
                }
                let phase = self
                    .until(
                        &mut taker_swap,
                        Command::Claim,
                        XmrLifecyclePhaseV1::ClaimAuthorized,
                    )
                    .await?;
                say(&format!(
                    "Taker claim: tag 14 published its withheld partial -> {phase:?}"
                ));
                // The Maker restarts without its journal and claims.
                drop((maker_swap, maker));
                self.lose_journal(XmrRoleV1::Maker, maker_identity, &say)?;
                let mut maker_swap = self.resume(XmrRoleV1::Maker, maker_identity).await?;
                let phase = self
                    .until(
                        &mut maker_swap,
                        Command::Claim,
                        XmrLifecyclePhaseV1::ClaimAuthorized,
                    )
                    .await?;
                say(&format!("Maker claim: tag 14 seen -> {phase:?}"));
                if self.devnet.is_none() {
                    self.at(take.anchor_s, 450).await?;
                }
                let phase = self
                    .until(
                        &mut maker_swap,
                        Command::Claim,
                        XmrLifecyclePhaseV1::Completed,
                    )
                    .await?;
                say(&format!(
                    "Maker claim: tag 15 from Stage B and the published partial -> {phase:?}"
                ));
                ensure!(phase == XmrLifecyclePhaseV1::Completed);
                // The Taker restarts without its journal and sweeps.
                drop((taker_swap, taker));
                self.lose_journal(XmrRoleV1::Taker, taker_identity, &say)?;
                let mut taker_swap = self.resume(XmrRoleV1::Taker, taker_identity).await?;
                let phase = self
                    .until(
                        &mut taker_swap,
                        Command::Advance,
                        XmrLifecyclePhaseV1::Completed,
                    )
                    .await?;
                ensure!(phase == XmrLifecyclePhaseV1::Completed);
                let sweep = self.sweep_receipt(XmrRoleV1::Taker, taker_identity)?;
                say(&format!(
                    "Taker advance: key rebuilt with recover_claim_spend_key; {sweep} -> {phase:?}"
                ));
                format!("{label}: Completed for both roles; the Taker's sweep: {sweep}")
            }
            Branch::Refund => {
                let (_, refund_s, _) = self.windows();
                if self.devnet.is_none() {
                    self.at(take.anchor_s, refund_s - 20).await?;
                }
                let unchanged = taker_swap.refund().await?.phase();
                say(&format!(
                    "Taker refund before R: nothing to do -> {unchanged:?}"
                ));
                ensure!(unchanged == XmrLifecyclePhaseV1::BothLocked);
                self.at(take.anchor_s, refund_s + 30).await?;
                let phase = self
                    .until(
                        &mut taker_swap,
                        Command::Refund,
                        XmrLifecyclePhaseV1::RefundAuthorized,
                    )
                    .await?;
                say(&format!(
                    "Taker refund: tag 16 from Stage B and its share -> {phase:?}"
                ));
                let phase = self
                    .until(
                        &mut taker_swap,
                        Command::Advance,
                        XmrLifecyclePhaseV1::Refunded,
                    )
                    .await?;
                say(&format!("Taker advance: tag 16 final -> {phase:?}"));
                ensure!(phase == XmrLifecyclePhaseV1::Refunded);
                // The Maker restarts without its journal and sweeps back.
                drop((maker_swap, maker));
                self.lose_journal(XmrRoleV1::Maker, maker_identity, &say)?;
                let mut maker_swap = self.resume(XmrRoleV1::Maker, maker_identity).await?;
                let phase = self
                    .until(
                        &mut maker_swap,
                        Command::Advance,
                        XmrLifecyclePhaseV1::RefundAuthorized,
                    )
                    .await?;
                say(&format!("Maker advance: tag 16 seen -> {phase:?}"));
                let phase = self
                    .until(
                        &mut maker_swap,
                        Command::Advance,
                        XmrLifecyclePhaseV1::Refunded,
                    )
                    .await?;
                ensure!(phase == XmrLifecyclePhaseV1::Refunded);
                let sweep = self.sweep_receipt(XmrRoleV1::Maker, maker_identity)?;
                say(&format!(
                    "Maker advance: key rebuilt with recover_refund_spend_key; {sweep} -> {phase:?}"
                ));
                format!("{label}: Refunded for both roles; the Maker's sweep back: {sweep}")
            }
        };
        if self.devnet.is_none() {
            say(&format!(
                "escrow {:?}",
                self.ledger.escrow_state(offer.swap_id)
            ));
        }
        Ok(outcome)
    }

    /// `RefundAfterClaim` from both legs locked: the Taker's `claim()`
    /// publishes tag 14; the Maker, idle, sends no tag 15 before its claim
    /// deadline; from R the Taker's `refund()` from `ClaimAuthorized` sends
    /// tag 16, and the Maker, driven again, sees it final and sweeps its
    /// Monero back.
    async fn refund_after_claim(
        &self,
        label: &str,
        anchor_s: u64,
        mut taker_swap: ActiveXmrSwap<Actor>,
        mut maker_swap: ActiveXmrSwap<Actor>,
        maker_identity: XmrLifecycleIdentityV1,
    ) -> Result<String> {
        let say = |line: &str| println!("[{label}] {line}");
        let (claim_deadline_s, refund_s, _) = self.windows();
        if self.devnet.is_none() {
            self.at(anchor_s, 400).await?;
        }
        let phase = self
            .until(
                &mut taker_swap,
                Command::Claim,
                XmrLifecyclePhaseV1::ClaimAuthorized,
            )
            .await?;
        say(&format!(
            "Taker claim: tag 14 published its withheld partial -> {phase:?}"
        ));
        say(&format!(
            "Maker idle: no tag 15 before its claim deadline (take + {claim_deadline_s} s) or R \
             (take + {refund_s} s)"
        ));
        self.at(anchor_s, refund_s + 30).await?;
        let phase = self
            .until(
                &mut taker_swap,
                Command::Refund,
                XmrLifecyclePhaseV1::RefundAuthorized,
            )
            .await?;
        say(&format!(
            "Taker refund from ClaimAuthorized: tag 16 from Stage B and its share -> {phase:?}"
        ));
        let phase = self
            .until(
                &mut taker_swap,
                Command::Advance,
                XmrLifecyclePhaseV1::Refunded,
            )
            .await?;
        say(&format!("Taker advance: tag 16 final -> {phase:?}"));
        ensure!(phase == XmrLifecyclePhaseV1::Refunded);
        say(&format!(
            "Maker, driven again: at {:?}",
            maker_swap.snapshot().phase()
        ));
        let phase = self
            .until(
                &mut maker_swap,
                Command::Advance,
                XmrLifecyclePhaseV1::RefundAuthorized,
            )
            .await?;
        say(&format!("Maker advance: tag 16 seen -> {phase:?}"));
        let phase = self
            .until(
                &mut maker_swap,
                Command::Advance,
                XmrLifecyclePhaseV1::Refunded,
            )
            .await?;
        ensure!(phase == XmrLifecyclePhaseV1::Refunded);
        let sweep = self.sweep_receipt(XmrRoleV1::Maker, maker_identity)?;
        say(&format!(
            "Maker advance: key rebuilt with recover_refund_spend_key; {sweep} -> {phase:?}"
        ));
        Ok(format!(
            "{label}: Refunded for both roles after an unanswered claim authorisation; the Maker's \
             sweep back: {sweep}"
        ))
    }

    fn windows(&self) -> (u64, u64, u64) {
        self.devnet
            .as_ref()
            .map_or(take::WINDOWS_S, |devnet| devnet.windows)
    }

    async fn resume(
        &self,
        role: XmrRoleV1,
        identity: XmrLifecycleIdentityV1,
    ) -> Result<ActiveXmrSwap<Actor>> {
        self.sdk(role)?
            .resume(identity)
            .await?
            .context("the actor has no such swap")
    }

    /// A restart that lost the adaptor journal: new chains (on the devnet
    /// the swap's sidecars stop and start again on their durable state), and
    /// only the role root's retained files are left.
    fn lose_journal(
        &self,
        role: XmrRoleV1,
        identity: XmrLifecycleIdentityV1,
        say: &dyn Fn(&str),
    ) -> Result<()> {
        self.restart_chains(role)?;
        let journal = self
            .role_root(role, identity)
            .join(XMR_ADAPTOR_JOURNAL_FILE);
        for suffix in ["", "-wal", "-shm", "-journal"] {
            let path = PathBuf::from(format!("{}{suffix}", journal.display()));
            if path.exists() {
                fs::remove_file(&path)?;
            }
        }
        ensure!(!journal.exists());
        say(&format!(
            "{role:?} restarted with its adaptor journal deleted; resumed from its identity"
        ));
        Ok(())
    }

    fn role_root(&self, role: XmrRoleV1, identity: XmrLifecycleIdentityV1) -> PathBuf {
        self.root
            .join(role_name(role))
            .join(hex::encode(identity.swap_id()))
    }

    fn sweep_receipt(&self, role: XmrRoleV1, identity: XmrLifecycleIdentityV1) -> Result<String> {
        self.actor(role)?
            .record(identity.swap_id())?
            .monero_sweep
            .context("no sweep recorded")
    }
}

#[derive(Clone, Copy, Debug)]
enum Command {
    Advance,
    Claim,
    Refund,
}

const fn role_name(role: XmrRoleV1) -> &'static str {
    match role {
        XmrRoleV1::Maker => "maker",
        XmrRoleV1::Taker => "taker",
    }
}

// ------------------------------------------------------------- Delivery

/// The Maker's offer: what the Taker needs to take it.
#[derive(Clone, Debug)]
struct Offer {
    id: String,
    swap_id: [u8; 32],
    amount_piconero: u64,
    lez_amount: u128,
}

/// An in-process offer board.
#[derive(Clone, Default)]
struct Board {
    offers: Arc<Mutex<Vec<Offer>>>,
}

#[async_trait]
impl OfferDiscovery for Board {
    type Error = XmrReferenceActorError;
    type Offer = Offer;
    type OfferRef = Offer;
    type Query = ();

    async fn publish(&self, offer: Offer) -> Result<Offer, Self::Error> {
        self.offers.lock().expect("offers").push(offer.clone());
        Ok(offer)
    }

    async fn discover(&self, (): &()) -> Result<Vec<Offer>, Self::Error> {
        Ok(self.offers.lock().expect("offers").clone())
    }
}

// ----------------------------------------------------------------- Chat

/// The Stage-A planner both roles run in a take.
enum Planner {
    Model,
    Process(XmrProcessStageAPlanner),
}

/// What Chat carried for one offer: the envelope both roles negotiate, the
/// take's LEZ anchor and the reservation's Monero height.
#[derive(Clone)]
struct Take {
    envelope: Vec<u8>,
    anchor_s: u64,
    monero_restore_height: u64,
}

/// In-process Chat: the Taker's negotiation runs R1 to R6 against the
/// Maker's role root; the Maker's returns the envelope of the same take.
#[derive(Clone)]
struct Chat {
    inner: Arc<ChatInner>,
}

struct ChatInner {
    config: XmrRoleConfigV1,
    planner: Planner,
    maker_lez: XmrLezRole,
    taker_lez: XmrLezRole,
    maker_swaps: PathBuf,
    taker_swaps: PathBuf,
    monero: XmrMoneroChainView,
    takes: Mutex<HashMap<String, Take>>,
}

impl Chat {
    fn take_of(&self, offer: &str) -> Result<Take> {
        self.inner
            .takes
            .lock()
            .map_err(|_| anyhow!("takes"))?
            .get(offer)
            .cloned()
            .with_context(|| format!("no take of {offer} yet"))
    }
}

#[async_trait]
impl NegotiationChannel for Chat {
    type Error = XmrReferenceActorError;
    type LocalProposal = ();
    type OfferRef = Offer;

    async fn negotiate(
        &self,
        local_participant: Participant,
        offer: &Offer,
        (): (),
    ) -> Result<Vec<u8>, Self::Error> {
        let chat = &self.inner;
        if local_participant == Participant::Maker {
            return Ok(self.take_of(&offer.id)?.envelope);
        }
        let name = hex::encode(offer.swap_id);
        let (planner, anchor_s): (&dyn XmrStageAPlanner, u64) = match &chat.planner {
            Planner::Model => (&take::ExamplePlanner, MODEL_ANCHOR_S),
            Planner::Process(planner) => (planner, unix_now_s()?),
        };
        let taken = take::take_with(
            &chat.config,
            &take::Parties {
                planner,
                maker: chat.maker_lez.clone(),
                taker: chat.taker_lez.clone(),
            },
            &XmrReservationTerms {
                swap_id: offer.swap_id,
                amount_piconero: offer.amount_piconero,
                lez_amount: offer.lez_amount,
            },
            &Zeroizing::new(MAKER_AGREEMENT_KEY),
            chat.monero,
            anchor_s,
            &chat.maker_swaps.join(&name),
            &chat.taker_swaps.join(&name),
        )?;
        let envelope = XmrNegotiationEnvelopeV1::new(taken.agreement_wire, taken.activation_wire)
            .map_err(anyhow::Error::from)?;
        let bytes = envelope.exact_bytes().to_vec();
        chat.takes.lock().expect("takes").insert(
            offer.id.clone(),
            Take {
                envelope: bytes.clone(),
                anchor_s,
                monero_restore_height: taken.monero_restore_height,
            },
        );
        Ok(bytes)
    }
}
