//! The values a LEZ v0.4.0 account signs for a public transaction.
//!
//! This restates `lee::public_transaction::Message::message_with_keys` of
//! LEZ v0.4.0 for the one case the swap uses: a transaction whose only
//! signer is an aggregate BIP-340 key at nonce 0, rotating to the same key.
//! It shares no code with LEZ and is pinned by a known answer `lee` v0.4.0
//! prints.
//!
//! The agreement's aggregate-signed "message hashes" hold
//! [`lez_aggregate_signed_digest`]: the 32 bytes the aggregate key's BIP-340
//! signature is over. [`lez_public_message_hash`] is the plain hash of the
//! message bytes, an identifier of them that no key signs directly.

use sha2::{Digest as _, Sha256};

/// Domain of the hash of a public transaction message.
pub const LEZ_PUBLIC_MESSAGE_PREFIX: &[u8; 32] = b"/LEE/v0.3/Message/Public/\0\0\0\0\0\0\0";
/// Domain of the value each signer of a public transaction signs.
pub const LEZ_PUBLIC_KEYED_MESSAGE_PREFIX: &[u8; 32] = b"/LEE/v0.3/KeyedMessage/Public/\0\0";
/// Domain of the commitment a LEZ account stores for a BIP-340 key.
pub const LEZ_SCHNORR_KEY_COMMITMENT_DOMAIN: &[u8; 32] = b"/LEE/v0.3/KeyCommitment/Schnorr/";
/// Borsh discriminant of the Schnorr key type in a signing-key state.
const SCHNORR_KEY_TYPE: u8 = 0;

/// `SHA256(PREFIX || exact_message_bytes)`: the hash of the borsh bytes of an
/// unsigned public transaction message.
#[must_use]
pub fn lez_public_message_hash(exact_message_bytes: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(LEZ_PUBLIC_MESSAGE_PREFIX);
    hasher.update(exact_message_bytes);
    hasher.finalize().into()
}

/// The 32 bytes the aggregate key `aggregate_x_only_key` signs for the
/// message `exact_message_bytes`, of which its account is the only signer:
/// `SHA256(KEYED_PREFIX || message hash || 0x00 || SHA256(KEY_DOMAIN || key))`.
///
/// The trailing 33 bytes are the key state the account rotates to, which for
/// an aggregate account is the same key.
#[must_use]
pub fn lez_aggregate_signed_digest(
    exact_message_bytes: &[u8],
    aggregate_x_only_key: &[u8; 32],
) -> [u8; 32] {
    let mut key_commitment = Sha256::new();
    key_commitment.update(LEZ_SCHNORR_KEY_COMMITMENT_DOMAIN);
    key_commitment.update(aggregate_x_only_key);
    let mut hasher = Sha256::new();
    hasher.update(LEZ_PUBLIC_KEYED_MESSAGE_PREFIX);
    hasher.update(lez_public_message_hash(exact_message_bytes));
    hasher.update([SCHNORR_KEY_TYPE]);
    hasher.update(key_commitment.finalize());
    hasher.finalize().into()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Borsh bytes of a `lee::public_transaction::Message` of LEZ v0.4.0: a
    /// root call to an escrow actor whose only signer and fee payer is the
    /// aggregate account of [`AGGREGATE_KEY`], at nonce 0.
    const MESSAGE: &[&str] = &[
        "0200000093696e189ee9273e3f186b409e896c7e807fd6405ffa1b60cd43e445",
        "9953a8f4e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5",
        "e5e5e5e500a3b531a5663f74825b2aade813c53fe1c042a1a7c1512e1966f4bd",
        "b43e31aa7be5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5",
        "e5e5e5e5e50101000000a3b531a5663f74825b2aade813c53fe1c042a1a7c151",
        "2e1966f4bdb43e31aa7b000000000000000093696e189ee9273e3f186b409e89",
        "6c7e807fd6405ffa1b60cd43e4459953a8f4e5e5e5e5e5e5e5e5e5e5e5e5e5e5",
        "e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e504000000040b0b0b01000000a3b5",
        "31a5663f74825b2aade813c53fe1c042a1a7c1512e1966f4bdb43e31aa7b0000",
        "000000000000000000000000000001a3b531a5663f74825b2aade813c53fe1c0",
        "42a1a7c1512e1966f4bdb43e31aa7ba086010000000000000000000000000000",
        "a863000000000000000000000000000200000001e5e5e5e5e5e5e5e5e5e5e5e5",
        "e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e50b0b0b0b0b0b0b0b0b0b0b0b",
        "0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b0b00000a0588525aa0471d8e1d",
        "76e883b30a5f1446cb16e3005ab3f6380b94f14165ff",
    ];
    /// LEZ v0.4.0's own vector: the nonce-0 key of the account secret [7; 32].
    const AGGREGATE_KEY: &str = "c633dbb2522dd340094b469d8a4b2acb067731140e2e4880978269116aa05d8c";

    fn decode(hex: &str) -> Vec<u8> {
        use bitcoin::hex::FromHex as _;
        Vec::<u8>::from_hex(hex).expect("fixture hex")
    }

    fn decode32(hex: &str) -> [u8; 32] {
        decode(hex).try_into().expect("32 bytes")
    }

    #[test]
    fn the_aggregate_signed_digest_is_the_one_lee_v0_4_0_computes() {
        let message = decode(&MESSAGE.concat());
        let key = decode32(AGGREGATE_KEY);
        // `Message::message_with_keys(&[key state])` printed by lee v0.4.0.
        assert_eq!(
            lez_aggregate_signed_digest(&message, &key),
            decode32("338e87d0c8410092ab91ab63b362c98a2d9dd9e915a7346f80ed5ef9425e3700")
        );
        assert_eq!(
            lez_public_message_hash(&message),
            decode32("be6475cdfc5138baf8b0ac5ff5aa3eaf548b1a319894d2df21df8092d9ee2201")
        );
    }

    #[test]
    fn the_signed_digest_binds_the_message_and_the_key() {
        let message = decode(&MESSAGE.concat());
        let key = decode32(AGGREGATE_KEY);
        let signed = lez_aggregate_signed_digest(&message, &key);
        assert_ne!(signed, lez_public_message_hash(&message));

        let mut other_message = message.clone();
        *other_message.last_mut().expect("nonempty") ^= 1;
        assert_ne!(lez_aggregate_signed_digest(&other_message, &key), signed);

        let mut other_key = key;
        other_key[0] ^= 1;
        assert_ne!(lez_aggregate_signed_digest(&message, &other_key), signed);
    }
}
