//! FINDINGS 24: an owned revealing claim that is not included while its
//! signer nonce another transaction of the same signer took is named
//! `Superseded` (on its first submission or on a resubmission after a
//! journaled acceptance), never broadcast; an included claim is
//! `AlreadyKnown` (applied) or `Reverted`. The claim is re-planned through
//! `supersede_revealing_claim` into a durable lineage — the same claim at the
//! live nonce — that survives a restart, answers a replay with the same
//! bytes and refuses an applied claim.
#![cfg(any(target_os = "linux", target_os = "macos"))]

mod support;

use std::{fs, path::Path, sync::Arc};

use lee::AccountId;
use lez_bridge_client::BridgeClientError;
use lez_bridge_protocol::{
    ErrorCode, Hex32, MAX_REVEALING_CLAIM_REPLANS, MessageContext, NativeEscrowTerms,
    NativeEscrowTermsInput, Participant, PrepareRevealingClaimRequest, PreparedTransaction,
    RevealingPreimage, SubmissionOutcome, SubmitTransactionRequest, SupersedeRevealingClaimRequest,
    TransactionId,
};
use lez_sidecar::{decode_official_public_transaction, sequencer_client::LeeTransaction};
use sha2::{Digest as _, Sha256};
use support::{
    account_of,
    bridge::{self, Sidecar},
    context,
    fake_indexer::FakeIndexer,
    fake_sequencer::FakeSequencer,
    h, hex32, private_directory,
};

const FIRST_NONCE: u128 = 41;
const BALANCE: u128 = 1_000_000_000;
const PREIMAGE: [u8; 32] = [0x5a; 32];

async fn start(sequencer: &FakeSequencer, signer: u8, state: &Path) -> Sidecar {
    bridge::start(
        Participant::Taker,
        signer,
        sequencer,
        Arc::new(FakeIndexer::new(3)),
        state,
    )
    .await
}

/// A fixture sequencer on which the claimant `signer` is at [`FIRST_NONCE`].
async fn sequencer(signer: u8) -> FakeSequencer {
    let sequencer = bridge::sequencer().await;
    bridge::set_signer(&sequencer, signer, FIRST_NONCE, BALANCE);
    sequencer
}

fn set_live_nonce(sequencer: &FakeSequencer, signer: u8, nonce: u128) {
    bridge::set_signer(sequencer, signer, nonce, BALANCE);
}

/// Includes exact bytes in a new block, applied or reverted; returns the block.
fn include(sequencer: &FakeSequencer, prepared: &PreparedTransaction, success: bool) -> u64 {
    let transaction = decode_official_public_transaction(prepared.exact_bytes.as_slice())
        .expect("official prepared transaction");
    sequencer
        .chain()
        .include_transaction(LeeTransaction::Public(transaction), success)
}

fn sends(sequencer: &FakeSequencer) -> usize {
    sequencer.calls("sendTransaction")
}

fn submit_request(sidecar: &Sidecar, prepared: &PreparedTransaction) -> SubmitTransactionRequest {
    SubmitTransactionRequest::new(
        MessageContext::new(
            bridge::run_id(),
            prepared.transaction_id.submission_request_id(),
            Participant::Taker,
        ),
        sidecar.descriptor.clone(),
        prepared.clone(),
    )
}

fn nonce_of(prepared: &PreparedTransaction, signer: AccountId) -> u128 {
    support::nonce_of(&decoded(prepared), signer)
}

fn decoded(prepared: &PreparedTransaction) -> lee::PublicTransaction {
    decode_official_public_transaction(prepared.exact_bytes.as_slice())
        .expect("official prepared transaction")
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

fn supersession_files(directory: &Path) -> Vec<String> {
    let mut names = fs::read_dir(directory)
        .expect("state directory listing")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .filter(|name| name.starts_with("native-claim-supersession."))
        .collect::<Vec<_>>();
    names.sort();
    names
}

fn claim_request(sidecar: &Sidecar, signer: u8, depositor: u8) -> PrepareRevealingClaimRequest {
    let digest: [u8; 32] = Sha256::digest(PREIMAGE).into();
    let terms = NativeEscrowTerms::new(NativeEscrowTermsInput {
        swap_id: h(4),
        terms_hash: h(5),
        secret_digest: Hex32::from_bytes(digest),
        depositor: Participant::Maker,
        depositor_account_id: hex32(account_of(depositor)),
        claimant: Participant::Taker,
        claimant_account_id: hex32(account_of(signer)),
        amount: 75_000,
        refund_at_ms: 1_850_000_000_123,
        authenticated_transfer_program_id: Hex32::from_bytes([0; 32]),
    })
    .expect("terms");
    PrepareRevealingClaimRequest::new(
        context(bridge::RUN, "prepare-revealing-claim", Participant::Taker),
        sidecar.descriptor.clone(),
        terms,
        TransactionId::from_bytes([9; 32]),
        RevealingPreimage::new(PREIMAGE),
    )
}

fn supersede(
    sidecar: &Sidecar,
    request_id: &str,
    superseded: TransactionId,
) -> SupersedeRevealingClaimRequest {
    SupersedeRevealingClaimRequest::new(
        context(bridge::RUN, request_id, Participant::Taker),
        sidecar.descriptor.clone(),
        superseded,
    )
}

async fn prepare_claim(sidecar: &Sidecar, signer: u8, depositor: u8) -> PreparedTransaction {
    sidecar
        .client()
        .prepare_revealing_claim(claim_request(sidecar, signer, depositor))
        .await
        .expect("prepare revealing claim")
        .claim
}

#[tokio::test]
#[allow(
    clippy::too_many_lines,
    reason = "one claim lineage is followed end to end"
)]
async fn a_taken_claim_nonce_is_superseded_replanned_and_survives_a_restart() {
    let signer = account_of(51);
    let sequencer = sequencer(51).await;
    let state = private_directory();
    let sidecar = start(&sequencer, 51, state.path()).await;

    let original = prepare_claim(&sidecar, 51, 52).await;
    assert_eq!(nonce_of(&original, signer), FIRST_NONCE);

    // Another transaction of this signer took nonce 41 first.
    set_live_nonce(&sequencer, 51, FIRST_NONCE + 1);
    let submitted = sidecar
        .client()
        .submit_transaction(submit_request(&sidecar, &original))
        .await
        .expect("submission answered");
    assert_eq!(
        submitted.outcome,
        SubmissionOutcome::Superseded {
            planned_nonce: FIRST_NONCE,
            live_nonce: FIRST_NONCE + 1,
        }
    );
    assert_eq!(
        sends(&sequencer),
        0,
        "superseded claim bytes are never broadcast"
    );

    // The same claim (terms, escrow, preimage) at the live nonce.
    let replanned = sidecar
        .client()
        .supersede_revealing_claim(supersede(
            &sidecar,
            "claim-supersede-1",
            original.transaction_id,
        ))
        .await
        .expect("claim re-planned");
    assert_eq!(replanned.superseded_nonce, FIRST_NONCE);
    assert_eq!(replanned.replanned_nonce, FIRST_NONCE + 1);
    assert_eq!(replanned.replan_index, 1);
    assert_eq!(nonce_of(&replanned.claim, signer), FIRST_NONCE + 1);
    assert_ne!(replanned.claim.transaction_id, original.transaction_id);
    assert_eq!(
        decoded(&original).message().execution.root,
        decoded(&replanned.claim).message().execution.root,
        "the re-planned claim carries the same message (same preimage, same escrow)"
    );
    assert_eq!(
        supersession_files(state.path()),
        ["native-claim-supersession.1.v1.json"]
    );

    // A replay naming the same superseded claim answers the same bytes.
    let replay = sidecar
        .client()
        .supersede_revealing_claim(supersede(
            &sidecar,
            "claim-supersede-1-again",
            original.transaction_id,
        ))
        .await
        .expect("replayed supersession");
    assert_eq!(replay.claim, replanned.claim);

    let accepted = sidecar
        .client()
        .submit_transaction(submit_request(&sidecar, &replanned.claim))
        .await
        .expect("re-planned claim submitted");
    assert_eq!(accepted.outcome, SubmissionOutcome::Accepted);
    assert_eq!(sends(&sequencer), 1);

    // After a restart the lineage is recovered with the claim preparation.
    sidecar.stop().await;
    let restarted = start(&sequencer, 51, state.path()).await;
    assert_eq!(prepare_claim(&restarted, 51, 52).await, original);
    let recovered = restarted
        .client()
        .supersede_revealing_claim(supersede(
            &restarted,
            "claim-supersede-after-restart",
            original.transaction_id,
        ))
        .await
        .expect("recovered supersession");
    assert_eq!(recovered.claim, replanned.claim);
    restarted.stop().await;
}

/// A revealing claim (the Taker's, or the Maker's follow-up claim) whose
/// send's answer was lost, or whose sidecar was killed while it was in
/// flight, is asked for again under the same request id inside its window:
/// it is decided on the chain again, not answered
/// `unknown_submission_outcome` from the journal until the window closes.
#[tokio::test]
async fn an_unknown_claim_submission_is_decided_on_the_chain_again() {
    let sequencer = sequencer(53).await;
    let state = private_directory();
    let sidecar = start(&sequencer, 53, state.path()).await;
    let original = prepare_claim(&sidecar, 53, 54).await;

    sequencer.fail_sends(Some((-32_603, "send lost")));
    assert_remote_code(
        sidecar
            .client()
            .submit_transaction(submit_request(&sidecar, &original))
            .await,
        ErrorCode::UnknownSubmissionOutcome,
    );
    assert_eq!(sends(&sequencer), 1);
    sequencer.fail_sends(None);
    let again = sidecar
        .client()
        .submit_transaction(submit_request(&sidecar, &original))
        .await
        .expect("the unknown claim is decided again");
    assert_eq!(again.outcome, SubmissionOutcome::Accepted);
    assert_eq!(sends(&sequencer), 2, "the exact bytes went out again");

    // Landed, it is already known and not sent again.
    include(&sequencer, &original, true);
    let known = sidecar
        .client()
        .submit_transaction(submit_request(&sidecar, &original))
        .await
        .expect("already known");
    assert_eq!(known.outcome, SubmissionOutcome::AlreadyKnown);
    assert_eq!(sends(&sequencer), 2);
    sidecar.stop().await;
}

#[tokio::test]
async fn a_claim_accepted_once_is_decided_again_and_an_applied_claim_is_never_replanned() {
    let sequencer = sequencer(53).await;
    let state = private_directory();
    let sidecar = start(&sequencer, 53, state.path()).await;
    let original = prepare_claim(&sidecar, 53, 54).await;

    // Accepted at nonce 41 (another transaction was accepted at 41 too).
    let accepted = sidecar
        .client()
        .submit_transaction(submit_request(&sidecar, &original))
        .await
        .expect("accepted");
    assert_eq!(accepted.outcome, SubmissionOutcome::Accepted);
    // The other transaction landed; this one cannot. The resubmission is
    // decided on the chain again, not replayed from the journal.
    set_live_nonce(&sequencer, 53, FIRST_NONCE + 1);
    let decided = sidecar
        .client()
        .submit_transaction(submit_request(&sidecar, &original))
        .await
        .expect("decided again");
    assert_eq!(
        decided.outcome,
        SubmissionOutcome::Superseded {
            planned_nonce: FIRST_NONCE,
            live_nonce: FIRST_NONCE + 1,
        }
    );
    assert_eq!(sends(&sequencer), 1);

    // Had it landed and applied, it is already known — although the live
    // nonce is above its own, it consumed that nonce itself — and it is
    // never re-planned.
    include(&sequencer, &original, true);
    let known = sidecar
        .client()
        .submit_transaction(submit_request(&sidecar, &original))
        .await
        .expect("already known");
    assert_eq!(known.outcome, SubmissionOutcome::AlreadyKnown);
    assert_remote_code(
        sidecar
            .client()
            .supersede_revealing_claim(supersede(
                &sidecar,
                "claim-supersede-included",
                original.transaction_id,
            ))
            .await,
        ErrorCode::InvalidRequest,
    );
    assert!(supersession_files(state.path()).is_empty());
    sidecar.stop().await;
}

// A claim included and reverted (its escrow not yet funded, say) consumed
// its nonce and revealed nothing that took effect: a submission of its bytes
// answers `Reverted` with its block and never sends them; while the claim is
// still allowed it is re-planned at the live nonce.
#[tokio::test]
async fn a_reverted_claim_is_answered_reverted_and_replanned() {
    let signer = account_of(57);
    let sequencer = sequencer(57).await;
    let state = private_directory();
    let sidecar = start(&sequencer, 57, state.path()).await;
    let original = prepare_claim(&sidecar, 57, 58).await;
    let block_id = include(&sequencer, &original, false);
    for _ in 0..2 {
        let reverted = sidecar
            .client()
            .submit_transaction(submit_request(&sidecar, &original))
            .await
            .expect("answered");
        assert_eq!(reverted.outcome, SubmissionOutcome::Reverted { block_id });
    }
    assert_eq!(sends(&sequencer), 0);

    let replanned = sidecar
        .client()
        .supersede_revealing_claim(supersede(
            &sidecar,
            "claim-supersede-reverted",
            original.transaction_id,
        ))
        .await
        .expect("reverted claim re-planned");
    assert_eq!(replanned.superseded_nonce, FIRST_NONCE);
    assert_eq!(nonce_of(&replanned.claim, signer), FIRST_NONCE + 1);
    let sent = sidecar
        .client()
        .submit_transaction(submit_request(&sidecar, &replanned.claim))
        .await
        .expect("re-planned claim submitted");
    assert_eq!(sent.outcome, SubmissionOutcome::Accepted);
    assert_eq!(sends(&sequencer), 1);
    sidecar.stop().await;
}

#[tokio::test]
async fn a_claim_is_replanned_past_the_old_limit_and_its_lineage_survives_a_restart() {
    // Issue #172: the sixth re-plan was refused (`ReplanExhausted`) while the
    // claim could still land. A claim is re-planned for as long as its nonce
    // keeps being taken, up to a bound no LEZ refund window reaches.
    const { assert!(MAX_REVEALING_CLAIM_REPLANS > 5) };
    let sequencer = sequencer(55).await;
    let state = private_directory();
    let sidecar = start(&sequencer, 55, state.path()).await;
    let original = prepare_claim(&sidecar, 55, 56).await;
    let mut current = original.clone();
    let mut lineage = Vec::new();
    for index in 1..=8 {
        set_live_nonce(&sequencer, 55, FIRST_NONCE + u128::from(index));
        let replanned = sidecar
            .client()
            .supersede_revealing_claim(supersede(
                &sidecar,
                &format!("claim-supersede-{index}"),
                current.transaction_id,
            ))
            .await
            .unwrap_or_else(|error| panic!("re-plan {index}: {error:?}"));
        assert_eq!(replanned.replan_index, index);
        lineage.push(current.transaction_id);
        current = replanned.claim;
    }
    assert_eq!(supersession_files(state.path()).len(), 8);

    // After a restart the whole lineage is recovered: every superseded claim
    // answers with its own re-plan.
    sidecar.stop().await;
    let restarted = start(&sequencer, 55, state.path()).await;
    assert_eq!(prepare_claim(&restarted, 55, 56).await, original);
    let last = restarted
        .client()
        .supersede_revealing_claim(supersede(
            &restarted,
            "claim-supersede-8-after-restart",
            *lineage.last().expect("eight re-plans"),
        ))
        .await
        .expect("recovered eighth supersession");
    assert_eq!(last.replan_index, 8);
    assert_eq!(last.claim, current);
    restarted.stop().await;
}
