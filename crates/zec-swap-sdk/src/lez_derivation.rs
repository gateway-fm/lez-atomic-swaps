//! Dependency-light LEZ v0.4.0 account derivations.
//!
//! Every function here restates a derivation of LEZ v0.4.0 without depending
//! on it, and is pinned by known answers taken from that release:
//!
//! - `lee_core::account::AccountId::for_initial_key` and
//!   `AccountId::for_public_pda`;
//! - `lee::signature` (`signing_keys.rs`, `schnorr.rs`): the per-nonce key of
//!   a public account secret and its key commitment;
//! - the escrow program's `witnessed_account_id` and `escrow_account_id`.

use secp256k1::{Keypair, Secp256k1, SecretKey};
use sha2::{Digest, Sha256};
use zeroize::Zeroize as _;

const LEZ_SWAP_ID_V1_DOMAIN: &[u8] = b"logos.gateway.lez-swap-id.v1\0";

/// `lee::signature::Schnorr`: domain of a BIP-340 key's commitment.
const SCHNORR_KEY_COMMITMENT_DOMAIN: &[u8; 32] = b"/LEE/v0.3/KeyCommitment/Schnorr/";
/// `lee::signature::Schnorr`: domain of the key generation from a seed.
const SCHNORR_KEYGEN_DOMAIN: &[u8; 32] = b"/LEE/v0.3/KeyGen/Schnorr/\0\0\0\0\0\0\0";
/// `lee::signature`: domain of an account secret's per-nonce key seed.
const KEY_SEED_DOMAIN: &[u8; 32] = b"/LEE/v0.3/KeySeed/\0\0\0\0\0\0\0\0\0\0\0\0\0\0";
/// `AccountId::for_initial_key`: inner domain for a Schnorr initial key.
const PUBLIC_ACCOUNT_ID_SCHNORR_PREFIX: &[u8; 32] = b"/LEE/v0.3/AccountId/Public/Schn/";
/// `AccountId::for_initial_key`: outer domain.
const PUBLIC_ACCOUNT_ID_PREFIX: &[u8; 32] = b"/LEE/v0.3/AccountId/Public/\0\0\0\0\0";
/// `AccountId::for_public_pda`: domain of a program-derived account.
const PROGRAM_DERIVED_ACCOUNT_ID_PREFIX: &[u8; 32] = b"/LEE/v0.2/AccountId/PDA/\0\0\0\0\0\0\0\0";
/// Borsh discriminant of `lee_core::signing_key::KeyType::Schnorr`.
const SCHNORR_KEY_TYPE: u8 = 0;

/// The native token program's account id: the owner of every native balance.
pub const LEZ_NATIVE_TOKEN_PROGRAM_ID: [u8; 32] = [0; 32];

/// Derives the deterministic on-chain swap identifier from an application identifier.
#[must_use]
pub fn derive_lez_swap_id_v1(application_swap_id: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(LEZ_SWAP_ID_V1_DOMAIN);
    hasher.update(application_swap_id);
    hasher.finalize().into()
}

/// The commitment a LEZ account stores for the BIP-340 key `x_only_public_key`.
#[must_use]
pub fn derive_lez_schnorr_key_commitment(x_only_public_key: &[u8; 32]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(SCHNORR_KEY_COMMITMENT_DOMAIN);
    hasher.update(x_only_public_key);
    hasher.finalize().into()
}

/// The public account whose nonce-0 key is the BIP-340 key `x_only_public_key`.
///
/// This is the account of an aggregate key: nobody holds a LEZ account secret
/// for it, and its only transaction is signed at nonce 0.
#[must_use]
pub fn derive_lez_public_account_from_x_only_key(x_only_public_key: &[u8; 32]) -> [u8; 32] {
    public_account_of_key_commitment(&derive_lez_schnorr_key_commitment(x_only_public_key))
}

/// The public account a 32-byte LEZ account secret holds.
///
/// The account id commits to the secret's nonce-0 Schnorr key; later keys
/// rotate without changing it.
///
/// # Panics
///
/// Never in practice: LEZ takes the first of 256 hash outputs that is a valid
/// secp256k1 scalar, and so does this.
#[must_use]
pub fn derive_lez_public_account_from_secret(secret: &[u8; 32]) -> [u8; 32] {
    derive_lez_public_account_from_x_only_key(&initial_x_only_public_key(secret))
}

/// A public program-derived account of the program deployed at
/// `program_account_id`.
#[must_use]
pub fn derive_lez_public_pda(program_account_id: &[u8; 32], seed: &[u8; 32]) -> [u8; 32] {
    let mut preimage = [0_u8; 96];
    preimage[..32].copy_from_slice(PROGRAM_DERIVED_ACCOUNT_ID_PREFIX);
    preimage[32..64].copy_from_slice(program_account_id);
    preimage[64..].copy_from_slice(seed);
    Sha256::digest(preimage).into()
}

/// A swap's escrow account: it carries the escrow state and the custody.
#[must_use]
pub fn derive_lez_escrow_account(
    escrow_program_account_id: &[u8; 32],
    onchain_swap_id: &[u8; 32],
) -> [u8; 32] {
    derive_lez_public_pda(escrow_program_account_id, onchain_swap_id)
}

/// Derives the LEZ v0.2 account ID for one exact x-only signing public key.
///
/// The domain is pinned to LEZ v0.2.0 commit
/// `a58fbce2ff48c58b7bb5001b1a27e64b9596ee3a` and its
/// `lee/state_machine/src/signature/public_key.rs` implementation.
#[must_use]
pub fn derive_lez_public_account_v0_2(x_only_public_key: &[u8; 32]) -> [u8; 32] {
    const PREFIX: &[u8; 32] = b"/LEE/v0.3/AccountId/Public/\0\0\0\0\0";
    let mut hasher = Sha256::new();
    hasher.update(PREFIX);
    hasher.update(x_only_public_key);
    hasher.finalize().into()
}

/// Derives a public LEZ v0.2 PDA byte-for-byte like pinned `lee_core` v0.2.0.
#[must_use]
pub fn derive_lez_public_pda_v1(program_id: &[u32; 8], seed: &[u8; 32]) -> [u8; 32] {
    const PREFIX: &[u8; 32] = b"/LEE/v0.2/AccountId/PDA/\0\0\0\0\0\0\0\0";
    let mut preimage = [0_u8; 96];
    preimage[..32].copy_from_slice(PREFIX);
    for (index, word) in program_id.iter().enumerate() {
        let offset = 32 + index * 4;
        preimage[offset..offset + 4].copy_from_slice(&word.to_le_bytes());
    }
    preimage[64..].copy_from_slice(seed);
    Sha256::digest(preimage).into()
}

/// Derives a public NSSA PDA byte-for-byte like the LEZ v0.1.2 runtime.
///
/// The explicit versioned name prevents compatibility evidence from being mislabeled as LEZ
/// v0.2 evidence. The two runtimes use different domain separators for otherwise identical PDA
/// inputs.
#[must_use]
pub fn derive_nssa_v0_1_2_public_pda_v1(program_id: &[u32; 8], seed: &[u8; 32]) -> [u8; 32] {
    const PREFIX: &[u8; 32] = b"/NSSA/v0.2/AccountId/PDA/\0\0\0\0\0\0\0";
    let mut preimage = [0_u8; 96];
    preimage[..32].copy_from_slice(PREFIX);
    for (index, word) in program_id.iter().enumerate() {
        let offset = 32 + index * 4;
        preimage[offset..offset + 4].copy_from_slice(&word.to_le_bytes());
    }
    preimage[64..].copy_from_slice(seed);
    Sha256::digest(preimage).into()
}

/// Derives the v1 escrow metadata PDA from the exact escrow program and on-chain swap ID.
#[must_use]
pub fn derive_lez_metadata_account_v1(
    escrow_program_id: &[u32; 8],
    onchain_swap_id: &[u8; 32],
) -> [u8; 32] {
    derive_lez_public_pda_v1(escrow_program_id, onchain_swap_id)
}

/// Derives the escrow metadata PDA for the pinned LEZ v0.1.2 NSSA runtime.
#[must_use]
pub fn derive_nssa_v0_1_2_metadata_account_v1(
    escrow_program_id: &[u32; 8],
    onchain_swap_id: &[u8; 32],
) -> [u8; 32] {
    derive_nssa_v0_1_2_public_pda_v1(escrow_program_id, onchain_swap_id)
}

/// Derives native custody using pinned SPEL `custody`/swap multi-seed semantics.
#[must_use]
pub fn derive_lez_native_custody_account_v1(
    escrow_program_id: &[u32; 8],
    onchain_swap_id: &[u8; 32],
) -> [u8; 32] {
    let mut custody_label = [0_u8; 32];
    custody_label[..7].copy_from_slice(b"custody");
    let mut combined = Sha256::new();
    combined.update(custody_label);
    combined.update(onchain_swap_id);
    derive_lez_public_pda_v1(escrow_program_id, &combined.finalize().into())
}

/// Derives native custody for the pinned LEZ v0.1.2 NSSA runtime.
#[must_use]
pub fn derive_nssa_v0_1_2_native_custody_account_v1(
    escrow_program_id: &[u32; 8],
    onchain_swap_id: &[u8; 32],
) -> [u8; 32] {
    let mut custody_label = [0_u8; 32];
    custody_label[..7].copy_from_slice(b"custody");
    let mut combined = Sha256::new();
    combined.update(custody_label);
    combined.update(onchain_swap_id);
    derive_nssa_v0_1_2_public_pda_v1(escrow_program_id, &combined.finalize().into())
}

/// Derives an exact LEZ v0.2 associated-token account from program, owner, and definition.
#[must_use]
pub fn derive_lez_token_account_v1(
    ata_program_id: &[u32; 8],
    owner: &[u8; 32],
    definition: &[u8; 32],
) -> [u8; 32] {
    let mut seed = Sha256::new();
    seed.update(owner);
    seed.update(definition);
    derive_lez_public_pda_v1(ata_program_id, &seed.finalize().into())
}

/// Derives an associated-token account for the pinned LEZ v0.1.2 NSSA runtime.
#[must_use]
pub fn derive_nssa_v0_1_2_token_account_v1(
    ata_program_id: &[u32; 8],
    owner: &[u8; 32],
    definition: &[u8; 32],
) -> [u8; 32] {
    let mut seed = Sha256::new();
    seed.update(owner);
    seed.update(definition);
    derive_nssa_v0_1_2_public_pda_v1(ata_program_id, &seed.finalize().into())
}

/// `Sha256(PUBLIC_ACCOUNT_ID_PREFIX || Sha256(PREFIX_SCHNORR || commitment))`.
fn public_account_of_key_commitment(key_commitment: &[u8; 32]) -> [u8; 32] {
    let mut preimage = [0_u8; 64];
    preimage[..32].copy_from_slice(PUBLIC_ACCOUNT_ID_SCHNORR_PREFIX);
    preimage[32..].copy_from_slice(key_commitment);
    let key_hash: [u8; 32] = Sha256::digest(preimage).into();
    preimage[..32].copy_from_slice(PUBLIC_ACCOUNT_ID_PREFIX);
    preimage[32..].copy_from_slice(&key_hash);
    Sha256::digest(preimage).into()
}

/// The x-only public key of `secret`'s nonce-0 Schnorr key.
fn initial_x_only_public_key(secret: &[u8; 32]) -> [u8; 32] {
    let mut seed_hasher = Sha256::new();
    seed_hasher.update(KEY_SEED_DOMAIN);
    seed_hasher.update(secret);
    seed_hasher.update([SCHNORR_KEY_TYPE]);
    seed_hasher.update(0_u128.to_le_bytes());
    let mut seed: [u8; 32] = seed_hasher.finalize().into();
    let key = (0..=u8::MAX)
        .find_map(|counter| {
            let mut hasher = Sha256::new();
            hasher.update(SCHNORR_KEYGEN_DOMAIN);
            hasher.update(seed);
            hasher.update([counter]);
            let mut candidate: [u8; 32] = hasher.finalize().into();
            let key = SecretKey::from_slice(&candidate).ok();
            candidate.zeroize();
            key
        })
        .expect("one of 256 candidates is a valid scalar");
    seed.zeroize();
    Keypair::from_secret_key(&Secp256k1::new(), &key)
        .x_only_public_key()
        .0
        .serialize()
}

#[cfg(test)]
mod tests {
    use sha2::{Digest as _, Sha256};

    use super::*;

    /// LEZ v0.4.0 `signing_keys.rs::signing_key_known_answers`: the nonce-0
    /// key of the account secret `[7; 32]`.
    const SECRET_SEVEN_INITIAL_KEY: &str =
        "c633dbb2522dd340094b469d8a4b2acb067731140e2e4880978269116aa05d8c";
    const SECRET_SEVEN_KEY_COMMITMENT: &str =
        "0a0588525aa0471d8e1d76e883b30a5f1446cb16e3005ab3f6380b94f14165ff";
    /// `lee::signature::public_account_id` of the secrets `[byte; 32]`.
    const SECRET_ACCOUNTS: [(u8, &str); 3] = [
        (
            7,
            "a3b531a5663f74825b2aade813c53fe1c042a1a7c1512e1966f4bdb43e31aa7b",
        ),
        (
            0x11,
            "b06417dec9d648a26929fe8f2785f6de8284f3ad2df02808ccfc816c26c41324",
        ),
        (
            0x22,
            "ef5802a1211efdae4415bd31b61e22b95494ce4a8cbd63ee8f9a8d773d91a5be",
        ),
    ];
    /// `AccountId::for_initial_key` of the key commitment `[7; 32]`, which
    /// LEZ's own test prints as `N2k68narJVM21VGmt8V6nM5o9E38ASXxAwvLZzt7XjE`.
    const COMMITMENT_SEVEN_ACCOUNT: &str =
        "05632aee65b44d0049d2bdef740a5528d4174a379147586752b5a3943a7bf809";
    /// `AccountId::for_public_pda` of program `[0xE5; 32]` and seed `[11; 32]`.
    const PDA_E5_11: &str = "93696e189ee9273e3f186b409e896c7e807fd6405ffa1b60cd43e4459953a8f4";

    fn hex32(value: &str) -> [u8; 32] {
        hex::decode(value).unwrap().try_into().unwrap()
    }

    #[test]
    fn an_account_secret_gives_the_initial_key_lez_derives() {
        assert_eq!(
            hex::encode(initial_x_only_public_key(&[7; 32])),
            SECRET_SEVEN_INITIAL_KEY
        );
    }

    #[test]
    fn a_key_commitment_gives_the_account_lez_derives() {
        assert_eq!(
            hex::encode(public_account_of_key_commitment(&[7; 32])),
            COMMITMENT_SEVEN_ACCOUNT
        );
    }

    #[test]
    fn account_ids_match_lee_v0_4_0() {
        for (secret, account) in SECRET_ACCOUNTS {
            assert_eq!(
                hex::encode(derive_lez_public_account_from_secret(&[secret; 32])),
                account
            );
        }
        let aggregate = hex32(SECRET_SEVEN_INITIAL_KEY);
        assert_eq!(
            hex::encode(derive_lez_schnorr_key_commitment(&aggregate)),
            SECRET_SEVEN_KEY_COMMITMENT
        );
        assert_eq!(
            hex::encode(derive_lez_public_account_from_x_only_key(&aggregate)),
            SECRET_ACCOUNTS[0].1
        );
    }

    #[test]
    fn an_escrow_account_is_the_programs_pda_of_the_swap_id() {
        assert_eq!(
            hex::encode(derive_lez_public_pda(&[0xE5; 32], &[11; 32])),
            PDA_E5_11
        );
        assert_eq!(
            derive_lez_escrow_account(&[0xE5; 32], &[11; 32]),
            derive_lez_public_pda(&[0xE5; 32], &[11; 32])
        );
        assert_ne!(
            derive_lez_escrow_account(&[0xE5; 32], &[11; 32]),
            derive_lez_escrow_account(&[0xE5; 32], &[12; 32])
        );
        assert_ne!(
            derive_lez_escrow_account(&[0xE5; 32], &[11; 32]),
            derive_lez_escrow_account(&[0xE6; 32], &[11; 32])
        );
    }

    #[test]
    fn a_public_account_is_domain_separated() {
        let public_key = [7_u8; 32];
        let unprefixed: [u8; 32] = Sha256::digest(public_key).into();
        assert_ne!(
            derive_lez_public_account_from_x_only_key(&public_key),
            unprefixed
        );
        assert_ne!(
            derive_lez_public_account_from_x_only_key(&public_key),
            derive_lez_schnorr_key_commitment(&public_key)
        );
    }

    #[test]
    fn v0_2_public_account_matches_official_default_identities() {
        let maker: [u8; 32] =
            hex::decode("1b84c5567b126440995d3ed5aaba0565d71e1834604819ff9c17f5e9d5dd078f")
                .unwrap()
                .try_into()
                .unwrap();
        let taker: [u8; 32] =
            hex::decode("4d4b6cd1361032ca9bd2aeb9d900aa4d45d9ead80ac9423374c451a7254d0766")
                .unwrap()
                .try_into()
                .unwrap();

        assert_eq!(
            hex::encode(derive_lez_public_account_v0_2(&maker)),
            "94b3cefdc7335256e802987a50f336cfed7053992c3bcc318054a0e3d8956166"
        );
        assert_eq!(
            hex::encode(derive_lez_public_account_v0_2(&taker)),
            "1e916b03cf49c0e6a03feecf124536d867f45c5e7cf82a108d1377120ee28ccc"
        );
    }

    #[test]
    fn v0_2_public_account_is_domain_separated() {
        let public_key = [7_u8; 32];
        let unprefixed: [u8; 32] = Sha256::digest(public_key).into();
        assert_ne!(derive_lez_public_account_v0_2(&public_key), unprefixed);
    }
}
