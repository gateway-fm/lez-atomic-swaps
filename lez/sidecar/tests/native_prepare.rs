mod support;

use std::{collections::BTreeMap, sync::Arc};

use lee::{AccountId, Actor, Authority, PublicTransaction, public_transaction::WitnessSet};
use lee_core::account::Nonce;
use lez_bridge_protocol::{
    ExactTransactionBytes, MessageContext, NativeEscrowStep, NativeEscrowTerms,
    NativeEscrowTermsInput, Participant, PrepareNativeEscrowRequest, PreparedTransaction,
    RequestId, RunId, SupersedeNativeEscrowPrepareRequest, TransactionId,
};
use lez_escrow::{ESCROW_GAS_LIMIT, Message as EscrowMessage, max_fee_for};
use lez_sidecar::{
    NativeEscrowPlanner, NativePrepareError, PlannedSigner, decode_prepared_for_signer,
    replan_allowed,
    sequencer_client::TransactionInclusion,
    transactions::{EscrowAddress, escrow_message_of},
};
use support::{
    ChainNonces, PROGRAM, account_of, fake_sequencer::receipt, h, hex32, keyed_account, runtime,
    secret, signed,
};

const SUCCEEDED: TransactionInclusion = TransactionInclusion::Succeeded {
    block_id: 9,
    receipt: receipt(true),
};
const REVERTED: TransactionInclusion = TransactionInclusion::Reverted {
    block_id: 9,
    receipt: receipt(false),
};

fn request_with_asset_program(
    role: Participant,
    signer: AccountId,
    claimant: AccountId,
    asset_program: [u8; 32],
) -> Result<PrepareNativeEscrowRequest, lez_bridge_protocol::ProtocolValueError> {
    let terms = NativeEscrowTerms::new(NativeEscrowTermsInput {
        swap_id: h(4),
        terms_hash: h(5),
        secret_digest: h(6),
        depositor: role,
        depositor_account_id: hex32(signer),
        claimant: match role {
            Participant::Maker => Participant::Taker,
            Participant::Taker => Participant::Maker,
        },
        claimant_account_id: hex32(claimant),
        amount: u128::from(u64::MAX) + 7,
        refund_at_ms: 1_850_000_000_123,
        authenticated_transfer_program_id: lez_bridge_protocol::Hex32::from_bytes(asset_program),
    })?;
    Ok(PrepareNativeEscrowRequest::new(
        MessageContext::new(
            RunId::new("native-run-0001").unwrap(),
            RequestId::new("native-prepare-0001").unwrap(),
            role,
        ),
        runtime(role, signer, PROGRAM),
        terms,
    ))
}

fn request(
    role: Participant,
    signer: AccountId,
    claimant: AccountId,
) -> PrepareNativeEscrowRequest {
    request_with_asset_program(role, signer, claimant, [0; 32]).unwrap()
}

fn planner(role: Participant, byte: u8, nonces: &Arc<ChainNonces>) -> NativeEscrowPlanner {
    NativeEscrowPlanner::new(
        role,
        secret(byte),
        PROGRAM,
        runtime(role, account_of(byte), PROGRAM),
        Arc::clone(nonces),
    )
    .unwrap()
}

fn supersede_request(
    source: &PrepareNativeEscrowRequest,
    step: NativeEscrowStep,
    initialization: &PreparedTransaction,
    funding: &PreparedTransaction,
    request_id: &str,
) -> SupersedeNativeEscrowPrepareRequest {
    SupersedeNativeEscrowPrepareRequest::new(
        MessageContext::new(
            source.context.run_id.clone(),
            RequestId::new(request_id).unwrap(),
            source.context.sidecar_role,
        ),
        source.runtime.clone(),
        initialization.transaction_id,
        funding.transaction_id,
        step,
    )
}

#[tokio::test]
async fn prepares_one_exact_v04_pair_with_owned_consecutive_nonces() {
    let (depositor, _) = keyed_account(21);
    let claimant = account_of(22);
    let nonces = Arc::new(ChainNonces::new(41, &[21]));
    let planner = planner(Participant::Maker, 21, &nonces);
    let request = request(Participant::Maker, depositor, claimant);

    let prepared = planner.prepare(request.clone()).await.unwrap();
    assert_eq!(nonces.calls(), 1);
    assert_eq!(prepared.context, request.context);
    planner.validate_prepared(&request, &prepared).unwrap();
    let initialization =
        decode_prepared_for_signer(&prepared.initialization, depositor, &support::zone()).unwrap();
    let funding =
        decode_prepared_for_signer(&prepared.funding, depositor, &support::zone()).unwrap();
    let swap_id = *request.terms.swap_id().as_bytes();
    let address = EscrowAddress::new(PROGRAM, swap_id);

    // One signer, the depositor, who pays the policy fee, at consecutive nonces.
    assert_eq!(
        initialization.message().nonces,
        BTreeMap::from([(depositor, Nonce(41))])
    );
    assert_eq!(
        funding.message().nonces,
        BTreeMap::from([(depositor, Nonce(42))])
    );
    for transaction in [&initialization, &funding] {
        let fee = transaction.message().fee.expect("a fee declaration");
        assert_eq!(
            fee,
            lee::FeeDeclaration::new(
                depositor,
                ESCROW_GAS_LIMIT,
                0,
                max_fee_for(ESCROW_GAS_LIMIT)
            )
        );
        // Both are root calls to the swap's one escrow actor.
        assert_eq!(transaction.message().execution.root.to, address.actor());
    }
    assert_eq!(
        escrow_message_of(&initialization, PROGRAM),
        Some(EscrowMessage::InitializeNative {
            swap_id,
            terms_hash: *request.terms.terms_hash().as_bytes(),
            secret_digest: *request.terms.secret_digest().as_bytes(),
            depositor,
            claimant,
            amount: request.terms.amount().as_u128(),
            refund_at: request.terms.refund_at_ms(),
        })
    );
    assert_eq!(
        escrow_message_of(&funding, PROGRAM),
        Some(EscrowMessage::FundNative { swap_id })
    );
    // Funding moves the amount from the depositor's balance, which the
    // depositor's signature lends, to the escrow account's own balance.
    let actors = &funding.message().public_context.actors;
    assert_eq!(
        actors.get(&Actor::native_balance(depositor)),
        Some(&Authority::Signer)
    );
    assert_eq!(actors.get(&address.custody_actor()), Some(&Authority::None));

    // The transaction id is the SHA-256 of the exact bytes, the borsh of the
    // public transaction.
    assert_eq!(
        initialization.hash(),
        *prepared.initialization.transaction_id.as_bytes()
    );
    assert_eq!(funding.hash(), *prepared.funding.transaction_id.as_bytes());
    assert_eq!(
        borsh::to_vec(&initialization).unwrap(),
        prepared.initialization.exact_bytes.as_slice()
    );
    assert_eq!(funding.to_bytes(), prepared.funding.exact_bytes.as_slice());

    assert_eq!(planner.prepare(request).await.unwrap(), prepared);
    assert_eq!(nonces.calls(), 1);
}

#[tokio::test]
async fn above_nonce_zero_nothing_is_signed_without_the_accounts_stored_key() {
    let (depositor, _) = keyed_account(21);
    let mut withheld = ChainNonces::new(41, &[21]);
    withheld.withhold_keys = true;
    let nonces = Arc::new(withheld);
    let request = request(Participant::Maker, depositor, account_of(22));
    assert_eq!(
        planner(Participant::Maker, 21, &nonces)
            .prepare(request.clone())
            .await
            .unwrap_err(),
        NativePrepareError::SigningKeyUnavailable
    );
    // A source that reports the key of another account is refused by the
    // witness check itself.
    let wrong = Arc::new(ChainNonces::new(41, &[23]));
    wrong.set(depositor, 41);
    let nonces = Arc::new(WrongKey(wrong));
    let planner = NativeEscrowPlanner::new(
        Participant::Maker,
        secret(21),
        PROGRAM,
        runtime(Participant::Maker, depositor, PROGRAM),
        nonces,
    )
    .unwrap();
    assert_eq!(
        planner.prepare(request.clone()).await.unwrap_err(),
        NativePrepareError::InvalidSignature
    );
    // At nonce 0 the witness carries the initial key: no stored key exists.
    let fresh = Arc::new(ChainNonces::new(0, &[]));
    let prepared = self::planner(Participant::Maker, 21, &fresh)
        .prepare(request)
        .await
        .unwrap();
    assert_eq!(
        decode_prepared_for_signer(&prepared.funding, depositor, &support::zone())
            .unwrap()
            .message()
            .nonces,
        BTreeMap::from([(depositor, Nonce(1))])
    );
}

/// Reports, for every account, the key of the account of secret 23.
#[derive(Debug)]
struct WrongKey(Arc<ChainNonces>);

#[async_trait::async_trait]
impl lez_sidecar::NonceSource for WrongKey {
    async fn account_nonce(&self, account_id: AccountId) -> Result<u128, NativePrepareError> {
        self.0.account_nonce(account_id).await
    }

    async fn account_signing_state(
        &self,
        account_id: AccountId,
    ) -> Result<(u128, Option<lee_core::signing_key::SigningKeyState>), NativePrepareError> {
        let nonce = self.0.account_nonce(account_id).await?;
        Ok((nonce, support::stored_key(23, nonce)))
    }
}

#[tokio::test]
async fn rejects_role_runtime_signer_program_account_and_nonce_cross_wiring_before_signing() {
    let (depositor, _) = keyed_account(31);
    let claimant = account_of(32);
    let nonces = Arc::new(ChainNonces::new(9, &[31]));
    let planner = planner(Participant::Maker, 31, &nonces);
    let valid = request(Participant::Maker, depositor, claimant);

    let mut wrong_context_role = valid.clone();
    wrong_context_role.context.sidecar_role = Participant::Taker;
    assert_eq!(
        planner.prepare(wrong_context_role).await.unwrap_err(),
        NativePrepareError::WrongRole
    );
    let mut wrong_runtime = valid.clone();
    wrong_runtime.runtime.chain_id = h(99);
    assert_eq!(
        planner.prepare(wrong_runtime).await.unwrap_err(),
        NativePrepareError::WrongRuntime
    );
    let other_signer = account_of(33);
    assert_eq!(
        planner
            .prepare(request(Participant::Maker, other_signer, claimant))
            .await
            .unwrap_err(),
        NativePrepareError::WrongRuntime
    );
    let mut wrong_account = valid.clone();
    wrong_account.terms = request(Participant::Maker, other_signer, claimant).terms;
    assert_eq!(
        planner.prepare(wrong_account).await.unwrap_err(),
        NativePrepareError::WrongSigner
    );
    let mut wrong_program = valid.clone();
    wrong_program.runtime.escrow_program_id = h(0xE6);
    assert_eq!(
        planner.prepare(wrong_program).await.unwrap_err(),
        NativePrepareError::WrongRuntime
    );
    // Terms naming any asset program but the native token program (32 zero
    // bytes) do not even form.
    assert!(request_with_asset_program(Participant::Maker, depositor, claimant, [19; 32]).is_err());
    assert_eq!(nonces.calls(), 0);

    // A planner bound to another program refuses a runtime of this one.
    assert_eq!(
        NativeEscrowPlanner::new(
            Participant::Maker,
            secret(31),
            AccountId::new([0xE6; 32]),
            runtime(Participant::Maker, depositor, PROGRAM),
            Arc::clone(&nonces),
        )
        .unwrap_err(),
        NativePrepareError::WrongEscrowProgram
    );
    assert_eq!(
        NativeEscrowPlanner::new(
            Participant::Maker,
            secret(31),
            AccountId::new([0; 32]),
            runtime(Participant::Maker, depositor, AccountId::new([0; 32])),
            Arc::clone(&nonces),
        )
        .unwrap_err(),
        NativePrepareError::WrongEscrowProgram
    );

    let overflow = Arc::new(ChainNonces::new(u128::MAX, &[31]));
    assert_eq!(
        self::planner(Participant::Maker, 31, &overflow)
            .prepare(valid)
            .await
            .unwrap_err(),
        NativePrepareError::NonceOverflow
    );
}

#[tokio::test]
async fn rejects_distinct_active_nonce_reservation() {
    let (depositor, _) = keyed_account(41);
    let nonces = Arc::new(ChainNonces::new(7, &[41]));
    let planner = planner(Participant::Taker, 41, &nonces);
    let _prepared = planner
        .prepare(request(Participant::Taker, depositor, account_of(42)))
        .await
        .unwrap();
    assert_eq!(
        planner
            .prepare(request(Participant::Taker, depositor, account_of(43)))
            .await
            .unwrap_err(),
        NativePrepareError::ActivePrepare
    );
}

#[tokio::test]
async fn exact_decoder_rejects_signer_id_signature_and_byte_substitution() {
    let (depositor, _) = keyed_account(51);
    let nonces = Arc::new(ChainNonces::new(3, &[51]));
    let prepared = planner(Participant::Maker, 51, &nonces)
        .prepare(request(Participant::Maker, depositor, account_of(52)))
        .await
        .unwrap();

    assert_eq!(
        decode_prepared_for_signer(&prepared.initialization, account_of(53), &support::zone())
            .unwrap_err(),
        NativePrepareError::WrongSigner
    );
    let mut wrong_id = prepared.initialization.clone();
    wrong_id.transaction_id = TransactionId::from_bytes([99; 32]);
    assert_eq!(
        decode_prepared_for_signer(&wrong_id, depositor, &support::zone()).unwrap_err(),
        NativePrepareError::WrongTransactionId
    );

    let decoded =
        PublicTransaction::from_bytes(prepared.initialization.exact_bytes.as_slice()).unwrap();
    // No witness at all.
    let unsigned = support::prepared(&PublicTransaction::new(
        decoded.message().clone(),
        WitnessSet::from_raw_parts(Vec::new()),
    ));
    assert_eq!(
        decode_prepared_for_signer(&unsigned, depositor, &support::zone()).unwrap_err(),
        NativePrepareError::InvalidSignature
    );
    // A well-formed witness whose signature is over another message.
    let other = signed(
        EscrowAddress::new(PROGRAM, [4; 32]).fund(depositor, 3, &[]),
        51,
    );
    let transplanted = support::prepared(&PublicTransaction::new(
        decoded.message().clone(),
        other.witness_set().clone(),
    ));
    assert_eq!(
        decode_prepared_for_signer(&transplanted, depositor, &support::zone()).unwrap_err(),
        NativePrepareError::InvalidSignature
    );

    let mut substituted = prepared.initialization;
    let mut bytes = substituted.exact_bytes.as_slice().to_vec();
    bytes.push(0);
    substituted.exact_bytes = ExactTransactionBytes::new(bytes).unwrap();
    assert_eq!(
        decode_prepared_for_signer(&substituted, depositor, &support::zone()).unwrap_err(),
        NativePrepareError::InvalidTransactionBytes
    );
}

#[tokio::test]
async fn recovered_pair_rejects_validly_signed_actor_message_and_nonce_substitution() {
    let (depositor, _) = keyed_account(71);
    let claimant = account_of(72);
    let nonces = Arc::new(ChainNonces::new(80, &[71]));
    let planner = planner(Participant::Maker, 71, &nonces);
    let request = request(Participant::Maker, depositor, claimant);
    let prepared = planner.prepare(request.clone()).await.unwrap();
    let swap_id = *request.terms.swap_id().as_bytes();
    let address = EscrowAddress::new(PROGRAM, swap_id);
    let initialization =
        decode_prepared_for_signer(&prepared.initialization, depositor, &support::zone()).unwrap();
    let Some(message) = escrow_message_of(&initialization, PROGRAM) else {
        panic!("an initialization")
    };

    // The same initialization addressed to another swap's escrow account.
    let mut pair = prepared.clone();
    let mut readdressed = initialization.message().clone();
    readdressed.execution.root.to = EscrowAddress::new(PROGRAM, [9; 32]).actor();
    pair.initialization = support::prepared(&signed(readdressed, 71));
    assert_eq!(
        planner.validate_prepared(&request, &pair).unwrap_err(),
        NativePrepareError::InvalidTransactionBytes
    );

    // A validly signed funding in the initialization's place.
    let mut pair = prepared.clone();
    pair.initialization = support::prepared(&signed(address.fund(depositor, 80, &[]), 71));
    assert_eq!(
        planner.validate_prepared(&request, &pair).unwrap_err(),
        NativePrepareError::InvalidTransactionBytes
    );

    // The right initialization paying another claimant.
    let EscrowMessage::InitializeNative {
        terms_hash,
        secret_digest,
        amount,
        refund_at,
        ..
    } = message
    else {
        panic!("a hashlock initialization")
    };
    let mut pair = prepared.clone();
    pair.initialization = support::prepared(&signed(
        address.initialize(
            &EscrowMessage::InitializeNative {
                swap_id,
                terms_hash,
                secret_digest,
                depositor,
                claimant: account_of(73),
                amount,
                refund_at,
            },
            depositor,
            80,
        ),
        71,
    ));
    assert_eq!(
        planner.validate_prepared(&request, &pair).unwrap_err(),
        NativePrepareError::InvalidTransactionBytes
    );

    // The right funding at a nonce that does not follow the initialization.
    let mut pair = prepared;
    pair.funding = support::prepared(&signed(address.fund(depositor, 99, &[]), 71));
    assert_eq!(
        planner.validate_prepared(&request, &pair).unwrap_err(),
        NativePrepareError::InvalidTransactionBytes
    );
}

#[test]
fn a_replan_follows_what_the_chain_says_about_the_planned_transaction() {
    use NativePrepareError::{
        AggregateReplanRefused, SupersededAlreadySucceeded, SupersededNonceStillLive,
    };
    use TransactionInclusion::NotFound;

    // A succeeded transaction is done, whatever the nonces say.
    assert_eq!(
        replan_allowed(PlannedSigner::Role, SUCCEEDED, 5, 6),
        Err(SupersededAlreadySucceeded)
    );
    // A reverted one consumed its nonce: planned again at the live nonce.
    assert_eq!(replan_allowed(PlannedSigner::Role, REVERTED, 5, 6), Ok(()));
    // A reverted one seen before the nonce read caught up is not yet replanned.
    assert_eq!(
        replan_allowed(PlannedSigner::Role, REVERTED, 5, 5),
        Err(SupersededNonceStillLive)
    );
    // Not found: superseded only once the nonce passed.
    assert_eq!(replan_allowed(PlannedSigner::Role, NotFound, 5, 6), Ok(()));
    assert_eq!(
        replan_allowed(PlannedSigner::Role, NotFound, 5, 5),
        Err(SupersededNonceStillLive)
    );
    // An aggregate-signed transaction is never planned again.
    for inclusion in [NotFound, SUCCEEDED, REVERTED] {
        assert_eq!(
            replan_allowed(PlannedSigner::Aggregate, inclusion, 0, 1),
            Err(AggregateReplanRefused)
        );
    }
}

#[tokio::test]
async fn a_funding_is_replanned_only_after_an_applied_initialization() {
    use TransactionInclusion::NotFound;

    let (depositor, _) = keyed_account(81);
    let nonces = Arc::new(ChainNonces::new(10, &[81]));
    let planner = planner(Participant::Maker, 81, &nonces);
    let request = request(Participant::Maker, depositor, account_of(82));
    let pair = planner.prepare(request.clone()).await.unwrap();
    let fund = |id: &str| {
        supersede_request(
            &request,
            NativeEscrowStep::Fund,
            &pair.initialization,
            &pair.funding,
            id,
        )
    };

    // The initialization took nonce 10; another transaction took 11.
    nonces.set(depositor, 12);
    // A funding that succeeded is never planned again.
    assert_eq!(
        planner
            .supersede(fund("native-supersede-0001"), SUCCEEDED, SUCCEEDED)
            .await
            .unwrap_err(),
        NativePrepareError::SupersededAlreadySucceeded
    );
    // Without an applied initialization no funding can succeed.
    for initialization in [NotFound, REVERTED] {
        assert_eq!(
            planner
                .supersede(fund("native-supersede-0002"), initialization, NotFound)
                .await
                .unwrap_err(),
            NativePrepareError::SupersededInitializationNotApplied
        );
    }
    // Not found while its nonce is still live: nothing to plan again.
    nonces.set(depositor, 11);
    assert_eq!(
        planner
            .supersede(fund("native-supersede-0003"), SUCCEEDED, NotFound)
            .await
            .unwrap_err(),
        NativePrepareError::SupersededNonceStillLive
    );

    // Reverted: its nonce is consumed, the funding is planned at the live one.
    nonces.set(depositor, 12);
    let replanned = planner
        .supersede(fund("native-supersede-0004"), SUCCEEDED, REVERTED)
        .await
        .unwrap();
    assert_eq!(replanned.initialization, pair.initialization);
    assert_eq!(
        (replanned.superseded_nonce, replanned.replanned_nonce),
        (11, 12)
    );
    assert_eq!(replanned.replan_index, 1);
    assert_eq!(
        decode_prepared_for_signer(&replanned.funding, depositor, &support::zone())
            .unwrap()
            .message()
            .nonces,
        BTreeMap::from([(depositor, Nonce(12))])
    );
    // A replay names the superseded pair and gets the same slot, with no
    // nonce read and whatever the chain says now.
    let reads = nonces.calls();
    let mut replay = planner
        .supersede(fund("native-supersede-0005"), NotFound, NotFound)
        .await
        .unwrap();
    assert_eq!(nonces.calls(), reads);
    replay.context = replanned.context.clone();
    assert_eq!(replay, replanned);
    // The superseded pair and the re-planned one are both owned.
    planner
        .validate_owned_submission(&pair.funding)
        .await
        .unwrap();
    planner
        .validate_owned_submission(&replanned.funding)
        .await
        .unwrap();
}

#[tokio::test]
async fn an_initialization_is_replanned_when_absent_past_its_nonce_or_reverted() {
    use TransactionInclusion::NotFound;

    let (depositor, _) = keyed_account(91);
    let nonces = Arc::new(ChainNonces::new(10, &[91]));
    let planner = planner(Participant::Maker, 91, &nonces);
    let request = request(Participant::Maker, depositor, account_of(92));
    let pair = planner.prepare(request.clone()).await.unwrap();
    let initialize = |initialization: &PreparedTransaction, funding: &PreparedTransaction, id| {
        supersede_request(
            &request,
            NativeEscrowStep::Initialize,
            initialization,
            funding,
            id,
        )
    };

    // An applied initialization is never planned again, nor a pair whose
    // funding succeeded.
    nonces.set(depositor, 11);
    for (initialization, funding) in [(SUCCEEDED, NotFound), (REVERTED, SUCCEEDED)] {
        assert_eq!(
            planner
                .supersede(
                    initialize(&pair.initialization, &pair.funding, "native-supersede-0011"),
                    initialization,
                    funding
                )
                .await
                .unwrap_err(),
            NativePrepareError::SupersededAlreadySucceeded
        );
    }
    // Not found, nonce still live.
    nonces.set(depositor, 10);
    assert_eq!(
        planner
            .supersede(
                initialize(&pair.initialization, &pair.funding, "native-supersede-0012"),
                NotFound,
                NotFound
            )
            .await
            .unwrap_err(),
        NativePrepareError::SupersededNonceStillLive
    );
    // Not found past its nonce: another transaction took it.
    nonces.set(depositor, 11);
    let first = planner
        .supersede(
            initialize(&pair.initialization, &pair.funding, "native-supersede-0013"),
            NotFound,
            NotFound,
        )
        .await
        .unwrap();
    assert_eq!((first.superseded_nonce, first.replanned_nonce), (10, 11));
    // The re-planned initialization reverted: planned again at the live nonce.
    nonces.set(depositor, 12);
    let second = planner
        .supersede(
            initialize(
                &first.initialization,
                &first.funding,
                "native-supersede-0014",
            ),
            REVERTED,
            NotFound,
        )
        .await
        .unwrap();
    assert_eq!((second.superseded_nonce, second.replanned_nonce), (11, 12));
    assert_eq!(second.replan_index, 2);
    for (transaction, nonce) in [(&second.initialization, 12), (&second.funding, 13)] {
        assert_eq!(
            decode_prepared_for_signer(transaction, depositor, &support::zone())
                .unwrap()
                .message()
                .nonces,
            BTreeMap::from([(depositor, Nonce(nonce))])
        );
    }
}

#[test]
fn planner_debug_redacts_signing_key() {
    let nonces = Arc::new(ChainNonces::new(0, &[]));
    let rendered = format!("{:?}", planner(Participant::Maker, 61, &nonces));
    assert!(rendered.contains("[REDACTED]"));
    assert!(!rendered.contains(&"3d".repeat(32)));
}

fn claim_request(claimant: u8, depositor: u8) -> lez_bridge_protocol::PrepareRevealingClaimRequest {
    use sha2::Digest as _;

    let preimage = [12; 32];
    let terms = NativeEscrowTerms::new(NativeEscrowTermsInput {
        swap_id: h(4),
        terms_hash: h(5),
        secret_digest: lez_bridge_protocol::Hex32::from_bytes(
            sha2::Sha256::digest(preimage).into(),
        ),
        depositor: Participant::Maker,
        depositor_account_id: hex32(account_of(depositor)),
        claimant: Participant::Taker,
        claimant_account_id: hex32(account_of(claimant)),
        amount: 75,
        refund_at_ms: 1_850_000_000_123,
        authenticated_transfer_program_id: h(0),
    })
    .unwrap();
    lez_bridge_protocol::PrepareRevealingClaimRequest::new(
        MessageContext::new(
            RunId::new("native-run-0001").unwrap(),
            RequestId::new("native-claim-0001").unwrap(),
            Participant::Taker,
        ),
        runtime(Participant::Taker, account_of(claimant), PROGRAM),
        terms,
        TransactionId::from_bytes([7; 32]),
        lez_bridge_protocol::RevealingPreimage::new(preimage),
    )
}

#[tokio::test]
async fn a_revealing_claim_is_replanned_when_reverted_or_absent_past_its_nonce_never_when_applied()
{
    use TransactionInclusion::NotFound;

    let claimant = account_of(101);
    let nonces = Arc::new(ChainNonces::new(4, &[101]));
    let planner = planner(Participant::Taker, 101, &nonces);
    let request = claim_request(101, 102);
    let claim = planner
        .prepare_revealing_claim(&request)
        .await
        .unwrap()
        .claim;
    let decoded = decode_prepared_for_signer(&claim, claimant, &support::zone()).unwrap();
    assert_eq!(
        decoded.message(),
        &EscrowAddress::new(PROGRAM, [4; 32]).claim_with_preimage([12; 32], claimant, 4)
    );
    // A wrong preimage is refused before any nonce is read.
    let mut wrong = claim_request(101, 102);
    wrong.terms =
        request_with_asset_program(Participant::Maker, account_of(102), claimant, [0; 32])
            .unwrap()
            .terms;
    assert_eq!(
        self::planner(Participant::Taker, 101, &nonces)
            .prepare_revealing_claim(&wrong)
            .await
            .unwrap_err(),
        NativePrepareError::WrongPreimage
    );

    let supersede = |superseded: &PreparedTransaction, id: &str| {
        lez_bridge_protocol::SupersedeRevealingClaimRequest::new(
            MessageContext::new(
                request.context.run_id.clone(),
                RequestId::new(id).unwrap(),
                Participant::Taker,
            ),
            request.runtime.clone(),
            superseded.transaction_id,
        )
    };
    nonces.set(claimant, 5);
    // The claim itself consumed the nonce and was applied: done.
    assert_eq!(
        planner
            .supersede_revealing_claim(supersede(&claim, "native-claim-supersede-1"), SUCCEEDED)
            .await
            .unwrap_err(),
        NativePrepareError::SupersededAlreadySucceeded
    );
    nonces.set(claimant, 4);
    assert_eq!(
        planner
            .supersede_revealing_claim(supersede(&claim, "native-claim-supersede-2"), NotFound)
            .await
            .unwrap_err(),
        NativePrepareError::SupersededNonceStillLive
    );
    // Reverted: planned again at the live nonce.
    nonces.set(claimant, 5);
    let second = planner
        .supersede_revealing_claim(supersede(&claim, "native-claim-supersede-3"), REVERTED)
        .await
        .unwrap();
    assert_eq!((second.superseded_nonce, second.replanned_nonce), (4, 5));
    // Not found past its nonce: another transaction took it.
    nonces.set(claimant, 8);
    let third = planner
        .supersede_revealing_claim(
            supersede(&second.claim, "native-claim-supersede-4"),
            NotFound,
        )
        .await
        .unwrap();
    assert_eq!((third.superseded_nonce, third.replanned_nonce), (5, 8));
    assert_eq!(third.replan_index, 2);
    assert_eq!(
        planner
            .revealing_claim_planned_nonce(&third.claim)
            .await
            .unwrap(),
        Some(8)
    );
    // Every claim of the lineage stays owned.
    for owned in [&claim, &second.claim, &third.claim] {
        planner.validate_owned_submission(owned).await.unwrap();
    }
}

#[cfg(feature = "test-hooks")]
#[tokio::test]
async fn the_nonce_thief_is_one_unit_to_the_depositor_at_the_claims_nonce() {
    let claimant = account_of(101);
    let nonces = Arc::new(ChainNonces::new(4, &[101]));
    let planner = planner(Participant::Taker, 101, &nonces);
    let claim = planner
        .prepare_revealing_claim(&claim_request(101, 102))
        .await
        .unwrap()
        .claim;
    let theft = planner.revealing_claim_nonce_theft(&claim).await.unwrap();
    assert_eq!(
        decode_prepared_for_signer(&theft, claimant, &support::zone())
            .unwrap()
            .message(),
        &lez_sidecar::transactions::native_transfer(claimant, account_of(102), 1, 4, None)
    );
}
