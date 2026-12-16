//! The take-time rounds R1 to R6 between a Maker's and a Taker's role roots,
//! in process, as the Nodes run them over Chat (`maker-node`'s
//! `xmr_reserve.rs` and the Taker's take): the Taker's material, the Maker's
//! reservation and Stage A, the Taker's check and countersignature, both
//! adaptor sessions in each role's journal with the Taker's claim partial
//! withheld, and Stage B activated in both role roots. Every step is the
//! actor layer's own function; Chat is the function call.
//!
//! The Stage-A planner and the roles' LEZ facts are the caller's: on the
//! devnet the `lez-v02-xmr-stage-a-plan` program the Nodes run
//! ([`xmr_reference_actor::XmrProcessStageAPlanner`]) and the chain's runtime;
//! on the model chains [`ExamplePlanner`], which composes the same body from
//! the same input with fixed program ids and hashes derived from the input,
//! which is all a modelled escrow needs, and [`model_role`]'s fixed facts.

use std::{
    fs,
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result};
use lez_bridge_protocol::{Hex32, Participant, RuntimeCompatibility, RuntimeDescriptor};
use lez_xmr_swap_sdk::{
    MoneroSharedAddressV1, ValidatedXmrAgreementBodyV1, XmrAgreementBodyV1, XmrLezTermsV1,
    XmrMessagesV1, XmrMoneroTermsV1, XmrNamedProfileV1, XmrParticipantsV1, XmrSwapDirectionV1,
};
use secp256k1::{PublicKey, Secp256k1, SecretKey};
use sha2::{Digest as _, Sha256};
use xmr_reference_actor::{
    ValidatedRolePacket, XmrLezRole, XmrMakerCeremony, XmrMoneroChainView, XmrReservationTerms,
    XmrRoleConfigV1, XmrStageAPlanInputV1, XmrStageAPlanner, XmrTakerCeremony, XmrTakerCheck,
    accept_xmr_maker_stage_a, begin_xmr_taker_role, check_xmr_taker_role, reserve_xmr_maker_role,
};
use zeroize::Zeroizing;

/// The `fast` profile's windows from the take: C, R and P, seconds.
pub const WINDOWS_S: (u64, u64, u64) = (320, 720, 1_000);
/// The Maker's LEZ owner account and the Taker's.
pub const MAKER_ACCOUNT: [u8; 32] = [0x11; 32];
pub const TAKER_ACCOUNT: [u8; 32] = [0x22; 32];

/// What both stages are once R6 is done: the bytes Chat carried, and the
/// Monero height the Maker's reservation named (the funding is above it).
pub struct Taken {
    pub agreement_wire: Vec<u8>,
    pub activation_wire: Vec<u8>,
    pub monero_restore_height: u64,
}

/// Who takes part in a take: the Stage-A planner both roles run and each
/// role's LEZ facts (its runtime, whose signer is its LEZ owner account).
pub struct Parties<'a> {
    pub planner: &'a dyn XmrStageAPlanner,
    pub maker: XmrLezRole,
    pub taker: XmrLezRole,
}

/// Composes Stage A from the planner input as the LEZ planner does, with
/// fixed program ids and accounts and message hashes derived from the input.
pub struct ExamplePlanner;

impl XmrStageAPlanner for ExamplePlanner {
    fn plan(&self, input: &XmrStageAPlanInputV1) -> Result<Vec<u8>> {
        let maker = ValidatedRolePacket::from_bytes(&hex::decode(&input.maker_packet)?)?;
        let taker = ValidatedRolePacket::from_bytes(&hex::decode(&input.taker_packet)?)?;
        let participants =
            XmrParticipantsV1::new(maker.identity().clone(), taker.identity().clone());
        let claim_key = participants.claim_aggregate_x_only_key()?;
        let refund_key = participants.refund_aggregate_x_only_key()?;
        let profile = XmrNamedProfileV1::AcceleratedRegtest;
        let shared = MoneroSharedAddressV1::derive_from_public_view_key(
            profile.network(),
            maker.proof(),
            taker.proof(),
            maker.public_view_key(),
        )?;
        let seed = serde_json::to_vec(input)?;
        let derived = |purpose: &[u8]| -> [u8; 32] {
            Sha256::new()
                .chain_update(b"lez-xmr-example-planner\0")
                .chain_update(purpose)
                .chain_update(&seed)
                .finalize()
                .into()
        };
        let body = XmrAgreementBodyV1::new(
            XmrSwapDirectionV1::TakerSellsLez,
            profile,
            *input.swap_id.as_bytes(),
            participants,
            XmrMoneroTermsV1::new(
                profile.network(),
                *input.monero_genesis_hash.as_bytes(),
                input.monero_amount_piconero,
                profile.required_monero_confirmations(),
                maker.proof().to_wire_bytes()?,
                taker.proof().to_wire_bytes()?,
                shared.public_view_key(),
                shared.public_spend_key(),
                shared.address_string(),
            ),
            XmrLezTermsV1::new(
                *input.lez_channel_id.as_bytes(),
                *input.lez_genesis_hash.as_bytes(),
                [0xe5c0; 8],
                [0x7a5f; 8],
                profile.required_lez_finality_units(),
                derived(b"metadata-account"),
                derived(b"custody-account"),
                taker.identity().lez_owner_account(),
                maker.identity().lez_owner_account(),
                claim_key,
                XmrLezTermsV1::authority_account_for_key(claim_key),
                refund_key,
                XmrLezTermsV1::authority_account_for_key(refund_key),
                maker.proof().transcript_commitment(),
                taker.proof().transcript_commitment(),
                input.lez_amount,
            ),
            XmrMessagesV1::new(
                derived(b"claim-message"),
                derived(b"refund-message"),
                derived(b"punish-message"),
            ),
            lez_xmr_swap_sdk::XmrWindowsV1::new(
                input.maker_xmr_funding_cutoff_ms,
                input.refund_at_ms,
                input.punish_at_ms,
            ),
        );
        Ok(ValidatedXmrAgreementBodyV1::validate(body)?.encode_unsigned_wire()?)
    }
}

/// An owner-private directory (the role roots' parents must be).
pub fn private_dir(path: &Path) -> Result<PathBuf> {
    fs::create_dir_all(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    Ok(fs::canonicalize(path)?)
}

fn private_file(path: &Path, bytes: &[u8]) -> Result<()> {
    fs::write(path, bytes)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    Ok(())
}

/// What a role config names besides its windows.
pub struct RoleConfigInput {
    /// The Stage-A planner program; `None` for a stand-in that is never run.
    pub planner: Option<PathBuf>,
    /// monerod's and the wallet-rpc's roots and `user:password` login files;
    /// `None` for stand-ins that are never called.
    pub monero: Option<MoneroRoute>,
    /// `C`, `R` and `P` from the take, seconds.
    pub windows: (u64, u64, u64),
}

/// The role's monerod and wallet-rpc and the role wallet in it.
#[derive(Clone)]
pub struct MoneroRoute {
    pub monerod_url: String,
    pub monerod_login: PathBuf,
    pub wallet_url: String,
    pub wallet_login: PathBuf,
    pub wallet_name: String,
    pub wallet_password_file: Option<PathBuf>,
}

/// A role config for the `fast` windows on the devnet's regtest whose
/// endpoints and planner program are not used: the actor's chains carry the
/// Monero leg, and [`ExamplePlanner`] plans Stage A.
#[allow(dead_code)]
pub fn role_config(directory: &Path) -> Result<XmrRoleConfigV1> {
    role_config_with(
        directory,
        &RoleConfigInput {
            planner: None,
            monero: None,
            windows: WINDOWS_S,
        },
    )
}

/// A role config of the devnet's regtest profile in `directory`.
pub fn role_config_with(directory: &Path, input: &RoleConfigInput) -> Result<XmrRoleConfigV1> {
    let directory = private_dir(directory)?;
    let planner = if let Some(planner) = &input.planner {
        planner.clone()
    } else {
        let stand_in = directory.join("planner");
        private_file(&stand_in, b"#!/bin/sh\nexit 1\n")?;
        stand_in
    };
    let monero = if let Some(route) = &input.monero {
        serde_json::json!({
            "monerod_endpoint": route.monerod_url,
            "monerod_login_file": route.monerod_login,
            "wallet_rpc_endpoint": route.wallet_url,
            "wallet_rpc_login_file": route.wallet_login,
            "wallet_name": route.wallet_name,
            "wallet_password_file": route.wallet_password_file,
        })
    } else {
        private_file(&directory.join("daemon.login"), b"daemon:example\n")?;
        private_file(&directory.join("wallet.login"), b"wallet:example\n")?;
        serde_json::json!({
            "monerod_endpoint": "http://127.0.0.1:18081/",
            "monerod_login_file": directory.join("daemon.login"),
            "wallet_rpc_endpoint": "http://127.0.0.1:18083/",
            "wallet_rpc_login_file": directory.join("wallet.login"),
            "wallet_name": "example",
        })
    };
    let mut config = serde_json::json!({
        "schema_version": 1,
        "profile": "accelerated-regtest",
        "funding_cutoff_seconds": input.windows.0,
        "refund_seconds": input.windows.1,
        "punish_seconds": input.windows.2,
        "stage_a_planner": planner,
    });
    for (key, value) in monero.as_object().context("the Monero route")? {
        if !value.is_null() {
            config[key] = value.clone();
        }
    }
    let path = directory.join("xmr-role.json");
    private_file(&path, &serde_json::to_vec(&config)?)?;
    XmrRoleConfigV1::load(&path)
}

/// A role's LEZ facts under the runtime `runtime` names.
pub fn lez_role(runtime: RuntimeDescriptor) -> XmrLezRole {
    XmrLezRole { runtime }
}

/// The model chains' fixed LEZ facts of `participant`.
pub fn model_role(participant: Participant) -> XmrLezRole {
    let account = match participant {
        Participant::Maker => MAKER_ACCOUNT,
        Participant::Taker => TAKER_ACCOUNT,
    };
    XmrLezRole {
        runtime: RuntimeDescriptor::new(
            participant,
            RuntimeCompatibility::LeeV0_2_0,
            Hex32::from_bytes([1; 32]),
            Hex32::from_bytes([0x1c; 32]),
            Hex32::from_bytes([0x1e; 32]),
            Hex32::from_bytes([3; 32]),
            Hex32::from_bytes(account),
        ),
    }
}

/// R1 to R6 on the model chains' facts ([`ExamplePlanner`], [`model_role`]).
#[allow(dead_code)]
pub fn take(
    config: &XmrRoleConfigV1,
    terms: &XmrReservationTerms,
    maker_agreement_key: &Zeroizing<[u8; 32]>,
    monero: XmrMoneroChainView,
    anchor_s: u64,
    maker_root: &Path,
    taker_root: &Path,
) -> Result<Taken> {
    take_with(
        config,
        &Parties {
            planner: &ExamplePlanner,
            maker: model_role(Participant::Maker),
            taker: model_role(Participant::Taker),
        },
        terms,
        maker_agreement_key,
        monero,
        anchor_s,
        maker_root,
        taker_root,
    )
}

/// R1 to R6 between the role roots `maker_root` and `taker_root` (new
/// paths in owner-private parents) at the LEZ anchor `anchor_s`.
#[allow(clippy::too_many_arguments)]
pub fn take_with(
    config: &XmrRoleConfigV1,
    parties: &Parties<'_>,
    terms: &XmrReservationTerms,
    maker_agreement_key: &Zeroizing<[u8; 32]>,
    monero: XmrMoneroChainView,
    anchor_s: u64,
    maker_root: &Path,
    taker_root: &Path,
) -> Result<Taken> {
    // R1: the Taker's material, the Maker's reservation and Stage A.
    let taker = begin_xmr_taker_role(
        taker_root,
        *parties.taker.runtime.signer_account_id.as_bytes(),
    )
    .context("the Taker's material")?;
    let reservation = reserve_xmr_maker_role(
        config,
        parties.planner,
        terms,
        &parties.maker,
        maker_agreement_key,
        &taker,
        monero,
        0,
        anchor_s,
        maker_root,
    )
    .context("the Maker's reservation")?;
    // R2: the Taker recomposes and countersigns; the Maker accepts.
    let maker_identity = PublicKey::from_secret_key(
        &Secp256k1::new(),
        &SecretKey::from_slice(maker_agreement_key.as_ref())?,
    )
    .serialize();
    let agreement_wire = check_xmr_taker_role(
        config,
        parties.planner,
        terms,
        &parties.taker,
        taker_root,
        &reservation,
        &XmrTakerCheck {
            now: anchor_s,
            monero,
            maker_identity,
        },
    )
    .context("the Taker's check of Stage A")?;
    accept_xmr_maker_stage_a(maker_root, &agreement_wire)?;
    // R3 to R6: both sessions; the Taker's claim partial stays in its journal.
    let mut taker = XmrTakerCeremony::open(taker_root)?;
    let mut maker = XmrMakerCeremony::open(maker_root)?;
    let maker_commitments = maker.reserve_round(&taker.commitments()?)?;
    taker.accept_maker_commitments(&maker_commitments)?;
    let (maker_nonces, maker_partials) = maker.nonce_round(&taker.nonces()?)?;
    let taker_refund_partial = taker.sign(&maker_nonces)?;
    let stage_b = taker.finish(&maker_partials)?;
    let (presignature, maker_signature) = maker.partial_round(
        &taker_refund_partial,
        &stage_b.unsigned_stage_b_wire,
        stage_b.taker_stage_b_signature,
    )?;
    let activation_wire = taker.activate(presignature, maker_signature)?;
    maker.accept_activation(&activation_wire)?;
    Ok(Taken {
        agreement_wire,
        activation_wire,
        monero_restore_height: reservation.monero_restore_height,
    })
}
