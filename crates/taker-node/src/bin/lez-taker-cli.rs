#[cfg(feature = "pair-xmr")]
use std::{io::Read as _, process::Stdio, time::Duration};
use std::{path::PathBuf, str::FromStr as _};

#[cfg(feature = "test-crash-hooks")]
use std::{
    env, fs,
    fs::OpenOptions,
    io::Write as _,
    os::unix::fs::{MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _},
    thread,
};

use anyhow::{Context as _, ensure};
use btc_reference_actor::{
    ActorCommand as BtcActorCommand, ActorConfig as BtcActorConfig, ActorRole as BtcActorRole,
    execute_actor_command as execute_btc_actor_command,
};
use clap::{ArgGroup, Args as ClapArgs, Parser, Subcommand, ValueEnum};
use lez_bridge_protocol::RequestId;
use lez_swap_core::{Pair, SwapDirection};
use lez_swap_sdk_core::OfferDiscovery as _;
use lez_swap_store::{ActorHeldLock, MakerRouteV1, maker_btc_chat_swap_id};
#[cfg(feature = "pair-xmr")]
use lez_swap_store::{
    SqliteXmrWorkflowJournal, StoreError, XmrWorkflowReconciliationV2, XmrWorkflowStep,
};
use lez_taker_node::{
    DeliveryOfferQueryV1, NodeServiceAction, RunLocalDelivery, TakerInitiationCommitV1,
    TakerOfferListRequestV1, TakerOfferListV1, TakerSwapInitiateRequestV1, TakerSwapListV1,
    TakerSwapViewV1, TakerTerminalActionV1, call_local_rpc, control_taker_service,
    local_rpc::{LocalRpcTimeout, call_local_rpc_with_timeout},
};
use secp256k1::PublicKey;
use serde::Serialize;
#[cfg(feature = "pair-xmr")]
use wait_timeout::ChildExt as _;
#[cfg(feature = "pair-xmr")]
use xmr_reference_actor::{
    ValidatedXmrEffectExecutionV3, XMR_EFFECT_OBSERVER_RESULT_MAX_BYTES, XmrEffectObserverStateV1,
    XmrPreparedEffectInvocationV1, load_validated_xmr_taker_authority_bytes,
    parse_xmr_effect_observer_result_v1,
};
#[cfg(feature = "pair-zec")]
use zec_reference_actor::{
    ActorCommand as ZecActorCommand, ActorConfig, ActorRole, execute_actor_command,
};

#[cfg(feature = "pair-zec")]
#[path = "support/taker_accept.rs"]
mod taker_accept;
use lez_taker_node::btc_taker_accept::{BtcTakeInput, load_btc_taker_actor_from_receipt, take_btc};
#[cfg(feature = "pair-xmr")]
use lez_taker_node::xmr_taker_accept::{
    XmrEffectTakeInput, XmrTakeInput, XmrTakerEffectReceiptSelector, XmrTakerReceiptSelector,
    load_xmr_taker_effect_receipt_selector, load_xmr_taker_receipt_selector, take_xmr,
};

#[cfg(feature = "pair-zec")]
use taker_accept::{ZecTakeInput, load_taker_actor_from_receipt, take_zec};

// Owner RPC timeouts for the `swap` commands. A take reserves with the Maker,
// runs the signing ceremony and activates the actor; a lock or an action
// waits on a chain. These match deploy/scripts/node-e2e.py's allowances.
const NODE_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
const NODE_TAKE_TIMEOUT: std::time::Duration = std::time::Duration::from_mins(7);
const NODE_LOCK_TIMEOUT: std::time::Duration = std::time::Duration::from_mins(2);
const NODE_ACTION_TIMEOUT: std::time::Duration = std::time::Duration::from_mins(5);

// Exact LEZ observation verifies finalized block proofs locally. The dual-XMR
// actual-node run measured valid observations exceeding the generic 30-second
// effect-invocation bound, so observation gets its own bounded allowance.
#[cfg(feature = "pair-xmr")]
const XMR_EFFECT_OBSERVATION_TIMEOUT: Duration = Duration::from_mins(2);

#[derive(Parser)]
#[command(about = "Operator CLI for the LEZ atomic-swap Taker Node")]
struct Arguments {
    /// Owner-only Taker Node socket used by operational commands.
    #[arg(long, default_value = "/run/lez/taker/node.sock")]
    socket: PathBuf,
    /// Post-acceptance role-local lifecycle command.
    #[command(subcommand)]
    command: Option<LifecycleCommand>,
    /// Owner-private run-local Delivery directory.
    #[arg(long)]
    delivery_directory: Option<PathBuf>,
    /// Expected compressed secp256k1 maker identity in hex.
    #[arg(long)]
    maker_public_key: Option<String>,
    /// Trusted taker-local Unix time used for the half-open offer TTL.
    #[arg(long)]
    now_unix_seconds: Option<u64>,
    /// Optional exact pair filter.
    #[arg(long, value_enum)]
    pair: Option<PairArgument>,
    /// Optional exact direction filter; requires `--pair`.
    #[arg(long, value_enum)]
    direction: Option<DirectionArgument>,
    /// Plan this exact BTC offer before constructing its chain-complete draft.
    #[arg(long)]
    plan_btc_offer: Option<String>,
    #[cfg(feature = "pair-zec")]
    /// Accept this exact ZEC offer instead of only listing discovery results.
    #[arg(long)]
    accept_zec_offer: Option<String>,
    /// Accept this exact BTC offer instead of only listing discovery results.
    #[arg(long)]
    accept_btc_offer: Option<String>,
    #[cfg(feature = "pair-xmr")]
    /// Accept this exact XMR offer using already role-separated Stage A/B material.
    #[arg(long)]
    accept_xmr_offer: Option<String>,
    /// Taker-facing maker Chat Unix socket.
    #[arg(long)]
    chat_socket: Option<PathBuf>,
    /// Stable Chat reservation identity already bound into the unsigned draft.
    #[arg(long)]
    reservation_id: Option<String>,
    /// Exact selected Zcash principal in zatoshis.
    #[arg(long)]
    foreign_units: Option<u64>,
    /// Owner-private canonical unsigned agreement draft.
    #[arg(long)]
    unsigned_draft_file: Option<PathBuf>,
    /// Exact signed Maker contribution for contribution-bound BTC Chat v2.
    #[arg(long, requires = "taker_contribution_file")]
    maker_contribution_file: Option<PathBuf>,
    /// Exact local signed Taker contribution for contribution-bound BTC Chat v2.
    #[arg(long, requires = "maker_contribution_file")]
    taker_contribution_file: Option<PathBuf>,
    /// Existing owner-private Taker role root created before Chat v2.
    #[arg(
        long,
        requires_all = ["maker_contribution_file", "taker_contribution_file"]
    )]
    btc_role_root: Option<PathBuf>,
    /// Owner-private raw 32-byte taker agreement key.
    #[arg(long)]
    taker_signing_key_file: Option<PathBuf>,
    /// New owner-private file for the exact countersigned agreement.
    #[arg(long)]
    agreement_output_file: Option<PathBuf>,
    #[cfg(feature = "pair-zec")]
    /// Owner-private source Taker actor authority template.
    #[arg(long)]
    zec_source_taker_config: Option<PathBuf>,
    #[cfg(feature = "pair-zec")]
    /// New owner-private root for the accepted Taker actor bundle.
    #[arg(long)]
    zec_taker_actor_root: Option<PathBuf>,
    #[cfg(feature = "pair-zec")]
    /// New owner-private acceptance receipt written after Maker completion.
    #[arg(long)]
    zec_acceptance_receipt: Option<PathBuf>,
    /// Owner-private source Taker Bitcoin actor authority template.
    #[arg(long)]
    btc_source_taker_config: Option<PathBuf>,
    /// New owner-private root for the accepted Taker Bitcoin actor bundle.
    #[arg(long)]
    btc_taker_actor_root: Option<PathBuf>,
    /// New owner-private Bitcoin acceptance receipt written after Maker completion.
    #[arg(long)]
    btc_acceptance_receipt: Option<PathBuf>,
    #[cfg(feature = "pair-xmr")]
    /// Owner-private canonical dual-signed XMR Stage-A agreement.
    #[arg(long)]
    xmr_stage_a_file: Option<PathBuf>,
    #[cfg(feature = "pair-xmr")]
    /// Owner-private canonical dual-signed XMR Stage-B activation.
    #[arg(long)]
    xmr_activation_file: Option<PathBuf>,
    #[cfg(feature = "pair-xmr")]
    /// Existing owner-private Taker XMR role root.
    #[arg(long)]
    xmr_source_taker_root: Option<PathBuf>,
    #[cfg(feature = "pair-xmr")]
    /// Existing Taker public role packet.
    #[arg(long)]
    xmr_taker_public_packet: Option<PathBuf>,
    #[cfg(feature = "pair-xmr")]
    /// Existing Maker public role packet.
    #[arg(long)]
    xmr_maker_public_packet: Option<PathBuf>,
    #[cfg(feature = "pair-xmr")]
    /// Existing owner-private completed Taker adaptor-session journal.
    #[arg(long)]
    xmr_taker_role_journal: Option<PathBuf>,
    #[cfg(feature = "pair-xmr")]
    /// New owner-private root for the accepted Taker XMR actor bundle.
    #[arg(long)]
    xmr_taker_actor_root: Option<PathBuf>,
    #[cfg(feature = "pair-xmr")]
    /// New owner-private XMR acceptance receipt written after Maker completion.
    #[arg(long)]
    xmr_acceptance_receipt: Option<PathBuf>,
    #[cfg(feature = "pair-xmr")]
    /// Immutable owner-private role-fixed XMR chain-effect authority.
    #[arg(long)]
    xmr_effect_authority_file: Option<PathBuf>,
    #[cfg(feature = "pair-xmr")]
    /// New owner-private schema-v3 XMR effect manifest.
    #[arg(long)]
    xmr_effect_manifest_file: Option<PathBuf>,
    #[cfg(feature = "pair-xmr")]
    /// New or exactly replayed owner-private XMR workflow journal.
    #[arg(long)]
    xmr_workflow_journal: Option<PathBuf>,
    #[cfg(feature = "pair-xmr")]
    /// Run identity bound into XMR effect authority and workflow state.
    #[arg(long)]
    xmr_run_id: Option<String>,
}
#[derive(Subcommand)]
enum LifecycleCommand {
    /// Probe the role-fixed Taker Node through its owner socket.
    Health,
    /// Start only the packaged `lez-taker-node.service` through systemd.
    Start,
    /// Stop only the packaged `lez-taker-node.service` through systemd.
    Stop,
    /// Read one role-local durable status without chain or transport access.
    Monitor(LifecycleArguments),
    /// Attempt only the agreement-ordered Taker claim.
    Claim(LifecycleArguments),
    /// Attempt only the agreement-ordered Taker timeout recovery.
    Refund(LifecycleArguments),
    /// Drive a swap through the running Taker Node's owner RPCs.
    #[command(subcommand)]
    Swap(SwapCommand),
    /// Read this Taker's own wallet balances through its owner socket.
    Balances {
        /// Also list what its Zcash role can fund from (reads its Zebra).
        #[arg(long)]
        zcash: bool,
        /// Also read its Monero role wallet (piconero, 10^-12 XMR).
        #[arg(long)]
        monero: bool,
    },
}

/// Each command calls one Taker Node owner RPC and prints its JSON result.
#[derive(Subcommand)]
enum SwapCommand {
    /// List authenticated offers (`taker_offer_list_v1`).
    Offers {
        #[arg(long, value_enum, requires = "direction")]
        pair: Option<PairArgument>,
        #[arg(long, value_enum, requires = "pair")]
        direction: Option<DirectionArgument>,
    },
    /// Take one listed offer (`taker_swap_initiate_v1`) at its exact LEZ quote;
    /// replay with the same request ID.
    Take {
        #[arg(long)]
        request_id: String,
        #[arg(long)]
        offer_id: String,
        /// The Maker whose offer this is (its compressed public key, hex):
        /// needed when offers of two Makers share the id.
        #[arg(long)]
        maker_public_key: Option<String>,
        /// Foreign-chain atomic units (sats, zatoshis or piconero, 10^-12 XMR)
        /// within the offer's bounds.
        #[arg(long)]
        foreign_units: u64,
        /// For a Node without a Bitcoin wallet: the signed, unsent lock paying
        /// the address and amount its first take answered (-32018).
        #[arg(long)]
        funding_transaction_hex: Option<String>,
    },
    /// List this Node's swaps (`taker_swap_list_v1`).
    List,
    /// Read one swap (`taker_swap_monitor_v1`).
    Monitor {
        #[arg(long)]
        swap_id: String,
    },
    /// Send the Taker's first lock of a Bitcoin swap (`taker_swap_lock_v1`);
    /// a Zcash or Monero swap's LEZ lock is sent by the Node itself.
    Lock {
        #[arg(long)]
        swap_id: String,
    },
    /// Request the admissible claim (`taker_swap_claim_v1`).
    Claim {
        #[arg(long)]
        swap_id: String,
        #[arg(long)]
        request_id: String,
        #[arg(long)]
        expected_generation: u64,
    },
    /// Request the admissible refund (`taker_swap_refund_v1`).
    Refund {
        #[arg(long)]
        swap_id: String,
        #[arg(long)]
        request_id: String,
        #[arg(long)]
        expected_generation: u64,
    },
}

#[derive(ClapArgs)]
#[command(group(ArgGroup::new("actor_source").required(true).multiple(false).args(["actor_config", "receipt"])))]
struct LifecycleArguments {
    /// Owner-private role-fixed Taker actor configuration.
    #[arg(long, value_name = "PRIVATE_JSON")]
    actor_config: Option<PathBuf>,
    /// Owner-private acceptance receipt selecting the exact Taker actor.
    #[arg(long, value_name = "PRIVATE_JSON")]
    receipt: Option<PathBuf>,
}

#[derive(Clone, Copy, ValueEnum)]
enum PairArgument {
    Bitcoin,
    Monero,
    Zcash,
}

impl From<PairArgument> for Pair {
    fn from(value: PairArgument) -> Self {
        match value {
            PairArgument::Bitcoin => Self::Bitcoin,
            PairArgument::Monero => Self::Monero,
            PairArgument::Zcash => Self::Zcash,
        }
    }
}

#[derive(Clone, Copy, ValueEnum)]
enum DirectionArgument {
    TakerSellsForeign,
    TakerSellsLez,
}

impl From<DirectionArgument> for SwapDirection {
    fn from(value: DirectionArgument) -> Self {
        match value {
            DirectionArgument::TakerSellsForeign => Self::TakerSellsForeign,
            DirectionArgument::TakerSellsLez => Self::TakerSellsLez,
        }
    }
}

#[derive(Serialize)]
struct DiscoveryOutput<'a> {
    schema_version: u16,
    offers: Vec<OfferView<'a>>,
}

#[derive(Serialize)]
struct OfferView<'a> {
    offer: &'a lez_swap_store::MakerOfferV1,
    maker_public_key: String,
    signed_envelope_sha256: String,
}
#[derive(Serialize)]
struct BtcPlanOutput {
    schema_version: u16,
    offer_id: String,
    reservation_id: String,
    signed_envelope_sha256: String,
    swap_id: String,
    foreign_units: u64,
    lez_units: u128,
    private_material_disclosed: bool,
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    if let Err(error) = execute().await {
        // With its causes: "connect local RPC socket …: Permission denied".
        eprintln!("{error:#}");
        std::process::exit(2);
    }
}

#[allow(clippy::too_many_lines)] // Central CLI dispatch validates every mutually exclusive mode.
async fn execute() -> anyhow::Result<()> {
    let mut arguments = Arguments::parse();
    if let Some(command) = arguments.command.take() {
        return execute_lifecycle(command, &arguments.socket).await;
    }
    anyhow::ensure!(
        arguments.direction.is_none() || arguments.pair.is_some(),
        "--direction requires --pair"
    );
    let maker_public_key = arguments
        .maker_public_key
        .as_deref()
        .context("discovery requires --maker-public-key")?;
    let expected_maker = PublicKey::from_str(maker_public_key)
        .map_err(|_| anyhow::anyhow!("maker public key is invalid"))?;
    let delivery_directory = arguments.delivery_directory.as_deref();
    let now_unix_seconds = arguments
        .now_unix_seconds
        .context("discovery requires --now-unix-seconds")?;
    let btc_take_requested = btc_take_was_requested(&arguments);
    let zec_take_requested = zec_take_was_requested(&arguments);
    let xmr_take_requested = xmr_take_was_requested(&arguments);
    let btc_plan_requested = arguments.plan_btc_offer.is_some();
    ensure!(
        usize::from(btc_take_requested)
            + usize::from(zec_take_requested)
            + usize::from(xmr_take_requested)
            <= 1,
        "exactly one BTC, XMR, or ZEC acceptance may be requested"
    );
    ensure!(
        usize::from(btc_plan_requested)
            + usize::from(btc_take_requested || zec_take_requested || xmr_take_requested)
            <= 1,
        "planning and acceptance operations are mutually exclusive"
    );
    if btc_plan_requested {
        return execute_btc_plan(
            &arguments,
            &expected_maker,
            delivery_directory.context("BTC planning requires --delivery-directory")?,
            now_unix_seconds,
        )
        .await;
    }
    if btc_take_requested {
        return execute_btc_take(
            &arguments,
            &expected_maker,
            delivery_directory.context("BTC acceptance requires --delivery-directory")?,
            now_unix_seconds,
        )
        .await;
    }
    #[cfg(feature = "pair-xmr")]
    {
        if xmr_take_requested {
            return execute_xmr_take(
                &arguments,
                &expected_maker,
                delivery_directory,
                now_unix_seconds,
            )
            .await;
        }
    }
    #[cfg(feature = "pair-zec")]
    {
        if zec_take_requested || shared_take_was_requested(&arguments) {
            return execute_zec_take(
                &arguments,
                &expected_maker,
                delivery_directory.context("ZEC acceptance requires --delivery-directory")?,
                now_unix_seconds,
            )
            .await;
        }
    }
    #[cfg(not(feature = "pair-zec"))]
    ensure!(
        !shared_take_was_requested(&arguments),
        "ZEC acceptance is not available in this build"
    );
    let delivery_directory =
        delivery_directory.context("discovery requires --delivery-directory")?;
    let delivery = RunLocalDelivery::subscriber(delivery_directory.to_path_buf(), expected_maker)?;
    let query = match arguments.pair {
        Some(pair) => DeliveryOfferQueryV1::for_route(
            MakerRouteV1::new(
                pair.into(),
                arguments
                    .direction
                    .unwrap_or(DirectionArgument::TakerSellsForeign)
                    .into(),
            )?,
            now_unix_seconds,
        ),
        None => DeliveryOfferQueryV1::all(now_unix_seconds),
    };
    let offers = delivery.discover(&query).await?;
    let output = DiscoveryOutput {
        schema_version: 1,
        offers: offers
            .iter()
            .map(|offer| OfferView {
                offer: offer.offer(),
                maker_public_key: hex::encode(offer.maker_identity()),
                signed_envelope_sha256: hex::encode(offer.commitment()),
            })
            .collect(),
    };
    println!("{}", serde_json::to_string(&output)?);
    Ok(())
}

#[cfg(feature = "pair-zec")]
async fn execute_zec_take(
    arguments: &Arguments,
    expected_maker: &PublicKey,
    delivery_directory: &std::path::Path,
    now_unix_seconds: u64,
) -> anyhow::Result<()> {
    ensure!(
        arguments
            .pair
            .is_none_or(|pair| matches!(pair, PairArgument::Zcash)),
        "ZEC acceptance supports only zcash"
    );
    let direction: SwapDirection = arguments
        .direction
        .unwrap_or(DirectionArgument::TakerSellsLez)
        .into();
    let agreement_output_file = required_path(
        arguments.agreement_output_file.as_deref(),
        "--agreement-output-file",
    )?;
    let agreement_is_durable = match std::fs::symlink_metadata(agreement_output_file) {
        Ok(_) => true,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => return Err(error).context("inspect persisted ZEC agreement"),
    };
    let delivery = if agreement_is_durable {
        None
    } else {
        Some(RunLocalDelivery::subscriber(
            delivery_directory.to_path_buf(),
            expected_maker.to_owned(),
        )?)
    };
    let output = take_zec(ZecTakeInput {
        delivery: delivery.as_ref(),
        expected_maker,
        now_unix_seconds,
        direction,
        offer_id: arguments
            .accept_zec_offer
            .as_deref()
            .context("ZEC acceptance requires --accept-zec-offer")?,
        chat_socket: required_path(arguments.chat_socket.as_deref(), "--chat-socket")?,
        reservation_id: arguments
            .reservation_id
            .as_deref()
            .context("ZEC acceptance requires --reservation-id")?,
        foreign_units: arguments
            .foreign_units
            .context("ZEC acceptance requires --foreign-units")?,
        unsigned_draft_file: required_path(
            arguments.unsigned_draft_file.as_deref(),
            "--unsigned-draft-file",
        )?,
        taker_signing_key_file: required_path(
            arguments.taker_signing_key_file.as_deref(),
            "--taker-signing-key-file",
        )?,
        agreement_output_file,
        source_taker_config_file: required_path(
            arguments.zec_source_taker_config.as_deref(),
            "--zec-source-taker-config",
        )?,
        taker_actor_root: required_path(
            arguments.zec_taker_actor_root.as_deref(),
            "--zec-taker-actor-root",
        )?,
        acceptance_receipt_file: required_path(
            arguments.zec_acceptance_receipt.as_deref(),
            "--zec-acceptance-receipt",
        )?,
    })
    .await?;
    println!("{}", serde_json::to_string(&output)?);
    Ok(())
}

async fn execute_btc_take(
    arguments: &Arguments,
    expected_maker: &PublicKey,
    delivery_directory: &std::path::Path,
    now_unix_seconds: u64,
) -> anyhow::Result<()> {
    ensure!(
        arguments
            .pair
            .is_none_or(|pair| matches!(pair, PairArgument::Bitcoin)),
        "BTC acceptance supports only bitcoin"
    );
    let direction = arguments
        .direction
        .unwrap_or(DirectionArgument::TakerSellsForeign);
    let agreement_output_file = required_btc_path(
        arguments.agreement_output_file.as_deref(),
        "--agreement-output-file",
    )?;
    let agreement_is_durable = match std::fs::symlink_metadata(agreement_output_file) {
        Ok(_) => true,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => return Err(error).context("inspect persisted BTC agreement"),
    };
    let delivery = if agreement_is_durable {
        None
    } else {
        Some(RunLocalDelivery::subscriber(
            delivery_directory.to_path_buf(),
            expected_maker.to_owned(),
        )?)
    };
    let contribution_files = arguments
        .maker_contribution_file
        .as_deref()
        .zip(arguments.taker_contribution_file.as_deref());
    let role_root = if contribution_files.is_some() {
        ensure!(
            arguments.btc_source_taker_config.is_none()
                && arguments.btc_taker_actor_root.is_none()
                && arguments.btc_acceptance_receipt.is_none(),
            "BTC Chat v2 role acceptance does not accept fixture actor authority"
        );
        Some(required_btc_path(
            arguments.btc_role_root.as_deref(),
            "--btc-role-root",
        )?)
    } else {
        ensure!(
            arguments.btc_role_root.is_none(),
            "--btc-role-root requires contribution-bound BTC Chat v2"
        );
        None
    };
    let output = take_btc(BtcTakeInput {
        direction: direction.into(),
        delivery: delivery.as_ref(),
        now_unix_seconds,
        offer_id: arguments
            .accept_btc_offer
            .as_deref()
            .context("BTC acceptance requires --accept-btc-offer")?,
        chat_socket: required_btc_path(arguments.chat_socket.as_deref(), "--chat-socket")?,
        reservation_id: arguments
            .reservation_id
            .as_deref()
            .context("BTC acceptance requires --reservation-id")?,
        foreign_units: arguments
            .foreign_units
            .context("BTC acceptance requires --foreign-units")?,
        unsigned_draft_file: required_btc_path(
            arguments.unsigned_draft_file.as_deref(),
            "--unsigned-draft-file",
        )?,
        contribution_files,
        role_root,
        taker_signing_key_file: required_btc_path(
            arguments.taker_signing_key_file.as_deref(),
            "--taker-signing-key-file",
        )?,
        agreement_output_file,
        source_taker_config_file: arguments.btc_source_taker_config.as_deref(),
        taker_actor_root: arguments.btc_taker_actor_root.as_deref(),
        acceptance_receipt_file: arguments.btc_acceptance_receipt.as_deref(),
    })
    .await?;
    println!("{}", serde_json::to_string(&output)?);
    Ok(())
}

#[cfg(feature = "pair-xmr")]
async fn execute_xmr_take(
    arguments: &Arguments,
    expected_maker: &PublicKey,
    delivery_directory: Option<&std::path::Path>,
    now_unix_seconds: u64,
) -> anyhow::Result<()> {
    ensure!(
        arguments
            .pair
            .is_none_or(|pair| matches!(pair, PairArgument::Monero))
            && arguments
                .direction
                .is_none_or(|direction| matches!(direction, DirectionArgument::TakerSellsLez)),
        "M5 XMR acceptance supports only monero/taker-sells-lez"
    );
    let actor_root = required_xmr_path(
        arguments.xmr_taker_actor_root.as_deref(),
        "--xmr-taker-actor-root",
    )?;
    let durable_actor = xmr_actor_bundle_is_durable(actor_root)?;
    let delivery = if durable_actor {
        None
    } else {
        Some(RunLocalDelivery::subscriber(
            delivery_directory
                .context("fresh XMR acceptance requires --delivery-directory")?
                .to_path_buf(),
            expected_maker.to_owned(),
        )?)
    };
    let effect = match (
        arguments.xmr_effect_authority_file.as_deref(),
        arguments.xmr_effect_manifest_file.as_deref(),
        arguments.xmr_workflow_journal.as_deref(),
        arguments.xmr_run_id.as_deref(),
    ) {
        (None, None, None, None) => None,
        (
            Some(effect_authority_file),
            Some(effect_manifest_file),
            Some(workflow_journal),
            Some(run_id),
        ) => Some(XmrEffectTakeInput {
            effect_authority_file,
            effect_manifest_file,
            workflow_journal,
            run_id,
        }),
        _ => anyhow::bail!(
            "effect-capable XMR acceptance requires --xmr-effect-authority-file, --xmr-effect-manifest-file, --xmr-workflow-journal, and --xmr-run-id together"
        ),
    };
    let output = take_xmr(XmrTakeInput {
        delivery: delivery.as_ref(),
        now_unix_seconds,
        offer_id: arguments
            .accept_xmr_offer
            .as_deref()
            .context("XMR acceptance requires --accept-xmr-offer")?,
        chat_socket: required_xmr_path(arguments.chat_socket.as_deref(), "--chat-socket")?,
        reservation_id: arguments
            .reservation_id
            .as_deref()
            .context("XMR acceptance requires --reservation-id")?,
        foreign_units: arguments
            .foreign_units
            .context("XMR acceptance requires --foreign-units")?,
        stage_a_file: required_xmr_path(
            arguments.xmr_stage_a_file.as_deref(),
            "--xmr-stage-a-file",
        )?,
        activation_file: required_xmr_path(
            arguments.xmr_activation_file.as_deref(),
            "--xmr-activation-file",
        )?,
        source_taker_root: required_xmr_path(
            arguments.xmr_source_taker_root.as_deref(),
            "--xmr-source-taker-root",
        )?,
        taker_public_packet: required_xmr_path(
            arguments.xmr_taker_public_packet.as_deref(),
            "--xmr-taker-public-packet",
        )?,
        maker_public_packet: required_xmr_path(
            arguments.xmr_maker_public_packet.as_deref(),
            "--xmr-maker-public-packet",
        )?,
        taker_role_journal: required_xmr_path(
            arguments.xmr_taker_role_journal.as_deref(),
            "--xmr-taker-role-journal",
        )?,
        taker_actor_root: actor_root,
        acceptance_receipt_file: required_xmr_path(
            arguments.xmr_acceptance_receipt.as_deref(),
            "--xmr-acceptance-receipt",
        )?,
        effect,
    })
    .await?;
    println!("{}", serde_json::to_string(&output)?);
    Ok(())
}

#[derive(Clone, Copy)]
enum LifecycleAction {
    Monitor,
    Claim,
    Refund,
}
async fn execute_btc_plan(
    arguments: &Arguments,
    expected_maker: &PublicKey,
    delivery_directory: &std::path::Path,
    now_unix_seconds: u64,
) -> anyhow::Result<()> {
    ensure!(
        arguments
            .pair
            .is_none_or(|pair| matches!(pair, PairArgument::Bitcoin)),
        "BTC planning supports only bitcoin"
    );
    ensure!(
        arguments.chat_socket.is_none()
            && arguments.unsigned_draft_file.is_none()
            && arguments.maker_contribution_file.is_none()
            && arguments.taker_contribution_file.is_none()
            && arguments.btc_role_root.is_none()
            && arguments.taker_signing_key_file.is_none()
            && arguments.agreement_output_file.is_none()
            && !zec_actor_arguments_present(arguments)
            && arguments.btc_source_taker_config.is_none()
            && arguments.btc_taker_actor_root.is_none()
            && arguments.btc_acceptance_receipt.is_none(),
        "BTC planning accepts no Chat, signing, agreement, actor, or receipt authority"
    );
    let offer_id = arguments
        .plan_btc_offer
        .as_deref()
        .context("BTC planning requires --plan-btc-offer")?;
    let reservation_id = RequestId::new(
        arguments
            .reservation_id
            .as_deref()
            .context("BTC planning requires --reservation-id")?,
    )?;
    let foreign_units = arguments
        .foreign_units
        .context("BTC planning requires --foreign-units")?;
    ensure!(foreign_units > 0, "BTC principal must be nonzero");
    let direction = arguments
        .direction
        .unwrap_or(DirectionArgument::TakerSellsForeign);
    let route = MakerRouteV1::new(Pair::Bitcoin, direction.into())?;
    let delivery =
        RunLocalDelivery::subscriber(delivery_directory.to_path_buf(), expected_maker.to_owned())?;
    let selected = delivery
        .discover(&DeliveryOfferQueryV1::for_route(route, now_unix_seconds))
        .await?
        .into_iter()
        .find(|candidate| candidate.offer().id().as_str() == offer_id)
        .context("selected BTC offer is unavailable, expired, or not authentic")?;
    let lez_units = selected.offer().quote_foreign_amount(foreign_units)?;
    let commitment = selected.commitment();
    let output = BtcPlanOutput {
        schema_version: 1,
        offer_id: offer_id.to_owned(),
        reservation_id: reservation_id.as_str().to_owned(),
        signed_envelope_sha256: hex::encode(commitment),
        swap_id: hex::encode(maker_btc_chat_swap_id(&commitment, &reservation_id)),
        foreign_units,
        lez_units,
        private_material_disclosed: false,
    };
    println!("{}", serde_json::to_string(&output)?);
    Ok(())
}

enum LoadedTakerActor {
    #[cfg(feature = "pair-zec")]
    Zec(Box<ActorConfig>),
    Btc(Box<BtcActorConfig>),
    #[cfg(feature = "pair-xmr")]
    XmrMonitor(Box<XmrTakerReceiptSelector>),
    #[cfg(feature = "pair-xmr")]
    XmrEffect(Box<XmrTakerEffectReceiptSelector>),
}

#[derive(Serialize)]
struct BtcLifecycleOutput {
    pair: &'static str,
    #[serde(flatten)]
    output: btc_reference_actor::ActorCommandOutputV1,
}

#[cfg(feature = "pair-xmr")]
#[derive(Serialize)]
struct XmrTakerMonitorOutput {
    schema_version: u16,
    pair: &'static str,
    role: &'static str,
    state: &'static str,
    phase: &'static str,
    claim_session: &'static str,
    refund_session: &'static str,
}

#[cfg(feature = "pair-xmr")]
#[derive(Serialize)]
struct XmrTakerEffectMonitorOutput<'a> {
    schema_version: u16,
    pair: &'static str,
    role: &'static str,
    state: &'static str,
    phase: &'static str,
    run_id: &'a str,
    effect_authority: &'static str,
}

#[cfg(feature = "pair-xmr")]
#[derive(Serialize)]
struct XmrTakerEffectActionOutput<'a> {
    schema_version: u16,
    pair: &'static str,
    role: &'static str,
    action: &'static str,
    step: &'static str,
    state: &'static str,
    run_id: &'a str,
    tool_plan_identity_sha256: String,
    chain_effect_finalized: bool,
}

async fn execute_lifecycle(
    command: LifecycleCommand,
    socket: &std::path::Path,
) -> anyhow::Result<()> {
    match command {
        LifecycleCommand::Health => execute_taker_health(socket).await,
        LifecycleCommand::Start => execute_taker_service_action(NodeServiceAction::Start),
        LifecycleCommand::Stop => execute_taker_service_action(NodeServiceAction::Stop),
        LifecycleCommand::Monitor(arguments) => {
            execute_actor_lifecycle(&arguments, LifecycleAction::Monitor).await
        }
        LifecycleCommand::Claim(arguments) => {
            execute_actor_lifecycle(&arguments, LifecycleAction::Claim).await
        }
        LifecycleCommand::Refund(arguments) => {
            execute_actor_lifecycle(&arguments, LifecycleAction::Refund).await
        }
        LifecycleCommand::Swap(command) => execute_taker_swap(command, socket).await,
        LifecycleCommand::Balances { zcash, monero } => {
            let output = print_taker_rpc(
                socket,
                "taker_wallet_balances_v1",
                balances_request(zcash, monero),
                NODE_READ_TIMEOUT,
            )
            .await?;
            if monero {
                eprintln!("{}", xmr_balance_words(output.get("monero")));
            }
            Ok(())
        }
    }
}

async fn execute_taker_swap(command: SwapCommand, socket: &std::path::Path) -> anyhow::Result<()> {
    let lock_swap_id = match &command {
        SwapCommand::Lock { swap_id } => Some(swap_id.clone()),
        _ => None,
    };
    let (method, parameters, timeout) = match command {
        SwapCommand::Offers { pair, direction } => {
            let route = match pair.zip(direction) {
                Some((pair, direction)) => Some(MakerRouteV1::new(pair.into(), direction.into())?),
                None => None,
            };
            (
                "taker_offer_list_v1",
                serde_json::json!({"schema_version": 1, "route": route}),
                NODE_READ_TIMEOUT,
            )
        }
        SwapCommand::Take {
            request_id,
            offer_id,
            maker_public_key,
            foreign_units,
            funding_transaction_hex,
        } => (
            "taker_swap_initiate_v1",
            take_request(
                socket,
                request_id,
                &offer_id,
                maker_public_key.as_deref(),
                foreign_units,
                funding_transaction_hex,
            )
            .await?,
            NODE_TAKE_TIMEOUT,
        ),
        SwapCommand::List => (
            "taker_swap_list_v1",
            serde_json::json!({"schema_version": 1}),
            NODE_READ_TIMEOUT,
        ),
        SwapCommand::Monitor { swap_id } => (
            "taker_swap_monitor_v1",
            serde_json::json!({"schema_version": 1, "swap_id": swap_id}),
            NODE_READ_TIMEOUT,
        ),
        SwapCommand::Lock { swap_id } => (
            "taker_swap_lock_v1",
            serde_json::json!({"schema_version": 1, "swap_id": swap_id}),
            NODE_LOCK_TIMEOUT,
        ),
        SwapCommand::Claim {
            swap_id,
            request_id,
            expected_generation,
        } => (
            "taker_swap_claim_v1",
            serde_json::json!({"schema_version": 1, "request_id": request_id,
                "swap_id": swap_id, "expected_generation": expected_generation}),
            NODE_ACTION_TIMEOUT,
        ),
        SwapCommand::Refund {
            swap_id,
            request_id,
            expected_generation,
        } => (
            "taker_swap_refund_v1",
            serde_json::json!({"schema_version": 1, "request_id": request_id,
                "swap_id": swap_id, "expected_generation": expected_generation}),
            NODE_ACTION_TIMEOUT,
        ),
    };
    let output = match print_taker_rpc(socket, method, parameters, timeout).await {
        Ok(output) => output,
        Err(error) => {
            return Err(match lock_swap_id {
                Some(swap_id) => explain_monero_lock(socket, &swap_id, error).await,
                None => error,
            });
        }
    };
    // The JSON on stdout stays the Node's answer; Monero rows are also told
    // in plain words on stderr.
    for words in xmr_words(method, output) {
        eprintln!("{words}");
    }
    Ok(())
}

/// The parameters of `taker_wallet_balances_v1`, naming only the roles asked for.
fn balances_request(zcash: bool, monero: bool) -> serde_json::Value {
    let mut request = serde_json::json!({"schema_version": 1});
    if zcash {
        request["zcash"] = true.into();
    }
    if monero {
        request["monero"] = true.into();
    }
    request
}

/// A refused `swap lock` of a Monero swap says why: there is nothing to send.
async fn explain_monero_lock(
    socket: &std::path::Path,
    swap_id: &str,
    error: anyhow::Error,
) -> anyhow::Error {
    let view: anyhow::Result<TakerSwapViewV1> = call_local_rpc_with_timeout(
        socket,
        "taker_swap_monitor_v1",
        &serde_json::json!({"schema_version": 1, "swap_id": swap_id}),
        NODE_READ_TIMEOUT,
    )
    .await;
    match view {
        Ok(view) if view.route.pair() == Pair::Monero => error.context(format!(
            "a Monero swap has no `swap lock`: the Taker Node locks your LEZ by itself \
             right after the take; follow it with `swap monitor --swap-id {swap_id}`"
        )),
        _ => error,
    }
}

/// The plain-words lines for the Monero rows of one `swap` answer.
fn xmr_words(method: &str, output: serde_json::Value) -> Vec<String> {
    match method {
        "taker_offer_list_v1" => serde_json::from_value::<TakerOfferListV1>(output)
            .map(|list| {
                list.offers
                    .iter()
                    .filter_map(|view| xmr_offer_words(&view.offer))
                    .collect()
            })
            .unwrap_or_default(),
        "taker_swap_list_v1" => serde_json::from_value::<TakerSwapListV1>(output)
            .map(|list| list.swaps.iter().filter_map(xmr_swap_words).collect())
            .unwrap_or_default(),
        "taker_swap_monitor_v1" => serde_json::from_value::<TakerSwapViewV1>(output)
            .ok()
            .as_ref()
            .and_then(xmr_swap_words)
            .into_iter()
            .collect(),
        "taker_swap_initiate_v1" => serde_json::from_value::<TakerInitiationCommitV1>(output)
            .ok()
            .and_then(|commit| xmr_swap_words(&commit.swap))
            .into_iter()
            .collect(),
        _ => Vec::new(),
    }
}

/// Piconero as XMR with all 12 decimals: `1.000000000001 XMR`.
fn xmr_amount(piconero: u64) -> String {
    const PICONERO_PER_XMR: u64 = 1_000_000_000_000;
    format!(
        "{}.{:012} XMR",
        piconero / PICONERO_PER_XMR,
        piconero % PICONERO_PER_XMR
    )
}

fn xmr_offer_words(offer: &lez_swap_store::MakerOfferV1) -> Option<String> {
    let bounds = offer.pair_configuration();
    if bounds.route().pair() != Pair::Monero {
        return None;
    }
    let price = offer.price();
    Some(format!(
        "offer {id}: Monero, you sell LEZ for {min} to {max} ({min_units} to {max_units} \
         piconero), {lez} LEZ units per {lot} ({lot_units} piconero); take with `swap take \
         --offer-id {id} --foreign-units <piconero> --request-id <new id>`",
        id = offer.id().as_str(),
        min = xmr_amount(bounds.minimum_foreign_units()),
        max = xmr_amount(bounds.maximum_foreign_units()),
        min_units = bounds.minimum_foreign_units(),
        max_units = bounds.maximum_foreign_units(),
        lez = price.lez_units_per_lot(),
        lot = xmr_amount(price.foreign_units_per_lot()),
        lot_units = price.foreign_units_per_lot(),
    ))
}

/// What a Monero swap's actor phase means for its Taker.
fn xmr_phase_words(phase: &str) -> Option<&'static str> {
    Some(match phase {
        "lez_locking" => "the Node is locking your LEZ (automatic, no `swap lock`)",
        "progress_unreadable" => {
            "the Node cannot read this swap's progress record and does not drive it"
        }
        "lez_lock_unconfirmed" => {
            "the funding cutoff passed before your LEZ lock was seen final: the Node keeps \
             looking for it, and refunds it from the refund time if it landed"
        }
        "lez_lock_window_closed" => {
            "expired: your LEZ was not locked before the Maker's funding cutoff; nothing of \
             yours is locked and this take is over"
        }
        "taker_lock_confirmed" => {
            "your LEZ is locked; waiting for the Maker's Monero and its 10 confirmations"
        }
        "both_legs_locked" => "both legs are locked: you can claim the Monero",
        "claim_authorizing" => "claiming: authorising the Maker's LEZ claim on LEZ (tag 14)",
        "awaiting_maker_claim" => {
            "claim authorised; waiting for the Maker to claim the LEZ (tag 15), which hands you \
             the Monero key"
        }
        "sweeping" => "the Maker claimed the LEZ; sweeping the Monero into your wallet",
        "completed" => "completed: the Monero is in your wallet",
        "refund_available" => {
            "the refund window is open: refund your LEZ (tag 16) before the punish time"
        }
        "refund_in_flight" => "your LEZ refund is sent; the Node sends it again until it is final",
        "refund_not_final" => {
            "your LEZ refund was sent and is not final at the punish time; the Node sends it \
             again until it is final, racing the Maker's punishment"
        }
        "refund_after_punish_time" => {
            "the punish time passed with no refund: your LEZ refund (tag 16) still lands until \
             the Maker's punishment (tag 17) does; refund now"
        }
        "refunded" => "refunded: your LEZ is back",
        "punished" => {
            "punished: the Maker's punishment (tag 17) landed before a refund; your LEZ is the \
             Maker's and the Monero stays locked"
        }
        _ => return None,
    })
}

/// Why a Monero swap needs its Taker, in plain words.
fn xmr_attention_words(reason: &str) -> Option<&'static str> {
    Some(match reason {
        "xmr_progress_unreadable" => {
            "the swap's progress record cannot be read: repair it from the file named in the \
             detail; a locked LEZ still needs its refund before the punish time"
        }
        "xmr_lez_lock_unconfirmed" => {
            "your LEZ lock may have landed after the window closed: the Node keeps looking"
        }
        "refund_window_closing" => {
            "the refund window is half over: refund now; from the punish time the Maker can \
             punish, and if its punishment lands first it takes your LEZ and the Monero stays \
             locked"
        }
        "xmr_maker_did_not_claim" => {
            "Maker did not claim before the refund time: refund before the punish time"
        }
        "xmr_refund_racing_punishment" => {
            "the punish time passed with no refund: refund now; your refund still lands until \
             the Maker's punishment does, and whichever lands first takes the LEZ"
        }
        "xmr_claim_sweep_in_doubt" => {
            "the Monero sweep was started and not recorded, so it is never resent: recover it \
             by hand from the wallet file named in the detail"
        }
        "xmr_refund_not_final_by_punish_time" => {
            "your refund did not land before the punish time: the Node sends it again until it \
             is final; if the Maker's punishment lands first, it takes your LEZ"
        }
        "xmr_maker_claim_scan_failing" => {
            "the Node cannot look for the Maker's claim: if the Maker claimed before the \
             refund time, the Monero is yours to sweep once the look works again"
        }
        _ => return None,
    })
}

fn xmr_swap_words(view: &TakerSwapViewV1) -> Option<String> {
    use std::fmt::Write as _;
    if view.route.pair() != Pair::Monero {
        return None;
    }
    let state = serde_json::to_value(view.state)
        .ok()
        .and_then(|state| state.as_str().map(str::to_owned))
        .unwrap_or_default();
    let phase = view.actor_phase.as_deref().map_or_else(
        || format!("state {state}"),
        |phase| xmr_phase_words(phase).map_or_else(|| phase.to_owned(), str::to_owned),
    );
    let id = view.swap_id.as_str();
    // The network beside the amount; on Stagenet with its real waits.
    let network = match view.monero_network.as_deref() {
        Some("stagenet") => " on Stagenet",
        Some("regtest") => " on the devnet's regtest",
        _ => "",
    };
    let mut words = format!(
        "swap {id}: Monero{network}, {} for {} LEZ units: {phase}",
        xmr_amount(view.foreign_units),
        view.lez_units
    );
    if view.monero_network.as_deref() == Some("stagenet")
        && matches!(
            view.actor_phase.as_deref(),
            Some("taker_lock_confirmed" | "sweeping")
        )
    {
        words.push_str(
            "\n  wait: Stagenet's blocks come every 2 minutes; 10 confirmations take about 20 to 30 minutes",
        );
    }
    if let Some(reason) = view.attention_reason.as_deref() {
        let reason = xmr_attention_words(reason).unwrap_or(reason);
        words.push_str("\n  needs you: ");
        words.push_str(reason);
    }
    if let Some(detail) = view.status_detail.as_deref() {
        words.push_str("\n  detail: ");
        words.push_str(detail);
    }
    if let Some(action) = view.available_action {
        let action = match action {
            TakerTerminalActionV1::Claim => "claim",
            TakerTerminalActionV1::Refund => "refund",
        };
        let _ = write!(
            words,
            "\n  next: swap {action} --swap-id {id} --request-id <new id> \
             --expected-generation {}",
            view.progress_generation
        );
    }
    Some(words)
}

/// The Monero role wallet of `taker_wallet_balances_v1 {monero:true}`.
fn xmr_balance_words(monero: Option<&serde_json::Value>) -> String {
    let Some(monero) = monero else {
        return "monero: this Taker Node has no Monero role".to_owned();
    };
    let piconero = |field: &str| monero[field].as_u64();
    match (
        monero["state"].as_str(),
        piconero("balance_piconero"),
        piconero("unlocked_piconero"),
    ) {
        (Some("available"), Some(balance), Some(unlocked)) => format!(
            "monero: {} ({balance} piconero), unlocked {} ({unlocked} piconero), \
             address {}, monerod height {}",
            xmr_amount(balance),
            xmr_amount(unlocked),
            monero["address"].as_str().unwrap_or("?"),
            monero["daemon_height"],
        ),
        _ => "monero: unavailable (the role's wallet-rpc or monerod did not answer)".to_owned(),
    }
}

/// The listed offer `offer_id` names (`key` gives a row's offer id and its
/// Maker's identity in hex). Offers of two Makers may share an id, and the
/// take carries the chosen row's Maker identity, envelope digest and price:
/// with more than one, the Maker must be named, never the first row taken.
fn select_offer<T>(
    rows: impl IntoIterator<Item = T>,
    offer_id: &str,
    maker: Option<&str>,
    key: impl Fn(&T) -> (String, String),
) -> anyhow::Result<T> {
    let mut matching: Vec<T> = rows
        .into_iter()
        .filter(|row| {
            let (id, identity) = key(row);
            id == offer_id && maker.is_none_or(|maker| identity.eq_ignore_ascii_case(maker))
        })
        .collect();
    match matching.len() {
        0 => anyhow::bail!(
            "the Taker Node lists no live offer {offer_id}{}",
            maker.map_or_else(String::new, |maker| format!(" from Maker {maker}"))
        ),
        1 => Ok(matching.remove(0)),
        count => anyhow::bail!(
            "{count} Makers list an offer {offer_id}: name the one you reviewed with \
             --maker-public-key (swap offers shows each offer's Maker)"
        ),
    }
}

/// The initiate request for one offer as the Node lists it.
async fn take_request(
    socket: &std::path::Path,
    request_id: String,
    offer_id: &str,
    maker_public_key: Option<&str>,
    foreign_units: u64,
    funding_transaction_hex: Option<String>,
) -> anyhow::Result<serde_json::Value> {
    // The reviewed facts are the Node's own authenticated listing of
    // the offer, as the Taker desk takes them.
    let offers: TakerOfferListV1 = call_local_rpc(
        socket,
        "taker_offer_list_v1",
        &TakerOfferListRequestV1 {
            schema_version: 1,
            route: None,
        },
    )
    .await?;
    let view = select_offer(offers.offers, offer_id, maker_public_key, |view| {
        (
            view.offer.id().as_str().to_owned(),
            hex::encode(view.maker_identity.as_bytes()),
        )
    })?;
    let offer = &view.offer;
    let expected_lez_units = offer.quote_foreign_amount(foreign_units).map_err(|error| {
        anyhow::anyhow!(
            "offer {offer_id} cannot take {foreign_units} foreign units: {error} \
                 (bounds {}..={}, {} LEZ units per {} foreign units)",
            offer.pair_configuration().minimum_foreign_units(),
            offer.pair_configuration().maximum_foreign_units(),
            offer.price().lez_units_per_lot(),
            offer.price().foreign_units_per_lot(),
        )
    })?;
    let request = TakerSwapInitiateRequestV1 {
        schema_version: 1,
        request_id: RequestId::new(request_id)?,
        offer_id: offer.id().clone(),
        route: offer.pair_configuration().route(),
        maker_identity: view.maker_identity,
        signed_envelope_sha256: view.signed_envelope_sha256,
        foreign_units,
        expected_lez_units,
        logos_offer_announcement_base64: None,
        funding_transaction_hex: funding_transaction_hex.map(Into::into),
    };
    serde_json::to_value(request).map_err(Into::into)
}

async fn print_taker_rpc(
    socket: &std::path::Path,
    method: &str,
    parameters: serde_json::Value,
    timeout: std::time::Duration,
) -> anyhow::Result<serde_json::Value> {
    let output: serde_json::Value =
        match call_local_rpc_with_timeout(socket, method, &parameters, timeout).await {
            Err(error) if error.is::<LocalRpcTimeout>() => anyhow::bail!(
                "{error}. The Node stopped the call when the CLI disconnected or may still \
                 finish it; check with `swap monitor`/`swap list`. Repeating the same command \
                 is safe: the same --request-id replays or resumes a take, claim or refund, \
                 and a lock repeats as the swap's one recorded lock."
            ),
            result => result?,
        };
    println!("{}", serde_json::to_string(&output)?);
    Ok(output)
}

async fn execute_taker_health(socket: &std::path::Path) -> anyhow::Result<()> {
    let output: serde_json::Value = call_local_rpc(
        socket,
        "taker_health",
        &serde_json::json!({"schema_version": 1}),
    )
    .await?;
    println!("{}", serde_json::to_string(&output)?);
    Ok(())
}

fn execute_taker_service_action(action: NodeServiceAction) -> anyhow::Result<()> {
    println!(
        "{}",
        serde_json::to_string(&control_taker_service(action)?)?
    );
    Ok(())
}

async fn execute_actor_lifecycle(
    arguments: &LifecycleArguments,
    action: LifecycleAction,
) -> anyhow::Result<()> {
    match load_taker_actor(arguments)? {
        #[cfg(feature = "pair-zec")]
        LoadedTakerActor::Zec(config) => execute_zec_lifecycle(&config, action).await,
        LoadedTakerActor::Btc(config) => execute_btc_lifecycle(&config, action).await,
        #[cfg(feature = "pair-xmr")]
        LoadedTakerActor::XmrMonitor(selector) => execute_xmr_lifecycle(&selector, action),
        #[cfg(feature = "pair-xmr")]
        LoadedTakerActor::XmrEffect(selector) => execute_xmr_effect_lifecycle(&selector, action),
    }
}

fn load_taker_actor(arguments: &LifecycleArguments) -> anyhow::Result<LoadedTakerActor> {
    // Every compiled pair tries the source; exactly one must recognise it.
    let mut candidates = Vec::new();
    match (arguments.actor_config.as_ref(), arguments.receipt.as_ref()) {
        (Some(path), None) => {
            #[cfg(feature = "pair-zec")]
            if let Ok(config) = ActorConfig::load_private(path) {
                candidates.push(LoadedTakerActor::Zec(Box::new(config)));
            }
            if let Ok(config) = BtcActorConfig::load_private(path) {
                candidates.push(LoadedTakerActor::Btc(Box::new(config)));
            }
            ensure!(
                candidates.len() == 1,
                "Taker actor configuration is unavailable or ambiguous"
            );
        }
        (None, Some(path)) => {
            #[cfg(feature = "pair-zec")]
            if let Ok(config) = load_taker_actor_from_receipt(path) {
                candidates.push(LoadedTakerActor::Zec(Box::new(config)));
            }
            if let Ok(config) = load_btc_taker_actor_from_receipt(path) {
                candidates.push(LoadedTakerActor::Btc(Box::new(config)));
            }
            #[cfg(feature = "pair-xmr")]
            {
                if let Ok(selector) = load_xmr_taker_receipt_selector(path) {
                    candidates.push(LoadedTakerActor::XmrMonitor(Box::new(selector)));
                }
                if let Ok(selector) = load_xmr_taker_effect_receipt_selector(path) {
                    candidates.push(LoadedTakerActor::XmrEffect(Box::new(selector)));
                }
            }
            ensure!(
                candidates.len() == 1,
                "Taker acceptance receipt is unavailable or ambiguous"
            );
        }
        _ => {
            return Err(anyhow::anyhow!(
                "exactly one Taker actor source is required"
            ));
        }
    }
    candidates
        .pop()
        .context("Taker actor source is unavailable")
}

#[cfg(feature = "pair-zec")]
async fn execute_zec_lifecycle(
    config: &ActorConfig,
    action: LifecycleAction,
) -> anyhow::Result<()> {
    ensure!(
        config.role() == ActorRole::Taker,
        "Taker actor configuration has the wrong role"
    );
    let _held_lock = ActorHeldLock::acquire_for(config.swap_id(), config.role_state_db())
        .map_err(|_| anyhow::anyhow!("Taker actor is already running or unsafe"))?;
    let command = match action {
        LifecycleAction::Monitor => ZecActorCommand::Status,
        LifecycleAction::Claim => ZecActorCommand::Claim,
        LifecycleAction::Refund => ZecActorCommand::Recover,
    };
    let output = execute_actor_command(config, command)
        .await
        .map_err(|_| anyhow::anyhow!("Taker lifecycle command failed"))?;
    println!("{}", serde_json::to_string(&output)?);
    Ok(())
}

async fn execute_btc_lifecycle(
    config: &BtcActorConfig,
    action: LifecycleAction,
) -> anyhow::Result<()> {
    ensure!(
        config.role() == BtcActorRole::Taker,
        "BTC Taker actor configuration has the wrong role"
    );
    let swap_id = config
        .supervised_swap_id()
        .map_err(|_| anyhow::anyhow!("BTC Taker actor agreement is unavailable"))?;
    let _held_lock = ActorHeldLock::acquire_for(&swap_id, config.state_db())
        .map_err(|_| anyhow::anyhow!("BTC Taker actor is already running or unsafe"))?;
    let command = match action {
        LifecycleAction::Monitor => BtcActorCommand::Status,
        LifecycleAction::Claim => BtcActorCommand::Drive,
        LifecycleAction::Refund => BtcActorCommand::Recover,
    };
    let output = execute_btc_actor_command(config, command)
        .await
        .map_err(|_| anyhow::anyhow!("BTC Taker lifecycle command failed"))?;
    println!(
        "{}",
        serde_json::to_string(&BtcLifecycleOutput {
            pair: "bitcoin",
            output
        })?
    );
    Ok(())
}

#[cfg(feature = "pair-xmr")]
fn execute_xmr_lifecycle(
    selector: &XmrTakerReceiptSelector,
    action: LifecycleAction,
) -> anyhow::Result<()> {
    let _held_lock = ActorHeldLock::acquire_for(selector.swap_id(), selector.state_database())
        .map_err(|_| anyhow::anyhow!("XMR Taker actor is already running or unsafe"))?;
    let authority = load_validated_xmr_taker_authority_bytes(selector.manifest_bytes())
        .map_err(|_| anyhow::anyhow!("XMR Taker actor authority is unavailable or unsafe"))?;
    ensure!(
        selector.receipt_matches(&authority),
        "receipt-bound XMR Taker actor semantics changed"
    );
    ensure!(
        matches!(action, LifecycleAction::Monitor),
        "XMR Taker claim and refund are not yet composed"
    );
    println!(
        "{}",
        serde_json::to_string(&XmrTakerMonitorOutput {
            schema_version: 1,
            pair: "monero",
            role: "taker",
            state: "active",
            phase: "application_activated",
            claim_session: "presignature_verified",
            refund_session: "presignature_verified",
        })?
    );
    Ok(())
}

#[cfg(feature = "pair-xmr")]
fn execute_xmr_effect_lifecycle(
    selector: &XmrTakerEffectReceiptSelector,
    action: LifecycleAction,
) -> anyhow::Result<()> {
    let state_lock = ActorHeldLock::acquire_for(selector.swap_id(), selector.state_database())
        .map_err(|_| anyhow::anyhow!("XMR Taker actor is already running or unsafe"))?;
    let workflow_lock = ActorHeldLock::acquire_for(selector.swap_id(), selector.workflow_journal())
        .map_err(|_| anyhow::anyhow!("XMR Taker workflow is already running or unsafe"))?;
    let execution = selector
        .validate_execution()
        .map_err(|_| anyhow::anyhow!("XMR Taker effect authority is unavailable or unsafe"))?;
    match action {
        LifecycleAction::Monitor => println!(
            "{}",
            serde_json::to_string(&XmrTakerEffectMonitorOutput {
                schema_version: 2,
                pair: "monero",
                role: "taker",
                state: "active",
                phase: "application_activated",
                run_id: selector.run_id(),
                effect_authority: "validated",
            })?
        ),
        LifecycleAction::Claim => {
            let step = select_xmr_taker_claim_step(&execution)?;
            execute_xmr_taker_effect(
                selector.run_id(),
                &execution,
                step,
                &state_lock,
                &workflow_lock,
            )?;
        }
        LifecycleAction::Refund => execute_xmr_taker_effect(
            selector.run_id(),
            &execution,
            XmrWorkflowStep::RefundLezTag16,
            &state_lock,
            &workflow_lock,
        )?,
    }
    Ok(())
}

#[cfg(feature = "pair-xmr")]
fn select_xmr_taker_claim_step(
    execution: &ValidatedXmrEffectExecutionV3,
) -> anyhow::Result<XmrWorkflowStep> {
    let workflow =
        SqliteXmrWorkflowJournal::open_existing(execution.effect_authority().workflow_journal())
            .map_err(|_| anyhow::anyhow!("XMR Taker workflow is unavailable or unsafe"))?;
    match workflow.step_revision(
        execution.workflow_identity(),
        XmrWorkflowStep::SweepMoneroClaim,
    ) {
        Ok(_) => Ok(XmrWorkflowStep::SweepMoneroClaim),
        Err(StoreError::MissingXmrWorkflowStep) => Ok(XmrWorkflowStep::AuthorizeLezTag14),
        Err(_) => Err(anyhow::anyhow!(
            "XMR Taker claim workflow step is unavailable or unsafe"
        )),
    }
}

#[cfg(feature = "pair-xmr")]
fn execute_xmr_taker_effect(
    run_id: &str,
    execution: &ValidatedXmrEffectExecutionV3,
    step: XmrWorkflowStep,
    state_lock: &ActorHeldLock,
    workflow_lock: &ActorHeldLock,
) -> anyhow::Result<()> {
    let (action, step_name) = match step {
        XmrWorkflowStep::AuthorizeLezTag14 => ("claim", "authorize_lez_tag14"),
        XmrWorkflowStep::SweepMoneroClaim => ("claim", "sweep_monero_claim"),
        XmrWorkflowStep::RefundLezTag16 => ("refund", "refund_lez_tag16"),
        _ => return Err(anyhow::anyhow!("XMR Taker effect step is unsupported")),
    };
    if step == XmrWorkflowStep::RefundLezTag16
        || (step == XmrWorkflowStep::AuthorizeLezTag14
            && execution.effect_authority().tag14_release().is_some())
    {
        execute_xmr_taker_preflight(execution, step, action, state_lock, workflow_lock)?;
    }
    let prepared = execution
        .prepare_effect_invocation(step, state_lock, workflow_lock)
        .map_err(|_| anyhow::anyhow!("XMR Taker effect route is unavailable or unsafe"))?;
    let (state, plan, finalized) = match prepared {
        XmrPreparedEffectInvocationV1::InvokeOnce {
            mut command,
            tool_plan_identity_sha256,
        } => {
            command
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            let Ok(mut child) = command.spawn() else {
                mark_xmr_effect_unknown(execution, step)?;
                return Err(anyhow::anyhow!("XMR Taker effect invocation is ambiguous"));
            };
            let status = match child.wait_timeout(Duration::from_secs(30)) {
                Ok(Some(status)) => status,
                Ok(None) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    mark_xmr_effect_unknown(execution, step)?;
                    return Err(anyhow::anyhow!("XMR Taker effect invocation timed out"));
                }
                Err(_) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    mark_xmr_effect_unknown(execution, step)?;
                    return Err(anyhow::anyhow!("XMR Taker effect invocation is ambiguous"));
                }
            };
            if !status.success() {
                mark_xmr_effect_unknown(execution, step)?;
                return Err(anyhow::anyhow!("XMR Taker effect invocation is ambiguous"));
            }
            #[cfg(not(feature = "test-crash-hooks"))]
            pause_xmr_taker_after_invoked(step);
            #[cfg(feature = "test-crash-hooks")]
            pause_xmr_taker_after_invoked(step)?;
            ("invoked_unreconciled", tool_plan_identity_sha256, false)
        }
        XmrPreparedEffectInvocationV1::ObserveOnly {
            tool_plan_identity_sha256,
        } => observe_xmr_taker_effect(
            execution,
            step,
            tool_plan_identity_sha256,
            state_lock,
            workflow_lock,
        )?,
        XmrPreparedEffectInvocationV1::Complete {
            tool_plan_identity_sha256,
        } => ("complete", tool_plan_identity_sha256, true),
    };
    println!(
        "{}",
        serde_json::to_string(&XmrTakerEffectActionOutput {
            schema_version: 3,
            pair: "monero",
            role: "taker",
            action,
            step: step_name,
            state,
            run_id,
            tool_plan_identity_sha256: hex::encode(plan),
            chain_effect_finalized: finalized,
        })?
    );
    Ok(())
}

#[cfg(all(feature = "pair-xmr", not(feature = "test-crash-hooks")))]
fn pause_xmr_taker_after_invoked(_step: XmrWorkflowStep) {}

#[cfg(feature = "test-crash-hooks")]
fn pause_xmr_taker_after_invoked(step: XmrWorkflowStep) -> anyhow::Result<()> {
    let Some(expected_step) = env::var_os("LEZ_TAKER_TEST_PAUSE_AFTER_INVOKED_STEP") else {
        return Ok(());
    };
    ensure!(
        expected_step == step.name(),
        "Taker test pause selected a different workflow step"
    );
    let marker = PathBuf::from(
        env::var_os("LEZ_TAKER_TEST_PAUSE_MARKER")
            .ok_or_else(|| anyhow::anyhow!("Taker test pause marker is unavailable"))?,
    );
    ensure!(marker.is_absolute(), "Taker test pause marker is unsafe");
    let parent = marker
        .parent()
        .ok_or_else(|| anyhow::anyhow!("Taker test pause marker is unsafe"))?;
    let parent_metadata = fs::symlink_metadata(parent)
        .map_err(|_| anyhow::anyhow!("Taker test pause marker parent is unavailable"))?;
    ensure!(
        parent_metadata.is_dir()
            && parent_metadata.permissions().mode().trailing_zeros() >= 6
            && parent_metadata.uid() == rustix::process::geteuid().as_raw()
            && fs::canonicalize(parent).ok().as_deref() == Some(parent),
        "Taker test pause marker parent is unsafe"
    );
    ensure!(
        matches!(fs::symlink_metadata(&marker), Err(error) if error.kind() == std::io::ErrorKind::NotFound),
        "Taker test pause marker is not create-new"
    );
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&marker)
        .map_err(|_| anyhow::anyhow!("Taker test pause marker could not be created"))?;
    serde_json::to_writer(
        &mut file,
        &serde_json::json!({
            "schema_version": 1,
            "state": "paused_after_invoked_before_stdout",
            "step": step.name(),
            "process_id": std::process::id()
        }),
    )?;
    file.write_all(b"\n")?;
    file.sync_all()?;
    loop {
        thread::park();
    }
}

#[cfg(feature = "pair-xmr")]
fn execute_xmr_taker_preflight(
    execution: &ValidatedXmrEffectExecutionV3,
    step: XmrWorkflowStep,
    action: &'static str,
    state_lock: &ActorHeldLock,
    workflow_lock: &ActorHeldLock,
) -> anyhow::Result<()> {
    let Some(mut command) = execution
        .prepare_effect_preflight(step, state_lock, workflow_lock)
        .map_err(|_| anyhow::anyhow!("XMR Taker effect route is unavailable or unsafe"))?
    else {
        return Ok(());
    };
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = command
        .spawn()
        .map_err(|_| anyhow::anyhow!("XMR Taker {action} preflight is unavailable"))?;
    let status = match child.wait_timeout(Duration::from_secs(30)) {
        Ok(Some(status)) => status,
        Ok(None) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(anyhow::anyhow!("XMR Taker {action} preflight timed out"));
        }
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(anyhow::anyhow!(
                "XMR Taker {action} preflight is unavailable"
            ));
        }
    };
    ensure!(
        status.success(),
        "XMR Taker {action} is not yet eligible or its preflight failed"
    );
    Ok(())
}

#[cfg(feature = "pair-xmr")]
fn observe_xmr_taker_effect(
    execution: &ValidatedXmrEffectExecutionV3,
    step: XmrWorkflowStep,
    expected_plan: [u8; 32],
    state_lock: &ActorHeldLock,
    workflow_lock: &ActorHeldLock,
) -> anyhow::Result<(&'static str, [u8; 32], bool)> {
    let prepared = execution
        .prepare_effect_observation(step, state_lock, workflow_lock)
        .map_err(|_| anyhow::anyhow!("XMR Taker effect observation is unavailable or unsafe"))?;
    let (mut command, plan, source) = prepared.into_parts();
    ensure!(
        plan == expected_plan,
        "XMR Taker effect observation plan changed"
    );
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = command
        .spawn()
        .map_err(|_| anyhow::anyhow!("XMR Taker effect observation is unavailable"))?;
    let Some(mut stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(anyhow::anyhow!(
            "XMR Taker effect observer output is unavailable"
        ));
    };
    let status = match child.wait_timeout(XMR_EFFECT_OBSERVATION_TIMEOUT) {
        Ok(Some(status)) => status,
        Ok(None) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(anyhow::anyhow!("XMR Taker effect observation timed out"));
        }
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(anyhow::anyhow!(
                "XMR Taker effect observation is unavailable"
            ));
        }
    };
    ensure!(
        status.success(),
        "XMR Taker effect observation is unavailable"
    );
    let mut bytes = Vec::new();
    stdout
        .by_ref()
        .take((XMR_EFFECT_OBSERVER_RESULT_MAX_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .context("read XMR Taker effect observation")?;
    ensure!(
        bytes.len() <= XMR_EFFECT_OBSERVER_RESULT_MAX_BYTES,
        "XMR Taker effect observation is oversized"
    );
    let result = parse_xmr_effect_observer_result_v1(&bytes, step)
        .map_err(|_| anyhow::anyhow!("XMR Taker effect observation is invalid"))?;
    match result.state() {
        XmrEffectObserverStateV1::Pending => Ok(("observe_only", plan, false)),
        XmrEffectObserverStateV1::Finalized => {
            let evidence = result
                .effect_evidence_sha256()
                .context("finalized XMR Taker effect lacks evidence")?;
            let reconciliation = XmrWorkflowReconciliationV2::new(evidence, plan, source)
                .map_err(|_| anyhow::anyhow!("XMR Taker effect evidence is invalid"))?;
            let mut workflow = SqliteXmrWorkflowJournal::open_existing(
                execution.effect_authority().workflow_journal(),
            )
            .map_err(|_| anyhow::anyhow!("XMR Taker workflow recovery is unavailable"))?;
            workflow
                .validate_initialized(execution.workflow_identity())
                .map_err(|_| anyhow::anyhow!("XMR Taker workflow recovery identity changed"))?;
            workflow
                .reconcile_succeeded(execution.workflow_identity(), step, &reconciliation)
                .map_err(|_| anyhow::anyhow!("XMR Taker effect reconciliation failed"))?;
            Ok(("complete", plan, true))
        }
    }
}

#[cfg(feature = "pair-xmr")]
fn mark_xmr_effect_unknown(
    execution: &ValidatedXmrEffectExecutionV3,
    step: XmrWorkflowStep,
) -> anyhow::Result<()> {
    let mut workflow =
        SqliteXmrWorkflowJournal::open_existing(execution.effect_authority().workflow_journal())
            .map_err(|_| anyhow::anyhow!("XMR Taker workflow recovery is unavailable"))?;
    workflow
        .validate_initialized(execution.workflow_identity())
        .map_err(|_| anyhow::anyhow!("XMR Taker workflow recovery identity changed"))?;
    workflow
        .mark_unknown(execution.workflow_identity(), step)
        .map_err(|_| anyhow::anyhow!("XMR Taker workflow ambiguity is unavailable"))
}

fn btc_take_was_requested(arguments: &Arguments) -> bool {
    arguments.accept_btc_offer.is_some()
        || arguments.btc_source_taker_config.is_some()
        || arguments.btc_taker_actor_root.is_some()
        || arguments.btc_acceptance_receipt.is_some()
        || arguments.btc_role_root.is_some()
        || arguments.maker_contribution_file.is_some()
        || arguments.taker_contribution_file.is_some()
}

#[cfg(feature = "pair-xmr")]
fn xmr_actor_bundle_is_durable(path: &std::path::Path) -> anyhow::Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).context("inspect persisted XMR Taker actor"),
    }
}

#[cfg(feature = "pair-xmr")]
fn xmr_take_was_requested(arguments: &Arguments) -> bool {
    arguments.accept_xmr_offer.is_some()
        || arguments.xmr_stage_a_file.is_some()
        || arguments.xmr_activation_file.is_some()
        || arguments.xmr_source_taker_root.is_some()
        || arguments.xmr_taker_public_packet.is_some()
        || arguments.xmr_maker_public_packet.is_some()
        || arguments.xmr_taker_role_journal.is_some()
        || arguments.xmr_taker_actor_root.is_some()
        || arguments.xmr_acceptance_receipt.is_some()
        || arguments.xmr_effect_authority_file.is_some()
        || arguments.xmr_effect_manifest_file.is_some()
        || arguments.xmr_workflow_journal.is_some()
        || arguments.xmr_run_id.is_some()
}

#[cfg(feature = "pair-zec")]
fn zec_take_was_requested(arguments: &Arguments) -> bool {
    arguments.accept_zec_offer.is_some()
        || arguments.zec_source_taker_config.is_some()
        || arguments.zec_taker_actor_root.is_some()
        || arguments.zec_acceptance_receipt.is_some()
}

fn shared_take_was_requested(arguments: &Arguments) -> bool {
    arguments.chat_socket.is_some()
        || arguments.reservation_id.is_some()
        || arguments.foreign_units.is_some()
        || arguments.unsigned_draft_file.is_some()
        || arguments.maker_contribution_file.is_some()
        || arguments.taker_contribution_file.is_some()
        || arguments.taker_signing_key_file.is_some()
        || arguments.agreement_output_file.is_some()
}

#[cfg(feature = "pair-zec")]
fn zec_actor_arguments_present(arguments: &Arguments) -> bool {
    arguments.zec_source_taker_config.is_some()
        || arguments.zec_taker_actor_root.is_some()
        || arguments.zec_acceptance_receipt.is_some()
}

#[cfg(not(feature = "pair-zec"))]
const fn zec_actor_arguments_present(_arguments: &Arguments) -> bool {
    false
}

#[cfg(not(feature = "pair-zec"))]
const fn zec_take_was_requested(_arguments: &Arguments) -> bool {
    false
}

#[cfg(not(feature = "pair-xmr"))]
const fn xmr_take_was_requested(_arguments: &Arguments) -> bool {
    false
}

#[cfg(feature = "pair-zec")]
fn required_path<'a>(
    value: Option<&'a std::path::Path>,
    flag: &str,
) -> anyhow::Result<&'a std::path::Path> {
    value.with_context(|| format!("ZEC acceptance requires {flag}"))
}

#[cfg(feature = "pair-xmr")]
fn required_xmr_path<'a>(
    value: Option<&'a std::path::Path>,
    flag: &str,
) -> anyhow::Result<&'a std::path::Path> {
    value.with_context(|| format!("XMR acceptance requires {flag}"))
}

fn required_btc_path<'a>(
    value: Option<&'a std::path::Path>,
    flag: &str,
) -> anyhow::Result<&'a std::path::Path> {
    value.with_context(|| format!("BTC acceptance requires {flag}"))
}

#[cfg(all(test, feature = "pair-xmr"))]
mod xmr_cli_tests {
    use super::xmr_actor_bundle_is_durable;

    #[test]
    fn actor_root_becomes_delivery_free_crash_latch_only_after_publication() {
        let parent = tempfile::tempdir().expect("temporary owner root");
        let actor_root = parent.path().join("xmr-taker-actor");
        assert!(!xmr_actor_bundle_is_durable(&actor_root).expect("inspect absent actor"));

        std::fs::create_dir(&actor_root).expect("publish actor-root latch");
        assert!(xmr_actor_bundle_is_durable(&actor_root).expect("inspect durable actor"));
    }
}

#[cfg(test)]
mod xmr_words_tests {
    use clap::Parser as _;
    use lez_swap_core::{Pair, SwapDirection, SwapId};
    use lez_swap_store::{MakerOfferId, MakerRouteV1};
    use lez_taker_node::{TakerSwapStateV1, TakerSwapViewV1, TakerTerminalActionV1};

    use super::{
        Arguments, LifecycleCommand, SwapCommand, balances_request, xmr_amount, xmr_balance_words,
        xmr_offer_words, xmr_swap_words,
    };

    fn view(
        state: TakerSwapStateV1,
        phase: &str,
        reason: Option<&str>,
        action: Option<TakerTerminalActionV1>,
    ) -> TakerSwapViewV1 {
        TakerSwapViewV1 {
            schema_version: 1,
            swap_id: SwapId::new("xmr-swap-1").unwrap(),
            offer_id: MakerOfferId::new("xmr-offer-1").unwrap(),
            route: MakerRouteV1::new(Pair::Monero, SwapDirection::TakerSellsLez).unwrap(),
            foreign_units: 1_500_000_000_000,
            lez_units: 75_000,
            progress_generation: 6,
            state,
            available_action: action,
            privacy_guidance: None,
            attention_reason: reason.map(str::to_owned),
            revealing_claim_held_by: None,
            status_detail: None,
            actor_phase: Some(phase.to_owned()),
            claim_window_closed: None,
            monero_network: None,
            last_failure_class: None,
            last_outcome: None,
            observed_at: None,
            terms: None,
            effects: Vec::new(),
            bitcoin_lock_fee_sat: None,
        }
    }

    fn words(view: &TakerSwapViewV1) -> String {
        xmr_swap_words(view).expect("a Monero row has words")
    }

    #[test]
    fn balances_monero_parses_and_asks_only_for_the_monero_wallet() {
        let arguments = Arguments::try_parse_from(["lez-taker-cli", "balances", "--monero"])
            .expect("balances --monero parses");
        assert!(matches!(
            arguments.command,
            Some(LifecycleCommand::Balances {
                zcash: false,
                monero: true
            })
        ));
        assert_eq!(
            balances_request(false, true),
            serde_json::json!({"schema_version": 1, "monero": true})
        );
        // Without the flag the request is the one sent before Monero.
        assert_eq!(
            balances_request(false, false),
            serde_json::json!({"schema_version": 1})
        );
        assert_eq!(
            balances_request(true, false),
            serde_json::json!({"schema_version": 1, "zcash": true})
        );
    }

    #[test]
    fn swap_take_parses_a_monero_offer_in_piconero() {
        let arguments = Arguments::try_parse_from([
            "lez-taker-cli",
            "swap",
            "take",
            "--request-id",
            "take-1",
            "--offer-id",
            "xmr-offer-1",
            "--foreign-units",
            "18446744073709551615",
        ])
        .expect("swap take parses");
        assert!(matches!(
            arguments.command,
            Some(LifecycleCommand::Swap(SwapCommand::Take {
                foreign_units: u64::MAX,
                ..
            }))
        ));
        assert!(
            Arguments::try_parse_from(["lez-taker-cli", "--plan-xmr-offer", "x"]).is_err(),
            "the hand-material planning flag is gone"
        );
    }

    #[test]
    fn piconero_prints_as_xmr_with_twelve_decimals() {
        for (piconero, xmr) in [
            (0, "0.000000000000 XMR"),
            (1, "0.000000000001 XMR"),
            (999_999_999_999, "0.999999999999 XMR"),
            (1_000_000_000_000, "1.000000000000 XMR"),
            (1_000_000_000_001, "1.000000000001 XMR"),
            (u64::MAX, "18446744.073709551615 XMR"),
        ] {
            assert_eq!(xmr_amount(piconero), xmr);
        }
    }

    #[test]
    fn the_monero_balance_prints_xmr_and_piconero() {
        let balance = serde_json::json!({
            "state": "available", "address": "4Abc", "balance_piconero": 2_000_000_000_001_u64,
            "unlocked_piconero": 999_999_999_999_u64, "daemon_height": 321
        });
        assert_eq!(
            xmr_balance_words(Some(&balance)),
            "monero: 2.000000000001 XMR (2000000000001 piconero), unlocked \
             0.999999999999 XMR (999999999999 piconero), address 4Abc, monerod height 321"
        );
        assert_eq!(
            xmr_balance_words(Some(&serde_json::json!({"state": "unavailable"}))),
            "monero: unavailable (the role's wallet-rpc or monerod did not answer)"
        );
        assert_eq!(
            xmr_balance_words(None),
            "monero: this Taker Node has no Monero role"
        );
    }

    #[test]
    fn every_monero_phase_prints_in_plain_words() {
        use TakerSwapStateV1 as State;
        for (state, phase, expected) in [
            (
                State::AwaitingFirstLock,
                "lez_locking",
                "the Node is locking your LEZ (automatic",
            ),
            (
                State::AwaitingSecondLock,
                "taker_lock_confirmed",
                "waiting for the Maker's Monero",
            ),
            (
                State::ClaimInProgress,
                "claim_authorizing",
                "authorising the Maker's LEZ claim",
            ),
            (
                State::ClaimInProgress,
                "awaiting_maker_claim",
                "waiting for the Maker to claim",
            ),
            (
                State::ClaimInProgress,
                "sweeping",
                "sweeping the Monero into your wallet",
            ),
            (
                State::Completed,
                "completed",
                "completed: the Monero is in your wallet",
            ),
            (
                State::RefundInProgress,
                "refund_in_flight",
                "your LEZ refund is sent",
            ),
            (State::Refunded, "refunded", "refunded: your LEZ is back"),
        ] {
            let printed = words(&view(state, phase, None, None));
            assert!(
                printed.starts_with(
                    "swap xmr-swap-1: Monero, 1.500000000000 XMR for 75000 LEZ units: "
                ),
                "{printed}"
            );
            assert!(printed.contains(expected), "{phase}: {printed}");
            assert!(!printed.contains('\n'), "{phase}: {printed}");
        }
    }

    #[test]
    fn a_stagenet_swap_names_its_network_and_its_waits() {
        let mut row = view(
            TakerSwapStateV1::AwaitingSecondLock,
            "taker_lock_confirmed",
            None,
            None,
        );
        row.monero_network = Some("stagenet".to_owned());
        let printed = words(&row);
        assert!(
            printed.starts_with("swap xmr-swap-1: Monero on Stagenet, 1.500000000000 XMR"),
            "{printed}"
        );
        assert!(
            printed.ends_with(
                "\n  wait: Stagenet's blocks come every 2 minutes; 10 confirmations take about 20 to 30 minutes"
            ),
            "{printed}"
        );
        row.monero_network = Some("regtest".to_owned());
        let printed = words(&row);
        assert!(printed.starts_with("swap xmr-swap-1: Monero on the devnet's regtest, "));
        assert!(!printed.contains('\n'), "{printed}");
    }

    #[test]
    fn claim_and_refund_rows_name_the_command() {
        let claim = words(&view(
            TakerSwapStateV1::ClaimAvailable,
            "both_legs_locked",
            None,
            Some(TakerTerminalActionV1::Claim),
        ));
        assert!(claim.contains("both legs are locked: you can claim the Monero"));
        assert!(claim.ends_with(
            "\n  next: swap claim --swap-id xmr-swap-1 --request-id <new id> --expected-generation 6"
        ));
        let refund = words(&view(
            TakerSwapStateV1::RefundAvailable,
            "refund_available",
            None,
            Some(TakerTerminalActionV1::Refund),
        ));
        assert!(refund.contains("refund your LEZ (tag 16) before the punish time"));
        assert!(refund.ends_with("--expected-generation 6"));
        assert!(refund.contains("\n  next: swap refund --swap-id xmr-swap-1"));
    }

    #[test]
    fn every_monero_attention_reason_prints_in_plain_words() {
        use TakerSwapStateV1 as State;
        let refund = Some(TakerTerminalActionV1::Refund);
        for (phase, reason, action, expected) in [
            (
                "lez_lock_unconfirmed",
                "xmr_lez_lock_unconfirmed",
                None,
                "needs you: your LEZ lock may have landed after the window closed: the Node \
                 keeps looking",
            ),
            (
                "refund_available",
                "refund_window_closing",
                refund,
                "needs you: the refund window is half over: refund now; from the punish time the \
                 Maker can punish, and if its punishment lands first it takes your LEZ and the \
                 Monero stays locked",
            ),
            (
                "refund_available",
                "xmr_maker_did_not_claim",
                refund,
                "needs you: Maker did not claim before the refund time: refund before the \
                 punish time",
            ),
            (
                "sweeping",
                "xmr_claim_sweep_in_doubt",
                None,
                "needs you: the Monero sweep was started and not recorded, so it is never \
                 resent: recover it by hand from the wallet file named in the detail",
            ),
            (
                "refund_not_final",
                "xmr_refund_not_final_by_punish_time",
                None,
                "needs you: your refund did not land before the punish time: the Node sends it \
                 again until it is final; if the Maker's punishment lands first, it takes your \
                 LEZ",
            ),
            (
                "refund_after_punish_time",
                "xmr_refund_racing_punishment",
                refund,
                "needs you: the punish time passed with no refund: refund now; your refund still \
                 lands until the Maker's punishment does, and whichever lands first takes the LEZ",
            ),
            (
                "refund_after_punish_time",
                "xmr_maker_claim_scan_failing",
                None,
                "needs you: the Node cannot look for the Maker's claim: if the Maker claimed \
                 before the refund time, the Monero is yours to sweep once the look works again",
            ),
        ] {
            let printed = words(&view(State::AttentionRequired, phase, Some(reason), action));
            assert!(
                printed.contains(&format!("\n  {expected}")),
                "{reason}: {printed}"
            );
        }
        let mut in_doubt = view(
            State::AttentionRequired,
            "sweeping",
            Some("xmr_claim_sweep_in_doubt"),
            None,
        );
        in_doubt.status_detail = Some("wallet xmr-ab-claim-1 holds the shared spend key".into());
        assert!(
            words(&in_doubt)
                .ends_with("\n  detail: wallet xmr-ab-claim-1 holds the shared spend key")
        );
        // A reason the CLI does not know prints as the Node named it.
        let unknown = words(&view(
            State::AttentionRequired,
            "new_phase",
            Some("new_reason"),
            None,
        ));
        assert!(
            unknown.contains(": new_phase\n  needs you: new_reason"),
            "{unknown}"
        );
    }

    #[test]
    fn a_monero_offer_prints_its_bounds_and_price_in_xmr() {
        use lez_swap_store::{LocalPriceV1, MakerPairConfigurationV1, MakerPriceSourceKind};
        let route = MakerRouteV1::new(Pair::Monero, SwapDirection::TakerSellsLez).unwrap();
        let offer: lez_swap_store::MakerOfferV1 = serde_json::from_value(serde_json::json!({
            "id": "xmr-offer-1",
            "pair_configuration": MakerPairConfigurationV1::new(
                route, true, MakerPriceSourceKind::Local, 1_000_000_000, 2_000_000_000_000, 3600,
            )
            .unwrap(),
            "price": LocalPriceV1::new(route, 50_001, 1_000_000_000_000).unwrap(),
            "pair_configuration_revision": 1,
            "price_source_revision": 1,
            "price_observed_at_unix_seconds": 10,
            "created_at_unix_seconds": 10,
            "expires_at_unix_seconds": 3610,
        }))
        .expect("offer terms");
        assert_eq!(
            xmr_offer_words(&offer).unwrap(),
            "offer xmr-offer-1: Monero, you sell LEZ for 0.001000000000 XMR to 2.000000000000 \
             XMR (1000000000 to 2000000000000 piconero), 50001 LEZ units per 1.000000000000 XMR \
             (1000000000000 piconero); take with `swap take --offer-id xmr-offer-1 \
             --foreign-units <piconero> --request-id <new id>`"
        );
    }

    #[test]
    fn other_pairs_get_no_monero_words() {
        let mut zcash = view(TakerSwapStateV1::Completed, "completed", None, None);
        zcash.route = MakerRouteV1::new(Pair::Zcash, SwapDirection::TakerSellsLez).unwrap();
        assert_eq!(xmr_swap_words(&zcash), None);
    }
}

#[cfg(test)]
mod take_tests {
    use super::select_offer;

    /// Offers of two Makers may carry the same id; the take is the reviewed
    /// Maker's offer, never the first row with the id.
    #[test]
    fn a_take_names_its_maker_when_two_share_the_offer_id() {
        let rows = vec![
            ("offer-1", "02aa"),
            ("offer-1", "03bb"),
            ("offer-2", "02aa"),
        ];
        let key = |row: &(&str, &str)| (row.0.to_owned(), row.1.to_owned());
        let error = select_offer(rows.clone(), "offer-1", None, key).unwrap_err();
        assert!(error.to_string().contains("--maker-public-key"), "{error}");
        assert_eq!(
            select_offer(rows.clone(), "offer-1", Some("03BB"), key).unwrap(),
            ("offer-1", "03bb")
        );
        assert_eq!(
            select_offer(rows.clone(), "offer-2", None, key).unwrap(),
            ("offer-2", "02aa")
        );
        assert!(select_offer(rows.clone(), "offer-2", Some("03bb"), key).is_err());
        assert!(select_offer(rows, "offer-3", None, key).is_err());
    }
}
