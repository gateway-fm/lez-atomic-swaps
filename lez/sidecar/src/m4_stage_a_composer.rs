//! Read-only actual-local composer for canonical unsigned M4 Stage A.

use std::{
    fs::{self, File},
    io::{Read as _, Write as _},
    os::unix::fs::MetadataExt as _,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result, ensure};
use lee::{Account, AccountId};
use lez_bridge_protocol::Hex32;
use lez_escrow::witnessed_account_id;
use lez_xmr_monero_adapter::{
    LoopbackRpcEndpoint, MoneroChainIdentity, MoneroChainIdentityAttestor, MoneroNetwork,
};
use lez_xmr_swap_sdk::{
    MAX_XMR_UNSIGNED_STAGE_A_WIRE_BYTES, MoneroSharedAddressV1, ValidatedXmrAgreementBodyV1,
    XmrAgreementBodyV1, XmrLezTermsV1, XmrMessagesV1, XmrMoneroTermsV1, XmrNamedProfileV1,
    XmrParticipantsV1, XmrSwapDirectionV1, XmrWindowsV1,
};
use rustix::fs::{Mode, OFlags, open};
use serde::Deserialize;
use tempfile::NamedTempFile;
use xmr_reference_actor::{ActorRole, ValidatedRolePacket};

use crate::{
    M4FinalizedAccountIds, M4StageAFinalizedNonces, M4StageAFutureMessageInput, NonceSource,
    OfficialIndexerRpc, OfficialNativeEscrowFacts, OfficialNodeRpc,
    plan_m4_stage_a_future_messages, read_stable_m4_finalized_nonce_snapshot,
    transactions::{EscrowAddress, depositor_funding_requirement, genesis_zone},
    validate_loopback_http_endpoint,
};

const MAX_CREDENTIAL_FILE_BYTES: u64 = 129;

/// The aggregate accounts an XMR escrow's funding pays a fee budget to: the
/// claim and the refund authority.
const XMR_AGGREGATE_ACCOUNTS: u8 = 2;

/// Production residual deliberately retained by the chain-free planner.
///
/// On LEZ v0.4.1 a program's identity is its account id, and only the
/// program header on that account says which code runs there. The
/// actual-local composer checks that header at its finalized anchor (the
/// pinned escrow image, immutable), but the chain-free planner reads no
/// chain: it binds the escrow program account its caller names. The tag-13
/// deployment/effect boundary must prove that header before any chain
/// mutation.
pub const M4_STAGE_A_DEPLOYMENT_RESIDUAL: &str = "chain-free Stage-A planning does not prove the named escrow program account carries the pinned immutable escrow header; the tag-13 deployment/effect gate must prove that header before submission";

/// Bounded public values committed by a new local M4 Stage-A agreement.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct M4StageAParameters {
    swap_id: [u8; 32],
    escrow_program_id: AccountId,
    monero_amount_piconero: u64,
    lez_amount: u128,
    maker_xmr_funding_cutoff_ms: u64,
    refund_at_ms: u64,
    punish_at_ms: u64,
}

impl M4StageAParameters {
    /// Creates the exact public agreement inputs. `escrow_program_id` is the
    /// account id of the escrow program's deployment on the LEZ chain. Full
    /// semantic validation is performed by the canonical SDK before any
    /// output is published.
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub const fn new(
        swap_id: [u8; 32],
        escrow_program_id: AccountId,
        monero_amount_piconero: u64,
        lez_amount: u128,
        maker_xmr_funding_cutoff_ms: u64,
        refund_at_ms: u64,
        punish_at_ms: u64,
    ) -> Self {
        Self {
            swap_id,
            escrow_program_id,
            monero_amount_piconero,
            lez_amount,
            maker_xmr_funding_cutoff_ms,
            refund_at_ms,
            punish_at_ms,
        }
    }
}

/// Exact files and literal-loopback routes for one actual-local composition.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ActualLocalM4StageAConfig {
    /// Official LEZ v0.4.1 sequencer root.
    pub sequencer_url: String,
    /// Official LEZ v0.4.1 finalized-indexer root.
    pub indexer_url: String,
    /// Digest-authenticated official `monerod` root.
    pub monero_daemon_url: String,
    /// Owner-only file containing the Monero RPC username.
    pub monero_rpc_username_file: PathBuf,
    /// Owner-only file containing the Monero RPC password.
    pub monero_rpc_password_file: PathBuf,
    /// Canonical Maker public role packet.
    pub maker_public_packet: PathBuf,
    /// Canonical Taker public role packet.
    pub taker_public_packet: PathBuf,
    /// New canonical unsigned Stage-A wire; never overwritten.
    pub output_unsigned_stage_a: PathBuf,
    /// Bounded public agreement values.
    pub parameters: M4StageAParameters,
}

/// Non-secret receipt for one locally composed unsigned Stage A.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct M4StageAComposeReceipt {
    agreement_commitment: [u8; 32],
    monero_genesis_hash: [u8; 32],
    lez_genesis_hash: [u8; 32],
    lez_channel_id: [u8; 32],
    lez_zone: [u8; 32],
    lez_escrow_program_id: [u8; 32],
    lez_finalized_block_hash: [u8; 32],
    lez_finalized_height: u64,
    wire_bytes: usize,
}

impl M4StageAComposeReceipt {
    /// Exact commitment that both independent role actors must inspect and sign.
    #[must_use]
    pub const fn agreement_commitment(self) -> [u8; 32] {
        self.agreement_commitment
    }

    /// Actual local Monero height-zero identity bound into Stage A.
    #[must_use]
    pub const fn monero_genesis_hash(self) -> [u8; 32] {
        self.monero_genesis_hash
    }

    /// Stable official LEZ genesis identity bound into Stage A.
    #[must_use]
    pub const fn lez_genesis_hash(self) -> [u8; 32] {
        self.lez_genesis_hash
    }

    /// Actual official LEZ channel bound into Stage A.
    #[must_use]
    pub const fn lez_channel_id(self) -> [u8; 32] {
        self.lez_channel_id
    }

    /// The zone of that channel and genesis, which the sequencer serves and
    /// the committed claim and refund values are bound to.
    #[must_use]
    pub const fn lez_zone(self) -> [u8; 32] {
        self.lez_zone
    }

    /// The escrow program account whose finalized header was checked.
    #[must_use]
    pub const fn lez_escrow_program_id(self) -> [u8; 32] {
        self.lez_escrow_program_id
    }

    /// Finalized block hash cross-checked between indexer and sequencer.
    #[must_use]
    pub const fn lez_finalized_block_hash(self) -> [u8; 32] {
        self.lez_finalized_block_hash
    }

    /// Finalized anchor height proven no later than both live sequencer tips.
    #[must_use]
    pub const fn lez_finalized_height(self) -> u64 {
        self.lez_finalized_height
    }

    /// Exact canonical unsigned wire length.
    #[must_use]
    pub const fn wire_bytes(self) -> usize {
        self.wire_bytes
    }
}

#[derive(Clone, Debug)]
struct LiveSnapshot {
    channel_id: [u8; 32],
    genesis_hash: [u8; 32],
    /// The zone the sequencer verifies signatures in (`getZoneId`).
    zone_id: [u8; 32],
    tip_hash: [u8; 32],
    tip_timestamp_ms: u64,
    tip_height: u64,
    escrow: Option<Account>,
    taker: Option<Account>,
    maker: Option<Account>,
    reobserved_prior_tip: Option<TipSnapshot>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct TipSnapshot {
    hash: [u8; 32],
    timestamp_ms: u64,
    height: u64,
}

impl LiveSnapshot {
    fn new(facts: &OfficialNativeEscrowFacts, zone_id: [u8; 32]) -> Self {
        Self {
            channel_id: facts.channel_id(),
            genesis_hash: facts.genesis_block_hash(),
            zone_id,
            tip_hash: facts.tip_block_hash(),
            tip_timestamp_ms: facts.tip_timestamp_ms(),
            tip_height: facts.sequencer_tip(),
            escrow: facts.escrow_account().cloned(),
            taker: facts.depositor_account().cloned(),
            maker: facts.claimant_account().cloned(),
            reobserved_prior_tip: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct FinalizedSnapshot {
    genesis_hash: [u8; 32],
    /// The escrow program account whose header the snapshot found pinned
    /// and immutable at its anchor.
    escrow_program_id: [u8; 32],
    block_hash: [u8; 32],
    sequencer_block_hash: [u8; 32],
    height: u64,
    timestamp_ms: u64,
    maker_nonce: u128,
    taker_nonce: u128,
    claim_nonce: u128,
    refund_nonce: u128,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct LiveNonces {
    maker: u128,
    taker: u128,
    claim: u128,
    refund: u128,
}

/// Composes one canonical unsigned Stage A from actual local chain facts.
///
/// This function has only read clients. It cannot submit to either chain. It
/// discovers Monero height zero through the reviewed typed Digest-authenticated
/// adapter, brackets the official LEZ state around the finalized/indexed view
/// (whose anchor must carry the pinned immutable escrow header on the
/// configured escrow program account), plans exact future LEZ v0.4.1
/// messages in the zone the sequencer serves, validates the complete SDK
/// body, and then publishes one create-new canonical wire.
///
/// # Errors
///
/// Fails closed on unsafe files/routes, wrong actor roles or public view key,
/// stale/moving chain facts, a sequencer whose zone is not the zone of its
/// channel and genesis, an escrow program account that is not the pinned
/// immutable escrow, pre-existing escrow state, insufficient balance,
/// invalid policy/body/wire, or an existing output path.
#[allow(
    clippy::too_many_lines,
    reason = "the actual-local read sequence remains linear so both chain brackets are auditable"
)]
pub async fn compose_m4_stage_a_actual_local(
    config: &ActualLocalM4StageAConfig,
) -> Result<M4StageAComposeReceipt> {
    validate_loopback_http_endpoint(&config.sequencer_url)
        .context("sequencer endpoint is not a literal-loopback HTTP root")?;
    validate_loopback_http_endpoint(&config.indexer_url)
        .context("indexer endpoint is not a literal-loopback HTTP root")?;
    ensure_output_absent(&config.output_unsigned_stage_a)?;
    let program = config.parameters.escrow_program_id;
    ensure!(
        program != AccountId::new([0; 32]),
        "escrow program account must not be zero"
    );

    let maker = ValidatedRolePacket::read(&config.maker_public_packet)
        .context("Maker public role packet is invalid")?;
    let taker = ValidatedRolePacket::read(&config.taker_public_packet)
        .context("Taker public role packet is invalid")?;
    validate_packet_roles(&maker, &taker)?;

    let participants = XmrParticipantsV1::new(maker.identity().clone(), taker.identity().clone());
    let claim_key = participants
        .claim_aggregate_x_only_key()
        .context("claim aggregate key is invalid")?;
    let refund_key = participants
        .refund_aggregate_x_only_key()
        .context("refund aggregate key is invalid")?;
    let maker_id = AccountId::new(maker.identity().lez_owner_account());
    let taker_id = AccountId::new(taker.identity().lez_owner_account());
    // The aggregate accounts derive from the aggregate keys alone.
    let claim_authority = witnessed_account_id(&claim_key);
    let refund_authority = witnessed_account_id(&refund_key);

    let username = read_secret_credential(&config.monero_rpc_username_file, "username")?;
    let password = read_secret_credential(&config.monero_rpc_password_file, "password")?;
    let monero_endpoint = LoopbackRpcEndpoint::new(&config.monero_daemon_url, username, password)
        .context("Monero daemon endpoint or credential file is invalid")?;
    let monero_identity =
        MoneroChainIdentityAttestor::new(MoneroNetwork::Regtest, &monero_endpoint)
            .context("typed Monero height-zero attestor construction failed")?
            .discover()
            .await
            .context("actual local Monero height-zero discovery failed")?;

    let node = OfficialNodeRpc::connect_local(&config.sequencer_url)
        .context("official local sequencer connection failed")?;
    let indexer = OfficialIndexerRpc::connect_local(&config.indexer_url)
        .context("official local finalized-indexer connection failed")?;
    let escrow = EscrowAddress::new(program, config.parameters.swap_id);

    let first = read_live_snapshot(&node, escrow, taker_id, maker_id, "first").await?;
    let finalized = read_stable_m4_finalized_nonce_snapshot(
        &indexer,
        Hex32::from_bytes(first.genesis_hash),
        program,
        M4FinalizedAccountIds::new(maker_id, taker_id, claim_authority, refund_authority),
    )
    .await
    .context("stable finalized four-account snapshot under the pinned escrow program failed")?;
    let finalized_clock = finalized.finalized_clock();
    let sequencer_anchor = node
        .block_range(finalized_clock.height, finalized_clock.height)
        .await
        .context("official sequencer finalized-anchor read failed")?;
    ensure!(
        sequencer_anchor.len() == 1
            && sequencer_anchor[0].header.block_id == finalized_clock.height,
        "official sequencer did not return exactly the finalized anchor"
    );
    let finalized = FinalizedSnapshot {
        genesis_hash: *finalized.genesis_block_hash().as_bytes(),
        escrow_program_id: *finalized.escrow_program_id().as_bytes(),
        block_hash: *finalized_clock.block_hash.as_bytes(),
        sequencer_block_hash: sequencer_anchor[0].header.hash,
        height: finalized_clock.height,
        timestamp_ms: finalized_clock.timestamp_ms,
        maker_nonce: finalized.maker_owner().nonce(),
        taker_nonce: finalized.taker_owner().nonce(),
        claim_nonce: finalized.claim_authority().nonce(),
        refund_nonce: finalized.refund_authority().nonce(),
    };

    let live_before =
        read_live_nonces(&node, maker_id, taker_id, claim_authority, refund_authority).await?;
    let mut second = read_live_snapshot(&node, escrow, taker_id, maker_id, "second").await?;
    if second.tip_height > first.tip_height {
        let reobserved = node
            .block_range(first.tip_height, first.tip_height)
            .await
            .context("official sequencer prior-tip re-read failed")?;
        ensure!(
            reobserved.len() == 1 && reobserved[0].header.block_id == first.tip_height,
            "official sequencer did not return exactly the prior live tip"
        );
        second.reobserved_prior_tip = Some(TipSnapshot {
            hash: reobserved[0].header.hash,
            timestamp_ms: reobserved[0].header.timestamp,
            height: reobserved[0].header.block_id,
        });
    }
    let live_after =
        read_live_nonces(&node, maker_id, taker_id, claim_authority, refund_authority).await?;

    let validated = build_unsigned_stage_a(
        config.parameters,
        &maker,
        &taker,
        monero_identity,
        &first,
        finalized,
        live_before,
        &second,
        live_after,
    )?;
    let wire = encode_checked_unsigned_wire(&validated)?;
    publish_new(&config.output_unsigned_stage_a, &wire)?;

    Ok(M4StageAComposeReceipt {
        agreement_commitment: validated.commitment(),
        monero_genesis_hash: monero_identity.genesis_hash(),
        lez_genesis_hash: first.genesis_hash,
        lez_channel_id: first.channel_id,
        lez_zone: first.zone_id,
        lez_escrow_program_id: program.into_value(),
        lez_finalized_block_hash: finalized.block_hash,
        lez_finalized_height: finalized.height,
        wire_bytes: wire.len(),
    })
}

/// One same-tip escrow snapshot and the zone the sequencer serves.
async fn read_live_snapshot(
    node: &OfficialNodeRpc,
    escrow: EscrowAddress,
    taker: AccountId,
    maker: AccountId,
    label: &str,
) -> Result<LiveSnapshot> {
    let facts = node
        .native_escrow_facts(escrow, taker, maker)
        .await
        .with_context(|| format!("{label} stable official LEZ snapshot failed"))?;
    let zone_id = node
        .sequencer()
        .zone_id()
        .await
        .with_context(|| format!("{label} official LEZ zone read failed"))?;
    Ok(LiveSnapshot::new(&facts, zone_id))
}

/// Chain-free Stage-A planning request: the stdin of `lez-xmr-stage-a-plan`.
///
/// Byte fields are exact lowercase hex. The role packets are their canonical
/// public JSON bytes. The claim- and refund-authority accounts derive from the
/// per-swap aggregate keys, so their finalized nonce is 0; the Taker owner
/// nonce reaches no committed hash. Schema 2 names the escrow program's
/// account id, which on LEZ v0.4.1 is the deployment's identity and differs
/// per chain; schema 1 relied on a compiled-in program id and is refused.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct XmrStageAPlanInputV2 {
    schema_version: u16,
    maker_packet: String,
    taker_packet: String,
    swap_id: Hex32,
    monero_amount_piconero: u64,
    lez_amount: u128,
    monero_genesis_hash: Hex32,
    lez_channel_id: Hex32,
    lez_genesis_hash: Hex32,
    lez_escrow_program_id: Hex32,
    maker_xmr_funding_cutoff_ms: u64,
    refund_at_ms: u64,
    punish_at_ms: u64,
    maker_owner_nonce: u128,
    /// The agreement's profile; absent means `accelerated-regtest` (the
    /// devnet's Regtest input bytes carry no such field).
    #[serde(default)]
    monero_profile: Option<String>,
}

const XMR_STAGE_A_PLAN_INPUT_SCHEMA_V2: u16 = 2;

/// The Monero network a plan input names: Regtest when it names no
/// profile, Stagenet for `public-stagenet`. Mainnet and testnet have no
/// profile, so no input names them.
fn plan_input_network(profile: Option<&str>) -> Result<MoneroNetwork> {
    match profile {
        None | Some("accelerated-regtest") => Ok(MoneroNetwork::Regtest),
        Some("public-stagenet") => Ok(MoneroNetwork::Stagenet),
        Some(other) => {
            anyhow::bail!("Stage-A plan input names an unknown Monero profile `{other}`")
        }
    }
}

/// Plans one canonical unsigned Stage-A wire from a JSON
/// `XmrStageAPlanInputV2`, without any chain read.
///
/// Both Nodes run it on identical facts and so obtain identical bytes. The
/// committed claim and refund values are bound to the zone of the input's
/// LEZ channel and genesis hash.
///
/// # Errors
///
/// Fails closed on malformed or unknown input fields, another schema,
/// invalid packets or roles, or an invalid body/wire.
pub fn plan_m4_stage_a_unsigned_wire(input: &[u8]) -> Result<Vec<u8>> {
    let input: XmrStageAPlanInputV2 =
        serde_json::from_slice(input).context("Stage-A plan input is malformed")?;
    ensure!(
        input.schema_version == XMR_STAGE_A_PLAN_INPUT_SCHEMA_V2,
        "Stage-A plan input schema is unsupported"
    );
    let maker =
        packet_from_hex(&input.maker_packet).context("Maker public role packet is invalid")?;
    let taker =
        packet_from_hex(&input.taker_packet).context("Taker public role packet is invalid")?;
    let swap_id = *input.swap_id.as_bytes();
    ensure!(swap_id != [0; 32], "swap ID must not be zero");
    let monero_identity = MoneroChainIdentity::new(
        plan_input_network(input.monero_profile.as_deref())?,
        *input.monero_genesis_hash.as_bytes(),
    )
    .context("Monero genesis identity is invalid")?;
    let channel_id = *input.lez_channel_id.as_bytes();
    let genesis_hash = *input.lez_genesis_hash.as_bytes();
    let validated = compose_m4_stage_a_from_facts(
        M4StageAParameters::new(
            swap_id,
            AccountId::new(*input.lez_escrow_program_id.as_bytes()),
            input.monero_amount_piconero,
            input.lez_amount,
            input.maker_xmr_funding_cutoff_ms,
            input.refund_at_ms,
            input.punish_at_ms,
        ),
        &maker,
        &taker,
        monero_identity,
        channel_id,
        genesis_hash,
        genesis_zone(&channel_id, &genesis_hash),
        M4StageAFinalizedNonces::new(input.maker_owner_nonce, 0, 0, 0),
    )?;
    encode_checked_unsigned_wire(&validated)
}

/// Validates a public role packet from its lowercase hex.
fn packet_from_hex(value: &str) -> Result<ValidatedRolePacket> {
    let bytes = hex::decode(value).context("decode lowercase hexadecimal packet")?;
    ensure!(
        hex::encode(&bytes) == value,
        "packet is not lowercase hexadecimal"
    );
    ValidatedRolePacket::from_bytes(&bytes)
}

fn encode_checked_unsigned_wire(validated: &ValidatedXmrAgreementBodyV1) -> Result<Vec<u8>> {
    let wire = validated
        .encode_unsigned_wire()
        .context("canonical unsigned Stage-A encoding failed")?;
    ensure!(
        wire.len() <= MAX_XMR_UNSIGNED_STAGE_A_WIRE_BYTES,
        "canonical unsigned Stage-A wire exceeds its SDK bound"
    );
    let reparsed = ValidatedXmrAgreementBodyV1::from_unsigned_wire(&wire)
        .context("canonical unsigned Stage-A self-check failed")?;
    ensure!(
        reparsed.encode_unsigned_wire()? == wire,
        "canonical unsigned Stage-A round trip changed bytes"
    );
    Ok(wire)
}

fn native_balance(account: Option<&Account>) -> Result<u128> {
    account.map_or(Ok(0), |account| {
        account
            .data
            .native_balance()
            .map_err(|_| anyhow::anyhow!("an official LEZ native balance does not decode"))
    })
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn build_unsigned_stage_a(
    parameters: M4StageAParameters,
    maker: &ValidatedRolePacket,
    taker: &ValidatedRolePacket,
    monero_identity: MoneroChainIdentity,
    first: &LiveSnapshot,
    finalized: FinalizedSnapshot,
    live_before: LiveNonces,
    second: &LiveSnapshot,
    live_after: LiveNonces,
) -> Result<ValidatedXmrAgreementBodyV1> {
    validate_live_progression(first, second)?;
    ensure!(
        first.genesis_hash == finalized.genesis_hash,
        "finalized indexer genesis differs from the actual sequencer"
    );
    ensure!(
        finalized.escrow_program_id == parameters.escrow_program_id.into_value(),
        "finalized escrow program check names another program account"
    );
    ensure!(
        finalized.block_hash != [0; 32] && finalized.block_hash == finalized.sequencer_block_hash,
        "finalized indexer anchor hash differs from the official sequencer"
    );
    ensure!(
        finalized.height <= first.tip_height && finalized.height <= second.tip_height,
        "finalized indexer anchor is ahead of a bracketed live sequencer tip"
    );
    let expected_nonces = LiveNonces {
        maker: finalized.maker_nonce,
        taker: finalized.taker_nonce,
        claim: finalized.claim_nonce,
        refund: finalized.refund_nonce,
    };
    ensure!(
        live_before == expected_nonces && live_after == expected_nonces,
        "live LEZ nonce moved ahead of the stable finalized Stage-A snapshot"
    );
    // Initialization requires an empty escrow state; native credits a third
    // party sent to the escrow account before it do not prevent it.
    ensure!(
        first.escrow.as_ref().is_none_or(|account| account
            .data
            .actor_state(parameters.escrow_program_id)
            .is_empty()),
        "the escrow account already carries escrow state"
    );
    let required = depositor_funding_requirement(parameters.lez_amount, XMR_AGGREGATE_ACCOUNTS)
        .context("the Taker's funding requirement overflows")?;
    ensure!(
        native_balance(first.taker.as_ref())? >= required,
        "Taker balance is below the LEZ principal, both aggregate fee budgets and the fees of initialization and funding"
    );
    ensure!(
        parameters.maker_xmr_funding_cutoff_ms > first.tip_timestamp_ms
            && parameters.maker_xmr_funding_cutoff_ms > finalized.timestamp_ms,
        "Maker XMR funding cutoff is not later than stable LEZ consensus time"
    );

    compose_m4_stage_a_from_facts(
        parameters,
        maker,
        taker,
        monero_identity,
        first.channel_id,
        first.genesis_hash,
        first.zone_id,
        M4StageAFinalizedNonces::new(
            finalized.maker_nonce,
            finalized.taker_nonce,
            finalized.claim_nonce,
            finalized.refund_nonce,
        ),
    )
}

/// Composes one canonical unsigned Stage A from already-known public facts.
///
/// This is the body assembly of [`compose_m4_stage_a_actual_local`] without
/// its chain reads, so a party that holds the same facts recomputes the same
/// body. The nonces are the finalized owner and authority nonces that the
/// actual-local composer reads; only the Maker owner, claim-authority and
/// refund-authority nonces reach the committed message values.
///
/// The committed claim and refund values are signed in the zone of the
/// agreement's LEZ channel and genesis hash; `runtime_zone` is the zone the
/// LEZ runtime verifies signatures in, and the two must be equal, or the
/// presigned claim and refund could never be included.
///
/// # Errors
///
/// Fails closed on wrong actor roles or public view key, invalid keys, a
/// zone mismatch, or an invalid policy/body.
#[allow(clippy::too_many_arguments)]
fn compose_m4_stage_a_from_facts(
    parameters: M4StageAParameters,
    maker: &ValidatedRolePacket,
    taker: &ValidatedRolePacket,
    monero_identity: MoneroChainIdentity,
    lez_channel_id: [u8; 32],
    lez_genesis_hash: [u8; 32],
    runtime_zone: [u8; 32],
    nonces: M4StageAFinalizedNonces,
) -> Result<ValidatedXmrAgreementBodyV1> {
    validate_packet_roles(maker, taker)?;
    let zone = genesis_zone(&lez_channel_id, &lez_genesis_hash);
    ensure!(
        zone == runtime_zone,
        "the LEZ runtime's zone is not the zone of the agreement's channel and genesis"
    );
    let participants = XmrParticipantsV1::new(maker.identity().clone(), taker.identity().clone());
    let claim_key = participants.claim_aggregate_x_only_key()?;
    let refund_key = participants.refund_aggregate_x_only_key()?;
    let maker_id = AccountId::new(maker.identity().lez_owner_account());
    let taker_id = AccountId::new(taker.identity().lez_owner_account());
    let program = parameters.escrow_program_id;
    let future = plan_m4_stage_a_future_messages(M4StageAFutureMessageInput::new(
        zone,
        program,
        parameters.swap_id,
        maker_id,
        taker_id,
        claim_key,
        refund_key,
        nonces,
    ))?;
    let public_view_key = maker.public_view_key();
    ensure!(
        taker.public_view_key() == public_view_key,
        "Maker and Taker packets do not bind one shared public view key"
    );
    // The chain's network picks the profile: its address bytes, its
    // confirmation and finality rules and its window minimums.
    let profile = match monero_identity.network() {
        MoneroNetwork::Regtest => XmrNamedProfileV1::AcceleratedRegtest,
        MoneroNetwork::Stagenet => XmrNamedProfileV1::PublicStagenet,
    };
    let shared_address = MoneroSharedAddressV1::derive_from_public_view_key(
        profile.network(),
        maker.proof(),
        taker.proof(),
        public_view_key,
    )?;
    // One account per swap carries the escrow state and the custody.
    let escrow_account = EscrowAddress::new(program, parameters.swap_id)
        .account()
        .into_value();
    let monero = XmrMoneroTermsV1::new(
        profile.network(),
        monero_identity.genesis_hash(),
        parameters.monero_amount_piconero,
        profile.required_monero_confirmations(),
        maker.proof().to_wire_bytes()?,
        taker.proof().to_wire_bytes()?,
        shared_address.public_view_key(),
        shared_address.public_spend_key(),
        shared_address.address_string(),
    );
    let lez = XmrLezTermsV1::new(
        lez_channel_id,
        lez_genesis_hash,
        program.into_value(),
        // The asset program is the native token program.
        [0; 32],
        profile.required_lez_finality_units(),
        escrow_account,
        escrow_account,
        taker.identity().lez_owner_account(),
        maker.identity().lez_owner_account(),
        claim_key,
        future.claim_authority().into_value(),
        refund_key,
        future.refund_authority().into_value(),
        maker.proof().transcript_commitment(),
        taker.proof().transcript_commitment(),
        parameters.lez_amount,
    );
    ensure!(
        lez.zone() == zone,
        "the swap SDK derives another zone for the agreement's LEZ chain"
    );
    let body = XmrAgreementBodyV1::new(
        XmrSwapDirectionV1::TakerSellsLez,
        profile,
        parameters.swap_id,
        participants,
        monero,
        lez,
        XmrMessagesV1::new(
            future.claim_hash(),
            future.refund_hash(),
            future.punish_hash(),
        ),
        XmrWindowsV1::new(
            parameters.maker_xmr_funding_cutoff_ms,
            parameters.refund_at_ms,
            parameters.punish_at_ms,
        ),
    );
    ValidatedXmrAgreementBodyV1::validate(body).context("complete unsigned Stage-A body is invalid")
}

fn validate_packet_roles(maker: &ValidatedRolePacket, taker: &ValidatedRolePacket) -> Result<()> {
    ensure!(
        maker.role() == ActorRole::Maker,
        "Maker packet has the wrong fixed role"
    );
    ensure!(
        taker.role() == ActorRole::Taker,
        "Taker packet has the wrong fixed role"
    );
    ensure!(
        maker.identity().lez_owner_account() != taker.identity().lez_owner_account(),
        "Maker and Taker owner accounts are aliased"
    );
    Ok(())
}

fn validate_live_progression(first: &LiveSnapshot, second: &LiveSnapshot) -> Result<()> {
    ensure!(
        first.channel_id == second.channel_id
            && first.genesis_hash == second.genesis_hash
            && first.zone_id == second.zone_id,
        "official LEZ chain identity changed while composing Stage A"
    );
    ensure!(
        first.escrow == second.escrow && first.taker == second.taker && first.maker == second.maker,
        "relevant official LEZ account state changed while composing Stage A"
    );
    ensure!(
        second.tip_height >= first.tip_height,
        "official LEZ tip regressed while composing Stage A"
    );
    if second.tip_height == first.tip_height {
        ensure!(
            second.tip_hash == first.tip_hash && second.tip_timestamp_ms == first.tip_timestamp_ms,
            "same-height official LEZ tip identity changed while composing Stage A"
        );
        ensure!(
            second.reobserved_prior_tip.is_none(),
            "unexpected prior-tip proof for an unchanged official LEZ height"
        );
        return Ok(());
    }

    ensure!(
        second.tip_timestamp_ms >= first.tip_timestamp_ms,
        "advancing official LEZ tip timestamp regressed"
    );
    let prior = second.reobserved_prior_tip.ok_or_else(|| {
        anyhow::anyhow!("advancing official LEZ tip lacks an exact prior-tip re-read")
    })?;
    ensure!(
        prior.height == first.tip_height
            && prior.hash == first.tip_hash
            && prior.timestamp_ms == first.tip_timestamp_ms,
        "historical official LEZ prior-tip re-read differs from the first bracket"
    );
    Ok(())
}

async fn read_live_nonces(
    node: &OfficialNodeRpc,
    maker: AccountId,
    taker: AccountId,
    claim: AccountId,
    refund: AccountId,
) -> Result<LiveNonces> {
    Ok(LiveNonces {
        maker: NonceSource::account_nonce(node, maker)
            .await
            .context("Maker live nonce read failed")?,
        taker: NonceSource::account_nonce(node, taker)
            .await
            .context("Taker live nonce read failed")?,
        claim: NonceSource::account_nonce(node, claim)
            .await
            .context("claim-authority live nonce read failed")?,
        refund: NonceSource::account_nonce(node, refund)
            .await
            .context("refund-authority live nonce read failed")?,
    })
}

fn read_secret_credential(path: &Path, label: &'static str) -> Result<String> {
    let owned = open(
        path,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        Mode::empty(),
    )
    .with_context(|| format!("open owner-only Monero RPC {label} file"))?;
    let mut file = File::from(owned);
    let metadata = file
        .metadata()
        .with_context(|| format!("inspect Monero RPC {label} file"))?;
    ensure!(
        metadata.is_file(),
        "Monero RPC {label} path is not a regular file"
    );
    ensure!(
        metadata.len() <= MAX_CREDENTIAL_FILE_BYTES,
        "Monero RPC {label} file is oversized"
    );
    ensure!(
        metadata.nlink() == 1,
        "Monero RPC {label} file has multiple links"
    );
    ensure!(
        metadata.uid() == rustix::process::geteuid().as_raw()
            && metadata.mode().trailing_zeros() >= 6,
        "Monero RPC {label} file is not owner-only"
    );
    let mut bytes = Vec::new();
    (&mut file)
        .take(MAX_CREDENTIAL_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("read Monero RPC {label} file"))?;
    ensure!(
        bytes.len() as u64 <= MAX_CREDENTIAL_FILE_BYTES,
        "Monero RPC {label} file is oversized"
    );
    let after = file
        .metadata()
        .with_context(|| format!("reinspect Monero RPC {label} file"))?;
    ensure!(
        metadata.dev() == after.dev()
            && metadata.ino() == after.ino()
            && metadata.len() == after.len()
            && metadata.mode() == after.mode()
            && metadata.uid() == after.uid()
            && metadata.nlink() == after.nlink(),
        "Monero RPC {label} file changed while it was read"
    );
    if bytes.last() == Some(&b'\n') {
        bytes.pop();
        if bytes.last() == Some(&b'\r') {
            bytes.pop();
        }
    }
    String::from_utf8(bytes).with_context(|| format!("Monero RPC {label} is not UTF-8"))
}

fn ensure_output_absent(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(_) => anyhow::bail!("unsigned Stage-A output already exists"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).context("inspect unsigned Stage-A output"),
    }
}

fn publish_new(path: &Path, wire: &[u8]) -> Result<()> {
    ensure_output_absent(path)?;
    let parent = path
        .parent()
        .filter(|value| !value.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut staged =
        NamedTempFile::new_in(parent).context("create staged unsigned Stage-A output")?;
    staged
        .write_all(wire)
        .context("write staged unsigned Stage-A output")?;
    staged
        .as_file()
        .sync_all()
        .context("sync staged unsigned Stage-A output")?;
    let published = staged
        .persist_noclobber(path)
        .map_err(|error| error.error)
        .context("publish create-new unsigned Stage-A output")?;
    published
        .sync_all()
        .context("sync published unsigned Stage-A output")?;
    File::open(parent)
        .context("open unsigned Stage-A output parent")?
        .sync_all()
        .context("sync unsigned Stage-A output parent")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::transactions::aggregate_signed_digest;
    use lee_core::account::Nonce;
    use std::os::unix::fs::PermissionsExt as _;
    use tempfile::TempDir;
    use xmr_reference_actor::{Action, Cli, execute};

    const PROGRAM: AccountId = AccountId::new([0xE5; 32]);
    const CHANNEL: [u8; 32] = [40; 32];
    const GENESIS: [u8; 32] = [41; 32];

    struct Packets {
        directory: TempDir,
        maker: ValidatedRolePacket,
        taker: ValidatedRolePacket,
    }

    fn packets() -> Packets {
        let directory = TempDir::new().expect("fixture directory");
        fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o700))
            .expect("owner-only fixture directory");
        let taker_root = directory.path().join("taker-private");
        let taker_packet = directory.path().join("taker.json");
        execute(Cli {
            action: Action::Provision {
                role: ActorRole::Taker,
                private_root: taker_root.clone(),
                lez_owner_account: hex::encode([2; 32]),
                shared_view_key_file: None,
                agreement_key_file: None,
                public_packet: taker_packet.clone(),
            },
        })
        .expect("provision Taker fixture");
        let maker_packet = directory.path().join("maker.json");
        execute(Cli {
            action: Action::Provision {
                role: ActorRole::Maker,
                private_root: directory.path().join("maker-private"),
                lez_owner_account: hex::encode([1; 32]),
                shared_view_key_file: Some(taker_root.join("monero-view.key")),
                agreement_key_file: None,
                public_packet: maker_packet.clone(),
            },
        })
        .expect("provision Maker fixture");
        Packets {
            maker: ValidatedRolePacket::read(&maker_packet).expect("Maker packet"),
            taker: ValidatedRolePacket::read(&taker_packet).expect("Taker packet"),
            directory,
        }
    }

    const fn parameters() -> M4StageAParameters {
        M4StageAParameters::new([9; 32], PROGRAM, 5_000_000_000, 75, 5_000, 15_000, 25_000)
    }

    fn funding_requirement() -> u128 {
        depositor_funding_requirement(75, XMR_AGGREGATE_ACCOUNTS).expect("requirement")
    }

    fn live() -> LiveSnapshot {
        LiveSnapshot {
            channel_id: CHANNEL,
            genesis_hash: GENESIS,
            zone_id: genesis_zone(&CHANNEL, &GENESIS),
            tip_hash: [42; 32],
            tip_timestamp_ms: 1_000,
            tip_height: 3,
            escrow: None,
            taker: Some(Account {
                nonce: Nonce(7),
                ..Account::funded(funding_requirement())
            }),
            maker: Some(Account {
                nonce: Nonce(11),
                ..Account::default()
            }),
            reobserved_prior_tip: None,
        }
    }

    const fn finalized() -> FinalizedSnapshot {
        FinalizedSnapshot {
            genesis_hash: GENESIS,
            escrow_program_id: [0xE5; 32],
            block_hash: [44; 32],
            sequencer_block_hash: [44; 32],
            height: 3,
            timestamp_ms: 1_000,
            maker_nonce: 11,
            taker_nonce: 7,
            claim_nonce: 0,
            refund_nonce: 0,
        }
    }

    const fn nonces() -> LiveNonces {
        LiveNonces {
            maker: 11,
            taker: 7,
            claim: 0,
            refund: 0,
        }
    }

    fn regtest() -> MoneroChainIdentity {
        MoneroChainIdentity::new(MoneroNetwork::Regtest, [50; 32]).expect("Monero identity")
    }

    fn build(packets: &Packets, first: &LiveSnapshot) -> Result<ValidatedXmrAgreementBodyV1> {
        build_unsigned_stage_a(
            parameters(),
            &packets.maker,
            &packets.taker,
            regtest(),
            first,
            finalized(),
            nonces(),
            first,
            nonces(),
        )
    }

    fn plan_input(packets: &Packets) -> serde_json::Value {
        let packet =
            |name: &str| hex::encode(fs::read(packets.directory.path().join(name)).unwrap());
        serde_json::json!({
            "schema_version": 2,
            "maker_packet": packet("maker.json"),
            "taker_packet": packet("taker.json"),
            "swap_id": hex::encode([9; 32]),
            "monero_amount_piconero": 5_000_000_000_u64,
            "lez_amount": 75,
            "monero_genesis_hash": hex::encode([50; 32]),
            "lez_channel_id": hex::encode(CHANNEL),
            "lez_genesis_hash": hex::encode(GENESIS),
            "lez_escrow_program_id": hex::encode([0xE5; 32]),
            "maker_xmr_funding_cutoff_ms": 5_000,
            "refund_at_ms": 15_000,
            "punish_at_ms": 25_000,
            "maker_owner_nonce": 11,
        })
    }

    #[test]
    fn actual_role_packets_and_official_facts_compose_canonical_unsigned_stage_a() {
        let packets = packets();
        let validated = build(&packets, &live()).expect("canonical unsigned Stage A");
        let wire = validated.encode_unsigned_wire().expect("canonical wire");
        let decoded = ValidatedXmrAgreementBodyV1::from_unsigned_wire(&wire).expect("round trip");
        assert_eq!(decoded.commitment(), validated.commitment());
        assert_eq!(decoded.body().monero().genesis_hash(), [50; 32]);
        let lez = decoded.body().lez();
        assert_eq!(lez.channel_id(), CHANNEL);
        assert_eq!(lez.genesis_hash(), GENESIS);
        assert_eq!(lez.zone(), genesis_zone(&CHANNEL, &GENESIS));
        assert_eq!(lez.escrow_program_id(), PROGRAM.into_value());
        assert_eq!(lez.authenticated_transfer_program_id(), [0; 32]);
        let escrow = EscrowAddress::new(PROGRAM, [9; 32]).account().into_value();
        assert_eq!(lez.metadata_account(), escrow);
        assert_eq!(lez.custody_account(), escrow);
    }

    #[test]
    fn committed_claim_and_refund_are_signed_in_the_zone_of_the_agreements_chain() {
        let packets = packets();
        let body = build(&packets, &live()).expect("canonical unsigned Stage A");
        let body = body.body();
        let plan_in = |zone: [u8; 32]| {
            plan_m4_stage_a_future_messages(M4StageAFutureMessageInput::new(
                zone,
                PROGRAM,
                [9; 32],
                AccountId::new([1; 32]),
                AccountId::new([2; 32]),
                body.lez().claim_aggregate_x_only_key(),
                body.lez().refund_aggregate_x_only_key(),
                M4StageAFinalizedNonces::new(11, 7, 0, 0),
            ))
            .expect("future plan")
        };
        let zone = genesis_zone(&CHANNEL, &GENESIS);
        let planned = plan_in(zone);
        assert_eq!(body.messages().claim(), planned.claim_hash());
        assert_eq!(body.messages().refund(), planned.refund_hash());
        assert_eq!(
            body.messages().claim(),
            aggregate_signed_digest(
                planned.claim_message(),
                &zone,
                &body.lez().claim_aggregate_x_only_key()
            )
        );
        // The same messages in another chain's zone are other values.
        let elsewhere = plan_in(genesis_zone(&CHANNEL, &[42; 32]));
        assert_ne!(body.messages().claim(), elsewhere.claim_hash());
        assert_ne!(body.messages().refund(), elsewhere.refund_hash());
    }

    #[test]
    fn a_sequencer_in_another_zone_fails_closed() {
        let packets = packets();
        let mut other = live();
        other.zone_id = genesis_zone(&CHANNEL, &[42; 32]);
        let error = build(&packets, &other).expect_err("another zone must fail");
        assert!(error.to_string().contains("zone"), "{error:#}");
    }

    #[test]
    fn chain_free_plan_equals_actual_local_composition_and_is_deterministic() {
        let packets = packets();
        let expected = build(&packets, &live())
            .expect("actual-local composition")
            .encode_unsigned_wire()
            .expect("canonical wire");
        let input = plan_input(&packets).to_string();
        let planned = plan_m4_stage_a_unsigned_wire(input.as_bytes()).expect("chain-free plan");
        assert_eq!(planned, expected);
        assert_eq!(
            plan_m4_stage_a_unsigned_wire(input.as_bytes()).expect("second plan"),
            planned
        );
    }

    #[test]
    fn the_chain_free_plan_binds_the_named_escrow_program_and_refuses_schema_1() {
        let packets = packets();
        let mut input = plan_input(&packets);
        input["lez_escrow_program_id"] = serde_json::json!(hex::encode([0xE6; 32]));
        let wire = plan_m4_stage_a_unsigned_wire(input.to_string().as_bytes()).expect("plan");
        let body = ValidatedXmrAgreementBodyV1::from_unsigned_wire(&wire).expect("canonical");
        let program = AccountId::new([0xE6; 32]);
        assert_eq!(body.body().lez().escrow_program_id(), [0xE6; 32]);
        assert_eq!(
            body.body().lez().metadata_account(),
            EscrowAddress::new(program, [9; 32]).account().into_value()
        );

        input["lez_escrow_program_id"] = serde_json::json!(hex::encode([0; 32]));
        assert!(plan_m4_stage_a_unsigned_wire(input.to_string().as_bytes()).is_err());

        // Schema 1 named no escrow program: its compiled-in program id does
        // not exist on LEZ v0.4.1.
        let mut schema_1 = plan_input(&packets);
        schema_1["schema_version"] = serde_json::json!(1);
        assert!(plan_m4_stage_a_unsigned_wire(schema_1.to_string().as_bytes()).is_err());
        schema_1
            .as_object_mut()
            .expect("object")
            .remove("lez_escrow_program_id");
        assert!(plan_m4_stage_a_unsigned_wire(schema_1.to_string().as_bytes()).is_err());
    }

    #[test]
    fn a_stagenet_plan_input_composes_a_stagenet_agreement() {
        let packets = packets();
        let input = |profile: serde_json::Value, refund_ms: u64, punish_ms: u64| {
            let mut value = plan_input(&packets);
            value["monero_amount_piconero"] = serde_json::json!(10_000_000_000_u64);
            value["monero_genesis_hash"] = serde_json::json!(
                "76ee3cc98646292206cd3e86f74d88b4dcc1d937088645e9b0cbca84b7ce74eb"
            );
            value["maker_xmr_funding_cutoff_ms"] = serde_json::json!(600_000);
            value["refund_at_ms"] = serde_json::json!(refund_ms);
            value["punish_at_ms"] = serde_json::json!(punish_ms);
            if !profile.is_null() {
                value["monero_profile"] = profile;
            }
            value.to_string()
        };
        let stagenet = input(serde_json::json!("public-stagenet"), 7_200_000, 14_400_000);
        let wire = plan_m4_stage_a_unsigned_wire(stagenet.as_bytes()).expect("Stagenet plan");
        let body = ValidatedXmrAgreementBodyV1::from_unsigned_wire(&wire).expect("canonical");
        assert_eq!(body.body().profile(), XmrNamedProfileV1::PublicStagenet);
        assert_eq!(
            body.body().monero().network(),
            lez_xmr_swap_sdk::MoneroAddressNetworkV1::Stagenet
        );
        assert!(body.body().monero().address().starts_with('5'));
        // The same facts without a profile are the devnet's Regtest, whose
        // shared address has mainnet bytes.
        let regtest = input(serde_json::Value::Null, 7_200_000, 9_000_000);
        let wire = plan_m4_stage_a_unsigned_wire(regtest.as_bytes()).expect("Regtest plan");
        let body = ValidatedXmrAgreementBodyV1::from_unsigned_wire(&wire).expect("canonical");
        assert_eq!(body.body().profile(), XmrNamedProfileV1::AcceleratedRegtest);
        // Stagenet windows below the profile's minimums, an unknown profile,
        // and mainnet are refused.
        for refused in [
            input(
                serde_json::json!("public-stagenet"),
                600_000 + 5_999_000,
                14_400_000,
            ),
            input(serde_json::json!("public-stagenet"), 7_200_000, 9_000_000),
            input(serde_json::json!("public-mainnet"), 7_200_000, 9_000_000),
            input(serde_json::json!("mainnet"), 7_200_000, 9_000_000),
        ] {
            assert!(plan_m4_stage_a_unsigned_wire(refused.as_bytes()).is_err());
        }
    }

    #[test]
    fn stale_live_nonce_fails_closed() {
        let packets = packets();
        let first = live();
        let mut stale = nonces();
        stale.taker += 1;
        let error = build_unsigned_stage_a(
            parameters(),
            &packets.maker,
            &packets.taker,
            regtest(),
            &first,
            finalized(),
            stale,
            &first,
            stale,
        )
        .expect_err("stale nonce must fail");
        assert!(error.to_string().contains("nonce moved ahead"));
    }

    #[test]
    fn moving_live_snapshot_fails_closed() {
        let packets = packets();
        let first = live();
        let mut moved = first.clone();
        moved.tip_hash[0] ^= 1;
        let error = build_unsigned_stage_a(
            parameters(),
            &packets.maker,
            &packets.taker,
            regtest(),
            &first,
            finalized(),
            nonces(),
            &moved,
            nonces(),
        )
        .expect_err("moving snapshot must fail");
        assert!(error.to_string().contains("same-height"));

        let mut rezoned = first.clone();
        rezoned.zone_id[0] ^= 1;
        let error = build_unsigned_stage_a(
            parameters(),
            &packets.maker,
            &packets.taker,
            regtest(),
            &first,
            finalized(),
            nonces(),
            &rezoned,
            nonces(),
        )
        .expect_err("a zone change must fail");
        assert!(error.to_string().contains("chain identity changed"));
    }

    #[test]
    fn unrelated_monotonic_tip_advance_with_exact_prior_reread_succeeds() {
        let packets = packets();
        let first = live();
        let mut advanced = first.clone();
        advanced.tip_height += 1;
        advanced.tip_hash = [43; 32];
        advanced.tip_timestamp_ms += 1_000;
        advanced.reobserved_prior_tip = Some(TipSnapshot {
            hash: first.tip_hash,
            timestamp_ms: first.tip_timestamp_ms,
            height: first.tip_height,
        });
        drop(
            build_unsigned_stage_a(
                parameters(),
                &packets.maker,
                &packets.taker,
                regtest(),
                &first,
                finalized(),
                nonces(),
                &advanced,
                nonces(),
            )
            .expect("unrelated monotonic chain advance remains reproducible"),
        );
    }

    #[test]
    fn regressing_tip_or_wrong_prior_reread_fails_closed() {
        let packets = packets();
        let first = live();
        let mut regressed = first.clone();
        regressed.tip_height -= 1;
        let regression = build_unsigned_stage_a(
            parameters(),
            &packets.maker,
            &packets.taker,
            regtest(),
            &first,
            finalized(),
            nonces(),
            &regressed,
            nonces(),
        )
        .expect_err("tip regression must fail");
        assert!(regression.to_string().contains("regressed"));

        let mut wrong_prior = first.clone();
        wrong_prior.tip_height += 1;
        wrong_prior.tip_hash = [43; 32];
        wrong_prior.tip_timestamp_ms += 1_000;
        wrong_prior.reobserved_prior_tip = Some(TipSnapshot {
            hash: [99; 32],
            timestamp_ms: first.tip_timestamp_ms,
            height: first.tip_height,
        });
        let mismatch = build_unsigned_stage_a(
            parameters(),
            &packets.maker,
            &packets.taker,
            regtest(),
            &first,
            finalized(),
            nonces(),
            &wrong_prior,
            nonces(),
        )
        .expect_err("wrong prior-tip proof must fail");
        assert!(mismatch.to_string().contains("prior-tip re-read differs"));
    }

    #[test]
    fn wrong_role_identity_fails_closed() {
        let packets = packets();
        let first = live();
        let error = build_unsigned_stage_a(
            parameters(),
            &packets.taker,
            &packets.maker,
            regtest(),
            &first,
            finalized(),
            nonces(),
            &first,
            nonces(),
        )
        .expect_err("crossed roles must fail");
        assert!(error.to_string().contains("wrong fixed role"));
    }

    #[test]
    fn create_new_output_never_clobbers_existing_bytes() {
        let directory = TempDir::new().expect("fixture directory");
        let output = directory.path().join("stage-a.bin");
        fs::write(&output, b"existing").expect("existing output");
        let error = publish_new(&output, b"replacement").expect_err("must not clobber");
        assert!(error.to_string().contains("already exists"));
        assert_eq!(fs::read(output).unwrap(), b"existing");
    }

    #[test]
    fn checked_program_deployment_remains_an_explicit_effect_gate() {
        assert!(M4_STAGE_A_DEPLOYMENT_RESIDUAL.contains("does not prove"));
        assert!(M4_STAGE_A_DEPLOYMENT_RESIDUAL.contains("pinned immutable escrow header"));
        assert!(M4_STAGE_A_DEPLOYMENT_RESIDUAL.contains("tag-13"));
        assert!(M4_STAGE_A_DEPLOYMENT_RESIDUAL.contains("before submission"));
    }

    #[test]
    fn existing_escrow_state_fails_before_composition_and_native_credits_do_not() {
        let packets = packets();
        let mut initialized = live();
        initialized.escrow =
            Some(Account::funded(1).with_actor_state(PROGRAM, vec![4, 0, 0].into()));
        let error = build(&packets, &initialized).expect_err("an initialized escrow");
        assert!(error.to_string().contains("already carries escrow state"));

        // A third party's credit to the escrow account before initialization
        // stays there; initialization still succeeds, so composition does.
        let mut credited = live();
        credited.escrow = Some(Account::funded(5));
        drop(build(&packets, &credited).expect("credited escrow account"));
    }

    #[test]
    fn the_taker_must_hold_the_principal_both_fee_budgets_and_its_fees() {
        let packets = packets();
        let mut short = live();
        short.taker = Some(Account {
            nonce: Nonce(7),
            ..Account::funded(funding_requirement() - 1)
        });
        let error = build(&packets, &short).expect_err("one unit short");
        assert!(error.to_string().contains("Taker balance"));
        // The principal alone, as LEZ v0.2 required, is not enough.
        assert!(funding_requirement() > 75);
    }

    #[test]
    fn finalized_anchor_mismatch_future_height_or_other_program_fails_closed() {
        let packets = packets();
        let first = live();
        for changed in [
            FinalizedSnapshot {
                sequencer_block_hash: [99; 32],
                ..finalized()
            },
            FinalizedSnapshot {
                height: 4,
                ..finalized()
            },
            FinalizedSnapshot {
                escrow_program_id: [0xE6; 32],
                ..finalized()
            },
        ] {
            assert!(
                build_unsigned_stage_a(
                    parameters(),
                    &packets.maker,
                    &packets.taker,
                    regtest(),
                    &first,
                    changed,
                    nonces(),
                    &first,
                    nonces(),
                )
                .is_err()
            );
        }
    }
}
