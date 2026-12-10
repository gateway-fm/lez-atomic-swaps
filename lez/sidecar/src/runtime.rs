//! The runtime boundary: the one descriptor a sidecar serves, and the facts
//! it reads from the LEZ v0.4.1 sequencer through
//! [`crate::sequencer_client::SequencerApi`].
//!
//! # What is read, and from where
//!
//! - The head height: `getLastBlockId`.
//! - The head clock (block hash, height, timestamp) and the genesis block
//!   hash: `getBlock`. No other sequencer method carries a block's hash or
//!   timestamp, and every validity window of the escrow is checked against
//!   the including block's timestamp, so the block is read; its borsh layout
//!   is mirrored in [`crate::sequencer_client::SequencerBlock`] and pinned by
//!   a test there.
//! - A transaction's inclusion and outcome: `getTransaction` and
//!   `getTransactionReceipt` by hash, classified three ways
//!   ([`TransactionInclusion`]): not found, included and applied, included
//!   and reverted. A reverted transaction is terminal for its bytes.
//! - Account state: `getAccount` and `getAccountView`.

use std::{fmt, net::IpAddr, sync::Arc, time::Duration};

use async_trait::async_trait;
use lee::{Account, AccountId, Actor, PublicTransaction, SignedTransaction as _};
use lee_core::{
    program::{PROGRAM_LOADER_ACCOUNT_ID, ProgramHeader, ProgramId},
    signing_key::{SigningKeyState, signature_program_id},
};
use lez_bridge_protocol::{
    ChainClock, Hex32, Participant, PreparedTransaction, RuntimeCompatibility, RuntimeDescriptor,
};
use lez_escrow::EscrowState;
use program_loader_core::LoaderActorState as _;
use url::{Host, Url};

use crate::{
    sequencer_client::{
        HttpSequencer, LeeTransaction, SendFailure, SequencerApi, SequencerBlock, SequencerError,
        TransactionHash, TransactionInclusion,
    },
    transactions::{EscrowAddress, genesis_zone},
};

const MAX_EXACT_TRANSACTION_BYTES: usize = 2_000_000;
const MAX_NODE_REQUEST_BYTES: u32 = 2_800_000;
const MAX_NODE_RESPONSE_BYTES: u32 = 8 * 1024 * 1024;
const NODE_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const TRANSACTION_INCLUSION_TIMEOUT: Duration = Duration::from_secs(30);
/// Complete same-tip sequencer samples taken before an inconsistent snapshot
/// is reported. The devnet sequencer makes a block every second, so a sample
/// of several reads can straddle one; a fresh sample almost always does not.
const SAME_TIP_SAMPLE_ATTEMPTS: u32 = 5;
/// Pause before a fresh same-tip sample.
const SAME_TIP_SAMPLE_PAUSE: Duration = Duration::from_millis(25);
const OFFICIAL_PUBLIC_NODE_ENDPOINT: &str = "https://testnet.lez.logos.co/";
/// The first block of a LEZ v0.4.1 chain (`lee::GENESIS_BLOCK_ID`).
const GENESIS_BLOCK_ID: u64 = lee::GENESIS_BLOCK_ID;

/// The escrow deployment manifest this tree builds and pins
/// (`lez/escrow/methods/guest/deployment-manifest.toml`).
const ESCROW_DEPLOYMENT_MANIFEST: &str =
    include_str!("../../escrow/methods/guest/deployment-manifest.toml");

/// The image id of the escrow program every counterparty requires under the
/// escrow program's account: the `image_id` of the deployment manifest, the
/// 32 bytes of its eight little-endian words in hex.
pub const PINNED_ESCROW_IMAGE_ID: ProgramId = manifest_image_id(ESCROW_DEPLOYMENT_MANIFEST);

/// Reads `image_id = "<64 hex>"` from the manifest at compile time; a
/// manifest without one fails the build.
const fn manifest_image_id(manifest: &str) -> ProgramId {
    const KEY: &[u8] = b"\nimage_id = \"";
    const fn nibble(byte: u8) -> u32 {
        match byte {
            b'0'..=b'9' => (byte - b'0') as u32,
            b'a'..=b'f' => (byte - b'a' + 10) as u32,
            _ => panic!("the manifest's image_id is not lowercase hex"),
        }
    }
    let bytes = manifest.as_bytes();
    let mut start = 0;
    'search: while start + KEY.len() + 65 <= bytes.len() {
        let mut index = 0;
        while index < KEY.len() {
            if bytes[start + index] != KEY[index] {
                start += 1;
                continue 'search;
            }
            index += 1;
        }
        let hex = start + KEY.len();
        assert!(
            bytes[hex + 64] == b'"',
            "the manifest's image_id is not 32 bytes"
        );
        let mut words = [0_u32; 8];
        let mut byte = 0;
        while byte < 32 {
            let value = nibble(bytes[hex + 2 * byte]) << 4 | nibble(bytes[hex + 2 * byte + 1]);
            words[byte / 4] |= value << (8 * (byte % 4));
            byte += 1;
        }
        return words;
    }
    panic!("the deployment manifest has no image_id")
}

/// The zone a runtime descriptor names: the zone of its channel and genesis
/// block ([`genesis_zone`]).
#[must_use]
pub fn descriptor_zone(descriptor: &RuntimeDescriptor) -> [u8; 32] {
    genesis_zone(
        descriptor.channel_id.as_bytes(),
        descriptor.genesis_block_hash.as_bytes(),
    )
}

/// Fail-closed errors at the LEZ v0.4.1 runtime boundary.
#[derive(Clone, Copy, Debug, Eq, PartialEq, thiserror::Error)]
pub enum RuntimeBoundaryError {
    /// The configured graph is not the LEZ v0.4.1 graph.
    #[error("runtime compatibility is not LEE v0.4.1")]
    WrongCompatibility,
    /// The configured descriptor and isolated process roles differ.
    #[error("runtime role does not match the isolated sidecar role")]
    WrongRole,
    /// The descriptor does not identify the isolated signer.
    #[error("runtime signer does not match the isolated signer")]
    WrongSigner,
    /// A required runtime identity is the impossible all-zero value.
    #[error("runtime descriptor contains an invalid zero identity")]
    InvalidRuntimeIdentity,
    /// The node endpoint does not match its selected route profile.
    #[error("node endpoint does not match the selected route profile")]
    InvalidNodeEndpoint,
    /// A sequencer call produced no usable answer.
    #[error("the LEZ v0.4.1 sequencer is unavailable")]
    NodeUnavailable,
    /// The sequencer returned a different configured channel.
    #[error("the sequencer's channel does not match the runtime descriptor")]
    WrongChannel,
    /// The sequencer's zone (`getZoneId`) is not the zone of the runtime
    /// descriptor's channel and genesis block: what this sidecar signs would
    /// not verify there.
    #[error("the sequencer's zone does not match the runtime descriptor")]
    WrongZone,
    /// The sequencer changed height while a snapshot was read.
    #[error("the account snapshot was not from one sequencer tip")]
    InconsistentSnapshot,
    /// Exact bytes were not one canonical, well-formed LEE public transaction.
    #[error("bytes are not a canonical well-formed LEE v0.4.1 public transaction")]
    InvalidOfficialTransaction,
    /// The sequencer returned a transaction identity other than the canonical prepared ID.
    #[error("the sequencer returned a non-canonical transaction identity")]
    WrongTransactionId,
    /// The canonical lookup returned different transaction bytes for the prepared ID.
    #[error("the sequencer returned substituted transaction bytes")]
    WrongIncludedTransaction,
    /// The sequencer examined the transaction and refused it before its
    /// mempool: this call did not admit the bytes.
    #[error("the sequencer refused the transaction before its mempool")]
    TransactionRefused,
    /// The escrow program account carries no program header.
    #[error("the escrow program account carries no program header")]
    EscrowProgramAbsent,
    /// The program loader's state on the account is not a program header.
    #[error("the escrow program account does not carry a program header")]
    EscrowProgramNotAHeader,
    /// The deployed program's image id is not the pinned one.
    #[error("the escrow program's image id is not the pinned image id")]
    EscrowProgramImageMismatch,
    /// The program header can still be updated: the code under the program's
    /// account id is not fixed.
    #[error("the escrow program is not immutable")]
    EscrowProgramMutable,
    /// An account's state does not decode as what its program writes.
    #[error("an account's state does not decode")]
    InvalidAccountState,
}

impl From<SequencerError> for RuntimeBoundaryError {
    fn from(_error: SequencerError) -> Self {
        Self::NodeUnavailable
    }
}

/// The facts the sequencer health boundary returns.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RuntimeHealth {
    channel_id: [u8; 32],
    zone_id: [u8; 32],
}

impl RuntimeHealth {
    /// Creates a health result from the sequencer's channel id and zone id.
    #[must_use]
    pub const fn new(channel_id: [u8; 32], zone_id: [u8; 32]) -> Self {
        Self {
            channel_id,
            zone_id,
        }
    }

    /// Returns the channel identity observed with the health check.
    #[must_use]
    pub const fn channel_id(&self) -> &[u8; 32] {
        &self.channel_id
    }

    /// Returns the zone the sequencer binds signatures to.
    #[must_use]
    pub const fn zone_id(&self) -> &[u8; 32] {
        &self.zone_id
    }
}

/// Supplies sequencer health and channel facts without synthetic fallback.
#[async_trait]
pub trait HealthProbe: Send + Sync {
    /// Calls the health boundary.
    ///
    /// # Errors
    ///
    /// Returns an error when either required fact is unavailable.
    async fn check_health(&self) -> Result<RuntimeHealth, RuntimeBoundaryError>;
}

/// Exact descriptor, role, signer, and node-health binding for one actor.
pub struct RuntimeBoundary {
    descriptor: RuntimeDescriptor,
    role: Participant,
    signer_account_id: AccountId,
    health_probe: Arc<dyn HealthProbe>,
}

impl fmt::Debug for RuntimeBoundary {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("RuntimeBoundary")
            .field("descriptor", &self.descriptor)
            .field("role", &self.role)
            .field("signer_account_id", &self.signer_account_id)
            .finish_non_exhaustive()
    }
}

impl RuntimeBoundary {
    /// Binds a complete v0.4.1 descriptor to one LEE account and role.
    ///
    /// # Errors
    ///
    /// Rejects a cross-wired graph, role, signer, or zero identity.
    pub fn new(
        descriptor: RuntimeDescriptor,
        role: Participant,
        signer_account_id: AccountId,
        health_probe: Arc<dyn HealthProbe>,
    ) -> Result<Self, RuntimeBoundaryError> {
        if descriptor.compatibility != RuntimeCompatibility::LeeV0_4_1 {
            return Err(RuntimeBoundaryError::WrongCompatibility);
        }
        if descriptor.sidecar_role != role {
            return Err(RuntimeBoundaryError::WrongRole);
        }
        if descriptor.signer_account_id != Hex32::from_bytes(signer_account_id.into_value()) {
            return Err(RuntimeBoundaryError::WrongSigner);
        }
        if [
            descriptor.chain_id,
            descriptor.channel_id,
            descriptor.genesis_block_hash,
            descriptor.escrow_program_id,
            descriptor.signer_account_id,
        ]
        .iter()
        .any(|identity| identity.as_bytes() == &[0; 32])
        {
            return Err(RuntimeBoundaryError::InvalidRuntimeIdentity);
        }
        Ok(Self {
            descriptor,
            role,
            signer_account_id,
            health_probe,
        })
    }

    /// Returns the exact immutable descriptor served by `describe_runtime`.
    pub const fn describe(&self) -> &RuntimeDescriptor {
        &self.descriptor
    }

    /// The zone every signature of this runtime is bound to: the zone of the
    /// descriptor's channel and genesis block.
    #[must_use]
    pub fn zone(&self) -> [u8; 32] {
        descriptor_zone(&self.descriptor)
    }

    /// Proves sequencer health, exact channel identity and the zone the
    /// sequencer verifies signatures in.
    ///
    /// # Errors
    ///
    /// Returns an error rather than treating an unavailable or different
    /// channel or zone as healthy.
    pub async fn verify_health(&self) -> Result<RuntimeHealth, RuntimeBoundaryError> {
        let health = self.health_probe.check_health().await?;
        if health.channel_id != *self.descriptor.channel_id.as_bytes() {
            return Err(RuntimeBoundaryError::WrongChannel);
        }
        if health.zone_id != self.zone() {
            return Err(RuntimeBoundaryError::WrongZone);
        }
        Ok(health)
    }
}

/// The sidecar's view of one LEZ v0.4.1 sequencer: a thin layer over
/// [`SequencerApi`] that turns its answers into the facts the bridge uses.
#[derive(Clone)]
pub struct OfficialNodeRpc {
    sequencer: Arc<dyn SequencerApi>,
    local_profile: bool,
}

/// Same-tip live facts for one native escrow.
///
/// One account per swap carries the escrow state and the custody (the native
/// balance), so one account read gives both.
#[derive(Clone, Debug)]
#[must_use]
pub struct OfficialNativeEscrowFacts {
    channel_id: [u8; 32],
    genesis_block_hash: [u8; 32],
    tip_block_hash: [u8; 32],
    tip_timestamp_ms: u64,
    sequencer_tip: u64,
    escrow: EscrowAddress,
    escrow_account: Option<Account>,
    depositor_account: Option<Account>,
    claimant_account: Option<Account>,
}

/// Stable live identity and consensus-clock facts from the sequencer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct OfficialCurrentClockFacts {
    channel_id: [u8; 32],
    genesis_block_hash: [u8; 32],
    clock: ChainClock,
}
impl OfficialCurrentClockFacts {
    /// Returns the live channel identity.
    #[must_use]
    pub(crate) const fn channel_id(&self) -> [u8; 32] {
        self.channel_id
    }

    /// Returns the live genesis block hash.
    #[must_use]
    pub(crate) const fn genesis_block_hash(&self) -> [u8; 32] {
        self.genesis_block_hash
    }

    /// Returns the current clock whose block was stable across the RPC bracket.
    pub(crate) const fn clock(&self) -> ChainClock {
        self.clock
    }
}

fn native_balance_of(account: Option<&Account>) -> Result<u128, RuntimeBoundaryError> {
    account.map_or(Ok(0), |account| {
        account
            .data
            .native_balance()
            .map_err(|_| RuntimeBoundaryError::InvalidAccountState)
    })
}

impl OfficialNativeEscrowFacts {
    /// Returns the channel identity.
    #[must_use]
    pub const fn channel_id(&self) -> [u8; 32] {
        self.channel_id
    }

    /// Returns the genesis block hash.
    #[must_use]
    pub const fn genesis_block_hash(&self) -> [u8; 32] {
        self.genesis_block_hash
    }

    /// Returns the same-tip block hash bracketing all account reads.
    #[must_use]
    pub const fn tip_block_hash(&self) -> [u8; 32] {
        self.tip_block_hash
    }

    /// Returns the consensus-visible timestamp on that tip.
    #[must_use]
    pub const fn tip_timestamp_ms(&self) -> u64 {
        self.tip_timestamp_ms
    }

    /// Returns the common sequencer tip bracketing all account reads.
    #[must_use]
    pub const fn sequencer_tip(&self) -> u64 {
        self.sequencer_tip
    }

    /// The escrow these facts are about.
    #[must_use]
    pub const fn escrow(&self) -> EscrowAddress {
        self.escrow
    }

    /// The swap's escrow account, `None` while it does not exist.
    #[must_use]
    pub const fn escrow_account(&self) -> Option<&Account> {
        self.escrow_account.as_ref()
    }

    /// The escrow program's state on the escrow account: `None` before the
    /// initialization.
    ///
    /// # Errors
    ///
    /// Returns [`RuntimeBoundaryError::InvalidAccountState`] for a state the
    /// escrow program does not write.
    pub fn escrow_state(&self) -> Result<Option<EscrowState>, RuntimeBoundaryError> {
        let Some(account) = self.escrow_account.as_ref() else {
            return Ok(None);
        };
        let state = account.data.actor_state(self.escrow.program);
        if state.is_empty() {
            return Ok(None);
        }
        borsh::from_slice(state)
            .map(Some)
            .map_err(|_| RuntimeBoundaryError::InvalidAccountState)
    }

    /// The custody: the escrow account's native balance.
    ///
    /// # Errors
    ///
    /// Returns [`RuntimeBoundaryError::InvalidAccountState`] for a balance
    /// that does not decode.
    pub fn custody_balance(&self) -> Result<u128, RuntimeBoundaryError> {
        native_balance_of(self.escrow_account.as_ref())
    }

    /// The depositor account, `None` while it does not exist.
    #[must_use]
    pub const fn depositor_account(&self) -> Option<&Account> {
        self.depositor_account.as_ref()
    }

    /// The depositor's native balance.
    ///
    /// # Errors
    ///
    /// Returns [`RuntimeBoundaryError::InvalidAccountState`] for a balance
    /// that does not decode.
    pub fn depositor_balance(&self) -> Result<u128, RuntimeBoundaryError> {
        native_balance_of(self.depositor_account.as_ref())
    }

    /// The claimant account, `None` while it does not exist.
    #[must_use]
    pub const fn claimant_account(&self) -> Option<&Account> {
        self.claimant_account.as_ref()
    }

    /// The claimant's native balance.
    ///
    /// # Errors
    ///
    /// Returns [`RuntimeBoundaryError::InvalidAccountState`] for a balance
    /// that does not decode.
    pub fn claimant_balance(&self) -> Result<u128, RuntimeBoundaryError> {
        native_balance_of(self.claimant_account.as_ref())
    }
}

impl fmt::Debug for OfficialNodeRpc {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("OfficialNodeRpc")
            .finish_non_exhaustive()
    }
}

impl OfficialNodeRpc {
    /// Connects to an explicit local sequencer without retries.
    ///
    /// This compatibility constructor retains the pre-profile local behavior.
    ///
    /// # Errors
    ///
    /// Rejects any non-HTTP, non-loopback, credentialed, ambiguous, or portless URL.
    pub fn connect(endpoint: &str) -> Result<Self, RuntimeBoundaryError> {
        Self::connect_local(endpoint)
    }

    /// Connects to a node selected by the local route profile.
    ///
    /// # Errors
    ///
    /// Rejects any non-HTTP, non-loopback, credentialed, ambiguous, or portless URL.
    pub fn connect_local(endpoint: &str) -> Result<Self, RuntimeBoundaryError> {
        validate_local_node_endpoint(endpoint)?;
        Self::connect_validated(endpoint, true)
    }

    /// Connects to the one allowlisted official public node origin.
    ///
    /// # Errors
    ///
    /// Rejects every value except the exact uncredentialed root HTTPS URL
    /// `https://testnet.lez.logos.co/`.
    pub fn connect_official_public(endpoint: &str) -> Result<Self, RuntimeBoundaryError> {
        Self::validate_official_public_endpoint(endpoint)?;
        Self::connect_validated(endpoint, false)
    }

    /// Wraps any sequencer client: an in-process fake in tests, or a client
    /// the caller built. `local_profile` says whether it is the literal
    /// loopback node of the local route profile.
    #[must_use]
    pub fn from_sequencer(sequencer: Arc<dyn SequencerApi>, local_profile: bool) -> Self {
        Self {
            sequencer,
            local_profile,
        }
    }

    /// Validates the one outbound official-public node origin without I/O.
    ///
    /// # Errors
    ///
    /// Rejects remote HTTP, generic domains, credentials, paths, queries,
    /// fragments, alternate ports, and local endpoints.
    pub fn validate_official_public_endpoint(endpoint: &str) -> Result<(), RuntimeBoundaryError> {
        let parsed = Url::parse(endpoint).map_err(|_| RuntimeBoundaryError::InvalidNodeEndpoint)?;
        if endpoint != OFFICIAL_PUBLIC_NODE_ENDPOINT
            || parsed.scheme() != "https"
            || parsed.host_str() != Some("testnet.lez.logos.co")
            || parsed.port().is_some()
            || !parsed.username().is_empty()
            || parsed.password().is_some()
            || parsed.path() != "/"
            || parsed.query().is_some()
            || parsed.fragment().is_some()
        {
            return Err(RuntimeBoundaryError::InvalidNodeEndpoint);
        }
        Ok(())
    }

    fn connect_validated(
        endpoint: &str,
        local_profile: bool,
    ) -> Result<Self, RuntimeBoundaryError> {
        let url = Url::parse(endpoint).map_err(|_| RuntimeBoundaryError::InvalidNodeEndpoint)?;
        let sequencer = HttpSequencer::with_limits(
            &url,
            NODE_REQUEST_TIMEOUT,
            MAX_NODE_REQUEST_BYTES,
            MAX_NODE_RESPONSE_BYTES,
        )
        .map_err(|_| RuntimeBoundaryError::InvalidNodeEndpoint)?;
        Ok(Self::from_sequencer(Arc::new(sequencer), local_profile))
    }

    /// Returns true only for the validated literal-loopback node profile.
    #[must_use]
    pub const fn is_local_profile(&self) -> bool {
        self.local_profile
    }

    /// The sequencer client this boundary reads through.
    #[must_use]
    pub fn sequencer(&self) -> &Arc<dyn SequencerApi> {
        &self.sequencer
    }

    /// The live channel id and genesis block hash, after checking that the
    /// sequencer's zone is the zone of the two: a sequencer that verifies
    /// signatures in another zone is refused before anything is planned.
    async fn channel_and_genesis(&self) -> Result<([u8; 32], [u8; 32]), RuntimeBoundaryError> {
        self.sequencer.check_health().await?;
        let channel_id = self.sequencer.channel_id().await?;
        let genesis = self.block_at(GENESIS_BLOCK_ID).await?;
        let zone_id = self.sequencer.zone_id().await?;
        if zone_id != genesis_zone(&channel_id, &genesis.header.hash) {
            return Err(RuntimeBoundaryError::WrongZone);
        }
        Ok((channel_id, genesis.header.hash))
    }

    /// Reads one stable current consensus clock from the sequencer.
    ///
    /// The current block is read twice between three height reads. This rejects
    /// both ordinary height movement and same-height block replacement instead
    /// of presenting either race as an authoritative clock. A bracket that saw
    /// either is discarded whole and read again, a bounded number of times.
    ///
    /// # Errors
    ///
    /// Fails closed when health, runtime identity, genesis, or current block is
    /// unavailable, or when height/block identity changes across every bracket.
    pub(crate) async fn stable_current_clock(
        &self,
    ) -> Result<OfficialCurrentClockFacts, RuntimeBoundaryError> {
        resample_on_moved_tip(|| self.sample_current_clock()).await
    }

    async fn sample_current_clock(
        &self,
    ) -> Result<OfficialCurrentClockFacts, RuntimeBoundaryError> {
        let (channel_id, genesis_block_hash) = self.channel_and_genesis().await?;

        let height_before = self.sequencer_tip().await?;
        let block_before = self.block_at(height_before).await?;
        let height_middle = self.sequencer_tip().await?;
        if height_before != height_middle {
            return Err(RuntimeBoundaryError::InconsistentSnapshot);
        }
        let block_after = self.block_at(height_middle).await?;
        let height_after = self.sequencer_tip().await?;
        if height_middle != height_after || block_before.header != block_after.header {
            return Err(RuntimeBoundaryError::InconsistentSnapshot);
        }
        Ok(OfficialCurrentClockFacts {
            channel_id,
            genesis_block_hash,
            clock: ChainClock::new(
                Hex32::from_bytes(block_after.header.hash),
                height_after,
                block_after.header.timestamp,
            ),
        })
    }

    /// The sequencer's current tip height (its last created block).
    ///
    /// # Errors
    ///
    /// Returns [`RuntimeBoundaryError::NodeUnavailable`] when the node does not answer.
    pub async fn sequencer_tip(&self) -> Result<u64, RuntimeBoundaryError> {
        Ok(self.sequencer.last_block_id().await?)
    }

    /// Reads one account as the sequencer holds it now: `None` for an
    /// account that does not exist.
    ///
    /// # Errors
    ///
    /// Fails closed when the sequencer is unavailable.
    pub async fn native_account(
        &self,
        account_id: AccountId,
    ) -> Result<Option<Account>, RuntimeBoundaryError> {
        self.sequencer.check_health().await?;
        Ok(self.sequencer.account(account_id).await?)
    }

    /// An account's native balance as the sequencer holds it now; 0 for an
    /// account that does not exist.
    ///
    /// # Errors
    ///
    /// Fails closed when the sequencer is unavailable or the balance does
    /// not decode.
    pub async fn native_balance(
        &self,
        account_id: AccountId,
    ) -> Result<u128, RuntimeBoundaryError> {
        native_balance_of(self.native_account(account_id).await?.as_ref())
    }

    /// Reads runtime identity, consensus clock, the swap's one escrow account
    /// (escrow state and custody), the depositor and the claimant under one
    /// unchanged sequencer tip. A snapshot during which the tip advanced is
    /// discarded whole and read again, a bounded number of times.
    ///
    /// # Errors
    ///
    /// Fails closed when any call is unavailable, genesis/tip blocks are
    /// absent, or the tip advances during every account snapshot.
    pub async fn native_escrow_facts(
        &self,
        escrow: EscrowAddress,
        depositor_account_id: AccountId,
        claimant_account_id: AccountId,
    ) -> Result<OfficialNativeEscrowFacts, RuntimeBoundaryError> {
        resample_on_moved_tip(|| {
            self.sample_native_escrow_facts(escrow, depositor_account_id, claimant_account_id)
        })
        .await
    }

    async fn sample_native_escrow_facts(
        &self,
        escrow: EscrowAddress,
        depositor_account_id: AccountId,
        claimant_account_id: AccountId,
    ) -> Result<OfficialNativeEscrowFacts, RuntimeBoundaryError> {
        let (channel_id, genesis_block_hash) = self.channel_and_genesis().await?;
        let tip_before = self.sequencer_tip().await?;
        let tip_block = self.block_at(tip_before).await?;
        let escrow_account = self.sequencer.account(escrow.account()).await?;
        let depositor_account = self.sequencer.account(depositor_account_id).await?;
        let claimant_account = self.sequencer.account(claimant_account_id).await?;
        let tip_after = self.sequencer_tip().await?;
        if tip_before != tip_after {
            return Err(RuntimeBoundaryError::InconsistentSnapshot);
        }
        Ok(OfficialNativeEscrowFacts {
            channel_id,
            genesis_block_hash,
            tip_block_hash: tip_block.header.hash,
            tip_timestamp_ms: tip_block.header.timestamp,
            sequencer_tip: tip_after,
            escrow,
            escrow_account,
            depositor_account,
            claimant_account,
        })
    }

    /// Reads one bounded inclusive sequencer block range, block by block.
    pub(crate) async fn block_range(
        &self,
        start: u64,
        end: u64,
    ) -> Result<Vec<SequencerBlock>, RuntimeBoundaryError> {
        let mut blocks = Vec::new();
        for height in start..=end {
            blocks.push(self.block_at(height).await?);
        }
        Ok(blocks)
    }

    /// Reads one block by height from the sequencer.
    pub(crate) async fn block_at(
        &self,
        height: u64,
    ) -> Result<SequencerBlock, RuntimeBoundaryError> {
        let block = self
            .sequencer
            .block(height)
            .await?
            .ok_or(RuntimeBoundaryError::NodeUnavailable)?;
        if block.header.block_id != height {
            return Err(RuntimeBoundaryError::NodeUnavailable);
        }
        Ok(block)
    }

    /// Reads the sequencer's current tip block.
    pub(crate) async fn tip_block(&self) -> Result<SequencerBlock, RuntimeBoundaryError> {
        let height = self.sequencer_tip().await?;
        self.block_at(height).await
    }

    /// The program header the loader holds on `program`'s account: `None`
    /// when the account or the loader's state on it does not exist.
    ///
    /// # Errors
    ///
    /// Returns [`RuntimeBoundaryError::EscrowProgramNotAHeader`] when the
    /// loader's state is something else (a bytecode segment), and
    /// [`RuntimeBoundaryError::NodeUnavailable`] when the sequencer does not
    /// answer.
    pub async fn program_header(
        &self,
        program: AccountId,
    ) -> Result<Option<ProgramHeader>, RuntimeBoundaryError> {
        let Some(account) = self
            .sequencer
            .account_view(Actor::new(program, PROGRAM_LOADER_ACCOUNT_ID))
            .await?
        else {
            return Ok(None);
        };
        let state = account.data.actor_state(PROGRAM_LOADER_ACCOUNT_ID);
        if state.is_empty() {
            return Ok(None);
        }
        ProgramHeader::from_loader_actor_state(state)
            .map(Some)
            .ok_or(RuntimeBoundaryError::EscrowProgramNotAHeader)
    }

    /// Checks that the program deployed at `program` is the pinned escrow
    /// and can never be replaced.
    ///
    /// A program's identity on LEZ v0.4.1 is its account id, not its code:
    /// the header on that account names the code (`image_id`) and may be
    /// updated unless it is immutable. A counterparty therefore trusts an
    /// escrow only under a program account whose header carries the pinned
    /// image id and is immutable.
    ///
    /// # Errors
    ///
    /// Fails unless the header exists, `image_id == pinned_image_id` and
    /// `immutable` is true.
    pub async fn verify_escrow_program(
        &self,
        program: AccountId,
        pinned_image_id: ProgramId,
    ) -> Result<(), RuntimeBoundaryError> {
        let header = self
            .program_header(program)
            .await?
            .ok_or(RuntimeBoundaryError::EscrowProgramAbsent)?;
        if header.image_id != pinned_image_id {
            return Err(RuntimeBoundaryError::EscrowProgramImageMismatch);
        }
        if !header.immutable {
            return Err(RuntimeBoundaryError::EscrowProgramMutable);
        }
        Ok(())
    }

    /// [`Self::verify_escrow_program`] against [`PINNED_ESCROW_IMAGE_ID`]:
    /// the check every counterparty makes of an escrow program account
    /// before it trusts an escrow under it.
    ///
    /// # Errors
    ///
    /// As [`Self::verify_escrow_program`].
    pub async fn verify_pinned_escrow_program(
        &self,
        program: AccountId,
    ) -> Result<(), RuntimeBoundaryError> {
        self.verify_escrow_program(program, PINNED_ESCROW_IMAGE_ID)
            .await
    }

    /// Submits one exact, signed, canonical prepared public transaction.
    ///
    /// Admission is not inclusion: the caller reads
    /// [`Self::prepared_transaction_inclusion`] afterwards.
    ///
    /// # Errors
    ///
    /// Rejects malformed bytes and a stored ID mismatch without a call.
    /// [`RuntimeBoundaryError::TransactionRefused`] says the sequencer
    /// examined these bytes and turned them away before its mempool;
    /// [`RuntimeBoundaryError::NodeUnavailable`] covers every answer after
    /// which admission is unknown or may be tried again; a hash other than
    /// the canonical one is [`RuntimeBoundaryError::WrongTransactionId`].
    pub async fn submit_prepared_transaction(
        &self,
        prepared: &PreparedTransaction,
    ) -> Result<(), RuntimeBoundaryError> {
        let (transaction, expected) = decode_prepared(prepared)?;
        let submitted = self
            .sequencer
            .send_transaction(LeeTransaction::Public(transaction))
            .await
            .map_err(|error| match error.send_failure() {
                SendFailure::Refused => RuntimeBoundaryError::TransactionRefused,
                SendFailure::NotAdmittedNow | SendFailure::Ambiguous => {
                    RuntimeBoundaryError::NodeUnavailable
                }
            })?;
        if submitted != expected {
            return Err(RuntimeBoundaryError::WrongTransactionId);
        }
        Ok(())
    }

    /// What the sequencer's chain says about one exact prepared transaction.
    ///
    /// `NotFound` means only not included now; it proves neither refusal
    /// nor permanent absence. `Reverted` is final for these bytes: the
    /// transaction is included, its action was not applied, its fee was
    /// charged and its signer's nonce is consumed. It never becomes
    /// `Succeeded` and the bytes are never sent again.
    ///
    /// # Errors
    ///
    /// Rejects malformed prepared bytes, ID substitution, node failure, or
    /// different canonical bytes under the requested hash.
    pub async fn prepared_transaction_inclusion(
        &self,
        prepared: &PreparedTransaction,
    ) -> Result<TransactionInclusion, RuntimeBoundaryError> {
        let (transaction, hash) = decode_prepared(prepared)?;
        let expected = LeeTransaction::Public(transaction);
        // The receipt is read second: a transaction included between the two
        // reads shows as "transaction absent, receipt present", which is read
        // again once rather than misread.
        for _ in 0..2 {
            let observed = self.sequencer.transaction(hash).await?;
            if observed
                .as_ref()
                .is_some_and(|(observed, _)| observed != &expected)
            {
                return Err(RuntimeBoundaryError::WrongIncludedTransaction);
            }
            let receipt = self.sequencer.transaction_receipt(hash).await?;
            match TransactionInclusion::classify(observed.map(|(_, block_id)| block_id), receipt) {
                Err(SequencerError::Malformed(_)) => {}
                other => return Ok(other?),
            }
        }
        Err(RuntimeBoundaryError::NodeUnavailable)
    }

    /// Polls for the inclusion of one prepared transaction without sending
    /// it again, until it is included: the answer is `Succeeded` or
    /// `Reverted`, never `NotFound`. A reverted transaction ends the wait at
    /// once; waiting longer cannot change it.
    ///
    /// # Errors
    ///
    /// Returns an unavailable error if the bounded poll expires or any exact
    /// transaction invariant fails.
    pub async fn wait_prepared_transaction_inclusion(
        &self,
        prepared: &PreparedTransaction,
    ) -> Result<TransactionInclusion, RuntimeBoundaryError> {
        tokio::time::timeout(TRANSACTION_INCLUSION_TIMEOUT, async {
            loop {
                match self.prepared_transaction_inclusion(prepared).await? {
                    TransactionInclusion::NotFound => {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                    included @ (TransactionInclusion::Succeeded { .. }
                    | TransactionInclusion::Reverted { .. }) => return Ok(included),
                }
            }
        })
        .await
        .map_err(|_| RuntimeBoundaryError::NodeUnavailable)?
    }
}

/// Takes a complete same-tip sample again while the tip moved during it.
///
/// Each attempt is one whole sample: reads taken under one tip are never
/// combined with reads under another. After the last attempt the moving tip
/// is reported unchanged, as one sample would have reported it.
async fn resample_on_moved_tip<T, F, Fut>(mut sample: F) -> Result<T, RuntimeBoundaryError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, RuntimeBoundaryError>>,
{
    let mut attempt = 1;
    loop {
        match sample().await {
            Err(RuntimeBoundaryError::InconsistentSnapshot)
                if attempt < SAME_TIP_SAMPLE_ATTEMPTS =>
            {
                attempt += 1;
                tokio::time::sleep(SAME_TIP_SAMPLE_PAUSE).await;
            }
            sampled => return sampled,
        }
    }
}

#[async_trait]
impl HealthProbe for OfficialNodeRpc {
    async fn check_health(&self) -> Result<RuntimeHealth, RuntimeBoundaryError> {
        self.sequencer.check_health().await?;
        Ok(RuntimeHealth::new(
            self.sequencer.channel_id().await?,
            self.sequencer.zone_id().await?,
        ))
    }
}

#[async_trait]
impl crate::native_prepare::NonceSource for OfficialNodeRpc {
    async fn account_nonce(
        &self,
        account_id: AccountId,
    ) -> Result<u128, crate::native_prepare::NativePrepareError> {
        use crate::native_prepare::NativePrepareError;

        match self.sequencer.accounts_nonces(vec![account_id]).await {
            Ok(nonces) => nonces
                .first()
                .copied()
                .ok_or(NativePrepareError::NonceUnavailable),
            Err(_) => Err(NativePrepareError::NonceUnavailable),
        }
    }

    /// One `getAccountView` of the account's actor under the signature
    /// program: the nonce and the signing key the account currently holds
    /// come from the same read. An account that does not exist, or has never
    /// signed, has nonce 0 and no stored key. At a nonce above 0 the key is
    /// always returned: a missing or undecodable one is an error, because
    /// nothing may be signed without it.
    async fn account_signing_state(
        &self,
        account_id: AccountId,
    ) -> Result<(u128, Option<SigningKeyState>), crate::native_prepare::NativePrepareError> {
        use crate::native_prepare::NativePrepareError;

        let signature_program = signature_program_id();
        let Some(account) = self
            .sequencer
            .account_view(Actor::new(account_id, signature_program))
            .await
            .map_err(|_| NativePrepareError::NonceUnavailable)?
        else {
            return Ok((0, None));
        };
        let state = account.data.actor_state(signature_program);
        let nonce = account.nonce.0;
        let key = if state.is_empty() {
            None
        } else {
            Some(
                SigningKeyState::decode(state)
                    .map_err(|_| NativePrepareError::SigningKeyUnavailable)?,
            )
        };
        if nonce != 0 && key.is_none() {
            return Err(NativePrepareError::SigningKeyUnavailable);
        }
        Ok((nonce, key))
    }
}

/// The transaction and hash of one prepared transaction whose stored ID is
/// the hash of its bytes.
fn decode_prepared(
    prepared: &PreparedTransaction,
) -> Result<(PublicTransaction, TransactionHash), RuntimeBoundaryError> {
    let transaction = decode_official_public_transaction(prepared.exact_bytes.as_slice())?;
    let hash = transaction.hash();
    if hash != *prepared.transaction_id.as_bytes() {
        return Err(RuntimeBoundaryError::WrongTransactionId);
    }
    Ok((transaction, TransactionHash(hash)))
}

/// Decodes exact bytes as one LEZ v0.4.1 public transaction: the borsh of
/// `lee::PublicTransaction`, whose SHA-256 is the transaction's hash.
///
/// The bytes must round-trip canonically and pass the engine's stateless
/// check (`lee::SignedTransaction::check_stateless`): no promotions or
/// private signers, one witness entry per signer, signers that are exactly
/// the authorized accounts, no signer authority without a signature, and
/// authentication data that is well formed for its signer. Whether a
/// signature verifies depends on the signer's key at the head, which the
/// sequencer checks at ingress.
///
/// # Errors
///
/// Rejects empty/oversized, noncanonical, or malformed public transactions.
pub fn decode_official_public_transaction(
    exact_bytes: &[u8],
) -> Result<PublicTransaction, RuntimeBoundaryError> {
    if exact_bytes.is_empty() || exact_bytes.len() > MAX_EXACT_TRANSACTION_BYTES {
        return Err(RuntimeBoundaryError::InvalidOfficialTransaction);
    }
    let transaction = PublicTransaction::from_bytes(exact_bytes)
        .map_err(|_| RuntimeBoundaryError::InvalidOfficialTransaction)?;
    if transaction.to_bytes() != exact_bytes {
        return Err(RuntimeBoundaryError::InvalidOfficialTransaction);
    }
    transaction
        .check_stateless()
        .map_err(|_| RuntimeBoundaryError::InvalidOfficialTransaction)?;
    Ok(transaction)
}

fn validate_local_node_endpoint(endpoint: &str) -> Result<(), RuntimeBoundaryError> {
    let parsed = Url::parse(endpoint).map_err(|_| RuntimeBoundaryError::InvalidNodeEndpoint)?;
    let loopback = match parsed.host() {
        Some(Host::Ipv4(address)) => IpAddr::V4(address).is_loopback(),
        Some(Host::Ipv6(address)) => IpAddr::V6(address).is_loopback(),
        Some(Host::Domain(_)) | None => false,
    };
    if parsed.scheme() != "http"
        || !loopback
        || parsed.port().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || parsed.query().is_some()
        || parsed.fragment().is_some()
        || parsed.path() != "/"
    {
        return Err(RuntimeBoundaryError::InvalidNodeEndpoint);
    }
    Ok(())
}

/// Validates the shared uncredentialed literal-loopback HTTP endpoint grammar.
///
/// # Errors
///
/// Rejects domains, non-loopback IPs, HTTPS, credentials, missing ports, and
/// any query, fragment, or non-root path.
pub fn validate_loopback_http_endpoint(endpoint: &str) -> Result<(), RuntimeBoundaryError> {
    validate_local_node_endpoint(endpoint)
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicU32, Ordering},
    };

    use lee::{Account, AccountId, Actor};
    use lez_bridge_protocol::{ChainClock, Hex32};

    use super::{
        OfficialNodeRpc, RuntimeBoundaryError, SAME_TIP_SAMPLE_ATTEMPTS, resample_on_moved_tip,
    };
    use crate::sequencer_client::{
        BedrockStatus, BlockHeader, FeeStateQuote, LeeTransaction, SequencerApi, SequencerBlock,
        SequencerError, SequencerStatus, TransactionHash, TransactionReceipt,
    };

    async fn sampled(
        moving_samples: u32,
        other: Option<RuntimeBoundaryError>,
    ) -> (Result<u32, RuntimeBoundaryError>, u32) {
        let samples = AtomicU32::new(0);
        let result = resample_on_moved_tip(|| async {
            let sample = samples.fetch_add(1, Ordering::SeqCst);
            if let Some(error) = other {
                Err(error)
            } else if sample < moving_samples {
                Err(RuntimeBoundaryError::InconsistentSnapshot)
            } else {
                Ok(sample)
            }
        })
        .await;
        (result, samples.load(Ordering::SeqCst))
    }

    /// A sequencer whose head is at `heights[n]` on the n-th height read
    /// (the last one from then on) and whose block at a height carries that
    /// height as its timestamp; `replaced` gives the head block another hash
    /// on its second read.
    #[derive(Debug)]
    struct Heads {
        heights: Vec<u64>,
        reads: AtomicU32,
        block_reads: AtomicU32,
        replaced: bool,
    }

    #[async_trait::async_trait]
    impl SequencerApi for Heads {
        async fn send_transaction(
            &self,
            _transaction: LeeTransaction,
        ) -> Result<TransactionHash, SequencerError> {
            unreachable!("the clock sends nothing")
        }

        async fn transaction(
            &self,
            _hash: TransactionHash,
        ) -> Result<Option<(LeeTransaction, u64)>, SequencerError> {
            unreachable!("the clock reads no transaction")
        }

        async fn transaction_receipt(
            &self,
            _hash: TransactionHash,
        ) -> Result<Option<TransactionReceipt>, SequencerError> {
            unreachable!("the clock reads no receipt")
        }

        async fn account(&self, _id: AccountId) -> Result<Option<Account>, SequencerError> {
            unreachable!("the clock reads no account")
        }

        async fn account_view(&self, _actor: Actor) -> Result<Option<Account>, SequencerError> {
            unreachable!("the clock reads no account")
        }

        async fn accounts_nonces(&self, _ids: Vec<AccountId>) -> Result<Vec<u128>, SequencerError> {
            unreachable!("the clock reads no nonce")
        }

        async fn fee_state(&self) -> Result<FeeStateQuote, SequencerError> {
            unreachable!("the clock reads no fee state")
        }

        async fn last_block_id(&self) -> Result<u64, SequencerError> {
            let read = self.reads.fetch_add(1, Ordering::SeqCst) as usize;
            Ok(self.heights[read.min(self.heights.len() - 1)])
        }

        async fn block(&self, block_id: u64) -> Result<Option<SequencerBlock>, SequencerError> {
            let mut hash = [0_u8; 32];
            hash[..8].copy_from_slice(&block_id.to_le_bytes());
            if block_id != 1 && self.block_reads.fetch_add(1, Ordering::SeqCst) == 1 {
                hash[31] = u8::from(self.replaced);
            }
            Ok(Some(SequencerBlock {
                header: BlockHeader {
                    block_id,
                    prev_block_hash: [0; 32],
                    hash,
                    timestamp: 1_000 * block_id,
                },
                transactions: Vec::new(),
                receipts: Vec::new(),
                bedrock_status: BedrockStatus::Pending,
            }))
        }

        async fn channel_id(&self) -> Result<[u8; 32], SequencerError> {
            Ok([2; 32])
        }

        async fn zone_id(&self) -> Result<[u8; 32], SequencerError> {
            let genesis = self
                .block(super::GENESIS_BLOCK_ID)
                .await?
                .expect("a genesis block");
            Ok(super::genesis_zone(&[2; 32], &genesis.header.hash))
        }

        async fn check_health(&self) -> Result<(), SequencerError> {
            Ok(())
        }

        async fn status(&self) -> Result<SequencerStatus, SequencerError> {
            unreachable!("the clock reads no status")
        }
    }

    fn node(heights: &[u64], replaced: bool) -> OfficialNodeRpc {
        OfficialNodeRpc::from_sequencer(
            Arc::new(Heads {
                heights: heights.to_vec(),
                reads: AtomicU32::new(0),
                block_reads: AtomicU32::new(0),
                replaced,
            }),
            true,
        )
    }

    #[tokio::test]
    async fn the_current_clock_is_the_head_block_between_unchanged_height_reads() {
        let facts = node(&[7], false).stable_current_clock().await.unwrap();
        assert_eq!(facts.channel_id(), [2; 32]);
        // The genesis block is block 1.
        let mut genesis = [0_u8; 32];
        genesis[0] = 1;
        assert_eq!(facts.genesis_block_hash(), genesis);
        let mut head = [0_u8; 32];
        head[0] = 7;
        assert_eq!(
            facts.clock(),
            ChainClock::new(Hex32::from_bytes(head), 7, 7_000)
        );
        // The head moved during the first bracket: the whole bracket is read
        // again and the clock is the new head's.
        let facts = node(&[7, 8, 8, 8, 8], false)
            .stable_current_clock()
            .await
            .unwrap();
        assert_eq!(facts.clock().height, 8);
        assert_eq!(facts.clock().timestamp_ms, 8_000);
    }

    #[tokio::test]
    async fn a_head_block_replaced_at_one_height_is_not_a_clock() {
        // Every bracket reads the head block twice; the second read of the
        // first bracket returns another hash at the same height.
        let node = node(&[7], true);
        assert_eq!(
            node.sample_current_clock().await.unwrap_err(),
            RuntimeBoundaryError::InconsistentSnapshot
        );
        assert_eq!(node.tip_block().await.unwrap().header.block_id, 7);
        assert_eq!(node.block_range(3, 5).await.unwrap().len(), 3);
    }

    #[tokio::test]
    async fn a_still_tip_is_sampled_once() {
        assert_eq!(sampled(0, None).await, (Ok(0), 1));
    }

    #[tokio::test]
    async fn a_moved_tip_is_sampled_again_whole() {
        assert_eq!(sampled(2, None).await, (Ok(2), 3));
    }

    #[tokio::test]
    async fn a_tip_moving_during_every_sample_is_still_reported() {
        assert_eq!(
            sampled(u32::MAX, None).await,
            (
                Err(RuntimeBoundaryError::InconsistentSnapshot),
                SAME_TIP_SAMPLE_ATTEMPTS
            )
        );
    }

    #[tokio::test]
    async fn other_failures_are_not_sampled_again() {
        assert_eq!(
            sampled(0, Some(RuntimeBoundaryError::NodeUnavailable)).await,
            (Err(RuntimeBoundaryError::NodeUnavailable), 1)
        );
    }
}
