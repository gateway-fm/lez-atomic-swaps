use std::collections::BTreeSet;

use lee_core::{
    account::ActorState,
    program::{BlockValidityWindow, TimestampValidityWindow},
};

use super::*;

const PROGRAM: AccountId = AccountId::new([7; 32]);
const OTHER_PROGRAM: AccountId = AccountId::new([8; 32]);
const DEPOSITOR: AccountId = AccountId::new([1; 32]);
const CLAIMANT: AccountId = AccountId::new([2; 32]);
const STRANGER: AccountId = AccountId::new([3; 32]);
const SWAP_ID: [u8; 32] = [11; 32];
const PREIMAGE: [u8; 32] = [12; 32];
const TERMS: [u8; 32] = [13; 32];
const AMOUNT: u128 = 75;
const REFUND_AT: u64 = 1_000;
const PUNISH_AT: u64 = 2_000;
const AGGREGATE_KEY: [u8; 32] = [43; 32];
const XMR_CLAIM_KEY: [u8; 32] = [44; 32];
const XMR_REFUND_KEY: [u8; 32] = [45; 32];
const XMR_CONTEXT: [u8; 32] = [48; 32];
const XMR_PARTIAL: [u8; 32] = [49; 32];
const CLAIM_FEE_BUDGET: u128 = 900;
const REFUND_FEE_BUDGET: u128 = 800;

fn escrow() -> AccountId {
    escrow_account_id(&PROGRAM, &SWAP_ID)
}

fn signed(account_id: AccountId) -> Actor {
    authorization_actor(account_id, PROGRAM)
}

fn deliver(pre_state: &[u8], grants: &[Actor], message: Message) -> Result<Response, EscrowError> {
    deliver_to(Actor::new(escrow(), PROGRAM), pre_state, grants, message)
}

fn deliver_to(
    receiver: Actor,
    pre_state: &[u8],
    grants: &[Actor],
    message: Message,
) -> Result<Response, EscrowError> {
    let input = ReceiveInput {
        receiver,
        from: None,
        grants: grants.iter().copied().collect(),
        pre_state: ActorState::from(pre_state.to_vec()),
        message: borsh::to_vec(&message).unwrap(),
    };
    handle(&input, message)
}

fn state_of(response: &Response) -> EscrowState {
    borsh::from_slice(response.post_state.as_ref().expect("a new state")).unwrap()
}

fn bytes_of(response: &Response) -> Vec<u8> {
    response.post_state.as_ref().expect("a new state").to_vec()
}

fn timestamps(response: &Response) -> (Option<u64>, Option<u64>) {
    let window: TimestampValidityWindow = response.validity.timestamps;
    (window.start(), window.end())
}

fn digest() -> [u8; 32] {
    Sha256::digest(PREIMAGE).into()
}

fn initialize_hashlock() -> Message {
    Message::InitializeNative {
        swap_id: SWAP_ID,
        terms_hash: TERMS,
        secret_digest: digest(),
        depositor: DEPOSITOR,
        claimant: CLAIMANT,
        amount: AMOUNT,
        refund_at: REFUND_AT,
    }
}

fn initialize_witnessed() -> Message {
    Message::InitializeNativeWitnessed {
        swap_id: SWAP_ID,
        terms_hash: TERMS,
        aggregate_x_only_public_key: AGGREGATE_KEY,
        depositor: DEPOSITOR,
        claimant: CLAIMANT,
        amount: AMOUNT,
        refund_at: REFUND_AT,
        claim_fee_budget: CLAIM_FEE_BUDGET,
    }
}

fn initialize_xmr() -> Message {
    Message::InitializeNativeXmr {
        swap_id: SWAP_ID,
        terms_hash: TERMS,
        claim_aggregate_x_only_public_key: XMR_CLAIM_KEY,
        refund_aggregate_x_only_public_key: XMR_REFUND_KEY,
        maker_dleq_transcript_commitment: [46; 32],
        taker_dleq_transcript_commitment: [47; 32],
        claim_partial_context_binding: XMR_CONTEXT,
        claim_partial_commitment: xmr_claim_partial_commitment(XMR_CONTEXT, XMR_PARTIAL),
        depositor: DEPOSITOR,
        claimant: CLAIMANT,
        amount: AMOUNT,
        refund_at: REFUND_AT,
        punish_at: PUNISH_AT,
        claim_fee_budget: CLAIM_FEE_BUDGET,
        refund_fee_budget: REFUND_FEE_BUDGET,
    }
}

fn initialized(message: Message) -> Vec<u8> {
    bytes_of(&deliver(&[], &[signed(DEPOSITOR)], message).unwrap())
}

fn funded(message: Message) -> Vec<u8> {
    let empty = initialized(message);
    bytes_of(
        &deliver(
            &empty,
            &[Actor::native_balance(DEPOSITOR)],
            Message::FundNative { swap_id: SWAP_ID },
        )
        .unwrap(),
    )
}

fn xmr_authorized() -> Vec<u8> {
    bytes_of(
        &deliver(
            &funded(initialize_xmr()),
            &[signed(DEPOSITOR)],
            Message::AuthorizeNativeXmrClaim {
                swap_id: SWAP_ID,
                claim_partial: XMR_PARTIAL,
            },
        )
        .unwrap(),
    )
}

fn payout_to(recipient: AccountId) -> Vec<SyncMessage> {
    vec![custody_transfer(
        escrow(),
        escrow_seed(&SWAP_ID),
        recipient,
        AMOUNT,
    )]
}

fn assert_pays(response: &Response, recipient: AccountId, status: EscrowStatus) {
    assert_eq!(response.sync_messages, payout_to(recipient));
    assert!(response.async_messages.is_empty());
    assert_eq!(state_of(response).status, status);
}

#[test]
fn the_escrow_account_is_the_programs_pda_of_the_swap_id() {
    assert_eq!(
        escrow(),
        AccountId::for_public_pda(&PROGRAM, &PdaSeed::new(SWAP_ID))
    );
    assert_ne!(escrow(), escrow_account_id(&OTHER_PROGRAM, &SWAP_ID));
    assert_ne!(escrow(), escrow_account_id(&PROGRAM, &[12; 32]));
}

#[test]
fn initialization_writes_the_terms_and_needs_the_depositors_signature() {
    let response = deliver(&[], &[signed(DEPOSITOR)], initialize_hashlock()).unwrap();
    assert_eq!(
        state_of(&response),
        EscrowState {
            version: ESCROW_STATE_VERSION,
            swap_id: SWAP_ID,
            terms_hash: TERMS,
            claim_authority: ClaimAuthority::Sha256Preimage {
                secret_digest: digest()
            },
            depositor: DEPOSITOR,
            claimant: CLAIMANT,
            amount: AMOUNT,
            refund_at: REFUND_AT,
            status: EscrowStatus::Empty,
        }
    );
    assert!(response.sync_messages.is_empty());
    assert_eq!(timestamps(&response), (None, Some(REFUND_AT)));
    assert_eq!(
        response.validity.blocks.start(),
        BlockValidityWindow::new_unbounded().start()
    );

    for grants in [
        vec![],
        vec![signed(CLAIMANT)],
        vec![Actor::native_balance(DEPOSITOR)],
        vec![authorization_actor(DEPOSITOR, OTHER_PROGRAM)],
    ] {
        assert_eq!(
            deliver(&[], &grants, initialize_hashlock()).unwrap_err(),
            EscrowError::MissingAuthorization
        );
    }
}

#[test]
fn initialization_is_refused_on_any_account_but_the_swaps_escrow_account() {
    let elsewhere = Actor::new(escrow_account_id(&PROGRAM, &[12; 32]), PROGRAM);
    assert_eq!(
        deliver_to(elsewhere, &[], &[signed(DEPOSITOR)], initialize_hashlock()).unwrap_err(),
        EscrowError::AccountBinding
    );
    let depositors_own = Actor::new(DEPOSITOR, PROGRAM);
    assert_eq!(
        deliver_to(
            depositors_own,
            &[],
            &[signed(DEPOSITOR)],
            initialize_hashlock()
        )
        .unwrap_err(),
        EscrowError::AccountBinding
    );
}

#[test]
fn initialization_is_refused_over_an_existing_state() {
    let existing = initialized(initialize_hashlock());
    assert_eq!(
        deliver(&existing, &[signed(DEPOSITOR)], initialize_hashlock()).unwrap_err(),
        EscrowError::WrongStatus
    );
}

#[test]
fn initialization_rejects_empty_terms() {
    let mutate = |change: fn(&mut Message)| {
        let mut message = initialize_hashlock();
        change(&mut message);
        deliver(&[], &[signed(DEPOSITOR)], message).unwrap_err()
    };
    let invalid = [
        mutate(|message| {
            if let Message::InitializeNative { amount, .. } = message {
                *amount = 0;
            }
        }),
        mutate(|message| {
            if let Message::InitializeNative { refund_at, .. } = message {
                *refund_at = 0;
            }
        }),
        mutate(|message| {
            if let Message::InitializeNative { terms_hash, .. } = message {
                *terms_hash = [0; 32];
            }
        }),
        mutate(|message| {
            if let Message::InitializeNative { secret_digest, .. } = message {
                *secret_digest = [0; 32];
            }
        }),
    ];
    assert_eq!(invalid, [EscrowError::InvalidTerms; 4]);
}

#[test]
fn funding_moves_the_amount_with_the_depositors_lent_grant() {
    let empty = initialized(initialize_hashlock());
    let depositor_balance = Actor::native_balance(DEPOSITOR);
    let response = deliver(
        &empty,
        &[depositor_balance],
        Message::FundNative { swap_id: SWAP_ID },
    )
    .unwrap();

    assert_eq!(state_of(&response).status, EscrowStatus::Funded);
    assert_eq!(
        response.sync_messages,
        vec![SyncMessage {
            to: depositor_balance,
            message: borsh::to_vec(&native_token::Message::Transfer {
                to: escrow(),
                amount: AMOUNT,
            })
            .unwrap(),
            pda_seeds: BTreeSet::new(),
            grants: BTreeSet::from([depositor_balance]),
        }]
    );
    assert_eq!(timestamps(&response), (None, Some(REFUND_AT)));
}

#[test]
fn funding_pays_each_aggregate_accounts_fee_budget_from_the_depositor() {
    let depositor_balance = Actor::native_balance(DEPOSITOR);
    let transfers = |initialize: Message| -> Vec<(AccountId, u128)> {
        let empty = initialized(initialize);
        let response = deliver(
            &empty,
            &[depositor_balance],
            Message::FundNative { swap_id: SWAP_ID },
        )
        .unwrap();
        response
            .sync_messages
            .iter()
            .map(|message| {
                assert_eq!(message.to, depositor_balance);
                assert_eq!(message.grants, BTreeSet::from([depositor_balance]));
                assert!(message.pda_seeds.is_empty());
                match borsh::from_slice(&message.message).unwrap() {
                    native_token::Message::Transfer { to, amount } => (to, amount),
                    other => panic!("unexpected native message {other:?}"),
                }
            })
            .collect()
    };

    assert_eq!(transfers(initialize_hashlock()), vec![(escrow(), AMOUNT)]);
    assert_eq!(
        transfers(initialize_witnessed()),
        vec![
            (escrow(), AMOUNT),
            (witnessed_account_id(&AGGREGATE_KEY), CLAIM_FEE_BUDGET)
        ]
    );
    assert_eq!(
        transfers(initialize_xmr()),
        vec![
            (escrow(), AMOUNT),
            (witnessed_account_id(&XMR_CLAIM_KEY), CLAIM_FEE_BUDGET),
            (witnessed_account_id(&XMR_REFUND_KEY), REFUND_FEE_BUDGET),
        ]
    );

    // A zero budget sends no transfer.
    let mut unbudgeted = initialize_witnessed();
    if let Message::InitializeNativeWitnessed {
        claim_fee_budget, ..
    } = &mut unbudgeted
    {
        *claim_fee_budget = 0;
    }
    assert_eq!(transfers(unbudgeted), vec![(escrow(), AMOUNT)]);
}

#[test]
fn funding_needs_the_grant_over_the_depositors_balance() {
    let empty = initialized(initialize_hashlock());
    for grants in [
        vec![],
        vec![signed(DEPOSITOR)],
        vec![Actor::native_balance(CLAIMANT)],
    ] {
        assert_eq!(
            deliver(&empty, &grants, Message::FundNative { swap_id: SWAP_ID }).unwrap_err(),
            EscrowError::MissingAuthorization
        );
    }
}

#[test]
fn funding_happens_once() {
    let funded = funded(initialize_hashlock());
    assert_eq!(
        deliver(
            &funded,
            &[Actor::native_balance(DEPOSITOR)],
            Message::FundNative { swap_id: SWAP_ID }
        )
        .unwrap_err(),
        EscrowError::WrongStatus
    );
}

#[test]
fn a_hashlock_claim_pays_the_claimant_before_the_refund_time() {
    let funded = funded(initialize_hashlock());
    let claim = Message::ClaimNative {
        swap_id: SWAP_ID,
        preimage: PREIMAGE,
    };
    let response = deliver(&funded, &[signed(CLAIMANT)], claim.clone()).unwrap();
    assert_pays(&response, CLAIMANT, EscrowStatus::Claimed);
    assert_eq!(timestamps(&response), (None, Some(REFUND_AT)));

    assert_eq!(
        deliver(
            &funded,
            &[signed(CLAIMANT)],
            Message::ClaimNative {
                swap_id: SWAP_ID,
                preimage: [0; 32]
            }
        )
        .unwrap_err(),
        EscrowError::WrongPreimage
    );
    assert_eq!(
        deliver(&funded, &[signed(STRANGER)], claim.clone()).unwrap_err(),
        EscrowError::MissingAuthorization
    );
    let empty = initialized(initialize_hashlock());
    assert_eq!(
        deliver(&empty, &[signed(CLAIMANT)], claim.clone()).unwrap_err(),
        EscrowError::WrongStatus
    );
    let claimed = bytes_of(&response);
    assert_eq!(
        deliver(&claimed, &[signed(CLAIMANT)], claim).unwrap_err(),
        EscrowError::WrongStatus
    );
}

#[test]
fn a_refund_is_permissionless_pays_the_depositor_and_opens_at_the_refund_time() {
    let funded = funded(initialize_hashlock());
    let response = deliver(&funded, &[], Message::RefundNative { swap_id: SWAP_ID }).unwrap();
    assert_pays(&response, DEPOSITOR, EscrowStatus::Refunded);
    assert_eq!(timestamps(&response), (Some(REFUND_AT), None));

    let refunded = bytes_of(&response);
    assert_eq!(
        deliver(&refunded, &[], Message::RefundNative { swap_id: SWAP_ID }).unwrap_err(),
        EscrowError::WrongStatus
    );
    assert_eq!(
        deliver(
            &refunded,
            &[signed(CLAIMANT)],
            Message::ClaimNative {
                swap_id: SWAP_ID,
                preimage: PREIMAGE
            }
        )
        .unwrap_err(),
        EscrowError::WrongStatus
    );
}

#[test]
fn a_witnessed_claim_needs_the_aggregate_accounts_signature() {
    let funded = funded(initialize_witnessed());
    let aggregate = witnessed_account_id(&AGGREGATE_KEY);
    let ClaimAuthority::AggregateWitness { account_id, .. } =
        borsh::from_slice::<EscrowState>(&funded)
            .unwrap()
            .claim_authority
    else {
        panic!("witnessed authority expected");
    };
    assert_eq!(account_id, aggregate);

    let claim = Message::ClaimNativeWitnessed { swap_id: SWAP_ID };
    let response = deliver(&funded, &[signed(aggregate)], claim.clone()).unwrap();
    assert_pays(&response, CLAIMANT, EscrowStatus::Claimed);
    assert_eq!(timestamps(&response), (None, Some(REFUND_AT)));

    for grants in [
        vec![],
        vec![signed(CLAIMANT)],
        vec![signed(DEPOSITOR)],
        vec![Actor::native_balance(aggregate)],
    ] {
        assert_eq!(
            deliver(&funded, &grants, claim.clone()).unwrap_err(),
            EscrowError::MissingAuthorization
        );
    }
}

#[test]
fn claim_families_do_not_cross() {
    let hashlock = funded(initialize_hashlock());
    let witnessed = funded(initialize_witnessed());
    let xmr = funded(initialize_xmr());
    let everyone = [
        signed(CLAIMANT),
        signed(DEPOSITOR),
        signed(witnessed_account_id(&AGGREGATE_KEY)),
        signed(witnessed_account_id(&XMR_CLAIM_KEY)),
        signed(witnessed_account_id(&XMR_REFUND_KEY)),
    ];
    let preimage_claim = Message::ClaimNative {
        swap_id: SWAP_ID,
        preimage: PREIMAGE,
    };
    let witnessed_claim = Message::ClaimNativeWitnessed { swap_id: SWAP_ID };
    let xmr_claim = Message::ClaimNativeXmr { swap_id: SWAP_ID };

    for (state, message) in [
        (&hashlock, witnessed_claim.clone()),
        (&witnessed, preimage_claim.clone()),
        (&xmr, preimage_claim),
        (&xmr, witnessed_claim),
        (&xmr, Message::RefundNative { swap_id: SWAP_ID }),
        (&hashlock, Message::RefundNativeXmr { swap_id: SWAP_ID }),
        (&hashlock, Message::PunishNativeXmr { swap_id: SWAP_ID }),
        (
            &witnessed,
            Message::AuthorizeNativeXmrClaim {
                swap_id: SWAP_ID,
                claim_partial: XMR_PARTIAL,
            },
        ),
    ] {
        assert_eq!(
            deliver(state, &everyone, message).unwrap_err(),
            EscrowError::WrongClaimAuthority
        );
    }
    assert_eq!(
        deliver(&hashlock, &everyone, xmr_claim).unwrap_err(),
        EscrowError::WrongStatus
    );
}

#[test]
fn xmr_claim_needs_the_published_partial_then_the_claim_aggregate() {
    let funded = funded(initialize_xmr());
    let claim_aggregate = witnessed_account_id(&XMR_CLAIM_KEY);
    let claim = Message::ClaimNativeXmr { swap_id: SWAP_ID };

    // Before the depositor publishes the partial no claim is possible.
    assert_eq!(
        deliver(&funded, &[signed(claim_aggregate)], claim.clone()).unwrap_err(),
        EscrowError::WrongStatus
    );

    let authorize = |partial, grants: &[Actor]| {
        deliver(
            &funded,
            grants,
            Message::AuthorizeNativeXmrClaim {
                swap_id: SWAP_ID,
                claim_partial: partial,
            },
        )
    };
    assert_eq!(
        authorize([50; 32], &[signed(DEPOSITOR)]).unwrap_err(),
        EscrowError::WrongClaimPartial
    );
    assert_eq!(
        authorize([0; 32], &[signed(DEPOSITOR)]).unwrap_err(),
        EscrowError::WrongClaimPartial
    );
    assert_eq!(
        authorize(XMR_PARTIAL, &[signed(CLAIMANT)]).unwrap_err(),
        EscrowError::MissingAuthorization
    );
    let authorized = authorize(XMR_PARTIAL, &[signed(DEPOSITOR)]).unwrap();
    assert!(authorized.sync_messages.is_empty());
    assert_eq!(timestamps(&authorized), (None, Some(REFUND_AT)));
    let authorized = bytes_of(&authorized);

    let response = deliver(&authorized, &[signed(claim_aggregate)], claim.clone()).unwrap();
    assert_pays(&response, CLAIMANT, EscrowStatus::Claimed);
    assert_eq!(timestamps(&response), (None, Some(REFUND_AT)));
    assert_eq!(
        deliver(
            &authorized,
            &[signed(witnessed_account_id(&XMR_REFUND_KEY))],
            claim
        )
        .unwrap_err(),
        EscrowError::MissingAuthorization
    );
}

#[test]
fn xmr_refund_is_signed_by_the_refund_aggregate_and_stays_open_past_the_punish_time() {
    let refund_aggregate = witnessed_account_id(&XMR_REFUND_KEY);
    let refund = Message::RefundNativeXmr { swap_id: SWAP_ID };
    for state in [funded(initialize_xmr()), xmr_authorized()] {
        let response = deliver(&state, &[signed(refund_aggregate)], refund.clone()).unwrap();
        assert_pays(&response, DEPOSITOR, EscrowStatus::Refunded);
        // Open from R with no end: the refund is not closed by P (ADR 0218).
        assert_eq!(timestamps(&response), (Some(REFUND_AT), None));
        for grants in [
            vec![],
            vec![signed(DEPOSITOR)],
            vec![signed(witnessed_account_id(&XMR_CLAIM_KEY))],
        ] {
            assert_eq!(
                deliver(&state, &grants, refund.clone()).unwrap_err(),
                EscrowError::MissingAuthorization
            );
        }
    }
}

#[test]
fn xmr_punishment_pays_the_claimant_from_the_punish_time() {
    let punish = Message::PunishNativeXmr { swap_id: SWAP_ID };
    for state in [funded(initialize_xmr()), xmr_authorized()] {
        let response = deliver(&state, &[signed(CLAIMANT)], punish.clone()).unwrap();
        assert_pays(&response, CLAIMANT, EscrowStatus::Claimed);
        assert_eq!(timestamps(&response), (Some(PUNISH_AT), None));
        assert_eq!(
            deliver(&state, &[signed(DEPOSITOR)], punish.clone()).unwrap_err(),
            EscrowError::MissingAuthorization
        );
    }
}

#[test]
fn xmr_refund_and_punishment_race_and_whichever_lands_first_ends_the_escrow() {
    // From P both are valid (ADR 0218); each leaves `Funded` or
    // `XmrClaimAuthorized`, so the one that lands first refuses the other.
    let refund_aggregate = witnessed_account_id(&XMR_REFUND_KEY);
    let refund = Message::RefundNativeXmr { swap_id: SWAP_ID };
    let punish = Message::PunishNativeXmr { swap_id: SWAP_ID };
    for state in [funded(initialize_xmr()), xmr_authorized()] {
        let punished = bytes_of(&deliver(&state, &[signed(CLAIMANT)], punish.clone()).unwrap());
        assert_eq!(
            deliver(&punished, &[signed(refund_aggregate)], refund.clone()).unwrap_err(),
            EscrowError::WrongStatus,
            "no refund once the punishment landed"
        );
        let refunded =
            bytes_of(&deliver(&state, &[signed(refund_aggregate)], refund.clone()).unwrap());
        assert_eq!(
            deliver(&refunded, &[signed(CLAIMANT)], punish.clone()).unwrap_err(),
            EscrowError::WrongStatus,
            "no punishment once the refund landed"
        );
    }
}

#[test]
fn xmr_initialization_rejects_aliased_authorities_and_invalid_windows() {
    let reject = |change: fn(&mut Message)| {
        let mut message = initialize_xmr();
        change(&mut message);
        let depositor = match &message {
            Message::InitializeNativeXmr { depositor, .. } => *depositor,
            _ => unreachable!(),
        };
        assert_eq!(
            deliver(&[], &[signed(depositor)], message).unwrap_err(),
            EscrowError::InvalidTerms
        );
    };
    reject(|message| {
        if let Message::InitializeNativeXmr { punish_at, .. } = message {
            *punish_at = REFUND_AT;
        }
    });
    reject(|message| {
        if let Message::InitializeNativeXmr {
            refund_aggregate_x_only_public_key,
            ..
        } = message
        {
            *refund_aggregate_x_only_public_key = XMR_CLAIM_KEY;
        }
    });
    reject(|message| {
        if let Message::InitializeNativeXmr { claimant, .. } = message {
            *claimant = DEPOSITOR;
        }
    });
    reject(|message| {
        if let Message::InitializeNativeXmr { claimant, .. } = message {
            *claimant = witnessed_account_id(&XMR_CLAIM_KEY);
        }
    });
    reject(|message| {
        if let Message::InitializeNativeXmr { depositor, .. } = message {
            *depositor = witnessed_account_id(&XMR_REFUND_KEY);
        }
    });
    reject(|message| {
        if let Message::InitializeNativeXmr {
            taker_dleq_transcript_commitment,
            ..
        } = message
        {
            *taker_dleq_transcript_commitment = [46; 32];
        }
    });
}

#[test]
fn a_witnessed_escrow_rejects_a_claimant_that_is_the_aggregate_account() {
    let mut message = initialize_witnessed();
    if let Message::InitializeNativeWitnessed { claimant, .. } = &mut message {
        *claimant = witnessed_account_id(&AGGREGATE_KEY);
    }
    assert_eq!(
        deliver(&[], &[signed(DEPOSITOR)], message).unwrap_err(),
        EscrowError::InvalidTerms
    );
}

#[test]
fn every_message_is_bound_to_the_swap_of_its_account() {
    let funded = funded(initialize_hashlock());
    let other = [12; 32];
    for message in [
        Message::FundNative { swap_id: other },
        Message::ClaimNative {
            swap_id: other,
            preimage: PREIMAGE,
        },
        Message::ClaimNativeWitnessed { swap_id: other },
        Message::RefundNative { swap_id: other },
        Message::AuthorizeNativeXmrClaim {
            swap_id: other,
            claim_partial: XMR_PARTIAL,
        },
        Message::ClaimNativeXmr { swap_id: other },
        Message::RefundNativeXmr { swap_id: other },
        Message::PunishNativeXmr { swap_id: other },
    ] {
        assert_eq!(
            deliver(&funded, &[signed(CLAIMANT)], message).unwrap_err(),
            EscrowError::AccountBinding
        );
    }
}

#[test]
fn a_state_of_another_version_or_shape_is_refused() {
    let mut state: EscrowState = borsh::from_slice(&funded(initialize_hashlock())).unwrap();
    state.version = ESCROW_STATE_VERSION - 1;
    let refund = Message::RefundNative { swap_id: SWAP_ID };
    assert_eq!(
        deliver(&borsh::to_vec(&state).unwrap(), &[], refund.clone()).unwrap_err(),
        EscrowError::UnsupportedVersion
    );
    assert_eq!(
        deliver(&[1, 2, 3], &[], refund.clone()).unwrap_err(),
        EscrowError::CorruptState
    );
    assert_eq!(
        deliver(&[], &[], refund).unwrap_err(),
        EscrowError::WrongStatus
    );
}

#[test]
fn the_message_wire_tags_are_pinned() {
    let tag = |message: &Message| borsh::to_vec(message).unwrap()[0];
    assert_eq!(tag(&initialize_hashlock()), 0);
    assert_eq!(tag(&initialize_witnessed()), 1);
    assert_eq!(tag(&Message::FundNative { swap_id: SWAP_ID }), 2);
    assert_eq!(
        tag(&Message::ClaimNative {
            swap_id: SWAP_ID,
            preimage: PREIMAGE
        }),
        3
    );
    assert_eq!(tag(&Message::ClaimNativeWitnessed { swap_id: SWAP_ID }), 4);
    assert_eq!(tag(&Message::RefundNative { swap_id: SWAP_ID }), 5);
    assert_eq!(tag(&initialize_xmr()), 6);
    assert_eq!(
        tag(&Message::AuthorizeNativeXmrClaim {
            swap_id: SWAP_ID,
            claim_partial: XMR_PARTIAL
        }),
        7
    );
    assert_eq!(tag(&Message::ClaimNativeXmr { swap_id: SWAP_ID }), 8);
    assert_eq!(tag(&Message::RefundNativeXmr { swap_id: SWAP_ID }), 9);
    assert_eq!(tag(&Message::PunishNativeXmr { swap_id: SWAP_ID }), 10);
}

#[test]
fn the_funded_state_encoding_is_pinned() {
    let bytes = funded(initialize_hashlock());
    let expected: Vec<u8> = [
        &[ESCROW_STATE_VERSION][..],
        &SWAP_ID,
        &TERMS,
        &[0],
        &digest(),
        DEPOSITOR.value(),
        CLAIMANT.value(),
        &AMOUNT.to_le_bytes(),
        &REFUND_AT.to_le_bytes(),
        &[1],
    ]
    .concat();
    assert_eq!(bytes, expected);
}

#[test]
#[should_panic(expected = "escrow: wrong preimage")]
fn the_guest_handler_panics_on_a_refusal() {
    let funded = funded(initialize_hashlock());
    let message = Message::ClaimNative {
        swap_id: SWAP_ID,
        preimage: [0; 32],
    };
    let input = ReceiveInput {
        receiver: Actor::new(escrow(), PROGRAM),
        from: None,
        grants: BTreeSet::from([signed(CLAIMANT)]),
        pre_state: ActorState::from(funded),
        message: borsh::to_vec(&message).unwrap(),
    };
    let _ = handle_message(&input, message);
}

#[test]
fn the_witnessed_fee_budget_is_the_declared_max_fee() {
    assert_eq!(max_fee_for(ESCROW_GAS_LIMIT), 6_531_072);
    assert_eq!(WITNESSED_FEE_BUDGET, max_fee_for(ESCROW_GAS_LIMIT));
}
