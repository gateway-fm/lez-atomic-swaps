//! Native escrow for LEZ v0.4.1: one actor per swap.
//!
//! A swap's escrow is one public account, the program-derived account of this
//! program's deployed address and the swap id. That account carries two actor
//! states: this program's [`EscrowState`] and the native token's balance,
//! which is the custody. Only this program can debit that balance, because
//! the native token accepts a transfer out of a program-derived account only
//! from the program that holds its seed.
//!
//! Each transition is one delivery to the escrow actor. Funding sends the
//! depositor's native transfer with the grant the depositor's signature lent
//! to the transaction; every ending sends a custody transfer of the escrowed
//! amount. A failed transfer fails the whole transaction, so the state cannot
//! become funded or terminal without its transfer.
//!
//! The program cannot read the custody balance. It pays exactly the escrowed
//! amount; anything a third party credits to the escrow account stays there.
//! A credit lands in the same transaction only if the transaction declares the
//! receiving native-balance actor, so an observer accepts a funded state only
//! together with the account's native balance (ADR 0221).
//!
//! A claim or refund that an aggregate key authorizes is signed before either
//! chain locks, by that key alone, so the aggregate account is the only signer
//! and must pay the transaction's fee itself. Funding therefore also moves the
//! agreed fee budget from the depositor to each aggregate account (ADR 0223).

use std::collections::BTreeSet;

use borsh::{BorshDeserialize, BorshSerialize};
use lee_core::{
    account::{AccountId, Actor},
    native_token::{self, custody_transfer},
    program::{PdaSeed, ReceiveInput, Response, SyncMessage},
    signing_key::{KeyType, SigningKeyState},
};
use sha2::{Digest, Sha256};

/// Version byte of every [`EscrowState`] this program writes.
pub const ESCROW_STATE_VERSION: u8 = 4;

/// The gas limit a client declares for any escrow transaction. A reverted
/// transaction is charged its whole gas limit, so this stays close to the
/// measured cost: `methods/tests` holds every message under it.
pub const ESCROW_GAS_LIMIT: u64 = 100_000;

/// The highest base fee, per unit of gas and per transaction byte, at which a
/// client's declared `max_fee` still covers the reserve: eight times the
/// minimum base fee of LEZ v0.4.1.
pub const FEE_PRICE_CEILING: u128 = 64;

/// Upper bound on the borsh size of any escrow transaction, in bytes.
/// `methods/tests` holds every transaction under it.
pub const ESCROW_TRANSACTION_BYTES_BOUND: u64 = 2_048;

/// The `max_fee` a client declares for a transaction with `gas_limit`.
#[must_use]
pub const fn max_fee_for(gas_limit: u64) -> u128 {
    (gas_limit as u128 + ESCROW_TRANSACTION_BYTES_BOUND as u128) * FEE_PRICE_CEILING
}

/// What funding pays each aggregate account: the `max_fee` of the one
/// transaction that account signs.
pub const WITNESSED_FEE_BUDGET: u128 = max_fee_for(ESCROW_GAS_LIMIT);

const XMR_CLAIM_PARTIAL_DOMAIN: &[u8] = b"logos.gateway.lez-xmr.claim-partial-commitment.v1\0";

/// `lee::signature::Schnorr`'s key-commitment domain at LEZ v0.4.1
/// (`lee/state_machine/src/signature/schnorr.rs`). `lee_core` exposes the
/// account-id derivation but not this hash, and the host crate `lee` does not
/// build for the guest. `methods/tests` cross-checks the mapping against
/// `lee::signature`.
const SCHNORR_KEY_COMMITMENT_DOMAIN: &[u8; 32] = b"/LEE/v0.3/KeyCommitment/Schnorr/";

/// Lifecycle of one escrow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum EscrowStatus {
    Empty,
    Funded,
    Claimed,
    Refunded,
    /// XMR: the depositor published the agreement-bound claim partial.
    XmrClaimAuthorized,
}

/// Immutable authority required to claim a funded escrow.
// The variants are the borsh layout of the stored state; boxing one would not
// change it, and a state is decoded once per delivery.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum ClaimAuthority {
    /// ZEC: reveal the SHA-256 preimage in the claim message.
    Sha256Preimage { secret_digest: [u8; 32] },
    /// BTC: the claim transaction is signed by one aggregate LEZ account.
    AggregateWitness {
        x_only_public_key: [u8; 32],
        account_id: AccountId,
        /// Paid to `account_id` at funding, for the claim transaction's fee.
        fee_budget: u128,
    },
    /// XMR: distinct aggregate accounts sign the claim and the refund.
    XmrDualAdaptor {
        claim_aggregate_x_only_public_key: [u8; 32],
        claim_aggregate_account_id: AccountId,
        refund_aggregate_x_only_public_key: [u8; 32],
        refund_aggregate_account_id: AccountId,
        maker_dleq_transcript_commitment: [u8; 32],
        taker_dleq_transcript_commitment: [u8; 32],
        claim_partial_context_binding: [u8; 32],
        claim_partial_commitment: [u8; 32],
        punish_at: u64,
        /// Paid to each aggregate account at funding, for its transaction's fee.
        claim_fee_budget: u128,
        refund_fee_budget: u128,
    },
}

impl ClaimAuthority {
    /// The fee budgets funding pays, with the accounts that receive them.
    #[must_use]
    pub fn fee_budgets(&self) -> Vec<(AccountId, u128)> {
        let budgets = match *self {
            Self::Sha256Preimage { .. } => Vec::new(),
            Self::AggregateWitness {
                account_id,
                fee_budget,
                ..
            } => vec![(account_id, fee_budget)],
            Self::XmrDualAdaptor {
                claim_aggregate_account_id,
                refund_aggregate_account_id,
                claim_fee_budget,
                refund_fee_budget,
                ..
            } => vec![
                (claim_aggregate_account_id, claim_fee_budget),
                (refund_aggregate_account_id, refund_fee_budget),
            ],
        };
        budgets
            .into_iter()
            .filter(|(_, budget)| *budget != 0)
            .collect()
    }
}

/// This program's actor state on a swap's escrow account.
#[derive(Debug, Clone, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct EscrowState {
    pub version: u8,
    pub swap_id: [u8; 32],
    pub terms_hash: [u8; 32],
    pub claim_authority: ClaimAuthority,
    pub depositor: AccountId,
    pub claimant: AccountId,
    pub amount: u128,
    /// Exclusive claim and funding boundary and inclusive refund boundary, in
    /// LEZ Unix timestamp milliseconds.
    pub refund_at: u64,
    pub status: EscrowStatus,
}

/// Every message the escrow actor accepts. All are sent by a transaction (or
/// by another program) to the swap's escrow actor; the program sends itself
/// no message, so no variant is internal.
///
/// Variant order is the wire encoding. Append; never reorder.
#[derive(Debug, Clone, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum Message {
    InitializeNative {
        swap_id: [u8; 32],
        terms_hash: [u8; 32],
        secret_digest: [u8; 32],
        depositor: AccountId,
        claimant: AccountId,
        amount: u128,
        refund_at: u64,
    },
    InitializeNativeWitnessed {
        swap_id: [u8; 32],
        terms_hash: [u8; 32],
        aggregate_x_only_public_key: [u8; 32],
        depositor: AccountId,
        claimant: AccountId,
        amount: u128,
        refund_at: u64,
        claim_fee_budget: u128,
    },
    FundNative {
        swap_id: [u8; 32],
    },
    ClaimNative {
        swap_id: [u8; 32],
        preimage: [u8; 32],
    },
    ClaimNativeWitnessed {
        swap_id: [u8; 32],
    },
    RefundNative {
        swap_id: [u8; 32],
    },
    InitializeNativeXmr {
        swap_id: [u8; 32],
        terms_hash: [u8; 32],
        claim_aggregate_x_only_public_key: [u8; 32],
        refund_aggregate_x_only_public_key: [u8; 32],
        maker_dleq_transcript_commitment: [u8; 32],
        taker_dleq_transcript_commitment: [u8; 32],
        claim_partial_context_binding: [u8; 32],
        claim_partial_commitment: [u8; 32],
        depositor: AccountId,
        claimant: AccountId,
        amount: u128,
        refund_at: u64,
        punish_at: u64,
        claim_fee_budget: u128,
        refund_fee_budget: u128,
    },
    AuthorizeNativeXmrClaim {
        swap_id: [u8; 32],
        claim_partial: [u8; 32],
    },
    ClaimNativeXmr {
        swap_id: [u8; 32],
    },
    RefundNativeXmr {
        swap_id: [u8; 32],
    },
    PunishNativeXmr {
        swap_id: [u8; 32],
    },
}

/// Why a delivery was refused. The guest panics with the display text, which
/// fails the transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum EscrowError {
    #[error("invalid escrow terms")]
    InvalidTerms,
    #[error("escrow is not in the state this message requires")]
    WrongStatus,
    #[error("message does not address this swap's escrow account")]
    AccountBinding,
    #[error("wrong preimage")]
    WrongPreimage,
    #[error("unsupported escrow state version")]
    UnsupportedVersion,
    #[error("escrow has a different claim authority")]
    WrongClaimAuthority,
    #[error("required account did not authorize this message")]
    MissingAuthorization,
    #[error("escrow state does not decode")]
    CorruptState,
    #[error("XMR claim partial does not open the committed value")]
    WrongClaimPartial,
}

/// The seed of a swap's escrow account under this program.
#[must_use]
pub const fn escrow_seed(swap_id: &[u8; 32]) -> PdaSeed {
    PdaSeed::new(*swap_id)
}

/// A swap's escrow account under the program deployed at `program_account_id`.
#[must_use]
pub fn escrow_account_id(program_account_id: &AccountId, swap_id: &[u8; 32]) -> AccountId {
    AccountId::for_public_pda(program_account_id, &escrow_seed(swap_id))
}

/// The public account whose nonce-0 key is the BIP-340 key `x_only_public_key`.
///
/// # Panics
///
/// Never: Schnorr is an initial key type.
#[must_use]
pub fn witnessed_account_id(x_only_public_key: &[u8; 32]) -> AccountId {
    AccountId::for_initial_key(&witnessed_key_state(x_only_public_key))
        .expect("a Schnorr key is an initial key type")
}

/// The signing-key state of the BIP-340 key `x_only_public_key`.
#[must_use]
pub fn witnessed_key_state(x_only_public_key: &[u8; 32]) -> SigningKeyState {
    let mut hasher = Sha256::new();
    hasher.update(SCHNORR_KEY_COMMITMENT_DOMAIN);
    hasher.update(x_only_public_key);
    SigningKeyState {
        key_type: KeyType::Schnorr,
        key_commitment: hasher.finalize().into(),
    }
}

/// The actor whose grant shows that `account_id` signed for this program.
#[must_use]
pub const fn authorization_actor(account_id: AccountId, program_account_id: AccountId) -> Actor {
    Actor::new(account_id, program_account_id)
}

#[must_use]
pub fn xmr_claim_partial_commitment(
    context_binding: [u8; 32],
    claim_partial: [u8; 32],
) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(XMR_CLAIM_PARTIAL_DOMAIN);
    hasher.update(context_binding);
    hasher.update(claim_partial);
    hasher.finalize().into()
}

fn valid_claim_authority(
    authority: ClaimAuthority,
    depositor: AccountId,
    claimant: AccountId,
) -> bool {
    match authority {
        ClaimAuthority::Sha256Preimage { secret_digest } => secret_digest != [0; 32],
        ClaimAuthority::AggregateWitness {
            x_only_public_key,
            account_id,
            fee_budget: _,
        } => {
            x_only_public_key != [0; 32]
                && witnessed_account_id(&x_only_public_key) == account_id
                && account_id != claimant
        }
        ClaimAuthority::XmrDualAdaptor {
            claim_aggregate_x_only_public_key,
            claim_aggregate_account_id,
            refund_aggregate_x_only_public_key,
            refund_aggregate_account_id,
            maker_dleq_transcript_commitment,
            taker_dleq_transcript_commitment,
            claim_partial_context_binding,
            claim_partial_commitment,
            punish_at,
            claim_fee_budget: _,
            refund_fee_budget: _,
        } => {
            claim_aggregate_x_only_public_key != [0; 32]
                && refund_aggregate_x_only_public_key != [0; 32]
                && claim_aggregate_x_only_public_key != refund_aggregate_x_only_public_key
                && witnessed_account_id(&claim_aggregate_x_only_public_key)
                    == claim_aggregate_account_id
                && witnessed_account_id(&refund_aggregate_x_only_public_key)
                    == refund_aggregate_account_id
                && claim_aggregate_account_id != refund_aggregate_account_id
                && claim_aggregate_account_id != claimant
                && refund_aggregate_account_id != claimant
                && claim_aggregate_account_id != depositor
                && refund_aggregate_account_id != depositor
                && depositor != claimant
                && maker_dleq_transcript_commitment != [0; 32]
                && taker_dleq_transcript_commitment != [0; 32]
                && maker_dleq_transcript_commitment != taker_dleq_transcript_commitment
                && claim_partial_context_binding != [0; 32]
                && claim_partial_commitment != [0; 32]
                && punish_at != 0
        }
    }
}

struct Delivery<'input> {
    input: &'input ReceiveInput,
}

impl Delivery<'_> {
    const fn program(&self) -> AccountId {
        self.input.receiver.program_account_id
    }

    const fn escrow(&self) -> AccountId {
        self.input.receiver.account_id
    }

    fn require_escrow_of(&self, swap_id: &[u8; 32]) -> Result<(), EscrowError> {
        if escrow_account_id(&self.program(), swap_id) == self.escrow() {
            Ok(())
        } else {
            Err(EscrowError::AccountBinding)
        }
    }

    fn require_signed_by(&self, account_id: AccountId) -> Result<(), EscrowError> {
        self.require_grant(authorization_actor(account_id, self.program()))
    }

    fn require_grant(&self, actor: Actor) -> Result<(), EscrowError> {
        if self.input.grants.contains(&actor) {
            Ok(())
        } else {
            Err(EscrowError::MissingAuthorization)
        }
    }

    fn state(&self, swap_id: &[u8; 32]) -> Result<EscrowState, EscrowError> {
        self.require_escrow_of(swap_id)?;
        if self.input.pre_state.is_empty() {
            return Err(EscrowError::WrongStatus);
        }
        let state: EscrowState =
            borsh::from_slice(&self.input.pre_state).map_err(|_| EscrowError::CorruptState)?;
        if state.version != ESCROW_STATE_VERSION {
            return Err(EscrowError::UnsupportedVersion);
        }
        if state.swap_id != *swap_id {
            return Err(EscrowError::AccountBinding);
        }
        Ok(state)
    }

    fn pay(&self, state: &EscrowState, to: AccountId) -> SyncMessage {
        custody_transfer(self.escrow(), escrow_seed(&state.swap_id), to, state.amount)
    }
}

fn store(state: &EscrowState) -> Response {
    Response::set_state(borsh::to_vec(state).expect("escrow state serializes"))
}

#[allow(clippy::too_many_arguments)]
fn initialize(
    delivery: &Delivery<'_>,
    swap_id: [u8; 32],
    terms_hash: [u8; 32],
    claim_authority: ClaimAuthority,
    depositor: AccountId,
    claimant: AccountId,
    amount: u128,
    refund_at: u64,
) -> Result<Response, EscrowError> {
    delivery.require_escrow_of(&swap_id)?;
    if !delivery.input.pre_state.is_empty() {
        return Err(EscrowError::WrongStatus);
    }
    if amount == 0
        || refund_at == 0
        || terms_hash == [0; 32]
        || depositor == delivery.escrow()
        || claimant == delivery.escrow()
        || !valid_claim_authority(claim_authority, depositor, claimant)
    {
        return Err(EscrowError::InvalidTerms);
    }
    delivery.require_signed_by(depositor)?;
    Ok(store(&EscrowState {
        version: ESCROW_STATE_VERSION,
        swap_id,
        terms_hash,
        claim_authority,
        depositor,
        claimant,
        amount,
        refund_at,
        status: EscrowStatus::Empty,
    })
    .timestamp_window(..refund_at))
}

fn require_status(state: &EscrowState, allowed: &[EscrowStatus]) -> Result<(), EscrowError> {
    if allowed.contains(&state.status) {
        Ok(())
    } else {
        Err(EscrowError::WrongStatus)
    }
}

/// Handles one delivery to an escrow actor.
///
/// # Errors
///
/// Returns the reason the delivery is refused; the guest turns it into a
/// panic, which fails the transaction.
#[allow(clippy::too_many_lines)]
pub fn handle(input: &ReceiveInput, message: Message) -> Result<Response, EscrowError> {
    let delivery = Delivery { input };
    match message {
        Message::InitializeNative {
            swap_id,
            terms_hash,
            secret_digest,
            depositor,
            claimant,
            amount,
            refund_at,
        } => initialize(
            &delivery,
            swap_id,
            terms_hash,
            ClaimAuthority::Sha256Preimage { secret_digest },
            depositor,
            claimant,
            amount,
            refund_at,
        ),
        Message::InitializeNativeWitnessed {
            swap_id,
            terms_hash,
            aggregate_x_only_public_key,
            depositor,
            claimant,
            amount,
            refund_at,
            claim_fee_budget,
        } => initialize(
            &delivery,
            swap_id,
            terms_hash,
            ClaimAuthority::AggregateWitness {
                x_only_public_key: aggregate_x_only_public_key,
                account_id: witnessed_account_id(&aggregate_x_only_public_key),
                fee_budget: claim_fee_budget,
            },
            depositor,
            claimant,
            amount,
            refund_at,
        ),
        Message::InitializeNativeXmr {
            swap_id,
            terms_hash,
            claim_aggregate_x_only_public_key,
            refund_aggregate_x_only_public_key,
            maker_dleq_transcript_commitment,
            taker_dleq_transcript_commitment,
            claim_partial_context_binding,
            claim_partial_commitment,
            depositor,
            claimant,
            amount,
            refund_at,
            punish_at,
            claim_fee_budget,
            refund_fee_budget,
        } => {
            if punish_at <= refund_at {
                return Err(EscrowError::InvalidTerms);
            }
            initialize(
                &delivery,
                swap_id,
                terms_hash,
                ClaimAuthority::XmrDualAdaptor {
                    claim_aggregate_x_only_public_key,
                    claim_aggregate_account_id: witnessed_account_id(
                        &claim_aggregate_x_only_public_key,
                    ),
                    refund_aggregate_x_only_public_key,
                    refund_aggregate_account_id: witnessed_account_id(
                        &refund_aggregate_x_only_public_key,
                    ),
                    maker_dleq_transcript_commitment,
                    taker_dleq_transcript_commitment,
                    claim_partial_context_binding,
                    claim_partial_commitment,
                    punish_at,
                    claim_fee_budget,
                    refund_fee_budget,
                },
                depositor,
                claimant,
                amount,
                refund_at,
            )
        }
        Message::FundNative { swap_id } => {
            let mut state = delivery.state(&swap_id)?;
            require_status(&state, &[EscrowStatus::Empty])?;
            let depositor_balance = Actor::native_balance(state.depositor);
            delivery.require_grant(depositor_balance)?;
            let transfer_from_depositor = |to: AccountId, amount: u128| {
                SyncMessage::new(
                    depositor_balance,
                    &native_token::Message::Transfer { to, amount },
                )
                .with_grants(BTreeSet::from([depositor_balance]))
            };
            let budgets = state.claim_authority.fee_budgets();
            state.status = EscrowStatus::Funded;
            let mut response =
                store(&state).send(transfer_from_depositor(delivery.escrow(), state.amount));
            for (account_id, budget) in budgets {
                response = response.send(transfer_from_depositor(account_id, budget));
            }
            Ok(response.timestamp_window(..state.refund_at))
        }
        Message::ClaimNative { swap_id, preimage } => {
            let mut state = delivery.state(&swap_id)?;
            require_status(&state, &[EscrowStatus::Funded])?;
            let ClaimAuthority::Sha256Preimage { secret_digest } = state.claim_authority else {
                return Err(EscrowError::WrongClaimAuthority);
            };
            let digest: [u8; 32] = Sha256::digest(preimage).into();
            if digest != secret_digest {
                return Err(EscrowError::WrongPreimage);
            }
            delivery.require_signed_by(state.claimant)?;
            state.status = EscrowStatus::Claimed;
            Ok(store(&state)
                .send(delivery.pay(&state, state.claimant))
                .timestamp_window(..state.refund_at))
        }
        Message::ClaimNativeWitnessed { swap_id } => {
            let mut state = delivery.state(&swap_id)?;
            require_status(&state, &[EscrowStatus::Funded])?;
            let ClaimAuthority::AggregateWitness { account_id, .. } = state.claim_authority else {
                return Err(EscrowError::WrongClaimAuthority);
            };
            delivery.require_signed_by(account_id)?;
            state.status = EscrowStatus::Claimed;
            Ok(store(&state)
                .send(delivery.pay(&state, state.claimant))
                .timestamp_window(..state.refund_at))
        }
        Message::RefundNative { swap_id } => {
            let mut state = delivery.state(&swap_id)?;
            require_status(&state, &[EscrowStatus::Funded])?;
            if matches!(state.claim_authority, ClaimAuthority::XmrDualAdaptor { .. }) {
                return Err(EscrowError::WrongClaimAuthority);
            }
            state.status = EscrowStatus::Refunded;
            Ok(store(&state)
                .send(delivery.pay(&state, state.depositor))
                .timestamp_window(state.refund_at..))
        }
        Message::AuthorizeNativeXmrClaim {
            swap_id,
            claim_partial,
        } => {
            let mut state = delivery.state(&swap_id)?;
            require_status(&state, &[EscrowStatus::Funded])?;
            let ClaimAuthority::XmrDualAdaptor {
                claim_partial_context_binding,
                claim_partial_commitment,
                ..
            } = state.claim_authority
            else {
                return Err(EscrowError::WrongClaimAuthority);
            };
            if claim_partial == [0; 32]
                || xmr_claim_partial_commitment(claim_partial_context_binding, claim_partial)
                    != claim_partial_commitment
            {
                return Err(EscrowError::WrongClaimPartial);
            }
            delivery.require_signed_by(state.depositor)?;
            state.status = EscrowStatus::XmrClaimAuthorized;
            Ok(store(&state).timestamp_window(..state.refund_at))
        }
        Message::ClaimNativeXmr { swap_id } => {
            let mut state = delivery.state(&swap_id)?;
            require_status(&state, &[EscrowStatus::XmrClaimAuthorized])?;
            let ClaimAuthority::XmrDualAdaptor {
                claim_aggregate_account_id,
                ..
            } = state.claim_authority
            else {
                return Err(EscrowError::WrongClaimAuthority);
            };
            delivery.require_signed_by(claim_aggregate_account_id)?;
            state.status = EscrowStatus::Claimed;
            Ok(store(&state)
                .send(delivery.pay(&state, state.claimant))
                .timestamp_window(..state.refund_at))
        }
        Message::RefundNativeXmr { swap_id } => {
            let mut state = delivery.state(&swap_id)?;
            require_status(
                &state,
                &[EscrowStatus::Funded, EscrowStatus::XmrClaimAuthorized],
            )?;
            let ClaimAuthority::XmrDualAdaptor {
                refund_aggregate_account_id,
                ..
            } = state.claim_authority
            else {
                return Err(EscrowError::WrongClaimAuthority);
            };
            delivery.require_signed_by(refund_aggregate_account_id)?;
            state.status = EscrowStatus::Refunded;
            // Open from R with no end (ADR 0218): the punishment from P does
            // not close it. Tags 16 and 17 both need `Funded` or
            // `XmrClaimAuthorized` and each leaves it, so whichever lands
            // first ends the escrow.
            Ok(store(&state)
                .send(delivery.pay(&state, state.depositor))
                .timestamp_window(state.refund_at..))
        }
        Message::PunishNativeXmr { swap_id } => {
            let mut state = delivery.state(&swap_id)?;
            require_status(
                &state,
                &[EscrowStatus::Funded, EscrowStatus::XmrClaimAuthorized],
            )?;
            let ClaimAuthority::XmrDualAdaptor { punish_at, .. } = state.claim_authority else {
                return Err(EscrowError::WrongClaimAuthority);
            };
            delivery.require_signed_by(state.claimant)?;
            state.status = EscrowStatus::Claimed;
            Ok(store(&state)
                .send(delivery.pay(&state, state.claimant))
                .timestamp_window(punish_at..))
        }
    }
}

/// The guest's handler: [`handle`], panicking on a refusal.
///
/// # Panics
///
/// When the delivery is refused.
pub fn handle_message(input: &ReceiveInput, message: Message) -> Response {
    match handle(input, message) {
        Ok(response) => response,
        Err(error) => panic!("escrow: {error}"),
    }
}

#[cfg(test)]
mod tests;
