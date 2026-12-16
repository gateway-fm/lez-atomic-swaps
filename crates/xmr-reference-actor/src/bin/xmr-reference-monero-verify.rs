//! Sealed read-only observer for role-correct Monero settlement finality.

#![forbid(unsafe_code)]

use std::{
    fs::{self, File, OpenOptions},
    io::{Read as _, Write as _},
    os::unix::fs::{MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _},
    path::Path,
};

use anyhow::{Context as _, Result, bail, ensure};
use lez_bridge_protocol::RunId;
use lez_swap_store::XmrWorkflowStep;
use lez_xmr_monero_adapter::{
    ExpectedMoneroOutput, LoopbackRpcEndpoint, MoneroAddress, MoneroChainIdentity,
    MoneroEvidenceError, MoneroNetwork, MoneroOutputVerifier, MoneroRegtestMining,
    MoneroRegtestWalletEffects, MoneroTopologyVerifier, MoneroTransactionId, MoneroWalletRpcLock,
    REQUIRED_MONERO_CONFIRMATIONS, VerifiedMoneroOutputObservation,
};
use lez_xmr_swap_sdk::{
    MAX_XMR_ACTIVATION_WIRE_BYTES, MAX_XMR_AGREEMENT_WIRE_BYTES, MoneroAddressNetworkV1,
    MoneroPrivateViewKey, XmrActivatedAgreementV1, XmrAgreementV1,
};
use rustix::fs::{CWD, OFlags, RenameFlags, open, renameat_with};
#[cfg(target_os = "linux")]
use rustix::fs::{SealFlags, fcntl_get_seals};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use xmr_reference_actor::{
    ActorRole, XMR_EFFECT_DAEMON_PASSWORD_FD, XMR_EFFECT_DAEMON_USERNAME_FD,
    XMR_EFFECT_FUNDING_PASSWORD_FD, XMR_EFFECT_FUNDING_USERNAME_FD, XMR_EFFECT_PRIVATE_VIEW_KEY_FD,
    XMR_EFFECT_ROLE_PASSWORD_FD, XMR_EFFECT_ROLE_USERNAME_FD,
    XMR_EFFECT_SHARED_WALLET_FILE_PASSWORD_FD, XMR_EFFECT_STAGE_A_FD, XMR_EFFECT_STAGE_B_FD,
    XmrEffectChildModeV1, XmrEffectChildPlanV1, XmrRoleWalletRpcV1, load_xmr_effect_child_plan_fd,
    observe_maker_monero_funding,
};
use zeroize::Zeroizing;

const ABI: &str = "lez_xmr_monero_verify_v2";
const MAX_SECRET_BYTES: usize = 256;
const MAX_EVIDENCE_BYTES: u64 = 16 * 1024;

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RefundSubmissionEvidence {
    schema: String,
    role: String,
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

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct SubmissionPolicy {
    finality_observer_required: bool,
    automatic_submission_retry: bool,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ResourceUse {
    public_rpc_used: bool,
    faucet_used: bool,
}

#[derive(Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct RefundFinalityEvidence {
    schema: String,
    role: String,
    run_id: String,
    swap_id: String,
    agreement_commitment: String,
    activation_commitment: String,
    submission_sha256: String,
    sending_tool_plan_sha256: String,
    monero_genesis_hash: String,
    destination_address: String,
    received_amount_piconero: u64,
    transaction_id: String,
    containing_block_hash: String,
    containing_block_height: u64,
    confirmations: u64,
    stable_tip_hash: String,
    stable_tip_height: u64,
    required_confirmations: u64,
    peer_count: u64,
    daemon_version: String,
    target_wallet_version: u32,
    foreign_wallet_version: u32,
    network_scope: String,
    finality_observer_sent_transaction: bool,
    public_rpc_used: bool,
    faucet_used: bool,
}

struct ValidatedInputs {
    route: SettlementRoute,
    plan: XmrEffectChildPlanV1,
    agreement: XmrAgreementV1,
    daemon: LoopbackRpcEndpoint,
    role_wallet: LoopbackRpcEndpoint,
    foreign_wallet: LoopbackRpcEndpoint,
    submission: RefundSubmissionEvidence,
    submission_bytes: Vec<u8>,
    destination: MoneroAddress,
    transaction_id: MoneroTransactionId,
}

#[derive(Clone, Copy)]
enum SettlementRoute {
    Claim,
    Refund,
}

impl SettlementRoute {
    fn from_plan(plan: &XmrEffectChildPlanV1) -> Result<Self> {
        match (plan.role(), plan.step(), plan.executable_abi()) {
            (ActorRole::Taker, XmrWorkflowStep::SweepMoneroClaim, ABI) => Ok(Self::Claim),
            (ActorRole::Maker, XmrWorkflowStep::SweepMoneroRefund, ABI) => Ok(Self::Refund),
            _ => bail!("XMR effect child plan differs from the compiled Monero observer routes"),
        }
    }

    const fn step(self) -> XmrWorkflowStep {
        match self {
            Self::Claim => XmrWorkflowStep::SweepMoneroClaim,
            Self::Refund => XmrWorkflowStep::SweepMoneroRefund,
        }
    }

    const fn role(self) -> &'static str {
        match self {
            Self::Claim => "taker",
            Self::Refund => "maker",
        }
    }

    const fn submission_file(self) -> &'static str {
        match self {
            Self::Claim => "monero-claim-submission.json",
            Self::Refund => "monero-refund-submission.json",
        }
    }

    const fn final_file(self) -> &'static str {
        match self {
            Self::Claim => "monero-claim-finalized.json",
            Self::Refund => "monero-refund-finalized.json",
        }
    }

    const fn submission_schema(self) -> &'static str {
        match self {
            Self::Claim => "lez_v02_m7_monero_claim_submission_v1",
            Self::Refund => "lez_v02_m7_monero_refund_submission_v1",
        }
    }

    const fn final_schema(self) -> &'static str {
        match self {
            Self::Claim => "lez_v02_m7_monero_claim_finality_v1",
            Self::Refund => "lez_v02_m7_monero_refund_finality_v1",
        }
    }
}

#[tokio::main]
async fn main() {
    if let Err(error) = execute().await {
        eprintln!("M7 Monero settlement finality observer failed: {error:#}");
        std::process::exit(1);
    }
}

async fn execute() -> Result<()> {
    validate_args()?;
    reject_forbidden_invocation_secrets()?;
    let plan = load_xmr_effect_child_plan_fd().context("load Monero observer child plan")?;
    if (plan.role(), plan.step(), plan.executable_abi())
        == (ActorRole::Maker, XmrWorkflowStep::FundMonero, ABI)
    {
        return observe_funding(&plan).await;
    }
    let inputs = validate_inputs(plan)?;
    let identity = MoneroChainIdentity::new(
        monero_network(inputs.agreement.body().monero().network()),
        inputs.agreement.body().monero().genesis_hash(),
    )
    .context("Stage-A Monero chain identity is invalid")?;
    let expected = ExpectedMoneroOutput::new(
        inputs.transaction_id,
        inputs.destination,
        inputs.submission.received_amount_piconero,
    )
    .context("refund submission output terms are invalid")?;
    // With one wallet-rpc per role, the role wallet is opened under the
    // role's wallet-rpc lock and the topology has no foreign wallet.
    let one_wallet_rpc = inputs.plan.monero_role_wallet_file();
    let _lock = one_wallet_rpc
        .map(|(_, lock_file)| MoneroWalletRpcLock::acquire(lock_file))
        .transpose()
        .context("lock the role's Monero wallet-rpc")?;
    if let Some((role_wallet, _)) = one_wallet_rpc {
        MoneroRegtestWalletEffects::new(&inputs.daemon, &inputs.role_wallet)?
            .with_role_wallet(role_wallet.to_owned(), String::new())?
            .open_role_wallet()
            .await?;
    }
    let verifier = MoneroOutputVerifier::new(identity, &inputs.daemon, &inputs.role_wallet)
        .context("Maker refund observation boundary is invalid")?;
    let observation = match verifier.verify(&expected).await {
        Ok(observation) => observation,
        Err(error) if is_pending(&error) => {
            // A regtest duty, as for the Maker's funding: the sweep's tool
            // mines its confirmations right after the sweep (one wallet-rpc
            // per role), and nothing else mines; a sweep its tool left in the
            // pool or short of them (killed, or a failed mining call) is
            // mined here, to its destination as the tool would.
            let mining = if one_wallet_rpc.is_some() && error.awaits_confirmations() {
                MoneroRegtestMining::where_the_role_mines(identity, &inputs.daemon)
                    .await
                    .context("prove the Monero daemon's network")?
            } else {
                None
            };
            if let Some(mining) = mining {
                eprintln!(
                    "Monero {} sweep observer: the sweep is in the pool or short of its \
                     confirmations; mining them (regtest)",
                    inputs.route.role()
                );
                MoneroRegtestWalletEffects::new(&inputs.daemon, &inputs.role_wallet)?
                    .mine_confirmations(&mining, inputs.destination)
                    .await
                    .context("mine the unconfirmed sweep's confirmations")?;
            }
            write_pending(inputs.route);
            return Ok(());
        }
        Err(error) => return Err(error).context("settlement finality proof failed closed"),
    };
    let run_id = RunId::new(inputs.plan.run_id()).context("settlement run ID is invalid")?;
    let topology = if one_wallet_rpc.is_some() {
        MoneroTopologyVerifier::for_one_wallet_rpc(
            run_id,
            identity,
            &inputs.daemon,
            &inputs.role_wallet,
        )
    } else {
        MoneroTopologyVerifier::new(
            run_id,
            identity,
            &inputs.daemon,
            &inputs.role_wallet,
            &inputs.foreign_wallet,
        )
    }
    .context("construct settlement topology verifier")?
    .verify()
    .await
    .context("verify the authenticated settlement topology")?;
    topology
        .validate_observation(
            &RunId::new(inputs.plan.run_id()).context("settlement run ID is invalid")?,
            &observation,
        )
        .context("cross-bind settlement topology and output")?;
    let evidence_bytes = canonical_line(&final_evidence(&inputs, &observation, &topology))
        .context("encode refund finality evidence")?;
    persist_or_validate(
        &inputs.plan.evidence_root().join(inputs.route.final_file()),
        &evidence_bytes,
    )?;
    println!(
        "{{\"schema_version\":1,\"step\":\"{}\",\"state\":\"finalized\",\"effect_evidence_sha256\":\"{}\"}}",
        inputs.route.step().name(),
        hex::encode(Sha256::digest(&evidence_bytes))
    );
    Ok(())
}

fn validate_args() -> Result<()> {
    let args = std::env::args_os().collect::<Vec<_>>();
    ensure!(
        args.len() == 3
            && args[1] == "--xmr-workflow-step"
            && (args[2] == XmrWorkflowStep::SweepMoneroClaim.name()
                || args[2] == XmrWorkflowStep::SweepMoneroRefund.name()
                || args[2] == XmrWorkflowStep::FundMonero.name()),
        "Monero finality observer requires one parent-selected settlement step"
    );
    Ok(())
}

#[cfg(target_os = "linux")]
fn reject_forbidden_invocation_secrets() -> Result<()> {
    for (fd, label) in [(218, "private XMR share"), (219, "finalized LEZ signature")] {
        match fs::metadata(format!("/proc/self/fd/{fd}")) {
            Ok(_) => bail!("Monero finality observer received forbidden {label} FD"),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("inspect forbidden {label} FD"));
            }
        }
    }
    Ok(())
}

/// macOS: `/dev/fd/N` answers `EBADF` for a descriptor that is not open, the
/// one answer taken as absent (`xmr_effect_fd_present`).
#[cfg(target_os = "macos")]
fn reject_forbidden_invocation_secrets() -> Result<()> {
    for (fd, label) in [(218, "private XMR share"), (219, "finalized LEZ signature")] {
        if xmr_reference_actor::xmr_effect_fd_present(fd)
            .with_context(|| format!("inspect forbidden {label} FD"))?
        {
            bail!("Monero finality observer received forbidden {label} FD");
        }
    }
    Ok(())
}

/// The Maker's `FundMonero` observation: the recorded funding, or, after a
/// crash, the exact shared output found in the swap's view-only wallet.
async fn observe_funding(plan: &XmrEffectChildPlanV1) -> Result<()> {
    ensure!(
        plan.mode() == XmrEffectChildModeV1::Observe,
        "XMR effect child plan differs from the Monero funding observer route"
    );
    validate_evidence_root(plan.evidence_root())?;
    let agreement = XmrAgreementV1::from_wire(&read_sealed_fd(
        XMR_EFFECT_STAGE_A_FD,
        MAX_XMR_AGREEMENT_WIRE_BYTES,
        "Stage-A agreement",
    )?)
    .context("Stage-A agreement is invalid")?;
    ensure!(
        agreement.body().swap_id() == plan.swap_id()
            && agreement.agreement_commitment() == plan.agreement_commitment(),
        "Monero funding observer application identity changed"
    );
    let view_key = parse_view_key(&read_sealed_fd(
        XMR_EFFECT_PRIVATE_VIEW_KEY_FD,
        MAX_SECRET_BYTES,
        "Monero view key",
    )?)?;
    let rpc = XmrRoleWalletRpcV1::new(
        plan,
        endpoint_from_fds(
            plan.monero_daemon_url().as_str(),
            XMR_EFFECT_DAEMON_USERNAME_FD,
            XMR_EFFECT_DAEMON_PASSWORD_FD,
            "daemon",
        )?,
        endpoint_from_fds(
            plan.monero_role_wallet_url().as_str(),
            XMR_EFFECT_ROLE_USERNAME_FD,
            XMR_EFFECT_ROLE_PASSWORD_FD,
            "role wallet",
        )?,
    )?;
    let password = Zeroizing::new(
        String::from_utf8(read_sealed_fd(
            XMR_EFFECT_SHARED_WALLET_FILE_PASSWORD_FD,
            MAX_SECRET_BYTES,
            "shared-wallet file password",
        )?)
        .context("shared-wallet file password is not UTF-8")?,
    );
    let step = XmrWorkflowStep::FundMonero.name();
    match observe_maker_monero_funding(&rpc, plan, &agreement, view_key, password.trim_end())
        .await?
    {
        Some(digest) => println!(
            "{{\"schema_version\":1,\"step\":\"{step}\",\"state\":\"finalized\",\"effect_evidence_sha256\":\"{}\"}}",
            hex::encode(digest)
        ),
        None => println!("{{\"schema_version\":1,\"step\":\"{step}\",\"state\":\"pending\"}}"),
    }
    Ok(())
}

fn validate_inputs(plan: XmrEffectChildPlanV1) -> Result<ValidatedInputs> {
    let route = SettlementRoute::from_plan(&plan)?;
    ensure!(
        plan.mode() == XmrEffectChildModeV1::Observe,
        "XMR effect child plan differs from the selected Monero observer route"
    );
    validate_evidence_root(plan.evidence_root())?;
    let agreement = XmrAgreementV1::from_wire(&read_sealed_fd(
        XMR_EFFECT_STAGE_A_FD,
        MAX_XMR_AGREEMENT_WIRE_BYTES,
        "Stage-A agreement",
    )?)
    .context("Stage-A agreement is invalid")?;
    let view_key = parse_view_key(&read_sealed_fd(
        XMR_EFFECT_PRIVATE_VIEW_KEY_FD,
        MAX_SECRET_BYTES,
        "Monero view key",
    )?)?;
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
        "Monero observer application identity changed"
    );
    let daemon = endpoint_from_fds(
        plan.monero_daemon_url().as_str(),
        XMR_EFFECT_DAEMON_USERNAME_FD,
        XMR_EFFECT_DAEMON_PASSWORD_FD,
        "daemon",
    )?;
    let role_wallet = endpoint_from_fds(
        plan.monero_role_wallet_url().as_str(),
        XMR_EFFECT_ROLE_USERNAME_FD,
        XMR_EFFECT_ROLE_PASSWORD_FD,
        "role wallet",
    )?;
    let foreign_wallet = endpoint_from_fds(
        plan.monero_funding_wallet_url().as_str(),
        XMR_EFFECT_FUNDING_USERNAME_FD,
        XMR_EFFECT_FUNDING_PASSWORD_FD,
        "foreign wallet",
    )?;
    let (submission, submission_bytes) = read_canonical_private_json(
        &plan.evidence_root().join(route.submission_file()),
        "settlement submission evidence",
    )?;
    validate_submission(route, &plan, &agreement, &activation, &submission)?;
    let destination = parse_canonical_address(&submission.destination_address)?;
    let transaction_id = MoneroTransactionId(decode_nonzero_hex32(
        &submission.transaction_id,
        "refund transaction ID",
    )?);
    Ok(ValidatedInputs {
        route,
        plan,
        agreement,
        daemon,
        role_wallet,
        foreign_wallet,
        submission,
        submission_bytes,
        destination,
        transaction_id,
    })
}

fn validate_submission(
    route: SettlementRoute,
    plan: &XmrEffectChildPlanV1,
    agreement: &XmrAgreementV1,
    activation: &XmrActivatedAgreementV1,
    submission: &RefundSubmissionEvidence,
) -> Result<()> {
    ensure!(
        submission.schema == route.submission_schema()
            && submission.role == route.role()
            && submission.run_id == plan.run_id()
            && submission.swap_id == hex::encode(plan.swap_id())
            && submission.agreement_commitment == hex::encode(plan.agreement_commitment())
            && submission.activation_commitment == hex::encode(plan.activation_commitment())
            && submission.monero_genesis_hash
                == hex::encode(agreement.body().monero().genesis_hash())
            && submission.shared_address == agreement.shared_address().address_string()
            && submission.funded_amount_piconero == agreement.body().monero().amount_piconero()
            && submission.received_amount_piconero > 0
            && submission
                .received_amount_piconero
                .checked_add(submission.fee_piconero)
                == Some(submission.funded_amount_piconero)
            && submission.sending_tool_plan_sha256 == hex::encode(plan.sending_tool_plan_sha256())
            // `automatic_submission_retry` is true since the worker sends
            // again a sweep reconciled as unspent; earlier evidence says
            // false. Either names one transaction, which is what is observed.
            && submission.submission_policy.finality_observer_required
            && !submission.resources.public_rpc_used
            && !submission.resources.faucet_used
            && activation.activation_commitment() == plan.activation_commitment(),
        "settlement submission evidence differs from the sealed application and sending plan"
    );
    decode_nonzero_hex32(
        &submission.reconstructed_public_spend_key,
        "reconstructed public spend key",
    )?;
    // The sweeping tool's restore height for this agreement: 0 on Regtest,
    // on Stagenet the height before the funding cutoff
    // (`agreement_restore_height`); the output's block is checked against
    // it once observed.
    ensure!(
        match monero_network(agreement.body().monero().network()) {
            MoneroNetwork::Regtest => submission.restore_height == 0,
            MoneroNetwork::Stagenet => submission.restore_height > 0,
        },
        "settlement restore height changed"
    );
    Ok(())
}

fn final_evidence(
    inputs: &ValidatedInputs,
    observation: &VerifiedMoneroOutputObservation,
    topology: &lez_xmr_monero_adapter::VerifiedMoneroTopologyAttestation,
) -> RefundFinalityEvidence {
    RefundFinalityEvidence {
        schema: inputs.route.final_schema().to_owned(),
        role: inputs.route.role().to_owned(),
        run_id: inputs.plan.run_id().to_owned(),
        swap_id: hex::encode(inputs.plan.swap_id()),
        agreement_commitment: hex::encode(inputs.plan.agreement_commitment()),
        activation_commitment: hex::encode(inputs.plan.activation_commitment()),
        submission_sha256: hex::encode(Sha256::digest(&inputs.submission_bytes)),
        sending_tool_plan_sha256: hex::encode(inputs.plan.sending_tool_plan_sha256()),
        monero_genesis_hash: hex::encode(observation.genesis_hash()),
        destination_address: observation.destination().to_string(),
        received_amount_piconero: observation.amount_piconero(),
        transaction_id: hex::encode(observation.transaction_id().0),
        containing_block_hash: hex::encode(observation.containing_block_hash()),
        containing_block_height: observation.containing_block_height(),
        confirmations: observation.confirmations(),
        stable_tip_hash: hex::encode(observation.stable_tip_hash()),
        stable_tip_height: observation.stable_tip_height(),
        required_confirmations: REQUIRED_MONERO_CONFIRMATIONS,
        peer_count: topology.peer_count(),
        daemon_version: topology.daemon_version().to_owned(),
        target_wallet_version: topology.target_wallet_version(),
        foreign_wallet_version: topology.foreign_wallet_version(),
        network_scope: match observation.network() {
            MoneroNetwork::Regtest => "isolated_official_monero_regtest",
            MoneroNetwork::Stagenet => "public_monero_stagenet",
        }
        .to_owned(),
        finality_observer_sent_transaction: false,
        public_rpc_used: false,
        faucet_used: false,
    }
}

fn is_pending(error: &MoneroEvidenceError) -> bool {
    matches!(
        error,
        MoneroEvidenceError::MissingWalletTransfer
            | MoneroEvidenceError::WalletTransferInPool
            | MoneroEvidenceError::OutputNotUnlocked
            | MoneroEvidenceError::DaemonMissedTransaction
            | MoneroEvidenceError::DaemonTransactionInPool
            | MoneroEvidenceError::InsufficientConfirmations
            | MoneroEvidenceError::NonzeroUnlockDistance
    )
}

fn write_pending(route: SettlementRoute) {
    println!(
        "{{\"schema_version\":1,\"step\":\"{}\",\"state\":\"pending\"}}",
        route.step().name()
    );
}

fn monero_network(network: MoneroAddressNetworkV1) -> MoneroNetwork {
    match network {
        MoneroAddressNetworkV1::Regtest => MoneroNetwork::Regtest,
        MoneroAddressNetworkV1::Stagenet => MoneroNetwork::Stagenet,
    }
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
    while text.ends_with(['\n', '\r']) {
        text.pop();
    }
    ensure!(!text.is_empty(), "{label} is empty");
    Ok(text)
}

fn parse_view_key(bytes: &[u8]) -> Result<MoneroPrivateViewKey> {
    let mut text =
        Zeroizing::new(String::from_utf8(bytes.to_vec()).context("view key is not UTF-8")?);
    while text.ends_with(['\n', '\r']) {
        text.pop();
    }
    MoneroPrivateViewKey::from_monero_little_endian(decode_nonzero_hex32(&text, "Monero view key")?)
        .context("Monero view key is not a canonical scalar")
}

fn parse_canonical_address(value: &str) -> Result<MoneroAddress> {
    let address = value
        .parse::<MoneroAddress>()
        .context("refund destination address is invalid")?;
    ensure!(
        address.to_string() == value,
        "refund destination address is noncanonical"
    );
    Ok(address)
}

fn decode_nonzero_hex32(value: &str, label: &'static str) -> Result<[u8; 32]> {
    ensure!(
        value.len() == 64
            && value
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
        "{label} is not canonical lowercase hex"
    );
    let mut decoded = [0_u8; 32];
    hex::decode_to_slice(value, &mut decoded).with_context(|| format!("decode {label}"))?;
    ensure!(decoded != [0; 32], "{label} is zero");
    Ok(decoded)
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
    let metadata = fs::symlink_metadata(path).context("inspect settlement evidence root")?;
    ensure!(
        metadata.file_type().is_dir()
            && metadata.uid() == rustix::process::getuid().as_raw()
            && metadata.permissions().mode() & 0o7777 == 0o700,
        "settlement evidence root is unsafe"
    );
    Ok(())
}

fn read_canonical_private_json<T>(path: &Path, label: &'static str) -> Result<(T, Vec<u8>)>
where
    T: for<'de> Deserialize<'de> + Serialize,
{
    let fd = open(
        path,
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        rustix::fs::Mode::empty(),
    )
    .with_context(|| format!("open {label}"))?;
    let mut file = File::from(fd);
    let metadata = file
        .metadata()
        .with_context(|| format!("inspect {label}"))?;
    ensure!(
        metadata.file_type().is_file()
            && metadata.uid() == rustix::process::getuid().as_raw()
            && metadata.permissions().mode() & 0o7777 == 0o600
            && metadata.len() <= MAX_EVIDENCE_BYTES,
        "{label} is unsafe"
    );
    let mut bytes = Vec::new();
    std::io::Read::by_ref(&mut file)
        .take(MAX_EVIDENCE_BYTES + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("read {label}"))?;
    ensure!(
        bytes.len() as u64 == metadata.len(),
        "{label} changed or is oversized"
    );
    let value = serde_json::from_slice(&bytes).with_context(|| format!("{label} is malformed"))?;
    ensure!(canonical_line(&value)? == bytes, "{label} is noncanonical");
    Ok((value, bytes))
}

fn canonical_line(value: &impl Serialize) -> Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec(value).context("encode canonical JSON")?;
    bytes.push(b'\n');
    Ok(bytes)
}

fn persist_or_validate(path: &Path, bytes: &[u8]) -> Result<()> {
    if path.exists() {
        return validate_existing_evidence(path, bytes);
    }
    let parent = path
        .parent()
        .context("settlement finality evidence has no parent")?;
    let name = path
        .file_name()
        .and_then(|value| value.to_str())
        .context("settlement finality evidence name is invalid")?;
    let staging = parent.join(format!(".{name}.tmp-{}", std::process::id()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&staging)
        .context("reserve settlement finality staging evidence")?;
    file.write_all(bytes)
        .context("write settlement finality staging evidence")?;
    file.sync_all()
        .context("sync settlement finality staging evidence")?;
    drop(file);
    match renameat_with(CWD, &staging, CWD, path, RenameFlags::NOREPLACE) {
        Ok(()) => File::open(parent)
            .context("open settlement evidence directory")?
            .sync_all()
            .context("sync settlement evidence directory"),
        Err(rustix::io::Errno::EXIST) => {
            fs::remove_file(&staging).context("remove redundant finality staging evidence")?;
            validate_existing_evidence(path, bytes)
        }
        Err(error) => {
            let _ = fs::remove_file(&staging);
            Err(error).context("publish refund finality evidence atomically")
        }
    }
}

fn validate_existing_evidence(path: &Path, bytes: &[u8]) -> Result<()> {
    let (_existing, existing_bytes): (RefundFinalityEvidence, Vec<u8>) =
        read_canonical_private_json(path, "refund finality evidence")?;
    ensure!(existing_bytes == bytes, "durable finality evidence changed");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_nonfinal_observations_are_pending() {
        assert!(is_pending(&MoneroEvidenceError::MissingWalletTransfer));
        assert!(is_pending(&MoneroEvidenceError::WalletTransferInPool));
        assert!(is_pending(&MoneroEvidenceError::InsufficientConfirmations));
        assert!(!is_pending(&MoneroEvidenceError::AmountMismatch));
        assert!(!is_pending(&MoneroEvidenceError::DoubleSpendSeen));
        assert!(!is_pending(&MoneroEvidenceError::UnstableTip));
    }

    #[test]
    fn finality_evidence_publication_is_atomic_idempotent_and_immutable() {
        let root = tempfile::tempdir().expect("finality evidence root");
        let path = root.path().join("monero-refund-finalized.json");
        let evidence = RefundFinalityEvidence {
            schema: "lez_v02_m7_monero_refund_finality_v1".to_owned(),
            role: "maker".to_owned(),
            run_id: "m7-observer-publication".to_owned(),
            swap_id: "11".repeat(32),
            agreement_commitment: "22".repeat(32),
            activation_commitment: "33".repeat(32),
            submission_sha256: "44".repeat(32),
            sending_tool_plan_sha256: "55".repeat(32),
            monero_genesis_hash: "66".repeat(32),
            destination_address: "fixture-destination".to_owned(),
            received_amount_piconero: 7,
            transaction_id: "77".repeat(32),
            containing_block_hash: "88".repeat(32),
            containing_block_height: 9,
            confirmations: REQUIRED_MONERO_CONFIRMATIONS,
            stable_tip_hash: "99".repeat(32),
            stable_tip_height: 18,
            required_confirmations: REQUIRED_MONERO_CONFIRMATIONS,
            peer_count: 0,
            daemon_version: "0.18.5.1-release".to_owned(),
            target_wallet_version: 65_567,
            foreign_wallet_version: 65_567,
            network_scope: "isolated_official_monero_regtest".to_owned(),
            finality_observer_sent_transaction: false,
            public_rpc_used: false,
            faucet_used: false,
        };
        let bytes = canonical_line(&evidence).expect("canonical finality evidence");
        persist_or_validate(&path, &bytes).expect("publish finality evidence");
        assert_eq!(fs::read(&path).expect("published evidence"), bytes);
        persist_or_validate(&path, &bytes).expect("replay identical finality evidence");
        let mut changed = bytes.clone();
        changed[0] ^= 1;
        assert!(persist_or_validate(&path, &changed).is_err());
        assert_eq!(fs::read(&path).expect("immutable evidence"), bytes);
        assert!(
            fs::read_dir(root.path())
                .expect("read evidence root")
                .all(|entry| !entry
                    .expect("evidence entry")
                    .file_name()
                    .to_string_lossy()
                    .contains(".tmp-"))
        );
    }
}
