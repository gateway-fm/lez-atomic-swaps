//! The sequencer JSON-RPC calls the deployer makes, over LEZ v0.4.1's wire
//! shapes (`lez/sequencer/service/rpc`, `lez/common/src/transaction.rs`).
//!
//! The deployer does not depend on LEZ's `common` or RPC crates: they pull the
//! whole node graph. It needs five calls, written here against `lee` types.

use anyhow::{Context as _, Result, anyhow, bail};
use base64::Engine as _;
use jsonrpsee::{
    core::{client::ClientT as _, params::ArrayParams},
    http_client::{HttpClient, HttpClientBuilder},
    rpc_params,
};
use lee::{AccountId, Actor, PublicTransaction};
use lee_core::account::Account;
use serde::Deserialize;
use url::Url;

/// Borsh tag of `LeeTransaction::Public`, the first variant of the enum the
/// sequencer decodes a submitted transaction as.
const PUBLIC_TRANSACTION_TAG: u8 = 0;

/// The fee part of a transaction's receipt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct FeeReceipt {
    pub gas_exec: u64,
    pub gas_stor: u64,
    pub fee_base: u128,
    pub tip: u128,
    pub refund: u128,
}

/// What the sequencer records for an included user transaction. `success` is
/// false for an action that reverted: it is included and charged all the same.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub struct TransactionReceipt {
    pub success: bool,
    pub fee: FeeReceipt,
}

/// A transaction as the `sendTransaction` call carries it: the base64 of
/// `LeeTransaction::Public(transaction)`'s borsh bytes.
#[must_use]
pub fn encode_public_transaction(transaction: &PublicTransaction) -> String {
    let mut bytes = vec![PUBLIC_TRANSACTION_TAG];
    bytes.extend(transaction.to_bytes());
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// Refuses any endpoint that is not plain HTTP on a literal loopback address.
///
/// # Errors
///
/// When `rpc_url` is anything else.
pub fn validate_loopback_rpc_url(rpc_url: &str) -> Result<Url> {
    let url = Url::parse(rpc_url).context("the RPC URL does not parse")?;
    let loopback = match url.host() {
        Some(url::Host::Ipv4(address)) => address.is_loopback(),
        Some(url::Host::Ipv6(address)) => address.is_loopback(),
        Some(url::Host::Domain(_)) | None => false,
    };
    if url.scheme() != "http"
        || !loopback
        || url.port().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || !matches!(url.path(), "" | "/")
    {
        bail!("the RPC URL must be http://<literal loopback address>:<port>");
    }
    Ok(url)
}

#[derive(Debug, Clone)]
pub struct SequencerRpc {
    client: HttpClient,
}

impl SequencerRpc {
    /// # Errors
    ///
    /// When `rpc_url` is not a loopback endpoint or the client cannot be built.
    pub fn connect(rpc_url: &str) -> Result<Self> {
        let url = validate_loopback_rpc_url(rpc_url)?;
        let client = HttpClientBuilder::default()
            .request_timeout(std::time::Duration::from_secs(30))
            .max_request_size(8 * 1024 * 1024)
            .build(url.as_str())
            .context("the sequencer RPC client cannot be built")?;
        Ok(Self { client })
    }

    async fn call<T: serde::de::DeserializeOwned>(
        &self,
        method: &str,
        params: ArrayParams,
    ) -> Result<T> {
        self.client
            .request(method, params)
            .await
            .map_err(|error| anyhow!("sequencer {method} failed: {error}"))
    }

    /// Submits `transaction`; returns the hash the sequencer names it by.
    ///
    /// # Errors
    ///
    /// When the sequencer refuses the transaction or answers malformed.
    pub async fn send_transaction(&self, transaction: &PublicTransaction) -> Result<[u8; 32]> {
        let hash: String = self
            .call(
                "sendTransaction",
                rpc_params![encode_public_transaction(transaction)],
            )
            .await?;
        let expected = transaction.hash();
        let mut returned = [0_u8; 32];
        hex::decode_to_slice(&hash, &mut returned)
            .context("the sequencer returned a malformed transaction hash")?;
        if returned != expected {
            bail!("the sequencer returned the hash of another transaction");
        }
        Ok(returned)
    }

    /// The receipt of an included transaction, or `None` while it is not in a block.
    ///
    /// # Errors
    ///
    /// On an RPC failure.
    pub async fn transaction_receipt(&self, hash: &[u8; 32]) -> Result<Option<TransactionReceipt>> {
        self.call("getTransactionReceipt", rpc_params![hex::encode(hash)])
            .await
    }

    /// # Errors
    ///
    /// On an RPC failure.
    pub async fn nonce(&self, account_id: AccountId) -> Result<u128> {
        let nonces: Vec<u128> = self
            .call("getAccountsNonces", rpc_params![vec![account_id]])
            .await?;
        match nonces.as_slice() {
            [nonce] => Ok(*nonce),
            _ => bail!(
                "the sequencer returned {} nonces for one account",
                nonces.len()
            ),
        }
    }

    /// One actor's state and its account's nonce, or `None` for an account
    /// the chain does not hold.
    ///
    /// # Errors
    ///
    /// On an RPC failure.
    pub async fn account_view(&self, actor: Actor) -> Result<Option<Account>> {
        self.call("getAccountView", rpc_params![actor]).await
    }

    /// The zone every signature on this chain is bound to: the hash of the
    /// channel id and the genesis block's hash (LEZ v0.4.1).
    ///
    /// # Errors
    ///
    /// On an RPC failure or a malformed answer.
    pub async fn zone_id(&self) -> Result<[u8; 32]> {
        let zone: String = self.call("getZoneId", rpc_params![]).await?;
        let mut bytes = [0_u8; 32];
        hex::decode_to_slice(&zone, &mut bytes)
            .context("the sequencer returned a malformed zone id")?;
        Ok(bytes)
    }

    /// The channel the sequencer inscribes to, as lower-case hex.
    ///
    /// # Errors
    ///
    /// On an RPC failure or a malformed answer.
    pub async fn channel_id(&self) -> Result<String> {
        let channel_id: String = self.call("getChannelId", rpc_params![]).await?;
        if channel_id.len() != 64 || !channel_id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            bail!("the sequencer returned a malformed channel id");
        }
        Ok(channel_id.to_ascii_lowercase())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_literal_loopback_http_endpoints_are_accepted() {
        for accepted in [
            "http://127.0.0.1:3040",
            "http://[::1]:3040/",
            "http://127.0.0.2:1",
        ] {
            assert!(validate_loopback_rpc_url(accepted).is_ok(), "{accepted}");
        }
        for refused in [
            "https://127.0.0.1:3040",
            "http://localhost:3040",
            "http://127.0.0.1",
            "http://10.0.0.1:3040",
            "http://testnet.lez.logos.co:3040",
            "http://user@127.0.0.1:3040",
            "http://127.0.0.1:3040/rpc",
            "http://127.0.0.1:3040/?a=b",
            "ws://127.0.0.1:3040",
        ] {
            assert!(validate_loopback_rpc_url(refused).is_err(), "{refused}");
        }
    }
}
