//! `XmrReferenceRoleActor` as the SDK facade's `XmrRoleActorPort`: both
//! roles through a completed and a refunded swap, restarts, replays, the
//! recovery without the adaptor journal, and what the actor refuses. The
//! LEZ escrow is the examples' model; the Monero leg is off.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

use lez_xmr_swap_sdk::{
    ActiveXmrSwap, XmrLifecycleCommandV1, XmrLifecyclePhaseV1, XmrNegotiationCandidateV1,
    XmrNegotiationEnvelopeV1, XmrRoleActorPort, XmrRoleV1,
};
use sha2::{Digest as _, Sha256};
use xmr_reference_actor::{
    XMR_ADAPTOR_JOURNAL_FILE, XmrMoneroChainView, XmrReferenceRoleActor, XmrReservationTerms,
};
use zeroize::Zeroizing;

#[path = "../examples/support/model_chains.rs"]
#[allow(dead_code)]
mod model_chains;
#[path = "../examples/support/model_escrow.rs"]
#[allow(dead_code)]
mod model_escrow;
#[path = "../examples/support/take.rs"]
#[allow(dead_code)]
mod take;

use model_chains::{ExampleChains, Ledger, Monero};

const ANCHOR_S: u64 = 1_900_000_000;

fn at_ms(offset_s: u64) -> u64 {
    (ANCHOR_S + offset_s) * 1_000
}

type Actor = XmrReferenceRoleActor<ExampleChains>;

struct Swap {
    _directory: tempfile::TempDir,
    root: PathBuf,
    ledger: Arc<Ledger>,
    candidate: XmrNegotiationCandidateV1,
}

impl Swap {
    /// R1 to R6 between new role roots; the negotiation envelope both roles
    /// receive.
    fn taken(index: u8) -> Self {
        let directory = tempfile::TempDir::new().unwrap();
        let root = fs::canonicalize(directory.path()).unwrap();
        let config = take::role_config(&root.join("config")).unwrap();
        let swap_id: [u8; 32] =
            Sha256::digest([b"lifecycle-port-test\0".as_slice(), &[index]].concat()).into();
        let name = hex::encode(swap_id);
        let taken = take::take(
            &config,
            &XmrReservationTerms {
                swap_id,
                amount_piconero: 100_000_000_000,
                lez_amount: 250,
            },
            &Zeroizing::new([7; 32]),
            XmrMoneroChainView {
                genesis: [0x4d; 32],
                tip_height: 0,
            },
            ANCHOR_S,
            &take::private_dir(&root.join("maker")).unwrap().join(&name),
            &take::private_dir(&root.join("taker")).unwrap().join(&name),
        )
        .unwrap();
        let envelope =
            XmrNegotiationEnvelopeV1::new(taken.agreement_wire, taken.activation_wire).unwrap();
        let candidate = XmrNegotiationEnvelopeV1::from_wire(envelope.exact_bytes())
            .unwrap()
            .candidate()
            .unwrap();
        Self {
            _directory: directory,
            root,
            ledger: Ledger::new(at_ms(0), Monero::Off),
            candidate,
        }
    }

    /// A new actor instance, as after a restart.
    fn actor(&self, role: XmrRoleV1) -> Actor {
        let (swaps, account) = match role {
            XmrRoleV1::Maker => ("maker", take::MAKER_ACCOUNT),
            XmrRoleV1::Taker => ("taker", take::TAKER_ACCOUNT),
        };
        XmrReferenceRoleActor::new(
            role,
            self.root.join(swaps),
            Arc::new(ExampleChains::new(account, Arc::clone(&self.ledger))),
        )
    }

    fn sdk(&self, role: XmrRoleV1) -> lez_xmr_swap_sdk::XmrPairSdk<(), (), Actor> {
        lez_xmr_swap_sdk::XmrPairSdk::new(role, (), (), self.actor(role))
    }

    async fn activate(&self, role: XmrRoleV1) -> ActiveXmrSwap<Actor> {
        self.sdk(role)
            .activate(self.candidate.clone())
            .await
            .unwrap()
    }

    fn role_root(&self, role: XmrRoleV1) -> PathBuf {
        let swaps = match role {
            XmrRoleV1::Maker => "maker",
            XmrRoleV1::Taker => "taker",
        };
        self.root
            .join(swaps)
            .join(hex::encode(self.candidate.swap_id()))
    }

    fn delete_journal(&self, role: XmrRoleV1) {
        delete_journal(&self.role_root(role));
    }

    async fn resume(&self, role: XmrRoleV1, swap: &ActiveXmrSwap<Actor>) -> ActiveXmrSwap<Actor> {
        self.sdk(role)
            .resume(swap.snapshot().identity())
            .await
            .unwrap()
            .expect("the swap is the actor's")
    }

    /// Both roles to `BothLocked`: tag 13, the Maker's check, the funding
    /// and the Taker's check of it.
    async fn locked(&self) -> (ActiveXmrSwap<Actor>, ActiveXmrSwap<Actor>) {
        let mut taker = self.activate(XmrRoleV1::Taker).await;
        let mut maker = self.activate(XmrRoleV1::Maker).await;
        self.ledger.set_time_ms(at_ms(30));
        assert_eq!(phase(taker.advance().await), XmrLifecyclePhaseV1::LezLocked);
        assert_eq!(phase(maker.advance().await), XmrLifecyclePhaseV1::LezLocked);
        // The Taker waits for the Maker's Monero: nothing changes.
        assert_eq!(phase(taker.advance().await), XmrLifecyclePhaseV1::LezLocked);
        assert_eq!(
            phase(maker.advance().await),
            XmrLifecyclePhaseV1::BothLocked
        );
        assert_eq!(
            phase(taker.advance().await),
            XmrLifecyclePhaseV1::BothLocked
        );
        (taker, maker)
    }
}

fn delete_journal(root: &Path) {
    let journal = root.join(XMR_ADAPTOR_JOURNAL_FILE);
    assert!(journal.exists(), "the ceremony left a journal");
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let _ = fs::remove_file(format!("{}{suffix}", journal.display()));
    }
    assert!(!journal.exists());
}

fn phase(
    snapshot: Result<&lez_xmr_swap_sdk::XmrLifecycleSnapshotV1, lez_xmr_swap_sdk::XmrSdkError>,
) -> XmrLifecyclePhaseV1 {
    snapshot.unwrap().phase()
}

#[tokio::test]
async fn a_claimed_swap_completes_for_both_roles_with_no_journal_after_tag_14() {
    let swap = Swap::taken(1);
    let (mut taker, maker) = swap.locked().await;
    swap.ledger.set_time_ms(at_ms(400));
    assert_eq!(
        phase(taker.claim().await),
        XmrLifecyclePhaseV1::ClaimAuthorized
    );

    // Both roles restart without their adaptor journals.
    drop((taker, maker));
    swap.delete_journal(XmrRoleV1::Maker);
    swap.delete_journal(XmrRoleV1::Taker);
    let mut maker = swap
        .sdk(XmrRoleV1::Maker)
        .resume(
            swap.actor(XmrRoleV1::Maker)
                .resume(XmrRoleV1::Maker, swap.candidate.swap_id())
                .await
                .unwrap()
                .unwrap()
                .identity(),
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        phase(maker.claim().await),
        XmrLifecyclePhaseV1::ClaimAuthorized
    );
    // From Stage B, the published partial and the share alone.
    assert_eq!(phase(maker.claim().await), XmrLifecyclePhaseV1::Completed);
    assert_eq!(
        swap.ledger.escrow_state(swap.candidate.swap_id()),
        Some(model_escrow::EscrowState::Claimed)
    );

    let taker_actor = swap.actor(XmrRoleV1::Taker);
    let snapshot = taker_actor
        .resume(XmrRoleV1::Taker, swap.candidate.swap_id())
        .await
        .unwrap()
        .unwrap();
    let mut taker = swap
        .sdk(XmrRoleV1::Taker)
        .resume(snapshot.identity())
        .await
        .unwrap()
        .unwrap();
    // The key is rebuilt with recover_claim_spend_key; the sweep is recorded.
    assert_eq!(phase(taker.advance().await), XmrLifecyclePhaseV1::Completed);
    let record = taker_actor.record(swap.candidate.swap_id()).unwrap();
    assert!(record.monero_sweep.is_some());
    assert_eq!(
        record.intents,
        ["tag13", "tag14", "monero-sweep"].map(str::to_owned)
    );
    // Terminal: further commands change nothing.
    let done = taker.snapshot().clone();
    assert_eq!(*taker.advance().await.unwrap(), done);
}

#[tokio::test]
async fn a_refunded_swap_ends_refunded_and_the_maker_sweeps_back_without_its_journal() {
    let swap = Swap::taken(2);
    let (mut taker, mut maker) = swap.locked().await;
    // Before R the refund is not there yet.
    swap.ledger.set_time_ms(at_ms(700));
    assert_eq!(phase(taker.refund().await), XmrLifecyclePhaseV1::BothLocked);
    assert_eq!(
        phase(maker.advance().await),
        XmrLifecyclePhaseV1::BothLocked
    );

    // The Taker's refund needs no journal either.
    swap.delete_journal(XmrRoleV1::Taker);
    swap.ledger.set_time_ms(at_ms(750));
    assert_eq!(
        phase(taker.refund().await),
        XmrLifecyclePhaseV1::RefundAuthorized
    );
    assert_eq!(phase(taker.advance().await), XmrLifecyclePhaseV1::Refunded);

    drop(maker);
    swap.delete_journal(XmrRoleV1::Maker);
    let mut maker = swap
        .resume(
            XmrRoleV1::Maker,
            &resumed_fresh(&swap, XmrRoleV1::Maker).await,
        )
        .await;
    assert_eq!(
        phase(maker.advance().await),
        XmrLifecyclePhaseV1::RefundAuthorized
    );
    // The key is rebuilt with recover_refund_spend_key from tag 16.
    assert_eq!(phase(maker.advance().await), XmrLifecyclePhaseV1::Refunded);
    let record = swap
        .actor(XmrRoleV1::Maker)
        .record(swap.candidate.swap_id())
        .unwrap();
    assert_eq!(
        record.intents,
        ["monero-funding", "monero-sweep"].map(str::to_owned)
    );
    assert!(record.monero_sweep.is_some());
}

/// The swap as a fresh actor resumes it (for its identity).
async fn resumed_fresh(swap: &Swap, role: XmrRoleV1) -> ActiveXmrSwap<Actor> {
    let snapshot = swap
        .actor(role)
        .resume(role, swap.candidate.swap_id())
        .await
        .unwrap()
        .unwrap();
    swap.sdk(role)
        .resume(snapshot.identity())
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn activation_resume_and_replays_return_the_committed_snapshot() {
    let swap = Swap::taken(3);
    let first = swap.activate(XmrRoleV1::Maker).await;
    // Activating again answers with the record, not a second lifecycle.
    let again = swap.activate(XmrRoleV1::Maker).await;
    assert_eq!(first.snapshot(), again.snapshot());
    // A restarted actor resumes the same snapshot.
    let resumed = swap.resume(XmrRoleV1::Maker, &first).await;
    assert_eq!(resumed.snapshot(), first.snapshot());
    // Before the lock, advancing changes nothing, as often as it is asked.
    let actor = swap.actor(XmrRoleV1::Maker);
    for _ in 0..2 {
        assert_eq!(
            actor
                .drive(first.snapshot(), XmrLifecycleCommandV1::Advance)
                .await
                .unwrap(),
            *first.snapshot()
        );
    }
    // A snapshot that is not the committed one is refused.
    let mut taker = swap.activate(XmrRoleV1::Taker).await;
    swap.ledger.set_time_ms(at_ms(30));
    let stale = taker.snapshot().clone();
    taker.advance().await.unwrap();
    assert!(
        swap.actor(XmrRoleV1::Taker)
            .drive(&stale, XmrLifecycleCommandV1::Advance)
            .await
            .is_err()
    );
    // A swap the actor does not hold resumes as none.
    assert!(
        swap.actor(XmrRoleV1::Taker)
            .resume(XmrRoleV1::Taker, [9; 32])
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn the_actor_refuses_another_roles_root_and_stages_that_are_not_its_own() {
    let swap = Swap::taken(4);
    // The Maker's actor over the Taker's role roots.
    let crossed = XmrReferenceRoleActor::new(
        XmrRoleV1::Maker,
        swap.root.join("taker"),
        Arc::new(ExampleChains::new(
            take::MAKER_ACCOUNT,
            Arc::clone(&swap.ledger),
        )),
    );
    assert!(
        crossed
            .activate(XmrRoleV1::Maker, &swap.candidate)
            .await
            .is_err()
    );
    // An actor of one role is never asked as the other.
    assert!(
        swap.actor(XmrRoleV1::Taker)
            .activate(XmrRoleV1::Maker, &swap.candidate)
            .await
            .is_err()
    );
    // Another take's stages are not this role root's.
    let other = Swap::taken(5);
    let substituted = XmrNegotiationCandidateV1::from_wires(
        swap.candidate.agreement_wire().to_vec(),
        other.candidate.activation_wire().to_vec(),
    )
    .unwrap();
    assert!(
        swap.actor(XmrRoleV1::Taker)
            .activate(XmrRoleV1::Taker, &substituted)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn a_taker_without_its_journal_before_tag_14_cannot_claim_and_refunds_from_r() {
    let swap = Swap::taken(6);
    let (mut taker, _maker) = swap.locked().await;
    swap.delete_journal(XmrRoleV1::Taker);
    swap.ledger.set_time_ms(at_ms(400));
    let refused = taker.claim().await.unwrap_err();
    assert!(
        format!("{:#}", anyhow::Error::from(refused)).contains("withheld claim partial is gone"),
    );
    swap.ledger.set_time_ms(at_ms(750));
    assert_eq!(
        phase(taker.refund().await),
        XmrLifecyclePhaseV1::RefundAuthorized
    );
    assert_eq!(phase(taker.advance().await), XmrLifecyclePhaseV1::Refunded);
}
