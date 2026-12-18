//! A Monero Maker's adaptor journal deleted while an actor attempt is in
//! flight (#213). Needs `pair-xmr` and the devnet's `test-hooks`, whose hook
//! `lose-xmr-journal-in-attempt` deletes the journal after the attempt bound
//! it and before its child starts: the race the devnet's
//! xmr-maker-journal-loss-refund hit once, made certain.
#![cfg(all(feature = "pair-xmr", feature = "test-hooks"))]
#![cfg(any(target_os = "linux", target_os = "macos"))]

#[allow(dead_code)]
#[path = "support/xmr_chat_fixture.rs"]
mod xmr_chat_fixture;

use std::{fs, os::unix::fs::PermissionsExt as _, time::Duration};

use lez_maker_node::{
    MakerActorSupervisorConfig, MakerActorSupervisorResolution, supervise_one_due_maker_actor,
};
use lez_swap_core::{
    Chain, ChainPosition, ConfirmationPolicy, Pair, RecoverySchedule, SwapCoordinator,
    SwapDirection, SwapId,
};
use lez_swap_store::{
    MakerActorKindV1, MakerActorLeaseOwner, MakerActorManifestV1, MakerActorScheduleState,
    SqliteSwapStore,
};
use sha2::{Digest as _, Sha256};
use tempfile::tempdir;

use xmr_chat_fixture::XmrChatFixture;

const HOOK: &str = "lose-xmr-journal-in-attempt";

const TEST_NAME: &str = "a_journal_deleted_in_an_attempt_backs_off_and_the_next_attempt_runs";

/// The Node reads its hooks from `LEZ_TEST_HOOKS_DIR`. Unsafe code is denied,
/// so the test sets it by running itself again with it in the environment.
#[test]
fn a_journal_deleted_in_an_attempt_backs_off_and_the_next_attempt_runs() {
    if let Some(hooks) = std::env::var_os("LEZ_TEST_HOOKS_DIR") {
        journal_deleted_in_an_attempt(std::path::Path::new(&hooks));
        return;
    }
    let root = tempdir().unwrap();
    fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let hooks = root.path().join("test-hooks");
    fs::create_dir(&hooks).unwrap();
    fs::set_permissions(&hooks, fs::Permissions::from_mode(0o700)).unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", TEST_NAME, "--nocapture", "--test-threads", "1"])
        .env("LEZ_TEST_HOOKS_DIR", &hooks)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("1 passed"),
        "the inner run ran the test: {}",
        String::from_utf8_lossy(&output.stdout)
    );
}

fn journal_deleted_in_an_attempt(hooks: &std::path::Path) {
    let root = tempdir().unwrap();
    fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let swap_bytes = [0x6b; 32];
    let swap_id = hex::encode(swap_bytes);
    let built_actor_program = std::path::Path::new(env!("CARGO_BIN_EXE_lez-xmr-maker-actor"));
    let actor_program = root.path().join("lez-xmr-maker-actor");
    fs::copy(built_actor_program, &actor_program).unwrap();
    fs::set_permissions(&actor_program, fs::Permissions::from_mode(0o700)).unwrap();
    let fixture = XmrChatFixture::new(root.path(), swap_bytes, 1_000_000, 25_000, &actor_program);
    let journal = fixture.maker_actor_state.clone();
    let config_bytes = fs::read(&fixture.maker_actor_config).unwrap();
    let program_bytes = fs::read(&actor_program).unwrap();

    let mut store = SqliteSwapStore::open(root.path().join("xmr-maker.sqlite3")).unwrap();
    store
        .save(&SwapCoordinator::new_with_confirmation_policies(
            SwapId::new(swap_id.clone()).unwrap(),
            Pair::Monero,
            SwapDirection::TakerSellsLez,
            ConfirmationPolicy::new(2).unwrap(),
            ConfirmationPolicy::new(10).unwrap(),
            RecoverySchedule::xmr_lez_first(ChainPosition::timestamp(Chain::Lez, 20), 2).unwrap(),
        ))
        .unwrap();
    store
        .register_maker_actor(
            &MakerActorManifestV1::new(
                SwapId::new(swap_id.clone()).unwrap(),
                MakerActorKindV1::Monero,
                fixture.maker_actor_config,
                Sha256::digest(config_bytes).into(),
                actor_program,
                Sha256::digest(program_bytes).into(),
                journal.clone(),
            )
            .unwrap(),
            10,
        )
        .unwrap();
    assert!(journal.exists(), "the fixture's Maker journal is there");

    fs::write(hooks.join(HOOK), format!("{swap_id}\n")).unwrap();

    let config = MakerActorSupervisorConfig::new(Duration::from_secs(20), 5, 30, 8_192).unwrap();
    let owner = MakerActorLeaseOwner::new([0x6b; 16]).unwrap();
    let outcome = supervise_one_due_maker_actor(&mut store, owner, 10, &config)
        .unwrap()
        .expect("the due actor");

    assert_eq!(
        fs::read_to_string(hooks.join(HOOK)).unwrap().trim(),
        "0",
        "the hook fired in this attempt"
    );
    assert!(!journal.exists(), "the hook deleted the journal");
    assert_eq!(
        outcome.resolution(),
        MakerActorSupervisorResolution::Backoff,
        "a journal deleted in an attempt backs off; it failed the schedule for good before"
    );
    let record = store.list_maker_actor_processes().unwrap().remove(0);
    assert_eq!(record.schedule_state(), MakerActorScheduleState::Backoff);
    assert_eq!(record.last_failure_class(), Some("actor_state_removed"));
    assert!(store.list_due_maker_actor_ids(39, 1).unwrap().is_empty());
    let id = SwapId::new(swap_id).unwrap();
    assert_eq!(
        store.list_due_maker_actor_ids(40, 1).unwrap(),
        std::slice::from_ref(&id),
        "due again after the bounded failure backoff"
    );

    // The next attempt binds the journal missing and runs the actor: whatever
    // that actor then says, the deployment no longer fails the schedule.
    let outcome = supervise_one_due_maker_actor(&mut store, owner, 40, &config)
        .unwrap()
        .expect("the actor due again");
    let record = store.list_maker_actor_processes().unwrap().remove(0);
    assert_ne!(
        outcome.resolution(),
        MakerActorSupervisorResolution::Failed,
        "the next attempt failed: {:?}",
        record.last_failure_class()
    );
    assert_ne!(
        record.last_failure_class(),
        Some("actor_deployment_invalid")
    );
}
