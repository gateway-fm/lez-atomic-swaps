//! The native refund through the authenticated bridge server: its durable
//! preparation, its submission's journal (decided again on the chain), its
//! revert and its re-plan at the live nonce.

#![cfg(any(target_os = "linux", target_os = "macos"))]

mod support;

use std::{fs, os::unix::fs::PermissionsExt as _, path::Path, sync::Arc};

use lee_core::signing_key::signature_program_id;
use lez_bridge_client::BridgeClientError;
use lez_bridge_protocol::{
    ErrorCode, MessageContext, Participant, PrepareNativeRefundRequest,
    PrepareWitnessedEscrowRequest, PreparedTransaction, SubmissionOutcome,
    SubmitTransactionRequest, WitnessedNativeEscrowTerms,
};
use lez_sidecar::sequencer_client::{LeeTransaction, TransactionHash};
use support::{
    account_of, aggregate_key,
    bridge::{self, Sidecar},
    context,
    fake_indexer::FakeIndexer,
    fake_sequencer::FakeSequencer,
    nonce_of, private_directory, witnessed_terms,
};

/// The depositor (the Maker) signs with the secret `[141; 32]`.
const DEPOSITOR: u8 = 141;
const CLAIMANT: u8 = 142;

fn terms() -> WitnessedNativeEscrowTerms {
    witnessed_terms(
        Participant::Maker,
        DEPOSITOR,
        CLAIMANT,
        aggregate_key(143).0,
    )
}

fn refund_request(sidecar: &Sidecar, request: &str) -> PrepareNativeRefundRequest {
    PrepareNativeRefundRequest::new_witnessed(
        context(bridge::RUN, request, Participant::Maker),
        sidecar.descriptor.clone(),
        terms(),
    )
}

fn witnessed_escrow_request(sidecar: &Sidecar) -> PrepareWitnessedEscrowRequest {
    PrepareWitnessedEscrowRequest::new(
        context(
            bridge::RUN,
            "bridge-witnessed-escrow-prepare-0001",
            Participant::Maker,
        ),
        sidecar.descriptor.clone(),
        terms(),
    )
}

async fn start(sequencer: &FakeSequencer, state: &Path) -> Sidecar {
    bridge::start(
        Participant::Maker,
        DEPOSITOR,
        sequencer,
        Arc::new(FakeIndexer::new(3)),
        state,
    )
    .await
}

/// How many times a planner read the depositor's signing state.
fn signing_reads(sequencer: &FakeSequencer) -> usize {
    let program = signature_program_id().to_string();
    sequencer
        .requests()
        .iter()
        .filter(|(method, params)| {
            method == "getAccountView"
                && params[0]["program_account_id"].as_str() == Some(program.as_str())
        })
        .count()
}

fn submission(sidecar: &Sidecar, refund: PreparedTransaction) -> SubmitTransactionRequest {
    SubmitTransactionRequest::new(
        MessageContext::new(
            bridge::run_id(),
            refund.transaction_id.submission_request_id(),
            Participant::Maker,
        ),
        sidecar.descriptor.clone(),
        refund,
    )
}

/// A Maker sidecar holding a prepared witnessed escrow and its refund;
/// returns the sidecar and the refund's exact submission.
async fn sidecar_with_prepared_refund(
    sequencer: &FakeSequencer,
    state: &Path,
) -> (Sidecar, SubmitTransactionRequest) {
    let sidecar = start(sequencer, state).await;
    let _ = sidecar
        .client()
        .prepare_witnessed_escrow(witnessed_escrow_request(&sidecar))
        .await
        .unwrap();
    let refund = sidecar
        .client()
        .prepare_native_refund(refund_request(
            &sidecar,
            "bridge-native-refund-prepare-0001",
        ))
        .await
        .unwrap()
        .refund;
    let submission = submission(&sidecar, refund);
    (sidecar, submission)
}

fn assert_remote_code<T: std::fmt::Debug>(
    result: Result<T, BridgeClientError>,
    expected: ErrorCode,
) {
    let Err(BridgeClientError::Remote(error)) = result else {
        panic!("expected remote {expected:?}, got {result:?}");
    };
    assert_eq!(error.code(), expected);
}

#[tokio::test]
async fn authenticated_prepare_is_exact_and_restored_after_server_and_planner_restart() {
    let sequencer = bridge::sequencer().await;
    let state = private_directory();
    let first = start(&sequencer, state.path()).await;
    let prepared_witnessed = first
        .client()
        .prepare_witnessed_escrow(witnessed_escrow_request(&first))
        .await
        .unwrap();
    let prepared = first
        .client()
        .prepare_native_refund(refund_request(&first, "bridge-native-refund-prepare-0001"))
        .await
        .unwrap();
    let reads = signing_reads(&sequencer);
    first.stop().await;

    let restarted = start(&sequencer, state.path()).await;
    let replayed_witnessed = restarted
        .client()
        .prepare_witnessed_escrow(witnessed_escrow_request(&restarted))
        .await
        .unwrap();
    assert_eq!(replayed_witnessed, prepared_witnessed);
    let replayed = restarted
        .client()
        .prepare_native_refund(refund_request(
            &restarted,
            "bridge-native-refund-prepare-0001",
        ))
        .await
        .unwrap();
    assert_eq!(replayed, prepared);
    assert_eq!(
        signing_reads(&sequencer),
        reads,
        "the restarted planner signed nothing anew"
    );
    restarted.stop().await;
}

#[tokio::test]
async fn a_refund_refused_before_its_send_is_sent_once_under_the_same_request_id() {
    let sequencer = bridge::sequencer().await;
    let state = private_directory();
    let (sidecar, submission) = sidecar_with_prepared_refund(&sequencer, state.path()).await;

    // The lookup by hash before the send fails: nothing is sent.
    sequencer.fail_next("getTransaction", 1);
    assert_remote_code(
        sidecar
            .client()
            .submit_transaction(submission.clone())
            .await,
        ErrorCode::Unavailable,
    );
    assert_eq!(sequencer.calls("sendTransaction"), 0);

    // The same request id is tried again, not answered from the journal.
    let accepted = sidecar
        .client()
        .submit_transaction(submission.clone())
        .await
        .unwrap();
    assert_eq!(accepted.outcome, SubmissionOutcome::Accepted);
    assert_eq!(sequencer.calls("sendTransaction"), 1);

    // Asked for again, the acceptance is decided on the chain again: the
    // sequencer dropped it (it is not found), so the same bytes go out once
    // more; once they land they are already known and not sent.
    let again = sidecar
        .client()
        .submit_transaction(submission.clone())
        .await
        .unwrap();
    assert_eq!(again.outcome, SubmissionOutcome::Accepted);
    assert_eq!(sequencer.calls("sendTransaction"), 2);
    sequencer.chain().include_on_send = Some(true);
    let landed = sidecar
        .client()
        .submit_transaction(submission.clone())
        .await
        .unwrap();
    assert_eq!(landed.outcome, SubmissionOutcome::Accepted);
    assert_eq!(sequencer.calls("sendTransaction"), 3);
    let known = sidecar
        .client()
        .submit_transaction(submission)
        .await
        .unwrap();
    assert_eq!(known.outcome, SubmissionOutcome::AlreadyKnown);
    assert_eq!(sequencer.calls("sendTransaction"), 3);
    sidecar.stop().await;
}

/// Issue #187: the durable store read that classifies a submission before
/// its send fails (here the planner's reservation file cannot be opened).
/// That decides nothing about the bytes, so it is answered `unavailable`,
/// as a node that did not answer is, and the same request id goes through
/// once the store reads again; it is not an invalid transaction replayed for
/// good.
#[tokio::test]
async fn a_store_read_failure_before_the_send_is_tried_again_under_the_same_request_id() {
    let sequencer = bridge::sequencer().await;
    let state = private_directory();
    let (sidecar, submission) = sidecar_with_prepared_refund(&sequencer, state.path()).await;
    let lookups = sequencer.calls("getTransaction");

    // A reservation entry the classifier reads on every submission, made
    // unreadable: its open fails with EACCES.
    let unreadable = state.path().join("xmr-current-profile-clock.v1.json");
    fs::write(&unreadable, b"{}").unwrap();
    fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::File::open(&unreadable).is_ok() {
        // Running as root, no permission makes the open fail: nothing to
        // inject.
        fs::remove_file(&unreadable).unwrap();
        sidecar.stop().await;
        return;
    }
    assert_remote_code(
        sidecar
            .client()
            .submit_transaction(submission.clone())
            .await,
        ErrorCode::Unavailable,
    );
    assert_eq!(
        sequencer.calls("getTransaction"),
        lookups,
        "refused before the node was asked"
    );
    assert_eq!(sequencer.calls("sendTransaction"), 0);

    // The store reads again: the same request id is looked up and sent once.
    fs::remove_file(&unreadable).unwrap();
    let accepted = sidecar
        .client()
        .submit_transaction(submission)
        .await
        .unwrap();
    assert_eq!(accepted.outcome, SubmissionOutcome::Accepted);
    assert_eq!(sequencer.calls("sendTransaction"), 1);
    sidecar.stop().await;
}

#[tokio::test]
async fn a_refund_whose_send_was_reached_is_decided_on_the_chain_again() {
    let sequencer = bridge::sequencer().await;
    let state = private_directory();
    let (sidecar, submission) = sidecar_with_prepared_refund(&sequencer, state.path()).await;

    // Refused before the send first, then the send is reached and fails:
    // the transaction may be at the sequencer.
    sequencer.fail_next("getTransaction", 1);
    sequencer.fail_sends(Some((-32_603, "node failure")));
    assert_remote_code(
        sidecar
            .client()
            .submit_transaction(submission.clone())
            .await,
        ErrorCode::Unavailable,
    );
    assert_remote_code(
        sidecar
            .client()
            .submit_transaction(submission.clone())
            .await,
        ErrorCode::UnknownSubmissionOutcome,
    );
    assert_eq!(sequencer.calls("sendTransaction"), 1);

    // An unknown outcome is no answer: replayed, it would hold the LEZ in
    // the escrow for good (the caller asks again only while the escrow is
    // still refundable). The same bytes are looked up and sent again.
    sequencer.fail_sends(None);
    let accepted = sidecar
        .client()
        .submit_transaction(submission)
        .await
        .unwrap();
    assert_eq!(accepted.outcome, SubmissionOutcome::Accepted);
    assert_eq!(sequencer.calls("sendTransaction"), 2);
    sidecar.stop().await;
}

#[tokio::test]
async fn a_second_call_while_the_first_is_refused_before_its_send_sends_nothing() {
    let sequencer = bridge::sequencer().await;
    let state = private_directory();
    let (sidecar, submission) = sidecar_with_prepared_refund(&sequencer, state.path()).await;
    let lookups = sequencer.calls("getTransaction");

    // The first call's lookup is held, then fails.
    sequencer.lookup_hold.hold_next();
    sequencer.fail_next("getTransaction", 1);
    let first = tokio::spawn({
        let client = sidecar.client();
        let submission = submission.clone();
        async move { client.submit_transaction(submission).await }
    });
    sequencer.lookup_hold.held().await;

    // The same request id meanwhile reaches neither the node nor a send (the
    // sidecar takes one connection at a time; a request that got in would
    // meet the first one's in-flight marker).
    let second = sidecar
        .client()
        .submit_transaction(submission.clone())
        .await;
    assert!(second.is_err(), "a concurrent call is refused: {second:?}");
    assert_eq!(sequencer.calls("getTransaction"), lookups + 1);

    sequencer.lookup_hold.release();
    assert_remote_code(first.await.unwrap(), ErrorCode::Unavailable);
    assert_eq!(sequencer.calls("sendTransaction"), 0);

    // Tried again afterwards: sent exactly once.
    let accepted = sidecar
        .client()
        .submit_transaction(submission)
        .await
        .unwrap();
    assert_eq!(accepted.outcome, SubmissionOutcome::Accepted);
    assert_eq!(sequencer.calls("sendTransaction"), 1);
    sidecar.stop().await;
}

/// The sidecar's state directory as a SIGKILL leaves it: every file as it is
/// on disk at that instant.
fn copy_state_directory(from: &Path, to: &Path) {
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            fs::create_dir(&target).unwrap();
            fs::set_permissions(&target, fs::Permissions::from_mode(0o700)).unwrap();
            copy_state_directory(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), &target).unwrap();
        }
    }
}

#[tokio::test]
async fn a_refund_in_flight_at_a_kill_is_decided_on_the_chain_again_after_the_restart() {
    let sequencer = bridge::sequencer().await;
    let state = private_directory();
    let (sidecar, submission) = sidecar_with_prepared_refund(&sequencer, state.path()).await;

    // The lookup before the refund's one send is held, and the sidecar is
    // killed while it waits: its journal holds the in-flight marker.
    sequencer.lookup_hold.hold_next();
    let held = tokio::spawn({
        let client = sidecar.client();
        let submission = submission.clone();
        async move { client.submit_transaction(submission).await }
    });
    sequencer.lookup_hold.held().await;
    let killed = private_directory();
    copy_state_directory(state.path(), killed.path());
    assert_eq!(sequencer.calls("sendTransaction"), 0);

    let restarted = start(&sequencer, killed.path()).await;
    let accepted = restarted
        .client()
        .submit_transaction(submission)
        .await
        .unwrap();
    assert_eq!(accepted.outcome, SubmissionOutcome::Accepted);
    assert_eq!(sequencer.calls("sendTransaction"), 1);

    restarted.stop().await;
    held.abort();
    sequencer.lookup_hold.release();
}

#[tokio::test]
async fn a_refund_refused_by_name_is_still_replayed_and_never_sent() {
    let sequencer = bridge::sequencer().await;
    let state = private_directory();
    let (sidecar, submission) = sidecar_with_prepared_refund(&sequencer, state.path()).await;

    // The node holds another transaction under the refund's hash: a definite
    // refusal, not an unknown outcome.
    let escrow = sidecar
        .client()
        .prepare_witnessed_escrow(witnessed_escrow_request(&sidecar))
        .await
        .unwrap();
    let substituted = LeeTransaction::Public(
        lez_sidecar::decode_official_public_transaction(
            escrow.initialization.exact_bytes.as_slice(),
        )
        .unwrap(),
    );
    sequencer.chain().included.insert(
        TransactionHash(*submission.transaction.transaction_id.as_bytes()),
        (substituted, 1, support::fake_sequencer::receipt(true)),
    );
    let lookups = sequencer.calls("getTransaction");
    for _ in 0..2 {
        let refused = sidecar
            .client()
            .submit_transaction(submission.clone())
            .await;
        let Err(BridgeClientError::Remote(error)) = refused else {
            panic!("expected a remote refusal, got {refused:?}");
        };
        assert_ne!(error.code(), ErrorCode::UnknownSubmissionOutcome);
        assert_ne!(error.code(), ErrorCode::Unavailable);
    }
    assert_eq!(
        sequencer.calls("getTransaction"),
        lookups + 1,
        "the refusal is replayed, not decided again"
    );
    assert_eq!(sequencer.calls("sendTransaction"), 0);
    sidecar.stop().await;
}

// LEZ v0.4.1 includes a refund whose action fails (sent before the refund
// time): its receipt reports failure, its fee is charged and the depositor's
// nonce is consumed. Its bytes are terminal: a submission of them answers
// `reverted` with its block and never sends them again.
#[tokio::test]
async fn a_reverted_refund_is_answered_reverted_and_never_sent_again() {
    let sequencer = bridge::sequencer().await;
    let state = private_directory();
    let (sidecar, submission) = sidecar_with_prepared_refund(&sequencer, state.path()).await;
    sequencer.chain().include_on_send = Some(false);
    let accepted = sidecar
        .client()
        .submit_transaction(submission.clone())
        .await
        .unwrap();
    assert_eq!(accepted.outcome, SubmissionOutcome::Accepted);
    let block_id = sequencer.chain().head;
    for _ in 0..2 {
        let reverted = sidecar
            .client()
            .submit_transaction(submission.clone())
            .await
            .unwrap();
        assert_eq!(reverted.outcome, SubmissionOutcome::Reverted { block_id });
    }
    assert_eq!(sequencer.calls("sendTransaction"), 1);
    sidecar.stop().await;
}

// A reverted refund consumed its nonce; the refund itself is still allowed
// (it reverted before the refund time). Prepared again under the same
// request id, it is planned again at the live nonce: new bytes.
#[tokio::test]
async fn a_reverted_refund_is_planned_again_at_the_live_nonce() {
    let sequencer = bridge::sequencer().await;
    let state = private_directory();
    let (sidecar, submission) = sidecar_with_prepared_refund(&sequencer, state.path()).await;
    sequencer.chain().include_on_send = Some(false);
    let sent = sidecar
        .client()
        .submit_transaction(submission.clone())
        .await
        .unwrap();
    assert_eq!(sent.outcome, SubmissionOutcome::Accepted);
    let request = refund_request(&sidecar, "bridge-native-refund-prepare-0001");
    let replanned = sidecar
        .client()
        .prepare_native_refund(request.clone())
        .await
        .unwrap()
        .refund;
    assert_ne!(replanned, submission.transaction);
    let transaction =
        lez_sidecar::decode_official_public_transaction(replanned.exact_bytes.as_slice()).unwrap();
    assert_eq!(nonce_of(&transaction, account_of(DEPOSITOR)), 1);
    // Asked again, the re-plan is the answer: nothing is planned anew.
    assert_eq!(
        sidecar
            .client()
            .prepare_native_refund(request)
            .await
            .unwrap()
            .refund,
        replanned
    );
    // The re-plan goes out.
    sequencer.chain().include_on_send = None;
    let accepted = sidecar
        .client()
        .submit_transaction(submission_for(&sidecar, replanned))
        .await
        .unwrap();
    assert_eq!(accepted.outcome, SubmissionOutcome::Accepted);
    sidecar.stop().await;
}

// "Live nonce above the planned nonce" alone is no supersession: the
// refund consumes its own nonce when it lands. Only a refund not found
// whose nonce the account passed is planned again; an applied one never is.
#[tokio::test]
async fn a_refund_is_planned_again_only_when_another_transaction_took_its_nonce() {
    let sequencer = bridge::sequencer().await;
    let state = private_directory();
    let (sidecar, submission) = sidecar_with_prepared_refund(&sequencer, state.path()).await;
    let request = refund_request(&sidecar, "bridge-native-refund-prepare-0001");

    // Another transaction of the depositor took nonce 0.
    bridge::set_signer(&sequencer, DEPOSITOR, 1, 10_000_000);
    let replanned = sidecar
        .client()
        .prepare_native_refund(request.clone())
        .await
        .unwrap()
        .refund;
    assert_ne!(replanned, submission.transaction);
    let transaction =
        lez_sidecar::decode_official_public_transaction(replanned.exact_bytes.as_slice()).unwrap();
    assert_eq!(nonce_of(&transaction, account_of(DEPOSITOR)), 1);

    // The re-plan lands and applies: the account's nonce passes it, and it
    // stays the answer.
    sequencer.chain().include_on_send = Some(true);
    let landed = sidecar
        .client()
        .submit_transaction(submission_for(&sidecar, replanned.clone()))
        .await
        .unwrap();
    assert_eq!(landed.outcome, SubmissionOutcome::Accepted);
    assert_eq!(
        sidecar
            .client()
            .prepare_native_refund(request)
            .await
            .unwrap()
            .refund,
        replanned
    );
    sidecar.stop().await;
}

fn submission_for(sidecar: &Sidecar, refund: PreparedTransaction) -> SubmitTransactionRequest {
    submission(sidecar, refund)
}
