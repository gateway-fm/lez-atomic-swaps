#![cfg(any(target_os = "linux", target_os = "macos"))]

mod support;

use std::{
    fs::{self, OpenOptions},
    io::Write,
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt, symlink},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
};

use async_trait::async_trait;
use lee::AccountId;
use lee_core::signing_key::SigningKeyState;
use lez_bridge_protocol::{
    Hex32, MessageContext, NativeEscrowTerms, NativeEscrowTermsInput, Participant,
    PrepareNativeEscrowRequest, RequestId, RunId,
};
use lez_sidecar::{DurableReservationError, NativeEscrowPlanner, NativePrepareError, NonceSource};
use support::{PROGRAM, account_of, h, keyed_account, runtime, stored_key};

static TEST_DIRECTORY_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[derive(Debug)]
struct TestDirectory(PathBuf);

impl TestDirectory {
    fn secure(label: &str) -> Self {
        let sequence = TEST_DIRECTORY_SEQUENCE.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "lez-durable-{label}-{}-{sequence}",
            std::process::id()
        ));
        fs::create_dir(&path).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn only_regular_file(&self) -> PathBuf {
        let mut files = fs::read_dir(&self.0)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.is_file())
            .collect::<Vec<_>>();
        assert_eq!(files.len(), 1, "expected exactly one durable reservation");
        files.pop().unwrap()
    }
}

impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Debug)]
struct FixedNativeNonce {
    value: u128,
    calls: AtomicUsize,
}

#[async_trait]
impl NonceSource for FixedNativeNonce {
    async fn account_nonce(&self, _account_id: AccountId) -> Result<u128, NativePrepareError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(self.value)
    }

    /// The fixture accounts are those of the secrets `[byte; 32]`: the key
    /// such an account holds at the fixed nonce.
    async fn account_signing_state(
        &self,
        account_id: AccountId,
    ) -> Result<(u128, Option<SigningKeyState>), NativePrepareError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let key = (1..=u8::MAX)
            .find(|byte| account_of(*byte) == account_id)
            .and_then(|byte| stored_key(byte, self.value));
        Ok((self.value, key))
    }
}

fn native_request(
    role: Participant,
    signer: AccountId,
    claimant: AccountId,
    run_id: &str,
    request_id: &str,
) -> PrepareNativeEscrowRequest {
    PrepareNativeEscrowRequest::new(
        MessageContext::new(
            RunId::new(run_id).unwrap(),
            RequestId::new(request_id).unwrap(),
            role,
        ),
        runtime(role, signer, PROGRAM),
        NativeEscrowTerms::new(NativeEscrowTermsInput {
            swap_id: h(4),
            terms_hash: h(5),
            secret_digest: h(6),
            depositor: role,
            depositor_account_id: Hex32::from_bytes(signer.into_value()),
            claimant: match role {
                Participant::Maker => Participant::Taker,
                Participant::Taker => Participant::Maker,
            },
            claimant_account_id: Hex32::from_bytes(claimant.into_value()),
            amount: 75_000,
            refund_at_ms: 1_850_000_000_123,
            authenticated_transfer_program_id: h(0),
        })
        .unwrap(),
    )
}

fn durable_native_planner(
    role: Participant,
    key_byte: u8,
    nonce: Arc<FixedNativeNonce>,
    directory: &Path,
) -> NativeEscrowPlanner {
    let (owner, secret) = keyed_account(key_byte);
    NativeEscrowPlanner::new_durable(
        role,
        secret,
        PROGRAM,
        runtime(role, owner, PROGRAM),
        nonce,
        directory,
    )
    .unwrap()
}

#[tokio::test]
async fn native_restart_restores_exact_bytes_without_nonce_reuse_and_rejects_request_drift() {
    let directory = TestDirectory::secure("native-restart");
    let (owner, _) = keyed_account(21);
    let (claimant, _) = keyed_account(22);
    let request = native_request(
        Participant::Maker,
        owner,
        claimant,
        "durable-native-run-0001",
        "durable-native-request-0001",
    );
    let first_nonce = Arc::new(FixedNativeNonce {
        value: 41,
        calls: AtomicUsize::new(0),
    });
    let first = durable_native_planner(
        Participant::Maker,
        21,
        Arc::clone(&first_nonce),
        directory.path(),
    );
    let prepared = first.prepare(request.clone()).await.unwrap();
    assert_eq!(first_nonce.calls.load(Ordering::SeqCst), 1);
    drop(first);

    let state = directory.only_regular_file();
    let metadata = fs::symlink_metadata(&state).unwrap();
    assert!(metadata.file_type().is_file());
    assert_eq!(metadata.mode() & 0o777, 0o600);
    assert_eq!(metadata.nlink(), 1);

    let restart_nonce = Arc::new(FixedNativeNonce {
        value: 999,
        calls: AtomicUsize::new(0),
    });
    let restarted = durable_native_planner(
        Participant::Maker,
        21,
        Arc::clone(&restart_nonce),
        directory.path(),
    );
    let recovered = restarted.prepare(request.clone()).await.unwrap();
    assert_eq!(recovered, prepared);
    assert_eq!(restart_nonce.calls.load(Ordering::SeqCst), 0);

    let mut wrong_request = request.clone();
    wrong_request.context.request_id = RequestId::new("durable-native-request-0002").unwrap();
    assert_eq!(
        restarted.prepare(wrong_request).await.unwrap_err(),
        NativePrepareError::ActivePrepare
    );
    drop(restarted);

    let wrong_run = native_request(
        Participant::Maker,
        owner,
        claimant,
        "durable-native-run-0002",
        "durable-native-request-0001",
    );
    let wrong_run_planner = durable_native_planner(
        Participant::Maker,
        21,
        Arc::new(FixedNativeNonce {
            value: 41,
            calls: AtomicUsize::new(0),
        }),
        directory.path(),
    );
    assert_eq!(
        wrong_run_planner.prepare(wrong_run).await.unwrap_err(),
        NativePrepareError::ActivePrepare
    );
}

type NativeTamperCase = (Box<dyn Fn(&mut serde_json::Value)>, NativePrepareError);

fn mutate_json(path: &Path, mutate: impl FnOnce(&mut serde_json::Value)) {
    let mut value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
    mutate(&mut value);
    let bytes = serde_json::to_vec(&value).unwrap();
    let mut file = OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(path)
        .unwrap();
    file.write_all(&bytes).unwrap();
    file.sync_all().unwrap();
}

#[tokio::test]
async fn recovery_revalidates_role_runtime_signer_allocation_program_and_exact_bytes() {
    let directory = TestDirectory::secure("tamper-native");
    let (owner, _) = keyed_account(21);
    let (claimant, _) = keyed_account(22);
    let request = native_request(
        Participant::Maker,
        owner,
        claimant,
        "durable-native-run-0003",
        "durable-native-request-0003",
    );
    let make_planner = || {
        durable_native_planner(
            Participant::Maker,
            21,
            Arc::new(FixedNativeNonce {
                value: 41,
                calls: AtomicUsize::new(0),
            }),
            directory.path(),
        )
    };
    let _ = make_planner().prepare(request.clone()).await.unwrap();
    let path = directory.only_regular_file();
    let original = fs::read(&path).unwrap();

    let cases: Vec<NativeTamperCase> = vec![
        (
            Box::new(|value| value["request"]["context"]["sidecar_role"] = "taker".into()),
            NativePrepareError::WrongRole,
        ),
        (
            Box::new(|value| value["request"]["runtime"]["chain_id"] = "63".repeat(32).into()),
            NativePrepareError::WrongRuntime,
        ),
        (
            Box::new(|value| {
                value["request"]["terms"]["depositor_account_id"] = "63".repeat(32).into();
            }),
            NativePrepareError::WrongSigner,
        ),
        (
            Box::new(|value| {
                value["request"]["terms"]["authenticated_transfer_program_id"] =
                    "63".repeat(32).into();
            }),
            // Terms naming an asset program other than the native token
            // program do not decode: the stored record is corrupt.
            NativePrepareError::DurableReservation(DurableReservationError::CorruptReservation),
        ),
        (
            Box::new(|value| {
                value["result"]["initialization"]["transaction_id"] = "63".repeat(32).into();
            }),
            NativePrepareError::WrongTransactionId,
        ),
    ];
    for (mutator, expected) in cases {
        fs::write(&path, &original).unwrap();
        mutate_json(&path, mutator);
        assert_eq!(
            make_planner().prepare(request.clone()).await.unwrap_err(),
            expected
        );
    }
}

#[tokio::test]
async fn rejects_crash_partials_corruption_future_schema_and_unknown_fields() {
    let directory = TestDirectory::secure("invalid-state");
    let (owner, _) = keyed_account(21);
    let (claimant, _) = keyed_account(22);
    let request = native_request(
        Participant::Maker,
        owner,
        claimant,
        "durable-native-run-0004",
        "durable-native-request-0004",
    );
    let make_planner = || {
        durable_native_planner(
            Participant::Maker,
            21,
            Arc::new(FixedNativeNonce {
                value: 41,
                calls: AtomicUsize::new(0),
            }),
            directory.path(),
        )
    };

    let partial = directory
        .path()
        .join(".native-escrow-reservation.v1.json.partial.crashed");
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&partial)
        .unwrap()
        .write_all(b"{\"schema_version\":")
        .unwrap();
    assert_eq!(
        make_planner().prepare(request.clone()).await.unwrap_err(),
        NativePrepareError::DurableReservation(DurableReservationError::PartialReservation)
    );
    fs::remove_file(partial).unwrap();

    let _ = make_planner().prepare(request.clone()).await.unwrap();
    let path = directory.only_regular_file();
    let original = fs::read(&path).unwrap();
    fs::write(&path, b"{\"schema_version\":").unwrap();
    assert_eq!(
        make_planner().prepare(request.clone()).await.unwrap_err(),
        NativePrepareError::DurableReservation(DurableReservationError::CorruptReservation)
    );

    fs::write(&path, &original).unwrap();
    mutate_json(&path, |value| value["schema_version"] = 2.into());
    assert_eq!(
        make_planner().prepare(request.clone()).await.unwrap_err(),
        NativePrepareError::DurableReservation(DurableReservationError::FutureSchema)
    );

    fs::write(&path, &original).unwrap();
    mutate_json(&path, |value| value["unexpected"] = true.into());
    assert_eq!(
        make_planner().prepare(request).await.unwrap_err(),
        NativePrepareError::DurableReservation(DurableReservationError::CorruptReservation)
    );
}

#[tokio::test]
async fn rejects_insecure_directories_symlinks_permissions_and_hardlink_aliases() {
    let insecure = TestDirectory::secure("path-must-stay-redacted");
    fs::set_permissions(insecure.path(), fs::Permissions::from_mode(0o755)).unwrap();
    let error = NativeEscrowPlanner::new_durable(
        Participant::Maker,
        keyed_account(21).1,
        PROGRAM,
        runtime(Participant::Maker, keyed_account(21).0, PROGRAM),
        Arc::new(FixedNativeNonce {
            value: 41,
            calls: AtomicUsize::new(0),
        }),
        insecure.path(),
    )
    .unwrap_err();
    assert_eq!(
        error,
        NativePrepareError::DurableReservation(DurableReservationError::InsecureDirectory)
    );
    assert!(!error.to_string().contains("path-must-stay-redacted"));

    let target = TestDirectory::secure("symlink-target");
    let link = target.path().with_extension("link");
    symlink(target.path(), &link).unwrap();
    let symlink_error = NativeEscrowPlanner::new_durable(
        Participant::Maker,
        keyed_account(21).1,
        PROGRAM,
        runtime(Participant::Maker, keyed_account(21).0, PROGRAM),
        Arc::new(FixedNativeNonce {
            value: 41,
            calls: AtomicUsize::new(0),
        }),
        &link,
    )
    .unwrap_err();
    assert_eq!(
        symlink_error,
        NativePrepareError::DurableReservation(DurableReservationError::InsecureDirectory)
    );
    fs::remove_file(link).unwrap();

    let directory = TestDirectory::secure("state-security");
    let (owner, _) = keyed_account(21);
    let (claimant, _) = keyed_account(22);
    let request = native_request(
        Participant::Maker,
        owner,
        claimant,
        "durable-native-run-0005",
        "durable-native-request-0005",
    );
    let make_planner = || {
        durable_native_planner(
            Participant::Maker,
            21,
            Arc::new(FixedNativeNonce {
                value: 41,
                calls: AtomicUsize::new(0),
            }),
            directory.path(),
        )
    };
    let _ = make_planner().prepare(request.clone()).await.unwrap();
    let state = directory.only_regular_file();

    fs::set_permissions(&state, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(
        make_planner().prepare(request.clone()).await.unwrap_err(),
        NativePrepareError::DurableReservation(DurableReservationError::InsecureStateFile)
    );
    fs::set_permissions(&state, fs::Permissions::from_mode(0o600)).unwrap();

    let alias = directory.path().join("hardlink-alias");
    fs::hard_link(&state, &alias).unwrap();
    assert_eq!(
        make_planner().prepare(request.clone()).await.unwrap_err(),
        NativePrepareError::DurableReservation(DurableReservationError::InsecureStateFile)
    );
    fs::remove_file(alias).unwrap();

    let original = fs::read(&state).unwrap();
    fs::remove_file(&state).unwrap();
    let symlink_target = directory.path().join("symlink-target-file");
    fs::write(&symlink_target, original).unwrap();
    fs::set_permissions(&symlink_target, fs::Permissions::from_mode(0o600)).unwrap();
    symlink(&symlink_target, &state).unwrap();
    assert_eq!(
        make_planner().prepare(request).await.unwrap_err(),
        NativePrepareError::DurableReservation(DurableReservationError::InsecureStateFile)
    );
}

#[tokio::test]
async fn rejects_intermediate_symlinks_and_directory_permission_drift_after_open() {
    let root = TestDirectory::secure("intermediate-symlink-root");
    let real_parent = root.path().join("real-parent");
    let state_directory = real_parent.join("state");
    fs::create_dir(&real_parent).unwrap();
    fs::set_permissions(&real_parent, fs::Permissions::from_mode(0o700)).unwrap();
    fs::create_dir(&state_directory).unwrap();
    fs::set_permissions(&state_directory, fs::Permissions::from_mode(0o700)).unwrap();
    let alias_parent = root.path().join("alias-parent");
    symlink(&real_parent, &alias_parent).unwrap();

    let (owner, owner_key) = keyed_account(21);
    let error = NativeEscrowPlanner::new_durable(
        Participant::Maker,
        owner_key,
        PROGRAM,
        runtime(Participant::Maker, owner, PROGRAM),
        Arc::new(FixedNativeNonce {
            value: 41,
            calls: AtomicUsize::new(0),
        }),
        alias_parent.join("state"),
    )
    .unwrap_err();
    assert_eq!(
        error,
        NativePrepareError::DurableReservation(DurableReservationError::InsecureDirectory)
    );

    let directory = TestDirectory::secure("post-open-directory-drift");
    let (owner, owner_key) = keyed_account(21);
    let (claimant, _) = keyed_account(22);
    let nonce = Arc::new(FixedNativeNonce {
        value: 41,
        calls: AtomicUsize::new(0),
    });
    let planner = NativeEscrowPlanner::new_durable(
        Participant::Maker,
        owner_key,
        PROGRAM,
        runtime(Participant::Maker, owner, PROGRAM),
        Arc::clone(&nonce),
        directory.path(),
    )
    .unwrap();
    fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o755)).unwrap();
    let request = native_request(
        Participant::Maker,
        owner,
        claimant,
        "durable-native-run-0006",
        "durable-native-request-0006",
    );
    assert_eq!(
        planner.prepare(request).await.unwrap_err(),
        NativePrepareError::DurableReservation(DurableReservationError::InsecureDirectory)
    );
    assert_eq!(nonce.calls.load(Ordering::SeqCst), 0);
    fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn durable_planner_diagnostics_redact_key_and_store_path() {
    let directory = TestDirectory::secure("never-print-store-path");
    let planner = durable_native_planner(
        Participant::Maker,
        21,
        Arc::new(FixedNativeNonce {
            value: 41,
            calls: AtomicUsize::new(0),
        }),
        directory.path(),
    );
    let rendered = format!("{planner:?}");
    assert!(rendered.contains("[REDACTED]"));
    assert!(!rendered.contains("never-print-store-path"));
    assert!(!rendered.contains(&"15".repeat(32)));
}
