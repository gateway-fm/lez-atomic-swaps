//! Who signs the sidecar's planned public transactions (ADR 0226).
//!
//! The planner builds every message, chooses every nonce and fee and records
//! the exact bytes it will submit; a signer only turns one message into its
//! witness entry. On LEZ v0.4.1 an account's signing key rotates with every
//! nonce and the signed value covers the chain's zone and the key the account
//! rotates to, so a signer is handed the whole message, not a hash: it
//! recomputes the hash itself, requires that its account is the message's
//! only signer, derives the key at the nonce the message names and the key at
//! the next nonce, and returns `auth_data` and `next`.
//!
//! # Zone
//!
//! The signed value is `message.message_with_keys(zone, &[next])`, where the
//! zone is the chain's [`crate::transactions::genesis_zone`]. The sidecar
//! derives the zone it expects from its runtime descriptor's channel id and
//! genesis block hash and refuses a sequencer whose `getZoneId` differs. A
//! [`KeyFileSigner`] signs in the zone it is given. The wallet module signs in
//! its own zone (its configured `zone_id`, else the sequencer's `getZoneId`);
//! the socket carries no zone, so the sidecar checks the returned entry with
//! [`witness_binds`] in the zone it expects, and a wallet attached to another
//! chain produces an entry that does not bind.
//!
//! Two signers exist: the role's own account secret ([`KeyFileSigner`]) and
//! the LEZ wallet as a Logos module holding that secret
//! ([`WalletModuleSigner`]), reached over an owner-only unix socket.
//!
//! # Key file
//!
//! A key file holds one line: the 32-byte account secret
//! (`lee::signature::PublicAccountSecret`) as 64 hex characters, optionally
//! followed by one newline. The account id is
//! `lee::signature::public_account_id(secret)`.
//!
//! # Wallet-module signer socket
//!
//! One request per connection on a unix stream socket; each side sends one
//! JSON object on one line terminated by `\n`.
//!
//! Request:
//!
//! ```json
//! {"account_id": "<64 hex>", "message": "<hex>"}
//! ```
//!
//! - `account_id`: the 32 bytes of the account that must sign.
//! - `message`: the borsh encoding of `lee::public_transaction::Message`
//!   (`Message::to_bytes`), at most [`MAX_MESSAGE_BYTES`] bytes.
//!
//! The module must refuse unless it holds the secret of `account_id`, the
//! bytes decode to a message with nothing trailing, and the message's
//! `nonces` map has exactly one entry, for `account_id`. It then signs as
//! `lee::signature::Signer::new(secret, nonce, Schnorr, Schnorr)` over
//! `message.message_with_keys(zone, &[signer.next()])` in its own zone.
//!
//! Response, success:
//!
//! ```json
//! {"auth_data": "<hex>", "next": "<66 hex>"}
//! ```
//!
//! - `auth_data`: the witness entry's authentication data: at nonce 0 the
//!   33-byte initial key state, then in every case the 64-byte BIP-340
//!   signature and the 32-byte x-only public key (129 or 96 bytes).
//! - `next`: the 33-byte borsh `SigningKeyState` the account rotates to
//!   (one key-type byte, `00` for Schnorr, then the 32-byte key commitment).
//!
//! Response, refusal: `{"error": "<text>"}`. A response line is at most
//! [`MAX_RESPONSE_BYTES`] bytes. Anything else is malformed.

use std::{
    fmt,
    io::{BufRead as _, BufReader, Write as _},
    os::unix::{fs::FileTypeExt as _, net::UnixStream},
    path::{Path, PathBuf},
    time::Duration,
};

use lee::{
    AccountId,
    public_transaction::{Message, WitnessEntry, WitnessSet},
    signature::{PublicAccountSecret, Signer, authenticate, current_key, public_account_id},
};
use lee_core::{
    account::Nonce,
    signing_key::{KeyType, SigningKeyState},
};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

/// How long one signing request may take end to end.
const WALLET_SIGNER_TIMEOUT: Duration = Duration::from_secs(30);
/// The largest response line a signer may send.
pub const MAX_RESPONSE_BYTES: usize = 1024;
/// The largest message a signer is asked to sign: twice the bound on a whole
/// escrow transaction.
#[allow(
    clippy::cast_possible_truncation,
    reason = "the bound is a small constant"
)]
pub const MAX_MESSAGE_BYTES: usize = 2 * lez_escrow::ESCROW_TRANSACTION_BYTES_BOUND as usize;

/// Why a signer produced no usable witness.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MessageSignerError {
    /// The signer could not be reached or did not answer in time.
    Unavailable,
    /// The signer answered with something that is not a witness.
    Malformed,
    /// The signer refused (for example: it holds no key for the account).
    Refused,
    /// The message is not one this signer signs: its account is not the
    /// message's only signer.
    NotSoleSigner,
}

impl fmt::Display for MessageSignerError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Unavailable => "the LEZ signer is unavailable",
            Self::Malformed => "the LEZ signer answered with no valid witness",
            Self::Refused => "the LEZ signer refused to sign",
            Self::NotSoleSigner => "the role account is not the message's only signer",
        })
    }
}

impl std::error::Error for MessageSignerError {}

/// The nonce `message` names for `account_id`, if that account is its only
/// signer.
///
/// # Errors
///
/// Returns [`MessageSignerError::NotSoleSigner`] otherwise.
pub fn sole_signer_nonce(
    message: &Message,
    account_id: AccountId,
) -> Result<Nonce, MessageSignerError> {
    let mut nonces = message.nonces.iter();
    match (nonces.next(), nonces.next()) {
        (Some((signer, nonce)), None) if *signer == account_id => Ok(*nonce),
        _ => Err(MessageSignerError::NotSoleSigner),
    }
}

/// Turns one planned public-transaction message into its single witness.
pub trait MessageSigner: Send + Sync + fmt::Debug {
    /// The account whose key signs.
    fn account_id(&self) -> AccountId;

    /// The witness over exactly `message` in `zone`, whose only signer must
    /// be [`Self::account_id`]. A signer that holds its own zone (the wallet
    /// module) signs in that one; the caller checks the entry with
    /// [`witness_binds`] in `zone` before it submits.
    ///
    /// # Errors
    ///
    /// Returns why no witness is available; the caller never submits without one.
    fn witness(&self, message: &Message, zone: &[u8; 32])
    -> Result<WitnessSet, MessageSignerError>;
}

/// The role's own account secret, held in zeroizing memory.
pub struct KeyFileSigner {
    secret_bytes: Zeroizing<[u8; 32]>,
    account_id: AccountId,
}

impl KeyFileSigner {
    /// Keeps the 32-byte account secret.
    #[must_use]
    pub fn new(secret_bytes: Zeroizing<[u8; 32]>) -> Self {
        let account_id = public_account_id(&PublicAccountSecret::new(*secret_bytes));
        Self {
            secret_bytes,
            account_id,
        }
    }

    /// Parses a key file's content: 64 hex characters, with or without one
    /// trailing newline.
    ///
    /// # Errors
    ///
    /// Returns [`MessageSignerError::Malformed`] for anything else.
    pub fn from_key_file_content(content: &[u8]) -> Result<Self, MessageSignerError> {
        let hex_text = content.strip_suffix(b"\n").unwrap_or(content);
        let mut secret = Zeroizing::new([0_u8; 32]);
        if hex_text.len() != 64 {
            return Err(MessageSignerError::Malformed);
        }
        hex::decode_to_slice(hex_text, &mut *secret).map_err(|_| MessageSignerError::Malformed)?;
        Ok(Self::new(secret))
    }
}

impl fmt::Debug for KeyFileSigner {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("KeyFileSigner")
            .field("secret", &"[REDACTED]")
            .field("account_id", &self.account_id)
            .finish_non_exhaustive()
    }
}

impl MessageSigner for KeyFileSigner {
    fn account_id(&self) -> AccountId {
        self.account_id
    }

    fn witness(
        &self,
        message: &Message,
        zone: &[u8; 32],
    ) -> Result<WitnessSet, MessageSignerError> {
        let nonce = sole_signer_nonce(message, self.account_id)?;
        let secret = PublicAccountSecret::new(*self.secret_bytes);
        let signer = Signer::new(&secret, nonce, KeyType::Schnorr, KeyType::Schnorr);
        Ok(WitnessSet::sign(message, zone, &[signer]))
    }
}

/// The LEZ wallet module holding the role's account secret, over its
/// owner-only unix socket. The module documentation defines the protocol.
#[derive(Debug)]
pub struct WalletModuleSigner {
    socket: PathBuf,
    account_id: AccountId,
}

#[derive(Serialize)]
struct SignRequest<'a> {
    account_id: &'a str,
    message: &'a str,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SignResponse {
    auth_data: Option<String>,
    next: Option<String>,
    error: Option<String>,
}

impl WalletModuleSigner {
    /// Binds the socket and the account the wallet signs for.
    ///
    /// # Errors
    ///
    /// Rejects a socket path that is not an existing unix socket.
    pub fn new(
        socket: impl AsRef<Path>,
        account_id: AccountId,
    ) -> Result<Self, MessageSignerError> {
        let socket = socket.as_ref().to_path_buf();
        let metadata =
            std::fs::symlink_metadata(&socket).map_err(|_| MessageSignerError::Unavailable)?;
        if !metadata.file_type().is_socket() {
            return Err(MessageSignerError::Unavailable);
        }
        Ok(Self { socket, account_id })
    }

    fn request(&self, message_bytes: &[u8]) -> Result<SignResponse, MessageSignerError> {
        let mut stream =
            UnixStream::connect(&self.socket).map_err(|_| MessageSignerError::Unavailable)?;
        stream
            .set_read_timeout(Some(WALLET_SIGNER_TIMEOUT))
            .and_then(|()| stream.set_write_timeout(Some(WALLET_SIGNER_TIMEOUT)))
            .map_err(|_| MessageSignerError::Unavailable)?;
        let account = hex::encode(self.account_id.value());
        let message = hex::encode(message_bytes);
        let mut line = serde_json::to_vec(&SignRequest {
            account_id: &account,
            message: &message,
        })
        .map_err(|_| MessageSignerError::Malformed)?;
        line.push(b'\n');
        stream
            .write_all(&line)
            .map_err(|_| MessageSignerError::Unavailable)?;
        let mut response = Vec::new();
        BufReader::new(std::io::Read::take(&stream, MAX_RESPONSE_BYTES as u64))
            .read_until(b'\n', &mut response)
            .map_err(|_| MessageSignerError::Unavailable)?;
        if response.last() != Some(&b'\n') {
            return Err(MessageSignerError::Malformed);
        }
        serde_json::from_slice(&response).map_err(|_| MessageSignerError::Malformed)
    }
}

impl MessageSigner for WalletModuleSigner {
    fn account_id(&self) -> AccountId {
        self.account_id
    }

    /// Sends the message only: the wallet signs in its own zone, and `zone`
    /// is the caller's to check the entry against.
    fn witness(
        &self,
        message: &Message,
        _zone: &[u8; 32],
    ) -> Result<WitnessSet, MessageSignerError> {
        sole_signer_nonce(message, self.account_id)?;
        let message_bytes = message.to_bytes();
        if message_bytes.len() > MAX_MESSAGE_BYTES {
            return Err(MessageSignerError::Malformed);
        }
        let response = self.request(&message_bytes)?;
        if response.error.is_some() {
            return Err(MessageSignerError::Refused);
        }
        let auth_data = hex::decode(response.auth_data.ok_or(MessageSignerError::Malformed)?)
            .map_err(|_| MessageSignerError::Malformed)?;
        let next: SigningKeyState = response
            .next
            .ok_or(MessageSignerError::Malformed)?
            .parse()
            .map_err(|_| MessageSignerError::Malformed)?;
        Ok(WitnessSet::from_raw_parts(vec![WitnessEntry {
            auth_data,
            next,
        }]))
    }
}

/// Whether `witness` is exactly one entry that authenticates `account` as the
/// only signer of `message` in `zone`, as a sequencer of that zone will check
/// it.
///
/// At nonce 0 the entry carries the account's initial key, which must give
/// `account`; `stored_key`, when given, must be that key. At a later nonce
/// the account's current key is the one its previous transaction rotated to,
/// held on chain in the signature program's actor state
/// (`(account, lee_core::signing_key::signature_program_id())`): it must be
/// passed as `stored_key`, and the entry must authenticate against it.
/// Without it nothing binds at a nonce above 0: the key an entry reveals
/// proves nothing about the account.
#[must_use]
pub fn witness_binds(
    witness: &WitnessSet,
    message: &Message,
    zone: &[u8; 32],
    account: AccountId,
    stored_key: Option<SigningKeyState>,
) -> bool {
    let Ok(nonce) = sole_signer_nonce(message, account) else {
        return false;
    };
    let [entry] = witness.entries() else {
        return false;
    };
    let signed = message.message_with_keys(zone, &[entry.next]);
    if nonce == Nonce(0) {
        return current_key(None, account, &entry.auth_data).is_ok_and(|(initial, rest)| {
            stored_key.is_none_or(|stored| stored == initial)
                && authenticate(&initial, &signed, rest, &entry.next).is_ok()
        });
    }
    stored_key
        .is_some_and(|stored| authenticate(&stored, &signed, &entry.auth_data, &entry.next).is_ok())
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeMap, os::unix::net::UnixListener, thread};

    use lee::{Actor, Authority, signature::key_state};

    use super::*;

    const ZONE: [u8; 32] = [0x5A; 32];

    fn secret(tag: u8) -> PublicAccountSecret {
        PublicAccountSecret::new([tag; 32])
    }

    fn key_file_signer(tag: u8) -> KeyFileSigner {
        KeyFileSigner::new(Zeroizing::new([tag; 32]))
    }

    fn message(signer: AccountId, nonce: u128) -> Message {
        Message::new(
            Actor::native_balance(signer),
            vec![1, 2, 3],
            [(Actor::native_balance(signer), Authority::Signer)],
            BTreeMap::from([(signer, Nonce(nonce))]),
            None,
            Vec::new(),
        )
    }

    fn stored(tag: u8, nonce: u128) -> Option<SigningKeyState> {
        (nonce != 0).then(|| key_state(&secret(tag), KeyType::Schnorr, Nonce(nonce)))
    }

    /// A stand-in for the wallet module: answers one request per connection
    /// by signing with `secret`, or with `answer` verbatim.
    fn serve(
        socket: &Path,
        secret: Option<(PublicAccountSecret, [u8; 32])>,
        answer: Option<&'static str>,
    ) -> thread::JoinHandle<String> {
        let listener = UnixListener::bind(socket).expect("bind");
        thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            let mut line = String::new();
            BufReader::new(&stream).read_line(&mut line).expect("read");
            let reply = answer.map_or_else(
                || {
                    let request: serde_json::Value = serde_json::from_str(&line).expect("json");
                    let bytes =
                        hex::decode(request["message"].as_str().expect("message")).expect("hex");
                    let message: Message = borsh::from_slice(&bytes).expect("message decodes");
                    // The wallet signs in its own zone.
                    let (secret, zone) = secret.expect("secret");
                    let (_, nonce) = message.nonces.iter().next().expect("one signer");
                    let signer = Signer::new(&secret, *nonce, KeyType::Schnorr, KeyType::Schnorr);
                    let digest = message.message_with_keys(&zone, &[signer.next()]);
                    serde_json::json!({
                        "auth_data": hex::encode(signer.auth_data(&digest)),
                        "next": signer.next().to_string(),
                    })
                    .to_string()
                },
                str::to_owned,
            );
            (&stream)
                .write_all(format!("{reply}\n").as_bytes())
                .expect("write");
            line
        })
    }

    #[test]
    fn a_key_file_is_the_hex_of_the_account_secret() {
        let content = format!("{}\n", "07".repeat(32));
        let signer = KeyFileSigner::from_key_file_content(content.as_bytes()).expect("signer");
        assert_eq!(signer.account_id(), public_account_id(&secret(7)));
        assert!(format!("{signer:?}").contains("[REDACTED]"));
        for bad in ["07", &"zz".repeat(32), &format!("{}\n\n", "07".repeat(32))] {
            assert_eq!(
                KeyFileSigner::from_key_file_content(bad.as_bytes()).unwrap_err(),
                MessageSignerError::Malformed
            );
        }
    }

    #[test]
    fn the_key_file_signer_signs_with_the_key_of_the_messages_nonce() {
        let signer = key_file_signer(5);
        let account = signer.account_id();
        for nonce in [0, 1, 7] {
            let message = message(account, nonce);
            let witness = signer.witness(&message, &ZONE).expect("witness");
            assert!(witness_binds(
                &witness,
                &message,
                &ZONE,
                account,
                stored(5, nonce)
            ));
            assert_eq!(
                witness.entries()[0].next,
                key_state(&secret(5), KeyType::Schnorr, Nonce(nonce + 1))
            );
            // The witness of one nonce does not bind the message of another.
            assert!(!witness_binds(
                &witness,
                &self::message(account, nonce + 1),
                &ZONE,
                account,
                stored(5, nonce + 1)
            ));
        }
    }

    #[test]
    fn above_nonce_zero_only_the_stored_key_binds() {
        let signer = key_file_signer(5);
        let account = signer.account_id();
        let message = message(account, 3);
        let witness = signer.witness(&message, &ZONE).expect("witness");
        assert!(witness_binds(
            &witness,
            &message,
            &ZONE,
            account,
            stored(5, 3)
        ));
        // Without the account's on-chain key nothing binds, however valid
        // the signature is under the key the entry reveals.
        assert!(!witness_binds(&witness, &message, &ZONE, account, None));
        // A correctly signed entry is refused under another stored key: the
        // key of another nonce, and the key of another account.
        assert!(!witness_binds(
            &witness,
            &message,
            &ZONE,
            account,
            stored(5, 2)
        ));
        assert!(!witness_binds(
            &witness,
            &message,
            &ZONE,
            account,
            stored(6, 3)
        ));
    }

    #[test]
    fn at_nonce_zero_a_stored_key_must_be_the_initial_key() {
        let signer = key_file_signer(5);
        let account = signer.account_id();
        let message = message(account, 0);
        let witness = signer.witness(&message, &ZONE).expect("witness");
        assert!(witness_binds(&witness, &message, &ZONE, account, None));
        assert!(witness_binds(
            &witness,
            &message,
            &ZONE,
            account,
            Some(key_state(&secret(5), KeyType::Schnorr, Nonce(0)))
        ));
        assert!(!witness_binds(
            &witness,
            &message,
            &ZONE,
            account,
            stored(5, 1)
        ));
    }

    #[test]
    fn a_signer_refuses_a_message_it_is_not_the_only_signer_of() {
        let signer = key_file_signer(5);
        let other = public_account_id(&secret(6));
        assert_eq!(
            signer.witness(&message(other, 0), &ZONE).unwrap_err(),
            MessageSignerError::NotSoleSigner
        );
        let mut two = message(signer.account_id(), 0);
        two.nonces.insert(other, Nonce(0));
        assert_eq!(
            signer.witness(&two, &ZONE).unwrap_err(),
            MessageSignerError::NotSoleSigner
        );
    }

    #[test]
    fn the_wallet_module_signer_sends_the_message_bytes_and_returns_the_entry() {
        let directory = tempfile::tempdir().expect("tempdir");
        for nonce in [0, 3] {
            let socket = directory.path().join(format!("signer-{nonce}.sock"));
            let account = public_account_id(&secret(9));
            let server = serve(&socket, Some((secret(9), ZONE)), None);
            let signer = WalletModuleSigner::new(&socket, account).expect("signer");
            let message = message(account, nonce);
            let witness = signer.witness(&message, &ZONE).expect("witness");
            assert!(witness_binds(
                &witness,
                &message,
                &ZONE,
                account,
                stored(9, nonce)
            ));
            assert_eq!(
                witness.entries()[0].next,
                key_state(&secret(9), KeyType::Schnorr, Nonce(nonce + 1))
            );
            assert_eq!(
                witness.entries()[0].auth_data.len(),
                if nonce == 0 { 129 } else { 96 }
            );
            let request: serde_json::Value =
                serde_json::from_str(&server.join().expect("server")).expect("json");
            assert_eq!(
                request,
                serde_json::json!({
                    "account_id": hex::encode(account.value()),
                    "message": hex::encode(message.to_bytes()),
                })
            );
        }
    }

    #[test]
    fn a_witness_by_another_secret_does_not_bind() {
        let directory = tempfile::tempdir().expect("tempdir");
        let expected = public_account_id(&secret(9));
        for nonce in [0, 2] {
            let socket = directory.path().join(format!("signer-{nonce}.sock"));
            let server = serve(&socket, Some((secret(4), ZONE)), None);
            let signer = WalletModuleSigner::new(&socket, expected).expect("signer");
            let message = message(expected, nonce);
            let witness = signer.witness(&message, &ZONE).expect("witness");
            server.join().expect("server");
            assert!(!witness_binds(
                &witness,
                &message,
                &ZONE,
                expected,
                stored(9, nonce)
            ));
        }
    }

    #[test]
    fn a_wallet_signing_in_another_zone_gives_no_binding_witness() {
        let directory = tempfile::tempdir().expect("tempdir");
        let account = public_account_id(&secret(9));
        for nonce in [0, 2] {
            let socket = directory.path().join(format!("other-zone-{nonce}.sock"));
            let server = serve(&socket, Some((secret(9), [0x5B; 32])), None);
            let signer = WalletModuleSigner::new(&socket, account).expect("signer");
            let message = message(account, nonce);
            let witness = signer.witness(&message, &ZONE).expect("witness");
            server.join().expect("server");
            assert!(!witness_binds(
                &witness,
                &message,
                &ZONE,
                account,
                stored(9, nonce)
            ));
            assert!(witness_binds(
                &witness,
                &message,
                &[0x5B; 32],
                account,
                stored(9, nonce)
            ));
        }
    }

    #[test]
    fn the_key_file_signer_signs_in_the_zone_it_is_given() {
        let signer = key_file_signer(5);
        let account = signer.account_id();
        let message = message(account, 1);
        let witness = signer.witness(&message, &ZONE).expect("witness");
        assert!(witness_binds(
            &witness,
            &message,
            &ZONE,
            account,
            stored(5, 1)
        ));
        assert!(!witness_binds(
            &witness,
            &message,
            &[0x5B; 32],
            account,
            stored(5, 1)
        ));
    }

    #[test]
    fn a_refusal_or_garbage_is_no_witness() {
        let directory = tempfile::tempdir().expect("tempdir");
        let account = AccountId::new([1; 32]);
        for (name, answer, expected) in [
            (
                "refused.sock",
                r#"{"error":"no key"}"#,
                MessageSignerError::Refused,
            ),
            (
                "garbage.sock",
                r#"{"auth_data":"zz","next":"00"}"#,
                MessageSignerError::Malformed,
            ),
            (
                "hash-era.sock",
                r#"{"signature":"00","public_key":"00"}"#,
                MessageSignerError::Malformed,
            ),
        ] {
            let socket = directory.path().join(name);
            let server = serve(&socket, None, Some(answer));
            let signer = WalletModuleSigner::new(&socket, account).expect("signer");
            assert_eq!(
                signer.witness(&message(account, 0), &ZONE).unwrap_err(),
                expected
            );
            server.join().expect("server");
        }
    }

    #[test]
    fn a_missing_socket_is_unavailable() {
        let directory = tempfile::tempdir().expect("tempdir");
        assert_eq!(
            WalletModuleSigner::new(
                directory.path().join("absent.sock"),
                AccountId::new([1; 32])
            )
            .unwrap_err(),
            MessageSignerError::Unavailable
        );
    }
}
