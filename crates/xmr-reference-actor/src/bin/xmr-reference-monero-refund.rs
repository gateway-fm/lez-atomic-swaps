//! Sealed no-argument role-correct Monero settlement-sweep worker.
//!
//! A sweep whose outcome is not known (a crash, or the wallet-rpc's answer
//! lost) is reconciled before anything is sent again, as the Taker Node's
//! claim sweep is: the shared wallet of the last attempt is restored or
//! reopened with the rebuilt key, and monerod says whether the shared
//! output's key image is spent in a block (that spend is the sweep: its
//! evidence is written and nothing is sent), in the pool (mined on Regtest,
//! else waited for by the next run) or not at all (sent again from a fresh
//! wallet file, at most `MAX_SHARED_SWEEP_RESENDS` times). The attempts are
//! kept in `monero-<route>-sweep-attempts.json` in the evidence root, so the
//! bound holds across the runs the Node drives again.

#![forbid(unsafe_code)]

// Only the Linux sealed-descriptor reader reads.
#[cfg_attr(target_os = "macos", allow(unused_imports))]
use std::io::Read as _;
use std::{
    fs::{self, File, OpenOptions},
    io::Write as _,
    os::unix::fs::{MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _},
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result, bail, ensure};
use lez_adaptor_role_runner::{
    Role, ValidatedSession, extract_verified_adaptor_secret, read_final_signature_packet_bytes,
};
use lez_bridge_adapter::XmrLezBridgeBindingV3;
use lez_bridge_protocol::{MessageContext, Participant, RequestId, RunId, RuntimeDescriptor};
use lez_swap_store::{AdaptorSessionPhase, SqliteAdaptorSessionJournal, XmrWorkflowStep};
use lez_xmr_monero_adapter::{
    InDoubtSweepDecision, LoopbackRpcEndpoint, MAX_SHARED_SWEEP_RESENDS, MoneroAddress,
    MoneroChainIdentityAttestor, MoneroRegtestMining, MoneroRegtestWalletEffects,
    MoneroWalletRpcLock, SubmittedMoneroSweep,
};
use lez_xmr_swap_sdk::{
    CrossCurveScalar, MAX_XMR_ACTIVATION_WIRE_BYTES, MAX_XMR_AGREEMENT_WIRE_BYTES,
    MoneroPrivateViewKey, ReconstructedMoneroSpendKey, XmrActivatedAgreementV1, XmrAgreementV1,
};
#[cfg(target_os = "linux")]
use rustix::fs::{SealFlags, fcntl_get_seals};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use xmr_reference_actor::{
    ActorRole, XMR_EFFECT_DAEMON_PASSWORD_FD, XMR_EFFECT_DAEMON_USERNAME_FD,
    XMR_EFFECT_FINALIZED_SIGNATURE_FD, XMR_EFFECT_PRIVATE_VIEW_KEY_FD,
    XMR_EFFECT_PRIVATE_XMR_SHARE_FD, XMR_EFFECT_ROLE_PASSWORD_FD, XMR_EFFECT_ROLE_USERNAME_FD,
    XMR_EFFECT_RUNTIME_FD, XMR_EFFECT_SHARED_PASSWORD_FD, XMR_EFFECT_SHARED_USERNAME_FD,
    XMR_EFFECT_SHARED_WALLET_FILE_PASSWORD_FD, XMR_EFFECT_STAGE_A_FD, XMR_EFFECT_STAGE_B_FD,
    XmrEffectChildModeV1, XmrEffectChildPlanV1, agreement_monero_identity,
    agreement_restore_height, load_xmr_effect_child_plan_fd,
};
use zeroize::{Zeroize as _, Zeroizing};

const CLAIM_ABI: &str = "lez_xmr_monero_claim_sweep_v2";
const REFUND_ABI: &str = "lez_xmr_monero_refund_sweep_v3";
const MAX_RUNTIME_BYTES: usize = 16 * 1024;
const MAX_SECRET_BYTES: usize = 256;
const MAX_FINAL_SIGNATURE_PACKET_BYTES: usize = 4 * 1024;
const MAX_ATTEMPTS_BYTES: u64 = 1024;
/// How often one run reconciles a spend it found in the pool after mining
/// its confirmations on Regtest.
const MAX_POOL_RECONCILIATIONS: u32 = 3;

struct ValidatedInputs {
    route: SettlementRoute,
    plan: XmrEffectChildPlanV1,
    agreement: XmrAgreementV1,
    view_key_bytes: Zeroizing<Vec<u8>>,
    spend_key: SpendKeySource,
    reconstructed_public_spend_key: [u8; 32],
    daemon: LoopbackRpcEndpoint,
    shared_wallet: LoopbackRpcEndpoint,
    role_wallet: LoopbackRpcEndpoint,
    wallet_password: Zeroizing<String>,
    evidence_path: PathBuf,
}

/// What rebuilds the shared spend key, once per wallet call: the key is
/// consumed by each, and a sweep in doubt needs it for the reconciliation
/// and again for a send.
enum SpendKeySource {
    /// Stage B's refund pre-signature, the tag-16 signature and the share:
    /// no adaptor journal.
    Refund {
        activation: Box<XmrActivatedAgreementV1>,
        share: Zeroizing<[u8; 32]>,
        signature: [u8; 64],
    },
    /// The claim presignature in the role's adaptor journal.
    Claim {
        session: Box<ValidatedSession>,
        share: Zeroizing<[u8; 32]>,
        signature: [u8; 64],
    },
}

impl ValidatedInputs {
    fn view_key(&self) -> Result<MoneroPrivateViewKey> {
        parse_view_key(&self.view_key_bytes)
    }

    fn spend_key(&self) -> Result<ReconstructedMoneroSpendKey> {
        match &self.spend_key {
            // The refund pre-signature is Stage B's own: the Taker's tag-16
            // signature completes it and reveals the Taker's share with no
            // adaptor journal, so a Maker whose journal is lost or unreadable
            // still sweeps its Monero back.
            SpendKeySource::Refund {
                activation,
                share,
                signature,
            } => activation
                .recover_refund_spend_key(
                    &self.agreement,
                    CrossCurveScalar::from_monero_little_endian(**share)?,
                    *signature,
                )
                .context("reconstruct role settlement spend key from Stage B and the refund"),
            SpendKeySource::Claim {
                session,
                share,
                signature,
            } => claim_key_from_journal(
                &self.plan,
                &self.agreement,
                session,
                CrossCurveScalar::from_monero_little_endian(**share)?,
                *signature,
            ),
        }
    }
}

#[derive(Debug, Serialize)]
struct SubmissionEvidence {
    schema: &'static str,
    role: &'static str,
    run_id: String,
    swap_id: String,
    agreement_commitment: String,
    activation_commitment: String,
    monero_genesis_hash: String,
    shared_address: String,
    reconstructed_public_spend_key: String,
    destination_address: String,
    funded_amount_piconero: u64,
    received_amount_piconero: u64,
    fee_piconero: u64,
    transaction_id: String,
    restore_height: u64,
    sending_tool_plan_sha256: String,
    #[serde(flatten)]
    submission_policy: SubmissionPolicy,
    #[serde(flatten)]
    resources: ResourceUse,
}

#[derive(Debug, Serialize)]
struct SubmissionPolicy {
    finality_observer_required: bool,
    automatic_submission_retry: bool,
}

#[derive(Debug, Serialize)]
struct ResourceUse {
    public_rpc_used: bool,
    faucet_used: bool,
}

#[derive(Clone, Copy)]
enum SettlementRoute {
    Claim,
    Refund,
}

impl SettlementRoute {
    fn from_plan(plan: &XmrEffectChildPlanV1) -> Result<Self> {
        match (plan.role(), plan.step(), plan.executable_abi()) {
            (ActorRole::Taker, XmrWorkflowStep::SweepMoneroClaim, CLAIM_ABI) => Ok(Self::Claim),
            (ActorRole::Maker, XmrWorkflowStep::SweepMoneroRefund, REFUND_ABI) => Ok(Self::Refund),
            _ => bail!("XMR effect child plan differs from the compiled Monero sweep routes"),
        }
    }

    const fn actor_role(self) -> ActorRole {
        match self {
            Self::Claim => ActorRole::Taker,
            Self::Refund => ActorRole::Maker,
        }
    }

    const fn participant(self) -> Participant {
        match self {
            Self::Claim => Participant::Taker,
            Self::Refund => Participant::Maker,
        }
    }

    const fn role_name(self) -> &'static str {
        match self {
            Self::Claim => "taker",
            Self::Refund => "maker",
        }
    }

    const fn schema(self) -> &'static str {
        match self {
            Self::Claim => "lez_v02_m7_monero_claim_submission_v1",
            Self::Refund => "lez_v02_m7_monero_refund_submission_v1",
        }
    }

    const fn evidence_file(self) -> &'static str {
        match self {
            Self::Claim => "monero-claim-submission.json",
            Self::Refund => "monero-refund-submission.json",
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Claim => "claim",
            Self::Refund => "refund",
        }
    }

    const fn attempts_file(self) -> &'static str {
        match self {
            Self::Claim => "monero-claim-sweep-attempts.json",
            Self::Refund => "monero-refund-sweep-attempts.json",
        }
    }
}

/// The sweeps this route started for the run, across its runs: how many
/// were sent (each from its own wallet file), how many of those were sends
/// again after an unspent reconciliation, and whether the last one's
/// outcome is unknown. Written before each send.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct SweepAttempts {
    attempts: u32,
    resends: u32,
    in_doubt: bool,
}

impl SweepAttempts {
    fn load(path: &Path) -> Result<Self> {
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::default());
            }
            Err(error) => return Err(error).context("read the sweep attempts"),
        };
        ensure!(
            bytes.len() as u64 <= MAX_ATTEMPTS_BYTES,
            "the sweep attempts record is oversized"
        );
        serde_json::from_slice(&bytes).context("the sweep attempts record is invalid")
    }

    /// Replaced atomically: a private file, synced, renamed, the directory
    /// synced.
    fn store(self, path: &Path) -> Result<()> {
        let staging = path.with_extension("json.new");
        let _ = fs::remove_file(&staging);
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&staging)
            .context("stage the sweep attempts")?;
        file.write_all(&serde_json::to_vec(&self)?)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&staging, path).context("replace the sweep attempts")?;
        if let Some(directory) = path.parent() {
            File::open(directory)?.sync_all()?;
        }
        Ok(())
    }
}

#[tokio::main]
async fn main() {
    if let Err(error) = execute().await {
        eprintln!("M7 Monero settlement worker failed: {error:#}");
        std::process::exit(1);
    }
}

async fn execute() -> Result<()> {
    ensure!(
        std::env::args_os().len() == 1,
        "Monero settlement worker accepts no arguments"
    );
    let inputs = validate_inputs()?;
    // With one wallet-rpc per role the whole sequence holds the role's
    // wallet-rpc lock, reads the destination from the role wallet, and mines
    // the sweep's confirmations itself once its evidence is durable.
    let one_wallet_rpc = inputs.plan.monero_role_wallet_file();
    let _lock = one_wallet_rpc
        .map(|(_, lock_file)| MoneroWalletRpcLock::acquire(lock_file))
        .transpose()
        .context("lock the role's Monero wallet-rpc")?;
    let mut destination_effects =
        MoneroRegtestWalletEffects::new(&inputs.daemon, &inputs.role_wallet)
            .context("role destination-wallet boundary is invalid")?;
    if let Some((role_wallet, _)) = one_wallet_rpc {
        destination_effects =
            destination_effects.with_role_wallet(role_wallet.to_owned(), String::new())?;
    }
    let destination = destination_effects
        .primary_standard_address()
        .await
        .context("role destination address is unavailable")?;
    let destination_address = destination.to_string();
    let mut evidence_file = reserve_evidence(&inputs.evidence_path)?;
    let identity = agreement_monero_identity(&inputs.agreement)?;
    // Regtest only: the sweep's tool mines its confirmations; on a public
    // network there is no mining capability and the observer waits.
    let mining = if one_wallet_rpc.is_some() {
        MoneroRegtestMining::where_the_role_mines(identity, &inputs.daemon)
            .await
            .context("prove the Monero daemon's network")?
    } else {
        None
    };
    ensure!(
        identity.network().admits_address(&destination),
        "the role wallet's address is not on the swap's Monero network"
    );
    let restore_height = agreement_restore_height(
        &inputs.agreement,
        &MoneroChainIdentityAttestor::new(identity.network(), &inputs.daemon)?,
    )
    .await?;
    let sweeper = MoneroRegtestWalletEffects::new(&inputs.daemon, &inputs.shared_wallet)
        .context("shared-wallet effect boundary is invalid")?;
    let sweep = sweep_reconciled(
        &inputs,
        &sweeper,
        mining.as_ref(),
        restore_height,
        destination,
    )
    .await?;
    let evidence = SubmissionEvidence {
        schema: inputs.route.schema(),
        role: inputs.route.role_name(),
        run_id: inputs.plan.run_id().to_owned(),
        swap_id: hex::encode(inputs.plan.swap_id()),
        agreement_commitment: hex::encode(inputs.plan.agreement_commitment()),
        activation_commitment: hex::encode(inputs.plan.activation_commitment()),
        monero_genesis_hash: hex::encode(inputs.agreement.body().monero().genesis_hash()),
        shared_address: inputs.agreement.shared_address().address_string(),
        reconstructed_public_spend_key: hex::encode(inputs.reconstructed_public_spend_key),
        destination_address,
        funded_amount_piconero: sweep.funded_amount_piconero(),
        received_amount_piconero: sweep.received_amount_piconero(),
        fee_piconero: sweep.fee_piconero(),
        transaction_id: hex::encode(sweep.transaction_id().0),
        restore_height,
        sending_tool_plan_sha256: hex::encode(inputs.plan.sending_tool_plan_sha256()),
        submission_policy: SubmissionPolicy {
            finality_observer_required: true,
            automatic_submission_retry: true,
        },
        resources: ResourceUse {
            public_rpc_used: false,
            faucet_used: false,
        },
    };
    write_evidence(&mut evidence_file, &evidence)?;
    if let Some(mining) = mining {
        sweeper
            .mine_confirmations(&mining, destination)
            .await
            .context("mine the settlement sweep's confirmations")?;
    }
    if one_wallet_rpc.is_some() {
        destination_effects.open_role_wallet().await?;
    }
    Ok(())
}

/// The run's sweep: one that an earlier send's unknown outcome left in
/// doubt is reconciled first (see the module's documentation); a sweep is
/// sent only once the shared output is proven unspent with nothing in the
/// pool, at most `MAX_SHARED_SWEEP_RESENDS` times again.
async fn sweep_reconciled(
    inputs: &ValidatedInputs,
    sweeper: &MoneroRegtestWalletEffects,
    mining: Option<&MoneroRegtestMining>,
    restore_height: u64,
    destination: MoneroAddress,
) -> Result<SubmittedMoneroSweep> {
    let attempts_path = inputs
        .plan
        .evidence_root()
        .join(inputs.route.attempts_file());
    let mut attempts = SweepAttempts::load(&attempts_path)?;
    let run_id = inputs.plan.run_id();
    let amount = inputs.agreement.body().monero().amount_piconero();
    let mut pool_reconciliations = 0;
    loop {
        if attempts.in_doubt {
            let reconciled = sweeper
                .reconcile_shared_sweep(
                    inputs.agreement.shared_address(),
                    inputs.spend_key()?,
                    inputs.view_key()?,
                    wallet_filename(run_id, attempts.attempts.max(1)),
                    inputs.wallet_password.to_string(),
                    restore_height,
                    amount,
                )
                .await
                .context("reconcile the sweep in doubt; nothing was sent")?;
            match reconciled.decide(attempts.resends) {
                InDoubtSweepDecision::Record(sweep) => return Ok(sweep),
                InDoubtSweepDecision::Wait => {
                    let Some(mining) =
                        mining.filter(|_| pool_reconciliations < MAX_POOL_RECONCILIATIONS)
                    else {
                        bail!(
                            "a sweep of the shared output is in the pool: nothing is sent; \
                             the next run records it once it is mined"
                        );
                    };
                    pool_reconciliations += 1;
                    sweeper
                        .mine_confirmations(mining, destination)
                        .await
                        .context("mine the pending sweep")?;
                    continue;
                }
                InDoubtSweepDecision::OutputNotFound => bail!(
                    "the sweep in doubt: the shared wallet holds no confirmed output of the \
                     swap's amount (a daemon behind, or a restore height above the funding); \
                     nothing was sent"
                ),
                InDoubtSweepDecision::ResendLimitReached => bail!(
                    "the sweep in doubt was sent again {MAX_SHARED_SWEEP_RESENDS} times and the \
                     shared output is still unspent: nothing more is sent; recover the Monero by \
                     hand (docs/sdk-lez-xmr.md, \"Recovering the Monero\")"
                ),
                InDoubtSweepDecision::Resend => attempts.resends += 1,
            }
        }
        // Recorded before the send: a send that may have gone out is
        // reconciled, never repeated blind. Each send restores a fresh
        // wallet file, so none with a failed transaction is reused.
        attempts.attempts += 1;
        attempts.in_doubt = true;
        attempts.store(&attempts_path)?;
        match sweeper
            .restore_shared_and_sweep_once(
                inputs.agreement.shared_address(),
                inputs.spend_key()?,
                inputs.view_key()?,
                wallet_filename(run_id, attempts.attempts),
                inputs.wallet_password.to_string(),
                restore_height,
                amount,
                destination,
            )
            .await
        {
            Ok(sweep) => return Ok(sweep),
            Err(error) if error.sweep_not_sent() => {
                attempts.in_doubt = false;
                attempts.store(&attempts_path)?;
                return Err(anyhow::Error::new(error)
                    .context("official reconstructed-wallet settlement sweep sent nothing"));
            }
            // It may have gone out: reconciled at once.
            Err(error) => eprintln!(
                "the settlement sweep's outcome is unknown ({error}); reconciling it by the \
                 shared output's key image"
            ),
        }
    }
}

#[allow(clippy::too_many_lines)]
fn validate_inputs() -> Result<ValidatedInputs> {
    let plan = load_xmr_effect_child_plan_fd().context("load Monero sweep child plan")?;
    let route = SettlementRoute::from_plan(&plan)?;
    ensure!(
        plan.role() == route.actor_role() && plan.mode() == XmrEffectChildModeV1::Invoke,
        "XMR effect child plan differs from the selected Monero sweep route"
    );
    validate_evidence_root(plan.evidence_root())?;
    let runtime: RuntimeDescriptor = serde_json::from_slice(&read_sealed_fd(
        XMR_EFFECT_RUNTIME_FD,
        MAX_RUNTIME_BYTES,
        "role runtime",
    )?)
    .context("role runtime JSON is invalid")?;
    ensure!(
        runtime.sidecar_role == route.participant(),
        "Monero sweep requires the role-correct runtime"
    );
    let agreement = XmrAgreementV1::from_wire(&read_sealed_fd(
        XMR_EFFECT_STAGE_A_FD,
        MAX_XMR_AGREEMENT_WIRE_BYTES,
        "Stage-A agreement",
    )?)
    .context("Stage-A agreement is invalid")?;
    let view_key_bytes = Zeroizing::new(read_sealed_fd(
        XMR_EFFECT_PRIVATE_VIEW_KEY_FD,
        MAX_SECRET_BYTES,
        "Monero view key",
    )?);
    let view_key = parse_view_key(&view_key_bytes)?;
    let activation = XmrActivatedAgreementV1::from_wire(
        &agreement,
        &read_sealed_fd(
            XMR_EFFECT_STAGE_B_FD,
            MAX_XMR_ACTIVATION_WIRE_BYTES,
            "Stage-B activation",
        )?,
        &view_key,
    )
    .context("Stage-B activation is invalid")?;
    ensure!(
        agreement.body().swap_id() == plan.swap_id()
            && agreement.agreement_commitment() == plan.agreement_commitment()
            && activation.activation_commitment() == plan.activation_commitment(),
        "Monero sweep effect-child application identity changed"
    );
    validate_runtime_binding(&plan, &agreement, &activation, &runtime)?;

    let session_context = match route {
        SettlementRoute::Claim => agreement.claim_session_descriptor().context(),
        SettlementRoute::Refund => agreement.refund_session_descriptor().context(),
    }
    .context("settlement session descriptor is invalid")?;
    let session = ValidatedSession::from_untweaked_context(session_context)
        .context("settlement session is invalid")?;
    let final_signature_packet = read_sealed_fd(
        XMR_EFFECT_FINALIZED_SIGNATURE_FD,
        MAX_FINAL_SIGNATURE_PACKET_BYTES,
        "finalized settlement signature",
    )?;
    let final_signature = read_final_signature_packet_bytes(&final_signature_packet, &session)
        .context("finalized settlement signature packet is invalid")?;
    let share_bytes = Zeroizing::new(read_sealed_fd(
        XMR_EFFECT_PRIVATE_XMR_SHARE_FD,
        32,
        "role private XMR share",
    )?);
    let share: Zeroizing<[u8; 32]> = Zeroizing::new(
        share_bytes
            .as_slice()
            .try_into()
            .map_err(|_| anyhow::anyhow!("role private XMR share has the wrong length"))?,
    );
    CrossCurveScalar::from_monero_little_endian(*share)
        .context("role private XMR share is invalid")?;
    let spend_key = match route {
        SettlementRoute::Refund => SpendKeySource::Refund {
            activation: Box::new(activation),
            share,
            signature: final_signature,
        },
        SettlementRoute::Claim => SpendKeySource::Claim {
            session: Box::new(session),
            share,
            signature: final_signature,
        },
    };

    let daemon = endpoint_from_fds(
        plan.monero_daemon_url().as_str(),
        XMR_EFFECT_DAEMON_USERNAME_FD,
        XMR_EFFECT_DAEMON_PASSWORD_FD,
        "daemon",
    )?;
    let shared_wallet = endpoint_from_fds(
        plan.monero_shared_wallet_url().as_str(),
        XMR_EFFECT_SHARED_USERNAME_FD,
        XMR_EFFECT_SHARED_PASSWORD_FD,
        "shared wallet",
    )?;
    let role_wallet = endpoint_from_fds(
        plan.monero_role_wallet_url().as_str(),
        XMR_EFFECT_ROLE_USERNAME_FD,
        XMR_EFFECT_ROLE_PASSWORD_FD,
        "role wallet",
    )?;
    let wallet_password = read_secret_text_fd(
        XMR_EFFECT_SHARED_WALLET_FILE_PASSWORD_FD,
        "shared-wallet file password",
    )?;
    let evidence_path = plan.evidence_root().join(route.evidence_file());
    let mut inputs = ValidatedInputs {
        route,
        plan,
        agreement,
        view_key_bytes,
        spend_key,
        reconstructed_public_spend_key: [0; 32],
        daemon,
        shared_wallet,
        role_wallet,
        wallet_password,
        evidence_path,
    };
    // Rebuilt once here, so that a share, signature or journal that does not
    // open the shared address fails before any RPC.
    inputs.reconstructed_public_spend_key = inputs.spend_key()?.public_key();
    Ok(inputs)
}

/// The claim route's key from the role's adaptor journal, which holds the
/// claim presignature the Maker's signature completes.
fn claim_key_from_journal(
    plan: &XmrEffectChildPlanV1,
    agreement: &XmrAgreementV1,
    session: &ValidatedSession,
    retained_share: CrossCurveScalar,
    final_signature: [u8; 64],
) -> Result<ReconstructedMoneroSpendKey> {
    let identity = session.identity(Role::Taker);
    let journal = SqliteAdaptorSessionJournal::open_existing(plan.adaptor_journal())
        .context("open locked role adaptor journal")?;
    let snapshot = journal
        .load(identity.session_id())
        .context("load durable settlement session")?
        .context("durable settlement session is absent")?;
    ensure!(
        snapshot.identity() == &identity
            && snapshot.phase() == AdaptorSessionPhase::PresignatureVerified
            && snapshot.presignature().is_some(),
        "durable settlement session differs from Stage B or is incomplete"
    );
    let extracted = extract_verified_adaptor_secret(
        plan.adaptor_journal(),
        session,
        Role::Taker,
        final_signature,
    )
    .context("extract adaptor scalar from durable settlement transcript")?;
    ReconstructedMoneroSpendKey::reconstruct(
        agreement.shared_address(),
        agreement.maker_proof(),
        retained_share,
        extracted.into_big_endian_bytes(),
    )
    .context("reconstruct role settlement spend key")
}

fn validate_runtime_binding(
    plan: &XmrEffectChildPlanV1,
    agreement: &XmrAgreementV1,
    activation: &XmrActivatedAgreementV1,
    runtime: &RuntimeDescriptor,
) -> Result<()> {
    let binding =
        XmrLezBridgeBindingV3::new(agreement, activation).context("Stage-B binding is invalid")?;
    let digest = Sha256::digest(plan.run_id().as_bytes());
    let route = SettlementRoute::from_plan(plan)?;
    let request_id = RequestId::new(format!(
        "m7-{}-{}",
        route.label(),
        hex::encode(&digest[..12])
    ))
    .context("settlement runtime request ID is invalid")?;
    let run_id = RunId::new(plan.run_id().to_owned()).context("run ID is invalid")?;
    binding
        .terms()
        .validate_runtime_binding(
            &MessageContext::new(run_id, request_id, route.participant()),
            runtime,
        )
        .context("role runtime is not bound by Stage B")
}

fn endpoint_from_fds(
    url: &str,
    username_fd: i32,
    password_fd: i32,
    label: &'static str,
) -> Result<LoopbackRpcEndpoint> {
    let username = read_secret_text_fd(username_fd, label)?;
    let password = read_secret_text_fd(password_fd, label)?;
    LoopbackRpcEndpoint::new(url, username.as_str(), password.as_str())
        .with_context(|| format!("{label} RPC authority is invalid"))
}

fn read_secret_text_fd(fd: i32, label: &'static str) -> Result<Zeroizing<String>> {
    let bytes = Zeroizing::new(read_sealed_fd(fd, MAX_SECRET_BYTES, label)?);
    let mut text = Zeroizing::new(
        String::from_utf8(bytes.to_vec()).with_context(|| format!("{label} is not UTF-8"))?,
    );
    if text.ends_with("\r\n") {
        let content_len = text.len() - 2;
        text.truncate(content_len);
    } else if text.ends_with('\n') {
        text.pop();
    }
    ensure!(!text.is_empty(), "{label} is empty");
    Ok(text)
}

fn parse_view_key(bytes: &[u8]) -> Result<MoneroPrivateViewKey> {
    let mut text =
        Zeroizing::new(String::from_utf8(bytes.to_vec()).context("Monero view key is not UTF-8")?);
    while text.ends_with(['\n', '\r']) {
        text.pop();
    }
    ensure!(
        text.len() == 64
            && text
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
        "Monero view key is not exact lowercase hex"
    );
    let mut scalar = Zeroizing::new([0_u8; 32]);
    hex::decode_to_slice(text.as_bytes(), scalar.as_mut()).context("decode Monero view key")?;
    text.zeroize();
    MoneroPrivateViewKey::from_monero_little_endian(*scalar)
        .context("Monero view key is not a canonical scalar")
}

#[cfg(target_os = "linux")]
fn read_sealed_fd(fd: i32, maximum: usize, label: &'static str) -> Result<Vec<u8>> {
    let mut file =
        File::open(format!("/proc/self/fd/{fd}")).with_context(|| format!("open {label} FD"))?;
    let metadata = file
        .metadata()
        .with_context(|| format!("inspect {label} FD"))?;
    let required = SealFlags::SEAL | SealFlags::SHRINK | SealFlags::GROW | SealFlags::WRITE;
    ensure!(
        metadata.file_type().is_file()
            && metadata.permissions().mode() & 0o7777 == 0o400
            && fcntl_get_seals(&file)
                .with_context(|| format!("inspect {label} seals"))?
                .contains(required),
        "{label} FD is unsafe"
    );
    let mut bytes = Vec::new();
    std::io::Read::by_ref(&mut file)
        .take(u64::try_from(maximum).unwrap_or(u64::MAX) + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("read {label} FD"))?;
    ensure!(
        bytes.len() <= maximum && metadata.len() == u64::try_from(bytes.len()).unwrap_or(u64::MAX),
        "{label} FD is oversized or changed"
    );
    Ok(bytes)
}

/// macOS: the input arrives as an unlinked owner-private copy on a read-only
/// descriptor, not a sealed memfd (`read_xmr_effect_input_fd` says what that
/// keeps and loses).
#[cfg(target_os = "macos")]
fn read_sealed_fd(fd: i32, maximum: usize, label: &'static str) -> Result<Vec<u8>> {
    xmr_reference_actor::read_xmr_effect_input_fd(fd, maximum, label)
}

fn validate_evidence_root(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path).context("inspect refund evidence root")?;
    ensure!(
        metadata.file_type().is_dir()
            && metadata.uid() == rustix::process::getuid().as_raw()
            && metadata.permissions().mode() & 0o7777 == 0o700,
        "refund evidence root is unsafe"
    );
    Ok(())
}

fn reserve_evidence(path: &Path) -> Result<File> {
    if fs::symlink_metadata(path).is_ok() {
        bail!("refund evidence destination already exists");
    }
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .context("reserve refund submission evidence")
}

fn write_evidence(file: &mut File, evidence: &SubmissionEvidence) -> Result<()> {
    let mut bytes = serde_json::to_vec(evidence).context("encode refund submission evidence")?;
    bytes.push(b'\n');
    file.write_all(&bytes)
        .context("write refund submission evidence")?;
    file.sync_all().context("sync refund submission evidence")
}

/// The shared wallet file of the run's `attempt`th send: the first keeps the
/// name earlier versions used.
fn wallet_filename(run_id: &str, attempt: u32) -> String {
    let digest = Sha256::digest(run_id.as_bytes());
    let name = format!("m7_refund_{}", hex::encode(&digest[..12]));
    if attempt <= 1 {
        name
    } else {
        format!("{name}_{attempt}")
    }
}
