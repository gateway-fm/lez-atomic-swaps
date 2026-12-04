//! Finalized observation of the witnessed (BTC) escrow through the LEZ v0.4.1
//! indexer.
//!
//! The indexer is read through `indexer_service_rpc`'s client and the plain
//! JSON shapes of `indexer_service_protocol` (without its `convert` feature,
//! which would pull the node crates). Every transaction an observer accepts
//! is rebuilt as a `lee::PublicTransaction` from those shapes and hashed
//! again; nothing the indexer claims about a transaction is trusted beyond
//! the bytes that hash to the expected identity.
//!
//! # What an observer reports
//!
//! - **Found** (`PresentExact`): the transaction is included in a finalized
//!   block, its receipt says it succeeded, and the escrow account's state
//!   after that block is the state the transaction must leave.
//! - **Reverted**: the transaction is included and its receipt says its
//!   action failed. Its fee was charged and its signer's nonce consumed;
//!   the result is terminal for those bytes and never becomes Found.
//! - **Absent** (`NotFound`): the transaction is not included anywhere in
//!   the complete, finalized window that was asked for.
//! - **Uncertain**: the indexer has not finalized the whole window yet and
//!   the transaction is not in the finalized prefix.
//!
//! The escrow account of a swap carries both the escrow program's state
//! (actor state under the escrow program's account id) and the custody (its
//! native balance, actor state under the native token program `[0; 32]`).
//! Each is read on its own with `getAccountViewAtBlock`, so a third party's
//! actor states on the same account never reach the observer.

use std::{collections::BTreeMap, fmt, sync::Arc, time::Duration};

use async_trait::async_trait;
use indexer_service_protocol::{
    Account as IndexedAccount, AccountId as IndexedAccountId, Actor as IndexedActor,
    Authority as IndexedAuthority, BedrockStatus, Block, BlockHeader, HashType as IndexedHash,
    PublicAccountEvidence as IndexedEvidence, PublicTransaction as IndexedPublicTransaction,
    SigningKeyState as IndexedKeyState, Transaction as IndexedTransaction,
    TransactionReceipt as IndexedReceipt,
};
use indexer_service_rpc::RpcClient as _;
use jsonrpsee::http_client::{HttpClient, HttpClientBuilder};
use lee::{
    Account, AccountId, Actor, Authority, FeeDeclaration, PublicAccountEvidence,
    PublicExecutionContext, PublicTransaction, RootCall,
    public_transaction::{Message, PublicExecution, WitnessEntry, WitnessSet},
};
use lee_core::{
    account::{ActorState, Nonce},
    program::PdaSeed,
    signing_key::{KeyType, SigningKeyState},
};
use lez_bridge_protocol::{
    AccountIds, AggregateBip340Signature, ChainClock, ChainPosition, ChainTip,
    ClassifyFinalizedWitnessedClaimResult, ClassifyFinalizedWitnessedFundingResult,
    ClassifyFinalizedWitnessedInitializationRequest,
    ClassifyFinalizedWitnessedInitializationResult, DiscoveryWindow, EscrowState as StateFacts,
    FinalizedBlockIdentity, FinalizedWitnessedClaimFacts, FinalizedWitnessedClaimObservationTarget,
    FinalizedWitnessedClaimScanOutcome, FinalizedWitnessedFundingFacts,
    FinalizedWitnessedFundingObservationTarget, FinalizedWitnessedFundingScanOutcome,
    FinalizedWitnessedInitializationFacts, Hex32, NativeCustodyFacts, NativeFundInstructionFacts,
    ObserveFinalizedWitnessedClaimRequest, ObserveFinalizedWitnessedClaimResult,
    ObserveFinalizedWitnessedFundingRequest, ObserveFinalizedWitnessedFundingResult,
    ObservedTransactionFacts, PreparedTransaction, PreparedWitnessedClaim, RuntimeDescriptor,
    TransactionId, WitnessedClaimInstructionFacts, WitnessedEscrowMetadataFacts,
    WitnessedNativeEscrowTerms, WitnessedNativeInitializeInstructionFacts,
};
use lez_escrow::{
    ClaimAuthority, ESCROW_STATE_VERSION, EscrowState, EscrowStatus, Message as EscrowMessage,
    WITNESSED_FEE_BUDGET, witnessed_account_id,
};

use crate::{
    RuntimeBoundaryError, decode_prepared_for_signer, descriptor_zone, prepared_from_transaction,
    transactions::{EscrowAddress, aggregate_signed_digest, aggregate_witness},
    validate_loopback_http_endpoint,
};

const MAX_INDEXER_REQUEST_BYTES: u32 = 2_800_000;
const MAX_INDEXER_RESPONSE_BYTES: u32 = 8 * 1024 * 1024;
const INDEXER_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const INDEXER_MAX_CONCURRENT_REQUESTS: usize = 1;
const HISTORICAL_ACCOUNT_REQUEST_TIMEOUT: Duration = Duration::from_secs(90);
const HISTORICAL_ACCOUNT_MAX_CONCURRENT_REQUESTS: usize = 3;

/// The first block of a LEZ v0.4.1 chain.
const GENESIS_BLOCK_ID: u64 = lee::GENESIS_BLOCK_ID;

/// Why a finalized observation produced no result.
///
/// Every variant fails closed: none of them is a statement that a
/// transaction is absent.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ObservationError {
    /// The request does not match this observer's role, signer or runtime.
    #[error("the observation request does not match the observer's role, signer or runtime")]
    Planner,
    /// The indexer did not answer, or has not finalized what was asked for.
    #[error("the LEZ v0.4.1 indexer observation is unavailable")]
    Unavailable,
    /// The finalized tip or a pinned block changed while the observation was assembled.
    #[error("the finalized tip moved during the observation")]
    MovingTip,
    /// Block, transaction, receipt or account facts are malformed or contradict the request.
    #[error("the LEZ v0.4.1 indexer returned invalid observation facts")]
    InvalidObservation,
    /// More than one included transaction matched a terms-based target.
    #[error("the finalized terms discovery was ambiguous")]
    AmbiguousDiscovery,
    /// An included transaction for the same swap and step differs from the expected one.
    #[error("the finalized terms discovery conflicted with the expected transaction")]
    ConflictingDiscovery,
    /// A found-only observation found the transaction included and reverted:
    /// it is terminal for those bytes.
    #[error("the observed transaction is included and reverted")]
    Reverted,
}

impl From<RuntimeBoundaryError> for ObservationError {
    fn from(value: RuntimeBoundaryError) -> Self {
        match value {
            RuntimeBoundaryError::InconsistentSnapshot => Self::MovingTip,
            RuntimeBoundaryError::NodeUnavailable => Self::Unavailable,
            RuntimeBoundaryError::WrongCompatibility
            | RuntimeBoundaryError::WrongRole
            | RuntimeBoundaryError::WrongSigner
            | RuntimeBoundaryError::InvalidRuntimeIdentity
            | RuntimeBoundaryError::InvalidNodeEndpoint => Self::Planner,
            _ => Self::InvalidObservation,
        }
    }
}

/// One account as the indexer held it after a finalized block.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum HistoricalAccount {
    /// No such account existed after that block.
    Absent,
    /// The account existed; for a view, only the selected actor state is
    /// present.
    Present(Account),
}

impl HistoricalAccount {
    pub(crate) fn require_present(self) -> Result<Account, ObservationError> {
        match self {
            Self::Present(account) => Ok(account),
            Self::Absent => Err(ObservationError::InvalidObservation),
        }
    }

    /// The account's nonce; 0 for an account that does not exist.
    #[must_use]
    pub const fn nonce(&self) -> u128 {
        match self {
            Self::Absent => 0,
            Self::Present(account) => account.nonce.0,
        }
    }
}

/// Narrow read-only boundary to the LEZ v0.4.1 indexer used by every
/// finalized observer.
#[async_trait]
pub trait FinalizedIndexerApi: Send + Sync + fmt::Debug {
    /// `getLastFinalizedBlockId`: the indexer's latest finalized block id.
    async fn last_finalized_block_id(&self) -> Result<Option<u64>, ObservationError>;

    /// `getBlockById`: one block by id.
    async fn block_by_id(&self, block_id: u64) -> Result<Option<Block>, ObservationError>;

    /// `getBlockByHash`: one block, read independently by its hash.
    async fn block_by_hash(&self, block_hash: [u8; 32]) -> Result<Option<Block>, ObservationError>;

    /// `getAccountViewAtBlock`: the account's nonce and the one actor state
    /// `actor` selects, as they were after block `block_id`.
    async fn account_view_at_block(
        &self,
        actor: Actor,
        block_id: u64,
    ) -> Result<HistoricalAccount, ObservationError>;

    /// `getBlocks`: up to `limit` blocks below `before` in one call, newest
    /// first. `None` when this boundary has no such read; callers then read
    /// block by block. Nothing returned here is trusted until
    /// `read_finalized_run` has checked it.
    async fn blocks_before(
        &self,
        _before: u64,
        _limit: u64,
    ) -> Result<Option<Vec<Block>>, ObservationError> {
        Ok(None)
    }
}

/// Most blocks asked for in one `getBlocks` call. An empty devnet block is a
/// few hundred bytes of JSON; 64 keeps a run of full blocks well inside the
/// indexer client's response limit, and a run that does not fit is read block
/// by block instead.
const FINALIZED_RUN_BATCH_BLOCKS: u64 = 64;

/// Reads the finalized blocks `start..=end` in height order.
///
/// Every block is checked as [`read_finalized_block`] checks it, except that
/// the second, by-hash read of each block is replaced by the hash link: each
/// block's `prev_block_hash` must be the hash of the block before it (and of
/// `linked_to`, when given, for the first one), and the last block is read
/// again by its hash. The run is therefore one hash-linked finalized chain
/// ending at a block the indexer serves by hash. It costs one call per
/// [`FINALIZED_RUN_BATCH_BLOCKS`] blocks plus one, instead of two per block.
/// A boundary without the batch read, or a batch the indexer does not answer,
/// falls back to [`read_finalized_block`] for each block.
pub(crate) async fn read_finalized_run(
    indexer: &dyn FinalizedIndexerApi,
    start: u64,
    end: u64,
    linked_to: Option<IndexedHash>,
) -> Result<Vec<Block>, ObservationError> {
    if end < start {
        return Ok(Vec::new());
    }
    let capacity = usize::try_from(end - start + 1).map_err(|_| ObservationError::Unavailable)?;
    let mut blocks: Vec<Block> = Vec::with_capacity(capacity);
    let mut previous_hash = linked_to;
    let mut next = start;
    let mut batched = false;
    while next <= end {
        let chunk_end = end.min(next.saturating_add(FINALIZED_RUN_BATCH_BLOCKS - 1));
        let chunk = if let Some(chunk) = read_finalized_batch(indexer, next, chunk_end).await {
            batched = true;
            chunk
        } else {
            let mut single = Vec::new();
            for block_id in next..=chunk_end {
                single.push(read_finalized_block(indexer, block_id).await?);
            }
            single
        };
        for (expected_id, block) in (next..=chunk_end).zip(chunk) {
            if block.header.block_id != expected_id
                || block.bedrock_status != BedrockStatus::Finalized
                || previous_hash.is_some_and(|hash| block.header.prev_block_hash != hash)
            {
                return Err(ObservationError::InvalidObservation);
            }
            previous_hash = Some(block.header.hash);
            blocks.push(block);
        }
        next = chunk_end + 1;
    }
    if blocks.len() != capacity {
        return Err(ObservationError::Unavailable);
    }
    if batched {
        let last = blocks.last().ok_or(ObservationError::Unavailable)?;
        let by_hash = indexer
            .block_by_hash(last.header.hash.0)
            .await?
            .ok_or(ObservationError::Unavailable)?;
        if &by_hash != last {
            return Err(ObservationError::InvalidObservation);
        }
    }
    Ok(blocks)
}

/// One `getBlocks` read of `start..=end`, in height order, or `None` when the
/// boundary has no batch read or did not answer with exactly that run.
async fn read_finalized_batch(
    indexer: &dyn FinalizedIndexerApi,
    start: u64,
    end: u64,
) -> Option<Vec<Block>> {
    let limit = end - start + 1;
    let mut blocks = indexer
        .blocks_before(end.checked_add(1)?, limit)
        .await
        .ok()??;
    if u64::try_from(blocks.len()).ok()? != limit {
        return None;
    }
    blocks.reverse();
    Some(blocks)
}

pub(crate) struct StableFinalizedWindow {
    pub(crate) blocks: Vec<Block>,
    pub(crate) finalized_clock: ChainClock,
    pub(crate) finalized_tip: Block,
    pub(crate) requested_end: u64,
}

impl StableFinalizedWindow {
    pub(crate) fn block(&self, block_id: u64) -> Result<&Block, ObservationError> {
        self.blocks
            .iter()
            .find(|block| block.header.block_id == block_id)
            .ok_or(ObservationError::Unavailable)
    }

    pub(crate) fn requested_end_block(&self) -> Result<&Block, ObservationError> {
        self.block(self.requested_end)
    }

    pub(crate) fn requested_end_clock(&self) -> Result<ChainClock, ObservationError> {
        Ok(block_clock(&self.requested_end_block()?.header))
    }

    pub(crate) async fn confirm_requested_end(
        &self,
        indexer: &dyn FinalizedIndexerApi,
    ) -> Result<(), ObservationError> {
        self.confirm_block(indexer, self.requested_end).await
    }

    pub(crate) async fn confirm_block(
        &self,
        indexer: &dyn FinalizedIndexerApi,
        block_id: u64,
    ) -> Result<(), ObservationError> {
        let expected = self.block(block_id)?;
        let observed = read_finalized_block(indexer, block_id).await?;
        if &observed != expected {
            return Err(ObservationError::MovingTip);
        }
        Ok(())
    }

    pub(crate) async fn confirm_pinned_snapshot(
        &self,
        indexer: &dyn FinalizedIndexerApi,
    ) -> Result<(), ObservationError> {
        let finalized_after = indexer
            .last_finalized_block_id()
            .await?
            .ok_or(ObservationError::Unavailable)?;
        if finalized_after < self.finalized_tip.header.block_id {
            return Err(ObservationError::MovingTip);
        }
        self.confirm_block(indexer, self.finalized_tip.header.block_id)
            .await
    }
}

/// The clock a block header commits to.
pub(crate) fn block_clock(header: &BlockHeader) -> ChainClock {
    ChainClock::new(
        Hex32::from_bytes(header.hash.0),
        header.block_id,
        header.timestamp,
    )
}

/// Checks that the indexer's finalized genesis block is the descriptor's:
/// an indexer of another chain (or of a chain recreated on the same channel)
/// is refused before anything it says is used.
pub(crate) async fn require_genesis(
    indexer: &dyn FinalizedIndexerApi,
    expected_genesis_hash: Hex32,
) -> Result<(), ObservationError> {
    if expected_genesis_hash == Hex32::from_bytes([0; 32]) {
        return Err(ObservationError::InvalidObservation);
    }
    let genesis = read_finalized_block(indexer, GENESIS_BLOCK_ID).await?;
    if genesis.header.hash.0 != *expected_genesis_hash.as_bytes() {
        return Err(ObservationError::InvalidObservation);
    }
    Ok(())
}

/// Reads the finalized prefix of `authorized_window` on the chain whose
/// genesis block is `expected_genesis_hash`: the window itself when the
/// indexer has finalized all of it (`true`), else the finalized part.
pub(crate) async fn read_stable_finalized_prefix(
    indexer: &dyn FinalizedIndexerApi,
    expected_genesis_hash: Hex32,
    authorized_window: DiscoveryWindow,
) -> Result<(StableFinalizedWindow, DiscoveryWindow, bool), ObservationError> {
    require_genesis(indexer, expected_genesis_hash).await?;
    let finalized_before = indexer
        .last_finalized_block_id()
        .await?
        .ok_or(ObservationError::Unavailable)?;
    let start_height = authorized_window.start_height();
    if finalized_before < start_height {
        return Err(ObservationError::Unavailable);
    }
    let authorized_end = start_height
        .checked_add(u64::from(authorized_window.max_blocks() - 1))
        .ok_or(ObservationError::InvalidObservation)?;
    let prefix_end = authorized_end.min(finalized_before);
    let prefix_blocks = prefix_end
        .checked_sub(start_height)
        .and_then(|distance| distance.checked_add(1))
        .ok_or(ObservationError::InvalidObservation)?;
    let scanned_window = DiscoveryWindow::new(
        start_height,
        u32::try_from(prefix_blocks).map_err(|_| ObservationError::Unavailable)?,
    )
    .map_err(|_| ObservationError::InvalidObservation)?;
    let stable = read_fixed_finalized_window(indexer, scanned_window).await?;

    Ok((stable, scanned_window, prefix_end == authorized_end))
}

/// Complete finalized-clock samples taken before a moving finalized tip is
/// reported. The devnet finalizes a block about every two seconds while one
/// sample is six indexer reads, so a sample can straddle one advance; a fresh
/// sample right after it almost always sees a still tip.
const FINALIZED_CLOCK_SAMPLE_ATTEMPTS: u32 = 5;

/// Pause before a fresh sample, so an indexer catching up in a burst settles.
const FINALIZED_CLOCK_SAMPLE_PAUSE: Duration = Duration::from_millis(200);

/// Reads one fail-closed finalized clock whose indexer chain is bound to the
/// runtime descriptor's exact genesis hash.
///
/// The finalized tip must remain unchanged for the complete sample. This
/// avoids authorizing from an internally stale bracket; the escrow program
/// remains the definitive deadline enforcement. The tip may advance after
/// return, so callers must not claim an atomic clock-and-send snapshot.
///
/// A sample whose finalized tip moved is discarded whole and taken again, a
/// bounded number of times; nothing read under one tip is combined with a
/// read under another.
///
/// # Errors
///
/// Returns [`ObservationError::Unavailable`] when the indexer is unavailable,
/// [`ObservationError::InvalidObservation`] for another genesis or invalid
/// finalized block facts, and [`ObservationError::MovingTip`] when the
/// finalized tip moved during every sample.
pub async fn read_genesis_bound_finalized_clock(
    indexer: &dyn FinalizedIndexerApi,
    expected_genesis_hash: Hex32,
) -> Result<ChainClock, ObservationError> {
    let mut attempt = 1;
    loop {
        match sample_genesis_bound_finalized_clock(indexer, expected_genesis_hash).await {
            Err(ObservationError::MovingTip) if attempt < FINALIZED_CLOCK_SAMPLE_ATTEMPTS => {
                attempt += 1;
                tokio::time::sleep(FINALIZED_CLOCK_SAMPLE_PAUSE).await;
            }
            sampled => return sampled,
        }
    }
}

/// One complete sample of [`read_genesis_bound_finalized_clock`].
async fn sample_genesis_bound_finalized_clock(
    indexer: &dyn FinalizedIndexerApi,
    expected_genesis_hash: Hex32,
) -> Result<ChainClock, ObservationError> {
    if expected_genesis_hash == Hex32::from_bytes([0; 32]) {
        return Err(ObservationError::InvalidObservation);
    }
    let finalized_before = indexer
        .last_finalized_block_id()
        .await?
        .ok_or(ObservationError::Unavailable)?;
    if finalized_before < GENESIS_BLOCK_ID {
        return Err(ObservationError::InvalidObservation);
    }

    let genesis_before = read_finalized_block(indexer, GENESIS_BLOCK_ID).await?;
    if genesis_before.header.hash.0 != *expected_genesis_hash.as_bytes() {
        return Err(ObservationError::InvalidObservation);
    }
    let tip_before = read_finalized_block(indexer, finalized_before).await?;
    if tip_before.header.hash.0 == [0; 32] || tip_before.header.timestamp == 0 {
        return Err(ObservationError::InvalidObservation);
    }

    let genesis_after = read_finalized_block(indexer, GENESIS_BLOCK_ID).await?;
    let tip_after = read_finalized_block(indexer, finalized_before).await?;
    if genesis_after != genesis_before || tip_after != tip_before {
        return Err(ObservationError::MovingTip);
    }
    let finalized_after = indexer
        .last_finalized_block_id()
        .await?
        .ok_or(ObservationError::Unavailable)?;
    if finalized_after != finalized_before {
        return Err(ObservationError::MovingTip);
    }

    Ok(block_clock(&tip_before.header))
}

pub(crate) async fn read_fixed_finalized_window(
    indexer: &dyn FinalizedIndexerApi,
    window: DiscoveryWindow,
) -> Result<StableFinalizedWindow, ObservationError> {
    let finalized_tip = indexer
        .last_finalized_block_id()
        .await?
        .ok_or(ObservationError::Unavailable)?;
    let requested_end = window
        .start_height()
        .checked_add(u64::from(window.max_blocks() - 1))
        .ok_or(ObservationError::InvalidObservation)?;
    if requested_end > finalized_tip {
        return Err(ObservationError::Unavailable);
    }

    let blocks = read_finalized_run(indexer, window.start_height(), requested_end, None).await?;
    let requested_end_block = blocks
        .last()
        .cloned()
        .ok_or(ObservationError::Unavailable)?;
    let confirmed_end = read_finalized_block(indexer, requested_end).await?;
    if confirmed_end != requested_end_block {
        return Err(ObservationError::MovingTip);
    }

    Ok(StableFinalizedWindow {
        finalized_clock: block_clock(&requested_end_block.header),
        finalized_tip: requested_end_block,
        blocks,
        requested_end,
    })
}

pub(crate) async fn read_finalized_block(
    indexer: &dyn FinalizedIndexerApi,
    block_id: u64,
) -> Result<Block, ObservationError> {
    let by_id = indexer
        .block_by_id(block_id)
        .await?
        .ok_or(ObservationError::Unavailable)?;
    if by_id.header.block_id != block_id || by_id.bedrock_status != BedrockStatus::Finalized {
        return Err(ObservationError::InvalidObservation);
    }
    let by_hash = indexer
        .block_by_hash(by_id.header.hash.0)
        .await?
        .ok_or(ObservationError::Unavailable)?;
    if by_hash != by_id {
        return Err(ObservationError::InvalidObservation);
    }
    Ok(by_id)
}

fn build_indexer_client(
    endpoint: &str,
    request_timeout: Duration,
    max_concurrent_requests: usize,
) -> Result<HttpClient, RuntimeBoundaryError> {
    HttpClientBuilder::default()
        .max_request_size(MAX_INDEXER_REQUEST_BYTES)
        .max_response_size(MAX_INDEXER_RESPONSE_BYTES)
        .request_timeout(request_timeout)
        .max_concurrent_requests(max_concurrent_requests)
        .build(endpoint)
        .map_err(|_| RuntimeBoundaryError::InvalidNodeEndpoint)
}

/// Direct, bounded, no-retry client of the LEZ v0.4.1 indexer RPC.
#[derive(Clone)]
pub struct OfficialIndexerRpc {
    client: HttpClient,
    historical_account_client: HttpClient,
}

impl fmt::Debug for OfficialIndexerRpc {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("OfficialIndexerRpc")
            .finish_non_exhaustive()
    }
}

impl OfficialIndexerRpc {
    /// Connects to an explicit literal-loopback indexer endpoint without I/O or retries.
    ///
    /// # Errors
    ///
    /// Rejects non-loopback, non-HTTP, or otherwise invalid endpoint configuration.
    pub fn connect_local(endpoint: &str) -> Result<Self, RuntimeBoundaryError> {
        validate_loopback_http_endpoint(endpoint)?;
        Self::connect(endpoint)
    }

    /// Connects to the exact allowlisted official public LEZ node origin.
    ///
    /// # Errors
    ///
    /// Rejects every endpoint outside the pinned official-public origin allowlist.
    pub fn connect_official_public(endpoint: &str) -> Result<Self, RuntimeBoundaryError> {
        crate::OfficialNodeRpc::validate_official_public_endpoint(endpoint)?;
        Self::connect(endpoint)
    }

    fn connect(endpoint: &str) -> Result<Self, RuntimeBoundaryError> {
        let client = build_indexer_client(
            endpoint,
            INDEXER_REQUEST_TIMEOUT,
            INDEXER_MAX_CONCURRENT_REQUESTS,
        )?;
        let historical_account_client = build_indexer_client(
            endpoint,
            HISTORICAL_ACCOUNT_REQUEST_TIMEOUT,
            HISTORICAL_ACCOUNT_MAX_CONCURRENT_REQUESTS,
        )?;
        Ok(Self {
            client,
            historical_account_client,
        })
    }
}

#[async_trait]
impl FinalizedIndexerApi for OfficialIndexerRpc {
    async fn last_finalized_block_id(&self) -> Result<Option<u64>, ObservationError> {
        self.client
            .get_last_finalized_block_id()
            .await
            .map_err(|_| ObservationError::Unavailable)
    }

    async fn block_by_id(&self, block_id: u64) -> Result<Option<Block>, ObservationError> {
        self.client
            .get_block_by_id(block_id)
            .await
            .map_err(|_| ObservationError::Unavailable)
    }

    async fn block_by_hash(&self, block_hash: [u8; 32]) -> Result<Option<Block>, ObservationError> {
        self.client
            .get_block_by_hash(IndexedHash(block_hash))
            .await
            .map_err(|_| ObservationError::Unavailable)
    }

    async fn blocks_before(
        &self,
        before: u64,
        limit: u64,
    ) -> Result<Option<Vec<Block>>, ObservationError> {
        self.client
            .get_blocks(Some(before), limit)
            .await
            .map(Some)
            .map_err(|_| ObservationError::Unavailable)
    }

    async fn account_view_at_block(
        &self,
        actor: Actor,
        block_id: u64,
    ) -> Result<HistoricalAccount, ObservationError> {
        let account = self
            .historical_account_client
            .get_account_view_at_block(indexed_actor(actor), block_id)
            .await
            .map_err(|_| ObservationError::Unavailable)?;
        account.map_or(Ok(HistoricalAccount::Absent), |account| {
            historical_view(actor, account).map(HistoricalAccount::Present)
        })
    }
}

fn indexed_account_id(account_id: AccountId) -> IndexedAccountId {
    IndexedAccountId {
        value: account_id.into_value(),
    }
}

/// The indexer's selector of `actor`.
#[must_use]
pub fn indexed_actor(actor: Actor) -> IndexedActor {
    IndexedActor {
        account_id: indexed_account_id(actor.account_id),
        program_account_id: indexed_account_id(actor.program_account_id),
    }
}

/// The account a view of `actor` returned, refusing one that carries an
/// actor state the view did not select.
fn historical_view(actor: Actor, account: IndexedAccount) -> Result<Account, ObservationError> {
    let mut actor_states = BTreeMap::new();
    for (program, state) in account.data.actor_states {
        let program = AccountId::new(program.value);
        if program != actor.program_account_id {
            return Err(ObservationError::InvalidObservation);
        }
        if !state.0.is_empty() {
            actor_states.insert(program, ActorState::from(state.0));
        }
    }
    Ok(Account {
        nonce: Nonce(account.nonce),
        data: lee::AccountData { actor_states },
    })
}

const fn lee_key(key: &IndexedKeyState) -> SigningKeyState {
    SigningKeyState {
        key_type: match key.key_type {
            indexer_service_protocol::KeyType::Schnorr => KeyType::Schnorr,
        },
        key_commitment: key.key_commitment,
    }
}

const fn lee_actor(actor: &IndexedActor) -> Actor {
    Actor::new(
        AccountId::new(actor.account_id.value),
        AccountId::new(actor.program_account_id.value),
    )
}

/// Rebuilds the `lee` public transaction from the indexer's JSON shape.
///
/// The result is hashed again by every caller; an indexer that lists the
/// same actor or nonce twice, or carries a proof on a public transaction,
/// is refused here.
///
/// # Errors
///
/// Returns [`ObservationError::InvalidObservation`] for a shape no public
/// transaction has.
pub fn decode_indexed_public(
    indexed: &IndexedPublicTransaction,
) -> Result<PublicTransaction, ObservationError> {
    let invalid = |_| ObservationError::InvalidObservation;
    if indexed.witness_set.proof.is_some() {
        return Err(ObservationError::InvalidObservation);
    }
    let message = &indexed.message;
    let context = &message.public_context;
    let actors = lee::actor_map(context.actors.iter().map(|declared| {
        (
            lee_actor(&declared.actor),
            match declared.authority {
                IndexedAuthority::None => Authority::None,
                IndexedAuthority::Signer => Authority::Signer,
            },
        )
    }))
    .map_err(invalid)?;
    let public_context = PublicExecutionContext {
        actors,
        authorized_accounts: context
            .authorized_accounts
            .iter()
            .map(|account| AccountId::new(account.value))
            .collect(),
        promotions: context.promotions.iter().copied().collect(),
        private_signers: context.private_signers.iter().map(lee_actor).collect(),
    };
    let nonces = lee::nonce_map(
        message
            .nonces
            .iter()
            .map(|(account, nonce)| (AccountId::new(account.value), Nonce(*nonce))),
    )
    .map_err(invalid)?;
    let fee = message.fee.as_ref().map(|fee| {
        FeeDeclaration::new(
            AccountId::new(fee.payer.value),
            fee.gas_limit,
            fee.tip,
            fee.max_fee,
        )
    });
    let admission_evidence = message
        .admission_evidence
        .iter()
        .map(|evidence| match evidence {
            IndexedEvidence::Key(key) => PublicAccountEvidence::Key(lee_key(key)),
            IndexedEvidence::Pda { program, seed } => PublicAccountEvidence::Pda {
                program: AccountId::new(program.value),
                seed: PdaSeed::new(seed.0),
            },
        })
        .collect();
    let lee_message = Message {
        public_context,
        execution: PublicExecution {
            root: RootCall {
                to: lee_actor(&message.root.to),
                message: message.root.message.clone(),
            },
        },
        nonces,
        fee,
        admission_evidence,
    };
    let entries = indexed
        .witness_set
        .entries
        .iter()
        .map(|entry| WitnessEntry {
            auth_data: entry.auth_data.clone(),
            next: lee_key(&entry.next),
        })
        .collect();
    Ok(PublicTransaction::new(
        lee_message,
        WitnessSet::from_raw_parts(entries),
    ))
}

/// One included public transaction of a finalized block, rebuilt and
/// hashed again, with its receipt.
#[derive(Clone, Debug)]
pub(crate) struct IncludedTransaction {
    pub(crate) transaction: PublicTransaction,
    pub(crate) prepared: PreparedTransaction,
    pub(crate) succeeded: bool,
    pub(crate) header: BlockHeader,
    pub(crate) index: u32,
}

/// The public transaction at `index` of `block` when it carries a receipt,
/// for a scan that discovers transactions by what they do.
///
/// LEZ v0.4.1 ends every block with its fee and clock transactions
/// (`lez/common/src/transaction.rs`: pushed last, with an empty witness
/// set), which have no receipt: the indexer's `receipts` run parallel to the
/// block's user transactions only, and every user transaction carries its fee
/// payer's witness. A transaction past the receipts is skipped only when it
/// is such a system transaction, a public one with no witness entry; one
/// that carries a witness, or a privacy-preserving one, without its receipt
/// fails the scan: a role's transaction is never skipped. A transaction a
/// request names by its id is read wherever it stands, and refused without a
/// receipt.
///
/// # Errors
///
/// [`ObservationError::InvalidObservation`] for a transaction without a
/// receipt that is not a block's fee or clock transaction.
pub(crate) fn receipted_public<'a>(
    block: &'a Block,
    index: usize,
    transaction: &'a IndexedTransaction,
) -> Result<Option<&'a IndexedPublicTransaction>, ObservationError> {
    if index < block.body.receipts.len() {
        return Ok(match transaction {
            IndexedTransaction::Public(public) => Some(public),
            IndexedTransaction::PrivacyPreserving(_) => None,
        });
    }
    match transaction {
        IndexedTransaction::Public(public) if public.witness_set.entries.is_empty() => Ok(None),
        _ => Err(ObservationError::InvalidObservation),
    }
}

impl IncludedTransaction {
    /// The transaction at `index` of `block`, which the indexer lists under
    /// `indexed.hash`.
    ///
    /// The rebuilt transaction must hash to the listed hash, and a user
    /// transaction has a receipt at its own position.
    pub(crate) fn read(
        block: &Block,
        index: usize,
        indexed: &IndexedPublicTransaction,
    ) -> Result<Self, ObservationError> {
        let transaction = decode_indexed_public(indexed)?;
        if transaction.hash() != indexed.hash.0 {
            return Err(ObservationError::InvalidObservation);
        }
        let receipt: &IndexedReceipt = block
            .body
            .receipts
            .get(index)
            .ok_or(ObservationError::InvalidObservation)?;
        let prepared = prepared_from_transaction(&transaction)
            .map_err(|_| ObservationError::InvalidObservation)?;
        Ok(Self {
            transaction,
            prepared,
            succeeded: receipt.success,
            header: block.header.clone(),
            index: u32::try_from(index).map_err(|_| ObservationError::InvalidObservation)?,
        })
    }

    pub(crate) fn transaction_id(&self) -> TransactionId {
        self.prepared.transaction_id
    }

    pub(crate) fn position(&self) -> ChainPosition {
        ChainPosition::new(
            Hex32::from_bytes(self.header.hash.0),
            self.header.block_id,
            self.index,
        )
    }

    pub(crate) fn containing_block(&self) -> FinalizedBlockIdentity {
        FinalizedBlockIdentity::new(
            self.header.block_id,
            Hex32::from_bytes(self.header.hash.0),
            self.header.timestamp,
        )
    }

    /// The transaction facts of a found result, signed by `signers`.
    pub(crate) fn facts(
        &self,
        signers: Vec<Hex32>,
    ) -> Result<ObservedTransactionFacts, ObservationError> {
        Ok(ObservedTransactionFacts::new(
            self.prepared.transaction_id,
            self.prepared.exact_bytes.clone(),
            self.position(),
            AccountIds::new(signers).map_err(|_| ObservationError::InvalidObservation)?,
            true,
            self.succeeded,
        ))
    }
}

/// Whether `transaction` of the indexer has the identity `id`; a privacy
/// preserving transaction with the identity is refused.
pub(crate) fn exact_public(
    transaction: &IndexedTransaction,
    id: TransactionId,
) -> Result<Option<&IndexedPublicTransaction>, ObservationError> {
    if transaction.hash().0 != *id.as_bytes() {
        return Ok(None);
    }
    match transaction {
        IndexedTransaction::Public(public) => Ok(Some(public)),
        IndexedTransaction::PrivacyPreserving(_) => Err(ObservationError::InvalidObservation),
    }
}

/// The escrow account of one swap as it was after a finalized block: the
/// escrow program's state and the custody (the account's native balance).
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct FinalizedEscrow {
    pub(crate) state: Option<EscrowState>,
    pub(crate) balance: u128,
}

/// Reads the escrow account of `address` after block `block_id`, one actor
/// state at a time.
pub(crate) async fn read_escrow_at_block(
    indexer: &dyn FinalizedIndexerApi,
    address: EscrowAddress,
    block_id: u64,
) -> Result<FinalizedEscrow, ObservationError> {
    // The two views are independent reads at one block: they are made
    // together, since one historical read can take seconds.
    let (view, balance) = tokio::try_join!(
        indexer.account_view_at_block(address.actor(), block_id),
        native_balance_at_block(indexer, address.account(), block_id),
    )?;
    let state = match view {
        HistoricalAccount::Absent => None,
        HistoricalAccount::Present(account) => {
            let bytes = account.data.actor_state(address.program);
            if bytes.is_empty() {
                None
            } else {
                Some(
                    borsh::from_slice::<EscrowState>(bytes)
                        .map_err(|_| ObservationError::InvalidObservation)?,
                )
            }
        }
    };
    Ok(FinalizedEscrow { state, balance })
}

/// The native balance of `account_id` after block `block_id`; 0 for an
/// account that does not exist.
pub(crate) async fn native_balance_at_block(
    indexer: &dyn FinalizedIndexerApi,
    account_id: AccountId,
    block_id: u64,
) -> Result<u128, ObservationError> {
    match indexer
        .account_view_at_block(Actor::native_balance(account_id), block_id)
        .await?
    {
        HistoricalAccount::Absent => Ok(0),
        HistoricalAccount::Present(account) => account
            .data
            .native_balance()
            .map_err(|_| ObservationError::InvalidObservation),
    }
}

pub(crate) fn account(value: Hex32) -> AccountId {
    AccountId::new(*value.as_bytes())
}

pub(crate) fn hex(account_id: AccountId) -> Hex32 {
    Hex32::from_bytes(account_id.into_value())
}

/// The native token program's id, under which the custody is read.
pub(crate) const NATIVE_PROGRAM: Hex32 = Hex32::from_bytes([0; 32]);

/// The escrow of witnessed terms under the runtime's escrow program.
pub(crate) fn witnessed_address(
    runtime: &RuntimeDescriptor,
    terms: &WitnessedNativeEscrowTerms,
) -> EscrowAddress {
    EscrowAddress::new(
        account(runtime.escrow_program_id),
        *terms.swap_id().as_bytes(),
    )
}

/// The escrow state witnessed terms leave on the escrow account in `status`.
pub(crate) fn witnessed_state(
    terms: &WitnessedNativeEscrowTerms,
    status: EscrowStatus,
) -> EscrowState {
    let x_only = *terms.aggregate_x_only_public_key().as_bytes();
    EscrowState {
        version: ESCROW_STATE_VERSION,
        swap_id: *terms.swap_id().as_bytes(),
        terms_hash: *terms.terms_hash().as_bytes(),
        claim_authority: ClaimAuthority::AggregateWitness {
            x_only_public_key: x_only,
            account_id: witnessed_account_id(&x_only),
            fee_budget: WITNESSED_FEE_BUDGET,
        },
        depositor: account(terms.depositor_account_id()),
        claimant: account(terms.claimant_account_id()),
        amount: terms.amount().as_u128(),
        refund_at: terms.refund_at_ms(),
        status,
    }
}

/// The finalized escrow's state facts and custody facts, after checking that
/// the state is exactly the one `terms` leave in `status` and, for a funded
/// escrow, that the custody holds at least the amount.
pub(crate) fn witnessed_escrow_facts(
    runtime: &RuntimeDescriptor,
    terms: &WitnessedNativeEscrowTerms,
    escrow: &FinalizedEscrow,
    status: EscrowStatus,
) -> Result<(WitnessedEscrowMetadataFacts, NativeCustodyFacts), ObservationError> {
    if escrow.state.as_ref() != Some(&witnessed_state(terms, status))
        || (status == EscrowStatus::Funded && escrow.balance < terms.amount().as_u128())
    {
        return Err(ObservationError::InvalidObservation);
    }
    let escrow_account = hex(witnessed_address(runtime, terms).account());
    Ok((
        WitnessedEscrowMetadataFacts::from_witnessed_native_terms(
            escrow_account,
            runtime.escrow_program_id,
            escrow_account,
            terms,
            state_facts(status)?,
        ),
        NativeCustodyFacts::new(escrow_account, NATIVE_PROGRAM, escrow.balance),
    ))
}

fn state_facts(status: EscrowStatus) -> Result<StateFacts, ObservationError> {
    match status {
        EscrowStatus::Empty => Ok(StateFacts::Empty),
        EscrowStatus::Funded => Ok(StateFacts::Funded),
        EscrowStatus::Claimed => Ok(StateFacts::Claimed),
        EscrowStatus::Refunded => Ok(StateFacts::Refunded),
        EscrowStatus::XmrClaimAuthorized => Err(ObservationError::InvalidObservation),
    }
}

/// The exact claim message a witnessed claim transcript names: the
/// aggregate-signed `ClaimNativeWitnessed` of `terms`, whose signed digest in
/// the descriptor's zone is the transcript's `message_hash`.
pub(crate) fn witnessed_claim_message(
    runtime: &RuntimeDescriptor,
    terms: &WitnessedNativeEscrowTerms,
    claim: &PreparedWitnessedClaim,
) -> Result<Message, ObservationError> {
    let message: Message = borsh::from_slice(claim.exact_message_bytes.as_slice())
        .map_err(|_| ObservationError::InvalidObservation)?;
    let x_only = *terms.aggregate_x_only_public_key().as_bytes();
    let expected = witnessed_address(runtime, terms).aggregate_ending(
        &EscrowMessage::ClaimNativeWitnessed {
            swap_id: *terms.swap_id().as_bytes(),
        },
        &x_only,
        account(terms.claimant_account_id()),
    );
    if message.to_bytes() != claim.exact_message_bytes.as_slice()
        || message != expected
        || aggregate_signed_digest(&message, &descriptor_zone(runtime), &x_only)
            != *claim.message_hash.as_bytes()
    {
        return Err(ObservationError::InvalidObservation);
    }
    Ok(message)
}

/// Checks that an included claim is the transcript `claim`, completed by the
/// aggregate key of `terms` in the descriptor's zone, and returns the
/// signature.
pub(crate) fn witnessed_claim_signature(
    runtime: &RuntimeDescriptor,
    terms: &WitnessedNativeEscrowTerms,
    claim: &PreparedWitnessedClaim,
    included: &IncludedTransaction,
) -> Result<[u8; 64], ObservationError> {
    let x_only = *terms.aggregate_x_only_public_key().as_bytes();
    let zone = descriptor_zone(runtime);
    decode_prepared_for_signer(&included.prepared, witnessed_account_id(&x_only), &zone)
        .map_err(|_| ObservationError::InvalidObservation)?;
    let [entry] = included.transaction.witness_set().entries() else {
        return Err(ObservationError::InvalidObservation);
    };
    let signature: [u8; 64] = entry
        .auth_data
        .get(33..97)
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or(ObservationError::InvalidObservation)?;
    if included.transaction.witness_set() != &aggregate_witness(&x_only, &signature)
        || included.transaction.message().to_bytes() != claim.exact_message_bytes.as_slice()
    {
        return Err(ObservationError::InvalidObservation);
    }
    Ok(signature)
}

/// Checks the role, signer and runtime of a witnessed request: the observer
/// is one of the two parties and its signer is that party's account.
pub(crate) fn validate_witnessed_party(
    runtime: &RuntimeDescriptor,
    request_runtime: &RuntimeDescriptor,
    context_role: lez_bridge_protocol::Participant,
    terms: &WitnessedNativeEscrowTerms,
) -> Result<(), ObservationError> {
    if request_runtime != runtime || context_role != runtime.sidecar_role {
        return Err(ObservationError::Planner);
    }
    let expected_signer = if runtime.sidecar_role == terms.depositor() {
        terms.depositor_account_id()
    } else if runtime.sidecar_role == terms.claimant() {
        terms.claimant_account_id()
    } else {
        return Err(ObservationError::Planner);
    };
    if runtime.signer_account_id != expected_signer {
        return Err(ObservationError::Planner);
    }
    validate_aggregate_authority(terms)
}

/// The aggregate account the terms name must be the account of their key.
fn validate_aggregate_authority(
    terms: &WitnessedNativeEscrowTerms,
) -> Result<(), ObservationError> {
    let x_only = *terms.aggregate_x_only_public_key().as_bytes();
    lee::PublicKey::try_new(x_only).map_err(|_| ObservationError::InvalidObservation)?;
    if hex(witnessed_account_id(&x_only)) != terms.aggregate_authority_account_id() {
        return Err(ObservationError::InvalidObservation);
    }
    Ok(())
}

/// The escrow message a transaction carries to `address`'s actor, if any.
pub(crate) fn escrow_message_to(
    transaction: &PublicTransaction,
    address: EscrowAddress,
) -> Option<EscrowMessage> {
    let root = &transaction.message().execution.root;
    (root.to == address.actor())
        .then(|| borsh::from_slice(&root.message).ok())
        .flatten()
}

/// The one nonce `message` names, if it names exactly one signer.
pub(crate) fn sole_nonce(message: &Message) -> Option<u128> {
    let mut nonces = message.nonces.values();
    match (nonces.next(), nonces.next()) {
        (Some(nonce), None) => Some(nonce.0),
        _ => None,
    }
}

/// Whether an included transaction is the role-signed `expected` message
/// (built at the transaction's own nonce) signed by `signer` in `zone`.
pub(crate) fn is_role_signed(
    included: &IncludedTransaction,
    signer: AccountId,
    zone: &[u8; 32],
    expected: impl FnOnce(u128) -> Message,
) -> bool {
    let Some(nonce) = sole_nonce(included.transaction.message()) else {
        return false;
    };
    included.transaction.message() == &expected(nonce)
        && decode_prepared_for_signer(&included.prepared, signer, zone).is_ok()
}

/// How the transactions of a window answer one target.
pub(crate) enum Scan {
    Found(IncludedTransaction),
    Reverted(IncludedTransaction),
    None,
}

/// Collects the matches of a target and resolves them.
///
/// A succeeded match is the answer; two are ambiguous. Reverted matches
/// count only when nothing succeeded: a role-signed step may have been
/// planned again after a revert, and the later, succeeded transaction
/// answers the target. The last reverted match is reported.
#[derive(Default)]
pub(crate) struct Matches {
    succeeded: Option<IncludedTransaction>,
    reverted: Option<IncludedTransaction>,
}

impl Matches {
    pub(crate) fn add(&mut self, included: IncludedTransaction) -> Result<(), ObservationError> {
        if included.succeeded {
            if self.succeeded.replace(included).is_some() {
                return Err(ObservationError::AmbiguousDiscovery);
            }
        } else {
            self.reverted = Some(included);
        }
        Ok(())
    }

    pub(crate) fn resolve(self) -> Scan {
        match (self.succeeded, self.reverted) {
            (Some(found), _) => Scan::Found(found),
            (None, Some(reverted)) => Scan::Reverted(reverted),
            (None, None) => Scan::None,
        }
    }
}

/// Fail-closed observer of one exact witnessed claim in one stable finalized window.
pub struct FinalizedWitnessedClaimObserver {
    runtime: RuntimeDescriptor,
    indexer: Arc<dyn FinalizedIndexerApi>,
}

impl fmt::Debug for FinalizedWitnessedClaimObserver {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FinalizedWitnessedClaimObserver")
            .field("runtime", &self.runtime)
            .finish_non_exhaustive()
    }
}

impl FinalizedWitnessedClaimObserver {
    /// Binds one immutable actor/runtime identity to one read-only indexer source.
    pub fn new(runtime: RuntimeDescriptor, indexer: Arc<dyn FinalizedIndexerApi>) -> Self {
        Self { runtime, indexer }
    }

    /// The found-only contract: the claim, or an error.
    ///
    /// # Errors
    ///
    /// Returns every classifier failure, [`ObservationError::Reverted`] for
    /// an included claim that reverted, and [`ObservationError::Unavailable`]
    /// for a claim not (yet) found.
    pub async fn observe(
        &self,
        request: &ObserveFinalizedWitnessedClaimRequest,
    ) -> Result<ObserveFinalizedWitnessedClaimResult, ObservationError> {
        let classified = self.classify(request).await?;
        match classified.outcome {
            FinalizedWitnessedClaimScanOutcome::PresentExact { claim } => {
                Ok(ObserveFinalizedWitnessedClaimResult::new(
                    classified.context,
                    classified.finalized_tip,
                    *claim,
                ))
            }
            FinalizedWitnessedClaimScanOutcome::Reverted { .. } => Err(ObservationError::Reverted),
            FinalizedWitnessedClaimScanOutcome::NotFound
            | FinalizedWitnessedClaimScanOutcome::Uncertain {} => {
                Err(ObservationError::Unavailable)
            }
        }
    }

    /// Classifies the claim in the stable finalized prefix of an authorized window.
    ///
    /// The claim is the aggregate-signed transcript of the request, checked
    /// in the descriptor's zone. Found needs a succeeded receipt and the
    /// escrow left Claimed; a reverted claim is reported as Reverted (its
    /// account's only nonce is spent). A strict-prefix miss is `Uncertain`,
    /// never absence. This method performs no submission.
    ///
    /// # Errors
    ///
    /// Fails closed on role/runtime/transcript/terms drift, an indexer of
    /// another genesis, unavailable finality, by-id/by-hash disagreement,
    /// rebuilt transactions that do not hash to their identity, duplicates,
    /// a post-state other than Claimed, or movement of the pinned prefix.
    pub async fn classify(
        &self,
        request: &ObserveFinalizedWitnessedClaimRequest,
    ) -> Result<ClassifyFinalizedWitnessedClaimResult, ObservationError> {
        let expected = self.validate_request(request)?;
        let (stable, scanned_window, window_complete) = read_stable_finalized_prefix(
            self.indexer.as_ref(),
            self.runtime.genesis_block_hash,
            request.window,
        )
        .await?;
        let address = witnessed_address(&self.runtime, &request.terms);
        let mut matches = Matches::default();
        for block in &stable.blocks {
            for (index, transaction) in block.body.transactions.iter().enumerate() {
                match request.target {
                    FinalizedWitnessedClaimObservationTarget::Exact {
                        claim_transaction_id,
                    } => {
                        if let Some(public) = exact_public(transaction, claim_transaction_id)? {
                            let included = IncludedTransaction::read(block, index, public)?;
                            if included.transaction.message() != &expected {
                                return Err(ObservationError::InvalidObservation);
                            }
                            matches.add(included)?;
                        }
                    }
                    FinalizedWitnessedClaimObservationTarget::DiscoverByTerms => {
                        let Some(public) = receipted_public(block, index, transaction)? else {
                            continue;
                        };
                        let included = IncludedTransaction::read(block, index, public)?;
                        if !matches!(
                            escrow_message_to(&included.transaction, address),
                            Some(EscrowMessage::ClaimNativeWitnessed { .. })
                        ) {
                            continue;
                        }
                        if included.transaction.message() == &expected {
                            matches.add(included)?;
                        } else if included.succeeded {
                            return Err(ObservationError::ConflictingDiscovery);
                        }
                        // A reverted claim of other bytes changed nothing.
                    }
                }
            }
        }

        let outcome = match matches.resolve() {
            Scan::Found(included) => Some(Ok(self.validate_claim(request, &included).await?)),
            Scan::Reverted(included) => {
                self.validate_transcript(request, &included)?;
                Some(Err((included.transaction_id(), included.position())))
            }
            Scan::None => None,
        };

        stable
            .confirm_pinned_snapshot(self.indexer.as_ref())
            .await?;
        let finalized_tip = ChainTip::new(
            stable.finalized_clock.block_hash,
            stable.finalized_clock.height,
        );
        let context = request.context.clone();
        Ok(match outcome {
            Some(Ok(claim)) => ClassifyFinalizedWitnessedClaimResult::present_exact(
                context,
                finalized_tip,
                scanned_window,
                claim,
            ),
            Some(Err((transaction_id, position))) => {
                ClassifyFinalizedWitnessedClaimResult::reverted(
                    context,
                    finalized_tip,
                    scanned_window,
                    transaction_id,
                    position,
                )
            }
            None if window_complete => ClassifyFinalizedWitnessedClaimResult::not_found(
                context,
                finalized_tip,
                scanned_window,
            ),
            None => ClassifyFinalizedWitnessedClaimResult::uncertain(
                context,
                finalized_tip,
                scanned_window,
            ),
        })
    }

    /// Checks the request and returns the exact claim message it names.
    fn validate_request(
        &self,
        request: &ObserveFinalizedWitnessedClaimRequest,
    ) -> Result<Message, ObservationError> {
        validate_witnessed_party(
            &self.runtime,
            &request.runtime,
            request.context.sidecar_role,
            &request.terms,
        )?;
        witnessed_claim_message(&self.runtime, &request.terms, &request.claim)
    }

    /// Checks that the included claim is the transcript, completed by the
    /// aggregate key in the descriptor's zone, and returns the signature.
    fn validate_transcript(
        &self,
        request: &ObserveFinalizedWitnessedClaimRequest,
        included: &IncludedTransaction,
    ) -> Result<[u8; 64], ObservationError> {
        witnessed_claim_signature(&self.runtime, &request.terms, &request.claim, included)
    }

    async fn validate_claim(
        &self,
        request: &ObserveFinalizedWitnessedClaimRequest,
        included: &IncludedTransaction,
    ) -> Result<FinalizedWitnessedClaimFacts, ObservationError> {
        let signature = self.validate_transcript(request, included)?;
        let terms = &request.terms;
        let address = witnessed_address(&self.runtime, terms);
        let escrow =
            read_escrow_at_block(self.indexer.as_ref(), address, included.header.block_id).await?;
        let (metadata, custody) =
            witnessed_escrow_facts(&self.runtime, terms, &escrow, EscrowStatus::Claimed)?;
        let escrow_account = hex(address.account());
        let ordered_account_ids = AccountIds::new(vec![
            escrow_account,
            escrow_account,
            terms.claimant_account_id(),
            terms.aggregate_authority_account_id(),
        ])
        .map_err(|_| ObservationError::InvalidObservation)?;
        Ok(FinalizedWitnessedClaimFacts::new(
            included.facts(vec![terms.aggregate_authority_account_id()])?,
            WitnessedClaimInstructionFacts::new(
                self.runtime.escrow_program_id,
                ordered_account_ids,
                terms.swap_id(),
                terms.claimant_account_id(),
                terms.aggregate_authority_account_id(),
                request.claim.clone(),
            ),
            AggregateBip340Signature::from_bytes(signature),
            included.containing_block(),
            metadata,
            custody,
        ))
    }
}

/// The `InitializeNativeWitnessed` message of `terms` at `nonce`.
pub(crate) fn witnessed_initialization(
    runtime: &RuntimeDescriptor,
    terms: &WitnessedNativeEscrowTerms,
    nonce: u128,
) -> Message {
    let depositor = account(terms.depositor_account_id());
    witnessed_address(runtime, terms).initialize(
        &EscrowMessage::InitializeNativeWitnessed {
            swap_id: *terms.swap_id().as_bytes(),
            terms_hash: *terms.terms_hash().as_bytes(),
            aggregate_x_only_public_key: *terms.aggregate_x_only_public_key().as_bytes(),
            depositor,
            claimant: account(terms.claimant_account_id()),
            amount: terms.amount().as_u128(),
            refund_at: terms.refund_at_ms(),
            claim_fee_budget: WITNESSED_FEE_BUDGET,
        },
        depositor,
        nonce,
    )
}

/// The `FundNative` message of witnessed `terms` at `nonce`.
pub(crate) fn witnessed_funding(
    runtime: &RuntimeDescriptor,
    terms: &WitnessedNativeEscrowTerms,
    nonce: u128,
) -> Message {
    witnessed_address(runtime, terms).fund(
        account(terms.depositor_account_id()),
        nonce,
        &[*terms.aggregate_x_only_public_key().as_bytes()],
    )
}

/// Fail-closed observer of one exact witnessed initialization in finalized ancestry.
pub struct FinalizedWitnessedInitializationObserver {
    runtime: RuntimeDescriptor,
    indexer: Arc<dyn FinalizedIndexerApi>,
}

impl fmt::Debug for FinalizedWitnessedInitializationObserver {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FinalizedWitnessedInitializationObserver")
            .field("runtime", &self.runtime)
            .finish_non_exhaustive()
    }
}

impl FinalizedWitnessedInitializationObserver {
    /// Binds one immutable depositor/runtime identity to one read-only finalized source.
    pub fn new(runtime: RuntimeDescriptor, indexer: Arc<dyn FinalizedIndexerApi>) -> Self {
        Self { runtime, indexer }
    }

    /// Classifies the caller-owned exact initialization in stable finalized ancestry.
    ///
    /// Found needs a succeeded receipt and the escrow left Empty; an
    /// included, reverted initialization is reported as Reverted. A miss is
    /// deliberately `Uncertain`: the composed runtime also performs the
    /// exact current lookup before treating the initialization as absent.
    ///
    /// # Errors
    ///
    /// Fails closed on actor/runtime drift, an indexer of another genesis,
    /// incomplete or moving finalized history, exact-byte substitution,
    /// signer/message drift, a conflicting succeeded initialization of the
    /// same swap, or a post-state other than Empty.
    pub async fn classify(
        &self,
        request: &ClassifyFinalizedWitnessedInitializationRequest,
    ) -> Result<ClassifyFinalizedWitnessedInitializationResult, ObservationError> {
        self.validate_request(request)?;
        let (stable, scanned_window, _window_complete) = read_stable_finalized_prefix(
            self.indexer.as_ref(),
            self.runtime.genesis_block_hash,
            request.window,
        )
        .await?;
        let address = witnessed_address(&self.runtime, &request.terms);
        let mut matches = Matches::default();
        for block in &stable.blocks {
            for (index, transaction) in block.body.transactions.iter().enumerate() {
                if let Some(public) =
                    exact_public(transaction, request.initialization.transaction_id)?
                {
                    let included = IncludedTransaction::read(block, index, public)?;
                    if included.prepared != request.initialization {
                        return Err(ObservationError::InvalidObservation);
                    }
                    matches.add(included)?;
                } else if let Some(public) = receipted_public(block, index, transaction)? {
                    let included = IncludedTransaction::read(block, index, public)?;
                    if included.succeeded
                        && matches!(
                            escrow_message_to(&included.transaction, address),
                            Some(EscrowMessage::InitializeNativeWitnessed { .. })
                        )
                    {
                        return Err(ObservationError::ConflictingDiscovery);
                    }
                }
            }
        }
        let outcome = match matches.resolve() {
            Scan::Found(included) => {
                Some(Ok(self.validate_initialization(request, &included).await?))
            }
            Scan::Reverted(included) => {
                self.validate_signed(request, &included)?;
                Some(Err((included.transaction_id(), included.position())))
            }
            Scan::None => None,
        };
        stable
            .confirm_pinned_snapshot(self.indexer.as_ref())
            .await?;
        let context = request.context.clone();
        Ok(match outcome {
            Some(Ok(initialization)) => ClassifyFinalizedWitnessedInitializationResult::found(
                context,
                stable.finalized_clock,
                scanned_window,
                initialization,
            ),
            Some(Err((transaction_id, position))) => {
                ClassifyFinalizedWitnessedInitializationResult::reverted(
                    context,
                    stable.finalized_clock,
                    scanned_window,
                    transaction_id,
                    position,
                )
            }
            None => ClassifyFinalizedWitnessedInitializationResult::uncertain(
                context,
                stable.finalized_clock,
                scanned_window,
            ),
        })
    }

    fn validate_request(
        &self,
        request: &ClassifyFinalizedWitnessedInitializationRequest,
    ) -> Result<(), ObservationError> {
        if request.runtime != self.runtime
            || request.context.sidecar_role != self.runtime.sidecar_role
            || self.runtime.sidecar_role != request.terms.depositor()
            || self.runtime.signer_account_id != request.terms.depositor_account_id()
            || request.initialization.transaction_id == request.funding_transaction_id
            || request.initialization.exact_bytes.as_slice().is_empty()
        {
            return Err(ObservationError::Planner);
        }
        validate_aggregate_authority(&request.terms)
    }

    /// The included initialization is the expected message, signed by the
    /// depositor in the descriptor's zone.
    fn validate_signed(
        &self,
        request: &ClassifyFinalizedWitnessedInitializationRequest,
        included: &IncludedTransaction,
    ) -> Result<(), ObservationError> {
        if !is_role_signed(
            included,
            account(request.terms.depositor_account_id()),
            &descriptor_zone(&self.runtime),
            |nonce| witnessed_initialization(&self.runtime, &request.terms, nonce),
        ) {
            return Err(ObservationError::InvalidObservation);
        }
        Ok(())
    }

    async fn validate_initialization(
        &self,
        request: &ClassifyFinalizedWitnessedInitializationRequest,
        included: &IncludedTransaction,
    ) -> Result<FinalizedWitnessedInitializationFacts, ObservationError> {
        self.validate_signed(request, included)?;
        let terms = &request.terms;
        let address = witnessed_address(&self.runtime, terms);
        let escrow =
            read_escrow_at_block(self.indexer.as_ref(), address, included.header.block_id).await?;
        let (metadata, custody) =
            witnessed_escrow_facts(&self.runtime, terms, &escrow, EscrowStatus::Empty)?;
        let escrow_account = hex(address.account());
        let ordered_account_ids = AccountIds::new(vec![
            escrow_account,
            escrow_account,
            terms.depositor_account_id(),
            terms.claimant_account_id(),
            terms.aggregate_authority_account_id(),
        ])
        .map_err(|_| ObservationError::InvalidObservation)?;
        Ok(FinalizedWitnessedInitializationFacts::new(
            included.facts(vec![terms.depositor_account_id()])?,
            WitnessedNativeInitializeInstructionFacts::new(
                self.runtime.escrow_program_id,
                ordered_account_ids,
                terms.clone(),
            ),
            included.containing_block(),
            metadata,
            custody,
        ))
    }
}

/// Fail-closed observer of one witnessed funding in one stable finalized window.
pub struct FinalizedWitnessedFundingObserver {
    runtime: RuntimeDescriptor,
    indexer: Arc<dyn FinalizedIndexerApi>,
}

impl fmt::Debug for FinalizedWitnessedFundingObserver {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FinalizedWitnessedFundingObserver")
            .field("runtime", &self.runtime)
            .finish_non_exhaustive()
    }
}

impl FinalizedWitnessedFundingObserver {
    /// Binds one immutable actor/runtime identity to one read-only indexer source.
    pub fn new(runtime: RuntimeDescriptor, indexer: Arc<dyn FinalizedIndexerApi>) -> Self {
        Self { runtime, indexer }
    }

    /// The found-only contract: the funding, or an error.
    ///
    /// # Errors
    ///
    /// Returns every classifier failure, [`ObservationError::Reverted`] for
    /// an included funding that reverted, and
    /// [`ObservationError::Unavailable`] for a funding not (yet) found.
    pub async fn observe(
        &self,
        request: &ObserveFinalizedWitnessedFundingRequest,
    ) -> Result<ObserveFinalizedWitnessedFundingResult, ObservationError> {
        let classified = self.classify(request).await?;
        match classified.outcome {
            FinalizedWitnessedFundingScanOutcome::Found { funding } => {
                Ok(ObserveFinalizedWitnessedFundingResult::new(
                    classified.context,
                    ChainTip::new(
                        classified.finalized_clock.block_hash,
                        classified.finalized_clock.height,
                    ),
                    *funding,
                ))
            }
            FinalizedWitnessedFundingScanOutcome::Reverted { .. } => {
                Err(ObservationError::Reverted)
            }
            FinalizedWitnessedFundingScanOutcome::Absent {}
            | FinalizedWitnessedFundingScanOutcome::Uncertain {} => {
                Err(ObservationError::Unavailable)
            }
        }
    }

    /// Classifies one exact or terms-discovered funding in a finalized window.
    ///
    /// Found needs a succeeded receipt and, after its block, the escrow
    /// Funded with the constant fee budget and a custody of at least the
    /// amount. A reverted funding by the depositor is reported as Reverted;
    /// a reverted transaction of anyone else changed nothing and is skipped.
    ///
    /// # Errors
    ///
    /// Fails closed on actor/runtime drift, an indexer of another genesis,
    /// incomplete finality, contradictory block lookups, transactions that do
    /// not hash to their identity, ambiguous or conflicting discovery, an
    /// invalid funded state, or movement of the finalized tip. This method
    /// never submits a transaction.
    pub async fn classify(
        &self,
        request: &ObserveFinalizedWitnessedFundingRequest,
    ) -> Result<ClassifyFinalizedWitnessedFundingResult, ObservationError> {
        validate_witnessed_party(
            &self.runtime,
            &request.runtime,
            request.context.sidecar_role,
            &request.terms,
        )?;
        let (stable, scanned_window, window_complete) = read_stable_finalized_prefix(
            self.indexer.as_ref(),
            self.runtime.genesis_block_hash,
            request.window,
        )
        .await?;
        let address = witnessed_address(&self.runtime, &request.terms);
        let depositor = account(request.terms.depositor_account_id());
        let zone = descriptor_zone(&self.runtime);
        let is_expected = |included: &IncludedTransaction| {
            is_role_signed(included, depositor, &zone, |nonce| {
                witnessed_funding(&self.runtime, &request.terms, nonce)
            })
        };
        let mut matches = Matches::default();
        for block in &stable.blocks {
            for (index, transaction) in block.body.transactions.iter().enumerate() {
                match request.target {
                    FinalizedWitnessedFundingObservationTarget::Exact {
                        funding_transaction_id,
                    } => {
                        if let Some(public) = exact_public(transaction, funding_transaction_id)? {
                            let included = IncludedTransaction::read(block, index, public)?;
                            if !is_expected(&included) {
                                return Err(ObservationError::InvalidObservation);
                            }
                            matches.add(included)?;
                        }
                    }
                    FinalizedWitnessedFundingObservationTarget::DiscoverByTerms => {
                        let Some(public) = receipted_public(block, index, transaction)? else {
                            continue;
                        };
                        let included = IncludedTransaction::read(block, index, public)?;
                        if !matches!(
                            escrow_message_to(&included.transaction, address),
                            Some(EscrowMessage::FundNative { .. })
                        ) {
                            continue;
                        }
                        if is_expected(&included) {
                            matches.add(included)?;
                        } else if included.succeeded {
                            return Err(ObservationError::ConflictingDiscovery);
                        }
                    }
                }
            }
        }

        let outcome = match matches.resolve() {
            Scan::Found(included) => Some(Ok(self.validate_funding(request, &included).await?)),
            Scan::Reverted(included) => Some(Err((included.transaction_id(), included.position()))),
            Scan::None => None,
        };

        stable
            .confirm_pinned_snapshot(self.indexer.as_ref())
            .await?;
        let context = request.context.clone();
        Ok(match outcome {
            Some(Ok(funding)) => ClassifyFinalizedWitnessedFundingResult::found(
                context,
                stable.finalized_clock,
                scanned_window,
                funding,
            ),
            Some(Err((transaction_id, position))) => {
                ClassifyFinalizedWitnessedFundingResult::reverted(
                    context,
                    stable.finalized_clock,
                    scanned_window,
                    transaction_id,
                    position,
                )
            }
            None if window_complete => ClassifyFinalizedWitnessedFundingResult::absent(
                context,
                stable.finalized_clock,
                scanned_window,
            ),
            None => ClassifyFinalizedWitnessedFundingResult::uncertain(
                context,
                stable.finalized_clock,
                scanned_window,
            ),
        })
    }

    async fn validate_funding(
        &self,
        request: &ObserveFinalizedWitnessedFundingRequest,
        included: &IncludedTransaction,
    ) -> Result<FinalizedWitnessedFundingFacts, ObservationError> {
        let terms = &request.terms;
        let address = witnessed_address(&self.runtime, terms);
        let escrow =
            read_escrow_at_block(self.indexer.as_ref(), address, included.header.block_id).await?;
        let (metadata, custody) =
            witnessed_escrow_facts(&self.runtime, terms, &escrow, EscrowStatus::Funded)?;
        let escrow_account = hex(address.account());
        let ordered_account_ids = AccountIds::new(vec![
            escrow_account,
            escrow_account,
            terms.depositor_account_id(),
        ])
        .map_err(|_| ObservationError::InvalidObservation)?;
        Ok(FinalizedWitnessedFundingFacts::new(
            included.facts(vec![terms.depositor_account_id()])?,
            NativeFundInstructionFacts::new(
                self.runtime.escrow_program_id,
                ordered_account_ids,
                terms.swap_id(),
            ),
            included.containing_block(),
            metadata,
            custody,
        ))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use jsonrpsee::{RpcModule, server::ServerBuilder, types::ErrorObjectOwned};
    use tokio::sync::Notify;

    use super::*;

    fn actor(byte: u8) -> IndexedActor {
        indexed_actor(Actor::native_balance(AccountId::new([byte; 32])))
    }

    const SLOW_HISTORICAL_ACCOUNT_DELAY: Duration = Duration::from_secs(11);
    const SCALED_FAST_REQUEST_TIMEOUT: Duration = Duration::from_millis(100);

    #[derive(Debug)]
    struct SlowHistoricalAccountRpc {
        entered: AtomicUsize,
        all_entered: Notify,
        begin_delay: tokio::sync::Semaphore,
        serialized_reconstruction: tokio::sync::Semaphore,
    }

    #[tokio::test]
    #[allow(
        clippy::too_many_lines,
        reason = "one production-budget and scaled-timeout RPC regression keeps serialized server behavior together"
    )]
    async fn historical_account_rpc_budget_covers_serialized_server_reconstruction() {
        assert_eq!(INDEXER_REQUEST_TIMEOUT, Duration::from_secs(10));
        assert_eq!(INDEXER_MAX_CONCURRENT_REQUESTS, 1);
        assert_eq!(HISTORICAL_ACCOUNT_REQUEST_TIMEOUT, Duration::from_secs(90));
        assert_eq!(HISTORICAL_ACCOUNT_MAX_CONCURRENT_REQUESTS, 3);
        let state = Arc::new(SlowHistoricalAccountRpc {
            entered: AtomicUsize::new(0),
            all_entered: Notify::new(),
            begin_delay: tokio::sync::Semaphore::new(0),
            serialized_reconstruction: tokio::sync::Semaphore::new(1),
        });
        let server = ServerBuilder::default()
            .build("127.0.0.1:0")
            .await
            .expect("mock indexer binds loopback");
        let address = server.local_addr().expect("mock indexer address");
        let mut module = RpcModule::new(Arc::clone(&state));
        module
            .register_async_method("getAccountViewAtBlock", |_params, state, _| async move {
                if (state.entered.fetch_add(1, Ordering::SeqCst) + 1)
                    % HISTORICAL_ACCOUNT_MAX_CONCURRENT_REQUESTS
                    == 0
                {
                    state.all_entered.notify_one();
                }
                state
                    .begin_delay
                    .acquire()
                    .await
                    .expect("test delay barrier remains open")
                    .forget();
                let _serialized_reconstruction = state
                    .serialized_reconstruction
                    .acquire()
                    .await
                    .expect("serialized reconstruction remains open");
                tokio::time::sleep(SLOW_HISTORICAL_ACCOUNT_DELAY).await;
                Ok::<_, ErrorObjectOwned>(None::<IndexedAccount>)
            })
            .expect("historical account method");
        let handle = server.start(module);
        let endpoint = format!("http://{address}");
        let production =
            OfficialIndexerRpc::connect_local(&endpoint).expect("loopback indexer client");
        let indexer = production.historical_account_client.clone();
        let read = tokio::spawn(async move {
            tokio::try_join!(
                indexer.get_account_view_at_block(actor(7), 181),
                indexer.get_account_view_at_block(actor(8), 181),
                indexer.get_account_view_at_block(actor(9), 181),
            )
        });
        state.all_entered.notified().await;
        assert_eq!(
            state.entered.load(Ordering::SeqCst),
            HISTORICAL_ACCOUNT_MAX_CONCURRENT_REQUESTS
        );
        state
            .begin_delay
            .add_permits(HISTORICAL_ACCOUNT_MAX_CONCURRENT_REQUESTS);

        let accounts = read
            .await
            .expect("historical account task")
            .expect("three slow historical accounts succeed concurrently");
        assert_eq!(accounts, (None, None, None));

        let fast = build_indexer_client(
            &endpoint,
            SCALED_FAST_REQUEST_TIMEOUT,
            HISTORICAL_ACCOUNT_MAX_CONCURRENT_REQUESTS,
        )
        .expect("scaled fast client");
        let fast_read = tokio::spawn(async move {
            tokio::try_join!(
                fast.get_account_view_at_block(actor(17), 181),
                fast.get_account_view_at_block(actor(18), 181),
                fast.get_account_view_at_block(actor(19), 181),
            )
        });
        state.all_entered.notified().await;
        assert_eq!(state.entered.load(Ordering::SeqCst), 6);
        state
            .begin_delay
            .add_permits(HISTORICAL_ACCOUNT_MAX_CONCURRENT_REQUESTS);
        assert!(matches!(
            fast_read.await.expect("scaled fast account task"),
            Err(jsonrpsee::core::ClientError::RequestTimeout)
        ));
        handle.stop().expect("mock indexer stops");
    }

    // ---- issue 150: finalized runs in batches ---------------------------------

    use std::collections::BTreeMap;
    use std::sync::Mutex;

    use indexer_service_protocol::BlockBody;

    fn run_block(block_id: u64) -> Block {
        let byte = |id: u64| u8::try_from(id % 251).expect("bounded") ^ 0x5a;
        let mut hash = [byte(block_id); 32];
        hash[..8].copy_from_slice(&block_id.to_be_bytes());
        let mut prev = [byte(block_id - 1); 32];
        prev[..8].copy_from_slice(&(block_id - 1).to_be_bytes());
        Block {
            header: BlockHeader {
                block_id,
                prev_block_hash: IndexedHash(prev),
                hash: IndexedHash(hash),
                timestamp: 1_850_000_000_000 + block_id,
            },
            body: BlockBody {
                transactions: Vec::new(),
                receipts: Vec::new(),
            },
            bedrock_status: BedrockStatus::Finalized,
        }
    }

    /// The indexer as the walk sees it, counting every call by method.
    #[derive(Debug)]
    struct CountingIndexer {
        blocks: Mutex<BTreeMap<u64, Block>>,
        finalized: u64,
        batch: bool,
        calls: Mutex<BTreeMap<&'static str, usize>>,
    }

    impl CountingIndexer {
        fn new(finalized: u64, batch: bool) -> Self {
            Self {
                blocks: Mutex::new((1..=finalized).map(|id| (id, run_block(id))).collect()),
                finalized,
                batch,
                calls: Mutex::new(BTreeMap::new()),
            }
        }

        fn count(&self, method: &'static str) {
            *self.calls.lock().expect("calls").entry(method).or_default() += 1;
        }

        fn calls(&self) -> BTreeMap<&'static str, usize> {
            self.calls.lock().expect("calls").clone()
        }

        fn total(&self) -> usize {
            self.calls().values().sum()
        }

        fn replace(&self, block: Block) {
            self.blocks
                .lock()
                .expect("blocks")
                .insert(block.header.block_id, block);
        }
    }

    #[async_trait]
    impl FinalizedIndexerApi for CountingIndexer {
        async fn last_finalized_block_id(&self) -> Result<Option<u64>, ObservationError> {
            self.count("getLastFinalizedBlockId");
            Ok(Some(self.finalized))
        }

        async fn block_by_id(&self, block_id: u64) -> Result<Option<Block>, ObservationError> {
            self.count("getBlockById");
            Ok(self.blocks.lock().expect("blocks").get(&block_id).cloned())
        }

        async fn block_by_hash(
            &self,
            block_hash: [u8; 32],
        ) -> Result<Option<Block>, ObservationError> {
            self.count("getBlockByHash");
            Ok(self
                .blocks
                .lock()
                .expect("blocks")
                .values()
                .find(|block| block.header.hash.0 == block_hash)
                .cloned())
        }

        async fn account_view_at_block(
            &self,
            _actor: Actor,
            _block_id: u64,
        ) -> Result<HistoricalAccount, ObservationError> {
            Err(ObservationError::Unavailable)
        }

        // The pinned indexer's getBlocks: `limit` blocks from `before - 1`
        // down, stopping at the first missing one.
        async fn blocks_before(
            &self,
            before: u64,
            limit: u64,
        ) -> Result<Option<Vec<Block>>, ObservationError> {
            if !self.batch {
                return Ok(None);
            }
            self.count("getBlocks");
            let blocks = self.blocks.lock().expect("blocks");
            Ok(Some(
                (0..limit)
                    .map(|offset| before - 1 - offset)
                    .take_while(|id| *id > 0)
                    .map_while(|id| blocks.get(&id).cloned())
                    .collect(),
            ))
        }
    }

    fn window(start: u64, blocks: u32) -> DiscoveryWindow {
        DiscoveryWindow::new(start, blocks).expect("window")
    }

    // The devnet's `fast` profile walks about 280 finalized blocks per attempt.
    #[tokio::test]
    async fn a_280_block_window_costs_nine_indexer_calls_instead_of_563() {
        let per_block = CountingIndexer::new(400, false);
        let old = read_fixed_finalized_window(&per_block, window(100, 280))
            .await
            .expect("per-block window");
        assert_eq!(per_block.calls()["getBlockById"], 281);
        assert_eq!(per_block.calls()["getBlockByHash"], 281);
        assert_eq!(per_block.total(), 563);

        let batched = CountingIndexer::new(400, true);
        let new = read_fixed_finalized_window(&batched, window(100, 280))
            .await
            .expect("batched window");
        // 1 finalized id + 5 getBlocks (64 each) + 1 by-hash of the run's end
        // + the end confirmed again by id and by hash.
        assert_eq!(batched.calls()["getBlocks"], 5);
        assert_eq!(batched.calls()["getBlockById"], 1);
        assert_eq!(batched.calls()["getBlockByHash"], 2);
        assert_eq!(batched.total(), 9);
        assert_eq!(new.blocks, old.blocks);
        assert_eq!(new.finalized_tip, old.finalized_tip);
        assert_eq!(new.blocks.len(), 280);
    }

    #[tokio::test]
    async fn a_batched_run_is_checked_block_by_block() {
        // A broken hash link inside one batch.
        let indexer = CountingIndexer::new(200, true);
        let mut forked = run_block(150);
        forked.header.prev_block_hash = IndexedHash([0xee; 32]);
        indexer.replace(forked);
        assert!(matches!(
            read_finalized_run(&indexer, 100, 199, None).await,
            Err(ObservationError::InvalidObservation)
        ));

        // A block the indexer has not finalized.
        let indexer = CountingIndexer::new(200, true);
        let mut pending = run_block(120);
        pending.bedrock_status = BedrockStatus::Safe;
        indexer.replace(pending);
        assert!(matches!(
            read_finalized_run(&indexer, 100, 199, None).await,
            Err(ObservationError::InvalidObservation)
        ));

        // A run that does not continue from the block it must follow.
        let indexer = CountingIndexer::new(200, true);
        assert!(matches!(
            read_finalized_run(&indexer, 100, 120, Some(IndexedHash([0xee; 32]))).await,
            Err(ObservationError::InvalidObservation)
        ));
        let linked = read_finalized_run(&indexer, 100, 120, Some(run_block(99).header.hash))
            .await
            .expect("linked to its predecessor");
        assert_eq!(linked.len(), 21);
    }

    #[tokio::test]
    async fn a_run_whose_end_the_indexer_does_not_serve_by_hash_is_refused() {
        #[derive(Debug)]
        struct NoHashIndex(CountingIndexer);
        #[async_trait]
        impl FinalizedIndexerApi for NoHashIndex {
            async fn last_finalized_block_id(&self) -> Result<Option<u64>, ObservationError> {
                self.0.last_finalized_block_id().await
            }
            async fn block_by_id(&self, id: u64) -> Result<Option<Block>, ObservationError> {
                self.0.block_by_id(id).await
            }
            async fn block_by_hash(
                &self,
                _hash: [u8; 32],
            ) -> Result<Option<Block>, ObservationError> {
                let mut other = run_block(199);
                other.header.timestamp += 1;
                Ok(Some(other))
            }
            async fn account_view_at_block(
                &self,
                actor: Actor,
                block_id: u64,
            ) -> Result<HistoricalAccount, ObservationError> {
                self.0.account_view_at_block(actor, block_id).await
            }
            async fn blocks_before(
                &self,
                before: u64,
                limit: u64,
            ) -> Result<Option<Vec<Block>>, ObservationError> {
                self.0.blocks_before(before, limit).await
            }
        }
        assert!(matches!(
            read_finalized_run(
                &NoHashIndex(CountingIndexer::new(200, true)),
                100,
                199,
                None
            )
            .await,
            Err(ObservationError::InvalidObservation)
        ));
    }

    #[tokio::test]
    async fn a_short_batch_falls_back_to_reading_block_by_block() {
        // The indexer has only 150 of the 199 blocks asked for: the batch is
        // short, the run is read block by block and the missing block is
        // unavailable, as before.
        let indexer = CountingIndexer::new(150, true);
        assert!(matches!(
            read_finalized_run(&indexer, 100, 199, None).await,
            Err(ObservationError::Unavailable)
        ));
    }

    // The binding to the pinned indexer's wire method: getBlocks(before, limit)
    // answered by a JSON-RPC server with the upstream semantics.
    #[tokio::test]
    async fn the_official_indexer_client_reads_a_run_with_get_blocks() {
        let state = Arc::new(CountingIndexer::new(300, true));
        let server = ServerBuilder::default()
            .build("127.0.0.1:0")
            .await
            .expect("mock indexer binds loopback");
        let address = server.local_addr().expect("mock indexer address");
        let mut module = RpcModule::new(Arc::clone(&state));
        module
            .register_async_method("getBlocks", |params, state, _| async move {
                let (before, limit): (Option<u64>, u64) = params.parse()?;
                let blocks = state
                    .blocks_before(before.expect("before"), limit)
                    .await
                    .expect("blocks")
                    .expect("batch");
                Ok::<_, ErrorObjectOwned>(blocks)
            })
            .expect("getBlocks");
        module
            .register_async_method("getBlockByHash", |params, state, _| async move {
                let (hash,): (IndexedHash,) = params.parse()?;
                Ok::<_, ErrorObjectOwned>(state.block_by_hash(hash.0).await.expect("hash"))
            })
            .expect("getBlockByHash");
        let handle = server.start(module);
        let rpc = OfficialIndexerRpc::connect_local(&format!("http://{address}"))
            .expect("loopback indexer client");
        let blocks = read_finalized_run(&rpc, 10, 289, None)
            .await
            .expect("run over the wire");
        assert_eq!(blocks.len(), 280);
        assert_eq!(blocks.first().map(|b| b.header.block_id), Some(10));
        assert_eq!(blocks.last().map(|b| b.header.block_id), Some(289));
        assert_eq!(state.calls()["getBlocks"], 5);
        assert_eq!(state.calls()["getBlockByHash"], 1);
        handle.stop().expect("mock indexer stops");
    }

    /// The pinned indexer's read methods over JSON-RPC, upstream semantics.
    fn indexer_module(state: Arc<CountingIndexer>) -> RpcModule<Arc<CountingIndexer>> {
        let mut module = RpcModule::new(state);
        module
            .register_async_method("getLastFinalizedBlockId", |_params, state, _| async move {
                Ok::<_, ErrorObjectOwned>(state.last_finalized_block_id().await.expect("tip"))
            })
            .expect("getLastFinalizedBlockId");
        module
            .register_async_method("getBlockById", |params, state, _| async move {
                let (id,): (u64,) = params.parse()?;
                Ok::<_, ErrorObjectOwned>(state.block_by_id(id).await.expect("id"))
            })
            .expect("getBlockById");
        module
            .register_async_method("getBlockByHash", |params, state, _| async move {
                let (hash,): (IndexedHash,) = params.parse()?;
                Ok::<_, ErrorObjectOwned>(state.block_by_hash(hash.0).await.expect("hash"))
            })
            .expect("getBlockByHash");
        module
            .register_async_method("getBlocks", |params, state, _| async move {
                let (before, limit): (Option<u64>, u64) = params.parse()?;
                Ok::<_, ErrorObjectOwned>(
                    state
                        .blocks_before(before.expect("before"), limit)
                        .await
                        .expect("blocks")
                        .expect("batch"),
                )
            })
            .expect("getBlocks");
        module
    }

    /// The official client with its batch read switched off: the block-by-block
    /// walk the observers made before `read_finalized_run`.
    #[derive(Debug)]
    struct PerBlock(OfficialIndexerRpc);

    #[async_trait]
    impl FinalizedIndexerApi for PerBlock {
        async fn last_finalized_block_id(&self) -> Result<Option<u64>, ObservationError> {
            self.0.last_finalized_block_id().await
        }
        async fn block_by_id(&self, id: u64) -> Result<Option<Block>, ObservationError> {
            self.0.block_by_id(id).await
        }
        async fn block_by_hash(&self, hash: [u8; 32]) -> Result<Option<Block>, ObservationError> {
            self.0.block_by_hash(hash).await
        }
        async fn account_view_at_block(
            &self,
            actor: Actor,
            block_id: u64,
        ) -> Result<HistoricalAccount, ObservationError> {
            self.0.account_view_at_block(actor, block_id).await
        }
    }

    // A measurement, not a check: one 280-block finalized window (the devnet
    // `fast` profile's) read with the official client, block by block and in
    // batches, through a delayed link. Start the mock indexer's delay proxy
    // first, e.g.
    //   deploy/scripts/rpc-delay-proxy.py --delay-ms 100 --log calls.tsv 18780=127.0.0.1:18779
    // and run with LEZ_LATENCY_INDEXER_URL=http://127.0.0.1:18780 and
    // `cargo test --lib -- --ignored --nocapture a_finalized_window_over_a_delayed_link`.
    #[tokio::test]
    #[ignore = "a timing measurement through deploy/scripts/rpc-delay-proxy.py"]
    async fn a_finalized_window_over_a_delayed_link() {
        let url = std::env::var("LEZ_LATENCY_INDEXER_URL").expect("LEZ_LATENCY_INDEXER_URL");
        let state = Arc::new(CountingIndexer::new(400, true));
        let server = ServerBuilder::default()
            .build("127.0.0.1:18779")
            .await
            .expect("mock indexer binds 127.0.0.1:18779");
        let handle = server.start(indexer_module(Arc::clone(&state)));
        for (label, batched) in [("block by block", false), ("batched", true)] {
            let before = state.calls();
            let rpc = OfficialIndexerRpc::connect_local(&url).expect("loopback indexer client");
            let started = std::time::Instant::now();
            let window = if batched {
                read_fixed_finalized_window(&rpc, window(100, 280)).await
            } else {
                read_fixed_finalized_window(&PerBlock(rpc), window(100, 280)).await
            }
            .expect("window over the delayed link");
            let elapsed = started.elapsed();
            let after = state.calls();
            let calls: BTreeMap<_, _> = after
                .iter()
                .map(|(method, count)| (*method, count - before.get(method).copied().unwrap_or(0)))
                .filter(|(_, count)| *count > 0)
                .collect();
            println!(
                "{label}: {} blocks, {} indexer calls {calls:?}, {:.1} s",
                window.blocks.len(),
                calls.values().sum::<usize>(),
                elapsed.as_secs_f64()
            );
        }
        handle.stop().expect("mock indexer stops");
    }

    // ---- views ----------------------------------------------------------------

    #[test]
    fn a_view_carrying_an_unselected_actor_state_is_refused() {
        let escrow = AccountId::new([5; 32]);
        let program = AccountId::new([6; 32]);
        let state = |bytes: Vec<u8>| indexer_service_protocol::ActorState(bytes);
        let mut account = IndexedAccount {
            nonce: 3,
            data: indexer_service_protocol::AccountData {
                actor_states: [
                    (indexed_account_id(program), state(vec![1, 2])),
                    (
                        indexed_account_id(AccountId::new([0; 32])),
                        state(Vec::new()),
                    ),
                ]
                .into_iter()
                .collect(),
            },
        };
        assert_eq!(
            historical_view(Actor::new(escrow, program), account.clone()),
            Err(ObservationError::InvalidObservation)
        );
        account
            .data
            .actor_states
            .remove(&indexed_account_id(AccountId::new([0; 32])));
        let view = historical_view(Actor::new(escrow, program), account).unwrap();
        assert_eq!(view.nonce, Nonce(3));
        assert_eq!(&**view.data.actor_state(program), [1, 2]);
    }
}
