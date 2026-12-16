//! Deterministic LEZ v0.4.1 messages committed before M4 Stage A.
//!
//! The claim (tag 15) and the refund (tag 16) are signed by their aggregate
//! accounts alone, at nonce 0, the only nonce such an account has; their
//! bytes depend on nothing a role account does later. The value an agreement
//! commits for each is the 32-byte value the aggregate key signs in the
//! chain's zone ([`crate::transactions::aggregate_signed_digest`]); the zone
//! is the one of the LEZ channel and genesis block the agreement names
//! ([`crate::transactions::genesis_zone`]). The punishment
//! (tag 17) is signed by the claimant's own account at a planned nonce; the
//! value committed for it is the plain hash of the planned message
//! ([`crate::transactions::message_hash`]), an identifier of those bytes.

use lee::{AccountId, PublicKey, public_transaction::Message};
use lez_escrow::{Message as EscrowMessage, witnessed_account_id};

use crate::transactions::{EscrowAddress, aggregate_signed_digest, message_hash};

/// Stable finalized nonces needed before an M4 Stage-A agreement commits its
/// future claim, signed-refund, and punishment message hashes.
///
/// Owner accounts and aggregate accounts are distinct LEZ accounts, so every
/// nonce must be observed independently in one stable finalized view. Both
/// aggregate accounts must be at nonce 0: an aggregate account signs exactly
/// one transaction, and a nonce above 0 means it is already spent.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct M4StageAFinalizedNonces {
    maker_owner: u128,
    taker_owner: u128,
    claim_authority: u128,
    refund_authority: u128,
}

impl M4StageAFinalizedNonces {
    /// Creates one stable finalized nonce snapshot.
    #[must_use]
    pub const fn new(
        maker_owner: u128,
        taker_owner: u128,
        claim_authority: u128,
        refund_authority: u128,
    ) -> Self {
        Self {
            maker_owner,
            taker_owner,
            claim_authority,
            refund_authority,
        }
    }
}

/// Public inputs needed to plan all three immutable Stage-A LEZ messages.
///
/// Planning happens before `XmrAgreementV1` and Stage B. It performs no node
/// calls and accepts no precomputed or placeholder message hashes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct M4StageAFutureMessageInput {
    zone: [u8; 32],
    escrow_program_id: AccountId,
    swap_id: [u8; 32],
    maker_owner: AccountId,
    taker_owner: AccountId,
    claim_aggregate_x_only_public_key: [u8; 32],
    refund_aggregate_x_only_public_key: [u8; 32],
    finalized_nonces: M4StageAFinalizedNonces,
}

impl M4StageAFutureMessageInput {
    /// Creates an untrusted future-message input. `zone` is the zone of the
    /// LEZ chain the agreement names: `genesis_zone(channel id, genesis
    /// block hash)`.
    #[allow(clippy::too_many_arguments)]
    #[must_use]
    pub const fn new(
        zone: [u8; 32],
        escrow_program_id: AccountId,
        swap_id: [u8; 32],
        maker_owner: AccountId,
        taker_owner: AccountId,
        claim_aggregate_x_only_public_key: [u8; 32],
        refund_aggregate_x_only_public_key: [u8; 32],
        finalized_nonces: M4StageAFinalizedNonces,
    ) -> Self {
        Self {
            zone,
            escrow_program_id,
            swap_id,
            maker_owner,
            taker_owner,
            claim_aggregate_x_only_public_key,
            refund_aggregate_x_only_public_key,
            finalized_nonces,
        }
    }
}

/// Checked nonce schedule committed by a Stage-A future-message plan.
///
/// The Taker's finalized owner nonce is consumed by tag 13
/// `InitializeNativeXmr`; the immediately following `FundNative` consumes
/// the next nonce, and tag 14 `AuthorizeNativeXmrClaim` consumes the nonce
/// after Fund. Claim and refund are signed by their aggregate accounts at
/// nonce 0. The Maker has no preceding owner-signed happy-path effect, so its
/// finalized owner nonce is used by punishment.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct M4StageAPlannedNonces {
    maker_owner_finalized: u128,
    taker_owner_finalized: u128,
    initialize: u128,
    fund: u128,
    authorize: u128,
    claim: u128,
    refund: u128,
    punish: u128,
}

impl M4StageAPlannedNonces {
    /// Stable Maker owner nonce from the finalized snapshot.
    #[must_use]
    pub const fn maker_owner_finalized(self) -> u128 {
        self.maker_owner_finalized
    }

    /// Stable Taker owner nonce from the finalized snapshot.
    #[must_use]
    pub const fn taker_owner_finalized(self) -> u128 {
        self.taker_owner_finalized
    }

    /// Taker nonce planned for tag-13 initialization.
    #[must_use]
    pub const fn initialize(self) -> u128 {
        self.initialize
    }

    /// Taker nonce planned for the immediately following native funding.
    #[must_use]
    pub const fn fund(self) -> u128 {
        self.fund
    }

    /// Taker nonce planned for tag-14 authorization.
    #[must_use]
    pub const fn authorize(self) -> u128 {
        self.authorize
    }

    /// The claim aggregate account's nonce: always 0.
    #[must_use]
    pub const fn claim(self) -> u128 {
        self.claim
    }

    /// The refund aggregate account's nonce: always 0.
    #[must_use]
    pub const fn refund(self) -> u128 {
        self.refund
    }

    /// Maker owner nonce planned for punishment.
    #[must_use]
    pub const fn punish(self) -> u128 {
        self.punish
    }
}

/// Exact LEZ v0.4.1 messages and the values committed into M4 Stage A.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct M4StageAFutureMessagePlan {
    zone: [u8; 32],
    claim_authority: AccountId,
    refund_authority: AccountId,
    nonces: M4StageAPlannedNonces,
    claim_aggregate_x_only_public_key: [u8; 32],
    refund_aggregate_x_only_public_key: [u8; 32],
    claim_message: Message,
    refund_message: Message,
    punish_message: Message,
}

impl M4StageAFutureMessagePlan {
    /// The aggregate account of the claim aggregate x-only key.
    #[must_use]
    pub const fn claim_authority(&self) -> AccountId {
        self.claim_authority
    }

    /// The aggregate account of the refund aggregate x-only key.
    #[must_use]
    pub const fn refund_authority(&self) -> AccountId {
        self.refund_authority
    }

    /// Planned predecessor and settlement nonce schedule.
    #[must_use]
    pub const fn nonces(&self) -> M4StageAPlannedNonces {
        self.nonces
    }

    /// Exact unsigned tag-15 claim message.
    #[must_use]
    pub const fn claim_message(&self) -> &Message {
        &self.claim_message
    }

    /// Exact unsigned tag-16 signed-refund message.
    #[must_use]
    pub const fn refund_message(&self) -> &Message {
        &self.refund_message
    }

    /// Exact unsigned tag-17 punishment message.
    #[must_use]
    pub const fn punish_message(&self) -> &Message {
        &self.punish_message
    }

    /// The value committed as the Stage-A claim message: the 32 bytes the
    /// claim aggregate key signs for the claim.
    #[must_use]
    pub fn claim_hash(&self) -> [u8; 32] {
        aggregate_signed_digest(
            &self.claim_message,
            &self.zone,
            &self.claim_aggregate_x_only_public_key,
        )
    }

    /// The value committed as the Stage-A signed-refund message: the 32
    /// bytes the refund aggregate key signs for the refund.
    #[must_use]
    pub fn refund_hash(&self) -> [u8; 32] {
        aggregate_signed_digest(
            &self.refund_message,
            &self.zone,
            &self.refund_aggregate_x_only_public_key,
        )
    }

    /// The value committed as the Stage-A punishment message: the plain hash
    /// of the message planned at the Maker owner's finalized nonce.
    #[must_use]
    pub fn punish_hash(&self) -> [u8; 32] {
        message_hash(&self.punish_message)
    }
}

/// Fail-closed errors from deterministic Stage-A future-message planning.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum M4StageAFutureMessagePlanError {
    /// Program, swap, owner, or authority identity is invalid or aliased.
    #[error("invalid or aliased M4 Stage-A identity")]
    InvalidIdentity,
    /// The planned Initialize/Fund/Authorize nonce sequence overflowed.
    #[error("M4 Stage-A owner nonce schedule overflowed")]
    NonceOverflow,
    /// An aggregate account's finalized nonce is not 0: its only transaction
    /// is already spent, so no claim or refund can be committed for it.
    #[error("an M4 Stage-A aggregate account's only nonce is already spent")]
    AggregateNonceSpent,
    /// Purpose-separated generated messages produced equal hashes.
    #[error("M4 Stage-A future-message hashes are not distinct")]
    HashCollision,
}

/// Builds the tag-15, tag-16 and tag-17 messages whose committed values
/// become the M4 Stage-A claim, refund, and punishment messages.
///
/// This pure boundary performs no nonce RPC, signing, persistence, or
/// submission. Callers must obtain all four nonces from one stable finalized
/// view and reserve the resulting accounts before countersigning Stage A.
///
/// # Errors
///
/// Rejects invalid or aliased identities, an aggregate account whose nonce
/// is not 0, nonce overflow, or a purpose-separation hash collision.
pub fn plan_m4_stage_a_future_messages(
    input: M4StageAFutureMessageInput,
) -> Result<M4StageAFutureMessagePlan, M4StageAFutureMessagePlanError> {
    let (claim_authority, refund_authority) = validate_identities(&input)?;
    if input.finalized_nonces.claim_authority != 0 || input.finalized_nonces.refund_authority != 0 {
        return Err(M4StageAFutureMessagePlanError::AggregateNonceSpent);
    }
    let initialize = input.finalized_nonces.taker_owner;
    let fund = initialize
        .checked_add(1)
        .ok_or(M4StageAFutureMessagePlanError::NonceOverflow)?;
    let authorize = fund
        .checked_add(1)
        .ok_or(M4StageAFutureMessagePlanError::NonceOverflow)?;
    let nonces = M4StageAPlannedNonces {
        maker_owner_finalized: input.finalized_nonces.maker_owner,
        taker_owner_finalized: input.finalized_nonces.taker_owner,
        initialize,
        fund,
        authorize,
        claim: 0,
        refund: 0,
        punish: input.finalized_nonces.maker_owner,
    };

    let address = EscrowAddress::new(input.escrow_program_id, input.swap_id);
    let swap_id = input.swap_id;
    let plan = M4StageAFutureMessagePlan {
        zone: input.zone,
        claim_authority,
        refund_authority,
        nonces,
        claim_aggregate_x_only_public_key: input.claim_aggregate_x_only_public_key,
        refund_aggregate_x_only_public_key: input.refund_aggregate_x_only_public_key,
        claim_message: address.aggregate_ending(
            &EscrowMessage::ClaimNativeXmr { swap_id },
            &input.claim_aggregate_x_only_public_key,
            input.maker_owner,
        ),
        refund_message: address.aggregate_ending(
            &EscrowMessage::RefundNativeXmr { swap_id },
            &input.refund_aggregate_x_only_public_key,
            input.taker_owner,
        ),
        punish_message: address.punish_xmr(input.maker_owner, nonces.punish),
    };
    if plan.claim_hash() == plan.refund_hash()
        || plan.claim_hash() == plan.punish_hash()
        || plan.refund_hash() == plan.punish_hash()
    {
        return Err(M4StageAFutureMessagePlanError::HashCollision);
    }
    Ok(plan)
}

fn validate_identities(
    input: &M4StageAFutureMessageInput,
) -> Result<(AccountId, AccountId), M4StageAFutureMessagePlanError> {
    let zero = AccountId::new([0; 32]);
    if input.zone == [0; 32]
        || input.escrow_program_id == zero
        || input.swap_id == [0; 32]
        || input.maker_owner == zero
        || input.taker_owner == zero
        || input.maker_owner == input.taker_owner
    {
        return Err(M4StageAFutureMessagePlanError::InvalidIdentity);
    }
    for key in [
        input.claim_aggregate_x_only_public_key,
        input.refund_aggregate_x_only_public_key,
    ] {
        PublicKey::try_new(key).map_err(|_| M4StageAFutureMessagePlanError::InvalidIdentity)?;
    }
    let claim_authority = witnessed_account_id(&input.claim_aggregate_x_only_public_key);
    let refund_authority = witnessed_account_id(&input.refund_aggregate_x_only_public_key);
    if claim_authority == refund_authority
        || [input.maker_owner, input.taker_owner].contains(&claim_authority)
        || [input.maker_owner, input.taker_owner].contains(&refund_authority)
    {
        return Err(M4StageAFutureMessagePlanError::InvalidIdentity);
    }
    Ok((claim_authority, refund_authority))
}
