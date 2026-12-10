//! An in-process LEZ v0.4.1 indexer for tests: [`FinalizedIndexerApi`] over a
//! programmable chain of finalized blocks, in the JSON shapes of
//! `indexer_service_protocol` (block bodies carry `receipts` parallel to the
//! transactions).
//!
//! Account state is kept per account as snapshots that take effect from a
//! block on; `getAccountViewAtBlock` projects the snapshot in effect onto
//! the selected actor, as the indexer does.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::{Mutex, MutexGuard},
};

use async_trait::async_trait;
use indexer_service_protocol::{
    Account as IndexedAccount, AccountData as IndexedAccountData, AccountId as IndexedAccountId,
    Actor as IndexedActor, ActorState as IndexedActorState, Authority as IndexedAuthority,
    BedrockStatus, Block, BlockBody, BlockHeader, DeclaredActor, FeeDeclaration as IndexedFee,
    FeeReceipt, HashType, KeyType as IndexedKeyType, PdaSeed as IndexedPdaSeed,
    PublicAccountEvidence as IndexedEvidence, PublicExecutionContext as IndexedContext,
    PublicMessage, PublicTransaction as IndexedPublicTransaction, RootCall as IndexedRootCall,
    SigningKeyState as IndexedKeyState, Transaction, TransactionReceipt, WitnessEntry, WitnessSet,
};
use lee::{Account, AccountId, Actor, Authority, PublicAccountEvidence, PublicTransaction};
use lee_core::signing_key::{KeyType, SigningKeyState};
use lez_escrow::EscrowState;
use lez_sidecar::{FinalizedIndexerApi, HistoricalAccount, ObservationError};
use sha2::{Digest as _, Sha256};

/// The timestamp of block 1, in Unix milliseconds; each later block is one
/// second after its parent unless a test sets it.
pub const FIRST_BLOCK_TIMESTAMP_MS: u64 = 1_850_000_000_000;

/// The genesis block hash of the fixtures' runtime (`support::runtime`).
pub const GENESIS_HASH: [u8; 32] = [3; 32];

/// The hash of the fake's block at `height`.
#[must_use]
pub fn block_hash(height: u64) -> [u8; 32] {
    if height == 1 {
        return GENESIS_HASH;
    }
    Sha256::digest([b"fake-indexer-block".as_slice(), &height.to_le_bytes()].concat()).into()
}

fn indexed_id(account_id: AccountId) -> IndexedAccountId {
    IndexedAccountId {
        value: account_id.into_value(),
    }
}

fn indexed_actor(actor: Actor) -> IndexedActor {
    IndexedActor {
        account_id: indexed_id(actor.account_id),
        program_account_id: indexed_id(actor.program_account_id),
    }
}

fn indexed_key(key: SigningKeyState) -> IndexedKeyState {
    IndexedKeyState {
        key_type: match key.key_type {
            KeyType::Schnorr => IndexedKeyType::Schnorr,
        },
        key_commitment: key.key_commitment,
    }
}

/// The indexer's JSON shape of a public transaction (`convert.rs` of the
/// tag, written out because the sidecar does not enable `convert`).
#[must_use]
pub fn indexed_public(transaction: &PublicTransaction) -> IndexedPublicTransaction {
    let message = transaction.message();
    let context = &message.public_context;
    IndexedPublicTransaction {
        hash: HashType(transaction.hash()),
        message: PublicMessage {
            public_context: IndexedContext {
                actors: context
                    .actors
                    .iter()
                    .map(|(actor, authority)| DeclaredActor {
                        actor: indexed_actor(*actor),
                        authority: match authority {
                            Authority::None => IndexedAuthority::None,
                            Authority::Signer => IndexedAuthority::Signer,
                        },
                    })
                    .collect(),
                authorized_accounts: context
                    .authorized_accounts
                    .iter()
                    .copied()
                    .map(indexed_id)
                    .collect(),
                promotions: context.promotions.iter().copied().collect(),
                private_signers: context
                    .private_signers
                    .iter()
                    .copied()
                    .map(indexed_actor)
                    .collect(),
            },
            root: IndexedRootCall {
                to: indexed_actor(message.execution.root.to),
                message: message.execution.root.message.clone(),
            },
            fee: message.fee.map(|fee| IndexedFee {
                payer: indexed_id(fee.payer),
                gas_limit: fee.gas_limit,
                tip: fee.tip,
                max_fee: fee.max_fee,
            }),
            nonces: message
                .nonces
                .iter()
                .map(|(account, nonce)| (indexed_id(*account), nonce.0))
                .collect(),
            admission_evidence: message
                .admission_evidence
                .iter()
                .map(|evidence| match evidence {
                    PublicAccountEvidence::Key(key) => IndexedEvidence::Key(indexed_key(*key)),
                    PublicAccountEvidence::Pda { program, seed } => IndexedEvidence::Pda {
                        program: indexed_id(*program),
                        seed: IndexedPdaSeed(*seed.as_bytes()),
                    },
                })
                .collect(),
        },
        witness_set: WitnessSet {
            entries: transaction
                .witness_set()
                .entries()
                .iter()
                .map(|entry| WitnessEntry {
                    auth_data: entry.auth_data.clone(),
                    next: indexed_key(entry.next),
                })
                .collect(),
            proof: None,
        },
    }
}

/// A receipt as the indexer lists it.
#[must_use]
pub const fn receipt(success: bool) -> TransactionReceipt {
    TransactionReceipt {
        success,
        fee: FeeReceipt {
            gas_exec: 100_000,
            gas_stor: 400,
            fee_base: 803_200,
            tip: 0,
            refund: 5_730_000,
        },
    }
}

/// A finalized block `block_id` of the fake chain, without transactions.
#[must_use]
pub fn empty_block(block_id: u64) -> Block {
    Block {
        header: BlockHeader {
            block_id,
            prev_block_hash: HashType(if block_id <= 1 {
                [0; 32]
            } else {
                block_hash(block_id - 1)
            }),
            hash: HashType(block_hash(block_id)),
            timestamp: FIRST_BLOCK_TIMESTAMP_MS + (block_id - 1) * 1_000,
        },
        body: BlockBody {
            transactions: Vec::new(),
            receipts: Vec::new(),
        },
        bedrock_status: BedrockStatus::Finalized,
    }
}

/// The programmable chain behind the fake.
#[derive(Debug, Default)]
pub struct IndexerChain {
    pub blocks: BTreeMap<u64, Block>,
    /// The finalized ids `getLastFinalizedBlockId` answers, one per call;
    /// the last one is repeated once the others are used.
    pub tips: VecDeque<Option<u64>>,
    pub last_tip: Option<u64>,
    /// Account snapshots, each in effect from its block on.
    pub accounts: BTreeMap<AccountId, BTreeMap<u64, Option<Account>>>,
    /// Whether `getBlocks` is served.
    pub batch: bool,
    /// Methods that answer "unavailable".
    pub unavailable: BTreeSet<&'static str>,
    /// Calls per method.
    pub calls: BTreeMap<&'static str, usize>,
}

/// An in-process indexer.
#[derive(Debug, Default)]
pub struct FakeIndexer {
    chain: Mutex<IndexerChain>,
}

impl FakeIndexer {
    /// A chain of `finalized` finalized empty blocks, genesis
    /// [`GENESIS_HASH`], with `getBlocks` served.
    #[must_use]
    pub fn new(finalized: u64) -> Self {
        let chain = IndexerChain {
            blocks: (1..=finalized).map(|id| (id, empty_block(id))).collect(),
            last_tip: Some(finalized),
            batch: true,
            ..IndexerChain::default()
        };
        Self {
            chain: Mutex::new(chain),
        }
    }

    pub fn chain(&self) -> MutexGuard<'_, IndexerChain> {
        self.chain.lock().expect("indexer chain")
    }

    /// Appends `transaction` with its receipt to block `block_id`.
    pub fn include(&self, block_id: u64, transaction: &PublicTransaction, success: bool) {
        self.include_indexed(block_id, indexed_public(transaction), success);
    }

    /// Appends an indexed transaction with its receipt to block `block_id`.
    pub fn include_indexed(
        &self,
        block_id: u64,
        transaction: IndexedPublicTransaction,
        success: bool,
    ) {
        let mut chain = self.chain();
        let block = chain
            .blocks
            .get_mut(&block_id)
            .expect("a block of the chain");
        block
            .body
            .transactions
            .push(Transaction::Public(transaction));
        block.body.receipts.push(receipt(success));
    }

    /// Appends `transaction` to block `block_id` without a receipt; with
    /// `system`, as LEZ v0.4.1 ends every block with its fee and clock
    /// transactions: without a witness entry too.
    pub fn append_unreceipted(&self, block_id: u64, transaction: &PublicTransaction, system: bool) {
        let mut indexed = indexed_public(transaction);
        if system {
            indexed.witness_set.entries.clear();
        }
        self.chain()
            .blocks
            .get_mut(&block_id)
            .expect("a block of the chain")
            .body
            .transactions
            .push(Transaction::Public(indexed));
    }

    /// Sets the account in effect from block `block_id` on (`None`: absent).
    pub fn set_account(&self, block_id: u64, account_id: AccountId, account: Option<Account>) {
        self.chain()
            .accounts
            .entry(account_id)
            .or_default()
            .insert(block_id, account);
    }

    /// Sets the escrow account of `address` from block `block_id` on: the
    /// escrow state (if any) and the native balance.
    pub fn set_escrow(
        &self,
        block_id: u64,
        escrow_account: AccountId,
        program: AccountId,
        state: Option<&EscrowState>,
        balance: u128,
    ) {
        let mut account = Account::funded(balance);
        if let Some(state) = state {
            account = account.with_actor_state(
                program,
                borsh::to_vec(state).expect("a state encodes").into(),
            );
        }
        self.set_account(block_id, escrow_account, Some(account));
    }

    /// The finalized ids answered one per call, the last one repeated.
    pub fn set_tips(&self, tips: impl IntoIterator<Item = Option<u64>>) {
        let mut chain = self.chain();
        chain.tips = tips.into_iter().collect();
        chain.last_tip = chain.tips.back().copied().flatten();
    }

    pub fn replace_block(&self, block: Block) {
        self.chain().blocks.insert(block.header.block_id, block);
    }

    pub fn calls(&self, method: &'static str) -> usize {
        self.chain().calls.get(method).copied().unwrap_or(0)
    }

    pub fn total_calls(&self) -> usize {
        self.chain().calls.values().sum()
    }

    fn enter(
        &self,
        method: &'static str,
    ) -> Result<MutexGuard<'_, IndexerChain>, ObservationError> {
        let mut chain = self.chain();
        *chain.calls.entry(method).or_default() += 1;
        if chain.unavailable.contains(method) {
            return Err(ObservationError::Unavailable);
        }
        Ok(chain)
    }
}

/// The account in effect after `block_id`, projected onto `actor`.
fn view(chain: &IndexerChain, actor: Actor, block_id: u64) -> HistoricalAccount {
    let Some(account) = chain
        .accounts
        .get(&actor.account_id)
        .and_then(|snapshots| snapshots.range(..=block_id).next_back())
        .and_then(|(_, account)| account.clone())
    else {
        return HistoricalAccount::Absent;
    };
    let mut projected = account.project([actor.program_account_id]);
    projected
        .data
        .actor_states
        .retain(|_, state| !state.is_empty());
    HistoricalAccount::Present(projected)
}

/// The indexer's JSON shape of an account, for a server that serves it.
#[must_use]
pub fn indexed_account(account: &Account) -> IndexedAccount {
    IndexedAccount {
        nonce: account.nonce.0,
        data: IndexedAccountData {
            actor_states: account
                .data
                .actor_states
                .iter()
                .map(|(program, state)| {
                    (
                        indexed_id(*program),
                        IndexedActorState(state.clone().into_inner()),
                    )
                })
                .collect(),
        },
    }
}

#[async_trait]
impl FinalizedIndexerApi for FakeIndexer {
    async fn last_finalized_block_id(&self) -> Result<Option<u64>, ObservationError> {
        let mut chain = self.enter("getLastFinalizedBlockId")?;
        Ok(match chain.tips.pop_front() {
            Some(tip) => tip,
            None => chain.last_tip,
        })
    }

    async fn block_by_id(&self, block_id: u64) -> Result<Option<Block>, ObservationError> {
        let chain = self.enter("getBlockById")?;
        Ok(chain.blocks.get(&block_id).cloned())
    }

    async fn block_by_hash(&self, block_hash: [u8; 32]) -> Result<Option<Block>, ObservationError> {
        let chain = self.enter("getBlockByHash")?;
        Ok(chain
            .blocks
            .values()
            .find(|block| block.header.hash.0 == block_hash)
            .cloned())
    }

    async fn account_view_at_block(
        &self,
        actor: Actor,
        block_id: u64,
    ) -> Result<HistoricalAccount, ObservationError> {
        let chain = self.enter("getAccountViewAtBlock")?;
        Ok(view(&chain, actor, block_id))
    }

    /// The indexer's `getBlocks`: `limit` blocks from `before - 1` down,
    /// stopping at the first missing one.
    async fn blocks_before(
        &self,
        before: u64,
        limit: u64,
    ) -> Result<Option<Vec<Block>>, ObservationError> {
        if !self.chain().batch {
            return Ok(None);
        }
        let chain = self.enter("getBlocks")?;
        Ok(Some(
            (0..limit)
                .map_while(|offset| before.checked_sub(1 + offset))
                .take_while(|id| *id > 0)
                .map_while(|id| chain.blocks.get(&id).cloned())
                .collect(),
        ))
    }
}

/// Serves block `block_id` with another timestamp when it is read by its
/// hash: the indexer's two lookups disagree.
#[derive(Debug)]
pub struct HashDisagrees {
    base: std::sync::Arc<FakeIndexer>,
    block_id: u64,
}

impl HashDisagrees {
    #[must_use]
    pub const fn new(base: std::sync::Arc<FakeIndexer>, block_id: u64) -> Self {
        Self { base, block_id }
    }
}

#[async_trait]
impl FinalizedIndexerApi for HashDisagrees {
    async fn last_finalized_block_id(&self) -> Result<Option<u64>, ObservationError> {
        self.base.last_finalized_block_id().await
    }
    async fn block_by_id(&self, id: u64) -> Result<Option<Block>, ObservationError> {
        self.base.block_by_id(id).await
    }
    async fn block_by_hash(&self, hash: [u8; 32]) -> Result<Option<Block>, ObservationError> {
        let mut block = self.base.block_by_hash(hash).await?;
        if let Some(block) = block
            .as_mut()
            .filter(|block| block.header.block_id == self.block_id)
        {
            block.header.timestamp += 1;
        }
        Ok(block)
    }
    async fn account_view_at_block(
        &self,
        actor: Actor,
        block_id: u64,
    ) -> Result<HistoricalAccount, ObservationError> {
        self.base.account_view_at_block(actor, block_id).await
    }
    async fn blocks_before(
        &self,
        before: u64,
        limit: u64,
    ) -> Result<Option<Vec<Block>>, ObservationError> {
        self.base.blocks_before(before, limit).await
    }
}

/// Serves another block `block_id`, consistently by id and by hash, from its
/// `change_from`-th read by id on: the finalized block at one height was
/// replaced.
#[derive(Debug)]
pub struct ReplacedBlock {
    base: std::sync::Arc<FakeIndexer>,
    block_id: u64,
    reads: std::sync::atomic::AtomicUsize,
    change_from: usize,
}

impl ReplacedBlock {
    #[must_use]
    pub const fn new(base: std::sync::Arc<FakeIndexer>, block_id: u64, change_from: usize) -> Self {
        Self {
            base,
            block_id,
            reads: std::sync::atomic::AtomicUsize::new(0),
            change_from,
        }
    }

    fn changed(&self) -> Block {
        let mut block = self.base.chain().blocks[&self.block_id].clone();
        block.header.hash = HashType([0xC4; 32]);
        block.header.timestamp += 1;
        block
    }
}

#[async_trait]
impl FinalizedIndexerApi for ReplacedBlock {
    async fn last_finalized_block_id(&self) -> Result<Option<u64>, ObservationError> {
        self.base.last_finalized_block_id().await
    }
    async fn block_by_id(&self, id: u64) -> Result<Option<Block>, ObservationError> {
        if id == self.block_id
            && self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst) >= self.change_from
        {
            return Ok(Some(self.changed()));
        }
        self.base.block_by_id(id).await
    }
    async fn block_by_hash(&self, hash: [u8; 32]) -> Result<Option<Block>, ObservationError> {
        if hash == [0xC4; 32] {
            return Ok(Some(self.changed()));
        }
        self.base.block_by_hash(hash).await
    }
    async fn account_view_at_block(
        &self,
        actor: Actor,
        block_id: u64,
    ) -> Result<HistoricalAccount, ObservationError> {
        self.base.account_view_at_block(actor, block_id).await
    }
}

/// A change [`AfterAccountRead`] makes to the fake chain.
pub type ChainChange = Box<dyn FnOnce(&FakeIndexer) + Send>;

/// Makes `change` to the chain once, right after the first
/// `getAccountViewAtBlock` read: the finalized chain moves between an
/// observer's window read and its state read.
pub struct AfterAccountRead {
    base: std::sync::Arc<FakeIndexer>,
    change: Mutex<Option<ChainChange>>,
}

impl std::fmt::Debug for AfterAccountRead {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AfterAccountRead")
            .field("base", &self.base)
            .finish_non_exhaustive()
    }
}

impl AfterAccountRead {
    #[must_use]
    pub fn new(base: std::sync::Arc<FakeIndexer>, change: ChainChange) -> Self {
        Self {
            base,
            change: Mutex::new(Some(change)),
        }
    }

    /// The chain advances its finalized tip to `tip` (adding empty blocks).
    #[must_use]
    pub fn advance_tip(base: std::sync::Arc<FakeIndexer>, tip: u64) -> Self {
        Self::new(
            base,
            Box::new(move |indexer: &FakeIndexer| {
                let mut chain = indexer.chain();
                let from = chain.blocks.keys().next_back().map_or(1, |last| last + 1);
                for id in from..=tip {
                    chain.blocks.insert(id, empty_block(id));
                }
                chain.tips.clear();
                chain.last_tip = Some(tip);
            }),
        )
    }

    /// The finalized block at `block_id` is replaced by another one, served
    /// consistently by id and by hash.
    #[must_use]
    pub fn replace_block(base: std::sync::Arc<FakeIndexer>, block_id: u64) -> Self {
        Self::new(
            base,
            Box::new(move |indexer: &FakeIndexer| {
                let mut block = indexer.chain().blocks[&block_id].clone();
                block.header.hash = HashType([0xC5; 32]);
                block.header.timestamp += 1;
                indexer.replace_block(block);
            }),
        )
    }

    /// The finalized block at `block_id` is no longer served.
    #[must_use]
    pub fn drop_block(base: std::sync::Arc<FakeIndexer>, block_id: u64) -> Self {
        Self::new(
            base,
            Box::new(move |indexer: &FakeIndexer| {
                indexer.chain().blocks.remove(&block_id);
            }),
        )
    }

    /// Whether the change was made.
    pub fn changed(&self) -> bool {
        self.change.lock().expect("change").is_none()
    }
}

#[async_trait]
impl FinalizedIndexerApi for AfterAccountRead {
    async fn last_finalized_block_id(&self) -> Result<Option<u64>, ObservationError> {
        self.base.last_finalized_block_id().await
    }
    async fn block_by_id(&self, id: u64) -> Result<Option<Block>, ObservationError> {
        self.base.block_by_id(id).await
    }
    async fn block_by_hash(&self, hash: [u8; 32]) -> Result<Option<Block>, ObservationError> {
        self.base.block_by_hash(hash).await
    }
    async fn account_view_at_block(
        &self,
        actor: Actor,
        block_id: u64,
    ) -> Result<HistoricalAccount, ObservationError> {
        let account = self.base.account_view_at_block(actor, block_id).await;
        let change = self.change.lock().expect("change").take();
        if let Some(change) = change {
            change(&self.base);
        }
        account
    }
    async fn blocks_before(
        &self,
        before: u64,
        limit: u64,
    ) -> Result<Option<Vec<Block>>, ObservationError> {
        self.base.blocks_before(before, limit).await
    }
}
