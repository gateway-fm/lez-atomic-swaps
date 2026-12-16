//! Sealed read-only observer for Taker Tag14 finality.

#![forbid(unsafe_code)]

use std::{
    fs::{self, File, OpenOptions},
    io::{Read as _, Write as _},
    os::unix::fs::{MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _},
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context as _, Result, ensure};
use lez_bridge_adapter::XmrLezBridgeBindingV3;
use lez_bridge_client::{BridgeClient, BridgeClientConfig, SidecarCapability};
use lez_bridge_protocol::{
    ClassifyFinalizedNativeXmrEffectV3Request, ClassifyFinalizedNativeXmrEffectV3Result,
    DiscoveryWindow, FinalizedNativeXmrScanOutcomeV3, FinalizedNativeXmrTransactionTargetV3,
    MAX_DISCOVERY_BLOCKS, MessageContext, ObserveFinalizedClockRequest, Participant,
    PreparedTransaction, RequestId, RunId, RuntimeDescriptor, XmrNativeEffectV3,
};
use lez_swap_store::XmrWorkflowStep;
use lez_xmr_swap_sdk::{
    MAX_XMR_ACTIVATION_WIRE_BYTES, MAX_XMR_AGREEMENT_WIRE_BYTES, MoneroPrivateViewKey,
    XmrActivatedAgreementV1, XmrAgreementV1,
};
use rustix::fs::{CWD, OFlags, RenameFlags, open, renameat_with};
#[cfg(target_os = "linux")]
use rustix::fs::{SealFlags, fcntl_get_seals};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use xmr_reference_actor::{
    ActorRole, XMR_EFFECT_CAPABILITY_FD, XMR_EFFECT_PRIVATE_VIEW_KEY_FD, XMR_EFFECT_RUNTIME_FD,
    XMR_EFFECT_STAGE_A_FD, XMR_EFFECT_STAGE_B_FD, XMR_EFFECT_TAG14_EXACT_TRANSACTION_FD,
    XmrEffectChildModeV1, load_xmr_effect_child_plan_fd,
};
use zeroize::{Zeroize as _, Zeroizing};

const ABI: &str = "lez_xmr_finalized_classifier_v1";
const ACTIVATION_FILE: &str = "taker-claim-activation.json";
const FINAL_EVIDENCE_FILE: &str = "tag14-finalized.json";
const MAX_SECRET_BYTES: usize = 256;
const MAX_CAPABILITY_FILE_BYTES: usize = 130;
const MAX_RUNTIME_BYTES: usize = 16 * 1024;
const MAX_EVIDENCE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_SCAN_BLOCKS: u32 = 16;
const MAX_SCAN_PAGES: u32 = MAX_DISCOVERY_BLOCKS / MAX_SCAN_BLOCKS;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ActivationEvidenceV1 {
    schema: String,
    role: String,
    run_id: String,
    monero_run_id: String,
    swap_id: String,
    selected_branch: String,
    tag13_evidence_sha256: String,
    initialization_effect_evidence_sha256: String,
    initialization_tool_plan_identity_sha256: String,
    funding_effect_evidence_sha256: String,
    funding_tool_plan_identity_sha256: String,
    monero_funding_evidence_sha256: String,
    monero_funding_receipt_sha256: String,
    tag14_scan_start_height: u64,
    prepared_step: String,
    private_material_disclosed: bool,
}

#[tokio::main]
async fn main() {
    if let Err(error) = execute().await {
        eprintln!("M7 finalized Tag14 observation failed: {error:#}");
        std::process::exit(1);
    }
}

#[allow(
    clippy::too_many_lines,
    reason = "one visible observer boundary validates every sealed authority before RPC"
)]
async fn execute() -> Result<()> {
    validate_args()?;
    let plan = load_xmr_effect_child_plan_fd().context("load Tag14 observer child plan")?;
    ensure!(
        plan.role() == ActorRole::Taker
            && plan.mode() == XmrEffectChildModeV1::Observe
            && plan.step() == XmrWorkflowStep::AuthorizeLezTag14
            && plan.executable_abi() == ABI,
        "XMR effect child plan differs from the compiled Tag14 observer route"
    );
    validate_evidence_root(plan.evidence_root())?;
    let runtime: RuntimeDescriptor = serde_json::from_slice(&read_sealed_fd(
        XMR_EFFECT_RUNTIME_FD,
        MAX_RUNTIME_BYTES,
        "Taker runtime",
    )?)
    .context("Taker runtime is invalid")?;
    ensure!(
        runtime.sidecar_role == Participant::Taker,
        "Tag14 observer runtime has the wrong role"
    );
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
        "Tag14 observer application identity changed"
    );
    let binding = XmrLezBridgeBindingV3::new(&agreement, &activation)
        .context("derive Tag14 observer terms")?;
    let activation_path = plan.evidence_root().join(ACTIVATION_FILE);
    let activation_evidence: ActivationEvidenceV1 =
        read_canonical_private_json(&activation_path, "Taker claim activation evidence")?;
    ensure!(
        activation_evidence.schema == "lez_v02_m7_taker_claim_activation_v1"
            && activation_evidence.role == "taker"
            && activation_evidence.run_id == plan.run_id()
            && activation_evidence.swap_id == hex::encode(plan.swap_id())
            && activation_evidence.selected_branch == "claim"
            && activation_evidence.prepared_step == XmrWorkflowStep::AuthorizeLezTag14.name()
            && !activation_evidence.private_material_disclosed,
        "Tag14 observer activation evidence differs from the exact plan"
    );
    let run_id = RunId::new(plan.run_id().to_owned()).context("invalid Tag14 observer run ID")?;
    let observation_nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .context("system clock predates the Unix epoch")?
        .as_nanos();
    let capability = read_sidecar_capability_fd(XMR_EFFECT_CAPABILITY_FD)?;
    let client = BridgeClient::connect(BridgeClientConfig::new(
        plan.lez_sidecar_url().as_str(),
        capability,
        run_id.clone(),
        runtime.clone(),
        REQUEST_TIMEOUT,
    ))
    .context("authenticated Taker sidecar client is unavailable")?;
    let exact_transaction_bytes = read_sealed_fd(
        XMR_EFFECT_TAG14_EXACT_TRANSACTION_FD,
        usize::try_from(MAX_EVIDENCE_BYTES).unwrap_or(usize::MAX),
        "exact Tag14 transaction",
    )?;
    let exact_transaction: PreparedTransaction = serde_json::from_slice(&exact_transaction_bytes)
        .context("exact Tag14 transaction is invalid")?;
    ensure!(
        serde_json::to_vec(&exact_transaction).context("re-encode exact Tag14 transaction")?
            == exact_transaction_bytes,
        "exact Tag14 transaction is not canonical JSON"
    );
    let mut scan_start_height = activation_evidence.tag14_scan_start_height;
    let mut finalized_result = None;
    for page_index in 0..MAX_SCAN_PAGES {
        let clock_request_id = RequestId::new(format!(
            "m7-tag14-clock-{observation_nonce}-{}-{page_index}",
            std::process::id()
        ))
        .context("invalid Tag14 clock request ID")?;
        let clock_context =
            MessageContext::new(run_id.clone(), clock_request_id, Participant::Taker);
        let finalized_clock = client
            .observe_finalized_clock(ObserveFinalizedClockRequest::new(
                clock_context,
                runtime.clone(),
            ))
            .await
            .context("typed finalized Tag14 clock observation failed")?
            .clock;
        let Some(page_blocks) = scan_page_blocks(scan_start_height, finalized_clock.height)? else {
            break;
        };
        let request_id = RequestId::new(format!(
            "m7-tag14-observe-{observation_nonce}-{}-{page_index}",
            std::process::id()
        ))
        .context("invalid Tag14 observer request ID")?;
        let context = MessageContext::new(run_id.clone(), request_id, Participant::Taker);
        binding
            .terms()
            .validate_runtime_binding(&context, &runtime)
            .context("Tag14 terms do not bind the selected Taker runtime")?;
        let window = DiscoveryWindow::new(scan_start_height, page_blocks)
            .context("invalid Tag14 finalized scan window")?;
        let result = client
            .classify_finalized_native_xmr_effect_v3(
                ClassifyFinalizedNativeXmrEffectV3Request::new(
                    context,
                    runtime.clone(),
                    binding.terms(),
                    XmrNativeEffectV3::AuthorizeClaim,
                    FinalizedNativeXmrTransactionTargetV3::exact(exact_transaction.clone()),
                    window,
                ),
            )
            .await
            .context("typed finalized Tag14 classification failed")?;
        refuse_reverted(&result.outcome)?;
        match &result.outcome {
            FinalizedNativeXmrScanOutcomeV3::Found { .. } => {
                finalized_result = Some(result);
                break;
            }
            FinalizedNativeXmrScanOutcomeV3::Absent {
                finalized_clock,
                scanned_window,
            }
            | FinalizedNativeXmrScanOutcomeV3::Uncertain {
                finalized_clock,
                scanned_window,
            } => {
                ensure!(
                    scanned_window.start_height() == scan_start_height
                        && scanned_window.max_blocks() == page_blocks,
                    "Tag14 classifier returned a different scan page"
                );
                let Some(next_height) =
                    next_scan_start_height(scan_start_height, page_blocks, finalized_clock.height)?
                else {
                    break;
                };
                scan_start_height = next_height;
            }
            FinalizedNativeXmrScanOutcomeV3::Unavailable { .. } => break,
            // Included and reverted: the exact bytes are spent and are never
            // resent, so the authorization can no longer finalize.
            FinalizedNativeXmrScanOutcomeV3::Reverted { .. } => {
                unreachable!("refused before the match")
            }
        }
    }
    let Some(result) = finalized_result else {
        println!("{{\"schema_version\":1,\"step\":\"authorize_lez_tag14\",\"state\":\"pending\"}}");
        return Ok(());
    };
    let evidence_bytes = canonical_line(&result).context("encode finalized Tag14 evidence")?;
    persist_or_validate(
        &plan.evidence_root().join(FINAL_EVIDENCE_FILE),
        &evidence_bytes,
    )?;
    println!(
        "{{\"schema_version\":1,\"step\":\"authorize_lez_tag14\",\"state\":\"finalized\",\"effect_evidence_sha256\":\"{}\"}}",
        hex::encode(Sha256::digest(&evidence_bytes))
    );
    Ok(())
}

fn scan_page_blocks(start_height: u64, finalized_height: u64) -> Result<Option<u32>> {
    if finalized_height < start_height {
        return Ok(None);
    }
    let available = finalized_height
        .checked_sub(start_height)
        .and_then(|distance| distance.checked_add(1))
        .context("Tag14 finalized tail length overflow")?;
    Ok(Some(u32::try_from(
        available.min(u64::from(MAX_SCAN_BLOCKS)),
    )?))
}

fn next_scan_start_height(
    start_height: u64,
    page_blocks: u32,
    finalized_height: u64,
) -> Result<Option<u64>> {
    ensure!(page_blocks > 0, "Tag14 scan page is empty");
    let page_end = start_height
        .checked_add(u64::from(page_blocks - 1))
        .context("Tag14 scan page height overflow")?;
    if finalized_height < page_end {
        return Ok(None);
    }
    Ok(Some(
        page_end
            .checked_add(1)
            .context("Tag14 next scan page height overflow")?,
    ))
}

fn validate_args() -> Result<()> {
    let args = std::env::args_os().collect::<Vec<_>>();
    ensure!(
        args.len() == 3
            && args[1] == "--xmr-workflow-step"
            && args[2] == XmrWorkflowStep::AuthorizeLezTag14.name(),
        "finalized classifier requires the parent-selected Tag14 step"
    );
    Ok(())
}

fn parse_view_key(bytes: &[u8]) -> Result<MoneroPrivateViewKey> {
    let logical = bytes
        .strip_suffix(b"\r\n")
        .or_else(|| bytes.strip_suffix(b"\n"))
        .unwrap_or(bytes);
    let text =
        Zeroizing::new(String::from_utf8(logical.to_vec()).context("view key is not UTF-8")?);
    ensure!(
        text.len() == 64
            && text
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
        "view key is not canonical lowercase hex"
    );
    let mut scalar = [0_u8; 32];
    hex::decode_to_slice(text.as_bytes(), &mut scalar).context("decode Monero view key")?;
    ensure!(scalar != [0; 32], "Monero view key is zero");
    MoneroPrivateViewKey::from_monero_little_endian(scalar)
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

fn read_sidecar_capability_fd(fd: i32) -> Result<SidecarCapability> {
    let mut bytes = Zeroizing::new(read_sealed_fd(
        fd,
        MAX_CAPABILITY_FILE_BYTES,
        "Taker sidecar capability",
    )?);
    if bytes.ends_with(b"\r\n") {
        let content_length = bytes.len() - 2;
        bytes.truncate(content_length);
    } else if bytes.ends_with(b"\n") {
        let content_length = bytes.len() - 1;
        bytes.truncate(content_length);
    }
    let value = String::from_utf8(std::mem::take(&mut *bytes)).map_err(|error| {
        let mut rejected = error.into_bytes();
        rejected.zeroize();
        anyhow::anyhow!("Taker sidecar capability is not UTF-8")
    })?;
    SidecarCapability::new(value).context("Taker sidecar capability is invalid")
}

fn validate_evidence_root(path: &Path) -> Result<()> {
    let metadata = fs::symlink_metadata(path).context("inspect Tag14 evidence root")?;
    ensure!(
        metadata.file_type().is_dir()
            && metadata.uid() == rustix::process::getuid().as_raw()
            && metadata.permissions().mode() & 0o7777 == 0o700,
        "Tag14 evidence root is unsafe"
    );
    Ok(())
}

fn read_canonical_private_json<T>(path: &Path, label: &'static str) -> Result<T>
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
    let value: T =
        serde_json::from_slice(&bytes).with_context(|| format!("{label} is malformed"))?;
    ensure!(canonical_line(&value)? == bytes, "{label} is noncanonical");
    Ok(value)
}

fn canonical_line(value: &impl Serialize) -> Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec(value).context("encode canonical JSON")?;
    bytes.push(b'\n');
    Ok(bytes)
}

fn persist_or_validate(path: &Path, bytes: &[u8]) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(_) => return validate_existing_evidence(path, bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).context("inspect existing Tag14 evidence"),
    }
    let parent = path
        .parent()
        .context("Tag14 finality evidence has no parent")?;
    let name = path
        .file_name()
        .and_then(|value| value.to_str())
        .context("Tag14 finality evidence name is invalid")?;
    let staging = parent.join(format!(".{name}.tmp-{}", std::process::id()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&staging)
        .context("reserve Tag14 finality staging evidence")?;
    file.write_all(bytes)
        .context("write Tag14 finality staging evidence")?;
    file.sync_all()
        .context("sync Tag14 finality staging evidence")?;
    drop(file);
    match renameat_with(CWD, &staging, CWD, path, RenameFlags::NOREPLACE) {
        Ok(()) => File::open(parent)
            .context("open Tag14 evidence directory")?
            .sync_all()
            .context("sync Tag14 evidence directory"),
        Err(rustix::io::Errno::EXIST) => {
            fs::remove_file(&staging).context("remove redundant Tag14 staging evidence")?;
            validate_existing_evidence(path, bytes)
        }
        Err(error) => {
            let _ = fs::remove_file(&staging);
            Err(error).context("publish Tag14 finality evidence atomically")
        }
    }
}

fn validate_existing_evidence(path: &Path, bytes: &[u8]) -> Result<()> {
    let existing: ClassifyFinalizedNativeXmrEffectV3Result =
        read_canonical_private_json(path, "finalized Tag14 evidence")?;
    ensure!(
        canonical_line(&existing)? == bytes,
        "durable Tag14 finality evidence changed"
    );
    Ok(())
}

/// Refuses an included, reverted Tag14 transaction: its exact bytes are spent
/// and never resent, so no later page can make it final.
fn refuse_reverted(outcome: &FinalizedNativeXmrScanOutcomeV3) -> Result<()> {
    ensure!(
        !matches!(outcome, FinalizedNativeXmrScanOutcomeV3::Reverted { .. }),
        "Tag14 transaction is included and reverted; its bytes are spent"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    #[cfg(target_os = "macos")]
    use std::os::fd::AsRawFd as _;
    #[cfg(target_os = "linux")]
    use std::{ffi::CString, fs::File, io::Write as _, os::fd::AsRawFd as _};

    #[cfg(target_os = "linux")]
    use rustix::fs::{MemfdFlags, Mode, SealFlags, fchmod, fcntl_add_seals, memfd_create};

    use super::{MAX_CAPABILITY_FILE_BYTES, read_sidecar_capability_fd};
    use super::{next_scan_start_height, parse_view_key, scan_page_blocks};

    const VIEW_KEY: &str = "0100000000000000000000000000000000000000000000000000000000000000";

    #[test]
    fn sealed_view_key_accepts_raw_lf_or_crlf_only() {
        assert!(parse_view_key(VIEW_KEY.as_bytes()).is_ok());
        assert!(parse_view_key(format!("{VIEW_KEY}\n").as_bytes()).is_ok());
        assert!(parse_view_key(format!("{VIEW_KEY}\r\n").as_bytes()).is_ok());

        for rejected in [
            format!("{VIEW_KEY}\r"),
            format!("{VIEW_KEY}\n\n"),
            format!("{VIEW_KEY}\r\n\r\n"),
            format!("{VIEW_KEY}\ntrailing"),
        ] {
            assert!(
                parse_view_key(rejected.as_bytes()).is_err(),
                "accepted noncanonical sealed view-key framing"
            );
        }
    }

    #[test]
    fn sealed_capability_accepts_exact_grammar_and_one_optional_line_ending() {
        let capability = "a".repeat(128);
        for accepted in [
            capability.as_bytes().to_vec(),
            format!("{capability}\n").into_bytes(),
            format!("{capability}\r\n").into_bytes(),
        ] {
            let descriptor = sealed_memfd(&accepted);
            assert!(read_sidecar_capability_fd(descriptor.as_raw_fd()).is_ok());
        }

        for rejected in [
            format!("{capability}\n\n").into_bytes(),
            format!("{capability}\r").into_bytes(),
            vec![b'a'; MAX_CAPABILITY_FILE_BYTES + 1],
            vec![0xff; 32],
        ] {
            let descriptor = sealed_memfd(&rejected);
            assert!(
                read_sidecar_capability_fd(descriptor.as_raw_fd()).is_err(),
                "accepted invalid sealed capability framing"
            );
        }
    }

    #[test]
    fn finalized_observation_advances_past_a_complete_page_boundary() {
        assert_eq!(next_scan_start_height(115, 16, 130).unwrap(), Some(131));
        assert_eq!(next_scan_start_height(115, 16, 129).unwrap(), None);
    }

    #[test]
    fn finalized_observation_scans_the_available_tail_without_waiting_for_a_full_page() {
        assert_eq!(scan_page_blocks(115, 114).unwrap(), None);
        assert_eq!(scan_page_blocks(115, 119).unwrap(), Some(5));
        assert_eq!(scan_page_blocks(115, 200).unwrap(), Some(16));
    }

    #[cfg(target_os = "linux")]
    fn sealed_memfd(bytes: &[u8]) -> File {
        let name = CString::new("m7-tag14-classifier-test").expect("memfd name");
        let descriptor = memfd_create(
            name.as_c_str(),
            MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING,
        )
        .expect("create capability memfd");
        let mut file = File::from(descriptor);
        fchmod(&file, Mode::RUSR | Mode::WUSR).expect("make capability writable");
        file.write_all(bytes).expect("write capability");
        fchmod(&file, Mode::RUSR).expect("make capability read-only");
        fcntl_add_seals(
            &file,
            SealFlags::SEAL | SealFlags::SHRINK | SealFlags::GROW | SealFlags::WRITE,
        )
        .expect("seal capability");
        file
    }

    /// macOS: the unlinked owner-private copy the Maker's custody hands a
    /// child there.
    #[cfg(target_os = "macos")]
    fn sealed_memfd(bytes: &[u8]) -> std::fs::File {
        lez_swap_store::owner_private_input_snapshot("m7-tag14-classifier-test", bytes, 0o400)
            .expect("create capability snapshot")
    }

    #[test]
    fn a_reverted_transaction_ends_the_scan_with_an_error() {
        use lez_bridge_protocol::{
            ChainClock, ChainPosition, DiscoveryWindow, FinalizedNativeXmrScanOutcomeV3, Hex32,
            TransactionId,
        };
        let clock = ChainClock::new(Hex32::from_bytes([7; 32]), 20, 1_000);
        let window = DiscoveryWindow::new(10, 4).expect("window");
        super::refuse_reverted(&FinalizedNativeXmrScanOutcomeV3::absent(clock, window))
            .expect("absence goes on scanning");
        assert!(
            super::refuse_reverted(&FinalizedNativeXmrScanOutcomeV3::reverted(
                clock,
                window,
                TransactionId::from_bytes([9; 32]),
                ChainPosition::new(Hex32::from_bytes([8; 32]), 11, 0),
            ))
            .is_err()
        );
    }
}
