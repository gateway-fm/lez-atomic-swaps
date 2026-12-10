//! Prepared initiations: the authorities the Taker Node may admit and execute,
//! one entry per swap. A Zcash or Monero entry is the record the Node itself
//! persisted when it agreed the swap at take time (`zec_reserve_v1`,
//! `xmr_reserve_v1`), reloaded from the swap's own directory; a Bitcoin entry
//! is the Node-owned take's record or one of the owner's `prepared_btc`
//! entries. Every entry carries the same private material; the pair decides
//! which take path and which actor run it. No Zcash swap is read from the
//! startup configuration: a configuration that still names
//! `initiation.prepared_zec` is refused by name.

use super::{TakerServiceStartupError, validate_normalized_absolute};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt, fs,
    path::{Path, PathBuf},
};

use lez_bridge_protocol::RequestId;
use lez_swap_core::{Pair, SwapId};
use lez_swap_store::{
    MakerOfferId, SqliteTakerFacadeStore, TakerInitiationAuthorityV1, TakerInitiationFactsV1,
    TakerPrivateFileBindingV1,
};
use secp256k1::SecretKey;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use zeroize::Zeroizing;

use crate::{
    AuthenticatedOfferRefV1, RunLocalDelivery,
    secure_file::{PrivateFileIdentity, PrivateFileSnapshot, read_private_file_snapshot},
    taker_service::DynamicBtcRole,
};

const MAX_PREPARED_INITIATIONS: usize = 256;
const MAX_PREPARED_INPUT_BYTES: u64 = 256 * 1024;
const MAX_PREPARED_RECEIPT_BYTES: u64 = 16 * 1024;
const MAX_SIGNING_KEY_BYTES: u64 = 32;

/// Existing registry plus the bounded set of prepared swap authorities.
pub struct ConfiguredTakerInitiationContext {
    execute_prepared: bool,
    registry: SqliteTakerFacadeStore,
    /// The Zcash actors' supervision schedule, its own file beside the registry.
    #[cfg(feature = "pair-zec")]
    schedule: lez_swap_store::SqliteTakerActorSchedule,
    prepared_by_offer: BTreeMap<Box<str>, PreparedTakerInitiationV1>,
    /// Node-owned Bitcoin lifecycle: prepares any live Bitcoin offer at take time.
    dynamic_btc: Option<std::sync::Arc<DynamicBtcRole>>,
    /// Take-time Zcash agreement (`zec_reserve_v1`) over the same LEZ role.
    #[cfg(feature = "pair-zec")]
    dynamic_zec: Option<std::sync::Arc<crate::taker_service::DynamicZecRole>>,
    /// Take-time Monero agreement (`xmr_reserve_v1`) over the same LEZ role.
    #[cfg(feature = "pair-xmr")]
    dynamic_xmr: Option<std::sync::Arc<crate::taker_service::DynamicXmrRole>>,
}

impl ConfiguredTakerInitiationContext {
    /// Whether admitted prepared swaps execute Chat acceptance before response.
    #[must_use]
    pub const fn execution_enabled(&self) -> bool {
        self.execute_prepared
    }

    /// Reports whether at least one prepared entry runs the given pair.
    #[must_use]
    pub fn has_pair(&self, pair: Pair) -> bool {
        #[cfg(feature = "pair-zec")]
        let dynamic_zec = pair == Pair::Zcash && self.dynamic_zec.is_some();
        #[cfg(not(feature = "pair-zec"))]
        let dynamic_zec = false;
        #[cfg(feature = "pair-xmr")]
        let dynamic_xmr = pair == Pair::Monero && self.dynamic_xmr.is_some();
        #[cfg(not(feature = "pair-xmr"))]
        let dynamic_xmr = false;
        (pair == Pair::Bitcoin && self.dynamic_btc.is_some())
            || dynamic_zec
            || dynamic_xmr
            || self
                .prepared_by_offer
                .values()
                .any(|prepared| prepared.facts().route().pair() == pair)
    }

    /// The Node-owned Bitcoin lifecycle, when configured.
    #[must_use]
    pub fn dynamic_btc(&self) -> Option<std::sync::Arc<DynamicBtcRole>> {
        self.dynamic_btc.clone()
    }

    /// The take-time Zcash agreement, when configured.
    #[cfg(feature = "pair-zec")]
    #[must_use]
    pub(crate) fn dynamic_zec(
        &self,
    ) -> Option<std::sync::Arc<crate::taker_service::DynamicZecRole>> {
        self.dynamic_zec.clone()
    }

    /// The take-time Monero agreement, when configured.
    #[cfg(feature = "pair-xmr")]
    #[must_use]
    pub(crate) fn dynamic_xmr(
        &self,
    ) -> Option<std::sync::Arc<crate::taker_service::DynamicXmrRole>> {
        self.dynamic_xmr.clone()
    }

    /// Prepared Monero swaps whose actor is provisioned (receipt bound): the
    /// swaps the Node's Monero supervisor drives.
    #[cfg(feature = "pair-xmr")]
    pub(crate) fn xmr_bound_swaps(&self) -> Vec<PreparedTakerInitiationV1> {
        self.prepared_by_offer
            .values()
            .filter(|prepared| {
                prepared.facts().route().pair() == Pair::Monero
                    && prepared.execution().receipt_binding().is_some()
            })
            .cloned()
            .collect()
    }

    /// Node-owned Bitcoin swaps whose actor is activated (receipt bound):
    /// the swaps the Taker observer keeps driving.
    pub(crate) fn dynamic_bound_swaps(&self) -> Vec<PreparedTakerInitiationV1> {
        self.prepared_by_offer
            .values()
            .filter(|prepared| {
                prepared.execution().dynamic() && prepared.execution().receipt_binding().is_some()
            })
            .cloned()
            .collect()
    }

    /// Prepared Zcash swaps whose actor is activated (receipt bound): the
    /// swaps whose admitted terminal action the Node keeps re-driving.
    #[cfg(feature = "pair-zec")]
    pub(crate) fn zec_bound_swaps(&self) -> Vec<PreparedTakerInitiationV1> {
        self.prepared_by_offer
            .values()
            .filter(|prepared| {
                prepared.facts().route().pair() == Pair::Zcash
                    && prepared.execution().receipt_binding().is_some()
            })
            .cloned()
            .collect()
    }

    /// Refuses to start while this Node holds an open ZEC `TakerSellsLez` swap
    /// agreed under a profile of the earlier reveal order (the Maker revealed
    /// first on LEZ): this release refuses that agreement
    /// (`ZecAgreementV1Error::LegacyRevealOrder`), so its actor could neither
    /// claim nor refund. There is no upgrade between releases before 1.0.0
    /// (issue #133): such a swap is finished or refunded by the release that
    /// started it. Completed and refunded swaps do not block.
    ///
    /// # Errors
    ///
    /// Names every blocking swap.
    #[cfg(feature = "pair-zec")]
    pub fn refuse_start_with_legacy_zec_swaps(&self) -> anyhow::Result<()> {
        let bound = self.zec_bound_swaps();
        let blocking = legacy_open_zec_swaps(
            bound.iter().map(|prepared| {
                (
                    prepared.swap_id().as_str(),
                    prepared.execution().agreement_output(),
                )
            }),
            &self.schedule,
        );
        anyhow::ensure!(
            blocking.is_empty(),
            "this Taker Node holds open ZEC TakerSellsLez swaps agreed in the earlier reveal order, which this release cannot resume: {}; finish or refund them with the previous release first (no upgrade between releases before 1.0.0, issue #133), then start this one",
            blocking.join(", ")
        );
        Ok(())
    }

    /// Adds a swap prepared at take time; the same offer may not be prepared twice.
    pub(crate) fn insert_prepared(
        &mut self,
        prepared: PreparedTakerInitiationV1,
    ) -> Result<(), ()> {
        if self.prepared_by_offer.len() >= MAX_PREPARED_INITIATIONS {
            return Err(());
        }
        let key: Box<str> = prepared.offer_id().as_str().into();
        if let Some(existing) = self.prepared_by_offer.get(&key) {
            return if existing.swap_id() == prepared.swap_id() {
                Ok(())
            } else {
                Err(())
            };
        }
        self.prepared_by_offer.insert(key, prepared);
        Ok(())
    }

    /// Number of prepared entries this process holds.
    #[must_use]
    pub fn prepared_count(&self) -> usize {
        self.prepared_by_offer.len()
    }

    /// Looks up one fixed entry by authenticated offer identity.
    #[must_use]
    pub fn prepared_for_offer(
        &self,
        offer_id: &MakerOfferId,
    ) -> Option<&PreparedTakerInitiationV1> {
        self.prepared_by_offer.get(offer_id.as_str())
    }

    /// Looks up one fixed entry by application swap identity.
    ///
    /// The set is bounded and holds one entry per offer.
    #[must_use]
    pub fn prepared_for_swap(&self, swap_id: &SwapId) -> Option<&PreparedTakerInitiationV1> {
        self.prepared_by_offer
            .values()
            .find(|prepared| prepared.swap_id() == swap_id)
    }

    /// Captures or revalidates the completed receipt for this process incarnation.
    pub(crate) fn bind_prepared_receipt(&mut self, swap_id: &SwapId) -> Result<(), ()> {
        let prepared = self
            .prepared_by_offer
            .values_mut()
            .find(|prepared| prepared.swap_id() == swap_id)
            .ok_or(())?;
        let binding =
            load_required_receipt_binding(prepared.execution.receipt_output()).map_err(|_| ())?;
        if prepared
            .execution
            .receipt_binding
            .is_some_and(|expected| expected != binding)
        {
            return Err(());
        }
        prepared.execution.receipt_binding = Some(binding);
        // A bound Zcash swap is the supervisor's from here: queued at
        // generation zero, due at the next tick (a replay keeps its row).
        #[cfg(feature = "pair-zec")]
        if prepared.facts().route().pair() == Pair::Zcash {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |elapsed| elapsed.as_secs());
            self.schedule
                .register(prepared.swap_id().as_str(), now)
                .map_err(|_| ())?;
        }
        Ok(())
    }

    /// Mutably borrows the already-existing standalone registry.
    #[must_use]
    pub const fn registry_mut(&mut self) -> &mut SqliteTakerFacadeStore {
        &mut self.registry
    }

    /// Mutably borrows the Zcash actors' supervision schedule.
    #[cfg(feature = "pair-zec")]
    pub(crate) const fn schedule_mut(&mut self) -> &mut lez_swap_store::SqliteTakerActorSchedule {
        &mut self.schedule
    }
}

impl fmt::Debug for ConfiguredTakerInitiationContext {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ConfiguredTakerInitiationContext")
            .field("execution_enabled", &self.execute_prepared)
            .field("registry", &"[REDACTED]")
            .field("prepared_count", &self.prepared_by_offer.len())
            .field("dynamic_btc", &self.dynamic_btc.is_some())
            .finish_non_exhaustive()
    }
}

/// Static service-owned authority selected after a client supplies public facts.
#[derive(Clone)]
pub struct PreparedTakerInitiationV1 {
    facts: TakerInitiationFactsV1,
    reservation_id: RequestId,
    authority: TakerInitiationAuthorityV1,
    execution: PreparedExecutionV1,
}

impl PreparedTakerInitiationV1 {
    /// Exact route-fixed public facts prepared by the owner.
    #[must_use]
    pub const fn facts(&self) -> &TakerInitiationFactsV1 {
        &self.facts
    }

    /// Fixed application swap identity; never supplied by the client.
    #[must_use]
    pub const fn swap_id(&self) -> &SwapId {
        self.facts.swap_id()
    }

    /// Fixed authenticated offer identity.
    #[must_use]
    pub const fn offer_id(&self) -> &MakerOfferId {
        self.facts.offer_id()
    }

    /// Fixed Maker reservation identity.
    pub const fn reservation_id(&self) -> &RequestId {
        &self.reservation_id
    }

    /// Maker identity derived from the referenced Delivery source.
    #[must_use]
    pub const fn maker_identity(&self) -> &[u8; 33] {
        self.facts.maker_identity()
    }

    /// Borrows the complete redacted authority for atomic registry admission.
    #[must_use]
    pub const fn authority(&self) -> &TakerInitiationAuthorityV1 {
        &self.authority
    }

    /// Borrows the redacted execution-ready material retained at startup.
    #[must_use]
    pub const fn execution(&self) -> &PreparedExecutionV1 {
        &self.execution
    }
}

impl fmt::Debug for PreparedTakerInitiationV1 {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PreparedTakerInitiationV1")
            .field("configured", &true)
            .finish_non_exhaustive()
    }
}

/// Process-incarnation binding for one completed prepared receipt.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct PreparedReceiptBindingV1 {
    sha256: [u8; 32],
    identity: PrivateFileIdentity,
}

impl PreparedReceiptBindingV1 {
    pub(crate) const fn sha256(self) -> [u8; 32] {
        self.sha256
    }

    pub(crate) const fn identity(self) -> PrivateFileIdentity {
        self.identity
    }
}

/// Cloneable, execution-ready ZEC input retained inside the owner process.
///
/// Its public surface is intentionally opaque: only the service executor in
/// this crate can borrow private bytes or configured paths, while `Debug`
/// never reveals either.
#[derive(Clone)]
pub struct PreparedExecutionV1 {
    authenticated_offer: AuthenticatedOfferRefV1,
    unsigned_draft_path: PathBuf,
    unsigned_draft: Zeroizing<Vec<u8>>,
    unsigned_draft_sha256: [u8; 32],
    signing_key_path: PathBuf,
    signing_key: Zeroizing<[u8; 32]>,
    source_config_path: PathBuf,
    source_config_sha256: [u8; 32],
    chat_socket: PathBuf,
    agreement_output: PathBuf,
    actor_root: PathBuf,
    receipt_output: PathBuf,
    receipt_binding: Option<PreparedReceiptBindingV1>,
    dynamic: bool,
}

impl PreparedExecutionV1 {
    pub(crate) const fn authenticated_offer(&self) -> &AuthenticatedOfferRefV1 {
        &self.authenticated_offer
    }

    /// Whether the Node prepared this swap itself at take time (ADR 0213)
    /// rather than reading it from the owner's `prepared_btc` entries.
    pub(crate) const fn dynamic(&self) -> bool {
        self.dynamic
    }

    pub(crate) fn unsigned_draft_path(&self) -> &Path {
        &self.unsigned_draft_path
    }

    pub(crate) fn unsigned_draft(&self) -> &[u8] {
        &self.unsigned_draft
    }

    pub(crate) const fn unsigned_draft_sha256(&self) -> [u8; 32] {
        self.unsigned_draft_sha256
    }

    pub(crate) fn signing_key(&self) -> &[u8; 32] {
        &self.signing_key
    }

    pub(crate) fn signing_key_path(&self) -> &Path {
        &self.signing_key_path
    }

    pub(crate) fn source_config_path(&self) -> &Path {
        &self.source_config_path
    }

    pub(crate) const fn source_config_sha256(&self) -> [u8; 32] {
        self.source_config_sha256
    }

    pub(crate) fn chat_socket(&self) -> &Path {
        &self.chat_socket
    }

    pub(crate) fn agreement_output(&self) -> &Path {
        &self.agreement_output
    }

    pub(crate) fn actor_root(&self) -> &Path {
        &self.actor_root
    }

    pub(crate) fn receipt_output(&self) -> &Path {
        &self.receipt_output
    }

    pub(crate) const fn receipt_binding(&self) -> Option<PreparedReceiptBindingV1> {
        self.receipt_binding
    }
}

impl fmt::Debug for PreparedExecutionV1 {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PreparedExecutionV1")
            .field("configured", &true)
            .finish_non_exhaustive()
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct InitiationConfigurationV1 {
    /// Execute the take (the Chat rounds with the Maker and the acceptance)
    /// when an initiation is admitted.
    #[serde(default)]
    execute_prepared: bool,
    registry_database: PathBuf,
    #[serde(default)]
    prepared_btc: Vec<PreparedConfigurationV1>,
    /// Node-owned Bitcoin lifecycle configuration (`BtcRoleConfigV1`).
    #[serde(default)]
    btc_role_config: Option<PathBuf>,
    /// Zcash role configuration (`ZecRoleConfigV1`): take any live Zcash
    /// offer at take time over the Bitcoin lifecycle's LEZ role.
    #[cfg(feature = "pair-zec")]
    #[serde(default)]
    zec_role_config: Option<PathBuf>,
    /// Monero role configuration (`XmrRoleConfigV1`): take any live Monero
    /// offer at take time over the Bitcoin lifecycle's LEZ role.
    #[cfg(feature = "pair-xmr")]
    #[serde(default)]
    xmr_role_config: Option<PathBuf>,
    /// The Node refunds a Monero swap's LEZ (tag 16) by itself from `R`
    /// (finalized LEZ time) while the Maker has not claimed. On unless set
    /// to `false`, which leaves the refund to the owner's command; the
    /// owner's refund works either way.
    #[cfg(feature = "pair-xmr")]
    #[serde(default = "automatic_refund_default")]
    xmr_automatic_refund: bool,
}

#[cfg(feature = "pair-xmr")]
const fn automatic_refund_default() -> bool {
    true
}

impl InitiationConfigurationV1 {
    /// Every configured entry with the pair its array names.
    fn entries(&self) -> impl Iterator<Item = (Pair, &PreparedConfigurationV1)> {
        self.prepared_btc.iter().map(|entry| (Pair::Bitcoin, entry))
    }
}

/// One prepared swap: the record a take persists in its swap directory (the
/// Node-owned Bitcoin take, the take-time Zcash and Monero agreements), or one
/// of the owner's `prepared_btc` entries.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PreparedConfigurationV1 {
    pub(crate) source_id: Box<str>,
    pub(crate) swap_id: SwapId,
    pub(crate) offer_id: MakerOfferId,
    pub(crate) reservation_id: RequestId,
    pub(crate) foreign_units: u64,
    pub(crate) lez_units: u128,
    pub(crate) signed_envelope: ImmutablePrivateFileV1,
    pub(crate) unsigned_draft: ImmutablePrivateFileV1,
    pub(crate) signing_key: SecretPrivateFileV1,
    pub(crate) source_config: ImmutablePrivateFileV1,
    pub(crate) agreement_output: PathBuf,
    pub(crate) actor_root: PathBuf,
    pub(crate) receipt_output: PathBuf,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ImmutablePrivateFileV1 {
    pub(crate) path: PathBuf,
    #[serde(
        deserialize_with = "deserialize_sha256",
        serialize_with = "serialize_sha256"
    )]
    pub(crate) sha256: [u8; 32],
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SecretPrivateFileV1 {
    pub(crate) path: PathBuf,
}

#[allow(clippy::too_many_lines)]
pub(super) fn build_initiation_context(
    configuration: &InitiationConfigurationV1,
    source_bindings: &BTreeMap<Box<str>, (usize, [u8; 33])>,
    delivery_sources: &[RunLocalDelivery],
    chat_socket: Option<&Path>,
) -> Result<ConfiguredTakerInitiationContext, TakerServiceStartupError> {
    let registry = SqliteTakerFacadeStore::open_existing(&configuration.registry_database)
        .map_err(|_| TakerServiceStartupError::InitiationUnavailable)?;
    // The schedule is created on first start beside the registry; the
    // registry itself validates its exact table set and is not touched.
    #[cfg(feature = "pair-zec")]
    let schedule = lez_swap_store::SqliteTakerActorSchedule::open(
        configuration
            .registry_database
            .with_file_name("taker-actor-schedule.sqlite3"),
    )
    .map_err(|_| TakerServiceStartupError::InitiationUnavailable)?;
    let mut prepared_by_offer = BTreeMap::new();
    // The swaps the registry admitted: a persisted preparation of one of them
    // wins over another preparation of the same offer (a take that lost).
    let admitted: std::collections::BTreeSet<Box<str>> = registry
        .list_initiations()
        .map_err(|_| TakerServiceStartupError::InitiationUnavailable)?
        .into_iter()
        .map(|facts| facts.swap_id().as_str().into())
        .collect();

    for (expected_pair, configured) in configuration.entries() {
        let entry = load_prepared_entry(
            expected_pair,
            configured,
            source_bindings,
            delivery_sources,
            chat_socket,
            false,
        )?;
        if prepared_by_offer
            .insert(configured.offer_id.as_str().into(), entry)
            .is_some()
        {
            return Err(TakerServiceStartupError::InvalidConfiguration);
        }
    }

    let dynamic_btc = configuration
        .btc_role_config
        .as_deref()
        .map(|path| {
            let chat_socket = chat_socket.ok_or(TakerServiceStartupError::InvalidConfiguration)?;
            DynamicBtcRole::load(path, chat_socket, source_bindings, delivery_sources)
                .map_err(|_| TakerServiceStartupError::InvalidConfiguration)
        })
        .transpose()?
        .map(std::sync::Arc::new);
    if let Some(dynamic) = &dynamic_btc {
        // A swap this Node prepared earlier stays visible as long as its files
        // still verify; one that no longer does (an aborted take under an older
        // role configuration) is reported and skipped rather than keeping the
        // whole Node from starting.
        for configured in dynamic.persisted_entries() {
            match load_prepared_entry(
                Pair::Bitcoin,
                &configured,
                source_bindings,
                delivery_sources,
                chat_socket,
                true,
            ) {
                Ok(entry) => restore_prepared(&mut prepared_by_offer, entry, &admitted),
                Err(error) => eprintln!(
                    "taker: persisted swap {} no longer loads ({error}); skipped",
                    configured.swap_id.as_str()
                ),
            }
        }
    }

    #[cfg(feature = "pair-zec")]
    let dynamic_zec = match (&configuration.zec_role_config, &dynamic_btc) {
        (None, _) => None,
        (Some(_), None) => return Err(TakerServiceStartupError::InvalidConfiguration),
        (Some(path), Some(btc)) => {
            let role = crate::taker_service::DynamicZecRole::load(path, std::sync::Arc::clone(btc))
                .map_err(|_| TakerServiceStartupError::InvalidConfiguration)?;
            // As the Bitcoin swaps above: a swap prepared earlier stays
            // visible while its files verify; one that no longer does is
            // reported and skipped.
            for configured in role.persisted_entries() {
                match role.load_entry(&configured) {
                    Ok(entry) => restore_prepared(&mut prepared_by_offer, entry, &admitted),
                    Err(error) => eprintln!(
                        "taker: persisted ZEC swap {} no longer loads ({error:#}); skipped",
                        configured.swap_id.as_str()
                    ),
                }
            }
            let role = std::sync::Arc::new(role);
            role.spawn_sidecar_keepalive();
            Some(role)
        }
    };

    #[cfg(feature = "pair-xmr")]
    let dynamic_xmr = match (&configuration.xmr_role_config, &dynamic_btc) {
        (None, _) => None,
        (Some(_), None) => return Err(TakerServiceStartupError::InvalidConfiguration),
        (Some(path), Some(btc)) => {
            let role = crate::taker_service::DynamicXmrRole::load(path, std::sync::Arc::clone(btc))
                .map_err(|_| TakerServiceStartupError::InvalidConfiguration)?
                .with_automatic_refund(configuration.xmr_automatic_refund);
            // As the Zcash swaps above.
            for configured in role.persisted_entries() {
                match role.load_entry(&configured) {
                    Ok(entry) => restore_prepared(&mut prepared_by_offer, entry, &admitted),
                    Err(error) => eprintln!(
                        "taker: persisted XMR swap {} no longer loads ({error:#}); skipped",
                        configured.swap_id.as_str()
                    ),
                }
            }
            let role = std::sync::Arc::new(role);
            role.spawn_sidecar_keepalive();
            Some(role)
        }
    };

    Ok(ConfiguredTakerInitiationContext {
        execute_prepared: configuration.execute_prepared,
        registry,
        #[cfg(feature = "pair-zec")]
        schedule,
        prepared_by_offer,
        dynamic_btc,
        #[cfg(feature = "pair-zec")]
        dynamic_zec,
        #[cfg(feature = "pair-xmr")]
        dynamic_xmr,
    })
}

/// Puts one persisted preparation back under its offer. Two preparations of
/// one offer (concurrent takes of it, one of which lost) keep the one the
/// registry admitted; between two unadmitted ones the first read stays. The
/// other is reported and left out, so a restart never swaps an admitted swap
/// for a losing preparation.
fn restore_prepared(
    prepared_by_offer: &mut BTreeMap<Box<str>, PreparedTakerInitiationV1>,
    entry: PreparedTakerInitiationV1,
    admitted: &std::collections::BTreeSet<Box<str>>,
) {
    let key: Box<str> = entry.offer_id().as_str().into();
    let (kept, dropped) = match prepared_by_offer.remove(&key) {
        None => (entry, None),
        Some(existing)
            if replaces_restored(
                existing.swap_id().as_str(),
                entry.swap_id().as_str(),
                admitted,
            ) =>
        {
            (entry, Some(existing))
        }
        Some(existing) => (existing, Some(entry)),
    };
    if let Some(dropped) = dropped {
        eprintln!(
            "taker: persisted swap {} duplicates offer {} of swap {}; keeping {}",
            dropped.swap_id().as_str(),
            key,
            kept.swap_id().as_str(),
            kept.swap_id().as_str()
        );
    }
    prepared_by_offer.insert(key, kept);
}

/// Whether a restored preparation of `candidate` replaces the one of
/// `existing` for the same offer: only an admitted one replaces an
/// unadmitted one.
fn replaces_restored(
    existing: &str,
    candidate: &str,
    admitted: &std::collections::BTreeSet<Box<str>>,
) -> bool {
    !admitted.contains(existing) && admitted.contains(candidate)
}

/// Loads one prepared entry, revalidating every bound file against its
/// digest and the offer against its Delivery source.
pub(crate) fn load_prepared_entry(
    expected_pair: Pair,
    configured: &PreparedConfigurationV1,
    source_bindings: &BTreeMap<Box<str>, (usize, [u8; 33])>,
    delivery_sources: &[RunLocalDelivery],
    chat_socket: Option<&Path>,
    dynamic: bool,
) -> Result<PreparedTakerInitiationV1, TakerServiceStartupError> {
    let (source_index, maker_identity) = source_bindings
        .get(&configured.source_id)
        .copied()
        .ok_or(TakerServiceStartupError::InvalidConfiguration)?;
    let (signed_envelope, signed_snapshot) = read_immutable_snapshot_binding(
        &configured.signed_envelope,
        "prepared Taker signed envelope",
    )?;
    let authenticated = delivery_sources
        .get(source_index)
        .ok_or(TakerServiceStartupError::InvalidConfiguration)?
        .authenticate_envelope(signed_snapshot.bytes())
        .map_err(|_| TakerServiceStartupError::InvalidConfiguration)?;
    let route = authenticated.offer().route();
    if authenticated.maker_identity() != &maker_identity
        || authenticated.offer().id() != &configured.offer_id
        || route.pair() != expected_pair
        || authenticated
            .offer()
            .quote_foreign_amount(configured.foreign_units)
            .ok()
            != Some(configured.lez_units)
        || authenticated.commitment() != configured.signed_envelope.sha256
    {
        return Err(TakerServiceStartupError::InvalidConfiguration);
    }
    let (unsigned_draft, unsigned_draft_snapshot) = read_immutable_snapshot_binding(
        &configured.unsigned_draft,
        "prepared Taker unsigned draft",
    )?;
    let (signing_key, signing_key_bytes) =
        read_secret_binding(&configured.signing_key, "prepared Taker signing key")?;
    let source_config = read_immutable_binding(
        &configured.source_config,
        "prepared Taker actor configuration",
    )?;
    let authority = TakerInitiationAuthorityV1::new(
        configured.source_id.clone(),
        configured.reservation_id.clone(),
        signed_envelope,
        unsigned_draft,
        signing_key,
        source_config,
        configured.agreement_output.clone(),
        configured.actor_root.clone(),
        configured.receipt_output.clone(),
    )
    .map_err(|_| TakerServiceStartupError::InvalidConfiguration)?;
    let facts = TakerInitiationFactsV1::new(
        configured.swap_id.clone(),
        configured.offer_id.clone(),
        route,
        maker_identity,
        configured.signed_envelope.sha256,
        configured.foreign_units,
        configured.lez_units,
    )
    .map_err(|_| TakerServiceStartupError::InvalidConfiguration)?;
    let execution = PreparedExecutionV1 {
        authenticated_offer: authenticated,
        unsigned_draft_path: configured.unsigned_draft.path.clone(),
        unsigned_draft: unsigned_draft_snapshot.into_bytes(),
        unsigned_draft_sha256: configured.unsigned_draft.sha256,
        signing_key_path: configured.signing_key.path.clone(),
        signing_key: signing_key_bytes,
        source_config_path: configured.source_config.path.clone(),
        source_config_sha256: configured.source_config.sha256,
        chat_socket: chat_socket
            .ok_or(TakerServiceStartupError::InvalidConfiguration)?
            .to_path_buf(),
        agreement_output: configured.agreement_output.clone(),
        actor_root: configured.actor_root.clone(),
        receipt_output: configured.receipt_output.clone(),
        receipt_binding: load_optional_receipt_binding(&configured.receipt_output)?,
        dynamic,
    };
    Ok(PreparedTakerInitiationV1 {
        facts,
        reservation_id: configured.reservation_id.clone(),
        authority,
        execution,
    })
}

fn load_optional_receipt_binding(
    path: &Path,
) -> Result<Option<PreparedReceiptBindingV1>, TakerServiceStartupError> {
    match fs::symlink_metadata(path) {
        Ok(_) => load_required_receipt_binding(path).map(Some),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(TakerServiceStartupError::InitiationUnavailable),
    }
}

fn load_required_receipt_binding(
    path: &Path,
) -> Result<PreparedReceiptBindingV1, TakerServiceStartupError> {
    let snapshot = read_private_file_snapshot(
        path,
        MAX_PREPARED_RECEIPT_BYTES,
        "prepared Taker acceptance receipt",
    )
    .map_err(|_| TakerServiceStartupError::InitiationUnavailable)?;
    Ok(PreparedReceiptBindingV1 {
        sha256: Sha256::digest(snapshot.bytes()).into(),
        identity: snapshot.identity(),
    })
}

fn read_immutable_binding(
    configured: &ImmutablePrivateFileV1,
    purpose: &str,
) -> Result<TakerPrivateFileBindingV1, TakerServiceStartupError> {
    read_immutable_snapshot_binding(configured, purpose).map(|(binding, _snapshot)| binding)
}

fn read_immutable_snapshot_binding(
    configured: &ImmutablePrivateFileV1,
    purpose: &str,
) -> Result<(TakerPrivateFileBindingV1, PrivateFileSnapshot), TakerServiceStartupError> {
    let snapshot = read_prepared_snapshot(&configured.path, MAX_PREPARED_INPUT_BYTES, purpose)?;
    if Sha256::digest(snapshot.bytes()).as_slice() != configured.sha256 {
        return Err(TakerServiceStartupError::InvalidConfiguration);
    }
    let identity = snapshot.identity();
    let binding = TakerPrivateFileBindingV1::immutable(
        configured.path.clone(),
        configured.sha256,
        identity.device(),
        identity.inode(),
    )
    .map_err(|_| TakerServiceStartupError::InvalidConfiguration)?;
    Ok((binding, snapshot))
}

fn read_secret_binding(
    configured: &SecretPrivateFileV1,
    purpose: &str,
) -> Result<(TakerPrivateFileBindingV1, Zeroizing<[u8; 32]>), TakerServiceStartupError> {
    let snapshot = read_prepared_snapshot(&configured.path, MAX_SIGNING_KEY_BYTES, purpose)?;
    let identity = snapshot.identity();
    if snapshot.bytes().len() != 32 || SecretKey::from_slice(snapshot.bytes()).is_err() {
        return Err(TakerServiceStartupError::InvalidConfiguration);
    }

    let mut key_bytes = Zeroizing::new([0_u8; 32]);
    key_bytes.copy_from_slice(snapshot.bytes());
    let binding = TakerPrivateFileBindingV1::secret(
        configured.path.clone(),
        identity.device(),
        identity.inode(),
    )
    .map_err(|_| TakerServiceStartupError::InvalidConfiguration)?;
    Ok((binding, key_bytes))
}

fn read_prepared_snapshot(
    path: &Path,
    maximum_bytes: u64,
    purpose: &str,
) -> Result<PrivateFileSnapshot, TakerServiceStartupError> {
    read_private_file_snapshot(path, maximum_bytes, purpose)
        .map_err(|_| TakerServiceStartupError::InitiationUnavailable)
}

fn serialize_sha256<S>(value: &[u8; 32], serializer: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    serializer.serialize_str(&hex::encode(value))
}

fn deserialize_sha256<'de, D>(deserializer: D) -> Result<[u8; 32], D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde::de::Error as _;

    let encoded = Box::<str>::deserialize(deserializer)?;
    if encoded.len() != 64
        || encoded
            .bytes()
            .any(|byte| !byte.is_ascii_digit() && !(b'a'..=b'f').contains(&byte))
    {
        return Err(D::Error::custom("invalid SHA-256"));
    }
    let mut digest = [0_u8; 32];
    hex::decode_to_slice(encoded.as_bytes(), &mut digest)
        .map_err(|_| D::Error::custom("invalid SHA-256"))?;
    Ok(digest)
}

/// Validates the owner's `prepared_btc` entries against the already-checked Delivery sources.
pub(super) fn validate_initiation(
    initiation: &InitiationConfigurationV1,
    source_ids: &BTreeSet<&str>,
    chat_socket_configured: bool,
) -> Result<(), TakerServiceStartupError> {
    let entry_count = initiation.entries().count();
    if entry_count > MAX_PREPARED_INITIATIONS
        || !validate_normalized_absolute(&initiation.registry_database)
        || (entry_count > 0 && !chat_socket_configured)
    {
        return Err(TakerServiceStartupError::InvalidConfiguration);
    }

    let mut swaps = BTreeSet::new();
    let mut offers = BTreeSet::new();
    let mut reservations = BTreeSet::new();
    let mut paths = BTreeSet::from([initiation.registry_database.as_path()]);
    for (_, prepared) in initiation.entries() {
        if !source_ids.contains(prepared.source_id.as_ref())
            || !swaps.insert(prepared.swap_id.as_str())
            || !offers.insert(prepared.offer_id.as_str())
            || !reservations.insert(prepared.reservation_id.as_str())
            || prepared.foreign_units == 0
            || prepared.lez_units == 0
        {
            return Err(TakerServiceStartupError::InvalidConfiguration);
        }
        for path in [
            &prepared.signed_envelope.path,
            &prepared.unsigned_draft.path,
            &prepared.signing_key.path,
            &prepared.source_config.path,
            &prepared.agreement_output,
            &prepared.actor_root,
            &prepared.receipt_output,
        ] {
            if !validate_normalized_absolute(path) || !paths.insert(path.as_path()) {
                return Err(TakerServiceStartupError::InvalidConfiguration);
            }
        }
    }
    Ok(())
}

/// The swaps among `bound` (swap id, countersigned agreement file) whose
/// agreement is a `TakerSellsLez` one under a profile of the earlier reveal
/// order and whose schedule has not ended (completed or refunded).
#[cfg(feature = "pair-zec")]
pub(crate) fn legacy_open_zec_swaps<'a>(
    bound: impl IntoIterator<Item = (&'a str, &'a Path)>,
    schedule: &lez_swap_store::SqliteTakerActorSchedule,
) -> Vec<String> {
    bound
        .into_iter()
        .filter(|(swap_id, _)| {
            !schedule
                .record(swap_id)
                .ok()
                .flatten()
                .is_some_and(|record| {
                    record.schedule_state() == lez_actor_supervision::ScheduleState::Terminal
                })
        })
        .filter(|(_, agreement)| {
            fs::read(agreement).is_ok_and(|wire| lez_zec_swap_sdk::legacy_taker_sells_lez(&wire))
        })
        .map(|(swap_id, _)| swap_id.to_owned())
        .collect()
}

#[cfg(all(test, feature = "pair-zec"))]
mod legacy_start_tests {
    use super::*;
    use lez_actor_supervision::AttemptResolution;
    use lez_swap_core::SwapDirection;
    use lez_zec_swap_sdk::{
        Bip199Contract, ExpectedBip199Output, LezAssetV1, LezChainIdentityV1, LezEnvironmentV1,
        NegotiationTranscriptV1, ZEC_CONCRETE_AGREEMENT_SCHEMA_V2, ZcashTransparentDestinationV1,
        ZecAgreementBodyV1, ZecAgreementRecordV1, ZecLezTermsV1, ZecParticipantIdentityV1,
        ZecParticipantsV1, ZecProfileId, ZecProfileRecordV1, ZecRefundPlanV1, ZecSwapBinding,
        ZecSwapBindingRecordV1, ZecTransactionPolicyV1,
    };
    use zcash_protocol::{
        consensus::{BranchId, NetworkType},
        value::Zatoshis,
    };

    /// A stored agreement wire with `direction` and the signed `profile`; the
    /// start check reads only those, so the rest of the record (its Zcash
    /// binding included) need not validate.
    fn stored_wire(swap_id: &str, direction: SwapDirection, profile: ZecProfileId) -> Vec<u8> {
        // One escrow account: the metadata account is the custody account.
        let escrow = lez_zec_swap_sdk::derive_lez_escrow_account(
            &[1; 32],
            &lez_zec_swap_sdk::derive_lez_swap_id_v1(swap_id.as_bytes()),
        );
        let binding = ZecSwapBinding::new(
            ZecProfileId::DeterministicLocalV3,
            ExpectedBip199Output::new(
                NetworkType::Regtest,
                BranchId::Nu7,
                Zatoshis::from_u64(10_000).unwrap(),
                Bip199Contract::for_profile(
                    ZecProfileId::DeterministicLocalV3,
                    120,
                    [5; 20],
                    [6; 32],
                    [7; 20],
                ),
            ),
        )
        .unwrap();
        let body = ZecAgreementBodyV1::new(
            swap_id.to_owned(),
            direction,
            ZecProfileRecordV1::from(profile),
            ZecParticipantsV1::new(
                ZecParticipantIdentityV1::new([3; 32], [2; 33]),
                ZecParticipantIdentityV1::new([4; 32], [3; 33]),
            ),
            [6; 32],
            ZecLezTermsV1::new(
                LezChainIdentityV1::new(LezEnvironmentV1::DeterministicLocalV0_4, [8; 32], [7; 32]),
                [1; 32],
                LezAssetV1::Native {
                    authenticated_transfer_program_id: [0; 32],
                },
                25_000,
                escrow,
                escrow,
            ),
            ZecSwapBindingRecordV1::from_binding(&binding),
            ZecTransactionPolicyV1::new(
                [12; 32],
                ZcashTransparentDestinationV1::p2pkh([5; 20]),
                1,
                1,
                ZcashTransparentDestinationV1::p2pkh([7; 20]),
                1,
                ZcashTransparentDestinationV1::p2pkh([5; 20]),
                1,
                40,
            ),
            ZecRefundPlanV1::new(100, 116, 190_000, 220),
            NegotiationTranscriptV1::new([9; 32], [10; 32], 400),
        );
        ZecAgreementRecordV1::from_parts(
            ZEC_CONCRETE_AGREEMENT_SCHEMA_V2,
            body,
            [0; 32],
            [0; 64],
            [0; 64],
        )
        .encode_wire()
        .unwrap()
    }

    #[test]
    fn a_taker_node_refuses_to_start_only_for_open_legacy_taker_sells_lez_swaps() {
        let root = tempfile::tempdir().unwrap();
        let mut schedule = lez_swap_store::SqliteTakerActorSchedule::open(
            root.path().join("taker-actor-schedule.sqlite3"),
        )
        .unwrap();
        let swaps = [
            (
                "legacy-open",
                SwapDirection::TakerSellsLez,
                ZecProfileId::DeterministicLocalDevnetV3,
            ),
            (
                "legacy-completed",
                SwapDirection::TakerSellsLez,
                ZecProfileId::DeterministicLocalDevnetV3,
            ),
            (
                "legacy-forward",
                SwapDirection::TakerSellsForeign,
                ZecProfileId::DeterministicLocalDevnetV5,
            ),
            (
                "current-open",
                SwapDirection::TakerSellsLez,
                ZecProfileId::DeterministicLocalDevnetV7,
            ),
        ];
        let files: Vec<(String, PathBuf)> = swaps
            .iter()
            .map(|(swap_id, direction, profile)| {
                let path = root.path().join(format!("{swap_id}.agreement"));
                fs::write(&path, stored_wire(swap_id, *direction, *profile)).unwrap();
                schedule.register(swap_id, 1).unwrap();
                ((*swap_id).to_owned(), path)
            })
            .collect();
        let lease = schedule.claim("legacy-completed", 2).unwrap().unwrap();
        schedule
            .resolve(&lease, &AttemptResolution::Terminal, None, 3)
            .unwrap();

        let bound = || files.iter().map(|(id, path)| (id.as_str(), path.as_path()));
        assert_eq!(legacy_open_zec_swaps(bound(), &schedule), ["legacy-open"]);
        // A swap bound but not yet scheduled is open.
        let unscheduled = root.path().join("legacy-unscheduled.agreement");
        fs::write(
            &unscheduled,
            stored_wire(
                "legacy-unscheduled",
                SwapDirection::TakerSellsLez,
                ZecProfileId::PublicTestnetV2,
            ),
        )
        .unwrap();
        assert_eq!(
            legacy_open_zec_swaps(
                bound().chain([("legacy-unscheduled", unscheduled.as_path())]),
                &schedule
            ),
            ["legacy-open", "legacy-unscheduled"]
        );
    }
}

#[cfg(test)]
mod restore_tests {
    use super::replaces_restored;

    /// Two persisted preparations of one offer: the admitted swap is kept,
    /// in whichever order the directories are read (it used to be the last
    /// one read, which could be a take that lost).
    #[test]
    fn a_restart_keeps_the_admitted_preparation_of_an_offer() {
        let admitted = ["admitted".into()].into_iter().collect();
        assert!(replaces_restored("lost", "admitted", &admitted));
        assert!(!replaces_restored("admitted", "lost", &admitted));
        assert!(!replaces_restored("lost-a", "lost-b", &admitted));
    }
}
