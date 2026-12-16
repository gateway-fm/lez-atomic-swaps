//! The XMR-native routes of the authenticated bridge server on LEZ v0.4.1:
//! the escrow pair, the claim authorization, the aggregate-signed claim and
//! refund (sent only once the finalized escrow allows them), the punishment,
//! their journals across restarts, and their receipts.

#![cfg(any(target_os = "linux", target_os = "macos"))]

mod support;

use std::{
    fs,
    net::{Ipv4Addr, SocketAddr},
    os::unix::fs::PermissionsExt as _,
    path::Path,
    sync::Arc,
    time::Duration,
};

use lee::{Account, public_transaction::Message};
use lee_core::signing_key::signature_program_id;
use lez_bridge_client::{
    BridgeClientConfig, BridgeClientError, SidecarCapability, XmrReleaseClient,
};
use lez_bridge_protocol::{
    AggregateBip340Signature, ClassifyFinalizedNativeXmrEffectV3Request,
    CompleteNativeXmrClaimV3Request, CompleteNativeXmrRefundV3Request, DiscoveryWindow, ErrorCode,
    FinalizedNativeXmrScanOutcomeV3, FinalizedNativeXmrTransactionTargetV3,
    FinalizedNativeXmrUnavailableReasonV3, MessageContext, Participant,
    PrepareNativeXmrClaimAuthorizationV3Request, PrepareNativeXmrClaimV3Request,
    PrepareNativeXmrEscrowV3Request, PrepareNativeXmrPunishV3Request,
    PrepareNativeXmrPunishV3Result, PrepareNativeXmrRefundV3Request, PreparedTransaction,
    RequestId, SubmissionOutcome, SubmitNativeXmrClaimAuthorizationV3Request,
    SubmitTransactionRequest, TransactionId, XmrClaimPartialV3, XmrNativeEffectV3,
    XmrNativeEscrowTermsV3,
};
use lez_escrow::{
    ClaimAuthority, ESCROW_STATE_VERSION, EscrowState, EscrowStatus, Message as EscrowMessage,
    WITNESSED_FEE_BUDGET, witnessed_account_id,
};
use lez_sidecar::{
    BridgeServerCapability, BridgeServerConfig, BridgeServerError, M4StageAFinalizedNonces,
    M4StageAFutureMessageInput, NativeEscrowPlanner, NativePrepareError,
    decode_official_public_transaction, plan_m4_stage_a_future_messages, prepared_from_transaction,
    sequencer_client::{LeeTransaction, TransactionHash},
    start_bridge_server,
    transactions::{EscrowAddress, aggregate_signed_digest, aggregate_witness, message_hash},
};
use support::{
    ChainNonces, PROGRAM, XMR_CLAIM_PARTIAL, XMR_SWAP, account_of, aggregate_key, bip340,
    bridge::{self, Sidecar},
    context,
    fake_indexer::FakeIndexer,
    fake_sequencer::FakeSequencer,
    h, private_directory, runtime, secret, signed, xmr_terms,
};
use tempfile::TempDir;

const TAKER: u8 = 31;
const MAKER: u8 = 32;
const CLAIM: u8 = 33;
const REFUND: u8 = 34;
/// The Maker owner's nonce: the punishment the terms commit is planned at it.
const MAKER_NONCE: u128 = 41;
const REFUND_AT: u64 = 1_000_000;
const PUNISH_AT: u64 = 2_000_000;
/// A sequencer clock that leaves the claim's margin before R.
const CLAIM_CLOCK: u64 = 500_000;
/// A sequencer clock inside the refund's window [R, P), before its margin.
const REFUND_CLOCK: u64 = 1_500_000;

fn terms_with_amount(amount: u128) -> XmrNativeEscrowTermsV3 {
    let mut input = xmr_terms(
        TAKER,
        MAKER,
        aggregate_key(CLAIM).0,
        aggregate_key(REFUND).0,
        MAKER_NONCE,
    )
    .to_input();
    input.amount = amount;
    input.refund_at_ms = REFUND_AT;
    input.punish_at_ms = PUNISH_AT;
    XmrNativeEscrowTermsV3::new(input).expect("valid XMR terms")
}

fn terms() -> XmrNativeEscrowTermsV3 {
    terms_with_amount(5_000)
}

fn address() -> EscrowAddress {
    EscrowAddress::new(PROGRAM, XMR_SWAP)
}

fn ctx(role: Participant, request_id: &str) -> MessageContext {
    context(bridge::RUN, request_id, role)
}

fn submission_context(role: Participant, transaction_id: TransactionId) -> MessageContext {
    MessageContext::new(
        bridge::run_id(),
        transaction_id.submission_request_id(),
        role,
    )
}

/// The escrow state the terms leave in `status`.
fn xmr_state(terms: &XmrNativeEscrowTermsV3, status: EscrowStatus) -> EscrowState {
    let input = terms.to_input();
    let account = |value: lez_bridge_protocol::Hex32| lee::AccountId::new(*value.as_bytes());
    EscrowState {
        version: ESCROW_STATE_VERSION,
        swap_id: *input.swap_id.as_bytes(),
        terms_hash: *input.activation_commitment.as_bytes(),
        claim_authority: ClaimAuthority::XmrDualAdaptor {
            claim_aggregate_x_only_public_key: *input.claim_aggregate_x_only_public_key.as_bytes(),
            claim_aggregate_account_id: account(input.claim_authority_account_id),
            refund_aggregate_x_only_public_key: *input
                .refund_aggregate_x_only_public_key
                .as_bytes(),
            refund_aggregate_account_id: account(input.refund_authority_account_id),
            maker_dleq_transcript_commitment: *input.maker_dleq_transcript_commitment.as_bytes(),
            taker_dleq_transcript_commitment: *input.taker_dleq_transcript_commitment.as_bytes(),
            claim_partial_context_binding: *input.claim_partial_context_binding.as_bytes(),
            claim_partial_commitment: *input.claim_partial_commitment.as_bytes(),
            punish_at: input.punish_at_ms,
            claim_fee_budget: WITNESSED_FEE_BUDGET,
            refund_fee_budget: WITNESSED_FEE_BUDGET,
        },
        depositor: account(input.depositor_account_id),
        claimant: account(input.claimant_account_id),
        amount: input.amount,
        refund_at: input.refund_at_ms,
        status,
    }
}

/// The indexer's finalized escrow in `status` with its custody, and both
/// aggregate accounts holding their fee budgets at nonce 0.
fn finalize_escrow(indexer: &FakeIndexer, status: EscrowStatus) {
    let terms = terms();
    indexer.set_escrow(
        1,
        address().account(),
        PROGRAM,
        Some(&xmr_state(&terms, status)),
        terms.to_input().amount,
    );
    for byte in [CLAIM, REFUND] {
        indexer.set_account(
            1,
            witnessed_account_id(&aggregate_key(byte).0),
            Some(Account::funded(WITNESSED_FEE_BUDGET)),
        );
    }
}

/// Every block of the sequencer carries the timestamp `ms`.
fn set_clock(sequencer: &FakeSequencer, ms: u64) {
    let mut chain = sequencer.chain();
    for block in 1..=64 {
        chain.timestamps.insert(block, ms);
    }
}

fn include_exact(sequencer: &FakeSequencer, prepared: &PreparedTransaction, success: bool) {
    let transaction = decode_official_public_transaction(prepared.exact_bytes.as_slice())
        .expect("official prepared transaction");
    sequencer
        .chain()
        .include_transaction(LeeTransaction::Public(transaction), success);
}

/// Another transaction the sequencer returns under `hash`: a definite
/// refusal of the transaction of that hash.
fn include_foreign(sequencer: &FakeSequencer, hash: TransactionId, other: &PreparedTransaction) {
    let transaction = decode_official_public_transaction(other.exact_bytes.as_slice())
        .expect("official prepared transaction");
    sequencer.chain().included.insert(
        TransactionHash(*hash.as_bytes()),
        (
            LeeTransaction::Public(transaction),
            1,
            support::fake_sequencer::receipt(true),
        ),
    );
}

/// The planner's reads of a signer's nonce or signing key.
fn nonce_reads(sequencer: &FakeSequencer) -> usize {
    let program = signature_program_id().to_string();
    sequencer.calls("getAccountsNonces")
        + sequencer
            .requests()
            .iter()
            .filter(|(method, params)| {
                method == "getAccountView"
                    && params[0]["program_account_id"].as_str() == Some(program.as_str())
            })
            .count()
}

fn lookups(sequencer: &FakeSequencer) -> usize {
    sequencer.calls("getTransaction")
}

fn sends(sequencer: &FakeSequencer) -> usize {
    sequencer.calls("sendTransaction")
}

/// A sequencer whose Maker owner is at [`MAKER_NONCE`].
async fn sequencer() -> FakeSequencer {
    let sequencer = bridge::sequencer().await;
    bridge::set_signer(&sequencer, MAKER, MAKER_NONCE, 10_000_000);
    sequencer
}

fn byte_of(role: Participant) -> u8 {
    match role {
        Participant::Maker => MAKER,
        Participant::Taker => TAKER,
    }
}

async fn start(
    role: Participant,
    sequencer: &FakeSequencer,
    indexer: &Arc<FakeIndexer>,
) -> (Sidecar, TempDir) {
    let state = private_directory();
    let sidecar = start_at(role, sequencer, indexer, state.path()).await;
    (sidecar, state)
}

async fn start_at(
    role: Participant,
    sequencer: &FakeSequencer,
    indexer: &Arc<FakeIndexer>,
    state: &Path,
) -> Sidecar {
    bridge::start(role, byte_of(role), sequencer, Arc::clone(indexer), state).await
}

/// Starts a sidecar on existing state, or the server's start failure.
async fn try_start_at(
    role: Participant,
    sequencer: &FakeSequencer,
    indexer: &Arc<FakeIndexer>,
    state: &Path,
) -> Result<lez_sidecar::BridgeServerHandle, BridgeServerError> {
    let parts = bridge::parts(
        role,
        byte_of(role),
        sequencer,
        Arc::<FakeIndexer>::clone(indexer),
        state,
    );
    start_bridge_server(
        BridgeServerConfig::new(
            bridge::run_id(),
            BridgeServerCapability::new(bridge::CAPABILITY).expect("capability"),
            state.join("bridge-requests.v1.json"),
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
        ),
        Arc::new(parts.runtime),
    )
    .await
}

fn release_client(sidecar: &Sidecar) -> XmrReleaseClient {
    XmrReleaseClient::connect(BridgeClientConfig::new(
        sidecar.server.endpoint(),
        SidecarCapability::new(bridge::CAPABILITY).expect("release capability"),
        bridge::run_id(),
        sidecar.descriptor.clone(),
        Duration::from_secs(5),
    ))
    .expect("XMR release client")
}

async fn prepare_owned_claim_authorization(
    taker: &Sidecar,
    request_id: &str,
) -> PreparedTransaction {
    let escrow_request_id = format!("{request_id}-escrow");
    let _ = taker
        .client()
        .prepare_native_xmr_escrow_v3(PrepareNativeXmrEscrowV3Request::new(
            ctx(Participant::Taker, &escrow_request_id),
            taker.descriptor.clone(),
            terms(),
        ))
        .await
        .expect("prepare durable XMR escrow prerequisite");
    taker
        .client()
        .prepare_native_xmr_claim_authorization_v3(
            PrepareNativeXmrClaimAuthorizationV3Request::new(
                ctx(Participant::Taker, request_id),
                taker.descriptor.clone(),
                terms(),
                XmrClaimPartialV3::new(XMR_CLAIM_PARTIAL).expect("claim partial"),
            ),
        )
        .await
        .expect("prepare exact durable claim authorization")
        .authorization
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

/// The claim's message, checked against the terms and the aggregate
/// account, and the value the claim key signs for it.
fn claim_message_and_digest(exact_message_bytes: &[u8]) -> (Message, [u8; 32]) {
    let message: Message = borsh::from_slice(exact_message_bytes).expect("canonical message");
    let claim_x = aggregate_key(CLAIM).0;
    assert_eq!(
        message,
        address().aggregate_ending(
            &EscrowMessage::ClaimNativeXmr { swap_id: XMR_SWAP },
            &claim_x,
            account_of(MAKER),
        )
    );
    let digest = aggregate_signed_digest(&message, &support::zone(), &claim_x);
    (message, digest)
}

fn refund_message_and_digest(exact_message_bytes: &[u8]) -> (Message, [u8; 32]) {
    let message: Message = borsh::from_slice(exact_message_bytes).expect("canonical message");
    let refund_x = aggregate_key(REFUND).0;
    assert_eq!(
        message,
        address().aggregate_ending(
            &EscrowMessage::RefundNativeXmr { swap_id: XMR_SWAP },
            &refund_x,
            account_of(TAKER),
        )
    );
    let digest = aggregate_signed_digest(&message, &support::zone(), &refund_x);
    (message, digest)
}

/// The Maker's prepared and completed claim, ready for submission.
async fn completed_claim(
    maker: &Sidecar,
    prepare_id: &str,
    complete_id: &str,
) -> (
    PrepareNativeXmrClaimV3Request,
    CompleteNativeXmrClaimV3Request,
    PreparedTransaction,
) {
    let prepare_request = PrepareNativeXmrClaimV3Request::new(
        ctx(Participant::Maker, prepare_id),
        maker.descriptor.clone(),
        terms(),
    );
    let prepared = maker
        .client()
        .prepare_native_xmr_claim_v3(prepare_request.clone())
        .await
        .expect("prepare the exact claim");
    let (_, digest) = claim_message_and_digest(prepared.claim.exact_message_bytes.as_slice());
    let complete_request = CompleteNativeXmrClaimV3Request::new(
        ctx(Participant::Maker, complete_id),
        maker.descriptor.clone(),
        terms(),
        prepared.claim,
        AggregateBip340Signature::from_bytes(bip340(&aggregate_key(CLAIM).1, &digest)),
    )
    .expect("exact claim completion request");
    let completed = maker
        .client()
        .complete_native_xmr_claim_v3(complete_request.clone())
        .await
        .expect("complete the exact claim");
    (prepare_request, complete_request, completed.claim)
}

/// The Taker's prepared and completed refund, ready for submission.
async fn completed_refund(
    taker: &Sidecar,
    prepare_id: &str,
    complete_id: &str,
) -> PreparedTransaction {
    let prepared = taker
        .client()
        .prepare_native_xmr_refund_v3(PrepareNativeXmrRefundV3Request::new(
            ctx(Participant::Taker, prepare_id),
            taker.descriptor.clone(),
            terms(),
        ))
        .await
        .expect("prepare exact refund");
    let (_, digest) = refund_message_and_digest(prepared.refund.exact_message_bytes.as_slice());
    taker
        .client()
        .complete_native_xmr_refund_v3(
            CompleteNativeXmrRefundV3Request::new(
                ctx(Participant::Taker, complete_id),
                taker.descriptor.clone(),
                terms(),
                prepared.refund,
                AggregateBip340Signature::from_bytes(bip340(&aggregate_key(REFUND).1, &digest)),
            )
            .expect("exact refund completion request"),
        )
        .await
        .expect("complete exact refund")
        .refund
}

#[tokio::test]
#[allow(
    clippy::too_many_lines,
    reason = "one actor-realistic route test keeps authorization, claim message, aggregate completion, and fail-closed bindings joined"
)]
async fn maker_prepares_and_completes_exact_claim_after_taker_authorization() {
    let sequencer = sequencer().await;
    let indexer = Arc::new(FakeIndexer::new(3));
    finalize_escrow(&indexer, EscrowStatus::XmrClaimAuthorized);
    set_clock(&sequencer, CLAIM_CLOCK);
    let (maker, maker_state) = start(Participant::Maker, &sequencer, &indexer).await;
    let (taker, _taker_state) = start(Participant::Taker, &sequencer, &indexer).await;
    let xmr_terms = terms();

    let authorization = prepare_owned_claim_authorization(&taker, "claim-authorization").await;
    let authorization_result = release_client(&taker)
        .submit_native_xmr_claim_authorization_v3(SubmitNativeXmrClaimAuthorizationV3Request::new(
            ctx(Participant::Taker, "claim-submit-authorization"),
            taker.descriptor.clone(),
            xmr_terms,
            authorization,
        ))
        .await
        .expect("Taker publishes the exact durable claim authorization first");
    assert_eq!(authorization_result.outcome, SubmissionOutcome::Accepted);
    assert_eq!(sends(&sequencer), 1);

    let prepare_request = PrepareNativeXmrClaimV3Request::new(
        ctx(Participant::Maker, "claim-prepare"),
        maker.descriptor.clone(),
        xmr_terms,
    );
    let prepared = maker
        .client()
        .prepare_native_xmr_claim_v3(prepare_request.clone())
        .await
        .expect("Maker reserves the exact unsigned claim message");
    assert_eq!(prepared.context, prepare_request.context);
    assert_eq!(prepared.terms, xmr_terms);
    assert_eq!(
        prepared.claim.preparation_request_id,
        prepare_request.context.request_id
    );
    let (message, digest) = claim_message_and_digest(prepared.claim.exact_message_bytes.as_slice());
    // The claim key signs the value the terms commit, in the runtime's zone.
    assert_eq!(digest, *xmr_terms.to_input().claim_message_hash.as_bytes());
    assert_eq!(*prepared.claim.message_hash.as_bytes(), digest);
    let signature = bip340(&aggregate_key(CLAIM).1, &digest);
    let aggregate_signature = AggregateBip340Signature::from_bytes(signature);

    let mut wrong_reservation = prepared.claim.clone();
    wrong_reservation.preparation_request_id =
        RequestId::new("claim-wrong-reservation").expect("request id");
    assert_remote_code(
        maker
            .client()
            .complete_native_xmr_claim_v3(
                CompleteNativeXmrClaimV3Request::new(
                    ctx(Participant::Maker, "claim-complete-wrong-reservation"),
                    maker.descriptor.clone(),
                    xmr_terms,
                    wrong_reservation,
                    aggregate_signature,
                )
                .expect("well-formed wrong reservation"),
            )
            .await,
        ErrorCode::InvalidTransaction,
    );
    assert_remote_code(
        maker
            .client()
            .complete_native_xmr_claim_v3(
                CompleteNativeXmrClaimV3Request::new(
                    ctx(Participant::Maker, "claim-complete-wrong-terms"),
                    maker.descriptor.clone(),
                    terms_with_amount(5_001),
                    prepared.claim.clone(),
                    aggregate_signature,
                )
                .expect("claim hash is unchanged by amount drift"),
            )
            .await,
        ErrorCode::InvalidTransaction,
    );
    assert_remote_code(
        maker
            .client()
            .complete_native_xmr_claim_v3(
                CompleteNativeXmrClaimV3Request::new(
                    ctx(Participant::Maker, "claim-complete-bad-signature"),
                    maker.descriptor.clone(),
                    xmr_terms,
                    prepared.claim.clone(),
                    AggregateBip340Signature::from_bytes([41; 64]),
                )
                .expect("well-formed invalid signature"),
            )
            .await,
        ErrorCode::InvalidTransaction,
    );

    let complete_request = CompleteNativeXmrClaimV3Request::new(
        ctx(Participant::Maker, "claim-complete"),
        maker.descriptor.clone(),
        xmr_terms,
        prepared.claim.clone(),
        aggregate_signature,
    )
    .expect("exact claim completion request");
    let completed = maker
        .client()
        .complete_native_xmr_claim_v3(complete_request.clone())
        .await
        .expect("aggregate signature completes one exact claim transaction");
    assert_eq!(completed.context, complete_request.context);
    assert_eq!(completed.terms, xmr_terms);
    let transaction = decode_official_public_transaction(completed.claim.exact_bytes.as_slice())
        .expect("canonical completed claim transaction");
    assert_eq!(transaction.message(), &message);
    assert_eq!(
        transaction.witness_set(),
        &aggregate_witness(&aggregate_key(CLAIM).0, &signature)
    );
    assert_eq!(
        maker
            .client()
            .prepare_native_xmr_claim_v3(prepare_request.clone())
            .await
            .expect("exact preparation replay"),
        prepared
    );
    assert_eq!(
        maker
            .client()
            .complete_native_xmr_claim_v3(complete_request.clone())
            .await
            .expect("exact completion replay"),
        completed
    );
    assert_eq!(
        sends(&sequencer),
        1,
        "claim prepare and complete never submit"
    );
    let mut wrong_runtime = maker.descriptor.clone();
    wrong_runtime.signer_account_id = h(99);
    assert!(matches!(
        maker
            .client()
            .prepare_native_xmr_claim_v3(PrepareNativeXmrClaimV3Request::new(
                ctx(Participant::Maker, "claim-prepare-wrong-runtime"),
                wrong_runtime,
                xmr_terms,
            ))
            .await,
        Err(BridgeClientError::RequestContextMismatch { .. })
    ));
    assert!(
        taker
            .client()
            .prepare_native_xmr_claim_v3(PrepareNativeXmrClaimV3Request::new(
                ctx(Participant::Taker, "claim-prepare-wrong-role"),
                taker.descriptor.clone(),
                xmr_terms,
            ))
            .await
            .is_err(),
        "the Taker sidecar must fail closed before preparing the Maker's claim"
    );

    let maker_descriptor = maker.descriptor.clone();
    maker.stop().await;
    let reads = nonce_reads(&sequencer);
    let restarted = start_at(Participant::Maker, &sequencer, &indexer, maker_state.path()).await;
    assert_eq!(
        restarted
            .client()
            .prepare_native_xmr_claim_v3(prepare_request.clone())
            .await
            .expect("restarted server replays exact preparation"),
        prepared
    );
    assert_eq!(
        restarted
            .client()
            .complete_native_xmr_claim_v3(complete_request.clone())
            .await
            .expect("restarted server replays exact completion"),
        completed
    );
    assert_eq!(
        nonce_reads(&sequencer),
        reads,
        "startup recovery must not regenerate the aggregate-authority nonce"
    );
    let submitted = restarted
        .client()
        .submit_transaction(SubmitTransactionRequest::new(
            ctx(Participant::Maker, "claim-submit"),
            maker_descriptor,
            completed.claim.clone(),
        ))
        .await
        .expect("restored Maker submits the exact completed durable claim");
    assert_eq!(submitted.transaction_id, completed.claim.transaction_id);
    assert_eq!(submitted.outcome, SubmissionOutcome::Accepted);
    assert_eq!(sends(&sequencer), 2);
    restarted.stop().await;

    let completion_path = maker_state
        .path()
        .join("xmr-native-claim-completion.v3.json");
    let completion_bytes = fs::read(&completion_path).expect("saved completion reservation");
    fs::write(&completion_path, b"{").expect("corrupt completion reservation");
    let reads = nonce_reads(&sequencer);
    assert!(matches!(
        try_start_at(Participant::Maker, &sequencer, &indexer, maker_state.path()).await,
        Err(BridgeServerError::InvalidDurableState)
    ));
    assert_eq!(nonce_reads(&sequencer), reads);
    assert_eq!(sends(&sequencer), 2);
    fs::write(&completion_path, completion_bytes).expect("restore completion reservation");

    fs::remove_file(
        maker_state
            .path()
            .join("xmr-native-claim-reservation.v3.json"),
    )
    .expect("remove preparation reservation");
    assert!(matches!(
        try_start_at(Participant::Maker, &sequencer, &indexer, maker_state.path()).await,
        Err(BridgeServerError::InvalidDurableState)
    ));
    assert_eq!(nonce_reads(&sequencer), reads);
    assert_eq!(sends(&sequencer), 2);
    taker.stop().await;
}

#[tokio::test]
#[allow(
    clippy::too_many_lines,
    reason = "one refund journey keeps exact composition, adversarial bindings, restart recovery, and no-submission proof joined"
)]
async fn taker_prepares_completes_and_submits_exact_refund() {
    let sequencer = sequencer().await;
    let indexer = Arc::new(FakeIndexer::new(3));
    finalize_escrow(&indexer, EscrowStatus::Funded);
    set_clock(&sequencer, REFUND_CLOCK);
    let (taker, taker_state) = start(Participant::Taker, &sequencer, &indexer).await;
    let (maker, _maker_state) = start(Participant::Maker, &sequencer, &indexer).await;
    let xmr_terms = terms();

    let prepare_request = PrepareNativeXmrRefundV3Request::new(
        ctx(Participant::Taker, "refund-prepare"),
        taker.descriptor.clone(),
        xmr_terms,
    );
    let prepared = taker
        .client()
        .prepare_native_xmr_refund_v3(prepare_request.clone())
        .await
        .expect("Taker reserves the exact unsigned refund message");
    assert_eq!(prepared.context, prepare_request.context);
    assert_eq!(prepared.terms, xmr_terms);
    assert_eq!(
        prepared.refund.preparation_request_id,
        prepare_request.context.request_id
    );
    let (message, digest) =
        refund_message_and_digest(prepared.refund.exact_message_bytes.as_slice());
    assert_eq!(digest, *xmr_terms.to_input().refund_message_hash.as_bytes());
    let stage_a_plan = plan_m4_stage_a_future_messages(M4StageAFutureMessageInput::new(
        support::zone(),
        PROGRAM,
        XMR_SWAP,
        account_of(MAKER),
        account_of(TAKER),
        aggregate_key(CLAIM).0,
        aggregate_key(REFUND).0,
        M4StageAFinalizedNonces::new(MAKER_NONCE, 0, 0, 0),
    ))
    .expect("checked Stage-A future-message oracle");
    assert_eq!(message, *stage_a_plan.refund_message());

    let signature = bip340(&aggregate_key(REFUND).1, &digest);
    let aggregate_signature = AggregateBip340Signature::from_bytes(signature);
    let mut wrong_reservation = prepared.refund.clone();
    wrong_reservation.preparation_request_id =
        RequestId::new("refund-wrong-reservation").expect("request id");
    assert_remote_code(
        taker
            .client()
            .complete_native_xmr_refund_v3(
                CompleteNativeXmrRefundV3Request::new(
                    ctx(Participant::Taker, "refund-complete-wrong-reservation"),
                    taker.descriptor.clone(),
                    xmr_terms,
                    wrong_reservation,
                    aggregate_signature,
                )
                .expect("well-formed wrong refund reservation"),
            )
            .await,
        ErrorCode::InvalidTransaction,
    );
    assert_remote_code(
        taker
            .client()
            .complete_native_xmr_refund_v3(
                CompleteNativeXmrRefundV3Request::new(
                    ctx(Participant::Taker, "refund-complete-wrong-terms"),
                    taker.descriptor.clone(),
                    terms_with_amount(5_001),
                    prepared.refund.clone(),
                    aggregate_signature,
                )
                .expect("refund hash is unchanged by amount drift"),
            )
            .await,
        ErrorCode::InvalidTransaction,
    );
    assert_remote_code(
        taker
            .client()
            .complete_native_xmr_refund_v3(
                CompleteNativeXmrRefundV3Request::new(
                    ctx(Participant::Taker, "refund-complete-bad-signature"),
                    taker.descriptor.clone(),
                    xmr_terms,
                    prepared.refund.clone(),
                    AggregateBip340Signature::from_bytes([42; 64]),
                )
                .expect("well-formed invalid refund signature"),
            )
            .await,
        ErrorCode::InvalidTransaction,
    );
    let mut wrong_runtime = taker.descriptor.clone();
    wrong_runtime.signer_account_id = h(99);
    assert!(matches!(
        taker
            .client()
            .prepare_native_xmr_refund_v3(PrepareNativeXmrRefundV3Request::new(
                ctx(Participant::Taker, "refund-prepare-wrong-runtime"),
                wrong_runtime,
                xmr_terms,
            ))
            .await,
        Err(BridgeClientError::RequestContextMismatch { .. })
    ));
    assert!(
        maker
            .client()
            .prepare_native_xmr_refund_v3(PrepareNativeXmrRefundV3Request::new(
                ctx(Participant::Maker, "refund-prepare-wrong-role"),
                maker.descriptor.clone(),
                xmr_terms,
            ))
            .await
            .is_err(),
        "the Maker sidecar must fail closed before preparing the Taker refund"
    );

    let complete_request = CompleteNativeXmrRefundV3Request::new(
        ctx(Participant::Taker, "refund-complete"),
        taker.descriptor.clone(),
        xmr_terms,
        prepared.refund.clone(),
        aggregate_signature,
    )
    .expect("exact refund completion request");
    let completed = taker
        .client()
        .complete_native_xmr_refund_v3(complete_request.clone())
        .await
        .expect("aggregate signature completes one exact refund transaction");
    assert_eq!(completed.context, complete_request.context);
    assert_eq!(completed.terms, xmr_terms);
    let transaction = decode_official_public_transaction(completed.refund.exact_bytes.as_slice())
        .expect("canonical completed refund transaction");
    assert_eq!(transaction.message(), &message);
    assert_eq!(
        transaction.witness_set(),
        &aggregate_witness(&aggregate_key(REFUND).0, &signature)
    );
    assert_eq!(
        taker
            .client()
            .prepare_native_xmr_refund_v3(prepare_request.clone())
            .await
            .expect("exact refund preparation replay"),
        prepared
    );
    assert_eq!(
        taker
            .client()
            .complete_native_xmr_refund_v3(complete_request.clone())
            .await
            .expect("exact refund completion replay"),
        completed
    );
    let submission_request = SubmitTransactionRequest::new(
        submission_context(Participant::Taker, completed.refund.transaction_id),
        taker.descriptor.clone(),
        completed.refund.clone(),
    );
    let submitted = taker
        .client()
        .submit_transaction(submission_request.clone())
        .await
        .expect("Taker submits the exact completed durable refund once");
    assert_eq!(submitted.transaction_id, completed.refund.transaction_id);
    assert_eq!(submitted.outcome, SubmissionOutcome::Accepted);
    assert_eq!(sends(&sequencer), 1);
    // Accepted is not included: a refund the sequencer admitted and dropped
    // is sent again, the same bytes under the same request id.
    let resent_submission = taker
        .client()
        .submit_transaction(submission_request)
        .await
        .expect("a refund not yet included is sent again");
    assert_eq!(resent_submission, submitted);
    assert_eq!(sends(&sequencer), 2);
    assert_remote_code(
        taker
            .client()
            .submit_transaction(SubmitTransactionRequest::new(
                ctx(Participant::Taker, "refund-submit-fresh-id"),
                taker.descriptor.clone(),
                completed.refund.clone(),
            ))
            .await,
        ErrorCode::InvalidTransaction,
    );
    assert_eq!(sends(&sequencer), 2);

    taker.stop().await;
    let reads = nonce_reads(&sequencer);
    let restarted = start_at(Participant::Taker, &sequencer, &indexer, taker_state.path()).await;
    assert_eq!(
        restarted
            .client()
            .prepare_native_xmr_refund_v3(prepare_request.clone())
            .await
            .expect("restarted server replays exact refund preparation"),
        prepared
    );
    assert_eq!(
        restarted
            .client()
            .complete_native_xmr_refund_v3(complete_request.clone())
            .await
            .expect("restarted server replays exact refund completion"),
        completed
    );
    assert_eq!(
        nonce_reads(&sequencer),
        reads,
        "startup recovery must not regenerate the refund-authority nonce"
    );
    assert_eq!(sends(&sequencer), 2);
    restarted.stop().await;

    let completion_path = taker_state
        .path()
        .join("xmr-native-refund-completion.v3.json");
    let completion_bytes = fs::read(&completion_path).expect("saved refund completion");
    fs::write(&completion_path, b"{").expect("corrupt refund completion");
    assert!(matches!(
        try_start_at(Participant::Taker, &sequencer, &indexer, taker_state.path()).await,
        Err(BridgeServerError::InvalidDurableState)
    ));
    assert_eq!(nonce_reads(&sequencer), reads);
    fs::write(&completion_path, completion_bytes).expect("restore refund completion");

    fs::remove_file(
        taker_state
            .path()
            .join("xmr-native-refund-reservation.v3.json"),
    )
    .expect("remove refund preparation");
    assert!(matches!(
        try_start_at(Participant::Taker, &sequencer, &indexer, taker_state.path()).await,
        Err(BridgeServerError::InvalidDurableState)
    ));
    assert_eq!(nonce_reads(&sequencer), reads);
    assert_eq!(sends(&sequencer), 2);
    maker.stop().await;
}

#[tokio::test]
async fn refund_not_included_is_sent_again_until_it_lands() {
    let sequencer = sequencer().await;
    sequencer.chain().wrong_send_replies = usize::MAX;
    let indexer = Arc::new(FakeIndexer::new(3));
    finalize_escrow(&indexer, EscrowStatus::Funded);
    set_clock(&sequencer, REFUND_CLOCK);
    let (taker, taker_state) = start(Participant::Taker, &sequencer, &indexer).await;
    let refund =
        completed_refund(&taker, "refund-unknown-prepare", "refund-unknown-complete").await;
    let submission = SubmitTransactionRequest::new(
        submission_context(Participant::Taker, refund.transaction_id),
        taker.descriptor.clone(),
        refund,
    );
    let first_lookups = lookups(&sequencer);
    assert_remote_code(
        taker.client().submit_transaction(submission.clone()).await,
        ErrorCode::UnknownSubmissionOutcome,
    );
    assert_eq!(sends(&sequencer), 1);
    assert_eq!(lookups(&sequencer), first_lookups + 1);
    // An unknown outcome is no answer: the refund can still land, so the same
    // bytes go out again.
    assert_remote_code(
        taker.client().submit_transaction(submission.clone()).await,
        ErrorCode::UnknownSubmissionOutcome,
    );
    assert_eq!(sends(&sequencer), 2);

    taker.stop().await;
    let reads = nonce_reads(&sequencer);
    let restarted = start_at(Participant::Taker, &sequencer, &indexer, taker_state.path()).await;
    assert_remote_code(
        restarted
            .client()
            .submit_transaction(submission.clone())
            .await,
        ErrorCode::UnknownSubmissionOutcome,
    );
    assert_eq!(nonce_reads(&sequencer), reads);
    assert_eq!(sends(&sequencer), 3);
    // Once included it is already known, and nothing is sent.
    include_exact(&sequencer, &submission.transaction, true);
    let landed = restarted
        .client()
        .submit_transaction(submission)
        .await
        .expect("an included refund is already known");
    assert_eq!(landed.outcome, SubmissionOutcome::AlreadyKnown);
    assert_eq!(sends(&sequencer), 3);
    restarted.stop().await;
}

/// The sidecar's state directory as a SIGKILL leaves it: every file as it is
/// on disk at that instant, the process that wrote them gone.
fn copy_state_directory(from: &Path, to: &Path) {
    for entry in fs::read_dir(from).expect("read state directory") {
        let entry = entry.expect("state directory entry");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("entry type").is_dir() {
            fs::create_dir(&target).expect("copy state subdirectory");
            fs::set_permissions(&target, fs::Permissions::from_mode(0o700))
                .expect("private state subdirectory");
            copy_state_directory(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), &target).expect("copy state file");
        }
    }
}

#[tokio::test]
async fn claim_in_flight_at_a_kill_is_decided_again_after_the_restart() {
    let sequencer = sequencer().await;
    let indexer = Arc::new(FakeIndexer::new(3));
    finalize_escrow(&indexer, EscrowStatus::XmrClaimAuthorized);
    set_clock(&sequencer, CLAIM_CLOCK);
    let (maker, maker_state) = start(Participant::Maker, &sequencer, &indexer).await;
    let (prepare_request, complete_request, claim) = completed_claim(
        &maker,
        "claim-in-flight-prepare",
        "claim-in-flight-complete",
    )
    .await;
    let submission = SubmitTransactionRequest::new(
        submission_context(Participant::Maker, claim.transaction_id),
        maker.descriptor.clone(),
        claim.clone(),
    );

    // The Maker's sequencer forwarder stops: the lookup before the claim's
    // one send is never answered, and the Maker is killed while it waits.
    let before = lookups(&sequencer);
    sequencer.lookup_hold.hold_next();
    let held = tokio::spawn({
        let client = maker.client();
        let submission = submission.clone();
        async move { client.submit_transaction(submission).await }
    });
    sequencer.lookup_hold.held().await;
    assert_eq!(lookups(&sequencer), before + 1);
    assert_eq!(sends(&sequencer), 0);
    let killed = private_directory();
    copy_state_directory(maker_state.path(), killed.path());

    let restarted = start_at(Participant::Maker, &sequencer, &indexer, killed.path()).await;
    // The claim tool runs again: the same preparation, completion and bytes.
    let prepared = restarted
        .client()
        .prepare_native_xmr_claim_v3(prepare_request)
        .await
        .expect("restarted preparation replays");
    assert_eq!(
        prepared.claim.exact_message_bytes.as_slice(),
        claim_message_bytes(&claim)
    );
    assert_eq!(
        restarted
            .client()
            .complete_native_xmr_claim_v3(complete_request)
            .await
            .expect("restarted completion replays")
            .claim,
        claim
    );
    // The claim can still land before R and nothing else replaces it: its
    // in-flight marker is no answer, so the chain decides it again.
    let submitted = restarted
        .client()
        .submit_transaction(submission.clone())
        .await
        .expect("the in-flight claim is looked up and sent again");
    assert_eq!(submitted.transaction_id, claim.transaction_id);
    assert_eq!(submitted.outcome, SubmissionOutcome::Accepted);
    assert_eq!(sends(&sequencer), 1);
    // Once included it is already known, and nothing is sent again.
    include_exact(&sequencer, &submission.transaction, true);
    let landed = restarted
        .client()
        .submit_transaction(submission)
        .await
        .expect("the landed claim is already known");
    assert_eq!(landed.outcome, SubmissionOutcome::AlreadyKnown);
    assert_eq!(sends(&sequencer), 1);

    restarted.stop().await;
    held.abort();
    sequencer.lookup_hold.release();
}

fn claim_message_bytes(claim: &PreparedTransaction) -> Vec<u8> {
    decode_official_public_transaction(claim.exact_bytes.as_slice())
        .expect("official claim")
        .message()
        .to_bytes()
}

#[tokio::test]
#[allow(
    clippy::too_many_lines,
    reason = "one route contract covers the additive methods and replay semantics"
)]
async fn xmr_v3_routes_are_authenticated_and_bound_to_the_durable_planner() {
    let sequencer = sequencer().await;
    let indexer = Arc::new(FakeIndexer::new(3));
    // The classifier's indexer does not answer.
    indexer
        .chain()
        .unavailable
        .insert("getLastFinalizedBlockId");
    let (maker, _maker_state) = start(Participant::Maker, &sequencer, &indexer).await;
    let (taker, taker_state) = start(Participant::Taker, &sequencer, &indexer).await;
    let xmr_terms = terms();

    let prepared_refund = taker
        .client()
        .prepare_native_xmr_refund_v3(PrepareNativeXmrRefundV3Request::new(
            ctx(Participant::Taker, "prepare-refund"),
            taker.descriptor.clone(),
            xmr_terms,
        ))
        .await
        .expect("refund preparation is enabled for the authenticated Taker");
    assert_eq!(prepared_refund.terms, xmr_terms);
    assert_remote_code(
        taker
            .client()
            .complete_native_xmr_refund_v3(
                CompleteNativeXmrRefundV3Request::new(
                    ctx(Participant::Taker, "complete-refund"),
                    taker.descriptor.clone(),
                    xmr_terms,
                    prepared_refund.refund,
                    AggregateBip340Signature::from_bytes([42; 64]),
                )
                .expect("refund completion request"),
            )
            .await,
        ErrorCode::InvalidTransaction,
    );
    let prepared_punish = maker
        .client()
        .prepare_native_xmr_punish_v3(PrepareNativeXmrPunishV3Request::new(
            ctx(Participant::Maker, "prepare-punish"),
            maker.descriptor.clone(),
            xmr_terms,
        ))
        .await
        .expect("punishment uses the exact durable Maker planner");
    assert_eq!(
        prepared_punish.context.request_id.as_str(),
        "prepare-punish"
    );
    assert_eq!(prepared_punish.terms, xmr_terms);
    let punish = decode_official_public_transaction(prepared_punish.punish.exact_bytes.as_slice())
        .expect("canonical official punish transaction");
    assert_eq!(
        message_hash(punish.message()),
        *xmr_terms.to_input().punish_message_hash.as_bytes()
    );
    let prepared_escrow = taker
        .client()
        .prepare_native_xmr_escrow_v3(PrepareNativeXmrEscrowV3Request::new(
            ctx(Participant::Taker, "prepare-escrow"),
            taker.descriptor.clone(),
            xmr_terms,
        ))
        .await
        .expect("XMR escrow route uses the exact durable planner");
    assert_eq!(
        prepared_escrow.context.request_id.as_str(),
        "prepare-escrow"
    );
    assert_eq!(prepared_escrow.terms, xmr_terms);
    assert_ne!(prepared_escrow.initialization, prepared_escrow.funding);
    let authorization_request = PrepareNativeXmrClaimAuthorizationV3Request::new(
        ctx(Participant::Taker, "prepare-authorization"),
        taker.descriptor.clone(),
        xmr_terms,
        XmrClaimPartialV3::new(XMR_CLAIM_PARTIAL).expect("claim partial"),
    );
    let prepared_authorization = taker
        .client()
        .prepare_native_xmr_claim_authorization_v3(authorization_request.clone())
        .await
        .expect("XMR claim authorization route uses the exact durable planner");
    assert_eq!(
        prepared_authorization.context.request_id.as_str(),
        "prepare-authorization"
    );
    assert_eq!(prepared_authorization.terms, xmr_terms);
    assert_remote_code(
        taker
            .client()
            .submit_transaction(SubmitTransactionRequest::new(
                ctx(Participant::Taker, "submit-authorization"),
                taker.descriptor.clone(),
                prepared_authorization.authorization.clone(),
            ))
            .await,
        ErrorCode::InvalidTransaction,
    );
    assert_eq!(sends(&sequencer), 0);
    let submission_request = SubmitNativeXmrClaimAuthorizationV3Request::new(
        ctx(Participant::Taker, "release-authorization"),
        taker.descriptor.clone(),
        xmr_terms,
        prepared_authorization.authorization.clone(),
    );
    let submitted_authorization = release_client(&taker)
        .submit_native_xmr_claim_authorization_v3(submission_request.clone())
        .await
        .expect("dedicated release route accepts the exact durable authorization once");
    assert_eq!(
        submitted_authorization.authorization_transaction_id,
        prepared_authorization.authorization.transaction_id
    );
    assert_eq!(submitted_authorization.outcome, SubmissionOutcome::Accepted);
    assert_eq!(sends(&sequencer), 1);
    let replayed_submission = release_client(&taker)
        .submit_native_xmr_claim_authorization_v3(submission_request)
        .await
        .expect("successful dedicated submission replays without node I/O");
    assert_eq!(replayed_submission, submitted_authorization);
    assert_eq!(sends(&sequencer), 1);

    let replayed_authorization = taker
        .client()
        .prepare_native_xmr_claim_authorization_v3(authorization_request.clone())
        .await
        .expect("authorization replays byte-identically through a fresh client");
    assert_eq!(replayed_authorization, prepared_authorization);
    fs::remove_file(
        taker_state
            .path()
            .join("xmr-native-claim-authorization-reservation.v3.json"),
    )
    .expect("delete planner authorization reservation");
    assert_remote_code(
        release_client(&taker)
            .submit_native_xmr_claim_authorization_v3(
                SubmitNativeXmrClaimAuthorizationV3Request::new(
                    ctx(Participant::Taker, "release-missing-durable"),
                    taker.descriptor.clone(),
                    xmr_terms,
                    prepared_authorization.authorization.clone(),
                ),
            )
            .await,
        ErrorCode::InvalidTransaction,
    );
    assert_eq!(sends(&sequencer), 1);
    assert_remote_code(
        taker
            .client()
            .prepare_native_xmr_claim_authorization_v3(authorization_request)
            .await,
        ErrorCode::InvalidTransaction,
    );
    assert_eq!(sends(&sequencer), 1);

    let classification = taker
        .client()
        .classify_finalized_native_xmr_effect_v3(ClassifyFinalizedNativeXmrEffectV3Request::new(
            ctx(Participant::Taker, "classify-claim"),
            taker.descriptor.clone(),
            xmr_terms,
            XmrNativeEffectV3::Claim,
            FinalizedNativeXmrTransactionTargetV3::DiscoverByTerms {},
            DiscoveryWindow::new(1, 1).expect("window"),
        ))
        .await
        .expect("classifier remains observation-only");
    assert_eq!(
        classification.outcome,
        FinalizedNativeXmrScanOutcomeV3::unavailable(
            FinalizedNativeXmrUnavailableReasonV3::FinalityUnavailable,
        )
    );
    maker.stop().await;
    taker.stop().await;
}

#[tokio::test]
async fn xmr_punish_binds_the_committed_message_except_the_claimant_nonce() {
    let xmr_terms = terms();
    let maker = account_of(MAKER);
    let request = PrepareNativeXmrPunishV3Request::new(
        ctx(Participant::Maker, "prepare-punish-live-nonce"),
        runtime(Participant::Maker, maker, PROGRAM),
        xmr_terms,
    );
    let planner = |nonce: u128| {
        let nonces = Arc::new(ChainNonces::new(nonce, &[MAKER]));
        NativeEscrowPlanner::new(
            Participant::Maker,
            secret(MAKER),
            PROGRAM,
            runtime(Participant::Maker, maker, PROGRAM),
            nonces,
        )
        .expect("Maker planner")
    };

    // The terms commit the message at nonce 41; the shared Maker owner may
    // be at any nonce by the punish time, 0 included.
    for nonce in [MAKER_NONCE, 0, 7] {
        let planner = planner(nonce);
        let prepared = planner
            .prepare_native_xmr_punish_v3(&request)
            .await
            .expect("punishment at the claimant's live nonce");
        let punish = decode_official_public_transaction(prepared.punish.exact_bytes.as_slice())
            .expect("official punish transaction");
        assert_eq!(support::nonce_of(&punish, maker), nonce);
        assert_eq!(
            message_hash(punish.message()) == *xmr_terms.to_input().punish_message_hash.as_bytes(),
            nonce == MAKER_NONCE
        );
        planner
            .validate_prepared_native_xmr_punish_v3(&request, &prepared)
            .expect("prepared punishment revalidates");
    }

    let planner = planner(7);
    let signed_result = |message: Message| {
        PrepareNativeXmrPunishV3Result::new(
            request.context.clone(),
            xmr_terms,
            prepared_from_transaction(&signed(message, MAKER)).expect("bounded transaction"),
        )
    };
    let exact = signed_result(address().punish_xmr(maker, 7));
    planner
        .validate_prepared_native_xmr_punish_v3(&request, &exact)
        .expect("hand-signed punishment at nonce 7");
    for drift in [
        signed_result(EscrowAddress::new(PROGRAM, [2; 32]).punish_xmr(maker, 7)),
        signed_result(address().refund(maker, maker, 7)),
        PrepareNativeXmrPunishV3Result::new(
            exact.context.clone(),
            terms_with_amount(5_001),
            exact.punish.clone(),
        ),
    ] {
        assert_eq!(
            planner.validate_prepared_native_xmr_punish_v3(&request, &drift),
            Err(NativePrepareError::InvalidTransactionBytes)
        );
    }
}

#[tokio::test]
async fn durable_xmr_punish_is_transaction_bound_sent_until_it_lands_and_restart_stable() {
    let sequencer = sequencer().await;
    let indexer = Arc::new(FakeIndexer::new(3));
    let (maker, maker_state) = start(Participant::Maker, &sequencer, &indexer).await;
    let preparation_request = PrepareNativeXmrPunishV3Request::new(
        ctx(Participant::Maker, "prepare-punish-one-attempt"),
        maker.descriptor.clone(),
        terms(),
    );
    let prepared = maker
        .client()
        .prepare_native_xmr_punish_v3(preparation_request.clone())
        .await
        .expect("prepare exact durable punishment");
    let base = lookups(&sequencer);

    assert_remote_code(
        maker
            .client()
            .submit_transaction(SubmitTransactionRequest::new(
                ctx(Participant::Maker, "arbitrary-punish-release-id"),
                maker.descriptor.clone(),
                prepared.punish.clone(),
            ))
            .await,
        ErrorCode::InvalidTransaction,
    );
    assert_eq!(lookups(&sequencer), base);
    assert_eq!(sends(&sequencer), 0);

    let submission_request = SubmitTransactionRequest::new(
        submission_context(Participant::Maker, prepared.punish.transaction_id),
        maker.descriptor.clone(),
        prepared.punish.clone(),
    );
    let submitted = maker
        .client()
        .submit_transaction(submission_request.clone())
        .await
        .expect("submit exact durable punishment");
    assert_eq!(submitted.outcome, SubmissionOutcome::Accepted);
    assert_eq!(submitted.transaction_id, prepared.punish.transaction_id);
    assert_eq!(lookups(&sequencer), base + 1);
    assert_eq!(sends(&sequencer), 1);
    // Accepted is not included: the current punishment is decided on the
    // chain again and sent again (after P nothing else moves the escrow).
    assert_eq!(
        maker
            .client()
            .submit_transaction(submission_request.clone())
            .await
            .expect("a punishment not yet included is sent again"),
        submitted
    );
    assert_eq!(lookups(&sequencer), base + 2);
    assert_eq!(sends(&sequencer), 2);

    maker.stop().await;
    // The owner's nonce has not passed the punishment's (41): the restart
    // answers the same bytes after one nonce read and one lookup by hash (a
    // punishment is decided again; one whose nonce was passed is re-planned,
    // see bridge_xmr_punish_replan.rs).
    let nonces = sequencer.calls("getAccountsNonces");
    let restarted = start_at(Participant::Maker, &sequencer, &indexer, maker_state.path()).await;
    assert_eq!(
        restarted
            .client()
            .prepare_native_xmr_punish_v3(preparation_request)
            .await
            .expect("restart replays byte-identical punishment"),
        prepared
    );
    assert_eq!(
        restarted
            .client()
            .submit_transaction(submission_request.clone())
            .await
            .expect("after a restart the punishment is sent again"),
        submitted
    );
    assert_eq!(sequencer.calls("getAccountsNonces"), nonces + 1);
    assert_eq!(lookups(&sequencer), base + 4);
    assert_eq!(sends(&sequencer), 3);
    // Included: already known, nothing sent.
    include_exact(&sequencer, &prepared.punish, true);
    let landed = restarted
        .client()
        .submit_transaction(submission_request)
        .await
        .expect("an included punishment is already known");
    assert_eq!(landed.outcome, SubmissionOutcome::AlreadyKnown);
    assert_eq!(sends(&sequencer), 3);
    restarted.stop().await;
}

#[tokio::test]
async fn durable_xmr_escrow_pair_uses_actor_ordered_one_attempt_route() {
    let sequencer = sequencer().await;
    let indexer = Arc::new(FakeIndexer::new(3));
    let (taker, _state) = start(Participant::Taker, &sequencer, &indexer).await;
    let prepared = taker
        .client()
        .prepare_native_xmr_escrow_v3(PrepareNativeXmrEscrowV3Request::new(
            ctx(Participant::Taker, "prepare-actor-ordered-escrow"),
            taker.descriptor.clone(),
            terms(),
        ))
        .await
        .expect("prepare exact durable XMR escrow pair");
    let base = lookups(&sequencer);

    let initialization_request = SubmitTransactionRequest::new(
        submission_context(Participant::Taker, prepared.initialization.transaction_id),
        taker.descriptor.clone(),
        prepared.initialization.clone(),
    );
    let initialization = taker
        .client()
        .submit_transaction(initialization_request.clone())
        .await
        .expect("submit durable XMR initialization");
    assert_eq!(
        initialization.transaction_id,
        prepared.initialization.transaction_id
    );
    assert_eq!(initialization.outcome, SubmissionOutcome::Accepted);
    assert_eq!(lookups(&sequencer), base + 1);
    assert_eq!(sends(&sequencer), 1);
    assert_eq!(
        taker
            .client()
            .submit_transaction(initialization_request)
            .await
            .expect("replay XMR initialization"),
        initialization
    );
    assert_eq!(lookups(&sequencer), base + 1);
    assert_eq!(sends(&sequencer), 1);

    assert_remote_code(
        taker
            .client()
            .submit_transaction(SubmitTransactionRequest::new(
                ctx(Participant::Taker, "fresh-id-cannot-rearm-xmr-init"),
                taker.descriptor.clone(),
                prepared.initialization.clone(),
            ))
            .await,
        ErrorCode::InvalidTransaction,
    );
    assert_eq!(lookups(&sequencer), base + 1);
    assert_eq!(sends(&sequencer), 1);

    sequencer.include(
        TransactionHash(*prepared.initialization.transaction_id.as_bytes()),
        true,
    );

    let funding_request = SubmitTransactionRequest::new(
        submission_context(Participant::Taker, prepared.funding.transaction_id),
        taker.descriptor.clone(),
        prepared.funding.clone(),
    );
    let funding = taker
        .client()
        .submit_transaction(funding_request.clone())
        .await
        .expect("submit durable XMR funding");
    assert_eq!(funding.transaction_id, prepared.funding.transaction_id);
    assert_eq!(funding.outcome, SubmissionOutcome::Accepted);
    assert_eq!(lookups(&sequencer), base + 3);
    assert_eq!(sends(&sequencer), 2);
    assert_eq!(
        taker
            .client()
            .submit_transaction(funding_request)
            .await
            .expect("replay XMR funding"),
        funding
    );
    assert_eq!(lookups(&sequencer), base + 3);
    assert_eq!(sends(&sequencer), 2);
    taker.stop().await;
}

/// An XMR escrow transaction whose send's outcome is unknown (or whose
/// sidecar was killed while it was in flight) is asked for again before C
/// under its request id: it is decided on the chain again, not answered
/// `unknown_submission_outcome` from the journal until the swap expires.
#[tokio::test]
async fn an_unknown_xmr_escrow_submission_is_decided_on_the_chain_again() {
    let sequencer = sequencer().await;
    let indexer = Arc::new(FakeIndexer::new(3));
    let (taker, _state) = start(Participant::Taker, &sequencer, &indexer).await;
    let prepared = taker
        .client()
        .prepare_native_xmr_escrow_v3(PrepareNativeXmrEscrowV3Request::new(
            ctx(Participant::Taker, "prepare-unknown-escrow"),
            taker.descriptor.clone(),
            terms(),
        ))
        .await
        .expect("prepare exact durable XMR escrow pair");
    let base = lookups(&sequencer);
    let initialization = SubmitTransactionRequest::new(
        submission_context(Participant::Taker, prepared.initialization.transaction_id),
        taker.descriptor.clone(),
        prepared.initialization.clone(),
    );
    sequencer.chain().wrong_send_replies = 1;
    assert_remote_code(
        taker
            .client()
            .submit_transaction(initialization.clone())
            .await,
        ErrorCode::UnknownSubmissionOutcome,
    );
    assert_eq!(sends(&sequencer), 1);
    let accepted = taker
        .client()
        .submit_transaction(initialization.clone())
        .await
        .expect("the unknown initialization is decided again and accepted");
    assert_eq!(accepted.outcome, SubmissionOutcome::Accepted);
    assert_eq!(lookups(&sequencer), base + 2);
    assert_eq!(sends(&sequencer), 2);
    // An acceptance is replayed: the supervisor submits the pair on every
    // lock step until it is final, without first finding it absent, so
    // deciding it again would re-broadcast it in every send-to-inclusion gap;
    // one the sequencer dropped ends the swap cleanly at C, nothing locked.
    let replayed = taker
        .client()
        .submit_transaction(initialization)
        .await
        .expect("the acceptance is replayed");
    assert_eq!(replayed, accepted);
    assert_eq!(lookups(&sequencer), base + 2);
    assert_eq!(sends(&sequencer), 2);
    taker.stop().await;
}

/// A definite refusal of the claim authorization (the sequencer holds
/// another transaction under its hash) is still replayed: no second lookup,
/// no send.
#[tokio::test]
async fn dedicated_xmr_authorization_refused_by_name_is_still_replayed() {
    let sequencer = sequencer().await;
    let indexer = Arc::new(FakeIndexer::new(3));
    let (taker, _state) = start(Participant::Taker, &sequencer, &indexer).await;
    let authorization = prepare_owned_claim_authorization(&taker, "prepare-refused-by-name").await;
    let escrow = taker
        .client()
        .prepare_native_xmr_escrow_v3(PrepareNativeXmrEscrowV3Request::new(
            ctx(Participant::Taker, "prepare-refused-by-name-escrow"),
            taker.descriptor.clone(),
            terms(),
        ))
        .await
        .expect("the escrow preparation replays");
    include_foreign(
        &sequencer,
        authorization.transaction_id,
        &escrow.initialization,
    );
    let base = lookups(&sequencer);
    let request = SubmitNativeXmrClaimAuthorizationV3Request::new(
        ctx(Participant::Taker, "submit-refused-by-name"),
        taker.descriptor.clone(),
        terms(),
        authorization,
    );
    for _ in 0..2 {
        let refused = release_client(&taker)
            .submit_native_xmr_claim_authorization_v3(request.clone())
            .await;
        let Err(BridgeClientError::Remote(error)) = refused else {
            panic!("expected a remote refusal, got {refused:?}");
        };
        assert_ne!(error.code(), ErrorCode::UnknownSubmissionOutcome);
        assert_ne!(error.code(), ErrorCode::Unavailable);
    }
    assert_eq!(
        lookups(&sequencer),
        base + 1,
        "the refusal is replayed, not decided again"
    );
    assert_eq!(sends(&sequencer), 0);
    taker.stop().await;
}

#[tokio::test]
async fn xmr_escrow_submission_requires_the_owner_only_durable_pair() {
    let sequencer = sequencer().await;
    let indexer = Arc::new(FakeIndexer::new(3));
    let (taker, state) = start(Participant::Taker, &sequencer, &indexer).await;
    let prepared = taker
        .client()
        .prepare_native_xmr_escrow_v3(PrepareNativeXmrEscrowV3Request::new(
            ctx(Participant::Taker, "prepare-missing-durable-pair"),
            taker.descriptor.clone(),
            terms(),
        ))
        .await
        .expect("prepare exact durable XMR escrow pair");
    fs::remove_file(state.path().join("xmr-native-escrow-reservation.v3.json"))
        .expect("delete durable XMR escrow reservation");
    let base = lookups(&sequencer);
    assert_remote_code(
        taker
            .client()
            .submit_transaction(SubmitTransactionRequest::new(
                submission_context(Participant::Taker, prepared.initialization.transaction_id),
                taker.descriptor.clone(),
                prepared.initialization,
            ))
            .await,
        ErrorCode::InvalidTransaction,
    );
    assert_eq!(lookups(&sequencer), base);
    assert_eq!(sends(&sequencer), 0);
    taker.stop().await;
}

#[tokio::test]
async fn xmr_funding_before_initialization_is_terminal_and_zero_send() {
    let sequencer = sequencer().await;
    let indexer = Arc::new(FakeIndexer::new(3));
    let (taker, _state) = start(Participant::Taker, &sequencer, &indexer).await;
    let prepared = taker
        .client()
        .prepare_native_xmr_escrow_v3(PrepareNativeXmrEscrowV3Request::new(
            ctx(Participant::Taker, "prepare-fund-before-init"),
            taker.descriptor.clone(),
            terms(),
        ))
        .await
        .expect("prepare exact durable XMR escrow pair");
    let base = lookups(&sequencer);
    let funding_request = SubmitTransactionRequest::new(
        submission_context(Participant::Taker, prepared.funding.transaction_id),
        taker.descriptor.clone(),
        prepared.funding,
    );
    for _ in 0..2 {
        assert_remote_code(
            taker
                .client()
                .submit_transaction(funding_request.clone())
                .await,
            ErrorCode::InvalidTransaction,
        );
        assert_eq!(lookups(&sequencer), base + 1);
        assert_eq!(sends(&sequencer), 0);
    }

    taker.stop().await;
}

// A reverted initialization is no predecessor either: the funding could only
// revert, so it is refused and never sent.
#[tokio::test]
async fn xmr_funding_after_a_reverted_initialization_is_refused() {
    let sequencer = sequencer().await;
    let indexer = Arc::new(FakeIndexer::new(3));
    let (taker, _state) = start(Participant::Taker, &sequencer, &indexer).await;
    let prepared = taker
        .client()
        .prepare_native_xmr_escrow_v3(PrepareNativeXmrEscrowV3Request::new(
            ctx(Participant::Taker, "prepare-fund-after-reverted-init"),
            taker.descriptor.clone(),
            terms(),
        ))
        .await
        .expect("prepare exact durable XMR escrow pair");
    include_exact(&sequencer, &prepared.initialization, false);
    assert_remote_code(
        taker
            .client()
            .submit_transaction(SubmitTransactionRequest::new(
                submission_context(Participant::Taker, prepared.funding.transaction_id),
                taker.descriptor.clone(),
                prepared.funding,
            ))
            .await,
        ErrorCode::InvalidTransaction,
    );
    assert_eq!(sends(&sequencer), 0);
    taker.stop().await;
}

#[tokio::test]
async fn dedicated_xmr_authorization_already_known_uses_exact_lookup_without_send() {
    let sequencer = sequencer().await;
    let indexer = Arc::new(FakeIndexer::new(3));
    let (taker, _state) = start(Participant::Taker, &sequencer, &indexer).await;
    let authorization = prepare_owned_claim_authorization(&taker, "prepare-already-known").await;
    include_exact(&sequencer, &authorization, true);
    let base = lookups(&sequencer);
    let request = SubmitNativeXmrClaimAuthorizationV3Request::new(
        ctx(Participant::Taker, "submit-already-known"),
        taker.descriptor.clone(),
        terms(),
        authorization.clone(),
    );
    let result = release_client(&taker)
        .submit_native_xmr_claim_authorization_v3(request.clone())
        .await
        .expect("exact canonical authorization is already known");
    assert_eq!(result.context, request.context);
    assert_eq!(result.terms, terms());
    assert_eq!(
        result.authorization_transaction_id,
        authorization.transaction_id
    );
    assert_eq!(result.outcome, SubmissionOutcome::AlreadyKnown);
    assert_eq!(lookups(&sequencer), base + 1);
    assert_eq!(sends(&sequencer), 0);
    taker.stop().await;
}

// An authorization the sequencer included and reverted is terminal for its
// bytes: answered `reverted` with its block, never sent again.
#[tokio::test]
async fn dedicated_xmr_authorization_reverted_is_answered_reverted_without_send() {
    let sequencer = sequencer().await;
    let indexer = Arc::new(FakeIndexer::new(3));
    let (taker, _state) = start(Participant::Taker, &sequencer, &indexer).await;
    let authorization = prepare_owned_claim_authorization(&taker, "prepare-reverted").await;
    include_exact(&sequencer, &authorization, false);
    let block_id = sequencer.chain().head;
    let result = release_client(&taker)
        .submit_native_xmr_claim_authorization_v3(SubmitNativeXmrClaimAuthorizationV3Request::new(
            ctx(Participant::Taker, "submit-reverted"),
            taker.descriptor.clone(),
            terms(),
            authorization,
        ))
        .await
        .expect("a reverted authorization is answered");
    assert_eq!(result.outcome, SubmissionOutcome::Reverted { block_id });
    assert_eq!(sends(&sequencer), 0);
    taker.stop().await;
}

#[tokio::test]
async fn dedicated_xmr_authorization_wrong_returned_id_is_unknown_and_decided_again() {
    let sequencer = sequencer().await;
    sequencer.chain().wrong_send_replies = usize::MAX;
    let indexer = Arc::new(FakeIndexer::new(3));
    let (taker, _state) = start(Participant::Taker, &sequencer, &indexer).await;
    let authorization =
        prepare_owned_claim_authorization(&taker, "prepare-wrong-returned-id").await;
    let base = lookups(&sequencer);
    let request = SubmitNativeXmrClaimAuthorizationV3Request::new(
        ctx(Participant::Taker, "submit-wrong-returned-id"),
        taker.descriptor.clone(),
        terms(),
        authorization,
    );
    assert_remote_code(
        release_client(&taker)
            .submit_native_xmr_claim_authorization_v3(request.clone())
            .await,
        ErrorCode::UnknownSubmissionOutcome,
    );
    assert_eq!(lookups(&sequencer), base + 1);
    assert_eq!(sends(&sequencer), 1);
    // An unknown outcome is no answer: the supervisor asks again only before
    // R, and the same bytes are looked up and sent again.
    assert_remote_code(
        release_client(&taker)
            .submit_native_xmr_claim_authorization_v3(request.clone())
            .await,
        ErrorCode::UnknownSubmissionOutcome,
    );
    assert_eq!(lookups(&sequencer), base + 2);
    assert_eq!(sends(&sequencer), 2);
    // Once included it is already known, and nothing is sent.
    include_exact(&sequencer, &request.authorization, true);
    let landed = release_client(&taker)
        .submit_native_xmr_claim_authorization_v3(request)
        .await
        .expect("an included authorization is already known");
    assert_eq!(landed.outcome, SubmissionOutcome::AlreadyKnown);
    assert_eq!(sends(&sequencer), 2);
    taker.stop().await;
}

// The claim is aggregate-signed at the claim account's only nonce: a revert
// burns it and the presigned path with it. It is sent only once the indexer's
// finalized escrow is claim-authorized, with the custody and the fee budget
// in place, and the newest block leaves the margin before R. Until then
// nothing is sent and the same request is tried again.
#[tokio::test]
async fn an_xmr_claim_is_sent_only_once_the_finalized_escrow_allows_it() {
    let sequencer = sequencer().await;
    let indexer = Arc::new(FakeIndexer::new(3));
    set_clock(&sequencer, CLAIM_CLOCK);
    let (maker, _state) = start(Participant::Maker, &sequencer, &indexer).await;
    let (_, _, claim) = completed_claim(&maker, "gate-claim-prepare", "gate-claim-complete").await;
    let submission = SubmitTransactionRequest::new(
        submission_context(Participant::Maker, claim.transaction_id),
        maker.descriptor.clone(),
        claim,
    );

    // Nothing finalized yet, then a funded escrow whose authorization is
    // not finalized: not yet, nothing sent.
    for status in [None, Some(EscrowStatus::Funded)] {
        if let Some(status) = status {
            finalize_escrow(&indexer, status);
        }
        assert_remote_code(
            maker.client().submit_transaction(submission.clone()).await,
            ErrorCode::Unavailable,
        );
        assert_eq!(sends(&sequencer), 0);
    }
    // Authorized, but the fee budget of the claim account is not on chain.
    finalize_escrow(&indexer, EscrowStatus::XmrClaimAuthorized);
    indexer.set_account(
        1,
        witnessed_account_id(&aggregate_key(CLAIM).0),
        Some(Account::funded(WITNESSED_FEE_BUDGET - 1)),
    );
    assert_remote_code(
        maker.client().submit_transaction(submission.clone()).await,
        ErrorCode::Unavailable,
    );
    assert_eq!(sends(&sequencer), 0);

    finalize_escrow(&indexer, EscrowStatus::XmrClaimAuthorized);
    let accepted = maker
        .client()
        .submit_transaction(submission)
        .await
        .expect("the finalized escrow allows the claim");
    assert_eq!(accepted.outcome, SubmissionOutcome::Accepted);
    assert_eq!(sends(&sequencer), 1);
    maker.stop().await;
}

// Within the margin before R the claim could be included after R and
// revert: it is refused and not sent, and the refusal is kept.
#[tokio::test]
async fn an_xmr_claim_within_the_margin_before_its_window_closes_is_not_sent() {
    let sequencer = sequencer().await;
    let indexer = Arc::new(FakeIndexer::new(3));
    finalize_escrow(&indexer, EscrowStatus::XmrClaimAuthorized);
    set_clock(&sequencer, REFUND_AT - 60_000);
    let (maker, _state) = start(Participant::Maker, &sequencer, &indexer).await;
    let (_, _, claim) =
        completed_claim(&maker, "margin-claim-prepare", "margin-claim-complete").await;
    assert_remote_code(
        maker
            .client()
            .submit_transaction(SubmitTransactionRequest::new(
                submission_context(Participant::Maker, claim.transaction_id),
                maker.descriptor.clone(),
                claim,
            ))
            .await,
        ErrorCode::InvalidTransaction,
    );
    assert_eq!(sends(&sequencer), 0);
    maker.stop().await;
}

// The refund is sent only from R (open with no end, ADR 0218), and only while the
// refund account's only nonce is unspent.
#[tokio::test]
async fn an_xmr_refund_is_sent_only_inside_its_finalized_window() {
    let sequencer = sequencer().await;
    let indexer = Arc::new(FakeIndexer::new(3));
    finalize_escrow(&indexer, EscrowStatus::Funded);
    set_clock(&sequencer, REFUND_AT - 1);
    let (taker, _state) = start(Participant::Taker, &sequencer, &indexer).await;
    let refund = completed_refund(&taker, "gate-refund-prepare", "gate-refund-complete").await;
    let submission = SubmitTransactionRequest::new(
        submission_context(Participant::Taker, refund.transaction_id),
        taker.descriptor.clone(),
        refund,
    );
    // Before R: it would revert; not sent. The refund is decided again on
    // every submission, so the refusal lifts with time.
    assert_remote_code(
        taker.client().submit_transaction(submission.clone()).await,
        ErrorCode::InvalidTransaction,
    );
    // The refund account's nonce 0 is spent: its only transaction is gone.
    set_clock(&sequencer, REFUND_CLOCK);
    let mut spent = Account::funded(WITNESSED_FEE_BUDGET);
    spent.nonce.0 = 1;
    indexer.set_account(
        2,
        witnessed_account_id(&aggregate_key(REFUND).0),
        Some(spent),
    );
    assert_remote_code(
        taker.client().submit_transaction(submission.clone()).await,
        ErrorCode::InvalidTransaction,
    );
    assert_eq!(sends(&sequencer), 0);

    indexer.set_account(
        2,
        witnessed_account_id(&aggregate_key(REFUND).0),
        Some(Account::funded(WITNESSED_FEE_BUDGET)),
    );
    let accepted = taker
        .client()
        .submit_transaction(submission)
        .await
        .expect("inside the window the refund is sent");
    assert_eq!(accepted.outcome, SubmissionOutcome::Accepted);
    assert_eq!(sends(&sequencer), 1);
    taker.stop().await;
}

// A claim the sequencer included and reverted burned the claim account's
// nonce 0: terminal, answered `reverted` with its block, never sent again.
#[tokio::test]
async fn a_reverted_xmr_claim_is_answered_reverted_and_never_sent_again() {
    let sequencer = sequencer().await;
    let indexer = Arc::new(FakeIndexer::new(3));
    finalize_escrow(&indexer, EscrowStatus::XmrClaimAuthorized);
    set_clock(&sequencer, CLAIM_CLOCK);
    let (maker, _state) = start(Participant::Maker, &sequencer, &indexer).await;
    let (_, _, claim) =
        completed_claim(&maker, "reverted-claim-prepare", "reverted-claim-complete").await;
    let submission = SubmitTransactionRequest::new(
        submission_context(Participant::Maker, claim.transaction_id),
        maker.descriptor.clone(),
        claim,
    );
    sequencer.chain().include_on_send = Some(false);
    let accepted = maker
        .client()
        .submit_transaction(submission.clone())
        .await
        .expect("sent once");
    assert_eq!(accepted.outcome, SubmissionOutcome::Accepted);
    let block_id = sequencer.chain().head;
    for _ in 0..2 {
        let reverted = maker
            .client()
            .submit_transaction(submission.clone())
            .await
            .expect("answered from the chain");
        assert_eq!(reverted.outcome, SubmissionOutcome::Reverted { block_id });
    }
    assert_eq!(sends(&sequencer), 1);
    maker.stop().await;
}
