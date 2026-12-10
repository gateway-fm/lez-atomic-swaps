//! The sidecar's own client of the LEZ v0.4.1 sequencer JSON-RPC.
//!
//! LEZ's `sequencer_service_rpc` and `common` crates pull the whole Bedrock
//! and libp2p graph, so the sidecar speaks the few methods it uses directly.
//! Every shape here is copied from the v0.4.1 tag:
//!
//! - `lez/sequencer/service/rpc/src/lib.rs` for the method names and
//!   parameters (positional),
//! - `lez/common/src/transaction.rs` and `lez/common/src/borsh_base64.rs` for
//!   [`LeeTransaction`]: a JSON string holding the standard base64 of the
//!   borsh of `enum { Public(PublicTransaction), PrivacyPreserving(..) }`,
//! - `lez/common/src/lib.rs` for the transaction hash: 64 lowercase hex,
//! - `lez/common/src/block.rs` for [`TransactionReceipt`], [`FeeReceipt`] and
//!   [`SequencerBlock`]: a JSON string holding the standard base64 of the
//!   borsh of `Block { header, body { transactions, receipts },
//!   bedrock_status }`, mirrored here field for field because `common` is
//!   not a dependency,
//! - `lez/sequencer/service/protocol/src/lib.rs` for [`FeeStateQuote`],
//!   [`SequencerStatus`], the hex channel id and the hex zone id,
//! - `lee_core::account` for `Account`, `Actor` and the base58 `AccountId`
//!   (an actor state is a JSON array of bytes on the sequencer).

use std::{fmt, str::FromStr};

use async_trait::async_trait;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use borsh::{BorshDeserialize, BorshSerialize};
use jsonrpsee::{
    core::{ClientError, client::ClientT as _},
    http_client::{HttpClient, HttpClientBuilder},
    rpc_params,
};
use lee::{Account, AccountId, Actor, PrivacyPreservingTransaction, PublicTransaction};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Error code of a transaction turned away because the mempool is full
/// (`MEMPOOL_IS_FULL_ERROR_CODE` in the v0.4.1 RPC crate).
pub const MEMPOOL_IS_FULL_ERROR_CODE: i32 = -31_900;
/// Error code the sequencer replies with while it is still bootstrapping
/// (`SEQUENCER_IS_NOT_ONLINE_ERROR_CODE`).
pub const SEQUENCER_IS_NOT_ONLINE_ERROR_CODE: i32 = -31_902;

/// JSON-RPC `InvalidParams`: the code of every refusal of a transaction
/// itself (`ErrorCode::InvalidParams` in the v0.4.1 RPC server).
pub const INVALID_PARAMS_ERROR_CODE: i32 = -32_602;

/// A transaction as the sequencer's RPC carries it.
#[derive(Debug, Clone, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
#[allow(
    clippy::large_enum_variant,
    reason = "the variants are the upstream borsh layout"
)]
pub enum LeeTransaction {
    Public(PublicTransaction),
    PrivacyPreserving(PrivacyPreservingTransaction),
}

impl LeeTransaction {
    /// The transaction's hash: SHA-256 of the borsh of the inner transaction.
    #[must_use]
    pub fn hash(&self) -> TransactionHash {
        TransactionHash(match self {
            Self::Public(transaction) => transaction.hash(),
            Self::PrivacyPreserving(transaction) => transaction.hash(),
        })
    }

    /// The public transaction, if this is one.
    #[must_use]
    pub const fn as_public(&self) -> Option<&PublicTransaction> {
        match self {
            Self::Public(transaction) => Some(transaction),
            Self::PrivacyPreserving(_) => None,
        }
    }

    /// The bytes the storage fee is charged for: the borsh length of the
    /// enum, tag included (`LeeTransaction::charged_bytes` upstream).
    ///
    /// # Panics
    ///
    /// Never: a transaction in memory serializes.
    #[must_use]
    pub fn charged_bytes(&self) -> u64 {
        u64::try_from(borsh::object_length(self).expect("a transaction serializes"))
            .expect("a transaction's size fits u64")
    }
}

impl From<PublicTransaction> for LeeTransaction {
    fn from(transaction: PublicTransaction) -> Self {
        Self::Public(transaction)
    }
}

impl Serialize for LeeTransaction {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let bytes = borsh::to_vec(self).map_err(serde::ser::Error::custom)?;
        serializer.serialize_str(&STANDARD.encode(bytes))
    }
}

impl<'de> Deserialize<'de> for LeeTransaction {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let encoded = <String as Deserialize>::deserialize(deserializer)?;
        let bytes = STANDARD
            .decode(encoded.as_bytes())
            .map_err(serde::de::Error::custom)?;
        borsh::from_slice(&bytes).map_err(serde::de::Error::custom)
    }
}

/// A transaction hash: 64 lowercase hex on the wire.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TransactionHash(pub [u8; 32]);

impl fmt::Display for TransactionHash {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&hex::encode(self.0))
    }
}

impl fmt::Debug for TransactionHash {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, formatter)
    }
}

impl FromStr for TransactionHash {
    type Err = hex::FromHexError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let mut bytes = [0_u8; 32];
        hex::decode_to_slice(text, &mut bytes)?;
        Ok(Self(bytes))
    }
}

impl Serialize for TransactionHash {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for TransactionHash {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        <String as Deserialize>::deserialize(deserializer)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

/// The fee one transaction paid.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, BorshSerialize, BorshDeserialize,
)]
pub struct FeeReceipt {
    pub gas_exec: u64,
    pub gas_stor: u64,
    pub fee_base: u128,
    pub tip: u128,
    pub refund: u128,
}

impl FeeReceipt {
    /// What the payer lost: the base fee and the tip.
    #[must_use]
    pub const fn paid(&self) -> u128 {
        self.fee_base.saturating_add(self.tip)
    }
}

/// The outcome of one included user transaction.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, BorshSerialize, BorshDeserialize,
)]
pub struct TransactionReceipt {
    /// `false`: the action reverted; the fee was charged and the signers'
    /// nonces advanced all the same.
    pub success: bool,
    pub fee: FeeReceipt,
}

/// A block's header (`BlockHeader` in `lez/common/src/block.rs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct BlockHeader {
    pub block_id: u64,
    pub prev_block_hash: [u8; 32],
    pub hash: [u8; 32],
    /// The block's timestamp in Unix milliseconds: the clock every validity
    /// window is checked against.
    pub timestamp: u64,
}

/// How far Bedrock has settled a block (`BedrockStatus` upstream).
#[derive(Debug, Clone, Copy, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub enum BedrockStatus {
    Pending,
    Safe,
    Finalized,
}

/// A block as the sequencer's `getBlock` returns it: the borsh layout of
/// `common::block::Block`, whose `body` is the two vectors in this order.
#[derive(Debug, Clone, PartialEq, Eq, BorshSerialize, BorshDeserialize)]
pub struct SequencerBlock {
    pub header: BlockHeader,
    pub transactions: Vec<LeeTransaction>,
    /// One per user transaction, parallel to `transactions`; the trailing
    /// fee and clock transactions the sequencer injects have none.
    pub receipts: Vec<TransactionReceipt>,
    pub bedrock_status: BedrockStatus,
}

impl SequencerBlock {
    /// The receipt of the transaction at `position`, if it is a user
    /// transaction.
    #[must_use]
    pub fn receipt(&self, position: usize) -> Option<&TransactionReceipt> {
        self.receipts.get(position)
    }

    /// Where `hash` sits in this block and how it ended, if the block
    /// includes it.
    #[must_use]
    pub fn inclusion_of(&self, hash: TransactionHash) -> Option<TransactionInclusion> {
        let position = self
            .transactions
            .iter()
            .position(|transaction| transaction.hash() == hash)?;
        let receipt = *self.receipt(position)?;
        let block_id = self.header.block_id;
        Some(if receipt.success {
            TransactionInclusion::Succeeded { block_id, receipt }
        } else {
            TransactionInclusion::Reverted { block_id, receipt }
        })
    }
}

impl Serialize for SequencerBlock {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let bytes = borsh::to_vec(self).map_err(serde::ser::Error::custom)?;
        serializer.serialize_str(&STANDARD.encode(bytes))
    }
}

impl<'de> Deserialize<'de> for SequencerBlock {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let encoded = <String as Deserialize>::deserialize(deserializer)?;
        let bytes = STANDARD
            .decode(encoded.as_bytes())
            .map_err(serde::de::Error::custom)?;
        borsh::from_slice(&bytes).map_err(serde::de::Error::custom)
    }
}

/// The head fee market (`getFeeState`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeeStateQuote {
    pub height: u64,
    pub base_fee_exec: u64,
    pub base_fee_stor: u64,
    pub next_base_fee_exec_floor: u64,
    pub next_base_fee_exec_ceiling: u64,
    pub next_base_fee_stor_floor: u64,
    pub next_base_fee_stor_ceiling: u64,
    pub max_gas_exec: u64,
    pub max_gas_stor: u64,
}

/// What the sequencer is doing (`getSequencerStatus`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "camelCase")]
pub enum SequencerStatus {
    #[serde(rename_all = "camelCase")]
    Bootstrapping {
        target_slot: Option<u64>,
        replayed_up_to_slot: Option<u64>,
        height: Option<u64>,
    },
    #[serde(rename_all = "camelCase")]
    Online { height: u64, is_our_turn: bool },
}

/// Why a sequencer call produced no answer.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SequencerError {
    /// The sequencer answered the call with a JSON-RPC error object: it
    /// received the request and refused it.
    #[error("the sequencer refused the call (code {code}): {message}")]
    Refused { code: i32, message: String },
    /// No well-formed answer arrived: the request may or may not have been
    /// received.
    #[error("the sequencer did not answer: {0}")]
    Transport(String),
    /// An answer arrived that is not the documented shape.
    #[error("the sequencer's answer does not decode: {0}")]
    Malformed(String),
}

/// What a failed `sendTransaction` says about the transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendFailure {
    /// The sequencer examined the transaction and turned it away before its
    /// mempool (JSON-RPC `-32602`): malformed, a bad or unaffordable fee, too
    /// large, refused at the head, or a signature its head cannot
    /// authenticate. These bytes were not admitted by this call.
    Refused,
    /// The sequencer did not take the transaction now and says why: its
    /// mempool is full or it is not online. These bytes were not admitted by
    /// this call; the same bytes may be sent again.
    NotAdmittedNow,
    /// Anything else: an internal error, a transport failure, a malformed
    /// answer. The transaction may or may not have been admitted; only its
    /// inclusion ([`TransactionInclusion`]) and the signer's nonce decide.
    Ambiguous,
}

impl SequencerError {
    /// Classifies this error as the answer to a `sendTransaction`.
    ///
    /// The codes are the ones `lez/sequencer/actors/rpc_server` of the
    /// v0.4.1 tag replies with: `InvalidParams` (`-32602`) for every refusal
    /// of the transaction itself, [`MEMPOOL_IS_FULL_ERROR_CODE`] and
    /// [`SEQUENCER_IS_NOT_ONLINE_ERROR_CODE`] for a sequencer that takes
    /// nothing now, `InternalError` (`-32603`) for failures after which
    /// admission is unknown. A refusal is never proof that the transaction
    /// is not included: another submission of the same bytes may have been
    /// admitted earlier.
    #[must_use]
    pub const fn send_failure(&self) -> SendFailure {
        match self {
            Self::Refused {
                code: INVALID_PARAMS_ERROR_CODE,
                ..
            } => SendFailure::Refused,
            Self::Refused {
                code: MEMPOOL_IS_FULL_ERROR_CODE | SEQUENCER_IS_NOT_ONLINE_ERROR_CODE,
                ..
            } => SendFailure::NotAdmittedNow,
            Self::Refused { .. } | Self::Transport(_) | Self::Malformed(_) => {
                SendFailure::Ambiguous
            }
        }
    }
}

impl From<ClientError> for SequencerError {
    fn from(error: ClientError) -> Self {
        match error {
            ClientError::Call(object) => Self::Refused {
                code: object.code(),
                message: object.message().to_owned(),
            },
            ClientError::ParseError(error) => Self::Malformed(error.to_string()),
            other => Self::Transport(other.to_string()),
        }
    }
}

/// The sequencer methods the sidecar uses.
#[async_trait]
pub trait SequencerApi: Send + Sync + fmt::Debug {
    /// `sendTransaction`: the hash the sequencer admitted the transaction
    /// under. Admission is not inclusion.
    async fn send_transaction(
        &self,
        transaction: LeeTransaction,
    ) -> Result<TransactionHash, SequencerError>;

    /// `getTransaction`: the transaction and the block that includes it. A
    /// reverted transaction is included and is returned here; only
    /// [`Self::transaction_receipt`] tells the two apart.
    async fn transaction(
        &self,
        hash: TransactionHash,
    ) -> Result<Option<(LeeTransaction, u64)>, SequencerError>;

    /// `getTransactionReceipt`: `None` for a transaction no block includes.
    async fn transaction_receipt(
        &self,
        hash: TransactionHash,
    ) -> Result<Option<TransactionReceipt>, SequencerError>;

    /// `getAccount`: `None` for an account that does not exist.
    async fn account(&self, account_id: AccountId) -> Result<Option<Account>, SequencerError>;

    /// `getAccountView`: the account's nonce and the one selected actor state.
    async fn account_view(&self, actor: Actor) -> Result<Option<Account>, SequencerError>;

    /// `getAccountsNonces`: one nonce per account id, in order.
    async fn accounts_nonces(
        &self,
        account_ids: Vec<AccountId>,
    ) -> Result<Vec<u128>, SequencerError>;

    /// `getFeeState`.
    async fn fee_state(&self) -> Result<FeeStateQuote, SequencerError>;

    /// `getLastBlockId`.
    async fn last_block_id(&self) -> Result<u64, SequencerError>;

    /// `getBlock`: `None` for a height the sequencer holds no block at.
    async fn block(&self, block_id: u64) -> Result<Option<SequencerBlock>, SequencerError>;

    /// `getChannelId`: the 32 bytes of the Bedrock channel.
    async fn channel_id(&self) -> Result<[u8; 32], SequencerError>;

    /// `getZoneId`: the zone of the head state, which every signature is
    /// bound to ([`crate::transactions::genesis_zone`]).
    async fn zone_id(&self) -> Result<[u8; 32], SequencerError>;

    /// `checkHealth`.
    async fn check_health(&self) -> Result<(), SequencerError>;

    /// `getSequencerStatus`.
    async fn status(&self) -> Result<SequencerStatus, SequencerError>;
}

/// [`SequencerApi`] over HTTP.
#[derive(Clone, Debug)]
pub struct HttpSequencer {
    client: HttpClient,
}

impl HttpSequencer {
    /// Builds a client for `endpoint`.
    ///
    /// # Errors
    ///
    /// Returns the transport's reason when the endpoint is not usable.
    pub fn new(endpoint: &url::Url) -> Result<Self, SequencerError> {
        Self::with_request_timeout(endpoint, std::time::Duration::from_secs(30))
    }

    /// Builds a client for `endpoint` whose calls give up after `timeout`.
    ///
    /// # Errors
    ///
    /// Returns the transport's reason when the endpoint is not usable.
    pub fn with_request_timeout(
        endpoint: &url::Url,
        timeout: std::time::Duration,
    ) -> Result<Self, SequencerError> {
        let client = HttpClientBuilder::default()
            .request_timeout(timeout)
            .build(endpoint.as_str())
            .map_err(SequencerError::from)?;
        Ok(Self { client })
    }

    /// Builds a client for `endpoint` with a request timeout, bounds on the
    /// size of one request and one response, and one request in flight.
    ///
    /// # Errors
    ///
    /// Returns the transport's reason when the endpoint is not usable.
    pub fn with_limits(
        endpoint: &url::Url,
        timeout: std::time::Duration,
        max_request_bytes: u32,
        max_response_bytes: u32,
    ) -> Result<Self, SequencerError> {
        let client = HttpClientBuilder::default()
            .request_timeout(timeout)
            .max_request_size(max_request_bytes)
            .max_response_size(max_response_bytes)
            .max_concurrent_requests(1)
            .build(endpoint.as_str())
            .map_err(SequencerError::from)?;
        Ok(Self { client })
    }
}

#[derive(Deserialize)]
struct ChannelIdWire(String);

fn decode_hex32(text: &str) -> Result<[u8; 32], SequencerError> {
    let mut bytes = [0_u8; 32];
    hex::decode_to_slice(text, &mut bytes)
        .map_err(|error| SequencerError::Malformed(error.to_string()))?;
    Ok(bytes)
}

#[async_trait]
impl SequencerApi for HttpSequencer {
    async fn send_transaction(
        &self,
        transaction: LeeTransaction,
    ) -> Result<TransactionHash, SequencerError> {
        Ok(self
            .client
            .request("sendTransaction", rpc_params![transaction])
            .await?)
    }

    async fn transaction(
        &self,
        hash: TransactionHash,
    ) -> Result<Option<(LeeTransaction, u64)>, SequencerError> {
        Ok(self
            .client
            .request("getTransaction", rpc_params![hash])
            .await?)
    }

    async fn transaction_receipt(
        &self,
        hash: TransactionHash,
    ) -> Result<Option<TransactionReceipt>, SequencerError> {
        Ok(self
            .client
            .request("getTransactionReceipt", rpc_params![hash])
            .await?)
    }

    async fn account(&self, account_id: AccountId) -> Result<Option<Account>, SequencerError> {
        Ok(self
            .client
            .request("getAccount", rpc_params![account_id])
            .await?)
    }

    async fn account_view(&self, actor: Actor) -> Result<Option<Account>, SequencerError> {
        Ok(self
            .client
            .request("getAccountView", rpc_params![actor])
            .await?)
    }

    async fn accounts_nonces(
        &self,
        account_ids: Vec<AccountId>,
    ) -> Result<Vec<u128>, SequencerError> {
        let expected = account_ids.len();
        let nonces: Vec<u128> = self
            .client
            .request("getAccountsNonces", rpc_params![account_ids])
            .await?;
        if nonces.len() == expected {
            Ok(nonces)
        } else {
            Err(SequencerError::Malformed(format!(
                "{} nonces for {expected} accounts",
                nonces.len()
            )))
        }
    }

    async fn fee_state(&self) -> Result<FeeStateQuote, SequencerError> {
        Ok(self.client.request("getFeeState", rpc_params![]).await?)
    }

    async fn last_block_id(&self) -> Result<u64, SequencerError> {
        Ok(self.client.request("getLastBlockId", rpc_params![]).await?)
    }

    async fn block(&self, block_id: u64) -> Result<Option<SequencerBlock>, SequencerError> {
        Ok(self
            .client
            .request("getBlock", rpc_params![block_id])
            .await?)
    }

    async fn channel_id(&self) -> Result<[u8; 32], SequencerError> {
        let ChannelIdWire(text) = self.client.request("getChannelId", rpc_params![]).await?;
        decode_hex32(&text)
    }

    async fn zone_id(&self) -> Result<[u8; 32], SequencerError> {
        let ChannelIdWire(text) = self.client.request("getZoneId", rpc_params![]).await?;
        decode_hex32(&text)
    }

    async fn check_health(&self) -> Result<(), SequencerError> {
        Ok(self.client.request("checkHealth", rpc_params![]).await?)
    }

    async fn status(&self) -> Result<SequencerStatus, SequencerError> {
        Ok(self
            .client
            .request("getSequencerStatus", rpc_params![])
            .await?)
    }
}

/// What the chain says about a submitted transaction.
///
/// LEZ v0.4.1 includes a transaction whose action fails: it is charged its
/// whole gas limit and its signers' nonces advance. "Not found" therefore no
/// longer follows from "did not take effect", and a found transaction did not
/// necessarily take effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransactionInclusion {
    /// No block includes the transaction (it may be pending, dropped as
    /// unaffordable, or never received).
    NotFound,
    /// A block includes it and its action was applied.
    Succeeded {
        block_id: u64,
        receipt: TransactionReceipt,
    },
    /// A block includes it and its action reverted: nothing but the fee and
    /// the nonces changed. This is final for these transaction bytes.
    Reverted {
        block_id: u64,
        receipt: TransactionReceipt,
    },
}

impl TransactionInclusion {
    /// Classifies the answers of `getTransaction` and `getTransactionReceipt`
    /// for one hash.
    ///
    /// A transaction without a receipt is one the sequencer injected itself
    /// (fee and clock transactions); no transaction of ours is one, so that
    /// pairing is reported as malformed rather than guessed at.
    ///
    /// # Errors
    ///
    /// Returns [`SequencerError::Malformed`] for a receipt without its
    /// transaction or a transaction without its receipt.
    pub fn classify(
        transaction: Option<u64>,
        receipt: Option<TransactionReceipt>,
    ) -> Result<Self, SequencerError> {
        match (transaction, receipt) {
            (None, None) => Ok(Self::NotFound),
            (Some(block_id), Some(receipt)) if receipt.success => {
                Ok(Self::Succeeded { block_id, receipt })
            }
            (Some(block_id), Some(receipt)) => Ok(Self::Reverted { block_id, receipt }),
            (Some(_), None) => Err(SequencerError::Malformed(
                "an included transaction has no receipt".to_owned(),
            )),
            (None, Some(_)) => Err(SequencerError::Malformed(
                "a receipt names no included transaction".to_owned(),
            )),
        }
    }

    /// Reads and classifies `hash` at the sequencer's head.
    ///
    /// # Errors
    ///
    /// Returns the sequencer's failure, or [`SequencerError::Malformed`] when
    /// its two answers disagree.
    pub async fn read(
        sequencer: &dyn SequencerApi,
        hash: TransactionHash,
    ) -> Result<Self, SequencerError> {
        // The receipt is read second: a transaction included between the two
        // reads then shows as "transaction absent, receipt present", which is
        // retried once rather than misread.
        for _ in 0..2 {
            let transaction = sequencer.transaction(hash).await?;
            let receipt = sequencer.transaction_receipt(hash).await?;
            match Self::classify(transaction.map(|(_, block_id)| block_id), receipt) {
                Err(SequencerError::Malformed(_)) => {}
                other => return other,
            }
        }
        Err(SequencerError::Malformed(
            "the transaction and its receipt disagree on inclusion".to_owned(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RECEIPT: TransactionReceipt = TransactionReceipt {
        success: true,
        fee: FeeReceipt {
            gas_exec: 100_000,
            gas_stor: 400,
            fee_base: 803_200,
            tip: 0,
            refund: 5_730_000,
        },
    };

    #[test]
    fn a_receipt_has_the_upstream_json_shape() {
        let json = serde_json::json!({
            "success": true,
            "fee": {
                "gas_exec": 100_000,
                "gas_stor": 400,
                "fee_base": 803_200,
                "tip": 0,
                "refund": 5_730_000,
            }
        });
        assert_eq!(serde_json::to_value(RECEIPT).unwrap(), json);
        assert_eq!(
            serde_json::from_value::<TransactionReceipt>(json).unwrap(),
            RECEIPT
        );
        assert_eq!(RECEIPT.fee.paid(), 803_200);
    }

    #[test]
    fn a_hash_is_lowercase_hex() {
        let hash = TransactionHash([0xAB; 32]);
        let json = serde_json::to_string(&hash).unwrap();
        assert_eq!(json, format!("\"{}\"", "ab".repeat(32)));
        assert_eq!(
            serde_json::from_str::<TransactionHash>(&json).unwrap(),
            hash
        );
        assert!(serde_json::from_str::<TransactionHash>("\"ab\"").is_err());
    }

    #[test]
    fn the_status_is_tagged_by_state() {
        let online: SequencerStatus = serde_json::from_value(
            serde_json::json!({"state": "online", "height": 9, "isOurTurn": true}),
        )
        .unwrap();
        assert_eq!(
            online,
            SequencerStatus::Online {
                height: 9,
                is_our_turn: true
            }
        );
        let bootstrapping: SequencerStatus = serde_json::from_value(serde_json::json!({
            "state": "bootstrapping", "targetSlot": 7, "replayedUpToSlot": null, "height": 3,
        }))
        .unwrap();
        assert_eq!(
            bootstrapping,
            SequencerStatus::Bootstrapping {
                target_slot: Some(7),
                replayed_up_to_slot: None,
                height: Some(3)
            }
        );
    }

    #[test]
    fn a_block_has_the_upstream_borsh_layout() {
        // Block { header { block_id, prev_block_hash, hash, timestamp },
        // body { transactions, receipts }, bedrock_status }, field by field.
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&7_u64.to_le_bytes());
        bytes.extend_from_slice(&[0x11; 32]);
        bytes.extend_from_slice(&[0x22; 32]);
        bytes.extend_from_slice(&1_700_000_000_123_u64.to_le_bytes());
        bytes.extend_from_slice(&0_u32.to_le_bytes());
        bytes.extend_from_slice(&1_u32.to_le_bytes());
        bytes.push(0); // success: false
        bytes.extend_from_slice(&100_000_u64.to_le_bytes());
        bytes.extend_from_slice(&400_u64.to_le_bytes());
        bytes.extend_from_slice(&803_200_u128.to_le_bytes());
        bytes.extend_from_slice(&0_u128.to_le_bytes());
        bytes.extend_from_slice(&5_730_000_u128.to_le_bytes());
        bytes.push(2); // Finalized
        let block = SequencerBlock {
            header: BlockHeader {
                block_id: 7,
                prev_block_hash: [0x11; 32],
                hash: [0x22; 32],
                timestamp: 1_700_000_000_123,
            },
            transactions: Vec::new(),
            receipts: vec![TransactionReceipt {
                success: false,
                ..RECEIPT
            }],
            bedrock_status: BedrockStatus::Finalized,
        };
        assert_eq!(borsh::to_vec(&block).unwrap(), bytes);
        assert_eq!(borsh::from_slice::<SequencerBlock>(&bytes).unwrap(), block);
        let json = serde_json::to_value(&block).unwrap();
        assert_eq!(json, serde_json::Value::String(STANDARD.encode(&bytes)));
        assert_eq!(
            serde_json::from_value::<SequencerBlock>(json).unwrap(),
            block
        );
        // Trailing bytes are not a block.
        bytes.push(0);
        assert!(borsh::from_slice::<SequencerBlock>(&bytes).is_err());
    }

    #[test]
    fn a_send_failure_is_a_refusal_only_for_the_codes_that_precede_the_mempool() {
        let refused = |code| SequencerError::Refused {
            code,
            message: String::new(),
        };
        assert_eq!(refused(-32_602).send_failure(), SendFailure::Refused);
        assert_eq!(
            refused(MEMPOOL_IS_FULL_ERROR_CODE).send_failure(),
            SendFailure::NotAdmittedNow
        );
        assert_eq!(
            refused(SEQUENCER_IS_NOT_ONLINE_ERROR_CODE).send_failure(),
            SendFailure::NotAdmittedNow
        );
        for ambiguous in [
            refused(-32_603),
            refused(-31_901),
            refused(-32_000),
            SequencerError::Transport("connection reset".to_owned()),
            SequencerError::Malformed("not a hash".to_owned()),
        ] {
            assert_eq!(ambiguous.send_failure(), SendFailure::Ambiguous);
        }
    }

    #[test]
    fn inclusion_separates_absent_applied_and_reverted() {
        let reverted = TransactionReceipt {
            success: false,
            ..RECEIPT
        };
        assert_eq!(
            TransactionInclusion::classify(None, None),
            Ok(TransactionInclusion::NotFound)
        );
        assert_eq!(
            TransactionInclusion::classify(Some(4), Some(RECEIPT)),
            Ok(TransactionInclusion::Succeeded {
                block_id: 4,
                receipt: RECEIPT
            })
        );
        assert_eq!(
            TransactionInclusion::classify(Some(4), Some(reverted)),
            Ok(TransactionInclusion::Reverted {
                block_id: 4,
                receipt: reverted
            })
        );
        assert!(TransactionInclusion::classify(Some(4), None).is_err());
        assert!(TransactionInclusion::classify(None, Some(RECEIPT)).is_err());
    }
}
