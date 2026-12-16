//! Narrow effect-bearing wallet boundary for the private M4 Regtest `PoC`.
//!
//! This module deliberately reuses the typed `monero-rpc` client. It neither
//! observes protocol eligibility nor authorizes release: callers must first
//! satisfy the Stage-B, finalized-LEZ, and adaptor-extraction gates. Each method
//! makes one wallet submission and then mines the agreement's fixed confirmation
//! count on a project-owned Regtest daemon. No submission is made twice: a
//! submission's Digest exchange is made again only after a 401, which the
//! wallet-rpc answers without running it; a transfer whose outcome is unknown
//! is looked up, not sent again. A read is made again after a transport
//! failure (see the crate documentation), the mining call a bounded number of
//! times.
//!
//! A Node runs one wallet-rpc per role and switches its open wallet between
//! the role wallet and per-swap shared wallets. An effect built with
//! [`MoneroRegtestWalletEffects::with_role_wallet`] reopens the role wallet
//! before it acts, because a restarted wallet-rpc has no wallet open and the
//! restore effects close the role wallet. Every tool of one role holds the
//! same [`MoneroWalletRpcLock`] for its whole run, so two swaps never switch
//! the wallet under each other.

use std::fmt;
use std::fs::{File, OpenOptions};
use std::num::NonZeroU64;
use std::path::Path;
use std::time::{Duration, Instant};

use lez_xmr_swap_sdk::{MoneroPrivateViewKey, MoneroSharedAddressV1, ReconstructedMoneroSpendKey};
use monero_rpc::monero::util::address::AddressType;
use monero_rpc::monero::{Address, Amount, PrivateKey};
use monero_rpc::{GenerateFromKeysArgs, RegtestDaemonJsonRpcClient, TransferType, WalletClient};
use thiserror::Error;

use super::{
    LoopbackRpcEndpoint, MoneroRegtestMining, MoneroTransactionId, REQUIRED_MONERO_CONFIRMATIONS,
    read_with_retries, valid_credential,
};

const WALLET_ACCOUNT_INDEX: u32 = 0;
const MAX_WALLET_FILENAME_BYTES: usize = 96;
/// Goes at `generateblocks`: one call can fail in the client although the
/// daemon is healthy (2026-11-15, a non-JSON body decoded as the answer), and
/// on Regtest nothing else mines. Blocks a failed call did mine are harmless:
/// confirmation checks ask for at least the fixed count.
const MINING_ATTEMPTS: u32 = 3;

/// A submitted exact funding transfer followed by local Regtest confirmations.
#[derive(Debug, Eq, PartialEq)]
#[must_use]
pub struct ConfirmedMoneroFunding {
    transaction_id: MoneroTransactionId,
    amount_piconero: u64,
    confirmation_tip_height: u64,
}

impl ConfirmedMoneroFunding {
    /// Submitted transaction identity. This is not output-observation evidence.
    #[must_use]
    pub const fn transaction_id(&self) -> MoneroTransactionId {
        self.transaction_id
    }

    /// Exact principal requested from the funding wallet.
    #[must_use]
    pub const fn amount_piconero(&self) -> u64 {
        self.amount_piconero
    }

    /// Height returned after generating the fixed local confirmation count.
    #[must_use]
    pub const fn confirmation_tip_height(&self) -> u64 {
        self.confirmation_tip_height
    }
}

/// A reconstructed-wallet sweep followed by local Regtest confirmations.
#[derive(Debug, Eq, PartialEq)]
#[must_use]
pub struct ConfirmedMoneroSweep {
    transaction_id: MoneroTransactionId,
    funded_amount_piconero: u64,
    received_amount_piconero: u64,
    fee_piconero: u64,
    confirmation_tip_height: u64,
}

/// One reconstructed-wallet sweep submission without confirmation mining.
///
/// This receipt is intentionally not finality evidence. A durable caller must
/// persist its transaction identity and use a separate read-only observer.
#[derive(Debug, Eq, PartialEq)]
#[must_use]
pub struct SubmittedMoneroSweep {
    transaction_id: MoneroTransactionId,
    funded_amount_piconero: u64,
    received_amount_piconero: u64,
    fee_piconero: u64,
}

impl SubmittedMoneroSweep {
    /// Sole submitted sweep transaction identity.
    #[must_use]
    pub const fn transaction_id(&self) -> MoneroTransactionId {
        self.transaction_id
    }

    /// Exact unlocked shared-wallet amount checked before submission.
    #[must_use]
    pub const fn funded_amount_piconero(&self) -> u64 {
        self.funded_amount_piconero
    }

    /// Exact amount directed to the destination after the fee.
    #[must_use]
    pub const fn received_amount_piconero(&self) -> u64 {
        self.received_amount_piconero
    }

    /// Exact fee reported for the sole sweep transaction.
    #[must_use]
    pub const fn fee_piconero(&self) -> u64 {
        self.fee_piconero
    }
}

/// What the chain says of the swap's shared output, read with the rebuilt
/// spend key ([`MoneroRegtestWalletEffects::reconcile_shared_sweep`]). `S`
/// is how a caller names the sweep that spent it: the adapter's
/// [`SubmittedMoneroSweep`], or the caller's own record of it.
#[derive(Clone, Debug, Eq, PartialEq)]
#[must_use]
pub enum SweepReconciliation<S> {
    /// The wallet holds no confirmed output of the swap's amount: there is
    /// nothing to sweep, or the wallet has not seen it yet.
    OutputNotFound,
    /// The output's key image is spent neither in a block nor in the daemon's
    /// pool: no sweep of it went out, or none is left. A sweep may be sent.
    Unspent,
    /// A transaction spending the output is in the daemon's pool: a sweep is
    /// pending and must not be sent again.
    SpendPending,
    /// The output is spent in a block, by the sweep the wallet reports.
    Spent(S),
}

/// The adapter's own reconciliation of the shared output.
pub type SharedSweepReconciliation = SweepReconciliation<SubmittedMoneroSweep>;

/// How often a sweep whose outcome was not known is sent again after the
/// chain proved the shared output unspent with nothing in the pool. Past it
/// the sweep stays in doubt for its owner, who recovers by hand
/// (`docs/sdk-lez-xmr.md`, "Recovering the Monero").
pub const MAX_SHARED_SWEEP_RESENDS: u32 = 5;

/// What to do with a sweep in doubt (started and not recorded: a crash, or
/// an answer lost after the wallet-rpc had it) once it is reconciled
/// ([`SweepReconciliation::decide`]). The Taker Node's claim sweep, the
/// Maker's refund worker and the SDK facade's actor all act on it.
#[derive(Clone, Debug, Eq, PartialEq)]
#[must_use]
pub enum InDoubtSweepDecision<S> {
    /// Spent in a block: that spend is the sweep (only the sweeping role
    /// holds the key by then). Record it; send nothing.
    Record(S),
    /// A spend is in the pool: send nothing, wait (mine on Regtest) and
    /// reconcile again.
    Wait,
    /// Nothing is pending: send again from a fresh wallet file, and count
    /// one resend. Two sweeps of the one output cannot both confirm, and each
    /// pays the role's wallet.
    Resend,
    /// Nothing is pending, and it was sent again
    /// [`MAX_SHARED_SWEEP_RESENDS`] times: send nothing more; the owner
    /// recovers by hand. Reconciling again still records a sweep that lands.
    ResendLimitReached,
    /// The wallet sees no confirmed output of the swap's amount (a daemon
    /// behind, or a restore height above the funding): send nothing and
    /// reconcile again later.
    OutputNotFound,
}

impl<S> SweepReconciliation<S> {
    /// The same reconciliation, with the spending sweep named by `name`.
    pub fn map_spent<T>(self, name: impl FnOnce(S) -> T) -> SweepReconciliation<T> {
        match self {
            Self::OutputNotFound => SweepReconciliation::OutputNotFound,
            Self::Unspent => SweepReconciliation::Unspent,
            Self::SpendPending => SweepReconciliation::SpendPending,
            Self::Spent(sweep) => SweepReconciliation::Spent(name(sweep)),
        }
    }

    /// What a sweep in doubt does next, given that it was already sent
    /// again `resends_made` times after an unspent reconciliation.
    pub fn decide(self, resends_made: u32) -> InDoubtSweepDecision<S> {
        match self {
            Self::Spent(sweep) => InDoubtSweepDecision::Record(sweep),
            Self::SpendPending => InDoubtSweepDecision::Wait,
            Self::Unspent if resends_made < MAX_SHARED_SWEEP_RESENDS => {
                InDoubtSweepDecision::Resend
            }
            Self::Unspent => InDoubtSweepDecision::ResendLimitReached,
            Self::OutputNotFound => InDoubtSweepDecision::OutputNotFound,
        }
    }
}

impl ConfirmedMoneroSweep {
    /// Sole sweep transaction identity.
    #[must_use]
    pub const fn transaction_id(&self) -> MoneroTransactionId {
        self.transaction_id
    }

    /// Exact unlocked shared-wallet amount checked before the sweep.
    #[must_use]
    pub const fn funded_amount_piconero(&self) -> u64 {
        self.funded_amount_piconero
    }

    /// Exact amount delivered to the Taker destination after the fee.
    #[must_use]
    pub const fn received_amount_piconero(&self) -> u64 {
        self.received_amount_piconero
    }

    /// Exact fee charged by the sole sweep transaction.
    #[must_use]
    pub const fn fee_piconero(&self) -> u64 {
        self.fee_piconero
    }

    /// Height returned after generating the fixed local confirmation count.
    #[must_use]
    pub const fn confirmation_tip_height(&self) -> u64 {
        self.confirmation_tip_height
    }
}

/// Exclusive advisory lock on one role's wallet-rpc.
///
/// Every tool that opens, uses, or closes a wallet on the role's wallet-rpc
/// acquires this lock on the same path first and holds it until it is done;
/// dropping the guard releases it. [`Self::acquire`] blocks until the lock is
/// free.
#[derive(Debug)]
#[must_use]
pub struct MoneroWalletRpcLock {
    _file: File,
}

impl MoneroWalletRpcLock {
    /// Opens or creates the lock file and blocks until its exclusive lock is held.
    ///
    /// # Errors
    ///
    /// Fails if the file cannot be opened or locked.
    pub fn acquire(path: &Path) -> Result<Self, MoneroWalletEffectError> {
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path)
            .map_err(|_| MoneroWalletEffectError::WalletRpcLock)?;
        file.lock()
            .map_err(|_| MoneroWalletEffectError::WalletRpcLock)?;
        Ok(Self { _file: file })
    }

    /// Like [`Self::acquire`], but waits at most `wait` for the holder: a
    /// caller with other work to do (a refund deadline) never queues behind
    /// a stalled wallet-rpc user without a bound.
    ///
    /// # Errors
    ///
    /// Fails if the file cannot be opened or locked, or with
    /// [`MoneroWalletEffectError::WalletRpcLock`] once `wait` has passed.
    pub fn acquire_within(path: &Path, wait: Duration) -> Result<Self, MoneroWalletEffectError> {
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path)
            .map_err(|_| MoneroWalletEffectError::WalletRpcLock)?;
        let deadline = Instant::now() + wait;
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(Self { _file: file }),
                Err(std::fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(100));
                }
                Err(_) => return Err(MoneroWalletEffectError::WalletRpcLock),
            }
        }
    }
}

/// Whether a transfer whose outcome is looked up can have reached monerod:
/// what a lookup that finds nothing proves.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Submission {
    /// The wallet-rpc answered with an error that wallet2 raises only before
    /// it submits ([`refused_before_submission`]): nothing was sent.
    Excluded,
    /// The answer was lost, or is an error wallet2 can raise once monerod
    /// may hold the transaction: an empty lookup proves nothing.
    Possible,
}

/// Whether a JSON-RPC error `code` of the wallet-rpc's `transfer` proves the
/// transaction never went to monerod (Monero v0.18.5.1,
/// `src/wallet/wallet_rpc_server.cpp` `on_transfer`, `validate_transfer`,
/// `fill_response` and `handle_rpc_exception`; `src/wallet/wallet2.cpp`
/// `create_transactions_2` and `commit_tx`).
///
/// Wallet2 sends the transaction (`commit_tx`, `/sendrawtransaction`) before
/// it records it or marks its inputs spent. When monerod's answer to that
/// submission is lost (a closed connection, an HTTP error, a busy or failed
/// status), wallet2 raises `no_connection_to_daemon` (-38),
/// `daemon_busy` (-3) or another error the wallet-rpc answers as
/// `GENERIC_TRANSFER_ERROR` (-4); after the submission the answer can also
/// fail as `UNKNOWN_ERROR` (-1). monerod may have accepted the transaction
/// by then, and the wallet holds no record of it, so those codes, and any
/// other, leave the transfer in doubt. The codes below are answered only by
/// the checks and the transaction construction that come before any
/// submission.
const fn refused_before_submission(code: i64) -> bool {
    matches!(
        code,
        -2  // WRONG_ADDRESS: validate_transfer
            | -5 // WRONG_PAYMENT_ID: validate_transfer
            | -7 // DENIED: restricted mode
            | -13 // NOT_OPEN: no wallet open
            | -14 // ACCOUNT_INDEX_OUT_OF_BOUNDS: create_transactions_2
            | -15 // ADDRESS_INDEX_OUT_OF_BOUNDS: create_transactions_2
            | -16 // TX_NOT_POSSIBLE: create_transactions_2, or none created
            | -17 // NOT_ENOUGH_MONEY: create_transactions_2
            | -18 // TX_TOO_LARGE: more than one transaction created
            | -19 // NOT_ENOUGH_OUTS_TO_MIX: create_transactions_2
            | -20 // ZERO_DESTINATION: validate_transfer, create_transactions_2
            | -37 // NOT_ENOUGH_UNLOCKED_MONEY: create_transactions_2
            | -46 // ZERO_AMOUNT: create_transactions_2
            | -48 // DISABLED: multisig not enabled
            | -50 // NONZERO_UNLOCK_TIME: on_transfer
    )
}

/// The role's own wallet on its wallet-rpc.
struct RoleWallet {
    filename: String,
    /// Cleared from memory when the wallet handle is dropped; never printed
    /// (`MoneroRegtestWalletEffects`'s `Debug` names the filename only).
    password: zeroize::Zeroizing<String>,
}

/// Typed one-attempt wallet and Regtest-daemon effect boundary.
pub struct MoneroRegtestWalletEffects {
    daemon: RegtestDaemonJsonRpcClient,
    wallet: WalletClient,
    /// `sweep_single`, which the typed client does not offer, goes through
    /// this client to the same wallet-rpc with the same Digest login.
    raw_wallet: RawWalletRpc,
    /// monerod's `/is_key_image_spent`, which the typed client lacks: whether
    /// the shared output is spent in a block, spent in the pool, or unspent.
    key_images: RawWalletRpc,
    daemon_origin: String,
    wallet_origin: String,
    role_wallet: Option<RoleWallet>,
}

/// A bare JSON-RPC route to the wallet-rpc for the calls that send money
/// (`transfer`, and `sweep_single`, which the typed client lacks). Unlike the
/// typed client it reads the HTTP status before the body, so a request the
/// wallet-rpc refused is told apart from one whose answer was lost.
struct RawWalletRpc {
    client: reqwest::Client,
    url: String,
    username: String,
    password: String,
}

/// Attempts of one raw call's Digest exchange. A 401 to the answering leg is
/// what the client's pool causes when it sends the answer on another
/// connection than its challenge (see the crate documentation); the
/// wallet-rpc ran nothing, so the exchange starts once more with a fresh
/// challenge. Credentials it refuses are refused every time.
const RAW_CALL_AUTH_ATTEMPTS: u32 = 3;

/// How a raw wallet-rpc call failed.
#[derive(Debug)]
enum RawCallError {
    /// The wallet-rpc did not run the method: the connection failed, or it
    /// refused the request with a 4xx status before reading its body as a
    /// call (a 401 after every Digest attempt, among them).
    NotRun(String),
    /// It may have run the method: the answer was lost or cut off, came with
    /// a 5xx status, or was not a JSON-RPC answer.
    MayHaveRun(String),
    /// It answered the call with a JSON-RPC error (its code, when it has
    /// one): the wallet-rpc process that ran (or refused) it is the one a
    /// lookup then reads.
    ErrorReply(Option<i64>, String),
}

impl fmt::Display for RawCallError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotRun(cause) | Self::MayHaveRun(cause) | Self::ErrorReply(_, cause) => {
                formatter.write_str(cause)
            }
        }
    }
}

impl RawWalletRpc {
    fn new(endpoint: &LoopbackRpcEndpoint) -> Result<Self, MoneroWalletEffectError> {
        Ok(Self {
            client: reqwest::Client::builder()
                .timeout(super::RPC_REQUEST_TIMEOUT)
                .build()
                .map_err(|_| MoneroWalletEffectError::RpcClientBuild)?,
            url: format!("{}/json_rpc", endpoint.base_url),
            username: endpoint.username.clone(),
            password: endpoint.password.clone(),
        })
    }

    /// The same route to one of monerod's plain JSON endpoints
    /// (`/is_key_image_spent`), which take their parameters as the body.
    fn daemon_endpoint(
        endpoint: &LoopbackRpcEndpoint,
        path: &'static str,
    ) -> Result<Self, MoneroWalletEffectError> {
        let mut route = Self::new(endpoint)?;
        route.url = format!("{}/{path}", endpoint.base_url);
        Ok(route)
    }

    /// One call of a plain JSON endpoint: `params` is the body, and the
    /// answer is the whole reply, whose `status` must be `OK`.
    async fn call_plain(
        &self,
        label: &'static str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, RawCallError> {
        let reply = self.post(label, params.to_string()).await?;
        if reply.get("status").and_then(serde_json::Value::as_str) != Some("OK") {
            return Err(RawCallError::ErrorReply(
                None,
                format!(
                    "{label}: status {}",
                    reply.get("status").unwrap_or(&serde_json::Value::Null)
                ),
            ));
        }
        Ok(reply)
    }

    /// One call. Only the Digest exchange is made again, and only after a
    /// 401, which proves the wallet-rpc ran nothing; the caller decides what
    /// any other failure means.
    async fn call(
        &self,
        method: &'static str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, RawCallError> {
        let body = serde_json::json!({
            "jsonrpc": "2.0", "id": "0", "method": method, "params": params,
        })
        .to_string();
        let mut reply = self.post(method, body).await?;
        if let Some(error) = reply.get("error") {
            return Err(RawCallError::ErrorReply(
                error["code"].as_i64(),
                format!("{method}: wallet-rpc error: {error}"),
            ));
        }
        Ok(reply["result"].take())
    }

    /// Posts `body` and reads the JSON answer, telling a request that never
    /// ran apart from one whose answer was lost.
    async fn post(&self, method: &str, body: String) -> Result<serde_json::Value, RawCallError> {
        use diqwest::WithDigestAuth as _;
        let mut attempt = 1;
        let response = loop {
            let sent = self
                .client
                .post(&self.url)
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(body.clone())
                .send_with_digest_auth(&self.username, &self.password)
                .await;
            let response = match sent {
                Ok(response) => response,
                Err(diqwest::error::Error::Reqwest(error)) if error.is_connect() => {
                    return Err(RawCallError::NotRun(format!("{method}: {error}")));
                }
                Err(diqwest::error::Error::Reqwest(error)) => {
                    return Err(RawCallError::MayHaveRun(format!("{method}: {error}")));
                }
                // The challenge could not be answered: only the
                // unauthenticated leg reached the wallet-rpc.
                Err(error) => return Err(RawCallError::NotRun(format!("{method}: {error}"))),
            };
            let status = response.status();
            if status == reqwest::StatusCode::UNAUTHORIZED && attempt < RAW_CALL_AUTH_ATTEMPTS {
                attempt += 1;
                continue;
            }
            if status.is_client_error() {
                return Err(RawCallError::NotRun(format!(
                    "{method}: HTTP {}",
                    status.as_u16()
                )));
            }
            if status != reqwest::StatusCode::OK {
                return Err(RawCallError::MayHaveRun(format!(
                    "{method}: HTTP {}",
                    status.as_u16()
                )));
            }
            break response;
        };
        let bytes = response
            .bytes()
            .await
            .map_err(|error| RawCallError::MayHaveRun(format!("{method}: {error}")))?;
        serde_json::from_slice(&bytes)
            .map_err(|error| RawCallError::MayHaveRun(format!("{method}: {error}")))
    }
}

impl MoneroRegtestWalletEffects {
    /// Creates a composite from distinct credential-configured loopback origins.
    ///
    /// # Errors
    ///
    /// Rejects aliased origins or a typed-client construction failure.
    pub fn new(
        daemon: &LoopbackRpcEndpoint,
        wallet: &LoopbackRpcEndpoint,
    ) -> Result<Self, MoneroWalletEffectError> {
        if daemon.base_url == wallet.base_url {
            return Err(MoneroWalletEffectError::AliasedRpcOrigins);
        }
        let daemon_client = daemon
            .client()
            .map_err(|_| MoneroWalletEffectError::RpcClientBuild)?
            .daemon()
            .regtest();
        let wallet_client = wallet
            .client()
            .map_err(|_| MoneroWalletEffectError::RpcClientBuild)?
            .wallet();
        Ok(Self {
            daemon: daemon_client,
            wallet: wallet_client,
            raw_wallet: RawWalletRpc::new(wallet)?,
            key_images: RawWalletRpc::daemon_endpoint(daemon, "is_key_image_spent")?,
            daemon_origin: daemon.base_url.clone(),
            wallet_origin: wallet.base_url.clone(),
            role_wallet: None,
        })
    }

    /// Names the role wallet that every effect reopens before it acts.
    ///
    /// The password may be empty, as the devnet's role wallets have none.
    ///
    /// # Errors
    ///
    /// Rejects an unsafe filename or password before any RPC.
    pub fn with_role_wallet(
        mut self,
        filename: String,
        password: String,
    ) -> Result<Self, MoneroWalletEffectError> {
        validate_wallet_filename(&filename)?;
        if !password.is_empty() && !valid_credential(&password, true) {
            return Err(MoneroWalletEffectError::InvalidWalletPassword);
        }
        self.role_wallet = Some(RoleWallet {
            filename,
            password: zeroize::Zeroizing::new(password),
        });
        Ok(self)
    }

    /// Opens the role wallet named by [`Self::with_role_wallet`], closing the
    /// wallet-rpc's current wallet; without one it does nothing.
    ///
    /// # Errors
    ///
    /// Fails closed if the typed wallet open operation fails.
    pub async fn open_role_wallet(&self) -> Result<(), MoneroWalletEffectError> {
        let Some(role_wallet) = &self.role_wallet else {
            return Ok(());
        };
        read_with_retries(|| {
            self.wallet.open_wallet(
                role_wallet.filename.clone(),
                Some(role_wallet.password.to_string()),
            )
        })
        .await
        .map_err(rpc_error(OP_OPEN_ROLE_WALLET))
    }

    /// Returns the role wallet's (or, without one, the currently open
    /// wallet's) primary standard address.
    ///
    /// The typed wallet RPC is restricted to account zero and address index
    /// zero. The returned account address is then rejected unless it is a
    /// standard address, making it suitable for the destination and local
    /// Regtest-mining boundaries in this module.
    ///
    /// # Errors
    ///
    /// Fails closed if the typed wallet query fails or the wallet returns a
    /// non-standard primary address.
    pub async fn primary_standard_address(&self) -> Result<Address, MoneroWalletEffectError> {
        self.open_role_wallet().await?;
        let address =
            read_with_retries(|| self.wallet.get_address(WALLET_ACCOUNT_INDEX, Some(vec![0])))
                .await
                .map_err(rpc_error("current wallet primary address"))?
                .address;
        validate_standard_address(&address)?;
        Ok(address)
    }

    /// The role wallet's (or, without one, the open wallet's) primary address,
    /// total and unlocked balance in piconero.
    ///
    /// # Errors
    ///
    /// Fails closed if the typed wallet queries fail.
    pub async fn role_wallet_balance(
        &self,
    ) -> Result<(Address, u64, u64), MoneroWalletEffectError> {
        let address = self.primary_standard_address().await?;
        let balance = read_with_retries(|| self.wallet.get_balance(WALLET_ACCOUNT_INDEX, None))
            .await
            .map_err(rpc_error("role wallet balance"))?;
        Ok((
            address,
            balance.balance.as_pico(),
            balance.unlocked_balance.as_pico(),
        ))
    }

    /// Submits one exact transfer from the role wallet (or, without one, the
    /// currently open wallet) and locally generates ten confirmation blocks.
    ///
    /// The destination and amount remain subject to a separate
    /// [`crate::MoneroOutputVerifier`] observation before any secret release.
    ///
    /// # Errors
    ///
    /// Fails before submission for a non-standard destination or zero amount,
    /// and fails closed on any typed wallet/daemon response mismatch.
    pub async fn fund_exact_and_confirm(
        &self,
        mining: &MoneroRegtestMining,
        destination: Address,
        amount_piconero: u64,
    ) -> Result<ConfirmedMoneroFunding, MoneroWalletEffectError> {
        validate_standard_address(&destination)?;
        let amount = NonZeroU64::new(amount_piconero).ok_or(MoneroWalletEffectError::ZeroAmount)?;
        self.open_role_wallet().await?;
        let mining_address =
            read_with_retries(|| self.wallet.get_address(WALLET_ACCOUNT_INDEX, Some(vec![0])))
                .await
                .map_err(rpc_error(OP_FUNDING_WALLET_ADDRESS))?
                .address;
        let transaction_id = self.submit_exact(destination, amount).await?;
        let confirmation_tip_height = self.mine_confirmations(mining, mining_address).await?;
        Ok(ConfirmedMoneroFunding {
            transaction_id,
            amount_piconero: amount.get(),
            confirmation_tip_height,
        })
    }

    /// Submits one exact transfer from the role wallet (or, without one, the
    /// currently open wallet) to the Stage-A shared address and returns its
    /// transaction; it never mines. This is the funding effect for a network
    /// whose blocks others mine, such as Stagenet: the caller waits for the
    /// confirmations with [`crate::MoneroOutputVerifier`].
    ///
    /// # Errors
    ///
    /// Fails before submission for an address that is not a standard one or a
    /// zero amount, and fails closed on a typed wallet response mismatch.
    pub async fn fund_shared_exact_once(
        &self,
        destination: &MoneroSharedAddressV1,
        amount_piconero: u64,
    ) -> Result<MoneroTransactionId, MoneroWalletEffectError> {
        let destination = parse_shared_standard_address(destination)?;
        let amount = NonZeroU64::new(amount_piconero).ok_or(MoneroWalletEffectError::ZeroAmount)?;
        self.open_role_wallet().await?;
        self.submit_exact(destination, amount).await
    }

    /// Sends one exact transfer from the open wallet and returns its
    /// transaction.
    ///
    /// The transfer goes as one raw JSON-RPC call ([`RawWalletRpc`]), whose
    /// failure says whether the wallet-rpc can have run it. One it did not
    /// run is [`MoneroWalletEffectError::RequestNotSent`]. One it may have
    /// run (an error answer, or the answer lost, cut off or not a transfer
    /// receipt) is looked up in the wallet's outgoing and pending transfers
    /// by destination and amount: the wallet-rpc runs one request at a time,
    /// so the lookup sees what the wallet recorded. Found, it is the funding.
    /// Not found, nothing was sent only when the error is one wallet2 raises
    /// before it submits the transaction to monerod
    /// ([`refused_before_submission`]); after any other error or a lost
    /// answer, and when the lookup fails, the transfer is in doubt
    /// ([`MoneroWalletEffectError::Rpc`]) and is never sent again: monerod
    /// may hold a transaction whose answer wallet2 lost, unrecorded.
    async fn submit_exact(
        &self,
        destination: Address,
        amount: NonZeroU64,
    ) -> Result<MoneroTransactionId, MoneroWalletEffectError> {
        let sent = self
            .raw_wallet
            .call(
                "transfer",
                serde_json::json!({
                    "destinations": [{
                        "address": destination.to_string(),
                        "amount": amount.get(),
                    }],
                    "account_index": WALLET_ACCOUNT_INDEX,
                    "priority": 0,
                    "do_not_relay": false,
                    "get_tx_key": true,
                }),
            )
            .await;
        let reply = match sent {
            Ok(reply) => reply,
            Err(RawCallError::NotRun(cause)) => {
                return Err(MoneroWalletEffectError::RequestNotSent {
                    operation: OP_FUND_EXACT_TRANSFER,
                    cause: bounded_cause(&cause),
                });
            }
            // The wallet-rpc answered: it ran the transfer to an error, or
            // refused it, and the lookup reads the same process's record.
            // Only an error wallet2 raises before it submits proves nothing
            // was sent: monerod may have accepted a transaction whose answer
            // wallet2 lost, which it then neither records nor marks spent.
            Err(RawCallError::ErrorReply(code, cause)) => {
                let submission = if code.is_some_and(refused_before_submission) {
                    Submission::Excluded
                } else {
                    Submission::Possible
                };
                return self
                    .look_up_transfer(destination, amount, &cause, submission)
                    .await;
            }
            // Lost on the way: a wallet-rpc restarted meanwhile may have
            // relayed the transfer and lost its unsaved record of it.
            Err(RawCallError::MayHaveRun(cause)) => {
                return self
                    .look_up_transfer(destination, amount, &cause, Submission::Possible)
                    .await;
            }
        };
        let Some(transaction_id) = transaction_hash(&reply["tx_hash"]) else {
            return self
                .look_up_transfer(
                    destination,
                    amount,
                    "transfer answer has no transaction hash",
                    Submission::Possible,
                )
                .await;
        };
        if reply["amount"].as_u64() != Some(amount.get()) {
            return Err(MoneroWalletEffectError::FundingAmountMismatch);
        }
        Ok(transaction_id.into())
    }

    /// Resolves a transfer whose outcome is unknown (`cause`) from the open
    /// wallet's outgoing and pending transfers: the one paying exactly
    /// `amount` to `destination` is the funding.
    ///
    /// An empty lookup proves nothing was sent only after the wallet-rpc
    /// answered the transfer with an error wallet2 raises before it submits
    /// (`Submission::Excluded`). After any other error, monerod may have
    /// accepted a transaction whose answer wallet2 lost (wallet2 records it
    /// only after that answer), and after an answer lost on the way the
    /// wallet-rpc may have relayed the transfer and restarted without its
    /// record: the funding stays in doubt, for the observer to find on the
    /// chain.
    async fn look_up_transfer(
        &self,
        destination: Address,
        amount: NonZeroU64,
        cause: &str,
        submission: Submission,
    ) -> Result<MoneroTransactionId, MoneroWalletEffectError> {
        let in_doubt = |lookup: String| MoneroWalletEffectError::Rpc {
            operation: OP_FUND_EXACT_TRANSFER,
            cause: bounded_cause(&format!("{cause}; {lookup}")),
        };
        let mut found = Vec::new();
        let mut attempt = 1;
        let transfers = loop {
            match self
                .raw_wallet
                .call(
                    "get_transfers",
                    serde_json::json!({
                        "in": false, "out": true, "pending": true, "failed": false,
                        "pool": false, "account_index": WALLET_ACCOUNT_INDEX,
                    }),
                )
                .await
            {
                Ok(transfers) => break transfers,
                Err(_) if attempt < LOOKUP_ATTEMPTS => attempt += 1,
                Err(error) => return Err(in_doubt(format!("lookup failed: {error}"))),
            }
        };
        let destination = destination.to_string();
        for category in ["out", "pending"] {
            let Some(entries) = transfers.get(category) else {
                continue;
            };
            let Some(entries) = entries.as_array() else {
                return Err(in_doubt(format!("lookup: `{category}` is not a list")));
            };
            for entry in entries {
                let pays = entry["destinations"].as_array().is_some_and(|paid| {
                    paid.iter().any(|paid| {
                        paid["address"].as_str() == Some(destination.as_str())
                            && paid["amount"].as_u64() == Some(amount.get())
                    })
                });
                if pays {
                    found.push(transaction_hash(&entry["txid"]).ok_or_else(|| {
                        in_doubt("lookup: a matching transfer has no transaction id".to_owned())
                    })?);
                }
            }
        }
        found.sort_unstable();
        found.dedup();
        match found.as_slice() {
            [] if submission == Submission::Excluded => {
                Err(MoneroWalletEffectError::RequestNotSent {
                    operation: OP_FUND_EXACT_TRANSFER,
                    cause: bounded_cause(&format!(
                        "{cause}; the wallet holds no transfer of the amount to the destination"
                    )),
                })
            }
            [] => Err(in_doubt(
                "lookup: no transfer of the amount to the destination, after an answer lost \
                 on the way or an error that can follow its submission to monerod"
                    .to_owned(),
            )),
            [transaction_id] => Ok((*transaction_id).into()),
            _ => Err(in_doubt(
                "lookup: several transfers of the amount to the destination".to_owned(),
            )),
        }
    }

    /// Funds the exact Stage-A shared address and locally generates ten
    /// confirmation blocks.
    ///
    /// This is the typed shared-address counterpart to
    /// [`Self::fund_exact_and_confirm`]. It keeps callers from reparsing the
    /// SDK-validated address through a second public API boundary.
    ///
    /// # Errors
    ///
    /// Fails before submission if the validated SDK address cannot be parsed as
    /// a standard Monero address, and otherwise preserves the exact funding
    /// method's fail-closed behavior.
    pub async fn fund_shared_exact_and_confirm(
        &self,
        mining: &MoneroRegtestMining,
        destination: &MoneroSharedAddressV1,
        amount_piconero: u64,
    ) -> Result<ConfirmedMoneroFunding, MoneroWalletEffectError> {
        let destination = parse_shared_standard_address(destination)?;
        self.fund_exact_and_confirm(mining, destination, amount_piconero)
            .await
    }

    /// Closes the current wallet (after reopening the role wallet, so that a
    /// restarted wallet-rpc has one to close) and restores the exact Stage-A
    /// shared address as an official view-only wallet, which stays open.
    ///
    /// All caller-controlled configuration and the private/public view-key
    /// binding are validated before the current wallet is closed. The private
    /// view key is consumed and handed directly to the typed wallet client;
    /// `spendkey` is deliberately `None`, so the resulting wallet cannot spend.
    /// This method does not refresh. Call [`Self::refresh_from_height`] after
    /// the funding transfer has been confirmed.
    ///
    /// # Errors
    ///
    /// Fails before the first RPC for an unsafe filename/password, malformed or
    /// non-standard shared address, mismatched private view key, or invalid key
    /// representation. Fails closed if closing or generating the wallet fails,
    /// or if wallet RPC returns an address other than the exact Stage-A address.
    pub async fn restore_shared_view_only(
        &self,
        expected_address: &MoneroSharedAddressV1,
        private_view_key: MoneroPrivateViewKey,
        wallet_filename: String,
        wallet_password: String,
        restore_height: u64,
    ) -> Result<(), MoneroWalletEffectError> {
        validate_wallet_filename(&wallet_filename)?;
        if !valid_credential(&wallet_password, true) {
            return Err(MoneroWalletEffectError::InvalidWalletPassword);
        }
        let address = parse_shared_standard_address(expected_address)?;
        validate_shared_view_key(expected_address.public_view_key(), &private_view_key)?;
        let view_bytes = private_view_key.into_monero_little_endian();
        let view_key = PrivateKey::from_slice(&*view_bytes)
            .map_err(|_| MoneroWalletEffectError::InvalidPrivateKey)?;

        self.open_role_wallet().await?;
        self.wallet
            .close_wallet()
            .await
            .map_err(rpc_error(OP_CLOSE_CURRENT_WALLET))?;
        let created = self
            .wallet
            .generate_from_keys(GenerateFromKeysArgs {
                restore_height: Some(restore_height),
                filename: wallet_filename,
                address,
                spendkey: None,
                viewkey: view_key,
                password: wallet_password,
                autosave_current: Some(true),
            })
            .await
            .map_err(rpc_error("generate shared view-only wallet"))?;
        if created.address != address {
            return Err(MoneroWalletEffectError::RestoredAddressMismatch);
        }
        Ok(())
    }

    /// Refreshes the currently open wallet from one exact chain height.
    ///
    /// This separate effect lets an operator fund and confirm the shared output
    /// before asking the newly created view-only wallet to scan for it.
    ///
    /// # Errors
    ///
    /// Fails closed if the typed wallet refresh operation fails.
    pub async fn refresh_from_height(
        &self,
        restore_height: u64,
    ) -> Result<(), MoneroWalletEffectError> {
        read_with_retries(|| self.wallet.refresh(Some(restore_height)))
            .await
            .map_err(rpc_error(OP_REFRESH_CURRENT_WALLET))?;
        Ok(())
    }

    /// Restores the point-checked shared wallet, verifies its sole unlocked
    /// principal, submits one sweep, and locally mines ten confirmation blocks.
    ///
    /// The reconstructed spend key and private view key are consumed. They are
    /// handed directly to the typed wallet client and are never returned,
    /// serialized by this crate, or included in diagnostics.
    ///
    /// # Errors
    ///
    /// Fails closed on an unsafe wallet filename/password, address or key
    /// mismatch, no unspent output of the exact principal, typed RPC failure,
    /// or sweep accounting that does not partition the principal.
    #[allow(clippy::too_many_arguments)]
    pub async fn restore_shared_and_sweep(
        &self,
        mining: &MoneroRegtestMining,
        expected_address: &MoneroSharedAddressV1,
        reconstructed_spend_key: ReconstructedMoneroSpendKey,
        private_view_key: MoneroPrivateViewKey,
        wallet_filename: String,
        wallet_password: String,
        restore_height: u64,
        expected_amount_piconero: u64,
        destination: Address,
        mining_address: Address,
    ) -> Result<ConfirmedMoneroSweep, MoneroWalletEffectError> {
        validate_standard_address(&mining_address)?;
        let submitted = self
            .restore_shared_and_sweep_once(
                expected_address,
                reconstructed_spend_key,
                private_view_key,
                wallet_filename,
                wallet_password,
                restore_height,
                expected_amount_piconero,
                destination,
            )
            .await?;
        let confirmation_tip_height = self.mine_confirmations(mining, mining_address).await?;
        Ok(ConfirmedMoneroSweep {
            transaction_id: submitted.transaction_id,
            funded_amount_piconero: submitted.funded_amount_piconero,
            received_amount_piconero: submitted.received_amount_piconero,
            fee_piconero: submitted.fee_piconero,
            confirmation_tip_height,
        })
    }

    /// Restores the shared wallet from its keys, or reopens the file of the
    /// same name a stopped earlier run restored (a sweep driven again); returns
    /// the wallet's primary address. What the stopped run sent, if anything,
    /// spent the one output: the sweep finds no unspent output of the amount
    /// after it, and the daemon's key-image check refuses a second spend.
    async fn generate_or_reopen_shared(
        &self,
        arguments: GenerateFromKeysArgs,
    ) -> Result<Address, MoneroWalletEffectError> {
        let (filename, password) = (arguments.filename.clone(), arguments.password.clone());
        if let Ok(created) = self.wallet.generate_from_keys(arguments).await {
            return Ok(created.address);
        }
        read_with_retries(|| {
            self.wallet
                .open_wallet(filename.clone(), Some(password.clone()))
        })
        .await
        .map_err(rpc_error(OP_GENERATE_SHARED_FROM_KEYS))?;
        Ok(
            read_with_retries(|| self.wallet.get_address(WALLET_ACCOUNT_INDEX, Some(vec![0])))
                .await
                .map_err(rpc_error(OP_RESTORED_PRIMARY_ADDRESS))?
                .address,
        )
    }

    /// Restores the point-checked shared wallet and submits exactly one sweep.
    ///
    /// Unlike [`Self::restore_shared_and_sweep`], this method never mines or
    /// waits for confirmation. It is the sending half of the durable actor
    /// boundary: callers persist the returned transaction identity, then mine
    /// with [`Self::mine_confirmations`] in the same run, and restart through a
    /// separate read-only finality observer. Only a run stopped before it
    /// persisted the identity runs again; it reopens the wallet file of the
    /// same name if one exists, and a spent output is never spent again.
    ///
    /// # Errors
    ///
    /// Fails closed on an unsafe wallet filename/password, address or key
    /// mismatch, no unspent output of the exact principal, typed RPC failure,
    /// or sweep accounting that does not partition the principal.
    #[allow(clippy::too_many_arguments)]
    pub async fn restore_shared_and_sweep_once(
        &self,
        expected_address: &MoneroSharedAddressV1,
        reconstructed_spend_key: ReconstructedMoneroSpendKey,
        private_view_key: MoneroPrivateViewKey,
        wallet_filename: String,
        wallet_password: String,
        restore_height: u64,
        expected_amount_piconero: u64,
        destination: Address,
    ) -> Result<SubmittedMoneroSweep, MoneroWalletEffectError> {
        validate_wallet_filename(&wallet_filename)?;
        if !valid_credential(&wallet_password, true) {
            return Err(MoneroWalletEffectError::InvalidWalletPassword);
        }
        validate_standard_address(&destination)?;
        let expected_amount =
            NonZeroU64::new(expected_amount_piconero).ok_or(MoneroWalletEffectError::ZeroAmount)?;
        let address = parse_shared_standard_address(expected_address)?;
        validate_shared_view_key(expected_address.public_view_key(), &private_view_key)?;

        let spend_bytes = reconstructed_spend_key.into_monero_little_endian();
        let view_bytes = private_view_key.into_monero_little_endian();
        let spend_key = PrivateKey::from_slice(&*spend_bytes)
            .map_err(|_| MoneroWalletEffectError::InvalidPrivateKey)?;
        let view_key = PrivateKey::from_slice(&*view_bytes)
            .map_err(|_| MoneroWalletEffectError::InvalidPrivateKey)?;

        self.open_role_wallet().await?;
        self.wallet
            .close_wallet()
            .await
            .map_err(rpc_error(OP_CLOSE_CURRENT_WALLET))?;
        let created = self
            .generate_or_reopen_shared(GenerateFromKeysArgs {
                restore_height: Some(restore_height),
                filename: wallet_filename,
                address,
                spendkey: Some(spend_key),
                viewkey: view_key,
                password: wallet_password,
                autosave_current: Some(true),
            })
            .await?;
        if created != address {
            return Err(MoneroWalletEffectError::RestoredAddressMismatch);
        }

        self.sweep_exact_output(restore_height, expected_amount, destination)
            .await
    }

    /// Sweeps the swap's one output out of the open shared wallet.
    ///
    /// The shared address is known to the counterparty, so anyone who learns
    /// it can send it more outputs. They are left where they are: the sweep
    /// spends exactly one unspent output of the expected amount at the
    /// primary address (`sweep_single` by its key image), so an extra output,
    /// confirmed or not, of any amount, neither blocks the sweep nor adds an
    /// input, a fee or a second transaction. Among outputs of the expected
    /// amount the earliest confirmed is taken: the swap's, which was
    /// verified with its confirmations before any sweep. A later output of
    /// the same amount can only be taken once the swap's is spent, and then
    /// pays the same amount to the same destination.
    async fn sweep_exact_output(
        &self,
        restore_height: u64,
        expected_amount: NonZeroU64,
        destination: Address,
    ) -> Result<SubmittedMoneroSweep, MoneroWalletEffectError> {
        read_with_retries(|| self.wallet.refresh(Some(restore_height)))
            .await
            .map_err(rpc_error(OP_REFRESH_RESTORED_WALLET))?;
        let transfers = read_with_retries(|| {
            self.wallet.incoming_transfers(
                TransferType::Available,
                Some(WALLET_ACCOUNT_INDEX),
                Some(vec![0]),
            )
        })
        .await
        .map_err(rpc_error(OP_READ_RESTORED_OUTPUTS))?;
        let output = transfers
            .transfers
            .unwrap_or_default()
            .into_iter()
            .filter(|transfer| {
                !transfer.spent
                    && transfer.subaddr_index.major == WALLET_ACCOUNT_INDEX
                    && transfer.subaddr_index.minor == 0
                    && transfer.amount.as_pico() == expected_amount.get()
                    && transfer.block_height.is_some()
            })
            .min_by_key(|transfer| (transfer.block_height, transfer.global_index))
            .ok_or(MoneroWalletEffectError::RestoredBalanceMismatch)?;
        let key_image = output
            .key_image
            .filter(|image| image.len() == 64 && image.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .ok_or(MoneroWalletEffectError::RestoredBalanceMismatch)?;
        let sweep = self
            .raw_wallet
            .call(
                "sweep_single",
                serde_json::json!({
                    "address": destination.to_string(),
                    "key_image": key_image,
                    "priority": 0,
                    "ring_size": 0,
                    "unlock_time": 0,
                    "do_not_relay": false,
                }),
            )
            .await
            .map_err(raw_call_error(OP_SWEEP_RECONSTRUCTED_WALLET))?;
        let transaction_id: [u8; 32] = sweep["tx_hash"]
            .as_str()
            .and_then(|hash| hex::decode(hash).ok())
            .and_then(|bytes| bytes.try_into().ok())
            .ok_or(MoneroWalletEffectError::InvalidSweepTransactionCount)?;
        let amount = sweep["amount"]
            .as_u64()
            .ok_or(MoneroWalletEffectError::InvalidSweepAccountingCount)?;
        let fee = sweep["fee"]
            .as_u64()
            .ok_or(MoneroWalletEffectError::InvalidSweepAccountingCount)?;
        let (received_amount_piconero, fee_piconero) = validate_sweep_accounting(
            &[Amount::from_pico(amount)],
            &[Amount::from_pico(fee)],
            expected_amount.get(),
        )?;
        Ok(SubmittedMoneroSweep {
            transaction_id: transaction_id.into(),
            funded_amount_piconero: expected_amount.get(),
            received_amount_piconero,
            fee_piconero,
        })
    }

    /// Reconciles a sweep whose outcome is not known, without sending
    /// anything: restores the shared wallet from its keys into
    /// `wallet_filename`, or reopens that file when an earlier sweep left
    /// it (a sweep that stopped before it made the file is reconciled the
    /// same way), refreshes it from `restore_height`, takes the swap's output
    /// as [`Self::restore_shared_and_sweep_once`] would (the earliest
    /// confirmed output of the exact amount, spent or not), and asks monerod
    /// whether its key image is spent in a block, in the pool, or not at all.
    /// Only the spend key gives the key image: a view-only wallet's `spent`
    /// flag proves nothing. A spent output is matched to the wallet's
    /// outgoing transfer of the amount less its fee.
    ///
    /// The shared wallet is left open; a caller with a role wallet reopens
    /// it ([`Self::open_role_wallet`]).
    ///
    /// # Errors
    ///
    /// Fails closed on an unsafe wallet filename/password, address or key
    /// mismatch, an RPC failure, an unknown key-image status, or a spent
    /// output whose spending transfer the wallet does not hold. Nothing is
    /// ever sent.
    #[allow(clippy::too_many_arguments)]
    pub async fn reconcile_shared_sweep(
        &self,
        expected_address: &MoneroSharedAddressV1,
        reconstructed_spend_key: ReconstructedMoneroSpendKey,
        private_view_key: MoneroPrivateViewKey,
        wallet_filename: String,
        wallet_password: String,
        restore_height: u64,
        expected_amount_piconero: u64,
    ) -> Result<SharedSweepReconciliation, MoneroWalletEffectError> {
        validate_wallet_filename(&wallet_filename)?;
        if !valid_credential(&wallet_password, true) {
            return Err(MoneroWalletEffectError::InvalidWalletPassword);
        }
        let expected_amount =
            NonZeroU64::new(expected_amount_piconero).ok_or(MoneroWalletEffectError::ZeroAmount)?;
        let address = parse_shared_standard_address(expected_address)?;
        validate_shared_view_key(expected_address.public_view_key(), &private_view_key)?;
        let spend_bytes = reconstructed_spend_key.into_monero_little_endian();
        let view_bytes = private_view_key.into_monero_little_endian();
        let spend_key = PrivateKey::from_slice(&*spend_bytes)
            .map_err(|_| MoneroWalletEffectError::InvalidPrivateKey)?;
        let view_key = PrivateKey::from_slice(&*view_bytes)
            .map_err(|_| MoneroWalletEffectError::InvalidPrivateKey)?;

        self.open_role_wallet().await?;
        self.wallet
            .close_wallet()
            .await
            .map_err(rpc_error(OP_CLOSE_CURRENT_WALLET))?;
        let restored = self
            .generate_or_reopen_shared(GenerateFromKeysArgs {
                restore_height: Some(restore_height),
                filename: wallet_filename,
                address,
                spendkey: Some(spend_key),
                viewkey: view_key,
                password: wallet_password,
                autosave_current: Some(true),
            })
            .await?;
        if restored != address {
            return Err(MoneroWalletEffectError::RestoredAddressMismatch);
        }
        self.reconcile_open_shared_wallet(restore_height, expected_amount)
            .await
    }

    async fn reconcile_open_shared_wallet(
        &self,
        restore_height: u64,
        expected_amount: NonZeroU64,
    ) -> Result<SharedSweepReconciliation, MoneroWalletEffectError> {
        read_with_retries(|| self.wallet.refresh(Some(restore_height)))
            .await
            .map_err(rpc_error(OP_REFRESH_RESTORED_WALLET))?;
        let transfers = read_with_retries(|| {
            self.wallet.incoming_transfers(
                TransferType::All,
                Some(WALLET_ACCOUNT_INDEX),
                Some(vec![0]),
            )
        })
        .await
        .map_err(rpc_error(OP_READ_RESTORED_OUTPUTS))?;
        let Some(output) = transfers
            .transfers
            .unwrap_or_default()
            .into_iter()
            .filter(|transfer| {
                transfer.subaddr_index.major == WALLET_ACCOUNT_INDEX
                    && transfer.subaddr_index.minor == 0
                    && transfer.amount.as_pico() == expected_amount.get()
                    && transfer.block_height.is_some()
            })
            .min_by_key(|transfer| (transfer.block_height, transfer.global_index))
        else {
            return Ok(SharedSweepReconciliation::OutputNotFound);
        };
        let key_image = output
            .key_image
            .filter(|image| image.len() == 64 && image.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .ok_or(MoneroWalletEffectError::KeyImageUnknown)?;
        let status = self
            .key_images
            .call_plain(
                "is_key_image_spent",
                serde_json::json!({ "key_images": [key_image] }),
            )
            .await
            .map_err(raw_call_error(OP_KEY_IMAGE_STATUS))?;
        match status["spent_status"]
            .as_array()
            .map(|statuses| {
                statuses
                    .iter()
                    .map(serde_json::Value::as_u64)
                    .collect::<Vec<_>>()
            })
            .as_deref()
        {
            Some([Some(0)]) => Ok(SharedSweepReconciliation::Unspent),
            Some([Some(2)]) => Ok(SharedSweepReconciliation::SpendPending),
            Some([Some(1)]) => self
                .spending_sweep(expected_amount)
                .await
                .map(SharedSweepReconciliation::Spent),
            _ => Err(MoneroWalletEffectError::KeyImageUnknown),
        }
    }

    /// The open shared wallet's outgoing transfer that spent the swap's
    /// output: one input of the exact amount, so what it paid plus its fee
    /// is that amount. Several such transfers (a later output of the same
    /// amount swept too) give the earliest.
    async fn spending_sweep(
        &self,
        expected_amount: NonZeroU64,
    ) -> Result<SubmittedMoneroSweep, MoneroWalletEffectError> {
        let transfers = self
            .raw_wallet
            .call(
                "get_transfers",
                serde_json::json!({
                    "in": false, "out": true, "pending": false, "failed": false,
                    "pool": false, "account_index": WALLET_ACCOUNT_INDEX,
                }),
            )
            .await
            .map_err(raw_call_error(OP_READ_SPENDING_TRANSFER))?;
        let mut sweeps = transfers["out"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default()
            .iter()
            .filter_map(|entry| {
                let amount = entry["amount"].as_u64()?;
                let fee = entry["fee"].as_u64()?;
                let (received, fee) = validate_sweep_accounting(
                    &[Amount::from_pico(amount)],
                    &[Amount::from_pico(fee)],
                    expected_amount.get(),
                )
                .ok()?;
                Some((
                    entry["height"].as_u64().unwrap_or(u64::MAX),
                    transaction_hash(&entry["txid"])?,
                    received,
                    fee,
                ))
            })
            .collect::<Vec<_>>();
        sweeps.sort_unstable();
        let (_, transaction_id, received_amount_piconero, fee_piconero) =
            sweeps
                .first()
                .copied()
                .ok_or(MoneroWalletEffectError::SpendingTransferUnknown)?;
        Ok(SubmittedMoneroSweep {
            transaction_id: transaction_id.into(),
            funded_amount_piconero: expected_amount.get(),
            received_amount_piconero,
            fee_piconero,
        })
    }

    /// Locally generates the fixed confirmation count on the Regtest daemon,
    /// paying the coinbase to `mining_address`, and returns the new height.
    /// Only with a [`MoneroRegtestMining`] proven for this effect's daemon:
    /// none exists for a public network.
    ///
    /// # Errors
    ///
    /// Fails before mining for a proof of another daemon or a non-standard
    /// address, and fails closed when
    /// each of `MINING_ATTEMPTS` typed daemon calls fails or the one that
    /// succeeds reports a block count other than the fixed one.
    pub async fn mine_confirmations(
        &self,
        mining: &MoneroRegtestMining,
        mining_address: Address,
    ) -> Result<u64, MoneroWalletEffectError> {
        if !mining.covers(&self.daemon_origin) {
            return Err(MoneroWalletEffectError::MiningNotProvenForThisDaemon);
        }
        validate_standard_address(&mining_address)?;
        let mut attempt = 1;
        let generated = loop {
            match self
                .daemon
                .generate_blocks(REQUIRED_MONERO_CONFIRMATIONS, mining_address)
                .await
            {
                Ok(generated) => break generated,
                Err(_) if attempt < MINING_ATTEMPTS => attempt += 1,
                Err(error) => return Err(rpc_error("generate confirmation blocks")(error)),
            }
        };
        let block_count = generated.blocks.as_ref().map_or(0, Vec::len);
        if block_count != usize::try_from(REQUIRED_MONERO_CONFIRMATIONS).unwrap_or(usize::MAX) {
            return Err(MoneroWalletEffectError::ConfirmationBlockCountMismatch);
        }
        Ok(generated.height)
    }
}

impl fmt::Debug for MoneroRegtestWalletEffects {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MoneroRegtestWalletEffects")
            .field("daemon_origin", &self.daemon_origin)
            .field("wallet_origin", &self.wallet_origin)
            .field(
                "role_wallet",
                &self.role_wallet.as_ref().map(|wallet| &wallet.filename),
            )
            .field("credentials", &"[REDACTED]")
            .finish_non_exhaustive()
    }
}

/// Fail-closed configuration and typed effect errors.
#[derive(Clone, Debug, Eq, Error, PartialEq)]
pub enum MoneroWalletEffectError {
    /// Daemon and wallet trust roles cannot share one origin.
    #[error("Monero daemon and wallet RPC origins must be distinct")]
    AliasedRpcOrigins,
    /// A mining effect was given a Regtest mining proof of another daemon.
    #[error("the Monero mining proof is not for this effect's daemon")]
    MiningNotProvenForThisDaemon,
    /// The maintained typed RPC client could not be built.
    #[error("failed to build typed Monero wallet-effect RPC client")]
    RpcClientBuild,
    /// One typed RPC operation failed; `cause` is the client's error text
    /// (transport, HTTP or the wallet-rpc's own error), which carries no
    /// credential: the login travels in a Digest header, never in a URL.
    #[error("typed Monero wallet-effect operation `{operation}` failed: {cause}")]
    Rpc {
        /// The operation, a fixed name.
        operation: &'static str,
        /// The underlying error, bounded.
        cause: String,
    },
    /// Funding or destination amount cannot be zero.
    #[error("Monero wallet-effect amount must be nonzero")]
    ZeroAmount,
    /// Wallet transfer response did not preserve the exact requested principal.
    #[error("Monero funding response amount does not match the requested principal")]
    FundingAmountMismatch,
    /// Only standard addresses participate in this `PoC`.
    #[error("Monero wallet effect requires standard addresses")]
    NonStandardAddress,
    /// Shared address from the validated SDK could not be parsed.
    #[error("validated shared Monero address could not be parsed")]
    InvalidSharedAddress,
    /// Owner-selected wallet filename is unsafe for the fixed wallet directory.
    #[error("reconstructed Monero wallet filename is invalid")]
    InvalidWalletFilename,
    /// Wallet password violates the bounded local credential policy.
    #[error("reconstructed Monero wallet password is invalid")]
    InvalidWalletPassword,
    /// Point-checked private key could not be represented by the maintained client.
    #[error("reconstructed Monero private key is invalid")]
    InvalidPrivateKey,
    /// Private view key does not open the exact Stage-A shared address.
    #[error("private Monero view key differs from the agreed shared address")]
    PrivateViewKeyMismatch,
    /// Official wallet returned an address different from the agreed address.
    #[error("restored Monero wallet address differs from the agreed shared address")]
    RestoredAddressMismatch,
    /// Restored wallet holds no unspent confirmed output of the exact
    /// expected principal: nothing was sent.
    #[error("restored Monero wallet holds no unspent output of the exact expected principal")]
    RestoredBalanceMismatch,
    /// Local daemon did not return the fixed number of generated blocks.
    #[error("Monero Regtest confirmation block count mismatch")]
    ConfirmationBlockCountMismatch,
    /// Sweep response was empty or exceeded the semantic bound.
    #[error("Monero sweep transaction count is invalid")]
    InvalidSweepTransactionCount,
    /// Sweep amount and fee vectors must each describe the sole transaction.
    #[error("Monero sweep accounting entry count is invalid")]
    InvalidSweepAccountingCount,
    /// The sole delivered amount plus fee must equal the exact unlocked principal.
    #[error("Monero sweep amount and fee do not partition the exact principal")]
    SweepAccountingMismatch,
    /// A multi-transaction sweep is outside the first vertical `PoC`.
    #[error("split Monero sweep is unsupported by the first vertical PoC")]
    SplitSweepUnsupported,
    /// The swap's output has no key image the wallet could compute, or
    /// monerod answered no known spent status for it: the output's state is
    /// not known.
    #[error("the shared output's key-image status is unknown")]
    KeyImageUnknown,
    /// monerod reports the swap's output spent, and the wallet holds no
    /// outgoing transfer that partitions its amount.
    #[error("the shared output is spent and the wallet holds no sweep of it")]
    SpendingTransferUnknown,
    /// The role's wallet-rpc lock file could not be opened or locked.
    #[error("Monero wallet-rpc lock could not be acquired")]
    WalletRpcLock,
    /// The wallet-rpc did not run the call that sends money (`operation`):
    /// it could not be reached or refused the request, or (a transfer) it
    /// answered with an error wallet2 raises before any submission to monerod
    /// and the wallet holds no transfer it made. Nothing was sent; the call
    /// may be made again.
    #[error("Monero wallet-effect operation `{operation}` sent nothing: {cause}")]
    RequestNotSent {
        /// The operation, a fixed name.
        operation: &'static str,
        /// What failed, bounded; it carries no credential.
        cause: String,
    },
}

impl MoneroWalletEffectError {
    /// Whether this error of [`MoneroRegtestWalletEffects::restore_shared_and_sweep_once`]
    /// proves the sweep was never sent: it failed a check, or an RPC call it
    /// makes before `sweep_single`. Anything else (the sweep call itself, or
    /// its answer) may have sent it.
    #[must_use]
    pub fn sweep_not_sent(&self) -> bool {
        match self {
            Self::InvalidWalletFilename
            | Self::InvalidWalletPassword
            | Self::NonStandardAddress
            | Self::ZeroAmount
            | Self::InvalidSharedAddress
            | Self::PrivateViewKeyMismatch
            | Self::InvalidPrivateKey
            | Self::RestoredAddressMismatch
            | Self::RestoredBalanceMismatch
            | Self::WalletRpcLock => true,
            Self::RequestNotSent { operation, .. } => *operation == OP_SWEEP_RECONSTRUCTED_WALLET,
            Self::Rpc { operation, .. } => matches!(
                *operation,
                OP_OPEN_ROLE_WALLET
                    | OP_CLOSE_CURRENT_WALLET
                    | OP_GENERATE_SHARED_FROM_KEYS
                    | OP_RESTORED_PRIMARY_ADDRESS
                    | OP_REFRESH_RESTORED_WALLET
                    | OP_READ_RESTORED_OUTPUTS
            ),
            _ => false,
        }
    }
}

impl MoneroWalletEffectError {
    /// Whether this error of a funding effect
    /// ([`MoneroRegtestWalletEffects::fund_exact_and_confirm`],
    /// [`MoneroRegtestWalletEffects::fund_shared_exact_once`] and their
    /// shared-address forms, with the role wallet's refresh a caller makes
    /// before them) proves the transfer was never sent: a check failed, an
    /// RPC call before the transfer failed, or the transfer call
    /// [`MoneroWalletEffectError::RequestNotSent`]. Anything else, a mining
    /// failure after the transfer among them, may follow a sent transfer.
    #[must_use]
    pub fn funding_not_sent(&self) -> bool {
        match self {
            Self::NonStandardAddress
            | Self::ZeroAmount
            | Self::InvalidSharedAddress
            | Self::InvalidWalletPassword
            | Self::InvalidWalletFilename
            | Self::WalletRpcLock => true,
            Self::RequestNotSent { operation, .. } => *operation == OP_FUND_EXACT_TRANSFER,
            Self::Rpc { operation, .. } => matches!(
                *operation,
                OP_OPEN_ROLE_WALLET | OP_REFRESH_CURRENT_WALLET | OP_FUNDING_WALLET_ADDRESS
            ),
            _ => false,
        }
    }
}

/// The longest underlying RPC error text an [`MoneroWalletEffectError::Rpc`] keeps.
const MAX_RPC_CAUSE_CHARS: usize = 400;

/// Maps a typed client failure of `operation` to [`MoneroWalletEffectError::Rpc`],
/// keeping its error chain.
// The operations a reconstructed-wallet sweep runs before it sends
// (`sweep_single`): a typed RPC failure of one of them proves nothing was sent
// ([`MoneroWalletEffectError::sweep_not_sent`]).
const OP_OPEN_ROLE_WALLET: &str = "open role wallet";
const OP_CLOSE_CURRENT_WALLET: &str = "close current wallet";
const OP_GENERATE_SHARED_FROM_KEYS: &str = "generate shared wallet from keys";
const OP_RESTORED_PRIMARY_ADDRESS: &str = "restored wallet primary address";
const OP_REFRESH_RESTORED_WALLET: &str = "refresh restored wallet";
const OP_READ_RESTORED_OUTPUTS: &str = "read restored wallet outputs";
const OP_SWEEP_RECONSTRUCTED_WALLET: &str = "sweep reconstructed wallet";
// The reads of a reconciliation, which sends nothing.
const OP_KEY_IMAGE_STATUS: &str = "shared output key-image status";
const OP_READ_SPENDING_TRANSFER: &str = "read the spending transfer";
// The operations of a funding before and of its transfer
// ([`MoneroWalletEffectError::funding_not_sent`]).
const OP_REFRESH_CURRENT_WALLET: &str = "refresh current wallet";
const OP_FUNDING_WALLET_ADDRESS: &str = "funding wallet address";
const OP_FUND_EXACT_TRANSFER: &str = "fund exact transfer";
/// Attempts of the read that looks up a transfer in doubt.
const LOOKUP_ATTEMPTS: u32 = 3;

fn rpc_error(operation: &'static str) -> impl FnOnce(anyhow::Error) -> MoneroWalletEffectError {
    move |error| MoneroWalletEffectError::Rpc {
        operation,
        cause: bounded_cause(&format!("{error:#}")),
    }
}

/// Maps a raw call's failure: one the wallet-rpc did not run sent nothing.
fn raw_call_error(operation: &'static str) -> impl FnOnce(RawCallError) -> MoneroWalletEffectError {
    move |error| match error {
        RawCallError::NotRun(cause) => MoneroWalletEffectError::RequestNotSent {
            operation,
            cause: bounded_cause(&cause),
        },
        RawCallError::MayHaveRun(cause) | RawCallError::ErrorReply(_, cause) => {
            MoneroWalletEffectError::Rpc {
                operation,
                cause: bounded_cause(&cause),
            }
        }
    }
}

fn bounded_cause(cause: &str) -> String {
    cause.chars().take(MAX_RPC_CAUSE_CHARS).collect()
}

/// A 32-byte transaction hash from its hexadecimal JSON string.
fn transaction_hash(value: &serde_json::Value) -> Option<[u8; 32]> {
    value
        .as_str()
        .and_then(|hash| hex::decode(hash).ok())
        .and_then(|bytes| bytes.try_into().ok())
}

fn validate_sweep_accounting(
    amounts: &[Amount],
    fees: &[Amount],
    expected_principal: u64,
) -> Result<(u64, u64), MoneroWalletEffectError> {
    if amounts.len() != 1 || fees.len() != 1 {
        return Err(MoneroWalletEffectError::InvalidSweepAccountingCount);
    }
    let amount = amounts[0].as_pico();
    let fee = fees[0].as_pico();
    if amount == 0 || fee == 0 || amount.checked_add(fee) != Some(expected_principal) {
        return Err(MoneroWalletEffectError::SweepAccountingMismatch);
    }
    Ok((amount, fee))
}

fn validate_standard_address(address: &Address) -> Result<(), MoneroWalletEffectError> {
    if address.addr_type != AddressType::Standard {
        return Err(MoneroWalletEffectError::NonStandardAddress);
    }
    Ok(())
}

fn parse_shared_standard_address(
    address: &MoneroSharedAddressV1,
) -> Result<Address, MoneroWalletEffectError> {
    let parsed = address
        .address_string()
        .parse()
        .map_err(|_| MoneroWalletEffectError::InvalidSharedAddress)?;
    validate_standard_address(&parsed)?;
    Ok(parsed)
}

fn validate_shared_view_key(
    expected_public_view_key: [u8; 32],
    private_view_key: &MoneroPrivateViewKey,
) -> Result<(), MoneroWalletEffectError> {
    if private_view_key.public_key() != expected_public_view_key {
        return Err(MoneroWalletEffectError::PrivateViewKeyMismatch);
    }
    Ok(())
}

fn validate_wallet_filename(filename: &str) -> Result<(), MoneroWalletEffectError> {
    if filename.is_empty()
        || filename.len() > MAX_WALLET_FILENAME_BYTES
        || filename.starts_with('.')
        || !filename
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err(MoneroWalletEffectError::InvalidWalletFilename);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use monero_rpc::monero::{Network, PublicKey};

    #[test]
    fn a_bounded_wallet_lock_gives_up_behind_a_holder() {
        let path = std::env::temp_dir().join(format!(
            "lez-xmr-wallet-lock-test-{}.lock",
            std::process::id()
        ));
        let held = MoneroWalletRpcLock::acquire(&path).expect("first holder");
        let started = Instant::now();
        assert!(matches!(
            MoneroWalletRpcLock::acquire_within(&path, Duration::from_millis(300)),
            Err(MoneroWalletEffectError::WalletRpcLock)
        ));
        assert!(started.elapsed() < Duration::from_secs(5));
        drop(held);
        let _again = MoneroWalletRpcLock::acquire_within(&path, Duration::from_millis(300))
            .expect("free once the holder is done");
        let _ = std::fs::remove_file(&path);
    }

    fn address(address_type: AddressType) -> Address {
        let mut spend = [0_u8; 32];
        spend[0] = 1;
        let mut view = [0_u8; 32];
        view[0] = 2;
        let spend = PrivateKey::from_slice(&spend).expect("canonical private spend scalar");
        let view = PrivateKey::from_slice(&view).expect("canonical private view scalar");
        Address {
            network: Network::Mainnet,
            addr_type: address_type,
            public_spend: PublicKey::from_private_key(&spend),
            public_view: PublicKey::from_private_key(&view),
        }
    }

    #[test]
    fn primary_wallet_address_must_be_standard() {
        assert_eq!(
            validate_standard_address(&address(AddressType::Standard)),
            Ok(())
        );
        assert_eq!(
            validate_standard_address(&address(AddressType::SubAddress)),
            Err(MoneroWalletEffectError::NonStandardAddress)
        );
    }

    #[test]
    fn wallet_filename_is_one_safe_component() {
        assert!(validate_wallet_filename("m4_claim_0123").is_ok());
        for invalid in ["", ".hidden", "../escape", "has/slash", "has space"] {
            assert_eq!(
                validate_wallet_filename(invalid),
                Err(MoneroWalletEffectError::InvalidWalletFilename)
            );
        }
        assert_eq!(
            validate_wallet_filename(&"a".repeat(MAX_WALLET_FILENAME_BYTES + 1)),
            Err(MoneroWalletEffectError::InvalidWalletFilename)
        );
    }

    #[test]
    fn shared_private_view_key_must_match_stage_a_public_key() {
        let mut first_bytes = [0_u8; 32];
        first_bytes[0] = 1;
        let first = MoneroPrivateViewKey::from_monero_little_endian(first_bytes)
            .expect("canonical first private view key");
        let expected_public = first.public_key();
        assert_eq!(validate_shared_view_key(expected_public, &first), Ok(()));

        let mut second_bytes = [0_u8; 32];
        second_bytes[0] = 2;
        let second = MoneroPrivateViewKey::from_monero_little_endian(second_bytes)
            .expect("canonical second private view key");
        assert_eq!(
            validate_shared_view_key(expected_public, &second),
            Err(MoneroWalletEffectError::PrivateViewKeyMismatch)
        );
    }

    #[test]
    fn shared_wallet_password_uses_bounded_printable_credential_policy() {
        assert!(valid_credential("view-only:password", true));
        for invalid in ["", "contains space", "contains\nnewline"] {
            assert!(!valid_credential(invalid, true));
        }
        assert!(!valid_credential(
            &"x".repeat(super::super::MAX_CREDENTIAL_BYTES + 1),
            true
        ));
    }

    #[test]
    fn sweep_accounting_requires_one_exact_principal_partition() {
        let amount = Amount::from_pico(999_000);
        let fee = Amount::from_pico(1_000);
        assert_eq!(
            validate_sweep_accounting(&[amount], &[fee], 1_000_000),
            Ok((999_000, 1_000))
        );
    }

    #[test]
    fn submitted_sweep_is_explicitly_nonfinal_and_preserves_exact_accounting() {
        let transaction_id = [7_u8; 32].into();
        let submitted = SubmittedMoneroSweep {
            transaction_id,
            funded_amount_piconero: 1_000_000,
            received_amount_piconero: 999_000,
            fee_piconero: 1_000,
        };
        assert_eq!(submitted.transaction_id(), transaction_id);
        assert_eq!(submitted.funded_amount_piconero(), 1_000_000);
        assert_eq!(submitted.received_amount_piconero(), 999_000);
        assert_eq!(submitted.fee_piconero(), 1_000);
    }

    #[test]
    fn sweep_accounting_rejects_missing_split_and_mismatched_values() {
        let amount = Amount::from_pico(999_000);
        let fee = Amount::from_pico(1_000);
        assert_eq!(
            validate_sweep_accounting(&[], &[fee], 1_000_000),
            Err(MoneroWalletEffectError::InvalidSweepAccountingCount)
        );
        assert_eq!(
            validate_sweep_accounting(&[amount, amount], &[fee, fee], 1_000_000),
            Err(MoneroWalletEffectError::InvalidSweepAccountingCount)
        );
        assert_eq!(
            validate_sweep_accounting(&[amount], &[fee], 2_000_000),
            Err(MoneroWalletEffectError::SweepAccountingMismatch)
        );
        assert_eq!(
            validate_sweep_accounting(
                &[Amount::from_pico(u64::MAX)],
                &[Amount::from_pico(1)],
                u64::MAX
            ),
            Err(MoneroWalletEffectError::SweepAccountingMismatch)
        );
    }

    /// How a fake origin fails a request of its failing method.
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    enum Failure {
        /// Monero's HTML 401 page.
        Unauthorized,
        /// The connection closes after the request, with no answer.
        Lost,
    }

    /// One fake JSON-RPC origin: answers each method through `answer` and
    /// records every request body in arrival order.
    struct FakeRpc {
        endpoint: LoopbackRpcEndpoint,
        requests: std::sync::Arc<std::sync::Mutex<Vec<serde_json::Value>>>,
        task: tokio::task::JoinHandle<()>,
    }

    impl Drop for FakeRpc {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    impl FakeRpc {
        async fn spawn(answer: fn(&str) -> serde_json::Value) -> Self {
            Self::spawn_slow(answer, "", std::time::Duration::ZERO).await
        }

        /// As [`Self::spawn`], answering `slow_method` only after `delay`.
        async fn spawn_slow(
            answer: fn(&str) -> serde_json::Value,
            slow_method: &'static str,
            delay: std::time::Duration,
        ) -> Self {
            Self::spawn_with(answer, slow_method, delay, "", 0, Failure::Unauthorized).await
        }

        /// As [`Self::spawn`], answering the first `failures` requests of
        /// `failing_method` with monero's HTML 401 page: what the answering
        /// leg of a Digest call sent on another connection than its challenge
        /// gets, and the client decodes as the JSON answer. (Sent without a
        /// challenge, so the client takes the first leg's answer as final.)
        async fn spawn_failing(
            answer: fn(&str) -> serde_json::Value,
            failing_method: &'static str,
            failures: usize,
        ) -> Self {
            Self::spawn_with(
                answer,
                "",
                std::time::Duration::ZERO,
                failing_method,
                failures,
                Failure::Unauthorized,
            )
            .await
        }

        /// As [`Self::spawn`], closing the connection of the first
        /// `failures` requests of `failing_method` once it has read them,
        /// with no answer: a request whose outcome the client cannot know.
        async fn spawn_losing(
            answer: fn(&str) -> serde_json::Value,
            failing_method: &'static str,
            failures: usize,
        ) -> Self {
            Self::spawn_with(
                answer,
                "",
                std::time::Duration::ZERO,
                failing_method,
                failures,
                Failure::Lost,
            )
            .await
        }

        async fn spawn_with(
            answer: fn(&str) -> serde_json::Value,
            slow_method: &'static str,
            delay: std::time::Duration,
            failing_method: &'static str,
            mut failures: usize,
            failure: Failure,
        ) -> Self {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};

            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind fake RPC");
            let address = listener.local_addr().expect("fake RPC address");
            let requests = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
            let recorded = std::sync::Arc::clone(&requests);
            let task = tokio::spawn(async move {
                while let Ok((mut stream, _peer)) = listener.accept().await {
                    let mut bytes = Vec::new();
                    let mut buffer = [0_u8; 4_096];
                    let body = loop {
                        let Ok(count) = stream.read(&mut buffer).await else {
                            break None;
                        };
                        if count == 0 {
                            break None;
                        }
                        bytes.extend_from_slice(&buffer[..count]);
                        let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") else {
                            continue;
                        };
                        let length = String::from_utf8_lossy(&bytes[..end])
                            .lines()
                            .find_map(|line| {
                                let (name, value) = line.split_once(':')?;
                                name.eq_ignore_ascii_case("content-length")
                                    .then(|| value.trim().parse::<usize>().ok())?
                            })
                            .unwrap_or(0);
                        if bytes.len() >= end + 4 + length {
                            break Some(bytes[end + 4..end + 4 + length].to_vec());
                        }
                    };
                    let Some(body) = body else { continue };
                    let request: serde_json::Value =
                        serde_json::from_slice(&body).expect("JSON-RPC request");
                    let method = request_method(&request);
                    recorded.lock().expect("requests").push(request);
                    if method == slow_method {
                        tokio::time::sleep(delay).await;
                    }
                    if method == failing_method && failures > 0 && failure == Failure::Lost {
                        failures -= 1;
                        let _ = stream.shutdown().await;
                        continue;
                    }
                    if method == failing_method && failures > 0 {
                        failures -= 1;
                        let page = "<html><head><title>Unauthorized Access</title></head><body><h1>401 Unauthorized</h1></body></html>";
                        let reply = format!(
                            "HTTP/1.1 401 Unauthorized\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}",
                            page.len()
                        );
                        let _ = stream.write_all(reply.as_bytes()).await;
                        let _ = stream.shutdown().await;
                        continue;
                    }
                    let mut response = answer(&method);
                    response["jsonrpc"] = "2.0".into();
                    response["id"] = "0".into();
                    let response = response.to_string();
                    let reply = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
                        response.len()
                    );
                    let _ = stream.write_all(reply.as_bytes()).await;
                    let _ = stream.shutdown().await;
                }
            });
            let endpoint =
                LoopbackRpcEndpoint::new(&format!("http://{address}"), "rpc-user", "rpc-secret")
                    .expect("fake RPC endpoint");
            Self {
                endpoint,
                requests,
                task,
            }
        }

        fn methods(&self) -> Vec<String> {
            self.requests
                .lock()
                .expect("requests")
                .iter()
                .map(request_method)
                .collect()
        }

        fn request(&self, index: usize) -> serde_json::Value {
            self.requests.lock().expect("requests")[index].clone()
        }
    }

    /// A JSON-RPC request's method, or the plain endpoint a body is for
    /// (`/is_key_image_spent` takes `key_images` and no method).
    fn request_method(request: &serde_json::Value) -> String {
        match request["method"].as_str() {
            Some(method) => method.to_owned(),
            None if request.get("key_images").is_some() => "is_key_image_spent".to_owned(),
            None => String::new(),
        }
    }

    fn wallet_answer(method: &str) -> serde_json::Value {
        match method {
            "open_wallet" => serde_json::json!({ "result": {} }),
            "get_address" => serde_json::json!({ "result": {
                "address": address(AddressType::Standard).to_string(),
                "addresses": [],
            }}),
            "get_balance" => serde_json::json!({ "result": {
                "balance": 7_000, "unlocked_balance": 5_000, "multisig_import_needed": false,
            }}),
            "transfer" => serde_json::json!({ "result": {
                "amount": 5_000, "fee": 10, "tx_blob": "", "tx_hash": "07".repeat(32),
                "tx_key": "", "tx_metadata": "", "unsigned_txset": "",
            }}),
            "get_transfers" => {
                let pool = |amount: u64, txid: &str| {
                    serde_json::json!({
                        "address": address(AddressType::Standard).to_string(), "amount": amount,
                        "confirmations": 0, "double_spend_seen": false, "fee": 0, "height": 0,
                        "note": "", "destinations": [], "payment_id": "0000000000000000",
                        "subaddr_index": {"major": 0, "minor": 0},
                        "suggested_confirmations_threshold": 10, "timestamp": 1_700_000_000,
                        "txid": txid.repeat(32), "type": "pool", "unlock_time": 0,
                    })
                };
                serde_json::json!({ "result": { "pool": [pool(4_000, "06"), pool(5_000, "07")] } })
            }
            _ => serde_json::json!({ "error": { "code": -1, "message": "unexpected" } }),
        }
    }

    fn wallet_without_role_wallet_file(method: &str) -> serde_json::Value {
        if method == "open_wallet" {
            return serde_json::json!({ "error": { "code": -1, "message": "Failed to open wallet" } });
        }
        wallet_answer(method)
    }

    fn wallet_without_balance(method: &str) -> serde_json::Value {
        if method == "get_balance" {
            return serde_json::json!({ "error": { "code": -1, "message": "wallet is busy" } });
        }
        wallet_answer(method)
    }

    fn generated_blocks(count: usize) -> serde_json::Value {
        serde_json::json!({ "result": {
            "status": "OK", "height": 120, "blocks": vec!["01".repeat(32); count],
        }})
    }

    fn daemon_answer(method: &str) -> serde_json::Value {
        match method {
            "generateblocks" => generated_blocks(10),
            "get_block_count" => serde_json::json!({ "result": { "status": "OK", "count": 121 } }),
            _ => serde_json::json!({ "error": { "code": -1, "message": "unexpected" } }),
        }
    }

    fn daemon_short_of_blocks(_method: &str) -> serde_json::Value {
        generated_blocks(9)
    }

    fn mining(daemon: &FakeRpc) -> MoneroRegtestMining {
        MoneroRegtestMining::for_tests(&daemon.endpoint)
    }

    fn effects(daemon: &FakeRpc, wallet: &FakeRpc) -> MoneroRegtestWalletEffects {
        MoneroRegtestWalletEffects::new(&daemon.endpoint, &wallet.endpoint).expect("effects")
    }

    const SWAP_PICONERO: u64 = 1_000_000;

    fn incoming(amount: u64, height: Option<u64>, image: &str, index: u64) -> serde_json::Value {
        serde_json::json!({
            "amount": amount, "global_index": index, "key_image": image.repeat(32),
            "spent": false, "subaddr_index": {"major": 0, "minor": 0},
            "tx_hash": format!("{index:064x}"), "tx_size": 1_500, "block_height": height,
        })
    }

    /// The shared wallet as anyone who knows its address can leave it after
    /// the swap's output was verified: dust, a larger gift, a second output
    /// of the swap's amount, and an output not confirmed yet.
    fn shared_wallet_with_extra_outputs(method: &str) -> serde_json::Value {
        match method {
            "refresh" => {
                serde_json::json!({ "result": { "blocks_fetched": 0, "received_money": false } })
            }
            "incoming_transfers" => serde_json::json!({ "result": { "transfers": [
                incoming(1, Some(130), "bb", 2),
                incoming(SWAP_PICONERO, Some(140), "cc", 3),
                incoming(SWAP_PICONERO, None, "ee", 5),
                incoming(SWAP_PICONERO, Some(100), "aa", 1),
                incoming(5 * SWAP_PICONERO, Some(150), "dd", 4),
            ]}}),
            "get_balance" => serde_json::json!({ "result": {
                "balance": 8 * SWAP_PICONERO + 1, "unlocked_balance": 2 * SWAP_PICONERO + 1,
                "multisig_import_needed": false,
            }}),
            "sweep_single" => serde_json::json!({ "result": {
                "tx_hash": "07".repeat(32), "amount": SWAP_PICONERO - 1_000, "fee": 1_000,
            }}),
            _ => serde_json::json!({ "error": { "code": -1, "message": "unexpected" } }),
        }
    }

    fn shared_wallet_with_only_dust(method: &str) -> serde_json::Value {
        if method == "incoming_transfers" {
            return serde_json::json!({ "result": { "transfers": [
                incoming(1, Some(130), "bb", 2),
                incoming(SWAP_PICONERO, None, "ee", 5),
            ]}});
        }
        shared_wallet_with_extra_outputs(method)
    }

    fn key_image_status(status: u64) -> serde_json::Value {
        serde_json::json!({ "status": "OK", "spent_status": [status], "untrusted": false })
    }

    fn daemon_key_image_unspent(_method: &str) -> serde_json::Value {
        key_image_status(0)
    }

    fn daemon_key_image_in_pool(_method: &str) -> serde_json::Value {
        key_image_status(2)
    }

    fn daemon_key_image_in_block(_method: &str) -> serde_json::Value {
        key_image_status(1)
    }

    fn daemon_key_image_busy(_method: &str) -> serde_json::Value {
        serde_json::json!({ "status": "BUSY" })
    }

    /// The shared wallet restored with the spend key after a sweep in doubt:
    /// the swap's output (key image `aa`) shows as spent to the wallet, and
    /// its outgoing transfers hold the sweep (`07`) beside a transfer of
    /// another amount.
    fn shared_wallet_after_a_sweep(method: &str) -> serde_json::Value {
        match method {
            "incoming_transfers" => {
                let mut swept = incoming(SWAP_PICONERO, Some(100), "aa", 1);
                swept["spent"] = true.into();
                serde_json::json!({ "result": { "transfers": [
                    incoming(1, Some(130), "bb", 2),
                    incoming(SWAP_PICONERO, Some(140), "cc", 3),
                    swept,
                ]}})
            }
            "get_transfers" => serde_json::json!({ "result": { "out": [
                { "txid": "08".repeat(32), "amount": 5, "fee": 1_000, "height": 150 },
                { "txid": "07".repeat(32), "amount": SWAP_PICONERO - 1_000, "fee": 1_000,
                  "height": 151 },
            ]}}),
            _ => shared_wallet_with_extra_outputs(method),
        }
    }

    fn shared_wallet_without_its_sweep(method: &str) -> serde_json::Value {
        if method == "get_transfers" {
            return serde_json::json!({ "result": { "out": [] } });
        }
        shared_wallet_after_a_sweep(method)
    }

    async fn reconcile(
        daemon: fn(&str) -> serde_json::Value,
        wallet: fn(&str) -> serde_json::Value,
    ) -> (
        Result<SharedSweepReconciliation, MoneroWalletEffectError>,
        Vec<String>,
        Vec<serde_json::Value>,
    ) {
        let daemon = FakeRpc::spawn(daemon).await;
        let wallet = FakeRpc::spawn(wallet).await;
        let reconciled = effects(&daemon, &wallet)
            .reconcile_open_shared_wallet(0, NonZeroU64::new(SWAP_PICONERO).unwrap())
            .await;
        let daemon_requests = daemon.requests.lock().expect("requests").clone();
        (reconciled, wallet.methods(), daemon_requests)
    }

    /// The one decision the Taker Node, the Maker's refund worker and the
    /// SDK facade take on a reconciled sweep in doubt: record a spend in a
    /// block, wait on one in the pool, send again an unspent output at most
    /// `MAX_SHARED_SWEEP_RESENDS` times.
    #[test]
    fn a_reconciled_sweep_in_doubt_is_recorded_waited_for_or_sent_again_bounded() {
        let spent: SweepReconciliation<&str> = SweepReconciliation::Spent("tx");
        assert_eq!(spent.decide(0), InDoubtSweepDecision::Record("tx"));
        assert_eq!(
            SweepReconciliation::<&str>::Spent("tx").decide(MAX_SHARED_SWEEP_RESENDS),
            InDoubtSweepDecision::Record("tx"),
            "a spend is recorded past the limit too"
        );
        assert_eq!(
            SweepReconciliation::<()>::SpendPending.decide(0),
            InDoubtSweepDecision::Wait
        );
        for resends in 0..MAX_SHARED_SWEEP_RESENDS {
            assert_eq!(
                SweepReconciliation::<()>::Unspent.decide(resends),
                InDoubtSweepDecision::Resend
            );
        }
        assert_eq!(
            SweepReconciliation::<()>::Unspent.decide(MAX_SHARED_SWEEP_RESENDS),
            InDoubtSweepDecision::ResendLimitReached
        );
        assert_eq!(
            SweepReconciliation::<()>::OutputNotFound.decide(0),
            InDoubtSweepDecision::OutputNotFound
        );
        assert_eq!(
            SweepReconciliation::Spent(7_u8).map_spent(u32::from),
            SweepReconciliation::Spent(7_u32)
        );
    }

    /// A sweep in doubt is reconciled by the swap's output's key image,
    /// which only the spend key gives: monerod says whether it is spent in a
    /// block, in the pool or not at all. Nothing is ever sent.
    #[tokio::test]
    async fn a_sweep_in_doubt_is_reconciled_by_the_outputs_key_image() {
        let (unspent, methods, daemon) =
            reconcile(daemon_key_image_unspent, shared_wallet_after_a_sweep).await;
        assert_eq!(unspent, Ok(SharedSweepReconciliation::Unspent));
        // The swap's output, the earliest confirmed of the amount, whatever
        // the wallet's own `spent` flag says.
        assert_eq!(
            daemon,
            [serde_json::json!({ "key_images": ["aa".repeat(32)] })]
        );
        assert_eq!(methods, ["refresh", "incoming_transfers"]);
        assert!(!methods.iter().any(|method| method.starts_with("sweep")));

        let (pending, methods, _) =
            reconcile(daemon_key_image_in_pool, shared_wallet_after_a_sweep).await;
        assert_eq!(pending, Ok(SharedSweepReconciliation::SpendPending));
        assert_eq!(methods, ["refresh", "incoming_transfers"]);

        let (spent, methods, _) =
            reconcile(daemon_key_image_in_block, shared_wallet_after_a_sweep).await;
        assert_eq!(
            spent,
            Ok(SharedSweepReconciliation::Spent(SubmittedMoneroSweep {
                transaction_id: [7_u8; 32].into(),
                funded_amount_piconero: SWAP_PICONERO,
                received_amount_piconero: SWAP_PICONERO - 1_000,
                fee_piconero: 1_000,
            }))
        );
        assert_eq!(methods, ["refresh", "incoming_transfers", "get_transfers"]);

        // Spent, and the wallet holds no sweep of it: not known, an error.
        let (unknown, _, _) =
            reconcile(daemon_key_image_in_block, shared_wallet_without_its_sweep).await;
        assert_eq!(
            unknown,
            Err(MoneroWalletEffectError::SpendingTransferUnknown)
        );
        // A daemon that answers no status is no answer.
        let (busy, _, _) = reconcile(daemon_key_image_busy, shared_wallet_after_a_sweep).await;
        assert!(
            matches!(&busy, Err(MoneroWalletEffectError::Rpc { operation, .. })
                if *operation == OP_KEY_IMAGE_STATUS),
            "{busy:?}"
        );
        // No confirmed output of the amount: nothing to reconcile, and the
        // daemon is not asked.
        let (missing, _, daemon) =
            reconcile(daemon_key_image_unspent, shared_wallet_with_only_dust).await;
        assert_eq!(missing, Ok(SharedSweepReconciliation::OutputNotFound));
        assert!(daemon.is_empty());
    }

    /// One piconero sent to the shared address after verification used to
    /// make the exact-balance check fail on every sweep. Extra outputs,
    /// confirmed or not, are now left in place: the sweep spends the swap's
    /// verified output alone, with one input's fee.
    #[tokio::test]
    async fn extra_outputs_at_the_shared_address_do_not_block_the_sweep() {
        let daemon = FakeRpc::spawn(daemon_answer).await;
        let wallet = FakeRpc::spawn(shared_wallet_with_extra_outputs).await;
        let swept = effects(&daemon, &wallet)
            .sweep_exact_output(
                0,
                NonZeroU64::new(SWAP_PICONERO).unwrap(),
                address(AddressType::Standard),
            )
            .await
            .expect("the swap's output is swept");
        assert_eq!(swept.transaction_id(), [7_u8; 32].into());
        assert_eq!(swept.received_amount_piconero(), SWAP_PICONERO - 1_000);
        assert_eq!(swept.fee_piconero(), 1_000);
        assert_eq!(
            wallet.methods(),
            ["refresh", "incoming_transfers", "sweep_single"]
        );
        let sweep = wallet.request(2);
        assert_eq!(sweep["params"]["key_image"], "aa".repeat(32));
        assert_eq!(
            sweep["params"]["address"],
            address(AddressType::Standard).to_string()
        );
    }

    fn wallet_error() -> serde_json::Value {
        serde_json::json!({ "error": { "code": -1, "message": "failing on purpose" } })
    }

    fn shared_wallet_failing_outputs(method: &str) -> serde_json::Value {
        match method {
            "incoming_transfers" => wallet_error(),
            other => shared_wallet_with_extra_outputs(other),
        }
    }

    fn shared_wallet_failing_sweep(method: &str) -> serde_json::Value {
        match method {
            "sweep_single" => wallet_error(),
            other => shared_wallet_with_extra_outputs(other),
        }
    }

    /// The reopen path of a sweep driven again: the wallet file exists, so
    /// `generate_from_keys` fails, `open_wallet` succeeds and the address read
    /// fails.
    fn shared_wallet_failing_reopened_address(method: &str) -> serde_json::Value {
        match method {
            "open_wallet" => serde_json::json!({ "result": {} }),
            _ => wallet_error(),
        }
    }

    /// A failure before `sweep_single` proves the sweep was not sent; one of
    /// the sweep call itself does not. The Taker supervisor relies on this
    /// (a sweep not sent is retried, one in doubt is not), so each operation
    /// a sweep runs before it sends is named.
    #[tokio::test]
    async fn only_a_failure_before_the_sweep_call_proves_nothing_was_sent() {
        let daemon = FakeRpc::spawn(daemon_answer).await;
        let amount = NonZeroU64::new(SWAP_PICONERO).unwrap();
        let outputs = FakeRpc::spawn(shared_wallet_failing_outputs).await;
        let failed = effects(&daemon, &outputs)
            .sweep_exact_output(0, amount, address(AddressType::Standard))
            .await
            .map(|_| ())
            .unwrap_err();
        assert!(
            matches!(&failed, MoneroWalletEffectError::Rpc { operation, .. } if *operation == OP_READ_RESTORED_OUTPUTS)
        );
        assert!(failed.sweep_not_sent());

        let sweep = FakeRpc::spawn(shared_wallet_failing_sweep).await;
        let failed = effects(&daemon, &sweep)
            .sweep_exact_output(0, amount, address(AddressType::Standard))
            .await
            .map(|_| ())
            .unwrap_err();
        assert!(
            matches!(&failed, MoneroWalletEffectError::Rpc { operation, .. } if *operation == "sweep reconstructed wallet")
        );
        assert!(!failed.sweep_not_sent());

        let reopened = FakeRpc::spawn(shared_wallet_failing_reopened_address).await;
        let key = || PrivateKey::from_slice(&[1_u8; 32]).expect("scalar");
        let failed = effects(&daemon, &reopened)
            .generate_or_reopen_shared(GenerateFromKeysArgs {
                restore_height: Some(0),
                filename: "shared-swap".to_owned(),
                address: address(AddressType::Standard),
                spendkey: Some(key()),
                viewkey: key(),
                password: "password".to_owned(),
                autosave_current: Some(true),
            })
            .await
            .unwrap_err();
        assert!(
            matches!(&failed, MoneroWalletEffectError::Rpc { operation, .. } if *operation == OP_RESTORED_PRIMARY_ADDRESS)
        );
        assert!(failed.sweep_not_sent());

        for operation in [
            OP_OPEN_ROLE_WALLET,
            OP_CLOSE_CURRENT_WALLET,
            OP_GENERATE_SHARED_FROM_KEYS,
            OP_RESTORED_PRIMARY_ADDRESS,
            OP_REFRESH_RESTORED_WALLET,
            OP_READ_RESTORED_OUTPUTS,
        ] {
            assert!(rpc_error(operation)(anyhow::anyhow!("down")).sweep_not_sent());
        }
        for operation in ["sweep reconstructed wallet", "generate confirmation blocks"] {
            assert!(!rpc_error(operation)(anyhow::anyhow!("down")).sweep_not_sent());
        }
        assert!(!MoneroWalletEffectError::InvalidSweepTransactionCount.sweep_not_sent());
    }

    #[tokio::test]
    async fn no_confirmed_output_of_the_swap_amount_sends_nothing() {
        let daemon = FakeRpc::spawn(daemon_answer).await;
        let wallet = FakeRpc::spawn(shared_wallet_with_only_dust).await;
        let refused = effects(&daemon, &wallet)
            .sweep_exact_output(
                0,
                NonZeroU64::new(SWAP_PICONERO).unwrap(),
                address(AddressType::Standard),
            )
            .await;
        assert_eq!(
            refused.map(|swept| swept.fee_piconero()),
            Err(MoneroWalletEffectError::RestoredBalanceMismatch)
        );
        assert_eq!(wallet.methods(), ["refresh", "incoming_transfers"]);
    }

    #[tokio::test]
    async fn every_role_wallet_effect_reopens_the_role_wallet_first() {
        let daemon = FakeRpc::spawn(daemon_answer).await;
        let wallet = FakeRpc::spawn(wallet_answer).await;
        let effects = effects(&daemon, &wallet)
            .with_role_wallet("maker".to_owned(), String::new())
            .expect("role wallet");

        assert_eq!(
            effects.primary_standard_address().await,
            Ok(address(AddressType::Standard))
        );
        let funding = effects
            .fund_exact_and_confirm(&mining(&daemon), address(AddressType::Standard), 5_000)
            .await
            .expect("funding");
        assert_eq!(funding.amount_piconero(), 5_000);
        assert_eq!(funding.confirmation_tip_height(), 120);

        assert_eq!(
            wallet.methods(),
            [
                "open_wallet",
                "get_address",
                "open_wallet",
                "get_address",
                "transfer"
            ]
        );
        assert_eq!(
            wallet.request(0)["params"],
            serde_json::json!({ "filename": "maker", "password": "" })
        );
        assert_eq!(daemon.methods(), ["generateblocks"]);
    }

    #[tokio::test]
    async fn shared_funding_once_submits_one_transfer_and_never_mines() {
        let daemon = FakeRpc::spawn(daemon_answer).await;
        let wallet = FakeRpc::spawn(wallet_answer).await;
        let effects = effects(&daemon, &wallet)
            .with_role_wallet("maker".to_owned(), String::new())
            .expect("role wallet");
        let prove = || {
            let scalar = lez_xmr_swap_sdk::CrossCurveScalar::generate().expect("entropy");
            lez_xmr_swap_sdk::CrossCurveDleqProofV1::prove(&scalar, &mut rand_core::OsRng)
                .expect("DLEQ proof")
        };
        let view = MoneroPrivateViewKey::generate().expect("entropy");
        let shared = MoneroSharedAddressV1::derive(
            lez_xmr_swap_sdk::MoneroAddressNetworkV1::Stagenet,
            &prove(),
            &prove(),
            &view,
        )
        .expect("Stagenet shared address");

        assert_eq!(
            effects.fund_shared_exact_once(&shared, 0).await,
            Err(MoneroWalletEffectError::ZeroAmount)
        );
        let transaction = effects
            .fund_shared_exact_once(&shared, 5_000)
            .await
            .expect("submitted");
        assert_eq!(transaction, MoneroTransactionId::from([7; 32]));
        assert_eq!(wallet.methods(), ["open_wallet", "transfer"]);
        assert_eq!(
            wallet.request(1)["params"]["destinations"][0]["address"],
            serde_json::json!(shared.address_string())
        );
        assert!(daemon.methods().is_empty());
    }

    #[tokio::test]
    async fn without_a_role_wallet_effects_use_the_open_wallet() {
        let daemon = FakeRpc::spawn(daemon_answer).await;
        let wallet = FakeRpc::spawn(wallet_answer).await;
        let effects = effects(&daemon, &wallet);

        effects.open_role_wallet().await.expect("no-op open");
        effects
            .primary_standard_address()
            .await
            .expect("open wallet address");
        assert_eq!(wallet.methods(), ["get_address"]);
    }

    #[tokio::test]
    async fn a_role_wallet_that_fails_to_open_stops_the_effect() {
        let daemon = FakeRpc::spawn(daemon_answer).await;
        let wallet = FakeRpc::spawn(wallet_without_role_wallet_file).await;
        let effects = effects(&daemon, &wallet)
            .with_role_wallet("maker".to_owned(), String::new())
            .expect("role wallet");

        assert_eq!(
            effects
                .fund_exact_and_confirm(&mining(&daemon), address(AddressType::Standard), 5_000)
                .await,
            Err(MoneroWalletEffectError::Rpc {
                operation: "open role wallet",
                cause: "Server error: Failed to open wallet".to_owned(),
            })
        );
        assert_eq!(wallet.methods(), ["open_wallet"]);
        assert!(daemon.methods().is_empty());
    }

    #[tokio::test]
    async fn a_slow_role_wallet_open_still_reads_the_balance() {
        // The devnet's wallet-rpc took 4.3 s to open a role wallet under load.
        let daemon = FakeRpc::spawn(daemon_answer).await;
        let wallet = FakeRpc::spawn_slow(
            wallet_answer,
            "open_wallet",
            std::time::Duration::from_secs(5),
        )
        .await;
        let effects = effects(&daemon, &wallet)
            .with_role_wallet("taker".to_owned(), String::new())
            .expect("role wallet");

        assert_eq!(
            effects.role_wallet_balance().await,
            Ok((address(AddressType::Standard), 7_000, 5_000))
        );
        assert_eq!(
            wallet.methods(),
            ["open_wallet", "get_address", "get_balance"]
        );
    }

    #[tokio::test]
    async fn a_failed_balance_read_names_its_cause() {
        let daemon = FakeRpc::spawn(daemon_answer).await;
        let wallet = FakeRpc::spawn(wallet_without_balance).await;
        let effects = effects(&daemon, &wallet)
            .with_role_wallet("taker".to_owned(), String::new())
            .expect("role wallet");

        let error = effects.role_wallet_balance().await.unwrap_err();
        assert_eq!(
            error.to_string(),
            "typed Monero wallet-effect operation `role wallet balance` failed: \
             Server error: wallet is busy"
        );
        // The login travels in a header: no credential reaches the text.
        assert!(!error.to_string().contains("rpc-secret"));
    }

    #[tokio::test]
    async fn role_wallet_name_and_password_are_checked_before_any_rpc() {
        let daemon = FakeRpc::spawn(daemon_answer).await;
        let wallet = FakeRpc::spawn(wallet_answer).await;
        for (filename, password, error) in [
            (
                "../maker",
                "",
                MoneroWalletEffectError::InvalidWalletFilename,
            ),
            (
                "maker",
                "has space",
                MoneroWalletEffectError::InvalidWalletPassword,
            ),
        ] {
            assert_eq!(
                effects(&daemon, &wallet)
                    .with_role_wallet(filename.to_owned(), password.to_owned())
                    .map(|_| ())
                    .unwrap_err(),
                error
            );
        }
        assert!(
            effects(&daemon, &wallet)
                .with_role_wallet("maker".to_owned(), "role:secret".to_owned())
                .is_ok()
        );
        assert!(wallet.methods().is_empty());
    }

    #[tokio::test]
    async fn confirmations_are_mined_with_the_fixed_block_count() {
        let wallet = FakeRpc::spawn(wallet_answer).await;
        let daemon = FakeRpc::spawn(daemon_answer).await;
        let effects = effects(&daemon, &wallet);
        assert_eq!(
            effects
                .mine_confirmations(&mining(&daemon), address(AddressType::SubAddress))
                .await,
            Err(MoneroWalletEffectError::NonStandardAddress)
        );
        assert!(daemon.methods().is_empty());
        assert_eq!(
            effects
                .mine_confirmations(&mining(&daemon), address(AddressType::Standard))
                .await,
            Ok(120)
        );
        // A proof of another daemon mines nothing.
        let other = FakeRpc::spawn(daemon_answer).await;
        assert_eq!(
            effects
                .mine_confirmations(&mining(&other), address(AddressType::Standard))
                .await,
            Err(MoneroWalletEffectError::MiningNotProvenForThisDaemon)
        );
        assert!(other.methods().is_empty());
        assert_eq!(
            daemon.request(0)["params"]["amount_of_blocks"],
            REQUIRED_MONERO_CONFIRMATIONS
        );

        let short = FakeRpc::spawn(daemon_short_of_blocks).await;
        assert_eq!(
            MoneroRegtestWalletEffects::new(&short.endpoint, &wallet.endpoint)
                .expect("effects")
                .mine_confirmations(&mining(&short), address(AddressType::Standard))
                .await,
            Err(MoneroWalletEffectError::ConfirmationBlockCountMismatch)
        );
    }

    #[tokio::test]
    async fn a_failed_mining_call_is_made_again_a_bounded_number_of_times() {
        let wallet = FakeRpc::spawn(wallet_answer).await;
        let mine = async |daemon: &FakeRpc| {
            effects(daemon, &wallet)
                .mine_confirmations(&mining(daemon), address(AddressType::Standard))
                .await
        };

        let flaky = FakeRpc::spawn_failing(daemon_answer, "generateblocks", 2).await;
        assert_eq!(mine(&flaky).await, Ok(120));
        assert_eq!(flaky.methods(), ["generateblocks"; 3]);

        let down = FakeRpc::spawn_failing(daemon_answer, "generateblocks", 3).await;
        let Err(MoneroWalletEffectError::Rpc { operation, cause }) = mine(&down).await else {
            panic!("three failed mining calls fail the effect");
        };
        assert_eq!(operation, "generate confirmation blocks");
        // The 2026-11-15 failure, word for word.
        assert!(
            cause.contains("expected value at line 1 column 1"),
            "{cause}"
        );
        assert_eq!(down.methods().len(), 3);

        // The block count is checked on the call that succeeded.
        let short = FakeRpc::spawn_failing(daemon_short_of_blocks, "generateblocks", 1).await;
        assert_eq!(
            mine(&short).await,
            Err(MoneroWalletEffectError::ConfirmationBlockCountMismatch)
        );
        assert_eq!(short.methods().len(), 2);
    }

    #[tokio::test]
    async fn an_exact_incoming_pool_transfer_is_found_and_awaits_its_confirmations() {
        let daemon = FakeRpc::spawn(daemon_answer).await;
        let wallet = FakeRpc::spawn(wallet_answer).await;
        let verifier = crate::MoneroOutputVerifier::new(
            crate::MoneroChainIdentity::new(crate::MoneroNetwork::Regtest, [1; 32])
                .expect("identity"),
            &daemon.endpoint,
            &wallet.endpoint,
        )
        .expect("verifier");
        assert_eq!(
            verifier.find_incoming_in_pool(5_000).await.expect("pool"),
            Some(MoneroTransactionId([7; 32]))
        );
        assert_eq!(
            verifier.find_incoming_in_pool(6_000).await.expect("pool"),
            None
        );
        assert_eq!(wallet.methods(), ["get_transfers"; 2]);
        assert_eq!(wallet.request(0)["params"]["pool"], true);

        // In the pool or short of its depth: mining is what it waits for.
        for seen in [
            crate::MoneroEvidenceError::WalletTransferInPool,
            crate::MoneroEvidenceError::DaemonTransactionInPool,
            crate::MoneroEvidenceError::NonzeroUnlockDistance,
            crate::MoneroEvidenceError::OutputNotUnlocked,
            crate::MoneroEvidenceError::InsufficientConfirmations,
        ] {
            assert!(seen.awaits_confirmations(), "{seen}");
        }
        // Not seen, or seen wrong: mining is not the answer.
        for other in [
            crate::MoneroEvidenceError::MissingWalletTransfer,
            crate::MoneroEvidenceError::DaemonMissedTransaction,
            crate::MoneroEvidenceError::AmountMismatch,
            crate::MoneroEvidenceError::DoubleSpendSeen,
        ] {
            assert!(!other.awaits_confirmations(), "{other}");
        }
    }

    #[tokio::test]
    async fn a_read_failed_in_transport_is_made_again_a_bounded_number_of_times() {
        let daemon = FakeRpc::spawn(daemon_answer).await;
        let role = |wallet: &FakeRpc| {
            effects(&daemon, wallet)
                .with_role_wallet("taker".to_owned(), String::new())
                .expect("role wallet")
        };

        let flaky = FakeRpc::spawn_failing(wallet_answer, "get_balance", 2).await;
        assert_eq!(
            role(&flaky).role_wallet_balance().await,
            Ok((address(AddressType::Standard), 7_000, 5_000))
        );
        assert_eq!(
            flaky.methods(),
            [
                "open_wallet",
                "get_address",
                "get_balance",
                "get_balance",
                "get_balance"
            ]
        );

        // READ_ATTEMPTS calls, no more.
        let down = FakeRpc::spawn_failing(wallet_answer, "open_wallet", 3).await;
        let Err(MoneroWalletEffectError::Rpc { operation, .. }) =
            role(&down).role_wallet_balance().await
        else {
            panic!("a read failed every time fails the effect");
        };
        assert_eq!(operation, "open role wallet");
        assert_eq!(
            down.methods(),
            ["open_wallet"; crate::READ_ATTEMPTS as usize]
        );

        // An error the wallet-rpc answered is its answer.
        let busy = FakeRpc::spawn(wallet_without_balance).await;
        assert!(role(&busy).role_wallet_balance().await.is_err());
        assert_eq!(
            busy.methods(),
            ["open_wallet", "get_address", "get_balance"]
        );

        // The verifier's and the attestor's daemon reads take the same path.
        let flaky_daemon = FakeRpc::spawn_failing(daemon_answer, "get_block_count", 2).await;
        let attestor = crate::MoneroChainIdentityAttestor::new(
            crate::MoneroNetwork::Regtest,
            &flaky_daemon.endpoint,
        )
        .expect("attestor");
        assert_eq!(attestor.tip_height().await.expect("tip height"), 120);
        assert_eq!(flaky_daemon.methods(), ["get_block_count"; 3]);
    }

    /// The funding wallet after a transfer to the test destination went out:
    /// its outgoing transfers hold it with its destination and amount.
    fn wallet_that_sent_the_transfer(method: &str) -> serde_json::Value {
        if method == "get_transfers" {
            let out = |txid: &str, destination: String, amount: u64| {
                serde_json::json!({
                    "txid": txid.repeat(32), "amount": amount, "fee": 10, "type": "out",
                    "destinations": [{ "address": destination, "amount": amount }],
                })
            };
            let other = address(AddressType::SubAddress).to_string();
            return serde_json::json!({ "result": {
                "out": [out("05", other, 5_000), out("04", address(AddressType::Standard).to_string(), 4_000)],
                "pending": [out("07", address(AddressType::Standard).to_string(), 5_000)],
            }});
        }
        wallet_answer(method)
    }

    /// The funding wallet with no transfer to the test destination.
    fn wallet_that_sent_nothing(method: &str) -> serde_json::Value {
        if method == "get_transfers" {
            return serde_json::json!({ "result": {} });
        }
        wallet_answer(method)
    }

    fn wallet_that_refused_the_transfer(method: &str) -> serde_json::Value {
        if method == "transfer" {
            return serde_json::json!({ "error": { "code": -37, "message": "not enough unlocked money" } });
        }
        wallet_that_sent_nothing(method)
    }

    /// The wallet-rpc after monerod's answer to `/sendrawtransaction` was
    /// lost (Monero v0.18.5.1): wallet2 answers `code` and has recorded
    /// nothing, although monerod may hold the transaction.
    fn wallet_that_lost_the_daemon_answer<const CODE: i64>(method: &str) -> serde_json::Value {
        if method == "transfer" {
            return serde_json::json!({ "error": { "code": CODE, "message": "no connection to daemon" } });
        }
        wallet_that_sent_nothing(method)
    }

    fn wallet_whose_lookup_fails(method: &str) -> serde_json::Value {
        if method == "get_transfers" {
            return serde_json::json!({ "error": { "code": -1, "message": "wallet is busy" } });
        }
        wallet_answer(method)
    }

    /// 2026-11-21 on the devnet: the wallet-rpc refused the transfer's
    /// Digest answer with its HTML 401 page (the answer went on another
    /// pooled connection than its challenge), the typed client decoded the
    /// page as the answer, and the Maker took a transfer that was never made
    /// for one in doubt. A 401 proves the wallet-rpc ran nothing: the
    /// exchange is made again, and the transfer goes out once.
    #[tokio::test]
    async fn a_transfer_refused_with_the_401_page_is_made_again_and_sent_once() {
        let daemon = FakeRpc::spawn(daemon_answer).await;
        let wallet = FakeRpc::spawn_failing(wallet_answer, "transfer", 2).await;
        let funding = effects(&daemon, &wallet)
            .with_role_wallet("maker".to_owned(), String::new())
            .expect("role wallet")
            .fund_exact_and_confirm(&mining(&daemon), address(AddressType::Standard), 5_000)
            .await
            .expect("the third exchange is answered");
        assert_eq!(funding.transaction_id(), MoneroTransactionId::from([7; 32]));
        assert_eq!(
            wallet.methods(),
            [
                "open_wallet",
                "get_address",
                "transfer",
                "transfer",
                "transfer"
            ]
        );
        assert_eq!(daemon.methods(), ["generateblocks"]);

        // Refused every time: nothing was sent, and the error says so.
        let refused = FakeRpc::spawn_failing(wallet_answer, "transfer", 3).await;
        let failed = effects(&daemon, &refused)
            .fund_exact_and_confirm(&mining(&daemon), address(AddressType::Standard), 5_000)
            .await
            .map(|_| ())
            .unwrap_err();
        assert!(
            matches!(&failed, MoneroWalletEffectError::RequestNotSent { operation, cause }
                if *operation == OP_FUND_EXACT_TRANSFER && cause.contains("HTTP 401")),
            "{failed}"
        );
        assert!(failed.funding_not_sent());
        assert!(!failed.sweep_not_sent());
        assert_eq!(
            refused.methods(),
            ["get_address", "transfer", "transfer", "transfer"]
        );
    }

    /// A transfer whose answer is lost may have gone out. It is looked up by
    /// destination and amount, never sent again: found, it is the funding;
    /// not found, nothing was sent; a failed lookup leaves it in doubt.
    #[tokio::test]
    async fn a_transfer_whose_answer_is_lost_is_looked_up_not_sent_again() {
        let daemon = FakeRpc::spawn(daemon_answer).await;

        let sent = FakeRpc::spawn_losing(wallet_that_sent_the_transfer, "transfer", 1).await;
        let funding = effects(&daemon, &sent)
            .fund_exact_and_confirm(&mining(&daemon), address(AddressType::Standard), 5_000)
            .await
            .expect("the lookup finds the transfer");
        assert_eq!(funding.transaction_id(), MoneroTransactionId::from([7; 32]));
        assert_eq!(sent.methods(), ["get_address", "transfer", "get_transfers"]);
        assert_eq!(
            sent.request(2)["params"],
            serde_json::json!({
                "in": false, "out": true, "pending": true, "failed": false, "pool": false,
                "account_index": 0,
            })
        );
        assert_eq!(daemon.methods(), ["generateblocks"]);

        // Lost, and nothing in the wallet's record: a wallet-rpc restarted
        // meanwhile may have relayed it and lost its record, so it is in
        // doubt, never sent again.
        let nothing = FakeRpc::spawn_losing(wallet_that_sent_nothing, "transfer", 1).await;
        let failed = effects(&daemon, &nothing)
            .fund_exact_and_confirm(&mining(&daemon), address(AddressType::Standard), 5_000)
            .await
            .map(|_| ())
            .unwrap_err();
        assert!(
            matches!(&failed, MoneroWalletEffectError::Rpc { operation, .. }
                if *operation == OP_FUND_EXACT_TRANSFER),
            "{failed}"
        );
        assert!(!failed.funding_not_sent());
        assert_eq!(
            nothing.methods(),
            ["get_address", "transfer", "get_transfers"]
        );

        // Answered with an error wallet2 raises only before it submits, and
        // nothing in the same process's record: nothing was sent.
        let refused = FakeRpc::spawn(wallet_that_refused_the_transfer).await;
        let failed = effects(&daemon, &refused)
            .fund_exact_and_confirm(&mining(&daemon), address(AddressType::Standard), 5_000)
            .await
            .map(|_| ())
            .unwrap_err();
        assert!(
            matches!(&failed, MoneroWalletEffectError::RequestNotSent { operation, .. }
                if *operation == OP_FUND_EXACT_TRANSFER),
            "{failed}"
        );
        assert!(failed.funding_not_sent());

        let unknown = FakeRpc::spawn_losing(wallet_whose_lookup_fails, "transfer", 1).await;
        let failed = effects(&daemon, &unknown)
            .fund_exact_and_confirm(&mining(&daemon), address(AddressType::Standard), 5_000)
            .await
            .map(|_| ())
            .unwrap_err();
        assert!(
            matches!(&failed, MoneroWalletEffectError::Rpc { operation, .. }
                if *operation == OP_FUND_EXACT_TRANSFER),
            "{failed}"
        );
        assert!(!failed.funding_not_sent());
        assert_eq!(
            unknown.methods(),
            [
                "get_address",
                "transfer",
                "get_transfers",
                "get_transfers",
                "get_transfers"
            ]
        );
        // Nothing is mined after a funding that did not go out or is in doubt.
        assert_eq!(daemon.methods(), ["generateblocks"]);
    }

    /// Issue #212, measured on Monero v0.18.5.1 Regtest
    /// (`scripts/run-monero-funding-fault-e2e.sh`): monerod accepted the
    /// transfer and its answer to the wallet-rpc was lost; the wallet-rpc
    /// answered `-38 no connection to daemon` and recorded nothing, so the
    /// lookup was empty. That error can follow a submission: the funding is
    /// in doubt, never "not sent", and is not sent again.
    #[tokio::test]
    async fn an_error_that_can_follow_the_submission_leaves_the_transfer_in_doubt() {
        type WalletAnswer = fn(&str) -> serde_json::Value;
        let daemon = FakeRpc::spawn(daemon_answer).await;
        // no_connection_to_daemon, daemon_busy, tx_rejected and the rest
        // (GENERIC_TRANSFER_ERROR), and a failure after the submission.
        let lost: [(i64, WalletAnswer); 4] = [
            (-38, wallet_that_lost_the_daemon_answer::<{ -38 }>),
            (-3, wallet_that_lost_the_daemon_answer::<{ -3 }>),
            (-4, wallet_that_lost_the_daemon_answer::<{ -4 }>),
            (-1, wallet_that_lost_the_daemon_answer::<{ -1 }>),
        ];
        for (code, answer) in lost {
            let wallet = FakeRpc::spawn(answer).await;
            let failed = effects(&daemon, &wallet)
                .fund_exact_and_confirm(&mining(&daemon), address(AddressType::Standard), 5_000)
                .await
                .map(|_| ())
                .unwrap_err();
            assert!(
                matches!(&failed, MoneroWalletEffectError::Rpc { operation, cause }
                    if *operation == OP_FUND_EXACT_TRANSFER
                        && cause.contains("can follow its submission")),
                "{code}: {failed}"
            );
            assert!(!failed.funding_not_sent(), "{code}");
            assert_eq!(
                wallet.methods(),
                ["get_address", "transfer", "get_transfers"],
                "{code}"
            );
        }
        // An error without a code proves nothing either.
        let wallet = FakeRpc::spawn(|method: &str| {
            if method == "transfer" {
                return serde_json::json!({ "error": "lost" });
            }
            wallet_that_sent_nothing(method)
        })
        .await;
        let failed = effects(&daemon, &wallet)
            .fund_exact_and_confirm(&mining(&daemon), address(AddressType::Standard), 5_000)
            .await
            .map(|_| ())
            .unwrap_err();
        assert!(!failed.funding_not_sent(), "{failed}");
        // Nothing is mined after a transfer in doubt.
        assert!(daemon.methods().is_empty());

        // Only the checks and the construction before `commit_tx` answer
        // these; the submission's own failures are never among them.
        for code in [
            -2, -5, -7, -13, -14, -15, -16, -17, -18, -19, -20, -37, -46, -48, -50,
        ] {
            assert!(refused_before_submission(code), "{code}");
        }
        for code in [-1, -3, -4, -38, -32_603, 0] {
            assert!(!refused_before_submission(code), "{code}");
        }
    }

    #[test]
    fn only_failures_that_sent_nothing_let_a_funding_go_again() {
        for operation in [
            OP_OPEN_ROLE_WALLET,
            OP_REFRESH_CURRENT_WALLET,
            OP_FUNDING_WALLET_ADDRESS,
        ] {
            assert!(rpc_error(operation)(anyhow::anyhow!("down")).funding_not_sent());
        }
        for operation in [OP_FUND_EXACT_TRANSFER, "generate confirmation blocks"] {
            assert!(!rpc_error(operation)(anyhow::anyhow!("down")).funding_not_sent());
        }
        let not_run = |operation| raw_call_error(operation)(RawCallError::NotRun("x".into()));
        assert!(not_run(OP_FUND_EXACT_TRANSFER).funding_not_sent());
        assert!(!not_run(OP_SWEEP_RECONSTRUCTED_WALLET).funding_not_sent());
        assert!(not_run(OP_SWEEP_RECONSTRUCTED_WALLET).sweep_not_sent());
        assert!(!not_run(OP_FUND_EXACT_TRANSFER).sweep_not_sent());
        let may_have_run =
            |operation| raw_call_error(operation)(RawCallError::MayHaveRun("x".into()));
        assert!(!may_have_run(OP_FUND_EXACT_TRANSFER).funding_not_sent());
        assert!(!may_have_run(OP_SWEEP_RECONSTRUCTED_WALLET).sweep_not_sent());
        for checked in [
            MoneroWalletEffectError::NonStandardAddress,
            MoneroWalletEffectError::ZeroAmount,
            MoneroWalletEffectError::InvalidSharedAddress,
        ] {
            assert!(checked.funding_not_sent());
        }
        assert!(!MoneroWalletEffectError::FundingAmountMismatch.funding_not_sent());
        assert!(!MoneroWalletEffectError::ConfirmationBlockCountMismatch.funding_not_sent());
    }

    fn daemon_with_block(method: &str) -> serde_json::Value {
        if method == "get_block" {
            let blob = monero_rpc::monero::consensus::encode::serialize_hex(
                &monero_rpc::monero::blockdata::block::Block::default(),
            );
            return serde_json::json!({ "result": { "blob": blob, "status": "OK" } });
        }
        daemon_answer(method)
    }

    #[tokio::test]
    async fn the_verifiers_block_read_is_made_again_although_its_error_is_text() {
        // `get_block` hands back its client's decode error of the 401 page as
        // text ("Can not fetch block: error decoding response body").
        let read = |daemon: &FakeRpc| {
            let client = daemon.endpoint.client().expect("client").daemon();
            async move {
                crate::MoneroRpcPort::rpc("get_block_by_hash", || {
                    client.get_block(monero_rpc::GetBlockHeaderSelector::Last)
                })
                .await
                .map(|block| block.tx_hashes.len())
            }
        };
        let flaky = FakeRpc::spawn_failing(daemon_with_block, "get_block", 2).await;
        assert_eq!(read(&flaky).await.expect("block on the third call"), 0);
        assert_eq!(flaky.methods(), ["get_block"; 3]);

        let down = FakeRpc::spawn_failing(daemon_with_block, "get_block", 3).await;
        assert!(matches!(
            read(&down).await,
            Err(crate::MoneroEvidenceError::Rpc {
                operation: "get_block_by_hash",
                ..
            })
        ));
        assert_eq!(down.methods(), ["get_block"; 3]);
    }

    #[test]
    fn wallet_rpc_lock_is_exclusive_until_dropped() {
        let path = std::env::temp_dir().join(format!(
            "lez-xmr-wallet-rpc-lock-test-{}",
            std::process::id()
        ));
        let other = || {
            OpenOptions::new()
                .write(true)
                .open(&path)
                .expect("open lock file")
        };

        let held = MoneroWalletRpcLock::acquire(&path).expect("first lock");
        assert!(matches!(
            other().try_lock(),
            Err(std::fs::TryLockError::WouldBlock)
        ));

        let (sender, receiver) = std::sync::mpsc::channel();
        let waiter = std::thread::spawn({
            let path = path.clone();
            move || {
                let lock = MoneroWalletRpcLock::acquire(&path).expect("second lock");
                sender.send(()).expect("signal");
                lock
            }
        });
        assert!(
            receiver
                .recv_timeout(std::time::Duration::from_millis(200))
                .is_err()
        );
        drop(held);
        receiver
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("waiter gets the lock once it is released");
        drop(waiter.join().expect("waiter"));

        other().try_lock().expect("lock is free again");
        std::fs::remove_file(&path).expect("remove lock file");
    }

    #[test]
    fn wallet_rpc_lock_reports_an_unopenable_path() {
        assert_eq!(
            MoneroWalletRpcLock::acquire(Path::new("/nonexistent-lez-dir/wallet.lock"))
                .map(|_| ())
                .unwrap_err(),
            MoneroWalletEffectError::WalletRpcLock
        );
    }
}
