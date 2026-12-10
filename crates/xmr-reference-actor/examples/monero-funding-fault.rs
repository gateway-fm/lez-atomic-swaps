//! The Maker's Monero funding transfer against a real Regtest monerod and
//! wallet-rpc, once, and how the funding tool classifies its outcome.
//!
//! `scripts/run-monero-funding-fault-e2e.sh` runs it after it has put a
//! fault-injecting proxy (`tests/e2e/monero/daemon-fault-proxy.py`) between
//! the wallet-rpc and monerod; nothing in a swap needs it. It calls the
//! funding tool's own transfer with its attempts
//! ([`xmr_reference_actor::send_maker_funding`]: reopen and refresh the role
//! wallet, the adapter's exact transfer with its lookup, its confirmations)
//! for a shared address derived from fixed test keys, and prints one JSON
//! line: the classification (`funded`, `not_sent` or `in_doubt`), the
//! transaction or the error, what the Maker actor records from the tool's
//! exit (`xmr-maker-actor`: `NotSent` reads `expired`; anything else but
//! success is `Invoked`, observed until found and `maker_funding_in_doubt`
//! once past its doubt time), and the shared address with its test view key
//! for the script to count the payments to it.
//!
//! Environment (all required):
//!
//! - `LEZ_XMR_FAULT_DAEMON_URL`, `LEZ_XMR_FAULT_WALLET_URL`: monerod and the
//!   Maker's wallet-rpc, literal loopback.
//! - `LEZ_XMR_FAULT_DAEMON_LOGIN_FILE`, `LEZ_XMR_FAULT_WALLET_LOGIN_FILE`:
//!   their Digest logins, `user:password`.
//! - `LEZ_XMR_FAULT_WALLET`: the role wallet (empty password) to pay from.
//! - `LEZ_XMR_FAULT_AMOUNT`: piconero to pay.
//! - `LEZ_XMR_FAULT_KEY_BYTE`: 1 to 200, the first byte of the fixed test
//!   keys, so that each case pays its own shared address.

use std::{env, fs};

use anyhow::{Context as _, Result, ensure};
use lez_xmr_monero_adapter::{
    LoopbackRpcEndpoint, MoneroChainIdentityAttestor, MoneroNetwork, MoneroRegtestMining,
    MoneroRegtestWalletEffects,
};
use lez_xmr_swap_sdk::{
    CrossCurveDleqProofV1, CrossCurveScalar, MoneroAddressNetworkV1, MoneroPrivateViewKey,
    MoneroSharedAddressV1,
};
use rand_chacha::ChaCha20Rng;
use rand_chacha::rand_core::SeedableRng as _;
use xmr_reference_actor::{MoneroFundingNotSent, send_maker_funding};

fn endpoint(url: &str, login: &str) -> Result<LoopbackRpcEndpoint> {
    let url = env::var(url).with_context(|| format!("{url} is required"))?;
    let path = env::var(login).with_context(|| format!("{login} is required"))?;
    let line = fs::read_to_string(&path).with_context(|| format!("read {path}"))?;
    let (user, password) = line
        .trim()
        .split_once(':')
        .context("a login is user:password")?;
    Ok(LoopbackRpcEndpoint::new(&url, user, password)?)
}

/// A Regtest shared address of two fixed test spend shares and a fixed test
/// view key, with that view key's bytes (test material, not a secret).
fn shared_address(key_byte: u8) -> Result<(MoneroSharedAddressV1, [u8; 32])> {
    let share = |offset: u8| -> Result<CrossCurveDleqProofV1> {
        let mut bytes = [0_u8; 32];
        bytes[0] = key_byte;
        bytes[1] = offset;
        let scalar = CrossCurveScalar::from_monero_little_endian(bytes)?;
        let mut rng = ChaCha20Rng::from_seed([key_byte.wrapping_add(offset); 32]);
        Ok(CrossCurveDleqProofV1::prove(&scalar, &mut rng)?)
    };
    let mut view_bytes = [0_u8; 32];
    view_bytes[0] = key_byte;
    view_bytes[1] = 3;
    let view_key = MoneroPrivateViewKey::from_monero_little_endian(view_bytes)?;
    let address = MoneroSharedAddressV1::derive(
        MoneroAddressNetworkV1::Regtest,
        &share(1)?,
        &share(2)?,
        &view_key,
    )?;
    Ok((address, view_bytes))
}

#[tokio::main]
async fn main() -> Result<()> {
    let daemon = endpoint(
        "LEZ_XMR_FAULT_DAEMON_URL",
        "LEZ_XMR_FAULT_DAEMON_LOGIN_FILE",
    )?;
    let wallet = endpoint(
        "LEZ_XMR_FAULT_WALLET_URL",
        "LEZ_XMR_FAULT_WALLET_LOGIN_FILE",
    )?;
    let role_wallet = env::var("LEZ_XMR_FAULT_WALLET").context("LEZ_XMR_FAULT_WALLET")?;
    let amount: u64 = env::var("LEZ_XMR_FAULT_AMOUNT")
        .context("LEZ_XMR_FAULT_AMOUNT")?
        .parse()?;
    let key_byte: u8 = env::var("LEZ_XMR_FAULT_KEY_BYTE")
        .context("LEZ_XMR_FAULT_KEY_BYTE")?
        .parse()?;
    ensure!(
        (1..=200).contains(&key_byte),
        "LEZ_XMR_FAULT_KEY_BYTE is 1 to 200"
    );

    let (shared, view_key) = shared_address(key_byte)?;
    let identity = MoneroChainIdentityAttestor::new(MoneroNetwork::Regtest, &daemon)?
        .discover()
        .await?;
    let mining = MoneroRegtestMining::prove(identity, &daemon).await?;
    let role = MoneroRegtestWalletEffects::new(&daemon, &wallet)?
        .with_role_wallet(role_wallet, String::new())?;
    let open = MoneroRegtestWalletEffects::new(&daemon, &wallet)?;

    let started = std::time::Instant::now();
    let outcome = send_maker_funding(&role, &open, Some(&mining), &shared, amount).await;
    let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let (classification, transaction, error, actor_funding, actor_status) = match &outcome {
        Ok(transaction) => (
            "funded",
            Some(hex::encode(transaction.0)),
            None,
            "Invoked (then Reconciled)",
            "both_legs_locked",
        ),
        Err(error) if error.downcast_ref::<MoneroFundingNotSent>().is_some() => (
            "not_sent",
            None,
            Some(format!("{error:#}")),
            "NotSent",
            "expired",
        ),
        Err(error) => (
            "in_doubt",
            None,
            Some(format!("{error:#}")),
            "Invoked",
            "maker_funding_in_doubt",
        ),
    };
    println!(
        "{}",
        serde_json::json!({
            "classification": classification,
            "transaction": transaction,
            "error": error,
            "elapsed_ms": elapsed_ms,
            "actor_funding": actor_funding,
            "actor_status": actor_status,
            "shared_address": shared.address_string(),
            "shared_view_key": hex::encode(view_key),
            "amount": amount,
        })
    );
    Ok(())
}
