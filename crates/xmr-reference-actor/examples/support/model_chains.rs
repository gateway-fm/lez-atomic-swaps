//! [`XmrLifecycleChainsV1`] for the actor layer's examples and tests: the
//! LEZ escrow is the in-memory model of `model_escrow.rs` on a model LEZ
//! clock (its sidecars are not reachable from the host); the Monero leg is
//! the devnet's regtest through `lez-xmr-monero-adapter`, or off.

use std::{
    collections::HashMap,
    env, fs,
    path::{Path, PathBuf},
    str::FromStr as _,
    sync::{Arc, Mutex},
};

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use async_trait::async_trait;
use lez_xmr_monero_adapter::{
    ExpectedMoneroOutput, LoopbackRpcEndpoint, MoneroAddress, MoneroChainIdentity,
    MoneroChainIdentityAttestor, MoneroNetwork, MoneroOutputVerifier, MoneroRegtestMining,
    MoneroRegtestWalletEffects, MoneroTransactionId, SweepReconciliation,
};
use lez_xmr_swap_sdk::{
    MoneroPrivateViewKey, ReconstructedMoneroSpendKey, XmrAgreementV1, XmrLezInitializePlanV1,
    XmrLezLockCandidateV1, XmrLezLockStatusV1,
};
use sha2::{Digest as _, Sha256};
use xmr_reference_actor::{
    XmrEscrowObservationV1, XmrEscrowStateV1, XmrLifecycleChainsV1, XmrMoneroFundingV1,
};
use zeroize::Zeroizing;

use super::model_escrow::{EscrowState, ModelEscrow};

/// The password of the per-swap regtest wallets the live leg restores.
const WALLET_PASSWORD: &str = "lez-lifecycle-wiring-example";

/// What both roles' chains share: the model LEZ chain (its escrows and its
/// finalized clock), the Maker's funding message to the Taker (Chat in the
/// Nodes) and the Monero leg.
pub struct Ledger {
    now_ms: Mutex<u64>,
    escrows: Mutex<HashMap<[u8; 32], ModelEscrow>>,
    fundings: Mutex<HashMap<[u8; 32], XmrMoneroFundingV1>>,
    /// Offline, the sweeps the model Monero output went to: one per swap.
    sweeps: Mutex<HashMap<[u8; 32], String>>,
    monero: Monero,
}

impl Ledger {
    pub fn new(now_ms: u64, monero: Monero) -> Arc<Self> {
        Arc::new(Self {
            now_ms: Mutex::new(now_ms),
            escrows: Mutex::new(HashMap::new()),
            fundings: Mutex::new(HashMap::new()),
            sweeps: Mutex::new(HashMap::new()),
            monero,
        })
    }

    /// Sets the model LEZ clock (finalized consensus time).
    pub fn set_time_ms(&self, now_ms: u64) {
        *self.now_ms.lock().expect("clock") = now_ms;
    }

    fn now(&self) -> u64 {
        *self.now_ms.lock().expect("clock")
    }

    /// The escrow state of `swap_id`, for reports.
    pub fn escrow_state(&self, swap_id: [u8; 32]) -> Option<EscrowState> {
        self.escrows
            .lock()
            .expect("escrows")
            .get(&swap_id)
            .map(|escrow| escrow.state)
    }

    pub const fn monero(&self) -> &Monero {
        &self.monero
    }

    fn with_escrow<T>(
        &self,
        agreement: &XmrAgreementV1,
        apply: impl FnOnce(&mut ModelEscrow) -> Result<T>,
    ) -> Result<T> {
        let mut escrows = self.escrows.lock().expect("escrows");
        let escrow = escrows
            .get_mut(&agreement.body().swap_id())
            .context("no escrow for the swap: tag 13 is not final")?;
        apply(escrow)
    }
}

/// One role's chains: its LEZ owner account on the shared ledger.
pub struct ExampleChains {
    account: [u8; 32],
    ledger: Arc<Ledger>,
}

impl ExampleChains {
    pub const fn new(account: [u8; 32], ledger: Arc<Ledger>) -> Self {
        Self { account, ledger }
    }
}

#[async_trait]
impl XmrLifecycleChainsV1 for ExampleChains {
    async fn lez_time_ms(&self) -> Result<u64> {
        Ok(self.ledger.now())
    }

    async fn observe_escrow(&self, agreement: &XmrAgreementV1) -> Result<XmrEscrowObservationV1> {
        let escrows = self.ledger.escrows.lock().expect("escrows");
        let Some(escrow) = escrows.get(&agreement.body().swap_id()) else {
            return Ok(XmrEscrowObservationV1 {
                state: XmrEscrowStateV1::Absent,
                lock: None,
                published_claim_partial: None,
                claim_signature: None,
                refund_signature: None,
            });
        };
        let state = match escrow.state {
            EscrowState::Funded => XmrEscrowStateV1::Funded,
            EscrowState::XmrClaimAuthorized => XmrEscrowStateV1::ClaimAuthorized,
            EscrowState::Claimed => XmrEscrowStateV1::Claimed,
            EscrowState::Refunded => XmrEscrowStateV1::Refunded,
            EscrowState::Punished => XmrEscrowStateV1::Punished,
        };
        let block: [u8; 32] = Sha256::new()
            .chain_update(b"lez-xmr-model-block\0")
            .chain_update(escrow.funding_transaction)
            .finalize()
            .into();
        Ok(XmrEscrowObservationV1 {
            state,
            lock: Some(XmrLezLockCandidateV1::new(
                escrow.plan.clone(),
                escrow.plan.metadata_version(),
                XmrLezLockStatusV1::Funded,
                agreement.body().lez().required_finality_units(),
                escrow.funded_at_ms,
                escrow.funding_transaction,
                block,
            )),
            published_claim_partial: escrow.claim_partial,
            claim_signature: escrow.claim_signature,
            refund_signature: escrow.refund_signature,
        })
    }

    async fn submit_lock(&self, plan: &XmrLezInitializePlanV1) -> Result<()> {
        let now = self.ledger.now();
        let mut escrows = self.ledger.escrows.lock().expect("escrows");
        if let std::collections::hash_map::Entry::Vacant(entry) = escrows.entry(plan.swap_id()) {
            entry.insert(ModelEscrow::lock(plan.clone(), self.account, now)?);
        }
        Ok(())
    }

    async fn submit_claim_authorization(
        &self,
        agreement: &XmrAgreementV1,
        partial: [u8; 32],
    ) -> Result<()> {
        let now = self.ledger.now();
        self.ledger.with_escrow(agreement, |escrow| {
            if escrow.state == EscrowState::Funded {
                escrow.authorize_claim(self.account, partial, now)?;
            }
            Ok(())
        })
    }

    async fn submit_claim(&self, agreement: &XmrAgreementV1, signature: [u8; 64]) -> Result<()> {
        let now = self.ledger.now();
        self.ledger.with_escrow(agreement, |escrow| {
            if escrow.state != EscrowState::Claimed {
                escrow.claim(signature, now)?;
            }
            Ok(())
        })
    }

    async fn submit_refund(&self, agreement: &XmrAgreementV1, signature: [u8; 64]) -> Result<()> {
        let now = self.ledger.now();
        self.ledger.with_escrow(agreement, |escrow| {
            if escrow.state != EscrowState::Refunded {
                escrow.refund(signature, now)?;
            }
            Ok(())
        })
    }

    async fn submit_punish(&self, agreement: &XmrAgreementV1) -> Result<()> {
        let now = self.ledger.now();
        self.ledger.with_escrow(agreement, |escrow| {
            if escrow.state != EscrowState::Punished {
                escrow.punish(self.account, now)?;
            }
            Ok(())
        })
    }

    async fn fund_monero(&self, agreement: &XmrAgreementV1) -> Result<XmrMoneroFundingV1> {
        let funding = self.ledger.monero.fund(agreement).await?;
        // The Maker's funding message to the Taker.
        self.ledger
            .fundings
            .lock()
            .expect("fundings")
            .insert(agreement.body().swap_id(), funding.clone());
        Ok(funding)
    }

    async fn find_monero_funding(
        &self,
        agreement: &XmrAgreementV1,
        view: MoneroPrivateViewKey,
    ) -> Result<Option<XmrMoneroFundingV1>> {
        let announced = self
            .ledger
            .fundings
            .lock()
            .expect("fundings")
            .get(&agreement.body().swap_id())
            .cloned();
        let Some(funding) = announced else {
            return Ok(None);
        };
        self.ledger.monero.verify(agreement, &funding, view).await?;
        Ok(Some(funding))
    }

    async fn sweep_monero(
        &self,
        agreement: &XmrAgreementV1,
        funding: &XmrMoneroFundingV1,
        key: ReconstructedMoneroSpendKey,
        view: MoneroPrivateViewKey,
        attempt: u32,
    ) -> Result<String> {
        if matches!(self.ledger.monero, Monero::Off) {
            drop(key);
            // The model output is spent once: a second sweep is refused, as
            // monerod refuses a second spend of its key image.
            let mut sweeps = self.ledger.sweeps.lock().expect("sweeps");
            ensure!(
                !sweeps.contains_key(&agreement.body().swap_id()),
                "the shared output is already spent"
            );
            let receipt = format!(
                "sweep {attempt} skipped (Monero leg off); the rebuilt key opens the shared address"
            );
            sweeps.insert(agreement.body().swap_id(), receipt.clone());
            return Ok(receipt);
        }
        self.ledger
            .monero
            .sweep(agreement, funding, key, view, attempt)
            .await
    }

    async fn reconcile_monero_sweep(
        &self,
        agreement: &XmrAgreementV1,
        funding: &XmrMoneroFundingV1,
        key: ReconstructedMoneroSpendKey,
        view: MoneroPrivateViewKey,
        attempt: u32,
    ) -> Result<SweepReconciliation<String>> {
        if matches!(self.ledger.monero, Monero::Off) {
            drop(key);
            return Ok(
                match self
                    .ledger
                    .sweeps
                    .lock()
                    .expect("sweeps")
                    .get(&agreement.body().swap_id())
                {
                    Some(receipt) => SweepReconciliation::Spent(receipt.clone()),
                    None => SweepReconciliation::Unspent,
                },
            );
        }
        self.ledger
            .monero
            .reconcile(agreement, funding, key, view, attempt)
            .await
    }
}

/// The Monero leg: the devnet's regtest, or off.
pub enum Monero {
    Live(Box<LiveMonero>),
    Off,
}

pub struct LiveMonero {
    daemon: LoopbackRpcEndpoint,
    wallet: LoopbackRpcEndpoint,
    effects: MoneroRegtestWalletEffects,
    attestor: MoneroChainIdentityAttestor,
    identity: MoneroChainIdentity,
    funding_address: MoneroAddress,
    mining: MoneroRegtestMining,
}

/// What an offline run names a funding by.
const OFF: &str = "skipped (Monero leg off)";

impl Monero {
    /// The leg `LEZ_XMR_EXAMPLE_MONERO` asks for (`live` by default, or
    /// `off`); live, on the devnet's regtest as `full-lifecycle` reaches it
    /// (`LEZ_XMR_MONEROD_URL`, `LEZ_XMR_FUNDING_WALLET_URL`,
    /// `LEZ_XMR_MONERO_LOGINS`, `LEZ_XMR_FUNDING_WALLET`,
    /// `LEZ_XMR_FUNDING_WALLET_PASSWORD_FILE`).
    #[allow(dead_code)]
    pub async fn from_env() -> Result<Self> {
        Self::from_env_with_logins(None).await
    }

    /// As [`Self::from_env`], with the logins' directory `logins` when
    /// `LEZ_XMR_MONERO_LOGINS` names none (a devnet lane's `monero/`).
    pub async fn from_env_with_logins(logins: Option<PathBuf>) -> Result<Self> {
        match env::var("LEZ_XMR_EXAMPLE_MONERO")
            .unwrap_or_else(|_| "live".into())
            .as_str()
        {
            "off" => Ok(Self::Off),
            "live" => Ok(Self::Live(Box::new(LiveMonero::connect(logins).await?))),
            other => bail!("LEZ_XMR_EXAMPLE_MONERO is `live` or `off`, not `{other}`"),
        }
    }

    /// The genesis Stage A commits: monerod's, or a fixed one offline.
    pub fn genesis(&self) -> [u8; 32] {
        match self {
            Self::Live(live) => live.identity.genesis_hash(),
            Self::Off => [0x4d; 32],
        }
    }

    /// The tip the take reads, 0 offline.
    pub async fn tip_height(&self) -> Result<u64> {
        match self {
            Self::Live(live) => Ok(live.attestor.tip_height().await?),
            Self::Off => Ok(0),
        }
    }

    /// Mines until the funding wallet holds `needed` piconero unlocked and a
    /// margin for fees (regtest coinbase unlocks after 60 blocks).
    pub async fn ensure_funds(&self, needed: u64) -> Result<()> {
        let Self::Live(live) = self else {
            return Ok(());
        };
        for _ in 0..4 {
            live.effects.open_role_wallet().await?;
            live.effects.refresh_from_height(0).await?;
            let (_, _, unlocked) = live.effects.role_wallet_balance().await?;
            if unlocked > needed.saturating_add(1_000_000_000_000) {
                return Ok(());
            }
            for _ in 0..7 {
                live.effects
                    .mine_confirmations(&live.mining, live.funding_address)
                    .await?;
            }
        }
        bail!("the funding wallet has too little unlocked Monero after mining")
    }

    /// Leaves the funding wallet open in the wallet-rpc again.
    pub async fn finish(&self) -> Result<()> {
        if let Self::Live(live) = self {
            live.effects.open_role_wallet().await?;
        }
        Ok(())
    }

    async fn fund(&self, agreement: &XmrAgreementV1) -> Result<XmrMoneroFundingV1> {
        let Self::Live(live) = self else {
            return Ok(XmrMoneroFundingV1 {
                transaction: OFF.to_owned(),
                restore_height: 0,
            });
        };
        let restore_height = live.attestor.tip_height().await?;
        let funding = live
            .effects
            .fund_shared_exact_and_confirm(
                &live.mining,
                agreement.shared_address(),
                agreement.body().monero().amount_piconero(),
            )
            .await?;
        Ok(XmrMoneroFundingV1 {
            transaction: hex::encode(funding.transaction_id().0),
            restore_height,
        })
    }

    async fn verify(
        &self,
        agreement: &XmrAgreementV1,
        funding: &XmrMoneroFundingV1,
        view: MoneroPrivateViewKey,
    ) -> Result<()> {
        let Self::Live(live) = self else {
            ensure!(
                funding.transaction == OFF,
                "a live funding on an offline leg"
            );
            return Ok(());
        };
        let shared = agreement.shared_address();
        live.effects
            .restore_shared_view_only(
                shared,
                view,
                wallet_name(agreement, "taker-view", funding),
                WALLET_PASSWORD.into(),
                funding.restore_height,
            )
            .await?;
        live.effects
            .refresh_from_height(funding.restore_height)
            .await?;
        let verifier = MoneroOutputVerifier::new(live.identity, &live.daemon, &live.wallet)?;
        let mut transaction = [0_u8; 32];
        hex::decode_to_slice(&funding.transaction, &mut transaction)
            .context("the funding transaction id")?;
        let observed = verifier
            .verify(&ExpectedMoneroOutput::new(
                MoneroTransactionId(transaction),
                MoneroAddress::from_str(&shared.address_string())?,
                agreement.body().monero().amount_piconero(),
            )?)
            .await;
        live.effects.open_role_wallet().await?;
        observed.map(drop).map_err(|error| anyhow!("{error}"))
    }

    async fn sweep(
        &self,
        agreement: &XmrAgreementV1,
        funding: &XmrMoneroFundingV1,
        key: ReconstructedMoneroSpendKey,
        view: MoneroPrivateViewKey,
        attempt: u32,
    ) -> Result<String> {
        let Self::Live(live) = self else {
            bail!("the offline leg sweeps in ExampleChains");
        };
        let sweep = live
            .effects
            .restore_shared_and_sweep(
                &live.mining,
                agreement.shared_address(),
                key,
                view,
                sweep_wallet_name(agreement, funding, attempt),
                WALLET_PASSWORD.into(),
                funding.restore_height,
                agreement.body().monero().amount_piconero(),
                live.funding_address,
                live.funding_address,
            )
            .await?;
        live.effects.open_role_wallet().await?;
        Ok(format!(
            "tx {} received {} piconero (fee {}), mined to height {}",
            hex::encode(sweep.transaction_id().0),
            sweep.received_amount_piconero(),
            sweep.fee_piconero(),
            sweep.confirmation_tip_height()
        ))
    }

    /// The shared output's key image read with attempt `attempt`'s wallet,
    /// restored or reopened; a spend in the pool is mined (Regtest only).
    async fn reconcile(
        &self,
        agreement: &XmrAgreementV1,
        funding: &XmrMoneroFundingV1,
        key: ReconstructedMoneroSpendKey,
        view: MoneroPrivateViewKey,
        attempt: u32,
    ) -> Result<SweepReconciliation<String>> {
        let Self::Live(live) = self else {
            bail!("the offline leg reconciles in ExampleChains");
        };
        let reconciled = live
            .effects
            .reconcile_shared_sweep(
                agreement.shared_address(),
                key,
                view,
                sweep_wallet_name(agreement, funding, attempt),
                WALLET_PASSWORD.into(),
                funding.restore_height,
                agreement.body().monero().amount_piconero(),
            )
            .await;
        live.effects.open_role_wallet().await?;
        let reconciled = reconciled?;
        if reconciled == SweepReconciliation::SpendPending {
            live.effects
                .mine_confirmations(&live.mining, live.funding_address)
                .await?;
        }
        Ok(reconciled.map_spent(|sweep| {
            format!(
                "tx {} received {} piconero (fee {}), found on the chain",
                hex::encode(sweep.transaction_id().0),
                sweep.received_amount_piconero(),
                sweep.fee_piconero()
            )
        }))
    }
}

impl LiveMonero {
    async fn connect(logins: Option<PathBuf>) -> Result<Self> {
        let logins = env::var_os("LEZ_XMR_MONERO_LOGINS")
            .map(PathBuf::from)
            .or(logins)
            .unwrap_or_else(|| {
                Path::new(env!("CARGO_MANIFEST_DIR")).join("../../deploy/runtime/monero")
            });
        let endpoint =
            |variable: &str, default: &str, login: &str| -> Result<LoopbackRpcEndpoint> {
                let url = env::var(variable).unwrap_or_else(|_| default.into());
                let path = logins.join(login);
                let line = Zeroizing::new(fs::read_to_string(&path).with_context(|| {
                    format!("read {} (set LEZ_XMR_MONERO_LOGINS)", path.display())
                })?);
                let (user, password) = line
                    .trim()
                    .split_once(':')
                    .context("a login is user:password")?;
                Ok(LoopbackRpcEndpoint::new(&url, user, password)?)
            };
        let daemon = endpoint(
            "LEZ_XMR_MONEROD_URL",
            "http://127.0.0.1:18081/",
            "daemon.login",
        )?;
        let wallet = endpoint(
            "LEZ_XMR_FUNDING_WALLET_URL",
            "http://127.0.0.1:18083/",
            "funding.login",
        )?;
        let password = match env::var_os("LEZ_XMR_FUNDING_WALLET_PASSWORD_FILE") {
            Some(path) => Zeroizing::new(fs::read_to_string(path)?.trim().to_owned()),
            None => Zeroizing::new(String::new()),
        };
        let attestor = MoneroChainIdentityAttestor::new(MoneroNetwork::Regtest, &daemon)?;
        let identity = attestor.discover().await.with_context(|| {
            format!(
                "monerod at {} does not answer or is not regtest (start it with \
                 `LEZ_MONERO=1 bash scripts/up.sh`, or run with LEZ_XMR_EXAMPLE_MONERO=off)",
                daemon.base_url()
            )
        })?;
        let mining = MoneroRegtestMining::where_the_role_mines(identity, &daemon)
            .await?
            .context("this example's live leg runs on the devnet's regtest only")?;
        let effects = MoneroRegtestWalletEffects::new(&daemon, &wallet)?.with_role_wallet(
            env::var("LEZ_XMR_FUNDING_WALLET").unwrap_or_else(|_| "funding".into()),
            password.to_string(),
        )?;
        let funding_address = effects.primary_standard_address().await?;
        Ok(Self {
            daemon,
            wallet,
            effects,
            attestor,
            identity,
            funding_address,
            mining,
        })
    }
}

/// The shared wallet of sweep `attempt`: the first keeps the earlier name.
fn sweep_wallet_name(
    agreement: &XmrAgreementV1,
    funding: &XmrMoneroFundingV1,
    attempt: u32,
) -> String {
    if attempt <= 1 {
        wallet_name(agreement, "sweep", funding)
    } else {
        wallet_name(agreement, &format!("sweep{attempt}"), funding)
    }
}

fn wallet_name(agreement: &XmrAgreementV1, purpose: &str, funding: &XmrMoneroFundingV1) -> String {
    format!(
        "lez-wiring-{}-{purpose}-h{}",
        &hex::encode(agreement.body().swap_id())[..12],
        funding.restore_height
    )
}
