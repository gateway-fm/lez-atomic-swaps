//! Finalized M4 nonce facts and the finalized escrow program check on LEZ
//! v0.4.1.

mod support;

use std::sync::Arc;

use lee::{Account, AccountId};
use lee_core::{
    account::Nonce,
    program::{PROGRAM_LOADER_ACCOUNT_ID, ProgramHeader},
};
use lez_bridge_protocol::Hex32;
use lez_sidecar::{
    M4FinalizedAccountIds, M4FinalizedAccountPresence, M4StageAFinalizedNonces, ObservationError,
    PINNED_ESCROW_IMAGE_ID, read_stable_m4_finalized_nonce_snapshot,
    verify_finalized_escrow_program,
};
use program_loader_core::LoaderActorState as _;
use support::{
    PROGRAM,
    fake_indexer::{FakeIndexer, GENESIS_HASH, ReplacedBlock},
};

const TIP: u64 = 3;

fn header_account(image_id: [u32; 8], immutable: bool) -> Account {
    Account::default().with_actor_state(
        PROGRAM_LOADER_ACCOUNT_ID,
        ProgramHeader {
            image_id,
            program_first_segment: AccountId::new([0x5B; 32]),
            immutable,
        }
        .to_loader_actor_state()
        .into(),
    )
}

fn account(nonce: u128) -> Account {
    Account {
        nonce: Nonce(nonce),
        ..Account::funded(5)
    }
}

/// Three finalized blocks: the pinned escrow deployed at [`PROGRAM`], the
/// Maker owner at nonce 7 and the Taker owner at nonce 11.
fn indexer() -> Arc<FakeIndexer> {
    let indexer = FakeIndexer::new(TIP);
    indexer.set_account(
        1,
        PROGRAM,
        Some(header_account(PINNED_ESCROW_IMAGE_ID, true)),
    );
    indexer.set_account(2, AccountId::new([1; 32]), Some(account(7)));
    indexer.set_account(2, AccountId::new([2; 32]), Some(account(11)));
    Arc::new(indexer)
}

fn accounts() -> M4FinalizedAccountIds {
    M4FinalizedAccountIds::new(
        AccountId::new([1; 32]),
        AccountId::new([2; 32]),
        AccountId::new([3; 32]),
        AccountId::new([4; 32]),
    )
}

const fn genesis() -> Hex32 {
    Hex32::from_bytes(GENESIS_HASH)
}

#[tokio::test]
async fn stable_snapshot_preserves_exact_finalized_nonce_provenance() {
    let indexer = indexer();
    indexer.set_tips([Some(TIP), Some(TIP + 1)]);
    let snapshot =
        read_stable_m4_finalized_nonce_snapshot(indexer.as_ref(), genesis(), PROGRAM, accounts())
            .await
            .expect("stable finalized snapshot");
    assert_eq!(snapshot.finalized_clock().height, TIP);
    assert_eq!(
        snapshot.finalized_clock().timestamp_ms,
        support::fake_indexer::FIRST_BLOCK_TIMESTAMP_MS + 2_000
    );
    assert_eq!(snapshot.genesis_block_hash(), genesis());
    assert_eq!(snapshot.escrow_program_id(), support::hex32(PROGRAM));
    assert_eq!(snapshot.maker_owner().nonce(), 7);
    assert_eq!(snapshot.taker_owner().nonce(), 11);
    assert_eq!(snapshot.claim_authority().nonce(), 0);
    assert_eq!(
        snapshot.claim_authority().presence(),
        M4FinalizedAccountPresence::AbsentDefaultNonce
    );
    assert_eq!(snapshot.refund_authority().nonce(), 0);
    assert_eq!(
        snapshot.planned_nonces(),
        M4StageAFinalizedNonces::new(7, 11, 0, 0)
    );
}

#[tokio::test]
async fn moving_pinned_finalized_view_fails_closed() {
    let indexer = ReplacedBlock::new(indexer(), TIP, 1);
    assert_eq!(
        read_stable_m4_finalized_nonce_snapshot(&indexer, genesis(), PROGRAM, accounts()).await,
        Err(ObservationError::MovingTip)
    );
}

#[tokio::test]
async fn regressing_finalized_height_fails_closed() {
    let indexer = indexer();
    indexer.set_tips([Some(TIP), Some(TIP - 1)]);
    assert_eq!(
        read_stable_m4_finalized_nonce_snapshot(indexer.as_ref(), genesis(), PROGRAM, accounts())
            .await,
        Err(ObservationError::MovingTip)
    );
}

#[tokio::test]
async fn wrong_genesis_fails_closed_before_snapshot_authority() {
    let indexer = indexer();
    assert_eq!(
        read_stable_m4_finalized_nonce_snapshot(
            indexer.as_ref(),
            Hex32::from_bytes([99; 32]),
            PROGRAM,
            accounts()
        )
        .await,
        Err(ObservationError::InvalidObservation)
    );
    assert_eq!(indexer.calls("getAccountViewAtBlock"), 0);
}

#[tokio::test]
async fn an_absent_owner_account_fails_closed() {
    let indexer = indexer();
    let missing = M4FinalizedAccountIds::new(
        AccountId::new([1; 32]),
        AccountId::new([9; 32]),
        AccountId::new([3; 32]),
        AccountId::new([4; 32]),
    );
    assert_eq!(
        read_stable_m4_finalized_nonce_snapshot(indexer.as_ref(), genesis(), PROGRAM, missing)
            .await,
        Err(ObservationError::InvalidObservation)
    );
}

#[tokio::test]
async fn only_the_pinned_immutable_escrow_program_is_accepted() {
    verify_finalized_escrow_program(indexer().as_ref(), PROGRAM, TIP)
        .await
        .expect("the pinned escrow");

    let mut mutated = PINNED_ESCROW_IMAGE_ID;
    mutated[0] ^= 1;
    for (account, label) in [
        (
            Some(header_account(mutated, true)),
            "a one-bit image id mutation",
        ),
        (
            Some(header_account(PINNED_ESCROW_IMAGE_ID, false)),
            "a header that can still be updated",
        ),
        (
            Some(
                Account::default()
                    .with_actor_state(PROGRAM_LOADER_ACCOUNT_ID, vec![1, 2, 3].into()),
            ),
            "a loader state that is not a header",
        ),
        (None, "no program"),
    ] {
        let indexer = indexer();
        indexer.set_account(2, PROGRAM, account);
        assert_eq!(
            verify_finalized_escrow_program(indexer.as_ref(), PROGRAM, TIP).await,
            Err(ObservationError::InvalidObservation),
            "{label}"
        );
        assert_eq!(
            read_stable_m4_finalized_nonce_snapshot(
                indexer.as_ref(),
                genesis(),
                PROGRAM,
                accounts()
            )
            .await,
            Err(ObservationError::InvalidObservation),
            "{label}"
        );
    }
    // The header in effect at the pinned block is the one checked.
    let indexer = indexer();
    indexer.set_account(TIP + 1, PROGRAM, Some(header_account(mutated, true)));
    verify_finalized_escrow_program(indexer.as_ref(), PROGRAM, TIP)
        .await
        .expect("the header at the pinned block");
}
