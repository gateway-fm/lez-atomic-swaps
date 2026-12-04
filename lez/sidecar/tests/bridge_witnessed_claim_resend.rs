//! #174: the BTC actor's completed witnessed claim (the Taker's revealing
//! claim when it sells BTC, the Maker's follow-up claim when the Taker sells
//! LEZ) is decided on the chain again whenever its actor asks for the same
//! bytes under the same request id: looked up, and sent once more when it is
//! not included. A journaled answer replayed instead would strand a claim
//! that never reached the sequencer.
//!
//! On LEZ v0.4.1 the claim is aggregate-signed at the aggregate account's
//! only nonce: it is sent only once the finalized escrow allows it, and a
//! reverted claim is terminal.

#![cfg(any(target_os = "linux", target_os = "macos"))]

mod support;

use std::{fs, os::unix::fs::PermissionsExt as _, path::Path, sync::Arc};

use lee::Account;
use lez_bridge_client::BridgeClientError;
use lez_bridge_protocol::{
    AggregateBip340Signature, CompleteWitnessedClaimRequest, ErrorCode, Participant,
    PrepareWitnessedClaimRequest, SubmissionOutcome, SubmitTransactionRequest, TransactionId,
    WitnessedNativeEscrowTerms,
};
use lez_escrow::{EscrowStatus, WITNESSED_FEE_BUDGET, witnessed_account_id};
use lez_sidecar::transactions::{AGGREGATE_WINDOW_MARGIN_MS, EscrowAddress};
use support::{
    PROGRAM, aggregate_key, bip340,
    bridge::{self, Sidecar},
    context,
    fake_indexer::FakeIndexer,
    fake_sequencer::FakeSequencer,
    private_directory, witnessed_state, witnessed_terms,
};

/// The Taker deposits; the Maker (secret `[161; 32]`) claims.
const DEPOSITOR: u8 = 153;
const CLAIMANT: u8 = 161;
const AGGREGATE: u8 = 163;
/// The indexer's last finalized block.
const FINALIZED: u64 = 3;

fn terms() -> WitnessedNativeEscrowTerms {
    witnessed_terms(
        Participant::Taker,
        DEPOSITOR,
        CLAIMANT,
        aggregate_key(AGGREGATE).0,
    )
}

fn escrow_account() -> lee::AccountId {
    EscrowAddress::new(PROGRAM, *terms().swap_id().as_bytes()).account()
}

fn aggregate_account() -> lee::AccountId {
    witnessed_account_id(&aggregate_key(AGGREGATE).0)
}

/// The finalized facts that allow the claim: the escrow Funded with the
/// amount, the aggregate account at nonce 0 holding its fee budget.
fn finalized_funded_escrow() -> Arc<FakeIndexer> {
    let indexer = Arc::new(FakeIndexer::new(FINALIZED));
    let terms = terms();
    indexer.set_escrow(
        1,
        escrow_account(),
        PROGRAM,
        Some(&witnessed_state(&terms, EscrowStatus::Funded)),
        terms.amount().as_u128(),
    );
    indexer.set_account(
        1,
        aggregate_account(),
        Some(Account::funded(WITNESSED_FEE_BUDGET)),
    );
    indexer
}

async fn start(sequencer: &FakeSequencer, indexer: Arc<FakeIndexer>, state: &Path) -> Sidecar {
    bridge::start(Participant::Maker, CLAIMANT, sequencer, indexer, state).await
}

fn prepare_request(sidecar: &Sidecar) -> PrepareWitnessedClaimRequest {
    PrepareWitnessedClaimRequest::new(
        context(
            bridge::RUN,
            "bridge-witnessed-claim-prepare-0001",
            Participant::Maker,
        ),
        sidecar.descriptor.clone(),
        terms(),
        TransactionId::from_bytes([54; 32]),
    )
}

/// Prepares the claim and completes it with the aggregate key's signature
/// over the value the transcript names, as every drive of the actor does
/// before it observes or sends; returns the actor's exact submission, whose
/// request id never changes.
async fn complete_claim(sidecar: &Sidecar) -> SubmitTransactionRequest {
    complete_claim_with(sidecar, None).await.0
}

/// As [`complete_claim`], with the signature of an earlier completion when
/// one is given (the actor keeps the signature it derived; a BIP-340
/// signature is randomized), returning the signature used.
async fn complete_claim_with(
    sidecar: &Sidecar,
    earlier_signature: Option<[u8; 64]>,
) -> (SubmitTransactionRequest, [u8; 64]) {
    let (_, aggregate_secret) = aggregate_key(AGGREGATE);
    let prepared = sidecar
        .client()
        .prepare_witnessed_claim(prepare_request(sidecar))
        .await
        .unwrap();
    let signature = earlier_signature
        .unwrap_or_else(|| bip340(&aggregate_secret, prepared.claim.message_hash.as_bytes()));
    let completed = sidecar
        .client()
        .complete_witnessed_claim(CompleteWitnessedClaimRequest::new(
            context(
                bridge::RUN,
                "bridge-witnessed-claim-complete-0001",
                Participant::Maker,
            ),
            sidecar.descriptor.clone(),
            prepared.claim,
            AggregateBip340Signature::from_bytes(signature),
        ))
        .await
        .unwrap();
    (
        SubmitTransactionRequest::new(
            context(
                bridge::RUN,
                "bridge-witnessed-claim-submit-0001",
                Participant::Maker,
            ),
            sidecar.descriptor.clone(),
            completed.claim,
        ),
        signature,
    )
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

/// Failure before the send: the lookup by hash fails, nothing is sent, and
/// the same request id is looked up and sent on the next call.
#[tokio::test]
async fn a_witnessed_claim_refused_before_its_send_is_sent_under_the_same_request_id() {
    let sequencer = bridge::sequencer().await;
    let state = private_directory();
    let sidecar = start(&sequencer, finalized_funded_escrow(), state.path()).await;
    let submission = complete_claim(&sidecar).await;

    sequencer.fail_next("getTransaction", 1);
    assert_remote_code(
        sidecar
            .client()
            .submit_transaction(submission.clone())
            .await,
        ErrorCode::Unavailable,
    );
    assert_eq!(sequencer.calls("sendTransaction"), 0);

    let accepted = sidecar
        .client()
        .submit_transaction(submission)
        .await
        .unwrap();
    assert_eq!(accepted.outcome, SubmissionOutcome::Accepted);
    assert_eq!(sequencer.calls("sendTransaction"), 1);
    sidecar.stop().await;
}

/// Ambiguous outcome after the send: the send reached the node and failed,
/// so the claim may or may not be at the sequencer. Asked for again, the same
/// bytes are looked up and sent again; an acceptance is decided again as
/// well, until the claim is included and answered as already known.
#[tokio::test]
async fn a_witnessed_claim_with_an_unknown_outcome_is_decided_on_the_chain_again() {
    let sequencer = bridge::sequencer().await;
    let state = private_directory();
    let sidecar = start(&sequencer, finalized_funded_escrow(), state.path()).await;
    let submission = complete_claim(&sidecar).await;

    sequencer.fail_sends(Some((-32_603, "node failure")));
    assert_remote_code(
        sidecar
            .client()
            .submit_transaction(submission.clone())
            .await,
        ErrorCode::UnknownSubmissionOutcome,
    );
    assert_eq!(sequencer.calls("sendTransaction"), 1);

    sequencer.fail_sends(None);
    let accepted = sidecar
        .client()
        .submit_transaction(submission.clone())
        .await
        .unwrap();
    assert_eq!(accepted.outcome, SubmissionOutcome::Accepted);
    assert_eq!(
        sequencer.calls("sendTransaction"),
        2,
        "the unknown outcome is not replayed"
    );

    // The actor asks again only while its own journal holds no acceptance
    // (the reply was lost): the sequencer dropped the claim, so it goes out
    // once more; included, it is already known and never sent again.
    sequencer.chain().include_on_send = Some(true);
    let again = sidecar
        .client()
        .submit_transaction(submission.clone())
        .await
        .unwrap();
    assert_eq!(again.outcome, SubmissionOutcome::Accepted);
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

/// A sidecar killed while the claim's submission is in flight leaves its
/// in-flight marker; after the restart the actor completes the claim again
/// (an exact replay) and its same submission is looked up and sent.
#[tokio::test]
async fn a_witnessed_claim_in_flight_at_a_kill_is_decided_again_after_the_restart() {
    let sequencer = bridge::sequencer().await;
    let state = private_directory();
    let sidecar = start(&sequencer, finalized_funded_escrow(), state.path()).await;
    let (submission, signature) = complete_claim_with(&sidecar, None).await;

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

    let restarted = start(&sequencer, finalized_funded_escrow(), killed.path()).await;
    assert_eq!(
        complete_claim_with(&restarted, Some(signature)).await.0,
        submission
    );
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

// A reverted claim burned the aggregate account's only nonce: its bytes are
// terminal. The submission answers `reverted` with its block and never sends
// them again.
#[tokio::test]
async fn a_reverted_witnessed_claim_is_answered_reverted_and_never_sent_again() {
    let sequencer = bridge::sequencer().await;
    let state = private_directory();
    let sidecar = start(&sequencer, finalized_funded_escrow(), state.path()).await;
    let submission = complete_claim(&sidecar).await;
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

// The claim is never sent speculatively: while the finalized escrow is not
// Funded with the amount (the indexer has not finalized the funding yet), it
// is refused as unavailable and nothing is sent; once the funding is
// finalized, the same request id goes out.
#[tokio::test]
async fn a_witnessed_claim_waits_for_the_finalized_funding() {
    let sequencer = bridge::sequencer().await;
    let state = private_directory();
    let indexer = Arc::new(FakeIndexer::new(FINALIZED));
    indexer.set_account(
        1,
        aggregate_account(),
        Some(Account::funded(WITNESSED_FEE_BUDGET)),
    );
    let sidecar = start(&sequencer, Arc::clone(&indexer), state.path()).await;
    let submission = complete_claim(&sidecar).await;
    let terms = terms();

    // No escrow state, an escrow still Empty, then Funded without the amount.
    for (block, status, balance) in [
        (None, EscrowStatus::Empty, 0),
        (Some(1), EscrowStatus::Empty, 0),
        (Some(2), EscrowStatus::Funded, terms.amount().as_u128() - 1),
    ] {
        if let Some(block) = block {
            indexer.set_escrow(
                block,
                escrow_account(),
                PROGRAM,
                Some(&witnessed_state(&terms, status)),
                balance,
            );
        }
        assert_remote_code(
            sidecar
                .client()
                .submit_transaction(submission.clone())
                .await,
            ErrorCode::Unavailable,
        );
    }
    assert_eq!(sequencer.calls("sendTransaction"), 0);

    indexer.set_escrow(
        3,
        escrow_account(),
        PROGRAM,
        Some(&witnessed_state(&terms, EscrowStatus::Funded)),
        terms.amount().as_u128(),
    );
    let accepted = sidecar
        .client()
        .submit_transaction(submission)
        .await
        .unwrap();
    assert_eq!(accepted.outcome, SubmissionOutcome::Accepted);
    assert_eq!(sequencer.calls("sendTransaction"), 1);
    sidecar.stop().await;
}

// A claim that could only revert is refused by name and never sent: the
// aggregate account's nonce 0 is already spent.
#[tokio::test]
async fn a_witnessed_claim_whose_aggregate_nonce_is_spent_is_never_sent() {
    let sequencer = bridge::sequencer().await;
    let state = private_directory();
    let indexer = finalized_funded_escrow();
    let sidecar = start(&sequencer, Arc::clone(&indexer), state.path()).await;
    let submission = complete_claim(&sidecar).await;
    let mut spent = Account::funded(WITNESSED_FEE_BUDGET);
    spent.nonce.0 = 1;
    indexer.set_account(2, aggregate_account(), Some(spent));
    assert_remote_code(
        sidecar.client().submit_transaction(submission).await,
        ErrorCode::InvalidTransaction,
    );
    assert_eq!(sequencer.calls("sendTransaction"), 0);
    sidecar.stop().await;
}

// A claim sent within the margin before the refund time could be included
// after it and revert: refused by name and never sent.
#[tokio::test]
async fn a_witnessed_claim_within_the_window_margin_is_never_sent() {
    let sequencer = bridge::sequencer().await;
    let state = private_directory();
    let sidecar = start(&sequencer, finalized_funded_escrow(), state.path()).await;
    let submission = complete_claim(&sidecar).await;
    {
        let mut chain = sequencer.chain();
        let head = chain.head;
        chain.timestamps.insert(
            head,
            terms().refund_at_ms() - AGGREGATE_WINDOW_MARGIN_MS + 1,
        );
    }
    assert_remote_code(
        sidecar.client().submit_transaction(submission).await,
        ErrorCode::InvalidTransaction,
    );
    assert_eq!(sequencer.calls("sendTransaction"), 0);
    sidecar.stop().await;
}
