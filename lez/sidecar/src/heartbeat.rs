//! The devnet finality heartbeat's transaction: one native transfer of one
//! LEZ unit from a funded devnet account to another, signed locally. It is
//! the smallest state change a plain funded account can make on LEZ v0.4.1
//! and carries no escrow, no terms and no program deployment; the heartbeat
//! service (`lez-heartbeat`) submits one every few seconds to keep finality
//! moving on an otherwise quiet devnet chain (logos-blockchain#3643).

use lee::{AccountId, PublicTransaction};
use lee_core::signing_key::SigningKeyState;
use lez_bridge_protocol::PreparedTransaction;

use crate::{
    NativePrepareError,
    message_signer::{MessageSigner, witness_binds},
    prepared_from_transaction,
    transactions::native_transfer,
};

/// One signed transfer of one unit from the signer's account to `recipient`
/// at the sender's current `nonce`.
///
/// `stored_key` is the sender's signing key read with that nonce (the
/// signature program's actor state on the account); at a nonce above 0 it is
/// required. The recipient must be an account that exists.
///
/// # Errors
///
/// Rejects a witness that does not authenticate the sender, and a
/// transaction over the protocol's exact-byte bound.
pub fn prepare_unit_transfer(
    signer: &dyn MessageSigner,
    zone: &[u8; 32],
    recipient: AccountId,
    nonce: u128,
    stored_key: Option<SigningKeyState>,
) -> Result<PreparedTransaction, NativePrepareError> {
    let sender = signer.account_id();
    if nonce != 0 && stored_key.is_none() {
        return Err(NativePrepareError::SigningKeyUnavailable);
    }
    let message = native_transfer(sender, recipient, 1, nonce, None);
    let witnesses = signer
        .witness(&message, zone)
        .map_err(|_| NativePrepareError::InvalidSignature)?;
    if !witness_binds(&witnesses, &message, zone, sender, stored_key) {
        return Err(NativePrepareError::InvalidSignature);
    }
    prepared_from_transaction(&PublicTransaction::new(message, witnesses))
}
