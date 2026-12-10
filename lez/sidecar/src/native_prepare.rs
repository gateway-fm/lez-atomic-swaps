//! The planner: the exact LEZ v0.4.1 transactions of one swap role, reserved
//! before they are exposed.
//!
//! Every transaction is built by [`crate::transactions`] and signed through
//! [`crate::message_signer`]. Two families exist. A *role-signed* transaction
//! names the role's account as its only signer and fee payer at the nonce the
//! planner read. An *aggregate-signed* ending (the witnessed claim, the XMR
//! claim and refund) names only the swap's aggregate account at nonce 0; its
//! bytes are fixed before either chain locks and both parties sign
//! [`crate::transactions::aggregate_signed_digest`].
//!
//! # Re-plans
//!
//! A role-signed transaction whose nonce was consumed by something else can
//! never be included; the step is then planned again at the account's live
//! nonce (new bytes, the next lineage slot of its durable reservation). The
//! planner compares nonces only. A nonce above the planned one does not say
//! who consumed it: on LEZ v0.4.1 the planned transaction itself consumes its
//! nonce when it is included, whether its action was applied or reverted.
//! Every caller of a re-plan function therefore classifies the planned
//! transaction by its hash first
//! ([`crate::sequencer_client::TransactionInclusion::read`]) and passes the
//! result; [`replan_allowed`] is the one rule all of them apply:
//!
//! - `Succeeded`: refused, the step is done;
//! - `Reverted`: the bytes are spent for good; a role-signed step may be
//!   planned again at the live nonce when the protocol step is still allowed
//!   (the caller's decision);
//! - `NotFound`: planned again only once the live nonce is above the planned
//!   one;
//! - an aggregate-signed transaction is never planned again: its account's
//!   only nonce is 0, and the swap falls back to its timelock path.

use std::{
    fmt,
    sync::{Arc, Mutex as SyncMutex},
};

#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::path::Path;

use async_trait::async_trait;
use lee::{
    AccountId, PublicKey, PublicTransaction, Signature, SignedTransaction as _,
    public_transaction::Message, signature::authenticate,
};
use lee_core::signing_key::SigningKeyState;
use lez_bridge_protocol::{
    ChainClock, CompleteNativeXmrClaimV3Request, CompleteNativeXmrClaimV3Result,
    CompleteNativeXmrRefundV3Request, CompleteNativeXmrRefundV3Result,
    CompleteWitnessedAssetClaimV2Request, CompleteWitnessedAssetClaimV2Result,
    CompleteWitnessedClaimRequest, CompleteWitnessedClaimResult,
    CurrentProfileClockAccountSnapshot, ExactMessageBytes, ExactTransactionBytes, Hex32,
    MAX_NATIVE_ESCROW_REPLANS, MAX_REVEALING_CLAIM_REPLANS, MessageContext, NativeEscrowStep,
    Participant, PrepareCurrentProfileClockRequest, PrepareCurrentProfileClockResult,
    PrepareNativeEscrowRequest, PrepareNativeEscrowResult, PrepareNativeRefundRequest,
    PrepareNativeRefundResult, PrepareNativeXmrClaimAuthorizationV3Request,
    PrepareNativeXmrClaimAuthorizationV3Result, PrepareNativeXmrClaimV3Request,
    PrepareNativeXmrClaimV3Result, PrepareNativeXmrEscrowV3Request, PrepareNativeXmrEscrowV3Result,
    PrepareNativeXmrPunishV3Request, PrepareNativeXmrPunishV3Result,
    PrepareNativeXmrRefundV3Request, PrepareNativeXmrRefundV3Result, PrepareRevealingClaimRequest,
    PrepareRevealingClaimResult, PrepareWitnessedAssetClaimV2Request,
    PrepareWitnessedAssetClaimV2Result, PrepareWitnessedAssetEscrowV2Request,
    PrepareWitnessedAssetEscrowV2Result, PrepareWitnessedAssetRefundV2Request,
    PrepareWitnessedAssetRefundV2Result, PrepareWitnessedClaimRequest, PrepareWitnessedClaimResult,
    PrepareWitnessedEscrowRequest, PrepareWitnessedEscrowResult, PreparedTransaction,
    PreparedWitnessedClaim, ProtocolValueError, RuntimeCompatibility, RuntimeDescriptor,
    SubmitNativeXmrClaimAuthorizationV3Request, SubmitTransactionRequest,
    SupersedeNativeEscrowPrepareRequest, SupersedeNativeEscrowPrepareResult,
    SupersedeRevealingClaimRequest, SupersedeRevealingClaimResult, TransactionId,
    WitnessedAssetPrepareStepV2, WitnessedAssetPreparedEffectV2, WitnessedNativeEscrowTerms,
    XmrNativeEffectV3, XmrNativeEscrowTermsV3,
};
use lez_escrow::{
    Message as EscrowMessage, WITNESSED_FEE_BUDGET, witnessed_account_id, witnessed_key_state,
    xmr_claim_partial_commitment,
};
use sha2::{Digest as _, Sha256};
use tokio::sync::Mutex;
use zeroize::{Zeroize as _, Zeroizing};

#[cfg(any(target_os = "linux", target_os = "macos"))]
use crate::durable_reservation::{
    DurableReservationError, DurableReservationStore, ReservationKind,
};
use crate::{
    message_signer::{KeyFileSigner, MessageSigner, witness_binds},
    runtime::descriptor_zone,
    sequencer_client::TransactionInclusion,
    transactions::{EscrowAddress, aggregate_signed_digest, aggregate_witness, native_transfer},
};

pub(crate) fn xmr_claim_partial_matches_terms(
    terms: &XmrNativeEscrowTermsV3,
    claim_partial: &[u8; 32],
) -> bool {
    let terms = terms.to_input();
    xmr_claim_partial_commitment(
        *terms.claim_partial_context_binding.as_bytes(),
        *claim_partial,
    ) == *terms.claim_partial_commitment.as_bytes()
}

fn account(value: Hex32) -> AccountId {
    AccountId::new(*value.as_bytes())
}

fn hex32(account_id: AccountId) -> Hex32 {
    Hex32::from_bytes(account_id.into_value())
}

/// The asset program every native escrow names: the native token program,
/// 32 zero bytes.
const fn native_asset_program() -> Hex32 {
    Hex32::from_bytes([0; 32])
}

/// The aggregate account of `x_only_public_key`, which the terms must name
/// as `account_id`.
fn aggregate_authority(
    x_only_public_key: Hex32,
    account_id: Hex32,
) -> Result<AccountId, NativePrepareError> {
    PublicKey::try_new(*x_only_public_key.as_bytes())
        .map_err(|_| NativePrepareError::WrongAggregateAuthority)?;
    let authority = witnessed_account_id(x_only_public_key.as_bytes());
    if hex32(authority) != account_id {
        return Err(NativePrepareError::WrongAggregateAuthority);
    }
    Ok(authority)
}

/// The nonce of the only signer `message` names.
fn sole_nonce(message: &Message) -> Result<u128, NativePrepareError> {
    let mut nonces = message.nonces.values();
    match (nonces.next(), nonces.next()) {
        (Some(nonce), None) => Ok(nonce.0),
        _ => Err(NativePrepareError::InvalidTransactionBytes),
    }
}

/// Who signs a planned transaction.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PlannedSigner {
    /// The role's own account, at the nonce the planner read.
    Role,
    /// The swap's aggregate account, at nonce 0, its only nonce.
    Aggregate,
}

/// Whether a planned transaction may be planned again (see the module
/// documentation).
///
/// `superseded` is the chain's answer for the hash of the planned bytes,
/// `planned_nonce` the nonce they are signed at and `live_nonce` the signer's
/// nonce read at or after the read of `superseded`.
///
/// # Errors
///
/// [`NativePrepareError::AggregateReplanRefused`] for any aggregate-signed
/// transaction, [`NativePrepareError::SupersededAlreadySucceeded`] for an
/// applied one, and [`NativePrepareError::SupersededNonceStillLive`] while
/// the planned nonce has not been consumed.
pub const fn replan_allowed(
    signer: PlannedSigner,
    superseded: TransactionInclusion,
    planned_nonce: u128,
    live_nonce: u128,
) -> Result<(), NativePrepareError> {
    match (signer, superseded) {
        (PlannedSigner::Aggregate, _) => Err(NativePrepareError::AggregateReplanRefused),
        (PlannedSigner::Role, TransactionInclusion::Succeeded { .. }) => {
            Err(NativePrepareError::SupersededAlreadySucceeded)
        }
        (
            PlannedSigner::Role,
            TransactionInclusion::Reverted { .. } | TransactionInclusion::NotFound,
        ) => {
            if live_nonce > planned_nonce {
                Ok(())
            } else {
                Err(NativePrepareError::SupersededNonceStillLive)
            }
        }
    }
}

/// Fail-closed errors while preparing LEZ v0.4.1 escrow transactions.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum NativePrepareError {
    /// Owner-only durable reservation validation or persistence failed closed.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[error("durable native reservation failed: {0}")]
    DurableReservation(#[from] DurableReservationError),
    /// The request or runtime targets a different actor process.
    #[error("request targets the wrong isolated sidecar role")]
    WrongRole,
    /// The complete runtime identity differs from the configured actor runtime.
    #[error("request runtime does not match the configured sidecar runtime")]
    WrongRuntime,
    /// The runtime or terms signer differs from the isolated key.
    #[error("runtime or escrow depositor does not match the isolated signer")]
    WrongSigner,
    /// The signed terms assign the deposit to the other participant.
    #[error("native escrow depositor role does not match the isolated sidecar")]
    WrongDepositorRole,
    /// The runtime escrow program differs from the configured deployment.
    #[error("runtime escrow program does not match the configured deployment")]
    WrongEscrowProgram,
    /// Native terms name an asset program other than the native token
    /// program (32 zero bytes).
    #[error("native terms name an asset program that is not the native token program")]
    WrongAuthenticatedTransferProgram,
    /// Another request already owns this signer's active nonce pair.
    #[error("a distinct native escrow preparation already owns the nonce reservation")]
    ActivePrepare,
    /// A supersession was requested before any native escrow pair was prepared.
    #[error("no native escrow preparation exists to supersede")]
    MissingPrepare,
    /// The named superseded pair is neither the current pair of the lineage nor
    /// an already superseded one with the same step.
    #[error("the superseded pair is not the current native escrow pair")]
    SupersededPairMismatch,
    /// The account's live nonce has not passed the planned one; nothing to re-plan.
    #[error("the superseded nonce is still the account's live nonce")]
    SupersededNonceStillLive,
    /// The transaction named as superseded is included and its action was
    /// applied: the step is done and is never planned again.
    #[error("the superseded transaction is included and succeeded")]
    SupersededAlreadySucceeded,
    /// A funding was to be planned again while the initialization it follows
    /// is not included and applied.
    #[error("the kept initialization is not included and applied")]
    SupersededInitializationNotApplied,
    /// An aggregate-signed transaction is never planned again: its account
    /// has the one nonce 0.
    #[error("an aggregate-signed transaction cannot be planned again")]
    AggregateReplanRefused,
    /// The aggregate account's live nonce is not 0: its only transaction is
    /// already spent, so nothing can be prepared for it.
    #[error("the aggregate account's only nonce is already spent")]
    AggregateNonceSpent,
    /// The pair was re-planned `MAX_NATIVE_ESCROW_REPLANS` times already.
    #[error("the native escrow pair was re-planned the maximum number of times")]
    ReplanExhausted,
    /// Another XMR claim authorization already owns this signer's nonce.
    #[error("a distinct XMR claim authorization already owns the nonce reservation")]
    ActiveXmrClaimAuthorizationPrepare,
    /// Another XMR refund owns the aggregate-authority nonce.
    #[error("a distinct XMR refund already owns the reservation")]
    ActiveXmrRefundPrepare,
    /// Another XMR punishment owns the claimant nonce.
    #[error("a distinct XMR punishment already owns the reservation")]
    ActiveXmrPunishPrepare,
    /// An XMR refund was already completed with different bytes.
    #[error("the XMR refund reservation was already completed differently")]
    ActiveXmrRefundCompletion,
    /// Another request already owns this signer's witnessed escrow nonce pair.
    #[error("a distinct witnessed escrow preparation already owns the nonce reservation")]
    ActiveWitnessedEscrowPrepare,
    /// Another revealing claim already owns this signer's active nonce.
    #[error("a distinct native revealing claim already owns the nonce reservation")]
    ActiveClaimPrepare,
    /// Another witnessed claim already owns the aggregate authority nonce.
    #[error("a distinct witnessed claim already owns the aggregate authority nonce reservation")]
    ActiveWitnessedClaimPrepare,
    /// Another fixed-destination refund already owns this planner reservation.
    #[error("a distinct native refund preparation already owns the reservation")]
    ActiveRefundPrepare,
    /// A witnessed claim was already completed with different bytes.
    #[error("the witnessed claim reservation was already completed differently")]
    ActiveWitnessedClaimCompletion,
    /// Another v2 witnessed-asset plan already owns this signer's nonce pair.
    #[error("a distinct witnessed-asset escrow preparation already owns the reservation")]
    ActiveWitnessedAssetEscrowPrepare,
    /// Another v2 witnessed-asset claim owns the aggregate account's nonce.
    #[error("a distinct witnessed-asset claim already owns the reservation")]
    ActiveWitnessedAssetClaimPrepare,
    /// A v2 witnessed-asset claim was completed with different bytes.
    #[error("the witnessed-asset claim reservation was already completed differently")]
    ActiveWitnessedAssetClaimCompletion,
    /// Another v2 witnessed-asset refund owns this planner reservation.
    #[error("a distinct witnessed-asset refund already owns the reservation")]
    ActiveWitnessedAssetRefundPrepare,
    /// The claim is assigned to another role or signer.
    #[error("native revealing claim does not belong to this isolated claimant")]
    WrongClaimant,
    /// Aggregate key/account identity or destination separation was invalid.
    #[error("witnessed claim aggregate authority binding is invalid")]
    WrongAggregateAuthority,
    /// The revealing preimage does not match the signed escrow digest.
    #[error("native revealing claim preimage does not match the signed digest")]
    WrongPreimage,
    /// The supplied Taker claim partial differs from the activated commitment.
    #[error("XMR claim partial does not match the activated commitment")]
    WrongXmrClaimPartial,
    /// The XMR terms commit another value for the claim or the refund than
    /// the one its aggregate key signs for the message the terms define.
    #[error("the terms commit another claim or refund message than the one they define")]
    CommittedMessageMismatch,
    /// The account's signing key at a nonce above 0 is not known: nothing is
    /// signed without the key the sequencer will check the witness against.
    #[error("the signer's current signing key is unavailable")]
    SigningKeyUnavailable,
    /// The official account nonce was unavailable.
    #[error("official signer nonce is unavailable")]
    NonceUnavailable,
    /// The funding nonce cannot follow the initialization nonce.
    #[error("official signer nonce cannot be incremented")]
    NonceOverflow,
    /// The escrow message could not be encoded.
    #[error("escrow message encoding failed")]
    InstructionEncoding,
    /// The protocol could not carry the exact official transaction.
    #[error("official transaction exceeds the bounded bridge protocol")]
    ProtocolEncoding,
    /// Exact bytes are not one canonical official public transaction.
    #[error("exact bytes are not a canonical LEZ v0.4.1 public transaction")]
    InvalidTransactionBytes,
    /// The official transaction hash differs from its persisted ID.
    #[error("official transaction hash differs from the persisted transaction ID")]
    WrongTransactionId,
    /// The witness set is empty, malformed, or invalid.
    #[error("official public transaction signature is invalid")]
    InvalidSignature,
}

impl From<ProtocolValueError> for NativePrepareError {
    fn from(_value: ProtocolValueError) -> Self {
        Self::ProtocolEncoding
    }
}

/// Supplies the current nonce for exactly one official public account.
#[async_trait]
pub trait NonceSource: Send + Sync {
    /// Returns the node-observed current nonce for `account_id`.
    ///
    /// # Errors
    ///
    /// Returns [`NativePrepareError::NonceUnavailable`] when the official fact
    /// cannot be obtained exactly.
    async fn account_nonce(&self, account_id: AccountId) -> Result<u128, NativePrepareError>;

    /// Returns the nonce together with the account's current signing key
    /// state: the key the account's previous transaction rotated to, held by
    /// the signature program's actor state on the account
    /// (`lee_core::signing_key::signature_program_id()`). At a nonce above 0
    /// the planner signs nothing without it: a witness is checked against
    /// this key before the transaction is exposed, exactly as the sequencer
    /// will check it. At nonce 0 there is no stored key (`None`).
    ///
    /// The default knows no key, so a source that keeps it can plan only at
    /// nonce 0; every real source overrides this method.
    ///
    /// # Errors
    ///
    /// Returns [`NativePrepareError::NonceUnavailable`] when either fact
    /// cannot be obtained exactly.
    async fn account_signing_state(
        &self,
        account_id: AccountId,
    ) -> Result<(u128, Option<SigningKeyState>), NativePrepareError> {
        Ok((self.account_nonce(account_id).await?, None))
    }
}

#[derive(Clone)]
struct ActivePrepare {
    request: PrepareNativeEscrowRequest,
    result: PrepareNativeEscrowResult,
}

/// One re-plan of the native escrow pair (D1). The original pair stays in
/// `ActivePrepare`; the lineage's current pair is the last supersession's.
#[derive(Clone)]
struct NativeEscrowSupersession {
    request: SupersedeNativeEscrowPrepareRequest,
    result: SupersedeNativeEscrowPrepareResult,
}

impl NativeEscrowSupersession {
    fn names(&self, initialization: TransactionId, funding: TransactionId) -> bool {
        self.request.superseded_initialization_transaction_id == initialization
            && self.request.superseded_funding_transaction_id == funding
    }
}

/// One re-plan of the owned revealing claim (FINDINGS 24). The original claim
/// stays in `ActiveClaimPrepare`; the lineage's current claim is the last
/// supersession's.
#[derive(Clone)]
struct ClaimSupersession {
    request: SupersedeRevealingClaimRequest,
    result: SupersedeRevealingClaimResult,
}

/// Reads the single signer nonce of one exact prepared transaction.
fn prepared_signer_nonce(
    prepared: &PreparedTransaction,
    signer: AccountId,
    zone: &[u8; 32],
) -> Result<u128, NativePrepareError> {
    sole_nonce(decode_prepared_for_signer(prepared, signer, zone)?.message())
}

fn xmr_effect_owner(effect: XmrNativeEffectV3) -> Participant {
    match effect {
        XmrNativeEffectV3::Initialize
        | XmrNativeEffectV3::Fund
        | XmrNativeEffectV3::AuthorizeClaim
        | XmrNativeEffectV3::Refund => Participant::Taker,
        XmrNativeEffectV3::Claim | XmrNativeEffectV3::Punish => Participant::Maker,
    }
}

#[derive(Default)]
struct PlannerState {
    active: Option<ActivePrepare>,
    supersessions: Vec<NativeEscrowSupersession>,
    active_xmr_escrow_v3: Option<ActiveXmrEscrowPrepareV3>,
    active_xmr_claim_authorization_v3: Option<ActiveXmrClaimAuthorizationPrepareV3>,
    active_xmr_claim_v3: Option<ActiveXmrClaimPrepareV3>,
    completed_xmr_claim_v3: Option<ActiveXmrClaimCompletionV3>,
    active_xmr_refund_v3: Option<ActiveXmrRefundPrepareV3>,
    completed_xmr_refund_v3: Option<ActiveXmrRefundCompletionV3>,
    active_xmr_punish_v3: Option<ActiveXmrPunishPrepareV3>,
    active_witnessed_escrow: Option<ActiveWitnessedEscrowPrepare>,
    active_claim: Option<ActiveClaimPrepare>,
    claim_supersessions: Vec<ClaimSupersession>,
    active_witnessed_claim: Option<ActiveWitnessedClaimPrepare>,
    completed_witnessed_claim: Option<ActiveWitnessedClaimCompletion>,
    active_refund: Option<ActiveRefundPrepare>,
    active_witnessed_asset_escrow_v2: Option<ActiveWitnessedAssetEscrowV2>,
    active_witnessed_asset_claim_v2: Option<ActiveWitnessedAssetClaimV2>,
    completed_witnessed_asset_claim_v2: Option<ActiveWitnessedAssetClaimCompletionV2>,
    active_witnessed_asset_refund_v2: Option<ActiveWitnessedAssetRefundV2>,
}

#[derive(Clone)]
struct ActiveWitnessedEscrowPrepare {
    request: PrepareWitnessedEscrowRequest,
    result: PrepareWitnessedEscrowResult,
}

#[derive(Clone)]
struct ActiveXmrEscrowPrepareV3 {
    request: PrepareNativeXmrEscrowV3Request,
    result: PrepareNativeXmrEscrowV3Result,
}

#[derive(Clone)]
struct ActiveXmrClaimAuthorizationPrepareV3 {
    request: PrepareNativeXmrClaimAuthorizationV3Request,
    result: PrepareNativeXmrClaimAuthorizationV3Result,
}

#[derive(Clone)]
struct ActiveXmrClaimPrepareV3 {
    request: PrepareNativeXmrClaimV3Request,
    result: PrepareNativeXmrClaimV3Result,
}

#[derive(Clone)]
struct ActiveXmrClaimCompletionV3 {
    request: CompleteNativeXmrClaimV3Request,
    result: CompleteNativeXmrClaimV3Result,
}

#[derive(Clone)]
struct ActiveXmrRefundPrepareV3 {
    request: PrepareNativeXmrRefundV3Request,
    result: PrepareNativeXmrRefundV3Result,
}

#[derive(Clone)]
struct ActiveXmrRefundCompletionV3 {
    request: CompleteNativeXmrRefundV3Request,
    result: CompleteNativeXmrRefundV3Result,
}

/// The current tag-17 punishment: the original reservation or its latest
/// re-plan, and how many re-plans its lineage holds.
#[derive(Clone)]
struct ActiveXmrPunishPrepareV3 {
    request: PrepareNativeXmrPunishV3Request,
    result: PrepareNativeXmrPunishV3Result,
    replans: u32,
}

/// The most re-plans of one tag-17 punishment (its lineage slots).
///
/// A punishment is re-planned only after its nonce was taken, and tag 17 has
/// no upper window: after the punish time nothing else moves the escrow, so a
/// punishment that can still land is never given up for its count (the rule
/// of issue #172). The bound only keeps the lineage finite: the Maker's actor
/// re-plans at most once per drive and drives are seconds apart, so a
/// punishment reaches it only after hours of every drive's nonce being taken.
pub(crate) const MAX_XMR_PUNISH_REPLANS: u32 = 16_384;

#[derive(Clone)]
struct ActiveClaimPrepare {
    request_sha256: [u8; 32],
    result: PrepareRevealingClaimResult,
    terms: lez_bridge_protocol::NativeEscrowTerms,
    funding_transaction_id: TransactionId,
    preimage: Zeroizing<[u8; 32]>,
}

#[derive(Clone)]
struct ActiveWitnessedClaimPrepare {
    request: PrepareWitnessedClaimRequest,
    result: PrepareWitnessedClaimResult,
}

#[derive(Clone)]
struct ActiveWitnessedClaimCompletion {
    request: CompleteWitnessedClaimRequest,
    result: CompleteWitnessedClaimResult,
}

/// The current native refund: the original reservation or its latest
/// re-plan, and the refunds of its lineage that were superseded.
#[derive(Clone)]
struct ActiveRefundPrepare {
    request: PrepareNativeRefundRequest,
    result: PrepareNativeRefundResult,
    superseded: Vec<PreparedTransaction>,
}

/// The most re-plans of one refund (its lineage slots).
///
/// On LEZ v0.4.1 a refund is signed by the depositor's account at its nonce,
/// which the account's other transactions also consume. A refund has no
/// upper window and nothing else returns the escrowed amount, so one that
/// can still land is never given up for its count; the bound only keeps the
/// lineage finite, as [`MAX_XMR_PUNISH_REPLANS`] does for the punishment.
pub(crate) const MAX_NATIVE_REFUND_REPLANS: u32 = 16_384;

#[derive(Clone)]
struct ActiveWitnessedAssetEscrowV2 {
    request: PrepareWitnessedAssetEscrowV2Request,
    result: PrepareWitnessedAssetEscrowV2Result,
}

#[derive(Clone)]
struct ActiveWitnessedAssetClaimV2 {
    request: PrepareWitnessedAssetClaimV2Request,
    result: PrepareWitnessedAssetClaimV2Result,
}

#[derive(Clone)]
struct ActiveWitnessedAssetClaimCompletionV2 {
    request: CompleteWitnessedAssetClaimV2Request,
    result: CompleteWitnessedAssetClaimV2Result,
}

/// The current v2 witnessed-asset refund and its superseded predecessors.
#[derive(Clone)]
struct ActiveWitnessedAssetRefundV2 {
    request: PrepareWitnessedAssetRefundV2Request,
    result: PrepareWitnessedAssetRefundV2Result,
    superseded: Vec<PreparedTransaction>,
}

/// Planner-owned class of a generic transaction submission.
pub(crate) enum OwnedSubmission {
    /// An established non-XMR planner path.
    Legacy,
    /// The exact durable native-XMR initialization effect.
    XmrInitialization,
    /// The exact durable native-XMR funding effect and its required predecessor.
    XmrFunding { initialization: PreparedTransaction },
    /// The exact completed durable native-XMR tag-16 refund.
    XmrRefund,
    /// The exact signed durable native-XMR tag-17 punishment.
    XmrPunish,
    /// The exact durable local-profile clock transaction.
    CurrentProfileClock,
}

/// One-role, one-signer LEZ v0.4.1 escrow planner.
///
/// Every operation is prepared as exact transaction bytes. On Linux and
/// macOS an owner-only durable store reserves those bytes before they are
/// exposed. The generic submission validator admits only active, revalidated
/// preparations. Native-XMR init, fund, and tag-16 refund submissions
/// additionally use their transaction IDs as canonical request identities
/// (init and fund are sent again only when their outcome is unknown; the
/// refund is sent again until it lands).
pub struct NativeEscrowPlanner {
    role: Participant,
    signer: Arc<dyn MessageSigner>,
    signer_account_id: AccountId,
    escrow_program_id: AccountId,
    expected_runtime: RuntimeDescriptor,
    nonce_source: Arc<dyn NonceSource>,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    durable_store: Option<DurableReservationStore>,
    clock_reservation_lock: SyncMutex<()>,
    state: Mutex<PlannerState>,
}

impl fmt::Debug for NativeEscrowPlanner {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("NativeEscrowPlanner")
            .field("role", &self.role)
            .field("signer", &self.signer)
            .field("signer_account_id", &self.signer_account_id)
            .field("escrow_program_id", &self.escrow_program_id)
            .field("expected_runtime", &self.expected_runtime)
            .field(
                "durable_store",
                &if cfg!(any(target_os = "linux", target_os = "macos")) {
                    "[REDACTED]"
                } else {
                    "unavailable"
                },
            )
            .finish_non_exhaustive()
    }
}

impl NativeEscrowPlanner {
    /// Binds the role's 32-byte account secret, role, runtime, and the
    /// escrow program's account id.
    ///
    /// # Errors
    ///
    /// Rejects cross-wired role, compatibility, signer, or program identity
    /// before retaining the secret.
    pub fn new<N>(
        role: Participant,
        signer_secret: Zeroizing<[u8; 32]>,
        escrow_program_id: AccountId,
        expected_runtime: RuntimeDescriptor,
        nonce_source: Arc<N>,
    ) -> Result<Self, NativePrepareError>
    where
        N: NonceSource + 'static,
    {
        Self::new_with_signer(
            role,
            Arc::new(KeyFileSigner::new(signer_secret)),
            escrow_program_id,
            expected_runtime,
            nonce_source,
        )
    }

    /// Binds one signer (the role's account secret or the LEZ wallet module
    /// holding it), role, runtime, and the escrow program's account id.
    ///
    /// # Errors
    ///
    /// Rejects cross-wired role, compatibility, signer, or program identity.
    pub fn new_with_signer<N>(
        role: Participant,
        signer: Arc<dyn MessageSigner>,
        escrow_program_id: AccountId,
        expected_runtime: RuntimeDescriptor,
        nonce_source: Arc<N>,
    ) -> Result<Self, NativePrepareError>
    where
        N: NonceSource + 'static,
    {
        let signer_account_id = signer.account_id();
        if expected_runtime.sidecar_role != role {
            return Err(NativePrepareError::WrongRole);
        }
        if expected_runtime.compatibility != RuntimeCompatibility::LeeV0_4_1 {
            return Err(NativePrepareError::WrongRuntime);
        }
        if expected_runtime.signer_account_id != hex32(signer_account_id) {
            return Err(NativePrepareError::WrongSigner);
        }
        if escrow_program_id == AccountId::new([0; 32])
            || expected_runtime.escrow_program_id != hex32(escrow_program_id)
        {
            return Err(NativePrepareError::WrongEscrowProgram);
        }
        let nonce_source: Arc<dyn NonceSource> = nonce_source;
        Ok(Self {
            role,
            signer,
            signer_account_id,
            escrow_program_id,
            expected_runtime,
            nonce_source,
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            durable_store: None,
            state: Mutex::new(PlannerState::default()),
            clock_reservation_lock: SyncMutex::new(()),
        })
    }

    /// Binds this planner to one existing owner-only actor state directory.
    ///
    /// The held directory descriptor and fixed reservation filename prevent
    /// path substitution after construction. Maker and taker processes must
    /// pass distinct directories.
    ///
    /// # Errors
    ///
    /// Returns the same configuration errors as [`Self::new`] and rejects a
    /// symlinked, non-directory, foreign-owned, or non-`0700` state directory.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub fn new_durable<N, P>(
        role: Participant,
        signer_secret: Zeroizing<[u8; 32]>,
        escrow_program_id: AccountId,
        expected_runtime: RuntimeDescriptor,
        nonce_source: Arc<N>,
        state_directory: P,
    ) -> Result<Self, NativePrepareError>
    where
        N: NonceSource + 'static,
        P: AsRef<Path>,
    {
        Self::new_durable_with_signer(
            role,
            Arc::new(KeyFileSigner::new(signer_secret)),
            escrow_program_id,
            expected_runtime,
            nonce_source,
            state_directory,
        )
    }

    /// [`Self::new_durable`] with any signer ([`Self::new_with_signer`]).
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`Self::new_durable`].
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub fn new_durable_with_signer<N, P>(
        role: Participant,
        signer: Arc<dyn MessageSigner>,
        escrow_program_id: AccountId,
        expected_runtime: RuntimeDescriptor,
        nonce_source: Arc<N>,
        state_directory: P,
    ) -> Result<Self, NativePrepareError>
    where
        N: NonceSource + 'static,
        P: AsRef<Path>,
    {
        let mut planner = Self::new_with_signer(
            role,
            signer,
            escrow_program_id,
            expected_runtime,
            nonce_source,
        )?;
        planner.durable_store = Some(DurableReservationStore::open(state_directory.as_ref())?);
        Ok(planner)
    }

    /// The escrow program's account id this planner is bound to.
    #[must_use]
    pub const fn escrow_program_id(&self) -> AccountId {
        self.escrow_program_id
    }

    /// The account this planner signs for.
    #[must_use]
    pub const fn signer_account_id(&self) -> AccountId {
        self.signer_account_id
    }

    fn escrow_program_hex(&self) -> Hex32 {
        hex32(self.escrow_program_id)
    }

    fn address(&self, swap_id: Hex32) -> EscrowAddress {
        EscrowAddress::new(self.escrow_program_id, *swap_id.as_bytes())
    }

    /// The zone this planner signs in and checks signatures in: the zone of
    /// its runtime descriptor's channel and genesis block. The runtime
    /// boundary refuses a sequencer whose `getZoneId` is another.
    fn zone(&self) -> [u8; 32] {
        descriptor_zone(&self.expected_runtime)
    }

    /// The signer's live nonce and, when the source knows it, the signing
    /// key the account currently holds.
    async fn signer_state(&self) -> Result<(u128, Option<SigningKeyState>), NativePrepareError> {
        self.nonce_source
            .account_signing_state(self.signer_account_id)
            .await
    }

    /// An aggregate account signs exactly one transaction, at nonce 0. A
    /// live nonce above 0 means that transaction is already spent (included,
    /// applied or reverted): nothing can be prepared for the account.
    async fn require_unspent_aggregate(
        &self,
        authority: AccountId,
    ) -> Result<(), NativePrepareError> {
        if self.nonce_source.account_nonce(authority).await? == 0 {
            Ok(())
        } else {
            Err(NativePrepareError::AggregateNonceSpent)
        }
    }

    /// Durably reserves one signed, balance-conserving local-profile clock transaction.
    ///
    /// # Errors
    ///
    /// `nonce` and `stored_key` are the sender's nonce and signing key read
    /// together ([`NonceSource::account_signing_state`]).
    ///
    /// Rejects role/runtime/terms/recipient/cutoff drift, any second per-swap
    /// reservation, or nonce, encoding, signature, and durable-state failures.
    #[allow(
        clippy::too_many_arguments,
        reason = "all exact live snapshots are independently bound into one durable reservation"
    )]
    pub fn prepare_current_profile_clock(
        &self,
        request: &PrepareCurrentProfileClockRequest,
        nonce: u128,
        stored_key: Option<SigningKeyState>,
        clock_before: ChainClock,
        sender_before: CurrentProfileClockAccountSnapshot,
        recipient_before: CurrentProfileClockAccountSnapshot,
        metadata_account_sha256_before: Hex32,
        custody_account_sha256_before: Hex32,
    ) -> Result<PrepareCurrentProfileClockResult, NativePrepareError> {
        self.validate_current_profile_clock_request(request)?;
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            let _reservation_guard = self
                .clock_reservation_lock
                .lock()
                .map_err(|_| NativePrepareError::InvalidTransactionBytes)?;
            let store = self
                .durable_store
                .as_ref()
                .ok_or(NativePrepareError::InvalidTransactionBytes)?;
            if let Some((stored_request, stored_result)) = store
                .load::<PrepareCurrentProfileClockRequest, PrepareCurrentProfileClockResult>(
                    ReservationKind::XmrCurrentProfileClockV1,
                )?
            {
                self.validate_prepared_current_profile_clock(&stored_request, &stored_result)?;
                if &stored_request != request {
                    return Err(NativePrepareError::ActivePrepare);
                }
                return Ok(stored_result);
            }
            let transaction = self.prepare_message(
                self.current_profile_clock_message(request, nonce),
                stored_key,
            )?;
            let result = PrepareCurrentProfileClockResult {
                context: request.context.clone(),
                runtime: request.runtime.clone(),
                terms: request.terms,
                recipient_account_id: request.recipient_account_id,
                exclusive_punish_at_ms: request.exclusive_punish_at_ms,
                transaction,
                clock_before,
                sender_before,
                recipient_before,
                metadata_account_sha256_before,
                custody_account_sha256_before,
            };
            self.validate_prepared_current_profile_clock(request, &result)?;
            match store.create(ReservationKind::XmrCurrentProfileClockV1, request, &result) {
                Ok(()) => Ok(result),
                Err(DurableReservationError::AlreadyReserved) => {
                    let (stored_request, stored_result) = store
                        .load::<PrepareCurrentProfileClockRequest, PrepareCurrentProfileClockResult>(
                            ReservationKind::XmrCurrentProfileClockV1,
                        )?
                        .ok_or(DurableReservationError::CorruptReservation)?;
                    self.validate_prepared_current_profile_clock(&stored_request, &stored_result)?;
                    if stored_request != *request {
                        return Err(NativePrepareError::ActivePrepare);
                    }
                    Ok(stored_result)
                }
                Err(error) => Err(error.into()),
            }
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let _ = (nonce, stored_key);
            Err(NativePrepareError::InvalidTransactionBytes)
        }
    }

    fn validate_current_profile_clock_request(
        &self,
        request: &PrepareCurrentProfileClockRequest,
    ) -> Result<(), NativePrepareError> {
        let terms = request.terms.to_input();
        request
            .terms
            .validate_runtime_binding(&request.context, &request.runtime)?;
        if self.role != Participant::Taker
            || request.context.sidecar_role != Participant::Taker
            || request.runtime != self.expected_runtime
            || request.runtime.signer_account_id != terms.depositor_account_id
            || request.recipient_account_id != terms.claimant_account_id
            || request.exclusive_punish_at_ms != terms.punish_at_ms
            || terms.authenticated_transfer_program_id != native_asset_program()
        {
            return Err(NativePrepareError::WrongRuntime);
        }
        Ok(())
    }

    fn current_profile_clock_message(
        &self,
        request: &PrepareCurrentProfileClockRequest,
        nonce: u128,
    ) -> Message {
        // The recipient is the escrow's claimant: an account that exists.
        native_transfer(
            self.signer_account_id,
            account(request.recipient_account_id),
            1,
            nonce,
            None,
        )
    }

    /// Revalidates one exact durable local clock preparation.
    ///
    /// # Errors
    ///
    /// Rejects any request, snapshot, transaction, nonce, signer, or runtime drift.
    pub fn validate_prepared_current_profile_clock(
        &self,
        request: &PrepareCurrentProfileClockRequest,
        result: &PrepareCurrentProfileClockResult,
    ) -> Result<(), NativePrepareError> {
        self.validate_current_profile_clock_request(request)?;
        if result.context != request.context
            || result.runtime != request.runtime
            || result.terms != request.terms
            || result.recipient_account_id != request.recipient_account_id
            || result.exclusive_punish_at_ms != request.exclusive_punish_at_ms
            || result.clock_before.block_hash.as_bytes() == &[0; 32]
            || result.clock_before.timestamp_ms == 0
            || result.clock_before.timestamp_ms >= result.exclusive_punish_at_ms
            || result.sender_before.account_id != result.runtime.signer_account_id
            || result.sender_before.program_owner != native_asset_program()
            || result.sender_before.balance == 0
            || result.sender_before.account_sha256.as_bytes() == &[0; 32]
            || result.recipient_before.account_id != result.recipient_account_id
            || result.recipient_before.program_owner != native_asset_program()
            || result.recipient_before.account_sha256.as_bytes() == &[0; 32]
            || result.metadata_account_sha256_before.as_bytes() == &[0; 32]
            || result.custody_account_sha256_before.as_bytes() == &[0; 32]
        {
            return Err(NativePrepareError::InvalidTransactionBytes);
        }
        let transaction =
            decode_prepared_for_signer(&result.transaction, self.signer_account_id, &self.zone())?;
        let nonce = sole_nonce(transaction.message())?;
        if nonce != result.sender_before.nonce
            || transaction.message() != &self.current_profile_clock_message(request, nonce)
        {
            return Err(NativePrepareError::InvalidTransactionBytes);
        }
        Ok(())
    }

    /// Proves a supplied clock preparation is the exact create-once durable reservation.
    ///
    /// # Errors
    ///
    /// Rejects missing, changed, malformed, or cross-run durable state.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub fn validate_durable_current_profile_clock(
        &self,
        result: &PrepareCurrentProfileClockResult,
    ) -> Result<(), NativePrepareError> {
        let store = self
            .durable_store
            .as_ref()
            .ok_or(NativePrepareError::InvalidTransactionBytes)?;
        let (stored_request, stored_result) = store
            .load::<PrepareCurrentProfileClockRequest, PrepareCurrentProfileClockResult>(
                ReservationKind::XmrCurrentProfileClockV1,
            )?
            .ok_or(NativePrepareError::InvalidTransactionBytes)?;
        self.validate_prepared_current_profile_clock(&stored_request, &stored_result)?;
        if &stored_result != result
            || result.sender_before.account_id != result.runtime.signer_account_id
            || result.recipient_before.account_id != result.recipient_account_id
            || result.sender_before.program_owner != native_asset_program()
            || result.recipient_before.program_owner != native_asset_program()
            || result.metadata_account_sha256_before == Hex32::from_bytes([0; 32])
            || result.custody_account_sha256_before == Hex32::from_bytes([0; 32])
        {
            return Err(NativePrepareError::InvalidTransactionBytes);
        }
        Ok(())
    }

    /// Prepares and caches one signed initialization/funding nonce pair.
    ///
    /// An identical replay returns the originally signed exact bytes. A
    /// distinct request fails closed while this one-swap signer instance lives.
    /// Durable per-operation reservations and concurrent swaps remain required
    /// before this fail-closed foundation can become a submitting sidecar.
    ///
    /// # Errors
    ///
    /// Rejects identity drift before consulting the nonce source, nonce
    /// overflow, instruction/transaction encoding failure, and a distinct
    /// active reservation.
    pub async fn prepare(
        &self,
        request: PrepareNativeEscrowRequest,
    ) -> Result<PrepareNativeEscrowResult, NativePrepareError> {
        self.validate_request(&request)?;
        let mut state = self.state.lock().await;
        if state.active_witnessed_escrow.is_some() || state.active_xmr_escrow_v3.is_some() {
            return Err(NativePrepareError::ActivePrepare);
        }
        if let Some(active) = state.active.as_ref() {
            return if active.request == request {
                Ok(active.result.clone())
            } else {
                Err(NativePrepareError::ActivePrepare)
            };
        }

        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(recovered) = self.recover_durable(&request)? {
            state.supersessions = self.recover_supersessions(&request, &recovered)?;
            state.active = Some(ActivePrepare {
                request,
                result: recovered.clone(),
            });
            return Ok(recovered);
        }

        let (initialization_nonce, stored_key) = self.signer_state().await?;
        let funding_nonce = initialization_nonce
            .checked_add(1)
            .ok_or(NativePrepareError::NonceOverflow)?;
        let result = self.plan_pair(&request, initialization_nonce, funding_nonce, stored_key)?;
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(store) = self.durable_store.as_ref()
            && let Err(error) = store.create(ReservationKind::NativeEscrow, &request, &result)
        {
            if error == DurableReservationError::AlreadyReserved {
                let recovered = self
                    .recover_durable(&request)?
                    .ok_or(DurableReservationError::CorruptReservation)?;
                state.supersessions = self.recover_supersessions(&request, &recovered)?;
                state.active = Some(ActivePrepare {
                    request,
                    result: recovered.clone(),
                });
                return Ok(recovered);
            }
            return Err(error.into());
        }
        state.supersessions.clear();
        state.active = Some(ActivePrepare {
            request,
            result: result.clone(),
        });
        Ok(result)
    }

    /// Re-plans the native escrow pair after its nonce was consumed
    /// ([`lez_bridge_protocol::SubmissionOutcome::Superseded`]) or one of its
    /// transactions reverted.
    ///
    /// The caller classifies both transactions of the lineage's current pair
    /// by hash first and passes what the chain says about them
    /// (`initialization`, `funding`); the planner only compares nonces. Step
    /// `Fund` keeps the initialization, which must be included and applied,
    /// and plans a new funding; step `Initialize` plans a fresh consecutive
    /// pair. A transaction that succeeded is never planned again; a reverted
    /// one may be, at the live nonce; one that is not found only once the
    /// live nonce is above its own ([`replan_allowed`]).
    ///
    /// The original pair stays reserved; each re-plan is its own durable
    /// lineage slot. A request naming a pair that is already superseded (any
    /// slot) with the same step returns that slot's pair again with the
    /// caller's context echoed, so a replay never spends another nonce.
    ///
    /// # Errors
    ///
    /// Rejects role/runtime drift, a missing preparation, a pair that is not
    /// the lineage's current one, a superseded transaction that succeeded, a
    /// kept initialization that is not applied, a nonce the account has not
    /// passed, the sixth re-plan, and every durable reservation failure.
    pub async fn supersede(
        &self,
        request: SupersedeNativeEscrowPrepareRequest,
        initialization: TransactionInclusion,
        funding: TransactionInclusion,
    ) -> Result<SupersedeNativeEscrowPrepareResult, NativePrepareError> {
        let mut state = self.state.lock().await;
        let active = state
            .active
            .as_ref()
            .ok_or(NativePrepareError::MissingPrepare)?
            .clone();
        self.validate_supersede_request(&active.request, &request)?;
        if let Some(replayed) = Self::replayed_supersession_in(&state, &request)? {
            return Ok(replayed);
        }
        let (current_initialization, current_funding) = Self::current_pair_in(&state, &active);
        if request.superseded_initialization_transaction_id != current_initialization.transaction_id
            || request.superseded_funding_transaction_id != current_funding.transaction_id
        {
            return Err(NativePrepareError::SupersededPairMismatch);
        }
        let replan_index = u32::try_from(state.supersessions.len())
            .ok()
            .and_then(|count| count.checked_add(1))
            .filter(|index| *index <= MAX_NATIVE_ESCROW_REPLANS)
            .ok_or(NativePrepareError::ReplanExhausted)?;
        let (live_nonce, stored_key) = self.signer_state().await?;
        let (superseded_nonce, initialization, funding) = self.replan_superseded(
            &active.request,
            (&current_initialization, &current_funding),
            request.step,
            (live_nonce, stored_key),
            (initialization, funding),
        )?;
        let result = SupersedeNativeEscrowPrepareResult::new(
            request.context.clone(),
            request.superseded_initialization_transaction_id,
            request.superseded_funding_transaction_id,
            superseded_nonce,
            live_nonce,
            replan_index,
            initialization,
            funding,
        );
        self.validate_supersession(
            &active.request,
            (&current_initialization, &current_funding),
            &request,
            &result,
        )?;
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(store) = self.durable_store.as_ref() {
            let kind = ReservationKind::native_escrow_supersession(replan_index)
                .ok_or(NativePrepareError::ReplanExhausted)?;
            match store.create(kind, &request, &result) {
                Ok(()) => {}
                Err(DurableReservationError::AlreadyReserved) => {
                    // Another process of this signer re-planned first; adopt
                    // its slot if it answers the same supersession.
                    let (adopted, answer) = self.adopt_reserved_supersession(
                        store,
                        kind,
                        &active.request,
                        (&current_initialization, &current_funding),
                        &request,
                    )?;
                    state.supersessions.push(adopted);
                    return Ok(answer);
                }
                Err(error) => return Err(error.into()),
            }
        }
        state.supersessions.push(NativeEscrowSupersession {
            request,
            result: result.clone(),
        });
        Ok(result)
    }

    /// Plans the re-planned pair at the live nonce: the kept initialization
    /// and a new funding (step `Fund`), or a fresh consecutive pair (step
    /// `Initialize`). Returns the superseded step's nonce with the pair.
    fn replan_superseded(
        &self,
        active_request: &PrepareNativeEscrowRequest,
        current: (&PreparedTransaction, &PreparedTransaction),
        step: NativeEscrowStep,
        live: (u128, Option<SigningKeyState>),
        inclusion: (TransactionInclusion, TransactionInclusion),
    ) -> Result<(u128, PreparedTransaction, PreparedTransaction), NativePrepareError> {
        let (current_initialization, current_funding) = current;
        let (live_nonce, stored_key) = live;
        let (initialization_inclusion, funding_inclusion) = inclusion;
        let initialization_nonce =
            prepared_signer_nonce(current_initialization, self.signer_account_id, &self.zone())?;
        let funding_nonce =
            prepared_signer_nonce(current_funding, self.signer_account_id, &self.zone())?;
        match step {
            NativeEscrowStep::Fund => {
                // A funding follows only an applied initialization: after a
                // reverted or absent one no funding can succeed.
                if !matches!(
                    initialization_inclusion,
                    TransactionInclusion::Succeeded { .. }
                ) {
                    return Err(NativePrepareError::SupersededInitializationNotApplied);
                }
                replan_allowed(
                    PlannedSigner::Role,
                    funding_inclusion,
                    funding_nonce,
                    live_nonce,
                )?;
                let (_, funding_message) =
                    self.plan_messages(active_request, initialization_nonce, live_nonce)?;
                Ok((
                    funding_nonce,
                    current_initialization.clone(),
                    self.prepare_message(funding_message, stored_key)?,
                ))
            }
            NativeEscrowStep::Initialize => {
                if matches!(funding_inclusion, TransactionInclusion::Succeeded { .. }) {
                    return Err(NativePrepareError::SupersededAlreadySucceeded);
                }
                replan_allowed(
                    PlannedSigner::Role,
                    initialization_inclusion,
                    initialization_nonce,
                    live_nonce,
                )?;
                let next = live_nonce
                    .checked_add(1)
                    .ok_or(NativePrepareError::NonceOverflow)?;
                let pair = self.plan_pair(active_request, live_nonce, next, stored_key)?;
                Ok((initialization_nonce, pair.initialization, pair.funding))
            }
        }
    }

    /// Adopts a lineage slot another process reserved first, when it answers
    /// the same supersession; the caller's context is echoed in the answer.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn adopt_reserved_supersession(
        &self,
        store: &DurableReservationStore,
        kind: ReservationKind,
        active_request: &PrepareNativeEscrowRequest,
        current: (&PreparedTransaction, &PreparedTransaction),
        request: &SupersedeNativeEscrowPrepareRequest,
    ) -> Result<(NativeEscrowSupersession, SupersedeNativeEscrowPrepareResult), NativePrepareError>
    {
        let (stored_request, stored_result) = store
            .load::<SupersedeNativeEscrowPrepareRequest, SupersedeNativeEscrowPrepareResult>(kind)?
            .ok_or(DurableReservationError::CorruptReservation)?;
        self.validate_supersede_request(active_request, &stored_request)?;
        self.validate_supersession(active_request, current, &stored_request, &stored_result)?;
        if stored_request.step != request.step
            || stored_request.superseded_initialization_transaction_id
                != request.superseded_initialization_transaction_id
            || stored_request.superseded_funding_transaction_id
                != request.superseded_funding_transaction_id
        {
            return Err(NativePrepareError::ActivePrepare);
        }
        let mut answer = stored_result.clone();
        answer.context = request.context.clone();
        Ok((
            NativeEscrowSupersession {
                request: stored_request,
                result: stored_result,
            },
            answer,
        ))
    }

    /// Returns the stored answer when `request` names a pair this lineage has
    /// already superseded with the same step (the caller's context echoed),
    /// without a node call. `None` means a fresh supersession.
    ///
    /// # Errors
    ///
    /// Rejects role/runtime drift, a missing preparation, and the same pair
    /// named with a different step.
    pub async fn replayed_supersession(
        &self,
        request: &SupersedeNativeEscrowPrepareRequest,
    ) -> Result<Option<SupersedeNativeEscrowPrepareResult>, NativePrepareError> {
        let state = self.state.lock().await;
        let active = state
            .active
            .as_ref()
            .ok_or(NativePrepareError::MissingPrepare)?;
        self.validate_supersede_request(&active.request, request)?;
        Self::replayed_supersession_in(&state, request)
    }

    /// Returns the lineage's current pair after checking that `request` names
    /// it, for the runtime's inclusion check before a fresh supersession.
    ///
    /// # Errors
    ///
    /// Rejects role/runtime drift, a missing preparation, a pair that is not
    /// the current one, and an exhausted lineage.
    pub async fn current_pair_for_supersession(
        &self,
        request: &SupersedeNativeEscrowPrepareRequest,
    ) -> Result<(PreparedTransaction, PreparedTransaction), NativePrepareError> {
        let state = self.state.lock().await;
        let active = state
            .active
            .as_ref()
            .ok_or(NativePrepareError::MissingPrepare)?;
        self.validate_supersede_request(&active.request, request)?;
        let (initialization, funding) = Self::current_pair_in(&state, active);
        if request.superseded_initialization_transaction_id != initialization.transaction_id
            || request.superseded_funding_transaction_id != funding.transaction_id
        {
            return Err(NativePrepareError::SupersededPairMismatch);
        }
        if state.supersessions.len() >= MAX_NATIVE_ESCROW_REPLANS as usize {
            return Err(NativePrepareError::ReplanExhausted);
        }
        Ok((initialization, funding))
    }

    /// The signer nonce planned into `prepared` when it is one transaction of
    /// the native escrow lineage (original or any re-plan); `None` otherwise.
    ///
    /// # Errors
    ///
    /// Rejects lineage bytes that no longer decode for the isolated signer.
    pub async fn native_escrow_planned_nonce(
        &self,
        prepared: &PreparedTransaction,
    ) -> Result<Option<u128>, NativePrepareError> {
        let state = self.state.lock().await;
        if !Self::lineage_contains(&state, prepared) {
            return Ok(None);
        }
        prepared_signer_nonce(prepared, self.signer_account_id, &self.zone()).map(Some)
    }

    /// When `prepared` is an initialization of the native escrow lineage (the
    /// original pair's or a re-plan's): the swap id its escrow accounts are
    /// derived from, and the lineage's other initializations.
    pub async fn native_escrow_initialization(
        &self,
        prepared: &PreparedTransaction,
    ) -> Option<(Hex32, Vec<PreparedTransaction>)> {
        let state = self.state.lock().await;
        let active = state.active.as_ref()?;
        let initializations = std::iter::once(&active.result.initialization)
            .chain(
                state
                    .supersessions
                    .iter()
                    .map(|supersession| &supersession.result.initialization),
            )
            .collect::<Vec<_>>();
        if !initializations.contains(&prepared) {
            return None;
        }
        let others = initializations
            .into_iter()
            .filter(|initialization| *initialization != prepared)
            .cloned()
            .collect();
        Some((active.request.terms.swap_id(), others))
    }

    /// The isolated signer's nonce as the node reports it now.
    ///
    /// # Errors
    ///
    /// Returns [`NativePrepareError::NonceUnavailable`] when the node fact
    /// cannot be obtained.
    pub async fn live_signer_nonce(&self) -> Result<u128, NativePrepareError> {
        self.nonce_source
            .account_nonce(self.signer_account_id)
            .await
    }

    fn current_pair_in(
        state: &PlannerState,
        active: &ActivePrepare,
    ) -> (PreparedTransaction, PreparedTransaction) {
        state.supersessions.last().map_or_else(
            || {
                (
                    active.result.initialization.clone(),
                    active.result.funding.clone(),
                )
            },
            |last| {
                (
                    last.result.initialization.clone(),
                    last.result.funding.clone(),
                )
            },
        )
    }

    fn lineage_contains(state: &PlannerState, prepared: &PreparedTransaction) -> bool {
        state.active.as_ref().is_some_and(|active| {
            &active.result.initialization == prepared || &active.result.funding == prepared
        }) || state.supersessions.iter().any(|supersession| {
            &supersession.result.initialization == prepared
                || &supersession.result.funding == prepared
        })
    }

    fn lineage_pair(
        state: &PlannerState,
        initialization_transaction_id: TransactionId,
        funding_transaction_id: TransactionId,
    ) -> Option<(PreparedTransaction, PreparedTransaction)> {
        let active = state.active.as_ref()?;
        if active.result.initialization.transaction_id == initialization_transaction_id
            && active.result.funding.transaction_id == funding_transaction_id
        {
            return Some((
                active.result.initialization.clone(),
                active.result.funding.clone(),
            ));
        }
        state
            .supersessions
            .iter()
            .find(|supersession| {
                supersession.result.initialization.transaction_id == initialization_transaction_id
                    && supersession.result.funding.transaction_id == funding_transaction_id
            })
            .map(|found| {
                (
                    found.result.initialization.clone(),
                    found.result.funding.clone(),
                )
            })
    }

    fn replayed_supersession_in(
        state: &PlannerState,
        request: &SupersedeNativeEscrowPrepareRequest,
    ) -> Result<Option<SupersedeNativeEscrowPrepareResult>, NativePrepareError> {
        let Some(found) = state.supersessions.iter().find(|supersession| {
            supersession.names(
                request.superseded_initialization_transaction_id,
                request.superseded_funding_transaction_id,
            )
        }) else {
            return Ok(None);
        };
        if found.request.step != request.step {
            return Err(NativePrepareError::SupersededPairMismatch);
        }
        let mut result = found.result.clone();
        result.context = request.context.clone();
        Ok(Some(result))
    }

    fn validate_supersede_request(
        &self,
        active_request: &PrepareNativeEscrowRequest,
        request: &SupersedeNativeEscrowPrepareRequest,
    ) -> Result<(), NativePrepareError> {
        if request.context.sidecar_role != self.role || request.runtime.sidecar_role != self.role {
            return Err(NativePrepareError::WrongRole);
        }
        if request.runtime != self.expected_runtime
            || request.runtime != active_request.runtime
            || request.context.run_id != active_request.context.run_id
            || request.context.sidecar_role != active_request.context.sidecar_role
        {
            return Err(NativePrepareError::WrongRuntime);
        }
        if request.superseded_initialization_transaction_id
            == request.superseded_funding_transaction_id
        {
            return Err(NativePrepareError::InvalidTransactionBytes);
        }
        Ok(())
    }

    /// Validates one supersession against the pair it replaces: the kept or
    /// re-planned initialization, the funding at the reported nonce, both
    /// messages rebuilt from the original terms, and the echoed identities.
    fn validate_supersession(
        &self,
        active_request: &PrepareNativeEscrowRequest,
        predecessor: (&PreparedTransaction, &PreparedTransaction),
        request: &SupersedeNativeEscrowPrepareRequest,
        result: &SupersedeNativeEscrowPrepareResult,
    ) -> Result<(), NativePrepareError> {
        let (predecessor_initialization, predecessor_funding) = predecessor;
        if result.context != request.context
            || result.superseded_initialization_transaction_id
                != request.superseded_initialization_transaction_id
            || result.superseded_funding_transaction_id != request.superseded_funding_transaction_id
            || result.superseded_initialization_transaction_id
                != predecessor_initialization.transaction_id
            || result.superseded_funding_transaction_id != predecessor_funding.transaction_id
            || result.replan_index == 0
            || result.replan_index > MAX_NATIVE_ESCROW_REPLANS
            || result.initialization == result.funding
            || result.initialization.transaction_id == result.funding.transaction_id
            || result.replanned_nonce <= result.superseded_nonce
        {
            return Err(NativePrepareError::InvalidTransactionBytes);
        }
        let initialization = decode_prepared_for_signer(
            &result.initialization,
            self.signer_account_id,
            &self.zone(),
        )?;
        let funding =
            decode_prepared_for_signer(&result.funding, self.signer_account_id, &self.zone())?;
        let initialization_nonce = sole_nonce(initialization.message())?;
        let funding_nonce = sole_nonce(funding.message())?;
        let consistent = match request.step {
            NativeEscrowStep::Fund => {
                &result.initialization == predecessor_initialization
                    && result.superseded_nonce
                        == prepared_signer_nonce(
                            predecessor_funding,
                            self.signer_account_id,
                            &self.zone(),
                        )?
                    && result.replanned_nonce == funding_nonce
            }
            NativeEscrowStep::Initialize => {
                initialization_nonce.checked_add(1) == Some(funding_nonce)
                    && result.superseded_nonce
                        == prepared_signer_nonce(
                            predecessor_initialization,
                            self.signer_account_id,
                            &self.zone(),
                        )?
                    && result.replanned_nonce == initialization_nonce
            }
        };
        if !consistent {
            return Err(NativePrepareError::InvalidTransactionBytes);
        }
        let (expected_initialization, expected_funding) =
            self.plan_messages(active_request, initialization_nonce, funding_nonce)?;
        if initialization.message() != &expected_initialization
            || funding.message() != &expected_funding
        {
            return Err(NativePrepareError::InvalidTransactionBytes);
        }
        Ok(())
    }

    /// Loads the durable lineage slots 1..k in order after the original pair
    /// was recovered; a slot present after an absent one is corrupt state.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn recover_supersessions(
        &self,
        request: &PrepareNativeEscrowRequest,
        original: &PrepareNativeEscrowResult,
    ) -> Result<Vec<NativeEscrowSupersession>, NativePrepareError> {
        let Some(store) = self.durable_store.as_ref() else {
            return Ok(Vec::new());
        };
        let mut supersessions = Vec::new();
        let mut predecessor = (original.initialization.clone(), original.funding.clone());
        let mut absent_from = None;
        for index in 1..=MAX_NATIVE_ESCROW_REPLANS {
            let kind = ReservationKind::native_escrow_supersession(index)
                .ok_or(NativePrepareError::ReplanExhausted)?;
            let loaded = store
                .load::<SupersedeNativeEscrowPrepareRequest, SupersedeNativeEscrowPrepareResult>(
                    kind,
                )?;
            match (loaded, absent_from) {
                (None, None) => absent_from = Some(index),
                (None, Some(_)) => {}
                (Some(_), Some(_)) => {
                    return Err(DurableReservationError::CorruptReservation.into());
                }
                (Some((stored_request, stored_result)), None) => {
                    self.validate_supersede_request(request, &stored_request)?;
                    self.validate_supersession(
                        request,
                        (&predecessor.0, &predecessor.1),
                        &stored_request,
                        &stored_result,
                    )?;
                    if stored_result.replan_index != index {
                        return Err(DurableReservationError::CorruptReservation.into());
                    }
                    predecessor = (
                        stored_result.initialization.clone(),
                        stored_result.funding.clone(),
                    );
                    supersessions.push(NativeEscrowSupersession {
                        request: stored_request,
                        result: stored_result,
                    });
                }
            }
        }
        Ok(supersessions)
    }

    /// Prepares and durably reserves the exact XMR-native initialization/funding pair.
    ///
    /// The Taker is the only accepted role and signer. Both signed transactions
    /// are constructed from the checked generated v0.2 ABI, use consecutive
    /// depositor nonces, and are persisted before either exact byte string is
    /// returned. Preparation never submits either transaction.
    ///
    /// # Errors
    ///
    /// Rejects role, runtime, signer, program, PDA, aggregate-authority,
    /// instruction, nonce, signature, exact-byte, or durable reservation drift.
    pub async fn prepare_native_xmr_escrow_v3(
        &self,
        request: &PrepareNativeXmrEscrowV3Request,
    ) -> Result<PrepareNativeXmrEscrowV3Result, NativePrepareError> {
        self.validate_xmr_escrow_v3_request(request)?;
        let mut state = self.state.lock().await;
        if state.active.is_some() || state.active_witnessed_escrow.is_some() {
            return Err(NativePrepareError::ActivePrepare);
        }
        if let Some(active) = state.active_xmr_escrow_v3.as_ref() {
            return if &active.request == request {
                Ok(active.result.clone())
            } else {
                Err(NativePrepareError::ActivePrepare)
            };
        }

        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(recovered) = self.recover_durable_xmr_escrow_v3(request)? {
            state.active_xmr_escrow_v3 = Some(ActiveXmrEscrowPrepareV3 {
                request: request.clone(),
                result: recovered.clone(),
            });
            return Ok(recovered);
        }

        let (initialization_nonce, stored_key) = self.signer_state().await?;
        let funding_nonce = initialization_nonce
            .checked_add(1)
            .ok_or(NativePrepareError::NonceOverflow)?;
        let result =
            self.plan_xmr_escrow_v3_pair(request, initialization_nonce, funding_nonce, stored_key)?;
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(store) = self.durable_store.as_ref()
            && let Err(error) = store.create(ReservationKind::XmrNativeEscrowV3, request, &result)
        {
            if error == DurableReservationError::AlreadyReserved {
                let recovered = self
                    .recover_durable_xmr_escrow_v3(request)?
                    .ok_or(DurableReservationError::CorruptReservation)?;
                state.active_xmr_escrow_v3 = Some(ActiveXmrEscrowPrepareV3 {
                    request: request.clone(),
                    result: recovered.clone(),
                });
                return Ok(recovered);
            }
            return Err(error.into());
        }
        state.active_xmr_escrow_v3 = Some(ActiveXmrEscrowPrepareV3 {
            request: request.clone(),
            result: result.clone(),
        });
        Ok(result)
    }

    /// Prepares and durably reserves the exact Taker claim-partial publication.
    ///
    /// The transaction is derived only from an exact durable XMR escrow
    /// reservation. Its nonce is the signer's live nonce, read once, and at
    /// least the reserved funding nonce plus one (while the funding is not
    /// yet included, the live nonce is still its own): no agreement commits
    /// tag 14's message, and the Taker's LEZ owner is a Node's signer, which
    /// its other swaps use between tag 13 and tag 14. This method performs no
    /// submission. Exact replay returns the same signed bytes after restart.
    ///
    /// # Errors
    ///
    /// Rejects role, runtime, terms, claim-partial commitment, durable escrow,
    /// nonce, generated ABI, signature, canonical bytes, or reservation drift.
    pub async fn prepare_native_xmr_claim_authorization_v3(
        &self,
        request: &PrepareNativeXmrClaimAuthorizationV3Request,
    ) -> Result<PrepareNativeXmrClaimAuthorizationV3Result, NativePrepareError> {
        self.validate_xmr_claim_authorization_v3_request(request)?;
        let mut state = self.state.lock().await;
        if let Some(active) = state.active_xmr_claim_authorization_v3.as_ref() {
            return if &active.request == request {
                self.validate_prepared_native_xmr_claim_authorization_v3(
                    &active.request,
                    &active.result,
                )?;
                #[cfg(any(target_os = "linux", target_os = "macos"))]
                if self.durable_store.is_some() {
                    let recovered = self
                        .recover_durable_xmr_claim_authorization_v3(request)?
                        .ok_or(DurableReservationError::CorruptReservation)?;
                    if recovered != active.result {
                        return Err(NativePrepareError::InvalidTransactionBytes);
                    }
                }
                Ok(active.result.clone())
            } else {
                Err(NativePrepareError::ActiveXmrClaimAuthorizationPrepare)
            };
        }

        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(recovered) = self.recover_durable_xmr_claim_authorization_v3(request)? {
            state.active_xmr_claim_authorization_v3 = Some(ActiveXmrClaimAuthorizationPrepareV3 {
                request: request.clone(),
                result: recovered.clone(),
            });
            return Ok(recovered);
        }

        let (lowest, funding_next_key) = self.xmr_claim_authorization_lowest_nonce(request)?;
        let (live_nonce, live_key) = self.signer_state().await?;
        let authorization_nonce = live_nonce.max(lowest);
        // The key read with the live nonce is the key of that nonce only;
        // one past the reserved funding, the key is the one the funding
        // rotates to.
        let stored_key = if authorization_nonce == live_nonce {
            live_key
        } else {
            Some(funding_next_key)
        };
        let result =
            self.plan_xmr_claim_authorization_v3(request, authorization_nonce, stored_key)?;
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(store) = self.durable_store.as_ref()
            && let Err(error) = store.create(
                ReservationKind::XmrNativeClaimAuthorizationV3,
                request,
                &result,
            )
        {
            if error == DurableReservationError::AlreadyReserved {
                let recovered = self
                    .recover_durable_xmr_claim_authorization_v3(request)?
                    .ok_or(DurableReservationError::CorruptReservation)?;
                state.active_xmr_claim_authorization_v3 =
                    Some(ActiveXmrClaimAuthorizationPrepareV3 {
                        request: request.clone(),
                        result: recovered.clone(),
                    });
                return Ok(recovered);
            }
            return Err(error.into());
        }
        state.active_xmr_claim_authorization_v3 = Some(ActiveXmrClaimAuthorizationPrepareV3 {
            request: request.clone(),
            result: result.clone(),
        });
        Ok(result)
    }
    /// Durably reserves the exact unsigned generated tag-15 XMR claim message.
    ///
    /// The Maker process binds the complete v3 terms while the aggregate claim
    /// authority supplies the nonce and later signature. Preparation performs no
    /// signing and no submission.
    ///
    /// # Errors
    ///
    /// Rejects role, runtime, terms, aggregate authority, nonce, ABI, exact
    /// transcript, or conflicting durable reservation drift.
    pub async fn prepare_native_xmr_claim_v3(
        &self,
        request: &PrepareNativeXmrClaimV3Request,
    ) -> Result<PrepareNativeXmrClaimV3Result, NativePrepareError> {
        let authority = self.validate_xmr_claim_v3_request(request)?;
        let mut state = self.state.lock().await;
        if let Some(active) = state.active_xmr_claim_v3.as_ref() {
            return if &active.request == request {
                self.validate_prepared_native_xmr_claim_v3(&active.request, &active.result)?;
                Ok(active.result.clone())
            } else {
                Err(NativePrepareError::ActiveWitnessedClaimPrepare)
            };
        }

        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(recovered) = self.recover_durable_xmr_claim_v3(request)? {
            state.active_xmr_claim_v3 = Some(ActiveXmrClaimPrepareV3 {
                request: request.clone(),
                result: recovered.clone(),
            });
            return Ok(recovered);
        }

        self.require_unspent_aggregate(authority).await?;
        let (message, x_only) = self.xmr_claim_v3_message(request)?;
        let result = PrepareNativeXmrClaimV3Result::new(
            request.context.clone(),
            request.terms,
            prepared_witnessed_from_message(
                request.context.request_id.clone(),
                &message,
                &self.zone(),
                &x_only,
            )?,
        )?;
        self.validate_prepared_native_xmr_claim_v3(request, &result)?;
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(store) = self.durable_store.as_ref()
            && let Err(error) = store.create(ReservationKind::XmrNativeClaimV3, request, &result)
        {
            if error == DurableReservationError::AlreadyReserved {
                let recovered = self
                    .recover_durable_xmr_claim_v3(request)?
                    .ok_or(DurableReservationError::CorruptReservation)?;
                state.active_xmr_claim_v3 = Some(ActiveXmrClaimPrepareV3 {
                    request: request.clone(),
                    result: recovered.clone(),
                });
                return Ok(recovered);
            }
            return Err(error.into());
        }
        state.active_xmr_claim_v3 = Some(ActiveXmrClaimPrepareV3 {
            request: request.clone(),
            result: result.clone(),
        });
        Ok(result)
    }

    /// Completes one exact durable tag-15 reservation with the aggregate witness.
    ///
    /// The pinned official verifier checks the BIP340 signature before one
    /// canonical public transaction is retained. Completion never submits it.
    ///
    /// # Errors
    ///
    /// Rejects missing or mutated preparation state, role/runtime/terms drift,
    /// invalid aggregate signatures, noncanonical bytes, or conflicting durable
    /// completion state.
    pub async fn complete_native_xmr_claim_v3(
        &self,
        request: &CompleteNativeXmrClaimV3Request,
    ) -> Result<CompleteNativeXmrClaimV3Result, NativePrepareError> {
        let mut state = self.state.lock().await;
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if state.active_xmr_claim_v3.is_none()
            && let Some(recovered) = self.load_durable_xmr_claim_v3_for_completion(request)?
        {
            state.active_xmr_claim_v3 = Some(recovered);
        }
        let active = state
            .active_xmr_claim_v3
            .clone()
            .ok_or(NativePrepareError::ActiveWitnessedClaimPrepare)?;
        self.validate_xmr_claim_v3_completion_request(&active, request)?;
        if let Some(completed) = state.completed_xmr_claim_v3.as_ref() {
            return if &completed.request == request {
                self.validate_completed_native_xmr_claim_v3(&active, request, &completed.result)?;
                Ok(completed.result.clone())
            } else {
                Err(NativePrepareError::ActiveWitnessedClaimCompletion)
            };
        }

        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(recovered) = self.recover_durable_xmr_claim_v3_completion(&active, request)? {
            state.completed_xmr_claim_v3 = Some(ActiveXmrClaimCompletionV3 {
                request: request.clone(),
                result: recovered.clone(),
            });
            return Ok(recovered);
        }

        let x_only = *active
            .request
            .terms
            .to_input()
            .claim_aggregate_x_only_public_key
            .as_bytes();
        let prepared = complete_aggregate(
            &active.result.claim,
            &self.zone(),
            &x_only,
            request.aggregate_signature.as_bytes(),
        )?;
        let result =
            CompleteNativeXmrClaimV3Result::new(request.context.clone(), request.terms, prepared);
        self.validate_completed_native_xmr_claim_v3(&active, request, &result)?;
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(store) = self.durable_store.as_ref()
            && let Err(error) = store.create(
                ReservationKind::XmrNativeClaimCompletionV3,
                request,
                &result,
            )
        {
            if error == DurableReservationError::AlreadyReserved {
                let recovered = self
                    .recover_durable_xmr_claim_v3_completion(&active, request)?
                    .ok_or(DurableReservationError::CorruptReservation)?;
                state.completed_xmr_claim_v3 = Some(ActiveXmrClaimCompletionV3 {
                    request: request.clone(),
                    result: recovered.clone(),
                });
                return Ok(recovered);
            }
            return Err(error.into());
        }
        state.completed_xmr_claim_v3 = Some(ActiveXmrClaimCompletionV3 {
            request: request.clone(),
            result: result.clone(),
        });
        Ok(result)
    }

    /// Restores one exact tag-15 preparation from existing durable state only.
    ///
    /// This startup path never consults the nonce source and never regenerates
    /// a missing reservation. The journaled result and planner record must both
    /// independently revalidate and agree byte-for-byte.
    ///
    /// # Errors
    ///
    /// Rejects missing, corrupt, mutated, conflicting, or noncanonical durable
    /// preparation state.
    pub async fn restore_native_xmr_claim_v3(
        &self,
        request: &PrepareNativeXmrClaimV3Request,
        expected: &PrepareNativeXmrClaimV3Result,
    ) -> Result<(), NativePrepareError> {
        self.validate_prepared_native_xmr_claim_v3(request, expected)?;
        let mut state = self.state.lock().await;
        if let Some(active) = state.active_xmr_claim_v3.as_ref() {
            self.validate_prepared_native_xmr_claim_v3(&active.request, &active.result)?;
            return if &active.request == request && &active.result == expected {
                Ok(())
            } else {
                Err(NativePrepareError::ActiveWitnessedClaimPrepare)
            };
        }

        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        return Err(NativePrepareError::InvalidTransactionBytes);

        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            let recovered = self
                .recover_durable_xmr_claim_v3(request)?
                .ok_or(NativePrepareError::InvalidTransactionBytes)?;
            if &recovered != expected {
                return Err(NativePrepareError::InvalidTransactionBytes);
            }
            state.active_xmr_claim_v3 = Some(ActiveXmrClaimPrepareV3 {
                request: request.clone(),
                result: recovered,
            });
            Ok(())
        }
    }

    /// Restores one exact tag-15 completion from existing durable state only.
    ///
    /// The corresponding preparation must already have been restored. This
    /// startup path never recreates a missing completion from the journaled
    /// signature.
    ///
    /// # Errors
    ///
    /// Rejects absent preparation/completion state, request or result drift,
    /// invalid witnesses, and noncanonical durable transaction bytes.
    pub async fn restore_completed_native_xmr_claim_v3(
        &self,
        request: &CompleteNativeXmrClaimV3Request,
        expected: &CompleteNativeXmrClaimV3Result,
    ) -> Result<(), NativePrepareError> {
        let mut state = self.state.lock().await;
        let active = state
            .active_xmr_claim_v3
            .clone()
            .ok_or(NativePrepareError::InvalidTransactionBytes)?;
        self.validate_completed_native_xmr_claim_v3(&active, request, expected)?;
        if let Some(completed) = state.completed_xmr_claim_v3.as_ref() {
            self.validate_completed_native_xmr_claim_v3(
                &active,
                &completed.request,
                &completed.result,
            )?;
            return if &completed.request == request && &completed.result == expected {
                Ok(())
            } else {
                Err(NativePrepareError::ActiveWitnessedClaimCompletion)
            };
        }

        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        return Err(NativePrepareError::InvalidTransactionBytes);

        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            let recovered = self
                .recover_durable_xmr_claim_v3_completion(&active, request)?
                .ok_or(NativePrepareError::InvalidTransactionBytes)?;
            if &recovered != expected {
                return Err(NativePrepareError::InvalidTransactionBytes);
            }
            state.completed_xmr_claim_v3 = Some(ActiveXmrClaimCompletionV3 {
                request: request.clone(),
                result: recovered,
            });
            Ok(())
        }
    }

    /// Durably reserves the exact unsigned generated tag-16 XMR refund message.
    ///
    /// The Taker process binds the complete v3 terms while the aggregate refund
    /// authority supplies the nonce and later signature. Preparation performs no
    /// signing and no submission.
    ///
    /// # Errors
    ///
    /// Rejects role, runtime, terms, aggregate authority, nonce, ABI, exact
    /// transcript, or conflicting durable reservation drift.
    pub async fn prepare_native_xmr_refund_v3(
        &self,
        request: &PrepareNativeXmrRefundV3Request,
    ) -> Result<PrepareNativeXmrRefundV3Result, NativePrepareError> {
        let authority = self.validate_xmr_refund_v3_request(request)?;
        let mut state = self.state.lock().await;
        if let Some(active) = state.active_xmr_refund_v3.as_ref() {
            return if &active.request == request {
                self.validate_prepared_native_xmr_refund_v3(&active.request, &active.result)?;
                Ok(active.result.clone())
            } else {
                Err(NativePrepareError::ActiveXmrRefundPrepare)
            };
        }

        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(recovered) = self.recover_durable_xmr_refund_v3(request)? {
            state.active_xmr_refund_v3 = Some(ActiveXmrRefundPrepareV3 {
                request: request.clone(),
                result: recovered.clone(),
            });
            return Ok(recovered);
        }

        self.require_unspent_aggregate(authority).await?;
        let (message, x_only) = self.xmr_refund_v3_message(request)?;
        let result = PrepareNativeXmrRefundV3Result::new(
            request.context.clone(),
            request.terms,
            prepared_witnessed_from_message(
                request.context.request_id.clone(),
                &message,
                &self.zone(),
                &x_only,
            )?,
        )?;
        self.validate_prepared_native_xmr_refund_v3(request, &result)?;
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(store) = self.durable_store.as_ref()
            && let Err(error) = store.create(ReservationKind::XmrNativeRefundV3, request, &result)
        {
            if error == DurableReservationError::AlreadyReserved {
                let recovered = self
                    .recover_durable_xmr_refund_v3(request)?
                    .ok_or(DurableReservationError::CorruptReservation)?;
                state.active_xmr_refund_v3 = Some(ActiveXmrRefundPrepareV3 {
                    request: request.clone(),
                    result: recovered.clone(),
                });
                return Ok(recovered);
            }
            return Err(error.into());
        }
        state.active_xmr_refund_v3 = Some(ActiveXmrRefundPrepareV3 {
            request: request.clone(),
            result: result.clone(),
        });
        Ok(result)
    }

    /// Completes one exact durable tag-16 reservation with the aggregate witness.
    ///
    /// The pinned official verifier checks the BIP340 signature before one
    /// canonical public transaction is retained. Completion never submits it.
    ///
    /// # Errors
    ///
    /// Rejects missing or mutated preparation state, role/runtime/terms drift,
    /// invalid aggregate signatures, noncanonical bytes, or conflicting durable
    /// completion state.
    pub async fn complete_native_xmr_refund_v3(
        &self,
        request: &CompleteNativeXmrRefundV3Request,
    ) -> Result<CompleteNativeXmrRefundV3Result, NativePrepareError> {
        let mut state = self.state.lock().await;
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if state.active_xmr_refund_v3.is_none()
            && let Some(recovered) = self.load_durable_xmr_refund_v3_for_completion(request)?
        {
            state.active_xmr_refund_v3 = Some(recovered);
        }
        let active = state
            .active_xmr_refund_v3
            .clone()
            .ok_or(NativePrepareError::ActiveXmrRefundPrepare)?;
        self.validate_xmr_refund_v3_completion_request(&active, request)?;
        if let Some(completed) = state.completed_xmr_refund_v3.as_ref() {
            return if &completed.request == request {
                self.validate_completed_native_xmr_refund_v3(&active, request, &completed.result)?;
                Ok(completed.result.clone())
            } else {
                Err(NativePrepareError::ActiveXmrRefundCompletion)
            };
        }

        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(recovered) = self.recover_durable_xmr_refund_v3_completion(&active, request)? {
            state.completed_xmr_refund_v3 = Some(ActiveXmrRefundCompletionV3 {
                request: request.clone(),
                result: recovered.clone(),
            });
            return Ok(recovered);
        }

        let x_only = *active
            .request
            .terms
            .to_input()
            .refund_aggregate_x_only_public_key
            .as_bytes();
        let prepared = complete_aggregate(
            &active.result.refund,
            &self.zone(),
            &x_only,
            request.aggregate_signature.as_bytes(),
        )?;
        let result =
            CompleteNativeXmrRefundV3Result::new(request.context.clone(), request.terms, prepared);
        self.validate_completed_native_xmr_refund_v3(&active, request, &result)?;
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(store) = self.durable_store.as_ref()
            && let Err(error) = store.create(
                ReservationKind::XmrNativeRefundCompletionV3,
                request,
                &result,
            )
        {
            if error == DurableReservationError::AlreadyReserved {
                let recovered = self
                    .recover_durable_xmr_refund_v3_completion(&active, request)?
                    .ok_or(DurableReservationError::CorruptReservation)?;
                state.completed_xmr_refund_v3 = Some(ActiveXmrRefundCompletionV3 {
                    request: request.clone(),
                    result: recovered.clone(),
                });
                return Ok(recovered);
            }
            return Err(error.into());
        }
        state.completed_xmr_refund_v3 = Some(ActiveXmrRefundCompletionV3 {
            request: request.clone(),
            result: result.clone(),
        });
        Ok(result)
    }

    /// Restores one exact tag-16 preparation from existing durable state only.
    ///
    /// This startup path never consults the nonce source or regenerates missing
    /// state.
    ///
    /// # Errors
    ///
    /// Rejects missing, corrupt, mutated, conflicting, or noncanonical durable
    /// preparation state.
    pub async fn restore_native_xmr_refund_v3(
        &self,
        request: &PrepareNativeXmrRefundV3Request,
        expected: &PrepareNativeXmrRefundV3Result,
    ) -> Result<(), NativePrepareError> {
        self.validate_prepared_native_xmr_refund_v3(request, expected)?;
        let mut state = self.state.lock().await;
        if let Some(active) = state.active_xmr_refund_v3.as_ref() {
            self.validate_prepared_native_xmr_refund_v3(&active.request, &active.result)?;
            return if &active.request == request && &active.result == expected {
                Ok(())
            } else {
                Err(NativePrepareError::ActiveXmrRefundPrepare)
            };
        }

        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        return Err(NativePrepareError::InvalidTransactionBytes);

        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            let recovered = self
                .recover_durable_xmr_refund_v3(request)?
                .ok_or(NativePrepareError::InvalidTransactionBytes)?;
            if &recovered != expected {
                return Err(NativePrepareError::InvalidTransactionBytes);
            }
            state.active_xmr_refund_v3 = Some(ActiveXmrRefundPrepareV3 {
                request: request.clone(),
                result: recovered,
            });
            Ok(())
        }
    }

    /// Restores one exact tag-16 completion from existing durable state only.
    ///
    /// The corresponding preparation must already have been restored. This
    /// startup path never recreates a missing completion from its signature.
    ///
    /// # Errors
    ///
    /// Rejects absent preparation/completion state, request or result drift,
    /// invalid witnesses, and noncanonical durable transaction bytes.
    pub async fn restore_completed_native_xmr_refund_v3(
        &self,
        request: &CompleteNativeXmrRefundV3Request,
        expected: &CompleteNativeXmrRefundV3Result,
    ) -> Result<(), NativePrepareError> {
        let mut state = self.state.lock().await;
        let active = state
            .active_xmr_refund_v3
            .clone()
            .ok_or(NativePrepareError::InvalidTransactionBytes)?;
        self.validate_completed_native_xmr_refund_v3(&active, request, expected)?;
        if let Some(completed) = state.completed_xmr_refund_v3.as_ref() {
            self.validate_completed_native_xmr_refund_v3(
                &active,
                &completed.request,
                &completed.result,
            )?;
            return if &completed.request == request && &completed.result == expected {
                Ok(())
            } else {
                Err(NativePrepareError::ActiveXmrRefundCompletion)
            };
        }

        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        return Err(NativePrepareError::InvalidTransactionBytes);

        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            let recovered = self
                .recover_durable_xmr_refund_v3_completion(&active, request)?
                .ok_or(NativePrepareError::InvalidTransactionBytes)?;
            if &recovered != expected {
                return Err(NativePrepareError::InvalidTransactionBytes);
            }
            state.completed_xmr_refund_v3 = Some(ActiveXmrRefundCompletionV3 {
                request: request.clone(),
                result: recovered,
            });
            Ok(())
        }
    }

    /// Prepares and durably reserves one claimant-signed tag-17 punishment.
    ///
    /// The Maker process signs the generated official transaction, but never
    /// submits it during preparation. The guest program remains authoritative
    /// for the funded-state and inclusive `punish_at` boundary. A repeated
    /// request answers the lineage's current punishment: the original, or
    /// its latest re-plan ([`Self::supersede_native_xmr_punish_v3`]).
    ///
    /// # Errors
    ///
    /// Rejects role, runtime, terms, claimant, ABI, canonical-byte,
    /// signature, durable-state, or reservation drift. The claimant's live
    /// nonce is used, not the committed one.
    pub async fn prepare_native_xmr_punish_v3(
        &self,
        request: &PrepareNativeXmrPunishV3Request,
    ) -> Result<PrepareNativeXmrPunishV3Result, NativePrepareError> {
        self.validate_xmr_punish_v3_request(request)?;
        let mut state = self.state.lock().await;
        if let Some(active) = state.active_xmr_punish_v3.as_ref() {
            return if &active.request == request {
                self.validate_prepared_native_xmr_punish_v3(&active.request, &active.result)?;
                Ok(active.result.clone())
            } else {
                Err(NativePrepareError::ActiveXmrPunishPrepare)
            };
        }

        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(recovered) = self.recover_durable_xmr_punish_v3(request)? {
            let result = recovered.result.clone();
            state.active_xmr_punish_v3 = Some(recovered);
            return Ok(result);
        }

        let (nonce, stored_key) = self.signer_state().await?;
        let result = PrepareNativeXmrPunishV3Result::new(
            request.context.clone(),
            request.terms,
            self.prepare_message(self.xmr_punish_v3_message(request, nonce)?, stored_key)?,
        );
        self.validate_prepared_native_xmr_punish_v3(request, &result)?;
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(store) = self.durable_store.as_ref()
            && let Err(error) = store.create(ReservationKind::XmrNativePunishV3, request, &result)
        {
            if error == DurableReservationError::AlreadyReserved {
                let recovered = self
                    .recover_durable_xmr_punish_v3(request)?
                    .ok_or(DurableReservationError::CorruptReservation)?;
                let result = recovered.result.clone();
                state.active_xmr_punish_v3 = Some(recovered);
                return Ok(result);
            }
            return Err(error.into());
        }
        state.active_xmr_punish_v3 = Some(ActiveXmrPunishPrepareV3 {
            request: request.clone(),
            result: result.clone(),
            replans: 0,
        });
        Ok(result)
    }

    /// Whether the signer's sequenced nonce `live_nonce` has passed the
    /// nonce `punish` is signed at.
    ///
    /// A passed nonce alone does not say the punishment can never be
    /// included: the punishment itself consumes its nonce when it is
    /// included, applied or reverted. The caller classifies it by hash
    /// before it re-plans ([`Self::supersede_native_xmr_punish_v3`]).
    ///
    /// # Errors
    ///
    /// Rejects bytes that do not decode for the isolated signer.
    pub fn native_xmr_punish_nonce_passed(
        &self,
        punish: &PreparedTransaction,
        live_nonce: u128,
    ) -> Result<bool, NativePrepareError> {
        Ok(prepared_signer_nonce(punish, self.signer_account_id, &self.zone())? < live_nonce)
    }

    /// Re-plans the current tag-17 punishment `superseded` at `live_nonce`.
    ///
    /// `inclusion` is what the chain says about the hash of `superseded`,
    /// read by the caller before `live_nonce`. A punishment that succeeded
    /// is never planned again; one that reverted (sent before the punish
    /// time, or after the escrow ended) may be while the protocol still
    /// allows the punishment; one that is not found only once the Maker
    /// owner's account passed its nonce, which another transaction of the
    /// shared owner then took ([`replan_allowed`]). The same message with the
    /// new nonce is reserved in the next lineage slot before it is exposed;
    /// the superseded bytes are no longer the current punishment, so they
    /// are never admitted for submission again. A `superseded` the lineage
    /// has already moved past answers the current punishment.
    ///
    /// # Errors
    ///
    /// Rejects a request other than the reserved one, a punishment that
    /// succeeded, a nonce the account has not passed, an exhausted lineage,
    /// and durable-reservation failures.
    pub async fn supersede_native_xmr_punish_v3(
        &self,
        request: &PrepareNativeXmrPunishV3Request,
        superseded: TransactionId,
        live_nonce: u128,
        inclusion: TransactionInclusion,
    ) -> Result<PrepareNativeXmrPunishV3Result, NativePrepareError> {
        self.validate_xmr_punish_v3_request(request)?;
        let mut state = self.state.lock().await;
        let active = state
            .active_xmr_punish_v3
            .as_ref()
            .ok_or(NativePrepareError::MissingPrepare)?;
        if &active.request != request {
            return Err(NativePrepareError::ActiveXmrPunishPrepare);
        }
        if active.result.punish.transaction_id != superseded {
            return Ok(active.result.clone());
        }
        replan_allowed(
            PlannedSigner::Role,
            inclusion,
            prepared_signer_nonce(&active.result.punish, self.signer_account_id, &self.zone())?,
            live_nonce,
        )?;
        let index = active
            .replans
            .checked_add(1)
            .filter(|index| *index <= MAX_XMR_PUNISH_REPLANS)
            .ok_or(NativePrepareError::ReplanExhausted)?;
        let stored_key = self.stored_key_at(live_nonce).await;
        let result = PrepareNativeXmrPunishV3Result::new(
            request.context.clone(),
            request.terms,
            self.prepare_message(self.xmr_punish_v3_message(request, live_nonce)?, stored_key)?,
        );
        self.validate_prepared_native_xmr_punish_v3(request, &result)?;
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(store) = self.durable_store.as_ref() {
            let kind = ReservationKind::xmr_native_punish_supersession(index)
                .ok_or(NativePrepareError::ReplanExhausted)?;
            match store.create(kind, request, &result) {
                Ok(()) => {}
                Err(DurableReservationError::AlreadyReserved) => {
                    // Another process of this signer re-planned first.
                    let recovered = self
                        .recover_durable_xmr_punish_v3(request)?
                        .ok_or(DurableReservationError::CorruptReservation)?;
                    let result = recovered.result.clone();
                    state.active_xmr_punish_v3 = Some(recovered);
                    return Ok(result);
                }
                Err(error) => return Err(error.into()),
            }
        }
        state.active_xmr_punish_v3 = Some(ActiveXmrPunishPrepareV3 {
            request: request.clone(),
            result: result.clone(),
            replans: index,
        });
        Ok(result)
    }

    /// The signer's current signing key when the source reports it at
    /// exactly `nonce`; `None` when it is unknown or belongs to another
    /// nonce (the witness is then checked against the key it reveals).
    async fn stored_key_at(&self, nonce: u128) -> Option<SigningKeyState> {
        match self.signer_state().await {
            Ok((live_nonce, key)) if live_nonce == nonce => key,
            _ => None,
        }
    }

    /// Restores the tag-17 lineage from durable state at startup, without a
    /// node call. The request journal holds the last punishment it answered,
    /// which a re-plan reserved after that answer leaves behind: any member
    /// of the lineage is accepted, the current one becomes active.
    ///
    /// # Errors
    ///
    /// Rejects missing or invalid durable state, request drift, and an
    /// `expected` punishment the lineage does not hold.
    pub async fn restore_native_xmr_punish_v3(
        &self,
        request: &PrepareNativeXmrPunishV3Request,
        expected: &PrepareNativeXmrPunishV3Result,
    ) -> Result<(), NativePrepareError> {
        self.validate_prepared_native_xmr_punish_v3(request, expected)?;

        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        return Err(NativePrepareError::InvalidTransactionBytes);

        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            let mut state = self.state.lock().await;
            let store = self
                .durable_store
                .as_ref()
                .ok_or(NativePrepareError::InvalidTransactionBytes)?;
            let (stored_request, lineage) = self
                .load_durable_xmr_punish_lineage(store)?
                .ok_or(NativePrepareError::InvalidTransactionBytes)?;
            if &stored_request != request || !lineage.contains(expected) {
                return Err(NativePrepareError::InvalidTransactionBytes);
            }
            let recovered = self
                .recover_durable_xmr_punish_v3(request)?
                .ok_or(NativePrepareError::InvalidTransactionBytes)?;
            if let Some(active) = state.active_xmr_punish_v3.as_ref()
                && (active.request != recovered.request || active.result != recovered.result)
            {
                return Err(NativePrepareError::ActiveXmrPunishPrepare);
            }
            state.active_xmr_punish_v3 = Some(recovered);
            Ok(())
        }
    }

    /// Prepares and durably reserves one witnessed initialization/funding pair.
    ///
    /// The generated `InitializeNativeWitnessed` ABI fixes the ordered
    /// metadata, custody, depositor, claimant, and aggregate-authority accounts.
    /// The isolated depositor signs both consecutive-nonce transactions.
    /// Identical replay returns the original exact bytes; submission remains a
    /// separate operation.
    ///
    /// # Errors
    ///
    /// Rejects role, runtime, program, signer, authority, nonce, canonical
    /// encoding, durable-state, or active-reservation drift.
    pub async fn prepare_witnessed_escrow(
        &self,
        request: &PrepareWitnessedEscrowRequest,
    ) -> Result<PrepareWitnessedEscrowResult, NativePrepareError> {
        self.validate_witnessed_escrow_request(request)?;
        let mut state = self.state.lock().await;
        if state.active.is_some() || state.active_xmr_escrow_v3.is_some() {
            return Err(NativePrepareError::ActiveWitnessedEscrowPrepare);
        }
        if let Some(active) = state.active_witnessed_escrow.as_ref() {
            return if active.request == *request {
                self.validate_prepared_witnessed_escrow(&active.request, &active.result)?;
                Ok(active.result.clone())
            } else {
                Err(NativePrepareError::ActiveWitnessedEscrowPrepare)
            };
        }

        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(recovered) = self.recover_durable_witnessed_escrow(request)? {
            state.active_witnessed_escrow = Some(ActiveWitnessedEscrowPrepare {
                request: request.clone(),
                result: recovered.clone(),
            });
            return Ok(recovered);
        }

        let (initialization_nonce, stored_key) = self.signer_state().await?;
        let funding_nonce = initialization_nonce
            .checked_add(1)
            .ok_or(NativePrepareError::NonceOverflow)?;
        let result =
            self.plan_witnessed_pair(request, initialization_nonce, funding_nonce, stored_key)?;
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(store) = self.durable_store.as_ref()
            && let Err(error) = store.create(ReservationKind::WitnessedEscrow, request, &result)
        {
            if error == DurableReservationError::AlreadyReserved {
                let recovered = self
                    .recover_durable_witnessed_escrow(request)?
                    .ok_or(DurableReservationError::CorruptReservation)?;
                state.active_witnessed_escrow = Some(ActiveWitnessedEscrowPrepare {
                    request: request.clone(),
                    result: recovered.clone(),
                });
                return Ok(recovered);
            }
            return Err(error.into());
        }
        state.active_witnessed_escrow = Some(ActiveWitnessedEscrowPrepare {
            request: request.clone(),
            result: result.clone(),
        });
        Ok(result)
    }

    /// Prepares the exact v2 witnessed-asset escrow sequence (native only).
    ///
    /// Initialization and funding are signed under consecutive depositor
    /// nonces.
    /// The complete ordered plan is durably installed before any bytes are
    /// exposed; identical replay returns those bytes without regeneration.
    ///
    /// # Errors
    ///
    /// Rejects role/runtime/program/authority drift, nonce
    /// overflow, noncanonical bytes, durable failure, or a conflicting plan.
    pub async fn prepare_witnessed_asset_escrow_v2(
        &self,
        request: &PrepareWitnessedAssetEscrowV2Request,
    ) -> Result<PrepareWitnessedAssetEscrowV2Result, NativePrepareError> {
        self.validate_witnessed_asset_escrow_v2_request(request)?;
        let mut state = self.state.lock().await;
        if let Some(active) = state.active_witnessed_asset_escrow_v2.as_ref() {
            return if active.request == *request {
                self.validate_prepared_witnessed_asset_escrow_v2(&active.request, &active.result)?;
                Ok(active.result.clone())
            } else {
                Err(NativePrepareError::ActiveWitnessedAssetEscrowPrepare)
            };
        }

        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(recovered) = self.recover_durable_witnessed_asset_escrow_v2(request)? {
            state.active_witnessed_asset_escrow_v2 = Some(ActiveWitnessedAssetEscrowV2 {
                request: request.clone(),
                result: recovered.clone(),
            });
            return Ok(recovered);
        }

        let (initialization_nonce, stored_key) = self.signer_state().await?;
        let funding_nonce = initialization_nonce
            .checked_add(1)
            .ok_or(NativePrepareError::NonceOverflow)?;
        let result = self.plan_witnessed_asset_escrow_v2(
            request,
            initialization_nonce,
            funding_nonce,
            stored_key,
        )?;
        self.validate_prepared_witnessed_asset_escrow_v2(request, &result)?;
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(store) = self.durable_store.as_ref()
            && let Err(error) =
                store.create(ReservationKind::WitnessedAssetEscrowV2, request, &result)
        {
            if error == DurableReservationError::AlreadyReserved {
                let recovered = self
                    .recover_durable_witnessed_asset_escrow_v2(request)?
                    .ok_or(DurableReservationError::CorruptReservation)?;
                state.active_witnessed_asset_escrow_v2 = Some(ActiveWitnessedAssetEscrowV2 {
                    request: request.clone(),
                    result: recovered.clone(),
                });
                return Ok(recovered);
            }
            return Err(error.into());
        }
        state.active_witnessed_asset_escrow_v2 = Some(ActiveWitnessedAssetEscrowV2 {
            request: request.clone(),
            result: result.clone(),
        });
        Ok(result)
    }

    /// Reserves the exact unsigned v2 witnessed-asset claim.
    ///
    /// # Errors
    ///
    /// Rejects identity or program drift, a missing funding ID, an aggregate
    /// account whose nonce 0 is spent, noncanonical bytes, or conflicting
    /// durable state.
    pub async fn prepare_witnessed_asset_claim_v2(
        &self,
        request: &PrepareWitnessedAssetClaimV2Request,
    ) -> Result<PrepareWitnessedAssetClaimV2Result, NativePrepareError> {
        let authority = self.validate_witnessed_asset_claim_v2_request(request)?;
        let mut state = self.state.lock().await;
        if let Some(active) = state.active_witnessed_asset_claim_v2.as_ref() {
            return if active.request == *request {
                self.validate_prepared_witnessed_asset_claim_v2(&active.request, &active.result)?;
                Ok(active.result.clone())
            } else {
                Err(NativePrepareError::ActiveWitnessedAssetClaimPrepare)
            };
        }

        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(recovered) = self.recover_durable_witnessed_asset_claim_v2(request)? {
            state.active_witnessed_asset_claim_v2 = Some(ActiveWitnessedAssetClaimV2 {
                request: request.clone(),
                result: recovered.clone(),
            });
            return Ok(recovered);
        }

        self.require_unspent_aggregate(authority).await?;
        let (message, x_only) = self.witnessed_asset_claim_v2_message(request)?;
        let result = PrepareWitnessedAssetClaimV2Result::new(
            request.context.clone(),
            request.terms.clone(),
            prepared_witnessed_from_message(
                request.context.request_id.clone(),
                &message,
                &self.zone(),
                &x_only,
            )?,
        );
        self.validate_prepared_witnessed_asset_claim_v2(request, &result)?;
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(store) = self.durable_store.as_ref()
            && let Err(error) =
                store.create(ReservationKind::WitnessedAssetClaimV2, request, &result)
        {
            if error == DurableReservationError::AlreadyReserved {
                let recovered = self
                    .recover_durable_witnessed_asset_claim_v2(request)?
                    .ok_or(DurableReservationError::CorruptReservation)?;
                state.active_witnessed_asset_claim_v2 = Some(ActiveWitnessedAssetClaimV2 {
                    request: request.clone(),
                    result: recovered.clone(),
                });
                return Ok(recovered);
            }
            return Err(error.into());
        }
        state.active_witnessed_asset_claim_v2 = Some(ActiveWitnessedAssetClaimV2 {
            request: request.clone(),
            result: result.clone(),
        });
        Ok(result)
    }

    /// Prepares one exact fixed-destination v2 witnessed-asset refund.
    ///
    /// On LEZ v0.4.1 every transaction has a signer who pays its fee: the
    /// refund is signed by the depositor's own account at its live nonce and
    /// pays the depositor. The exact bytes are durably installed before they
    /// can be returned or admitted by the generic submission boundary. A
    /// repeated request answers the lineage's current refund: the original,
    /// or its latest re-plan ([`Self::supersede_witnessed_asset_refund_v2`]).
    ///
    /// # Errors
    ///
    /// Rejects role, runtime, depositor, program, witnessed-authority, nonce,
    /// signature, canonical encoding, durable-state, or active-reservation
    /// drift.
    pub async fn prepare_witnessed_asset_refund_v2(
        &self,
        request: &PrepareWitnessedAssetRefundV2Request,
    ) -> Result<PrepareWitnessedAssetRefundV2Result, NativePrepareError> {
        self.validate_witnessed_asset_refund_v2_request(request)?;
        let mut state = self.state.lock().await;
        if let Some(active) = state.active_witnessed_asset_refund_v2.as_ref() {
            return if active.request == *request {
                self.validate_prepared_witnessed_asset_refund_v2(&active.request, &active.result)?;
                Ok(active.result.clone())
            } else {
                Err(NativePrepareError::ActiveWitnessedAssetRefundPrepare)
            };
        }

        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(recovered) = self.recover_durable_witnessed_asset_refund_v2(request)? {
            let result = recovered.result.clone();
            state.active_witnessed_asset_refund_v2 = Some(recovered);
            return Ok(result);
        }

        let (nonce, stored_key) = self.signer_state().await?;
        let result = self.plan_witnessed_asset_refund_v2(request, nonce, stored_key)?;
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(store) = self.durable_store.as_ref()
            && let Err(error) =
                store.create(ReservationKind::WitnessedAssetRefundV2, request, &result)
        {
            if error == DurableReservationError::AlreadyReserved {
                let recovered = self
                    .recover_durable_witnessed_asset_refund_v2(request)?
                    .ok_or(DurableReservationError::CorruptReservation)?;
                let result = recovered.result.clone();
                state.active_witnessed_asset_refund_v2 = Some(recovered);
                return Ok(result);
            }
            return Err(error.into());
        }
        state.active_witnessed_asset_refund_v2 = Some(ActiveWitnessedAssetRefundV2 {
            request: request.clone(),
            result: result.clone(),
            superseded: Vec::new(),
        });
        Ok(result)
    }

    fn plan_witnessed_asset_refund_v2(
        &self,
        request: &PrepareWitnessedAssetRefundV2Request,
        nonce: u128,
        stored_key: Option<SigningKeyState>,
    ) -> Result<PrepareWitnessedAssetRefundV2Result, NativePrepareError> {
        let refund = self.prepare_message(
            self.witnessed_asset_refund_v2_message(request, nonce)?,
            stored_key,
        )?;
        let result = PrepareWitnessedAssetRefundV2Result::new(
            request.context.clone(),
            request.terms.clone(),
            refund,
        );
        self.validate_prepared_witnessed_asset_refund_v2(request, &result)?;
        Ok(result)
    }

    /// Re-plans the current refund `superseded` at `live_nonce`.
    ///
    /// `inclusion` is what the chain says about the hash of `superseded`,
    /// read by the caller before `live_nonce`. A refund that succeeded is
    /// never planned again; one that reverted (sent before the refund time)
    /// may be; one that is not found only once the depositor's account
    /// passed its nonce, which another of its transactions then took
    /// ([`replan_allowed`]). The same message with the new nonce is reserved
    /// in the next lineage slot before it is exposed; the superseded bytes
    /// are no longer the current refund, so they are never admitted for
    /// submission again. A `superseded` the lineage has already moved past
    /// answers the current refund.
    ///
    /// # Errors
    ///
    /// Rejects a request other than the reserved one, a refund that
    /// succeeded, a nonce the account has not passed, an exhausted lineage,
    /// and durable-reservation failures.
    pub async fn supersede_witnessed_asset_refund_v2(
        &self,
        request: &PrepareWitnessedAssetRefundV2Request,
        superseded: TransactionId,
        live_nonce: u128,
        inclusion: TransactionInclusion,
    ) -> Result<PrepareWitnessedAssetRefundV2Result, NativePrepareError> {
        self.validate_witnessed_asset_refund_v2_request(request)?;
        let mut state = self.state.lock().await;
        let active = state
            .active_witnessed_asset_refund_v2
            .as_ref()
            .ok_or(NativePrepareError::MissingPrepare)?;
        if &active.request != request {
            return Err(NativePrepareError::ActiveWitnessedAssetRefundPrepare);
        }
        if active.result.refund.transaction_id != superseded {
            return Ok(active.result.clone());
        }
        replan_allowed(
            PlannedSigner::Role,
            inclusion,
            prepared_signer_nonce(&active.result.refund, self.signer_account_id, &self.zone())?,
            live_nonce,
        )?;
        let index = u32::try_from(active.superseded.len())
            .ok()
            .and_then(|count| count.checked_add(1))
            .filter(|index| *index <= MAX_NATIVE_REFUND_REPLANS)
            .ok_or(NativePrepareError::ReplanExhausted)?;
        let mut lineage = active.superseded.clone();
        lineage.push(active.result.refund.clone());
        let stored_key = self.stored_key_at(live_nonce).await;
        let result = self.plan_witnessed_asset_refund_v2(request, live_nonce, stored_key)?;
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(store) = self.durable_store.as_ref() {
            let kind = ReservationKind::witnessed_asset_refund_supersession(index)
                .ok_or(NativePrepareError::ReplanExhausted)?;
            match store.create(kind, request, &result) {
                Ok(()) => {}
                Err(DurableReservationError::AlreadyReserved) => {
                    // Another process of this signer re-planned first.
                    let recovered = self
                        .recover_durable_witnessed_asset_refund_v2(request)?
                        .ok_or(DurableReservationError::CorruptReservation)?;
                    let result = recovered.result.clone();
                    state.active_witnessed_asset_refund_v2 = Some(recovered);
                    return Ok(result);
                }
                Err(error) => return Err(error.into()),
            }
        }
        state.active_witnessed_asset_refund_v2 = Some(ActiveWitnessedAssetRefundV2 {
            request: request.clone(),
            result: result.clone(),
            superseded: lineage,
        });
        Ok(result)
    }

    /// Prepares one exact fixed-destination native refund.
    ///
    /// On LEZ v0.4.1 every transaction has a signer who pays its fee: the
    /// refund is signed by the depositor's own account at its live nonce and
    /// pays the depositor. The exact bytes are durably installed before they
    /// can be returned or admitted by the generic submission boundary. A
    /// repeated request answers the lineage's current refund: the original,
    /// or its latest re-plan ([`Self::supersede_native_refund`]).
    ///
    /// # Errors
    ///
    /// Rejects role, runtime, depositor, program, witnessed-authority, nonce,
    /// signature, canonical encoding, durable-state, or active-reservation
    /// drift.
    pub async fn prepare_native_refund(
        &self,
        request: &PrepareNativeRefundRequest,
    ) -> Result<PrepareNativeRefundResult, NativePrepareError> {
        self.validate_refund_request(request)?;
        let mut state = self.state.lock().await;
        if let Some(active) = state.active_refund.as_ref() {
            return if active.request == *request {
                self.validate_prepared_refund(&active.request, &active.result)?;
                Ok(active.result.clone())
            } else {
                Err(NativePrepareError::ActiveRefundPrepare)
            };
        }

        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(recovered) = self.recover_durable_refund(request)? {
            let result = recovered.result.clone();
            state.active_refund = Some(recovered);
            return Ok(result);
        }

        let (nonce, stored_key) = self.signer_state().await?;
        let result = self.plan_native_refund(request, nonce, stored_key)?;
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(store) = self.durable_store.as_ref()
            && let Err(error) = store.create(ReservationKind::NativeRefund, request, &result)
        {
            if error == DurableReservationError::AlreadyReserved {
                let recovered = self
                    .recover_durable_refund(request)?
                    .ok_or(DurableReservationError::CorruptReservation)?;
                let result = recovered.result.clone();
                state.active_refund = Some(recovered);
                return Ok(result);
            }
            return Err(error.into());
        }
        state.active_refund = Some(ActiveRefundPrepare {
            request: request.clone(),
            result: result.clone(),
            superseded: Vec::new(),
        });
        Ok(result)
    }

    fn plan_native_refund(
        &self,
        request: &PrepareNativeRefundRequest,
        nonce: u128,
        stored_key: Option<SigningKeyState>,
    ) -> Result<PrepareNativeRefundResult, NativePrepareError> {
        let refund = self.prepare_message(self.refund_message(request, nonce)?, stored_key)?;
        let result = PrepareNativeRefundResult::new(request.context.clone(), refund);
        self.validate_prepared_refund(request, &result)?;
        Ok(result)
    }

    /// Re-plans the current refund `superseded` at `live_nonce`.
    ///
    /// `inclusion` is what the chain says about the hash of `superseded`,
    /// read by the caller before `live_nonce`. A refund that succeeded is
    /// never planned again; one that reverted (sent before the refund time)
    /// may be; one that is not found only once the depositor's account
    /// passed its nonce, which another of its transactions then took
    /// ([`replan_allowed`]). The same message with the new nonce is reserved
    /// in the next lineage slot before it is exposed; the superseded bytes
    /// are no longer the current refund, so they are never admitted for
    /// submission again. A `superseded` the lineage has already moved past
    /// answers the current refund.
    ///
    /// # Errors
    ///
    /// Rejects a request other than the reserved one, a refund that
    /// succeeded, a nonce the account has not passed, an exhausted lineage,
    /// and durable-reservation failures.
    pub async fn supersede_native_refund(
        &self,
        request: &PrepareNativeRefundRequest,
        superseded: TransactionId,
        live_nonce: u128,
        inclusion: TransactionInclusion,
    ) -> Result<PrepareNativeRefundResult, NativePrepareError> {
        self.validate_refund_request(request)?;
        let mut state = self.state.lock().await;
        let active = state
            .active_refund
            .as_ref()
            .ok_or(NativePrepareError::MissingPrepare)?;
        if &active.request != request {
            return Err(NativePrepareError::ActiveRefundPrepare);
        }
        if active.result.refund.transaction_id != superseded {
            return Ok(active.result.clone());
        }
        replan_allowed(
            PlannedSigner::Role,
            inclusion,
            prepared_signer_nonce(&active.result.refund, self.signer_account_id, &self.zone())?,
            live_nonce,
        )?;
        let index = u32::try_from(active.superseded.len())
            .ok()
            .and_then(|count| count.checked_add(1))
            .filter(|index| *index <= MAX_NATIVE_REFUND_REPLANS)
            .ok_or(NativePrepareError::ReplanExhausted)?;
        let mut lineage = active.superseded.clone();
        lineage.push(active.result.refund.clone());
        let stored_key = self.stored_key_at(live_nonce).await;
        let result = self.plan_native_refund(request, live_nonce, stored_key)?;
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(store) = self.durable_store.as_ref() {
            let kind = ReservationKind::native_refund_supersession(index)
                .ok_or(NativePrepareError::ReplanExhausted)?;
            match store.create(kind, request, &result) {
                Ok(()) => {}
                Err(DurableReservationError::AlreadyReserved) => {
                    // Another process of this signer re-planned first.
                    let recovered = self
                        .recover_durable_refund(request)?
                        .ok_or(DurableReservationError::CorruptReservation)?;
                    let result = recovered.result.clone();
                    state.active_refund = Some(recovered);
                    return Ok(result);
                }
                Err(error) => return Err(error.into()),
            }
        }
        state.active_refund = Some(ActiveRefundPrepare {
            request: request.clone(),
            result: result.clone(),
            superseded: lineage,
        });
        Ok(result)
    }

    /// Prepares and durably reserves one official v0.2 revealing claim.
    ///
    /// The exact generated `ClaimNative` ABI binds the ordered metadata,
    /// custody, and claimant accounts. An identical replay returns the
    /// originally signed bytes rather than consuming another nonce.
    ///
    /// # Errors
    ///
    /// Rejects runtime, role, signer, terms, preimage, nonce, durable-state,
    /// canonical encoding, or active-reservation drift.
    pub async fn prepare_revealing_claim(
        &self,
        request: &PrepareRevealingClaimRequest,
    ) -> Result<PrepareRevealingClaimResult, NativePrepareError> {
        self.validate_claim_request(request)?;
        let request_sha256 = claim_request_sha256(request)?;
        let mut state = self.state.lock().await;
        if let Some(active) = state.active_claim.as_ref() {
            return if active.request_sha256 == request_sha256 {
                Ok(active.result.clone())
            } else {
                Err(NativePrepareError::ActiveClaimPrepare)
            };
        }

        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(recovered) = self.recover_durable_claim(request)? {
            state.claim_supersessions = self.recover_claim_supersessions(request, &recovered)?;
            state.active_claim = Some(ActiveClaimPrepare {
                request_sha256,
                result: recovered.clone(),
                terms: request.terms.clone(),
                funding_transaction_id: request.funding_transaction_id,
                preimage: Zeroizing::new(*request.preimage().expose_secret()),
            });
            return Ok(recovered);
        }

        let (nonce, stored_key) = self.signer_state().await?;
        let message = self.claim_message(request, nonce)?;
        let result = PrepareRevealingClaimResult::new(
            request.context.clone(),
            self.prepare_message(message, stored_key)?,
        );
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(store) = self.durable_store.as_ref()
            && let Err(error) = store.create(ReservationKind::NativeClaim, request, &result)
        {
            if error == DurableReservationError::AlreadyReserved {
                let recovered = self
                    .recover_durable_claim(request)?
                    .ok_or(DurableReservationError::CorruptReservation)?;
                state.claim_supersessions =
                    self.recover_claim_supersessions(request, &recovered)?;
                state.active_claim = Some(ActiveClaimPrepare {
                    request_sha256,
                    result: recovered.clone(),
                    terms: request.terms.clone(),
                    funding_transaction_id: request.funding_transaction_id,
                    preimage: Zeroizing::new(*request.preimage().expose_secret()),
                });
                return Ok(recovered);
            }
            return Err(error.into());
        }
        state.active_claim = Some(ActiveClaimPrepare {
            request_sha256,
            result: result.clone(),
            terms: request.terms.clone(),
            funding_transaction_id: request.funding_transaction_id,
            preimage: Zeroizing::new(*request.preimage().expose_secret()),
        });
        Ok(result)
    }

    /// Reserves the exact unsigned official message used by both aggregate signers.
    ///
    /// The aggregate authority's current nonce is read once, and the exact
    /// canonical message bytes/hash are durably installed before being exposed.
    /// An identical replay returns the same transcript without rereading a nonce.
    ///
    /// # Errors
    ///
    /// Rejects role, runtime, destination, aggregate key/account, funding ID,
    /// nonce, canonical encoding, durable state, or active-reservation drift.
    pub async fn prepare_witnessed_claim(
        &self,
        request: &PrepareWitnessedClaimRequest,
    ) -> Result<PrepareWitnessedClaimResult, NativePrepareError> {
        let authority = self.validate_witnessed_claim_request(request)?;
        let mut state = self.state.lock().await;
        if let Some(active) = state.active_witnessed_claim.as_ref() {
            return if active.request == *request {
                self.validate_prepared_witnessed_claim(&active.request, &active.result)?;
                Ok(active.result.clone())
            } else {
                Err(NativePrepareError::ActiveWitnessedClaimPrepare)
            };
        }

        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(recovered) = self.recover_durable_witnessed_claim(request)? {
            state.active_witnessed_claim = Some(ActiveWitnessedClaimPrepare {
                request: request.clone(),
                result: recovered.clone(),
            });
            return Ok(recovered);
        }

        self.require_unspent_aggregate(authority).await?;
        let (message, x_only) = self.witnessed_claim_message(request)?;
        let result = PrepareWitnessedClaimResult::new(
            request.context.clone(),
            prepared_witnessed_from_message(
                request.context.request_id.clone(),
                &message,
                &self.zone(),
                &x_only,
            )?,
        );
        self.validate_prepared_witnessed_claim(request, &result)?;
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(store) = self.durable_store.as_ref()
            && let Err(error) = store.create(ReservationKind::WitnessedClaim, request, &result)
        {
            if error == DurableReservationError::AlreadyReserved {
                let recovered = self
                    .recover_durable_witnessed_claim(request)?
                    .ok_or(DurableReservationError::CorruptReservation)?;
                state.active_witnessed_claim = Some(ActiveWitnessedClaimPrepare {
                    request: request.clone(),
                    result: recovered.clone(),
                });
                return Ok(recovered);
            }
            return Err(error.into());
        }
        state.active_witnessed_claim = Some(ActiveWitnessedClaimPrepare {
            request: request.clone(),
            result: result.clone(),
        });
        Ok(result)
    }

    /// Completes one exact reservation with an externally aggregated signature.
    ///
    /// This performs no signing or curve arithmetic. The pinned official LEZ
    /// verifier checks the supplied 64-byte BIP340 signature, then this planner
    /// builds and durably retains one canonical public transaction. Submission
    /// remains a separate exact-byte operation.
    ///
    /// # Errors
    ///
    /// Rejects unstored or mutated messages, context/runtime/role drift, an
    /// invalid aggregate signature, noncanonical output, or a second differing
    /// completion for the same reservation.
    pub async fn complete_witnessed_claim(
        &self,
        request: &CompleteWitnessedClaimRequest,
    ) -> Result<CompleteWitnessedClaimResult, NativePrepareError> {
        let mut state = self.state.lock().await;
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if state.active_witnessed_claim.is_none()
            && let Some(recovered) = self.load_durable_witnessed_claim_for_completion(request)?
        {
            state.active_witnessed_claim = Some(recovered);
        }
        let active = state
            .active_witnessed_claim
            .clone()
            .ok_or(NativePrepareError::ActiveWitnessedClaimPrepare)?;
        self.validate_witnessed_completion_request(&active, request)?;
        if let Some(completed) = state.completed_witnessed_claim.as_ref() {
            return if completed.request == *request {
                self.validate_completed_witnessed_claim(&active, request, &completed.result)?;
                Ok(completed.result.clone())
            } else {
                Err(NativePrepareError::ActiveWitnessedClaimCompletion)
            };
        }

        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(recovered) = self.recover_durable_witnessed_completion(&active, request)? {
            state.completed_witnessed_claim = Some(ActiveWitnessedClaimCompletion {
                request: request.clone(),
                result: recovered.clone(),
            });
            return Ok(recovered);
        }

        let x_only = *active
            .request
            .terms
            .aggregate_x_only_public_key()
            .as_bytes();
        let prepared = complete_aggregate(
            &active.result.claim,
            &self.zone(),
            &x_only,
            request.aggregate_signature.as_bytes(),
        )?;
        let result = CompleteWitnessedClaimResult::new(request.context.clone(), prepared);
        self.validate_completed_witnessed_claim(&active, request, &result)?;
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(store) = self.durable_store.as_ref()
            && let Err(error) =
                store.create(ReservationKind::WitnessedClaimCompletion, request, &result)
        {
            if error == DurableReservationError::AlreadyReserved {
                let recovered = self
                    .recover_durable_witnessed_completion(&active, request)?
                    .ok_or(DurableReservationError::CorruptReservation)?;
                state.completed_witnessed_claim = Some(ActiveWitnessedClaimCompletion {
                    request: request.clone(),
                    result: recovered.clone(),
                });
                return Ok(recovered);
            }
            return Err(error.into());
        }
        state.completed_witnessed_claim = Some(ActiveWitnessedClaimCompletion {
            request: request.clone(),
            result: result.clone(),
        });
        Ok(result)
    }

    /// Completes one exact v2 witnessed-asset claim reservation with its
    /// aggregate signature.
    ///
    /// # Errors
    ///
    /// Rejects absent or mutated preparation state, role/runtime/terms drift,
    /// invalid BIP340 signature, noncanonical output, or conflicting completion.
    pub async fn complete_witnessed_asset_claim_v2(
        &self,
        request: &CompleteWitnessedAssetClaimV2Request,
    ) -> Result<CompleteWitnessedAssetClaimV2Result, NativePrepareError> {
        let mut state = self.state.lock().await;
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if state.active_witnessed_asset_claim_v2.is_none()
            && let Some(recovered) =
                self.load_durable_witnessed_asset_claim_v2_for_completion(request)?
        {
            state.active_witnessed_asset_claim_v2 = Some(recovered);
        }
        let active = state
            .active_witnessed_asset_claim_v2
            .clone()
            .ok_or(NativePrepareError::ActiveWitnessedAssetClaimPrepare)?;
        self.validate_witnessed_asset_completion_v2_request(&active, request)?;
        if let Some(completed) = state.completed_witnessed_asset_claim_v2.as_ref() {
            return if completed.request == *request {
                self.validate_completed_witnessed_asset_claim_v2(
                    &active,
                    request,
                    &completed.result,
                )?;
                Ok(completed.result.clone())
            } else {
                Err(NativePrepareError::ActiveWitnessedAssetClaimCompletion)
            };
        }

        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(recovered) =
            self.recover_durable_witnessed_asset_claim_completion_v2(&active, request)?
        {
            state.completed_witnessed_asset_claim_v2 =
                Some(ActiveWitnessedAssetClaimCompletionV2 {
                    request: request.clone(),
                    result: recovered.clone(),
                });
            return Ok(recovered);
        }

        let x_only = *active
            .request
            .terms
            .asset()
            .native()
            .aggregate_x_only_public_key()
            .as_bytes();
        let prepared = complete_aggregate(
            &active.result.claim,
            &self.zone(),
            &x_only,
            request.aggregate_signature.as_bytes(),
        )?;
        let result = CompleteWitnessedAssetClaimV2Result::new(
            request.context.clone(),
            request.terms.clone(),
            prepared,
        );
        self.validate_completed_witnessed_asset_claim_v2(&active, request, &result)?;
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(store) = self.durable_store.as_ref()
            && let Err(error) = store.create(
                ReservationKind::WitnessedAssetClaimCompletionV2,
                request,
                &result,
            )
        {
            if error == DurableReservationError::AlreadyReserved {
                let recovered = self
                    .recover_durable_witnessed_asset_claim_completion_v2(&active, request)?
                    .ok_or(DurableReservationError::CorruptReservation)?;
                state.completed_witnessed_asset_claim_v2 =
                    Some(ActiveWitnessedAssetClaimCompletionV2 {
                        request: request.clone(),
                        result: recovered.clone(),
                    });
                return Ok(recovered);
            }
            return Err(error.into());
        }
        state.completed_witnessed_asset_claim_v2 = Some(ActiveWitnessedAssetClaimCompletionV2 {
            request: request.clone(),
            result: result.clone(),
        });
        Ok(result)
    }

    /// Returns the exact owned initialization/funding pair after checking the
    /// complete observation request and both persisted transaction identities.
    ///
    /// # Errors
    ///
    /// Rejects role, runtime, terms, preparation, or transaction-ID drift.
    pub async fn owned_native_pair(
        &self,
        request: &lez_bridge_protocol::ObserveEscrowRequest,
        initialization_transaction_id: TransactionId,
        funding_transaction_id: TransactionId,
    ) -> Result<PrepareNativeEscrowResult, NativePrepareError> {
        let state = self.state.lock().await;
        let active = state
            .active
            .as_ref()
            .ok_or(NativePrepareError::InvalidTransactionBytes)?;
        if active.request.context.run_id != request.context.run_id
            || active.request.context.sidecar_role != request.context.sidecar_role
            || active.request.runtime != request.runtime
            || active.request.terms != request.terms
        {
            return Err(NativePrepareError::InvalidTransactionBytes);
        }
        // A superseded pair is still ours and may still be observed by its
        // identities; the lineage answers for the original and every re-plan.
        let (initialization, funding) = Self::lineage_pair(
            &state,
            initialization_transaction_id,
            funding_transaction_id,
        )
        .ok_or(NativePrepareError::InvalidTransactionBytes)?;
        self.validate_prepared(&active.request, &active.result)?;
        Ok(PrepareNativeEscrowResult::new(
            active.result.context.clone(),
            initialization,
            funding,
        ))
    }

    /// Returns the exact owned witnessed initialization/funding pair after
    /// checking complete observation identity and persisted transaction IDs.
    ///
    /// # Errors
    ///
    /// Rejects role, runtime, witnessed terms, preparation, or transaction-ID drift.
    pub async fn owned_witnessed_pair(
        &self,
        request: &lez_bridge_protocol::ObserveWitnessedEscrowRequest,
        initialization_transaction_id: TransactionId,
        funding_transaction_id: TransactionId,
    ) -> Result<PrepareWitnessedEscrowResult, NativePrepareError> {
        let state = self.state.lock().await;
        let active = state
            .active_witnessed_escrow
            .as_ref()
            .ok_or(NativePrepareError::InvalidTransactionBytes)?;
        if active.request.context.run_id != request.context.run_id
            || active.request.context.sidecar_role != request.context.sidecar_role
            || active.request.runtime != request.runtime
            || active.request.terms != request.terms
            || active.result.initialization.transaction_id != initialization_transaction_id
            || active.result.funding.transaction_id != funding_transaction_id
        {
            return Err(NativePrepareError::InvalidTransactionBytes);
        }
        self.validate_prepared_witnessed_escrow(&active.request, &active.result)?;
        Ok(active.result.clone())
    }

    /// Returns the exact owned revealing claim and its source request after
    /// checking the complete observation identity.
    ///
    /// # Errors
    ///
    /// Rejects role, runtime, terms, preparation, or transaction-ID drift.
    pub async fn owned_revealing_claim(
        &self,
        request: &lez_bridge_protocol::ObserveRevealingClaimRequest,
        claim_transaction_id: TransactionId,
    ) -> Result<(PreparedTransaction, [u8; 32]), NativePrepareError> {
        let state = self.state.lock().await;
        let active = state
            .active_claim
            .as_ref()
            .ok_or(NativePrepareError::InvalidTransactionBytes)?;
        let member = Self::claim_lineage_member(&state, claim_transaction_id);
        if active.result.context.run_id != request.context.run_id
            || active.result.context.sidecar_role != request.context.sidecar_role
            || request.runtime != self.expected_runtime
            || active.terms != request.terms
            || member.is_none()
            || active.funding_transaction_id.as_bytes() == &[0; 32]
        {
            return Err(NativePrepareError::InvalidTransactionBytes);
        }
        let claim = member.ok_or(NativePrepareError::InvalidTransactionBytes)?;
        let source = Self::claim_source(active, &self.expected_runtime);
        self.validate_prepared_claim(
            &source,
            &PrepareRevealingClaimResult::new(source.context.clone(), claim.clone()),
        )?;
        Ok((claim, *active.preimage))
    }

    fn claim_source(
        active: &ActiveClaimPrepare,
        runtime: &lez_bridge_protocol::RuntimeDescriptor,
    ) -> PrepareRevealingClaimRequest {
        PrepareRevealingClaimRequest::new(
            active.result.context.clone(),
            runtime.clone(),
            active.terms.clone(),
            active.funding_transaction_id,
            lez_bridge_protocol::RevealingPreimage::new(*active.preimage),
        )
    }

    /// The claim of this sidecar's lineage (original or re-plan) with that id.
    fn claim_lineage_member(
        state: &PlannerState,
        claim_transaction_id: TransactionId,
    ) -> Option<PreparedTransaction> {
        let active = state.active_claim.as_ref()?;
        if active.result.claim.transaction_id == claim_transaction_id {
            return Some(active.result.claim.clone());
        }
        state
            .claim_supersessions
            .iter()
            .find(|supersession| supersession.result.claim.transaction_id == claim_transaction_id)
            .map(|supersession| supersession.result.claim.clone())
    }

    fn current_claim_in(state: &PlannerState) -> Option<PreparedTransaction> {
        state.claim_supersessions.last().map_or_else(
            || {
                state
                    .active_claim
                    .as_ref()
                    .map(|active| active.result.claim.clone())
            },
            |supersession| Some(supersession.result.claim.clone()),
        )
    }

    /// The signer nonce planned into `prepared` when it is a claim of this
    /// sidecar's revealing-claim lineage (original or any re-plan).
    ///
    /// # Errors
    ///
    /// Rejects lineage bytes that no longer decode for the isolated signer.
    pub async fn revealing_claim_planned_nonce(
        &self,
        prepared: &PreparedTransaction,
    ) -> Result<Option<u128>, NativePrepareError> {
        let state = self.state.lock().await;
        if Self::claim_lineage_member(&state, prepared.transaction_id).as_ref() != Some(prepared) {
            return Ok(None);
        }
        prepared_signer_nonce(prepared, self.signer_account_id, &self.zone()).map(Some)
    }

    /// TEST-ONLY (feature `test-hooks`): one unit from the signer to the
    /// escrow's depositor at the nonce `punish` is signed at, which takes that
    /// nonce so the punishment can never land and is re-planned.
    ///
    /// # Errors
    ///
    /// Rejects a punishment that is not the current one, and bytes that do
    /// not decode for the signer.
    #[cfg(feature = "test-hooks")]
    pub async fn punish_nonce_theft(
        &self,
        punish: &PreparedTransaction,
    ) -> Result<PreparedTransaction, NativePrepareError> {
        let state = self.state.lock().await;
        let active = state
            .active_xmr_punish_v3
            .as_ref()
            .filter(|active| active.result.punish == *punish)
            .ok_or(NativePrepareError::MissingPrepare)?;
        let depositor = AccountId::new(
            *active
                .request
                .terms
                .to_input()
                .depositor_account_id
                .as_bytes(),
        );
        drop(state);
        let nonce = prepared_signer_nonce(punish, self.signer_account_id, &self.zone())?;
        let stored_key = self.stored_key_at(nonce).await;
        self.prepare_message(
            native_transfer(self.signer_account_id, depositor, 1, nonce, None),
            stored_key,
        )
    }

    /// TEST-ONLY (feature `test-hooks`): one unit from the signer to the
    /// escrow's depositor at the nonce the owned LEZ claim `claim` is signed
    /// at, which takes that nonce so the claim is superseded and re-planned.
    ///
    /// # Errors
    ///
    /// Rejects a claim that is not of this sidecar's claim lineage, and bytes
    /// that do not decode for the signer.
    #[cfg(feature = "test-hooks")]
    pub async fn revealing_claim_nonce_theft(
        &self,
        claim: &PreparedTransaction,
    ) -> Result<PreparedTransaction, NativePrepareError> {
        let state = self.state.lock().await;
        if Self::claim_lineage_member(&state, claim.transaction_id).as_ref() != Some(claim) {
            return Err(NativePrepareError::MissingPrepare);
        }
        let depositor = AccountId::new(
            *state
                .active_claim
                .as_ref()
                .ok_or(NativePrepareError::MissingPrepare)?
                .terms
                .depositor_account_id()
                .as_bytes(),
        );
        drop(state);
        let nonce = prepared_signer_nonce(claim, self.signer_account_id, &self.zone())?;
        let stored_key = self.stored_key_at(nonce).await;
        self.prepare_message(
            native_transfer(self.signer_account_id, depositor, 1, nonce, None),
            stored_key,
        )
    }

    /// Whether `prepared` is the completed tag-16 refund or the current
    /// tag-17 punishment this sidecar holds: a recovery whose identical bytes
    /// are sent again until it lands (a superseded punishment is not one).
    pub async fn xmr_recovery_submission(&self, prepared: &PreparedTransaction) -> bool {
        let state = self.state.lock().await;
        state
            .completed_xmr_refund_v3
            .as_ref()
            .is_some_and(|completed| completed.result.refund == *prepared)
            || state
                .active_xmr_punish_v3
                .as_ref()
                .is_some_and(|active| active.result.punish == *prepared)
    }

    /// Whether `prepared` is the completed tag-15 claim this sidecar holds:
    /// a claim that can still land before R and that nothing else replaces,
    /// so its identical bytes are decided on the chain again whatever the
    /// request journal holds for them (a send killed in flight included).
    pub async fn xmr_claim_submission(&self, prepared: &PreparedTransaction) -> bool {
        let state = self.state.lock().await;
        state
            .completed_xmr_claim_v3
            .as_ref()
            .is_some_and(|completed| completed.result.claim == *prepared)
    }

    /// Whether `prepared` is the completed witnessed claim this sidecar
    /// holds, native or custom-token: the BTC actor's revealing claim (Taker
    /// sells BTC) or the Maker's follow-up claim (Taker sells LEZ). Its one
    /// message is signed by the swap's aggregate authority at that account's
    /// nonce, and nothing replaces it; the actor asks for the same bytes
    /// again only after it observed them absent, so they are decided on the
    /// chain again whatever the request journal holds for them (#174).
    pub async fn witnessed_claim_submission(&self, prepared: &PreparedTransaction) -> bool {
        let state = self.state.lock().await;
        state
            .completed_witnessed_claim
            .as_ref()
            .is_some_and(|completed| completed.result.claim == *prepared)
            || state
                .completed_witnessed_asset_claim_v2
                .as_ref()
                .is_some_and(|completed| completed.result.claim == *prepared)
    }

    /// Whether `prepared` is the native refund this sidecar holds: the ZEC
    /// path's `lez_refund` of a native escrow, or the BTC actor's witnessed
    /// refund (`PrepareNativeRefundRequest::new_witnessed`), which takes the
    /// same slot. One fixed destination and one nonce; a resend is always
    /// wanted (the ZEC SDK asks again only while the escrow is refundable;
    /// the BTC actor never asks again after an unknown outcome).
    pub async fn native_refund_submission(&self, prepared: &PreparedTransaction) -> bool {
        let state = self.state.lock().await;
        state
            .active_refund
            .as_ref()
            .is_some_and(|active| active.result.refund == *prepared)
    }

    /// Whether `prepared` is the native-XMR escrow pair's initialization or
    /// funding (tag 13) this sidecar holds: sent only before the funding
    /// cutoff C, the funding only once the initialization is included.
    pub async fn xmr_escrow_submission(&self, prepared: &PreparedTransaction) -> bool {
        let state = self.state.lock().await;
        state.active_xmr_escrow_v3.as_ref().is_some_and(|active| {
            active.result.initialization == *prepared || active.result.funding == *prepared
        })
    }

    fn validate_claim_supersede_request(
        &self,
        active: &ActiveClaimPrepare,
        request: &SupersedeRevealingClaimRequest,
    ) -> Result<(), NativePrepareError> {
        if request.context.run_id != active.result.context.run_id
            || request.context.sidecar_role != active.result.context.sidecar_role
            || request.runtime != self.expected_runtime
        {
            return Err(NativePrepareError::InvalidTransactionBytes);
        }
        Ok(())
    }

    fn validate_claim_supersession(
        &self,
        source: &PrepareRevealingClaimRequest,
        predecessor: &PreparedTransaction,
        request: &SupersedeRevealingClaimRequest,
        result: &SupersedeRevealingClaimResult,
    ) -> Result<(), NativePrepareError> {
        if result.context != request.context
            || result.superseded_claim_transaction_id != request.superseded_claim_transaction_id
            || result.superseded_claim_transaction_id != predecessor.transaction_id
            || result.replan_index == 0
            || result.replan_index > MAX_REVEALING_CLAIM_REPLANS
            || result.replanned_nonce <= result.superseded_nonce
            || result.superseded_nonce
                != prepared_signer_nonce(predecessor, self.signer_account_id, &self.zone())?
            || result.replanned_nonce
                != prepared_signer_nonce(&result.claim, self.signer_account_id, &self.zone())?
        {
            return Err(NativePrepareError::InvalidTransactionBytes);
        }
        self.validate_prepared_claim(
            source,
            &PrepareRevealingClaimResult::new(source.context.clone(), result.claim.clone()),
        )
    }

    /// Answers a request naming an already superseded claim from the lineage
    /// (the caller's context echoed), without a node call.
    ///
    /// # Errors
    ///
    /// Rejects role/runtime drift and a missing claim preparation.
    pub async fn replayed_claim_supersession(
        &self,
        request: &SupersedeRevealingClaimRequest,
    ) -> Result<Option<SupersedeRevealingClaimResult>, NativePrepareError> {
        let state = self.state.lock().await;
        let active = state
            .active_claim
            .as_ref()
            .ok_or(NativePrepareError::MissingPrepare)?;
        self.validate_claim_supersede_request(active, request)?;
        Ok(state
            .claim_supersessions
            .iter()
            .find(|supersession| {
                supersession.request.superseded_claim_transaction_id
                    == request.superseded_claim_transaction_id
            })
            .map(|supersession| {
                let mut answer = supersession.result.clone();
                answer.context = request.context.clone();
                answer
            }))
    }

    /// The lineage's current claim after checking that `request` names it, for
    /// the runtime's inclusion check before a fresh supersession.
    ///
    /// # Errors
    ///
    /// Rejects drift, a missing preparation, a claim that is not the current
    /// one, and an exhausted lineage.
    pub async fn current_claim_for_supersession(
        &self,
        request: &SupersedeRevealingClaimRequest,
    ) -> Result<PreparedTransaction, NativePrepareError> {
        let state = self.state.lock().await;
        let active = state
            .active_claim
            .as_ref()
            .ok_or(NativePrepareError::MissingPrepare)?;
        self.validate_claim_supersede_request(active, request)?;
        let current = Self::current_claim_in(&state).ok_or(NativePrepareError::MissingPrepare)?;
        if current.transaction_id != request.superseded_claim_transaction_id {
            return Err(NativePrepareError::SupersededPairMismatch);
        }
        if state.claim_supersessions.len() >= MAX_REVEALING_CLAIM_REPLANS as usize {
            return Err(NativePrepareError::ReplanExhausted);
        }
        Ok(current)
    }

    /// Re-plans the current owned revealing claim at the live signer nonce:
    /// the same claim message (terms, escrow, preimage) with the live nonce,
    /// reserved into lineage slot `n` before it is exposed.
    ///
    /// `superseded` is what the chain says about the hash of the claim the
    /// request names, read by the caller first. A claim that succeeded is
    /// never planned again; a reverted one may be while the claim window is
    /// open; one that is not found only once the live nonce is above its own
    /// ([`replan_allowed`]).
    ///
    /// # Errors
    ///
    /// Rejects drift, a claim that is not the current one, a claim that
    /// succeeded, a nonce that is still live, an exhausted lineage, and
    /// durable-reservation failures.
    pub async fn supersede_revealing_claim(
        &self,
        request: SupersedeRevealingClaimRequest,
        superseded: TransactionInclusion,
    ) -> Result<SupersedeRevealingClaimResult, NativePrepareError> {
        let mut state = self.state.lock().await;
        let active = state
            .active_claim
            .as_ref()
            .ok_or(NativePrepareError::MissingPrepare)?;
        self.validate_claim_supersede_request(active, &request)?;
        let source = Self::claim_source(active, &self.expected_runtime);
        if let Some(existing) = state.claim_supersessions.iter().find(|supersession| {
            supersession.request.superseded_claim_transaction_id
                == request.superseded_claim_transaction_id
        }) {
            let mut answer = existing.result.clone();
            answer.context = request.context.clone();
            return Ok(answer);
        }
        let current = Self::current_claim_in(&state).ok_or(NativePrepareError::MissingPrepare)?;
        if current.transaction_id != request.superseded_claim_transaction_id {
            return Err(NativePrepareError::SupersededPairMismatch);
        }
        let replan_index = u32::try_from(state.claim_supersessions.len())
            .ok()
            .and_then(|count| count.checked_add(1))
            .filter(|index| *index <= MAX_REVEALING_CLAIM_REPLANS)
            .ok_or(NativePrepareError::ReplanExhausted)?;
        let superseded_nonce =
            prepared_signer_nonce(&current, self.signer_account_id, &self.zone())?;
        let (live_nonce, stored_key) = self.signer_state().await?;
        replan_allowed(
            PlannedSigner::Role,
            superseded,
            superseded_nonce,
            live_nonce,
        )?;
        let claim = self.prepare_message(self.claim_message(&source, live_nonce)?, stored_key)?;
        let result = SupersedeRevealingClaimResult::new(
            request.context.clone(),
            request.superseded_claim_transaction_id,
            superseded_nonce,
            live_nonce,
            replan_index,
            claim,
        );
        self.validate_claim_supersession(&source, &current, &request, &result)?;
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Some(store) = self.durable_store.as_ref() {
            let kind = ReservationKind::native_claim_supersession(replan_index)
                .ok_or(NativePrepareError::ReplanExhausted)?;
            match store.create(kind, &request, &result) {
                Ok(()) => {}
                Err(DurableReservationError::AlreadyReserved) => {
                    let (stored_request, stored_result) = store
                        .load::<SupersedeRevealingClaimRequest, SupersedeRevealingClaimResult>(
                            kind,
                        )?
                        .ok_or(DurableReservationError::CorruptReservation)?;
                    self.validate_claim_supersession(
                        &source,
                        &current,
                        &stored_request,
                        &stored_result,
                    )?;
                    let mut answer = stored_result.clone();
                    answer.context = request.context.clone();
                    state.claim_supersessions.push(ClaimSupersession {
                        request: stored_request,
                        result: stored_result,
                    });
                    return Ok(answer);
                }
                Err(error) => return Err(error.into()),
            }
        }
        state.claim_supersessions.push(ClaimSupersession {
            request,
            result: result.clone(),
        });
        Ok(result)
    }

    /// Loads the durable claim lineage slots 1..k in order after the original
    /// claim was recovered; a slot after an absent one is corrupt state.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn recover_claim_supersessions(
        &self,
        source: &PrepareRevealingClaimRequest,
        original: &PrepareRevealingClaimResult,
    ) -> Result<Vec<ClaimSupersession>, NativePrepareError> {
        let Some(store) = self.durable_store.as_ref() else {
            return Ok(Vec::new());
        };
        let mut supersessions = Vec::new();
        let mut predecessor = original.claim.clone();
        let mut absent_from = None;
        for index in 1..=MAX_REVEALING_CLAIM_REPLANS {
            let kind = ReservationKind::native_claim_supersession(index)
                .ok_or(NativePrepareError::ReplanExhausted)?;
            let loaded = store
                .load::<SupersedeRevealingClaimRequest, SupersedeRevealingClaimResult>(kind)?;
            match (loaded, absent_from) {
                (None, None) => absent_from = Some(index),
                // The lineage is contiguous: the slot after the first absent
                // one is checked for corruption, and the scan ends there (the
                // bound is large since issue #172).
                (None, Some(_)) => break,
                (Some(_), Some(_)) => {
                    return Err(DurableReservationError::CorruptReservation.into());
                }
                (Some((stored_request, stored_result)), None) => {
                    if stored_result.replan_index != index {
                        return Err(DurableReservationError::CorruptReservation.into());
                    }
                    self.validate_claim_supersession(
                        source,
                        &predecessor,
                        &stored_request,
                        &stored_result,
                    )?;
                    predecessor = stored_result.claim.clone();
                    supersessions.push(ClaimSupersession {
                        request: stored_request,
                        result: stored_result,
                    });
                }
            }
        }
        Ok(supersessions)
    }

    /// Returns the exact owned native refund after checking observation identity.
    ///
    /// # Errors
    ///
    /// Rejects run, role, runtime, terms, preparation, or transaction-ID drift.
    pub async fn owned_native_refund(
        &self,
        request: &lez_bridge_protocol::ObserveNativeRefundRequest,
        refund_transaction_id: TransactionId,
    ) -> Result<PreparedTransaction, NativePrepareError> {
        let state = self.state.lock().await;
        let active = state
            .active_refund
            .as_ref()
            .ok_or(NativePrepareError::InvalidTransactionBytes)?;
        if active.request.context.run_id != request.context.run_id
            || active.request.context.sidecar_role != request.context.sidecar_role
            || active.request.runtime != request.runtime
            || active.request.terms != request.terms
        {
            return Err(NativePrepareError::InvalidTransactionBytes);
        }
        self.validate_prepared_refund(&active.request, &active.result)?;
        // A superseded refund is still ours and may still be observed by its
        // identity; the lineage answers for the original and every re-plan.
        std::iter::once(&active.result.refund)
            .chain(&active.superseded)
            .find(|refund| refund.transaction_id == refund_transaction_id)
            .cloned()
            .ok_or(NativePrepareError::InvalidTransactionBytes)
    }

    /// Checks that one dedicated XMR authorization submission is the exact
    /// transaction owned by this actor's durable tag-14 reservation.
    ///
    /// The generic submission allowlist intentionally remains closed to tag 14.
    ///
    /// # Errors
    ///
    /// Rejects role, run, runtime, terms, reservation, exact bytes, canonical
    /// transaction ID, signature, nonce, instruction, or durable-state drift.
    pub async fn validate_owned_xmr_claim_authorization_submission_v3(
        &self,
        request: &SubmitNativeXmrClaimAuthorizationV3Request,
    ) -> Result<(), NativePrepareError> {
        let active = self
            .state
            .lock()
            .await
            .active_xmr_claim_authorization_v3
            .clone();

        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let active = {
            let store = self
                .durable_store
                .as_ref()
                .ok_or(NativePrepareError::InvalidTransactionBytes)?;
            let (stored_request, stored_result) = store
                .load::<
                    PrepareNativeXmrClaimAuthorizationV3Request,
                    PrepareNativeXmrClaimAuthorizationV3Result,
                >(ReservationKind::XmrNativeClaimAuthorizationV3)?
                .ok_or(NativePrepareError::InvalidTransactionBytes)?;
            if active.as_ref().is_some_and(|active| {
                active.request != stored_request || active.result != stored_result
            }) {
                return Err(NativePrepareError::InvalidTransactionBytes);
            }
            ActiveXmrClaimAuthorizationPrepareV3 {
                request: stored_request,
                result: stored_result,
            }
        };

        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        let Some(active) = active else {
            return Err(NativePrepareError::InvalidTransactionBytes);
        };

        self.validate_prepared_native_xmr_claim_authorization_v3(&active.request, &active.result)?;
        if request.context.run_id != active.request.context.run_id
            || request.context.sidecar_role != Participant::Taker
            || active.request.context.sidecar_role != request.context.sidecar_role
            || request.runtime != self.expected_runtime
            || active.request.runtime != request.runtime
            || active.request.terms != request.terms
            || active.result.authorization != request.authorization
        {
            return Err(NativePrepareError::InvalidTransactionBytes);
        }
        Ok(())
    }

    /// Classifies an exact generic submission and binds XMR effects to one
    /// canonical transaction-derived request identity.
    ///
    /// # Errors
    ///
    /// Rejects arbitrary request IDs for native-XMR effects, missing or changed
    /// owner-only durable state, and every unowned or invalid transaction.
    #[allow(
        clippy::too_many_lines,
        reason = "all durable owned effect variants share one fail-closed submission classifier"
    )]
    pub(crate) async fn validate_submission_request(
        &self,
        request: &SubmitTransactionRequest,
    ) -> Result<OwnedSubmission, NativePrepareError> {
        let state = self.state.lock().await;
        if let Some(active) = state.active_xmr_escrow_v3.as_ref()
            && (active.result.initialization == request.transaction
                || active.result.funding == request.transaction)
        {
            self.validate_prepared_native_xmr_escrow_v3(&active.request, &active.result)?;
            if request.context.request_id
                != request.transaction.transaction_id.submission_request_id()
                || request.context.run_id != active.request.context.run_id
                || request.context.sidecar_role != Participant::Taker
                || active.request.context.sidecar_role != request.context.sidecar_role
                || request.runtime != self.expected_runtime
                || active.request.runtime != request.runtime
            {
                return Err(NativePrepareError::InvalidTransactionBytes);
            }

            #[cfg(any(target_os = "linux", target_os = "macos"))]
            {
                let store = self
                    .durable_store
                    .as_ref()
                    .ok_or(NativePrepareError::InvalidTransactionBytes)?;
                let (stored_request, stored_result) = store
                    .load::<PrepareNativeXmrEscrowV3Request, PrepareNativeXmrEscrowV3Result>(
                        ReservationKind::XmrNativeEscrowV3,
                    )?
                    .ok_or(NativePrepareError::InvalidTransactionBytes)?;
                if active.request != stored_request
                    || active.result != stored_result
                    || stored_request.context.run_id != request.context.run_id
                    || stored_request.context.sidecar_role != request.context.sidecar_role
                    || stored_request.runtime != request.runtime
                {
                    return Err(NativePrepareError::InvalidTransactionBytes);
                }
                self.validate_prepared_native_xmr_escrow_v3(&stored_request, &stored_result)?;
                if stored_result.initialization == request.transaction {
                    return Ok(OwnedSubmission::XmrInitialization);
                }
                if stored_result.funding == request.transaction {
                    return Ok(OwnedSubmission::XmrFunding {
                        initialization: stored_result.initialization,
                    });
                }
                return Err(NativePrepareError::InvalidTransactionBytes);
            }

            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            return Err(NativePrepareError::InvalidTransactionBytes);
        }
        if let (Some(active), Some(completed)) = (
            state.active_xmr_refund_v3.as_ref(),
            state.completed_xmr_refund_v3.as_ref(),
        ) && completed.result.refund == request.transaction
        {
            self.validate_completed_native_xmr_refund_v3(
                active,
                &completed.request,
                &completed.result,
            )?;
            if request.context.request_id
                != request.transaction.transaction_id.submission_request_id()
                || request.context.run_id != active.request.context.run_id
                || request.context.sidecar_role != Participant::Taker
                || active.request.context.sidecar_role != request.context.sidecar_role
                || request.runtime != self.expected_runtime
                || active.request.runtime != request.runtime
            {
                return Err(NativePrepareError::InvalidTransactionBytes);
            }
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            {
                self.validate_durable_owned_completed_native_xmr_refund_v3(
                    active,
                    completed,
                    &request.transaction,
                )?;
                return Ok(OwnedSubmission::XmrRefund);
            }
            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            return Err(NativePrepareError::InvalidTransactionBytes);
        }

        if let Some(active) = state.active_xmr_punish_v3.as_ref()
            && active.result.punish == request.transaction
        {
            self.validate_prepared_native_xmr_punish_v3(&active.request, &active.result)?;
            if request.context.request_id
                != request.transaction.transaction_id.submission_request_id()
                || request.context.run_id != active.request.context.run_id
                || request.context.sidecar_role != Participant::Maker
                || active.request.context.sidecar_role != request.context.sidecar_role
                || request.runtime != self.expected_runtime
                || active.request.runtime != request.runtime
            {
                return Err(NativePrepareError::InvalidTransactionBytes);
            }
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            {
                let store = self
                    .durable_store
                    .as_ref()
                    .ok_or(NativePrepareError::InvalidTransactionBytes)?;
                // Only the lineage's current punishment is admitted: a
                // superseded one can never land and is never sent again.
                let (stored_request, mut lineage) = self
                    .load_durable_xmr_punish_lineage(store)?
                    .ok_or(NativePrepareError::InvalidTransactionBytes)?;
                let stored_result = lineage
                    .pop()
                    .ok_or(NativePrepareError::InvalidTransactionBytes)?;
                if active.request != stored_request
                    || active.result != stored_result
                    || stored_request.context.run_id != request.context.run_id
                    || stored_request.context.sidecar_role != request.context.sidecar_role
                    || stored_request.runtime != request.runtime
                    || stored_result.punish != request.transaction
                {
                    return Err(NativePrepareError::InvalidTransactionBytes);
                }
                self.validate_prepared_native_xmr_punish_v3(&stored_request, &stored_result)?;
                return Ok(OwnedSubmission::XmrPunish);
            }
            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            return Err(NativePrepareError::InvalidTransactionBytes);
        }
        drop(state);

        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            let store = self
                .durable_store
                .as_ref()
                .ok_or(NativePrepareError::InvalidTransactionBytes)?;
            if let Some((prepared_request, prepared_result)) = store
                .load::<PrepareCurrentProfileClockRequest, PrepareCurrentProfileClockResult>(
                ReservationKind::XmrCurrentProfileClockV1,
            )? && prepared_result.transaction == request.transaction
            {
                self.validate_prepared_current_profile_clock(&prepared_request, &prepared_result)?;
                if request.context.request_id
                    != request.transaction.transaction_id.submission_request_id()
                    || request.context.run_id != prepared_request.context.run_id
                    || request.context.sidecar_role != Participant::Taker
                    || prepared_request.context.sidecar_role != Participant::Taker
                    || request.runtime != self.expected_runtime
                    || prepared_request.runtime != request.runtime
                {
                    return Err(NativePrepareError::InvalidTransactionBytes);
                }
                return Ok(OwnedSubmission::CurrentProfileClock);
            }
        }

        self.validate_owned_submission(&request.transaction).await?;
        Ok(OwnedSubmission::Legacy)
    }

    /// Checks that a generic submission is one of this actor's exact active
    /// durable preparations, without reconstructing or re-signing it.
    ///
    /// # Errors
    ///
    /// Rejects every byte sequence not owned by an active native or witnessed
    /// escrow, claim, or refund reservation and revalidates official canonical
    /// bytes and signatures. The exact completed durable native-XMR tag-15
    /// claim and request-bound tag-16 refund are admitted; tag 14 remains
    /// exclusive to its dedicated release route. Native-XMR tag-13 effects use
    /// the request-aware validator above.
    pub async fn validate_owned_submission(
        &self,
        prepared: &PreparedTransaction,
    ) -> Result<(), NativePrepareError> {
        let state = self.state.lock().await;
        if let Some(active) = state.active.as_ref()
            && Self::lineage_contains(&state, prepared)
        {
            self.validate_prepared(&active.request, &active.result)?;
            if let Some(last) = state.supersessions.last() {
                let predecessor = state.supersessions.len().checked_sub(2).map_or_else(
                    || (&active.result.initialization, &active.result.funding),
                    |index| {
                        (
                            &state.supersessions[index].result.initialization,
                            &state.supersessions[index].result.funding,
                        )
                    },
                );
                self.validate_supersession(
                    &active.request,
                    predecessor,
                    &last.request,
                    &last.result,
                )?;
            }
            return Ok(());
        }
        if let Some(active) = state.active_witnessed_escrow.as_ref()
            && (&active.result.initialization == prepared || &active.result.funding == prepared)
        {
            self.validate_prepared_witnessed_escrow(&active.request, &active.result)?;
            return Ok(());
        }
        if let Some(active) = state.active_witnessed_asset_escrow_v2.as_ref()
            && active
                .result
                .effects
                .iter()
                .any(|effect| &effect.transaction == prepared)
        {
            self.validate_prepared_witnessed_asset_escrow_v2(&active.request, &active.result)?;
            return Ok(());
        }
        if let Some(active) = state.active_witnessed_asset_refund_v2.as_ref()
            && &active.result.refund == prepared
        {
            self.validate_prepared_witnessed_asset_refund_v2(&active.request, &active.result)?;
            return Ok(());
        }
        if let Some(active) = state.active_xmr_punish_v3.as_ref()
            && &active.result.punish == prepared
        {
            self.validate_prepared_native_xmr_punish_v3(&active.request, &active.result)?;
            return Ok(());
        }
        if let Some(active) = state.active_refund.as_ref()
            && &active.result.refund == prepared
        {
            self.validate_prepared_refund(&active.request, &active.result)?;
            return Ok(());
        }
        // The owned revealing claim, original or any re-plan of its lineage.
        if let Some(active) = state.active_claim.as_ref()
            && Self::claim_lineage_member(&state, prepared.transaction_id).as_ref()
                == Some(prepared)
        {
            let source = Self::claim_source(active, &self.expected_runtime);
            self.validate_prepared_claim(
                &source,
                &PrepareRevealingClaimResult::new(source.context.clone(), prepared.clone()),
            )?;
            return Ok(());
        }
        if self.validate_completed_xmr_submission(&state, prepared)? {
            return Ok(());
        }
        if let (Some(active), Some(completed)) = (
            state.active_witnessed_claim.as_ref(),
            state.completed_witnessed_claim.as_ref(),
        ) && &completed.result.claim == prepared
        {
            self.validate_completed_witnessed_claim(active, &completed.request, &completed.result)?;
            return Ok(());
        }
        if let (Some(active), Some(completed)) = (
            state.active_witnessed_asset_claim_v2.as_ref(),
            state.completed_witnessed_asset_claim_v2.as_ref(),
        ) && &completed.result.claim == prepared
        {
            self.validate_completed_witnessed_asset_claim_v2(
                active,
                &completed.request,
                &completed.result,
            )?;
            return Ok(());
        }
        Err(NativePrepareError::InvalidTransactionBytes)
    }

    fn validate_completed_xmr_submission(
        &self,
        state: &PlannerState,
        prepared: &PreparedTransaction,
    ) -> Result<bool, NativePrepareError> {
        if let (Some(active), Some(completed)) = (
            state.active_xmr_claim_v3.as_ref(),
            state.completed_xmr_claim_v3.as_ref(),
        ) && &completed.result.claim == prepared
        {
            self.validate_completed_native_xmr_claim_v3(
                active,
                &completed.request,
                &completed.result,
            )?;
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            self.validate_durable_owned_completed_native_xmr_claim_v3(active, completed, prepared)?;
            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            return Err(NativePrepareError::InvalidTransactionBytes);
            return Ok(true);
        }
        if let (Some(active), Some(completed)) = (
            state.active_xmr_refund_v3.as_ref(),
            state.completed_xmr_refund_v3.as_ref(),
        ) && &completed.result.refund == prepared
        {
            self.validate_completed_native_xmr_refund_v3(
                active,
                &completed.request,
                &completed.result,
            )?;
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            self.validate_durable_owned_completed_native_xmr_refund_v3(
                active, completed, prepared,
            )?;
            #[cfg(not(any(target_os = "linux", target_os = "macos")))]
            return Err(NativePrepareError::InvalidTransactionBytes);
            return Ok(true);
        }
        Ok(false)
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn recover_durable(
        &self,
        request: &PrepareNativeEscrowRequest,
    ) -> Result<Option<PrepareNativeEscrowResult>, NativePrepareError> {
        let Some(store) = self.durable_store.as_ref() else {
            return Ok(None);
        };
        if store
            .load::<PrepareNativeXmrEscrowV3Request, PrepareNativeXmrEscrowV3Result>(
                ReservationKind::XmrNativeEscrowV3,
            )?
            .is_some()
        {
            return Err(NativePrepareError::ActivePrepare);
        }
        if store
            .load::<PrepareWitnessedEscrowRequest, PrepareWitnessedEscrowResult>(
                ReservationKind::WitnessedEscrow,
            )?
            .is_some()
        {
            return Err(NativePrepareError::ActivePrepare);
        }
        let Some((stored_request, stored_result)) = store
            .load::<PrepareNativeEscrowRequest, PrepareNativeEscrowResult>(
                ReservationKind::NativeEscrow,
            )?
        else {
            return Ok(None);
        };
        self.validate_request(&stored_request)?;
        self.validate_prepared(&stored_request, &stored_result)?;
        if &stored_request != request {
            return Err(NativePrepareError::ActivePrepare);
        }
        Ok(Some(stored_result))
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn recover_durable_xmr_escrow_v3(
        &self,
        request: &PrepareNativeXmrEscrowV3Request,
    ) -> Result<Option<PrepareNativeXmrEscrowV3Result>, NativePrepareError> {
        let Some(store) = self.durable_store.as_ref() else {
            return Ok(None);
        };
        if store
            .load::<PrepareNativeEscrowRequest, PrepareNativeEscrowResult>(
                ReservationKind::NativeEscrow,
            )?
            .is_some()
            || store
                .load::<PrepareWitnessedEscrowRequest, PrepareWitnessedEscrowResult>(
                    ReservationKind::WitnessedEscrow,
                )?
                .is_some()
        {
            return Err(NativePrepareError::ActivePrepare);
        }
        let Some((stored_request, stored_result)) = store
            .load::<PrepareNativeXmrEscrowV3Request, PrepareNativeXmrEscrowV3Result>(
                ReservationKind::XmrNativeEscrowV3,
            )?
        else {
            return Ok(None);
        };
        self.validate_prepared_native_xmr_escrow_v3(&stored_request, &stored_result)?;
        if &stored_request != request {
            return Err(NativePrepareError::ActivePrepare);
        }
        Ok(Some(stored_result))
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn recover_durable_xmr_claim_authorization_v3(
        &self,
        request: &PrepareNativeXmrClaimAuthorizationV3Request,
    ) -> Result<Option<PrepareNativeXmrClaimAuthorizationV3Result>, NativePrepareError> {
        let Some(store) = self.durable_store.as_ref() else {
            return Ok(None);
        };
        let Some((stored_request, stored_result)) = store.load::<
            PrepareNativeXmrClaimAuthorizationV3Request,
            PrepareNativeXmrClaimAuthorizationV3Result,
        >(ReservationKind::XmrNativeClaimAuthorizationV3)?
        else {
            return Ok(None);
        };
        self.validate_prepared_native_xmr_claim_authorization_v3(&stored_request, &stored_result)?;
        if &stored_request != request {
            return Err(NativePrepareError::ActiveXmrClaimAuthorizationPrepare);
        }
        Ok(Some(stored_result))
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn recover_durable_xmr_claim_v3(
        &self,
        request: &PrepareNativeXmrClaimV3Request,
    ) -> Result<Option<PrepareNativeXmrClaimV3Result>, NativePrepareError> {
        let Some(store) = self.durable_store.as_ref() else {
            return Ok(None);
        };
        let Some((stored_request, stored_result)) = store
            .load::<PrepareNativeXmrClaimV3Request, PrepareNativeXmrClaimV3Result>(
                ReservationKind::XmrNativeClaimV3,
            )?
        else {
            return Ok(None);
        };
        self.validate_prepared_native_xmr_claim_v3(&stored_request, &stored_result)?;
        if &stored_request != request {
            return Err(NativePrepareError::ActiveWitnessedClaimPrepare);
        }
        Ok(Some(stored_result))
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn load_durable_xmr_claim_v3_for_completion(
        &self,
        completion: &CompleteNativeXmrClaimV3Request,
    ) -> Result<Option<ActiveXmrClaimPrepareV3>, NativePrepareError> {
        let Some(store) = self.durable_store.as_ref() else {
            return Ok(None);
        };
        let Some((stored_request, stored_result)) = store
            .load::<PrepareNativeXmrClaimV3Request, PrepareNativeXmrClaimV3Result>(
                ReservationKind::XmrNativeClaimV3,
            )?
        else {
            return Ok(None);
        };
        self.validate_prepared_native_xmr_claim_v3(&stored_request, &stored_result)?;
        if stored_request.context.request_id != completion.claim.preparation_request_id
            || stored_request.context.run_id != completion.context.run_id
            || stored_request.context.sidecar_role != completion.context.sidecar_role
            || stored_request.runtime != completion.runtime
            || stored_request.terms != completion.terms
            || stored_result.claim != completion.claim
        {
            return Err(NativePrepareError::ActiveWitnessedClaimPrepare);
        }
        Ok(Some(ActiveXmrClaimPrepareV3 {
            request: stored_request,
            result: stored_result,
        }))
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn recover_durable_xmr_claim_v3_completion(
        &self,
        active: &ActiveXmrClaimPrepareV3,
        request: &CompleteNativeXmrClaimV3Request,
    ) -> Result<Option<CompleteNativeXmrClaimV3Result>, NativePrepareError> {
        let Some(store) = self.durable_store.as_ref() else {
            return Ok(None);
        };
        let Some((stored_request, stored_result)) = store
            .load::<CompleteNativeXmrClaimV3Request, CompleteNativeXmrClaimV3Result>(
                ReservationKind::XmrNativeClaimCompletionV3,
            )?
        else {
            return Ok(None);
        };
        self.validate_xmr_claim_v3_completion_request(active, &stored_request)?;
        self.validate_completed_native_xmr_claim_v3(active, &stored_request, &stored_result)?;
        if &stored_request != request {
            return Err(NativePrepareError::ActiveWitnessedClaimCompletion);
        }
        Ok(Some(stored_result))
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn recover_durable_xmr_refund_v3(
        &self,
        request: &PrepareNativeXmrRefundV3Request,
    ) -> Result<Option<PrepareNativeXmrRefundV3Result>, NativePrepareError> {
        let Some(store) = self.durable_store.as_ref() else {
            return Ok(None);
        };
        let Some((stored_request, stored_result)) = store
            .load::<PrepareNativeXmrRefundV3Request, PrepareNativeXmrRefundV3Result>(
                ReservationKind::XmrNativeRefundV3,
            )?
        else {
            return Ok(None);
        };
        self.validate_prepared_native_xmr_refund_v3(&stored_request, &stored_result)?;
        if &stored_request != request {
            return Err(NativePrepareError::ActiveXmrRefundPrepare);
        }
        Ok(Some(stored_result))
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn load_durable_xmr_refund_v3_for_completion(
        &self,
        completion: &CompleteNativeXmrRefundV3Request,
    ) -> Result<Option<ActiveXmrRefundPrepareV3>, NativePrepareError> {
        let Some(store) = self.durable_store.as_ref() else {
            return Ok(None);
        };
        let Some((stored_request, stored_result)) = store
            .load::<PrepareNativeXmrRefundV3Request, PrepareNativeXmrRefundV3Result>(
                ReservationKind::XmrNativeRefundV3,
            )?
        else {
            return Ok(None);
        };
        self.validate_prepared_native_xmr_refund_v3(&stored_request, &stored_result)?;
        if stored_request.context.request_id != completion.refund.preparation_request_id
            || stored_request.context.run_id != completion.context.run_id
            || stored_request.context.sidecar_role != completion.context.sidecar_role
            || stored_request.runtime != completion.runtime
            || stored_request.terms != completion.terms
            || stored_result.refund != completion.refund
        {
            return Err(NativePrepareError::ActiveXmrRefundPrepare);
        }
        Ok(Some(ActiveXmrRefundPrepareV3 {
            request: stored_request,
            result: stored_result,
        }))
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn recover_durable_xmr_refund_v3_completion(
        &self,
        active: &ActiveXmrRefundPrepareV3,
        request: &CompleteNativeXmrRefundV3Request,
    ) -> Result<Option<CompleteNativeXmrRefundV3Result>, NativePrepareError> {
        let Some(store) = self.durable_store.as_ref() else {
            return Ok(None);
        };
        let Some((stored_request, stored_result)) = store
            .load::<CompleteNativeXmrRefundV3Request, CompleteNativeXmrRefundV3Result>(
                ReservationKind::XmrNativeRefundCompletionV3,
            )?
        else {
            return Ok(None);
        };
        self.validate_xmr_refund_v3_completion_request(active, &stored_request)?;
        self.validate_completed_native_xmr_refund_v3(active, &stored_request, &stored_result)?;
        if &stored_request != request {
            return Err(NativePrepareError::ActiveXmrRefundCompletion);
        }
        Ok(Some(stored_result))
    }

    /// The durable tag-17 lineage, current punishment last.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn recover_durable_xmr_punish_v3(
        &self,
        request: &PrepareNativeXmrPunishV3Request,
    ) -> Result<Option<ActiveXmrPunishPrepareV3>, NativePrepareError> {
        let Some(store) = self.durable_store.as_ref() else {
            return Ok(None);
        };
        let Some((stored_request, mut lineage)) = self.load_durable_xmr_punish_lineage(store)?
        else {
            return Ok(None);
        };
        if &stored_request != request {
            return Err(NativePrepareError::ActiveXmrPunishPrepare);
        }
        let replans = u32::try_from(lineage.len() - 1)
            .map_err(|_| DurableReservationError::CorruptReservation)?;
        let result = lineage
            .pop()
            .ok_or(DurableReservationError::CorruptReservation)?;
        Ok(Some(ActiveXmrPunishPrepareV3 {
            request: stored_request,
            result,
            replans,
        }))
    }

    /// Loads the original tag-17 reservation and its re-plan slots 1..k in
    /// order, each revalidated, for the same request and at a nonce above
    /// its predecessor's; a slot after an absent one is corrupt state.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn load_durable_xmr_punish_lineage(
        &self,
        store: &DurableReservationStore,
    ) -> Result<
        Option<(
            PrepareNativeXmrPunishV3Request,
            Vec<PrepareNativeXmrPunishV3Result>,
        )>,
        NativePrepareError,
    > {
        let Some((stored_request, original)) = store
            .load::<PrepareNativeXmrPunishV3Request, PrepareNativeXmrPunishV3Result>(
                ReservationKind::XmrNativePunishV3,
            )?
        else {
            return Ok(None);
        };
        self.validate_prepared_native_xmr_punish_v3(&stored_request, &original)?;
        let mut lineage = vec![original];
        let mut absent = false;
        for index in 1..=MAX_XMR_PUNISH_REPLANS {
            let kind = ReservationKind::xmr_native_punish_supersession(index)
                .ok_or(NativePrepareError::ReplanExhausted)?;
            let loaded = store
                .load::<PrepareNativeXmrPunishV3Request, PrepareNativeXmrPunishV3Result>(kind)?;
            match (loaded, absent) {
                (None, false) => absent = true,
                // The lineage is contiguous: the slot after the first absent
                // one is checked for corruption, and the scan ends there.
                (None, true) => break,
                (Some(_), true) => return Err(DurableReservationError::CorruptReservation.into()),
                (Some((slot_request, slot_result)), false) => {
                    self.validate_prepared_native_xmr_punish_v3(&slot_request, &slot_result)?;
                    let predecessor = lineage
                        .last()
                        .ok_or(DurableReservationError::CorruptReservation)?;
                    if slot_request != stored_request
                        || prepared_signer_nonce(
                            &slot_result.punish,
                            self.signer_account_id,
                            &self.zone(),
                        )? <= prepared_signer_nonce(
                            &predecessor.punish,
                            self.signer_account_id,
                            &self.zone(),
                        )?
                    {
                        return Err(DurableReservationError::CorruptReservation.into());
                    }
                    lineage.push(slot_result);
                }
            }
        }
        Ok(Some((stored_request, lineage)))
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn recover_durable_witnessed_escrow(
        &self,
        request: &PrepareWitnessedEscrowRequest,
    ) -> Result<Option<PrepareWitnessedEscrowResult>, NativePrepareError> {
        let Some(store) = self.durable_store.as_ref() else {
            return Ok(None);
        };
        if store
            .load::<PrepareNativeXmrEscrowV3Request, PrepareNativeXmrEscrowV3Result>(
                ReservationKind::XmrNativeEscrowV3,
            )?
            .is_some()
        {
            return Err(NativePrepareError::ActiveWitnessedEscrowPrepare);
        }
        if store
            .load::<PrepareNativeEscrowRequest, PrepareNativeEscrowResult>(
                ReservationKind::NativeEscrow,
            )?
            .is_some()
        {
            return Err(NativePrepareError::ActiveWitnessedEscrowPrepare);
        }
        let Some((stored_request, stored_result)) = store
            .load::<PrepareWitnessedEscrowRequest, PrepareWitnessedEscrowResult>(
                ReservationKind::WitnessedEscrow,
            )?
        else {
            return Ok(None);
        };
        self.validate_prepared_witnessed_escrow(&stored_request, &stored_result)?;
        if &stored_request != request {
            return Err(NativePrepareError::ActiveWitnessedEscrowPrepare);
        }
        Ok(Some(stored_result))
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn recover_durable_witnessed_asset_escrow_v2(
        &self,
        request: &PrepareWitnessedAssetEscrowV2Request,
    ) -> Result<Option<PrepareWitnessedAssetEscrowV2Result>, NativePrepareError> {
        let Some(store) = self.durable_store.as_ref() else {
            return Ok(None);
        };
        let Some((stored_request, stored_result)) = store
            .load::<PrepareWitnessedAssetEscrowV2Request, PrepareWitnessedAssetEscrowV2Result>(
                ReservationKind::WitnessedAssetEscrowV2,
            )?
        else {
            return Ok(None);
        };
        self.validate_prepared_witnessed_asset_escrow_v2(&stored_request, &stored_result)?;
        if &stored_request != request {
            return Err(NativePrepareError::ActiveWitnessedAssetEscrowPrepare);
        }
        Ok(Some(stored_result))
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn recover_durable_witnessed_asset_claim_v2(
        &self,
        request: &PrepareWitnessedAssetClaimV2Request,
    ) -> Result<Option<PrepareWitnessedAssetClaimV2Result>, NativePrepareError> {
        let Some(store) = self.durable_store.as_ref() else {
            return Ok(None);
        };
        let Some((stored_request, stored_result)) = store
            .load::<PrepareWitnessedAssetClaimV2Request, PrepareWitnessedAssetClaimV2Result>(
                ReservationKind::WitnessedAssetClaimV2,
            )?
        else {
            return Ok(None);
        };
        self.validate_prepared_witnessed_asset_claim_v2(&stored_request, &stored_result)?;
        if &stored_request != request {
            return Err(NativePrepareError::ActiveWitnessedAssetClaimPrepare);
        }
        Ok(Some(stored_result))
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn load_durable_witnessed_asset_claim_v2_for_completion(
        &self,
        completion: &CompleteWitnessedAssetClaimV2Request,
    ) -> Result<Option<ActiveWitnessedAssetClaimV2>, NativePrepareError> {
        let Some(store) = self.durable_store.as_ref() else {
            return Ok(None);
        };
        let Some((stored_request, stored_result)) = store
            .load::<PrepareWitnessedAssetClaimV2Request, PrepareWitnessedAssetClaimV2Result>(
                ReservationKind::WitnessedAssetClaimV2,
            )?
        else {
            return Ok(None);
        };
        self.validate_prepared_witnessed_asset_claim_v2(&stored_request, &stored_result)?;
        if stored_request.context.request_id != completion.claim.preparation_request_id
            || stored_request.context.run_id != completion.context.run_id
            || stored_request.context.sidecar_role != completion.context.sidecar_role
            || stored_request.runtime != completion.runtime
            || stored_request.terms != completion.terms
            || stored_result.claim != completion.claim
        {
            return Err(NativePrepareError::ActiveWitnessedAssetClaimPrepare);
        }
        Ok(Some(ActiveWitnessedAssetClaimV2 {
            request: stored_request,
            result: stored_result,
        }))
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn recover_durable_witnessed_asset_claim_completion_v2(
        &self,
        active: &ActiveWitnessedAssetClaimV2,
        request: &CompleteWitnessedAssetClaimV2Request,
    ) -> Result<Option<CompleteWitnessedAssetClaimV2Result>, NativePrepareError> {
        let Some(store) = self.durable_store.as_ref() else {
            return Ok(None);
        };
        let Some((stored_request, stored_result)) = store
            .load::<CompleteWitnessedAssetClaimV2Request, CompleteWitnessedAssetClaimV2Result>(
                ReservationKind::WitnessedAssetClaimCompletionV2,
            )?
        else {
            return Ok(None);
        };
        self.validate_witnessed_asset_completion_v2_request(active, &stored_request)?;
        self.validate_completed_witnessed_asset_claim_v2(active, &stored_request, &stored_result)?;
        if &stored_request != request {
            return Err(NativePrepareError::ActiveWitnessedAssetClaimCompletion);
        }
        Ok(Some(stored_result))
    }

    /// The durable refund lineage: the original reservation and its re-plan
    /// slots 1..k in order, each revalidated, for the same request and at a
    /// nonce above its predecessor's; a slot after an absent one is corrupt
    /// state. The last one is the current refund.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn recover_durable_witnessed_asset_refund_v2(
        &self,
        request: &PrepareWitnessedAssetRefundV2Request,
    ) -> Result<Option<ActiveWitnessedAssetRefundV2>, NativePrepareError> {
        let Some(store) = self.durable_store.as_ref() else {
            return Ok(None);
        };
        let Some((stored_request, original)) = store
            .load::<PrepareWitnessedAssetRefundV2Request, PrepareWitnessedAssetRefundV2Result>(
                ReservationKind::WitnessedAssetRefundV2,
            )?
        else {
            return Ok(None);
        };
        self.validate_prepared_witnessed_asset_refund_v2(&stored_request, &original)?;
        if &stored_request != request {
            return Err(NativePrepareError::ActiveWitnessedAssetRefundPrepare);
        }
        let mut result = original;
        let mut superseded = Vec::new();
        let mut absent = false;
        for index in 1..=MAX_NATIVE_REFUND_REPLANS {
            let kind = ReservationKind::witnessed_asset_refund_supersession(index)
                .ok_or(NativePrepareError::ReplanExhausted)?;
            let loaded = store
                .load::<PrepareWitnessedAssetRefundV2Request, PrepareWitnessedAssetRefundV2Result>(
                    kind,
                )?;
            match (loaded, absent) {
                (None, false) => absent = true,
                // The lineage is contiguous: the slot after the first absent
                // one is checked for corruption, and the scan ends there.
                (None, true) => break,
                (Some(_), true) => return Err(DurableReservationError::CorruptReservation.into()),
                (Some((slot_request, slot_result)), false) => {
                    self.validate_prepared_witnessed_asset_refund_v2(&slot_request, &slot_result)?;
                    if slot_request != stored_request
                        || prepared_signer_nonce(
                            &slot_result.refund,
                            self.signer_account_id,
                            &self.zone(),
                        )? <= prepared_signer_nonce(
                            &result.refund,
                            self.signer_account_id,
                            &self.zone(),
                        )?
                    {
                        return Err(DurableReservationError::CorruptReservation.into());
                    }
                    superseded.push(std::mem::replace(&mut result, slot_result).refund);
                }
            }
        }
        Ok(Some(ActiveWitnessedAssetRefundV2 {
            request: stored_request,
            result,
            superseded,
        }))
    }

    /// The durable refund lineage: the original reservation and its re-plan
    /// slots 1..k in order, each revalidated, for the same request and at a
    /// nonce above its predecessor's; a slot after an absent one is corrupt
    /// state. The last one is the current refund.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn recover_durable_refund(
        &self,
        request: &PrepareNativeRefundRequest,
    ) -> Result<Option<ActiveRefundPrepare>, NativePrepareError> {
        let Some(store) = self.durable_store.as_ref() else {
            return Ok(None);
        };
        let Some((stored_request, original)) = store
            .load::<PrepareNativeRefundRequest, PrepareNativeRefundResult>(
                ReservationKind::NativeRefund,
            )?
        else {
            return Ok(None);
        };
        self.validate_prepared_refund(&stored_request, &original)?;
        if &stored_request != request {
            return Err(NativePrepareError::ActiveRefundPrepare);
        }
        let mut result = original;
        let mut superseded = Vec::new();
        let mut absent = false;
        for index in 1..=MAX_NATIVE_REFUND_REPLANS {
            let kind = ReservationKind::native_refund_supersession(index)
                .ok_or(NativePrepareError::ReplanExhausted)?;
            let loaded =
                store.load::<PrepareNativeRefundRequest, PrepareNativeRefundResult>(kind)?;
            match (loaded, absent) {
                (None, false) => absent = true,
                // The lineage is contiguous: the slot after the first absent
                // one is checked for corruption, and the scan ends there.
                (None, true) => break,
                (Some(_), true) => return Err(DurableReservationError::CorruptReservation.into()),
                (Some((slot_request, slot_result)), false) => {
                    self.validate_prepared_refund(&slot_request, &slot_result)?;
                    if slot_request != stored_request
                        || prepared_signer_nonce(
                            &slot_result.refund,
                            self.signer_account_id,
                            &self.zone(),
                        )? <= prepared_signer_nonce(
                            &result.refund,
                            self.signer_account_id,
                            &self.zone(),
                        )?
                    {
                        return Err(DurableReservationError::CorruptReservation.into());
                    }
                    superseded.push(std::mem::replace(&mut result, slot_result).refund);
                }
            }
        }
        Ok(Some(ActiveRefundPrepare {
            request: stored_request,
            result,
            superseded,
        }))
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn recover_durable_claim(
        &self,
        request: &PrepareRevealingClaimRequest,
    ) -> Result<Option<PrepareRevealingClaimResult>, NativePrepareError> {
        let Some(store) = self.durable_store.as_ref() else {
            return Ok(None);
        };
        let Some((stored_request, stored_result)) = store
            .load::<PrepareRevealingClaimRequest, PrepareRevealingClaimResult>(
                ReservationKind::NativeClaim,
            )?
        else {
            return Ok(None);
        };
        self.validate_claim_request(&stored_request)?;
        self.validate_prepared_claim(&stored_request, &stored_result)?;
        if &stored_request != request {
            return Err(NativePrepareError::ActiveClaimPrepare);
        }
        Ok(Some(stored_result))
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn recover_durable_witnessed_claim(
        &self,
        request: &PrepareWitnessedClaimRequest,
    ) -> Result<Option<PrepareWitnessedClaimResult>, NativePrepareError> {
        let Some(store) = self.durable_store.as_ref() else {
            return Ok(None);
        };
        let Some((stored_request, stored_result)) = store
            .load::<PrepareWitnessedClaimRequest, PrepareWitnessedClaimResult>(
                ReservationKind::WitnessedClaim,
            )?
        else {
            return Ok(None);
        };
        self.validate_prepared_witnessed_claim(&stored_request, &stored_result)?;
        if &stored_request != request {
            return Err(NativePrepareError::ActiveWitnessedClaimPrepare);
        }
        Ok(Some(stored_result))
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn load_durable_witnessed_claim_for_completion(
        &self,
        completion: &CompleteWitnessedClaimRequest,
    ) -> Result<Option<ActiveWitnessedClaimPrepare>, NativePrepareError> {
        let Some(store) = self.durable_store.as_ref() else {
            return Ok(None);
        };
        let Some((stored_request, stored_result)) = store
            .load::<PrepareWitnessedClaimRequest, PrepareWitnessedClaimResult>(
                ReservationKind::WitnessedClaim,
            )?
        else {
            return Ok(None);
        };
        self.validate_prepared_witnessed_claim(&stored_request, &stored_result)?;
        if stored_request.context.request_id != completion.claim.preparation_request_id
            || stored_request.context.run_id != completion.context.run_id
            || stored_request.context.sidecar_role != completion.context.sidecar_role
            || stored_request.runtime != completion.runtime
            || stored_result.claim != completion.claim
        {
            return Err(NativePrepareError::ActiveWitnessedClaimPrepare);
        }
        Ok(Some(ActiveWitnessedClaimPrepare {
            request: stored_request,
            result: stored_result,
        }))
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn recover_durable_witnessed_completion(
        &self,
        active: &ActiveWitnessedClaimPrepare,
        request: &CompleteWitnessedClaimRequest,
    ) -> Result<Option<CompleteWitnessedClaimResult>, NativePrepareError> {
        let Some(store) = self.durable_store.as_ref() else {
            return Ok(None);
        };
        let Some((stored_request, stored_result)) = store
            .load::<CompleteWitnessedClaimRequest, CompleteWitnessedClaimResult>(
                ReservationKind::WitnessedClaimCompletion,
            )?
        else {
            return Ok(None);
        };
        self.validate_witnessed_completion_request(active, &stored_request)?;
        self.validate_completed_witnessed_claim(active, &stored_request, &stored_result)?;
        if &stored_request != request {
            return Err(NativePrepareError::ActiveWitnessedClaimCompletion);
        }
        Ok(Some(stored_result))
    }

    /// Validates a recovered exact pair against its original complete request.
    ///
    /// This validation primitive neither caches recovered bytes nor makes them
    /// eligible for submission.
    ///
    /// # Errors
    ///
    /// Rejects context/runtime/role/signer drift, noncanonical bytes, hash or
    /// signature substitution, nonconsecutive nonces, and any generated
    /// instruction or ordered-account mismatch.
    pub fn validate_prepared(
        &self,
        request: &PrepareNativeEscrowRequest,
        result: &PrepareNativeEscrowResult,
    ) -> Result<(), NativePrepareError> {
        self.validate_request(request)?;
        if result.context != request.context
            || result.initialization == result.funding
            || result.initialization.transaction_id == result.funding.transaction_id
        {
            return Err(NativePrepareError::InvalidTransactionBytes);
        }
        let initialization = decode_prepared_for_signer(
            &result.initialization,
            self.signer_account_id,
            &self.zone(),
        )?;
        let funding =
            decode_prepared_for_signer(&result.funding, self.signer_account_id, &self.zone())?;
        let initialization_nonce = sole_nonce(initialization.message())?;
        let expected_funding_nonce = initialization_nonce
            .checked_add(1)
            .ok_or(NativePrepareError::NonceOverflow)?;
        let funding_nonce = sole_nonce(funding.message())?;
        if funding_nonce != expected_funding_nonce {
            return Err(NativePrepareError::InvalidTransactionBytes);
        }
        let (expected_initialization, expected_funding) =
            self.plan_messages(request, initialization_nonce, expected_funding_nonce)?;
        if initialization.message() != &expected_initialization
            || funding.message() != &expected_funding
        {
            return Err(NativePrepareError::InvalidTransactionBytes);
        }
        Ok(())
    }

    /// Validates a recovered XMR-native pair against every request and ABI fact.
    ///
    /// # Errors
    ///
    /// Rejects request, terms, role, runtime, account, instruction, nonce,
    /// signature, transaction-ID, or canonical-byte drift.
    pub fn validate_prepared_native_xmr_escrow_v3(
        &self,
        request: &PrepareNativeXmrEscrowV3Request,
        result: &PrepareNativeXmrEscrowV3Result,
    ) -> Result<(), NativePrepareError> {
        validate_prepared_native_xmr_escrow_v3_public(&self.expected_runtime, request, result, None)
    }

    /// Validates one recovered XMR claim authorization against its request and ABI.
    ///
    /// The transaction must equal the tag-14 message rebuilt from the terms
    /// and the claim partial at its own single nonce, which must be past the
    /// swap's durable tag-13 funding nonce.
    ///
    /// # Errors
    ///
    /// Rejects request, partial, durable escrow, nonce, account order, signer,
    /// instruction, transaction ID, signature, or canonical-byte drift.
    pub fn validate_prepared_native_xmr_claim_authorization_v3(
        &self,
        request: &PrepareNativeXmrClaimAuthorizationV3Request,
        result: &PrepareNativeXmrClaimAuthorizationV3Result,
    ) -> Result<(), NativePrepareError> {
        self.validate_xmr_claim_authorization_v3_request(request)?;
        if result.context != request.context || result.terms != request.terms {
            return Err(NativePrepareError::InvalidTransactionBytes);
        }
        let authorization = decode_prepared_for_signer(
            &result.authorization,
            self.signer_account_id,
            &self.zone(),
        )?;
        let authorization_nonce = sole_nonce(authorization.message())?;
        if authorization_nonce < self.xmr_claim_authorization_lowest_nonce(request)?.0 {
            return Err(NativePrepareError::InvalidTransactionBytes);
        }
        let expected = self.xmr_claim_authorization_message(request, authorization_nonce)?;
        if authorization.message() != &expected {
            return Err(NativePrepareError::InvalidTransactionBytes);
        }
        Ok(())
    }

    /// Revalidates one signed durable tag-17 reservation against its request.
    ///
    /// The transaction must equal the tag-17 message rebuilt from the terms
    /// (program, ordered accounts, swap instruction) at its own single nonce.
    /// It is not compared with the committed `punish_message_hash`, which is
    /// the same message at the nonce Stage A was planned with (0 from the
    /// Maker Node): the claimant is the Maker's shared LEZ owner, whose nonce
    /// at punish time cannot be known when Stage A is signed, and the guest
    /// authorises tag 17 by its signer and the `punish_at` window only.
    ///
    /// # Errors
    ///
    /// Rejects role/runtime/terms, signer, ordered accounts, generated
    /// instruction, signature, transaction ID, or byte drift.
    pub fn validate_prepared_native_xmr_punish_v3(
        &self,
        request: &PrepareNativeXmrPunishV3Request,
        result: &PrepareNativeXmrPunishV3Result,
    ) -> Result<(), NativePrepareError> {
        self.validate_xmr_punish_v3_request(request)?;
        if result.context != request.context || result.terms != request.terms {
            return Err(NativePrepareError::InvalidTransactionBytes);
        }
        let transaction =
            decode_prepared_for_signer(&result.punish, self.signer_account_id, &self.zone())?;
        let nonce = sole_nonce(transaction.message())?;
        let expected = self.xmr_punish_v3_message(request, nonce)?;
        if transaction.message() != &expected {
            return Err(NativePrepareError::InvalidTransactionBytes);
        }
        Ok(())
    }

    /// Revalidates one durable unsigned tag-15 reservation against its request.
    ///
    /// # Errors
    ///
    /// Rejects role/runtime/terms, preparation identity, signed digest,
    /// signer, nonce, declared actors, escrow message, or canonical-byte
    /// drift.
    pub fn validate_prepared_native_xmr_claim_v3(
        &self,
        request: &PrepareNativeXmrClaimV3Request,
        result: &PrepareNativeXmrClaimV3Result,
    ) -> Result<(), NativePrepareError> {
        let (expected, x_only) = self.xmr_claim_v3_message(request)?;
        if result.context != request.context
            || result.terms != request.terms
            || result.claim.preparation_request_id != request.context.request_id
        {
            return Err(NativePrepareError::InvalidTransactionBytes);
        }
        if decode_witnessed_message(&result.claim, &self.zone(), &x_only)? != expected {
            return Err(NativePrepareError::InvalidTransactionBytes);
        }
        Ok(())
    }

    fn validate_xmr_claim_v3_completion_request(
        &self,
        active: &ActiveXmrClaimPrepareV3,
        request: &CompleteNativeXmrClaimV3Request,
    ) -> Result<(), NativePrepareError> {
        self.validate_prepared_native_xmr_claim_v3(&active.request, &active.result)?;
        if request.context.run_id != active.request.context.run_id
            || request.context.sidecar_role != Participant::Maker
            || request.context.sidecar_role != self.role
            || request.context.request_id == active.request.context.request_id
            || request.runtime != active.request.runtime
            || request.runtime != self.expected_runtime
            || request.terms != active.request.terms
            || request.claim != active.result.claim
            || request.claim.preparation_request_id != active.request.context.request_id
        {
            return Err(NativePrepareError::InvalidTransactionBytes);
        }
        Ok(())
    }

    fn validate_completed_native_xmr_claim_v3(
        &self,
        active: &ActiveXmrClaimPrepareV3,
        request: &CompleteNativeXmrClaimV3Request,
        result: &CompleteNativeXmrClaimV3Result,
    ) -> Result<(), NativePrepareError> {
        self.validate_xmr_claim_v3_completion_request(active, request)?;
        if result.context != request.context || result.terms != request.terms {
            return Err(NativePrepareError::InvalidTransactionBytes);
        }
        let x_only = *active
            .request
            .terms
            .to_input()
            .claim_aggregate_x_only_public_key
            .as_bytes();
        validate_completed_aggregate(
            &active.result.claim,
            &result.claim,
            &self.zone(),
            &x_only,
            request.aggregate_signature.as_bytes(),
        )
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn validate_durable_owned_completed_native_xmr_claim_v3(
        &self,
        active: &ActiveXmrClaimPrepareV3,
        completed: &ActiveXmrClaimCompletionV3,
        prepared: &PreparedTransaction,
    ) -> Result<(), NativePrepareError> {
        let store = self
            .durable_store
            .as_ref()
            .ok_or(NativePrepareError::InvalidTransactionBytes)?;
        let (stored_prepare_request, stored_prepare_result) = store
            .load::<PrepareNativeXmrClaimV3Request, PrepareNativeXmrClaimV3Result>(
                ReservationKind::XmrNativeClaimV3,
            )?
            .ok_or(NativePrepareError::InvalidTransactionBytes)?;
        let (stored_completion_request, stored_completion_result) = store
            .load::<CompleteNativeXmrClaimV3Request, CompleteNativeXmrClaimV3Result>(
                ReservationKind::XmrNativeClaimCompletionV3,
            )?
            .ok_or(NativePrepareError::InvalidTransactionBytes)?;
        if active.request != stored_prepare_request
            || active.result != stored_prepare_result
            || completed.request != stored_completion_request
            || completed.result != stored_completion_result
            || &stored_completion_result.claim != prepared
        {
            return Err(NativePrepareError::InvalidTransactionBytes);
        }
        let stored_active = ActiveXmrClaimPrepareV3 {
            request: stored_prepare_request,
            result: stored_prepare_result,
        };
        self.validate_completed_native_xmr_claim_v3(
            &stored_active,
            &stored_completion_request,
            &stored_completion_result,
        )
    }

    /// Revalidates one durable unsigned tag-16 reservation against its request.
    ///
    /// # Errors
    ///
    /// Rejects role/runtime/terms, preparation identity, signed digest,
    /// signer, nonce, declared actors, escrow message, or canonical-byte
    /// drift.
    pub fn validate_prepared_native_xmr_refund_v3(
        &self,
        request: &PrepareNativeXmrRefundV3Request,
        result: &PrepareNativeXmrRefundV3Result,
    ) -> Result<(), NativePrepareError> {
        let (expected, x_only) = self.xmr_refund_v3_message(request)?;
        if result.context != request.context
            || result.terms != request.terms
            || result.refund.preparation_request_id != request.context.request_id
        {
            return Err(NativePrepareError::InvalidTransactionBytes);
        }
        if decode_witnessed_message(&result.refund, &self.zone(), &x_only)? != expected {
            return Err(NativePrepareError::InvalidTransactionBytes);
        }
        Ok(())
    }

    fn validate_xmr_refund_v3_completion_request(
        &self,
        active: &ActiveXmrRefundPrepareV3,
        request: &CompleteNativeXmrRefundV3Request,
    ) -> Result<(), NativePrepareError> {
        self.validate_prepared_native_xmr_refund_v3(&active.request, &active.result)?;
        if request.context.run_id != active.request.context.run_id
            || request.context.sidecar_role != Participant::Taker
            || request.context.sidecar_role != self.role
            || request.context.request_id == active.request.context.request_id
            || request.runtime != active.request.runtime
            || request.runtime != self.expected_runtime
            || request.terms != active.request.terms
            || request.refund != active.result.refund
            || request.refund.preparation_request_id != active.request.context.request_id
        {
            return Err(NativePrepareError::InvalidTransactionBytes);
        }
        Ok(())
    }

    fn validate_completed_native_xmr_refund_v3(
        &self,
        active: &ActiveXmrRefundPrepareV3,
        request: &CompleteNativeXmrRefundV3Request,
        result: &CompleteNativeXmrRefundV3Result,
    ) -> Result<(), NativePrepareError> {
        self.validate_xmr_refund_v3_completion_request(active, request)?;
        if result.context != request.context || result.terms != request.terms {
            return Err(NativePrepareError::InvalidTransactionBytes);
        }
        let x_only = *active
            .request
            .terms
            .to_input()
            .refund_aggregate_x_only_public_key
            .as_bytes();
        validate_completed_aggregate(
            &active.result.refund,
            &result.refund,
            &self.zone(),
            &x_only,
            request.aggregate_signature.as_bytes(),
        )
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn validate_durable_owned_completed_native_xmr_refund_v3(
        &self,
        active: &ActiveXmrRefundPrepareV3,
        completed: &ActiveXmrRefundCompletionV3,
        prepared: &PreparedTransaction,
    ) -> Result<(), NativePrepareError> {
        let store = self
            .durable_store
            .as_ref()
            .ok_or(NativePrepareError::InvalidTransactionBytes)?;
        let (stored_prepare_request, stored_prepare_result) = store
            .load::<PrepareNativeXmrRefundV3Request, PrepareNativeXmrRefundV3Result>(
                ReservationKind::XmrNativeRefundV3,
            )?
            .ok_or(NativePrepareError::InvalidTransactionBytes)?;
        let (stored_completion_request, stored_completion_result) = store
            .load::<CompleteNativeXmrRefundV3Request, CompleteNativeXmrRefundV3Result>(
                ReservationKind::XmrNativeRefundCompletionV3,
            )?
            .ok_or(NativePrepareError::InvalidTransactionBytes)?;
        if active.request != stored_prepare_request
            || active.result != stored_prepare_result
            || completed.request != stored_completion_request
            || completed.result != stored_completion_result
            || &stored_completion_result.refund != prepared
        {
            return Err(NativePrepareError::InvalidTransactionBytes);
        }
        let stored_active = ActiveXmrRefundPrepareV3 {
            request: stored_prepare_request,
            result: stored_prepare_result,
        };
        self.validate_completed_native_xmr_refund_v3(
            &stored_active,
            &stored_completion_request,
            &stored_completion_result,
        )
    }

    fn validate_xmr_refund_v3_request(
        &self,
        request: &PrepareNativeXmrRefundV3Request,
    ) -> Result<AccountId, NativePrepareError> {
        if self.role != Participant::Taker
            || request.context.sidecar_role != Participant::Taker
            || request.runtime.sidecar_role != Participant::Taker
        {
            return Err(NativePrepareError::WrongRole);
        }
        let terms = request.terms.to_input();
        if terms.depositor != Participant::Taker {
            return Err(NativePrepareError::WrongDepositorRole);
        }
        self.validate_xmr_terms_v3_binding(&request.context, &request.runtime, &request.terms)?;
        aggregate_authority(
            terms.refund_aggregate_x_only_public_key,
            terms.refund_authority_account_id,
        )
    }

    ///
    /// # Errors
    ///
    /// Rejects request identity, role, runtime, authority, ordered accounts,
    /// consecutive nonces, canonical bytes, IDs, signatures, or instruction drift.
    pub fn validate_prepared_witnessed_escrow(
        &self,
        request: &PrepareWitnessedEscrowRequest,
        result: &PrepareWitnessedEscrowResult,
    ) -> Result<(), NativePrepareError> {
        self.validate_witnessed_escrow_request(request)?;
        if result.context != request.context
            || result.initialization == result.funding
            || result.initialization.transaction_id == result.funding.transaction_id
        {
            return Err(NativePrepareError::InvalidTransactionBytes);
        }
        let initialization = decode_prepared_for_signer(
            &result.initialization,
            self.signer_account_id,
            &self.zone(),
        )?;
        let funding =
            decode_prepared_for_signer(&result.funding, self.signer_account_id, &self.zone())?;
        let initialization_nonce = sole_nonce(initialization.message())?;
        let funding_nonce = initialization_nonce
            .checked_add(1)
            .ok_or(NativePrepareError::NonceOverflow)?;
        let observed_funding_nonce = sole_nonce(funding.message())?;
        if observed_funding_nonce != funding_nonce {
            return Err(NativePrepareError::InvalidTransactionBytes);
        }
        let (expected_initialization, expected_funding) =
            self.plan_witnessed_messages(request, initialization_nonce, funding_nonce)?;
        if initialization.message() != &expected_initialization
            || funding.message() != &expected_funding
        {
            return Err(NativePrepareError::InvalidTransactionBytes);
        }
        Ok(())
    }

    /// Validates one complete recovered v2 witnessed-asset plan.
    ///
    /// # Errors
    ///
    /// Rejects terms, ordered steps, exact bytes, IDs, declared actors,
    /// signer, nonce continuity, or escrow message drift.
    pub fn validate_prepared_witnessed_asset_escrow_v2(
        &self,
        request: &PrepareWitnessedAssetEscrowV2Request,
        result: &PrepareWitnessedAssetEscrowV2Result,
    ) -> Result<(), NativePrepareError> {
        self.validate_witnessed_asset_escrow_v2_request(request)?;
        let [initialization_effect, funding_effect] = result.effects.as_slice() else {
            return Err(NativePrepareError::InvalidTransactionBytes);
        };
        if result.context != request.context
            || result.terms != request.terms
            || initialization_effect.step != WitnessedAssetPrepareStepV2::InitializeWitnessed
            || funding_effect.step != WitnessedAssetPrepareStepV2::Fund
            || initialization_effect.transaction == funding_effect.transaction
        {
            return Err(NativePrepareError::InvalidTransactionBytes);
        }
        let initialization = decode_prepared_for_signer(
            &initialization_effect.transaction,
            self.signer_account_id,
            &self.zone(),
        )?;
        let funding = decode_prepared_for_signer(
            &funding_effect.transaction,
            self.signer_account_id,
            &self.zone(),
        )?;
        let initialization_nonce = sole_nonce(initialization.message())?;
        let funding_nonce = initialization_nonce
            .checked_add(1)
            .ok_or(NativePrepareError::NonceOverflow)?;
        if sole_nonce(funding.message())? != funding_nonce {
            return Err(NativePrepareError::InvalidTransactionBytes);
        }
        let (expected_initialization, expected_funding) = self.witnessed_messages(
            request.terms.asset().native(),
            initialization_nonce,
            funding_nonce,
        );
        if initialization.message() != &expected_initialization
            || funding.message() != &expected_funding
        {
            return Err(NativePrepareError::InvalidTransactionBytes);
        }
        Ok(())
    }

    /// Revalidates one durable unsigned v2 witnessed-asset claim reservation against its request.
    ///
    /// # Errors
    ///
    /// Rejects role/runtime/terms, preparation identity, signed digest,
    /// signer, nonce, declared actors, escrow message, or canonical-byte
    /// drift.
    pub fn validate_prepared_witnessed_asset_claim_v2(
        &self,
        request: &PrepareWitnessedAssetClaimV2Request,
        result: &PrepareWitnessedAssetClaimV2Result,
    ) -> Result<(), NativePrepareError> {
        let (expected, x_only) = self.witnessed_asset_claim_v2_message(request)?;
        if result.context != request.context
            || result.terms != request.terms
            || result.claim.preparation_request_id != request.context.request_id
        {
            return Err(NativePrepareError::InvalidTransactionBytes);
        }
        if decode_witnessed_message(&result.claim, &self.zone(), &x_only)? != expected {
            return Err(NativePrepareError::InvalidTransactionBytes);
        }
        Ok(())
    }

    fn validate_witnessed_asset_completion_v2_request(
        &self,
        active: &ActiveWitnessedAssetClaimV2,
        request: &CompleteWitnessedAssetClaimV2Request,
    ) -> Result<(), NativePrepareError> {
        self.validate_prepared_witnessed_asset_claim_v2(&active.request, &active.result)?;
        if request.context.run_id != active.request.context.run_id
            || request.context.sidecar_role != self.role
            || request.context.request_id == active.request.context.request_id
            || request.runtime != active.request.runtime
            || request.runtime != self.expected_runtime
            || request.terms != active.request.terms
            || request.claim != active.result.claim
            || request.claim.preparation_request_id != active.request.context.request_id
        {
            return Err(NativePrepareError::InvalidTransactionBytes);
        }
        Ok(())
    }

    fn validate_completed_witnessed_asset_claim_v2(
        &self,
        active: &ActiveWitnessedAssetClaimV2,
        request: &CompleteWitnessedAssetClaimV2Request,
        result: &CompleteWitnessedAssetClaimV2Result,
    ) -> Result<(), NativePrepareError> {
        self.validate_witnessed_asset_completion_v2_request(active, request)?;
        if result.context != request.context || result.terms != request.terms {
            return Err(NativePrepareError::InvalidTransactionBytes);
        }
        let x_only = *active
            .request
            .terms
            .asset()
            .native()
            .aggregate_x_only_public_key()
            .as_bytes();
        validate_completed_aggregate(
            &active.result.claim,
            &result.claim,
            &self.zone(),
            &x_only,
            request.aggregate_signature.as_bytes(),
        )
    }

    /// Validates one recovered exact refund.
    ///
    /// # Errors
    ///
    /// Rejects request identity, role, runtime, authority, signer, nonce,
    /// declared actors, escrow message, signature, exact-byte, or
    /// transaction-ID drift.
    pub fn validate_prepared_witnessed_asset_refund_v2(
        &self,
        request: &PrepareWitnessedAssetRefundV2Request,
        result: &PrepareWitnessedAssetRefundV2Result,
    ) -> Result<(), NativePrepareError> {
        self.validate_witnessed_asset_refund_v2_request(request)?;
        if result.context != request.context || result.terms != request.terms {
            return Err(NativePrepareError::InvalidTransactionBytes);
        }
        let refund =
            decode_prepared_for_signer(&result.refund, self.signer_account_id, &self.zone())?;
        if refund.message()
            != &self.witnessed_asset_refund_v2_message(request, sole_nonce(refund.message())?)?
        {
            return Err(NativePrepareError::InvalidTransactionBytes);
        }
        Ok(())
    }

    /// Validates one recovered exact refund.
    ///
    /// # Errors
    ///
    /// Rejects request identity, role, runtime, authority, signer, nonce,
    /// declared actors, escrow message, signature, exact-byte, or
    /// transaction-ID drift.
    pub fn validate_prepared_refund(
        &self,
        request: &PrepareNativeRefundRequest,
        result: &PrepareNativeRefundResult,
    ) -> Result<(), NativePrepareError> {
        self.validate_refund_request(request)?;
        if result.context != request.context {
            return Err(NativePrepareError::InvalidTransactionBytes);
        }
        let refund =
            decode_prepared_for_signer(&result.refund, self.signer_account_id, &self.zone())?;
        if refund.message() != &self.refund_message(request, sole_nonce(refund.message())?)? {
            return Err(NativePrepareError::InvalidTransactionBytes);
        }
        Ok(())
    }

    /// Validates one recovered exact revealing claim against its full request.
    ///
    /// # Errors
    ///
    /// Rejects any request, signer, nonce, instruction, account-order, exact
    /// bytes, transaction-ID, signature, or context substitution.
    pub fn validate_prepared_claim(
        &self,
        request: &PrepareRevealingClaimRequest,
        result: &PrepareRevealingClaimResult,
    ) -> Result<(), NativePrepareError> {
        self.validate_claim_request(request)?;
        if result.context != request.context {
            return Err(NativePrepareError::InvalidTransactionBytes);
        }
        let claim =
            decode_prepared_for_signer(&result.claim, self.signer_account_id, &self.zone())?;
        let nonce = sole_nonce(claim.message())?;
        if claim.message() != &self.claim_message(request, nonce)? {
            return Err(NativePrepareError::InvalidTransactionBytes);
        }
        Ok(())
    }

    /// Recomputes and validates one stored unsigned witnessed message.
    ///
    /// # Errors
    ///
    /// Rejects request identity, role, runtime, authority, signed digest,
    /// canonical encoding, escrow message, or declared-actor drift.
    pub fn validate_prepared_witnessed_claim(
        &self,
        request: &PrepareWitnessedClaimRequest,
        result: &PrepareWitnessedClaimResult,
    ) -> Result<(), NativePrepareError> {
        let (expected, x_only) = self.witnessed_claim_message(request)?;
        if result.context != request.context
            || result.claim.preparation_request_id != request.context.request_id
        {
            return Err(NativePrepareError::InvalidTransactionBytes);
        }
        if decode_witnessed_message(&result.claim, &self.zone(), &x_only)? != expected {
            return Err(NativePrepareError::InvalidTransactionBytes);
        }
        Ok(())
    }

    fn validate_witnessed_completion_request(
        &self,
        active: &ActiveWitnessedClaimPrepare,
        request: &CompleteWitnessedClaimRequest,
    ) -> Result<(), NativePrepareError> {
        self.validate_prepared_witnessed_claim(&active.request, &active.result)?;
        if request.context.run_id != active.request.context.run_id
            || request.context.sidecar_role != self.role
            || request.context.request_id == active.request.context.request_id
            || request.runtime != active.request.runtime
            || request.runtime != self.expected_runtime
            || request.claim != active.result.claim
            || request.claim.preparation_request_id != active.request.context.request_id
        {
            return Err(NativePrepareError::InvalidTransactionBytes);
        }
        Ok(())
    }

    fn validate_completed_witnessed_claim(
        &self,
        active: &ActiveWitnessedClaimPrepare,
        request: &CompleteWitnessedClaimRequest,
        result: &CompleteWitnessedClaimResult,
    ) -> Result<(), NativePrepareError> {
        self.validate_witnessed_completion_request(active, request)?;
        if result.context != request.context {
            return Err(NativePrepareError::InvalidTransactionBytes);
        }
        let x_only = *active
            .request
            .terms
            .aggregate_x_only_public_key()
            .as_bytes();
        validate_completed_aggregate(
            &active.result.claim,
            &result.claim,
            &self.zone(),
            &x_only,
            request.aggregate_signature.as_bytes(),
        )
    }

    fn validate_xmr_escrow_v3_request(
        &self,
        request: &PrepareNativeXmrEscrowV3Request,
    ) -> Result<(), NativePrepareError> {
        if self.role != Participant::Taker
            || request.context.sidecar_role != Participant::Taker
            || request.runtime.sidecar_role != Participant::Taker
        {
            return Err(NativePrepareError::WrongRole);
        }
        if request.terms.to_input().depositor != Participant::Taker {
            return Err(NativePrepareError::WrongDepositorRole);
        }
        self.validate_xmr_terms_v3_binding(&request.context, &request.runtime, &request.terms)
    }

    fn validate_xmr_claim_v3_request(
        &self,
        request: &PrepareNativeXmrClaimV3Request,
    ) -> Result<AccountId, NativePrepareError> {
        if self.role != Participant::Maker
            || request.context.sidecar_role != Participant::Maker
            || request.runtime.sidecar_role != Participant::Maker
        {
            return Err(NativePrepareError::WrongRole);
        }
        let terms = request.terms.to_input();
        if terms.claimant != Participant::Maker {
            return Err(NativePrepareError::WrongClaimant);
        }
        self.validate_xmr_terms_v3_binding(&request.context, &request.runtime, &request.terms)?;
        aggregate_authority(
            terms.claim_aggregate_x_only_public_key,
            terms.claim_authority_account_id,
        )
    }

    /// The tag-15 claim: signed by the claim aggregate account alone, at
    /// nonce 0, paying the claimant. Returned with the aggregate key.
    fn xmr_claim_v3_message(
        &self,
        request: &PrepareNativeXmrClaimV3Request,
    ) -> Result<(Message, [u8; 32]), NativePrepareError> {
        self.validate_xmr_claim_v3_request(request)?;
        let terms = request.terms.to_input();
        let x_only = *terms.claim_aggregate_x_only_public_key.as_bytes();
        let message = self.address(terms.swap_id).aggregate_ending(
            &EscrowMessage::ClaimNativeXmr {
                swap_id: *terms.swap_id.as_bytes(),
            },
            &x_only,
            account(terms.claimant_account_id),
        );
        // The claim's bytes are fixed by the terms alone, so the value the
        // agreement committed for it is the value this message is signed by.
        if terms.claim_message_hash
            != Hex32::from_bytes(aggregate_signed_digest(&message, &self.zone(), &x_only))
        {
            return Err(NativePrepareError::CommittedMessageMismatch);
        }
        Ok((message, x_only))
    }

    /// The tag-16 refund: signed by the refund aggregate account alone, at
    /// nonce 0, paying the depositor. Returned with the aggregate key.
    fn xmr_refund_v3_message(
        &self,
        request: &PrepareNativeXmrRefundV3Request,
    ) -> Result<(Message, [u8; 32]), NativePrepareError> {
        self.validate_xmr_refund_v3_request(request)?;
        let terms = request.terms.to_input();
        let x_only = *terms.refund_aggregate_x_only_public_key.as_bytes();
        let message = self.address(terms.swap_id).aggregate_ending(
            &EscrowMessage::RefundNativeXmr {
                swap_id: *terms.swap_id.as_bytes(),
            },
            &x_only,
            account(terms.depositor_account_id),
        );
        // As for the claim: the committed value is the signed one.
        if terms.refund_message_hash
            != Hex32::from_bytes(aggregate_signed_digest(&message, &self.zone(), &x_only))
        {
            return Err(NativePrepareError::CommittedMessageMismatch);
        }
        Ok((message, x_only))
    }

    fn validate_xmr_punish_v3_request(
        &self,
        request: &PrepareNativeXmrPunishV3Request,
    ) -> Result<(), NativePrepareError> {
        if self.role != Participant::Maker
            || request.context.sidecar_role != Participant::Maker
            || request.runtime.sidecar_role != Participant::Maker
        {
            return Err(NativePrepareError::WrongRole);
        }
        let terms = request.terms.to_input();
        if terms.claimant != Participant::Maker {
            return Err(NativePrepareError::WrongClaimant);
        }
        self.validate_xmr_terms_v3_binding(&request.context, &request.runtime, &request.terms)
    }

    fn xmr_punish_v3_message(
        &self,
        request: &PrepareNativeXmrPunishV3Request,
        nonce: u128,
    ) -> Result<Message, NativePrepareError> {
        self.validate_xmr_punish_v3_request(request)?;
        let terms = request.terms.to_input();
        Ok(self
            .address(terms.swap_id)
            .punish_xmr(account(terms.claimant_account_id), nonce))
    }

    fn validate_xmr_claim_authorization_v3_request(
        &self,
        request: &PrepareNativeXmrClaimAuthorizationV3Request,
    ) -> Result<(), NativePrepareError> {
        if self.role != Participant::Taker
            || request.context.sidecar_role != Participant::Taker
            || request.runtime.sidecar_role != Participant::Taker
        {
            return Err(NativePrepareError::WrongRole);
        }
        let terms = request.terms.to_input();
        if terms.depositor != Participant::Taker {
            return Err(NativePrepareError::WrongDepositorRole);
        }
        self.validate_xmr_terms_v3_binding(&request.context, &request.runtime, &request.terms)?;
        if !xmr_claim_partial_matches_terms(&request.terms, request.claim_partial.expose_secret()) {
            return Err(NativePrepareError::WrongXmrClaimPartial);
        }
        Ok(())
    }

    /// The lowest nonce tag 14 may carry: one past the swap's exact durable
    /// tag-13 funding. Returned with the signing key the funding rotates the
    /// account to, which is the account's key at that nonce.
    fn xmr_claim_authorization_lowest_nonce(
        &self,
        request: &PrepareNativeXmrClaimAuthorizationV3Request,
    ) -> Result<(u128, SigningKeyState), NativePrepareError> {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            let store = self
                .durable_store
                .as_ref()
                .ok_or(NativePrepareError::InvalidTransactionBytes)?;
            let (stored_request, stored_result) = store
                .load::<PrepareNativeXmrEscrowV3Request, PrepareNativeXmrEscrowV3Result>(
                    ReservationKind::XmrNativeEscrowV3,
                )?
                .ok_or(NativePrepareError::InvalidTransactionBytes)?;
            self.validate_prepared_native_xmr_escrow_v3(&stored_request, &stored_result)?;
            if stored_request.context.run_id != request.context.run_id
                || stored_request.context.sidecar_role != request.context.sidecar_role
                || stored_request.runtime != request.runtime
                || stored_request.terms != request.terms
            {
                return Err(NativePrepareError::InvalidTransactionBytes);
            }
            let funding = decode_prepared_for_signer(
                &stored_result.funding,
                self.signer_account_id,
                &self.zone(),
            )?;
            let [entry] = funding.witness_set().entries() else {
                return Err(NativePrepareError::InvalidSignature);
            };
            let lowest = sole_nonce(funding.message())?
                .checked_add(1)
                .ok_or(NativePrepareError::NonceOverflow)?;
            Ok((lowest, entry.next))
        }

        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let _ = request;
            Err(NativePrepareError::InvalidTransactionBytes)
        }
    }

    pub(crate) fn validate_xmr_terms_v3_binding(
        &self,
        context: &MessageContext,
        runtime: &RuntimeDescriptor,
        terms: &XmrNativeEscrowTermsV3,
    ) -> Result<(), NativePrepareError> {
        if context.sidecar_role != self.role || runtime.sidecar_role != self.role {
            return Err(NativePrepareError::WrongRole);
        }
        if runtime != &self.expected_runtime
            || runtime.compatibility != RuntimeCompatibility::LeeV0_4_1
            || (*terms).validate_runtime_binding(context, runtime).is_err()
        {
            return Err(NativePrepareError::WrongRuntime);
        }
        let terms = terms.to_input();
        let signer = hex32(self.signer_account_id);
        let expected_terms_signer = match self.role {
            Participant::Maker => terms.claimant_account_id,
            Participant::Taker => terms.depositor_account_id,
        };
        if runtime.signer_account_id != signer || expected_terms_signer != signer {
            return Err(NativePrepareError::WrongSigner);
        }
        let escrow_program = self.escrow_program_hex();
        if runtime.escrow_program_id != escrow_program || terms.escrow_program_id != escrow_program
        {
            return Err(NativePrepareError::WrongEscrowProgram);
        }
        if terms.authenticated_transfer_program_id != native_asset_program() {
            return Err(NativePrepareError::WrongAuthenticatedTransferProgram);
        }
        // One account per swap: it carries the escrow state and the custody.
        let escrow_account = hex32(self.address(terms.swap_id).account());
        if terms.metadata_account_id != escrow_account || terms.custody_account_id != escrow_account
        {
            return Err(NativePrepareError::InvalidTransactionBytes);
        }
        aggregate_authority(
            terms.claim_aggregate_x_only_public_key,
            terms.claim_authority_account_id,
        )?;
        aggregate_authority(
            terms.refund_aggregate_x_only_public_key,
            terms.refund_authority_account_id,
        )?;
        Ok(())
    }

    /// Proves that an exact XMR effect target is retained by this actor's
    /// owner-only durable v3 reservation.
    ///
    /// The classification request has its own request identifier, so ownership
    /// is bound by run, role, runtime, terms, effect, and exact prepared bytes
    /// rather than by that route-local identifier. In-memory active state is
    /// deliberately insufficient: the reservation must have been persisted
    /// before any chain evidence is consulted.
    ///
    /// # Errors
    ///
    /// Rejects an unsupported effect, wrong-role planner, missing or invalid
    /// durable state, run, runtime, terms, transaction-ID, or exact-byte drift.
    pub(crate) fn validate_owned_xmr_effect_v3(
        &self,
        context: &MessageContext,
        runtime: &RuntimeDescriptor,
        terms: &XmrNativeEscrowTermsV3,
        effect: XmrNativeEffectV3,
        target: &PreparedTransaction,
    ) -> Result<(), NativePrepareError> {
        self.validate_xmr_terms_v3_binding(context, runtime, terms)?;
        let expected_role = xmr_effect_owner(effect);
        if self.role != expected_role
            || context.sidecar_role != expected_role
            || runtime.sidecar_role != expected_role
        {
            return Err(NativePrepareError::WrongRole);
        }

        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        {
            let _ = target;
            return Err(NativePrepareError::InvalidTransactionBytes);
        }

        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            let store = self
                .durable_store
                .as_ref()
                .ok_or(NativePrepareError::InvalidTransactionBytes)?;
            match effect {
                XmrNativeEffectV3::Initialize | XmrNativeEffectV3::Fund => {
                    let (stored_request, stored_result) = store
                        .load::<PrepareNativeXmrEscrowV3Request, PrepareNativeXmrEscrowV3Result>(
                            ReservationKind::XmrNativeEscrowV3,
                        )?
                        .ok_or(NativePrepareError::InvalidTransactionBytes)?;
                    self.validate_prepared_native_xmr_escrow_v3(&stored_request, &stored_result)?;
                    let stored_target = match effect {
                        XmrNativeEffectV3::Initialize => &stored_result.initialization,
                        XmrNativeEffectV3::Fund => &stored_result.funding,
                        _ => unreachable!("effect is narrowed above"),
                    };
                    if stored_request.context.run_id != context.run_id
                        || stored_request.context.sidecar_role != context.sidecar_role
                        || &stored_request.runtime != runtime
                        || &stored_request.terms != terms
                        || stored_target != target
                    {
                        return Err(NativePrepareError::InvalidTransactionBytes);
                    }
                }
                XmrNativeEffectV3::AuthorizeClaim => {
                    let (stored_request, stored_result) = store
                        .load::<
                            PrepareNativeXmrClaimAuthorizationV3Request,
                            PrepareNativeXmrClaimAuthorizationV3Result,
                        >(ReservationKind::XmrNativeClaimAuthorizationV3)?
                        .ok_or(NativePrepareError::InvalidTransactionBytes)?;
                    self.validate_prepared_native_xmr_claim_authorization_v3(
                        &stored_request,
                        &stored_result,
                    )?;
                    if stored_request.context.run_id != context.run_id
                        || stored_request.context.sidecar_role != context.sidecar_role
                        || &stored_request.runtime != runtime
                        || &stored_request.terms != terms
                        || &stored_result.authorization != target
                    {
                        return Err(NativePrepareError::InvalidTransactionBytes);
                    }
                }
                XmrNativeEffectV3::Claim => {
                    self.validate_owned_xmr_claim_v3(store, context, runtime, terms, target)?;
                }
                XmrNativeEffectV3::Refund => {
                    self.validate_owned_xmr_refund_v3(store, context, runtime, terms, target)?;
                }
                XmrNativeEffectV3::Punish => {
                    // Any punishment of the lineage (original or re-plan).
                    let (stored_request, lineage) = self
                        .load_durable_xmr_punish_lineage(store)?
                        .ok_or(NativePrepareError::InvalidTransactionBytes)?;
                    if stored_request.context.run_id != context.run_id
                        || stored_request.context.sidecar_role != context.sidecar_role
                        || &stored_request.runtime != runtime
                        || &stored_request.terms != terms
                        || !lineage.iter().any(|result| &result.punish == target)
                    {
                        return Err(NativePrepareError::InvalidTransactionBytes);
                    }
                }
            }
            Ok(())
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn validate_owned_xmr_claim_v3(
        &self,
        store: &DurableReservationStore,
        context: &MessageContext,
        runtime: &RuntimeDescriptor,
        terms: &XmrNativeEscrowTermsV3,
        target: &PreparedTransaction,
    ) -> Result<(), NativePrepareError> {
        let (prepare_request, prepare_result) = store
            .load::<PrepareNativeXmrClaimV3Request, PrepareNativeXmrClaimV3Result>(
                ReservationKind::XmrNativeClaimV3,
            )?
            .ok_or(NativePrepareError::InvalidTransactionBytes)?;
        let (completion_request, completion_result) = store
            .load::<CompleteNativeXmrClaimV3Request, CompleteNativeXmrClaimV3Result>(
                ReservationKind::XmrNativeClaimCompletionV3,
            )?
            .ok_or(NativePrepareError::InvalidTransactionBytes)?;
        let active = ActiveXmrClaimPrepareV3 {
            request: prepare_request,
            result: prepare_result,
        };
        self.validate_completed_native_xmr_claim_v3(
            &active,
            &completion_request,
            &completion_result,
        )?;
        if active.request.context.run_id != context.run_id
            || active.request.context.sidecar_role != context.sidecar_role
            || &active.request.runtime != runtime
            || &active.request.terms != terms
            || &completion_result.claim != target
        {
            return Err(NativePrepareError::InvalidTransactionBytes);
        }
        Ok(())
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn validate_owned_xmr_refund_v3(
        &self,
        store: &DurableReservationStore,
        context: &MessageContext,
        runtime: &RuntimeDescriptor,
        terms: &XmrNativeEscrowTermsV3,
        target: &PreparedTransaction,
    ) -> Result<(), NativePrepareError> {
        let (prepare_request, prepare_result) = store
            .load::<PrepareNativeXmrRefundV3Request, PrepareNativeXmrRefundV3Result>(
                ReservationKind::XmrNativeRefundV3,
            )?
            .ok_or(NativePrepareError::InvalidTransactionBytes)?;
        let (completion_request, completion_result) = store
            .load::<CompleteNativeXmrRefundV3Request, CompleteNativeXmrRefundV3Result>(
                ReservationKind::XmrNativeRefundCompletionV3,
            )?
            .ok_or(NativePrepareError::InvalidTransactionBytes)?;
        let active = ActiveXmrRefundPrepareV3 {
            request: prepare_request,
            result: prepare_result,
        };
        self.validate_completed_native_xmr_refund_v3(
            &active,
            &completion_request,
            &completion_result,
        )?;
        if active.request.context.run_id != context.run_id
            || active.request.context.sidecar_role != context.sidecar_role
            || &active.request.runtime != runtime
            || &active.request.terms != terms
            || &completion_result.refund != target
        {
            return Err(NativePrepareError::InvalidTransactionBytes);
        }
        Ok(())
    }

    /// Proves that this actor may discover the counterparty-owned effect by
    /// exact terms without claiming ownership of the transaction bytes.
    ///
    /// # Errors
    ///
    /// Rejects invalid bindings and all role/effect pairs except Maker reading
    /// tag 14, tag 16 or its own tag 15 or tag 17 and Taker reading tag 15 or
    /// tag 17. The Maker discovers its tag 17 by terms because the transaction
    /// is signed at the claimant's live nonce, so its bytes are not part of any
    /// agreement; a match must still be signed by the claimant and carry the
    /// exact tag-17 accounts and instruction. It discovers its own tag 15 when
    /// its claim tool stopped before recording the exact bytes: the escrow is
    /// claimed once, by the claim aggregate authority.
    pub(crate) fn validate_xmr_effect_discovery_v3(
        &self,
        context: &MessageContext,
        runtime: &RuntimeDescriptor,
        terms: &XmrNativeEscrowTermsV3,
        effect: XmrNativeEffectV3,
    ) -> Result<(), NativePrepareError> {
        self.validate_xmr_terms_v3_binding(context, runtime, terms)?;
        if !matches!(
            (self.role, effect),
            (
                Participant::Maker,
                XmrNativeEffectV3::Fund
                    | XmrNativeEffectV3::AuthorizeClaim
                    | XmrNativeEffectV3::Claim
                    | XmrNativeEffectV3::Refund
                    | XmrNativeEffectV3::Punish
            ) | (
                Participant::Taker,
                XmrNativeEffectV3::Claim | XmrNativeEffectV3::Punish
            )
        ) {
            return Err(NativePrepareError::WrongRole);
        }
        Ok(())
    }

    fn validate_role_and_runtime(
        &self,
        context: &MessageContext,
        runtime: &RuntimeDescriptor,
    ) -> Result<(), NativePrepareError> {
        if context.sidecar_role != self.role || runtime.sidecar_role != self.role {
            return Err(NativePrepareError::WrongRole);
        }
        if runtime != &self.expected_runtime
            || runtime.compatibility != RuntimeCompatibility::LeeV0_4_1
        {
            return Err(NativePrepareError::WrongRuntime);
        }
        Ok(())
    }

    /// The runtime names this planner's escrow program, and the terms the
    /// native token program (32 zero bytes) as the asset program.
    fn validate_programs(
        &self,
        runtime: &RuntimeDescriptor,
        asset_program: Hex32,
    ) -> Result<(), NativePrepareError> {
        if runtime.escrow_program_id != self.escrow_program_hex() {
            return Err(NativePrepareError::WrongEscrowProgram);
        }
        if asset_program != native_asset_program() {
            return Err(NativePrepareError::WrongAuthenticatedTransferProgram);
        }
        Ok(())
    }

    /// The aggregate account of witnessed terms, which is never the role's
    /// own account.
    fn witnessed_authority(
        &self,
        terms: &WitnessedNativeEscrowTerms,
    ) -> Result<AccountId, NativePrepareError> {
        let authority = aggregate_authority(
            terms.aggregate_x_only_public_key(),
            terms.aggregate_authority_account_id(),
        )?;
        if authority == self.signer_account_id {
            return Err(NativePrepareError::WrongAggregateAuthority);
        }
        Ok(authority)
    }

    fn validate_witnessed_depositor(
        &self,
        context: &MessageContext,
        runtime: &RuntimeDescriptor,
        terms: &WitnessedNativeEscrowTerms,
    ) -> Result<AccountId, NativePrepareError> {
        self.validate_role_and_runtime(context, runtime)?;
        let signer = hex32(self.signer_account_id);
        if terms.depositor() != self.role
            || runtime.signer_account_id != signer
            || terms.depositor_account_id() != signer
        {
            return Err(NativePrepareError::WrongSigner);
        }
        self.validate_programs(runtime, terms.authenticated_transfer_program_id())?;
        self.witnessed_authority(terms)
    }

    fn validate_witnessed_claimant(
        &self,
        context: &MessageContext,
        runtime: &RuntimeDescriptor,
        terms: &WitnessedNativeEscrowTerms,
        funding_transaction_id: TransactionId,
    ) -> Result<AccountId, NativePrepareError> {
        self.validate_role_and_runtime(context, runtime)?;
        let destination = hex32(self.signer_account_id);
        if terms.claimant() != self.role
            || runtime.signer_account_id != destination
            || terms.claimant_account_id() != destination
        {
            return Err(NativePrepareError::WrongClaimant);
        }
        self.validate_programs(runtime, terms.authenticated_transfer_program_id())?;
        if funding_transaction_id.as_bytes() == &[0; 32] {
            return Err(NativePrepareError::InvalidTransactionBytes);
        }
        self.witnessed_authority(terms)
    }

    fn validate_request(
        &self,
        request: &PrepareNativeEscrowRequest,
    ) -> Result<(), NativePrepareError> {
        self.validate_role_and_runtime(&request.context, &request.runtime)?;
        if request.terms.depositor() != self.role {
            return Err(NativePrepareError::WrongDepositorRole);
        }
        let signer = hex32(self.signer_account_id);
        if request.runtime.signer_account_id != signer
            || request.terms.depositor_account_id() != signer
        {
            return Err(NativePrepareError::WrongSigner);
        }
        self.validate_programs(
            &request.runtime,
            request.terms.authenticated_transfer_program_id(),
        )
    }

    fn validate_refund_request(
        &self,
        request: &PrepareNativeRefundRequest,
    ) -> Result<(), NativePrepareError> {
        self.validate_role_and_runtime(&request.context, &request.runtime)?;
        if request.terms.depositor() != self.role {
            return Err(NativePrepareError::WrongDepositorRole);
        }
        let signer = hex32(self.signer_account_id);
        if request.runtime.signer_account_id != signer
            || request.terms.depositor_account_id() != signer
        {
            return Err(NativePrepareError::WrongSigner);
        }
        self.validate_programs(
            &request.runtime,
            request.terms.authenticated_transfer_program_id(),
        )?;
        if let Some(terms) = request.terms.witnessed() {
            self.witnessed_authority(terms)?;
        }
        Ok(())
    }

    fn validate_claim_request(
        &self,
        request: &PrepareRevealingClaimRequest,
    ) -> Result<(), NativePrepareError> {
        self.validate_role_and_runtime(&request.context, &request.runtime)?;
        let signer = hex32(self.signer_account_id);
        if request.terms.claimant() != self.role
            || request.runtime.signer_account_id != signer
            || request.terms.claimant_account_id() != signer
        {
            return Err(NativePrepareError::WrongClaimant);
        }
        self.validate_programs(
            &request.runtime,
            request.terms.authenticated_transfer_program_id(),
        )?;
        let observed_digest: [u8; 32] = Sha256::digest(request.preimage().expose_secret()).into();
        if observed_digest != *request.terms.secret_digest().as_bytes() {
            return Err(NativePrepareError::WrongPreimage);
        }
        Ok(())
    }

    fn validate_witnessed_claim_request(
        &self,
        request: &PrepareWitnessedClaimRequest,
    ) -> Result<AccountId, NativePrepareError> {
        self.validate_witnessed_claimant(
            &request.context,
            &request.runtime,
            &request.terms,
            request.funding_transaction_id,
        )
    }

    fn validate_witnessed_escrow_request(
        &self,
        request: &PrepareWitnessedEscrowRequest,
    ) -> Result<AccountId, NativePrepareError> {
        self.validate_witnessed_depositor(&request.context, &request.runtime, &request.terms)
    }

    fn validate_witnessed_asset_escrow_v2_request(
        &self,
        request: &PrepareWitnessedAssetEscrowV2Request,
    ) -> Result<(), NativePrepareError> {
        self.validate_witnessed_depositor(
            &request.context,
            &request.runtime,
            request.terms.asset().native(),
        )
        .map(|_| ())
    }

    fn validate_witnessed_asset_claim_v2_request(
        &self,
        request: &PrepareWitnessedAssetClaimV2Request,
    ) -> Result<AccountId, NativePrepareError> {
        self.validate_witnessed_claimant(
            &request.context,
            &request.runtime,
            request.terms.asset().native(),
            request.funding_transaction_id,
        )
    }

    fn validate_witnessed_asset_refund_v2_request(
        &self,
        request: &PrepareWitnessedAssetRefundV2Request,
    ) -> Result<(), NativePrepareError> {
        self.validate_witnessed_depositor(
            &request.context,
            &request.runtime,
            request.terms.asset().native(),
        )
        .map(|_| ())
    }

    fn witnessed_asset_claim_v2_message(
        &self,
        request: &PrepareWitnessedAssetClaimV2Request,
    ) -> Result<(Message, [u8; 32]), NativePrepareError> {
        self.validate_witnessed_asset_claim_v2_request(request)?;
        Ok(self.witnessed_claim_ending(request.terms.asset().native()))
    }

    fn witnessed_asset_refund_v2_message(
        &self,
        request: &PrepareWitnessedAssetRefundV2Request,
        nonce: u128,
    ) -> Result<Message, NativePrepareError> {
        self.validate_witnessed_asset_refund_v2_request(request)?;
        let terms = request.terms.asset().native();
        Ok(self.address(terms.swap_id()).refund(
            self.signer_account_id,
            account(terms.depositor_account_id()),
            nonce,
        ))
    }

    /// `RefundNative`, signed and paid by this planner's account (the
    /// depositor) at `nonce`; the program pays the depositor.
    fn refund_message(
        &self,
        request: &PrepareNativeRefundRequest,
        nonce: u128,
    ) -> Result<Message, NativePrepareError> {
        self.validate_refund_request(request)?;
        Ok(self.address(request.terms.swap_id()).refund(
            self.signer_account_id,
            account(request.terms.depositor_account_id()),
            nonce,
        ))
    }

    /// `ClaimNativeWitnessed`: signed by the aggregate account alone, at
    /// nonce 0, paying the claimant. Returned with the aggregate key.
    fn witnessed_claim_ending(&self, terms: &WitnessedNativeEscrowTerms) -> (Message, [u8; 32]) {
        let x_only = *terms.aggregate_x_only_public_key().as_bytes();
        let message = self.address(terms.swap_id()).aggregate_ending(
            &EscrowMessage::ClaimNativeWitnessed {
                swap_id: *terms.swap_id().as_bytes(),
            },
            &x_only,
            account(terms.claimant_account_id()),
        );
        (message, x_only)
    }

    fn witnessed_claim_message(
        &self,
        request: &PrepareWitnessedClaimRequest,
    ) -> Result<(Message, [u8; 32]), NativePrepareError> {
        self.validate_witnessed_claim_request(request)?;
        Ok(self.witnessed_claim_ending(&request.terms))
    }

    fn plan_xmr_claim_authorization_v3(
        &self,
        request: &PrepareNativeXmrClaimAuthorizationV3Request,
        nonce: u128,
        stored_key: Option<SigningKeyState>,
    ) -> Result<PrepareNativeXmrClaimAuthorizationV3Result, NativePrepareError> {
        let message = self.xmr_claim_authorization_message(request, nonce)?;
        let result = PrepareNativeXmrClaimAuthorizationV3Result::new(
            request.context.clone(),
            request.terms,
            self.prepare_message(message, stored_key)?,
        );
        self.validate_prepared_native_xmr_claim_authorization_v3(request, &result)?;
        Ok(result)
    }

    fn xmr_claim_authorization_message(
        &self,
        request: &PrepareNativeXmrClaimAuthorizationV3Request,
        nonce: u128,
    ) -> Result<Message, NativePrepareError> {
        self.validate_xmr_claim_authorization_v3_request(request)?;
        let terms = request.terms.to_input();
        Ok(self.address(terms.swap_id).authorize_xmr_claim(
            *request.claim_partial.expose_secret(),
            account(terms.depositor_account_id),
            nonce,
        ))
    }

    fn plan_xmr_escrow_v3_pair(
        &self,
        request: &PrepareNativeXmrEscrowV3Request,
        initialization_nonce: u128,
        funding_nonce: u128,
        stored_key: Option<SigningKeyState>,
    ) -> Result<PrepareNativeXmrEscrowV3Result, NativePrepareError> {
        let (initialization, funding) =
            self.xmr_escrow_v3_messages(request, initialization_nonce, funding_nonce)?;
        let (initialization, funding) = self.prepare_pair(initialization, funding, stored_key)?;
        let result = PrepareNativeXmrEscrowV3Result::new(
            request.context.clone(),
            request.terms,
            initialization,
            funding,
        );
        self.validate_prepared_native_xmr_escrow_v3(request, &result)?;
        Ok(result)
    }

    fn xmr_escrow_v3_messages(
        &self,
        request: &PrepareNativeXmrEscrowV3Request,
        initialization_nonce: u128,
        funding_nonce: u128,
    ) -> Result<(Message, Message), NativePrepareError> {
        self.validate_xmr_escrow_v3_request(request)?;
        xmr_escrow_v3_messages_for_public_binding(
            self.escrow_program_id,
            request,
            initialization_nonce,
            funding_nonce,
        )
    }

    fn plan_pair(
        &self,
        request: &PrepareNativeEscrowRequest,
        initialization_nonce: u128,
        funding_nonce: u128,
        stored_key: Option<SigningKeyState>,
    ) -> Result<PrepareNativeEscrowResult, NativePrepareError> {
        let (initialization, funding) =
            self.plan_messages(request, initialization_nonce, funding_nonce)?;
        let (initialization, funding) = self.prepare_pair(initialization, funding, stored_key)?;
        Ok(PrepareNativeEscrowResult::new(
            request.context.clone(),
            initialization,
            funding,
        ))
    }

    fn plan_witnessed_asset_escrow_v2(
        &self,
        request: &PrepareWitnessedAssetEscrowV2Request,
        initialization_nonce: u128,
        funding_nonce: u128,
        stored_key: Option<SigningKeyState>,
    ) -> Result<PrepareWitnessedAssetEscrowV2Result, NativePrepareError> {
        self.validate_witnessed_asset_escrow_v2_request(request)?;
        let (initialization, funding) = self.witnessed_messages(
            request.terms.asset().native(),
            initialization_nonce,
            funding_nonce,
        );
        let (initialization, funding) = self.prepare_pair(initialization, funding, stored_key)?;
        PrepareWitnessedAssetEscrowV2Result::new(
            request.context.clone(),
            request.terms.clone(),
            vec![
                WitnessedAssetPreparedEffectV2::new(
                    WitnessedAssetPrepareStepV2::InitializeWitnessed,
                    initialization,
                ),
                WitnessedAssetPreparedEffectV2::new(WitnessedAssetPrepareStepV2::Fund, funding),
            ],
        )
        .map_err(Into::into)
    }

    fn plan_witnessed_pair(
        &self,
        request: &PrepareWitnessedEscrowRequest,
        initialization_nonce: u128,
        funding_nonce: u128,
        stored_key: Option<SigningKeyState>,
    ) -> Result<PrepareWitnessedEscrowResult, NativePrepareError> {
        let (initialization, funding) =
            self.plan_witnessed_messages(request, initialization_nonce, funding_nonce)?;
        let (initialization, funding) = self.prepare_pair(initialization, funding, stored_key)?;
        Ok(PrepareWitnessedEscrowResult::new(
            request.context.clone(),
            initialization,
            funding,
        ))
    }

    /// `InitializeNativeWitnessed` and `FundNative` of witnessed terms, both
    /// signed and paid by the depositor. The claim fee budget is the
    /// constant the program's observers require; funding moves it to the
    /// aggregate account together with the amount.
    fn witnessed_messages(
        &self,
        terms: &WitnessedNativeEscrowTerms,
        initialization_nonce: u128,
        funding_nonce: u128,
    ) -> (Message, Message) {
        let address = self.address(terms.swap_id());
        let depositor = account(terms.depositor_account_id());
        let x_only = *terms.aggregate_x_only_public_key().as_bytes();
        let initialization = address.initialize(
            &EscrowMessage::InitializeNativeWitnessed {
                swap_id: *terms.swap_id().as_bytes(),
                terms_hash: *terms.terms_hash().as_bytes(),
                aggregate_x_only_public_key: x_only,
                depositor,
                claimant: account(terms.claimant_account_id()),
                amount: terms.amount().as_u128(),
                refund_at: terms.refund_at_ms(),
                claim_fee_budget: WITNESSED_FEE_BUDGET,
            },
            depositor,
            initialization_nonce,
        );
        (
            initialization,
            address.fund(depositor, funding_nonce, &[x_only]),
        )
    }

    fn plan_witnessed_messages(
        &self,
        request: &PrepareWitnessedEscrowRequest,
        initialization_nonce: u128,
        funding_nonce: u128,
    ) -> Result<(Message, Message), NativePrepareError> {
        self.validate_witnessed_escrow_request(request)?;
        Ok(self.witnessed_messages(&request.terms, initialization_nonce, funding_nonce))
    }

    /// `InitializeNative` and `FundNative` of hashlock terms, both signed and
    /// paid by the depositor.
    fn plan_messages(
        &self,
        request: &PrepareNativeEscrowRequest,
        initialization_nonce: u128,
        funding_nonce: u128,
    ) -> Result<(Message, Message), NativePrepareError> {
        self.validate_request(request)?;
        let terms = &request.terms;
        let address = self.address(terms.swap_id());
        let depositor = account(terms.depositor_account_id());
        let initialization = address.initialize(
            &EscrowMessage::InitializeNative {
                swap_id: *terms.swap_id().as_bytes(),
                terms_hash: *terms.terms_hash().as_bytes(),
                secret_digest: *terms.secret_digest().as_bytes(),
                depositor,
                claimant: account(terms.claimant_account_id()),
                amount: terms.amount().as_u128(),
                refund_at: terms.refund_at_ms(),
            },
            depositor,
            initialization_nonce,
        );
        Ok((initialization, address.fund(depositor, funding_nonce, &[])))
    }

    fn claim_message(
        &self,
        request: &PrepareRevealingClaimRequest,
        nonce: u128,
    ) -> Result<Message, NativePrepareError> {
        self.validate_claim_request(request)?;
        Ok(self.address(request.terms.swap_id()).claim_with_preimage(
            *request.preimage().expose_secret(),
            self.signer_account_id,
            nonce,
        ))
    }

    /// Signs `message` with the role's signer.
    ///
    /// Whoever signs, the witness must be exactly one entry that
    /// authenticates the planner's account as the message's only signer.
    /// `stored_key` is the signing key the account holds at the message's
    /// nonce: read from the chain together with the nonce, or the key the
    /// preceding planned transaction rotates to. At a nonce above 0 it is
    /// required; at nonce 0 the witness carries the initial key itself.
    fn prepare_message(
        &self,
        message: Message,
        stored_key: Option<SigningKeyState>,
    ) -> Result<PreparedTransaction, NativePrepareError> {
        self.sign_message(message, stored_key)
            .map(|(prepared, _)| prepared)
    }

    /// [`Self::prepare_message`], returning also the key the account rotates
    /// to: its signing key at the next nonce.
    fn sign_message(
        &self,
        message: Message,
        stored_key: Option<SigningKeyState>,
    ) -> Result<(PreparedTransaction, SigningKeyState), NativePrepareError> {
        if stored_key.is_none() && sole_nonce(&message)? != 0 {
            return Err(NativePrepareError::SigningKeyUnavailable);
        }
        let witnesses = self
            .signer
            .witness(&message, &self.zone())
            .map_err(|_| NativePrepareError::InvalidSignature)?;
        if !witness_binds(
            &witnesses,
            &message,
            &self.zone(),
            self.signer_account_id,
            stored_key,
        ) {
            return Err(NativePrepareError::InvalidSignature);
        }
        let [entry] = witnesses.entries() else {
            return Err(NativePrepareError::InvalidSignature);
        };
        let next = entry.next;
        Ok((
            prepared_from_transaction(&PublicTransaction::new(message, witnesses))?,
            next,
        ))
    }

    /// Signs two messages at consecutive nonces: the second is checked
    /// against the key the first rotates to.
    fn prepare_pair(
        &self,
        first: Message,
        second: Message,
        stored_key: Option<SigningKeyState>,
    ) -> Result<(PreparedTransaction, PreparedTransaction), NativePrepareError> {
        let (first, next) = self.sign_message(first, stored_key)?;
        Ok((first, self.prepare_message(second, Some(next))?))
    }
}

/// The transcript both parties of an aggregate key sign: the exact unsigned
/// message and the 32-byte value the aggregate key signs for it.
fn prepared_witnessed_from_message(
    preparation_request_id: lez_bridge_protocol::RequestId,
    message: &Message,
    zone: &[u8; 32],
    x_only: &[u8; 32],
) -> Result<PreparedWitnessedClaim, NativePrepareError> {
    Ok(PreparedWitnessedClaim::new(
        preparation_request_id,
        Hex32::from_bytes(aggregate_signed_digest(message, zone, x_only)),
        ExactMessageBytes::new(message.to_bytes())?,
    ))
}

fn decode_witnessed_message(
    prepared: &PreparedWitnessedClaim,
    zone: &[u8; 32],
    x_only: &[u8; 32],
) -> Result<Message, NativePrepareError> {
    let message: Message = borsh::from_slice(prepared.exact_message_bytes.as_slice())
        .map_err(|_| NativePrepareError::InvalidTransactionBytes)?;
    if message.to_bytes() != prepared.exact_message_bytes.as_slice()
        || aggregate_signed_digest(&message, zone, x_only) != *prepared.message_hash.as_bytes()
    {
        return Err(NativePrepareError::InvalidTransactionBytes);
    }
    Ok(message)
}

/// Completes an aggregate-signed transcript with the BIP-340 signature both
/// parties produced over its signed digest, under the aggregate x-only key.
fn complete_aggregate(
    prepared: &PreparedWitnessedClaim,
    zone: &[u8; 32],
    x_only: &[u8; 32],
    signature: &[u8; 64],
) -> Result<PreparedTransaction, NativePrepareError> {
    let message = decode_witnessed_message(prepared, zone, x_only)?;
    let public_key =
        PublicKey::try_new(*x_only).map_err(|_| NativePrepareError::WrongAggregateAuthority)?;
    let digest = aggregate_signed_digest(&message, zone, x_only);
    if !(Signature { value: *signature }).is_valid_for(&digest, &public_key) {
        return Err(NativePrepareError::InvalidSignature);
    }
    let witness = aggregate_witness(x_only, signature);
    // The complete witness as the sequencer checks it at nonce 0: the
    // initial key gives the aggregate account and verifies the signature.
    if !witness_binds(&witness, &message, zone, witnessed_account_id(x_only), None) {
        return Err(NativePrepareError::InvalidSignature);
    }
    prepared_from_transaction(&PublicTransaction::new(message, witness))
}

/// Checks a completed aggregate-signed transaction against its transcript,
/// key and signature.
fn validate_completed_aggregate(
    prepared: &PreparedWitnessedClaim,
    completed: &PreparedTransaction,
    zone: &[u8; 32],
    x_only: &[u8; 32],
    signature: &[u8; 64],
) -> Result<(), NativePrepareError> {
    let transaction = decode_prepared_for_signer(completed, witnessed_account_id(x_only), zone)?;
    if transaction.message() != &decode_witnessed_message(prepared, zone, x_only)? {
        return Err(NativePrepareError::InvalidTransactionBytes);
    }
    if transaction.witness_set() != &aggregate_witness(x_only, signature) {
        return Err(NativePrepareError::InvalidSignature);
    }
    Ok(())
}

fn claim_request_sha256(
    request: &PrepareRevealingClaimRequest,
) -> Result<[u8; 32], NativePrepareError> {
    let mut encoded =
        serde_json::to_vec(request).map_err(|_| NativePrepareError::ProtocolEncoding)?;
    let digest = Sha256::digest(&encoded).into();
    encoded.zeroize();
    Ok(digest)
}

/// Validates a durable native-XMR escrow pair without possessing the Taker key.
///
/// This is the same exact request, declared-actor, escrow-message,
/// canonical-byte, signature, signer, and consecutive-nonce predicate used by
/// the planner. An optional nonce binds recovery to a separately finalized
/// account snapshot.
pub(crate) fn validate_prepared_native_xmr_escrow_v3_public(
    expected_runtime: &RuntimeDescriptor,
    request: &PrepareNativeXmrEscrowV3Request,
    result: &PrepareNativeXmrEscrowV3Result,
    expected_initialization_nonce: Option<u128>,
) -> Result<(), NativePrepareError> {
    validate_xmr_escrow_v3_request_public(expected_runtime, request)?;
    if result.context != request.context
        || result.terms != request.terms
        || result.initialization == result.funding
        || result.initialization.transaction_id == result.funding.transaction_id
    {
        return Err(NativePrepareError::InvalidTransactionBytes);
    }
    let signer = account(expected_runtime.signer_account_id);
    let zone = descriptor_zone(expected_runtime);
    let initialization = decode_prepared_for_signer(&result.initialization, signer, &zone)?;
    let funding = decode_prepared_for_signer(&result.funding, signer, &zone)?;
    let initialization_nonce = sole_nonce(initialization.message())?;
    if expected_initialization_nonce.is_some_and(|expected| expected != initialization_nonce) {
        return Err(NativePrepareError::InvalidTransactionBytes);
    }
    let funding_nonce = initialization_nonce
        .checked_add(1)
        .ok_or(NativePrepareError::NonceOverflow)?;
    if sole_nonce(funding.message())? != funding_nonce {
        return Err(NativePrepareError::InvalidTransactionBytes);
    }
    let (expected_initialization, expected_funding) = xmr_escrow_v3_messages_for_public_binding(
        account(expected_runtime.escrow_program_id),
        request,
        initialization_nonce,
        funding_nonce,
    )?;
    if initialization.message() != &expected_initialization
        || funding.message() != &expected_funding
    {
        return Err(NativePrepareError::InvalidTransactionBytes);
    }
    Ok(())
}

fn validate_xmr_escrow_v3_request_public(
    expected_runtime: &RuntimeDescriptor,
    request: &PrepareNativeXmrEscrowV3Request,
) -> Result<(), NativePrepareError> {
    if expected_runtime.sidecar_role != Participant::Taker
        || request.context.sidecar_role != Participant::Taker
        || request.runtime.sidecar_role != Participant::Taker
        || request.terms.to_input().depositor != Participant::Taker
    {
        return Err(NativePrepareError::WrongRole);
    }
    if &request.runtime != expected_runtime
        || request.runtime.compatibility != RuntimeCompatibility::LeeV0_4_1
        || request
            .terms
            .validate_runtime_binding(&request.context, &request.runtime)
            .is_err()
    {
        return Err(NativePrepareError::WrongRuntime);
    }
    let terms = request.terms.to_input();
    if request.runtime.signer_account_id != terms.depositor_account_id {
        return Err(NativePrepareError::WrongSigner);
    }
    let escrow_program = expected_runtime.escrow_program_id;
    if escrow_program == Hex32::from_bytes([0; 32]) || terms.escrow_program_id != escrow_program {
        return Err(NativePrepareError::WrongEscrowProgram);
    }
    if terms.authenticated_transfer_program_id != native_asset_program() {
        return Err(NativePrepareError::WrongAuthenticatedTransferProgram);
    }
    // One account per swap: it carries the escrow state and the custody.
    let escrow_account =
        hex32(EscrowAddress::new(account(escrow_program), *terms.swap_id.as_bytes()).account());
    if terms.metadata_account_id != escrow_account || terms.custody_account_id != escrow_account {
        return Err(NativePrepareError::InvalidTransactionBytes);
    }
    aggregate_authority(
        terms.claim_aggregate_x_only_public_key,
        terms.claim_authority_account_id,
    )?;
    aggregate_authority(
        terms.refund_aggregate_x_only_public_key,
        terms.refund_authority_account_id,
    )?;
    Ok(())
}

/// `InitializeNativeXmr` and `FundNative` of XMR terms, both signed and paid
/// by the depositor. Both fee budgets are the constant the program's
/// observers require; funding moves them to the claim and refund aggregate
/// accounts together with the amount.
fn xmr_escrow_v3_messages_for_public_binding(
    escrow_program_id: AccountId,
    request: &PrepareNativeXmrEscrowV3Request,
    initialization_nonce: u128,
    funding_nonce: u128,
) -> Result<(Message, Message), NativePrepareError> {
    validate_xmr_escrow_v3_request_public(&request.runtime, request)?;
    if funding_nonce
        != initialization_nonce
            .checked_add(1)
            .ok_or(NativePrepareError::NonceOverflow)?
    {
        return Err(NativePrepareError::InvalidTransactionBytes);
    }
    let terms = request.terms.to_input();
    let address = EscrowAddress::new(escrow_program_id, *terms.swap_id.as_bytes());
    let depositor = account(terms.depositor_account_id);
    let claim_key = *terms.claim_aggregate_x_only_public_key.as_bytes();
    let refund_key = *terms.refund_aggregate_x_only_public_key.as_bytes();
    let initialization = address.initialize(
        &EscrowMessage::InitializeNativeXmr {
            swap_id: *terms.swap_id.as_bytes(),
            terms_hash: *terms.activation_commitment.as_bytes(),
            claim_aggregate_x_only_public_key: claim_key,
            refund_aggregate_x_only_public_key: refund_key,
            maker_dleq_transcript_commitment: *terms.maker_dleq_transcript_commitment.as_bytes(),
            taker_dleq_transcript_commitment: *terms.taker_dleq_transcript_commitment.as_bytes(),
            claim_partial_context_binding: *terms.claim_partial_context_binding.as_bytes(),
            claim_partial_commitment: *terms.claim_partial_commitment.as_bytes(),
            depositor,
            claimant: account(terms.claimant_account_id),
            amount: terms.amount,
            refund_at: terms.refund_at_ms,
            punish_at: terms.punish_at_ms,
            claim_fee_budget: WITNESSED_FEE_BUDGET,
            refund_fee_budget: WITNESSED_FEE_BUDGET,
        },
        depositor,
        initialization_nonce,
    );
    let funding = address.fund(depositor, funding_nonce, &[claim_key, refund_key]);
    Ok((initialization, funding))
}

/// Converts one public transaction into the bounded persisted
/// representation: its borsh bytes and their SHA-256, the transaction's hash.
///
/// # Errors
///
/// Returns an error when the protocol exact-byte bound is exceeded.
pub fn prepared_from_transaction(
    transaction: &PublicTransaction,
) -> Result<PreparedTransaction, NativePrepareError> {
    let exact_bytes = ExactTransactionBytes::new(transaction.to_bytes())?;
    Ok(PreparedTransaction::new(
        TransactionId::from_bytes(transaction.hash()),
        exact_bytes,
    ))
}

/// Decodes one exact persisted transaction for the expected signer.
///
/// This is an integrity check of stored bytes, not the authentication the
/// planner performs before it exposes a transaction: at nonce 0 the witness
/// carries the account's initial key, which must give `expected_signer`, and
/// the check is complete; at a later nonce the signature is verified under
/// the key the witness reveals, which catches damaged bytes but says nothing
/// about the account's key on chain.
///
/// # Errors
///
/// Rejects noncanonical bytes, ID substitution, a transaction the engine's
/// stateless check refuses, signer substitution, and an invalid signature.
pub fn decode_prepared_for_signer(
    prepared: &PreparedTransaction,
    expected_signer: AccountId,
    zone: &[u8; 32],
) -> Result<PublicTransaction, NativePrepareError> {
    let transaction = PublicTransaction::from_bytes(prepared.exact_bytes.as_slice())
        .map_err(|_| NativePrepareError::InvalidTransactionBytes)?;
    if transaction.to_bytes() != prepared.exact_bytes.as_slice() {
        return Err(NativePrepareError::InvalidTransactionBytes);
    }
    if transaction.hash() != *prepared.transaction_id.as_bytes() {
        return Err(NativePrepareError::WrongTransactionId);
    }
    let signers = transaction
        .check_stateless()
        .map_err(|_| NativePrepareError::InvalidSignature)?;
    if signers != [expected_signer] {
        return Err(NativePrepareError::WrongSigner);
    }
    if !signature_is_intact(&transaction, expected_signer, zone) {
        return Err(NativePrepareError::InvalidSignature);
    }
    Ok(transaction)
}

/// Whether the one witness entry of `transaction` carries a signature over
/// its message that verifies: at nonce 0 under the initial key that gives
/// `signer`, later under the key the entry reveals.
fn signature_is_intact(
    transaction: &PublicTransaction,
    signer: AccountId,
    zone: &[u8; 32],
) -> bool {
    let message = transaction.message();
    let Ok(nonce) = sole_nonce(message) else {
        return false;
    };
    if nonce == 0 {
        return witness_binds(transaction.witness_set(), message, zone, signer, None);
    }
    let [entry] = transaction.witness_set().entries() else {
        return false;
    };
    let Some(revealed) = entry.auth_data.last_chunk::<32>() else {
        return false;
    };
    authenticate(
        &witnessed_key_state(revealed),
        &message.message_with_keys(zone, &[entry.next]),
        &entry.auth_data,
        &entry.next,
    )
    .is_ok()
}
