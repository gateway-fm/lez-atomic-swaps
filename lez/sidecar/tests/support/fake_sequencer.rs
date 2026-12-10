//! An in-process LEZ v0.4.1 sequencer for tests: a JSON-RPC server with the
//! method names, positional parameters and result shapes of the v0.4.1
//! sequencer (`lez/sequencer/service/rpc/src/lib.rs` of the tag), over a
//! programmable chain state.
//!
//! It serves `checkHealth`, `getChannelId`, `getZoneId`, `getSequencerStatus`,
//! `getLastBlockId`, `getBlock`, `getFeeState`, `getAccount`,
//! `getAccountView`, `getAccountsNonces`, `sendTransaction`,
//! `getTransaction` and `getTransactionReceipt`.
//!
//! A sent transaction is admitted, not included: a test includes it with
//! [`FakeSequencer::include`], as succeeded or as reverted. Including a
//! transaction advances the head by one block and each signer's nonce by
//! one, and stores the key each signer's witness entry rotates to, as the
//! engine does for an applied and for a reverted transaction alike; nothing
//! else of the transaction is executed. A test can make the next calls of a
//! method fail ([`FakeSequencer::fail_next`]), hold the next lookup by hash
//! ([`FakeSequencer::lookup_hold`]) and include every sent transaction at
//! once ([`Chain::include_on_send`]).

use std::{
    collections::{BTreeMap, HashMap},
    net::SocketAddr,
    sync::{Arc, Mutex, MutexGuard},
};

use jsonrpsee::{
    RpcModule,
    server::{ServerBuilder, ServerHandle},
    types::ErrorObjectOwned,
};
use lee::{Account, AccountId, Actor};
use lee_core::signing_key::signature_program_id;
use lez_sidecar::sequencer_client::{
    BedrockStatus, BlockHeader, FeeReceipt, FeeStateQuote, HttpSequencer, LeeTransaction,
    SequencerBlock, SequencerStatus, TransactionHash, TransactionReceipt,
};
use lez_sidecar::transactions::genesis_zone;
use sha2::{Digest as _, Sha256};

/// The timestamp of block 1, in Unix milliseconds; each later block is one
/// second after its parent unless a test sets it.
pub const FIRST_BLOCK_TIMESTAMP_MS: u64 = 1_800_000_000_000;

/// The receipt the fake gives an included transaction.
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

/// The programmable chain behind the server.
#[derive(Debug)]
pub struct Chain {
    pub healthy: bool,
    pub channel_id: [u8; 32],
    /// The zone `getZoneId` serves when set; otherwise the zone of the
    /// channel and the genesis block, as a v0.4.1 sequencer derives it.
    pub zone_id: Option<[u8; 32]>,
    pub head: u64,
    pub accounts: HashMap<AccountId, Account>,
    /// Transactions admitted by `sendTransaction` and not included yet.
    pub pending: HashMap<TransactionHash, LeeTransaction>,
    /// Included transactions: the block and the receipt of each.
    pub included: HashMap<TransactionHash, (LeeTransaction, u64, TransactionReceipt)>,
    /// When set, `sendTransaction` answers with this JSON-RPC error.
    pub send_error: Option<(i32, String)>,
    /// Timestamps of blocks a test fixed; other blocks follow
    /// [`FIRST_BLOCK_TIMESTAMP_MS`].
    pub timestamps: BTreeMap<u64, u64>,
    /// Every request received: the method and its positional parameters.
    pub requests: Vec<(String, serde_json::Value)>,
    /// Methods that fail with a JSON-RPC internal error, as many more
    /// times as the count says (the request is still recorded).
    pub failures: HashMap<&'static str, usize>,
    /// When set, every sent transaction is included at once, succeeded
    /// (`true`) or reverted (`false`).
    pub include_on_send: Option<bool>,
    /// How many more sends are answered with a hash other than the sent
    /// transaction's (an unknown outcome to the sender); `usize::MAX`: all.
    pub wrong_send_replies: usize,
}

/// Holds one `getTransaction` lookup until the test releases it.
#[derive(Debug, Default)]
pub struct LookupHold {
    hold_next: std::sync::atomic::AtomicBool,
    held: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

impl LookupHold {
    /// The next `getTransaction` waits, after it is recorded, until
    /// [`Self::release`].
    pub fn hold_next(&self) {
        self.hold_next
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Returns once a held lookup waits.
    pub async fn held(&self) {
        self.held.notified().await;
    }

    /// Lets the held lookup go on.
    pub fn release(&self) {
        self.release.notify_one();
    }
}

/// The genesis block hash: the one of the fixtures' runtime
/// (`support::runtime`) and of the fake indexer, so the fake's zone is
/// `support::zone()`.
pub const GENESIS_HASH: [u8; 32] = [3; 32];

/// The hash of the fake's block at `height`.
#[must_use]
pub fn block_hash(height: u64) -> [u8; 32] {
    if height == 1 {
        return GENESIS_HASH;
    }
    Sha256::digest([b"fake-block".as_slice(), &height.to_le_bytes()].concat()).into()
}

impl Chain {
    /// The zone `getZoneId` serves.
    #[must_use]
    pub fn zone(&self) -> [u8; 32] {
        self.zone_id
            .unwrap_or_else(|| genesis_zone(&self.channel_id, &block_hash(1)))
    }

    fn block(&self, block_id: u64) -> Option<SequencerBlock> {
        if block_id == 0 || block_id > self.head {
            return None;
        }
        let hash_of = block_hash;
        let mut body: Vec<_> = self
            .included
            .iter()
            .filter(|(_, (_, block, _))| *block == block_id)
            .collect();
        body.sort_by_key(|(hash, _)| **hash);
        Some(SequencerBlock {
            header: BlockHeader {
                block_id,
                prev_block_hash: if block_id == 1 {
                    [0; 32]
                } else {
                    hash_of(block_id - 1)
                },
                hash: hash_of(block_id),
                timestamp: self
                    .timestamps
                    .get(&block_id)
                    .copied()
                    .unwrap_or(FIRST_BLOCK_TIMESTAMP_MS + (block_id - 1) * 1_000),
            },
            transactions: body
                .iter()
                .map(|(_, (transaction, _, _))| transaction.clone())
                .collect(),
            receipts: body.iter().map(|(_, (_, _, receipt))| *receipt).collect(),
            bedrock_status: BedrockStatus::Pending,
        })
    }

    /// Includes `transaction` in a new head block with `success`, and
    /// advances the nonce of each of its signers.
    pub fn include_transaction(&mut self, transaction: LeeTransaction, success: bool) -> u64 {
        let hash = transaction.hash();
        self.pending.remove(&hash);
        self.head += 1;
        if let Some(public) = transaction.as_public() {
            // Each signer's nonce advances and its account keeps the key its
            // witness entry rotates to, applied or reverted alike.
            for (signer, entry) in public
                .message()
                .nonces
                .keys()
                .zip(public.witness_set().entries())
            {
                let account = self.accounts.entry(*signer).or_default();
                account.nonce.0 += 1;
                *account = std::mem::take(account)
                    .with_actor_state(signature_program_id(), entry.next.encode());
            }
        }
        self.included
            .insert(hash, (transaction, self.head, receipt(success)));
        self.head
    }
}

/// A running fake sequencer.
#[derive(Debug)]
pub struct FakeSequencer {
    address: SocketAddr,
    chain: Arc<Mutex<Chain>>,
    handle: ServerHandle,
    /// The hold of the next `getTransaction` lookup.
    pub lookup_hold: Arc<LookupHold>,
}

impl Drop for FakeSequencer {
    fn drop(&mut self) {
        let _ = self.handle.stop();
    }
}

fn invalid_params(error: impl std::fmt::Display) -> ErrorObjectOwned {
    ErrorObjectOwned::owned(-32_602, error.to_string(), None::<()>)
}

/// The one positional parameter of a request.
fn one<T: serde::de::DeserializeOwned>(params: serde_json::Value) -> Result<T, ErrorObjectOwned> {
    serde_json::from_value::<(T,)>(params)
        .map(|(value,)| value)
        .map_err(invalid_params)
}

impl FakeSequencer {
    /// Starts the server on a free loopback port with one block (the
    /// genesis block, id 1) and no accounts.
    ///
    /// # Panics
    ///
    /// When the server cannot bind or a method is registered twice.
    #[allow(clippy::too_many_lines, reason = "one registration per RPC method")]
    pub async fn start() -> Self {
        let chain = Arc::new(Mutex::new(Chain {
            healthy: true,
            channel_id: [2; 32],
            zone_id: None,
            head: 1,
            accounts: HashMap::new(),
            pending: HashMap::new(),
            included: HashMap::new(),
            send_error: None,
            timestamps: BTreeMap::new(),
            requests: Vec::new(),
            failures: HashMap::new(),
            include_on_send: None,
            wrong_send_replies: 0,
        }));
        let lookup_hold = Arc::new(LookupHold::default());
        let mut module = RpcModule::new(Arc::clone(&chain));
        macro_rules! method {
            ($name:literal, |$chain:ident, $params:ident| $body:expr) => {
                module
                    .register_method($name, |params, context, _| {
                        let mut $chain = context.lock().expect("chain lock");
                        let $params: serde_json::Value =
                            params.parse().unwrap_or(serde_json::Value::Null);
                        $chain.requests.push(($name.to_owned(), $params.clone()));
                        if let Some(left) = $chain.failures.get_mut($name)
                            && *left > 0
                        {
                            *left -= 1;
                            return Err(ErrorObjectOwned::owned(
                                -32_603,
                                "node failure",
                                None::<()>,
                            ));
                        }
                        $body
                    })
                    .expect("method registers once");
            };
        }
        method!("checkHealth", |chain, _params| {
            if chain.healthy {
                Ok(())
            } else {
                Err(ErrorObjectOwned::owned(-32_603, "unhealthy", None::<()>))
            }
        });
        method!("getChannelId", |chain, _params| Ok::<_, ErrorObjectOwned>(
            hex::encode(chain.channel_id)
        ));
        method!("getZoneId", |chain, _params| Ok::<_, ErrorObjectOwned>(
            hex::encode(chain.zone())
        ));
        method!("getSequencerStatus", |chain, _params| {
            Ok::<_, ErrorObjectOwned>(SequencerStatus::Online {
                height: chain.head,
                is_our_turn: true,
            })
        });
        method!(
            "getLastBlockId",
            |chain, _params| Ok::<_, ErrorObjectOwned>(chain.head)
        );
        method!("getBlock", |chain, params| {
            one::<u64>(params).map(|block_id| chain.block(block_id))
        });
        method!("getFeeState", |chain, _params| {
            Ok::<_, ErrorObjectOwned>(FeeStateQuote {
                height: chain.head,
                base_fee_exec: 8,
                base_fee_stor: 8,
                next_base_fee_exec_floor: 7,
                next_base_fee_exec_ceiling: 9,
                next_base_fee_stor_floor: 7,
                next_base_fee_stor_ceiling: 9,
                max_gas_exec: 30_000_000,
                max_gas_stor: 1_000_000,
            })
        });
        method!("getAccount", |chain, params| {
            one::<AccountId>(params).map(|account_id| chain.accounts.get(&account_id).cloned())
        });
        method!("getAccountView", |chain, params| {
            one::<Actor>(params).map(|actor| {
                chain
                    .accounts
                    .get(&actor.account_id)
                    .map(|account| account.project([actor.program_account_id]))
            })
        });
        method!("getAccountsNonces", |chain, params| {
            one::<Vec<AccountId>>(params).map(|account_ids| {
                account_ids
                    .iter()
                    .map(|account_id| {
                        chain
                            .accounts
                            .get(account_id)
                            .map_or(0, |account| account.nonce.0)
                    })
                    .collect::<Vec<u128>>()
            })
        });
        method!("sendTransaction", |chain, params| {
            let transaction = one::<LeeTransaction>(params)?;
            if let Some((code, message)) = chain.send_error.clone() {
                return Err(ErrorObjectOwned::owned(code, message, None::<()>));
            }
            let hash = transaction.hash();
            if chain.wrong_send_replies > 0 {
                if chain.wrong_send_replies != usize::MAX {
                    chain.wrong_send_replies -= 1;
                }
                return Ok(TransactionHash([99; 32]));
            }
            if let Some(success) = chain.include_on_send {
                chain.include_transaction(transaction, success);
            } else {
                chain.pending.insert(hash, transaction);
            }
            Ok(hash)
        });
        let hold = Arc::clone(&lookup_hold);
        module
            .register_async_method("getTransaction", move |params, context, _| {
                let hold = Arc::clone(&hold);
                async move {
                    let params: serde_json::Value =
                        params.parse().unwrap_or(serde_json::Value::Null);
                    context
                        .lock()
                        .expect("chain lock")
                        .requests
                        .push(("getTransaction".to_owned(), params.clone()));
                    if hold
                        .hold_next
                        .swap(false, std::sync::atomic::Ordering::SeqCst)
                    {
                        hold.held.notify_one();
                        hold.release.notified().await;
                    }
                    let mut chain = context.lock().expect("chain lock");
                    if let Some(left) = chain.failures.get_mut("getTransaction")
                        && *left > 0
                    {
                        *left -= 1;
                        return Err(ErrorObjectOwned::owned(-32_603, "node failure", None::<()>));
                    }
                    one::<TransactionHash>(params).map(|hash| {
                        chain
                            .included
                            .get(&hash)
                            .map(|(transaction, block_id, _)| (transaction.clone(), *block_id))
                    })
                }
            })
            .expect("method registers once");
        method!("getTransactionReceipt", |chain, params| {
            one::<TransactionHash>(params)
                .map(|hash| chain.included.get(&hash).map(|(_, _, receipt)| *receipt))
        });

        let server = ServerBuilder::default()
            .build("127.0.0.1:0")
            .await
            .expect("bind");
        let address = server.local_addr().expect("address");
        let handle = server.start(module);
        Self {
            address,
            chain,
            handle,
            lookup_hold,
        }
    }

    /// The server's endpoint, `http://127.0.0.1:<port>/`.
    #[must_use]
    pub fn url(&self) -> String {
        format!("http://{}/", self.address)
    }

    /// A client of this server.
    ///
    /// # Panics
    ///
    /// Never: the endpoint is a valid URL.
    #[must_use]
    pub fn client(&self) -> HttpSequencer {
        HttpSequencer::new(&self.url().parse().expect("url")).expect("client")
    }

    /// The chain state, to read or to program.
    ///
    /// # Panics
    ///
    /// When a handler panicked while it held the lock.
    pub fn chain(&self) -> MutexGuard<'_, Chain> {
        self.chain.lock().expect("chain lock")
    }

    /// Creates or replaces an account.
    pub fn set_account(&self, account_id: AccountId, account: Account) {
        self.chain().accounts.insert(account_id, account);
    }

    /// Makes every later `sendTransaction` fail with this JSON-RPC error
    /// (`None`: sends are admitted again).
    pub fn fail_sends(&self, error: Option<(i32, &str)>) {
        self.chain().send_error = error.map(|(code, message)| (code, message.to_owned()));
    }

    /// Includes a previously sent transaction as succeeded or reverted and
    /// returns its block.
    ///
    /// # Panics
    ///
    /// When no such transaction was sent.
    pub fn include(&self, hash: TransactionHash, success: bool) -> u64 {
        let mut chain = self.chain();
        let transaction = chain.pending.remove(&hash).expect("a sent transaction");
        chain.include_transaction(transaction, success)
    }

    /// How many requests of `method` were received.
    #[must_use]
    pub fn calls(&self, method: &str) -> usize {
        self.chain()
            .requests
            .iter()
            .filter(|(name, _)| name == method)
            .count()
    }

    /// Makes the next `count` requests of `method` fail.
    pub fn fail_next(&self, method: &'static str, count: usize) {
        self.chain().failures.insert(method, count);
    }

    /// The requests received so far, oldest first.
    #[must_use]
    pub fn requests(&self) -> Vec<(String, serde_json::Value)> {
        self.chain().requests.clone()
    }
}
