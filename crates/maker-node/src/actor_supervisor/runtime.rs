//! Bounded execution of one durable maker-actor scheduling attempt.

#[cfg(target_os = "linux")]
use std::fs;
#[cfg(feature = "test-crash-hooks")]
use std::path::PathBuf;
use std::{
    io::{self, Read},
    os::unix::process::CommandExt as _,
    process::{Child, ExitStatus, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use lez_actor_supervision::{ActorLastOutcomeV1, LastOutcomes, terminal_phase};
use lez_swap_core::SwapId;
use lez_swap_store::{
    ActorHeldLock, MakerActorAttemptResolution, MakerActorKindV1, MakerActorLeaseOwner,
    MakerActorLeaseV1, MakerActorManualAction, MakerActorProcessError,
    MakerActorProgressObservationV1, SqliteSwapStore,
};
use rustix::process::{Pid, Signal, kill_process_group};
use rustix::time::{ClockId, clock_gettime};
use serde_json::Value;
use thiserror::Error;
use wait_timeout::ChildExt as _;
#[cfg(feature = "pair-xmr")]
use xmr_reference_actor::{
    XMR_MAKER_ACTOR_ABI_V1, XMR_MAKER_ACTOR_NEXT_ACTION, XMR_MAKER_ACTOR_PROGRAM_ID,
};

use super::{account_gate, prepare_maker_actor};

const MAX_ATTEMPT_TIMEOUT: Duration = Duration::from_mins(5);
const CHILD_WAIT_POLL: Duration = Duration::from_millis(20);
const MIN_OUTPUT_BYTES: usize = 256;
const MAX_OUTPUT_BYTES: usize = 64 * 1_024;
const XMR_BLOCKED_RECHECK_SECONDS: u64 = 60;

/// Immutable bounds for one supervisor scheduling cycle.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MakerActorSupervisorConfig {
    attempt_timeout: Duration,
    requeue_delay_seconds: u64,
    failure_backoff_seconds: u64,
    max_output_bytes: usize,
    effect_cutoff_boottime_milliseconds: Option<u64>,
    #[cfg(feature = "test-crash-hooks")]
    test_pause: Option<MakerActorTestPause>,
}

#[cfg(feature = "test-crash-hooks")]
#[derive(Clone, Debug, Eq, PartialEq)]
struct MakerActorTestPause {
    swap_id: SwapId,
    operation: Box<str>,
    marker: PathBuf,
}

impl MakerActorSupervisorConfig {
    /// Validates finite process, retry, and output bounds.
    ///
    /// # Errors
    ///
    /// Rejects a zero or excessive timeout/delay, or an output cap outside the
    /// actor protocol's conservative range.
    pub fn new(
        attempt_timeout: Duration,
        requeue_delay_seconds: u64,
        failure_backoff_seconds: u64,
        max_output_bytes: usize,
    ) -> Result<Self, MakerActorSupervisorError> {
        if attempt_timeout.is_zero()
            || attempt_timeout > MAX_ATTEMPT_TIMEOUT
            || requeue_delay_seconds == 0
            || failure_backoff_seconds == 0
            || !(MIN_OUTPUT_BYTES..=MAX_OUTPUT_BYTES).contains(&max_output_bytes)
        {
            return Err(MakerActorSupervisorError::InvalidConfig);
        }
        Ok(Self {
            effect_cutoff_boottime_milliseconds: None,
            attempt_timeout,
            requeue_delay_seconds,
            failure_backoff_seconds,
            max_output_bytes,
            #[cfg(feature = "test-crash-hooks")]
            test_pause: None,
        })
    }

    /// Applies one absolute Linux boot-time cutoff to effect-capable children.
    ///
    /// # Errors
    ///
    /// Rejects zero, which cannot identify a valid post-boot deadline.
    pub fn with_effect_cutoff_boottime_milliseconds(
        mut self,
        cutoff_boottime_milliseconds: u64,
    ) -> Result<Self, MakerActorSupervisorError> {
        if cutoff_boottime_milliseconds == 0 {
            return Err(MakerActorSupervisorError::InvalidConfig);
        }
        self.effect_cutoff_boottime_milliseconds = Some(cutoff_boottime_milliseconds);
        Ok(self)
    }

    fn effect_cutoff_reached(&self) -> bool {
        self.effect_cutoff_boottime_milliseconds
            .is_some_and(|cutoff| boottime_milliseconds() >= cutoff)
    }

    /// Arms one exact submitted-effect pause in feature-gated fault tests.
    ///
    /// This API and its child environment injection do not exist in default
    /// production builds.
    ///
    /// # Errors
    ///
    /// Rejects an unknown submitted operation or a non-absolute marker path.
    #[cfg(feature = "test-crash-hooks")]
    pub fn with_test_pause_after_submitted(
        mut self,
        swap_id: SwapId,
        operation: impl Into<Box<str>>,
        marker: PathBuf,
    ) -> Result<Self, MakerActorSupervisorError> {
        let operation = operation.into();
        if !matches!(
            operation.as_ref(),
            "lez_initialize"
                | "lez_fund"
                | "zcash_fund"
                | "lez_revealing_claim"
                | "zcash_followup_claim"
                | "lez_followup_claim"
                | "claim_lez_tag15"
                | "sweep_monero_refund"
        ) || !marker.is_absolute()
        {
            return Err(MakerActorSupervisorError::InvalidConfig);
        }
        self.test_pause = Some(MakerActorTestPause {
            swap_id,
            operation,
            marker,
        });
        Ok(self)
    }
}

fn boottime_milliseconds() -> u64 {
    #[cfg(target_os = "linux")]
    let now = clock_gettime(ClockId::Boottime);
    // macOS has no CLOCK_BOOTTIME; its CLOCK_MONOTONIC keeps counting while
    // the machine sleeps, which is the property wanted here.
    #[cfg(target_os = "macos")]
    let now = clock_gettime(ClockId::Monotonic);
    let seconds = u64::try_from(now.tv_sec).unwrap_or(u64::MAX);
    let nanoseconds = u64::try_from(now.tv_nsec).unwrap_or(u64::MAX);
    seconds
        .saturating_mul(1_000)
        .saturating_add(nanoseconds / 1_000_000)
}

/// Cloneable one-way stop signal for an in-flight bounded actor cycle.
#[derive(Clone, Debug, Default)]
pub struct MakerActorSupervisorCancellation {
    cancelled: Arc<AtomicBool>,
}

impl MakerActorSupervisorCancellation {
    /// Creates an unset cancellation signal.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Requests cancellation. Repeated calls are idempotent.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    /// Reports whether cancellation has been requested.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }
}

/// Durable classification produced by one bounded scheduling cycle.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MakerActorSupervisorResolution {
    /// Actor remains live and is queued for its next bounded observation/effect.
    Requeued,
    /// Valid XMR authority is queued, but chain effects are explicitly not composed yet.
    Blocked,
    /// A transient process/dependency failure was durably backed off.
    Backoff,
    /// Actor reported an absorbing completed/refunded phase.
    Terminal,
    /// Deployment or output violated the supervisor contract.
    Failed,
}

/// Secret-free result of one claimed actor cycle.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct MakerActorSupervisorOutcome {
    swap_id: SwapId,
    generation: u64,
    resolution: MakerActorSupervisorResolution,
}

impl MakerActorSupervisorOutcome {
    /// Application swap processed by this cycle.
    #[must_use]
    pub const fn swap_id(&self) -> &SwapId {
        &self.swap_id
    }

    /// Exact monotonic lease generation used by this cycle.
    #[must_use]
    pub const fn generation(&self) -> u64 {
        self.generation
    }

    /// Durable scheduling result.
    #[must_use]
    pub const fn resolution(&self) -> MakerActorSupervisorResolution {
        self.resolution
    }
}

/// Failure to preserve the supervisor's durable scheduling contract.
#[derive(Debug, Error)]
pub enum MakerActorSupervisorError {
    /// Runtime bounds are absent or excessive.
    #[error("maker actor supervisor configuration is invalid")]
    InvalidConfig,
    /// A durable scheduling transition could not be completed safely.
    #[error("maker actor supervisor scheduling failed")]
    Scheduling(#[from] MakerActorProcessError),
}

/// Claims and runs at most one due actor under finite process/output bounds.
///
/// The pair-neutral scheduler first executes offline `status` from the exact
/// sealed deployment. It then chooses `activate`, `drive`, or BTC `recover`
/// from that output, while retaining one per-swap kernel lock across both
/// subprocesses. Every child identity is generation-fenced before waiting and
/// exact-cleared only after reap. Process failures become durable backoff or
/// failed states rather than escaping as an unowned lease.
///
/// # Errors
///
/// Returns an error only when the durable store/fence cannot safely complete;
/// actor deployment, process, timeout, and output failures are classified and
/// committed to the scheduler row.
pub fn supervise_one_due_maker_actor(
    store: &mut SqliteSwapStore,
    owner: MakerActorLeaseOwner,
    now: u64,
    config: &MakerActorSupervisorConfig,
) -> Result<Option<MakerActorSupervisorOutcome>, MakerActorSupervisorError> {
    supervise_one_due_maker_actor_until(
        store,
        owner,
        now,
        config,
        &MakerActorSupervisorCancellation::new(),
    )
}

/// Claims and runs at most one due actor with prompt cooperative cancellation.
///
/// Cancellation before claim performs no write. Cancellation after claim kills
/// and reaps the current isolated process group, exact-clears its child identity,
/// and durably backs off the leased row before returning.
///
/// # Errors
///
/// Returns an error only when the durable store/fence cannot safely complete.
pub fn supervise_one_due_maker_actor_until(
    store: &mut SqliteSwapStore,
    owner: MakerActorLeaseOwner,
    now: u64,
    config: &MakerActorSupervisorConfig,
    cancellation: &MakerActorSupervisorCancellation,
) -> Result<Option<MakerActorSupervisorOutcome>, MakerActorSupervisorError> {
    if cancellation.is_cancelled() || config.effect_cutoff_reached() {
        return Ok(None);
    }
    let Some(swap_id) = store.list_due_maker_actor_ids(now, 1)?.into_iter().next() else {
        return Ok(None);
    };
    let Some(lease) = store.claim_maker_actor(&swap_id, owner, now)? else {
        return Ok(None);
    };
    let claimed = match run_claimed_attempt(store, &lease, config, cancellation) {
        Ok(value) => value,
        Err(ClaimedAttemptError::Scheduling(error)) => return Err(error.into()),
    };
    resolve_claimed_attempt(store, &lease, now, config, claimed).map(Some)
}

/// Recovers and runs at most one abandoned durable actor lease.
///
/// A lease is eligible only when another owner holds it and this process can
/// acquire its exact per-swap kernel lock, proving that neither the old
/// coordinator nor any actor child still owns the inherited descriptor. A
/// lease of `owner` itself belongs to a live worker of this supervisor: it is
/// leased before its worker takes the lock, and in between the lock is free
/// without the lease being abandoned. The owner/generation transfer is one
/// durable compare-and-swap and the lock remains held through execution and
/// resolution, so the row is never exposed as queued or unowned in between.
///
/// # Errors
///
/// Returns an error when lock validation or a durable scheduling transition
/// cannot be completed safely.
pub fn supervise_one_abandoned_maker_actor(
    store: &mut SqliteSwapStore,
    owner: MakerActorLeaseOwner,
    now: u64,
    config: &MakerActorSupervisorConfig,
) -> Result<Option<MakerActorSupervisorOutcome>, MakerActorSupervisorError> {
    supervise_one_abandoned_maker_actor_until(
        store,
        owner,
        now,
        config,
        &MakerActorSupervisorCancellation::new(),
    )
}

/// Recovers and runs at most one abandoned lease with cooperative cancellation.
///
/// Cancellation before the durable generation transfer leaves the old lease
/// untouched. Cancellation after transfer resolves the new generation to a
/// finite durable backoff while retaining the exact lock.
///
/// # Errors
///
/// Returns an error when lock validation or a durable scheduling transition
/// cannot be completed safely.
pub fn supervise_one_abandoned_maker_actor_until(
    store: &mut SqliteSwapStore,
    owner: MakerActorLeaseOwner,
    now: u64,
    config: &MakerActorSupervisorConfig,
    cancellation: &MakerActorSupervisorCancellation,
) -> Result<Option<MakerActorSupervisorOutcome>, MakerActorSupervisorError> {
    if cancellation.is_cancelled() || config.effect_cutoff_reached() {
        return Ok(None);
    }
    for lease in store.list_leased_maker_actors()? {
        if cancellation.is_cancelled() || config.effect_cutoff_reached() {
            return Ok(None);
        }
        // Another worker of this supervisor claimed it and is about to lock it.
        if lease.owner() == owner {
            continue;
        }
        let held_lock = match ActorHeldLock::acquire(lease.record()) {
            Ok(lock) => lock,
            Err(MakerActorProcessError::LockUnavailable) => continue,
            Err(error) => return Err(error.into()),
        };
        if cancellation.is_cancelled() || config.effect_cutoff_reached() {
            return Ok(None);
        }
        let recovered = match store.recover_abandoned_maker_actor(&lease, &held_lock, owner, now) {
            Ok(recovered) => recovered,
            Err(MakerActorProcessError::LeaseConflict) => continue,
            Err(error) => return Err(error.into()),
        };
        let claimed =
            match run_claimed_attempt_with_lock(store, &recovered, held_lock, config, cancellation)
            {
                Ok(value) => value,
                Err(ClaimedAttemptError::Scheduling(error)) => return Err(error.into()),
            };
        return resolve_claimed_attempt(store, &recovered, now, config, claimed).map(Some);
    }
    Ok(None)
}

fn resolve_claimed_attempt(
    store: &mut SqliteSwapStore,
    lease: &MakerActorLeaseV1,
    now: u64,
    config: &MakerActorSupervisorConfig,
    claimed: ClaimedAttemptResult,
) -> Result<MakerActorSupervisorOutcome, MakerActorSupervisorError> {
    let ClaimedAttemptResult {
        attempt,
        progress,
        held_lock,
    } = claimed;
    let (durable, resolution) = match attempt {
        ClaimedAttempt::Requeue => (
            MakerActorAttemptResolution::Requeue {
                not_before: now.saturating_add(config.requeue_delay_seconds),
            },
            MakerActorSupervisorResolution::Requeued,
        ),
        ClaimedAttempt::Blocked => (
            MakerActorAttemptResolution::Requeue {
                not_before: now.saturating_add(
                    config
                        .requeue_delay_seconds
                        .max(XMR_BLOCKED_RECHECK_SECONDS),
                ),
            },
            MakerActorSupervisorResolution::Blocked,
        ),
        ClaimedAttempt::Backoff(failure_class) => {
            eprintln!(
                "maker actor {}: attempt backs off ({failure_class})",
                lease.record().swap_id().as_str()
            );
            // A lock held at the account's gate did not fail: it is looked
            // at again at the Node's own pace.
            let delay = if LEZ_LOCK_GATE_CLASSES.contains(&failure_class) {
                config.requeue_delay_seconds
            } else {
                config.failure_backoff_seconds
            };
            (
                MakerActorAttemptResolution::Backoff {
                    not_before: now.saturating_add(delay),
                    failure_class: failure_class.into(),
                },
                MakerActorSupervisorResolution::Backoff,
            )
        }
        ClaimedAttempt::Terminal => (
            MakerActorAttemptResolution::Terminal,
            MakerActorSupervisorResolution::Terminal,
        ),
        ClaimedAttempt::ManualActionCompleted => (
            MakerActorAttemptResolution::ManualActionCompleted,
            MakerActorSupervisorResolution::Terminal,
        ),
        ClaimedAttempt::Failed(failure_class) => (
            MakerActorAttemptResolution::Failed {
                failure_class: failure_class.into(),
            },
            MakerActorSupervisorResolution::Failed,
        ),
    };
    if let Some(progress) = progress.as_ref() {
        store.resolve_maker_actor_attempt_with_progress(lease, durable, progress, now)?;
    } else {
        store.resolve_maker_actor_attempt(lease, durable, now)?;
    }
    drop(held_lock);
    Ok(MakerActorSupervisorOutcome {
        swap_id: lease.record().swap_id().clone(),
        generation: lease.generation(),
        resolution,
    })
}

/// What each supervised swap's actor last did or waits for (#103 item 6),
/// for `maker_actor_monitor_v1`. In memory: the supervisor's workers and the
/// owner API run in one process, and the next attempt refills it after a
/// restart.
static LAST_OUTCOMES: std::sync::LazyLock<LastOutcomes> =
    std::sync::LazyLock::new(LastOutcomes::new);

/// The last outcome of `swap_id`'s actor this process saw, if any.
#[must_use]
pub fn maker_actor_last_outcome(swap_id: &SwapId) -> Option<ActorLastOutcomeV1> {
    LAST_OUTCOMES.get(swap_id.as_str())
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// Keeps one attempt's end as the swap's last outcome: the effect the actor
/// printed (with the wait it named), or the class the attempt failed by.
fn record_last_outcome(
    swap_id: &SwapId,
    command: &str,
    effect: Option<&[u8]>,
    failure: Option<&str>,
) {
    let outcome = match (effect, failure) {
        (_, Some(class)) => Some(ActorLastOutcomeV1::failed(command, class, unix_now())),
        (Some(effect), None) => serde_json::from_slice::<Value>(effect)
            .ok()
            .and_then(|value| ActorLastOutcomeV1::from_effect(command, &value, unix_now())),
        (None, None) => None,
    };
    if let Some(outcome) = outcome {
        LAST_OUTCOMES.record(swap_id.as_str(), outcome);
    }
}

/// One secret-free line per supervised effect, in the words both Nodes use
/// (`lez_actor_supervision::log_effect`).
fn log_effect(swap_id: &str, command: ActorEffectCommand, effect: &[u8]) {
    lez_actor_supervision::log_effect("maker actor", swap_id, command.name(), effect);
}

enum ClaimedAttempt {
    Requeue,
    Blocked,
    Backoff(&'static str),
    Terminal,
    ManualActionCompleted,
    Failed(&'static str),
}

struct ClaimedAttemptResult {
    attempt: ClaimedAttempt,
    progress: Option<MakerActorProgressObservationV1>,
    held_lock: Option<ActorHeldLock>,
}

enum ClaimedAttemptError {
    Scheduling(MakerActorProcessError),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ActorEffectCommand {
    Activate,
    Drive,
    Claim,
    Recover,
}

impl ActorEffectCommand {
    const fn name(self) -> &'static str {
        match self {
            Self::Activate => "activate",
            Self::Drive => "drive",
            Self::Claim => "claim",
            Self::Recover => "recover",
        }
    }
}

#[derive(Clone, Copy)]
enum ActorInvocation {
    Status,
    Effect(ActorEffectCommand),
}

impl ActorInvocation {
    const fn name(self) -> &'static str {
        match self {
            Self::Status => "status",
            Self::Effect(command) => command.name(),
        }
    }

    const fn is_effect(self) -> bool {
        matches!(self, Self::Effect(_))
    }
}

fn run_claimed_attempt(
    store: &mut SqliteSwapStore,
    lease: &MakerActorLeaseV1,
    config: &MakerActorSupervisorConfig,
    cancellation: &MakerActorSupervisorCancellation,
) -> Result<ClaimedAttemptResult, ClaimedAttemptError> {
    let held_lock = match ActorHeldLock::acquire(lease.record()) {
        Ok(lock) => lock,
        Err(MakerActorProcessError::LockUnavailable) => {
            return Ok(ClaimedAttemptResult {
                attempt: ClaimedAttempt::Backoff("actor_lock_unavailable"),
                progress: None,
                held_lock: None,
            });
        }
        Err(_) => {
            return Ok(ClaimedAttemptResult {
                attempt: ClaimedAttempt::Failed("actor_lock_invalid"),
                progress: None,
                held_lock: None,
            });
        }
    };
    run_claimed_attempt_with_lock(store, lease, held_lock, config, cancellation)
}

#[allow(
    clippy::too_many_lines,
    reason = "one attempt read in order: status, decision, effect, and its last outcome kept"
)]
fn run_claimed_attempt_with_lock(
    store: &mut SqliteSwapStore,
    lease: &MakerActorLeaseV1,
    held_lock: ActorHeldLock,
    config: &MakerActorSupervisorConfig,
    cancellation: &MakerActorSupervisorCancellation,
) -> Result<ClaimedAttemptResult, ClaimedAttemptError> {
    if cancellation.is_cancelled() {
        return Ok(ClaimedAttemptResult {
            attempt: ClaimedAttempt::Backoff("actor_cancelled"),
            progress: None,
            held_lock: Some(held_lock),
        });
    }
    if config.effect_cutoff_reached() {
        return Ok(ClaimedAttemptResult {
            attempt: ClaimedAttempt::Backoff("actor_effect_cutoff"),
            progress: None,
            held_lock: Some(held_lock),
        });
    }
    let manual_action = store
        .claim_maker_actor_manual_action(lease)
        .map_err(ClaimedAttemptError::Scheduling)?
        .map(|action| action.action());
    let mut progress = None;
    // The command whose failure an attempt resolves by, for its last outcome.
    let mut attempted = ActorInvocation::Status.name();
    let attempt = (|| {
        let status = match run_child(
            store,
            lease,
            &held_lock,
            ActorInvocation::Status,
            config,
            cancellation,
        ) {
            Ok(output) => output,
            Err(ChildRunError::Retry(class)) => return Ok(ClaimedAttempt::Backoff(class)),
            Err(ChildRunError::Fail(class)) => return Ok(ClaimedAttempt::Failed(class)),
            Err(ChildRunError::Scheduling(error)) => {
                return Err(ClaimedAttemptError::Scheduling(error));
            }
        };
        let Ok(parsed_status) = parse_status(&status, lease.record().manifest().kind()) else {
            return Ok(ClaimedAttempt::Failed("actor_output_invalid"));
        };
        let ParsedStatus {
            decision: status_decision,
            progress: status_progress,
            revision: status_revision,
        } = parsed_status;
        progress = Some(status_progress);
        if matches!(status_decision, StatusDecision::Blocked) && manual_action.is_none() {
            return Ok(ClaimedAttempt::Blocked);
        }
        let command = match attempt_command(
            lease.record().manifest().kind(),
            manual_action,
            status_decision,
            lease.record().attempt_count(),
        ) {
            Ok(command) => command,
            Err(attempt) => return Ok(attempt),
        };
        if activation_held(lease.record().manifest().kind(), command) {
            attempted = command.name();
            return Ok(ClaimedAttempt::Backoff("test_hook_activation_held"));
        }
        if let Some(class) = zec_funding_held_back(store, lease, command, &status) {
            attempted = command.name();
            return Ok(ClaimedAttempt::Backoff(class));
        }
        let lock_admitted = match lez_lock_held_back(store, lease, config, command, &status) {
            Ok(lock_admitted) => lock_admitted,
            Err(class) => {
                attempted = command.name();
                return Ok(ClaimedAttempt::Backoff(class));
            }
        };
        let admitted = match effect_held_back(store, lease, config, command, &status) {
            Ok(admitted) => admitted,
            Err(class) => return Ok(ClaimedAttempt::Backoff(class)),
        };
        attempted = command.name();
        let run = run_child_until(
            store,
            lease,
            &held_lock,
            ActorInvocation::Effect(command),
            config,
            cancellation,
            admitted.as_ref(),
        );
        // The admission of this swap's LEZ claim, if the gate made one, lasts as
        // long as this attempt: submitted, the claim's own in-flight marker holds
        // the others now; not submitted, it holds nothing. An attempt stopped at
        // its timeout may have sent the claim without writing that marker: its
        // admission then holds for its recorded hold from the stop (review 5,
        // item 3).
        match (&run, admitted.as_ref()) {
            (Err(ChildRunError::Retry("actor_timeout")), Some(admitted)) => admitted.renew_now(),
            _ => release_lez_claim_admission(lease),
        }
        if lock_admitted {
            settle_lez_lock(store, lease, config, run.as_ref().ok().map(Vec::as_slice));
        }
        let effect = match run {
            Ok(output) => output,
            Err(ChildRunError::Retry(class)) => return Ok(ClaimedAttempt::Backoff(class)),
            Err(ChildRunError::Fail(class)) => return Ok(ClaimedAttempt::Failed(class)),
            Err(ChildRunError::Scheduling(error)) => {
                return Err(ClaimedAttemptError::Scheduling(error));
            }
        };
        let Ok(parsed_effect) = parse_effect(&effect, command, lease.record().manifest().kind())
        else {
            return Ok(ClaimedAttempt::Failed("actor_output_invalid"));
        };
        log_effect(lease.record().swap_id().as_str(), command, &effect);
        record_last_outcome(
            lease.record().swap_id(),
            command.name(),
            Some(&effect),
            None,
        );
        if status_revision.is_some_and(|revision| parsed_effect.revision < revision) {
            return Ok(ClaimedAttempt::Failed("actor_output_invalid"));
        }
        progress = Some(parsed_effect.progress);
        match (parsed_effect.terminal, manual_action) {
            (true, Some(_)) => Ok(ClaimedAttempt::ManualActionCompleted),
            (true, None) => Ok(ClaimedAttempt::Terminal),
            (false, _) => Ok(ClaimedAttempt::Requeue),
        }
    })()?;
    if let ClaimedAttempt::Backoff(class) | ClaimedAttempt::Failed(class) = attempt {
        record_last_outcome(lease.record().swap_id(), attempted, None, Some(class));
    }
    Ok(ClaimedAttemptResult {
        attempt,
        progress,
        held_lock: Some(held_lock),
    })
}

/// Whether the devnet's test hook `hold-zec-activations` holds back this
/// attempt: a Zcash actor's activation while the flag file is present (the
/// scenario zec-activate-after-expiry stops the Maker between the take and the
/// activation). Always false without the `test-hooks` feature.
fn activation_held(kind: MakerActorKindV1, command: ActorEffectCommand) -> bool {
    #[cfg(feature = "test-hooks")]
    return kind == MakerActorKindV1::Zcash
        && command == ActorEffectCommand::Activate
        && test_hooks::flag("hold-zec-activations");
    #[cfg(not(feature = "test-hooks"))]
    {
        let _ = (kind, command);
        false
    }
}

/// The devnet's test hooks: files in the directory `LEZ_TEST_HOOKS_DIR`
/// names, read on every use. Built only with the `test-hooks` feature, which
/// the devnet's build enables and no release build does: a Node built without
/// it has none of this.
#[cfg(feature = "test-hooks")]
pub(super) mod test_hooks {
    use std::path::PathBuf;

    // A release build (the release workflows and packagers set
    // LEZ_RELEASE_BUILD) cannot carry the test hooks: it does not compile.
    const _: () = assert!(
        option_env!("LEZ_RELEASE_BUILD").is_none(),
        "the devnet test hooks (feature test-hooks) are never part of a release build (LEZ_RELEASE_BUILD)"
    );

    fn file(name: &str) -> Option<PathBuf> {
        std::env::var_os("LEZ_TEST_HOOKS_DIR").map(|directory| PathBuf::from(directory).join(name))
    }

    /// A flag file that is present.
    pub(crate) fn flag(name: &str) -> bool {
        file(name).is_some_and(|path| path.exists())
    }
}

/// The effect one attempt runs: the owner's queued action if there is one,
/// else what the actor's status decided; an attempt with nothing to run ends
/// as the status says (blocked or terminal).
///
/// A Bitcoin Maker's refund request never stops it observing the Taker's
/// revealing claim. Bitcoin cannot expire a claim: one withheld past the
/// claim window can still be mined before the Maker's refund, and then it
/// has spent the Maker's lock, `recover` can only wait, and the Maker is paid
/// only by taking the secret to its LEZ claim before the Taker's later refund
/// time (#103 item 14, 2026-11-11: 332 recovers past that time). So with both
/// legs locked the request alternates with the claim's observation, as the
/// closed window does on its own, and once the claim is projected it waits
/// behind the Maker's follow-up claim, which `recover` has no transition for.
fn attempt_command(
    kind: MakerActorKindV1,
    manual_action: Option<MakerActorManualAction>,
    status_decision: StatusDecision,
    attempt_count: u64,
) -> Result<ActorEffectCommand, ClaimedAttempt> {
    let observe_then_recover = || {
        if attempt_count.is_multiple_of(2) {
            ActorEffectCommand::Drive
        } else {
            ActorEffectCommand::Recover
        }
    };
    match (manual_action, status_decision) {
        (
            Some(MakerActorManualAction::Refund),
            StatusDecision::ObserveThenRecover
            | StatusDecision::ObserveClaim {
                claim_projected: false,
            },
        )
        | (None, StatusDecision::ObserveThenRecover) => Ok(observe_then_recover()),
        (
            Some(MakerActorManualAction::Refund),
            StatusDecision::ObserveClaim {
                claim_projected: true,
            },
        )
        | (None, StatusDecision::ObserveClaim { .. }) => Ok(ActorEffectCommand::Drive),
        (Some(action), _) => Ok(manual_effect_command(kind, action)),
        (None, StatusDecision::Blocked) => Err(ClaimedAttempt::Blocked),
        (None, StatusDecision::Terminal) => Err(ClaimedAttempt::Terminal),
        (None, StatusDecision::Run(command)) => Ok(command),
    }
}

const fn manual_effect_command(
    kind: MakerActorKindV1,
    action: MakerActorManualAction,
) -> ActorEffectCommand {
    match (kind, action) {
        (MakerActorKindV1::Bitcoin, MakerActorManualAction::Claim) => ActorEffectCommand::Drive,
        (MakerActorKindV1::Monero | MakerActorKindV1::Zcash, MakerActorManualAction::Claim) => {
            ActorEffectCommand::Claim
        }
        (_, MakerActorManualAction::Refund) => ActorEffectCommand::Recover,
    }
}

enum ChildRunError {
    Retry(&'static str),
    Fail(&'static str),
    Scheduling(MakerActorProcessError),
}

fn ensure_invocation_admitted(
    invocation: ActorInvocation,
    config: &MakerActorSupervisorConfig,
    cancellation: &MakerActorSupervisorCancellation,
) -> Result<(), ChildRunError> {
    if cancellation.is_cancelled() {
        return Err(ChildRunError::Retry("actor_cancelled"));
    }
    if invocation.is_effect() && config.effect_cutoff_reached() {
        return Err(ChildRunError::Retry("actor_effect_cutoff"));
    }
    Ok(())
}

fn run_child(
    store: &mut SqliteSwapStore,
    lease: &MakerActorLeaseV1,
    held_lock: &ActorHeldLock,
    invocation: ActorInvocation,
    config: &MakerActorSupervisorConfig,
    cancellation: &MakerActorSupervisorCancellation,
) -> Result<Vec<u8>, ChildRunError> {
    run_child_until(
        store,
        lease,
        held_lock,
        invocation,
        config,
        cancellation,
        None,
    )
}

/// [`run_child`] for an admitted LEZ claim too: past its admission bound it is
/// stopped while another swap waits at the gate (review 4, L2; review 5,
/// item 3).
fn run_child_until(
    store: &mut SqliteSwapStore,
    lease: &MakerActorLeaseV1,
    held_lock: &ActorHeldLock,
    invocation: ActorInvocation,
    config: &MakerActorSupervisorConfig,
    cancellation: &MakerActorSupervisorCancellation,
    admitted: Option<&AdmittedLezClaim>,
) -> Result<Vec<u8>, ChildRunError> {
    ensure_invocation_admitted(invocation, config, cancellation)?;
    let actor_command = invocation.name();
    let deployment_failure = |error| classify_deployment(&error, lease, actor_command);
    let artifacts = prepare_maker_actor(lease.record()).map_err(deployment_failure)?;
    let transfers_lock =
        lease.record().manifest().kind() == MakerActorKindV1::Monero && invocation.is_effect();
    let mut command = if transfers_lock {
        artifacts.into_effect_command(held_lock)
    } else {
        artifacts.into_command(held_lock)
    }
    .map_err(deployment_failure)?;
    ensure_invocation_admitted(invocation, config, cancellation)?;
    command
        .args(["--config-fd", "196", actor_command])
        .env_clear()
        // The one variable an actor keeps: where systemd put this unit's
        // credentials, so a role key named there passes its reader's rule.
        .envs(std::env::var_os("CREDENTIALS_DIRECTORY").map(|dir| ("CREDENTIALS_DIRECTORY", dir)))
        .current_dir("/")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0);
    // The actor's trace is its only account of why an attempt returned without
    // an effect. With a cleared environment and no stderr the Maker's actor
    // could not be traced at all, while the Taker's always could.
    if let Ok(trace) = std::env::var("LEZ_BTC_ACTOR_TRACE") {
        command
            .env("LEZ_BTC_ACTOR_TRACE", trace)
            .stderr(Stdio::inherit());
    }
    if !transfers_lock {
        command.stdin(Stdio::null());
    }
    #[cfg(feature = "test-crash-hooks")]
    if config.test_pause.as_ref().is_some_and(|pause| {
        pause.swap_id == *lease.record().swap_id()
            && matches!(
                (actor_command, pause.operation.as_ref()),
                ("claim", "claim_lez_tag15" | "lez_followup_claim")
                    | ("recover", "sweep_monero_refund")
                    | (
                        "drive",
                        "lez_initialize"
                            | "lez_fund"
                            | "zcash_fund"
                            | "lez_revealing_claim"
                            | "zcash_followup_claim"
                            | "lez_followup_claim"
                    )
            )
    }) {
        let pause = config.test_pause.as_ref().expect("matching test pause");
        command
            .env(
                "LEZ_ACTOR_TEST_PAUSE_AFTER_SUBMITTED",
                pause.operation.as_ref(),
            )
            .env("LEZ_ACTOR_TEST_PAUSE_MARKER", &pause.marker);
    }
    ensure_invocation_admitted(invocation, config, cancellation)?;
    let mut child = command
        .spawn()
        .map_err(|_| ChildRunError::Retry("actor_spawn_failed"))?;
    let pid = child.id();
    let Some(stdout) = child.stdout.take() else {
        kill_and_reap(&mut child);
        return Err(ChildRunError::Fail("actor_output_invalid"));
    };
    let Ok(start_ticks) = child_start_ticks(pid) else {
        kill_and_reap(&mut child);
        return Err(ChildRunError::Retry("actor_identity_unavailable"));
    };
    if let Err(error) = store.record_maker_actor_child(lease, pid, start_ticks) {
        kill_and_reap(&mut child);
        return Err(ChildRunError::Scheduling(error));
    }
    let maximum = config.max_output_bytes;
    let Ok(reader) = thread::Builder::new()
        .name("lez-maker-actor-output".to_owned())
        .spawn(move || read_bounded_and_drain(stdout, maximum))
    else {
        kill_and_reap(&mut child);
        store
            .clear_maker_actor_child(lease, pid, start_ticks)
            .map_err(ChildRunError::Scheduling)?;
        return Err(ChildRunError::Retry("actor_output_unavailable"));
    };
    let status = wait_for_child(&mut child, invocation, config, cancellation, admitted);
    let output = match reader.join() {
        Ok(result) => result.map_err(|_| ChildRunError::Fail("actor_output_invalid")),
        Err(_) => Err(ChildRunError::Fail("actor_output_invalid")),
    };
    store
        .clear_maker_actor_child(lease, pid, start_ticks)
        .map_err(ChildRunError::Scheduling)?;
    let status = status?;
    let output = output?;
    if !status.success() {
        return Err(classify_exit(status));
    }
    if output.len() > maximum || output.is_empty() {
        return Err(ChildRunError::Fail("actor_output_invalid"));
    }
    Ok(output)
}

fn classify_deployment(
    error: &MakerActorProcessError,
    lease: &MakerActorLeaseV1,
    actor_command: &str,
) -> ChildRunError {
    match error {
        MakerActorProcessError::ArtifactPreparation | MakerActorProcessError::LockInheritance => {
            ChildRunError::Retry("actor_spawn_failed")
        }
        _ => {
            // A permanent failure says which check refused it: the class alone
            // does not, and the schedule stays failed until an operator acts.
            eprintln!(
                "maker actor {}: {actor_command} attempt fails (actor_deployment_invalid: {error})",
                lease.record().swap_id().as_str()
            );
            ChildRunError::Fail("actor_deployment_invalid")
        }
    }
}

/// Removes every Zcash swap's LEZ-claim admission marker. For a starting
/// supervisor, when no claim attempt can be running: a marker then is a crashed
/// Node's and must hold nothing (review 4, L2).
pub fn clear_maker_lez_claim_admissions(store: &SqliteSwapStore) {
    #[cfg(feature = "pair-zec")]
    if let Ok(records) = store.list_maker_actor_processes() {
        for record in records
            .iter()
            .filter(|record| record.manifest().kind() == MakerActorKindV1::Zcash)
        {
            zec_reference_actor::record_lez_claim_admitted(
                record.manifest().state_database_path(),
                None,
            );
        }
    }
    #[cfg(not(feature = "pair-zec"))]
    let _ = store;
}

/// Removes this swap's LEZ-claim admission marker (review 3, item 4).
fn release_lez_claim_admission(lease: &MakerActorLeaseV1) {
    #[cfg(feature = "pair-zec")]
    if lease.record().manifest().kind() == MakerActorKindV1::Zcash {
        zec_reference_actor::record_lez_claim_admitted(
            lease.record().manifest().state_database_path(),
            None,
        );
    }
    #[cfg(not(feature = "pair-zec"))]
    let _ = lease;
}

/// Why an effect waits this attempt, if it does: the effect cutoff, or the
/// one-Maker-LEZ-claim-in-flight gate — named
/// `lez_revealing_claim_held_near_refund` (a stable reason identifier; the
/// held claim is the Maker's follow-up LEZ claim) once the held swap's own LEZ
/// refund time is near, with the holder named beside its state for the
/// monitor; `lez_claim_waits_for_earlier_refund` while no claim is in flight
/// and another swap's claim with an earlier LEZ refund time goes first.
///
/// `Ok(Some(admitted))`: the gate admitted this swap's LEZ claim.
fn effect_held_back(
    store: &SqliteSwapStore,
    lease: &MakerActorLeaseV1,
    config: &MakerActorSupervisorConfig,
    command: ActorEffectCommand,
    status: &[u8],
) -> Result<Option<AdmittedLezClaim>, &'static str> {
    if config.effect_cutoff_reached() {
        return Err("actor_effect_cutoff");
    }
    let mut admitted = None;
    match revealing_claim_held_back(
        store,
        lease,
        command,
        status,
        config.attempt_timeout,
        &mut admitted,
    ) {
        RevealingClaimHold::Open => Ok(admitted),
        RevealingClaimHold::Held => Err("lez_revealing_claim_in_flight"),
        RevealingClaimHold::HeldNearRefund => Err("lez_revealing_claim_held_near_refund"),
        RevealingClaimHold::WaitsForEarlierRefund => Err("lez_claim_waits_for_earlier_refund"),
    }
}

/// A LEZ claim the gate admitted: its admission marker, renewed while it runs
/// past its bound with no other swap waiting, and the other Zcash swaps'
/// states, whose waiting markers end that renewal.
#[cfg(feature = "pair-zec")]
#[derive(Debug)]
struct AdmittedLezClaim {
    bound_deadline: Instant,
    own_state: std::path::PathBuf,
    peers: Vec<std::path::PathBuf>,
    lez_refund_at_ms: u64,
    hold_ms: u64,
}

#[cfg(feature = "pair-zec")]
impl AdmittedLezClaim {
    fn another_waits(&self) -> bool {
        let now_ms = unix_now_ms();
        self.peers.iter().any(|peer| {
            zec_reference_actor::lez_claim_waiting_refund_at_ms(peer)
                .is_some_and(|refund_at_ms| refund_at_ms > now_ms)
        })
    }

    /// Renews the admission at most once a second.
    fn renew(&self) {
        if zec_reference_actor::lez_claim_admission(&self.own_state)
            .is_none_or(|admission| admission.admitted_at_ms.saturating_add(1_000) <= unix_now_ms())
        {
            self.renew_now();
        }
    }

    fn renew_now(&self) {
        zec_reference_actor::record_lez_claim_admitted(
            &self.own_state,
            Some(zec_reference_actor::LezClaimAdmission {
                lez_refund_at_ms: self.lez_refund_at_ms,
                admitted_at_ms: unix_now_ms(),
                hold_ms: Some(self.hold_ms),
            }),
        );
    }
}

/// Without the Zcash pair the gate admits nothing.
#[cfg(not(feature = "pair-zec"))]
#[derive(Debug)]
struct AdmittedLezClaim {
    bound_deadline: Instant,
}

#[cfg(not(feature = "pair-zec"))]
#[allow(
    clippy::unused_self,
    reason = "the Zcash pair's admission has the same shape"
)]
impl AdmittedLezClaim {
    const fn another_waits(&self) -> bool {
        false
    }

    const fn renew(&self) {}

    const fn renew_now(&self) {}
}

#[cfg(feature = "pair-zec")]
fn unix_now_ms() -> u64 {
    u64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
    )
    .unwrap_or(u64::MAX)
}

/// The one-LEZ-claim gate's answer for one effect (always open without the
/// Zcash pair).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[cfg_attr(not(feature = "pair-zec"), allow(dead_code))]
enum RevealingClaimHold {
    Open,
    Held,
    HeldNearRefund,
    /// No claim is in flight, and another swap's claim waits with an earlier
    /// LEZ refund time: it goes first.
    WaitsForEarlierRefund,
}

/// The Maker settles every Zcash swap as one LEZ account: its LEZ claims (the
/// follow-up claim in `TakerSellsLez`, with the preimage read from the Taker's
/// Zcash claim) are planned at that account's committed nonce, so one is in
/// flight at a time (FINDINGS 24). A Maker LEZ claim (`claim_lez`) waits
/// while another non-terminal Zcash actor holds its in-flight marker —
/// written when its claim is submitted, removed when the claim is final or
/// can no longer land — until that swap's LEZ refund time, which the marker
/// records: past it the escrow claim cannot be included any more and takes
/// no nonce (a marker that records no time holds until it is removed).
///
/// Waiting claims go in LEZ refund order, not arrival order: each records its
/// swap's LEZ refund time in its waiting marker before it looks at the
/// others, and with no claim in flight a claim still waits while another
/// swap's waiting marker names an earlier refund time (ties by swap id). A
/// waiting marker past its refund time, or of a swap the schedule ended,
/// failed, or backed off for a reason other than this gate (its claim
/// attempt failed before it was submitted), orders nothing
/// ([`waiting_claim_orders`]); its next attempt at the gate orders it again.
#[cfg(feature = "pair-zec")]
#[allow(
    clippy::too_many_lines,
    reason = "the gate reads every peer marker in one pass: in flight, admitted, waiting"
)]
fn revealing_claim_held_back(
    store: &SqliteSwapStore,
    lease: &MakerActorLeaseV1,
    command: ActorEffectCommand,
    status: &[u8],
    attempt_timeout: Duration,
    admitted: &mut Option<AdmittedLezClaim>,
) -> RevealingClaimHold {
    let manifest = lease.record().manifest();
    if manifest.kind() != MakerActorKindV1::Zcash {
        return RevealingClaimHold::Open;
    }
    // The supervisor's workers are threads of this process: one gate decision
    // and its admission write at a time, so two workers can never both read
    // the others before either announced its admission (review 4, L1).
    let _gate = account_gate::LEZ_ACCOUNT_GATE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let gate_started = Instant::now();
    let own_state = manifest.state_database_path();
    let status = serde_json::from_slice::<Value>(status).ok();
    let next_action = status
        .as_ref()
        .and_then(|value| value.get("next_action"))
        .and_then(Value::as_str);
    if !submits_maker_lez_claim(command, next_action) {
        zec_reference_actor::record_revealing_claim_holder(own_state, None);
        zec_reference_actor::record_lez_claim_waiting(own_state, None);
        zec_reference_actor::record_lez_claim_admitted(own_state, None);
        return RevealingClaimHold::Open;
    }
    let read = |key: &str| {
        status
            .as_ref()
            .and_then(|value| value.get(key))
            .and_then(Value::as_u64)
    };
    // This swap's own claim is in flight: it holds the nonce and must be
    // followed to final to release it. Holding it behind a waiting claim with
    // an earlier refund time deadlocked both (devnet, zec-concurrent selling
    // LEZ, 2026-11-18): the waiting claim waits for this nonce.
    if zec_reference_actor::revealing_claim_in_flight_marker(own_state)
        .is_some_and(|marker| marker.is_file())
    {
        zec_reference_actor::record_revealing_claim_holder(own_state, None);
        zec_reference_actor::record_lez_claim_waiting(own_state, None);
        zec_reference_actor::record_lez_claim_admitted(own_state, None);
        return RevealingClaimHold::Open;
    }
    // Announced before the others are read: of two claims arriving at once,
    // at least one sees the other.
    let own_refund_at_ms = read("lez_refund_at_ms").unwrap_or(u64::MAX);
    // A previous admission of this swap's claim is over: this is its next attempt.
    zec_reference_actor::record_lez_claim_admitted(own_state, None);
    zec_reference_actor::record_lez_claim_waiting(own_state, Some(own_refund_at_ms));
    let Ok(records) = store.list_maker_actor_processes() else {
        // Unknown peers: hold the claim back rather than race a nonce.
        return RevealingClaimHold::Held;
    };
    let peers = || {
        records.iter().filter(|record| {
            record.swap_id() != manifest.swap_id()
                && record.manifest().kind() == MakerActorKindV1::Zcash
                && record.schedule_state() != lez_swap_store::MakerActorScheduleState::Terminal
        })
    };
    let now_ms = u64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
    )
    .unwrap_or(u64::MAX);
    // An admission holds the others for one attempt's bound, at most half the
    // profile's margin (review 4, L2), plus the time to stop the child.
    let bound_ms = admission_bound_ms(attempt_timeout, read("required_margin_ms"));
    let own_hold_ms = bound_ms.saturating_add(ADMISSION_STOP_GRACE_MS);
    // A submitted claim holds the others for one admission bound from its
    // submission, and no longer than its swap's LEZ refund time: time for it
    // to be included, which is what takes the nonce. It is not held until
    // the claim is final (issue #176): on a network whose finality takes
    // longer than the margin the next claim would miss its own window. A
    // claim still pending after the bound costs the next claim one re-plan
    // at the nonce, never funds. A failed swap is driven no more: its marker
    // holds for the same bound after the failure (review 5, item 1), and an
    // old-format marker without a time not at all (review 3, item 3). The
    // actor removes its marker itself where its claim can no longer land.
    let in_flight = peers().find(|record| other_lez_claim_holds(record, own_hold_ms, now_ms));
    let earlier = in_flight.is_none().then(|| {
        peers().find(|record| {
            waiting_claim_orders(record.schedule_state(), record.last_failure_class())
                && zec_reference_actor::lez_claim_waiting_refund_at_ms(
                    record.manifest().state_database_path(),
                )
                .is_some_and(|refund_at_ms| {
                    waits_behind(
                        (own_refund_at_ms, manifest.swap_id().as_str()),
                        (refund_at_ms, record.swap_id().as_str()),
                        now_ms,
                    )
                })
        })
    });
    let blocker = in_flight.or(earlier.flatten());
    let refund_and_attention_ms =
        read("lez_refund_at_ms").zip(read("revealing_claim_hold_attention_ms"));
    let hold = match claim_hold(blocker.is_some(), refund_and_attention_ms, now_ms) {
        RevealingClaimHold::Held if in_flight.is_none() => {
            RevealingClaimHold::WaitsForEarlierRefund
        }
        hold => hold,
    };
    if hold == RevealingClaimHold::Open {
        // Announced before the others are read again: of two workers admitting at
        // once, the one admitted later (ties by swap id) sees the other and yields.
        zec_reference_actor::record_lez_claim_admitted(
            own_state,
            Some(zec_reference_actor::LezClaimAdmission {
                lez_refund_at_ms: own_refund_at_ms,
                admitted_at_ms: now_ms,
                hold_ms: Some(own_hold_ms),
            }),
        );
        // Within this process the gate's lock already orders them; this covers
        // an admission written by another process sharing the swaps' state.
        let admitted_before = peers().any(|record| {
            record.schedule_state() != lez_swap_store::MakerActorScheduleState::Failed
                && zec_reference_actor::lez_claim_admission(record.manifest().state_database_path())
                    .is_some_and(|admission| {
                        admission_holds(admission, own_hold_ms, now_ms)
                            && yields_to_admission(
                                (admission.admitted_at_ms, record.swap_id().as_str()),
                                (now_ms, manifest.swap_id().as_str()),
                            )
                    })
        });
        if admitted_before {
            zec_reference_actor::record_lez_claim_admitted(own_state, None);
            zec_reference_actor::record_revealing_claim_holder(own_state, None);
            return RevealingClaimHold::Held;
        }
    }
    let Some(holder) = blocker.filter(|_| hold == RevealingClaimHold::HeldNearRefund) else {
        zec_reference_actor::record_revealing_claim_holder(own_state, None);
        if hold == RevealingClaimHold::Open {
            // Read after the gate's lock was taken: waiting for it does not
            // shorten the bound.
            *admitted = Some(AdmittedLezClaim {
                bound_deadline: gate_started + Duration::from_millis(bound_ms),
                own_state: own_state.to_path_buf(),
                peers: peers()
                    .map(|record| record.manifest().state_database_path().to_path_buf())
                    .collect(),
                lez_refund_at_ms: own_refund_at_ms,
                hold_ms: own_hold_ms,
            });
        }
        return hold;
    };
    let holder = holder.swap_id().as_str();
    if zec_reference_actor::revealing_claim_holder(own_state).as_deref() != Some(holder) {
        eprintln!(
            "maker {}: LEZ claim held behind swap {holder}'s near this swap's LEZ refund time; needs attention (lez_revealing_claim_held_near_refund)",
            manifest.swap_id().as_str()
        );
    }
    zec_reference_actor::record_revealing_claim_holder(own_state, Some(holder));
    RevealingClaimHold::HeldNearRefund
}

/// Whether another Zcash swap's LEZ claim holds this Node's next LEZ
/// transaction at `now_ms`: admitted on another worker and about to be
/// signed (review 3, item 4), or submitted and within its hold
/// ([`submitted_claim_holds`]).
#[cfg(feature = "pair-zec")]
fn other_lez_claim_holds(
    record: &lez_swap_store::MakerActorProcessRecordV1,
    default_hold_ms: u64,
    now_ms: u64,
) -> bool {
    let state = record.manifest().state_database_path();
    let failed = record.schedule_state() == lez_swap_store::MakerActorScheduleState::Failed;
    // A failed swap's attempt is over: its admission holds nothing.
    if !failed
        && zec_reference_actor::lez_claim_admission(state)
            .is_some_and(|admission| admission_holds(admission, default_hold_ms, now_ms))
    {
        return true;
    }
    zec_reference_actor::revealing_claim_in_flight_marker(state)
        .is_some_and(|marker| marker.is_file())
        && submitted_claim_holds(
            failed,
            zec_reference_actor::revealing_claim_in_flight_refund_at_ms(state),
            zec_reference_actor::revealing_claim_in_flight_submitted_at_ms(state),
            record.updated_at().saturating_mul(1000),
            default_hold_ms,
            now_ms,
        )
}

/// Whether a submitted LEZ claim (its in-flight marker present) holds the
/// account's next transaction at `now_ms`: until the LEZ refund time its
/// marker records (past it the block builder drops the claim without taking
/// the nonce), and for `hold_ms` from when its current bytes were first
/// submitted (`submitted_at_ms`), or, in a failed swap, from the failure
/// (`failed_at_ms`). A marker that records no submission time (written before
/// issue #176) holds until the refund time, one without a refund time until
/// it is removed, and neither holds anything once its swap failed.
#[cfg(feature = "pair-zec")]
const fn submitted_claim_holds(
    failed: bool,
    refund_at_ms: Option<u64>,
    submitted_at_ms: Option<u64>,
    failed_at_ms: u64,
    hold_ms: u64,
    now_ms: u64,
) -> bool {
    if !in_flight_claim_holds(refund_at_ms, now_ms) {
        return false;
    }
    if failed {
        return refund_at_ms.is_some() && failed_at_ms.saturating_add(hold_ms) > now_ms;
    }
    match submitted_at_ms {
        Some(submitted_at_ms) => submitted_at_ms.saturating_add(hold_ms) > now_ms,
        None => true,
    }
}

/// The longest a submitted LEZ claim holds the account's next transaction
/// under a profile whose required margin is `required_margin_ms`: the
/// longest attempt bound ([`admission_bound_ms`] at the longest attempt
/// timeout a Node accepts) and the stop grace. The capacity is sized with it.
#[cfg(feature = "pair-zec")]
pub(crate) fn lez_claim_hold_bound_ms(required_margin_ms: u64) -> u64 {
    admission_bound_ms(MAX_ATTEMPT_TIMEOUT, Some(required_margin_ms))
        .saturating_add(ADMISSION_STOP_GRACE_MS)
}

/// Whether a LEZ claim of another Zcash swap is waiting at the gate,
/// admitted, or submitted and within its hold: no lock is planned or sent
/// then (ADR 0219). Unknown peers read as a claim pending.
#[cfg(feature = "pair-zec")]
fn lez_claim_pending(store: &SqliteSwapStore, swap_id: &SwapId, attempt_timeout: Duration) -> bool {
    let Ok(records) = store.list_maker_actor_processes() else {
        return true;
    };
    let now_ms = unix_now_ms();
    let default_hold_ms =
        admission_bound_ms(attempt_timeout, None).saturating_add(ADMISSION_STOP_GRACE_MS);
    records
        .iter()
        .filter(|record| {
            record.swap_id() != swap_id
                && record.manifest().kind() == MakerActorKindV1::Zcash
                && record.schedule_state() != lez_swap_store::MakerActorScheduleState::Terminal
        })
        .any(|record| {
            other_lez_claim_holds(record, default_hold_ms, now_ms)
                || (waiting_claim_orders(record.schedule_state(), record.last_failure_class())
                    && zec_reference_actor::lez_claim_waiting_refund_at_ms(
                        record.manifest().state_database_path(),
                    )
                    .is_some_and(|refund_at_ms| refund_at_ms > now_ms))
        })
}

/// Without the Zcash pair no Maker actor submits a LEZ claim.
#[cfg(not(feature = "pair-zec"))]
const fn lez_claim_pending(
    _store: &SqliteSwapStore,
    _swap_id: &SwapId,
    _attempt_timeout: Duration,
) -> bool {
    false
}

/// The classes the account's gate holds a lock back with. Neither is a
/// failure: the swap is looked at again after the requeue delay.
const LEZ_LOCK_GATE_CLASSES: [&str; 2] = ["lez_lock_waits_for_claim", "lez_lock_waits_for_lock"];

/// How long past the requeue delay a lock that sent a transaction holds the
/// other locks: its next attempt, which sees the transaction in a block or
/// sends the next one, comes after the delay.
const LEZ_LOCK_REQUEUE_SLACK: Duration = Duration::from_secs(2);

/// Whether this effect plans or sends a lock signed by the Maker's LEZ
/// account, as far as the actor's status tells:
/// - a Zcash drive whose status names the LEZ escrow as the Maker's pending
///   lock (`maker_lock: lez`, `TakerSellsForeign`: initialization and
///   funding, planned and sent by the drive);
/// - a Monero recovery that punishes (`punish_lez`, tag 17).
///
/// A Bitcoin LEZ lock passes the gate when the Node prepares it
/// ([`admit_prepared_lez_lock`]), not when its drive sends it: the pair is
/// planned at two fixed nonces then, and holding its send back cannot return
/// them, only lose them to a claim that goes first, after which the pair is
/// never re-planned (issue #176). A claim that loses its nonce to the pair is
/// re-planned.
///
/// The Zcash follow-up claim is the gate's other class
/// ([`submits_maker_lez_claim`]). A Bitcoin and a Monero LEZ claim and every
/// LEZ refund are signed by the swap's own authority, not this account.
fn signs_lez_lock(
    kind: MakerActorKindV1,
    command: ActorEffectCommand,
    status: Option<&Value>,
) -> bool {
    let field = |key: &str| {
        status
            .and_then(|value| value.get(key))
            .and_then(Value::as_str)
    };
    match (kind, command) {
        (MakerActorKindV1::Zcash, ActorEffectCommand::Drive) => field("maker_lock") == Some("lez"),
        (MakerActorKindV1::Monero, ActorEffectCommand::Recover) => {
            field("next_action") == Some("punish_lez")
        }
        _ => false,
    }
}

/// The account gate's answer for a lock (ADR 0219): `Ok(true)` admits it and
/// records it in flight for this attempt, `Ok(false)` is an effect that signs
/// no lock here (a Bitcoin drive sends a pair the preparer admitted).
///
/// A lock waits (`lez_lock_waits_for_claim`) while a follow-up LEZ claim of
/// another swap waits, is admitted, or is submitted and within its hold: a
/// claim has a deadline and funds behind it, a lock neither, so no lock is
/// planned or sent from the moment a claim reaches the gate. It waits
/// (`lez_lock_waits_for_lock`) while another swap's lock is in flight. A
/// claim never waits for a lock.
fn lez_lock_held_back(
    store: &SqliteSwapStore,
    lease: &MakerActorLeaseV1,
    config: &MakerActorSupervisorConfig,
    command: ActorEffectCommand,
    status: &[u8],
) -> Result<bool, &'static str> {
    let kind = lease.record().manifest().kind();
    let swap_id = lease.record().swap_id();
    let status = serde_json::from_slice::<Value>(status).ok();
    let _gate = account_gate::LEZ_ACCOUNT_GATE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let now = Instant::now();
    if !signs_lez_lock(kind, command, status.as_ref()) {
        return Ok(false);
    }
    if lez_claim_pending(store, swap_id, config.attempt_timeout) {
        return Err("lez_lock_waits_for_claim");
    }
    account_gate::with_locks_in_flight(store, |locks| {
        if locks.holder(swap_id.as_str(), now).is_some() {
            return Err("lez_lock_waits_for_lock");
        }
        locks.hold(
            swap_id.as_str(),
            now,
            config.attempt_timeout + LEZ_LOCK_REQUEUE_SLACK,
        );
        Ok(true)
    })
}

/// Ends an admitted lock's attempt: a lock that sent a transaction and is not
/// done stays in flight until its next attempt, any other is forgotten.
fn settle_lez_lock(
    store: &SqliteSwapStore,
    lease: &MakerActorLeaseV1,
    config: &MakerActorSupervisorConfig,
    effect: Option<&[u8]>,
) {
    let kind = lease.record().manifest().kind();
    let in_flight = effect
        .and_then(|effect| serde_json::from_slice::<Value>(effect).ok())
        .is_some_and(|effect| lock_still_in_flight(kind, &effect));
    account_gate::with_locks_in_flight(store, |locks| {
        if in_flight {
            locks.hold(
                lease.record().swap_id().as_str(),
                Instant::now(),
                Duration::from_secs(config.requeue_delay_seconds) + LEZ_LOCK_REQUEUE_SLACK,
            );
        } else {
            locks.release(lease.record().swap_id().as_str());
        }
    });
}

/// Whether a lock's effect leaves a transaction of the account on its way
/// to a block, or the pair half sent: a Zcash drive that submitted a step
/// (`submitted`), or waits for the initialization before it sends the funding
/// (`awaiting_observation` of `lez_initialize`); a Monero punishment not yet
/// observed. A funding awaiting observation, a projection and every other
/// outcome have nothing more to send.
fn lock_still_in_flight(kind: MakerActorKindV1, effect: &Value) -> bool {
    let field = |key: &str| effect.get(key).and_then(Value::as_str);
    match (kind, field("outcome")) {
        (MakerActorKindV1::Zcash, Some("submitted"))
        | (MakerActorKindV1::Monero, Some("awaiting_observation")) => true,
        (MakerActorKindV1::Zcash, Some("awaiting_observation")) => {
            field("operation") == Some("lez_initialize")
        }
        _ => false,
    }
}

/// Admits the preparation of a Bitcoin swap's LEZ escrow (the Node plans it,
/// the swap's actor sends it) at the account's gate, and records it in
/// flight for [`account_gate::PREPARED_ESCROW_HOLD`]. With `renew` the escrow
/// is already prepared and only its hold is renewed.
///
/// # Errors
///
/// Names why the escrow is not prepared now: a LEZ claim is pending
/// (`lez_lock_waits_for_claim`) or another lock is in flight
/// (`lez_lock_waits_for_lock`).
pub(crate) fn admit_prepared_lez_lock(
    store: &SqliteSwapStore,
    swap_id: &SwapId,
    renew: bool,
) -> Result<(), &'static str> {
    let _gate = account_gate::LEZ_ACCOUNT_GATE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let now = Instant::now();
    if !renew {
        if lez_claim_pending(store, swap_id, MAX_ATTEMPT_TIMEOUT) {
            return Err("lez_lock_waits_for_claim");
        }
        if account_gate::with_locks_in_flight(store, |locks| {
            locks.holder(swap_id.as_str(), now).is_some()
        }) {
            return Err("lez_lock_waits_for_lock");
        }
    }
    account_gate::with_locks_in_flight(store, |locks| {
        locks.hold(swap_id.as_str(), now, account_gate::PREPARED_ESCROW_HOLD);
    });
    Ok(())
}

/// Admits a Zcash Maker's funding step against its open-swap capacity
/// (issue #178): the drive of a swap whose status names Zcash as the Maker's
/// pending lock (`maker_lock: zcash`, `TakerSellsLez`). A swap whose
/// Taker-lock window closed before the lock was confirmed gave its place up;
/// its Zcash is funded only while a place is free, else the drive is not run
/// (`zec_funding_waits_for_free_place`) and the swap is looked at again. The
/// Taker's settlement is then its LEZ refund unless a place frees first.
/// Returns the class the drive waits with, if it waits.
#[cfg(feature = "pair-zec")]
fn zec_funding_held_back(
    store: &SqliteSwapStore,
    lease: &MakerActorLeaseV1,
    command: ActorEffectCommand,
    status: &[u8],
) -> Option<&'static str> {
    if lease.record().manifest().kind() != MakerActorKindV1::Zcash
        || command != ActorEffectCommand::Drive
        || serde_json::from_slice::<Value>(status)
            .ok()
            .as_ref()
            .and_then(|value| value.get("maker_lock"))
            .and_then(Value::as_str)
            != Some("zcash")
    {
        return None;
    }
    match store.admit_maker_zec_funding(lease.record().swap_id(), unix_now(), &|profile| {
        crate::zec_chat::zec_taker_sells_lez_capacity(profile)
    }) {
        Ok(lez_swap_store::MakerZecFundingAdmission::Admitted) => None,
        Ok(lez_swap_store::MakerZecFundingAdmission::NoFreePlace { open, capacity }) => {
            eprintln!(
                "maker {}: the Taker's LEZ lock was confirmed after the swap's Taker-lock window and {open} of {capacity} TakerSellsLez places are taken; the Zcash funding is not sent (zec_funding_waits_for_free_place)",
                lease.record().swap_id().as_str()
            );
            Some("zec_funding_waits_for_free_place")
        }
        Err(_) => Some("zec_funding_admission_unavailable"),
    }
}

/// Without the Zcash pair no Maker actor funds Zcash.
#[cfg(not(feature = "pair-zec"))]
const fn zec_funding_held_back(
    _store: &SqliteSwapStore,
    _lease: &MakerActorLeaseV1,
    _command: ActorEffectCommand,
    _status: &[u8],
) -> Option<&'static str> {
    None
}

/// Whether a claim admitted at `own` (admission time in ms, swap id) yields to
/// another swap's admission at `other`: the earlier admission goes, ties by
/// swap id.
#[cfg(feature = "pair-zec")]
fn yields_to_admission(other: (u64, &str), own: (u64, &str)) -> bool {
    other < own
}

/// Whether a claim (`own`: its swap's LEZ refund time in ms and swap id)
/// waits behind another waiting claim (`other`): the other's refund time is
/// earlier (ties by swap id) and not yet passed at `now_ms` (a claim past its
/// refund time cannot be the one to protect).
#[cfg(feature = "pair-zec")]
fn waits_behind(own: (u64, &str), other: (u64, &str), now_ms: u64) -> bool {
    other.0 > now_ms && other < own
}

/// Whether another swap's admitted, not yet submitted LEZ claim holds this
/// one at `now_ms`: until its refund time and its recorded hold after its
/// admission (`default_hold_ms`, this Node's own, for a marker that records
/// none).
#[cfg(feature = "pair-zec")]
const fn admission_holds(
    admission: zec_reference_actor::LezClaimAdmission,
    default_hold_ms: u64,
    now_ms: u64,
) -> bool {
    let hold_ms = match admission.hold_ms {
        Some(hold_ms) => hold_ms,
        None => default_hold_ms,
    };
    admission.lez_refund_at_ms > now_ms && admission.admitted_at_ms.saturating_add(hold_ms) > now_ms
}

/// How long the Node may stop a claim attempt after admitting it.
#[cfg(feature = "pair-zec")]
const ADMISSION_STOP_GRACE_MS: u64 = 2_000;

/// An admitted LEZ claim's attempt bound: the attempt timeout, and at most
/// half the profile's required margin `M` (from the actor's status), so that
/// a stuck attempt never holds the others for a margin's worth of time.
#[cfg(feature = "pair-zec")]
fn admission_bound_ms(attempt_timeout: Duration, required_margin_ms: Option<u64>) -> u64 {
    let timeout_ms = u64::try_from(attempt_timeout.as_millis()).unwrap_or(u64::MAX);
    required_margin_ms.map_or(timeout_ms, |margin_ms| timeout_ms.min(margin_ms / 2))
}

/// Whether another swap's LEZ claim in flight (its in-flight marker present)
/// holds this one at `now_ms`: until the LEZ refund time the marker records.
/// Past it the escrow claim is outside its validity window and the block
/// builder drops it without taking the nonce. A marker without a time (one
/// written before the time was recorded) holds until it is removed.
#[cfg(feature = "pair-zec")]
const fn in_flight_claim_holds(refund_at_ms: Option<u64>, now_ms: u64) -> bool {
    match refund_at_ms {
        Some(refund_at_ms) => refund_at_ms > now_ms,
        None => true,
    }
}

/// The classes this gate backs a held claim off with: a swap backed off by
/// one of them is waiting at the gate.
#[cfg(feature = "pair-zec")]
const LEZ_CLAIM_GATE_CLASSES: [&str; 3] = [
    "lez_revealing_claim_in_flight",
    "lez_revealing_claim_held_near_refund",
    "lez_claim_waits_for_earlier_refund",
];

/// Whether another swap's waiting marker orders this claim, by that swap's
/// schedule: it is due, leased (at the gate, or admitted and running its
/// claim), or backed off by this gate. A swap that ended, failed, or backed
/// off for a reason of its own (its claim attempt failed before the claim was
/// submitted) is not waiting at the gate: its marker would hold every later
/// claim behind it until its refund time (review item 6).
#[cfg(feature = "pair-zec")]
fn waiting_claim_orders(
    schedule_state: lez_swap_store::MakerActorScheduleState,
    last_failure_class: Option<&str>,
) -> bool {
    use lez_swap_store::MakerActorScheduleState as State;
    match schedule_state {
        State::Queued | State::Leased => true,
        State::Backoff => {
            last_failure_class.is_some_and(|class| LEZ_CLAIM_GATE_CLASSES.contains(&class))
        }
        State::Terminal | State::Failed => false,
    }
}

/// Whether this effect is the Maker's LEZ claim, the one the gate serializes:
/// a claim whose status names `claim_lez`. The Maker's LEZ claim is its
/// follow-up claim in `TakerSellsLez` (claim evidence available); its Zcash
/// claim in `TakerSellsForeign` (`claim_zcash`) spends no LEZ nonce.
#[cfg(feature = "pair-zec")]
fn submits_maker_lez_claim(command: ActorEffectCommand, next_action: Option<&str>) -> bool {
    matches!(command, ActorEffectCommand::Claim) && next_action == Some("claim_lez")
}

/// The gate's answer for a Maker LEZ claim: open without a
/// holder; held behind one; named once its own LEZ refund time is within the
/// attention margin (both from the actor's status: a third of the agreement's
/// LEZ refund delay). Without them the claim is held without the attention.
#[cfg(feature = "pair-zec")]
const fn claim_hold(
    holder: bool,
    refund_and_attention_ms: Option<(u64, u64)>,
    now_ms: u64,
) -> RevealingClaimHold {
    match (holder, refund_and_attention_ms) {
        (false, _) => RevealingClaimHold::Open,
        (true, Some((at, attention)))
            if zec_reference_actor::revealing_claim_hold_needs_attention(at, attention, now_ms) =>
        {
            RevealingClaimHold::HeldNearRefund
        }
        (true, _) => RevealingClaimHold::Held,
    }
}

/// Without the Zcash pair no Maker actor submits a LEZ claim.
#[cfg(not(feature = "pair-zec"))]
const fn revealing_claim_held_back(
    _store: &SqliteSwapStore,
    _lease: &MakerActorLeaseV1,
    _command: ActorEffectCommand,
    _status: &[u8],
    _attempt_timeout: Duration,
    _admitted: &mut Option<AdmittedLezClaim>,
) -> RevealingClaimHold {
    RevealingClaimHold::Open
}

fn classify_exit(status: ExitStatus) -> ChildRunError {
    match status.code() {
        // The Zcash actor's named refusal: the account holds less LEZ than the
        // lot. A backoff, not a failure: the next attempt funds the escrow by
        // itself once the account is funded, and the class says why meanwhile.
        #[cfg(feature = "pair-zec")]
        Some(zec_reference_actor::LEZ_DEPOSITOR_BALANCE_INSUFFICIENT_EXIT_CODE) => {
            ChildRunError::Retry("lez_depositor_balance_insufficient")
        }
        // The Zcash actor re-planned the LEZ first lock the bounded number of
        // times and its nonce was taken again: nothing is on the chain, the
        // swap stops by name (D1).
        #[cfg(feature = "pair-zec")]
        Some(zec_reference_actor::LEZ_FIRST_LOCK_REPLAN_EXHAUSTED_EXIT_CODE) => {
            ChildRunError::Fail("lez_first_lock_replan_exhausted")
        }
        // The Zcash actor refused a revealing claim after its window closed
        // (nothing sent); its next status names the actor's own refund and
        // the supervisor recovers (FINDINGS 26). The Maker never makes the
        // revealing claim, so it is only a backoff here.
        #[cfg(feature = "pair-zec")]
        Some(zec_reference_actor::LEZ_CLAIM_WINDOW_CLOSED_EXIT_CODE) => {
            ChildRunError::Retry("lez_claim_window_closed")
        }
        // An actor that reports its LEZ claim's re-plans exhausted (an actor
        // before issue #172; the current one re-plans while the claim can
        // land and never exits so): a backoff, not a failure, so the swap is
        // attempted again while its claim can still land.
        #[cfg(feature = "pair-zec")]
        Some(zec_reference_actor::LEZ_REVEALING_CLAIM_REPLAN_EXHAUSTED_EXIT_CODE) => {
            ChildRunError::Retry("lez_revealing_claim_replan_exhausted")
        }
        // The Zcash actor's LEZ escrow initialization was refused because its
        // escrow account already exists without it (another swap with the same
        // swap id), the bounded number of times over the bounded span: it can
        // never execute, so it is not submitted again; the swap stops by name.
        #[cfg(feature = "pair-zec")]
        Some(zec_reference_actor::LEZ_ESCROW_ALREADY_INITIALIZED_EXIT_CODE) => {
            ChildRunError::Fail("lez_escrow_already_initialized")
        }
        // The Zcash actor refused the Maker's follow-up LEZ claim because it
        // can no longer land (the Taker's LEZ refund is final) and its Zcash
        // HTLC is spent by the Taker's claim at depth, and it removed its
        // in-flight marker: the swap stops by name, and its claim holds no
        // other swap's. A claim that only missed its window waits instead.
        #[cfg(feature = "pair-zec")]
        Some(zec_reference_actor::LEZ_CLAIM_CANNOT_LAND_EXIT_CODE) => {
            ChildRunError::Fail("lez_claim_cannot_land")
        }
        _ => ChildRunError::Retry("actor_exit_failed"),
    }
}

fn wait_for_child(
    child: &mut Child,
    invocation: ActorInvocation,
    config: &MakerActorSupervisorConfig,
    cancellation: &MakerActorSupervisorCancellation,
    admitted: Option<&AdmittedLezClaim>,
) -> Result<ExitStatus, ChildRunError> {
    let deadline = Instant::now() + config.attempt_timeout;
    loop {
        if let Err(error) = ensure_invocation_admitted(invocation, config, cancellation) {
            kill_and_reap(child);
            return Err(error);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            kill_and_reap(child);
            return Err(ChildRunError::Retry("actor_timeout"));
        }
        // Past its admission bound an admitted LEZ claim is stopped only while
        // another swap waits at the gate; otherwise its admission is renewed so
        // a claim arriving later still waits for it (review 5, item 3).
        if let Some(admitted) = admitted
            && Instant::now() >= admitted.bound_deadline
        {
            if admitted.another_waits() {
                kill_and_reap(child);
                return Err(ChildRunError::Retry("actor_timeout"));
            }
            admitted.renew();
        }
        let remaining = if invocation.is_effect() {
            config
                .effect_cutoff_boottime_milliseconds
                .map(|cutoff| Duration::from_millis(cutoff.saturating_sub(boottime_milliseconds())))
                .map_or(remaining, |budget| remaining.min(budget))
        } else {
            remaining
        };
        match child.wait_timeout(remaining.min(CHILD_WAIT_POLL)) {
            Ok(Some(status)) => {
                terminate_process_group(child.id());
                return Ok(status);
            }
            Ok(None) => {}
            Err(_) => {
                kill_and_reap(child);
                return Err(ChildRunError::Retry("actor_wait_failed"));
            }
        }
    }
}

fn terminate_process_group(raw_pid: u32) {
    if let Some(pid) = Pid::from_raw(raw_pid.cast_signed()) {
        let _ = kill_process_group(pid, Signal::KILL);
    }
}
fn kill_and_reap(child: &mut Child) {
    terminate_process_group(child.id());
    let _ = child.kill();
    let _ = child.wait();
}

fn read_bounded_and_drain(mut stream: impl Read, maximum: usize) -> io::Result<Vec<u8>> {
    let mut retained = Vec::with_capacity(maximum.saturating_add(1));
    let mut buffer = [0_u8; 8_192];
    loop {
        let read = stream.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        if retained.len() <= maximum {
            let remaining = maximum.saturating_add(1).saturating_sub(retained.len());
            retained.extend_from_slice(&buffer[..read.min(remaining)]);
        }
    }
    Ok(retained)
}

#[cfg(target_os = "linux")]
fn child_start_ticks(pid: u32) -> Result<u64, ()> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).map_err(|_| ())?;
    let (_, fields) = stat.rsplit_once(") ").ok_or(())?;
    fields
        .split_whitespace()
        .nth(19)
        .ok_or(())?
        .parse()
        .map_err(|_| ())
}

/// macOS has no /proc. The child's start time comes from `ps`, in UTC and the
/// C locale so the text is the same on every call, and is folded into a
/// non-zero number: with the pid it identifies one process, to the second
/// rather than to the clock tick Linux gives.
#[cfg(target_os = "macos")]
fn child_start_ticks(pid: u32) -> Result<u64, ()> {
    use sha2::{Digest as _, Sha256};

    let output = std::process::Command::new("/bin/ps")
        .env_clear()
        .env("TZ", "UTC")
        .env("LC_ALL", "C")
        .args(["-o", "lstart=", "-p", &pid.to_string()])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .map_err(|_| ())?;
    let started = output.stdout.trim_ascii();
    if !output.status.success() || started.is_empty() {
        return Err(());
    }
    let digest = Sha256::digest(started);
    let folded = u64::from_be_bytes(digest[..8].try_into().map_err(|_| ())?) >> 2;
    Ok(folded.max(1))
}

struct ParsedStatus {
    decision: StatusDecision,
    progress: MakerActorProgressObservationV1,
    revision: Option<u64>,
}

#[derive(Clone, Copy)]
enum StatusDecision {
    Run(ActorEffectCommand),
    /// The claim window has closed with both legs locked: observe the claim
    /// once more, then recover the Maker's leg, alternating attempt by attempt
    /// so a claim that landed at the last moment is still found and a claim
    /// that never landed no longer holds the escrow. A Bitcoin Maker's
    /// `recover_maker_leg`, and a Zcash Maker's `refund_zcash` with both legs
    /// locked (`TakerSellsLez`: its earlier refund; a drive observes the
    /// Taker's revealing Zcash claim, whose preimage pays the Maker's LEZ
    /// claim).
    ObserveThenRecover,
    /// A Bitcoin Maker whose drive observes the Taker's revealing claim
    /// (both legs locked) or follows it with the Maker's own LEZ claim (the
    /// claim projected). A drive, as `Run`, except that an owner's refund
    /// request does not replace it; see [`attempt_command`].
    ObserveClaim {
        claim_projected: bool,
    },
    Blocked,
    Terminal,
}

#[cfg(feature = "pair-xmr")]
fn exact_xmr_pre_effect_status_shape(value: &Value) -> bool {
    const KEYS: [&str; 9] = [
        "schema_version",
        "actor_program",
        "actor_abi",
        "role",
        "state",
        "phase",
        "revision",
        "next_action",
        "chain_effect_executed",
    ];
    value.as_object().is_some_and(|object| {
        object.len() == KEYS.len()
            && KEYS.iter().all(|key| object.contains_key(*key))
            && object
                .get("chain_effect_executed")
                .and_then(Value::as_bool)
                .is_some()
    })
}

fn parse_status(bytes: &[u8], kind: MakerActorKindV1) -> Result<ParsedStatus, ()> {
    let value: Value = serde_json::from_slice(bytes).map_err(|_| ())?;
    if value.get("schema_version").and_then(Value::as_u64) != Some(1)
        || value.get("role").and_then(Value::as_str) != Some("maker")
        || (kind == MakerActorKindV1::Monero && !xmr_status_accepted(&value))
    {
        return Err(());
    }
    match value.get("state").and_then(Value::as_str) {
        Some("not_activated") if kind == MakerActorKindV1::Monero => Err(()),
        Some("not_activated") => Ok(ParsedStatus {
            decision: StatusDecision::Run(ActorEffectCommand::Activate),
            progress: MakerActorProgressObservationV1::NotActivated,
            revision: None,
        }),
        Some("active") => {
            let phase = value.get("phase").and_then(Value::as_str).ok_or(())?;
            let next_action = value.get("next_action").and_then(Value::as_str).ok_or(())?;
            let revision = value.get("revision").and_then(Value::as_u64).ok_or(())?;
            let progress = parse_active_progress(&value, kind)?;
            if kind_terminal_phase(kind, phase) != (next_action == "complete") {
                return Err(());
            }
            let decision = if kind == MakerActorKindV1::Monero {
                xmr_status_decision(&value, phase, revision, next_action)?
            } else if terminal_phase(phase) {
                StatusDecision::Terminal
            } else if kind == MakerActorKindV1::Zcash
                && matches!(next_action, "claim_lez" | "claim_zcash")
            {
                StatusDecision::Run(ActorEffectCommand::Claim)
            } else if matches!(
                (kind, phase, next_action),
                (MakerActorKindV1::Bitcoin, _, "recover_maker_leg")
                    | (MakerActorKindV1::Zcash, "both_legs_locked", "refund_zcash")
            ) {
                StatusDecision::ObserveThenRecover
            } else if matches!(
                (kind, next_action),
                (MakerActorKindV1::Zcash, "refund_zcash" | "refund_lez")
                    | (MakerActorKindV1::Bitcoin, "recover_taker_leg")
            ) {
                StatusDecision::Run(ActorEffectCommand::Recover)
            } else if (kind, next_action) == (MakerActorKindV1::Bitcoin, "observe_revealing_claim")
            {
                StatusDecision::ObserveClaim {
                    claim_projected: false,
                }
            } else if (kind, next_action) == (MakerActorKindV1::Bitcoin, "observe_followup_claim") {
                StatusDecision::ObserveClaim {
                    claim_projected: true,
                }
            } else {
                StatusDecision::Run(ActorEffectCommand::Drive)
            };
            Ok(ParsedStatus {
                decision,
                progress,
                revision: Some(revision),
            })
        }
        _ => Err(()),
    }
}

struct ParsedEffect {
    terminal: bool,
    progress: MakerActorProgressObservationV1,
    revision: u64,
}

fn parse_effect(
    bytes: &[u8],
    command: ActorEffectCommand,
    kind: MakerActorKindV1,
) -> Result<ParsedEffect, ()> {
    let value: Value = serde_json::from_slice(bytes).map_err(|_| ())?;
    let outcome = value.get("outcome").and_then(Value::as_str).ok_or(())?;
    if value.get("schema_version").and_then(Value::as_u64) != Some(1)
        || value.get("role").and_then(Value::as_str) != Some("maker")
        || value.get("command").and_then(Value::as_str) != Some(command.name())
        || !known_effect_outcome(kind, command, outcome)
    {
        return Err(());
    }
    let phase = value.get("phase").and_then(Value::as_str).ok_or(())?;
    let revision = value.get("revision").and_then(Value::as_u64).ok_or(())?;
    let progress = parse_active_progress(&value, kind)?;
    let next_action = value.get("next_action").and_then(Value::as_str).ok_or(())?;
    if kind_terminal_phase(kind, phase) != (next_action == "complete") {
        return Err(());
    }
    let terminal = kind_terminal_phase(kind, phase);
    let projected_zec_claim = kind == MakerActorKindV1::Zcash
        && matches!(
            command,
            ActorEffectCommand::Drive | ActorEffectCommand::Claim
        )
        && outcome == "projected";
    let projected_zec_claim_terminal = if projected_zec_claim {
        match (
            value.get("operation").and_then(Value::as_str),
            phase,
            next_action,
        ) {
            // The Taker's revealing claim, observed and projected by a drive;
            // the Maker's own follow-up claim is next: TakerSellsForeign, the
            // Taker's LEZ claim and the Maker's Zcash claim; TakerSellsLez, the
            // Taker's Zcash claim (with its preimage) and the Maker's LEZ claim.
            (Some("lez_revealing_claim"), "claim_evidence_available", "claim_zcash")
            | (Some("zcash_revealing_claim"), "claim_evidence_available", "claim_lez")
                if matches!(command, ActorEffectCommand::Drive) =>
            {
                false
            }
            // The Maker's own follow-up claim, projected by a claim or a drive,
            // completes the swap in either direction.
            (Some("zcash_followup_claim" | "lez_followup_claim"), "completed", "complete") => true,
            (
                Some(
                    "lez_revealing_claim"
                    | "zcash_followup_claim"
                    | "zcash_revealing_claim"
                    | "lez_followup_claim",
                ),
                _,
                _,
            ) => return Err(()),
            _ if matches!(command, ActorEffectCommand::Claim) => return Err(()),
            _ => false,
        }
    } else {
        false
    };
    let exact_absorbing =
        exact_absorbing_effect(kind, command, outcome, phase) || projected_zec_claim_terminal;
    let terminal_outcome =
        matches!(outcome, "completed" | "refunded") || projected_zec_claim_terminal;
    if terminal != exact_absorbing
        || (kind == MakerActorKindV1::Zcash && terminal_outcome != exact_absorbing)
    {
        return Err(());
    }
    Ok(ParsedEffect {
        terminal,
        progress,
        revision,
    })
}

fn exact_absorbing_effect(
    kind: MakerActorKindV1,
    command: ActorEffectCommand,
    outcome: &str,
    phase: &str,
) -> bool {
    match kind {
        MakerActorKindV1::Monero => matches!(
            (command, outcome, phase),
            (ActorEffectCommand::Claim, "completed", "completed")
                | (ActorEffectCommand::Recover, "refunded", "refunded")
                | (ActorEffectCommand::Recover, "punished", "punished")
                | (ActorEffectCommand::Drive, "unchanged", "expired")
        ),
        MakerActorKindV1::Zcash => matches!(
            (command, outcome, phase),
            (
                ActorEffectCommand::Drive | ActorEffectCommand::Claim,
                "completed",
                "completed"
            ) | (
                ActorEffectCommand::Recover | ActorEffectCommand::Claim,
                "refunded",
                "refunded"
            )
        ),
        MakerActorKindV1::Bitcoin => matches!(
            (command, outcome, phase),
            (
                ActorEffectCommand::Drive,
                "observed_then_projected" | "converged_on_existing_projection",
                "completed"
            ) | (
                ActorEffectCommand::Recover,
                "observed_then_projected" | "converged_on_existing_projection",
                "refunded"
            )
        ),
    }
}

fn parse_active_progress(
    value: &Value,
    kind: MakerActorKindV1,
) -> Result<MakerActorProgressObservationV1, ()> {
    let phase = value.get("phase").and_then(Value::as_str).ok_or(())?;
    let revision = value.get("revision").and_then(Value::as_u64).ok_or(())?;
    let next_action = value.get("next_action").and_then(Value::as_str).ok_or(())?;
    if !(known_phase(phase)
        || (kind == MakerActorKindV1::Monero
            && (xmr_only_phase(phase) || phase == "maker_funding_in_doubt")))
        || !known_next_action(kind, next_action)
    {
        return Err(());
    }
    MakerActorProgressObservationV1::active(phase, revision, next_action).map_err(|_| ())
}

fn known_effect_outcome(
    kind: MakerActorKindV1,
    command: ActorEffectCommand,
    outcome: &str,
) -> bool {
    match (kind, command) {
        (MakerActorKindV1::Bitcoin | MakerActorKindV1::Zcash, ActorEffectCommand::Activate) => {
            outcome == "activated"
        }
        (MakerActorKindV1::Bitcoin, ActorEffectCommand::Drive) => matches!(
            outcome,
            "awaiting_observation"
                | "observed_then_projected"
                | "converged_on_existing_projection"
                | "not_yet_composed"
        ),
        (MakerActorKindV1::Bitcoin, ActorEffectCommand::Recover) => matches!(
            outcome,
            "awaiting_observation" | "observed_then_projected" | "converged_on_existing_projection"
        ),
        (MakerActorKindV1::Zcash, ActorEffectCommand::Drive) => matches!(
            outcome,
            "submitted"
                | "awaiting_observation"
                | "awaiting_safe_zcash_funding"
                | "unchanged"
                | "projected"
                | "completed"
        ),
        // `refunded`: the Maker's Zcash refund after its LEZ claim was lost,
        // which the claim command drives (issue #178).
        (MakerActorKindV1::Zcash, ActorEffectCommand::Claim) => matches!(
            outcome,
            "submitted"
                | "awaiting_observation"
                | "awaiting_safe_zcash_funding"
                | "projected"
                | "completed"
                | "refunded"
        ),
        (MakerActorKindV1::Zcash, ActorEffectCommand::Recover) => matches!(
            outcome,
            "submitted"
                | "awaiting_observation"
                | "awaiting_funding"
                | "awaiting_deadline"
                | "submission_rejected"
                | "submission_outcome_unknown"
                | "projected"
                | "refunded"
        ),
        (MakerActorKindV1::Monero, ActorEffectCommand::Recover) => {
            matches!(outcome, "awaiting_observation" | "refunded" | "punished")
        }
        (MakerActorKindV1::Monero, ActorEffectCommand::Claim) => {
            matches!(outcome, "awaiting_observation" | "completed")
        }
        (MakerActorKindV1::Monero, ActorEffectCommand::Drive) => matches!(
            outcome,
            "unchanged"
                | "observed"
                | "submitted"
                | "awaiting_observation"
                | "refund_seen_funding_unreconciled"
                | "reconciled"
                | "activated"
        ),
        (MakerActorKindV1::Monero, ActorEffectCommand::Activate)
        | (MakerActorKindV1::Bitcoin, ActorEffectCommand::Claim) => false,
    }
}

fn known_phase(phase: &str) -> bool {
    matches!(
        phase,
        "offered"
            | "awaiting_taker_confirmations"
            | "taker_lock_confirmed"
            | "awaiting_maker_confirmations"
            | "both_legs_locked"
            | "taker_lock_reorged"
            | "maker_lock_reorged"
            | "claim_evidence_available"
            | "completed"
            | "maker_leg_refunded"
            | "taker_leg_refunded"
            | "refunded"
            | "maker_recovery_available"
    )
}

fn known_next_action(kind: MakerActorKindV1, next_action: &str) -> bool {
    match kind {
        MakerActorKindV1::Monero => {
            xmr_next_action_accepted(next_action) || next_action == "complete"
        }
        MakerActorKindV1::Zcash => matches!(
            next_action,
            "wait"
                | "create_and_fund_lez"
                | "fund_zcash"
                | "claim_lez"
                | "claim_zcash"
                | "refund_zcash"
                | "refund_lez"
                | "complete"
        ),
        MakerActorKindV1::Bitcoin => matches!(
            next_action,
            "observe_taker_first_lock"
                | "observe_maker_second_lock_or_recover_taker_leg"
                | "observe_revealing_claim"
                | "observe_followup_claim"
                | "recover_taker_leg"
                | "recover_maker_leg"
                | "later_revision_not_yet_composed"
                | "complete"
        ),
    }
}

/// Accepts only the exact pre-effect status shape, program, and ABI the XMR
/// Maker actor publishes.
#[cfg(feature = "pair-xmr")]
fn xmr_status_accepted(value: &Value) -> bool {
    exact_xmr_pre_effect_status_shape(value)
        && value.get("actor_program").and_then(Value::as_str) == Some(XMR_MAKER_ACTOR_PROGRAM_ID)
        && value.get("actor_abi").and_then(Value::as_str) == Some(XMR_MAKER_ACTOR_ABI_V1)
}

/// Monero actors are not compiled into this build, so no XMR status is accepted.
#[cfg(not(feature = "pair-xmr"))]
const fn xmr_status_accepted(_value: &Value) -> bool {
    false
}

/// The Monero next actions: the actor's own steps, and the pre-effect
/// action of an actor that composes no chain effect.
#[cfg(feature = "pair-xmr")]
fn xmr_next_action_accepted(next_action: &str) -> bool {
    next_action == XMR_MAKER_ACTOR_NEXT_ACTION
        || matches!(
            next_action,
            "observe_lez_lock"
                | "fund_monero"
                | "observe_claim_or_refund"
                | "claim_lez"
                | "refund_monero"
                | "punish_lez"
        )
}

#[cfg(not(feature = "pair-xmr"))]
const fn xmr_next_action_accepted(_next_action: &str) -> bool {
    false
}

/// The Monero Maker's own terminal phases beside the shared two: the swap
/// expired with no Monero funded, or the Maker punished.
fn xmr_only_phase(phase: &str) -> bool {
    matches!(phase, "expired" | "punished")
}

fn kind_terminal_phase(kind: MakerActorKindV1, phase: &str) -> bool {
    terminal_phase(phase) || (kind == MakerActorKindV1::Monero && xmr_only_phase(phase))
}

/// What a Monero status asks for: its claim (tag 15) or recovery (the
/// Monero refund sweep or tag 17) once a branch is selected, else a drive,
/// which observes and funds. The pre-effect status stays blocked.
fn xmr_status_decision(
    value: &Value,
    phase: &str,
    revision: u64,
    next_action: &str,
) -> Result<StatusDecision, ()> {
    if xmr_pre_effect_action(next_action) {
        return if phase == "offered"
            && revision == 0
            && value.get("chain_effect_executed").and_then(Value::as_bool) == Some(false)
        {
            Ok(StatusDecision::Blocked)
        } else {
            Err(())
        };
    }
    Ok(match next_action {
        "complete" => StatusDecision::Terminal,
        "claim_lez" => StatusDecision::Run(ActorEffectCommand::Claim),
        "refund_monero" | "punish_lez" => StatusDecision::Run(ActorEffectCommand::Recover),
        "observe_lez_lock" | "fund_monero" | "observe_claim_or_refund" => {
            StatusDecision::Run(ActorEffectCommand::Drive)
        }
        _ => return Err(()),
    })
}

#[cfg(feature = "pair-xmr")]
fn xmr_pre_effect_action(next_action: &str) -> bool {
    next_action == XMR_MAKER_ACTOR_NEXT_ACTION
}

#[cfg(not(feature = "pair-xmr"))]
const fn xmr_pre_effect_action(_next_action: &str) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn effect(
        command: &str,
        outcome: &str,
        phase: &str,
        revision: u64,
        next_action: &str,
    ) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "schema_version": 1,
            "role": "maker",
            "command": command,
            "outcome": outcome,
            "phase": phase,
            "revision": revision,
            "next_action": next_action
        }))
        .unwrap()
    }

    #[test]
    fn recover_that_projects_the_makers_own_lock_requeues_instead_of_failing() {
        // `recover` past the cutoff first projects a Maker lock that was sent in
        // time. Reported under its own command it is ordinary progress; under
        // `drive` it failed the swap out of the poll set for good.
        let projected = |command| {
            effect(
                command,
                "observed_then_projected",
                "both_legs_locked",
                2,
                "observe_revealing_claim",
            )
        };
        let parsed = parse_effect(
            &projected("recover"),
            ActorEffectCommand::Recover,
            MakerActorKindV1::Bitcoin,
        )
        .expect("recover's own projection is valid output");
        assert!(!parsed.terminal);
        assert_eq!(parsed.revision, 2);
        assert!(
            parse_effect(
                &projected("drive"),
                ActorEffectCommand::Recover,
                MakerActorKindV1::Bitcoin,
            )
            .is_err()
        );
    }

    #[test]
    fn manual_actions_map_to_pair_semantic_commands() {
        assert_eq!(
            manual_effect_command(MakerActorKindV1::Bitcoin, MakerActorManualAction::Claim),
            ActorEffectCommand::Drive
        );
        assert_eq!(
            manual_effect_command(MakerActorKindV1::Zcash, MakerActorManualAction::Claim),
            ActorEffectCommand::Claim
        );
        assert_eq!(
            manual_effect_command(MakerActorKindV1::Monero, MakerActorManualAction::Claim),
            ActorEffectCommand::Claim
        );
        for kind in [
            MakerActorKindV1::Bitcoin,
            MakerActorKindV1::Monero,
            MakerActorKindV1::Zcash,
        ] {
            assert_eq!(
                manual_effect_command(kind, MakerActorManualAction::Refund),
                ActorEffectCommand::Recover
            );
        }
    }

    fn zec_projected_claim_terminal_effect(operation: &str) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "schema_version": 1,
            "role": "maker",
            "command": "claim",
            "outcome": "projected",
            "operation": operation,
            "phase": "completed",
            "revision": 4,
            "next_action": "complete"
        }))
        .unwrap()
    }

    fn status(phase: &str, revision: u64, next_action: &str) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "schema_version": 1,
            "role": "maker",
            "state": "active",
            "phase": phase,
            "revision": revision,
            "next_action": next_action
        }))
        .unwrap()
    }

    #[cfg(feature = "pair-xmr")]
    fn xmr_pre_effect_status() -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "schema_version": 1,
            "actor_program": XMR_MAKER_ACTOR_PROGRAM_ID,
            "actor_abi": XMR_MAKER_ACTOR_ABI_V1,
            "role": "maker",
            "state": "active",
            "phase": "offered",
            "revision": 0,
            "next_action": XMR_MAKER_ACTOR_NEXT_ACTION,
            "chain_effect_executed": false
        }))
        .unwrap()
    }

    #[cfg(feature = "pair-xmr")]
    #[test]
    fn xmr_pre_effect_status_is_typed_blocked_and_binds_program_abi() {
        let parsed = parse_status(&xmr_pre_effect_status(), MakerActorKindV1::Monero).unwrap();
        assert!(matches!(parsed.decision, StatusDecision::Blocked));
        assert_eq!(
            parsed.progress,
            MakerActorProgressObservationV1::active(
                "offered",
                0,
                "xmr_chain_effects_not_yet_composed"
            )
            .unwrap()
        );

        for (field, value) in [
            ("actor_program", "not-the-xmr-reference-actor"),
            ("actor_abi", "lez_maker_xmr_future_v2"),
        ] {
            let mut output: Value = serde_json::from_slice(&xmr_pre_effect_status()).unwrap();
            output[field] = Value::from(value);
            assert!(
                parse_status(
                    &serde_json::to_vec(&output).unwrap(),
                    MakerActorKindV1::Monero
                )
                .is_err()
            );
        }

        for invalid in [
            serde_json::json!(true),
            serde_json::json!("false"),
            Value::Null,
        ] {
            let mut output: Value = serde_json::from_slice(&xmr_pre_effect_status()).unwrap();
            output["chain_effect_executed"] = invalid;
            assert!(
                parse_status(
                    &serde_json::to_vec(&output).unwrap(),
                    MakerActorKindV1::Monero
                )
                .is_err()
            );
        }
        let mut missing: Value = serde_json::from_slice(&xmr_pre_effect_status()).unwrap();
        missing
            .as_object_mut()
            .unwrap()
            .remove("chain_effect_executed");
        assert!(
            parse_status(
                &serde_json::to_vec(&missing).unwrap(),
                MakerActorKindV1::Monero
            )
            .is_err()
        );
        let mut extra: Value = serde_json::from_slice(&xmr_pre_effect_status()).unwrap();
        extra["unexpected"] = Value::from(false);
        assert!(
            parse_status(
                &serde_json::to_vec(&extra).unwrap(),
                MakerActorKindV1::Monero
            )
            .is_err()
        );
    }

    #[cfg(feature = "pair-xmr")]
    #[test]
    fn xmr_recover_effect_is_exactly_nonterminal_until_finalized() {
        let pending = effect(
            "recover",
            "awaiting_observation",
            "maker_recovery_available",
            1,
            XMR_MAKER_ACTOR_NEXT_ACTION,
        );
        let pending = parse_effect(
            &pending,
            ActorEffectCommand::Recover,
            MakerActorKindV1::Monero,
        )
        .expect("unreconciled Tag17 is retryable observation state");
        assert!(!pending.terminal);
        assert_eq!(
            pending.progress,
            MakerActorProgressObservationV1::active(
                "maker_recovery_available",
                1,
                XMR_MAKER_ACTOR_NEXT_ACTION,
            )
            .unwrap()
        );

        let finalized = effect("recover", "refunded", "refunded", 2, "complete");
        let finalized = parse_effect(
            &finalized,
            ActorEffectCommand::Recover,
            MakerActorKindV1::Monero,
        )
        .expect("finalized Tag17 is an absorbing Maker recovery");
        assert!(finalized.terminal);
        assert_eq!(
            finalized.progress,
            MakerActorProgressObservationV1::active("refunded", 2, "complete").unwrap()
        );

        for crossed in [
            effect("claim", "refunded", "refunded", 2, "complete"),
            effect("recover", "completed", "completed", 2, "complete"),
        ] {
            assert!(
                parse_effect(
                    &crossed,
                    ActorEffectCommand::Recover,
                    MakerActorKindV1::Monero,
                )
                .is_err()
            );
        }
    }

    #[cfg(feature = "pair-xmr")]
    fn xmr_status(phase: &str, revision: u64, next_action: &str, executed: bool) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "schema_version": 1,
            "actor_program": XMR_MAKER_ACTOR_PROGRAM_ID,
            "actor_abi": XMR_MAKER_ACTOR_ABI_V1,
            "role": "maker",
            "state": "active",
            "phase": phase,
            "revision": revision,
            "next_action": next_action,
            "chain_effect_executed": executed
        }))
        .unwrap()
    }

    #[cfg(feature = "pair-xmr")]
    #[test]
    fn xmr_status_routes_every_next_action() {
        for (phase, revision, next_action, executed, expected) in [
            ("offered", 0, "observe_lez_lock", false, Some("drive")),
            (
                "taker_lock_confirmed",
                1,
                "fund_monero",
                false,
                Some("drive"),
            ),
            (
                "taker_lock_confirmed",
                2,
                "fund_monero",
                true,
                Some("drive"),
            ),
            (
                "both_legs_locked",
                3,
                "observe_claim_or_refund",
                true,
                Some("drive"),
            ),
            (
                "claim_evidence_available",
                4,
                "claim_lez",
                true,
                Some("claim"),
            ),
            (
                "maker_recovery_available",
                4,
                "refund_monero",
                true,
                Some("recover"),
            ),
            (
                "maker_recovery_available",
                4,
                "punish_lez",
                true,
                Some("recover"),
            ),
            ("completed", 5, "complete", true, None),
            ("refunded", 5, "complete", true, None),
            ("punished", 5, "complete", true, None),
            ("expired", 0, "complete", false, None),
            ("expired", 1, "complete", false, None),
        ] {
            let parsed = parse_status(
                &xmr_status(phase, revision, next_action, executed),
                MakerActorKindV1::Monero,
            )
            .unwrap_or_else(|()| panic!("{phase}/{next_action} must parse"));
            match (parsed.decision, expected) {
                (StatusDecision::Run(command), Some(name)) => assert_eq!(command.name(), name),
                (StatusDecision::Terminal, None) => {}
                _ => panic!("{phase}/{next_action} routed wrongly"),
            }
            assert_eq!(
                parsed.progress,
                MakerActorProgressObservationV1::active(phase, revision, next_action).unwrap()
            );
        }
        for (phase, next_action) in [
            // A terminal phase must complete, and only it may.
            ("expired", "fund_monero"),
            ("punished", "punish_lez"),
            ("both_legs_locked", "complete"),
            // Another pair's actions are not the Monero Maker's.
            ("both_legs_locked", "wait"),
            ("both_legs_locked", "claim_zcash"),
            // The pre-effect action only before any effect.
            ("both_legs_locked", XMR_MAKER_ACTOR_NEXT_ACTION),
        ] {
            assert!(
                parse_status(
                    &xmr_status(phase, 3, next_action, true),
                    MakerActorKindV1::Monero
                )
                .is_err(),
                "{phase}/{next_action} must be refused"
            );
        }
        // Other pairs keep their own phases.
        for kind in [MakerActorKindV1::Zcash, MakerActorKindV1::Bitcoin] {
            assert!(parse_status(&status("punished", 3, "complete"), kind).is_err());
            assert!(parse_status(&status("expired", 3, "complete"), kind).is_err());
        }
    }

    #[cfg(feature = "pair-xmr")]
    #[test]
    fn xmr_drive_and_punish_effects_parse_exactly() {
        for (outcome, phase, next_action, terminal) in [
            ("unchanged", "offered", "observe_lez_lock", false),
            ("observed", "taker_lock_confirmed", "fund_monero", false),
            ("submitted", "taker_lock_confirmed", "fund_monero", false),
            (
                "awaiting_observation",
                "taker_lock_confirmed",
                "fund_monero",
                false,
            ),
            (
                "refund_seen_funding_unreconciled",
                "maker_funding_in_doubt",
                "fund_monero",
                false,
            ),
            (
                "reconciled",
                "both_legs_locked",
                "observe_claim_or_refund",
                false,
            ),
            ("activated", "claim_evidence_available", "claim_lez", false),
            ("activated", "maker_recovery_available", "punish_lez", false),
            ("unchanged", "expired", "complete", true),
        ] {
            let parsed = parse_effect(
                &effect("drive", outcome, phase, 3, next_action),
                ActorEffectCommand::Drive,
                MakerActorKindV1::Monero,
            )
            .unwrap_or_else(|()| panic!("drive {outcome}/{phase} must parse"));
            assert_eq!(parsed.terminal, terminal);
        }
        let punished = parse_effect(
            &effect("recover", "punished", "punished", 5, "complete"),
            ActorEffectCommand::Recover,
            MakerActorKindV1::Monero,
        )
        .unwrap();
        assert!(punished.terminal);
        for crossed in [
            effect("drive", "completed", "completed", 5, "complete"),
            effect("drive", "activated", "punished", 5, "complete"),
            effect(
                "drive",
                "projected",
                "both_legs_locked",
                3,
                "observe_claim_or_refund",
            ),
        ] {
            assert!(
                parse_effect(
                    &crossed,
                    ActorEffectCommand::Drive,
                    MakerActorKindV1::Monero
                )
                .is_err()
            );
        }
        assert!(
            parse_effect(
                &effect("recover", "punished", "refunded", 5, "complete"),
                ActorEffectCommand::Recover,
                MakerActorKindV1::Monero,
            )
            .is_err()
        );
    }

    #[test]
    fn zec_status_routes_claim_and_refund_without_generic_drive() {
        for (phase, next_action, expected) in [
            // TakerSellsLez: the Maker's follow-up LEZ claim.
            (
                "claim_evidence_available",
                "claim_lez",
                ActorEffectCommand::Claim,
            ),
            // TakerSellsForeign: the Maker's follow-up Zcash claim.
            (
                "claim_evidence_available",
                "claim_zcash",
                ActorEffectCommand::Claim,
            ),
            // TakerSellsLez: the Maker's Zcash refund after the Taker's LEZ refund.
            (
                "taker_leg_refunded",
                "refund_zcash",
                ActorEffectCommand::Recover,
            ),
            // The actor's own LEZ refund after the other leg's.
            (
                "maker_leg_refunded",
                "refund_lez",
                ActorEffectCommand::Recover,
            ),
            ("both_legs_locked", "wait", ActorEffectCommand::Drive),
        ] {
            let parsed =
                parse_status(&status(phase, 3, next_action), MakerActorKindV1::Zcash).unwrap();
            let StatusDecision::Run(actual) = parsed.decision else {
                panic!("nonterminal status must select one command");
            };
            assert_eq!(actual.name(), expected.name(), "{phase} {next_action}");
        }
    }

    #[test]
    fn a_zec_makers_earlier_refund_keeps_observing_the_takers_zcash_claim() {
        // TakerSellsLez: past the claim window the Maker is told to refund its
        // Zcash (the earlier refund). A Taker claim submitted inside the
        // window can still be mined, and its preimage is the Maker's only way
        // to its LEZ: the refund alternates with the drive that observes it.
        let parsed = parse_status(
            &status("both_legs_locked", 3, "refund_zcash"),
            MakerActorKindV1::Zcash,
        )
        .unwrap();
        assert!(matches!(
            parsed.decision,
            StatusDecision::ObserveThenRecover
        ));
        for manual_action in [None, Some(MakerActorManualAction::Refund)] {
            let commands: Vec<_> = (0..4)
                .map(|attempt_count| {
                    attempt_command(
                        MakerActorKindV1::Zcash,
                        manual_action,
                        parsed.decision,
                        attempt_count,
                    )
                    .map_or("none", ActorEffectCommand::name)
                })
                .collect();
            assert_eq!(commands, ["drive", "recover", "drive", "recover"]);
        }
    }

    #[test]
    fn closed_claim_window_alternates_observation_and_recovery() {
        let parsed = parse_status(
            &status("both_legs_locked", 2, "recover_maker_leg"),
            MakerActorKindV1::Bitcoin,
        )
        .unwrap();
        assert!(matches!(
            parsed.decision,
            StatusDecision::ObserveThenRecover
        ));
        assert_eq!(parsed.revision, Some(2));
    }

    /// The commands a Bitcoin Maker runs over `attempts` consecutive attempts
    /// at one status, with the owner's refund request open throughout.
    fn btc_commands_with_refund_requested(
        phase: &str,
        revision: u64,
        next_action: &str,
        attempts: u64,
    ) -> Vec<&'static str> {
        (0..attempts)
            .map(|attempt_count| {
                let parsed = parse_status(
                    &status(phase, revision, next_action),
                    MakerActorKindV1::Bitcoin,
                )
                .unwrap();
                match attempt_command(
                    MakerActorKindV1::Bitcoin,
                    Some(MakerActorManualAction::Refund),
                    parsed.decision,
                    attempt_count,
                ) {
                    Ok(command) => command.name(),
                    Err(_) => "none",
                }
            })
            .collect()
    }

    #[test]
    fn a_refund_request_does_not_blind_the_maker_to_the_takers_revealing_claim() {
        // #103 item 14, late-claim-unmined selling LEZ (2026-11-11): the
        // Taker's Bitcoin claim waited in a stopped miner's mempool past the
        // claim window; the Maker's operator asked for its refund; the claim
        // was mined seconds later. Bitcoin cannot expire a claim, so the
        // claim spent the Maker's lock and its refund can never confirm
        // (`recover` reads a conflicting spend and waits). The request made
        // every attempt `recover`, so the Maker never drove the observation
        // that projects the claim and takes the secret to the LEZ leg, and
        // the LEZ claim window (the Taker's later refund time) ran out:
        // 332 recovers, both_legs_locked for 44 minutes.
        //
        // With the claim window closed the request is the recovery the
        // supervisor already alternates with observing the claim.
        let closed =
            btc_commands_with_refund_requested("both_legs_locked", 2, "recover_maker_leg", 4);
        assert!(
            closed.contains(&"drive") && closed.contains(&"recover"),
            "a refund request past the claim window must keep observing the claim: {closed:?}"
        );
        // Asked for before the window closed, the claim is still awaited too.
        let open =
            btc_commands_with_refund_requested("both_legs_locked", 2, "observe_revealing_claim", 4);
        assert!(
            open.contains(&"drive") && open.contains(&"recover"),
            "a refund request in the claim window must keep observing the claim: {open:?}"
        );
        // Once the claim is projected the Maker's follow-up LEZ claim is the
        // only way its leg is paid; `recover` has no transition there.
        assert_eq!(
            btc_commands_with_refund_requested(
                "claim_evidence_available",
                3,
                "observe_followup_claim",
                2
            ),
            ["drive", "drive"]
        );
        // Where no claim can exist yet, the request is the refund it was.
        for (phase, revision, next_action) in [
            (
                "taker_lock_confirmed",
                1,
                "observe_maker_second_lock_or_recover_taker_leg",
            ),
            ("taker_lock_confirmed", 1, "recover_taker_leg"),
            ("maker_leg_refunded", 3, "recover_taker_leg"),
        ] {
            assert_eq!(
                btc_commands_with_refund_requested(phase, revision, next_action, 2),
                ["recover", "recover"],
                "{phase} {next_action}"
            );
        }
    }

    #[test]
    fn parser_accepts_real_revision_zero_and_pair_specific_terminal_effects() {
        let activated = parse_status(
            &status("offered", 0, "observe_taker_first_lock"),
            MakerActorKindV1::Bitcoin,
        )
        .unwrap();
        assert_eq!(
            activated.progress,
            MakerActorProgressObservationV1::active("offered", 0, "observe_taker_first_lock")
                .unwrap()
        );

        for (kind, command, output, phase) in [
            (
                MakerActorKindV1::Zcash,
                ActorEffectCommand::Claim,
                effect("claim", "completed", "completed", 4, "complete"),
                "completed",
            ),
            (
                MakerActorKindV1::Zcash,
                ActorEffectCommand::Recover,
                effect("recover", "refunded", "refunded", 4, "complete"),
                "refunded",
            ),
            (
                MakerActorKindV1::Bitcoin,
                ActorEffectCommand::Drive,
                effect(
                    "drive",
                    "observed_then_projected",
                    "completed",
                    4,
                    "complete",
                ),
                "completed",
            ),
            (
                MakerActorKindV1::Bitcoin,
                ActorEffectCommand::Recover,
                effect(
                    "recover",
                    "converged_on_existing_projection",
                    "refunded",
                    4,
                    "complete",
                ),
                "refunded",
            ),
        ] {
            let parsed = parse_effect(&output, command, kind).unwrap();
            assert!(parsed.terminal);
            assert_eq!(
                parsed.progress,
                MakerActorProgressObservationV1::active(phase, 4, "complete").unwrap()
            );
        }
    }

    #[test]
    fn parser_accepts_a_drive_projecting_the_takers_revealing_claim_in_taker_sells_lez() {
        // Selling LEZ the Taker's Zcash claim reveals the secret; the Maker's
        // drive at both_legs_locked observes it and its own LEZ claim is next.
        let exact = serde_json::to_vec(&serde_json::json!({
            "schema_version": 1,
            "role": "maker",
            "command": "drive",
            "outcome": "projected",
            "operation": "zcash_revealing_claim",
            "phase": "claim_evidence_available",
            "revision": 3,
            "next_action": "claim_lez"
        }))
        .unwrap();
        let parsed =
            parse_effect(&exact, ActorEffectCommand::Drive, MakerActorKindV1::Zcash).unwrap();
        assert!(!parsed.terminal);
        assert_eq!(
            parsed.progress,
            MakerActorProgressObservationV1::active("claim_evidence_available", 3, "claim_lez")
                .unwrap()
        );

        // The claim command never projects someone else's claim.
        let mut claim: Value = serde_json::from_slice(&exact).unwrap();
        claim["command"] = Value::from("claim");
        assert!(
            parse_effect(
                &serde_json::to_vec(&claim).unwrap(),
                ActorEffectCommand::Claim,
                MakerActorKindV1::Zcash,
            )
            .is_err()
        );

        // The Maker makes no revealing LEZ claim of its own in either
        // direction, so a projection of one followed by a wait is refused.
        for command in [ActorEffectCommand::Claim, ActorEffectCommand::Drive] {
            let mut own: Value = serde_json::from_slice(&exact).unwrap();
            own["command"] = Value::from(command.name());
            own["operation"] = Value::from("lez_revealing_claim");
            own["next_action"] = Value::from("wait");
            assert!(
                parse_effect(
                    &serde_json::to_vec(&own).unwrap(),
                    command,
                    MakerActorKindV1::Zcash,
                )
                .is_err()
            );
        }

        for operation in [None, Some("lez_refund")] {
            let mut output: Value = serde_json::from_slice(&exact).unwrap();
            match operation {
                Some(operation) => output["operation"] = Value::from(operation),
                None => {
                    output.as_object_mut().unwrap().remove("operation");
                }
            }
            output["command"] = Value::from("claim");
            assert!(
                parse_effect(
                    &serde_json::to_vec(&output).unwrap(),
                    ActorEffectCommand::Claim,
                    MakerActorKindV1::Zcash,
                )
                .is_err()
            );
        }

        for (command, phase, next_action) in [
            (ActorEffectCommand::Drive, "completed", "complete"),
            (
                ActorEffectCommand::Drive,
                "claim_evidence_available",
                "claim_zcash",
            ),
            (
                ActorEffectCommand::Drive,
                "claim_evidence_available",
                "wait",
            ),
        ] {
            let mut output: Value = serde_json::from_slice(&exact).unwrap();
            output["command"] = Value::from(command.name());
            output["phase"] = Value::from(phase);
            output["next_action"] = Value::from(next_action);
            assert!(
                parse_effect(
                    &serde_json::to_vec(&output).unwrap(),
                    command,
                    MakerActorKindV1::Zcash,
                )
                .is_err()
            );
        }
    }

    #[test]
    fn parser_accepts_a_drive_projecting_the_takers_revealing_claim_in_taker_sells_foreign() {
        // Selling ZEC the Taker's LEZ claim reveals the secret; the Maker's
        // drive at both_legs_locked observes it and its own Zcash claim is next.
        let observed = serde_json::to_vec(&serde_json::json!({
            "schema_version": 1,
            "role": "maker",
            "command": "drive",
            "outcome": "projected",
            "operation": "lez_revealing_claim",
            "phase": "claim_evidence_available",
            "revision": 5,
            "next_action": "claim_zcash"
        }))
        .unwrap();
        let parsed = parse_effect(
            &observed,
            ActorEffectCommand::Drive,
            MakerActorKindV1::Zcash,
        )
        .unwrap();
        assert!(!parsed.terminal);
        assert_eq!(
            parsed.progress,
            MakerActorProgressObservationV1::active("claim_evidence_available", 5, "claim_zcash")
                .unwrap()
        );
        // The claim command never projects someone else's claim.
        let mut claim: Value = serde_json::from_slice(&observed).unwrap();
        claim["command"] = Value::from("claim");
        assert!(
            parse_effect(
                &serde_json::to_vec(&claim).unwrap(),
                ActorEffectCommand::Claim,
                MakerActorKindV1::Zcash,
            )
            .is_err()
        );
    }

    #[test]
    fn parser_accepts_exact_terminal_zec_followup_projection_only() {
        let exact = serde_json::json!({
            "schema_version": 1,
            "role": "maker",
            "outcome": "projected",
            "operation": "zcash_followup_claim",
            "phase": "completed",
            "revision": 4,
            "next_action": "complete"
        });

        // The Maker's follow-up claim: Zcash in TakerSellsForeign, LEZ in
        // TakerSellsLez.
        for operation in ["zcash_followup_claim", "lez_followup_claim"] {
            for command in [ActorEffectCommand::Claim, ActorEffectCommand::Drive] {
                let mut output = exact.clone();
                output["command"] = Value::from(command.name());
                output["operation"] = Value::from(operation);
                let parsed = parse_effect(
                    &serde_json::to_vec(&output).unwrap(),
                    command,
                    MakerActorKindV1::Zcash,
                )
                .unwrap();
                assert!(parsed.terminal);
            }
        }

        for (operation, phase, next_action) in [
            ("lez_revealing_claim", "completed", "complete"),
            ("zcash_revealing_claim", "completed", "complete"),
            ("zcash_followup_claim", "claim_evidence_available", "wait"),
            ("lez_followup_claim", "claim_evidence_available", "wait"),
            (
                "lez_followup_claim",
                "claim_evidence_available",
                "claim_lez",
            ),
            ("unknown_claim", "completed", "complete"),
        ] {
            for command in [ActorEffectCommand::Claim, ActorEffectCommand::Drive] {
                let mut output = exact.clone();
                output["command"] = Value::from(command.name());
                output["operation"] = Value::from(operation);
                output["phase"] = Value::from(phase);
                output["next_action"] = Value::from(next_action);
                assert!(
                    parse_effect(
                        &serde_json::to_vec(&output).unwrap(),
                        command,
                        MakerActorKindV1::Zcash,
                    )
                    .is_err()
                );
            }
        }

        for command in [ActorEffectCommand::Claim, ActorEffectCommand::Drive] {
            let mut output = exact.clone();
            output["command"] = Value::from(command.name());
            output.as_object_mut().unwrap().remove("operation");
            assert!(
                parse_effect(
                    &serde_json::to_vec(&output).unwrap(),
                    command,
                    MakerActorKindV1::Zcash,
                )
                .is_err()
            );
        }
    }

    #[test]
    fn parser_rejects_cross_pair_unknown_and_incoherent_progress() {
        for (kind, bytes) in [
            (
                MakerActorKindV1::Zcash,
                status("both_legs_locked", 3, "observe_revealing_claim"),
            ),
            (
                MakerActorKindV1::Bitcoin,
                status("future_phase", 3, "observe_revealing_claim"),
            ),
            (MakerActorKindV1::Zcash, status("completed", 4, "claim_lez")),
            (
                MakerActorKindV1::Zcash,
                status("both_legs_locked", 3, "complete"),
            ),
        ] {
            assert!(parse_status(&bytes, kind).is_err());
        }

        // A claim that ends refunded is the Maker's Zcash refund after its LEZ
        // claim was lost (issue #178): exactly `refunded` at phase `refunded`.
        assert!(
            parse_effect(
                &effect("claim", "refunded", "refunded", 4, "complete"),
                ActorEffectCommand::Claim,
                MakerActorKindV1::Zcash,
            )
            .is_ok_and(|parsed| parsed.terminal)
        );
        for (command, output_command, outcome, phase, next_action) in [
            (
                ActorEffectCommand::Claim,
                "claim",
                "refunded",
                "completed",
                "complete",
            ),
            (
                ActorEffectCommand::Claim,
                "claim",
                "completed",
                "refunded",
                "complete",
            ),
            (
                ActorEffectCommand::Recover,
                "recover",
                "completed",
                "completed",
                "complete",
            ),
            (
                ActorEffectCommand::Claim,
                "claim",
                "completed",
                "both_legs_locked",
                "claim_lez",
            ),
            (
                ActorEffectCommand::Claim,
                "drive",
                "completed",
                "completed",
                "complete",
            ),
        ] {
            assert!(
                parse_effect(
                    &effect(output_command, outcome, phase, 4, next_action),
                    command,
                    MakerActorKindV1::Zcash,
                )
                .is_err()
            );
        }

        for bytes in [
            effect("claim", "projected", "completed", 4, "complete"),
            zec_projected_claim_terminal_effect("lez_revealing_claim"),
            zec_projected_claim_terminal_effect("zcash_revealing_claim"),
        ] {
            assert!(
                parse_effect(&bytes, ActorEffectCommand::Claim, MakerActorKindV1::Zcash,).is_err()
            );
        }
    }
}

#[cfg(all(test, feature = "pair-zec"))]
mod exit_classification_tests {
    use std::os::unix::process::ExitStatusExt as _;
    use std::process::ExitStatus;

    use super::{ChildRunError, classify_exit};

    #[test]
    fn the_gate_serializes_only_the_makers_lez_claim() {
        use super::{ActorEffectCommand, submits_maker_lez_claim};
        // TakerSellsLez: the Maker's follow-up LEZ claim (claim evidence
        // available) is planned at its one LEZ account's nonce.
        assert!(submits_maker_lez_claim(
            ActorEffectCommand::Claim,
            Some("claim_lez")
        ));
        // TakerSellsForeign: the Maker's Zcash claim spends no LEZ nonce;
        // drives, refunds and waits are not claims.
        for (command, next_action) in [
            (ActorEffectCommand::Claim, Some("claim_zcash")),
            (ActorEffectCommand::Claim, Some("wait")),
            (ActorEffectCommand::Claim, None),
            (ActorEffectCommand::Drive, Some("claim_lez")),
            (ActorEffectCommand::Drive, Some("wait")),
            (ActorEffectCommand::Recover, Some("refund_zcash")),
        ] {
            assert!(
                !submits_maker_lez_claim(command, next_action),
                "{command:?} {next_action:?}"
            );
        }
    }

    #[cfg(feature = "pair-zec")]
    #[test]
    fn a_held_revealing_claim_needs_attention_only_near_its_refund_time() {
        use super::{RevealingClaimHold, claim_hold};
        // A third of the agreement's LEZ refund delay: the devnet V2 (30 min)
        // and V3 (12 min) profiles.
        for delay_seconds in [1_800, 720] {
            let margin = zec_reference_actor::revealing_claim_hold_attention_ms(delay_seconds);
            let refund_at = 10_000_000;
            let at = Some((refund_at, margin));
            assert_eq!(claim_hold(false, at, refund_at), RevealingClaimHold::Open);
            assert_eq!(
                claim_hold(true, at, refund_at - margin - 1),
                RevealingClaimHold::Held
            );
            assert_eq!(
                claim_hold(true, at, refund_at - margin),
                RevealingClaimHold::HeldNearRefund
            );
            assert_eq!(
                claim_hold(true, at, refund_at + 1),
                RevealingClaimHold::HeldNearRefund
            );
            assert_eq!(claim_hold(true, None, refund_at), RevealingClaimHold::Held);
        }
        assert_eq!(
            zec_reference_actor::revealing_claim_hold_attention_ms(720),
            240_000
        );
        assert_eq!(
            zec_reference_actor::revealing_claim_hold_attention_ms(1_800),
            600_000
        );
    }

    #[cfg(feature = "pair-zec")]
    #[test]
    fn a_waiting_lez_claim_yields_only_to_an_earlier_live_refund_time() {
        use super::waits_behind;
        let now = 1_000;
        assert!(waits_behind((5_000, "a"), (4_000, "b"), now));
        assert!(!waits_behind((4_000, "b"), (5_000, "a"), now));
        // Ties go by swap id, so exactly one of two equal claims goes.
        assert!(waits_behind((5_000, "b"), (5_000, "a"), now));
        assert!(!waits_behind((5_000, "a"), (5_000, "b"), now));
        // A claim past its refund time orders nothing.
        assert!(!waits_behind((5_000, "a"), (900, "b"), now));
        // A status without a refund time waits behind every live one.
        assert!(waits_behind((u64::MAX, "a"), (5_000, "b"), now));
    }

    #[cfg(feature = "pair-zec")]
    #[test]
    fn of_two_admitted_lez_claims_the_later_admission_yields() {
        // Review 4, L1: the tie-break had no test. Of two admissions seen by
        // each other, exactly one yields: the later one, ties by swap id.
        use super::yields_to_admission;
        assert!(yields_to_admission((100, "b"), (105, "a")));
        assert!(!yields_to_admission((105, "a"), (100, "b")));
        assert!(yields_to_admission((100, "a"), (100, "b")));
        assert!(!yields_to_admission((100, "b"), (100, "a")));
        assert!(!yields_to_admission((100, "a"), (100, "a")));
    }

    #[test]
    fn the_zec_actor_balance_refusal_backs_off_by_name_and_other_exits_do_not() {
        let refused = ExitStatus::from_raw(
            zec_reference_actor::LEZ_DEPOSITOR_BALANCE_INSUFFICIENT_EXIT_CODE << 8,
        );
        assert!(matches!(
            classify_exit(refused),
            ChildRunError::Retry("lez_depositor_balance_insufficient")
        ));
        assert!(matches!(
            classify_exit(ExitStatus::from_raw(2 << 8)),
            ChildRunError::Retry("actor_exit_failed")
        ));
        let exhausted = ExitStatus::from_raw(
            zec_reference_actor::LEZ_FIRST_LOCK_REPLAN_EXHAUSTED_EXIT_CODE << 8,
        );
        assert!(matches!(
            classify_exit(exhausted),
            ChildRunError::Fail("lez_first_lock_replan_exhausted")
        ));
        let claim_exhausted = ExitStatus::from_raw(
            zec_reference_actor::LEZ_REVEALING_CLAIM_REPLAN_EXHAUSTED_EXIT_CODE << 8,
        );
        assert!(matches!(
            classify_exit(claim_exhausted),
            ChildRunError::Retry("lez_revealing_claim_replan_exhausted")
        ));
        // FINDINGS 26: a claim refused after its window (nothing sent) backs
        // off; the next status names the actor's own refund.
        let window_closed =
            ExitStatus::from_raw(zec_reference_actor::LEZ_CLAIM_WINDOW_CLOSED_EXIT_CODE << 8);
        assert!(matches!(
            classify_exit(window_closed),
            ChildRunError::Retry("lez_claim_window_closed")
        ));
        let escrow_taken = ExitStatus::from_raw(
            zec_reference_actor::LEZ_ESCROW_ALREADY_INITIALIZED_EXIT_CODE << 8,
        );
        assert!(matches!(
            classify_exit(escrow_taken),
            ChildRunError::Fail("lez_escrow_already_initialized")
        ));
        // Review item 2: a Maker LEZ claim that can no longer land stops the
        // swap by name instead of backing off forever.
        let cannot_land =
            ExitStatus::from_raw(zec_reference_actor::LEZ_CLAIM_CANNOT_LAND_EXIT_CODE << 8);
        assert!(matches!(
            classify_exit(cannot_land),
            ChildRunError::Fail("lez_claim_cannot_land")
        ));
    }

    #[cfg(feature = "pair-zec")]
    #[test]
    fn a_claim_in_flight_holds_until_its_refund_time_and_a_failed_waiter_orders_nothing() {
        use super::{in_flight_claim_holds, waiting_claim_orders};
        use lez_swap_store::MakerActorScheduleState as State;
        assert!(in_flight_claim_holds(Some(5_000), 4_999));
        assert!(!in_flight_claim_holds(Some(5_000), 5_000));
        assert!(in_flight_claim_holds(None, u64::MAX));
        assert!(waiting_claim_orders(State::Queued, None));
        assert!(waiting_claim_orders(
            State::Leased,
            Some("actor_exit_failed")
        ));
        for class in [
            "lez_revealing_claim_in_flight",
            "lez_revealing_claim_held_near_refund",
            "lez_claim_waits_for_earlier_refund",
        ] {
            assert!(waiting_claim_orders(State::Backoff, Some(class)), "{class}");
        }
        assert!(!waiting_claim_orders(
            State::Backoff,
            Some("actor_exit_failed")
        ));
        assert!(!waiting_claim_orders(State::Backoff, None));
        assert!(!waiting_claim_orders(
            State::Failed,
            Some("lez_claim_cannot_land")
        ));
        assert!(!waiting_claim_orders(State::Terminal, None));
    }
}

#[cfg(test)]
mod failure_alphabet_tests {
    /// Every failure class this supervisor emits is a word of the shared
    /// alphabet, so the Maker's and the Taker's logs and rows cannot drift.
    #[test]
    fn every_failure_class_the_maker_emits_is_in_the_shared_alphabet() {
        let classes = lez_actor_supervision::failure_class_literals(include_str!("runtime.rs"));
        assert!(classes.len() >= 10, "{classes:?}");
        for class in &classes {
            assert!(
                lez_actor_supervision::validate_failure_class(class),
                "{class} is not a failure class"
            );
        }
        assert!(lez_actor_supervision::validate_failure_class(
            "coordinator_restarted"
        ));
    }
}

#[cfg(test)]
mod last_outcome_tests {
    use lez_swap_core::SwapId;

    use super::{maker_actor_last_outcome, record_last_outcome};

    /// #103 item 6: what an attempt ended with is the swap's last outcome,
    /// the actor's named wait included; a failed attempt replaces it by class.
    #[test]
    fn an_attempts_end_is_kept_as_the_swaps_last_outcome() {
        let swap = SwapId::new("r103-runtime-swap".to_owned()).unwrap();
        record_last_outcome(
            &swap,
            "recover",
            Some(
                br#"{"schema_version":1,"role":"maker","command":"recover","outcome":"awaiting_observation","chain":"bitcoin","phase":"both_legs_locked","revision":2,"next_action":"recover_maker_leg","wait":{"kind":"bitcoin_refund_maturity","chain":"bitcoin","until_height":1234,"chain_height":1229}}"#,
            ),
            None,
        );
        let kept = maker_actor_last_outcome(&swap).expect("kept");
        assert_eq!(kept.step, "recover");
        assert_eq!(kept.revision, Some(2));
        let wait = kept.waiting_for.expect("wait");
        assert_eq!(
            (wait.kind.as_str(), wait.until_height, wait.chain_height),
            ("bitcoin_refund_maturity", Some(1234), Some(1229))
        );
        record_last_outcome(&swap, "recover", None, Some("actor_timeout"));
        let failed = maker_actor_last_outcome(&swap).expect("kept");
        assert_eq!(failed.failure_class.as_deref(), Some("actor_timeout"));
        assert_eq!(failed.waiting_for, None);
    }
}

#[cfg(all(test, feature = "pair-zec"))]
mod prepared_bitcoin_lock_tests {
    use std::{fs, os::unix::fs::PermissionsExt as _, path::Path, time::Duration};

    use lez_swap_core::{
        Chain, ChainPosition, ConfirmationPolicy, Pair, RecoverySchedule, SwapCoordinator,
        SwapDirection, SwapId, TimelockSafety,
    };
    use lez_swap_store::{
        MakerActorKindV1, MakerActorLeaseOwner, MakerActorManifestV1, SqliteSwapStore,
    };

    use super::{
        ActorEffectCommand, MakerActorSupervisorConfig, admit_prepared_lez_lock,
        lez_lock_held_back, unix_now_ms,
    };

    fn register(store: &mut SqliteSwapStore, root: &Path, id: &str, pair: Pair) {
        let direction = SwapDirection::TakerSellsForeign;
        let (foreign, kind) = match pair {
            Pair::Bitcoin => (Chain::Bitcoin, MakerActorKindV1::Bitcoin),
            Pair::Zcash => (Chain::Zcash, MakerActorKindV1::Zcash),
            Pair::Monero => unreachable!("the gate's two pairs here"),
        };
        store
            .save(&SwapCoordinator::new_with_direction(
                SwapId::new(id).unwrap(),
                pair,
                direction,
                ConfirmationPolicy::new(2).unwrap(),
                RecoverySchedule::new(
                    pair,
                    direction,
                    ChainPosition::block_height(Chain::Lez, 100),
                    ChainPosition::block_height(foreign, 120),
                    TimelockSafety::between(Chain::Lez, foreign, 1_000, 1_200, 100).unwrap(),
                )
                .unwrap(),
            ))
            .unwrap();
        let swap_root = root.join(id);
        fs::create_dir_all(swap_root.join("state")).unwrap();
        store
            .register_maker_actor(
                &MakerActorManifestV1::new(
                    SwapId::new(id).unwrap(),
                    kind,
                    swap_root.join("config.json"),
                    [1; 32],
                    swap_root.join("actor"),
                    [2; 32],
                    swap_root.join("state").join("role.sqlite3"),
                )
                .unwrap(),
                10,
            )
            .unwrap();
    }

    #[test]
    fn a_prepared_bitcoin_lez_lock_is_sent_although_a_claim_reached_the_gate_after_it() {
        // Issue #176: the Node prepared a Bitcoin swap's LEZ escrow at the
        // account's nonces N and N+1; a Zcash follow-up LEZ claim then reached
        // the gate (claims never wait for a lock), was planned at N and sent.
        // The Bitcoin drive that sends the prepared pair was held behind that
        // claim, the claim took N, and the pair, never re-planned, was dead:
        // the swap expired with nothing locked. The pair is now sent; a claim
        // that loses its nonce to it is re-planned.
        let root = tempfile::tempdir().unwrap();
        fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let mut store = SqliteSwapStore::open(root.path().join("maker.sqlite3")).unwrap();
        register(&mut store, root.path(), "m5-btc-prepared", Pair::Bitcoin);
        register(&mut store, root.path(), "m5-btc-later", Pair::Bitcoin);
        register(&mut store, root.path(), "m5-zec-claim", Pair::Zcash);
        let btc = SwapId::new("m5-btc-prepared").unwrap();

        // 1. The preparer plans the pair: nothing was pending.
        assert_eq!(admit_prepared_lez_lock(&store, &btc, false), Ok(()));

        // 2. The claim reaches the gate and is submitted (its in-flight marker).
        let claim_state = root.path().join("m5-zec-claim/state/role.sqlite3");
        let now_ms = unix_now_ms();
        fs::write(
            zec_reference_actor::revealing_claim_in_flight_marker(&claim_state).unwrap(),
            format!(
                "follow-up LEZ claim submitted\nlez_refund_at_ms={}\nsubmitted_at_ms={now_ms}\n",
                now_ms + 3_600_000
            ),
        )
        .unwrap();

        // 3. The Bitcoin drive at `taker_lock_confirmed` sends the prepared pair.
        let lease = store
            .claim_maker_actor(&btc, MakerActorLeaseOwner::new([0xb7; 16]).unwrap(), 10)
            .unwrap()
            .expect("the Bitcoin swap's lease");
        let config =
            MakerActorSupervisorConfig::new(Duration::from_secs(20), 5, 30, 8_192).unwrap();
        let status = br#"{"schema_version":1,"role":"maker","state":"active","phase":"taker_lock_confirmed","revision":1,"next_action":"lock_lez"}"#;
        assert_eq!(
            lez_lock_held_back(&store, &lease, &config, ActorEffectCommand::Drive, status),
            Ok(false),
            "the prepared pair is sent, not held behind the claim"
        );

        // No new Bitcoin pair is planned while the claim holds the account.
        assert_eq!(
            admit_prepared_lez_lock(&store, &SwapId::new("m5-btc-later").unwrap(), false),
            Err("lez_lock_waits_for_claim")
        );
    }
}
