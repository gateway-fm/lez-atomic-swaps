use serde::{Deserialize, Deserializer, Serialize};

use crate::{
    AccountIds, AggregateBip340Signature, ChainClock, ChainPosition, ChainTip, DiscoveryWindow,
    ESCROW_STATE_VERSION, ErrorCode, ErrorMessage, ExactMessageBytes, ExactTransactionBytes, Hex32,
    MessageContext, NativeAmount, NativeEscrowTerms, Participant, ProtocolValueError,
    RevealingPreimage, TransactionId, WitnessedLezAssetTermsV2, WitnessedLezAssetV2,
    WitnessedNativeEscrowTerms, WitnessedTokenEscrowTermsV2,
};

/// Exact LEZ runtime the sidecar is built against.
///
/// There is one value. A sidecar of another LEZ release reports another
/// string, which this protocol refuses to decode: the transaction bytes, the
/// account model and the receipts of two releases are not interchangeable.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[must_use]
pub enum RuntimeCompatibility {
    /// LEZ v0.4.0 (LEE actor model): an account carries one state per
    /// program, an actor is `(account id, program account id)`, and a program
    /// is identified by the 32 bytes of its account id.
    #[serde(rename = "lee_v0_4_0")]
    LeeV0_4_0,
}

/// Primitive identity reported by a dedicated LEZ sidecar.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct RuntimeDescriptor {
    /// Participant whose key is isolated in this sidecar.
    pub sidecar_role: Participant,
    /// LEZ release the sidecar is built against.
    pub compatibility: RuntimeCompatibility,
    /// Configured chain identity.
    pub chain_id: Hex32,
    /// Configured nonzero channel identity.
    pub channel_id: Hex32,
    /// Genesis block hash returned by the node; upstream `BlockId` itself is numeric.
    pub genesis_block_hash: Hex32,
    /// The escrow program's account id: the 32 bytes that identify the
    /// deployment and own the escrow state of every escrow account.
    pub escrow_program_id: Hex32,
    /// Public signer account controlled by this sidecar.
    pub signer_account_id: Hex32,
}

impl RuntimeDescriptor {
    /// Creates primitive runtime identity facts.
    pub const fn new(
        sidecar_role: Participant,
        compatibility: RuntimeCompatibility,
        chain_id: Hex32,
        channel_id: Hex32,
        genesis_block_hash: Hex32,
        escrow_program_id: Hex32,
        signer_account_id: Hex32,
    ) -> Self {
        Self {
            sidecar_role,
            compatibility,
            chain_id,
            channel_id,
            genesis_block_hash,
            escrow_program_id,
            signer_account_id,
        }
    }
}

/// Requests the sidecar's runtime and signer facts.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct DescribeRuntimeRequest {
    /// Version, isolation, correlation, and role fields.
    pub context: MessageContext,
}

impl DescribeRuntimeRequest {
    /// Creates a runtime-description request.
    pub const fn new(context: MessageContext) -> Self {
        Self { context }
    }
}

/// Returns the sidecar's runtime and signer facts.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct DescribeRuntimeResult {
    /// Echoed request context.
    pub context: MessageContext,
    /// Primitive runtime identity.
    pub runtime: RuntimeDescriptor,
}

impl DescribeRuntimeResult {
    /// Creates a runtime-description result.
    pub const fn new(context: MessageContext, runtime: RuntimeDescriptor) -> Self {
        Self { context, runtime }
    }
}

/// Requests one stable current canonical LEZ clock from the official node.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct ObserveCurrentClockRequest {
    /// Version, run, request, and dedicated sidecar-role binding.
    pub context: MessageContext,
    /// Complete expected pinned runtime identity.
    pub runtime: RuntimeDescriptor,
}

impl ObserveCurrentClockRequest {
    /// Creates one authenticated current-clock observation request.
    pub const fn new(context: MessageContext, runtime: RuntimeDescriptor) -> Self {
        Self { context, runtime }
    }
}

/// One stable current canonical LEZ clock from the official node.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct ObserveCurrentClockResult {
    /// Exact echoed request context.
    pub context: MessageContext,
    /// Exact echoed runtime identity used for the official-node read.
    pub runtime: RuntimeDescriptor,
    /// Stable current block identity, height, and consensus timestamp.
    pub clock: ChainClock,
}

impl ObserveCurrentClockResult {
    /// Creates one stable current-clock result.
    pub const fn new(
        context: MessageContext,
        runtime: RuntimeDescriptor,
        clock: ChainClock,
    ) -> Self {
        Self {
            context,
            runtime,
            clock,
        }
    }
}

/// Requests one stable current finalized LEZ clock from the official indexer.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct ObserveFinalizedClockRequest {
    /// Version, run, request, and dedicated sidecar-role binding.
    pub context: MessageContext,
    /// Complete expected pinned runtime identity.
    pub runtime: RuntimeDescriptor,
}

impl ObserveFinalizedClockRequest {
    /// Creates one authenticated finalized-clock observation request.
    pub const fn new(context: MessageContext, runtime: RuntimeDescriptor) -> Self {
        Self { context, runtime }
    }
}

/// One stable genesis-bound finalized LEZ clock from the official indexer.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct ObserveFinalizedClockResult {
    /// Exact echoed request context.
    pub context: MessageContext,
    /// Exact echoed runtime identity used for the official-indexer read.
    pub runtime: RuntimeDescriptor,
    /// Stable finalized block identity, height, and consensus timestamp.
    pub clock: ChainClock,
}

impl ObserveFinalizedClockResult {
    /// Creates one stable finalized-clock result.
    pub const fn new(
        context: MessageContext,
        runtime: RuntimeDescriptor,
        clock: ChainClock,
    ) -> Self {
        Self {
            context,
            runtime,
            clock,
        }
    }
}

/// One signed transaction: its identity and its exact bytes.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct PreparedTransaction {
    /// Transaction identity: SHA-256 of `exact_bytes`.
    pub transaction_id: TransactionId,
    /// Borsh encoding of the `lee::PublicTransaction`: the inner transaction,
    /// without the `LeeTransaction` enum tag that wraps it for submission.
    pub exact_bytes: ExactTransactionBytes,
}

impl PreparedTransaction {
    /// Creates a prepared transaction result.
    pub const fn new(transaction_id: TransactionId, exact_bytes: ExactTransactionBytes) -> Self {
        Self {
            transaction_id,
            exact_bytes,
        }
    }
}

/// Requests consecutive native escrow initialization and funding transactions.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct PrepareNativeEscrowRequest {
    /// Version, isolation, correlation, and role fields.
    pub context: MessageContext,
    /// Expected runtime identity.
    pub runtime: RuntimeDescriptor,
    /// Exact native escrow values.
    pub terms: NativeEscrowTerms,
}

impl PrepareNativeEscrowRequest {
    /// Creates a native escrow preparation request.
    pub const fn new(
        context: MessageContext,
        runtime: RuntimeDescriptor,
        terms: NativeEscrowTerms,
    ) -> Self {
        Self {
            context,
            runtime,
            terms,
        }
    }
}

/// Exact initialization and funding transactions prepared under consecutive nonces.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct PrepareNativeEscrowResult {
    /// Echoed request context.
    pub context: MessageContext,
    /// Exact initialization transaction.
    pub initialization: PreparedTransaction,
    /// Exact funding transaction.
    pub funding: PreparedTransaction,
}

impl PrepareNativeEscrowResult {
    /// Creates a native escrow preparation result.
    pub const fn new(
        context: MessageContext,
        initialization: PreparedTransaction,
        funding: PreparedTransaction,
    ) -> Self {
        Self {
            context,
            initialization,
            funding,
        }
    }
}

/// Upper bound on re-plans of one native escrow pair; the sixth supersession is
/// refused with [`ErrorCode::ReplanExhausted`].
pub const MAX_NATIVE_ESCROW_REPLANS: u32 = 5;

/// Upper bound on re-plans of one owned revealing claim; past it a
/// supersession is refused with [`ErrorCode::ReplanExhausted`].
///
/// A claim is re-planned only after its nonce was taken, and a claim that can
/// still land is never given up while its window is open (issue #172). The
/// actor re-plans at most once per attempt and attempts are at least a second
/// apart, so within the longest LEZ refund delay of any profile (14,400 s,
/// `public-testnet-v3`) no claim reaches this bound.
pub const MAX_REVEALING_CLAIM_REPLANS: u32 = 16_384;

/// The native escrow transaction whose nonce was taken.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
#[must_use]
pub enum NativeEscrowStep {
    /// The initialization was superseded: both transactions are re-planned.
    Initialize,
    /// The funding was superseded: the included initialization stays, the
    /// funding is re-planned at the live nonce.
    Fund,
}

/// Re-plans a native escrow pair after [`SubmissionOutcome::Superseded`].
///
/// The sidecar checks that the named pair is the current one of its lineage
/// (or the one most recently superseded, for an idempotent replay), that the
/// kept initialization is included when the step is `Fund`, and that the
/// re-plan bound is not exceeded. The superseded pair stays on disk as lineage.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct SupersedeNativeEscrowPrepareRequest {
    /// Version, isolation, correlation, and role fields.
    pub context: MessageContext,
    /// Expected runtime identity.
    pub runtime: RuntimeDescriptor,
    /// Initialization transaction of the superseded pair.
    pub superseded_initialization_transaction_id: TransactionId,
    /// Funding transaction of the superseded pair.
    pub superseded_funding_transaction_id: TransactionId,
    /// The transaction whose nonce was taken.
    pub step: NativeEscrowStep,
}

impl SupersedeNativeEscrowPrepareRequest {
    /// Creates a supersession request.
    pub const fn new(
        context: MessageContext,
        runtime: RuntimeDescriptor,
        superseded_initialization_transaction_id: TransactionId,
        superseded_funding_transaction_id: TransactionId,
        step: NativeEscrowStep,
    ) -> Self {
        Self {
            context,
            runtime,
            superseded_initialization_transaction_id,
            superseded_funding_transaction_id,
            step,
        }
    }
}

/// The re-planned pair, with the supersession it answers.
///
/// Replaying the request with the same superseded identities returns the same
/// pair; the nonces and identities of both plans are reported so the
/// caller's journal can carry them.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct SupersedeNativeEscrowPrepareResult {
    /// Echoed request context.
    pub context: MessageContext,
    /// Echoed superseded initialization identity.
    pub superseded_initialization_transaction_id: TransactionId,
    /// Echoed superseded funding identity.
    pub superseded_funding_transaction_id: TransactionId,
    /// Signer nonce the superseded step was planned at.
    pub superseded_nonce: u128,
    /// Signer nonce the step is planned at now.
    pub replanned_nonce: u128,
    /// One-based count of re-plans of this pair, at most
    /// [`MAX_NATIVE_ESCROW_REPLANS`].
    pub replan_index: u32,
    /// Exact initialization transaction (the kept one when the step is `Fund`).
    pub initialization: PreparedTransaction,
    /// Exact funding transaction.
    pub funding: PreparedTransaction,
}

impl SupersedeNativeEscrowPrepareResult {
    /// Creates a supersession result.
    #[allow(clippy::too_many_arguments, reason = "one record per protocol field")]
    pub const fn new(
        context: MessageContext,
        superseded_initialization_transaction_id: TransactionId,
        superseded_funding_transaction_id: TransactionId,
        superseded_nonce: u128,
        replanned_nonce: u128,
        replan_index: u32,
        initialization: PreparedTransaction,
        funding: PreparedTransaction,
    ) -> Self {
        Self {
            context,
            superseded_initialization_transaction_id,
            superseded_funding_transaction_id,
            superseded_nonce,
            replanned_nonce,
            replan_index,
            initialization,
            funding,
        }
    }
}

/// Re-plans an owned revealing claim after [`SubmissionOutcome::Superseded`]
/// (or an observation that found its nonce taken): the same claim message at
/// the signer's live nonce.
///
/// The sidecar checks that the named claim is the current one of its lineage
/// (or the one most recently superseded, for an idempotent replay), that it is
/// not included, and that the re-plan bound is not exceeded. The superseded
/// claim stays on disk as lineage.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct SupersedeRevealingClaimRequest {
    /// Version, isolation, correlation, and role fields.
    pub context: MessageContext,
    /// Expected runtime identity.
    pub runtime: RuntimeDescriptor,
    /// The superseded claim transaction.
    pub superseded_claim_transaction_id: TransactionId,
}

impl SupersedeRevealingClaimRequest {
    /// Creates a claim supersession request.
    pub const fn new(
        context: MessageContext,
        runtime: RuntimeDescriptor,
        superseded_claim_transaction_id: TransactionId,
    ) -> Self {
        Self {
            context,
            runtime,
            superseded_claim_transaction_id,
        }
    }
}

/// The re-planned revealing claim, with the supersession it answers.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct SupersedeRevealingClaimResult {
    /// Echoed request context.
    pub context: MessageContext,
    /// Echoed superseded claim identity.
    pub superseded_claim_transaction_id: TransactionId,
    /// Signer nonce the superseded claim was planned at.
    pub superseded_nonce: u128,
    /// Signer nonce the claim is planned at now.
    pub replanned_nonce: u128,
    /// One-based count of re-plans of this claim, at most
    /// [`MAX_REVEALING_CLAIM_REPLANS`].
    pub replan_index: u32,
    /// Exact re-planned claim transaction.
    pub claim: PreparedTransaction,
}

impl SupersedeRevealingClaimResult {
    /// Creates a claim supersession result.
    pub const fn new(
        context: MessageContext,
        superseded_claim_transaction_id: TransactionId,
        superseded_nonce: u128,
        replanned_nonce: u128,
        replan_index: u32,
        claim: PreparedTransaction,
    ) -> Self {
        Self {
            context,
            superseded_claim_transaction_id,
            superseded_nonce,
            replanned_nonce,
            replan_index,
            claim,
        }
    }
}

/// Requests consecutive aggregate-witness escrow initialization and funding transactions.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct PrepareWitnessedEscrowRequest {
    /// Version, isolation, correlation, and depositor-role fields.
    pub context: MessageContext,
    /// Expected LEZ v0.4.0 runtime identity.
    pub runtime: RuntimeDescriptor,
    /// Complete agreement binding, including the aggregate claim authority.
    pub terms: WitnessedNativeEscrowTerms,
}

impl PrepareWitnessedEscrowRequest {
    /// Creates one aggregate-witness escrow preparation request.
    pub const fn new(
        context: MessageContext,
        runtime: RuntimeDescriptor,
        terms: WitnessedNativeEscrowTerms,
    ) -> Self {
        Self {
            context,
            runtime,
            terms,
        }
    }
}

/// Exact aggregate-witness initialization and funding transactions.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct PrepareWitnessedEscrowResult {
    /// Echoed request context.
    pub context: MessageContext,
    /// Exact signed `InitializeNativeWitnessed` transaction.
    pub initialization: PreparedTransaction,
    /// Exact signed `FundNative` transaction.
    pub funding: PreparedTransaction,
}

impl PrepareWitnessedEscrowResult {
    /// Creates one aggregate-witness escrow preparation result.
    pub const fn new(
        context: MessageContext,
        initialization: PreparedTransaction,
        funding: PreparedTransaction,
    ) -> Self {
        Self {
            context,
            initialization,
            funding,
        }
    }
}

/// Selects owned exact IDs or counterparty discovery by signed terms.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
#[must_use]
pub enum EscrowObservationTarget {
    /// Observe the actor's exact persisted initialization and funding IDs.
    Exact {
        /// Exact initialization transaction ID.
        initialization_transaction_id: TransactionId,
        /// Exact funding transaction ID.
        funding_transaction_id: TransactionId,
    },
    /// Discover a counterparty pair in one explicitly bounded canonical window.
    DiscoverByTerms {
        /// Inclusive bounded scan range that must be fully covered before absence.
        window: DiscoveryWindow,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum ExactMode {
    Exact,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum DiscoverByTermsMode {
    DiscoverByTerms,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExactEscrowObservationTargetWire {
    mode: ExactMode,
    initialization_transaction_id: TransactionId,
    funding_transaction_id: TransactionId,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DiscoverByTermsObservationTargetWire {
    mode: DiscoverByTermsMode,
    window: DiscoveryWindow,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum EscrowObservationTargetWire {
    Exact(ExactEscrowObservationTargetWire),
    DiscoverByTerms(DiscoverByTermsObservationTargetWire),
}

impl<'de> Deserialize<'de> for EscrowObservationTarget {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        match EscrowObservationTargetWire::deserialize(deserializer)? {
            EscrowObservationTargetWire::Exact(wire) => {
                let ExactMode::Exact = wire.mode;
                Ok(Self::Exact {
                    initialization_transaction_id: wire.initialization_transaction_id,
                    funding_transaction_id: wire.funding_transaction_id,
                })
            }
            EscrowObservationTargetWire::DiscoverByTerms(wire) => {
                let DiscoverByTermsMode::DiscoverByTerms = wire.mode;
                Ok(Self::DiscoverByTerms {
                    window: wire.window,
                })
            }
        }
    }
}

/// Requests primitive observations for an initialization/funding pair.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct ObserveEscrowRequest {
    /// Version, isolation, correlation, and role fields.
    pub context: MessageContext,
    /// Expected runtime identity.
    pub runtime: RuntimeDescriptor,
    /// Expected native escrow values.
    pub terms: NativeEscrowTerms,
    /// Exact-ID lookup or terms-based counterparty discovery.
    pub target: EscrowObservationTarget,
}

impl ObserveEscrowRequest {
    /// Creates an escrow observation request.
    pub const fn new(
        context: MessageContext,
        runtime: RuntimeDescriptor,
        terms: NativeEscrowTerms,
        target: EscrowObservationTarget,
    ) -> Self {
        Self {
            context,
            runtime,
            terms,
            target,
        }
    }
}

/// Requests primitive observations for an aggregate-witness initialization/funding pair.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct ObserveWitnessedEscrowRequest {
    /// Version, isolation, correlation, and role fields.
    pub context: MessageContext,
    /// Expected LEZ v0.4.0 runtime identity.
    pub runtime: RuntimeDescriptor,
    /// Exact witnessed escrow values, including aggregate claim authority.
    pub terms: WitnessedNativeEscrowTerms,
    /// Exact-ID lookup or terms-based counterparty discovery.
    pub target: EscrowObservationTarget,
}

impl ObserveWitnessedEscrowRequest {
    /// Creates an aggregate-witness escrow observation request.
    pub const fn new(
        context: MessageContext,
        runtime: RuntimeDescriptor,
        terms: WitnessedNativeEscrowTerms,
        target: EscrowObservationTarget,
    ) -> Self {
        Self {
            context,
            runtime,
            terms,
            target,
        }
    }
}

/// Primitive facts of one included transaction, from decoding and node scan.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct ObservedTransactionFacts {
    /// Transaction identity: SHA-256 of `exact_bytes`.
    pub transaction_id: TransactionId,
    /// Borsh encoding of the `lee::PublicTransaction`, without the
    /// `LeeTransaction` enum tag.
    pub exact_bytes: ExactTransactionBytes,
    /// Node-reported placement in the scanned chain.
    pub position: ChainPosition,
    /// Signer account ids, in the order of the transaction's nonce map.
    pub signer_account_ids: AccountIds,
    /// Whether the decoded transaction is a public transaction.
    pub is_public: bool,
}

impl ObservedTransactionFacts {
    /// Creates primitive observed transaction facts.
    pub const fn new(
        transaction_id: TransactionId,
        exact_bytes: ExactTransactionBytes,
        position: ChainPosition,
        signer_account_ids: AccountIds,
        is_public: bool,
    ) -> Self {
        Self {
            transaction_id,
            exact_bytes,
            position,
            signer_account_ids,
            is_public,
        }
    }
}

/// Primitive fields of the escrow program's `InitializeNative` message.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct NativeInitializeInstructionFacts {
    /// Escrow program account id the message is sent to.
    pub program_id: Hex32,
    /// Role-ordered `[metadata, custody, depositor, claimant]`; the first two
    /// entries are both the escrow account id.
    pub ordered_account_ids: AccountIds,
    /// Every decoded `InitializeNative` argument and signed role binding.
    pub terms: NativeEscrowTerms,
}

impl NativeInitializeInstructionFacts {
    /// Creates primitive `InitializeNative` instruction facts.
    pub const fn new(
        program_id: Hex32,
        ordered_account_ids: AccountIds,
        terms: NativeEscrowTerms,
    ) -> Self {
        Self {
            program_id,
            ordered_account_ids,
            terms,
        }
    }
}

/// Primitive fields of the escrow program's `InitializeNativeWitnessed` message.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct WitnessedNativeInitializeInstructionFacts {
    /// Escrow program account id the message is sent to.
    pub program_id: Hex32,
    /// Role-ordered `[metadata, custody, depositor, claimant, aggregate_authority]`;
    /// the first two entries are both the escrow account id.
    pub ordered_account_ids: AccountIds,
    /// Every decoded `InitializeNativeWitnessed` argument and role binding.
    pub terms: WitnessedNativeEscrowTerms,
}

impl WitnessedNativeInitializeInstructionFacts {
    /// Creates primitive `InitializeNativeWitnessed` instruction facts.
    pub const fn new(
        program_id: Hex32,
        ordered_account_ids: AccountIds,
        terms: WitnessedNativeEscrowTerms,
    ) -> Self {
        Self {
            program_id,
            ordered_account_ids,
            terms,
        }
    }
}

/// Primitive fields of the escrow program's `FundNative` message.
///
/// Funding moves the amount from the depositor's native balance to the escrow
/// account's native balance and, for an aggregate-witness or XMR escrow, the
/// fee budget to each aggregate account, in the one transaction.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct NativeFundInstructionFacts {
    /// Escrow program account id the message is sent to.
    pub program_id: Hex32,
    /// Role-ordered `[metadata, custody, depositor]`; the first two entries
    /// are both the escrow account id.
    pub ordered_account_ids: AccountIds,
    /// Only argument encoded by `FundNative`.
    pub swap_id: Hex32,
}

impl NativeFundInstructionFacts {
    /// Creates primitive `FundNative` instruction facts.
    pub const fn new(program_id: Hex32, ordered_account_ids: AccountIds, swap_id: Hex32) -> Self {
        Self {
            program_id,
            ordered_account_ids,
            swap_id,
        }
    }
}

/// Primitive escrow states of a hashlock or aggregate-witness escrow.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
#[must_use]
pub enum EscrowState {
    /// Exact upstream `EscrowStatus::Empty` after initialization.
    Empty,
    /// Custody was funded.
    Funded,
    /// The claimant revealed the preimage.
    Claimed,
    /// The depositor refunded after expiry.
    Refunded,
}

/// Primitive decoded escrow state of a hashlock escrow: the metadata actor
/// `(account_id, owner_program_id)`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct EscrowMetadataFacts {
    /// The escrow account id.
    pub account_id: Hex32,
    /// The escrow program's account id, under which the state was read.
    pub owner_program_id: Hex32,
    /// Escrow state version; [`ESCROW_STATE_VERSION`].
    pub version: u8,
    /// Swap identifier stored by the guest.
    pub swap_id: Hex32,
    /// Exact signed agreement commitment stored as `terms_hash`.
    pub terms_hash: Hex32,
    /// Secret digest stored by the guest.
    pub secret_digest: Hex32,
    /// Native depositor account stored by the guest.
    pub depositor_account_id: Hex32,
    /// Native depositor asset account; equal to `depositor_account_id` for native swaps.
    pub depositor_asset_account_id: Hex32,
    /// Native claimant account stored by the guest.
    pub claimant_account_id: Hex32,
    /// Native claimant asset account; equal to `claimant_account_id` for native swaps.
    pub claimant_asset_account_id: Hex32,
    /// Custody account: the escrow account itself, equal to `account_id`.
    pub custody_account_id: Hex32,
    /// Asset program: the native token program id (32 zero bytes).
    pub asset_program_id: Hex32,
    /// Custody program: the native token program id (32 zero bytes).
    pub custody_program_id: Hex32,
    /// Exact asset-definition sentinel; all zeroes for native swaps.
    pub asset_definition: Hex32,
    /// Full-width amount stored by the guest.
    pub amount: NativeAmount,
    /// Guest `refund_at` expressed explicitly as Unix milliseconds at this boundary.
    pub refund_at_ms: u64,
    /// Exact upstream escrow status.
    pub status: EscrowState,
}

impl EscrowMetadataFacts {
    /// Builds the escrow state facts the LEZ v0.4.0 escrow program holds for
    /// hashlock terms, at state version [`ESCROW_STATE_VERSION`].
    pub const fn from_native_terms(
        account_id: Hex32,
        owner_program_id: Hex32,
        custody_account_id: Hex32,
        terms: &NativeEscrowTerms,
        status: EscrowState,
    ) -> Self {
        Self {
            account_id,
            owner_program_id,
            version: ESCROW_STATE_VERSION,
            swap_id: terms.swap_id(),
            terms_hash: terms.terms_hash(),
            secret_digest: terms.secret_digest(),
            depositor_account_id: terms.depositor_account_id(),
            depositor_asset_account_id: terms.depositor_account_id(),
            claimant_account_id: terms.claimant_account_id(),
            claimant_asset_account_id: terms.claimant_account_id(),
            custody_account_id,
            asset_program_id: terms.authenticated_transfer_program_id(),
            custody_program_id: terms.authenticated_transfer_program_id(),
            asset_definition: Hex32::from_bytes([0; 32]),
            amount: terms.amount(),
            refund_at_ms: terms.refund_at_ms(),
            status,
        }
    }
}

/// Primitive decoded escrow state of an aggregate-witness native escrow: the
/// metadata actor `(account_id, owner_program_id)`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct WitnessedEscrowMetadataFacts {
    /// The escrow account id.
    pub account_id: Hex32,
    /// The escrow program's account id, under which the state was read.
    pub owner_program_id: Hex32,
    /// Escrow state version; [`ESCROW_STATE_VERSION`].
    pub version: u8,
    /// Swap identifier stored by the guest.
    pub swap_id: Hex32,
    /// Exact signed agreement commitment stored as `terms_hash`.
    pub terms_hash: Hex32,
    /// Aggregate authority account stored by the guest.
    pub aggregate_authority_account_id: Hex32,
    /// Aggregate x-only BIP340 public key stored by the guest.
    pub aggregate_x_only_public_key: Hex32,
    /// Native depositor account stored by the guest.
    pub depositor_account_id: Hex32,
    /// Native depositor asset account; equal to `depositor_account_id` for native swaps.
    pub depositor_asset_account_id: Hex32,
    /// Native claimant account stored by the guest.
    pub claimant_account_id: Hex32,
    /// Native claimant asset account; equal to `claimant_account_id` for native swaps.
    pub claimant_asset_account_id: Hex32,
    /// Custody account: the escrow account itself, equal to `account_id`.
    pub custody_account_id: Hex32,
    /// Asset program: the native token program id (32 zero bytes).
    pub asset_program_id: Hex32,
    /// Custody program: the native token program id (32 zero bytes).
    pub custody_program_id: Hex32,
    /// Exact asset-definition sentinel; all zeroes for native swaps.
    pub asset_definition: Hex32,
    /// Full-width amount stored by the guest.
    pub amount: NativeAmount,
    /// Guest `refund_at` expressed explicitly as Unix milliseconds at this boundary.
    pub refund_at_ms: u64,
    /// Exact upstream escrow status.
    pub status: EscrowState,
}

impl WitnessedEscrowMetadataFacts {
    /// Builds the escrow state facts the LEZ v0.4.0 escrow program holds for
    /// aggregate-witness terms, at state version [`ESCROW_STATE_VERSION`].
    pub const fn from_witnessed_native_terms(
        account_id: Hex32,
        owner_program_id: Hex32,
        custody_account_id: Hex32,
        terms: &WitnessedNativeEscrowTerms,
        status: EscrowState,
    ) -> Self {
        Self {
            account_id,
            owner_program_id,
            version: ESCROW_STATE_VERSION,
            swap_id: terms.swap_id(),
            terms_hash: terms.terms_hash(),
            aggregate_authority_account_id: terms.aggregate_authority_account_id(),
            aggregate_x_only_public_key: terms.aggregate_x_only_public_key(),
            depositor_account_id: terms.depositor_account_id(),
            depositor_asset_account_id: terms.depositor_account_id(),
            claimant_account_id: terms.claimant_account_id(),
            claimant_asset_account_id: terms.claimant_account_id(),
            custody_account_id,
            asset_program_id: terms.authenticated_transfer_program_id(),
            custody_program_id: terms.authenticated_transfer_program_id(),
            asset_definition: Hex32::from_bytes([0; 32]),
            amount: terms.amount(),
            refund_at_ms: terms.refund_at_ms(),
            status,
        }
    }

    /// Builds the exact witnessed custom-token metadata shape emitted by the pinned guest.
    pub const fn from_witnessed_token_terms(
        account_id: Hex32,
        owner_program_id: Hex32,
        terms: &WitnessedTokenEscrowTermsV2,
        status: EscrowState,
    ) -> Self {
        Self {
            account_id,
            owner_program_id,
            version: ESCROW_STATE_VERSION,
            swap_id: terms.swap_id(),
            terms_hash: terms.terms_hash(),
            aggregate_authority_account_id: terms.aggregate_authority_account_id(),
            aggregate_x_only_public_key: terms.aggregate_x_only_public_key(),
            depositor_account_id: terms.depositor_owner_account_id(),
            depositor_asset_account_id: terms.depositor_ata_account_id(),
            claimant_account_id: terms.claimant_owner_account_id(),
            claimant_asset_account_id: terms.claimant_ata_account_id(),
            custody_account_id: terms.custody_ata_account_id(),
            asset_program_id: terms.token_program_id(),
            custody_program_id: terms.ata_program_id(),
            asset_definition: terms.token_definition_account_id(),
            amount: terms.amount(),
            refund_at_ms: terms.refund_at_ms(),
            status,
        }
    }
}

/// Primitive native custody fields: the custody actor
/// `(account_id, owner_program_id)`, which is the escrow account's native
/// balance.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct NativeCustodyFacts {
    /// The escrow account id (the same account that carries the escrow state).
    pub account_id: Hex32,
    /// The native token program id (32 zero bytes), under which the balance
    /// was read.
    pub owner_program_id: Hex32,
    /// The escrow account's native balance. Anyone may credit it, so it can
    /// exceed the escrow amount; an ending pays out exactly the amount.
    pub balance: NativeAmount,
}

impl NativeCustodyFacts {
    /// Creates primitive custody facts.
    pub const fn new(account_id: Hex32, owner_program_id: Hex32, balance: u128) -> Self {
        Self {
            account_id,
            owner_program_id,
            balance: NativeAmount::new(balance),
        }
    }
}

/// Complete primitive facts for a found initialization transaction.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct InitializationFoundFacts {
    /// Primitive transaction and placement facts.
    pub transaction: ObservedTransactionFacts,
    /// Primitive official-decoder initialization fields.
    pub instruction: NativeInitializeInstructionFacts,
    /// Current metadata read at the bracketed stable tip.
    pub metadata: EscrowMetadataFacts,
}

impl InitializationFoundFacts {
    /// Creates complete found initialization facts.
    pub const fn new(
        transaction: ObservedTransactionFacts,
        instruction: NativeInitializeInstructionFacts,
        metadata: EscrowMetadataFacts,
    ) -> Self {
        Self {
            transaction,
            instruction,
            metadata,
        }
    }
}

/// Initialization lookup result without claiming finality or absence prematurely.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "status", content = "facts", rename_all = "snake_case")]
#[must_use]
pub enum InitializationObservation {
    /// Stable tips fully covered the declared window, or a durable ledger proves never submitted.
    Absent,
    /// Upstream cannot distinguish pending from absent, including an exact-ID canonical miss.
    UnknownOrPending,
    /// The sidecar found and decoded one initialization transaction.
    Found(Box<InitializationFoundFacts>),
}

impl InitializationObservation {
    /// Wraps complete found initialization facts without inflating absent results.
    pub fn found(facts: InitializationFoundFacts) -> Self {
        Self::Found(Box::new(facts))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum AbsentStatus {
    Absent,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum UnknownOrPendingStatus {
    UnknownOrPending,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum FoundStatus {
    Found,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AbsentObservationWire {
    status: AbsentStatus,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UnknownOrPendingObservationWire {
    status: UnknownOrPendingStatus,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FoundObservationWire<T> {
    status: FoundStatus,
    facts: T,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum InitializationObservationWire {
    Absent(AbsentObservationWire),
    UnknownOrPending(UnknownOrPendingObservationWire),
    Found(Box<FoundObservationWire<InitializationFoundFacts>>),
}

impl<'de> Deserialize<'de> for InitializationObservation {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        match InitializationObservationWire::deserialize(deserializer)? {
            InitializationObservationWire::Absent(wire) => {
                let AbsentStatus::Absent = wire.status;
                Ok(Self::Absent)
            }
            InitializationObservationWire::UnknownOrPending(wire) => {
                let UnknownOrPendingStatus::UnknownOrPending = wire.status;
                Ok(Self::UnknownOrPending)
            }
            InitializationObservationWire::Found(wire) => {
                let FoundStatus::Found = wire.status;
                Ok(Self::found(wire.facts))
            }
        }
    }
}

/// Complete primitive facts for a found funding transaction.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct FundingFoundFacts {
    /// Primitive transaction and placement facts.
    pub transaction: ObservedTransactionFacts,
    /// Primitive official-decoder funding fields.
    pub instruction: NativeFundInstructionFacts,
    /// Current metadata read at the bracketed stable tip.
    pub metadata: EscrowMetadataFacts,
    /// Primitive funded custody account fields.
    pub custody: NativeCustodyFacts,
}

impl FundingFoundFacts {
    /// Creates complete found funding facts.
    pub const fn new(
        transaction: ObservedTransactionFacts,
        instruction: NativeFundInstructionFacts,
        metadata: EscrowMetadataFacts,
        custody: NativeCustodyFacts,
    ) -> Self {
        Self {
            transaction,
            instruction,
            metadata,
            custody,
        }
    }
}

/// Funding lookup result without claiming finality or absence prematurely.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "status", content = "facts", rename_all = "snake_case")]
#[must_use]
pub enum FundingObservation {
    /// Stable tips fully covered the declared window, or a durable ledger proves never submitted.
    Absent,
    /// Upstream cannot distinguish pending from absent, including an exact-ID canonical miss.
    UnknownOrPending,
    /// The sidecar found and decoded one funding transaction.
    Found(Box<FundingFoundFacts>),
}

impl FundingObservation {
    /// Wraps complete found funding facts without inflating absent results.
    pub fn found(facts: FundingFoundFacts) -> Self {
        Self::Found(Box::new(facts))
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum FundingObservationWire {
    Absent(AbsentObservationWire),
    UnknownOrPending(UnknownOrPendingObservationWire),
    Found(Box<FoundObservationWire<FundingFoundFacts>>),
}

impl<'de> Deserialize<'de> for FundingObservation {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        match FundingObservationWire::deserialize(deserializer)? {
            FundingObservationWire::Absent(wire) => {
                let AbsentStatus::Absent = wire.status;
                Ok(Self::Absent)
            }
            FundingObservationWire::UnknownOrPending(wire) => {
                let UnknownOrPendingStatus::UnknownOrPending = wire.status;
                Ok(Self::UnknownOrPending)
            }
            FundingObservationWire::Found(wire) => {
                let FoundStatus::Found = wire.status;
                Ok(Self::found(wire.facts))
            }
        }
    }
}

/// Complete primitive facts for a found aggregate-witness initialization.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct WitnessedInitializationFoundFacts {
    /// Primitive transaction and placement facts.
    pub transaction: ObservedTransactionFacts,
    /// Primitive official-decoder witnessed initialization fields.
    pub instruction: WitnessedNativeInitializeInstructionFacts,
    /// Current witnessed metadata read at the bracketed stable tip.
    pub metadata: WitnessedEscrowMetadataFacts,
}

impl WitnessedInitializationFoundFacts {
    /// Creates complete witnessed initialization facts.
    pub const fn new(
        transaction: ObservedTransactionFacts,
        instruction: WitnessedNativeInitializeInstructionFacts,
        metadata: WitnessedEscrowMetadataFacts,
    ) -> Self {
        Self {
            transaction,
            instruction,
            metadata,
        }
    }
}

/// Witnessed initialization lookup without overstating upstream finality or absence.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "status", content = "facts", rename_all = "snake_case")]
#[must_use]
pub enum WitnessedInitializationObservation {
    /// Stable tips fully covered the declared window, or durable state proves no submission.
    Absent,
    /// Upstream cannot distinguish pending from absent, including an exact-ID canonical miss.
    UnknownOrPending,
    /// The sidecar found and decoded one aggregate-witness initialization.
    Found(Box<WitnessedInitializationFoundFacts>),
}

impl WitnessedInitializationObservation {
    /// Wraps complete found facts without inflating absent results.
    pub fn found(facts: WitnessedInitializationFoundFacts) -> Self {
        Self::Found(Box::new(facts))
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum WitnessedInitializationObservationWire {
    Absent(AbsentObservationWire),
    UnknownOrPending(UnknownOrPendingObservationWire),
    Found(Box<FoundObservationWire<WitnessedInitializationFoundFacts>>),
}

impl<'de> Deserialize<'de> for WitnessedInitializationObservation {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        match WitnessedInitializationObservationWire::deserialize(deserializer)? {
            WitnessedInitializationObservationWire::Absent(wire) => {
                let AbsentStatus::Absent = wire.status;
                Ok(Self::Absent)
            }
            WitnessedInitializationObservationWire::UnknownOrPending(wire) => {
                let UnknownOrPendingStatus::UnknownOrPending = wire.status;
                Ok(Self::UnknownOrPending)
            }
            WitnessedInitializationObservationWire::Found(wire) => {
                let FoundStatus::Found = wire.status;
                Ok(Self::found(wire.facts))
            }
        }
    }
}

/// Complete primitive facts for a found funding transaction of a witnessed escrow.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct WitnessedFundingFoundFacts {
    /// Primitive transaction and placement facts.
    pub transaction: ObservedTransactionFacts,
    /// Primitive official-decoder funding fields.
    pub instruction: NativeFundInstructionFacts,
    /// Current witnessed metadata read at the bracketed stable tip.
    pub metadata: WitnessedEscrowMetadataFacts,
    /// Primitive funded custody account fields.
    pub custody: NativeCustodyFacts,
}

impl WitnessedFundingFoundFacts {
    /// Creates complete witnessed funding facts.
    pub const fn new(
        transaction: ObservedTransactionFacts,
        instruction: NativeFundInstructionFacts,
        metadata: WitnessedEscrowMetadataFacts,
        custody: NativeCustodyFacts,
    ) -> Self {
        Self {
            transaction,
            instruction,
            metadata,
            custody,
        }
    }
}

/// Witnessed funding lookup without overstating upstream finality or absence.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "status", content = "facts", rename_all = "snake_case")]
#[must_use]
pub enum WitnessedFundingObservation {
    /// Stable tips fully covered the declared window, or durable state proves no submission.
    Absent,
    /// Upstream cannot distinguish pending from absent, including an exact-ID canonical miss.
    UnknownOrPending,
    /// The sidecar found and decoded one funding transaction.
    Found(Box<WitnessedFundingFoundFacts>),
}

impl WitnessedFundingObservation {
    /// Wraps complete found facts without inflating absent results.
    pub fn found(facts: WitnessedFundingFoundFacts) -> Self {
        Self::Found(Box::new(facts))
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum WitnessedFundingObservationWire {
    Absent(AbsentObservationWire),
    UnknownOrPending(UnknownOrPendingObservationWire),
    Found(Box<FoundObservationWire<WitnessedFundingFoundFacts>>),
}

impl<'de> Deserialize<'de> for WitnessedFundingObservation {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        match WitnessedFundingObservationWire::deserialize(deserializer)? {
            WitnessedFundingObservationWire::Absent(wire) => {
                let AbsentStatus::Absent = wire.status;
                Ok(Self::Absent)
            }
            WitnessedFundingObservationWire::UnknownOrPending(wire) => {
                let UnknownOrPendingStatus::UnknownOrPending = wire.status;
                Ok(Self::UnknownOrPending)
            }
            WitnessedFundingObservationWire::Found(wire) => {
                let FoundStatus::Found = wire.status;
                Ok(Self::found(wire.facts))
            }
        }
    }
}

/// Primitive escrow observations bracketed by node tips.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct ObserveEscrowResult {
    /// Echoed request context.
    pub context: MessageContext,
    /// Tip immediately before the node reads.
    pub tip_before: ChainTip,
    /// Explicit initialization lookup state and any complete found facts.
    pub initialization: InitializationObservation,
    /// Explicit funding lookup state and any complete found facts.
    pub funding: FundingObservation,
    /// Tip immediately after all node reads.
    pub tip_after: ChainTip,
}

impl ObserveEscrowResult {
    /// Creates primitive escrow observation facts.
    pub const fn new(
        context: MessageContext,
        tip_before: ChainTip,
        initialization: InitializationObservation,
        funding: FundingObservation,
        tip_after: ChainTip,
    ) -> Self {
        Self {
            context,
            tip_before,
            initialization,
            funding,
            tip_after,
        }
    }
}

/// Aggregate-witness escrow observations bracketed by the same canonical node tip.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct ObserveWitnessedEscrowResult {
    /// Echoed request context.
    pub context: MessageContext,
    /// Tip immediately before the canonical scan and account reads.
    pub tip_before: ChainTip,
    /// Explicit witnessed initialization lookup state and complete found facts.
    pub initialization: WitnessedInitializationObservation,
    /// Explicit funding lookup state and complete found facts.
    pub funding: WitnessedFundingObservation,
    /// Tip immediately after all canonical scan and account reads.
    pub tip_after: ChainTip,
}

impl ObserveWitnessedEscrowResult {
    /// Creates primitive aggregate-witness escrow observation facts.
    pub const fn new(
        context: MessageContext,
        tip_before: ChainTip,
        initialization: WitnessedInitializationObservation,
        funding: WitnessedFundingObservation,
        tip_after: ChainTip,
    ) -> Self {
        Self {
            context,
            tip_before,
            initialization,
            funding,
            tip_after,
        }
    }
}

/// Authority-specific native escrow terms accepted by the refund boundary.
///
/// The enum is intentionally untagged: existing hashlock JSON remains
/// byte-for-byte compatible, while each strict inner type rejects mixed
/// hashlock and aggregate-witness authority fields.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(untagged)]
#[must_use]
pub enum NativeRefundTerms {
    /// Preimage/hashlock native escrow terms used by the earlier corridor.
    Hashlock(NativeEscrowTerms),
    /// Aggregate-witness native escrow terms used by the BTC corridor.
    Witnessed(WitnessedNativeEscrowTerms),
}

impl NativeRefundTerms {
    /// Returns the hashlock terms only when that authority shape was decoded.
    #[must_use]
    pub const fn hashlock(&self) -> Option<&NativeEscrowTerms> {
        match self {
            Self::Hashlock(terms) => Some(terms),
            Self::Witnessed(_) => None,
        }
    }

    /// Returns the aggregate-witness terms only when that shape was decoded.
    #[must_use]
    pub const fn witnessed(&self) -> Option<&WitnessedNativeEscrowTerms> {
        match self {
            Self::Hashlock(_) => None,
            Self::Witnessed(terms) => Some(terms),
        }
    }

    /// Returns the swap identifier common to both authority variants.
    pub const fn swap_id(&self) -> Hex32 {
        match self {
            Self::Hashlock(terms) => terms.swap_id(),
            Self::Witnessed(terms) => terms.swap_id(),
        }
    }

    /// Returns the countersigned agreement commitment.
    pub const fn terms_hash(&self) -> Hex32 {
        match self {
            Self::Hashlock(terms) => terms.terms_hash(),
            Self::Witnessed(terms) => terms.terms_hash(),
        }
    }

    /// Returns the immutable refund beneficiary role.
    pub const fn depositor(&self) -> Participant {
        match self {
            Self::Hashlock(terms) => terms.depositor(),
            Self::Witnessed(terms) => terms.depositor(),
        }
    }

    /// Returns the immutable refund beneficiary account.
    pub const fn depositor_account_id(&self) -> Hex32 {
        match self {
            Self::Hashlock(terms) => terms.depositor_account_id(),
            Self::Witnessed(terms) => terms.depositor_account_id(),
        }
    }

    /// Returns the claimant role.
    pub const fn claimant(&self) -> Participant {
        match self {
            Self::Hashlock(terms) => terms.claimant(),
            Self::Witnessed(terms) => terms.claimant(),
        }
    }

    /// Returns the claimant asset account.
    pub const fn claimant_account_id(&self) -> Hex32 {
        match self {
            Self::Hashlock(terms) => terms.claimant_account_id(),
            Self::Witnessed(terms) => terms.claimant_account_id(),
        }
    }

    /// Returns the exact native amount.
    pub const fn amount(&self) -> NativeAmount {
        match self {
            Self::Hashlock(terms) => terms.amount(),
            Self::Witnessed(terms) => terms.amount(),
        }
    }

    /// Returns the guest refund deadline in Unix milliseconds.
    #[must_use]
    pub const fn refund_at_ms(&self) -> u64 {
        match self {
            Self::Hashlock(terms) => terms.refund_at_ms(),
            Self::Witnessed(terms) => terms.refund_at_ms(),
        }
    }

    /// Returns the asset program: always the native token program id
    /// (32 zero bytes).
    pub const fn authenticated_transfer_program_id(&self) -> Hex32 {
        match self {
            Self::Hashlock(terms) => terms.authenticated_transfer_program_id(),
            Self::Witnessed(terms) => terms.authenticated_transfer_program_id(),
        }
    }
}

impl From<NativeEscrowTerms> for NativeRefundTerms {
    fn from(value: NativeEscrowTerms) -> Self {
        Self::Hashlock(value)
    }
}

impl From<WitnessedNativeEscrowTerms> for NativeRefundTerms {
    fn from(value: WitnessedNativeEscrowTerms) -> Self {
        Self::Witnessed(value)
    }
}

/// Requests one native fixed-destination refund transaction.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct PrepareNativeRefundRequest {
    /// Version, isolation, correlation, and role fields.
    pub context: MessageContext,
    /// Expected runtime identity.
    pub runtime: RuntimeDescriptor,
    /// Exact native escrow values, including the immutable refund destination.
    pub terms: NativeRefundTerms,
}

impl PrepareNativeRefundRequest {
    /// Creates a native refund preparation request.
    pub const fn new(
        context: MessageContext,
        runtime: RuntimeDescriptor,
        terms: NativeEscrowTerms,
    ) -> Self {
        Self {
            context,
            runtime,
            terms: NativeRefundTerms::Hashlock(terms),
        }
    }

    /// Creates an aggregate-witness native refund preparation request.
    pub const fn new_witnessed(
        context: MessageContext,
        runtime: RuntimeDescriptor,
        terms: WitnessedNativeEscrowTerms,
    ) -> Self {
        Self {
            context,
            runtime,
            terms: NativeRefundTerms::Witnessed(terms),
        }
    }
}

/// Exact native refund transaction prepared by the sidecar.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct PrepareNativeRefundResult {
    /// Echoed request context.
    pub context: MessageContext,
    /// Exact fixed-destination refund transaction.
    pub refund: PreparedTransaction,
}

impl PrepareNativeRefundResult {
    /// Creates a native refund preparation result.
    pub const fn new(context: MessageContext, refund: PreparedTransaction) -> Self {
        Self { context, refund }
    }
}

/// Selects account-state inspection, an owned exact refund, or bounded discovery.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
#[must_use]
pub enum NativeRefundObservationTarget {
    /// Read only the canonical escrow accounts and chain clock before eligibility.
    StateOnly,
    /// Observe an actor's exact persisted refund ID in the caller-selected window.
    Exact {
        /// Exact native refund transaction ID.
        refund_transaction_id: TransactionId,
        /// Inclusive bounded scan range supplied by the caller.
        window: DiscoveryWindow,
    },
    /// Discover a permissionless counterparty refund by signed terms.
    DiscoverByTerms {
        /// Inclusive bounded scan range that must be fully covered before absence.
        window: DiscoveryWindow,
    },
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum StateOnlyMode {
    StateOnly,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StateOnlyRefundObservationTargetWire {
    mode: StateOnlyMode,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExactNativeRefundObservationTargetWire {
    mode: ExactMode,
    refund_transaction_id: TransactionId,
    window: DiscoveryWindow,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum NativeRefundObservationTargetWire {
    StateOnly(StateOnlyRefundObservationTargetWire),
    Exact(ExactNativeRefundObservationTargetWire),
    DiscoverByTerms(DiscoverByTermsObservationTargetWire),
}

impl<'de> Deserialize<'de> for NativeRefundObservationTarget {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        match NativeRefundObservationTargetWire::deserialize(deserializer)? {
            NativeRefundObservationTargetWire::StateOnly(wire) => {
                let StateOnlyMode::StateOnly = wire.mode;
                Ok(Self::StateOnly)
            }
            NativeRefundObservationTargetWire::Exact(wire) => {
                let ExactMode::Exact = wire.mode;
                Ok(Self::Exact {
                    refund_transaction_id: wire.refund_transaction_id,
                    window: wire.window,
                })
            }
            NativeRefundObservationTargetWire::DiscoverByTerms(wire) => {
                let DiscoverByTermsMode::DiscoverByTerms = wire.mode;
                Ok(Self::DiscoverByTerms {
                    window: wire.window,
                })
            }
        }
    }
}

/// Requests canonical escrow state and an optional native refund observation.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct ObserveNativeRefundRequest {
    /// Version, isolation, correlation, and role fields.
    pub context: MessageContext,
    /// Expected runtime identity.
    pub runtime: RuntimeDescriptor,
    /// Expected native escrow values.
    pub terms: NativeRefundTerms,
    /// Account-only, exact-ID, or terms-discovery observation mode.
    pub target: NativeRefundObservationTarget,
}

impl ObserveNativeRefundRequest {
    /// Creates a native refund observation request.
    pub const fn new(
        context: MessageContext,
        runtime: RuntimeDescriptor,
        terms: NativeEscrowTerms,
        target: NativeRefundObservationTarget,
    ) -> Self {
        Self {
            context,
            runtime,
            terms: NativeRefundTerms::Hashlock(terms),
            target,
        }
    }

    /// Creates an aggregate-witness native refund observation request.
    pub const fn new_witnessed(
        context: MessageContext,
        runtime: RuntimeDescriptor,
        terms: WitnessedNativeEscrowTerms,
        target: NativeRefundObservationTarget,
    ) -> Self {
        Self {
            context,
            runtime,
            terms: NativeRefundTerms::Witnessed(terms),
            target,
        }
    }
}

/// Authority-specific decoded metadata returned by native refund observation.
///
/// Untagged serialization preserves the existing hashlock response shape.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(untagged)]
#[must_use]
pub enum NativeRefundMetadataFacts {
    /// Metadata for a preimage/hashlock escrow.
    Hashlock(EscrowMetadataFacts),
    /// Metadata for an aggregate-witness escrow.
    Witnessed(WitnessedEscrowMetadataFacts),
}

impl NativeRefundMetadataFacts {
    /// Returns the hashlock metadata only for that authority shape.
    #[must_use]
    pub const fn hashlock(&self) -> Option<&EscrowMetadataFacts> {
        match self {
            Self::Hashlock(metadata) => Some(metadata),
            Self::Witnessed(_) => None,
        }
    }

    /// Returns mutable hashlock metadata only for that authority shape.
    #[must_use]
    pub const fn hashlock_mut(&mut self) -> Option<&mut EscrowMetadataFacts> {
        match self {
            Self::Hashlock(metadata) => Some(metadata),
            Self::Witnessed(_) => None,
        }
    }

    /// Returns the witnessed metadata only for that authority shape.
    #[must_use]
    pub const fn witnessed(&self) -> Option<&WitnessedEscrowMetadataFacts> {
        match self {
            Self::Hashlock(_) => None,
            Self::Witnessed(metadata) => Some(metadata),
        }
    }

    /// Returns the decoded guest escrow status.
    pub const fn status(&self) -> EscrowState {
        match self {
            Self::Hashlock(metadata) => metadata.status,
            Self::Witnessed(metadata) => metadata.status,
        }
    }
}

impl From<EscrowMetadataFacts> for NativeRefundMetadataFacts {
    fn from(value: EscrowMetadataFacts) -> Self {
        Self::Hashlock(value)
    }
}

impl From<WitnessedEscrowMetadataFacts> for NativeRefundMetadataFacts {
    fn from(value: WitnessedEscrowMetadataFacts) -> Self {
        Self::Witnessed(value)
    }
}

/// Current escrow state and native balance of the one escrow account at one
/// canonical clock.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct NativeEscrowAccountFacts {
    /// Current escrow state decoded at the bracketed stable clock.
    pub metadata: NativeRefundMetadataFacts,
    /// Current native balance of the same account at the same clock.
    pub custody: NativeCustodyFacts,
}

impl NativeEscrowAccountFacts {
    /// Creates current native escrow account facts.
    pub const fn new(metadata: EscrowMetadataFacts, custody: NativeCustodyFacts) -> Self {
        Self {
            metadata: NativeRefundMetadataFacts::Hashlock(metadata),
            custody,
        }
    }

    /// Creates aggregate-witness native escrow account facts.
    pub const fn new_witnessed(
        metadata: WitnessedEscrowMetadataFacts,
        custody: NativeCustodyFacts,
    ) -> Self {
        Self {
            metadata: NativeRefundMetadataFacts::Witnessed(metadata),
            custody,
        }
    }
}

/// Whether the swap's one escrow account is initialized at the bracketed clock.
///
/// The escrow state (metadata actor) and the native balance (custody actor)
/// are two states of the same account, read at the same clock.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "status", content = "facts", rename_all = "snake_case")]
#[must_use]
pub enum NativeEscrowAccountObservation {
    /// The escrow account carries no escrow-program state at the stable clock.
    ///
    /// A malformed escrow state is a typed RPC error, never absence. A native
    /// balance on an uninitialized escrow account is still absence: anyone
    /// may credit any account.
    Absent,
    /// The escrow state exists and was decoded, with the account's native
    /// balance, into complete primitive facts.
    Found(Box<NativeEscrowAccountFacts>),
}

impl NativeEscrowAccountObservation {
    /// Wraps complete account facts without inflating absent results.
    pub fn found(facts: NativeEscrowAccountFacts) -> Self {
        Self::Found(Box::new(facts))
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum NativeEscrowAccountObservationWire {
    Absent(AbsentObservationWire),
    Found(Box<FoundObservationWire<NativeEscrowAccountFacts>>),
}

impl<'de> Deserialize<'de> for NativeEscrowAccountObservation {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        match NativeEscrowAccountObservationWire::deserialize(deserializer)? {
            NativeEscrowAccountObservationWire::Absent(wire) => {
                let AbsentStatus::Absent = wire.status;
                Ok(Self::Absent)
            }
            NativeEscrowAccountObservationWire::Found(wire) => {
                let FoundStatus::Found = wire.status;
                Ok(Self::found(wire.facts))
            }
        }
    }
}

/// Primitive fields of the escrow program's `RefundNative` message.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct NativeRefundInstructionFacts {
    /// Escrow program account id the message is sent to.
    pub program_id: Hex32,
    /// Role-ordered `[metadata, custody, depositor]`; the first two entries
    /// are both the escrow account id.
    pub ordered_account_ids: AccountIds,
    /// Only argument encoded by `RefundNative`.
    pub swap_id: Hex32,
}

impl NativeRefundInstructionFacts {
    /// Creates primitive `RefundNative` instruction facts.
    pub const fn new(program_id: Hex32, ordered_account_ids: AccountIds, swap_id: Hex32) -> Self {
        Self {
            program_id,
            ordered_account_ids,
            swap_id,
        }
    }
}

/// Complete primitive facts for a found native refund transaction.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct NativeRefundFoundFacts {
    /// Primitive transaction and placement facts.
    pub transaction: ObservedTransactionFacts,
    /// Primitive decoded refund instruction fields.
    pub instruction: NativeRefundInstructionFacts,
}

impl NativeRefundFoundFacts {
    /// Creates complete found native refund facts.
    pub const fn new(
        transaction: ObservedTransactionFacts,
        instruction: NativeRefundInstructionFacts,
    ) -> Self {
        Self {
            transaction,
            instruction,
        }
    }
}

/// Native refund lookup result without claiming finality or absence prematurely.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "status", content = "facts", rename_all = "snake_case")]
#[must_use]
pub enum NativeRefundObservation {
    /// The caller requested account state only, so no refund lookup occurred.
    NotRequested,
    /// Stable tips fully covered the caller's declared window.
    Absent,
    /// Upstream cannot distinguish pending from absent for the declared lookup.
    UnknownOrPending,
    /// The sidecar found and decoded one native refund transaction.
    Found(Box<NativeRefundFoundFacts>),
}

impl NativeRefundObservation {
    /// Wraps complete found refund facts without inflating absent results.
    pub fn found(facts: NativeRefundFoundFacts) -> Self {
        Self::Found(Box::new(facts))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum NotRequestedStatus {
    NotRequested,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NotRequestedObservationWire {
    status: NotRequestedStatus,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum NativeRefundObservationWire {
    NotRequested(NotRequestedObservationWire),
    Absent(AbsentObservationWire),
    UnknownOrPending(UnknownOrPendingObservationWire),
    Found(Box<FoundObservationWire<NativeRefundFoundFacts>>),
}

impl<'de> Deserialize<'de> for NativeRefundObservation {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        match NativeRefundObservationWire::deserialize(deserializer)? {
            NativeRefundObservationWire::NotRequested(wire) => {
                let NotRequestedStatus::NotRequested = wire.status;
                Ok(Self::NotRequested)
            }
            NativeRefundObservationWire::Absent(wire) => {
                let AbsentStatus::Absent = wire.status;
                Ok(Self::Absent)
            }
            NativeRefundObservationWire::UnknownOrPending(wire) => {
                let UnknownOrPendingStatus::UnknownOrPending = wire.status;
                Ok(Self::UnknownOrPending)
            }
            NativeRefundObservationWire::Found(wire) => {
                let FoundStatus::Found = wire.status;
                Ok(Self::found(wire.facts))
            }
        }
    }
}

/// Primitive native refund state bracketed by canonical clocks.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct ObserveNativeRefundResult {
    /// Echoed request context.
    pub context: MessageContext,
    /// Canonical clock immediately before account and transaction reads.
    pub clock_before: ChainClock,
    /// Current metadata and custody state at the stable bracketed clock.
    pub accounts: NativeEscrowAccountObservation,
    /// Explicit refund lookup state and any complete found facts.
    pub refund: NativeRefundObservation,
    /// Canonical clock immediately after all node reads.
    pub clock_after: ChainClock,
}

impl ObserveNativeRefundResult {
    /// Creates primitive native refund observation facts.
    pub const fn new(
        context: MessageContext,
        clock_before: ChainClock,
        accounts: NativeEscrowAccountObservation,
        refund: NativeRefundObservation,
        clock_after: ChainClock,
    ) -> Self {
        Self {
            context,
            clock_before,
            accounts,
            refund,
            clock_after,
        }
    }
}

/// Requests a revealing claim transaction for a funded native escrow.
#[derive(Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct PrepareRevealingClaimRequest {
    /// Version, isolation, correlation, and role fields.
    pub context: MessageContext,
    /// Expected runtime identity.
    pub runtime: RuntimeDescriptor,
    /// Expected native escrow values.
    pub terms: NativeEscrowTerms,
    /// Funding transaction being claimed.
    pub funding_transaction_id: TransactionId,
    /// Revealing preimage, redacted from Debug output.
    preimage: RevealingPreimage,
}

impl PrepareRevealingClaimRequest {
    /// Creates a revealing claim preparation request.
    pub const fn new(
        context: MessageContext,
        runtime: RuntimeDescriptor,
        terms: NativeEscrowTerms,
        funding_transaction_id: TransactionId,
        preimage: RevealingPreimage,
    ) -> Self {
        Self {
            context,
            runtime,
            terms,
            funding_transaction_id,
            preimage,
        }
    }

    /// Explicitly exposes the preimage wrapper to the official transaction builder.
    pub const fn preimage(&self) -> &RevealingPreimage {
        &self.preimage
    }
}

/// Exact revealing claim transaction prepared by the sidecar.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct PrepareRevealingClaimResult {
    /// Echoed request context.
    pub context: MessageContext,
    /// Exact revealing claim transaction.
    pub claim: PreparedTransaction,
}

impl PrepareRevealingClaimResult {
    /// Creates a revealing claim preparation result.
    pub const fn new(context: MessageContext, claim: PreparedTransaction) -> Self {
        Self { context, claim }
    }
}

/// Unsigned transaction message reserved for aggregate signing.
///
/// The message names the aggregate account as its only signer, at nonce 0,
/// and as its fee payer; its bytes are therefore fixed before either chain
/// locks. If the completed transaction is included and reverts, nonce 0 is
/// consumed and the message can never be signed into another transaction: the
/// swap falls back to its timelock path.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct PreparedWitnessedClaim {
    /// Exact prepare request that owns this durable reservation within the run.
    pub preparation_request_id: crate::RequestId,
    /// The 32-byte value the aggregate key signs; the aggregate BIP-340
    /// signature both `MuSig` participants produce is over exactly this value:
    ///
    /// `SHA256(KEYED_PREFIX || SHA256(PREFIX || exact_message_bytes) || 0x00 ||
    /// SHA256(KEY_DOMAIN || x_only))`
    ///
    /// with the 32-byte constants
    /// `PREFIX = b"/LEE/v0.3/Message/Public/\0\0\0\0\0\0\0"`,
    /// `KEYED_PREFIX = b"/LEE/v0.3/KeyedMessage/Public/\0\0"`,
    /// `KEY_DOMAIN = b"/LEE/v0.3/KeyCommitment/Schnorr/"`, and `x_only` the
    /// aggregate x-only BIP-340 public key of the terms. It is not the plain
    /// message hash `SHA256(PREFIX || exact_message_bytes)`.
    pub message_hash: Hex32,
    /// Borsh encoding of the unsigned `lee::public_transaction::Message`.
    pub exact_message_bytes: ExactMessageBytes,
}

impl PreparedWitnessedClaim {
    /// Creates one exact unsigned witnessed claim transcript.
    pub const fn new(
        preparation_request_id: crate::RequestId,
        message_hash: Hex32,
        exact_message_bytes: ExactMessageBytes,
    ) -> Self {
        Self {
            preparation_request_id,
            message_hash,
            exact_message_bytes,
        }
    }
}

/// Reserves the exact LEZ witnessed-claim message before either chain locks.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct PrepareWitnessedClaimRequest {
    /// Version, isolation, correlation, and destination-role fields.
    pub context: MessageContext,
    /// Expected LEZ v0.4.0 runtime identity.
    pub runtime: RuntimeDescriptor,
    /// Complete agreement binding, including separate destination and authority accounts.
    pub terms: WitnessedNativeEscrowTerms,
    /// Exact prebuilt funding transaction expected to establish the escrow.
    pub funding_transaction_id: TransactionId,
}

impl PrepareWitnessedClaimRequest {
    /// Creates one witnessed-claim message-reservation request.
    pub const fn new(
        context: MessageContext,
        runtime: RuntimeDescriptor,
        terms: WitnessedNativeEscrowTerms,
        funding_transaction_id: TransactionId,
    ) -> Self {
        Self {
            context,
            runtime,
            terms,
            funding_transaction_id,
        }
    }
}

/// Exact unsigned LEZ message and signed value returned for external adaptor signing.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct PrepareWitnessedClaimResult {
    /// Exact echoed preparation context.
    pub context: MessageContext,
    /// Reserved immutable unsigned claim transcript.
    pub claim: PreparedWitnessedClaim,
}

impl PrepareWitnessedClaimResult {
    /// Creates one witnessed-claim preparation result.
    pub const fn new(context: MessageContext, claim: PreparedWitnessedClaim) -> Self {
        Self { context, claim }
    }
}

/// Completes an exact reserved message with one external aggregate BIP340 signature.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct CompleteWitnessedClaimRequest {
    /// Version, isolation, correlation, and destination-role fields.
    pub context: MessageContext,
    /// Expected LEZ v0.4.0 runtime identity.
    pub runtime: RuntimeDescriptor,
    /// Exact prepared transcript that was externally signed.
    pub claim: PreparedWitnessedClaim,
    /// Completed 64-byte aggregate BIP340 signature.
    pub aggregate_signature: AggregateBip340Signature,
}

impl CompleteWitnessedClaimRequest {
    /// Creates one exact witnessed-claim completion request.
    pub const fn new(
        context: MessageContext,
        runtime: RuntimeDescriptor,
        claim: PreparedWitnessedClaim,
        aggregate_signature: AggregateBip340Signature,
    ) -> Self {
        Self {
            context,
            runtime,
            claim,
            aggregate_signature,
        }
    }
}

/// Exact completed public transaction eligible for the existing submission method.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct CompleteWitnessedClaimResult {
    /// Exact echoed completion context.
    pub context: MessageContext,
    /// Signed public transaction built by the LEZ sidecar.
    pub claim: PreparedTransaction,
}

impl CompleteWitnessedClaimResult {
    /// Creates one completed witnessed-claim transaction result.
    pub const fn new(context: MessageContext, claim: PreparedTransaction) -> Self {
        Self { context, claim }
    }
}

/// Requests exact witnessed-initialization classification in one finalized window.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct ClassifyFinalizedWitnessedInitializationRequest {
    /// Version, run, request, and destination-role binding.
    pub context: MessageContext,
    /// Expected pinned LEZ runtime identity.
    pub runtime: RuntimeDescriptor,
    /// Complete witnessed agreement terms.
    pub terms: WitnessedNativeEscrowTerms,
    /// Exact prepared initialization identity and complete signed bytes.
    pub initialization: PreparedTransaction,
    /// Companion funding identity from the same durable prepared pair.
    pub funding_transaction_id: TransactionId,
    /// Inclusive bounded range that must be entirely finalized and scanned.
    pub window: DiscoveryWindow,
}

impl ClassifyFinalizedWitnessedInitializationRequest {
    /// Creates one exact finalized witnessed-initialization classification request.
    pub const fn new(
        context: MessageContext,
        runtime: RuntimeDescriptor,
        terms: WitnessedNativeEscrowTerms,
        initialization: PreparedTransaction,
        funding_transaction_id: TransactionId,
        window: DiscoveryWindow,
    ) -> Self {
        Self {
            context,
            runtime,
            terms,
            initialization,
            funding_transaction_id,
            window,
        }
    }
}

/// Exact finalized witnessed initialization and historical empty escrow state.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct FinalizedWitnessedInitializationFacts {
    /// Canonical exact transaction bytes, signer, and finalized position.
    pub transaction: ObservedTransactionFacts,
    /// Exact decoded witnessed initialization instruction and ordered accounts.
    pub instruction: WitnessedNativeInitializeInstructionFacts,
    /// Identity and consensus timestamp of the containing finalized block.
    pub containing_block: FinalizedBlockIdentity,
    /// Exact empty witnessed metadata at the containing block.
    pub metadata: WitnessedEscrowMetadataFacts,
    /// Exact zero-balance custody account at the containing block.
    pub custody: NativeCustodyFacts,
}

impl FinalizedWitnessedInitializationFacts {
    /// Creates one complete finalized witnessed-initialization proof bundle.
    pub const fn new(
        transaction: ObservedTransactionFacts,
        instruction: WitnessedNativeInitializeInstructionFacts,
        containing_block: FinalizedBlockIdentity,
        metadata: WitnessedEscrowMetadataFacts,
        custody: NativeCustodyFacts,
    ) -> Self {
        Self {
            transaction,
            instruction,
            containing_block,
            metadata,
            custody,
        }
    }
}

/// Safe three-way classification for one exact witnessed initialization.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
#[must_use]
pub enum FinalizedWitnessedInitializationScanOutcome {
    /// Exact bytes and decoded facts occur once in stable finalized ancestry.
    Found {
        /// Complete exact finalized initialization facts.
        initialization: Box<FinalizedWitnessedInitializationFacts>,
    },
    /// Stable finalized and current observations both proved exact absence.
    Absent {},
    /// Available finalized ancestry could not prove exact presence or full-window absence.
    /// This includes a current pending/unknown result and an incomplete authorized window.
    Uncertain {},
}

/// Exact three-way result for one stable finalized initialization scan.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct ClassifyFinalizedWitnessedInitializationResult {
    /// Echoed request context.
    pub context: MessageContext,
    /// Stable finalized clock covering `scanned_window`.
    pub finalized_clock: ChainClock,
    /// Exact same-start finalized prefix completely scanned inside the authorized request window.
    pub scanned_window: DiscoveryWindow,
    /// Finalized exact presence, affirmative absence, or conservative uncertainty.
    pub outcome: FinalizedWitnessedInitializationScanOutcome,
}

impl ClassifyFinalizedWitnessedInitializationResult {
    /// Creates exact found evidence.
    pub fn found(
        context: MessageContext,
        finalized_clock: ChainClock,
        scanned_window: DiscoveryWindow,
        initialization: FinalizedWitnessedInitializationFacts,
    ) -> Self {
        Self {
            context,
            finalized_clock,
            scanned_window,
            outcome: FinalizedWitnessedInitializationScanOutcome::Found {
                initialization: Box::new(initialization),
            },
        }
    }

    /// Creates affirmative absence after both finalized and current checks.
    pub const fn absent(
        context: MessageContext,
        finalized_clock: ChainClock,
        scanned_window: DiscoveryWindow,
    ) -> Self {
        Self {
            context,
            finalized_clock,
            scanned_window,
            outcome: FinalizedWitnessedInitializationScanOutcome::Absent {},
        }
    }

    /// Creates conservative uncertainty when pending and absence cannot be separated.
    pub const fn uncertain(
        context: MessageContext,
        finalized_clock: ChainClock,
        scanned_window: DiscoveryWindow,
    ) -> Self {
        Self {
            context,
            finalized_clock,
            scanned_window,
            outcome: FinalizedWitnessedInitializationScanOutcome::Uncertain {},
        }
    }
}

/// Selects an exact funding ID or peerless discovery by witnessed agreement terms.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
#[must_use]
pub enum FinalizedWitnessedFundingObservationTarget {
    /// Require the one exact witnessed funding transaction identity.
    Exact {
        /// Exact completed witnessed funding transaction ID.
        funding_transaction_id: TransactionId,
    },
    /// Discover the unique canonical funding transaction from the signed terms.
    DiscoverByTerms,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExactFinalizedWitnessedFundingObservationTargetWire {
    mode: ExactMode,
    funding_transaction_id: TransactionId,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DiscoverFinalizedWitnessedFundingObservationTargetWire {
    mode: DiscoverByTermsMode,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum FinalizedWitnessedFundingObservationTargetWire {
    Exact(ExactFinalizedWitnessedFundingObservationTargetWire),
    DiscoverByTerms(DiscoverFinalizedWitnessedFundingObservationTargetWire),
}

impl<'de> Deserialize<'de> for FinalizedWitnessedFundingObservationTarget {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        match FinalizedWitnessedFundingObservationTargetWire::deserialize(deserializer)? {
            FinalizedWitnessedFundingObservationTargetWire::Exact(wire) => {
                let ExactMode::Exact = wire.mode;
                Ok(Self::Exact {
                    funding_transaction_id: wire.funding_transaction_id,
                })
            }
            FinalizedWitnessedFundingObservationTargetWire::DiscoverByTerms(wire) => {
                let DiscoverByTermsMode::DiscoverByTerms = wire.mode;
                Ok(Self::DiscoverByTerms)
            }
        }
    }
}

/// Requests proof that one witnessed funding transaction occurs in a finalized window.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct ObserveFinalizedWitnessedFundingRequest {
    /// Version, run, request, and destination-role binding.
    pub context: MessageContext,
    /// Expected pinned LEZ runtime identity.
    pub runtime: RuntimeDescriptor,
    /// Complete witnessed agreement terms, including aggregate claim authority.
    pub terms: WitnessedNativeEscrowTerms,
    /// Exact-ID lookup or peerless canonical discovery.
    pub target: FinalizedWitnessedFundingObservationTarget,
    /// Inclusive bounded range that must be entirely finalized and scanned.
    pub window: DiscoveryWindow,
}

impl ObserveFinalizedWitnessedFundingRequest {
    /// Creates one exact, bounded finalized witnessed-funding observation request.
    pub const fn new(
        context: MessageContext,
        runtime: RuntimeDescriptor,
        terms: WitnessedNativeEscrowTerms,
        funding_transaction_id: TransactionId,
        window: DiscoveryWindow,
    ) -> Self {
        Self {
            context,
            runtime,
            terms,
            target: FinalizedWitnessedFundingObservationTarget::Exact {
                funding_transaction_id,
            },
            window,
        }
    }

    /// Creates one bounded terms-based peerless discovery request.
    pub const fn discover_by_terms(
        context: MessageContext,
        runtime: RuntimeDescriptor,
        terms: WitnessedNativeEscrowTerms,
        window: DiscoveryWindow,
    ) -> Self {
        Self {
            context,
            runtime,
            terms,
            target: FinalizedWitnessedFundingObservationTarget::DiscoverByTerms,
            window,
        }
    }
}

/// Complete exact facts proving one witnessed funding effect in a finalized block.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct FinalizedWitnessedFundingFacts {
    /// Canonical transaction bytes, hash, depositor signer, and block position.
    pub transaction: ObservedTransactionFacts,
    /// Exact decoded `FundNative` program, accounts, and swap identifier.
    pub instruction: NativeFundInstructionFacts,
    /// Identity and consensus timestamp of the containing finalized block.
    pub containing_block: FinalizedBlockIdentity,
    /// Funded witnessed metadata read at the exact containing finalized block.
    pub metadata: WitnessedEscrowMetadataFacts,
    /// Funded native custody read at the exact containing finalized block.
    pub custody: NativeCustodyFacts,
}

impl FinalizedWitnessedFundingFacts {
    /// Creates one complete finalized witnessed-funding proof bundle.
    pub const fn new(
        transaction: ObservedTransactionFacts,
        instruction: NativeFundInstructionFacts,
        containing_block: FinalizedBlockIdentity,
        metadata: WitnessedEscrowMetadataFacts,
        custody: NativeCustodyFacts,
    ) -> Self {
        Self {
            transaction,
            instruction,
            containing_block,
            metadata,
            custody,
        }
    }
}

/// Returns one exact witnessed funding effect only after its window is finalized.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct ObserveFinalizedWitnessedFundingResult {
    /// Echoed request context.
    pub context: MessageContext,
    /// Stable finalized indexer tip that completely covers the requested window.
    pub finalized_tip: ChainTip,
    /// Exact finalized witnessed funding facts.
    pub funding: FinalizedWitnessedFundingFacts,
}

impl ObserveFinalizedWitnessedFundingResult {
    /// Creates one exact finalized witnessed-funding result.
    pub const fn new(
        context: MessageContext,
        finalized_tip: ChainTip,
        funding: FinalizedWitnessedFundingFacts,
    ) -> Self {
        Self {
            context,
            finalized_tip,
            funding,
        }
    }
}

/// Exact outcome of one completely validated finalized witnessed-funding scan.
///
/// `Absent` is affirmative only when the enclosing result carries the complete
/// authorized window and stable finalized clock. A strict-prefix miss is
/// `Uncertain`; transport, unavailable history, malformed evidence, and moving
/// scanned-end failures cannot inhabit this enum.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
#[must_use]
pub enum FinalizedWitnessedFundingScanOutcome {
    /// The canonical finalized scan contained one exact validated funding effect.
    Found {
        /// Complete exact finalized funding facts.
        funding: Box<FinalizedWitnessedFundingFacts>,
    },
    /// The complete stable finalized scan contained no matching funding effect.
    Absent {},
    /// The available stable finalized prefix contained no exact funding effect.
    Uncertain {},
}

/// Result of the additive v1 witnessed-funding classifier.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct ClassifyFinalizedWitnessedFundingResult {
    /// Echoed request context.
    pub context: MessageContext,
    /// Stable finalized indexer clock completely covering `scanned_window`.
    pub finalized_clock: ChainClock,
    /// Exact same-start finalized prefix completely scanned inside the authorized request window.
    pub scanned_window: DiscoveryWindow,
    /// Exact funding evidence, full-window absence, or strict-prefix uncertainty.
    pub outcome: FinalizedWitnessedFundingScanOutcome,
}

impl ClassifyFinalizedWitnessedFundingResult {
    /// Creates exact found evidence for a completely scanned stable window.
    pub fn found(
        context: MessageContext,
        finalized_clock: ChainClock,
        scanned_window: DiscoveryWindow,
        funding: FinalizedWitnessedFundingFacts,
    ) -> Self {
        Self {
            context,
            finalized_clock,
            scanned_window,
            outcome: FinalizedWitnessedFundingScanOutcome::Found {
                funding: Box::new(funding),
            },
        }
    }

    /// Creates affirmative absence evidence for a completely scanned stable window.
    pub const fn absent(
        context: MessageContext,
        finalized_clock: ChainClock,
        scanned_window: DiscoveryWindow,
    ) -> Self {
        Self {
            context,
            finalized_clock,
            scanned_window,
            outcome: FinalizedWitnessedFundingScanOutcome::Absent {},
        }
    }

    /// Creates conservative uncertainty for a completely scanned strict prefix.
    pub const fn uncertain(
        context: MessageContext,
        finalized_clock: ChainClock,
        scanned_window: DiscoveryWindow,
    ) -> Self {
        Self {
            context,
            finalized_clock,
            scanned_window,
            outcome: FinalizedWitnessedFundingScanOutcome::Uncertain {},
        }
    }
}

/// Selects an exact completed claim ID or peerless discovery by agreement terms.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
#[must_use]
pub enum FinalizedWitnessedClaimObservationTarget {
    /// Require the one exact completed public-transaction identity.
    Exact {
        /// Exact completed witnessed-claim transaction ID.
        claim_transaction_id: TransactionId,
    },
    /// Discover the unique canonical claim from the signed terms and transcript.
    DiscoverByTerms,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExactFinalizedWitnessedClaimObservationTargetWire {
    mode: ExactMode,
    claim_transaction_id: TransactionId,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DiscoverFinalizedWitnessedClaimObservationTargetWire {
    mode: DiscoverByTermsMode,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum FinalizedWitnessedClaimObservationTargetWire {
    Exact(ExactFinalizedWitnessedClaimObservationTargetWire),
    DiscoverByTerms(DiscoverFinalizedWitnessedClaimObservationTargetWire),
}

impl<'de> Deserialize<'de> for FinalizedWitnessedClaimObservationTarget {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        match FinalizedWitnessedClaimObservationTargetWire::deserialize(deserializer)? {
            FinalizedWitnessedClaimObservationTargetWire::Exact(wire) => {
                let ExactMode::Exact = wire.mode;
                Ok(Self::Exact {
                    claim_transaction_id: wire.claim_transaction_id,
                })
            }
            FinalizedWitnessedClaimObservationTargetWire::DiscoverByTerms(wire) => {
                let DiscoverByTermsMode::DiscoverByTerms = wire.mode;
                Ok(Self::DiscoverByTerms)
            }
        }
    }
}

/// Requests proof that one witnessed claim occurs exactly once in a finalized window.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct ObserveFinalizedWitnessedClaimRequest {
    /// Version, run, request, and destination-role binding.
    pub context: MessageContext,
    /// Expected LEZ v0.4.0 runtime identity.
    pub runtime: RuntimeDescriptor,
    /// Complete agreement, including claimant destination and aggregate authority.
    pub terms: WitnessedNativeEscrowTerms,
    /// Exact unsigned message that the aggregate authority signed.
    pub claim: PreparedWitnessedClaim,
    /// Exact-ID lookup or peerless canonical discovery.
    pub target: FinalizedWitnessedClaimObservationTarget,
    /// Inclusive bounded range that must be entirely finalized and scanned.
    pub window: DiscoveryWindow,
}

impl ObserveFinalizedWitnessedClaimRequest {
    /// Creates one exact, bounded finalized witnessed-claim observation request.
    pub const fn new(
        context: MessageContext,
        runtime: RuntimeDescriptor,
        terms: WitnessedNativeEscrowTerms,
        claim: PreparedWitnessedClaim,
        claim_transaction_id: TransactionId,
        window: DiscoveryWindow,
    ) -> Self {
        Self {
            context,
            runtime,
            terms,
            claim,
            target: FinalizedWitnessedClaimObservationTarget::Exact {
                claim_transaction_id,
            },
            window,
        }
    }

    /// Creates a peerless terms-and-transcript discovery request.
    pub const fn discover_by_terms(
        context: MessageContext,
        runtime: RuntimeDescriptor,
        terms: WitnessedNativeEscrowTerms,
        claim: PreparedWitnessedClaim,
        window: DiscoveryWindow,
    ) -> Self {
        Self {
            context,
            runtime,
            terms,
            claim,
            target: FinalizedWitnessedClaimObservationTarget::DiscoverByTerms,
            window,
        }
    }
}

/// Exact decoded message and role bindings for `ClaimNativeWitnessed`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct WitnessedClaimInstructionFacts {
    /// Escrow program account id the message is sent to.
    pub program_id: Hex32,
    /// Role-ordered `[metadata, custody, claimant_destination, aggregate_authority]`;
    /// the first two entries are both the escrow account id.
    pub ordered_account_ids: AccountIds,
    /// Swap identifier encoded by `ClaimNativeWitnessed`.
    pub swap_id: Hex32,
    /// Fixed asset destination that does not supply the claim signature.
    pub claimant_account_id: Hex32,
    /// Sole public account whose aggregate key supplies the claim signature.
    pub aggregate_authority_account_id: Hex32,
    /// Unsigned message and signed value recovered from the found transaction.
    pub claim: PreparedWitnessedClaim,
}

impl WitnessedClaimInstructionFacts {
    /// Creates exact decoded witnessed-claim instruction and transcript facts.
    pub const fn new(
        program_id: Hex32,
        ordered_account_ids: AccountIds,
        swap_id: Hex32,
        claimant_account_id: Hex32,
        aggregate_authority_account_id: Hex32,
        claim: PreparedWitnessedClaim,
    ) -> Self {
        Self {
            program_id,
            ordered_account_ids,
            swap_id,
            claimant_account_id,
            aggregate_authority_account_id,
            claim,
        }
    }
}

/// Explicit identity of the containing finalized indexer block.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct FinalizedBlockIdentity {
    /// Numeric indexer `BlockId` used for the by-ID lookup.
    pub block_id: u64,
    /// Exact block hash used for the independent by-hash lookup.
    pub block_hash: Hex32,
    /// Consensus-visible timestamp committed by that block.
    pub timestamp_ms: u64,
}

impl FinalizedBlockIdentity {
    /// Creates one explicit finalized containing-block identity.
    pub const fn new(block_id: u64, block_hash: Hex32, timestamp_ms: u64) -> Self {
        Self {
            block_id,
            block_hash,
            timestamp_ms,
        }
    }
}

/// Complete exact facts proving one witnessed claim in a finalized indexer block.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct FinalizedWitnessedClaimFacts {
    /// Canonical transaction bytes, hash, signer identity, and block position.
    pub transaction: ObservedTransactionFacts,
    /// Exact decoded claim message, instruction, destination, and authority facts.
    pub instruction: WitnessedClaimInstructionFacts,
    /// The only signature/witness in the canonical public transaction.
    pub aggregate_signature: AggregateBip340Signature,
    /// Identity and consensus timestamp of the containing finalized block.
    pub containing_block: FinalizedBlockIdentity,
    /// Terminal escrow metadata read at the exact containing finalized block.
    pub metadata: WitnessedEscrowMetadataFacts,
    /// Empty native custody read at the exact containing finalized block.
    pub custody: NativeCustodyFacts,
}

impl FinalizedWitnessedClaimFacts {
    /// Creates one complete finalized witnessed-claim proof bundle.
    pub const fn new(
        transaction: ObservedTransactionFacts,
        instruction: WitnessedClaimInstructionFacts,
        aggregate_signature: AggregateBip340Signature,
        containing_block: FinalizedBlockIdentity,
        metadata: WitnessedEscrowMetadataFacts,
        custody: NativeCustodyFacts,
    ) -> Self {
        Self {
            transaction,
            instruction,
            aggregate_signature,
            containing_block,
            metadata,
            custody,
        }
    }
}

/// Returns one exact witnessed claim only after the whole requested window is finalized.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct ObserveFinalizedWitnessedClaimResult {
    /// Echoed request context.
    pub context: MessageContext,
    /// Stable finalized indexer tip that completely covers the requested window.
    pub finalized_tip: ChainTip,
    /// Exact finalized claim facts; absence and pending states are errors.
    pub claim: FinalizedWitnessedClaimFacts,
}

impl ObserveFinalizedWitnessedClaimResult {
    /// Creates one exact finalized witnessed-claim result.
    pub const fn new(
        context: MessageContext,
        finalized_tip: ChainTip,
        claim: FinalizedWitnessedClaimFacts,
    ) -> Self {
        Self {
            context,
            finalized_tip,
            claim,
        }
    }
}

/// Exact outcome of one completely validated finalized witnessed-claim scan.
///
/// `NotFound` is affirmative only when the enclosing result carries the complete
/// authorized window and stable finalized tip. A strict-prefix miss is
/// `Uncertain`; node, history, finality, or tip-stability failures remain protocol
/// errors and cannot inhabit this enum.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
#[must_use]
pub enum FinalizedWitnessedClaimScanOutcome {
    /// The canonical finalized scan contained the one exact validated claim.
    PresentExact {
        /// Complete exact finalized claim facts.
        claim: Box<FinalizedWitnessedClaimFacts>,
    },
    /// The complete stable finalized scan contained no matching claim.
    NotFound,
    /// The available stable finalized prefix contained no exact claim.
    Uncertain {},
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum PresentExactStatus {
    PresentExact,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum NotFoundStatus {
    NotFound,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum UncertainStatus {
    Uncertain,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PresentExactWitnessedClaimScanOutcomeWire {
    status: PresentExactStatus,
    claim: Box<FinalizedWitnessedClaimFacts>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NotFoundWitnessedClaimScanOutcomeWire {
    status: NotFoundStatus,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UncertainWitnessedClaimScanOutcomeWire {
    status: UncertainStatus,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum FinalizedWitnessedClaimScanOutcomeWire {
    PresentExact(PresentExactWitnessedClaimScanOutcomeWire),
    NotFound(NotFoundWitnessedClaimScanOutcomeWire),
    Uncertain(UncertainWitnessedClaimScanOutcomeWire),
}

impl<'de> Deserialize<'de> for FinalizedWitnessedClaimScanOutcome {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        match FinalizedWitnessedClaimScanOutcomeWire::deserialize(deserializer)? {
            FinalizedWitnessedClaimScanOutcomeWire::PresentExact(wire) => {
                let PresentExactStatus::PresentExact = wire.status;
                Ok(Self::PresentExact { claim: wire.claim })
            }
            FinalizedWitnessedClaimScanOutcomeWire::NotFound(wire) => {
                let NotFoundStatus::NotFound = wire.status;
                Ok(Self::NotFound)
            }
            FinalizedWitnessedClaimScanOutcomeWire::Uncertain(wire) => {
                let UncertainStatus::Uncertain = wire.status;
                Ok(Self::Uncertain {})
            }
        }
    }
}

/// Result of the additive v1 exact witnessed-claim presence classifier.
///
/// Unlike [`ObserveFinalizedWitnessedClaimResult`], this type can prove absence.
/// The echoed window prevents a stale funding-era range from being silently
/// substituted for the fresh bounded range selected by the caller.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct ClassifyFinalizedWitnessedClaimResult {
    /// Echoed request context.
    pub context: MessageContext,
    /// Stable finalized indexer tip that completely covers `scanned_window`.
    pub finalized_tip: ChainTip,
    /// Exact inclusive bounded range that was completely scanned.
    pub scanned_window: DiscoveryWindow,
    /// Exact presence, full-window absence, or strict-prefix uncertainty.
    pub outcome: FinalizedWitnessedClaimScanOutcome,
}

impl ClassifyFinalizedWitnessedClaimResult {
    /// Creates exact present evidence for a completely scanned stable window.
    pub fn present_exact(
        context: MessageContext,
        finalized_tip: ChainTip,
        scanned_window: DiscoveryWindow,
        claim: FinalizedWitnessedClaimFacts,
    ) -> Self {
        Self {
            context,
            finalized_tip,
            scanned_window,
            outcome: FinalizedWitnessedClaimScanOutcome::PresentExact {
                claim: Box::new(claim),
            },
        }
    }

    /// Creates definitive absence evidence for a completely scanned stable window.
    pub const fn not_found(
        context: MessageContext,
        finalized_tip: ChainTip,
        scanned_window: DiscoveryWindow,
    ) -> Self {
        Self {
            context,
            finalized_tip,
            scanned_window,
            outcome: FinalizedWitnessedClaimScanOutcome::NotFound,
        }
    }

    /// Creates conservative uncertainty for a completely scanned strict prefix.
    pub const fn uncertain(
        context: MessageContext,
        finalized_tip: ChainTip,
        scanned_window: DiscoveryWindow,
    ) -> Self {
        Self {
            context,
            finalized_tip,
            scanned_window,
            outcome: FinalizedWitnessedClaimScanOutcome::Uncertain {},
        }
    }
}

/// Selects an owned exact claim ID or counterparty discovery by signed terms.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
#[must_use]
pub enum RevealingClaimObservationTarget {
    /// Observe the actor's exact persisted claim ID.
    Exact {
        /// Exact revealing claim transaction ID.
        claim_transaction_id: TransactionId,
    },
    /// Discover a counterparty claim in one explicitly bounded canonical window.
    DiscoverByTerms {
        /// Inclusive bounded scan range that must be fully covered before absence.
        window: DiscoveryWindow,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExactRevealingClaimObservationTargetWire {
    mode: ExactMode,
    claim_transaction_id: TransactionId,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RevealingClaimObservationTargetWire {
    Exact(ExactRevealingClaimObservationTargetWire),
    DiscoverByTerms(DiscoverByTermsObservationTargetWire),
}

impl<'de> Deserialize<'de> for RevealingClaimObservationTarget {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        match RevealingClaimObservationTargetWire::deserialize(deserializer)? {
            RevealingClaimObservationTargetWire::Exact(wire) => {
                let ExactMode::Exact = wire.mode;
                Ok(Self::Exact {
                    claim_transaction_id: wire.claim_transaction_id,
                })
            }
            RevealingClaimObservationTargetWire::DiscoverByTerms(wire) => {
                let DiscoverByTermsMode::DiscoverByTerms = wire.mode;
                Ok(Self::DiscoverByTerms {
                    window: wire.window,
                })
            }
        }
    }
}

/// Requests primitive observations for a revealing claim.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct ObserveRevealingClaimRequest {
    /// Version, isolation, correlation, and role fields.
    pub context: MessageContext,
    /// Expected runtime identity.
    pub runtime: RuntimeDescriptor,
    /// Expected native escrow values.
    pub terms: NativeEscrowTerms,
    /// Exact-ID lookup or terms-based counterparty discovery.
    pub target: RevealingClaimObservationTarget,
}

impl ObserveRevealingClaimRequest {
    /// Creates a revealing claim observation request.
    pub const fn new(
        context: MessageContext,
        runtime: RuntimeDescriptor,
        terms: NativeEscrowTerms,
        target: RevealingClaimObservationTarget,
    ) -> Self {
        Self {
            context,
            runtime,
            terms,
            target,
        }
    }
}

/// Primitive decoded claim instruction fields.
#[derive(Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct NativeClaimInstructionFacts {
    /// Escrow program account id the message is sent to.
    pub program_id: Hex32,
    /// Role-ordered `[metadata, custody, claimant]`; the first two entries
    /// are both the escrow account id.
    pub ordered_account_ids: AccountIds,
    /// Swap identifier encoded by `ClaimNative`.
    pub swap_id: Hex32,
    /// Publicly revealed preimage, still redacted from Debug output.
    pub preimage: RevealingPreimage,
}

impl NativeClaimInstructionFacts {
    /// Creates primitive claim instruction facts.
    pub const fn new(
        program_id: Hex32,
        ordered_account_ids: AccountIds,
        swap_id: Hex32,
        preimage: RevealingPreimage,
    ) -> Self {
        Self {
            program_id,
            ordered_account_ids,
            swap_id,
            preimage,
        }
    }
}

/// Complete primitive facts for a found revealing claim transaction.
#[derive(Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct RevealingClaimFoundFacts {
    /// Primitive transaction and placement facts.
    pub transaction: ObservedTransactionFacts,
    /// Primitive decoded claim instruction fields.
    pub instruction: NativeClaimInstructionFacts,
    /// Primitive decoded terminal metadata fields.
    pub metadata: EscrowMetadataFacts,
    /// Primitive terminal custody account fields.
    pub custody: NativeCustodyFacts,
}

impl RevealingClaimFoundFacts {
    /// Creates complete found revealing claim facts.
    pub const fn new(
        transaction: ObservedTransactionFacts,
        instruction: NativeClaimInstructionFacts,
        metadata: EscrowMetadataFacts,
        custody: NativeCustodyFacts,
    ) -> Self {
        Self {
            transaction,
            instruction,
            metadata,
            custody,
        }
    }
}

/// Revealing claim lookup result without claiming finality or absence prematurely.
#[derive(Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "status", content = "facts", rename_all = "snake_case")]
#[must_use]
pub enum RevealingClaimObservation {
    /// Stable tips fully covered the declared window, or a durable ledger proves never submitted.
    Absent,
    /// Upstream cannot distinguish pending from absent, including an exact-ID canonical miss.
    UnknownOrPending,
    /// The sidecar found and decoded one revealing claim transaction.
    Found(Box<RevealingClaimFoundFacts>),
}

impl RevealingClaimObservation {
    /// Wraps complete found claim facts without inflating absent results.
    pub fn found(facts: RevealingClaimFoundFacts) -> Self {
        Self::Found(Box::new(facts))
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RevealingClaimObservationWire {
    Absent(AbsentObservationWire),
    UnknownOrPending(UnknownOrPendingObservationWire),
    Found(Box<FoundObservationWire<RevealingClaimFoundFacts>>),
}

impl<'de> Deserialize<'de> for RevealingClaimObservation {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        match RevealingClaimObservationWire::deserialize(deserializer)? {
            RevealingClaimObservationWire::Absent(wire) => {
                let AbsentStatus::Absent = wire.status;
                Ok(Self::Absent)
            }
            RevealingClaimObservationWire::UnknownOrPending(wire) => {
                let UnknownOrPendingStatus::UnknownOrPending = wire.status;
                Ok(Self::UnknownOrPending)
            }
            RevealingClaimObservationWire::Found(wire) => {
                let FoundStatus::Found = wire.status;
                Ok(Self::found(wire.facts))
            }
        }
    }
}

/// Primitive revealing claim observations bracketed by node tips.
#[derive(Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct ObserveRevealingClaimResult {
    /// Echoed request context.
    pub context: MessageContext,
    /// Tip immediately before the node reads.
    pub tip_before: ChainTip,
    /// Explicit claim lookup state and any complete found facts.
    pub claim: RevealingClaimObservation,
    /// Tip immediately after all node reads.
    pub tip_after: ChainTip,
}

impl ObserveRevealingClaimResult {
    /// Creates primitive revealing claim observation facts.
    pub const fn new(
        context: MessageContext,
        tip_before: ChainTip,
        claim: RevealingClaimObservation,
        tip_after: ChainTip,
    ) -> Self {
        Self {
            context,
            tip_before,
            claim,
            tip_after,
        }
    }
}

/// Requests byte-exact submission of a previously persisted transaction.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct SubmitTransactionRequest {
    /// Version, isolation, correlation, and role fields.
    pub context: MessageContext,
    /// Expected runtime identity.
    pub runtime: RuntimeDescriptor,
    /// Exact expected ID and `lee::PublicTransaction` bytes to submit unchanged.
    pub transaction: PreparedTransaction,
}

impl SubmitTransactionRequest {
    /// Creates a byte-exact submission request.
    pub const fn new(
        context: MessageContext,
        runtime: RuntimeDescriptor,
        transaction: PreparedTransaction,
    ) -> Self {
        Self {
            context,
            runtime,
            transaction,
        }
    }
}

/// Primitive successful submission outcomes.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
#[must_use]
pub enum SubmissionOutcome {
    /// The node accepted the exact transaction.
    Accepted,
    /// The node already knew the exact transaction ID.
    AlreadyKnown,
    /// Nothing was submitted: the exact bytes carry a signer nonce the account
    /// has already passed (another transaction of the same signer took it
    /// first, as concurrent swaps do) and the transaction is not included. The
    /// plan is remade at the live nonce through
    /// [`SupersedeNativeEscrowPrepareRequest`]; the bytes are never rebroadcast.
    Superseded {
        /// Signer nonce decoded from the exact bytes.
        planned_nonce: u128,
        /// Signer nonce the account reports now.
        live_nonce: u128,
    },
}

/// Successful byte-exact submission result.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct SubmitTransactionResult {
    /// Echoed request context.
    pub context: MessageContext,
    /// ID recomputed from the decoded bytes and confirmed by the node.
    pub transaction_id: TransactionId,
    /// Primitive node submission outcome.
    pub outcome: SubmissionOutcome,
}

impl SubmitTransactionResult {
    /// Creates a successful submission result.
    pub const fn new(
        context: MessageContext,
        transaction_id: TransactionId,
        outcome: SubmissionOutcome,
    ) -> Self {
        Self {
            context,
            transaction_id,
            outcome,
        }
    }
}

/// Typed bounded failure reply shared by all protocol operations.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct ProtocolErrorReply {
    /// Echoed request context.
    pub context: MessageContext,
    /// Stable machine-readable error category.
    pub code: ErrorCode,
    /// Bounded human-readable detail.
    pub message: ErrorMessage,
}

impl ProtocolErrorReply {
    /// Creates a bounded typed failure reply.
    pub const fn new(context: MessageContext, code: ErrorCode, message: ErrorMessage) -> Self {
        Self {
            context,
            code,
            message,
        }
    }
}

/// Asset-specific transaction step in one additive v2 witnessed escrow plan.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
#[must_use]
pub enum WitnessedAssetPrepareStepV2 {
    /// `InitializeNativeWitnessed` or `InitializeTokenWitnessed`.
    InitializeWitnessed,
    /// Permissionless creation of exact `ATA(metadata, definition)` custody.
    CreateCustodyAta,
    /// `FundNative` or `FundToken` under depositor authority.
    Fund,
}

/// One exact prepared transaction in an asset-specific ordered plan.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct WitnessedAssetPreparedEffectV2 {
    /// Required semantic position in the plan.
    pub step: WitnessedAssetPrepareStepV2,
    /// Exact official transaction identity and bytes.
    pub transaction: PreparedTransaction,
}

impl WitnessedAssetPreparedEffectV2 {
    /// Creates one exact prepared effect.
    pub const fn new(step: WitnessedAssetPrepareStepV2, transaction: PreparedTransaction) -> Self {
        Self { step, transaction }
    }
}

/// Requests one complete ordered native or custom-token witnessed escrow plan.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct PrepareWitnessedAssetEscrowV2Request {
    /// Version, isolation, correlation, and depositor-role fields.
    pub context: MessageContext,
    /// Expected LEZ v0.4.0 runtime identity.
    pub runtime: RuntimeDescriptor,
    /// Explicit v2 native-or-token terms.
    pub terms: WitnessedLezAssetTermsV2,
}

impl PrepareWitnessedAssetEscrowV2Request {
    /// Creates one additive v2 witnessed-asset preparation request.
    pub const fn new(
        context: MessageContext,
        runtime: RuntimeDescriptor,
        terms: WitnessedLezAssetTermsV2,
    ) -> Self {
        Self {
            context,
            runtime,
            terms,
        }
    }
}

/// Exact ordered native or custom-token witnessed escrow preparation.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct PrepareWitnessedAssetEscrowV2Result {
    /// Echoed request context.
    pub context: MessageContext,
    /// Exact asset terms used to prepare every transaction.
    pub terms: WitnessedLezAssetTermsV2,
    /// Native `[initialize, fund]` or token `[initialize, create_custody_ata, fund]`.
    pub effects: Vec<WitnessedAssetPreparedEffectV2>,
}

impl PrepareWitnessedAssetEscrowV2Result {
    /// Validates and creates one complete ordered preparation result.
    ///
    /// # Errors
    ///
    /// Rejects missing, extra, duplicated, or reordered asset-specific effects.
    pub fn new(
        context: MessageContext,
        terms: WitnessedLezAssetTermsV2,
        effects: Vec<WitnessedAssetPreparedEffectV2>,
    ) -> Result<Self, ProtocolValueError> {
        validate_prepare_steps(&terms, effects.iter().map(|effect| effect.step))?;
        Ok(Self {
            context,
            terms,
            effects,
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PrepareWitnessedAssetEscrowV2ResultWire {
    context: MessageContext,
    terms: WitnessedLezAssetTermsV2,
    effects: Vec<WitnessedAssetPreparedEffectV2>,
}

impl<'de> Deserialize<'de> for PrepareWitnessedAssetEscrowV2Result {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let wire = PrepareWitnessedAssetEscrowV2ResultWire::deserialize(deserializer)?;
        Self::new(wire.context, wire.terms, wire.effects).map_err(serde::de::Error::custom)
    }
}

/// Primitive custom-token holding facts returned by the official decoder.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct TokenHoldingFactsV2 {
    /// Exact ATA identity.
    pub account_id: Hex32,
    /// Node-reported Token program owner.
    pub owner_program_id: Hex32,
    /// Fungible definition decoded from the holding.
    pub token_definition_account_id: Hex32,
    /// Full-width decoded fungible balance.
    pub balance: NativeAmount,
}

impl TokenHoldingFactsV2 {
    /// Creates exact primitive custom-token holding facts.
    pub const fn new(
        account_id: Hex32,
        owner_program_id: Hex32,
        token_definition_account_id: Hex32,
        balance: u128,
    ) -> Self {
        Self {
            account_id,
            owner_program_id,
            token_definition_account_id,
            balance: NativeAmount::new(balance),
        }
    }
}

/// Native custody or custom-token ATA holding facts for additive v2 observations.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", content = "facts", rename_all = "snake_case")]
#[must_use]
pub enum WitnessedAssetCustodyFactsV2 {
    /// Native authenticated-transfer custody.
    Native(NativeCustodyFacts),
    /// Custom-token custody ATA holding.
    CustomToken(TokenHoldingFactsV2),
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum NativeCustodyKindV2 {
    Native,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum CustomTokenCustodyKindV2 {
    CustomToken,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NativeCustodyV2Wire {
    kind: NativeCustodyKindV2,
    facts: NativeCustodyFacts,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CustomTokenCustodyV2Wire {
    kind: CustomTokenCustodyKindV2,
    facts: TokenHoldingFactsV2,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum WitnessedAssetCustodyFactsV2Wire {
    Native(NativeCustodyV2Wire),
    CustomToken(CustomTokenCustodyV2Wire),
}

impl<'de> Deserialize<'de> for WitnessedAssetCustodyFactsV2 {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        match WitnessedAssetCustodyFactsV2Wire::deserialize(deserializer)? {
            WitnessedAssetCustodyFactsV2Wire::Native(wire) => {
                let NativeCustodyKindV2::Native = wire.kind;
                Ok(Self::Native(wire.facts))
            }
            WitnessedAssetCustodyFactsV2Wire::CustomToken(wire) => {
                let CustomTokenCustodyKindV2::CustomToken = wire.kind;
                Ok(Self::CustomToken(wire.facts))
            }
        }
    }
}

/// One observed transaction plus decoded top-level escrow instruction accounts.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct WitnessedAssetObservedPrepareEffectV2 {
    /// Expected semantic position in the asset-specific plan.
    pub step: WitnessedAssetPrepareStepV2,
    /// Canonical transaction bytes, ID, signers, and chain position.
    pub transaction: ObservedTransactionFacts,
    /// Escrow program targeted by the decoded instruction.
    pub program_id: Hex32,
    /// Exact decoded instruction account order.
    pub ordered_account_ids: AccountIds,
}

impl WitnessedAssetObservedPrepareEffectV2 {
    /// Creates one decoded observed preparation effect.
    pub const fn new(
        step: WitnessedAssetPrepareStepV2,
        transaction: ObservedTransactionFacts,
        program_id: Hex32,
        ordered_account_ids: AccountIds,
    ) -> Self {
        Self {
            step,
            transaction,
            program_id,
            ordered_account_ids,
        }
    }
}

/// Requests exact observation of one previously prepared witnessed-asset plan.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct ObserveWitnessedAssetEscrowV2Request {
    /// Version, isolation, correlation, and role fields.
    pub context: MessageContext,
    /// Expected LEZ v0.4.0 runtime identity.
    pub runtime: RuntimeDescriptor,
    /// Exact v2 native-or-token terms.
    pub terms: WitnessedLezAssetTermsV2,
    /// Exact prepared bytes/IDs in required asset-specific order.
    pub prepared_effects: Vec<WitnessedAssetPreparedEffectV2>,
    /// Inclusive bounded range to scan for every prepared effect.
    pub window: DiscoveryWindow,
}

impl ObserveWitnessedAssetEscrowV2Request {
    /// Validates and creates an exact prepared-plan observation request.
    ///
    /// # Errors
    ///
    /// Rejects a prepared transaction order inconsistent with the selected asset.
    pub fn new(
        context: MessageContext,
        runtime: RuntimeDescriptor,
        terms: WitnessedLezAssetTermsV2,
        prepared_effects: Vec<WitnessedAssetPreparedEffectV2>,
        window: DiscoveryWindow,
    ) -> Result<Self, ProtocolValueError> {
        validate_prepare_steps(&terms, prepared_effects.iter().map(|effect| effect.step))?;
        Ok(Self {
            context,
            runtime,
            terms,
            prepared_effects,
            window,
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ObserveWitnessedAssetEscrowV2RequestWire {
    context: MessageContext,
    runtime: RuntimeDescriptor,
    terms: WitnessedLezAssetTermsV2,
    prepared_effects: Vec<WitnessedAssetPreparedEffectV2>,
    window: DiscoveryWindow,
}

impl<'de> Deserialize<'de> for ObserveWitnessedAssetEscrowV2Request {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let wire = ObserveWitnessedAssetEscrowV2RequestWire::deserialize(deserializer)?;
        Self::new(
            wire.context,
            wire.runtime,
            wire.terms,
            wire.prepared_effects,
            wire.window,
        )
        .map_err(serde::de::Error::custom)
    }
}

/// Stable-tip exact observations for every required witnessed-asset preparation effect.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct ObserveWitnessedAssetEscrowV2Result {
    /// Echoed request context.
    pub context: MessageContext,
    /// Terms validated against instructions, metadata, and custody.
    pub terms: WitnessedLezAssetTermsV2,
    /// Tip immediately before the canonical reads.
    pub tip_before: ChainTip,
    /// Exact observed effects in required asset-specific order.
    pub effects: Vec<WitnessedAssetObservedPrepareEffectV2>,
    /// Funded metadata read at the stable bracketed tip.
    pub metadata: WitnessedEscrowMetadataFacts,
    /// Exact funded native custody or token holding.
    pub custody: WitnessedAssetCustodyFactsV2,
    /// Tip immediately after the canonical reads.
    pub tip_after: ChainTip,
}

impl ObserveWitnessedAssetEscrowV2Result {
    /// Validates exact funded state and instruction account order.
    ///
    /// # Errors
    ///
    /// Rejects definition, ATA, authority, program, metadata, custody, or order drift.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        context: MessageContext,
        terms: WitnessedLezAssetTermsV2,
        tip_before: ChainTip,
        effects: Vec<WitnessedAssetObservedPrepareEffectV2>,
        metadata: WitnessedEscrowMetadataFacts,
        custody: WitnessedAssetCustodyFactsV2,
        tip_after: ChainTip,
    ) -> Result<Self, ProtocolValueError> {
        validate_asset_state(
            &terms,
            &metadata,
            &custody,
            Some(EscrowState::Funded),
            Some(asset_amount(&terms)),
        )?;
        validate_observed_prepare_effects(&terms, &effects, &metadata)?;
        Ok(Self {
            context,
            terms,
            tip_before,
            effects,
            metadata,
            custody,
            tip_after,
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ObserveWitnessedAssetEscrowV2ResultWire {
    context: MessageContext,
    terms: WitnessedLezAssetTermsV2,
    tip_before: ChainTip,
    effects: Vec<WitnessedAssetObservedPrepareEffectV2>,
    metadata: WitnessedEscrowMetadataFacts,
    custody: WitnessedAssetCustodyFactsV2,
    tip_after: ChainTip,
}

impl<'de> Deserialize<'de> for ObserveWitnessedAssetEscrowV2Result {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let wire = ObserveWitnessedAssetEscrowV2ResultWire::deserialize(deserializer)?;
        Self::new(
            wire.context,
            wire.terms,
            wire.tip_before,
            wire.effects,
            wire.metadata,
            wire.custody,
            wire.tip_after,
        )
        .map_err(serde::de::Error::custom)
    }
}

/// Reserves one exact witnessed native-or-token claim transcript.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct PrepareWitnessedAssetClaimV2Request {
    /// Version, isolation, correlation, and destination-role fields.
    pub context: MessageContext,
    /// Expected LEZ v0.4.0 runtime identity.
    pub runtime: RuntimeDescriptor,
    /// Exact v2 native-or-token agreement terms.
    pub terms: WitnessedLezAssetTermsV2,
    /// Exact funding transaction whose escrow is being claimed.
    pub funding_transaction_id: TransactionId,
}

impl PrepareWitnessedAssetClaimV2Request {
    /// Creates one witnessed-asset claim reservation request.
    pub const fn new(
        context: MessageContext,
        runtime: RuntimeDescriptor,
        terms: WitnessedLezAssetTermsV2,
        funding_transaction_id: TransactionId,
    ) -> Self {
        Self {
            context,
            runtime,
            terms,
            funding_transaction_id,
        }
    }
}

/// Exact unsigned witnessed-asset claim transcript.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct PrepareWitnessedAssetClaimV2Result {
    /// Echoed request context.
    pub context: MessageContext,
    /// Exact terms bound to the reserved transcript.
    pub terms: WitnessedLezAssetTermsV2,
    /// Reserved immutable unsigned claim transcript.
    pub claim: PreparedWitnessedClaim,
}

impl PrepareWitnessedAssetClaimV2Result {
    /// Creates one witnessed-asset claim reservation result.
    pub const fn new(
        context: MessageContext,
        terms: WitnessedLezAssetTermsV2,
        claim: PreparedWitnessedClaim,
    ) -> Self {
        Self {
            context,
            terms,
            claim,
        }
    }
}

/// Completes one exact witnessed-asset claim transcript.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct CompleteWitnessedAssetClaimV2Request {
    /// Version, isolation, correlation, and destination-role fields.
    pub context: MessageContext,
    /// Expected LEZ v0.4.0 runtime identity.
    pub runtime: RuntimeDescriptor,
    /// Exact v2 native-or-token agreement terms.
    pub terms: WitnessedLezAssetTermsV2,
    /// Exact prepared transcript that was externally signed.
    pub claim: PreparedWitnessedClaim,
    /// Completed 64-byte aggregate BIP340 signature.
    pub aggregate_signature: AggregateBip340Signature,
}

impl CompleteWitnessedAssetClaimV2Request {
    /// Creates one witnessed-asset claim completion request.
    pub const fn new(
        context: MessageContext,
        runtime: RuntimeDescriptor,
        terms: WitnessedLezAssetTermsV2,
        claim: PreparedWitnessedClaim,
        aggregate_signature: AggregateBip340Signature,
    ) -> Self {
        Self {
            context,
            runtime,
            terms,
            claim,
            aggregate_signature,
        }
    }
}

/// Exact completed witnessed-asset public transaction.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct CompleteWitnessedAssetClaimV2Result {
    /// Echoed request context.
    pub context: MessageContext,
    /// Exact terms bound to the completed transaction.
    pub terms: WitnessedLezAssetTermsV2,
    /// Canonical signed public transaction prepared by the official sidecar.
    pub claim: PreparedTransaction,
}

impl CompleteWitnessedAssetClaimV2Result {
    /// Creates one completed witnessed-asset claim result.
    pub const fn new(
        context: MessageContext,
        terms: WitnessedLezAssetTermsV2,
        claim: PreparedTransaction,
    ) -> Self {
        Self {
            context,
            terms,
            claim,
        }
    }
}

/// Requests one exact finalized witnessed-asset claim observation.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct ObserveFinalizedWitnessedAssetClaimV2Request {
    /// Version, isolation, correlation, and destination-role fields.
    pub context: MessageContext,
    /// Expected LEZ v0.4.0 runtime identity.
    pub runtime: RuntimeDescriptor,
    /// Exact v2 native-or-token agreement terms.
    pub terms: WitnessedLezAssetTermsV2,
    /// Exact unsigned transcript completed by the observed transaction.
    pub claim: PreparedWitnessedClaim,
    /// Exact-ID lookup or peerless canonical discovery.
    pub target: FinalizedWitnessedClaimObservationTarget,
    /// Inclusive bounded range that must be entirely finalized and scanned.
    pub window: DiscoveryWindow,
}

impl ObserveFinalizedWitnessedAssetClaimV2Request {
    /// Creates one exact bounded witnessed-asset claim observation request.
    pub const fn new(
        context: MessageContext,
        runtime: RuntimeDescriptor,
        terms: WitnessedLezAssetTermsV2,
        claim: PreparedWitnessedClaim,
        claim_transaction_id: TransactionId,
        window: DiscoveryWindow,
    ) -> Self {
        Self {
            context,
            runtime,
            terms,
            claim,
            target: FinalizedWitnessedClaimObservationTarget::Exact {
                claim_transaction_id,
            },
            window,
        }
    }

    /// Creates one bounded terms-and-transcript discovery request.
    pub const fn discover_by_terms(
        context: MessageContext,
        runtime: RuntimeDescriptor,
        terms: WitnessedLezAssetTermsV2,
        claim: PreparedWitnessedClaim,
        window: DiscoveryWindow,
    ) -> Self {
        Self {
            context,
            runtime,
            terms,
            claim,
            target: FinalizedWitnessedClaimObservationTarget::DiscoverByTerms,
            window,
        }
    }
}

/// Exact decoded witnessed native-or-token claim instruction facts.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct WitnessedAssetClaimInstructionFactsV2 {
    /// Runtime escrow program targeted by the claim.
    pub program_id: Hex32,
    /// Exact native or custom-token claim account order.
    pub ordered_account_ids: AccountIds,
    /// Swap identifier encoded by the witnessed claim.
    pub swap_id: Hex32,
    /// Canonical unsigned message and hash recovered from the transaction.
    pub claim: PreparedWitnessedClaim,
}

impl WitnessedAssetClaimInstructionFactsV2 {
    /// Creates exact decoded witnessed-asset claim instruction facts.
    pub const fn new(
        program_id: Hex32,
        ordered_account_ids: AccountIds,
        swap_id: Hex32,
        claim: PreparedWitnessedClaim,
    ) -> Self {
        Self {
            program_id,
            ordered_account_ids,
            swap_id,
            claim,
        }
    }
}

/// Complete facts proving one witnessed native-or-token claim in a finalized block.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct FinalizedWitnessedAssetClaimFactsV2 {
    /// Canonical transaction bytes, hash, signer identity, and block position.
    pub transaction: ObservedTransactionFacts,
    /// Exact decoded program, account order, swap, and claim transcript.
    pub instruction: WitnessedAssetClaimInstructionFactsV2,
    /// The aggregate signature carried by the canonical public transaction.
    pub aggregate_signature: AggregateBip340Signature,
    /// Identity and consensus timestamp of the containing finalized block.
    pub containing_block: FinalizedBlockIdentity,
    /// Terminal metadata read at the containing finalized block.
    pub metadata: WitnessedEscrowMetadataFacts,
    /// Empty native custody or custom-token holding at that block.
    pub custody: WitnessedAssetCustodyFactsV2,
}

impl FinalizedWitnessedAssetClaimFactsV2 {
    /// Creates one complete finalized witnessed-asset claim proof bundle.
    pub const fn new(
        transaction: ObservedTransactionFacts,
        instruction: WitnessedAssetClaimInstructionFactsV2,
        aggregate_signature: AggregateBip340Signature,
        containing_block: FinalizedBlockIdentity,
        metadata: WitnessedEscrowMetadataFacts,
        custody: WitnessedAssetCustodyFactsV2,
    ) -> Self {
        Self {
            transaction,
            instruction,
            aggregate_signature,
            containing_block,
            metadata,
            custody,
        }
    }
}

/// Exact finalized witnessed-asset claim result with cross-field validation.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct ObserveFinalizedWitnessedAssetClaimV2Result {
    /// Echoed request context.
    pub context: MessageContext,
    /// Exact terms validated against claim, metadata, and custody facts.
    pub terms: WitnessedLezAssetTermsV2,
    /// Stable finalized tip that completely covers the requested window.
    pub finalized_tip: ChainTip,
    /// Exact finalized witnessed-asset claim proof bundle.
    pub claim: FinalizedWitnessedAssetClaimFactsV2,
}

impl ObserveFinalizedWitnessedAssetClaimV2Result {
    /// Validates and creates a finalized witnessed-asset claim result.
    ///
    /// # Errors
    ///
    /// Rejects definition, destination, authority, program, state, or order drift.
    pub fn new(
        context: MessageContext,
        terms: WitnessedLezAssetTermsV2,
        finalized_tip: ChainTip,
        claim: FinalizedWitnessedAssetClaimFactsV2,
    ) -> Result<Self, ProtocolValueError> {
        validate_asset_state(
            &terms,
            &claim.metadata,
            &claim.custody,
            Some(EscrowState::Claimed),
            Some(NativeAmount::new(0)),
        )?;
        validate_claim_facts(&terms, &claim.instruction, &claim.metadata)?;
        Ok(Self {
            context,
            terms,
            finalized_tip,
            claim,
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ObserveFinalizedWitnessedAssetClaimV2ResultWire {
    context: MessageContext,
    terms: WitnessedLezAssetTermsV2,
    finalized_tip: ChainTip,
    claim: FinalizedWitnessedAssetClaimFactsV2,
}

impl<'de> Deserialize<'de> for ObserveFinalizedWitnessedAssetClaimV2Result {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let wire = ObserveFinalizedWitnessedAssetClaimV2ResultWire::deserialize(deserializer)?;
        Self::new(wire.context, wire.terms, wire.finalized_tip, wire.claim)
            .map_err(serde::de::Error::custom)
    }
}

/// Requests one fixed-destination witnessed native-or-token refund transaction.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct PrepareWitnessedAssetRefundV2Request {
    /// Version, isolation, correlation, and depositor-role fields.
    pub context: MessageContext,
    /// Expected LEZ v0.4.0 runtime identity.
    pub runtime: RuntimeDescriptor,
    /// Exact v2 native-or-token agreement terms.
    pub terms: WitnessedLezAssetTermsV2,
}

impl PrepareWitnessedAssetRefundV2Request {
    /// Creates one witnessed-asset refund preparation request.
    pub const fn new(
        context: MessageContext,
        runtime: RuntimeDescriptor,
        terms: WitnessedLezAssetTermsV2,
    ) -> Self {
        Self {
            context,
            runtime,
            terms,
        }
    }
}

/// Exact fixed-destination witnessed-asset refund transaction.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct PrepareWitnessedAssetRefundV2Result {
    /// Echoed request context.
    pub context: MessageContext,
    /// Exact terms bound to the prepared transaction.
    pub terms: WitnessedLezAssetTermsV2,
    /// Canonical refund transaction prepared by the official sidecar.
    pub refund: PreparedTransaction,
}

impl PrepareWitnessedAssetRefundV2Result {
    /// Creates one witnessed-asset refund preparation result.
    pub const fn new(
        context: MessageContext,
        terms: WitnessedLezAssetTermsV2,
        refund: PreparedTransaction,
    ) -> Self {
        Self {
            context,
            terms,
            refund,
        }
    }
}

/// Requests canonical witnessed-asset state and an optional refund observation.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct ObserveWitnessedAssetRefundV2Request {
    /// Version, isolation, correlation, and role fields.
    pub context: MessageContext,
    /// Expected LEZ v0.4.0 runtime identity.
    pub runtime: RuntimeDescriptor,
    /// Exact v2 native-or-token agreement terms.
    pub terms: WitnessedLezAssetTermsV2,
    /// Account-only, exact-ID, or terms-discovery observation mode.
    pub target: NativeRefundObservationTarget,
}

impl ObserveWitnessedAssetRefundV2Request {
    /// Creates one witnessed-asset refund observation request.
    pub const fn new(
        context: MessageContext,
        runtime: RuntimeDescriptor,
        terms: WitnessedLezAssetTermsV2,
        target: NativeRefundObservationTarget,
    ) -> Self {
        Self {
            context,
            runtime,
            terms,
            target,
        }
    }
}

/// Exact decoded witnessed native-or-token refund instruction facts.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct WitnessedAssetRefundInstructionFactsV2 {
    /// Runtime escrow program targeted by the refund.
    pub program_id: Hex32,
    /// Exact native or custom-token refund account order.
    pub ordered_account_ids: AccountIds,
    /// Swap identifier encoded by the refund instruction.
    pub swap_id: Hex32,
}

impl WitnessedAssetRefundInstructionFactsV2 {
    /// Creates exact decoded witnessed-asset refund instruction facts.
    pub const fn new(program_id: Hex32, ordered_account_ids: AccountIds, swap_id: Hex32) -> Self {
        Self {
            program_id,
            ordered_account_ids,
            swap_id,
        }
    }
}

/// Complete primitive facts for one found witnessed-asset refund transaction.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct WitnessedAssetRefundFoundFactsV2 {
    /// Canonical transaction bytes, ID, signers, and chain position.
    pub transaction: ObservedTransactionFacts,
    /// Exact decoded refund program, account order, and swap identity.
    pub instruction: WitnessedAssetRefundInstructionFactsV2,
}

impl WitnessedAssetRefundFoundFactsV2 {
    /// Creates one complete witnessed-asset refund fact bundle.
    pub const fn new(
        transaction: ObservedTransactionFacts,
        instruction: WitnessedAssetRefundInstructionFactsV2,
    ) -> Self {
        Self {
            transaction,
            instruction,
        }
    }
}

/// Witnessed-asset refund lookup without overstating absence or finality.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "status", content = "facts", rename_all = "snake_case")]
#[must_use]
pub enum WitnessedAssetRefundObservationV2 {
    /// Account state only was requested; no refund lookup occurred.
    NotRequested,
    /// Stable tips fully covered the caller's declared window.
    Absent,
    /// Upstream cannot distinguish pending from absent for the lookup.
    UnknownOrPending,
    /// The sidecar found and decoded one refund transaction.
    Found(Box<WitnessedAssetRefundFoundFactsV2>),
}

impl WitnessedAssetRefundObservationV2 {
    /// Wraps complete found facts without inflating absent results.
    pub fn found(facts: WitnessedAssetRefundFoundFactsV2) -> Self {
        Self::Found(Box::new(facts))
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum WitnessedAssetRefundObservationV2Wire {
    NotRequested(NotRequestedObservationWire),
    Absent(AbsentObservationWire),
    UnknownOrPending(UnknownOrPendingObservationWire),
    Found(Box<FoundObservationWire<WitnessedAssetRefundFoundFactsV2>>),
}

impl<'de> Deserialize<'de> for WitnessedAssetRefundObservationV2 {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        match WitnessedAssetRefundObservationV2Wire::deserialize(deserializer)? {
            WitnessedAssetRefundObservationV2Wire::NotRequested(wire) => {
                let NotRequestedStatus::NotRequested = wire.status;
                Ok(Self::NotRequested)
            }
            WitnessedAssetRefundObservationV2Wire::Absent(wire) => {
                let AbsentStatus::Absent = wire.status;
                Ok(Self::Absent)
            }
            WitnessedAssetRefundObservationV2Wire::UnknownOrPending(wire) => {
                let UnknownOrPendingStatus::UnknownOrPending = wire.status;
                Ok(Self::UnknownOrPending)
            }
            WitnessedAssetRefundObservationV2Wire::Found(wire) => {
                let FoundStatus::Found = wire.status;
                Ok(Self::found(wire.facts))
            }
        }
    }
}

/// Stable-clock witnessed-asset state and optional refund evidence.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct ObserveWitnessedAssetRefundV2Result {
    /// Echoed request context.
    pub context: MessageContext,
    /// Exact terms validated against metadata, custody, and refund facts.
    pub terms: WitnessedLezAssetTermsV2,
    /// Canonical clock immediately before account and transaction reads.
    pub clock_before: ChainClock,
    /// Current metadata read at the stable bracketed clock.
    pub metadata: WitnessedEscrowMetadataFacts,
    /// Current native custody or custom-token holding.
    pub custody: WitnessedAssetCustodyFactsV2,
    /// Explicit refund lookup state and any complete found facts.
    pub refund: WitnessedAssetRefundObservationV2,
    /// Canonical clock immediately after all node reads.
    pub clock_after: ChainClock,
}

impl ObserveWitnessedAssetRefundV2Result {
    /// Validates and creates one witnessed-asset refund observation result.
    ///
    /// # Errors
    ///
    /// Rejects definition, destination, program, state, or account-order drift.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        context: MessageContext,
        terms: WitnessedLezAssetTermsV2,
        clock_before: ChainClock,
        metadata: WitnessedEscrowMetadataFacts,
        custody: WitnessedAssetCustodyFactsV2,
        refund: WitnessedAssetRefundObservationV2,
        clock_after: ChainClock,
    ) -> Result<Self, ProtocolValueError> {
        let found = matches!(refund, WitnessedAssetRefundObservationV2::Found(_));
        validate_asset_state(
            &terms,
            &metadata,
            &custody,
            found.then_some(EscrowState::Refunded),
            found.then_some(NativeAmount::new(0)),
        )?;
        if let WitnessedAssetRefundObservationV2::Found(facts) = &refund {
            validate_refund_facts(&terms, &facts.instruction, &metadata)?;
        }
        Ok(Self {
            context,
            terms,
            clock_before,
            metadata,
            custody,
            refund,
            clock_after,
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ObserveWitnessedAssetRefundV2ResultWire {
    context: MessageContext,
    terms: WitnessedLezAssetTermsV2,
    clock_before: ChainClock,
    metadata: WitnessedEscrowMetadataFacts,
    custody: WitnessedAssetCustodyFactsV2,
    refund: WitnessedAssetRefundObservationV2,
    clock_after: ChainClock,
}

impl<'de> Deserialize<'de> for ObserveWitnessedAssetRefundV2Result {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let wire = ObserveWitnessedAssetRefundV2ResultWire::deserialize(deserializer)?;
        Self::new(
            wire.context,
            wire.terms,
            wire.clock_before,
            wire.metadata,
            wire.custody,
            wire.refund,
            wire.clock_after,
        )
        .map_err(serde::de::Error::custom)
    }
}

fn validate_prepare_steps(
    terms: &WitnessedLezAssetTermsV2,
    actual: impl Iterator<Item = WitnessedAssetPrepareStepV2>,
) -> Result<(), ProtocolValueError> {
    const NATIVE: [WitnessedAssetPrepareStepV2; 2] = [
        WitnessedAssetPrepareStepV2::InitializeWitnessed,
        WitnessedAssetPrepareStepV2::Fund,
    ];
    const TOKEN: [WitnessedAssetPrepareStepV2; 3] = [
        WitnessedAssetPrepareStepV2::InitializeWitnessed,
        WitnessedAssetPrepareStepV2::CreateCustodyAta,
        WitnessedAssetPrepareStepV2::Fund,
    ];
    let expected = match terms.asset() {
        WitnessedLezAssetV2::Native(_) => NATIVE.as_slice(),
        WitnessedLezAssetV2::CustomToken(_) => TOKEN.as_slice(),
    };
    if actual.eq(expected.iter().copied()) {
        Ok(())
    } else {
        Err(ProtocolValueError::InvalidWitnessedAssetPrepareEffects)
    }
}

fn asset_amount(terms: &WitnessedLezAssetTermsV2) -> NativeAmount {
    match terms.asset() {
        WitnessedLezAssetV2::Native(terms) => terms.amount(),
        WitnessedLezAssetV2::CustomToken(terms) => terms.amount(),
    }
}

fn validate_asset_state(
    terms: &WitnessedLezAssetTermsV2,
    metadata: &WitnessedEscrowMetadataFacts,
    custody: &WitnessedAssetCustodyFactsV2,
    expected_status: Option<EscrowState>,
    // At least: anyone can credit the escrow account (TM-0032), and an ending
    // pays out exactly the amount, so what a third party credited stays.
    minimum_balance: Option<NativeAmount>,
) -> Result<(), ProtocolValueError> {
    ensure(metadata.version == ESCROW_STATE_VERSION, "metadata version")?;
    if let Some(status) = expected_status {
        ensure(metadata.status == status, "metadata status")?;
    }

    match (terms.asset(), custody) {
        (WitnessedLezAssetV2::Native(terms), WitnessedAssetCustodyFactsV2::Native(custody)) => {
            validate_native_asset_state(terms, metadata, custody, minimum_balance)
        }
        (
            WitnessedLezAssetV2::CustomToken(terms),
            WitnessedAssetCustodyFactsV2::CustomToken(custody),
        ) => validate_token_asset_state(terms, metadata, custody, minimum_balance),
        _ => Err(ProtocolValueError::WitnessedAssetFactsMismatch(
            "asset kind",
        )),
    }
}

fn validate_native_asset_state(
    terms: &WitnessedNativeEscrowTerms,
    metadata: &WitnessedEscrowMetadataFacts,
    custody: &NativeCustodyFacts,
    minimum_balance: Option<NativeAmount>,
) -> Result<(), ProtocolValueError> {
    ensure(metadata.swap_id == terms.swap_id(), "swap id")?;
    ensure(metadata.terms_hash == terms.terms_hash(), "terms hash")?;
    ensure(
        metadata.aggregate_authority_account_id == terms.aggregate_authority_account_id(),
        "aggregate authority account",
    )?;
    ensure(
        metadata.aggregate_x_only_public_key == terms.aggregate_x_only_public_key(),
        "aggregate public key",
    )?;
    ensure(
        metadata.depositor_account_id == terms.depositor_account_id()
            && metadata.depositor_asset_account_id == terms.depositor_account_id(),
        "native depositor account",
    )?;
    ensure(
        metadata.claimant_account_id == terms.claimant_account_id()
            && metadata.claimant_asset_account_id == terms.claimant_account_id(),
        "native claimant account",
    )?;
    ensure(
        metadata.asset_program_id == terms.authenticated_transfer_program_id()
            && metadata.custody_program_id == terms.authenticated_transfer_program_id(),
        "native program",
    )?;
    ensure(
        metadata.asset_definition == Hex32::from_bytes([0; 32]),
        "native asset definition",
    )?;
    ensure(metadata.amount == terms.amount(), "native amount")?;
    ensure(
        metadata.refund_at_ms == terms.refund_at_ms(),
        "native refund time",
    )?;
    // One escrow account carries the escrow state and the native balance.
    ensure(
        metadata.custody_account_id == metadata.account_id,
        "one escrow account",
    )?;
    ensure(
        metadata.custody_account_id == custody.account_id,
        "native custody account",
    )?;
    ensure(
        custody.owner_program_id == terms.authenticated_transfer_program_id(),
        "native custody owner",
    )?;
    if let Some(balance) = minimum_balance {
        ensure(custody.balance >= balance, "native custody balance")?;
    }
    Ok(())
}

fn validate_token_asset_state(
    terms: &WitnessedTokenEscrowTermsV2,
    metadata: &WitnessedEscrowMetadataFacts,
    custody: &TokenHoldingFactsV2,
    minimum_balance: Option<NativeAmount>,
) -> Result<(), ProtocolValueError> {
    ensure(metadata.swap_id == terms.swap_id(), "swap id")?;
    ensure(metadata.terms_hash == terms.terms_hash(), "terms hash")?;
    ensure(
        metadata.aggregate_authority_account_id == terms.aggregate_authority_account_id(),
        "aggregate authority account",
    )?;
    ensure(
        metadata.aggregate_x_only_public_key == terms.aggregate_x_only_public_key(),
        "aggregate public key",
    )?;
    ensure(
        metadata.depositor_account_id == terms.depositor_owner_account_id()
            && metadata.depositor_asset_account_id == terms.depositor_ata_account_id(),
        "token depositor accounts",
    )?;
    ensure(
        metadata.claimant_account_id == terms.claimant_owner_account_id()
            && metadata.claimant_asset_account_id == terms.claimant_ata_account_id(),
        "token claimant accounts",
    )?;
    ensure(
        metadata.custody_account_id == terms.custody_ata_account_id()
            && custody.account_id == terms.custody_ata_account_id(),
        "token custody ATA",
    )?;
    ensure(
        metadata.asset_program_id == terms.token_program_id()
            && custody.owner_program_id == terms.token_program_id(),
        "token program",
    )?;
    ensure(
        metadata.custody_program_id == terms.ata_program_id(),
        "ATA program",
    )?;
    ensure(
        metadata.asset_definition == terms.token_definition_account_id()
            && custody.token_definition_account_id == terms.token_definition_account_id(),
        "token definition",
    )?;
    ensure(metadata.amount == terms.amount(), "token amount")?;
    ensure(
        metadata.refund_at_ms == terms.refund_at_ms(),
        "token refund time",
    )?;
    if let Some(balance) = minimum_balance {
        ensure(custody.balance >= balance, "token custody balance")?;
    }
    Ok(())
}

fn validate_observed_prepare_effects(
    terms: &WitnessedLezAssetTermsV2,
    effects: &[WitnessedAssetObservedPrepareEffectV2],
    metadata: &WitnessedEscrowMetadataFacts,
) -> Result<(), ProtocolValueError> {
    validate_prepare_steps(terms, effects.iter().map(|effect| effect.step))?;
    for effect in effects {
        ensure(
            effect.program_id == metadata.owner_program_id,
            "prepare program",
        )?;
    }
    let expected: Vec<Vec<Hex32>> = match terms.asset() {
        WitnessedLezAssetV2::Native(terms) => vec![
            vec![
                metadata.account_id,
                metadata.custody_account_id,
                terms.depositor_account_id(),
                terms.claimant_account_id(),
                terms.aggregate_authority_account_id(),
            ],
            vec![
                metadata.account_id,
                metadata.custody_account_id,
                terms.depositor_account_id(),
            ],
        ],
        WitnessedLezAssetV2::CustomToken(terms) => vec![
            vec![
                metadata.account_id,
                terms.depositor_owner_account_id(),
                terms.claimant_owner_account_id(),
                terms.token_definition_account_id(),
                terms.aggregate_authority_account_id(),
            ],
            vec![
                metadata.account_id,
                terms.token_definition_account_id(),
                terms.custody_ata_account_id(),
            ],
            vec![
                metadata.account_id,
                terms.depositor_owner_account_id(),
                terms.depositor_ata_account_id(),
                terms.custody_ata_account_id(),
            ],
        ],
    };
    ensure(
        effects
            .iter()
            .zip(expected)
            .all(|(effect, expected)| effect.ordered_account_ids.as_slice() == expected),
        "prepare account order",
    )
}

fn validate_claim_facts(
    terms: &WitnessedLezAssetTermsV2,
    instruction: &WitnessedAssetClaimInstructionFactsV2,
    metadata: &WitnessedEscrowMetadataFacts,
) -> Result<(), ProtocolValueError> {
    ensure(
        instruction.program_id == metadata.owner_program_id,
        "claim program",
    )?;
    ensure(instruction.swap_id == metadata.swap_id, "claim swap id")?;
    let expected = match terms.asset() {
        WitnessedLezAssetV2::Native(terms) => vec![
            metadata.account_id,
            metadata.custody_account_id,
            terms.claimant_account_id(),
            terms.aggregate_authority_account_id(),
        ],
        WitnessedLezAssetV2::CustomToken(terms) => vec![
            metadata.account_id,
            terms.custody_ata_account_id(),
            terms.claimant_owner_account_id(),
            terms.claimant_ata_account_id(),
            terms.aggregate_authority_account_id(),
        ],
    };
    ensure(
        instruction.ordered_account_ids.as_slice() == expected,
        "claim account order",
    )
}

fn validate_refund_facts(
    terms: &WitnessedLezAssetTermsV2,
    instruction: &WitnessedAssetRefundInstructionFactsV2,
    metadata: &WitnessedEscrowMetadataFacts,
) -> Result<(), ProtocolValueError> {
    ensure(
        instruction.program_id == metadata.owner_program_id,
        "refund program",
    )?;
    ensure(instruction.swap_id == metadata.swap_id, "refund swap id")?;
    let expected = match terms.asset() {
        WitnessedLezAssetV2::Native(terms) => vec![
            metadata.account_id,
            metadata.custody_account_id,
            terms.depositor_account_id(),
        ],
        WitnessedLezAssetV2::CustomToken(terms) => vec![
            metadata.account_id,
            terms.custody_ata_account_id(),
            terms.depositor_ata_account_id(),
        ],
    };
    ensure(
        instruction.ordered_account_ids.as_slice() == expected,
        "refund account order",
    )
}

fn ensure(condition: bool, field: &'static str) -> Result<(), ProtocolValueError> {
    if condition {
        Ok(())
    } else {
        Err(ProtocolValueError::WitnessedAssetFactsMismatch(field))
    }
}

/// Selects exact persisted bytes or peerless discovery for one finalized asset effect.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
#[must_use]
pub enum FinalizedWitnessedAssetTransactionTargetV2 {
    /// Require the exact persisted transaction identity and signed bytes.
    Exact {
        /// Exact official transaction persisted before any send attempt.
        transaction: PreparedTransaction,
    },
    /// Discover the unique canonical transaction from the signed asset terms.
    DiscoverByTerms {},
}

impl FinalizedWitnessedAssetTransactionTargetV2 {
    /// Creates one exact persisted-transaction target.
    pub const fn exact(transaction: PreparedTransaction) -> Self {
        Self::Exact { transaction }
    }
}

/// Why a finalized asset classification could not obtain stable complete coverage.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
#[must_use]
pub enum FinalizedWitnessedAssetUnavailableReasonV2 {
    /// The canonical tip changed across the bracketed scan.
    MovingTip,
    /// The node could not expose the required finalized boundary.
    FinalityUnavailable,
    /// Required historical blocks or account state were unavailable.
    HistoryUnavailable,
    /// More than one canonical candidate matched terms or transcript.
    ConflictingMatches,
}

/// Conservative finalized scan outcome shared by asset-specific classifiers.
///
/// Stable clock and exact window exist only when a complete stable scan ran.
/// `Unavailable` therefore cannot be confused with affirmative absence.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
#[must_use]
pub enum FinalizedWitnessedAssetScanOutcomeV2<T> {
    /// One exact, validated effect was found in the stable finalized window.
    Found {
        /// Stable finalized clock completely covering `scanned_window`.
        finalized_clock: ChainClock,
        /// Exact inclusive bounded range completely scanned.
        scanned_window: DiscoveryWindow,
        /// Complete asset-specific finalized facts.
        facts: Box<T>,
    },
    /// A complete finalized scan and exact predecessor state at the immutable window boundary
    /// proved bounded absence.
    Absent {
        /// Stable finalized clock completely covering `scanned_window`.
        finalized_clock: ChainClock,
        /// Exact inclusive bounded range completely scanned.
        scanned_window: DiscoveryWindow,
    },
    /// Finalized absence could not exclude pending or unknown current presence.
    Uncertain {
        /// Stable finalized clock completely covering `scanned_window`.
        finalized_clock: ChainClock,
        /// Exact inclusive bounded range completely scanned.
        scanned_window: DiscoveryWindow,
    },
    /// No complete stable finalized scan was available.
    Unavailable {
        /// Typed reason no stable affirmative classification exists.
        reason: FinalizedWitnessedAssetUnavailableReasonV2,
    },
}

/// Exact decoded initialization or funding instruction facts.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct WitnessedAssetEffectInstructionFactsV2 {
    /// Required semantic effect represented by the instruction.
    pub step: WitnessedAssetPrepareStepV2,
    /// Runtime escrow program targeted by the instruction.
    pub program_id: Hex32,
    /// Exact native or custom-token instruction account order.
    pub ordered_account_ids: AccountIds,
    /// Swap identifier encoded by the instruction.
    pub swap_id: Hex32,
}

impl WitnessedAssetEffectInstructionFactsV2 {
    /// Creates exact decoded witnessed-asset effect instruction facts.
    pub const fn new(
        step: WitnessedAssetPrepareStepV2,
        program_id: Hex32,
        ordered_account_ids: AccountIds,
        swap_id: Hex32,
    ) -> Self {
        Self {
            step,
            program_id,
            ordered_account_ids,
            swap_id,
        }
    }
}

/// Historical custody state immediately after finalized initialization.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
#[must_use]
pub enum WitnessedAssetInitializationCustodyFactsV2 {
    /// Native initialization created exact zero-balance custody.
    Native {
        /// Exact historical native custody facts.
        facts: NativeCustodyFacts,
    },
    /// Token initialization precedes permissionless custody-ATA creation.
    CustomTokenAtaAbsent {
        /// Exact custody ATA whose historical absence was observed.
        expected_account_id: Hex32,
    },
}

impl WitnessedAssetInitializationCustodyFactsV2 {
    /// Wraps exact historical native custody facts.
    pub const fn native(facts: NativeCustodyFacts) -> Self {
        Self::Native { facts }
    }

    /// Records historical absence of the exact future custom-token custody ATA.
    pub const fn custom_token_ata_absent(expected_account_id: Hex32) -> Self {
        Self::CustomTokenAtaAbsent {
            expected_account_id,
        }
    }
}

/// Complete finalized initialization evidence at its exact containing block.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct FinalizedWitnessedAssetInitializationFactsV2 {
    /// Canonical transaction bytes, identity, signers, and position.
    pub transaction: ObservedTransactionFacts,
    /// Exact decoded initialization program, accounts, and swap identity.
    pub instruction: WitnessedAssetEffectInstructionFactsV2,
    /// Explicit identity and timestamp of the containing finalized block.
    pub containing_block: FinalizedBlockIdentity,
    /// Empty historical metadata at that exact block.
    pub metadata: WitnessedEscrowMetadataFacts,
    /// Native zero custody or exact historical token-ATA absence.
    pub custody: WitnessedAssetInitializationCustodyFactsV2,
}

impl FinalizedWitnessedAssetInitializationFactsV2 {
    /// Creates one complete finalized initialization fact bundle.
    pub const fn new(
        transaction: ObservedTransactionFacts,
        instruction: WitnessedAssetEffectInstructionFactsV2,
        containing_block: FinalizedBlockIdentity,
        metadata: WitnessedEscrowMetadataFacts,
        custody: WitnessedAssetInitializationCustodyFactsV2,
    ) -> Self {
        Self {
            transaction,
            instruction,
            containing_block,
            metadata,
            custody,
        }
    }
}

/// Complete finalized funding evidence at its exact containing block.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct FinalizedWitnessedAssetFundingFactsV2 {
    /// Canonical transaction bytes, identity, signers, and position.
    pub transaction: ObservedTransactionFacts,
    /// Exact decoded funding program, accounts, and swap identity.
    pub instruction: WitnessedAssetEffectInstructionFactsV2,
    /// Explicit identity and timestamp of the containing finalized block.
    pub containing_block: FinalizedBlockIdentity,
    /// Funded historical metadata at that exact block.
    pub metadata: WitnessedEscrowMetadataFacts,
    /// Exact funded native custody or custom-token holding.
    pub custody: WitnessedAssetCustodyFactsV2,
}

impl FinalizedWitnessedAssetFundingFactsV2 {
    /// Creates one complete finalized funding fact bundle.
    pub const fn new(
        transaction: ObservedTransactionFacts,
        instruction: WitnessedAssetEffectInstructionFactsV2,
        containing_block: FinalizedBlockIdentity,
        metadata: WitnessedEscrowMetadataFacts,
        custody: WitnessedAssetCustodyFactsV2,
    ) -> Self {
        Self {
            transaction,
            instruction,
            containing_block,
            metadata,
            custody,
        }
    }
}

/// Requests conservative finalized classification of witnessed-asset initialization.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct ClassifyFinalizedWitnessedAssetInitializationV2Request {
    /// Version, isolation, correlation, and destination-role fields.
    pub context: MessageContext,
    /// Expected LEZ v0.4.0 runtime identity.
    pub runtime: RuntimeDescriptor,
    /// Exact v2 native-or-token agreement terms.
    pub terms: WitnessedLezAssetTermsV2,
    /// Exact persisted transaction or terms-based peerless discovery.
    pub target: FinalizedWitnessedAssetTransactionTargetV2,
    /// Inclusive bounded range that must be entirely finalized and scanned.
    pub window: DiscoveryWindow,
}

impl ClassifyFinalizedWitnessedAssetInitializationV2Request {
    /// Creates one exact persisted-initialization classification request.
    pub const fn new(
        context: MessageContext,
        runtime: RuntimeDescriptor,
        terms: WitnessedLezAssetTermsV2,
        initialization: PreparedTransaction,
        window: DiscoveryWindow,
    ) -> Self {
        Self {
            context,
            runtime,
            terms,
            target: FinalizedWitnessedAssetTransactionTargetV2::exact(initialization),
            window,
        }
    }

    /// Creates one peerless terms-based initialization discovery request.
    pub const fn discover_by_terms(
        context: MessageContext,
        runtime: RuntimeDescriptor,
        terms: WitnessedLezAssetTermsV2,
        window: DiscoveryWindow,
    ) -> Self {
        Self {
            context,
            runtime,
            terms,
            target: FinalizedWitnessedAssetTransactionTargetV2::DiscoverByTerms {},
            window,
        }
    }
}

/// Validated finalized classification of witnessed-asset initialization.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct ClassifyFinalizedWitnessedAssetInitializationV2Result {
    /// Echoed request context.
    pub context: MessageContext,
    /// Exact terms validated against any found facts.
    pub terms: WitnessedLezAssetTermsV2,
    /// Echoed exact or terms-based classification target.
    pub target: FinalizedWitnessedAssetTransactionTargetV2,
    /// Exact presence, affirmative absence, uncertainty, or unavailable coverage.
    pub outcome: FinalizedWitnessedAssetScanOutcomeV2<FinalizedWitnessedAssetInitializationFactsV2>,
}

impl ClassifyFinalizedWitnessedAssetInitializationV2Result {
    /// Creates and validates exact found initialization evidence.
    ///
    /// # Errors
    ///
    /// Rejects unstable coverage or any byte, ID, block, account, or state drift.
    pub fn found(
        context: MessageContext,
        terms: WitnessedLezAssetTermsV2,
        target: FinalizedWitnessedAssetTransactionTargetV2,
        finalized_clock: ChainClock,
        scanned_window: DiscoveryWindow,
        facts: FinalizedWitnessedAssetInitializationFactsV2,
    ) -> Result<Self, ProtocolValueError> {
        let result = Self {
            context,
            terms,
            target,
            outcome: FinalizedWitnessedAssetScanOutcomeV2::Found {
                finalized_clock,
                scanned_window,
                facts: Box::new(facts),
            },
        };
        validate_initialization_result(&result)?;
        Ok(result)
    }

    /// Creates affirmative initialization absence after stable complete coverage.
    ///
    /// # Errors
    ///
    /// Rejects a finalized clock that does not cover the entire window.
    pub fn absent(
        context: MessageContext,
        terms: WitnessedLezAssetTermsV2,
        target: FinalizedWitnessedAssetTransactionTargetV2,
        finalized_clock: ChainClock,
        scanned_window: DiscoveryWindow,
    ) -> Result<Self, ProtocolValueError> {
        validate_scan_coverage(finalized_clock, scanned_window)?;
        Ok(Self {
            context,
            terms,
            target,
            outcome: FinalizedWitnessedAssetScanOutcomeV2::Absent {
                finalized_clock,
                scanned_window,
            },
        })
    }

    /// Creates conservative uncertainty after stable finalized absence.
    ///
    /// # Errors
    ///
    /// Rejects a finalized clock that does not cover the entire window.
    pub fn uncertain(
        context: MessageContext,
        terms: WitnessedLezAssetTermsV2,
        target: FinalizedWitnessedAssetTransactionTargetV2,
        finalized_clock: ChainClock,
        scanned_window: DiscoveryWindow,
    ) -> Result<Self, ProtocolValueError> {
        validate_scan_coverage(finalized_clock, scanned_window)?;
        Ok(Self {
            context,
            terms,
            target,
            outcome: FinalizedWitnessedAssetScanOutcomeV2::Uncertain {
                finalized_clock,
                scanned_window,
            },
        })
    }

    /// Creates an explicit no-stable-coverage result without fake absence evidence.
    pub const fn unavailable(
        context: MessageContext,
        terms: WitnessedLezAssetTermsV2,
        target: FinalizedWitnessedAssetTransactionTargetV2,
        reason: FinalizedWitnessedAssetUnavailableReasonV2,
    ) -> Self {
        Self {
            context,
            terms,
            target,
            outcome: FinalizedWitnessedAssetScanOutcomeV2::Unavailable { reason },
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClassifyFinalizedWitnessedAssetInitializationV2ResultWire {
    context: MessageContext,
    terms: WitnessedLezAssetTermsV2,
    target: FinalizedWitnessedAssetTransactionTargetV2,
    outcome: FinalizedWitnessedAssetScanOutcomeV2<FinalizedWitnessedAssetInitializationFactsV2>,
}

impl<'de> Deserialize<'de> for ClassifyFinalizedWitnessedAssetInitializationV2Result {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let wire =
            ClassifyFinalizedWitnessedAssetInitializationV2ResultWire::deserialize(deserializer)?;
        let result = Self {
            context: wire.context,
            terms: wire.terms,
            target: wire.target,
            outcome: wire.outcome,
        };
        validate_initialization_result(&result).map_err(serde::de::Error::custom)?;
        Ok(result)
    }
}

/// Requests conservative finalized classification of witnessed-asset funding.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct ClassifyFinalizedWitnessedAssetFundingV2Request {
    /// Version, isolation, correlation, and destination-role fields.
    pub context: MessageContext,
    /// Expected LEZ v0.4.0 runtime identity.
    pub runtime: RuntimeDescriptor,
    /// Exact v2 native-or-token agreement terms.
    pub terms: WitnessedLezAssetTermsV2,
    /// Exact persisted transaction or terms-based peerless discovery.
    pub target: FinalizedWitnessedAssetTransactionTargetV2,
    /// Inclusive bounded range that must be entirely finalized and scanned.
    pub window: DiscoveryWindow,
}

impl ClassifyFinalizedWitnessedAssetFundingV2Request {
    /// Creates one exact persisted-funding classification request.
    pub const fn new(
        context: MessageContext,
        runtime: RuntimeDescriptor,
        terms: WitnessedLezAssetTermsV2,
        funding: PreparedTransaction,
        window: DiscoveryWindow,
    ) -> Self {
        Self {
            context,
            runtime,
            terms,
            target: FinalizedWitnessedAssetTransactionTargetV2::exact(funding),
            window,
        }
    }

    /// Creates one peerless terms-based funding discovery request.
    pub const fn discover_by_terms(
        context: MessageContext,
        runtime: RuntimeDescriptor,
        terms: WitnessedLezAssetTermsV2,
        window: DiscoveryWindow,
    ) -> Self {
        Self {
            context,
            runtime,
            terms,
            target: FinalizedWitnessedAssetTransactionTargetV2::DiscoverByTerms {},
            window,
        }
    }
}

/// Validated finalized classification of witnessed-asset funding.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct ClassifyFinalizedWitnessedAssetFundingV2Result {
    /// Echoed request context.
    pub context: MessageContext,
    /// Exact terms validated against any found facts.
    pub terms: WitnessedLezAssetTermsV2,
    /// Echoed exact or terms-based classification target.
    pub target: FinalizedWitnessedAssetTransactionTargetV2,
    /// Exact presence, affirmative absence, uncertainty, or unavailable coverage.
    pub outcome: FinalizedWitnessedAssetScanOutcomeV2<FinalizedWitnessedAssetFundingFactsV2>,
}

impl ClassifyFinalizedWitnessedAssetFundingV2Result {
    /// Creates and validates exact found funding evidence.
    ///
    /// # Errors
    ///
    /// Rejects unstable coverage or any byte, ID, block, account, or state drift.
    pub fn found(
        context: MessageContext,
        terms: WitnessedLezAssetTermsV2,
        target: FinalizedWitnessedAssetTransactionTargetV2,
        finalized_clock: ChainClock,
        scanned_window: DiscoveryWindow,
        facts: FinalizedWitnessedAssetFundingFactsV2,
    ) -> Result<Self, ProtocolValueError> {
        let result = Self {
            context,
            terms,
            target,
            outcome: FinalizedWitnessedAssetScanOutcomeV2::Found {
                finalized_clock,
                scanned_window,
                facts: Box::new(facts),
            },
        };
        validate_funding_result(&result)?;
        Ok(result)
    }

    /// Creates affirmative funding absence after stable complete coverage.
    ///
    /// # Errors
    ///
    /// Rejects a finalized clock that does not cover the entire window.
    pub fn absent(
        context: MessageContext,
        terms: WitnessedLezAssetTermsV2,
        target: FinalizedWitnessedAssetTransactionTargetV2,
        finalized_clock: ChainClock,
        scanned_window: DiscoveryWindow,
    ) -> Result<Self, ProtocolValueError> {
        validate_scan_coverage(finalized_clock, scanned_window)?;
        Ok(Self {
            context,
            terms,
            target,
            outcome: FinalizedWitnessedAssetScanOutcomeV2::Absent {
                finalized_clock,
                scanned_window,
            },
        })
    }

    /// Creates conservative uncertainty after stable finalized absence.
    ///
    /// # Errors
    ///
    /// Rejects a finalized clock that does not cover the entire window.
    pub fn uncertain(
        context: MessageContext,
        terms: WitnessedLezAssetTermsV2,
        target: FinalizedWitnessedAssetTransactionTargetV2,
        finalized_clock: ChainClock,
        scanned_window: DiscoveryWindow,
    ) -> Result<Self, ProtocolValueError> {
        validate_scan_coverage(finalized_clock, scanned_window)?;
        Ok(Self {
            context,
            terms,
            target,
            outcome: FinalizedWitnessedAssetScanOutcomeV2::Uncertain {
                finalized_clock,
                scanned_window,
            },
        })
    }

    /// Creates an explicit no-stable-coverage result without fake absence evidence.
    pub const fn unavailable(
        context: MessageContext,
        terms: WitnessedLezAssetTermsV2,
        target: FinalizedWitnessedAssetTransactionTargetV2,
        reason: FinalizedWitnessedAssetUnavailableReasonV2,
    ) -> Self {
        Self {
            context,
            terms,
            target,
            outcome: FinalizedWitnessedAssetScanOutcomeV2::Unavailable { reason },
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClassifyFinalizedWitnessedAssetFundingV2ResultWire {
    context: MessageContext,
    terms: WitnessedLezAssetTermsV2,
    target: FinalizedWitnessedAssetTransactionTargetV2,
    outcome: FinalizedWitnessedAssetScanOutcomeV2<FinalizedWitnessedAssetFundingFactsV2>,
}

impl<'de> Deserialize<'de> for ClassifyFinalizedWitnessedAssetFundingV2Result {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let wire = ClassifyFinalizedWitnessedAssetFundingV2ResultWire::deserialize(deserializer)?;
        let result = Self {
            context: wire.context,
            terms: wire.terms,
            target: wire.target,
            outcome: wire.outcome,
        };
        validate_funding_result(&result).map_err(serde::de::Error::custom)?;
        Ok(result)
    }
}

/// Requests conservative finalized classification of a witnessed-asset claim.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct ClassifyFinalizedWitnessedAssetClaimV2Request {
    /// Version, isolation, correlation, and destination-role fields.
    pub context: MessageContext,
    /// Expected LEZ v0.4.0 runtime identity.
    pub runtime: RuntimeDescriptor,
    /// Exact v2 native-or-token agreement terms.
    pub terms: WitnessedLezAssetTermsV2,
    /// Exact immutable unsigned claim transcript.
    pub claim: PreparedWitnessedClaim,
    /// Exact persisted completed transaction or terms-based peerless discovery.
    pub target: FinalizedWitnessedAssetTransactionTargetV2,
    /// Inclusive bounded range that must be entirely finalized and scanned.
    pub window: DiscoveryWindow,
}

impl ClassifyFinalizedWitnessedAssetClaimV2Request {
    /// Creates one exact persisted-claim classification request.
    pub const fn new(
        context: MessageContext,
        runtime: RuntimeDescriptor,
        terms: WitnessedLezAssetTermsV2,
        claim: PreparedWitnessedClaim,
        completed_claim: PreparedTransaction,
        window: DiscoveryWindow,
    ) -> Self {
        Self {
            context,
            runtime,
            terms,
            claim,
            target: FinalizedWitnessedAssetTransactionTargetV2::exact(completed_claim),
            window,
        }
    }

    /// Creates one peerless terms-and-transcript claim discovery request.
    pub const fn discover_by_terms(
        context: MessageContext,
        runtime: RuntimeDescriptor,
        terms: WitnessedLezAssetTermsV2,
        claim: PreparedWitnessedClaim,
        window: DiscoveryWindow,
    ) -> Self {
        Self {
            context,
            runtime,
            terms,
            claim,
            target: FinalizedWitnessedAssetTransactionTargetV2::DiscoverByTerms {},
            window,
        }
    }
}

/// Validated finalized presence classification of a witnessed-asset claim.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct ClassifyFinalizedWitnessedAssetClaimV2Result {
    /// Echoed request context.
    pub context: MessageContext,
    /// Exact terms validated against any found facts.
    pub terms: WitnessedLezAssetTermsV2,
    /// Exact immutable unsigned claim transcript.
    pub claim: PreparedWitnessedClaim,
    /// Echoed exact or terms-based classification target.
    pub target: FinalizedWitnessedAssetTransactionTargetV2,
    /// Exact presence, affirmative absence, uncertainty, or unavailable coverage.
    pub outcome: FinalizedWitnessedAssetScanOutcomeV2<FinalizedWitnessedAssetClaimFactsV2>,
}

impl ClassifyFinalizedWitnessedAssetClaimV2Result {
    /// Creates and validates exact found claim evidence.
    ///
    /// # Errors
    ///
    /// Rejects unstable coverage or any transcript, byte, ID, block, or state drift.
    #[allow(clippy::too_many_arguments)]
    pub fn found(
        context: MessageContext,
        terms: WitnessedLezAssetTermsV2,
        claim: PreparedWitnessedClaim,
        target: FinalizedWitnessedAssetTransactionTargetV2,
        finalized_clock: ChainClock,
        scanned_window: DiscoveryWindow,
        facts: FinalizedWitnessedAssetClaimFactsV2,
    ) -> Result<Self, ProtocolValueError> {
        let result = Self {
            context,
            terms,
            claim,
            target,
            outcome: FinalizedWitnessedAssetScanOutcomeV2::Found {
                finalized_clock,
                scanned_window,
                facts: Box::new(facts),
            },
        };
        validate_claim_classification_result(&result)?;
        Ok(result)
    }

    /// Creates affirmative claim absence after stable complete coverage.
    ///
    /// # Errors
    ///
    /// Rejects a finalized clock that does not cover the entire window.
    #[allow(clippy::too_many_arguments)]
    pub fn absent(
        context: MessageContext,
        terms: WitnessedLezAssetTermsV2,
        claim: PreparedWitnessedClaim,
        target: FinalizedWitnessedAssetTransactionTargetV2,
        finalized_clock: ChainClock,
        scanned_window: DiscoveryWindow,
    ) -> Result<Self, ProtocolValueError> {
        validate_scan_coverage(finalized_clock, scanned_window)?;
        Ok(Self {
            context,
            terms,
            claim,
            target,
            outcome: FinalizedWitnessedAssetScanOutcomeV2::Absent {
                finalized_clock,
                scanned_window,
            },
        })
    }

    /// Creates conservative uncertainty after stable finalized absence.
    ///
    /// # Errors
    ///
    /// Rejects a finalized clock that does not cover the entire window.
    #[allow(clippy::too_many_arguments)]
    pub fn uncertain(
        context: MessageContext,
        terms: WitnessedLezAssetTermsV2,
        claim: PreparedWitnessedClaim,
        target: FinalizedWitnessedAssetTransactionTargetV2,
        finalized_clock: ChainClock,
        scanned_window: DiscoveryWindow,
    ) -> Result<Self, ProtocolValueError> {
        validate_scan_coverage(finalized_clock, scanned_window)?;
        Ok(Self {
            context,
            terms,
            claim,
            target,
            outcome: FinalizedWitnessedAssetScanOutcomeV2::Uncertain {
                finalized_clock,
                scanned_window,
            },
        })
    }

    /// Creates an explicit no-stable-coverage result without fake absence evidence.
    pub const fn unavailable(
        context: MessageContext,
        terms: WitnessedLezAssetTermsV2,
        claim: PreparedWitnessedClaim,
        target: FinalizedWitnessedAssetTransactionTargetV2,
        reason: FinalizedWitnessedAssetUnavailableReasonV2,
    ) -> Self {
        Self {
            context,
            terms,
            claim,
            target,
            outcome: FinalizedWitnessedAssetScanOutcomeV2::Unavailable { reason },
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClassifyFinalizedWitnessedAssetClaimV2ResultWire {
    context: MessageContext,
    terms: WitnessedLezAssetTermsV2,
    claim: PreparedWitnessedClaim,
    target: FinalizedWitnessedAssetTransactionTargetV2,
    outcome: FinalizedWitnessedAssetScanOutcomeV2<FinalizedWitnessedAssetClaimFactsV2>,
}

impl<'de> Deserialize<'de> for ClassifyFinalizedWitnessedAssetClaimV2Result {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let wire = ClassifyFinalizedWitnessedAssetClaimV2ResultWire::deserialize(deserializer)?;
        let result = Self {
            context: wire.context,
            terms: wire.terms,
            claim: wire.claim,
            target: wire.target,
            outcome: wire.outcome,
        };
        validate_claim_classification_result(&result).map_err(serde::de::Error::custom)?;
        Ok(result)
    }
}

fn validate_initialization_result(
    result: &ClassifyFinalizedWitnessedAssetInitializationV2Result,
) -> Result<(), ProtocolValueError> {
    match &result.outcome {
        FinalizedWitnessedAssetScanOutcomeV2::Found {
            finalized_clock,
            scanned_window,
            facts,
        } => {
            validate_scan_coverage(*finalized_clock, *scanned_window)?;
            validate_finalized_placement(
                &facts.transaction,
                facts.containing_block,
                *finalized_clock,
                *scanned_window,
            )?;
            validate_exact_target(&result.target, &facts.transaction)?;
            validate_initialization_state(&result.terms, facts)?;
            validate_asset_effect_instruction(
                &result.terms,
                &facts.metadata,
                &facts.instruction,
                WitnessedAssetPrepareStepV2::InitializeWitnessed,
            )?;
            validate_depositor_signer(&result.terms, &facts.transaction)
        }
        FinalizedWitnessedAssetScanOutcomeV2::Absent {
            finalized_clock,
            scanned_window,
        }
        | FinalizedWitnessedAssetScanOutcomeV2::Uncertain {
            finalized_clock,
            scanned_window,
        } => validate_scan_coverage(*finalized_clock, *scanned_window),
        FinalizedWitnessedAssetScanOutcomeV2::Unavailable { .. } => Ok(()),
    }
}

fn validate_funding_result(
    result: &ClassifyFinalizedWitnessedAssetFundingV2Result,
) -> Result<(), ProtocolValueError> {
    match &result.outcome {
        FinalizedWitnessedAssetScanOutcomeV2::Found {
            finalized_clock,
            scanned_window,
            facts,
        } => {
            validate_scan_coverage(*finalized_clock, *scanned_window)?;
            validate_finalized_placement(
                &facts.transaction,
                facts.containing_block,
                *finalized_clock,
                *scanned_window,
            )?;
            validate_exact_target(&result.target, &facts.transaction)?;
            validate_asset_state(
                &result.terms,
                &facts.metadata,
                &facts.custody,
                Some(EscrowState::Funded),
                Some(asset_amount(&result.terms)),
            )?;
            validate_asset_effect_instruction(
                &result.terms,
                &facts.metadata,
                &facts.instruction,
                WitnessedAssetPrepareStepV2::Fund,
            )?;
            validate_depositor_signer(&result.terms, &facts.transaction)
        }
        FinalizedWitnessedAssetScanOutcomeV2::Absent {
            finalized_clock,
            scanned_window,
        }
        | FinalizedWitnessedAssetScanOutcomeV2::Uncertain {
            finalized_clock,
            scanned_window,
        } => validate_scan_coverage(*finalized_clock, *scanned_window),
        FinalizedWitnessedAssetScanOutcomeV2::Unavailable { .. } => Ok(()),
    }
}

fn validate_claim_classification_result(
    result: &ClassifyFinalizedWitnessedAssetClaimV2Result,
) -> Result<(), ProtocolValueError> {
    match &result.outcome {
        FinalizedWitnessedAssetScanOutcomeV2::Found {
            finalized_clock,
            scanned_window,
            facts,
        } => {
            validate_scan_coverage(*finalized_clock, *scanned_window)?;
            validate_finalized_placement(
                &facts.transaction,
                facts.containing_block,
                *finalized_clock,
                *scanned_window,
            )?;
            validate_exact_target(&result.target, &facts.transaction)?;
            validate_asset_state(
                &result.terms,
                &facts.metadata,
                &facts.custody,
                Some(EscrowState::Claimed),
                Some(NativeAmount::new(0)),
            )?;
            validate_claim_facts(&result.terms, &facts.instruction, &facts.metadata)?;
            ensure(facts.instruction.claim == result.claim, "claim transcript")?;
            validate_authority_signer(&result.terms, &facts.transaction)
        }
        FinalizedWitnessedAssetScanOutcomeV2::Absent {
            finalized_clock,
            scanned_window,
        }
        | FinalizedWitnessedAssetScanOutcomeV2::Uncertain {
            finalized_clock,
            scanned_window,
        } => validate_scan_coverage(*finalized_clock, *scanned_window),
        FinalizedWitnessedAssetScanOutcomeV2::Unavailable { .. } => Ok(()),
    }
}

fn validate_scan_coverage(
    finalized_clock: ChainClock,
    scanned_window: DiscoveryWindow,
) -> Result<(), ProtocolValueError> {
    let end_height =
        scanned_window.start_height() + u64::from(scanned_window.max_blocks().saturating_sub(1));
    ensure(
        finalized_clock.height >= end_height,
        "finalized window coverage",
    )
}

fn validate_finalized_placement(
    transaction: &ObservedTransactionFacts,
    containing_block: FinalizedBlockIdentity,
    finalized_clock: ChainClock,
    scanned_window: DiscoveryWindow,
) -> Result<(), ProtocolValueError> {
    let end_height =
        scanned_window.start_height() + u64::from(scanned_window.max_blocks().saturating_sub(1));
    ensure(transaction.is_public, "public transaction")?;
    ensure(
        transaction.position.height >= scanned_window.start_height()
            && transaction.position.height <= end_height,
        "transaction scan window",
    )?;
    ensure(
        transaction.position.block_hash == containing_block.block_hash,
        "containing block hash",
    )?;
    ensure(
        transaction.position.height <= finalized_clock.height
            && containing_block.timestamp_ms <= finalized_clock.timestamp_ms,
        "finalized transaction placement",
    )
}

fn validate_exact_target(
    target: &FinalizedWitnessedAssetTransactionTargetV2,
    transaction: &ObservedTransactionFacts,
) -> Result<(), ProtocolValueError> {
    if let FinalizedWitnessedAssetTransactionTargetV2::Exact {
        transaction: expected,
    } = target
    {
        ensure(
            transaction.transaction_id == expected.transaction_id,
            "exact transaction id",
        )?;
        ensure(
            transaction.exact_bytes == expected.exact_bytes,
            "exact transaction bytes",
        )?;
    }
    Ok(())
}

fn validate_initialization_state(
    terms: &WitnessedLezAssetTermsV2,
    facts: &FinalizedWitnessedAssetInitializationFactsV2,
) -> Result<(), ProtocolValueError> {
    match (terms.asset(), &facts.custody) {
        (
            WitnessedLezAssetV2::Native(_),
            WitnessedAssetInitializationCustodyFactsV2::Native { facts: custody },
        ) => validate_asset_state(
            terms,
            &facts.metadata,
            &WitnessedAssetCustodyFactsV2::Native(custody.clone()),
            Some(EscrowState::Empty),
            Some(NativeAmount::new(0)),
        ),
        (
            WitnessedLezAssetV2::CustomToken(token),
            WitnessedAssetInitializationCustodyFactsV2::CustomTokenAtaAbsent {
                expected_account_id,
            },
        ) => {
            ensure(
                *expected_account_id == token.custody_ata_account_id(),
                "initial token custody ATA",
            )?;
            let expected = WitnessedAssetCustodyFactsV2::CustomToken(TokenHoldingFactsV2::new(
                token.custody_ata_account_id(),
                token.token_program_id(),
                token.token_definition_account_id(),
                0,
            ));
            validate_asset_state(
                terms,
                &facts.metadata,
                &expected,
                Some(EscrowState::Empty),
                None,
            )
        }
        _ => Err(ProtocolValueError::WitnessedAssetFactsMismatch(
            "initial custody kind",
        )),
    }
}

fn validate_asset_effect_instruction(
    terms: &WitnessedLezAssetTermsV2,
    metadata: &WitnessedEscrowMetadataFacts,
    instruction: &WitnessedAssetEffectInstructionFactsV2,
    expected_step: WitnessedAssetPrepareStepV2,
) -> Result<(), ProtocolValueError> {
    ensure(instruction.step == expected_step, "asset effect step")?;
    ensure(
        instruction.program_id == metadata.owner_program_id,
        "asset effect program",
    )?;
    ensure(
        instruction.swap_id == metadata.swap_id,
        "asset effect swap id",
    )?;
    let expected = match (terms.asset(), expected_step) {
        (WitnessedLezAssetV2::Native(terms), WitnessedAssetPrepareStepV2::InitializeWitnessed) => {
            vec![
                metadata.account_id,
                metadata.custody_account_id,
                terms.depositor_account_id(),
                terms.claimant_account_id(),
                terms.aggregate_authority_account_id(),
            ]
        }
        (WitnessedLezAssetV2::Native(terms), WitnessedAssetPrepareStepV2::Fund) => vec![
            metadata.account_id,
            metadata.custody_account_id,
            terms.depositor_account_id(),
        ],
        (
            WitnessedLezAssetV2::CustomToken(terms),
            WitnessedAssetPrepareStepV2::InitializeWitnessed,
        ) => vec![
            metadata.account_id,
            terms.depositor_owner_account_id(),
            terms.claimant_owner_account_id(),
            terms.token_definition_account_id(),
            terms.aggregate_authority_account_id(),
        ],
        (
            WitnessedLezAssetV2::CustomToken(terms),
            WitnessedAssetPrepareStepV2::CreateCustodyAta,
        ) => vec![
            metadata.account_id,
            terms.token_definition_account_id(),
            terms.custody_ata_account_id(),
        ],
        (WitnessedLezAssetV2::CustomToken(terms), WitnessedAssetPrepareStepV2::Fund) => vec![
            metadata.account_id,
            terms.depositor_owner_account_id(),
            terms.depositor_ata_account_id(),
            terms.custody_ata_account_id(),
        ],
        _ => return Err(ProtocolValueError::InvalidWitnessedAssetPrepareEffects),
    };
    ensure(
        instruction.ordered_account_ids.as_slice() == expected,
        "asset effect account order",
    )
}

fn validate_depositor_signer(
    terms: &WitnessedLezAssetTermsV2,
    transaction: &ObservedTransactionFacts,
) -> Result<(), ProtocolValueError> {
    let expected = match terms.asset() {
        WitnessedLezAssetV2::Native(terms) => terms.depositor_account_id(),
        WitnessedLezAssetV2::CustomToken(terms) => terms.depositor_owner_account_id(),
    };
    ensure(
        transaction.signer_account_ids.as_slice() == [expected],
        "depositor signer",
    )
}

fn validate_authority_signer(
    terms: &WitnessedLezAssetTermsV2,
    transaction: &ObservedTransactionFacts,
) -> Result<(), ProtocolValueError> {
    let expected = match terms.asset() {
        WitnessedLezAssetV2::Native(terms) => terms.aggregate_authority_account_id(),
        WitnessedLezAssetV2::CustomToken(terms) => terms.aggregate_authority_account_id(),
    };
    ensure(
        transaction.signer_account_ids.as_slice() == [expected],
        "aggregate authority signer",
    )
}

/// Complete finalized token custody-ATA creation evidence at its containing block.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct FinalizedWitnessedAssetCustodyCreationFactsV2 {
    /// Canonical transaction bytes, identity, signers, and position.
    pub transaction: ObservedTransactionFacts,
    /// Exact decoded custody-creation program, accounts, and swap identity.
    pub instruction: WitnessedAssetEffectInstructionFactsV2,
    /// Explicit identity and timestamp of the containing finalized block.
    pub containing_block: FinalizedBlockIdentity,
    /// Empty token metadata at that exact block.
    pub metadata: WitnessedEscrowMetadataFacts,
    /// Exact zero-balance custody ATA created by the effect.
    pub custody: TokenHoldingFactsV2,
}

impl FinalizedWitnessedAssetCustodyCreationFactsV2 {
    /// Creates one complete finalized custody-creation fact bundle.
    pub const fn new(
        transaction: ObservedTransactionFacts,
        instruction: WitnessedAssetEffectInstructionFactsV2,
        containing_block: FinalizedBlockIdentity,
        metadata: WitnessedEscrowMetadataFacts,
        custody: TokenHoldingFactsV2,
    ) -> Self {
        Self {
            transaction,
            instruction,
            containing_block,
            metadata,
            custody,
        }
    }
}

/// Requests token-only finalized classification of custody-ATA creation.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct ClassifyFinalizedWitnessedAssetCustodyCreationV2Request {
    /// Version, isolation, correlation, and destination-role fields.
    pub context: MessageContext,
    /// Expected LEZ v0.4.0 runtime identity.
    pub runtime: RuntimeDescriptor,
    /// Exact v2 custom-token agreement terms; native is rejected.
    pub terms: WitnessedLezAssetTermsV2,
    /// Exact persisted transaction or terms-based peerless discovery.
    pub target: FinalizedWitnessedAssetTransactionTargetV2,
    /// Inclusive bounded range that must be entirely finalized and scanned.
    pub window: DiscoveryWindow,
}

impl ClassifyFinalizedWitnessedAssetCustodyCreationV2Request {
    /// Creates one exact persisted custody-creation classification request.
    ///
    /// # Errors
    ///
    /// Rejects native terms because native initialization creates custody itself.
    pub fn new(
        context: MessageContext,
        runtime: RuntimeDescriptor,
        terms: WitnessedLezAssetTermsV2,
        custody_creation: PreparedTransaction,
        window: DiscoveryWindow,
    ) -> Result<Self, ProtocolValueError> {
        ensure_custom_token_terms(&terms)?;
        Ok(Self {
            context,
            runtime,
            terms,
            target: FinalizedWitnessedAssetTransactionTargetV2::exact(custody_creation),
            window,
        })
    }

    /// Creates one peerless token custody-creation discovery request.
    ///
    /// # Errors
    ///
    /// Rejects native terms because native has no separate custody-ATA effect.
    pub fn discover_by_terms(
        context: MessageContext,
        runtime: RuntimeDescriptor,
        terms: WitnessedLezAssetTermsV2,
        window: DiscoveryWindow,
    ) -> Result<Self, ProtocolValueError> {
        ensure_custom_token_terms(&terms)?;
        Ok(Self {
            context,
            runtime,
            terms,
            target: FinalizedWitnessedAssetTransactionTargetV2::DiscoverByTerms {},
            window,
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClassifyFinalizedWitnessedAssetCustodyCreationV2RequestWire {
    context: MessageContext,
    runtime: RuntimeDescriptor,
    terms: WitnessedLezAssetTermsV2,
    target: FinalizedWitnessedAssetTransactionTargetV2,
    window: DiscoveryWindow,
}

impl<'de> Deserialize<'de> for ClassifyFinalizedWitnessedAssetCustodyCreationV2Request {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let wire =
            ClassifyFinalizedWitnessedAssetCustodyCreationV2RequestWire::deserialize(deserializer)?;
        ensure_custom_token_terms(&wire.terms).map_err(serde::de::Error::custom)?;
        Ok(Self {
            context: wire.context,
            runtime: wire.runtime,
            terms: wire.terms,
            target: wire.target,
            window: wire.window,
        })
    }
}

/// Validated token-only finalized classification of custody-ATA creation.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
#[must_use]
pub struct ClassifyFinalizedWitnessedAssetCustodyCreationV2Result {
    /// Echoed request context.
    pub context: MessageContext,
    /// Exact custom-token terms validated against any found facts.
    pub terms: WitnessedLezAssetTermsV2,
    /// Echoed exact or terms-based classification target.
    pub target: FinalizedWitnessedAssetTransactionTargetV2,
    /// Exact presence, affirmative absence, uncertainty, or unavailable coverage.
    pub outcome:
        FinalizedWitnessedAssetScanOutcomeV2<FinalizedWitnessedAssetCustodyCreationFactsV2>,
}

impl ClassifyFinalizedWitnessedAssetCustodyCreationV2Result {
    /// Creates and validates exact found custody-creation evidence.
    ///
    /// # Errors
    ///
    /// Rejects native terms or any byte, ID, block, definition, ATA, or order drift.
    pub fn found(
        context: MessageContext,
        terms: WitnessedLezAssetTermsV2,
        target: FinalizedWitnessedAssetTransactionTargetV2,
        finalized_clock: ChainClock,
        scanned_window: DiscoveryWindow,
        facts: FinalizedWitnessedAssetCustodyCreationFactsV2,
    ) -> Result<Self, ProtocolValueError> {
        let result = Self {
            context,
            terms,
            target,
            outcome: FinalizedWitnessedAssetScanOutcomeV2::Found {
                finalized_clock,
                scanned_window,
                facts: Box::new(facts),
            },
        };
        validate_custody_creation_result(&result)?;
        Ok(result)
    }

    /// Creates affirmative custody-creation absence after stable complete coverage.
    ///
    /// # Errors
    ///
    /// Rejects native terms or an incompletely covered window.
    pub fn absent(
        context: MessageContext,
        terms: WitnessedLezAssetTermsV2,
        target: FinalizedWitnessedAssetTransactionTargetV2,
        finalized_clock: ChainClock,
        scanned_window: DiscoveryWindow,
    ) -> Result<Self, ProtocolValueError> {
        ensure_custom_token_terms(&terms)?;
        validate_scan_coverage(finalized_clock, scanned_window)?;
        Ok(Self {
            context,
            terms,
            target,
            outcome: FinalizedWitnessedAssetScanOutcomeV2::Absent {
                finalized_clock,
                scanned_window,
            },
        })
    }

    /// Creates conservative uncertainty after stable finalized absence.
    ///
    /// # Errors
    ///
    /// Rejects native terms or an incompletely covered window.
    pub fn uncertain(
        context: MessageContext,
        terms: WitnessedLezAssetTermsV2,
        target: FinalizedWitnessedAssetTransactionTargetV2,
        finalized_clock: ChainClock,
        scanned_window: DiscoveryWindow,
    ) -> Result<Self, ProtocolValueError> {
        ensure_custom_token_terms(&terms)?;
        validate_scan_coverage(finalized_clock, scanned_window)?;
        Ok(Self {
            context,
            terms,
            target,
            outcome: FinalizedWitnessedAssetScanOutcomeV2::Uncertain {
                finalized_clock,
                scanned_window,
            },
        })
    }

    /// Creates explicit unavailable token custody-creation coverage.
    ///
    /// # Errors
    ///
    /// Rejects native terms because they have no separate custody-creation effect.
    pub fn unavailable(
        context: MessageContext,
        terms: WitnessedLezAssetTermsV2,
        target: FinalizedWitnessedAssetTransactionTargetV2,
        reason: FinalizedWitnessedAssetUnavailableReasonV2,
    ) -> Result<Self, ProtocolValueError> {
        ensure_custom_token_terms(&terms)?;
        Ok(Self {
            context,
            terms,
            target,
            outcome: FinalizedWitnessedAssetScanOutcomeV2::Unavailable { reason },
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClassifyFinalizedWitnessedAssetCustodyCreationV2ResultWire {
    context: MessageContext,
    terms: WitnessedLezAssetTermsV2,
    target: FinalizedWitnessedAssetTransactionTargetV2,
    outcome: FinalizedWitnessedAssetScanOutcomeV2<FinalizedWitnessedAssetCustodyCreationFactsV2>,
}

impl<'de> Deserialize<'de> for ClassifyFinalizedWitnessedAssetCustodyCreationV2Result {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let wire =
            ClassifyFinalizedWitnessedAssetCustodyCreationV2ResultWire::deserialize(deserializer)?;
        let result = Self {
            context: wire.context,
            terms: wire.terms,
            target: wire.target,
            outcome: wire.outcome,
        };
        validate_custody_creation_result(&result).map_err(serde::de::Error::custom)?;
        Ok(result)
    }
}

fn ensure_custom_token_terms(terms: &WitnessedLezAssetTermsV2) -> Result<(), ProtocolValueError> {
    ensure(
        matches!(terms.asset(), WitnessedLezAssetV2::CustomToken(_)),
        "custom-token-only effect",
    )
}

fn validate_custody_creation_result(
    result: &ClassifyFinalizedWitnessedAssetCustodyCreationV2Result,
) -> Result<(), ProtocolValueError> {
    ensure_custom_token_terms(&result.terms)?;
    match &result.outcome {
        FinalizedWitnessedAssetScanOutcomeV2::Found {
            finalized_clock,
            scanned_window,
            facts,
        } => {
            validate_scan_coverage(*finalized_clock, *scanned_window)?;
            validate_finalized_placement(
                &facts.transaction,
                facts.containing_block,
                *finalized_clock,
                *scanned_window,
            )?;
            validate_exact_target(&result.target, &facts.transaction)?;
            let custody = WitnessedAssetCustodyFactsV2::CustomToken(facts.custody.clone());
            validate_asset_state(
                &result.terms,
                &facts.metadata,
                &custody,
                Some(EscrowState::Empty),
                Some(NativeAmount::new(0)),
            )?;
            validate_asset_effect_instruction(
                &result.terms,
                &facts.metadata,
                &facts.instruction,
                WitnessedAssetPrepareStepV2::CreateCustodyAta,
            )?;
            ensure(
                facts.transaction.signer_account_ids.as_slice().is_empty(),
                "permissionless custody signer",
            )
        }
        FinalizedWitnessedAssetScanOutcomeV2::Absent {
            finalized_clock,
            scanned_window,
        }
        | FinalizedWitnessedAssetScanOutcomeV2::Uncertain {
            finalized_clock,
            scanned_window,
        } => validate_scan_coverage(*finalized_clock, *scanned_window),
        FinalizedWitnessedAssetScanOutcomeV2::Unavailable { .. } => Ok(()),
    }
}
