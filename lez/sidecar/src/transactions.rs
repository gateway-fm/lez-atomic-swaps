//! Hand-written LEZ v0.4.1 transaction messages for the escrow (ADR 0222).
//!
//! Every escrow transaction is one root call to the swap's escrow actor
//! `(escrow account, escrow program account)`, declaring every actor a
//! delivery reaches. The shapes are the ones `lez/escrow/methods/tests`
//! runs through the engine.
//!
//! Two families exist:
//!
//! - **Role-signed** messages name one role account as the only signer and
//!   as the fee payer, at the nonce the planner read ([`role_fee`], ADR 0226).
//! - **Aggregate-signed** endings name only the aggregate account, at nonce
//!   0, paying from the budget funding gave it ([`aggregate_fee`], ADR 0223).
//!   Their bytes are fixed before either chain locks. A reverted one burns
//!   nonce 0 and with it the presigned path, so a caller submits one only
//!   after checking the finalized state and the window margin
//!   ([`aggregate_submission_is_safe`]).

use std::collections::BTreeMap;

use lee::{
    AccountId, Actor, Authority, FeeDeclaration, PublicAccountEvidence, PublicTransaction,
    public_transaction::{Message as TransactionMessage, WitnessEntry, WitnessSet},
};
use lee_core::{account::Nonce, native_token, signing_key::SigningKeyState};
use lez_escrow::{
    ESCROW_GAS_LIMIT, EscrowState, EscrowStatus, Message, WITNESSED_FEE_BUDGET,
    authorization_actor, escrow_account_id, escrow_seed, max_fee_for, witnessed_account_id,
    witnessed_key_state,
};

/// How long before an aggregate-signed transaction's window closes it may
/// still be submitted: a transaction submitted later could be included after
/// the boundary, revert, and burn the aggregate account's only nonce.
pub const AGGREGATE_WINDOW_MARGIN_MS: u64 = 120_000;

/// The fee a role account declares for a transaction it signs and pays
/// (ADR 0226, fee policy): the escrow gas limit, no tip, and the `max_fee`
/// that covers the reserve up to the price ceiling.
#[must_use]
pub const fn role_fee(payer: AccountId) -> FeeDeclaration {
    FeeDeclaration::new(payer, ESCROW_GAS_LIMIT, 0, max_fee_for(ESCROW_GAS_LIMIT))
}

/// The fee an aggregate account declares: exactly the budget funding paid it.
#[must_use]
pub const fn aggregate_fee(aggregate_account: AccountId) -> FeeDeclaration {
    FeeDeclaration::new(aggregate_account, ESCROW_GAS_LIMIT, 0, WITNESSED_FEE_BUDGET)
}

/// One swap's escrow under one deployment of the escrow program.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EscrowAddress {
    /// The escrow program's account id: the deployment's identity.
    pub program: AccountId,
    pub swap_id: [u8; 32],
}

impl EscrowAddress {
    #[must_use]
    pub const fn new(program: AccountId, swap_id: [u8; 32]) -> Self {
        Self { program, swap_id }
    }

    /// The escrow account: it carries the escrow state and the custody.
    #[must_use]
    pub fn account(&self) -> AccountId {
        escrow_account_id(&self.program, &self.swap_id)
    }

    /// The actor every escrow message is sent to (the "metadata actor").
    #[must_use]
    pub fn actor(&self) -> Actor {
        Actor::new(self.account(), self.program)
    }

    /// The escrow account's native balance (the "custody actor").
    #[must_use]
    pub fn custody_actor(&self) -> Actor {
        Actor::native_balance(self.account())
    }

    /// Admission evidence that the escrow account is this program's.
    #[must_use]
    pub const fn evidence(&self) -> PublicAccountEvidence {
        PublicAccountEvidence::Pda {
            program: self.program,
            seed: escrow_seed(&self.swap_id),
        }
    }

    fn message(
        &self,
        message: &Message,
        actors: Vec<(Actor, Authority)>,
        signer: AccountId,
        nonce: u128,
        fee: FeeDeclaration,
        mut evidence: Vec<PublicAccountEvidence>,
    ) -> TransactionMessage {
        evidence.insert(0, self.evidence());
        TransactionMessage::new(
            self.actor(),
            borsh::to_vec(message).expect("an escrow message serializes"),
            actors,
            BTreeMap::from([(signer, Nonce(nonce))]),
            Some(fee),
            evidence,
        )
    }

    /// Any of the three initializations, signed and paid by the depositor.
    ///
    /// # Panics
    ///
    /// When `message` is not an initialization of this swap by `depositor`.
    #[must_use]
    pub fn initialize(
        &self,
        message: &Message,
        depositor: AccountId,
        nonce: u128,
    ) -> TransactionMessage {
        let (swap_id, named) = match message {
            Message::InitializeNative {
                swap_id, depositor, ..
            }
            | Message::InitializeNativeWitnessed {
                swap_id, depositor, ..
            }
            | Message::InitializeNativeXmr {
                swap_id, depositor, ..
            } => (*swap_id, *depositor),
            _ => panic!("not an initialization"),
        };
        assert!(
            swap_id == self.swap_id && named == depositor,
            "the initialization names another swap or depositor"
        );
        self.message(
            message,
            vec![
                (self.actor(), Authority::None),
                (
                    authorization_actor(depositor, self.program),
                    Authority::Signer,
                ),
            ],
            depositor,
            nonce,
            role_fee(depositor),
            Vec::new(),
        )
    }

    /// `FundNative`: moves the amount to the escrow account and each fee
    /// budget to its aggregate account, in the same transaction.
    ///
    /// `aggregate_x_only_keys` are the keys of the escrow's aggregate
    /// accounts, in the order of `ClaimAuthority::fee_budgets`: none for a
    /// hashlock escrow, one for a witnessed one, claim then refund for XMR.
    /// Each must be declared and admitted, or the engine refuses the credit.
    #[must_use]
    pub fn fund(
        &self,
        depositor: AccountId,
        nonce: u128,
        aggregate_x_only_keys: &[[u8; 32]],
    ) -> TransactionMessage {
        let mut actors = vec![
            (self.actor(), Authority::None),
            (Actor::native_balance(depositor), Authority::Signer),
            (self.custody_actor(), Authority::None),
        ];
        actors.extend(aggregate_x_only_keys.iter().map(|key| {
            (
                Actor::native_balance(witnessed_account_id(key)),
                Authority::None,
            )
        }));
        let evidence = aggregate_x_only_keys
            .iter()
            .map(|key| PublicAccountEvidence::Key(witnessed_key_state(key)))
            .collect();
        self.message(
            &Message::FundNative {
                swap_id: self.swap_id,
            },
            actors,
            depositor,
            nonce,
            role_fee(depositor),
            evidence,
        )
    }

    fn ending_actors(&self, signer: AccountId, recipient: AccountId) -> Vec<(Actor, Authority)> {
        vec![
            (self.actor(), Authority::None),
            (authorization_actor(signer, self.program), Authority::Signer),
            (self.custody_actor(), Authority::None),
            (Actor::native_balance(recipient), Authority::None),
        ]
    }

    /// `ClaimNative`: the claimant reveals the preimage and is paid.
    #[must_use]
    pub fn claim_with_preimage(
        &self,
        preimage: [u8; 32],
        claimant: AccountId,
        nonce: u128,
    ) -> TransactionMessage {
        self.message(
            &Message::ClaimNative {
                swap_id: self.swap_id,
                preimage,
            },
            self.ending_actors(claimant, claimant),
            claimant,
            nonce,
            role_fee(claimant),
            Vec::new(),
        )
    }

    /// `RefundNative`: anyone may send it from the refund time; it pays the
    /// depositor.
    #[must_use]
    pub fn refund(
        &self,
        signer: AccountId,
        depositor: AccountId,
        nonce: u128,
    ) -> TransactionMessage {
        self.message(
            &Message::RefundNative {
                swap_id: self.swap_id,
            },
            self.ending_actors(signer, depositor),
            signer,
            nonce,
            role_fee(signer),
            Vec::new(),
        )
    }

    /// `AuthorizeNativeXmrClaim`: the depositor publishes the claim partial.
    #[must_use]
    pub fn authorize_xmr_claim(
        &self,
        claim_partial: [u8; 32],
        depositor: AccountId,
        nonce: u128,
    ) -> TransactionMessage {
        self.message(
            &Message::AuthorizeNativeXmrClaim {
                swap_id: self.swap_id,
                claim_partial,
            },
            vec![
                (self.actor(), Authority::None),
                (
                    authorization_actor(depositor, self.program),
                    Authority::Signer,
                ),
            ],
            depositor,
            nonce,
            role_fee(depositor),
            Vec::new(),
        )
    }

    /// `PunishNativeXmr`: the claimant alone, from the punish time.
    #[must_use]
    pub fn punish_xmr(&self, claimant: AccountId, nonce: u128) -> TransactionMessage {
        self.message(
            &Message::PunishNativeXmr {
                swap_id: self.swap_id,
            },
            self.ending_actors(claimant, claimant),
            claimant,
            nonce,
            role_fee(claimant),
            Vec::new(),
        )
    }

    /// An ending only an aggregate key signs: `ClaimNativeWitnessed`,
    /// `ClaimNativeXmr` (both pay the claimant) or `RefundNativeXmr` (pays
    /// the depositor). The aggregate account is the only signer, at nonce 0,
    /// and pays the fee from its budget.
    ///
    /// # Panics
    ///
    /// When `message` is not one of those three for this swap.
    #[must_use]
    pub fn aggregate_ending(
        &self,
        message: &Message,
        aggregate_x_only_key: &[u8; 32],
        recipient: AccountId,
    ) -> TransactionMessage {
        let (Message::ClaimNativeWitnessed { swap_id }
        | Message::ClaimNativeXmr { swap_id }
        | Message::RefundNativeXmr { swap_id }) = message
        else {
            panic!("not an aggregate-signed ending");
        };
        assert!(*swap_id == self.swap_id, "the ending names another swap");
        let aggregate = witnessed_account_id(aggregate_x_only_key);
        self.message(
            message,
            self.ending_actors(aggregate, recipient),
            aggregate,
            0,
            aggregate_fee(aggregate),
            vec![PublicAccountEvidence::Key(witnessed_key_state(
                aggregate_x_only_key,
            ))],
        )
    }
}

/// The zone of a LEZ chain: the hash of its Bedrock channel id and its
/// genesis block hash, `SHA256(b"/LEZ/v0.4/GenesisZone" || channel_id ||
/// genesis_block_hash)` (`chain_state::apply::genesis_zone` of LEZ v0.4.1).
/// Every signature on the chain is bound to it, so a signature made for one
/// chain is refused on another, and on a chain recreated on the same
/// channel. The sequencer serves it as `getZoneId`.
#[must_use]
pub fn genesis_zone(channel_id: &[u8; 32], genesis_block_hash: &[u8; 32]) -> [u8; 32] {
    use sha2::{Digest as _, Sha256};

    Sha256::new()
        .chain_update(GENESIS_ZONE_DOMAIN)
        .chain_update(channel_id)
        .chain_update(genesis_block_hash)
        .finalize()
        .into()
}

/// The domain of [`genesis_zone`].
pub const GENESIS_ZONE_DOMAIN: &[u8] = b"/LEZ/v0.4/GenesisZone";

/// The 32-byte value the aggregate key signs for `message` in `zone`: the
/// message hashed with the zone and the key the aggregate account rotates
/// to, which is the same aggregate key.
#[must_use]
pub fn aggregate_signed_digest(
    message: &TransactionMessage,
    zone: &[u8; 32],
    aggregate_x_only_key: &[u8; 32],
) -> [u8; 32] {
    message.message_with_keys(zone, &[witnessed_key_state(aggregate_x_only_key)])
}

/// The plain hash of `message`: `SHA256(PREFIX || borsh(message))` with the
/// public-message domain of LEZ v0.4.1. Nobody signs this value (a signer
/// signs it together with the zone and the key it rotates to); it identifies the planned
/// bytes of a role-signed message.
#[must_use]
pub fn message_hash(message: &TransactionMessage) -> [u8; 32] {
    use lee::{MessageDomain as _, public_transaction::PublicExecution};
    use sha2::{Digest as _, Sha256};

    Sha256::new()
        .chain_update(PublicExecution::PREFIX)
        .chain_update(message.to_bytes())
        .finalize()
        .into()
}

/// The witness of an aggregate-signed transaction: the initial key state,
/// the BIP-340 signature and the x-only key, rotating to the same key.
///
/// # Panics
///
/// Never: a key state encodes to 33 bytes.
#[must_use]
pub fn aggregate_witness(aggregate_x_only_key: &[u8; 32], signature: &[u8; 64]) -> WitnessSet {
    let key_state: SigningKeyState = witnessed_key_state(aggregate_x_only_key);
    let mut auth_data = borsh::to_vec(&key_state).expect("a key state encodes to 33 bytes");
    auth_data.extend_from_slice(signature);
    auth_data.extend_from_slice(aggregate_x_only_key);
    WitnessSet::from_raw_parts(vec![WitnessEntry {
        auth_data,
        next: key_state,
    }])
}

/// A native transfer signed and paid by `from`: the heartbeat, the
/// current-profile clock transaction and the test hooks' nonce thief.
///
/// # Panics
///
/// Never: a transfer message serializes.
#[must_use]
pub fn native_transfer(
    from: AccountId,
    to: AccountId,
    amount: u128,
    nonce: u128,
    recipient_evidence: Option<PublicAccountEvidence>,
) -> TransactionMessage {
    TransactionMessage::new(
        Actor::native_balance(from),
        borsh::to_vec(&native_token::Message::Transfer { to, amount })
            .expect("a transfer serializes"),
        vec![
            (Actor::native_balance(from), Authority::Signer),
            (Actor::native_balance(to), Authority::None),
        ],
        BTreeMap::from([(from, Nonce(nonce))]),
        Some(role_fee(from)),
        recipient_evidence.into_iter().collect(),
    )
}

/// What a depositor's native balance must hold before it initializes and
/// funds an escrow with `aggregate_accounts` aggregate accounts (none for a
/// hashlock escrow, one for a witnessed one, two for XMR): the amount, the
/// fee budget funding pays each aggregate account, and the declared `max_fee`
/// of the two transactions. `None` on overflow.
#[must_use]
pub const fn depositor_funding_requirement(amount: u128, aggregate_accounts: u8) -> Option<u128> {
    let Some(budgets) = WITNESSED_FEE_BUDGET.checked_mul(aggregate_accounts as u128) else {
        return None;
    };
    let Some(fees) = max_fee_for(ESCROW_GAS_LIMIT).checked_mul(2) else {
        return None;
    };
    let Some(with_budgets) = amount.checked_add(budgets) else {
        return None;
    };
    with_budgets.checked_add(fees)
}

/// The escrow message a transaction carries, if it is a root call to
/// `escrow`'s actor.
#[must_use]
pub fn escrow_message_of(transaction: &PublicTransaction, program: AccountId) -> Option<Message> {
    let root = &transaction.message().execution.root;
    (root.to.program_account_id == program)
        .then(|| borsh::from_slice(&root.message).ok())
        .flatten()
}

/// Why an aggregate-signed transaction must not be submitted now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AggregateSubmissionRefusal {
    #[error("the finalized escrow is not in the state the transaction requires")]
    WrongState,
    #[error("the finalized custody does not hold the escrowed amount")]
    CustodyShort,
    #[error("the aggregate account's fee budget is not on chain")]
    BudgetShort,
    #[error("the aggregate account's nonce 0 is already spent")]
    NonceSpent,
    #[error("the validity window is closed or closes within the margin")]
    WindowMargin,
}

/// The finalized facts an aggregate-signed submission is checked against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AggregateSubmissionFacts<'state> {
    /// The escrow state at the finalized block.
    pub state: &'state EscrowState,
    /// The escrow account's native balance at that block.
    pub custody_balance: u128,
    /// The aggregate account's native balance and nonce at that block.
    pub aggregate_balance: u128,
    pub aggregate_nonce: u128,
    /// The timestamp of the newest block known, in milliseconds.
    pub newest_block_timestamp_ms: u64,
}

/// Whether an aggregate-signed `message` may be submitted (ADR 0223): never
/// speculatively. The state must already allow it, the custody and the fee
/// budget must be present, nonce 0 unspent, and the newest block's timestamp
/// must leave [`AGGREGATE_WINDOW_MARGIN_MS`] before a claim's window closes, or
/// be at or past the refund time for an XMR refund, whose window has no end
/// (ADR 0218).
///
/// # Errors
///
/// Returns the first reason the submission could revert.
pub fn aggregate_submission_is_safe(
    message: &Message,
    facts: &AggregateSubmissionFacts<'_>,
) -> Result<(), AggregateSubmissionRefusal> {
    use lez_escrow::ClaimAuthority;

    let state = facts.state;
    let now = facts.newest_block_timestamp_ms;
    let closes_within_margin = |end: u64| now.saturating_add(AGGREGATE_WINDOW_MARGIN_MS) >= end;
    let (allowed, window_ok): (&[EscrowStatus], bool) = match (message, state.claim_authority) {
        (Message::ClaimNativeWitnessed { .. }, ClaimAuthority::AggregateWitness { .. }) => (
            &[EscrowStatus::Funded],
            !closes_within_margin(state.refund_at),
        ),
        (Message::ClaimNativeXmr { .. }, ClaimAuthority::XmrDualAdaptor { .. }) => (
            &[EscrowStatus::XmrClaimAuthorized],
            !closes_within_margin(state.refund_at),
        ),
        // The XMR refund is open from R with no end (ADR 0218): past P it
        // races the punishment, and nonce 0 keeps it to one transaction.
        (Message::RefundNativeXmr { .. }, ClaimAuthority::XmrDualAdaptor { .. }) => (
            &[EscrowStatus::Funded, EscrowStatus::XmrClaimAuthorized],
            now >= state.refund_at,
        ),
        _ => return Err(AggregateSubmissionRefusal::WrongState),
    };
    if !allowed.contains(&state.status) {
        return Err(AggregateSubmissionRefusal::WrongState);
    }
    if facts.custody_balance < state.amount {
        return Err(AggregateSubmissionRefusal::CustodyShort);
    }
    if facts.aggregate_nonce != 0 {
        return Err(AggregateSubmissionRefusal::NonceSpent);
    }
    if facts.aggregate_balance < WITNESSED_FEE_BUDGET {
        return Err(AggregateSubmissionRefusal::BudgetShort);
    }
    if !window_ok {
        return Err(AggregateSubmissionRefusal::WindowMargin);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use lez_escrow::{ClaimAuthority, ESCROW_STATE_VERSION};

    use super::*;

    const PROGRAM: AccountId = AccountId::new([0xE5; 32]);
    const SWAP: [u8; 32] = [11; 32];
    const DEPOSITOR: AccountId = AccountId::new([1; 32]);
    const CLAIMANT: AccountId = AccountId::new([2; 32]);
    const KEY: [u8; 32] = [21; 32];
    const ZONE: [u8; 32] = [0x5A; 32];

    fn address() -> EscrowAddress {
        EscrowAddress::new(PROGRAM, SWAP)
    }

    fn witnessed_state(status: EscrowStatus) -> EscrowState {
        EscrowState {
            version: ESCROW_STATE_VERSION,
            swap_id: SWAP,
            terms_hash: [13; 32],
            claim_authority: ClaimAuthority::AggregateWitness {
                x_only_public_key: KEY,
                account_id: witnessed_account_id(&KEY),
                fee_budget: WITNESSED_FEE_BUDGET,
            },
            depositor: DEPOSITOR,
            claimant: CLAIMANT,
            amount: 75,
            refund_at: 1_000_000,
            status,
        }
    }

    #[test]
    fn a_role_transaction_has_one_signer_who_pays_the_policy_fee() {
        let message = address().claim_with_preimage([12; 32], CLAIMANT, 7);
        assert_eq!(message.nonces, BTreeMap::from([(CLAIMANT, Nonce(7))]));
        assert_eq!(
            message.fee,
            Some(FeeDeclaration::new(
                CLAIMANT,
                ESCROW_GAS_LIMIT,
                0,
                max_fee_for(ESCROW_GAS_LIMIT)
            ))
        );
        assert_eq!(message.execution.root.to, address().actor());
        assert_eq!(message.admission_evidence, vec![address().evidence()]);
    }

    #[test]
    fn funding_declares_and_admits_the_custody_and_every_aggregate_account() {
        let other = [22; 32];
        let message = address().fund(DEPOSITOR, 3, &[KEY, other]);
        let actors = &message.public_context.actors;
        assert_eq!(
            actors.get(&Actor::native_balance(DEPOSITOR)),
            Some(&Authority::Signer)
        );
        for account in [
            address().account(),
            witnessed_account_id(&KEY),
            witnessed_account_id(&other),
        ] {
            assert_eq!(
                actors.get(&Actor::native_balance(account)),
                Some(&Authority::None)
            );
        }
        assert_eq!(
            message.admission_evidence,
            vec![
                address().evidence(),
                PublicAccountEvidence::Key(witnessed_key_state(&KEY)),
                PublicAccountEvidence::Key(witnessed_key_state(&other)),
            ]
        );
    }

    #[test]
    fn an_aggregate_ending_names_only_the_aggregate_account_at_nonce_zero() {
        let aggregate = witnessed_account_id(&KEY);
        let message = address().aggregate_ending(
            &Message::ClaimNativeWitnessed { swap_id: SWAP },
            &KEY,
            CLAIMANT,
        );
        assert_eq!(message.nonces, BTreeMap::from([(aggregate, Nonce(0))]));
        assert_eq!(
            message.fee,
            Some(FeeDeclaration::new(
                aggregate,
                ESCROW_GAS_LIMIT,
                0,
                WITNESSED_FEE_BUDGET
            ))
        );
        // The bytes do not depend on anything a role account does later.
        assert_eq!(
            message,
            address().aggregate_ending(
                &Message::ClaimNativeWitnessed { swap_id: SWAP },
                &KEY,
                CLAIMANT
            )
        );
        let witness = aggregate_witness(&KEY, &[9; 64]);
        let [entry] = witness.entries() else {
            panic!("one entry")
        };
        assert_eq!(entry.auth_data.len(), 33 + 64 + 32);
        assert_eq!(entry.next, witnessed_key_state(&KEY));
        assert_eq!(
            aggregate_signed_digest(&message, &ZONE, &KEY),
            message.message_with_keys(&ZONE, &[entry.next])
        );
        // The signed value is bound to the chain's zone.
        assert_ne!(
            aggregate_signed_digest(&message, &ZONE, &KEY),
            aggregate_signed_digest(&message, &[0x5B; 32], &KEY)
        );
    }

    #[test]
    fn an_aggregate_transaction_is_never_submitted_speculatively() {
        let message = Message::ClaimNativeWitnessed { swap_id: SWAP };
        let funded = witnessed_state(EscrowStatus::Funded);
        let facts = AggregateSubmissionFacts {
            state: &funded,
            custody_balance: 75,
            aggregate_balance: WITNESSED_FEE_BUDGET,
            aggregate_nonce: 0,
            newest_block_timestamp_ms: 1_000_000 - AGGREGATE_WINDOW_MARGIN_MS - 1,
        };
        assert_eq!(aggregate_submission_is_safe(&message, &facts), Ok(()));

        let empty = witnessed_state(EscrowStatus::Empty);
        for (changed, refusal) in [
            (
                AggregateSubmissionFacts {
                    state: &empty,
                    ..facts
                },
                AggregateSubmissionRefusal::WrongState,
            ),
            (
                AggregateSubmissionFacts {
                    custody_balance: 74,
                    ..facts
                },
                AggregateSubmissionRefusal::CustodyShort,
            ),
            (
                AggregateSubmissionFacts {
                    aggregate_nonce: 1,
                    ..facts
                },
                AggregateSubmissionRefusal::NonceSpent,
            ),
            (
                AggregateSubmissionFacts {
                    aggregate_balance: WITNESSED_FEE_BUDGET - 1,
                    ..facts
                },
                AggregateSubmissionRefusal::BudgetShort,
            ),
            (
                AggregateSubmissionFacts {
                    newest_block_timestamp_ms: 1_000_000 - AGGREGATE_WINDOW_MARGIN_MS,
                    ..facts
                },
                AggregateSubmissionRefusal::WindowMargin,
            ),
        ] {
            assert_eq!(
                aggregate_submission_is_safe(&message, &changed),
                Err(refusal)
            );
        }
        // A message of another authority family is refused outright.
        assert_eq!(
            aggregate_submission_is_safe(&Message::ClaimNativeXmr { swap_id: SWAP }, &facts),
            Err(AggregateSubmissionRefusal::WrongState)
        );
    }

    #[test]
    fn an_xmr_refund_is_submitted_from_the_refund_time_with_no_end() {
        const REFUND_AT: u64 = 1_000_000;
        const PUNISH_AT: u64 = 2_000_000;
        let refund_key = [6; 32];
        let state = EscrowState {
            claim_authority: ClaimAuthority::XmrDualAdaptor {
                claim_aggregate_x_only_public_key: KEY,
                claim_aggregate_account_id: witnessed_account_id(&KEY),
                refund_aggregate_x_only_public_key: refund_key,
                refund_aggregate_account_id: witnessed_account_id(&refund_key),
                maker_dleq_transcript_commitment: [1; 32],
                taker_dleq_transcript_commitment: [2; 32],
                claim_partial_context_binding: [3; 32],
                claim_partial_commitment: [4; 32],
                punish_at: PUNISH_AT,
                claim_fee_budget: WITNESSED_FEE_BUDGET,
                refund_fee_budget: WITNESSED_FEE_BUDGET,
            },
            refund_at: REFUND_AT,
            ..witnessed_state(EscrowStatus::Funded)
        };
        let message = Message::RefundNativeXmr { swap_id: SWAP };
        let at = |newest_block_timestamp_ms| AggregateSubmissionFacts {
            state: &state,
            custody_balance: 75,
            aggregate_balance: WITNESSED_FEE_BUDGET,
            aggregate_nonce: 0,
            newest_block_timestamp_ms,
        };
        assert_eq!(
            aggregate_submission_is_safe(&message, &at(REFUND_AT - 1)),
            Err(AggregateSubmissionRefusal::WindowMargin)
        );
        for now in [
            REFUND_AT,
            PUNISH_AT - AGGREGATE_WINDOW_MARGIN_MS,
            PUNISH_AT,
            PUNISH_AT * 2,
        ] {
            assert_eq!(aggregate_submission_is_safe(&message, &at(now)), Ok(()));
        }
    }

    #[test]
    fn the_plain_message_hash_is_the_one_lee_keys_its_signed_value_with() {
        use sha2::{Digest as _, Sha256};

        let message = address().punish_xmr(CLAIMANT, 3);
        let plain = message_hash(&message);
        let mut prefixed = b"/LEE/v0.3/Message/Public/".to_vec();
        prefixed.resize(32, 0);
        prefixed.extend_from_slice(&message.to_bytes());
        assert_eq!(plain, <[u8; 32]>::from(Sha256::digest(&prefixed)));
        // lee derives the signed value from the zone, this hash and the
        // next key.
        let next = witnessed_key_state(&KEY);
        let mut keyed = b"/LEE/v0.4/KeyedMessage/Public/".to_vec();
        keyed.resize(32, 0);
        keyed.extend_from_slice(&ZONE);
        keyed.extend_from_slice(&plain);
        keyed.extend_from_slice(&borsh::to_vec(&next).unwrap());
        assert_eq!(
            message.message_with_keys(&ZONE, &[next]),
            <[u8; 32]>::from(Sha256::digest(&keyed))
        );
    }

    #[test]
    fn the_zone_is_the_hash_of_the_channel_and_the_genesis_block() {
        use sha2::{Digest as _, Sha256};

        let channel = [1; 32];
        let genesis = [2; 32];
        let mut preimage = b"/LEZ/v0.4/GenesisZone".to_vec();
        preimage.extend_from_slice(&channel);
        preimage.extend_from_slice(&genesis);
        assert_eq!(
            genesis_zone(&channel, &genesis),
            <[u8; 32]>::from(Sha256::digest(&preimage))
        );
        assert_ne!(
            genesis_zone(&channel, &genesis),
            genesis_zone(&channel, &[3; 32])
        );
    }

    #[test]
    fn a_depositor_needs_the_amount_the_budgets_and_two_fees() {
        let fee = max_fee_for(ESCROW_GAS_LIMIT);
        assert_eq!(depositor_funding_requirement(75, 0), Some(75 + 2 * fee));
        assert_eq!(
            depositor_funding_requirement(75, 1),
            Some(75 + WITNESSED_FEE_BUDGET + 2 * fee)
        );
        assert_eq!(
            depositor_funding_requirement(75, 2),
            Some(75 + 2 * WITNESSED_FEE_BUDGET + 2 * fee)
        );
        assert_eq!(depositor_funding_requirement(u128::MAX, 0), None);
    }

    #[test]
    fn a_native_transfer_is_a_root_call_to_the_senders_balance() {
        let message = native_transfer(DEPOSITOR, CLAIMANT, 1, 4, None);
        assert_eq!(message.execution.root.to, Actor::native_balance(DEPOSITOR));
        assert_eq!(message.fee, Some(role_fee(DEPOSITOR)));
        assert!(message.admission_evidence.is_empty());
    }
}
