//! The take-time rounds R1 to R6 between a Maker's and a Taker's role roots,
//! in process, as the Nodes run them over Chat (`maker-node`'s
//! `xmr_reserve.rs` and the Taker's take): the Taker's material, the Maker's
//! reservation and Stage A, the Taker's check and countersignature, both
//! adaptor sessions in each role's journal with the Taker's claim partial
//! withheld, and Stage B activated in both role roots. Every step is the
//! actor layer's own function; Chat is the function call.
//!
//! The Stage-A planner is the one stand-in: the Nodes run the
//! `lez-v02-xmr-stage-a-plan` program, which derives the LEZ program ids,
//! accounts and message hashes from the LEZ runtime. [`ExamplePlanner`]
//! composes the same body from the same input with fixed program ids and
//! hashes derived from the input, which is all a modelled escrow needs.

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
pub const FUNDING_CUTOFF_S: u64 = 320;
pub const REFUND_S: u64 = 720;
pub const PUNISH_S: u64 = 1_000;
/// The Maker's LEZ owner account and the Taker's.
pub const MAKER_ACCOUNT: [u8; 32] = [0x11; 32];
pub const TAKER_ACCOUNT: [u8; 32] = [0x22; 32];

/// What both stages are once R6 is done: the bytes Chat carried.
pub struct Taken {
    pub agreement_wire: Vec<u8>,
    pub activation_wire: Vec<u8>,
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
                // The escrow program's account id: the role runtime's.
                *input.lez_escrow_program_id.as_bytes(),
                // The native token program: 32 zero bytes.
                [0; 32],
                profile.required_lez_finality_units(),
                // One escrow account: the metadata account is the custody account.
                derived(b"metadata-account"),
                derived(b"metadata-account"),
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

/// A role config for the `fast` windows on the devnet's regtest. Its
/// endpoints and planner program are not used here: the actor's chains
/// carry the Monero leg, and [`ExamplePlanner`] plans Stage A.
pub fn role_config(directory: &Path) -> Result<XmrRoleConfigV1> {
    let directory = private_dir(directory)?;
    private_file(&directory.join("daemon.login"), b"daemon:example\n")?;
    private_file(&directory.join("wallet.login"), b"wallet:example\n")?;
    let planner = directory.join("planner");
    private_file(&planner, b"#!/bin/sh\nexit 1\n")?;
    let config = serde_json::json!({
        "schema_version": 1,
        "profile": "accelerated-regtest",
        "monerod_endpoint": "http://127.0.0.1:18081/",
        "monerod_login_file": directory.join("daemon.login"),
        "wallet_rpc_endpoint": "http://127.0.0.1:18083/",
        "wallet_rpc_login_file": directory.join("wallet.login"),
        "wallet_name": "example",
        "funding_cutoff_seconds": FUNDING_CUTOFF_S,
        "refund_seconds": REFUND_S,
        "punish_seconds": PUNISH_S,
        "stage_a_planner": planner,
    });
    let path = directory.join("xmr-role.json");
    private_file(&path, &serde_json::to_vec(&config)?)?;
    XmrRoleConfigV1::load(&path)
}

fn lez_role(participant: Participant, account: [u8; 32]) -> XmrLezRole {
    XmrLezRole {
        runtime: RuntimeDescriptor::new(
            participant,
            RuntimeCompatibility::LeeV0_4_1,
            Hex32::from_bytes([1; 32]),
            Hex32::from_bytes([0x1c; 32]),
            Hex32::from_bytes([0x1e; 32]),
            Hex32::from_bytes([3; 32]),
            Hex32::from_bytes(account),
        ),
    }
}

/// R1 to R6 between the role roots `maker_root` and `taker_root` (new
/// paths in owner-private parents) at the LEZ anchor `anchor_s`.
pub fn take(
    config: &XmrRoleConfigV1,
    terms: &XmrReservationTerms,
    maker_agreement_key: &Zeroizing<[u8; 32]>,
    monero: XmrMoneroChainView,
    anchor_s: u64,
    maker_root: &Path,
    taker_root: &Path,
) -> Result<Taken> {
    // R1: the Taker's material, the Maker's reservation and Stage A.
    let taker = begin_xmr_taker_role(taker_root, TAKER_ACCOUNT).context("the Taker's material")?;
    let reservation = reserve_xmr_maker_role(
        config,
        &ExamplePlanner,
        terms,
        &lez_role(Participant::Maker, MAKER_ACCOUNT),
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
        &ExamplePlanner,
        terms,
        &lez_role(Participant::Taker, TAKER_ACCOUNT),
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
    })
}
