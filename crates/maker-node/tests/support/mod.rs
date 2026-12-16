use std::{
    fs::{self, OpenOptions},
    io::Write as _,
    os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use lez_swap_core::{SwapDirection, UnixSeconds};
use lez_swap_store::validate_maker_actor_program;
use lez_zec_swap_sdk::{
    Bip199Contract, ExpectedBip199Output, LezAssetV1, LezChainIdentityV1, LezEnvironmentV1,
    NegotiationTranscriptV1, ZEC_CONCRETE_AGREEMENT_SCHEMA_V2, ZcashTransparentDestinationV1,
    ZecAgreementBodyV1, ZecAgreementRecordV1, ZecAgreementV1, ZecLezTermsV1,
    ZecParticipantIdentityV1, ZecParticipantsV1, ZecProfileId, ZecProfileRecordV1, ZecRefundPlanV1,
    ZecSwapBinding, ZecSwapBindingRecordV1, ZecTransactionPolicyV1, derive_lez_escrow_account,
    derive_lez_swap_id_v1,
};
use secp256k1::{Message, PublicKey, Secp256k1, SecretKey};
use serde_json::json;
use sha2::{Digest as _, Sha256};
use zcash_protocol::{
    consensus::{BranchId, NetworkType},
    value::Zatoshis,
};
use zcash_transparent::address::TransparentAddress;
use zec_reference_actor::{ActorConfig, ActorRole};

/// The preimage every fixture agreement's secret digest commits to. Only the
/// Taker holds it; a Maker reads it from the Taker's revealing claim.
pub const CLAIM_PREIMAGE: [u8; 32] = [0x44; 32];

/// The LEZ bridge endpoint a fixture config names when no test serves one.
const UNSERVED_BRIDGE_ENDPOINT: &str = "http://127.0.0.1:19001";

#[allow(dead_code)]
pub struct ActorDeployment {
    pub root: PathBuf,
    pub source_config: PathBuf,
    pub program: PathBuf,
    pub program_sha256: String,
    pub claim_key: PathBuf,
    pub agreement_basis_time: u64,
}

pub fn actor_deployment(run_root: &Path, swap_id: &str) -> ActorDeployment {
    actor_deployment_with_direction(run_root, swap_id, SwapDirection::TakerSellsLez)
}

pub fn actor_deployment_with_direction(
    run_root: &Path,
    swap_id: &str,
    direction: SwapDirection,
) -> ActorDeployment {
    deployment(
        run_root,
        swap_id,
        profile_for(direction),
        direction,
        UNSERVED_BRIDGE_ENDPOINT,
    )
}

/// A `TakerSellsLez` deployment under `profile` (a Regtest NU7 profile the
/// Taker reveals first in) whose config names `bridge_endpoint` as the LEZ
/// bridge sidecar (a loopback `http://127.0.0.1:<port>` a test serves itself).
/// A test that runs real actors against the swap's deadlines picks a profile
/// whose LEZ refund delay outlasts it on a loaded machine.
#[allow(dead_code)]
pub fn actor_deployment_with_bridge(
    run_root: &Path,
    swap_id: &str,
    profile: ZecProfileId,
    bridge_endpoint: &str,
) -> ActorDeployment {
    let direction = SwapDirection::TakerSellsLez;
    let (_, branch_hex, branch, _) = profile_for(direction);
    let refund = lez_zec_swap_sdk::ZecRefundProfile::for_id(profile);
    assert_eq!(refund.consensus_branch_id(), branch);
    deployment(
        run_root,
        swap_id,
        (
            profile,
            branch_hex,
            branch,
            ZCASH_REFUND_HEIGHT - refund.zcash_refund_blocks(),
        ),
        direction,
        bridge_endpoint,
    )
}

/// A profile, its Zcash branch id (hex and typed), and the Zcash anchor
/// height giving the contract's refund height [`ZCASH_REFUND_HEIGHT`].
type ProfileParameters = (ZecProfileId, &'static str, BranchId, u32);

/// The Zcash refund height of every fixture contract.
const ZCASH_REFUND_HEIGHT: u32 = 120;

fn deployment(
    run_root: &Path,
    swap_id: &str,
    profile: ProfileParameters,
    direction: SwapDirection,
    bridge_endpoint: &str,
) -> ActorDeployment {
    let source_root = run_root.join("actor-source");
    let root = run_root.join("maker-actors");
    let source_config = source_root.join("actor-config.json");
    let program = fs::canonicalize("/usr/bin/true").unwrap();
    let program_identity: [u8; 32] = Sha256::digest(fs::read(&program).unwrap()).into();
    validate_maker_actor_program(&program, program_identity)
        .expect("fixture program satisfies production artifact policy");
    let agreement_basis_time = now();

    if !source_config.exists() {
        for directory in [&source_root, &root] {
            fs::DirBuilder::new().mode(0o700).create(directory).unwrap();
        }
        let agreement = agreement_wire(agreement_basis_time, swap_id, direction, profile);
        let agreement_file = source_root.join("agreement-v2.borsh");
        let claim_key = source_root.join("claim-recovery.key");
        let zcash_key = source_root.join("zcash.key");
        let capability = source_root.join("bridge.capability");
        write_private(&agreement_file, &agreement);
        write_raw_key(&claim_key, 0x7a);
        write_raw_key(&zcash_key, 8);
        write_private(&capability, b"m5_actor_capability_0123456789abcdef");
        let config = json!({
            "schema_version": 3,
            "role": "maker",
            "run_id": "m5-integration-authority",
            "swap_id": swap_id,
            "signed_agreement_file": agreement_file,
            "signed_agreement_sha256": hex::encode(Sha256::digest(&agreement)),
            "role_state_db": source_root.join("unused-source-state.sqlite3"),
            "claim_recovery": {
                "key_id": "m5-integration-authority-claim-v1",
                "key_file": claim_key
            },
            "claim_preimage_file": serde_json::Value::Null,
            "zcash_key_file": zcash_key,
            "bridge": {
                "endpoint": bridge_endpoint,
                "journal_db": source_root.join("unused-source-bridge.sqlite3"),
                "capability_file": capability,
                "runtime": {
                    "sidecar_role": "maker",
                    "compatibility": "lee_v0_4_1",
                    "chain_id": "06".repeat(32),
                    "channel_id": "08".repeat(32),
                    "genesis_block_hash": "07".repeat(32),
                    "escrow_program_id": "01".repeat(32),
                    "signer_account_id": "03".repeat(32)
                },
                "request_timeout_millis": 5000
            },
            "zebra": {
                "route": {
                    "kind": "deterministic_local",
                    "endpoint": "http://127.0.0.1:19101",
                    "cookie_file": null
                },
                "identity": {
                    "network": "regtest",
                    "rpc_chain": "test",
                    "consensus_branch_id": profile.1,
                    "genesis_hash": "77".repeat(32)
                },
                "counterparty_scan_blocks": 1000
            },
            "lez_discovery_window": {"start_height": 1, "max_blocks": 256},
            "zcash_funding_outpoints": if direction == SwapDirection::TakerSellsLez {
                json!([{
                    "transaction_id": "aa".repeat(32),
                    "output_index": 0
                }])
            } else {
                json!([])
            }
        });
        write_private(&source_config, &serde_json::to_vec_pretty(&config).unwrap());
    }

    let loaded = ActorConfig::load_private(&source_config).expect("valid source Maker config");
    assert_eq!(loaded.role(), ActorRole::Maker);
    loaded
        .load_activate_material()
        .expect("source Maker activation material");
    ActorDeployment {
        root,
        source_config,
        program,
        program_sha256: hex::encode(program_identity),
        claim_key: source_root.join("claim-recovery.key"),
        agreement_basis_time,
    }
}

/// The test profile, its Zcash branch id, and the Zcash anchor height giving
/// the contract's refund height 120: the Taker-reveals-first local profile
/// for `TakerSellsLez` (an older profile is refused there), V1 otherwise.
#[allow(dead_code)]
pub fn profile_for(direction: SwapDirection) -> ProfileParameters {
    match direction {
        SwapDirection::TakerSellsForeign => (
            ZecProfileId::DeterministicLocalV1,
            "c8e71055",
            BranchId::Nu6_2,
            116,
        ),
        SwapDirection::TakerSellsLez => (
            ZecProfileId::DeterministicLocalV3,
            "77190ad9",
            BranchId::Nu7,
            112,
        ),
    }
}

/// The signed refund plan: in `TakerSellsLez` the later refund is the LEZ
/// deadline itself and the earlier (Zcash) one is declared at it minus the
/// margin; in `TakerSellsForeign` the earlier (LEZ) refund's bound follows it.
#[allow(dead_code)]
pub fn refund_plan_for(direction: SwapDirection, basis_time: u64) -> ZecRefundPlanV1 {
    refund_plan(direction, profile_for(direction), basis_time)
}

fn refund_plan(
    direction: SwapDirection,
    (profile, _, _, anchor_height): ProfileParameters,
    basis_time: u64,
) -> ZecRefundPlanV1 {
    match direction {
        SwapDirection::TakerSellsForeign => ZecRefundPlanV1::new(
            basis_time,
            anchor_height,
            (basis_time + 60) * 1_000,
            basis_time + 90,
        ),
        SwapDirection::TakerSellsLez => {
            let refund = lez_zec_swap_sdk::ZecRefundProfile::for_id(profile);
            let lez_refund_at = basis_time + refund.lez_refund_delay().value();
            ZecRefundPlanV1::new(
                basis_time,
                anchor_height,
                (lez_refund_at - refund.required_margin().value()) * 1_000,
                lez_refund_at,
            )
        }
    }
}

fn agreement_wire(
    basis_time: u64,
    swap_id: &str,
    direction: SwapDirection,
    parameters: ProfileParameters,
) -> Vec<u8> {
    let maker_secret = SecretKey::from_slice(&[8; 32]).unwrap();
    let taker_secret = SecretKey::from_slice(&[2; 32]).unwrap();
    let maker_public = PublicKey::from_secret_key(&Secp256k1::signing_only(), &maker_secret);
    let taker_public = PublicKey::from_secret_key(&Secp256k1::signing_only(), &taker_secret);
    let maker_hash = pubkey_hash(&maker_public);
    let taker_hash = pubkey_hash(&taker_public);
    let escrow_program = [1; 32];
    let onchain_swap_id = derive_lez_swap_id_v1(swap_id.as_bytes());
    let secret_digest: [u8; 32] = Sha256::digest(CLAIM_PREIMAGE).into();
    let (zcash_funder_hash, zcash_claimant_hash) = match direction {
        SwapDirection::TakerSellsForeign => (taker_hash, maker_hash),
        SwapDirection::TakerSellsLez => (maker_hash, taker_hash),
    };
    let (profile, _, branch, _) = parameters;
    let binding = ZecSwapBinding::new(
        profile,
        ExpectedBip199Output::new(
            NetworkType::Regtest,
            branch,
            Zatoshis::from_u64(10_000).unwrap(),
            Bip199Contract::for_profile(
                profile,
                ZCASH_REFUND_HEIGHT,
                zcash_funder_hash,
                secret_digest,
                zcash_claimant_hash,
            ),
        ),
    )
    .unwrap();
    let body = ZecAgreementBodyV1::new(
        swap_id.to_owned(),
        direction,
        ZecProfileRecordV1::from(profile),
        ZecParticipantsV1::new(
            ZecParticipantIdentityV1::new([3; 32], maker_public.serialize()),
            ZecParticipantIdentityV1::new([4; 32], taker_public.serialize()),
        ),
        secret_digest,
        ZecLezTermsV1::new(
            LezChainIdentityV1::new(LezEnvironmentV1::DeterministicLocalV0_4, [8; 32], [7; 32]),
            escrow_program,
            LezAssetV1::Native {
                authenticated_transfer_program_id: [0; 32],
            },
            25_000,
            // One escrow account: the metadata account is the custody account.
            derive_lez_escrow_account(&escrow_program, &onchain_swap_id),
            derive_lez_escrow_account(&escrow_program, &onchain_swap_id),
        ),
        ZecSwapBindingRecordV1::from_binding(&binding),
        ZecTransactionPolicyV1::new(
            [12; 32],
            ZcashTransparentDestinationV1::p2pkh(zcash_funder_hash),
            1,
            1,
            ZcashTransparentDestinationV1::p2pkh(zcash_claimant_hash),
            1,
            ZcashTransparentDestinationV1::p2pkh(zcash_funder_hash),
            1,
            40,
        ),
        refund_plan(direction, parameters, basis_time),
        NegotiationTranscriptV1::new([9; 32], [10; 32], basis_time + 300),
    );
    let commitment = body.commitment();
    let record = ZecAgreementRecordV1::from_parts(
        ZEC_CONCRETE_AGREEMENT_SCHEMA_V2,
        body,
        commitment,
        sign(commitment, &maker_secret),
        sign(commitment, &taker_secret),
    );
    ZecAgreementV1::validate_at(record, UnixSeconds::new(basis_time))
        .unwrap()
        .encode_wire()
        .unwrap()
}

fn sign(commitment: [u8; 32], secret: &SecretKey) -> [u8; 64] {
    let mut signature =
        Secp256k1::signing_only().sign_ecdsa(&Message::from_digest(commitment), secret);
    signature.normalize_s();
    signature.serialize_compact()
}

fn pubkey_hash(public: &PublicKey) -> [u8; 20] {
    match lez_zec_swap_sdk::p2pkh_address(public) {
        TransparentAddress::PublicKeyHash(hash) => hash,
        TransparentAddress::ScriptHash(_) => unreachable!(),
    }
}

fn write_private(path: &Path, bytes: &[u8]) {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .unwrap();
    file.write_all(bytes).unwrap();
    file.sync_all().unwrap();
}

fn write_raw_key(path: &Path, byte: u8) {
    write_private(path, &[byte; 32]);
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}
