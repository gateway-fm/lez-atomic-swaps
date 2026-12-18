//! The facade's Taker refund from `ClaimAuthorized` and after the punish
//! time, on the reference actor with the examples' model escrow and the
//! Monero leg off: the reviewer's reproductions of #226 and #227 (v0.4.2),
//! which failed there and pass since #213 (ADR 0218).
//! Windows: claim deadline 320 s, R 720 s, P 1 000 s.
//!
//! #226: the Taker authorises the claim, the Maker stays idle; from R the
//! Taker must be able to refund from `ClaimAuthorized`, also after resume.
//! #227: a pending refund must be sent again after P while the escrow still
//! takes it, and a first refund after P must be sent too.

use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

use anyhow::Result;
use async_trait::async_trait;
use lez_xmr_swap_sdk::{
    ActiveXmrSwap, MoneroPrivateViewKey, ReconstructedMoneroSpendKey, XmrAgreementV1,
    XmrLezInitializePlanV1, XmrLifecyclePhaseV1, XmrNegotiationCandidateV1,
    XmrNegotiationEnvelopeV1, XmrRoleV1,
};
use sha2::{Digest as _, Sha256};
use xmr_reference_actor::{
    XmrEscrowObservationV1, XmrLifecycleChainsV1, XmrMoneroChainView, XmrMoneroFundingV1,
    XmrReferenceRoleActor, XmrReservationTerms,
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
use model_escrow::EscrowState;

const ANCHOR_S: u64 = 1_900_000_000;

fn at_ms(offset_s: u64) -> u64 {
    (ANCHOR_S + offset_s) * 1_000
}

#[derive(Default)]
struct Counters {
    /// `submit_refund` answers Ok without sending: accepted, never landing.
    drop_refunds: AtomicBool,
    refunds_submitted: AtomicUsize,
}

impl Counters {
    fn refunds(&self) -> usize {
        self.refunds_submitted.load(Ordering::SeqCst)
    }
}

struct Chains {
    inner: ExampleChains,
    counters: Arc<Counters>,
}

#[async_trait]
impl XmrLifecycleChainsV1 for Chains {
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
        self.counters
            .refunds_submitted
            .fetch_add(1, Ordering::SeqCst);
        if self.counters.drop_refunds.load(Ordering::SeqCst) {
            return Ok(());
        }
        self.inner.submit_refund(agreement, signature).await
    }
    async fn submit_punish(&self, agreement: &XmrAgreementV1) -> Result<()> {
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
        self.inner
            .sweep_monero(agreement, funding, key, view, attempt)
            .await
    }
    // BEGIN fix-213 only (remove for v0.4.2)
    async fn reconcile_monero_sweep(
        &self,
        agreement: &XmrAgreementV1,
        funding: &XmrMoneroFundingV1,
        key: ReconstructedMoneroSpendKey,
        view: MoneroPrivateViewKey,
        attempt: u32,
    ) -> Result<xmr_reference_actor::XmrSweepReconciliationV1> {
        self.inner
            .reconcile_monero_sweep(agreement, funding, key, view, attempt)
            .await
    }
    // END fix-213 only
}

type Actor = XmrReferenceRoleActor<Chains>;

struct Swap {
    _directory: tempfile::TempDir,
    root: std::path::PathBuf,
    ledger: Arc<Ledger>,
    counters: Arc<Counters>,
    candidate: XmrNegotiationCandidateV1,
}

impl Swap {
    fn taken(index: u8) -> Self {
        let directory = tempfile::TempDir::new().unwrap();
        let root = std::fs::canonicalize(directory.path()).unwrap();
        let config = take::role_config(&root.join("config")).unwrap();
        let swap_id: [u8; 32] =
            Sha256::digest([b"issues-226-227\0".as_slice(), &[index]].concat()).into();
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
            counters: Arc::default(),
            candidate,
        }
    }

    fn actor(&self, role: XmrRoleV1) -> Actor {
        let (swaps, account) = match role {
            XmrRoleV1::Maker => ("maker", take::MAKER_ACCOUNT),
            XmrRoleV1::Taker => ("taker", take::TAKER_ACCOUNT),
        };
        XmrReferenceRoleActor::new(
            role,
            self.root.join(swaps),
            Arc::new(Chains {
                inner: ExampleChains::new(account, Arc::clone(&self.ledger)),
                counters: Arc::clone(&self.counters),
            }),
        )
    }

    fn sdk(&self, role: XmrRoleV1) -> lez_xmr_swap_sdk::XmrPairSdk<(), (), Actor> {
        lez_xmr_swap_sdk::XmrPairSdk::new(role, (), (), self.actor(role))
    }

    fn escrow(&self) -> Option<EscrowState> {
        self.ledger.escrow_state(self.candidate.swap_id())
    }

    async fn resume(&self, role: XmrRoleV1, swap: &ActiveXmrSwap<Actor>) -> ActiveXmrSwap<Actor> {
        self.sdk(role)
            .resume(swap.snapshot().identity())
            .await
            .unwrap()
            .expect("the swap is the actor's")
    }

    async fn locked(&self) -> (ActiveXmrSwap<Actor>, ActiveXmrSwap<Actor>) {
        let mut taker = self
            .sdk(XmrRoleV1::Taker)
            .activate(self.candidate.clone())
            .await
            .unwrap();
        let mut maker = self
            .sdk(XmrRoleV1::Maker)
            .activate(self.candidate.clone())
            .await
            .unwrap();
        self.ledger.set_time_ms(at_ms(30));
        taker.advance().await.unwrap();
        maker.advance().await.unwrap();
        taker.advance().await.unwrap();
        maker.advance().await.unwrap();
        assert_eq!(
            taker.advance().await.unwrap().phase(),
            XmrLifecyclePhaseV1::BothLocked
        );
        (taker, maker)
    }
}

fn show<T: std::fmt::Debug>(
    what: &str,
    result: Result<&lez_xmr_swap_sdk::XmrLifecycleSnapshotV1, T>,
) -> Option<XmrLifecyclePhaseV1> {
    match result {
        Ok(snapshot) => {
            eprintln!("{what}: Ok({:?})", snapshot.phase());
            Some(snapshot.phase())
        }
        Err(error) => {
            eprintln!("{what}: Err({error:?})");
            None
        }
    }
}

/// #226, the reviewer's steps: `claim()` at 400 s with the Maker idle;
/// `refund()` and `advance()` at 750 s; resume and `refund()` again. The Taker
/// must submit tag 16 and reach `Refunded`.
#[tokio::test]
async fn a_taker_refunds_after_an_unanswered_claim_authorisation() {
    let swap = Swap::taken(1);
    let (mut taker, _maker) = swap.locked().await;
    swap.ledger.set_time_ms(at_ms(400));
    assert_eq!(
        show("claim@400", taker.claim().await),
        Some(XmrLifecyclePhaseV1::ClaimAuthorized)
    );

    swap.ledger.set_time_ms(at_ms(750));
    let refund = show("refund@750", taker.refund().await);
    let advance = show("advance@750", taker.advance().await);
    let mut taker = swap.resume(XmrRoleV1::Taker, &taker).await;
    let resumed = show("refund@750 after resume", taker.refund().await);
    let advanced = show("advance@750 after resume", taker.advance().await);
    eprintln!(
        "refunds submitted: {}, escrow: {:?}",
        swap.counters.refunds(),
        swap.escrow()
    );
    assert_eq!(refund, Some(XmrLifecyclePhaseV1::RefundAuthorized));
    assert_eq!(advance, Some(XmrLifecyclePhaseV1::Refunded));
    // Terminal after resume: refund() is no longer offered.
    assert_eq!(resumed, None);
    assert_eq!(taker.snapshot().phase(), XmrLifecyclePhaseV1::Refunded);
    assert_eq!(advanced, Some(XmrLifecyclePhaseV1::Refunded));
    assert_eq!(swap.counters.refunds(), 1);
    assert_eq!(swap.escrow(), Some(EscrowState::Refunded));
}

/// #226 with the refund first tried only after resume (the reviewer's step
/// 3 on its own): a restarted app reaches `Refunded` from `ClaimAuthorized`.
#[tokio::test]
async fn a_resumed_taker_refunds_from_claim_authorized() {
    let swap = Swap::taken(2);
    let (mut taker, _maker) = swap.locked().await;
    swap.ledger.set_time_ms(at_ms(400));
    taker.claim().await.unwrap();
    let identity = taker.snapshot().identity();
    drop(taker);
    swap.ledger.set_time_ms(at_ms(750));
    let mut taker = swap
        .sdk(XmrRoleV1::Taker)
        .resume(identity)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        taker.snapshot().phase(),
        XmrLifecyclePhaseV1::ClaimAuthorized
    );
    assert_eq!(
        show("refund after resume", taker.refund().await),
        Some(XmrLifecyclePhaseV1::RefundAuthorized)
    );
    assert_eq!(
        show("advance after resume", taker.advance().await),
        Some(XmrLifecyclePhaseV1::Refunded)
    );
    assert_eq!(swap.counters.refunds(), 1);
    assert_eq!(swap.escrow(), Some(EscrowState::Refunded));
}

/// #227, the reviewer's steps: `refund()` at 750 s and `advance()` at 900 s
/// accepted but not landing; P opens at 1 000 s; at 1 100 s refunds land
/// again; `advance()` three times, `refund()`, resume, `advance()`. The actor
/// must send tag 16 again after P and reach `Refunded`.
#[tokio::test]
async fn a_pending_refund_is_sent_again_after_the_punish_time() {
    let swap = Swap::taken(3);
    let (mut taker, _maker) = swap.locked().await;
    swap.counters.drop_refunds.store(true, Ordering::SeqCst);
    swap.ledger.set_time_ms(at_ms(750));
    assert_eq!(
        show("refund@750", taker.refund().await),
        Some(XmrLifecyclePhaseV1::RefundAuthorized)
    );
    swap.ledger.set_time_ms(at_ms(900));
    show("advance@900", taker.advance().await);
    let before_p = swap.counters.refunds();
    assert_eq!(before_p, 2);
    assert_eq!(swap.escrow(), Some(EscrowState::Funded));

    swap.ledger.set_time_ms(at_ms(1_100));
    swap.counters.drop_refunds.store(false, Ordering::SeqCst);
    let mut phases = Vec::new();
    for step in 1..=3 {
        phases.push(show(
            &format!("advance@1100 #{step}"),
            taker.advance().await,
        ));
    }
    phases.push(show("refund@1100", taker.refund().await));
    let identity = taker.snapshot().identity();
    drop(taker);
    let mut taker = swap
        .sdk(XmrRoleV1::Taker)
        .resume(identity)
        .await
        .unwrap()
        .unwrap();
    phases.push(show("advance@1100 after resume", taker.advance().await));
    eprintln!(
        "refunds submitted: before P {before_p}, after P {}, escrow: {:?}",
        swap.counters.refunds() - before_p,
        swap.escrow()
    );
    assert!(swap.counters.refunds() > before_p, "no refund sent after P");
    assert_eq!(swap.escrow(), Some(EscrowState::Refunded));
    assert_eq!(taker.snapshot().phase(), XmrLifecyclePhaseV1::Refunded);
}

/// #227's second half: a first refund after P (from `BothLocked`, Maker
/// idle) is sent and lands.
#[tokio::test]
async fn a_first_refund_after_the_punish_time_is_sent_from_both_locked() {
    let swap = Swap::taken(4);
    let (mut taker, _maker) = swap.locked().await;
    swap.ledger.set_time_ms(at_ms(1_100));
    show("refund@1100", taker.refund().await);
    show("advance@1100", taker.advance().await);
    eprintln!(
        "refunds submitted: {}, escrow: {:?}",
        swap.counters.refunds(),
        swap.escrow()
    );
    assert_eq!(swap.counters.refunds(), 1);
    assert_eq!(swap.escrow(), Some(EscrowState::Refunded));
    assert_eq!(taker.snapshot().phase(), XmrLifecyclePhaseV1::Refunded);
}

/// Both together: a first refund after P from `ClaimAuthorized` (Maker
/// idle after tag 14).
#[tokio::test]
async fn a_first_refund_after_the_punish_time_is_sent_from_claim_authorized() {
    let swap = Swap::taken(5);
    let (mut taker, _maker) = swap.locked().await;
    swap.ledger.set_time_ms(at_ms(400));
    taker.claim().await.unwrap();
    swap.ledger.set_time_ms(at_ms(1_100));
    show("refund@1100", taker.refund().await);
    show("advance@1100", taker.advance().await);
    eprintln!(
        "refunds submitted: {}, escrow: {:?}",
        swap.counters.refunds(),
        swap.escrow()
    );
    assert_eq!(swap.counters.refunds(), 1);
    assert_eq!(swap.escrow(), Some(EscrowState::Refunded));
    assert_eq!(taker.snapshot().phase(), XmrLifecyclePhaseV1::Refunded);
}
