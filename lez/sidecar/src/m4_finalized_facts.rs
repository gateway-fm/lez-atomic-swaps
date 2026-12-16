//! Finalized nonce facts of the four M4 (XMR Stage-A) accounts and the
//! finalized identity of the escrow program they plan against, read from the
//! LEZ v0.4.1 indexer.

use lee::{AccountId, Actor};
use lee_core::program::{PROGRAM_LOADER_ACCOUNT_ID, ProgramHeader};
use lez_bridge_protocol::{ChainClock, Hex32};
use program_loader_core::LoaderActorState as _;
use serde::Serialize;

use crate::{
    M4StageAFinalizedNonces, PINNED_ESCROW_IMAGE_ID,
    finalized_claim_observation::{
        FinalizedIndexerApi, HistoricalAccount, ObservationError, block_clock, read_finalized_block,
    },
};

const FINALIZED_SNAPSHOT_BRACKET: &str =
    "fixed_finalized_anchor_genesis_and_tip_reread_by_id_and_hash_latest_tip_monotonic";

/// The four role-bound accounts whose finalized nonces define the M4 future-message schedule.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct M4FinalizedAccountIds {
    maker_owner: AccountId,
    taker_owner: AccountId,
    claim_authority: AccountId,
    refund_authority: AccountId,
}

impl M4FinalizedAccountIds {
    /// Binds all four account roles before any indexer observation occurs.
    #[must_use]
    pub const fn new(
        maker_owner: AccountId,
        taker_owner: AccountId,
        claim_authority: AccountId,
        refund_authority: AccountId,
    ) -> Self {
        Self {
            maker_owner,
            taker_owner,
            claim_authority,
            refund_authority,
        }
    }
}

/// Whether a finalized nonce came from an indexed account or the protocol's absent-account zero.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum M4FinalizedAccountPresence {
    /// The account existed at the pinned finalized block.
    Present,
    /// The account was absent at the pinned finalized block, so its nonce is exactly zero.
    AbsentDefaultNonce,
}

/// One role-bound account nonce with its exact finalized provenance.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct M4FinalizedAccountNonce {
    account_id: Hex32,
    nonce: u128,
    presence: M4FinalizedAccountPresence,
}

impl M4FinalizedAccountNonce {
    /// Returns the exact role-bound account identity.
    pub const fn account_id(&self) -> Hex32 {
        self.account_id
    }

    /// Returns the nonce at the pinned finalized block.
    #[must_use]
    pub const fn nonce(&self) -> u128 {
        self.nonce
    }

    /// Returns whether the nonce came from present or canonical absent-account state.
    #[must_use]
    pub const fn presence(&self) -> M4FinalizedAccountPresence {
        self.presence
    }
}

/// Stable, genesis-bound finalized nonce facts for the four M4 actor
/// accounts, under an escrow program whose finalized header is the pinned
/// escrow.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct StableM4FinalizedNonceSnapshot {
    finalized_clock: ChainClock,
    genesis_block_hash: Hex32,
    escrow_program_id: Hex32,
    maker_owner: M4FinalizedAccountNonce,
    taker_owner: M4FinalizedAccountNonce,
    claim_authority: M4FinalizedAccountNonce,
    refund_authority: M4FinalizedAccountNonce,
    bracket: &'static str,
}

impl StableM4FinalizedNonceSnapshot {
    /// Returns the consensus clock committed by the pinned finalized block.
    pub const fn finalized_clock(&self) -> ChainClock {
        self.finalized_clock
    }

    /// Returns the exact expected and independently observed genesis hash.
    pub const fn genesis_block_hash(&self) -> Hex32 {
        self.genesis_block_hash
    }

    /// Returns the escrow program's account id, whose header at the pinned
    /// block carries the pinned image id and is immutable.
    pub const fn escrow_program_id(&self) -> Hex32 {
        self.escrow_program_id
    }

    /// Returns the Maker owner nonce evidence.
    #[must_use]
    pub const fn maker_owner(&self) -> M4FinalizedAccountNonce {
        self.maker_owner
    }

    /// Returns the Taker owner nonce evidence.
    #[must_use]
    pub const fn taker_owner(&self) -> M4FinalizedAccountNonce {
        self.taker_owner
    }

    /// Returns the claim-authority nonce evidence.
    #[must_use]
    pub const fn claim_authority(&self) -> M4FinalizedAccountNonce {
        self.claim_authority
    }

    /// Returns the refund-authority nonce evidence.
    #[must_use]
    pub const fn refund_authority(&self) -> M4FinalizedAccountNonce {
        self.refund_authority
    }

    /// Projects the exact four nonces into the Stage-A future-message planner input.
    #[must_use]
    pub const fn planned_nonces(&self) -> M4StageAFinalizedNonces {
        M4StageAFinalizedNonces::new(
            self.maker_owner.nonce,
            self.taker_owner.nonce,
            self.claim_authority.nonce,
            self.refund_authority.nonce,
        )
    }
}

/// Reads a stable four-account finalized snapshot bound to the expected
/// genesis, under the escrow program at `escrow_program`.
///
/// The function fixes one finalized anchor, verifies genesis and that anchor
/// independently by both ID and hash before and after the account reads, and
/// rejects a regressing finalized height. A newer finalized height after the
/// pinned reads is safe and does not change the returned anchor.
///
/// At the anchor the escrow program's header must carry
/// [`PINNED_ESCROW_IMAGE_ID`] and be immutable: on LEZ v0.4.1 a program's
/// identity is its account id, and only that header says which code runs
/// under it.
///
/// Maker and Taker owner accounts must exist. The not-yet-created claim and
/// refund authorities use the LEZ canonical absent-account nonce of zero.
///
/// # Errors
///
/// Returns [`ObservationError::Unavailable`] when required finalized data is
/// absent, [`ObservationError::InvalidObservation`] for a wrong genesis, an
/// escrow program that is not the pinned immutable escrow, or a malformed
/// block/account fact, and [`ObservationError::MovingTip`] when the pinned
/// view changes or finality regresses.
pub async fn read_stable_m4_finalized_nonce_snapshot(
    indexer: &dyn FinalizedIndexerApi,
    expected_genesis_hash: Hex32,
    escrow_program: AccountId,
    accounts: M4FinalizedAccountIds,
) -> Result<StableM4FinalizedNonceSnapshot, ObservationError> {
    let finalized_before = indexer
        .last_finalized_block_id()
        .await?
        .ok_or(ObservationError::Unavailable)?;
    let genesis_before = read_finalized_block(indexer, lee::GENESIS_BLOCK_ID).await?;
    if genesis_before.header.hash.0 != *expected_genesis_hash.as_bytes() {
        return Err(ObservationError::InvalidObservation);
    }
    let tip_before = read_finalized_block(indexer, finalized_before).await?;
    if tip_before.header.hash.0 == [0; 32] || tip_before.header.timestamp == 0 {
        return Err(ObservationError::InvalidObservation);
    }

    verify_finalized_escrow_program(indexer, escrow_program, finalized_before).await?;
    let maker = finalized_nonce(indexer, accounts.maker_owner, finalized_before, true).await?;
    let taker = finalized_nonce(indexer, accounts.taker_owner, finalized_before, true).await?;
    let claim = finalized_nonce(indexer, accounts.claim_authority, finalized_before, false).await?;
    let refund =
        finalized_nonce(indexer, accounts.refund_authority, finalized_before, false).await?;

    let genesis_after = read_finalized_block(indexer, lee::GENESIS_BLOCK_ID).await?;
    let tip_after = read_finalized_block(indexer, finalized_before).await?;
    let finalized_after = indexer
        .last_finalized_block_id()
        .await?
        .ok_or(ObservationError::Unavailable)?;
    if genesis_after != genesis_before || tip_after != tip_before {
        return Err(ObservationError::MovingTip);
    }
    if finalized_after < finalized_before {
        return Err(ObservationError::MovingTip);
    }

    Ok(StableM4FinalizedNonceSnapshot {
        finalized_clock: block_clock(&tip_before.header),
        genesis_block_hash: expected_genesis_hash,
        escrow_program_id: Hex32::from_bytes(escrow_program.into_value()),
        maker_owner: maker,
        taker_owner: taker,
        claim_authority: claim,
        refund_authority: refund,
        bracket: FINALIZED_SNAPSHOT_BRACKET,
    })
}

/// Checks that, after finalized block `block_id`, the program loader's header
/// on `program` names [`PINNED_ESCROW_IMAGE_ID`] and is immutable.
///
/// # Errors
///
/// Returns [`ObservationError::InvalidObservation`] for an absent header,
/// a loader state that is not a header, another image id, or a header that
/// can still be updated; [`ObservationError::Unavailable`] when the indexer
/// does not answer.
pub async fn verify_finalized_escrow_program(
    indexer: &dyn FinalizedIndexerApi,
    program: AccountId,
    block_id: u64,
) -> Result<(), ObservationError> {
    let account = indexer
        .account_view_at_block(Actor::new(program, PROGRAM_LOADER_ACCOUNT_ID), block_id)
        .await?
        .require_present()?;
    let header =
        ProgramHeader::from_loader_actor_state(account.data.actor_state(PROGRAM_LOADER_ACCOUNT_ID))
            .ok_or(ObservationError::InvalidObservation)?;
    if header.image_id != PINNED_ESCROW_IMAGE_ID || !header.immutable {
        return Err(ObservationError::InvalidObservation);
    }
    Ok(())
}

async fn finalized_nonce(
    indexer: &dyn FinalizedIndexerApi,
    account_id: AccountId,
    block_id: u64,
    require_present: bool,
) -> Result<M4FinalizedAccountNonce, ObservationError> {
    let account_id_hex = Hex32::from_bytes(account_id.into_value());
    // The view of the account's native balance carries the account's nonce.
    match indexer
        .account_view_at_block(Actor::native_balance(account_id), block_id)
        .await?
    {
        HistoricalAccount::Present(account) => Ok(M4FinalizedAccountNonce {
            account_id: account_id_hex,
            nonce: account.nonce.0,
            presence: M4FinalizedAccountPresence::Present,
        }),
        HistoricalAccount::Absent if !require_present => Ok(M4FinalizedAccountNonce {
            account_id: account_id_hex,
            nonce: 0,
            presence: M4FinalizedAccountPresence::AbsentDefaultNonce,
        }),
        HistoricalAccount::Absent => Err(ObservationError::InvalidObservation),
    }
}
