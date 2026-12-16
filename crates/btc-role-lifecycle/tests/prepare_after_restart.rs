//! A role killed while its sidecar prepares a LEZ escrow or claim recovers the
//! prepared result after a restart.
//!
//! The 2026-12-12 regression of `2f27bbc0` (`node:btc:kill-maker:TakerSellsForeign`)
//! killed the Maker in the window where its per-swap sidecar had durably
//! reserved a witnessed escrow but the Maker had not recorded the result. The
//! sidecar hands a stored reservation back only to the identical request, its
//! request id included (`recover_durable_witnessed_escrow`), and refused every
//! later preparation, each under a fresh random request id, as a second
//! preparation (`InvalidTransaction`). The stub below keeps that rule exactly:
//! it reserves on the first request and then never answers it (the kill), and
//! afterwards answers only the identical request.

use std::{
    os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _},
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

use jsonrpsee::{RpcModule, types::ErrorObjectOwned};
use lez_bridge_client::{METHOD_PREPARE_WITNESSED_CLAIM, METHOD_PREPARE_WITNESSED_ESCROW};
use lez_bridge_protocol::{
    ErrorCode, ErrorMessage, ExactMessageBytes, ExactTransactionBytes, Hex32, MessageContext,
    Participant, PrepareWitnessedClaimRequest, PrepareWitnessedClaimResult,
    PrepareWitnessedEscrowRequest, PrepareWitnessedEscrowResult, PreparedTransaction,
    PreparedWitnessedClaim, ProtocolErrorReply, RunId, RuntimeCompatibility, RuntimeDescriptor,
    TransactionId, WitnessedNativeEscrowTerms, WitnessedNativeEscrowTermsInput,
    lez_aggregate_signed_digest,
};
use lez_btc_role_lifecycle::lez::{LezSidecar, durable_request_id};
use tokio::sync::Notify;

const CAPABILITY: &str = "maker-capability-00000000000000000001";
const RUN: &str = "rrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrrr";
const TIMEOUT: Duration = Duration::from_secs(10);

/// The sidecar's durable reservations, as `native_prepare.rs` keeps them: one
/// escrow and one claim per state directory, handed back only to the exact
/// request that made them.
#[derive(Default)]
struct Reservations {
    escrow: Option<(PrepareWitnessedEscrowRequest, PrepareWitnessedEscrowResult)>,
    claim: Option<(PrepareWitnessedClaimRequest, PrepareWitnessedClaimResult)>,
    plans: usize,
}

#[derive(Clone)]
struct Stub {
    reservations: Arc<Mutex<Reservations>>,
    /// Set once the first preparation is durably reserved; that request is
    /// then never answered, as when the role is killed in that window.
    reserved: Arc<Notify>,
}

fn refused(context: MessageContext) -> ErrorObjectOwned {
    // `ActiveWitnessedEscrowPrepare` / `ActiveWitnessedClaimPrepare` map to
    // `BridgeRuntimeError::Planner`, answered as `InvalidTransaction`.
    ErrorObjectOwned::owned(
        -32_010,
        "LEZ bridge request failed",
        Some(ProtocolErrorReply::new(
            context,
            ErrorCode::InvalidTransaction,
            ErrorMessage::new("official v0.2 bridge validation failed").expect("bounded"),
        )),
    )
}

fn prepared(id: u8) -> PreparedTransaction {
    PreparedTransaction::new(
        TransactionId::from_bytes([id; 32]),
        ExactTransactionBytes::new(vec![id; 64]).expect("bounded transaction"),
    )
}

async fn spawn_stub() -> (String, Stub, jsonrpsee::server::ServerHandle) {
    let stub = Stub {
        reservations: Arc::default(),
        reserved: Arc::new(Notify::new()),
    };
    let server = jsonrpsee::server::ServerBuilder::default()
        .build("127.0.0.1:0")
        .await
        .expect("stub sidecar binds loopback");
    let address = server.local_addr().expect("stub address");
    let mut module = RpcModule::new(stub.clone());
    module
        .register_async_method(
            METHOD_PREPARE_WITNESSED_ESCROW,
            |params, stub, _| async move {
                let request: PrepareWitnessedEscrowRequest = params.one()?;
                let first = {
                    let mut reservations = stub.reservations.lock().expect("reservations");
                    match &reservations.escrow {
                        Some((stored, result)) if *stored == request => {
                            return Ok::<_, ErrorObjectOwned>(result.clone());
                        }
                        Some(_) => return Err(refused(request.context)),
                        None => {
                            reservations.plans += 1;
                            let result = PrepareWitnessedEscrowResult::new(
                                request.context.clone(),
                                prepared(0x6f),
                                prepared(0x41),
                            );
                            reservations.escrow = Some((request, result));
                            true
                        }
                    }
                };
                if first {
                    stub.reserved.notify_one();
                    std::future::pending::<()>().await;
                }
                unreachable!("the first preparation is never answered")
            },
        )
        .expect("prepare witnessed escrow");
    module
        .register_async_method(
            METHOD_PREPARE_WITNESSED_CLAIM,
            |params, stub, _| async move {
                let request: PrepareWitnessedClaimRequest = params.one()?;
                let first = {
                    let mut reservations = stub.reservations.lock().expect("reservations");
                    match &reservations.claim {
                        Some((stored, result)) if *stored == request => {
                            return Ok::<_, ErrorObjectOwned>(result.clone());
                        }
                        Some(_) => return Err(refused(request.context)),
                        None => {
                            reservations.plans += 1;
                            let message = ExactMessageBytes::new(vec![55; 64]).expect("bounded");
                            // LEZ v0.4.1: the aggregate key signs the keyed,
                            // zone-bound digest of the message.
                            let digest = lez_aggregate_signed_digest(
                                message.as_slice(),
                                &request.runtime.zone(),
                                request.terms.aggregate_x_only_public_key().as_bytes(),
                            );
                            let result = PrepareWitnessedClaimResult::new(
                                request.context.clone(),
                                PreparedWitnessedClaim::new(
                                    request.context.request_id.clone(),
                                    Hex32::from_bytes(digest),
                                    message,
                                ),
                            );
                            reservations.claim = Some((request, result));
                            true
                        }
                    }
                };
                if first {
                    stub.reserved.notify_one();
                    std::future::pending::<()>().await;
                }
                unreachable!("the first preparation is never answered")
            },
        )
        .expect("prepare witnessed claim");
    let handle = server.start(module);
    (format!("http://{address}"), stub, handle)
}

fn runtime() -> RuntimeDescriptor {
    RuntimeDescriptor::new(
        Participant::Maker,
        RuntimeCompatibility::LeeV0_4_1,
        Hex32::from_bytes([31; 32]),
        Hex32::from_bytes([32; 32]),
        Hex32::from_bytes([33; 32]),
        Hex32::from_bytes([34; 32]),
        Hex32::from_bytes([35; 32]),
    )
}

fn deposit_terms(runtime: &RuntimeDescriptor) -> WitnessedNativeEscrowTerms {
    WitnessedNativeEscrowTerms::new(WitnessedNativeEscrowTermsInput {
        swap_id: Hex32::from_bytes([17; 32]),
        terms_hash: Hex32::from_bytes([18; 32]),
        depositor: Participant::Maker,
        depositor_account_id: runtime.signer_account_id,
        claimant: Participant::Taker,
        claimant_account_id: Hex32::from_bytes([19; 32]),
        aggregate_authority_account_id: Hex32::from_bytes([20; 32]),
        aggregate_x_only_public_key: Hex32::from_bytes([21; 32]),
        amount: 1000,
        refund_at_ms: 1_797_091_304_000,
        // The native token program: 32 zero bytes on LEZ v0.4.1.
        authenticated_transfer_program_id: Hex32::from_bytes([0; 32]),
    })
    .expect("valid deposit terms")
}

fn claim_terms(runtime: &RuntimeDescriptor) -> WitnessedNativeEscrowTerms {
    WitnessedNativeEscrowTerms::new(WitnessedNativeEscrowTermsInput {
        swap_id: Hex32::from_bytes([7; 32]),
        terms_hash: Hex32::from_bytes([8; 32]),
        depositor: Participant::Taker,
        depositor_account_id: Hex32::from_bytes([9; 32]),
        claimant: Participant::Maker,
        claimant_account_id: runtime.signer_account_id,
        aggregate_authority_account_id: Hex32::from_bytes([10; 32]),
        aggregate_x_only_public_key: Hex32::from_bytes([11; 32]),
        amount: 20,
        refund_at_ms: 1_800_000_000_001,
        // The native token program: 32 zero bytes on LEZ v0.4.1.
        authenticated_transfer_program_id: Hex32::from_bytes([0; 32]),
    })
    .expect("valid claim terms")
}

/// A private swap directory with its `lez/` folder and sidecar capability.
fn swap_directory() -> (tempfile::TempDir, std::path::PathBuf) {
    let directory = tempfile::tempdir().expect("swap directory");
    let lez = directory.path().join("lez");
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&lez)
        .expect("lez directory");
    let capability = directory.path().join("sidecar-capability");
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&capability)
        .expect("capability file");
    std::io::Write::write_all(&mut file, format!("{CAPABILITY}\n").as_bytes()).expect("capability");
    (directory, capability)
}

fn connect(endpoint: &str, capability: &Path) -> LezSidecar {
    LezSidecar::connect(
        endpoint,
        capability,
        RunId::new(RUN).expect("run id"),
        runtime(),
        TIMEOUT,
    )
    .expect("sidecar client")
}

#[tokio::test]
async fn escrow_reserved_before_a_kill_is_recovered_after_the_restart() {
    let (endpoint, stub, _server) = spawn_stub().await;
    let (directory, capability) = swap_directory();
    let request_id_file = directory
        .path()
        .join("lez")
        .join("prepare-escrow-request-id");

    // Before the kill: the sidecar reserves the escrow, the role never sees it.
    let killed = {
        let sidecar = connect(&endpoint, &capability);
        let file = request_id_file.clone();
        tokio::spawn(async move {
            sidecar
                .prepare_escrow(deposit_terms(&runtime()), &file)
                .await
        })
    };
    tokio::time::timeout(TIMEOUT, stub.reserved.notified())
        .await
        .expect("the sidecar reserved the escrow");
    killed.abort();
    assert!(killed.await.expect_err("killed").is_cancelled());

    // After the restart: a new process, a new client, the same swap directory.
    let restarted = connect(&endpoint, &capability);
    let escrow = restarted
        .prepare_escrow(deposit_terms(&runtime()), &request_id_file)
        .await
        .expect("the restarted role recovers the reserved escrow");
    let reservations = stub.reservations.lock().expect("reservations");
    let (stored_request, stored_result) = reservations.escrow.as_ref().expect("reserved");
    assert_eq!(&escrow.request, stored_request);
    assert_eq!(&escrow.result, stored_result);
    assert_eq!(reservations.plans, 1, "the escrow was planned once");
}

#[tokio::test]
async fn claim_reserved_before_a_kill_is_recovered_after_the_restart() {
    let (endpoint, stub, _server) = spawn_stub().await;
    let (directory, capability) = swap_directory();
    let request_id_file = directory
        .path()
        .join("lez")
        .join("prepare-claim-request-id");

    let killed = {
        let sidecar = connect(&endpoint, &capability);
        let file = request_id_file.clone();
        tokio::spawn(async move {
            sidecar
                .prepare_claim(claim_terms(&runtime()), [3; 32], &file)
                .await
        })
    };
    tokio::time::timeout(TIMEOUT, stub.reserved.notified())
        .await
        .expect("the sidecar reserved the claim");
    killed.abort();
    assert!(killed.await.expect_err("killed").is_cancelled());

    let restarted = connect(&endpoint, &capability);
    let claim = restarted
        .prepare_claim(claim_terms(&runtime()), [3; 32], &request_id_file)
        .await
        .expect("the restarted role recovers the reserved claim");
    let reservations = stub.reservations.lock().expect("reservations");
    let (_, stored_result) = reservations.claim.as_ref().expect("reserved");
    assert_eq!(&claim, stored_result);
    assert_eq!(reservations.plans, 1, "the claim was planned once");
}

#[test]
fn the_request_id_is_written_before_use_and_read_back_unchanged() {
    let (directory, _) = swap_directory();
    let file = directory
        .path()
        .join("lez")
        .join("prepare-escrow-request-id");
    let first = durable_request_id(&file).expect("new request id");
    assert!(file.is_file(), "written before any call uses it");
    assert_eq!(
        std::fs::read_to_string(&file).expect("request id file"),
        format!("{}\n", first.as_str())
    );
    assert_eq!(durable_request_id(&file).expect("kept request id"), first);

    let other = directory
        .path()
        .join("lez")
        .join("prepare-claim-request-id");
    assert_ne!(durable_request_id(&other).expect("claim request id"), first);
}

#[test]
fn a_damaged_request_id_file_is_refused() {
    let (directory, _) = swap_directory();
    for (name, content) in [
        ("empty", ""),
        ("unterminated", "0123456789abcdef0123456789abcdef"),
        ("short", "0123456789abcdef\n"),
        ("upper", "0123456789ABCDEF0123456789ABCDEF\n"),
        (
            "two",
            "0123456789abcdef0123456789abcdef\n0123456789abcdef0123456789abcdef\n",
        ),
    ] {
        let file = directory.path().join("lez").join(name);
        let mut handle = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&file)
            .expect("damaged file");
        std::io::Write::write_all(&mut handle, content.as_bytes()).expect("content");
        assert!(durable_request_id(&file).is_err(), "{name} is refused");
    }
}
