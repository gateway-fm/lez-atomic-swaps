//! A Maker XMR punishment signed by the shared LEZ owner at its live nonce
//! loses that nonce when another transaction of the owner takes it first; it
//! can then never be included, and after the punish time nobody else moves
//! the escrow. Asked for again, the punishment is classified by hash after
//! the owner's live nonce is read: one not found whose nonce the account
//! passed, or one included and reverted, is re-planned at the live nonce into
//! a durable lineage slot (the original stays reserved), the superseded bytes
//! are never admitted again, and the lineage survives a restart, also one
//! that comes between a re-plan and its journal entry. An applied
//! punishment, or one whose nonce is still live, is never re-planned.
#![cfg(any(target_os = "linux", target_os = "macos"))]

mod support;

use std::{fs, path::Path, sync::Arc};

use lez_bridge_client::BridgeClientError;
use lez_bridge_protocol::{
    MessageContext, Participant, PrepareNativeXmrPunishV3Request, PreparedTransaction,
    SubmissionOutcome, SubmitTransactionRequest, XmrNativeEscrowTermsV3,
};
use lez_sidecar::{
    NativePrepareError, decode_official_public_transaction, decode_prepared_for_signer,
    sequencer_client::LeeTransaction, transactions::escrow_message_of,
};
use support::{
    NOT_FOUND, PROGRAM, account_of, aggregate_key,
    bridge::{self, Sidecar},
    context,
    fake_indexer::FakeIndexer,
    fake_sequencer::FakeSequencer,
    private_directory, xmr_terms,
};

const TAKER: u8 = 62;
const MAKER: u8 = 65;
const FIRST_NONCE: u128 = 41;
const PREPARE_ID: &str = "m4-tag17-prepare-001-replan";

/// XMR escrow terms whose committed messages are planned at nonce 0, as the
/// Maker Node's Stage A plans them.
fn terms() -> XmrNativeEscrowTermsV3 {
    xmr_terms(TAKER, MAKER, aggregate_key(63).0, aggregate_key(64).0, 0)
}

fn nonce_of(prepared: &PreparedTransaction) -> u128 {
    let transaction = decode_prepared_for_signer(prepared, account_of(MAKER), &support::zone())
        .expect("signer transaction");
    support::nonce_of(&transaction, account_of(MAKER))
}

/// The Maker owner's account at `nonce`, as the chain holds it.
fn set_live_nonce(sequencer: &FakeSequencer, nonce: u128) {
    bridge::set_signer(sequencer, MAKER, nonce, u128::MAX / 2);
}

/// Includes the exact transaction, applied or reverted; the owner's nonce
/// passes it.
fn include_exact(sequencer: &FakeSequencer, prepared: &PreparedTransaction, success: bool) {
    let transaction = decode_official_public_transaction(prepared.exact_bytes.as_slice())
        .expect("official prepared transaction");
    sequencer
        .chain()
        .include_transaction(LeeTransaction::Public(transaction), success);
}

fn request(sidecar: &Sidecar) -> PrepareNativeXmrPunishV3Request {
    PrepareNativeXmrPunishV3Request::new(
        context(bridge::RUN, PREPARE_ID, Participant::Maker),
        sidecar.descriptor.clone(),
        terms(),
    )
}

/// The tool's preparation: the same request every time.
async fn prepare(sidecar: &Sidecar) -> Result<PreparedTransaction, BridgeClientError> {
    let prepared = sidecar
        .client()
        .prepare_native_xmr_punish_v3(request(sidecar))
        .await?;
    sidecar
        .planner
        .validate_prepared_native_xmr_punish_v3(&request(sidecar), &prepared)
        .expect("a prepared punishment validates");
    Ok(prepared.punish)
}

/// The tool's submission: request id from the transaction id.
async fn submit(sidecar: &Sidecar, punish: &PreparedTransaction) -> SubmissionOutcome {
    sidecar
        .client()
        .submit_transaction(SubmitTransactionRequest::new(
            MessageContext::new(
                bridge::run_id(),
                punish.transaction_id.submission_request_id(),
                Participant::Maker,
            ),
            sidecar.descriptor.clone(),
            punish.clone(),
        ))
        .await
        .expect("submission answered")
        .outcome
}

async fn start(sequencer: &FakeSequencer, state: &Path) -> Sidecar {
    bridge::start(
        Participant::Maker,
        MAKER,
        sequencer,
        Arc::new(FakeIndexer::new(3)),
        state,
    )
    .await
}

async fn sequencer() -> FakeSequencer {
    let sequencer = bridge::sequencer().await;
    set_live_nonce(&sequencer, FIRST_NONCE);
    sequencer
}

fn supersession_files(directory: &Path) -> Vec<String> {
    let mut names = fs::read_dir(directory)
        .expect("planner directory listing")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .filter(|name| name.starts_with("xmr-native-punish-supersession."))
        .collect::<Vec<_>>();
    names.sort();
    names
}

fn punish_message(prepared: &PreparedTransaction) -> lez_escrow::Message {
    let transaction = decode_official_public_transaction(prepared.exact_bytes.as_slice())
        .expect("official prepared transaction");
    escrow_message_of(&transaction, PROGRAM).expect("an escrow message")
}

#[tokio::test]
#[allow(
    clippy::too_many_lines,
    reason = "one punishment lineage is followed end to end"
)]
async fn a_punishment_whose_nonce_was_taken_is_replanned_at_the_live_nonce() {
    let sequencer = sequencer().await;
    let state = private_directory();
    let sidecar = start(&sequencer, state.path()).await;

    let original = prepare(&sidecar).await.expect("punishment prepared");
    assert_eq!(nonce_of(&original), FIRST_NONCE);
    assert_eq!(
        submit(&sidecar, &original).await,
        SubmissionOutcome::Accepted
    );
    assert_eq!(sequencer.calls("sendTransaction"), 1);

    // Another transaction of the Maker's owner took nonce 41 first; the
    // punishment is not found.
    set_live_nonce(&sequencer, FIRST_NONCE + 1);
    let replanned = prepare(&sidecar).await.expect("punishment re-planned");
    assert_eq!(nonce_of(&replanned), FIRST_NONCE + 1);
    assert_ne!(replanned.transaction_id, original.transaction_id);
    assert_eq!(
        punish_message(&original),
        punish_message(&replanned),
        "the same punishment of the same escrow"
    );
    assert_eq!(
        supersession_files(state.path()),
        ["xmr-native-punish-supersession.1.v3.json"]
    );
    assert!(
        state
            .path()
            .join("xmr-native-punish-reservation.v3.json")
            .exists(),
        "the original reservation stays"
    );

    // The superseded bytes are no longer owned: never sent again. Their
    // journaled submission replays without reaching the node.
    assert!(
        sidecar
            .planner
            .validate_owned_submission(&original)
            .await
            .is_err()
    );
    assert_eq!(
        submit(&sidecar, &original).await,
        SubmissionOutcome::Accepted
    );
    assert_eq!(sequencer.calls("sendTransaction"), 1);
    assert_eq!(
        submit(&sidecar, &replanned).await,
        SubmissionOutcome::Accepted
    );
    assert_eq!(sequencer.calls("sendTransaction"), 2);

    // Asked again with the nonce still at the re-plan's: the same bytes.
    assert_eq!(prepare(&sidecar).await.expect("replay"), replanned);
    assert_eq!(supersession_files(state.path()).len(), 1);

    // A restart recovers the lineage; the current punishment is the re-plan.
    sidecar.stop().await;
    let restarted = start(&sequencer, state.path()).await;
    assert_eq!(prepare(&restarted).await.expect("recovered"), replanned);
    assert!(
        restarted
            .planner
            .validate_owned_submission(&original)
            .await
            .is_err()
    );
    restarted.stop().await;
}

// "Live nonce above the planned nonce" is no supersession by itself: the
// punishment consumes its own nonce when it lands. An applied punishment
// whose nonce the account passed stays the answer and is already known.
#[tokio::test]
async fn an_applied_punishment_or_a_live_nonce_is_never_replanned() {
    let sequencer = sequencer().await;
    let state = private_directory();
    let sidecar = start(&sequencer, state.path()).await;

    let original = prepare(&sidecar).await.expect("punishment prepared");
    // The nonce has not moved: nothing to re-plan.
    assert_eq!(prepare(&sidecar).await.expect("same"), original);
    assert!(matches!(
        sidecar
            .planner
            .supersede_native_xmr_punish_v3(
                &request(&sidecar),
                original.transaction_id,
                FIRST_NONCE,
                NOT_FOUND,
            )
            .await,
        Err(NativePrepareError::SupersededNonceStillLive)
    ));
    // It landed and applied, which moved the nonce: kept, never re-planned.
    include_exact(&sequencer, &original, true);
    assert_eq!(prepare(&sidecar).await.expect("applied"), original);
    assert_eq!(
        submit(&sidecar, &original).await,
        SubmissionOutcome::AlreadyKnown
    );
    assert!(supersession_files(state.path()).is_empty());
    assert_eq!(sequencer.calls("sendTransaction"), 0);
    sidecar.stop().await;
}

// A punishment sent before the punish time is included and reverted: its
// nonce is consumed and its bytes are terminal (a submission of them answers
// `reverted`). The punishment is still allowed after the punish time, so it
// is re-planned at the live nonce.
#[tokio::test]
async fn a_reverted_punishment_is_answered_reverted_and_replanned() {
    let sequencer = sequencer().await;
    let state = private_directory();
    let sidecar = start(&sequencer, state.path()).await;

    let original = prepare(&sidecar).await.expect("punishment prepared");
    sequencer.chain().include_on_send = Some(false);
    assert_eq!(
        submit(&sidecar, &original).await,
        SubmissionOutcome::Accepted
    );
    let block_id = sequencer.chain().head;
    sequencer.chain().include_on_send = None;
    // The current punishment is decided again on every submission: the
    // chain says it reverted, and it is not sent again.
    assert_eq!(
        submit(&sidecar, &original).await,
        SubmissionOutcome::Reverted { block_id }
    );
    assert_eq!(sequencer.calls("sendTransaction"), 1);

    let replanned = prepare(&sidecar)
        .await
        .expect("re-planned after the revert");
    assert_eq!(nonce_of(&replanned), FIRST_NONCE + 1);
    assert_eq!(
        supersession_files(state.path()),
        ["xmr-native-punish-supersession.1.v3.json"]
    );
    assert_eq!(
        submit(&sidecar, &replanned).await,
        SubmissionOutcome::Accepted
    );
    assert_eq!(sequencer.calls("sendTransaction"), 2);
    sidecar.stop().await;
}

#[tokio::test]
async fn a_restart_after_a_replan_and_before_its_journal_entry_starts() {
    let sequencer = sequencer().await;
    let state = private_directory();
    let sidecar = start(&sequencer, state.path()).await;
    let original = prepare(&sidecar).await.expect("punishment prepared");

    // The re-plan is reserved, the journal still answers the original.
    set_live_nonce(&sequencer, FIRST_NONCE + 3);
    let replanned = sidecar
        .planner
        .supersede_native_xmr_punish_v3(
            &request(&sidecar),
            original.transaction_id,
            FIRST_NONCE + 3,
            NOT_FOUND,
        )
        .await
        .expect("re-planned in the planner only")
        .punish;
    assert_eq!(nonce_of(&replanned), FIRST_NONCE + 3);
    sidecar.stop().await;

    let restarted = start(&sequencer, state.path()).await;
    assert_eq!(prepare(&restarted).await.expect("recovered"), replanned);
    restarted.stop().await;
}

/// The punishment has no upper window and after P nothing else moves the
/// escrow, so a punishment can always still land: it is re-planned for as
/// long as its nonce keeps being taken, past five re-plans, never given up
/// for the count (the rule of issue #172), and its current bytes are sent
/// again until they land. A restart recovers the whole lineage.
#[tokio::test]
async fn a_punishment_replanned_more_than_five_times_still_lands() {
    let sequencer = sequencer().await;
    let state = private_directory();
    let sidecar = start(&sequencer, state.path()).await;
    let mut current = prepare(&sidecar).await.expect("punishment prepared");
    for step in 1..=8_u128 {
        set_live_nonce(&sequencer, FIRST_NONCE + step);
        let replanned = prepare(&sidecar)
            .await
            .expect("re-planned while it can land");
        assert_eq!(nonce_of(&replanned), FIRST_NONCE + step);
        assert_ne!(replanned, current);
        current = replanned;
    }
    assert_eq!(supersession_files(state.path()).len(), 8);

    // Accepted is not included: the sequencer may drop it, so the current
    // punishment is sent again.
    assert_eq!(
        submit(&sidecar, &current).await,
        SubmissionOutcome::Accepted
    );
    assert_eq!(
        submit(&sidecar, &current).await,
        SubmissionOutcome::Accepted
    );
    assert_eq!(sequencer.calls("sendTransaction"), 2);

    sidecar.stop().await;
    let restarted = start(&sequencer, state.path()).await;
    assert_eq!(
        prepare(&restarted).await.expect("lineage recovered"),
        current
    );
    // It lands, which moves the nonce: kept, and already known.
    include_exact(&sequencer, &current, true);
    assert_eq!(prepare(&restarted).await.expect("applied"), current);
    assert_eq!(
        submit(&restarted, &current).await,
        SubmissionOutcome::AlreadyKnown
    );
    assert_eq!(sequencer.calls("sendTransaction"), 2);
    restarted.stop().await;
}
