//! `XmrReferenceRoleActor` as the SDK facade's `XmrRoleActorPort`: both
//! roles through a completed and a refunded swap, restarts, replays, the
//! recovery without the adaptor journal, a sweep in doubt, the refund after
//! an authorised claim, the race of the refund and the punishment, and what
//! the actor refuses. The LEZ escrow is the examples' model; the Monero leg
//! is off, its output modelled as spent once, with faults injected into the
//! sweep.

use std::{
    collections::VecDeque,
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use anyhow::{Result, bail};
use async_trait::async_trait;

use lez_xmr_monero_adapter::{MAX_SHARED_SWEEP_RESENDS, SweepReconciliation};
use lez_xmr_swap_sdk::{
    ActiveXmrSwap, MoneroPrivateViewKey, ReconstructedMoneroSpendKey, XmrAgreementV1,
    XmrLezInitializePlanV1, XmrLifecycleCommandV1, XmrLifecyclePhaseV1, XmrNegotiationCandidateV1,
    XmrNegotiationEnvelopeV1, XmrRoleActorPort, XmrRoleV1,
};
use sha2::{Digest as _, Sha256};
use xmr_reference_actor::{
    XMR_ADAPTOR_JOURNAL_FILE, XmrEscrowObservationV1, XmrLifecycleChainsV1, XmrMoneroChainView,
    XmrMoneroFundingV1, XmrReferenceRoleActor, XmrReservationTerms, XmrSweepReconciliationV1,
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

type Actor = XmrReferenceRoleActor<TestChains>;

/// How a sweep fails: its answer lost after the model output was spent, or
/// before anything was sent.
#[derive(Clone, Copy, Debug)]
enum SweepFault {
    AnswerLost,
    NotSent,
}

/// What the tests inject into both roles' chains, and what they record.
#[derive(Default)]
struct Faults {
    sweeps: Mutex<VecDeque<SweepFault>>,
    /// Answered by the reconciliation before the model's own.
    reconciliations: Mutex<VecDeque<XmrSweepReconciliationV1>>,
    /// Tag 16 or tag 17 accepted by the sequencer and never landing.
    drop_refunds: AtomicBool,
    drop_punishments: AtomicBool,
    /// The `attempt` of each sweep sent and each reconciliation.
    sent: Mutex<Vec<u32>>,
    reconciled: Mutex<Vec<u32>>,
}

impl Faults {
    fn sent(&self) -> Vec<u32> {
        self.sent.lock().unwrap().clone()
    }

    fn reconciled(&self) -> Vec<u32> {
        self.reconciled.lock().unwrap().clone()
    }
}

/// The examples' model chains, with [`Faults`].
struct TestChains {
    inner: ExampleChains,
    faults: Arc<Faults>,
}

#[async_trait]
impl XmrLifecycleChainsV1 for TestChains {
    async fn lez_time_ms(&self) -> Result<u64> {
        self.inner.lez_time_ms().await
    }

    async fn observe_escrow(&self, agreement: &XmrAgreementV1) -> Result<XmrEscrowObservationV1> {
        self.inner.observe_escrow(agreement).await
    }

    async fn submit_lock(&self, plan: &XmrLezInitializePlanV1) -> Result<()> {
        self.inner.submit_lock(plan).await
    }

    async fn submit_claim_authorization(
        &self,
        agreement: &XmrAgreementV1,
        partial: [u8; 32],
    ) -> Result<()> {
        self.inner
            .submit_claim_authorization(agreement, partial)
            .await
    }

    async fn submit_claim(&self, agreement: &XmrAgreementV1, signature: [u8; 64]) -> Result<()> {
        self.inner.submit_claim(agreement, signature).await
    }

    async fn submit_refund(&self, agreement: &XmrAgreementV1, signature: [u8; 64]) -> Result<()> {
        if self.faults.drop_refunds.load(Ordering::SeqCst) {
            return Ok(());
        }
        self.inner.submit_refund(agreement, signature).await
    }

    async fn submit_punish(&self, agreement: &XmrAgreementV1) -> Result<()> {
        if self.faults.drop_punishments.load(Ordering::SeqCst) {
            return Ok(());
        }
        self.inner.submit_punish(agreement).await
    }

    async fn fund_monero(&self, agreement: &XmrAgreementV1) -> Result<XmrMoneroFundingV1> {
        self.inner.fund_monero(agreement).await
    }

    async fn find_monero_funding(
        &self,
        agreement: &XmrAgreementV1,
        view: MoneroPrivateViewKey,
    ) -> Result<Option<XmrMoneroFundingV1>> {
        self.inner.find_monero_funding(agreement, view).await
    }

    async fn sweep_monero(
        &self,
        agreement: &XmrAgreementV1,
        funding: &XmrMoneroFundingV1,
        key: ReconstructedMoneroSpendKey,
        view: MoneroPrivateViewKey,
        attempt: u32,
    ) -> Result<String> {
        let fault = self.faults.sweeps.lock().unwrap().pop_front();
        if let Some(SweepFault::NotSent) = fault {
            bail!("the wallet-rpc refused the sweep");
        }
        self.faults.sent.lock().unwrap().push(attempt);
        let receipt = self
            .inner
            .sweep_monero(agreement, funding, key, view, attempt)
            .await?;
        if let Some(SweepFault::AnswerLost) = fault {
            bail!("the wallet-rpc's answer to the sweep was lost");
        }
        Ok(receipt)
    }

    async fn reconcile_monero_sweep(
        &self,
        agreement: &XmrAgreementV1,
        funding: &XmrMoneroFundingV1,
        key: ReconstructedMoneroSpendKey,
        view: MoneroPrivateViewKey,
        attempt: u32,
    ) -> Result<XmrSweepReconciliationV1> {
        self.faults.reconciled.lock().unwrap().push(attempt);
        if let Some(injected) = self.faults.reconciliations.lock().unwrap().pop_front() {
            return Ok(injected);
        }
        self.inner
            .reconcile_monero_sweep(agreement, funding, key, view, attempt)
            .await
    }
}

struct Swap {
    _directory: tempfile::TempDir,
    root: PathBuf,
    ledger: Arc<Ledger>,
    faults: Arc<Faults>,
    candidate: XmrNegotiationCandidateV1,
}

impl Swap {
    /// R1 to R6 between new role roots; the negotiation envelope both roles
    /// receive.
    fn taken(index: u8) -> Self {
        Self::taken_on(
            &[index],
            [7; 32],
            Monero::Off,
            XmrMoneroChainView {
                genesis: [0x4d; 32],
                tip_height: 0,
            },
        )
    }

    /// The take on `monero`'s chain, with keys from `seed`.
    fn taken_on(label: &[u8], seed: [u8; 32], monero: Monero, chain: XmrMoneroChainView) -> Self {
        let directory = tempfile::TempDir::new().unwrap();
        let root = fs::canonicalize(directory.path()).unwrap();
        let config = take::role_config(&root.join("config")).unwrap();
        let swap_id: [u8; 32] =
            Sha256::digest([b"lifecycle-port-test\0".as_slice(), label].concat()).into();
        let name = hex::encode(swap_id);
        let taken = take::take(
            &config,
            &XmrReservationTerms {
                swap_id,
                amount_piconero: 100_000_000_000,
                lez_amount: 250,
            },
            &Zeroizing::new(seed),
            chain,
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
            ledger: Ledger::new(at_ms(0), monero),
            faults: Arc::default(),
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
            Arc::new(TestChains {
                inner: ExampleChains::new(account, Arc::clone(&self.ledger)),
                faults: Arc::clone(&self.faults),
            }),
        )
    }

    fn record(&self, role: XmrRoleV1) -> xmr_reference_actor::XmrLifecycleRecordV1 {
        self.actor(role).record(self.candidate.swap_id()).unwrap()
    }

    fn escrow(&self) -> Option<model_escrow::EscrowState> {
        self.ledger.escrow_state(self.candidate.swap_id())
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
        Arc::new(TestChains {
            inner: ExampleChains::new(take::MAKER_ACCOUNT, Arc::clone(&swap.ledger)),
            faults: Arc::default(),
        }),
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

fn error_text(
    result: Result<&lez_xmr_swap_sdk::XmrLifecycleSnapshotV1, lez_xmr_swap_sdk::XmrSdkError>,
) -> String {
    format!("{:#}", anyhow::Error::from(result.unwrap_err()))
}

/// The Taker to `ClaimAuthorized` and the Maker's tag 15: the Taker's sweep
/// is next.
async fn claimed(swap: &Swap) -> ActiveXmrSwap<Actor> {
    let (mut taker, mut maker) = swap.locked().await;
    swap.ledger.set_time_ms(at_ms(400));
    assert_eq!(
        phase(taker.claim().await),
        XmrLifecyclePhaseV1::ClaimAuthorized
    );
    assert_eq!(
        phase(maker.claim().await),
        XmrLifecyclePhaseV1::ClaimAuthorized
    );
    assert_eq!(phase(maker.claim().await), XmrLifecyclePhaseV1::Completed);
    taker
}

/// The sweep went out and its answer was lost: the actor does not stop and
/// does not send again. It finds the spend on the chain and records it.
#[tokio::test]
async fn a_sweep_whose_answer_was_lost_is_found_on_the_chain_and_recorded() {
    let swap = Swap::taken(10);
    let mut taker = claimed(&swap).await;
    swap.faults
        .sweeps
        .lock()
        .unwrap()
        .push_back(SweepFault::AnswerLost);
    assert!(error_text(taker.advance().await).contains("answer to the sweep was lost"));
    let record = swap.record(XmrRoleV1::Taker);
    assert_eq!(record.monero_sweep, None);
    assert_eq!(record.monero_sweep_attempts, 1);

    // After a restart, as a crash would leave it.
    let mut taker = resumed_fresh(&swap, XmrRoleV1::Taker).await;
    assert_eq!(phase(taker.advance().await), XmrLifecyclePhaseV1::Completed);
    let record = swap.record(XmrRoleV1::Taker);
    assert!(record.monero_sweep.unwrap().starts_with("sweep 1 "));
    assert_eq!(
        (record.monero_sweep_attempts, record.monero_sweep_resends),
        (1, 0)
    );
    assert_eq!(swap.faults.sent(), [1]);
    assert_eq!(swap.faults.reconciled(), [1]);
}

/// The sweep did not land: a spend in the pool is waited for, and an output
/// proven unspent is swept again from a fresh wallet file.
#[tokio::test]
async fn a_sweep_that_did_not_land_is_waited_for_in_the_pool_then_sent_again() {
    let swap = Swap::taken(11);
    let mut taker = claimed(&swap).await;
    swap.faults
        .sweeps
        .lock()
        .unwrap()
        .push_back(SweepFault::NotSent);
    assert!(error_text(taker.advance().await).contains("refused the sweep"));
    swap.faults
        .reconciliations
        .lock()
        .unwrap()
        .push_back(SweepReconciliation::SpendPending);
    // In the pool: nothing is sent, and the phase stays.
    assert_eq!(
        phase(taker.advance().await),
        XmrLifecyclePhaseV1::ClaimAuthorized
    );
    assert!(swap.faults.sent().is_empty());
    // Gone from the pool and unspent: sent again, as attempt 2.
    assert_eq!(phase(taker.advance().await), XmrLifecyclePhaseV1::Completed);
    let record = swap.record(XmrRoleV1::Taker);
    assert!(record.monero_sweep.unwrap().starts_with("sweep 2 "));
    assert_eq!(
        (record.monero_sweep_attempts, record.monero_sweep_resends),
        (2, 1)
    );
    assert_eq!(swap.faults.sent(), [2]);
    assert_eq!(swap.faults.reconciled(), [1, 1]);
}

/// The Maker's sweep back fails every time: it is sent again at most
/// `MAX_SHARED_SWEEP_RESENDS` times, then the actor stops sending and says
/// so; a sweep that lands later is still recorded.
#[tokio::test]
async fn the_resend_limit_stops_the_sweep_and_a_later_spend_is_still_recorded() {
    let swap = Swap::taken(12);
    let (mut taker, mut maker) = swap.locked().await;
    swap.ledger.set_time_ms(at_ms(750));
    assert_eq!(
        phase(taker.refund().await),
        XmrLifecyclePhaseV1::RefundAuthorized
    );
    assert_eq!(
        phase(maker.advance().await),
        XmrLifecyclePhaseV1::RefundAuthorized
    );
    let sends = MAX_SHARED_SWEEP_RESENDS + 1;
    swap.faults
        .sweeps
        .lock()
        .unwrap()
        .extend((0..sends).map(|_| SweepFault::NotSent));
    for _ in 0..sends {
        assert!(error_text(maker.advance().await).contains("refused the sweep"));
    }
    let text = error_text(maker.advance().await);
    assert!(
        text.contains(&format!("sent again {MAX_SHARED_SWEEP_RESENDS} times")),
        "{text}"
    );
    let record = swap.record(XmrRoleV1::Maker);
    assert_eq!(
        (record.monero_sweep_attempts, record.monero_sweep_resends),
        (sends, MAX_SHARED_SWEEP_RESENDS)
    );
    assert!(swap.faults.sent().is_empty());
    assert_eq!(
        maker.snapshot().phase(),
        XmrLifecyclePhaseV1::RefundAuthorized
    );

    // The owner sweeps by hand; the actor finds that spend and finishes.
    swap.faults
        .reconciliations
        .lock()
        .unwrap()
        .push_back(SweepReconciliation::Spent("swept by hand".to_owned()));
    assert_eq!(phase(maker.advance().await), XmrLifecyclePhaseV1::Refunded);
    assert_eq!(
        swap.record(XmrRoleV1::Maker).monero_sweep.as_deref(),
        Some("swept by hand")
    );
}

/// ADR 0218: the Maker did not claim before R after the Taker's tag 14;
/// from R the Taker refunds from `ClaimAuthorized`, the claim is refused,
/// and the Maker, also in `ClaimAuthorized`, sweeps its Monero back.
#[tokio::test]
async fn a_taker_refunds_after_an_authorised_claim_the_maker_did_not_complete() {
    let swap = Swap::taken(13);
    let (mut taker, mut maker) = swap.locked().await;
    swap.ledger.set_time_ms(at_ms(400));
    assert_eq!(
        phase(taker.claim().await),
        XmrLifecyclePhaseV1::ClaimAuthorized
    );
    // The Maker sees tag 14 and does not send tag 15.
    assert_eq!(
        phase(maker.advance().await),
        XmrLifecyclePhaseV1::ClaimAuthorized
    );
    // Before R there is no refund.
    assert_eq!(
        phase(taker.refund().await),
        XmrLifecyclePhaseV1::ClaimAuthorized
    );
    // Past the claim deadline, half the claim window before R, the Maker
    // no longer sends tag 15: one sent now might land after R.
    swap.ledger.set_time_ms(at_ms(600));
    assert!(error_text(maker.claim().await).contains("claim deadline"));
    assert_eq!(
        phase(maker.advance().await),
        XmrLifecyclePhaseV1::ClaimAuthorized
    );
    assert_eq!(
        swap.escrow(),
        Some(model_escrow::EscrowState::XmrClaimAuthorized)
    );

    swap.ledger.set_time_ms(at_ms(750));
    // From R the claim is over for both roles.
    assert!(error_text(taker.claim().await).contains("the claim is over"));
    assert!(error_text(maker.claim().await).contains("can no longer land"));
    // Between R and P the Maker waits.
    assert_eq!(
        phase(maker.advance().await),
        XmrLifecyclePhaseV1::ClaimAuthorized
    );
    // The Taker restarts without its journal and refunds.
    drop(taker);
    swap.delete_journal(XmrRoleV1::Taker);
    let mut taker = resumed_fresh(&swap, XmrRoleV1::Taker).await;
    let refund = taker.refund().await.unwrap();
    assert_eq!(
        (refund.phase(), refund.revision()),
        (XmrLifecyclePhaseV1::RefundAuthorized, 4)
    );
    assert_eq!(phase(taker.advance().await), XmrLifecyclePhaseV1::Refunded);
    assert_eq!(swap.escrow(), Some(model_escrow::EscrowState::Refunded));
    assert_eq!(
        swap.record(XmrRoleV1::Taker).intents,
        ["tag13", "tag14", "tag16"].map(str::to_owned)
    );

    // The Maker restarts without its journal and sweeps back.
    drop(maker);
    swap.delete_journal(XmrRoleV1::Maker);
    let mut maker = resumed_fresh(&swap, XmrRoleV1::Maker).await;
    assert_eq!(
        phase(maker.advance().await),
        XmrLifecyclePhaseV1::RefundAuthorized
    );
    assert_eq!(phase(maker.advance().await), XmrLifecyclePhaseV1::Refunded);
    let record = swap.record(XmrRoleV1::Maker);
    assert!(record.monero_sweep.is_some());
    assert!(
        !record
            .intents
            .iter()
            .any(|intent| intent == "tag15" || intent == "tag17")
    );
}

/// ADR 0218: the refund sent from R does not land before P, and the
/// Maker's punishment lands first: the Taker's refund is refused for good
/// and its swap ends punished.
#[tokio::test]
async fn the_refund_is_refused_once_the_punishment_landed() {
    let swap = Swap::taken(14);
    let (mut taker, mut maker) = swap.locked().await;
    swap.ledger.set_time_ms(at_ms(400));
    assert_eq!(
        phase(taker.claim().await),
        XmrLifecyclePhaseV1::ClaimAuthorized
    );
    assert_eq!(
        phase(maker.advance().await),
        XmrLifecyclePhaseV1::ClaimAuthorized
    );
    swap.ledger.set_time_ms(at_ms(750));
    swap.faults.drop_refunds.store(true, Ordering::SeqCst);
    assert_eq!(
        phase(taker.refund().await),
        XmrLifecyclePhaseV1::RefundAuthorized
    );
    assert_eq!(
        phase(taker.advance().await),
        XmrLifecyclePhaseV1::RefundAuthorized
    );

    swap.ledger.set_time_ms(at_ms(1_050));
    assert_eq!(
        phase(maker.advance().await),
        XmrLifecyclePhaseV1::PunishAuthorized
    );
    assert_eq!(phase(maker.advance().await), XmrLifecyclePhaseV1::Punished);
    assert_eq!(swap.escrow(), Some(model_escrow::EscrowState::Punished));

    // The refund reaches the sequencer now, and is refused.
    swap.faults.drop_refunds.store(false, Ordering::SeqCst);
    let lost = taker.refund().await.unwrap();
    assert_eq!(
        (lost.phase(), lost.revision()),
        (XmrLifecyclePhaseV1::PunishAuthorized, 5)
    );
    assert_eq!(phase(taker.refund().await), XmrLifecyclePhaseV1::Punished);
    assert_eq!(swap.escrow(), Some(model_escrow::EscrowState::Punished));
    // Terminal: no refund is offered any more.
    assert!(matches!(
        taker.refund().await,
        Err(lez_xmr_swap_sdk::XmrSdkError::CommandNotAvailable)
    ));
    assert!(
        !swap
            .record(XmrRoleV1::Taker)
            .intents
            .contains(&"tag17".to_owned())
    );
}

/// ADR 0218, the other order: the punishment sent from P does not land,
/// and the Taker's refund from `ClaimAuthorized` lands first: the
/// punishment is refused, and the Maker sweeps its Monero back.
#[tokio::test]
async fn the_punishment_is_refused_once_the_refund_landed() {
    let swap = Swap::taken(15);
    let (mut taker, mut maker) = swap.locked().await;
    swap.ledger.set_time_ms(at_ms(400));
    assert_eq!(
        phase(taker.claim().await),
        XmrLifecyclePhaseV1::ClaimAuthorized
    );
    assert_eq!(
        phase(maker.advance().await),
        XmrLifecyclePhaseV1::ClaimAuthorized
    );
    swap.ledger.set_time_ms(at_ms(1_050));
    swap.faults.drop_punishments.store(true, Ordering::SeqCst);
    assert_eq!(
        phase(maker.advance().await),
        XmrLifecyclePhaseV1::PunishAuthorized
    );
    // From P the refund is still valid, and lands first.
    assert_eq!(
        phase(taker.refund().await),
        XmrLifecyclePhaseV1::RefundAuthorized
    );
    assert_eq!(phase(taker.advance().await), XmrLifecyclePhaseV1::Refunded);
    swap.faults.drop_punishments.store(false, Ordering::SeqCst);
    let won = maker.advance().await.unwrap();
    assert_eq!(
        (won.phase(), won.revision()),
        (XmrLifecyclePhaseV1::RefundAuthorized, 5)
    );
    assert_eq!(phase(maker.advance().await), XmrLifecyclePhaseV1::Refunded);
    assert_eq!(swap.escrow(), Some(model_escrow::EscrowState::Refunded));
    assert!(swap.record(XmrRoleV1::Maker).monero_sweep.is_some());
}

/// The sweep-in-doubt paths on a live Monero regtest (the devnet's lane, as
/// `lifecycle-wiring` reaches it: `LEZ_XMR_MONEROD_URL`,
/// `LEZ_XMR_FUNDING_WALLET_URL`, `LEZ_XMR_MONERO_LOGINS`,
/// `LEZ_XMR_FUNDING_WALLET`): the Taker's sweep goes out and its answer is
/// lost, and the actor finds it by the output's key image at monerod; the
/// Maker's sweep back is refused before it is sent, and the actor finds the
/// output unspent and sweeps it again from a fresh wallet file. The LEZ
/// escrow is the model.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a Monero regtest: cargo test --test lifecycle_port -- --ignored"]
async fn live_monero_sweeps_in_doubt_are_reconciled_on_regtest() {
    let run: [u8; 8] = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos()
        .to_le_bytes()[..8]
        .try_into()
        .unwrap();
    let live = |label: u8| async move {
        let monero = Monero::from_env().await.unwrap();
        monero.ensure_funds(300_000_000_000).await.unwrap();
        let chain = XmrMoneroChainView {
            genesis: monero.genesis(),
            tip_height: monero.tip_height().await.unwrap(),
        };
        let seed: [u8; 32] = Sha256::digest([run.as_slice(), &[label]].concat()).into();
        Swap::taken_on(&[run.as_slice(), &[label]].concat(), seed, monero, chain)
    };

    // The Taker's claim sweep: sent, its answer lost.
    let swap = live(1).await;
    let mut taker = claimed(&swap).await;
    swap.faults
        .sweeps
        .lock()
        .unwrap()
        .push_back(SweepFault::AnswerLost);
    assert!(error_text(taker.advance().await).contains("answer to the sweep was lost"));
    let mut taker = resumed_fresh(&swap, XmrRoleV1::Taker).await;
    assert_eq!(phase(taker.advance().await), XmrLifecyclePhaseV1::Completed);
    let record = swap.record(XmrRoleV1::Taker);
    let receipt = record.monero_sweep.unwrap();
    println!("taker: {receipt}");
    assert!(receipt.contains("found on the chain"), "{receipt}");
    assert_eq!(
        (record.monero_sweep_attempts, record.monero_sweep_resends),
        (1, 0)
    );
    assert_eq!(swap.faults.sent(), [1]);
    swap.ledger.monero().finish().await.unwrap();

    // The Maker's sweep back: refused before it was sent.
    let swap = live(2).await;
    let (mut taker, mut maker) = swap.locked().await;
    swap.ledger.set_time_ms(at_ms(750));
    assert_eq!(
        phase(taker.refund().await),
        XmrLifecyclePhaseV1::RefundAuthorized
    );
    assert_eq!(
        phase(maker.advance().await),
        XmrLifecyclePhaseV1::RefundAuthorized
    );
    swap.faults
        .sweeps
        .lock()
        .unwrap()
        .push_back(SweepFault::NotSent);
    assert!(error_text(maker.advance().await).contains("refused the sweep"));
    assert_eq!(phase(maker.advance().await), XmrLifecyclePhaseV1::Refunded);
    let record = swap.record(XmrRoleV1::Maker);
    let receipt = record.monero_sweep.unwrap();
    println!("maker: {receipt}");
    assert!(receipt.contains("mined to height"), "{receipt}");
    assert_eq!(
        (record.monero_sweep_attempts, record.monero_sweep_resends),
        (2, 1)
    );
    assert_eq!(swap.faults.sent(), [2]);
    swap.ledger.monero().finish().await.unwrap();
}
