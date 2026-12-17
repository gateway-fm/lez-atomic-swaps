//! The SDK facade's role actor on the actor layer: [`XmrReferenceRoleActor`]
//! implements [`XmrRoleActorPort`] over the role roots the take-time
//! ceremony (R1 to R6, `reserve.rs` and `ceremony.rs`) leaves
//! behind, one per swap, named by the swap id in hex.
//!
//! What it does itself, on the role root: it validates Stage A and Stage B
//! against the role's own files and view key, keeps the swap's lifecycle
//! record (`lifecycle.json`, replaced atomically, with each effect's intent
//! recorded before the effect), and computes every signature and key from the
//! role's retained material: the Taker's withheld claim partial (from its
//! adaptor journal, the one thing only the journal holds, needed until tag 14
//! publishes it), the Maker's claim signature from Stage B and the published
//! partial, the Taker's refund signature from Stage B's refund presignature,
//! and the Monero spend key through
//! [`XmrActivatedAgreementV1::recover_claim_spend_key`] and
//! [`XmrActivatedAgreementV1::recover_refund_spend_key`]: no adaptor journal
//! is read after tag 14.
//!
//! What it delegates, to an [`XmrLifecycleChainsV1`]: reading the LEZ escrow
//! and its finalized time, sending tags 13 to 17, and the Monero funding,
//! check, sweep and the reconciliation of a sweep in doubt. The chains decide
//! nothing: every protocol check is made here, on what they return.
//!
//! A sweep whose outcome is not known (a crash, or an answer lost) is
//! reconciled as the Taker Node's is, with the adapter's
//! [`SweepReconciliation::decide`]: spent in a block, it is recorded; in the
//! pool, the actor waits; unspent, it is sent again from a fresh wallet file,
//! at most [`MAX_SHARED_SWEEP_RESENDS`] times.
//!
//! From R the Taker's refund (tag 16) is valid until a punishment lands, also
//! after an authorised claim the Maker did not complete (ADR 0218); from P the
//! Maker's punishment (tag 17) races it. Whichever lands first ends the swap,
//! and each role's actor gives way to it.

use std::{
    fs::{self, OpenOptions},
    io::Write as _,
    os::unix::fs::OpenOptionsExt as _,
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use async_trait::async_trait;
use lez_adaptor_signature::{
    adapt_presignature, aggregate_adaptor_presignature, verify_final_signature,
};
use lez_xmr_monero_adapter::{InDoubtSweepDecision, MAX_SHARED_SWEEP_RESENDS, SweepReconciliation};
use lez_xmr_swap_sdk::{
    CrossCurveScalar, MAX_XMR_ACTIVATION_WIRE_BYTES, MAX_XMR_AGREEMENT_WIRE_BYTES,
    MoneroPrivateViewKey, ReconstructedMoneroSpendKey, XmrActivatedAgreementV1, XmrAgreementV1,
    XmrLezInitializePlanV1, XmrLezLockCandidateV1, XmrLifecycleCommandV1, XmrLifecyclePhaseV1,
    XmrLifecycleSnapshotV1, XmrNegotiationCandidateV1, XmrRoleActorPort, XmrRoleV1,
};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::{
    ActorRole, VIEW_KEY_FILE, XMR_SHARE_FILE, XmrTakerCeremony, open_private_directory,
    read_private_manifest_at, read_secret_hex_at,
    reserve::{XMR_STAGE_A_FILE, XMR_STAGE_B_FILE, read_role_file},
};

/// The lifecycle record in each role root.
pub const XMR_LIFECYCLE_RECORD_FILE: &str = "lifecycle.json";
const LIFECYCLE_SCHEMA_V1: u16 = 1;
const MAX_LIFECYCLE_RECORD_BYTES: u64 = 16 * 1024;

/// The LEZ escrow's state as the chains read it, finalized.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum XmrEscrowStateV1 {
    /// No escrow for the swap's terms yet (tag 13 not final).
    Absent,
    /// Tag 13 and the funding are final.
    Funded,
    /// Tag 14 is final.
    ClaimAuthorized,
    /// Tag 15 is final: LEZ to the Maker.
    Claimed,
    /// Tag 16 is final: LEZ back to the Taker.
    Refunded,
    /// Tag 17 is final: LEZ to the Maker, no secret revealed.
    Punished,
}

/// What anyone reads from the swap's finalized escrow and its transactions.
/// Nothing in it is trusted: the actor checks each value against Stage A and
/// Stage B before it acts on it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct XmrEscrowObservationV1 {
    pub state: XmrEscrowStateV1,
    /// The finalized lock, as the Maker checks it before it funds Monero.
    pub lock: Option<XmrLezLockCandidateV1>,
    /// The Taker's claim partial tag 14 published.
    pub published_claim_partial: Option<[u8; 32]>,
    /// The Maker's tag-15 signature.
    pub claim_signature: Option<[u8; 64]>,
    /// The Taker's tag-16 signature.
    pub refund_signature: Option<[u8; 64]>,
}

/// The Maker's Monero funding of the shared address, as its chains report it
/// and the Taker's chains find it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct XmrMoneroFundingV1 {
    /// The funding transaction, hex; how the chains name it otherwise when
    /// they run without a Monero leg.
    pub transaction: String,
    /// The height a wallet of the shared address restores from.
    pub restore_height: u64,
}

/// What [`XmrLifecycleChainsV1::reconcile_monero_sweep`] found: the
/// adapter's reconciliation, the spending sweep named as a receipt.
pub type XmrSweepReconciliationV1 = SweepReconciliation<String>;

/// The chain effects of one role, for [`XmrReferenceRoleActor`]. Every call
/// may be made again after a crash: a submission whose effect is already
/// final must not fail the swap (the actor reads the escrow before it sends
/// again). The Monero funding is made at most once per intent the actor
/// records; a sweep is sent again only after
/// [`Self::reconcile_monero_sweep`] proved the shared output unspent with
/// nothing in the pool.
#[async_trait]
pub trait XmrLifecycleChainsV1: Send + Sync {
    /// Names the swap the actor drives next, with its validated stages, before
    /// any other call for it in that step: the chains derive the escrow's
    /// terms from Stage B. Called on every step, so a restarted process's
    /// chains learn the swap again.
    async fn open_swap(
        &self,
        agreement: &XmrAgreementV1,
        activation: &XmrActivatedAgreementV1,
    ) -> Result<()> {
        let _ = (agreement, activation);
        Ok(())
    }
    /// The finalized LEZ consensus time, ms.
    async fn lez_time_ms(&self) -> Result<u64>;
    /// The swap's escrow, finalized.
    async fn observe_escrow(&self, agreement: &XmrAgreementV1) -> Result<XmrEscrowObservationV1>;
    /// Tag 13 and the funding (Taker).
    async fn submit_lock(&self, plan: &XmrLezInitializePlanV1) -> Result<()>;
    /// Tag 14 with the Taker's claim partial (Taker).
    async fn submit_claim_authorization(
        &self,
        agreement: &XmrAgreementV1,
        partial: [u8; 32],
    ) -> Result<()>;
    /// Tag 15 with the Maker's claim signature (Maker).
    async fn submit_claim(&self, agreement: &XmrAgreementV1, signature: [u8; 64]) -> Result<()>;
    /// Tag 16 with the Taker's refund signature (Taker).
    async fn submit_refund(&self, agreement: &XmrAgreementV1, signature: [u8; 64]) -> Result<()>;
    /// Tag 17 (Maker).
    async fn submit_punish(&self, agreement: &XmrAgreementV1) -> Result<()>;
    /// Funds the shared address with Stage A's exact amount and returns once
    /// the funding has its confirmations (Maker).
    async fn fund_monero(&self, agreement: &XmrAgreementV1) -> Result<XmrMoneroFundingV1>;
    /// The Maker's funding, checked with a view-only wallet of the shared
    /// address at its confirmations; `None` while it is not there (Taker).
    async fn find_monero_funding(
        &self,
        agreement: &XmrAgreementV1,
        view: MoneroPrivateViewKey,
    ) -> Result<Option<XmrMoneroFundingV1>>;
    /// Sweeps the shared output with the rebuilt key to the role's wallet;
    /// returns a receipt. `attempt` (1, then one more per send again) names
    /// the shared wallet file the send restores: each send uses a fresh one,
    /// so that no file holding a failed transaction is reused. Any error is
    /// taken as an outcome not known: the actor reconciles before it sends
    /// again.
    async fn sweep_monero(
        &self,
        agreement: &XmrAgreementV1,
        funding: &XmrMoneroFundingV1,
        key: ReconstructedMoneroSpendKey,
        view: MoneroPrivateViewKey,
        attempt: u32,
    ) -> Result<String>;
    /// Reconciles the sweep of `attempt` whose outcome is not known, sending
    /// nothing: restores that attempt's wallet file from the rebuilt key, or
    /// reopens it, and reads the shared output's key image at monerod
    /// (`MoneroRegtestWalletEffects::reconcile_shared_sweep`). A spend in a
    /// block is named as [`Self::sweep_monero`]'s receipt names a sweep. On
    /// Regtest an implementation may mine a spend it finds in the pool.
    async fn reconcile_monero_sweep(
        &self,
        agreement: &XmrAgreementV1,
        funding: &XmrMoneroFundingV1,
        key: ReconstructedMoneroSpendKey,
        view: MoneroPrivateViewKey,
        attempt: u32,
    ) -> Result<XmrSweepReconciliationV1>;
}

/// One role's actor over its swaps' role roots under `swaps_root`.
pub struct XmrReferenceRoleActor<C> {
    role: XmrRoleV1,
    swaps_root: PathBuf,
    chains: Arc<C>,
}

impl<C> Clone for XmrReferenceRoleActor<C> {
    fn clone(&self) -> Self {
        Self {
            role: self.role,
            swaps_root: self.swaps_root.clone(),
            chains: Arc::clone(&self.chains),
        }
    }
}

impl<C> std::fmt::Debug for XmrReferenceRoleActor<C> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("XmrReferenceRoleActor")
            .field("role", &self.role)
            .field("swaps_root", &self.swaps_root)
            .finish_non_exhaustive()
    }
}

impl<C> XmrReferenceRoleActor<C> {
    /// The actor of `role` over the role roots in `swaps_root`
    /// (`<swaps_root>/<swap id hex>`).
    pub fn new(role: XmrRoleV1, swaps_root: impl Into<PathBuf>, chains: Arc<C>) -> Self {
        Self {
            role,
            swaps_root: swaps_root.into(),
            chains,
        }
    }

    /// The role root of `swap_id`.
    #[must_use]
    pub fn role_root(&self, swap_id: [u8; 32]) -> PathBuf {
        self.swaps_root.join(hex::encode(swap_id))
    }

    /// The swap's lifecycle record as the actor last committed it.
    ///
    /// # Errors
    ///
    /// Fails for a missing or unreadable record.
    pub fn record(&self, swap_id: [u8; 32]) -> Result<XmrLifecycleRecordV1> {
        read_record(&self.role_root(swap_id))?.context("no lifecycle record")
    }
}

/// The durable lifecycle of one swap in its role root: its phase and
/// revision, the effects started (intents, recorded before each effect) and
/// the Monero facts.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct XmrLifecycleRecordV1 {
    pub schema_version: u16,
    pub role: String,
    pub agreement_commitment: String,
    pub activation_commitment: String,
    pub phase: String,
    pub revision: u64,
    /// The effects started, in order: `tag13`, `tag14`, `tag15`, `tag16`,
    /// `tag17`, `monero-funding`, `monero-sweep`.
    pub intents: Vec<String>,
    pub monero_funding: Option<XmrMoneroFundingV1>,
    pub monero_sweep: Option<String>,
    /// The sweeps sent, each from its own wallet file (`attempt` of
    /// [`XmrLifecycleChainsV1::sweep_monero`]).
    #[serde(default)]
    pub monero_sweep_attempts: u32,
    /// Of those, the sends again after a reconciliation proved the output
    /// unspent: at most [`MAX_SHARED_SWEEP_RESENDS`].
    #[serde(default)]
    pub monero_sweep_resends: u32,
}

impl XmrLifecycleRecordV1 {
    fn started(&self, intent: &str) -> bool {
        self.intents.iter().any(|recorded| recorded == intent)
    }
}

/// The parsed, validated material of one role root.
struct RoleSwap {
    root: PathBuf,
    role: XmrRoleV1,
    agreement: XmrAgreementV1,
    activation: XmrActivatedAgreementV1,
    view: Zeroizing<[u8; 32]>,
}

impl RoleSwap {
    /// Opens `root` as `role`'s: its manifest names the role, and Stage B
    /// validates under Stage A with the role's view key.
    fn open(root: &Path, role: XmrRoleV1) -> Result<Self> {
        let directory = open_private_directory(root, "private role root")?;
        let manifest_role = read_private_manifest_at(&directory)?.role();
        ensure!(
            manifest_role == actor_role(role),
            "the role root is the {manifest_role:?}'s, not the {role:?}'s"
        );
        let view = read_secret_hex_at(&directory, VIEW_KEY_FILE, "Monero view key")?;
        let agreement =
            XmrAgreementV1::from_wire(&stage_a(root)?).context("the role root's Stage A")?;
        let activation = XmrActivatedAgreementV1::from_wire(
            &agreement,
            &stage_b(root)?,
            &MoneroPrivateViewKey::from_monero_little_endian(*view)?,
        )
        .context("the role root's Stage B")?;
        Ok(Self {
            root: root.to_path_buf(),
            role,
            agreement,
            activation,
            view,
        })
    }

    fn view_key(&self) -> Result<MoneroPrivateViewKey> {
        Ok(MoneroPrivateViewKey::from_monero_little_endian(*self.view)?)
    }

    /// The role's own Monero share, from `xmr-share.key`.
    fn share(&self) -> Result<CrossCurveScalar> {
        let directory = open_private_directory(&self.root, "private role root")?;
        let bytes = read_secret_hex_at(&directory, XMR_SHARE_FILE, "Monero share")?;
        Ok(CrossCurveScalar::from_monero_little_endian(*bytes)?)
    }

    fn snapshot(&self, record: &XmrLifecycleRecordV1) -> Result<XmrLifecycleSnapshotV1> {
        Ok(XmrLifecycleSnapshotV1::from_validated(
            &self.agreement,
            &self.activation,
            self.role,
            phase_from_name(&record.phase)?,
            record.revision,
        )?)
    }

    /// The Taker's refund signature: Stage B's refund presignature completed
    /// with its share.
    fn taker_refund_signature(&self) -> Result<[u8; 64]> {
        let context = self.agreement.refund_session_descriptor().context()?;
        let signature = adapt_presignature(
            &context,
            self.activation.body().refund_presignature(),
            self.share()?.adaptor_scalar_big_endian(),
        )
        .map_err(|error| anyhow!("adapt the refund presignature: {error:?}"))?;
        verify_final_signature(&context, signature)
            .map_err(|error| anyhow!("the refund signature: {error:?}"))?;
        Ok(signature)
    }

    /// The Maker's claim signature: the claim presignature aggregated from
    /// Stage B's nonces and Maker partial with the partial tag 14 published
    /// (checked against Stage B's commitment), completed with its share.
    fn maker_claim_signature(&self, published: [u8; 32]) -> Result<[u8; 64]> {
        self.activation
            .verify_published_taker_claim_partial(&self.agreement, published)
            .context("the published claim partial is not the one Stage B commits")?;
        let context = self.agreement.claim_session_descriptor().context()?;
        let body = self.activation.body();
        let transcript = body.claim_transcript();
        let presignature = aggregate_adaptor_presignature(
            &context,
            transcript.maker_public_nonce(),
            transcript.taker_public_nonce(),
            body.maker_claim_partial(),
            published,
        )
        .map_err(|error| anyhow!("aggregate the claim presignature: {error:?}"))?;
        let signature = adapt_presignature(
            &context,
            presignature,
            self.share()?.adaptor_scalar_big_endian(),
        )
        .map_err(|error| anyhow!("adapt the claim presignature: {error:?}"))?;
        verify_final_signature(&context, signature)
            .map_err(|error| anyhow!("the claim signature: {error:?}"))?;
        Ok(signature)
    }
}

#[async_trait]
impl<C: XmrLifecycleChainsV1 + 'static> XmrRoleActorPort for XmrReferenceRoleActor<C> {
    type Error = XmrReferenceActorError;

    async fn activate(
        &self,
        role: XmrRoleV1,
        candidate: &XmrNegotiationCandidateV1,
    ) -> Result<XmrLifecycleSnapshotV1, Self::Error> {
        Ok(self.activate_inner(role, candidate)?)
    }

    async fn resume(
        &self,
        role: XmrRoleV1,
        swap_id: [u8; 32],
    ) -> Result<Option<XmrLifecycleSnapshotV1>, Self::Error> {
        ensure_role(self.role, role)?;
        let root = self.role_root(swap_id);
        let Some(record) = read_record(&root)? else {
            return Ok(None);
        };
        let swap = RoleSwap::open(&root, role)?;
        check_record(&swap, &record)?;
        Ok(Some(swap.snapshot(&record)?))
    }

    async fn drive(
        &self,
        current: &XmrLifecycleSnapshotV1,
        command: XmrLifecycleCommandV1,
    ) -> Result<XmrLifecycleSnapshotV1, Self::Error> {
        Ok(self.drive_inner(current, command).await?)
    }
}

impl<C: XmrLifecycleChainsV1> XmrReferenceRoleActor<C> {
    fn activate_inner(
        &self,
        role: XmrRoleV1,
        candidate: &XmrNegotiationCandidateV1,
    ) -> Result<XmrLifecycleSnapshotV1> {
        ensure_role(self.role, role)?;
        let root = self.role_root(candidate.swap_id());
        let swap = RoleSwap::open(&root, role)?;
        // The negotiated stages are the role root's, byte for byte.
        ensure!(
            stage_a(&root)? == candidate.agreement_wire()
                && stage_b(&root)? == candidate.activation_wire(),
            "the negotiated Stage A and Stage B are not the role root's"
        );
        if let Some(record) = read_record(&root)? {
            // Activated before: the same swap answers with its record.
            check_record(&swap, &record)?;
            return swap.snapshot(&record);
        }
        let record = XmrLifecycleRecordV1 {
            schema_version: LIFECYCLE_SCHEMA_V1,
            role: role_name(role).to_owned(),
            agreement_commitment: hex::encode(swap.agreement.agreement_commitment()),
            activation_commitment: hex::encode(swap.activation.activation_commitment()),
            phase: phase_name(XmrLifecyclePhaseV1::Activated).to_owned(),
            revision: 0,
            intents: Vec::new(),
            monero_funding: None,
            monero_sweep: None,
            monero_sweep_attempts: 0,
            monero_sweep_resends: 0,
        };
        write_record(&root, &record)?;
        swap.snapshot(&record)
    }

    async fn drive_inner(
        &self,
        current: &XmrLifecycleSnapshotV1,
        command: XmrLifecycleCommandV1,
    ) -> Result<XmrLifecycleSnapshotV1> {
        ensure_role(self.role, current.role())?;
        let root = self.role_root(current.swap_id());
        let swap = RoleSwap::open(&root, self.role)?;
        let mut record = read_record(&root)?.context("the swap was never activated")?;
        check_record(&swap, &record)?;
        let committed = swap.snapshot(&record)?;
        self.chains
            .open_swap(&swap.agreement, &swap.activation)
            .await?;
        ensure!(
            committed == *current,
            "the caller's snapshot is not the committed one (revision {} here)",
            record.revision
        );
        let next = match self.role {
            XmrRoleV1::Taker => self.taker_step(&swap, &mut record, command).await?,
            XmrRoleV1::Maker => self.maker_step(&swap, &mut record, command).await?,
        };
        if let Some(phase) = next {
            phase_name(phase).clone_into(&mut record.phase);
            record.revision += 1;
            write_record(&root, &record)?;
        }
        swap.snapshot(&record)
    }

    /// Records `intent` durably before its effect is made.
    fn intend(swap: &RoleSwap, record: &mut XmrLifecycleRecordV1, intent: &str) -> Result<()> {
        if !record.started(intent) {
            record.intents.push(intent.to_owned());
            write_record(&swap.root, record)?;
        }
        Ok(())
    }

    /// One Taker step; the phase it moves to, if any.
    #[allow(clippy::too_many_lines)]
    async fn taker_step(
        &self,
        swap: &RoleSwap,
        record: &mut XmrLifecycleRecordV1,
        command: XmrLifecycleCommandV1,
    ) -> Result<Option<XmrLifecyclePhaseV1>> {
        let chains = &self.chains;
        let windows = swap.agreement.body().windows();
        let phase = phase_from_name(&record.phase)?;
        let mut escrow = chains.observe_escrow(&swap.agreement).await?;
        let now = chains.lez_time_ms().await?;
        Ok(match phase {
            XmrLifecyclePhaseV1::Activated => {
                if escrow.state == XmrEscrowStateV1::Absent
                    && now < windows.maker_xmr_funding_cutoff_ms()
                {
                    Self::intend(swap, record, "tag13")?;
                    chains
                        .submit_lock(&swap.activation.lez_initialize_plan(&swap.agreement)?)
                        .await?;
                    escrow = chains.observe_escrow(&swap.agreement).await?;
                }
                (escrow.state != XmrEscrowStateV1::Absent).then_some(XmrLifecyclePhaseV1::LezLocked)
            }
            XmrLifecyclePhaseV1::LezLocked | XmrLifecyclePhaseV1::BothLocked
                if matches!(
                    escrow.state,
                    XmrEscrowStateV1::Refunded | XmrEscrowStateV1::Punished
                ) || (now >= windows.refund_at_ms()
                    && escrow.state != XmrEscrowStateV1::Claimed) =>
            {
                // From R the refund is the Taker's way out, in either phase.
                self.taker_refund(swap, record, &escrow).await?
            }
            XmrLifecyclePhaseV1::LezLocked => {
                match chains
                    .find_monero_funding(&swap.agreement, swap.view_key()?)
                    .await?
                {
                    Some(funding) => {
                        record.monero_funding = Some(funding);
                        Some(XmrLifecyclePhaseV1::BothLocked)
                    }
                    None => None,
                }
            }
            XmrLifecyclePhaseV1::BothLocked => {
                if command == XmrLifecycleCommandV1::Refund {
                    // Before R there is no refund yet; a claim that landed
                    // leaves none.
                    return Ok(None);
                }
                if escrow.state == XmrEscrowStateV1::Funded {
                    // The claim partial the Taker withheld: only its journal
                    // holds it until tag 14 publishes it.
                    let partial = XmrTakerCeremony::open(&swap.root)
                        .and_then(|ceremony| ceremony.claim_partial())
                        .context(
                            "the withheld claim partial is gone with the adaptor journal: \
                             the claim cannot be authorised, refund from R",
                        )?;
                    Self::intend(swap, record, "tag14")?;
                    chains
                        .submit_claim_authorization(&swap.agreement, *partial)
                        .await?;
                    escrow = chains.observe_escrow(&swap.agreement).await?;
                }
                matches!(
                    escrow.state,
                    XmrEscrowStateV1::ClaimAuthorized | XmrEscrowStateV1::Claimed
                )
                .then_some(XmrLifecyclePhaseV1::ClaimAuthorized)
            }
            XmrLifecyclePhaseV1::ClaimAuthorized => match escrow.state {
                // A claim command never moves to the refund branch.
                XmrEscrowStateV1::Claimed if command == XmrLifecycleCommandV1::Refund => None,
                XmrEscrowStateV1::Claimed => {
                    let partial = escrow
                        .published_claim_partial
                        .context("the escrow shows no published claim partial")?;
                    let signature = escrow
                        .claim_signature
                        .context("the escrow shows no claim signature")?;
                    // No journal: Stage B, the published partial, tag 15 and
                    // the Taker's share.
                    let key = || {
                        Ok(swap.activation.recover_claim_spend_key(
                            &swap.agreement,
                            swap.share()?,
                            partial,
                            signature,
                        )?)
                    };
                    self.sweep(swap, record, key)
                        .await?
                        .then_some(XmrLifecyclePhaseV1::Completed)
                }
                XmrEscrowStateV1::Funded | XmrEscrowStateV1::ClaimAuthorized
                    if now < windows.refund_at_ms() =>
                {
                    // The Maker's claim may still land before R.
                    None
                }
                _ => {
                    // The Maker did not claim before R, or the swap ended
                    // otherwise: from R tag 16 is valid until a punishment
                    // lands (ADR 0218).
                    ensure!(
                        command != XmrLifecycleCommandV1::Claim,
                        "the Maker did not claim before R and the escrow is {:?}: the claim \
                         is over; refund (tag 16 is valid from R until a punishment lands)",
                        escrow.state
                    );
                    self.taker_refund(swap, record, &escrow).await?
                }
            },
            XmrLifecyclePhaseV1::RefundAuthorized => match escrow.state {
                XmrEscrowStateV1::Refunded => Some(XmrLifecyclePhaseV1::Refunded),
                // The punishment landed first: tag 16 is refused for good.
                XmrEscrowStateV1::Punished => Some(XmrLifecyclePhaseV1::PunishAuthorized),
                XmrEscrowStateV1::Funded | XmrEscrowStateV1::ClaimAuthorized => {
                    // Valid until a punishment lands: sent again until one
                    // of the two is final.
                    chains
                        .submit_refund(&swap.agreement, swap.taker_refund_signature()?)
                        .await?;
                    match chains.observe_escrow(&swap.agreement).await?.state {
                        XmrEscrowStateV1::Refunded => Some(XmrLifecyclePhaseV1::Refunded),
                        XmrEscrowStateV1::Punished => Some(XmrLifecyclePhaseV1::PunishAuthorized),
                        _ => None,
                    }
                }
                XmrEscrowStateV1::Absent | XmrEscrowStateV1::Claimed => {
                    bail!("the escrow is {:?}: no refund", escrow.state)
                }
            },
            // The Taker's PunishAuthorized only records a punishment that
            // landed.
            XmrLifecyclePhaseV1::PunishAuthorized => (escrow.state == XmrEscrowStateV1::Punished)
                .then_some(XmrLifecyclePhaseV1::Punished),
            XmrLifecyclePhaseV1::Completed
            | XmrLifecyclePhaseV1::Refunded
            | XmrLifecyclePhaseV1::Punished => None,
        })
    }

    /// The Taker's refund from R (ADR 0218): tag 16 is sent from `Funded` or
    /// `XmrClaimAuthorized`, the states it is valid in until a punishment
    /// lands; a refund already final moves on; a punishment final first
    /// refuses it, and the swap ends punished.
    async fn taker_refund(
        &self,
        swap: &RoleSwap,
        record: &mut XmrLifecycleRecordV1,
        escrow: &XmrEscrowObservationV1,
    ) -> Result<Option<XmrLifecyclePhaseV1>> {
        Ok(match escrow.state {
            XmrEscrowStateV1::Refunded => Some(XmrLifecyclePhaseV1::RefundAuthorized),
            XmrEscrowStateV1::Punished => Some(XmrLifecyclePhaseV1::PunishAuthorized),
            XmrEscrowStateV1::Funded | XmrEscrowStateV1::ClaimAuthorized => {
                Self::intend(swap, record, "tag16")?;
                self.chains
                    .submit_refund(&swap.agreement, swap.taker_refund_signature()?)
                    .await?;
                Some(XmrLifecyclePhaseV1::RefundAuthorized)
            }
            XmrEscrowStateV1::Absent | XmrEscrowStateV1::Claimed => {
                bail!("the escrow is {:?}: no refund", escrow.state)
            }
        })
    }

    /// One Maker step; the phase it moves to, if any.
    #[allow(clippy::too_many_lines)]
    async fn maker_step(
        &self,
        swap: &RoleSwap,
        record: &mut XmrLifecycleRecordV1,
        command: XmrLifecycleCommandV1,
    ) -> Result<Option<XmrLifecyclePhaseV1>> {
        let chains = &self.chains;
        let windows = swap.agreement.body().windows();
        let phase = phase_from_name(&record.phase)?;
        let mut escrow = chains.observe_escrow(&swap.agreement).await?;
        let now = chains.lez_time_ms().await?;
        Ok(match phase {
            XmrLifecyclePhaseV1::Activated => match &escrow.lock {
                Some(lock) => {
                    // Monero is funded only on the agreed lock, final by C.
                    swap.activation
                        .validate_lez_lock_candidate(&swap.agreement, lock)
                        .context("the LEZ lock is not the agreed one, final before C")?;
                    Some(XmrLifecyclePhaseV1::LezLocked)
                }
                None => None,
            },
            XmrLifecyclePhaseV1::LezLocked => {
                if escrow.state == XmrEscrowStateV1::Refunded {
                    // The Taker refunded before the Maker funded: nothing
                    // to sweep back.
                    return Ok(Some(XmrLifecyclePhaseV1::RefundAuthorized));
                }
                if record.monero_funding.is_none() {
                    ensure!(
                        !record.started("monero-funding"),
                        "a Monero funding was started and not recorded: look it up before \
                         funding again"
                    );
                    ensure!(
                        now < windows.maker_xmr_funding_cutoff_ms(),
                        "past the funding cutoff C: the Maker does not fund"
                    );
                    Self::intend(swap, record, "monero-funding")?;
                    let funding = chains.fund_monero(&swap.agreement).await?;
                    record.monero_funding = Some(funding);
                }
                Some(XmrLifecyclePhaseV1::BothLocked)
            }
            XmrLifecyclePhaseV1::BothLocked => match escrow.state {
                XmrEscrowStateV1::ClaimAuthorized | XmrEscrowStateV1::Claimed
                    if command != XmrLifecycleCommandV1::Refund =>
                {
                    Some(XmrLifecyclePhaseV1::ClaimAuthorized)
                }
                XmrEscrowStateV1::Refunded => Some(XmrLifecyclePhaseV1::RefundAuthorized),
                XmrEscrowStateV1::Funded | XmrEscrowStateV1::ClaimAuthorized
                    if now >= windows.punish_at_ms() =>
                {
                    Self::intend(swap, record, "tag17")?;
                    chains.submit_punish(&swap.agreement).await?;
                    Some(XmrLifecyclePhaseV1::PunishAuthorized)
                }
                XmrEscrowStateV1::Punished => Some(XmrLifecyclePhaseV1::PunishAuthorized),
                _ => None,
            },
            XmrLifecyclePhaseV1::ClaimAuthorized => match escrow.state {
                XmrEscrowStateV1::ClaimAuthorized if now < windows.refund_at_ms() => {
                    if command == XmrLifecycleCommandV1::Refund {
                        // Before R the claim is the Maker's only way on.
                        return Ok(None);
                    }
                    // Tag 15 is sent only while it still lands before R, as
                    // the Maker Node does: a later one may be refused after
                    // its signature, the Maker's share, is out, and the
                    // Taker then refunds and sweeps too.
                    let deadline = windows.refund_at_ms().saturating_sub(
                        windows
                            .refund_at_ms()
                            .saturating_sub(windows.maker_xmr_funding_cutoff_ms())
                            / 2,
                    );
                    if now >= deadline {
                        ensure!(
                            command != XmrLifecycleCommandV1::Claim,
                            "past the claim deadline, half the claim window before R: tag 15 \
                             is not sent; the Taker refunds from R"
                        );
                        return Ok(None);
                    }
                    let partial = escrow
                        .published_claim_partial
                        .context("the escrow shows no published claim partial")?;
                    let signature = swap.maker_claim_signature(partial)?;
                    Self::intend(swap, record, "tag15")?;
                    chains.submit_claim(&swap.agreement, signature).await?;
                    escrow = chains.observe_escrow(&swap.agreement).await?;
                    (escrow.state == XmrEscrowStateV1::Claimed)
                        .then_some(XmrLifecyclePhaseV1::Completed)
                }
                XmrEscrowStateV1::Claimed if command == XmrLifecycleCommandV1::Refund => None,
                XmrEscrowStateV1::Claimed => Some(XmrLifecyclePhaseV1::Completed),
                _ if command == XmrLifecycleCommandV1::Claim => bail!(
                    "R has passed and the escrow is {:?}: the claim (tag 15) can no longer land",
                    escrow.state
                ),
                // The Taker refunded from R: its signature reveals its share,
                // and the Maker sweeps its Monero back.
                XmrEscrowStateV1::Refunded => Some(XmrLifecyclePhaseV1::RefundAuthorized),
                XmrEscrowStateV1::Punished => Some(XmrLifecyclePhaseV1::PunishAuthorized),
                XmrEscrowStateV1::Funded | XmrEscrowStateV1::ClaimAuthorized
                    if now >= windows.punish_at_ms() =>
                {
                    // From P the punishment races the Taker's refund.
                    Self::intend(swap, record, "tag17")?;
                    chains.submit_punish(&swap.agreement).await?;
                    Some(XmrLifecyclePhaseV1::PunishAuthorized)
                }
                // Between R and P: tag 15 can no longer land; the Taker's
                // refund may, and the punishment is not valid yet.
                _ => None,
            },
            XmrLifecyclePhaseV1::RefundAuthorized => {
                ensure!(
                    escrow.state == XmrEscrowStateV1::Refunded,
                    "the escrow is {:?}, not Refunded",
                    escrow.state
                );
                if record.monero_funding.is_some() {
                    let signature = escrow
                        .refund_signature
                        .context("the escrow shows no refund signature")?;
                    // No journal: Stage B's refund presignature, tag 16 and
                    // the Maker's share.
                    let key = || {
                        Ok(swap.activation.recover_refund_spend_key(
                            &swap.agreement,
                            swap.share()?,
                            signature,
                        )?)
                    };
                    if !self.sweep(swap, record, key).await? {
                        return Ok(None);
                    }
                }
                Some(XmrLifecyclePhaseV1::Refunded)
            }
            XmrLifecyclePhaseV1::PunishAuthorized => match escrow.state {
                XmrEscrowStateV1::Punished => Some(XmrLifecyclePhaseV1::Punished),
                // The Taker's refund landed first: tag 17 is refused for
                // good, and the Maker sweeps its Monero back.
                XmrEscrowStateV1::Refunded => Some(XmrLifecyclePhaseV1::RefundAuthorized),
                XmrEscrowStateV1::Funded | XmrEscrowStateV1::ClaimAuthorized => {
                    // Sent again until it or the refund is final.
                    chains.submit_punish(&swap.agreement).await?;
                    match chains.observe_escrow(&swap.agreement).await?.state {
                        XmrEscrowStateV1::Punished => Some(XmrLifecyclePhaseV1::Punished),
                        XmrEscrowStateV1::Refunded => Some(XmrLifecyclePhaseV1::RefundAuthorized),
                        _ => None,
                    }
                }
                XmrEscrowStateV1::Absent | XmrEscrowStateV1::Claimed => {
                    bail!("the escrow is {:?}: no punishment", escrow.state)
                }
            },
            XmrLifecyclePhaseV1::Completed
            | XmrLifecyclePhaseV1::Refunded
            | XmrLifecyclePhaseV1::Punished => None,
        })
    }

    /// Sweeps the shared output; whether the sweep is recorded. A sweep
    /// started and not recorded is in doubt: it is reconciled on the chain
    /// first (see the module's documentation) and sent again only once the
    /// output is proven unspent with nothing in the pool, at most
    /// [`MAX_SHARED_SWEEP_RESENDS`] times. `key` rebuilds the spend key for
    /// each wallet call.
    async fn sweep(
        &self,
        swap: &RoleSwap,
        record: &mut XmrLifecycleRecordV1,
        key: impl Fn() -> Result<ReconstructedMoneroSpendKey>,
    ) -> Result<bool> {
        if record.monero_sweep.is_some() {
            return Ok(true);
        }
        let funding = record
            .monero_funding
            .clone()
            .context("no Monero funding is recorded")?;
        // A record from before the attempts were counted names its one send
        // attempt 1.
        let sent = record
            .monero_sweep_attempts
            .max(u32::from(record.started("monero-sweep")));
        if sent > 0 {
            let reconciled = self
                .chains
                .reconcile_monero_sweep(&swap.agreement, &funding, key()?, swap.view_key()?, sent)
                .await
                .context("reconcile the sweep in doubt; nothing was sent")?;
            match reconciled.decide(record.monero_sweep_resends) {
                InDoubtSweepDecision::Record(receipt) => {
                    record.monero_sweep = Some(receipt);
                    record.monero_sweep_attempts = sent;
                    write_record(&swap.root, record)?;
                    return Ok(true);
                }
                InDoubtSweepDecision::Wait => return Ok(false),
                InDoubtSweepDecision::OutputNotFound => bail!(
                    "the sweep in doubt: the shared wallet holds no confirmed output of the \
                     swap's amount (a daemon behind, or a restore height above the funding); \
                     nothing was sent"
                ),
                InDoubtSweepDecision::ResendLimitReached => bail!(
                    "the sweep in doubt was sent again {MAX_SHARED_SWEEP_RESENDS} times and the \
                     shared output is still unspent: the actor sends nothing more; recover the \
                     Monero by hand (docs/sdk-lez-xmr.md, \"Recovering the Monero\")"
                ),
                InDoubtSweepDecision::Resend => record.monero_sweep_resends += 1,
            }
        }
        // Recorded before the send, with the attempt's wallet file.
        record.monero_sweep_attempts = sent + 1;
        if !record.started("monero-sweep") {
            record.intents.push("monero-sweep".to_owned());
        }
        write_record(&swap.root, record)?;
        let receipt = self
            .chains
            .sweep_monero(
                &swap.agreement,
                &funding,
                key()?,
                swap.view_key()?,
                record.monero_sweep_attempts,
            )
            .await?;
        record.monero_sweep = Some(receipt);
        write_record(&swap.root, record)?;
        Ok(true)
    }
}

/// The actor's failure, with its cause chain as text (no secret is ever in
/// it).
#[derive(Debug)]
pub struct XmrReferenceActorError(String);

impl std::error::Error for XmrReferenceActorError {}

impl std::fmt::Display for XmrReferenceActorError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl From<anyhow::Error> for XmrReferenceActorError {
    fn from(error: anyhow::Error) -> Self {
        Self(format!("{error:#}"))
    }
}

fn ensure_role(actor: XmrRoleV1, asked: XmrRoleV1) -> Result<()> {
    ensure!(
        actor == asked,
        "this actor is the {actor:?}'s, not the {asked:?}'s"
    );
    Ok(())
}

const fn actor_role(role: XmrRoleV1) -> ActorRole {
    match role {
        XmrRoleV1::Maker => ActorRole::Maker,
        XmrRoleV1::Taker => ActorRole::Taker,
    }
}

const fn role_name(role: XmrRoleV1) -> &'static str {
    match role {
        XmrRoleV1::Maker => "maker",
        XmrRoleV1::Taker => "taker",
    }
}

const PHASES: [(XmrLifecyclePhaseV1, &str); 9] = [
    (XmrLifecyclePhaseV1::Activated, "activated"),
    (XmrLifecyclePhaseV1::LezLocked, "lez-locked"),
    (XmrLifecyclePhaseV1::BothLocked, "both-locked"),
    (XmrLifecyclePhaseV1::ClaimAuthorized, "claim-authorized"),
    (XmrLifecyclePhaseV1::RefundAuthorized, "refund-authorized"),
    (XmrLifecyclePhaseV1::PunishAuthorized, "punish-authorized"),
    (XmrLifecyclePhaseV1::Completed, "completed"),
    (XmrLifecyclePhaseV1::Refunded, "refunded"),
    (XmrLifecyclePhaseV1::Punished, "punished"),
];

fn phase_name(phase: XmrLifecyclePhaseV1) -> &'static str {
    PHASES
        .iter()
        .find(|(known, _)| *known == phase)
        .map_or("unknown", |(_, name)| name)
}

fn phase_from_name(name: &str) -> Result<XmrLifecyclePhaseV1> {
    PHASES
        .iter()
        .find(|(_, known)| *known == name)
        .map(|(phase, _)| *phase)
        .ok_or_else(|| anyhow!("unknown lifecycle phase `{name}`"))
}

/// The record is this role root's: its role and both commitments.
fn check_record(swap: &RoleSwap, record: &XmrLifecycleRecordV1) -> Result<()> {
    ensure!(
        record.schema_version == LIFECYCLE_SCHEMA_V1
            && record.role == role_name(swap.role)
            && record.agreement_commitment == hex::encode(swap.agreement.agreement_commitment())
            && record.activation_commitment == hex::encode(swap.activation.activation_commitment()),
        "the lifecycle record is not this role root's"
    );
    Ok(())
}

fn stage_a(root: &Path) -> Result<Vec<u8>> {
    read_role_file(
        root,
        XMR_STAGE_A_FILE,
        MAX_XMR_AGREEMENT_WIRE_BYTES as u64,
        "signed Stage A",
    )
}

fn stage_b(root: &Path) -> Result<Vec<u8>> {
    read_role_file(
        root,
        XMR_STAGE_B_FILE,
        MAX_XMR_ACTIVATION_WIRE_BYTES as u64,
        "signed Stage B",
    )
}

fn read_record(root: &Path) -> Result<Option<XmrLifecycleRecordV1>> {
    if !root.join(XMR_LIFECYCLE_RECORD_FILE).exists() {
        return Ok(None);
    }
    let bytes = read_role_file(
        root,
        XMR_LIFECYCLE_RECORD_FILE,
        MAX_LIFECYCLE_RECORD_BYTES,
        "lifecycle record",
    )?;
    Ok(Some(
        serde_json::from_slice(&bytes).context("the lifecycle record is invalid")?,
    ))
}

/// Replaces the record atomically: a private temporary file, synced, renamed
/// over the record, and the directory synced.
fn write_record(root: &Path, record: &XmrLifecycleRecordV1) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(record)?;
    if bytes.len() as u64 > MAX_LIFECYCLE_RECORD_BYTES {
        bail!("the lifecycle record is oversized");
    }
    let staging = root.join(format!("{XMR_LIFECYCLE_RECORD_FILE}.new"));
    let _ = fs::remove_file(&staging);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(rustix::fs::OFlags::NOFOLLOW.bits().cast_signed())
        .open(&staging)
        .context("stage the lifecycle record")?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&staging, root.join(XMR_LIFECYCLE_RECORD_FILE))
        .context("replace the lifecycle record")?;
    fs::File::open(root)?.sync_all()?;
    Ok(())
}
