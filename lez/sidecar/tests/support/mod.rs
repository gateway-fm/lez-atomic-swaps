//! Shared fixtures of the sidecar's integration tests.

#![allow(
    dead_code,
    reason = "each test file uses the part of the fixtures it needs"
)]

pub mod bridge;
pub mod fake_indexer;
pub mod fake_sequencer;

use std::{
    collections::HashMap,
    os::unix::fs::PermissionsExt as _,
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use async_trait::async_trait;
use lee::{
    AccountId, PrivateKey, PublicKey, PublicTransaction, Signature,
    public_transaction::{Message, WitnessSet},
    signature::{PublicAccountSecret, Signer, key_state, public_account_id},
};
use lee_core::{
    account::Nonce,
    signing_key::{KeyType, SigningKeyState},
};
use lez_bridge_protocol::{
    Hex32, Participant, PreparedTransaction, RuntimeCompatibility, RuntimeDescriptor,
};
use lez_sidecar::{NativePrepareError, NonceSource, prepared_from_transaction};
use zeroize::Zeroizing;

/// The escrow program's account id used by the fixtures.
pub const PROGRAM: AccountId = AccountId::new([0xE5; 32]);

pub fn h(byte: u8) -> Hex32 {
    Hex32::from_bytes([byte; 32])
}

pub fn hex32(account_id: AccountId) -> Hex32 {
    Hex32::from_bytes(account_id.into_value())
}

/// The account secret `[byte; 32]`.
pub fn secret(byte: u8) -> Zeroizing<[u8; 32]> {
    Zeroizing::new([byte; 32])
}

/// The account of the secret `[byte; 32]`.
pub fn account_of(byte: u8) -> AccountId {
    public_account_id(&PublicAccountSecret::new([byte; 32]))
}

pub fn keyed_account(byte: u8) -> (AccountId, Zeroizing<[u8; 32]>) {
    (account_of(byte), secret(byte))
}

/// An aggregate BIP-340 key: its x-only public key and the private key that
/// stands in for the two parties' aggregate signing.
pub fn aggregate_key(byte: u8) -> ([u8; 32], PrivateKey) {
    let key = PrivateKey::try_new([byte; 32]).expect("a valid scalar");
    (*PublicKey::new_from_private_key(&key).value(), key)
}

/// The BIP-340 signature of `key` over `digest`.
pub fn bip340(key: &PrivateKey, digest: &[u8; 32]) -> [u8; 64] {
    Signature::new(key, digest).value
}

pub fn runtime(role: Participant, signer: AccountId, program: AccountId) -> RuntimeDescriptor {
    RuntimeDescriptor::new(
        role,
        RuntimeCompatibility::LeeV0_4_1,
        h(1),
        h(2),
        h(3),
        hex32(program),
        hex32(signer),
    )
}

/// The zone of the fixtures' runtime: channel `h(2)`, genesis block `h(3)`.
pub fn zone() -> [u8; 32] {
    lez_sidecar::transactions::genesis_zone(&[2; 32], &[3; 32])
}

/// Signs `message` as the account of the secret `[byte; 32]`, at the nonce
/// the message names.
pub fn signed(message: Message, byte: u8) -> PublicTransaction {
    let (_, nonce) = message.nonces.iter().next().expect("one signer");
    let signer = Signer::new(
        &PublicAccountSecret::new([byte; 32]),
        *nonce,
        KeyType::Schnorr,
        KeyType::Schnorr,
    );
    let witness = WitnessSet::sign(&message, &zone(), &[signer]);
    PublicTransaction::new(message, witness)
}

/// [`signed`] in another `zone`.
pub fn signed_in(message: Message, byte: u8, zone: &[u8; 32]) -> PublicTransaction {
    let (_, nonce) = message.nonces.iter().next().expect("one signer");
    let signer = Signer::new(
        &PublicAccountSecret::new([byte; 32]),
        *nonce,
        KeyType::Schnorr,
        KeyType::Schnorr,
    );
    let witness = WitnessSet::sign(&message, zone, &[signer]);
    PublicTransaction::new(message, witness)
}

pub fn prepared(transaction: &PublicTransaction) -> PreparedTransaction {
    prepared_from_transaction(transaction).expect("within the protocol bound")
}

/// The signing key the account of `[byte; 32]` holds at `nonce`, as the
/// signature program stores it; `None` at nonce 0.
pub fn stored_key(byte: u8, nonce: u128) -> Option<SigningKeyState> {
    (nonce != 0).then(|| {
        key_state(
            &PublicAccountSecret::new([byte; 32]),
            KeyType::Schnorr,
            Nonce(nonce),
        )
    })
}

/// A chain's nonces and signing keys in memory: every account is at
/// `default_nonce` unless set, and an account whose secret byte is known
/// holds the key of its nonce.
#[derive(Debug)]
pub struct ChainNonces {
    default_nonce: u128,
    nonces: Mutex<HashMap<AccountId, u128>>,
    secrets: HashMap<AccountId, u8>,
    calls: AtomicUsize,
    /// When set, the key reported at a nonce above 0 is withheld.
    pub withhold_keys: bool,
}

impl ChainNonces {
    pub fn new(default_nonce: u128, secret_bytes: &[u8]) -> Self {
        Self {
            default_nonce,
            nonces: Mutex::new(HashMap::new()),
            secrets: secret_bytes
                .iter()
                .map(|byte| (account_of(*byte), *byte))
                .collect(),
            calls: AtomicUsize::new(0),
            withhold_keys: false,
        }
    }

    pub fn set(&self, account_id: AccountId, nonce: u128) {
        self.nonces
            .lock()
            .expect("nonces")
            .insert(account_id, nonce);
    }

    /// How many times a nonce was read.
    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn nonce(&self, account_id: AccountId) -> u128 {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.nonces
            .lock()
            .expect("nonces")
            .get(&account_id)
            .copied()
            .unwrap_or(self.default_nonce)
    }
}

#[async_trait]
impl NonceSource for ChainNonces {
    async fn account_nonce(&self, account_id: AccountId) -> Result<u128, NativePrepareError> {
        Ok(self.nonce(account_id))
    }

    async fn account_signing_state(
        &self,
        account_id: AccountId,
    ) -> Result<(u128, Option<SigningKeyState>), NativePrepareError> {
        let nonce = self.nonce(account_id);
        let key = self
            .secrets
            .get(&account_id)
            .filter(|_| !self.withhold_keys)
            .and_then(|byte| stored_key(*byte, nonce));
        Ok((nonce, key))
    }
}

/// A fresh owner-only directory.
pub fn private_directory() -> tempfile::TempDir {
    let directory = tempfile::tempdir().expect("tempdir");
    std::fs::set_permissions(directory.path(), std::fs::Permissions::from_mode(0o700))
        .expect("permissions");
    directory
}

/// Witnessed (BTC) terms of swap `[4; 32]`: `depositor_role` deposits from
/// the account of secret `depositor`, the other role claims to the account
/// of secret `claimant`, under the aggregate key `x_only`.
pub fn witnessed_terms(
    depositor_role: Participant,
    depositor: u8,
    claimant: u8,
    x_only: [u8; 32],
) -> lez_bridge_protocol::WitnessedNativeEscrowTerms {
    lez_bridge_protocol::WitnessedNativeEscrowTerms::new(
        lez_bridge_protocol::WitnessedNativeEscrowTermsInput {
            swap_id: h(4),
            terms_hash: h(5),
            depositor: depositor_role,
            depositor_account_id: hex32(account_of(depositor)),
            claimant: other(depositor_role),
            claimant_account_id: hex32(account_of(claimant)),
            aggregate_authority_account_id: hex32(lez_escrow::witnessed_account_id(&x_only)),
            aggregate_x_only_public_key: Hex32::from_bytes(x_only),
            amount: 991,
            refund_at_ms: 1_850_000_000_123,
            authenticated_transfer_program_id: h(0),
        },
    )
    .expect("valid witnessed terms")
}

pub fn other(role: Participant) -> Participant {
    match role {
        Participant::Maker => Participant::Taker,
        Participant::Taker => Participant::Maker,
    }
}

pub fn context(run: &str, request: &str, role: Participant) -> lez_bridge_protocol::MessageContext {
    lez_bridge_protocol::MessageContext::new(
        lez_bridge_protocol::RunId::new(run).expect("run id"),
        lez_bridge_protocol::RequestId::new(request).expect("request id"),
        role,
    )
}

/// The one nonce `transaction` names for `signer`.
pub fn nonce_of(transaction: &PublicTransaction, signer: AccountId) -> u128 {
    assert_eq!(transaction.message().nonces.len(), 1);
    transaction.message().nonces[&signer].0
}

pub const SUCCEEDED: lez_sidecar::sequencer_client::TransactionInclusion =
    lez_sidecar::sequencer_client::TransactionInclusion::Succeeded {
        block_id: 9,
        receipt: fake_sequencer::receipt(true),
    };
pub const REVERTED: lez_sidecar::sequencer_client::TransactionInclusion =
    lez_sidecar::sequencer_client::TransactionInclusion::Reverted {
        block_id: 9,
        receipt: fake_sequencer::receipt(false),
    };
pub const NOT_FOUND: lez_sidecar::sequencer_client::TransactionInclusion =
    lez_sidecar::sequencer_client::TransactionInclusion::NotFound;

/// The swap id of the XMR fixtures.
pub const XMR_SWAP: [u8; 32] = [51; 32];
/// The claim partial the XMR fixtures' terms commit to.
pub const XMR_CLAIM_PARTIAL: [u8; 32] = [77; 32];

/// XMR terms of swap [`XMR_SWAP`] under [`PROGRAM`]: the Taker (secret
/// `taker`) deposits, the Maker (secret `maker`) claims, under the claim and
/// refund aggregate keys. The three committed message values are the ones
/// the Stage-A plan derives, with the punishment planned at `maker_nonce`.
pub fn xmr_terms(
    taker: u8,
    maker: u8,
    claim_key: [u8; 32],
    refund_key: [u8; 32],
    maker_nonce: u128,
) -> lez_bridge_protocol::XmrNativeEscrowTermsV3 {
    let escrow = lez_sidecar::transactions::EscrowAddress::new(PROGRAM, XMR_SWAP).account();
    let plan =
        lez_sidecar::plan_m4_stage_a_future_messages(lez_sidecar::M4StageAFutureMessageInput::new(
            zone(),
            PROGRAM,
            XMR_SWAP,
            account_of(maker),
            account_of(taker),
            claim_key,
            refund_key,
            lez_sidecar::M4StageAFinalizedNonces::new(maker_nonce, 0, 0, 0),
        ))
        .expect("a Stage-A plan");
    lez_bridge_protocol::XmrNativeEscrowTermsV3::new(
        lez_bridge_protocol::XmrNativeEscrowTermsV3Input {
            swap_id: Hex32::from_bytes(XMR_SWAP),
            activation_commitment: h(2),
            escrow_program_id: hex32(PROGRAM),
            authenticated_transfer_program_id: h(0),
            metadata_account_id: hex32(escrow),
            custody_account_id: hex32(escrow),
            depositor: Participant::Taker,
            depositor_account_id: hex32(account_of(taker)),
            claimant: Participant::Maker,
            claimant_account_id: hex32(account_of(maker)),
            claim_aggregate_x_only_public_key: Hex32::from_bytes(claim_key),
            claim_authority_account_id: hex32(plan.claim_authority()),
            refund_aggregate_x_only_public_key: Hex32::from_bytes(refund_key),
            refund_authority_account_id: hex32(plan.refund_authority()),
            maker_dleq_transcript_commitment: h(13),
            taker_dleq_transcript_commitment: h(14),
            claim_partial_context_binding: h(15),
            claim_partial_commitment: Hex32::from_bytes(lez_escrow::xmr_claim_partial_commitment(
                [15; 32],
                XMR_CLAIM_PARTIAL,
            )),
            amount: 5_000,
            refund_at_ms: 10_000,
            punish_at_ms: 20_000,
            claim_message_hash: Hex32::from_bytes(plan.claim_hash()),
            refund_message_hash: Hex32::from_bytes(plan.refund_hash()),
            punish_message_hash: Hex32::from_bytes(plan.punish_hash()),
        },
    )
    .expect("valid XMR terms")
}

/// The escrow state witnessed `terms` leave under [`PROGRAM`] in `status`.
pub fn witnessed_state(
    terms: &lez_bridge_protocol::WitnessedNativeEscrowTerms,
    status: lez_escrow::EscrowStatus,
) -> lez_escrow::EscrowState {
    let x_only = *terms.aggregate_x_only_public_key().as_bytes();
    lez_escrow::EscrowState {
        version: lez_escrow::ESCROW_STATE_VERSION,
        swap_id: *terms.swap_id().as_bytes(),
        terms_hash: *terms.terms_hash().as_bytes(),
        claim_authority: lez_escrow::ClaimAuthority::AggregateWitness {
            x_only_public_key: x_only,
            account_id: lez_escrow::witnessed_account_id(&x_only),
            fee_budget: lez_escrow::WITNESSED_FEE_BUDGET,
        },
        depositor: AccountId::new(*terms.depositor_account_id().as_bytes()),
        claimant: AccountId::new(*terms.claimant_account_id().as_bytes()),
        amount: terms.amount().as_u128(),
        refund_at: terms.refund_at_ms(),
        status,
    }
}

/// The aggregate-signed transaction of `message` in the fixtures' zone,
/// signed by `key` (whose x-only key is `x_only`).
pub fn aggregate_signed(
    message: Message,
    x_only: &[u8; 32],
    key: &PrivateKey,
) -> PublicTransaction {
    aggregate_signed_in(message, x_only, key, &zone())
}

/// [`aggregate_signed`] in another `zone`.
pub fn aggregate_signed_in(
    message: Message,
    x_only: &[u8; 32],
    key: &PrivateKey,
    zone: &[u8; 32],
) -> PublicTransaction {
    let digest = lez_sidecar::transactions::aggregate_signed_digest(&message, zone, x_only);
    let witness = lez_sidecar::transactions::aggregate_witness(x_only, &bip340(key, &digest));
    PublicTransaction::new(message, witness)
}
