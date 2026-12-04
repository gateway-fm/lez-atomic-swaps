//! What a role's own wallets hold, for the owner's desk: the role's Bitcoin
//! Core wallet and its LEZ owner account. Read only; nothing here signs or
//! spends, and every failure is reported as a state rather than an error so a
//! desk can show what it can.

use anyhow::{Context as _, Result};
use jsonrpsee::core::client::ClientT as _;
use jsonrpsee::rpc_params;
use jsonrpsee_http_client::HttpClientBuilder;
use serde::{Deserialize, Serialize};

use crate::config::BtcRoleRuntime;
use crate::funding::BitcoinWallet;
use crate::lez_endpoint::LezNodeEndpoint;

/// Whether a balance could be read.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BalanceStateV1 {
    /// Read from the chain just now.
    Available,
    /// The wallet or account exists but could not be read.
    Unavailable,
    /// This role has no such wallet configured.
    Disabled,
}

/// The role's Bitcoin Core wallet.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BitcoinBalanceV1 {
    pub state: BalanceStateV1,
    /// The Core wallet name, when one is configured.
    pub wallet: Option<String>,
    pub network: String,
    /// Confirmed coins plus own unconfirmed change, in satoshis.
    pub trusted_sat: u64,
    /// Unconfirmed coins from others, in satoshis.
    pub untrusted_pending_sat: u64,
    /// Coinbase outputs not yet spendable, in satoshis.
    pub immature_sat: u64,
}

/// The role's LEZ owner account.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LezBalanceV1 {
    pub state: BalanceStateV1,
    pub owner_account_hex: String,
    pub owner_account_base58: String,
    /// Atomic units.
    pub balance_atomic_units: u128,
    pub nonce: u64,
}

/// Both of a role's wallets.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WalletBalancesV1 {
    pub schema_version: u16,
    pub bitcoin: BitcoinBalanceV1,
    pub lez: LezBalanceV1,
}

/// The native token program's account id in Base58: `[0; 32]`. An account's
/// native balance is its actor state under this program.
pub const NATIVE_TOKEN_PROGRAM_BASE58: &str = "11111111111111111111111111111111";

/// One actor state as the LEZ v0.4.1 services encode it: the sequencer as a
/// JSON array of bytes, the indexer as a base64 string.
#[derive(Deserialize)]
#[serde(untagged)]
enum ActorStateJson {
    Bytes(Vec<u8>),
    Base64(String),
}

#[derive(Deserialize)]
struct AccountDataJson {
    actor_states: std::collections::BTreeMap<String, ActorStateJson>,
}

#[derive(Deserialize)]
struct AccountJson {
    nonce: u64,
    data: AccountDataJson,
}

/// The nonce and the native balance of an account as LEZ v0.4.1's
/// `getAccount` returns it, from the sequencer or from the indexer:
/// `{"nonce": n, "data": {"actor_states": {<program>: <state>}}}`. The native
/// balance is the state under the native token program, a 16-byte
/// little-endian amount; no state there is a balance of 0. `null` (an
/// account the chain does not know) is nonce 0 and balance 0.
///
/// # Errors
///
/// Fails on any other shape, and on a native state that is not 16 bytes.
pub fn native_balance_and_nonce(account: &serde_json::Value) -> Result<(u128, u64)> {
    use base64::Engine as _;
    if account.is_null() {
        return Ok((0, 0));
    }
    let account: AccountJson = serde_json::from_value(account.clone())
        .context("not a LEZ v0.4.1 account ({nonce, data: {actor_states}})")?;
    let state = match account.data.actor_states.get(NATIVE_TOKEN_PROGRAM_BASE58) {
        None => Vec::new(),
        Some(ActorStateJson::Bytes(bytes)) => bytes.clone(),
        Some(ActorStateJson::Base64(text)) => base64::engine::general_purpose::STANDARD
            .decode(text)
            .context("the native actor state is not base64")?,
    };
    let balance = if state.is_empty() {
        0
    } else {
        let length = state.len();
        let bytes: [u8; 16] = state
            .try_into()
            .map_err(|_| anyhow::anyhow!("the native actor state is {length} bytes, not 16"))?;
        u128::from_le_bytes(bytes)
    };
    Ok((balance, account.nonce))
}

/// The LEZ owner account's balance and nonce from the configured indexer:
/// finalized state, what the desk shows.
///
/// # Errors
///
/// Fails when the indexer is unreachable or answers something else.
pub async fn lez_owner_balance(runtime: &BtcRoleRuntime) -> Result<(u128, u64)> {
    lez_owner_account_at(runtime, runtime.lez_indexer(), "indexer").await
}

/// The LEZ owner account's balance and nonce from the configured sequencer:
/// the latest sequenced state, the one a transaction's nonce is checked
/// against. Finality (the indexer) can trail it by minutes.
///
/// # Errors
///
/// Fails when the sequencer is unreachable or answers something else.
pub async fn lez_owner_sequenced_balance(runtime: &BtcRoleRuntime) -> Result<(u128, u64)> {
    lez_owner_account_at(runtime, runtime.lez_sequencer(), "sequencer").await
}

async fn lez_owner_account_at(
    runtime: &BtcRoleRuntime,
    endpoint: &LezNodeEndpoint,
    source: &'static str,
) -> Result<(u128, u64)> {
    let client = HttpClientBuilder::default()
        .request_timeout(runtime.request_timeout())
        .build(endpoint.as_str())
        .with_context(|| format!("{source} client"))?;
    let account = bs58::encode(runtime.lez_owner_account()).into_string();
    // Both services answer `getAccount` with the LEZ v0.4.1 account: its
    // nonce and its actor states, the native balance among them.
    let account: serde_json::Value = client
        .request("getAccount", rpc_params![account])
        .await
        .with_context(|| format!("{source} getAccount"))?;
    native_balance_and_nonce(&account).with_context(|| format!("{source} getAccount"))
}

/// Everything the role's own wallets hold, never failing: a wallet that
/// cannot be read reports `unavailable` with zero amounts, a role without a
/// Bitcoin wallet reports `disabled`.
pub async fn role_wallet_balances(runtime: &BtcRoleRuntime) -> WalletBalancesV1 {
    let bitcoin_config = &runtime.config().bitcoin;
    let mut bitcoin = BitcoinBalanceV1 {
        state: BalanceStateV1::Disabled,
        wallet: bitcoin_config.wallet.clone(),
        network: bitcoin_config.network.network().to_string(),
        trusted_sat: 0,
        untrusted_pending_sat: 0,
        immature_sat: 0,
    };
    if bitcoin_config.wallet.is_some() {
        let read = async {
            BitcoinWallet::connect(
                &bitcoin_config.endpoint,
                &bitcoin_config.cookie_file,
                bitcoin_config.wallet.as_deref(),
                bitcoin_config.network.network(),
                runtime.request_timeout(),
            )?
            .balances()
            .await
        };
        match read.await {
            Ok(balances) => {
                bitcoin.state = BalanceStateV1::Available;
                bitcoin.trusted_sat = balances.trusted_sat;
                bitcoin.untrusted_pending_sat = balances.untrusted_pending_sat;
                bitcoin.immature_sat = balances.immature_sat;
            }
            Err(_) => bitcoin.state = BalanceStateV1::Unavailable,
        }
    }
    let owner = runtime.lez_owner_account();
    let mut lez = LezBalanceV1 {
        state: BalanceStateV1::Unavailable,
        owner_account_hex: hex::encode(owner),
        owner_account_base58: bs58::encode(owner).into_string(),
        balance_atomic_units: 0,
        nonce: 0,
    };
    if let Ok((balance, nonce)) = lez_owner_balance(runtime).await {
        lez.state = BalanceStateV1::Available;
        lez.balance_atomic_units = balance;
        lez.nonce = nonce;
    }
    WalletBalancesV1 {
        schema_version: 1,
        bitcoin,
        lez,
    }
}

#[cfg(test)]
mod lez_account_tests {
    use super::native_balance_and_nonce;
    use serde_json::json;

    // As the lez04 devnet's v0.4.1 services answered getAccount for a
    // genesis-funded account (1,000,000,000,000 units, nonce 0).
    #[test]
    fn the_sequencers_byte_array_is_read() {
        let account = json!({"nonce": 0, "data": {"actor_states": {
            "11111111111111111111111111111111": [0,16,165,212,232,0,0,0,0,0,0,0,0,0,0,0]}}});
        assert_eq!(
            native_balance_and_nonce(&account).unwrap(),
            (1_000_000_000_000, 0)
        );
    }

    #[test]
    fn the_indexers_base64_is_read() {
        let account = json!({"nonce": 7, "data": {"actor_states": {
            "11111111111111111111111111111111": "ABCl1OgAAAAAAAAAAAAAAA=="}}});
        assert_eq!(
            native_balance_and_nonce(&account).unwrap(),
            (1_000_000_000_000, 7)
        );
    }

    #[test]
    fn other_programs_states_are_not_the_balance() {
        let account = json!({"nonce": 2, "data": {"actor_states": {
            "7NETSts1DqojGHKFPcz76LkiBexzy4hJ2TQVAa2c9BvE": [1, 2, 3]}}});
        assert_eq!(native_balance_and_nonce(&account).unwrap(), (0, 2));
        assert_eq!(
            native_balance_and_nonce(&serde_json::Value::Null).unwrap(),
            (0, 0)
        );
    }

    #[test]
    fn the_v02_shape_is_refused() {
        assert!(
            native_balance_and_nonce(&json!({"balance": 5, "nonce": 1, "program_owner": [0]}))
                .is_err()
        );
        let short = json!({"nonce": 0, "data": {"actor_states": {"11111111111111111111111111111111": [1, 2]}}});
        assert!(native_balance_and_nonce(&short).is_err());
    }
}
