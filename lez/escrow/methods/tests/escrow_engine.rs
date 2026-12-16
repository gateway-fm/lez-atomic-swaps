//! The built escrow guest run by LEZ v0.4.1's own state machine.
//!
//! Every test submits real signed public transactions to
//! `V03State::transition_from_public_transaction` with the guest deployed at
//! a program account, so the native token, grants, program-derived authority,
//! admission and validity windows are the engine's, not a model of them.

use std::{borrow::Cow, collections::BTreeMap};

use lee::{
    AccountId, Actor, Authority, PrivateKey, PublicAccountEvidence, PublicKey, PublicTransaction,
    Signature, V03State,
    error::LeeError,
    program::Program,
    public_transaction::{Message as TxMessage, WitnessEntry, WitnessSet},
    signature::{PublicAccountSecret, Signer, public_account_id},
};
use lee_core::{account::Nonce, native_token, signing_key::KeyType};
use lez_escrow::{
    ClaimAuthority, ESCROW_GAS_LIMIT, EscrowState, EscrowStatus, Message, authorization_actor,
    escrow_account_id, escrow_seed, witnessed_account_id, witnessed_key_state,
    xmr_claim_partial_commitment,
};
use lez_escrow_methods::LEZ_ESCROW_ELF;
use sha2::{Digest as _, Sha256};

const PROGRAM: AccountId = AccountId::new([0xE5; 32]);
/// The zone the test chain's signatures are bound to (LEZ v0.4.1).
const ZONE: [u8; 32] = [0x5A; 32];
const SWAP_ID: [u8; 32] = [11; 32];
const PREIMAGE: [u8; 32] = [12; 32];
const TERMS: [u8; 32] = [13; 32];
const AMOUNT: u128 = 75;
const REFUND_AT: u64 = 1_000;
const PUNISH_AT: u64 = 2_000;
const DEPOSITOR_BALANCE: u128 = 200;
const CLAIMANT_BALANCE: u128 = 10;
const XMR_CONTEXT: [u8; 32] = [48; 32];
const XMR_PARTIAL: [u8; 32] = [49; 32];
const CLAIM_FEE_BUDGET: u128 = 9;
const REFUND_FEE_BUDGET: u128 = 8;
/// The engine's default budget for a public transaction without a fee.
const CYCLE_BUDGET: u64 = 32 * 1024 * 1024;

struct Party {
    secret: PublicAccountSecret,
}

impl Party {
    fn new(tag: u8) -> Self {
        Self {
            secret: PublicAccountSecret::new([tag; 32]),
        }
    }

    fn id(&self) -> AccountId {
        public_account_id(&self.secret)
    }

    fn signer(&self, nonce: u128) -> Signer {
        Signer::new(
            &self.secret,
            Nonce(nonce),
            KeyType::Schnorr,
            KeyType::Schnorr,
        )
    }
}

/// A BIP-340 key that is not derived from a LEZ account secret, as an
/// aggregate (MuSig2 or adaptor) key is not.
struct WitnessKey {
    private: PrivateKey,
}

impl WitnessKey {
    fn new(tag: u8) -> Self {
        Self {
            private: PrivateKey::try_new([tag; 32]).unwrap(),
        }
    }

    fn x_only(&self) -> [u8; 32] {
        *PublicKey::new_from_private_key(&self.private).value()
    }

    fn id(&self) -> AccountId {
        witnessed_account_id(&self.x_only())
    }

    /// Signs as the account's nonce-0 key and rotates to the same key.
    fn witness(&self, message: &TxMessage) -> WitnessSet {
        let key_state = witnessed_key_state(&self.x_only());
        let digest = message.message_with_keys(&ZONE, &[key_state]);
        witness_from_signature(
            &self.x_only(),
            &Signature::new(&self.private, &digest).value,
        )
    }
}

fn witness_from_signature(x_only: &[u8; 32], signature: &[u8; 64]) -> WitnessSet {
    let key_state = witnessed_key_state(x_only);
    let mut auth_data = borsh::to_vec(&key_state).unwrap();
    auth_data.extend_from_slice(signature);
    auth_data.extend_from_slice(x_only);
    WitnessSet::from_raw_parts(vec![WitnessEntry {
        auth_data,
        next: key_state,
    }])
}

struct World {
    state: V03State,
    depositor: Party,
    claimant: Party,
    stranger: Party,
    /// Executor cycles of each successful transaction, in order.
    cycles: Vec<u64>,
}

fn escrow() -> AccountId {
    escrow_account_id(&PROGRAM, &SWAP_ID)
}

fn escrow_actor() -> Actor {
    Actor::new(escrow(), PROGRAM)
}

fn escrow_evidence() -> Vec<PublicAccountEvidence> {
    vec![PublicAccountEvidence::Pda {
        program: PROGRAM,
        seed: escrow_seed(&SWAP_ID),
    }]
}

impl World {
    fn new() -> Self {
        let depositor = Party::new(1);
        let claimant = Party::new(2);
        let stranger = Party::new(3);
        let program = Program::new(Cow::Borrowed(LEZ_ESCROW_ELF)).unwrap();
        let state = V03State::new()
            .with_zone(ZONE)
            .with_programs_at([(PROGRAM, program, true)])
            .with_public_account_balances([
                (depositor.id(), DEPOSITOR_BALANCE),
                (claimant.id(), CLAIMANT_BALANCE),
                (stranger.id(), 50),
            ]);
        Self {
            state,
            depositor,
            claimant,
            stranger,
            cycles: Vec::new(),
        }
    }

    fn nonce(&self, account_id: AccountId) -> u128 {
        self.state.get_account_by_id(account_id).nonce.0
    }

    fn balance(&self, account_id: AccountId) -> u128 {
        self.state
            .get_account_by_id(account_id)
            .data
            .native_balance()
            .unwrap()
    }

    fn escrow_state(&self) -> Option<EscrowState> {
        let account = self.state.get_account_by_id(escrow());
        let bytes = account.data.actor_state(PROGRAM);
        (!bytes.is_empty()).then(|| borsh::from_slice(bytes).unwrap())
    }

    fn status(&self) -> EscrowStatus {
        self.escrow_state().expect("an escrow state").status
    }

    /// Sends `message` to the escrow actor, signed by `party` at its current
    /// nonce, declaring `actors`.
    fn send(
        &mut self,
        party: &Party,
        actors: Vec<(Actor, Authority)>,
        message: &Message,
        timestamp: u64,
    ) -> Result<(), LeeError> {
        let nonce = self.nonce(party.id());
        let tx_message = TxMessage::new(
            escrow_actor(),
            borsh::to_vec(message).unwrap(),
            actors,
            BTreeMap::from([(party.id(), Nonce(nonce))]),
            None,
            [escrow_evidence(), self.aggregate_evidence()].concat(),
        );
        let witness = WitnessSet::sign(&tx_message, &ZONE, &[party.signer(nonce)]);
        self.submit(PublicTransaction::new(tx_message, witness), timestamp)
    }

    /// The x-only keys of the escrow's aggregate accounts, from its state.
    fn aggregate_keys(&self) -> Vec<[u8; 32]> {
        match self.escrow_state().map(|state| state.claim_authority) {
            Some(ClaimAuthority::AggregateWitness {
                x_only_public_key, ..
            }) => vec![x_only_public_key],
            Some(ClaimAuthority::XmrDualAdaptor {
                claim_aggregate_x_only_public_key,
                refund_aggregate_x_only_public_key,
                ..
            }) => vec![
                claim_aggregate_x_only_public_key,
                refund_aggregate_x_only_public_key,
            ],
            _ => Vec::new(),
        }
    }

    /// Admission evidence for the aggregate accounts, which exist on chain
    /// only once funding credits them.
    fn aggregate_evidence(&self) -> Vec<PublicAccountEvidence> {
        self.aggregate_keys()
            .iter()
            .map(|key| PublicAccountEvidence::Key(witnessed_key_state(key)))
            .collect()
    }

    fn submit(&mut self, tx: PublicTransaction, timestamp: u64) -> Result<(), LeeError> {
        let (_diff, charge) = lee::ValidatedStateDiff::from_public_transaction_with_cycle_budget(
            &tx,
            &self.state,
            1,
            timestamp,
            CYCLE_BUDGET,
        )?;
        self.cycles.push(charge.cycles);
        let bytes = borsh::to_vec(&tx).unwrap().len() as u64;
        assert!(
            bytes <= lez_escrow::ESCROW_TRANSACTION_BYTES_BOUND,
            "a {bytes}-byte transaction exceeds the bound the declared max_fee covers"
        );
        self.state
            .transition_from_public_transaction(&tx, 1, timestamp)
            .map(|_events| ())
    }

    fn last_cycles(&self) -> u64 {
        *self.cycles.last().expect("a successful transaction")
    }

    fn initialize(&mut self, message: &Message) -> Result<(), LeeError> {
        let depositor = Party::new(1);
        self.send(
            &depositor,
            vec![
                (escrow_actor(), Authority::None),
                (
                    authorization_actor(depositor.id(), PROGRAM),
                    Authority::Signer,
                ),
            ],
            message,
            0,
        )
    }

    fn fund(&mut self) -> Result<(), LeeError> {
        let depositor = Party::new(1);
        let mut actors = vec![
            (escrow_actor(), Authority::None),
            (Actor::native_balance(depositor.id()), Authority::Signer),
            (Actor::native_balance(escrow()), Authority::None),
        ];
        actors.extend(self.aggregate_keys().iter().map(|key| {
            (
                Actor::native_balance(witnessed_account_id(key)),
                Authority::None,
            )
        }));
        self.send(
            &depositor,
            actors,
            &Message::FundNative { swap_id: SWAP_ID },
            0,
        )
    }

    /// Actors of an ending signed by `signer` that pays `recipient`.
    fn ending_actors(signer: AccountId, recipient: AccountId) -> Vec<(Actor, Authority)> {
        vec![
            (escrow_actor(), Authority::None),
            (authorization_actor(signer, PROGRAM), Authority::Signer),
            (Actor::native_balance(escrow()), Authority::None),
            (Actor::native_balance(recipient), Authority::None),
        ]
    }

    fn claim_with_preimage(&mut self, preimage: [u8; 32], timestamp: u64) -> Result<(), LeeError> {
        let claimant = Party::new(2);
        self.send(
            &claimant,
            Self::ending_actors(claimant.id(), claimant.id()),
            &Message::ClaimNative {
                swap_id: SWAP_ID,
                preimage,
            },
            timestamp,
        )
    }

    fn refund(&mut self, timestamp: u64) -> Result<(), LeeError> {
        let stranger = Party::new(3);
        let depositor = self.depositor.id();
        self.send(
            &stranger,
            Self::ending_actors(stranger.id(), depositor),
            &Message::RefundNative { swap_id: SWAP_ID },
            timestamp,
        )
    }

    /// An ending signed only by an aggregate key at nonce 0.
    fn witnessed_message(key: &WitnessKey, recipient: AccountId, message: &Message) -> TxMessage {
        let mut evidence = escrow_evidence();
        evidence.push(PublicAccountEvidence::Key(witnessed_key_state(
            &key.x_only(),
        )));
        TxMessage::new(
            escrow_actor(),
            borsh::to_vec(message).unwrap(),
            Self::ending_actors(key.id(), recipient),
            BTreeMap::from([(key.id(), Nonce(0))]),
            None,
            evidence,
        )
    }

    fn send_witnessed(
        &mut self,
        key: &WitnessKey,
        recipient: AccountId,
        message: &Message,
        timestamp: u64,
    ) -> Result<(), LeeError> {
        let tx_message = Self::witnessed_message(key, recipient, message);
        let witness = key.witness(&tx_message);
        self.submit(PublicTransaction::new(tx_message, witness), timestamp)
    }
}

fn hashlock() -> Message {
    Message::InitializeNative {
        swap_id: SWAP_ID,
        terms_hash: TERMS,
        secret_digest: Sha256::digest(PREIMAGE).into(),
        depositor: Party::new(1).id(),
        claimant: Party::new(2).id(),
        amount: AMOUNT,
        refund_at: REFUND_AT,
    }
}

fn witnessed(key: &WitnessKey) -> Message {
    Message::InitializeNativeWitnessed {
        swap_id: SWAP_ID,
        terms_hash: TERMS,
        aggregate_x_only_public_key: key.x_only(),
        depositor: Party::new(1).id(),
        claimant: Party::new(2).id(),
        amount: AMOUNT,
        refund_at: REFUND_AT,
        claim_fee_budget: CLAIM_FEE_BUDGET,
    }
}

fn xmr(claim: &WitnessKey, refund: &WitnessKey) -> Message {
    Message::InitializeNativeXmr {
        swap_id: SWAP_ID,
        terms_hash: TERMS,
        claim_aggregate_x_only_public_key: claim.x_only(),
        refund_aggregate_x_only_public_key: refund.x_only(),
        maker_dleq_transcript_commitment: [46; 32],
        taker_dleq_transcript_commitment: [47; 32],
        claim_partial_context_binding: XMR_CONTEXT,
        claim_partial_commitment: xmr_claim_partial_commitment(XMR_CONTEXT, XMR_PARTIAL),
        depositor: Party::new(1).id(),
        claimant: Party::new(2).id(),
        amount: AMOUNT,
        refund_at: REFUND_AT,
        punish_at: PUNISH_AT,
        claim_fee_budget: CLAIM_FEE_BUDGET,
        refund_fee_budget: REFUND_FEE_BUDGET,
    }
}

fn funded(initialize: &Message) -> World {
    let mut world = World::new();
    world.initialize(initialize).unwrap();
    world.fund().unwrap();
    world
}

#[test]
fn the_aggregate_account_mapping_is_lees() {
    let key = WitnessKey::new(9);
    let public_key = PublicKey::new_from_private_key(&key.private);
    let lee_state = <lee::signature::Schnorr as lee::signature::KeyScheme>::key_state(&public_key);
    assert_eq!(witnessed_key_state(&key.x_only()), lee_state);
    assert_eq!(
        Some(witnessed_account_id(&key.x_only())),
        AccountId::for_initial_key(&lee_state)
    );
}

#[test]
fn a_hashlock_swap_funds_and_claims_through_the_native_token() {
    let mut world = World::new();
    assert_eq!(world.escrow_state(), None);

    world.initialize(&hashlock()).unwrap();
    assert_eq!(world.status(), EscrowStatus::Empty);
    assert_eq!(world.balance(escrow()), 0);

    world.fund().unwrap();
    assert_eq!(world.status(), EscrowStatus::Funded);
    assert_eq!(world.balance(escrow()), AMOUNT);
    assert_eq!(
        world.balance(world.depositor.id()),
        DEPOSITOR_BALANCE - AMOUNT
    );

    world.claim_with_preimage(PREIMAGE, REFUND_AT - 1).unwrap();
    assert_eq!(world.status(), EscrowStatus::Claimed);
    assert_eq!(world.balance(escrow()), 0);
    assert_eq!(
        world.balance(world.claimant.id()),
        CLAIMANT_BALANCE + AMOUNT
    );
    assert_eq!(
        world.escrow_state().unwrap().claim_authority,
        ClaimAuthority::Sha256Preimage {
            secret_digest: Sha256::digest(PREIMAGE).into()
        }
    );
}

#[test]
fn the_refund_time_separates_claim_from_refund() {
    let mut world = funded(&hashlock());

    assert!(matches!(
        world.refund(REFUND_AT - 1),
        Err(LeeError::OutOfValidityWindow)
    ));
    assert!(matches!(
        world.claim_with_preimage(PREIMAGE, REFUND_AT),
        Err(LeeError::OutOfValidityWindow)
    ));
    assert_eq!(world.status(), EscrowStatus::Funded);
    assert_eq!(world.balance(escrow()), AMOUNT);

    world.refund(REFUND_AT).unwrap();
    assert_eq!(world.status(), EscrowStatus::Refunded);
    assert_eq!(world.balance(escrow()), 0);
    assert_eq!(world.balance(world.depositor.id()), DEPOSITOR_BALANCE);

    assert!(world.claim_with_preimage(PREIMAGE, REFUND_AT - 1).is_err());
    assert!(world.refund(REFUND_AT).is_err());
    assert_eq!(world.balance(world.claimant.id()), CLAIMANT_BALANCE);
}

#[test]
fn funding_is_atomic_with_its_transfer() {
    let mut world = World::new();
    let mut terms = hashlock();
    if let Message::InitializeNative { amount, .. } = &mut terms {
        *amount = DEPOSITOR_BALANCE + 1;
    }
    world.initialize(&terms).unwrap();

    assert!(world.fund().is_err());
    assert_eq!(world.status(), EscrowStatus::Empty);
    assert_eq!(world.balance(escrow()), 0);
    assert_eq!(world.balance(world.depositor.id()), DEPOSITOR_BALANCE);
}

#[test]
fn funding_needs_the_depositors_signature_over_its_balance() {
    let mut world = World::new();
    world.initialize(&hashlock()).unwrap();
    let depositor = world.depositor.id();

    // Signed by the depositor, but for the escrow program only.
    let own = Party::new(1);
    let without_balance_grant = world.send(
        &own,
        vec![
            (escrow_actor(), Authority::None),
            (authorization_actor(depositor, PROGRAM), Authority::Signer),
            (Actor::native_balance(depositor), Authority::None),
            (Actor::native_balance(escrow()), Authority::None),
        ],
        &Message::FundNative { swap_id: SWAP_ID },
        0,
    );
    assert!(without_balance_grant.is_err());

    // Signed by someone else.
    let stranger = Party::new(3);
    let by_stranger = world.send(
        &stranger,
        vec![
            (escrow_actor(), Authority::None),
            (Actor::native_balance(stranger.id()), Authority::Signer),
            (Actor::native_balance(depositor), Authority::None),
            (Actor::native_balance(escrow()), Authority::None),
        ],
        &Message::FundNative { swap_id: SWAP_ID },
        0,
    );
    assert!(by_stranger.is_err());

    assert_eq!(world.status(), EscrowStatus::Empty);
    assert_eq!(world.balance(depositor), DEPOSITOR_BALANCE);
    assert_eq!(world.balance(world.stranger.id()), 50);
}

#[test]
fn only_the_escrow_program_moves_the_custody() {
    let mut world = funded(&hashlock());
    let stranger = Party::new(3);
    let nonce = world.nonce(stranger.id());
    let steal = TxMessage::new(
        Actor::native_balance(escrow()),
        borsh::to_vec(&native_token::Message::Transfer {
            to: stranger.id(),
            amount: AMOUNT,
        })
        .unwrap(),
        vec![
            (Actor::native_balance(escrow()), Authority::None),
            (Actor::native_balance(stranger.id()), Authority::Signer),
        ],
        BTreeMap::from([(stranger.id(), Nonce(nonce))]),
        None,
        Vec::new(),
    );
    let witness = WitnessSet::sign(&steal, &ZONE, &[stranger.signer(nonce)]);
    assert!(
        world
            .submit(PublicTransaction::new(steal, witness), 0)
            .is_err()
    );
    assert_eq!(world.balance(escrow()), AMOUNT);
}

#[test]
fn a_claim_with_a_wrong_preimage_or_signer_moves_nothing() {
    let mut world = funded(&hashlock());
    assert!(world.claim_with_preimage([0; 32], 0).is_err());

    let stranger = Party::new(3);
    let claimant = world.claimant.id();
    let by_stranger = world.send(
        &stranger,
        World::ending_actors(stranger.id(), claimant),
        &Message::ClaimNative {
            swap_id: SWAP_ID,
            preimage: PREIMAGE,
        },
        0,
    );
    assert!(by_stranger.is_err());
    assert_eq!(world.status(), EscrowStatus::Funded);
    assert_eq!(world.balance(escrow()), AMOUNT);
}

#[test]
fn a_third_party_credit_neither_blocks_the_swap_nor_leaves_with_it() {
    let mut world = World::new();
    let stranger = Party::new(3);
    let credit = |world: &mut World, amount: u128| {
        let nonce = world.nonce(stranger.id());
        let message = TxMessage::new(
            Actor::native_balance(stranger.id()),
            borsh::to_vec(&native_token::Message::Transfer {
                to: escrow(),
                amount,
            })
            .unwrap(),
            vec![
                (Actor::native_balance(stranger.id()), Authority::Signer),
                (Actor::native_balance(escrow()), Authority::None),
            ],
            BTreeMap::from([(stranger.id(), Nonce(nonce))]),
            None,
            escrow_evidence(),
        );
        let witness = WitnessSet::sign(&message, &ZONE, &[stranger.signer(nonce)]);
        world
            .submit(PublicTransaction::new(message, witness), 0)
            .unwrap();
    };

    // Before the escrow exists, between its steps, and after funding.
    credit(&mut world, 3);
    world.initialize(&hashlock()).unwrap();
    credit(&mut world, 4);
    world.fund().unwrap();
    credit(&mut world, 5);
    assert_eq!(world.balance(escrow()), AMOUNT + 12);

    world.claim_with_preimage(PREIMAGE, 0).unwrap();
    assert_eq!(world.status(), EscrowStatus::Claimed);
    assert_eq!(
        world.balance(world.claimant.id()),
        CLAIMANT_BALANCE + AMOUNT
    );
    assert_eq!(world.balance(escrow()), 12);
}

#[test]
fn a_funding_that_does_not_declare_the_custody_balance_is_refused() {
    let mut world = World::new();
    world.initialize(&hashlock()).unwrap();
    let depositor = Party::new(1);
    let undeclared = world.send(
        &depositor,
        vec![
            (escrow_actor(), Authority::None),
            (Actor::native_balance(depositor.id()), Authority::Signer),
        ],
        &Message::FundNative { swap_id: SWAP_ID },
        0,
    );
    assert!(undeclared.is_err());
    assert_eq!(world.status(), EscrowStatus::Empty);
    assert_eq!(world.balance(depositor.id()), DEPOSITOR_BALANCE);
}

#[test]
fn a_witnessed_claim_is_one_aggregate_signature_at_nonce_zero() {
    let key = WitnessKey::new(21);
    let mut world = funded(&witnessed(&key));
    let claimant = world.claimant.id();
    let claim = Message::ClaimNativeWitnessed { swap_id: SWAP_ID };
    // Funding paid the aggregate account's fee budget from the depositor.
    assert_eq!(world.balance(key.id()), CLAIM_FEE_BUDGET);
    assert_eq!(
        world.balance(world.depositor.id()),
        DEPOSITOR_BALANCE - AMOUNT - CLAIM_FEE_BUDGET
    );

    // Another key cannot stand in for the aggregate account.
    let other = WitnessKey::new(22);
    assert!(world.send_witnessed(&other, claimant, &claim, 0).is_err());
    // Nor can the claimant alone.
    let own = Party::new(2);
    assert!(
        world
            .send(&own, World::ending_actors(own.id(), claimant), &claim, 0)
            .is_err()
    );
    assert_eq!(world.status(), EscrowStatus::Funded);

    // A signature over other message bytes does not authorize this claim.
    let message = World::witnessed_message(&key, claimant, &claim);
    let other_message = World::witnessed_message(&key, world.stranger.id(), &claim);
    let forged = PublicTransaction::new(message, key.witness(&other_message));
    assert!(world.submit(forged, 0).is_err());

    assert!(matches!(
        world.send_witnessed(&key, claimant, &claim, REFUND_AT),
        Err(LeeError::OutOfValidityWindow)
    ));
    world
        .send_witnessed(&key, claimant, &claim, REFUND_AT - 1)
        .unwrap();
    assert_eq!(world.status(), EscrowStatus::Claimed);
    assert_eq!(world.balance(claimant), CLAIMANT_BALANCE + AMOUNT);
    assert_eq!(world.balance(escrow()), 0);
    assert_eq!(world.nonce(key.id()), 1);
}

#[test]
fn a_musig2_aggregate_signature_claims() {
    use musig2::{
        CompactSignature, FirstRound, KeyAggContext, SecNonceSpices,
        secp::{Point, Scalar},
    };

    let secrets = [
        Scalar::from_slice(&[31; 32]).unwrap(),
        Scalar::from_slice(&[32; 32]).unwrap(),
    ];
    let context = KeyAggContext::new(secrets.map(|secret| secret.base_point_mul())).unwrap();
    let aggregate: Point = context.aggregated_pubkey();
    let x_only = aggregate.serialize_xonly();
    let aggregate_account = witnessed_account_id(&x_only);

    let mut world = World::new();
    world
        .initialize(&Message::InitializeNativeWitnessed {
            swap_id: SWAP_ID,
            terms_hash: TERMS,
            aggregate_x_only_public_key: x_only,
            depositor: world.depositor.id(),
            claimant: world.claimant.id(),
            amount: AMOUNT,
            refund_at: REFUND_AT,
            claim_fee_budget: CLAIM_FEE_BUDGET,
        })
        .unwrap();
    world.fund().unwrap();
    assert_eq!(world.balance(aggregate_account), CLAIM_FEE_BUDGET);

    let claimant = world.claimant.id();
    let key_state = witnessed_key_state(&x_only);
    let tx_message = TxMessage::new(
        escrow_actor(),
        borsh::to_vec(&Message::ClaimNativeWitnessed { swap_id: SWAP_ID }).unwrap(),
        World::ending_actors(aggregate_account, claimant),
        BTreeMap::from([(aggregate_account, Nonce(0))]),
        None,
        vec![
            escrow_evidence().remove(0),
            PublicAccountEvidence::Key(key_state),
        ],
    );
    // The value both parties sign is fixed by the message bytes and the key
    // the aggregate account rotates to, both known before either chain locks.
    let digest = tx_message.message_with_keys(&ZONE, &[key_state]);

    let mut first: Vec<FirstRound> = secrets
        .iter()
        .enumerate()
        .map(|(index, secret)| {
            let spices = SecNonceSpices::new()
                .with_seckey(*secret)
                .with_message(&digest);
            FirstRound::new(context.clone(), [0x71 + index as u8; 32], index, spices).unwrap()
        })
        .collect();
    let nonces: Vec<_> = first.iter().map(FirstRound::our_public_nonce).collect();
    first[0].receive_nonce(1, nonces[1].clone()).unwrap();
    first[1].receive_nonce(0, nonces[0].clone()).unwrap();
    let mut second: Vec<_> = first
        .into_iter()
        .zip(secrets)
        .map(|(round, secret)| round.finalize(secret, digest).unwrap())
        .collect();
    let partials: Vec<musig2::PartialSignature> =
        second.iter().map(|round| round.our_signature()).collect();
    second[0].receive_signature(1, partials[1]).unwrap();
    let compact: CompactSignature = second.remove(0).finalize().unwrap();
    let signature: [u8; 64] = compact.serialize();

    world
        .submit(
            PublicTransaction::new(tx_message, witness_from_signature(&x_only, &signature)),
            0,
        )
        .unwrap();
    assert_eq!(world.status(), EscrowStatus::Claimed);
    assert_eq!(world.balance(claimant), CLAIMANT_BALANCE + AMOUNT);
}

#[test]
fn an_xmr_escrow_claims_only_after_the_partial_and_refunds_from_the_refund_time() {
    let claim_key = WitnessKey::new(23);
    let refund_key = WitnessKey::new(24);
    let claim = Message::ClaimNativeXmr { swap_id: SWAP_ID };
    let refund = Message::RefundNativeXmr { swap_id: SWAP_ID };

    // Claim path.
    let mut world = funded(&xmr(&claim_key, &refund_key));
    let (depositor, claimant) = (world.depositor.id(), world.claimant.id());
    assert_eq!(world.balance(claim_key.id()), CLAIM_FEE_BUDGET);
    assert_eq!(world.balance(refund_key.id()), REFUND_FEE_BUDGET);
    assert!(
        world
            .send_witnessed(&claim_key, claimant, &claim, 0)
            .is_err()
    );
    let own = Party::new(1);
    world
        .send(
            &own,
            vec![
                (escrow_actor(), Authority::None),
                (authorization_actor(depositor, PROGRAM), Authority::Signer),
            ],
            &Message::AuthorizeNativeXmrClaim {
                swap_id: SWAP_ID,
                claim_partial: XMR_PARTIAL,
            },
            0,
        )
        .unwrap();
    assert_eq!(world.status(), EscrowStatus::XmrClaimAuthorized);
    world
        .send_witnessed(&claim_key, claimant, &claim, 0)
        .unwrap();
    assert_eq!(world.status(), EscrowStatus::Claimed);
    assert_eq!(world.balance(claimant), CLAIMANT_BALANCE + AMOUNT);

    // Refund path: open from refund_at with no end (ADR 0218), signed by the
    // refund aggregate.
    let mut world = funded(&xmr(&claim_key, &refund_key));
    let mut early = funded(&xmr(&claim_key, &refund_key));
    assert!(matches!(
        early.send_witnessed(&refund_key, depositor, &refund, REFUND_AT - 1),
        Err(LeeError::OutOfValidityWindow)
    ));
    let mut late = funded(&xmr(&claim_key, &refund_key));
    late.send_witnessed(&refund_key, depositor, &refund, PUNISH_AT)
        .unwrap();
    assert_eq!(late.status(), EscrowStatus::Refunded);
    assert!(
        world
            .send_witnessed(&claim_key, depositor, &refund, REFUND_AT)
            .is_err()
    );
    world
        .send_witnessed(&refund_key, depositor, &refund, REFUND_AT)
        .unwrap();
    assert_eq!(world.status(), EscrowStatus::Refunded);
    assert_eq!(
        world.balance(depositor),
        DEPOSITOR_BALANCE - CLAIM_FEE_BUDGET - REFUND_FEE_BUDGET
    );

    // Punishment: the claimant alone, from punish_at.
    let mut world = funded(&xmr(&claim_key, &refund_key));
    let punish = Message::PunishNativeXmr { swap_id: SWAP_ID };
    let own = Party::new(2);
    let actors = World::ending_actors(claimant, claimant);
    assert!(matches!(
        world.send(&own, actors.clone(), &punish, PUNISH_AT - 1),
        Err(LeeError::OutOfValidityWindow)
    ));
    world.send(&own, actors, &punish, PUNISH_AT).unwrap();
    assert_eq!(world.status(), EscrowStatus::Claimed);
    assert_eq!(world.balance(claimant), CLAIMANT_BALANCE + AMOUNT);
}

#[test]
fn an_escrow_of_one_deployment_is_not_an_escrow_of_another() {
    // The same guest at a second address derives a different escrow account
    // for the same swap id, and refuses messages on the first one's account.
    let other_program = AccountId::new([0xE6; 32]);
    let program = Program::new(Cow::Borrowed(LEZ_ESCROW_ELF)).unwrap();
    let mut world = World::new();
    world.state = V03State::new()
        .with_zone(ZONE)
        .with_programs_at([
            (PROGRAM, program.clone(), true),
            (other_program, program, true),
        ])
        .with_public_account_balances([(world.depositor.id(), DEPOSITOR_BALANCE)]);
    assert_ne!(escrow(), escrow_account_id(&other_program, &SWAP_ID));

    let depositor = Party::new(1);
    let nonce = world.nonce(depositor.id());
    let on_wrong_account = TxMessage::new(
        Actor::new(escrow(), other_program),
        borsh::to_vec(&hashlock()).unwrap(),
        vec![
            (Actor::new(escrow(), other_program), Authority::None),
            (
                authorization_actor(depositor.id(), other_program),
                Authority::Signer,
            ),
        ],
        BTreeMap::from([(depositor.id(), Nonce(nonce))]),
        None,
        escrow_evidence(),
    );
    let witness = WitnessSet::sign(&on_wrong_account, &ZONE, &[depositor.signer(nonce)]);
    assert!(
        world
            .submit(PublicTransaction::new(on_wrong_account, witness), 0)
            .is_err()
    );
}

/// Executor cycles of every escrow message, as the sequencer meters them for
/// the execution fee. `docs/lez-compute-units.md` records the printed table:
/// run with `--nocapture`.
#[test]
fn every_escrow_message_fits_the_declared_gas_limit() {
    let mut rows: Vec<(&str, u64)> = Vec::new();

    let mut world = World::new();
    world.initialize(&hashlock()).unwrap();
    rows.push(("InitializeNative", world.last_cycles()));
    world.fund().unwrap();
    rows.push(("FundNative", world.last_cycles()));
    world.claim_with_preimage(PREIMAGE, 0).unwrap();
    rows.push(("ClaimNative", world.last_cycles()));

    let mut world = funded(&hashlock());
    world.refund(REFUND_AT).unwrap();
    rows.push(("RefundNative", world.last_cycles()));

    let key = WitnessKey::new(21);
    let mut world = World::new();
    world.initialize(&witnessed(&key)).unwrap();
    rows.push(("InitializeNativeWitnessed", world.last_cycles()));
    world.fund().unwrap();
    let claimant = world.claimant.id();
    world
        .send_witnessed(
            &key,
            claimant,
            &Message::ClaimNativeWitnessed { swap_id: SWAP_ID },
            0,
        )
        .unwrap();
    rows.push(("ClaimNativeWitnessed", world.last_cycles()));

    let (claim_key, refund_key) = (WitnessKey::new(23), WitnessKey::new(24));
    let mut world = World::new();
    world.initialize(&xmr(&claim_key, &refund_key)).unwrap();
    rows.push(("InitializeNativeXmr", world.last_cycles()));
    world.fund().unwrap();
    let (depositor, claimant) = (world.depositor.id(), world.claimant.id());
    let own = Party::new(1);
    world
        .send(
            &own,
            vec![
                (escrow_actor(), Authority::None),
                (authorization_actor(depositor, PROGRAM), Authority::Signer),
            ],
            &Message::AuthorizeNativeXmrClaim {
                swap_id: SWAP_ID,
                claim_partial: XMR_PARTIAL,
            },
            0,
        )
        .unwrap();
    rows.push(("AuthorizeNativeXmrClaim", world.last_cycles()));
    world
        .send_witnessed(
            &claim_key,
            claimant,
            &Message::ClaimNativeXmr { swap_id: SWAP_ID },
            0,
        )
        .unwrap();
    rows.push(("ClaimNativeXmr", world.last_cycles()));

    let mut world = funded(&xmr(&claim_key, &refund_key));
    world
        .send_witnessed(
            &refund_key,
            depositor,
            &Message::RefundNativeXmr { swap_id: SWAP_ID },
            REFUND_AT,
        )
        .unwrap();
    rows.push(("RefundNativeXmr", world.last_cycles()));

    let mut world = funded(&xmr(&claim_key, &refund_key));
    let own = Party::new(2);
    world
        .send(
            &own,
            World::ending_actors(claimant, claimant),
            &Message::PunishNativeXmr { swap_id: SWAP_ID },
            PUNISH_AT,
        )
        .unwrap();
    rows.push(("PunishNativeXmr", world.last_cycles()));

    println!("| Message | Executor cycles |");
    println!("|---|---|");
    for (name, cycles) in &rows {
        println!("| `{name}` | {cycles} |");
        assert!(*cycles > 0, "{name} ran no guest cycles");
        assert!(
            *cycles <= ESCROW_GAS_LIMIT,
            "{name} used {cycles} cycles, over the declared gas limit"
        );
    }
    assert_eq!(rows.len(), 11, "one row per escrow message");
}

#[test]
fn a_signature_for_another_zone_is_refused() {
    // The same signed hashlock initialisation, made for a chain with another
    // zone (another channel or genesis), does not authorise anything here.
    let mut world = World::new();
    let depositor = Party::new(1);
    let tx_message = TxMessage::new(
        escrow_actor(),
        borsh::to_vec(&hashlock()).unwrap(),
        vec![
            (escrow_actor(), Authority::None),
            (
                authorization_actor(depositor.id(), PROGRAM),
                Authority::Signer,
            ),
        ],
        BTreeMap::from([(depositor.id(), Nonce(0))]),
        None,
        escrow_evidence(),
    );
    let other_zone = [0xA5; 32];
    let witness = WitnessSet::sign(&tx_message, &other_zone, &[depositor.signer(0)]);
    assert!(
        world
            .submit(PublicTransaction::new(tx_message.clone(), witness), 0)
            .is_err()
    );
    assert_eq!(world.escrow_state(), None);

    let witness = WitnessSet::sign(&tx_message, &ZONE, &[depositor.signer(0)]);
    world
        .submit(PublicTransaction::new(tx_message, witness), 0)
        .unwrap();
    assert_eq!(world.status(), EscrowStatus::Empty);
}
