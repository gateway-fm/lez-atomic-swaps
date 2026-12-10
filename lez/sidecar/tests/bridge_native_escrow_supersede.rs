//! D1: a native escrow transaction that is not included while its signer
//! nonce the account has passed is named `Superseded`, never broadcast; an
//! included one is `AlreadyKnown` (applied) or `Reverted`. The pair is
//! re-planned through `supersede_native_escrow_prepare` into a durable
//! lineage that survives a restart and answers a replay with the same bytes.
#![cfg(any(target_os = "linux", target_os = "macos"))]

mod support;

use std::{fs, path::Path, sync::Arc};

use lee::AccountId;
use lee_core::signing_key::signature_program_id;
use lez_bridge_client::BridgeClientError;
use lez_bridge_protocol::{
    ErrorCode, Hex32, MAX_NATIVE_ESCROW_REPLANS, MessageContext, NativeEscrowStep,
    NativeEscrowTerms, NativeEscrowTermsInput, Participant, PrepareNativeEscrowRequest,
    PrepareNativeEscrowResult, PreparedTransaction, SubmissionOutcome, SubmitTransactionRequest,
    SupersedeNativeEscrowPrepareRequest, SupersedeNativeEscrowPrepareResult, TransactionId,
};
use lez_sidecar::{
    decode_official_public_transaction, sequencer_client::LeeTransaction,
    transactions::EscrowAddress,
};
use support::{
    PROGRAM, account_of,
    bridge::{self, Sidecar},
    context,
    fake_indexer::FakeIndexer,
    fake_sequencer::FakeSequencer,
    h, hex32, private_directory,
};

const SIGNER: u8 = 31;
const CLAIMANT: u8 = 32;
const FIRST_NONCE: u128 = 41;
const BALANCE: u128 = 1_000_000_000_000_000;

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

/// A fixture sequencer on which the account of `signer` is at
/// [`FIRST_NONCE`] and can pay for the escrow.
async fn sequencer(signer: u8) -> FakeSequencer {
    let sequencer = bridge::sequencer().await;
    bridge::set_signer(&sequencer, signer, FIRST_NONCE, BALANCE);
    sequencer
}

/// Moves the live nonce of `signer` to `nonce`, as its other transactions do.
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

/// How many times a planner read the signer's signing state (its nonce).
fn nonce_reads(sequencer: &FakeSequencer) -> usize {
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

fn escrow_account() -> AccountId {
    EscrowAddress::new(PROGRAM, [4; 32]).account()
}

/// The escrow account of swap `h(4)` already carries an escrow state: another
/// swap with the same id initialized it.
fn occupy_escrow(sequencer: &FakeSequencer) {
    sequencer.set_account(
        escrow_account(),
        lee::Account::funded(1).with_actor_state(PROGRAM, vec![1, 2, 3].into()),
    );
}

fn prepare_request(sidecar: &Sidecar, signer: u8) -> PrepareNativeEscrowRequest {
    let terms = NativeEscrowTerms::new(NativeEscrowTermsInput {
        swap_id: h(4),
        terms_hash: h(5),
        secret_digest: h(6),
        depositor: Participant::Taker,
        depositor_account_id: hex32(account_of(signer)),
        claimant: Participant::Maker,
        claimant_account_id: hex32(account_of(CLAIMANT)),
        amount: 75_000,
        refund_at_ms: 1_850_000_000_123,
        authenticated_transfer_program_id: Hex32::from_bytes([0; 32]),
    })
    .expect("terms");
    PrepareNativeEscrowRequest::new(
        context(bridge::RUN, "prepare-native-escrow", Participant::Taker),
        sidecar.descriptor.clone(),
        terms,
    )
}

fn supersede_request(
    sidecar: &Sidecar,
    request_id: &str,
    superseded: (TransactionId, TransactionId),
    step: NativeEscrowStep,
) -> SupersedeNativeEscrowPrepareRequest {
    SupersedeNativeEscrowPrepareRequest::new(
        context(bridge::RUN, request_id, Participant::Taker),
        sidecar.descriptor.clone(),
        superseded.0,
        superseded.1,
        step,
    )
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
    let transaction = decode_official_public_transaction(prepared.exact_bytes.as_slice())
        .expect("official prepared transaction");
    support::nonce_of(&transaction, signer)
}

const fn ids(
    initialization: &PreparedTransaction,
    funding: &PreparedTransaction,
) -> (TransactionId, TransactionId) {
    (initialization.transaction_id, funding.transaction_id)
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
        .filter(|name| name.starts_with("native-escrow-supersession."))
        .collect::<Vec<_>>();
    names.sort();
    names
}

async fn prepare(sidecar: &Sidecar, signer: u8) -> PrepareNativeEscrowResult {
    sidecar
        .client()
        .prepare_native_escrow(prepare_request(sidecar, signer))
        .await
        .expect("prepare native escrow pair")
}

#[tokio::test]
async fn a_passed_nonce_is_named_superseded_and_never_sent() {
    let signer = account_of(SIGNER);
    let sequencer = sequencer(SIGNER).await;
    let state = private_directory();
    let sidecar = start(&sequencer, SIGNER, state.path()).await;

    let pair = prepare(&sidecar, SIGNER).await;
    assert_eq!(nonce_of(&pair.initialization, signer), FIRST_NONCE);
    assert_eq!(nonce_of(&pair.funding, signer), FIRST_NONCE + 1);

    // Another transaction of this signer took nonces 41 and 42 first.
    set_live_nonce(&sequencer, SIGNER, FIRST_NONCE + 2);
    let submitted = sidecar
        .client()
        .submit_transaction(submit_request(&sidecar, &pair.initialization))
        .await
        .expect("submission answered");
    assert_eq!(submitted.transaction_id, pair.initialization.transaction_id);
    assert_eq!(
        submitted.outcome,
        SubmissionOutcome::Superseded {
            planned_nonce: FIRST_NONCE,
            live_nonce: FIRST_NONCE + 2,
        }
    );
    assert_eq!(sends(&sequencer), 0, "superseded bytes are never broadcast");

    // The same submission asked for again is decided again the same way.
    let replayed = sidecar
        .client()
        .submit_transaction(submit_request(&sidecar, &pair.initialization))
        .await
        .expect("replayed submission");
    assert_eq!(replayed, submitted);
    assert_eq!(sends(&sequencer), 0);

    // A live nonce that merely equals the plan is not a supersession.
    let other_sequencer = self::sequencer(33).await;
    let other_state = private_directory();
    let other = start(&other_sequencer, 33, other_state.path()).await;
    let other_pair = prepare(&other, 33).await;
    let accepted = other
        .client()
        .submit_transaction(submit_request(&other, &other_pair.initialization))
        .await
        .expect("accepted submission");
    assert_eq!(accepted.outcome, SubmissionOutcome::Accepted);
    assert_eq!(sends(&other_sequencer), 1);

    sidecar.stop().await;
    other.stop().await;
}

// "Live nonce above the planned nonce" is no supersession by itself: the
// planned initialization consumes its own nonce when it lands. An applied
// initialization whose nonce the account passed is already known.
#[tokio::test]
async fn an_applied_initialization_with_an_advanced_nonce_is_already_known() {
    let sequencer = sequencer(SIGNER).await;
    let state = private_directory();
    let sidecar = start(&sequencer, SIGNER, state.path()).await;
    let pair = prepare(&sidecar, SIGNER).await;
    include(&sequencer, &pair.initialization, true);
    set_live_nonce(&sequencer, SIGNER, FIRST_NONCE + 9);
    let known = sidecar
        .client()
        .submit_transaction(submit_request(&sidecar, &pair.initialization))
        .await
        .expect("answered");
    assert_eq!(known.outcome, SubmissionOutcome::AlreadyKnown);
    assert_eq!(sends(&sequencer), 0);
    sidecar.stop().await;
}

// A funding included and reverted is answered `Reverted` with its block and
// never sent again; its nonce is gone, and the step is planned again through
// a `Fund` supersession at the live nonce, keeping the applied
// initialization.
#[tokio::test]
async fn a_reverted_funding_is_answered_reverted_and_replanned() {
    let signer = account_of(SIGNER);
    let sequencer = sequencer(SIGNER).await;
    let state = private_directory();
    let sidecar = start(&sequencer, SIGNER, state.path()).await;
    let pair = prepare(&sidecar, SIGNER).await;
    include(&sequencer, &pair.initialization, true);
    let block_id = include(&sequencer, &pair.funding, false);
    for _ in 0..2 {
        let reverted = sidecar
            .client()
            .submit_transaction(submit_request(&sidecar, &pair.funding))
            .await
            .expect("answered");
        assert_eq!(reverted.outcome, SubmissionOutcome::Reverted { block_id });
    }
    assert_eq!(sends(&sequencer), 0);

    let replanned = sidecar
        .client()
        .supersede_native_escrow_prepare(supersede_request(
            &sidecar,
            "supersede-reverted-fund",
            ids(&pair.initialization, &pair.funding),
            NativeEscrowStep::Fund,
        ))
        .await
        .expect("reverted funding re-planned");
    assert_eq!(replanned.initialization, pair.initialization);
    assert_ne!(replanned.funding, pair.funding);
    assert_eq!(replanned.superseded_nonce, FIRST_NONCE + 1);
    assert_eq!(nonce_of(&replanned.funding, signer), FIRST_NONCE + 2);
    let sent = sidecar
        .client()
        .submit_transaction(submit_request(&sidecar, &replanned.funding))
        .await
        .expect("re-planned funding submitted");
    assert_eq!(sent.outcome, SubmissionOutcome::Accepted);
    assert_eq!(sends(&sequencer), 1);
    sidecar.stop().await;
}

#[tokio::test]
#[allow(clippy::too_many_lines, reason = "one lineage is followed end to end")]
async fn fund_supersession_keeps_the_initialization_and_replays_identically() {
    let signer = account_of(SIGNER);
    let sequencer = sequencer(SIGNER).await;
    let state = private_directory();
    let sidecar = start(&sequencer, SIGNER, state.path()).await;

    let pair = prepare(&sidecar, SIGNER).await;
    let initialization = sidecar
        .client()
        .submit_transaction(submit_request(&sidecar, &pair.initialization))
        .await
        .expect("initialization submitted");
    assert_eq!(initialization.outcome, SubmissionOutcome::Accepted);
    include(&sequencer, &pair.initialization, true);
    // Nonce 42 (the planned funding) and 43 went to other swaps of this signer.
    set_live_nonce(&sequencer, SIGNER, FIRST_NONCE + 3);

    let funding = sidecar
        .client()
        .submit_transaction(submit_request(&sidecar, &pair.funding))
        .await
        .expect("funding answered");
    assert_eq!(
        funding.outcome,
        SubmissionOutcome::Superseded {
            planned_nonce: FIRST_NONCE + 1,
            live_nonce: FIRST_NONCE + 3,
        }
    );
    assert_eq!(sends(&sequencer), 1);

    // Naming the wrong step is refused before any nonce is read.
    let reads = nonce_reads(&sequencer);
    assert_remote_code(
        sidecar
            .client()
            .supersede_native_escrow_prepare(supersede_request(
                &sidecar,
                "supersede-wrong-step",
                ids(&pair.initialization, &pair.funding),
                NativeEscrowStep::Initialize,
            ))
            .await,
        ErrorCode::InvalidRequest,
    );
    assert_eq!(nonce_reads(&sequencer), reads);
    // Naming a pair that is not the lineage's current one is refused too.
    assert_remote_code(
        sidecar
            .client()
            .supersede_native_escrow_prepare(supersede_request(
                &sidecar,
                "supersede-unknown-pair",
                (
                    pair.funding.transaction_id,
                    pair.initialization.transaction_id,
                ),
                NativeEscrowStep::Fund,
            ))
            .await,
        ErrorCode::InvalidTransaction,
    );

    let request = supersede_request(
        &sidecar,
        "supersede-fund-1",
        ids(&pair.initialization, &pair.funding),
        NativeEscrowStep::Fund,
    );
    let replanned: SupersedeNativeEscrowPrepareResult = sidecar
        .client()
        .supersede_native_escrow_prepare(request.clone())
        .await
        .expect("fund re-planned");
    assert_eq!(replanned.context, request.context);
    assert_eq!(
        replanned.superseded_initialization_transaction_id,
        pair.initialization.transaction_id
    );
    assert_eq!(
        replanned.superseded_funding_transaction_id,
        pair.funding.transaction_id
    );
    assert_eq!(
        replanned.initialization, pair.initialization,
        "kept byte-identical"
    );
    assert_ne!(replanned.funding, pair.funding);
    assert_eq!(replanned.superseded_nonce, FIRST_NONCE + 1);
    assert_eq!(replanned.replanned_nonce, FIRST_NONCE + 3);
    assert_eq!(nonce_of(&replanned.funding, signer), FIRST_NONCE + 3);
    assert_eq!(replanned.replan_index, 1);
    assert_eq!(
        supersession_files(state.path()),
        vec!["native-escrow-supersession.1.v1.json".to_owned()]
    );
    let reads = nonce_reads(&sequencer);

    // The same request replays from the journal; a fresh request naming the
    // same superseded pair gets the same pair with its own context echoed.
    // Neither reads the nonce again or writes a second slot.
    let journal_replay = sidecar
        .client()
        .supersede_native_escrow_prepare(request.clone())
        .await
        .expect("journal replay");
    assert_eq!(journal_replay, replanned);
    let fresh_request = supersede_request(
        &sidecar,
        "supersede-fund-1-again",
        ids(&pair.initialization, &pair.funding),
        NativeEscrowStep::Fund,
    );
    let lineage_replay = sidecar
        .client()
        .supersede_native_escrow_prepare(fresh_request.clone())
        .await
        .expect("lineage replay");
    assert_eq!(lineage_replay.context, fresh_request.context);
    assert_eq!(lineage_replay.initialization, replanned.initialization);
    assert_eq!(lineage_replay.funding, replanned.funding);
    assert_eq!(lineage_replay.replan_index, 1);
    assert_eq!(nonce_reads(&sequencer), reads);
    assert_eq!(
        supersession_files(state.path()),
        vec!["native-escrow-supersession.1.v1.json".to_owned()]
    );

    // The original funding stays superseded; the re-planned funding is the
    // lineage's current one and is sent once.
    let old_funding = sidecar
        .client()
        .submit_transaction(submit_request(&sidecar, &pair.funding))
        .await
        .expect("old funding answered");
    assert!(matches!(
        old_funding.outcome,
        SubmissionOutcome::Superseded { .. }
    ));
    let sent = sidecar
        .client()
        .submit_transaction(submit_request(&sidecar, &replanned.funding))
        .await
        .expect("re-planned funding submitted");
    assert_eq!(sent.outcome, SubmissionOutcome::Accepted);
    assert_eq!(sends(&sequencer), 2);

    // The applied initialization cannot be re-planned "from the initialize step".
    set_live_nonce(&sequencer, SIGNER, FIRST_NONCE + 5);
    assert_remote_code(
        sidecar
            .client()
            .supersede_native_escrow_prepare(supersede_request(
                &sidecar,
                "supersede-included-initialization",
                ids(&replanned.initialization, &replanned.funding),
                NativeEscrowStep::Initialize,
            ))
            .await,
        ErrorCode::InvalidRequest,
    );

    // Restart: the server replays the journal through a fresh planner. The
    // prepare answers the original pair, the supersede the lineage's current
    // pair, and no nonce is read for either.
    sidecar.stop().await;
    let reads = nonce_reads(&sequencer);
    let restarted = start(&sequencer, SIGNER, state.path()).await;
    let original_again = prepare(&restarted, SIGNER).await;
    assert_eq!(original_again, pair);
    let current_again = restarted
        .client()
        .supersede_native_escrow_prepare(request.clone())
        .await
        .expect("supersede replay after restart");
    assert_eq!(current_again, replanned);
    let another_context = restarted
        .client()
        .supersede_native_escrow_prepare(supersede_request(
            &restarted,
            "supersede-fund-1-after-restart",
            ids(&pair.initialization, &pair.funding),
            NativeEscrowStep::Fund,
        ))
        .await
        .expect("lineage replay after restart");
    assert_eq!(another_context.funding, replanned.funding);
    assert_eq!(nonce_reads(&sequencer), reads);
    // The recovered lineage still owns the re-planned funding. Asked again
    // for the same bytes the sidecar decides on the chain again instead of
    // replaying the journaled acceptance (chain 35: a replayed "accepted"
    // never reached the node after the first copy was dropped); it is not
    // included and the signer's nonce has moved past it, so the answer is
    // Superseded and nothing is resent.
    let decided = restarted
        .client()
        .submit_transaction(submit_request(&restarted, &replanned.funding))
        .await
        .expect("re-planned funding decided again");
    assert_eq!(
        decided.outcome,
        SubmissionOutcome::Superseded {
            planned_nonce: nonce_of(&replanned.funding, signer),
            live_nonce: FIRST_NONCE + 5,
        }
    );
    assert_eq!(
        sends(&sequencer),
        2,
        "decided on the chain again: nothing resent"
    );
    restarted.stop().await;
}

#[tokio::test]
async fn initialize_supersessions_chain_and_the_sixth_is_refused_by_name() {
    let signer = account_of(SIGNER);
    let sequencer = sequencer(SIGNER).await;
    let state = private_directory();
    let sidecar = start(&sequencer, SIGNER, state.path()).await;

    let pair = prepare(&sidecar, SIGNER).await;
    let mut current = (pair.initialization.clone(), pair.funding.clone());
    let mut live = FIRST_NONCE;
    for index in 1..=MAX_NATIVE_ESCROW_REPLANS {
        // The kept-initialization step is refused while nothing is included.
        assert_remote_code(
            sidecar
                .client()
                .supersede_native_escrow_prepare(supersede_request(
                    &sidecar,
                    &format!("supersede-{index}-not-included"),
                    ids(&current.0, &current.1),
                    NativeEscrowStep::Fund,
                ))
                .await,
            ErrorCode::InvalidRequest,
        );
        live += 2;
        set_live_nonce(&sequencer, SIGNER, live);
        let replanned = sidecar
            .client()
            .supersede_native_escrow_prepare(supersede_request(
                &sidecar,
                &format!("supersede-{index}"),
                ids(&current.0, &current.1),
                NativeEscrowStep::Initialize,
            ))
            .await
            .expect("initialize re-planned");
        assert_eq!(replanned.replan_index, index);
        assert_eq!(replanned.superseded_nonce, live - 2);
        assert_eq!(replanned.replanned_nonce, live);
        assert_eq!(nonce_of(&replanned.initialization, signer), live);
        assert_eq!(nonce_of(&replanned.funding, signer), live + 1);
        assert_eq!(
            replanned.superseded_initialization_transaction_id,
            current.0.transaction_id
        );
        current = (replanned.initialization, replanned.funding);
    }
    assert_eq!(
        supersession_files(state.path()).len(),
        MAX_NATIVE_ESCROW_REPLANS as usize
    );

    set_live_nonce(&sequencer, SIGNER, live + 2);
    assert_remote_code(
        sidecar
            .client()
            .supersede_native_escrow_prepare(supersede_request(
                &sidecar,
                "supersede-sixth",
                ids(&current.0, &current.1),
                NativeEscrowStep::Initialize,
            ))
            .await,
        ErrorCode::ReplanExhausted,
    );
    assert_eq!(
        supersession_files(state.path()).len(),
        MAX_NATIVE_ESCROW_REPLANS as usize
    );

    // A nonce that has not moved past the plan is not a supersession either.
    let fresh_sequencer = self::sequencer(34).await;
    let fresh_state = private_directory();
    let fresh = start(&fresh_sequencer, 34, fresh_state.path()).await;
    let fresh_pair = prepare(&fresh, 34).await;
    assert_remote_code(
        fresh
            .client()
            .supersede_native_escrow_prepare(supersede_request(
                &fresh,
                "supersede-still-live",
                ids(&fresh_pair.initialization, &fresh_pair.funding),
                NativeEscrowStep::Initialize,
            ))
            .await,
        ErrorCode::InvalidTransaction,
    );
    assert!(supersession_files(fresh_state.path()).is_empty());

    sidecar.stop().await;
    fresh.stop().await;
}

// A reverted initialization consumed its nonce and changed nothing: the pair
// is planned again from the initialize step at the live nonce.
#[tokio::test]
async fn a_reverted_initialization_is_replanned_from_the_initialize_step() {
    let signer = account_of(SIGNER);
    let sequencer = sequencer(SIGNER).await;
    let state = private_directory();
    let sidecar = start(&sequencer, SIGNER, state.path()).await;
    let pair = prepare(&sidecar, SIGNER).await;
    let block_id = include(&sequencer, &pair.initialization, false);
    let reverted = sidecar
        .client()
        .submit_transaction(submit_request(&sidecar, &pair.initialization))
        .await
        .expect("answered");
    assert_eq!(reverted.outcome, SubmissionOutcome::Reverted { block_id });
    // Its funding cannot follow it: the kept-initialization step is refused.
    assert_remote_code(
        sidecar
            .client()
            .supersede_native_escrow_prepare(supersede_request(
                &sidecar,
                "supersede-after-revert-fund",
                ids(&pair.initialization, &pair.funding),
                NativeEscrowStep::Fund,
            ))
            .await,
        ErrorCode::InvalidRequest,
    );
    let replanned = sidecar
        .client()
        .supersede_native_escrow_prepare(supersede_request(
            &sidecar,
            "supersede-after-revert",
            ids(&pair.initialization, &pair.funding),
            NativeEscrowStep::Initialize,
        ))
        .await
        .expect("reverted initialization re-planned");
    assert_eq!(nonce_of(&replanned.initialization, signer), FIRST_NONCE + 1);
    assert_eq!(nonce_of(&replanned.funding, signer), FIRST_NONCE + 2);
    assert_eq!(sends(&sequencer), 0);
    sidecar.stop().await;
}

/// The live failure of chain 35: the actor resubmits the same exact bytes
/// under the same durable request id whenever it observes them absent. A
/// journaled acceptance must not be replayed for that: the decision is made
/// again on the chain — the bytes go out again while nothing changed, and
/// once another transaction of the signer took the nonce the answer is
/// Superseded, so the actor can re-plan.
#[tokio::test]
async fn a_resubmission_after_a_journaled_acceptance_is_decided_on_the_chain_again() {
    let sequencer = sequencer(SIGNER).await;
    let state = private_directory();
    let sidecar = start(&sequencer, SIGNER, state.path()).await;

    let pair = prepare(&sidecar, SIGNER).await;
    let request = submit_request(&sidecar, &pair.initialization);
    let accepted = sidecar
        .client()
        .submit_transaction(request.clone())
        .await
        .expect("first submission");
    assert_eq!(accepted.outcome, SubmissionOutcome::Accepted);
    assert_eq!(sends(&sequencer), 1);

    // Nothing changed on the chain: the resubmission reaches the node again
    // instead of being answered from the journal.
    let again = sidecar
        .client()
        .submit_transaction(request.clone())
        .await
        .expect("resubmission");
    assert_eq!(again.outcome, SubmissionOutcome::Accepted);
    assert_eq!(sends(&sequencer), 2, "the exact bytes went out again");

    // The signer's other transactions took the nonce (the first submission
    // was dropped): the same request is now Superseded.
    set_live_nonce(&sequencer, SIGNER, FIRST_NONCE + 2);
    let superseded = sidecar
        .client()
        .submit_transaction(request.clone())
        .await
        .expect("resubmission after the nonce passed");
    assert_eq!(
        superseded.outcome,
        SubmissionOutcome::Superseded {
            planned_nonce: FIRST_NONCE,
            live_nonce: FIRST_NONCE + 2,
        }
    );
    assert_eq!(sends(&sequencer), 2, "superseded bytes are never broadcast");

    // The journal is history, not an overwrite: the request id's entry holds
    // the first acceptance and the resend behind the Superseded decision.
    let journal: serde_json::Value = serde_json::from_slice(
        &fs::read(state.path().join("bridge-requests.v1.json")).expect("journal file"),
    )
    .expect("journal json");
    let entry = journal["entries"][request.context.request_id.as_str()].clone();
    let earlier = entry["earlier_outcomes"]
        .as_array()
        .expect("earlier decisions kept");
    assert_eq!(
        earlier.len(),
        2,
        "both earlier acceptances are kept: {entry}"
    );
    assert!(
        earlier.iter().all(
            |outcome| outcome["kind"] == "success" && outcome["value"]["outcome"] == "accepted"
        ),
        "{entry}"
    );
    assert_eq!(entry["outcome"]["kind"], "success", "{entry}");
    assert!(
        entry["outcome"]["value"]["outcome"]["superseded"].is_object(),
        "{entry}"
    );

    // Landed bytes are reported known, not resent.
    include(&sequencer, &pair.initialization, true);
    let known = sidecar
        .client()
        .submit_transaction(request)
        .await
        .expect("resubmission of included bytes");
    assert_eq!(known.outcome, SubmissionOutcome::AlreadyKnown);
    assert_eq!(sends(&sequencer), 2);
    sidecar.stop().await;
}

/// A lock whose send's answer was lost (or whose sidecar was killed while it
/// was in flight) is asked for again under the same request id: it is
/// decided on the chain again, not answered `unknown_submission_outcome`
/// from the journal for good.
#[tokio::test]
async fn an_unknown_lock_submission_is_decided_on_the_chain_again() {
    let sequencer = sequencer(SIGNER).await;
    let state = private_directory();
    let sidecar = start(&sequencer, SIGNER, state.path()).await;

    let pair = prepare(&sidecar, SIGNER).await;
    let request = submit_request(&sidecar, &pair.initialization);
    sequencer.fail_sends(Some((-32_603, "send lost")));
    assert_remote_code(
        sidecar.client().submit_transaction(request.clone()).await,
        ErrorCode::UnknownSubmissionOutcome,
    );
    assert_eq!(sends(&sequencer), 1);

    sequencer.fail_sends(None);
    let again = sidecar
        .client()
        .submit_transaction(request.clone())
        .await
        .expect("the unknown lock is decided again");
    assert_eq!(again.outcome, SubmissionOutcome::Accepted);
    assert_eq!(sends(&sequencer), 2, "the exact bytes went out again");

    // Its nonce taken meanwhile, it is named Superseded (D1) and re-planned.
    include(&sequencer, &pair.initialization, true);
    let funding = submit_request(&sidecar, &pair.funding);
    sequencer.fail_sends(Some((-32_603, "send lost")));
    assert_remote_code(
        sidecar.client().submit_transaction(funding.clone()).await,
        ErrorCode::UnknownSubmissionOutcome,
    );
    sequencer.fail_sends(None);
    set_live_nonce(&sequencer, SIGNER, FIRST_NONCE + 3);
    let superseded = sidecar
        .client()
        .submit_transaction(funding)
        .await
        .expect("the unknown funding is decided again");
    assert!(
        matches!(superseded.outcome, SubmissionOutcome::Superseded { .. }),
        "{superseded:?}"
    );
    assert_eq!(sends(&sequencer), 3);
    sidecar.stop().await;
}

/// lanehang (2026-11-11): two swaps with one swap id. The second's escrow
/// initialization names the escrow account the first already initialized;
/// sent, it could only revert and pay its fee. The sidecar reads the account
/// and names it instead of broadcasting it.
#[tokio::test]
async fn an_initialization_whose_escrow_account_exists_is_named_and_never_sent() {
    let sequencer = sequencer(7).await;
    let state = private_directory();
    let sidecar = start(&sequencer, 7, state.path()).await;
    let pair = prepare(&sidecar, 7).await;
    occupy_escrow(&sequencer);

    for _ in 0..3 {
        assert_remote_code(
            sidecar
                .client()
                .submit_transaction(submit_request(&sidecar, &pair.initialization))
                .await,
            ErrorCode::EscrowAlreadyInitialized,
        );
    }
    assert_eq!(
        sends(&sequencer),
        0,
        "a doomed initialization is never sent"
    );
    sidecar.stop().await;
}

/// An initialization that is merely slow to be included (its escrow account
/// without an escrow state, perhaps credited by a stranger) is sent again on
/// every submission: no false refusal.
#[tokio::test]
async fn a_slow_initialization_with_an_uninitialized_escrow_account_is_resubmitted() {
    let sequencer = sequencer(7).await;
    let state = private_directory();
    let sidecar = start(&sequencer, 7, state.path()).await;
    let pair = prepare(&sidecar, 7).await;
    // Anyone can credit the escrow account; a balance alone is no escrow.
    bridge::fund(&sequencer, escrow_account(), 5);

    for sent in 1..=3 {
        let accepted = sidecar
            .client()
            .submit_transaction(submit_request(&sidecar, &pair.initialization))
            .await
            .expect("submitted");
        assert_eq!(accepted.outcome, SubmissionOutcome::Accepted);
        assert_eq!(sends(&sequencer), sent);
    }
    // Included at last: the escrow account now holds it, and the exact
    // inclusion answers before any account is read.
    include(&sequencer, &pair.initialization, true);
    occupy_escrow(&sequencer);
    let known = sidecar
        .client()
        .submit_transaction(submit_request(&sidecar, &pair.initialization))
        .await
        .expect("known");
    assert_eq!(known.outcome, SubmissionOutcome::AlreadyKnown);
    assert_eq!(sends(&sequencer), 3);
    sidecar.stop().await;
}
