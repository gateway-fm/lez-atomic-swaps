//! Deploys the escrow guest through LEZ v0.4.1's program loader and checks a
//! deployed program against the pinned image id.
//!
//! A program's identity on LEZ v0.4.1 is the account that holds its header,
//! not its image id: the same guest can be deployed at any number of addresses.
//! What makes an address *the* escrow is its header: the image id the loader
//! computed from the stored bytecode must be the pinned one, and the header
//! must be immutable, or its deployer could later put other code behind the
//! address that holds the custody (ADR 0221).
//!
//! The header and segment accounts are derived from the payer's secret and the
//! image id, so one payer deploys one guest at one address, and a deployment
//! that stopped half way continues with the same accounts.

#![forbid(unsafe_code)]

pub mod rpc;

use std::collections::BTreeMap;

use anyhow::{Context as _, Result, anyhow, bail};
use lee::{
    AccountId, Actor, Authority, FeeDeclaration, PublicTransaction,
    public_transaction::{Message, WitnessSet},
    signature::{PublicAccountSecret, Signer, public_account_id},
};
use lee_core::{
    account::Nonce,
    program::{PROGRAM_LOADER_ACCOUNT_ID, ProgramHeader, ProgramId},
    signing_key::KeyType,
};
use lez_escrow::{FEE_PRICE_CEILING, escrow_account_id};
use lez_escrow_methods::{LEZ_ESCROW_ELF, LEZ_ESCROW_ID};
use program_loader_core::{
    LoaderActorState as _, MAX_PROGRAM_SEGMENTS, MAX_SEGMENT_DATA_LEN, Message as LoaderMessage,
    ProgramSegment,
};
use serde::Serialize;
use sha2::{Digest as _, Sha256};
use zeroize::Zeroizing;

use crate::rpc::{SequencerRpc, TransactionReceipt};

const HEADER_SECRET_DOMAIN: &[u8] = b"lez-escrow-deployer/v1/header\0";
const SEGMENT_SECRET_DOMAIN: &[u8] = b"lez-escrow-deployer/v1/segment\0";

/// Gas limit of a loader transaction. The loader charges one cycle per byte of
/// loader state it reads; creating the header reads the whole segment chain.
/// A segment write reads at most its successor.
const LOADER_GAS_LIMIT: u64 = 2_000_000;

/// The pinned escrow guest: its program binary and the identity the loader
/// will compute for it.
#[derive(Debug, Clone)]
pub struct EscrowArtifact {
    /// The RISC Zero program binary (`lez_escrow.bin`).
    pub binary: &'static [u8],
    pub image_id: ProgramId,
    /// The user ELF inside the binary: the bytes the loader stores.
    pub user_elf: Vec<u8>,
}

impl EscrowArtifact {
    /// The guest embedded in this build.
    ///
    /// # Errors
    ///
    /// When the embedded binary does not decode or is not the image id the
    /// methods crate recorded for it.
    pub fn embedded() -> Result<Self> {
        let binary = risc0_binfmt::ProgramBinary::decode(LEZ_ESCROW_ELF)
            .context("the embedded escrow guest is not a RISC Zero program binary")?;
        let digest = binary
            .compute_image_id()
            .context("the embedded escrow guest has no computable image id")?;
        let image_id: ProgramId = digest.into();
        if image_id != LEZ_ESCROW_ID {
            bail!("the embedded escrow guest is not the image id its build recorded");
        }
        Ok(Self {
            binary: LEZ_ESCROW_ELF,
            image_id,
            user_elf: binary.user_elf.to_vec(),
        })
    }

    #[must_use]
    pub fn image_id_hex(&self) -> String {
        image_id_hex(&self.image_id)
    }

    #[must_use]
    pub fn binary_sha256(&self) -> String {
        hex::encode(Sha256::digest(self.binary))
    }

    #[must_use]
    pub fn segment_count(&self) -> usize {
        self.user_elf.len().div_ceil(MAX_SEGMENT_DATA_LEN)
    }
}

/// An image id as the 32 bytes of its eight little-endian words, in hex: the
/// form `r0vm --id` prints.
#[must_use]
pub fn image_id_hex(image_id: &ProgramId) -> String {
    hex::encode(
        image_id
            .iter()
            .flat_map(|word| word.to_le_bytes())
            .collect::<Vec<u8>>(),
    )
}

fn derived_secret(
    domain: &[u8],
    payer: &PublicAccountSecret,
    image_id: &ProgramId,
    index: u32,
) -> PublicAccountSecret {
    let mut hasher = Sha256::new();
    hasher.update(domain);
    hasher.update(payer.value());
    for word in image_id {
        hasher.update(word.to_le_bytes());
    }
    hasher.update(index.to_le_bytes());
    PublicAccountSecret::new(hasher.finalize().into())
}

/// One loader transaction of a deployment, before it is signed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoaderStep {
    /// The account whose empty loader state the step writes.
    pub target: AccountId,
    pub message: LoaderMessage,
}

/// Every account and step of one payer's deployment of one guest.
pub struct DeploymentPlan {
    payer: Zeroizing<PublicAccountSecret>,
    header: Zeroizing<PublicAccountSecret>,
    segments: Vec<Zeroizing<PublicAccountSecret>>,
    chain: Vec<ProgramSegment>,
}

impl std::fmt::Debug for DeploymentPlan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeploymentPlan")
            .field("program_account_id", &self.program_account_id())
            .field("segments", &self.segment_account_ids())
            .finish_non_exhaustive()
    }
}

impl DeploymentPlan {
    /// # Errors
    ///
    /// When the guest needs more segments than the loader resolves.
    pub fn new(artifact: &EscrowArtifact, payer: PublicAccountSecret) -> Result<Self> {
        let count = artifact.segment_count();
        if count == 0 || count > MAX_PROGRAM_SEGMENTS {
            bail!(
                "the escrow guest needs {count} segments; the loader resolves 1 to {MAX_PROGRAM_SEGMENTS}"
            );
        }
        let header = derived_secret(HEADER_SECRET_DOMAIN, &payer, &artifact.image_id, 0);
        let segments: Vec<_> = (0..count)
            .map(|index| {
                // `count` is at most `MAX_PROGRAM_SEGMENTS`.
                let index = u32::try_from(index).unwrap_or(u32::MAX);
                Zeroizing::new(derived_secret(
                    SEGMENT_SECRET_DOMAIN,
                    &payer,
                    &artifact.image_id,
                    index,
                ))
            })
            .collect();
        let segment_ids: Vec<AccountId> = segments
            .iter()
            .map(|secret| public_account_id(secret))
            .collect();
        let chain = program_loader_core::build_segments(&artifact.user_elf, &segment_ids)
            .map_err(|error| anyhow!("the segment chain cannot be built: {error}"))?;
        Ok(Self {
            payer: Zeroizing::new(payer),
            header: Zeroizing::new(header),
            segments,
            chain,
        })
    }

    /// The address the program is deployed at: its header account.
    #[must_use]
    pub fn program_account_id(&self) -> AccountId {
        public_account_id(&self.header)
    }

    #[must_use]
    pub fn payer_account_id(&self) -> AccountId {
        public_account_id(&self.payer)
    }

    #[must_use]
    pub fn segment_account_ids(&self) -> Vec<AccountId> {
        self.segments
            .iter()
            .map(|secret| public_account_id(secret))
            .collect()
    }

    /// The loader steps in submission order: segments from the tail of the
    /// chain to its head (a segment names its successor, which must exist),
    /// then the immutable header.
    #[must_use]
    pub fn steps(&self) -> Vec<LoaderStep> {
        let ids = self.segment_account_ids();
        let mut steps: Vec<LoaderStep> = self
            .chain
            .iter()
            .zip(&ids)
            .rev()
            .map(|(segment, target)| LoaderStep {
                target: *target,
                message: LoaderMessage::WriteSegment {
                    bytecode: segment.bytecode.clone(),
                    next_segment: segment.next_segment,
                },
            })
            .collect();
        steps.push(LoaderStep {
            target: self.program_account_id(),
            message: LoaderMessage::CreateHeader {
                first_segment: ids[0],
                immutable: true,
            },
        });
        steps
    }

    fn secret_of(&self, target: AccountId) -> &PublicAccountSecret {
        if target == self.program_account_id() {
            return &self.header;
        }
        self.segments
            .iter()
            .find(|secret| public_account_id(secret) == target)
            .expect("a step targets one of the plan's accounts")
    }

    /// Signs `step` by its target, at nonce 0, and by the payer at
    /// `payer_nonce`, for the chain whose zone is `zone`. The payer signs for
    /// the fee alone.
    ///
    /// # Errors
    ///
    /// When the loader message does not serialize.
    pub fn transaction(
        &self,
        step: &LoaderStep,
        payer_nonce: u128,
        zone: &[u8; 32],
    ) -> Result<PublicTransaction> {
        let payer = self.payer_account_id();
        let target = Actor::new(step.target, PROGRAM_LOADER_ACCOUNT_ID);
        let message_bytes = borsh::to_vec(&step.message).context("loader message serializes")?;
        // The declared maximum covers the reserve at the price ceiling for
        // the gas limit and this transaction's own size.
        let size_bound = (message_bytes.len() as u128).saturating_add(2_048);
        let fee = FeeDeclaration::new(
            payer,
            LOADER_GAS_LIMIT,
            0,
            (u128::from(LOADER_GAS_LIMIT) + size_bound) * FEE_PRICE_CEILING,
        );
        let message = Message::new(
            target,
            message_bytes,
            [(target, Authority::Signer)],
            BTreeMap::from([(step.target, Nonce(0)), (payer, Nonce(payer_nonce))]),
            Some(fee),
            Vec::new(),
        );
        let signers = [
            Signer::new(
                self.secret_of(step.target),
                Nonce(0),
                KeyType::Schnorr,
                KeyType::Schnorr,
            ),
            Signer::new(
                &self.payer,
                Nonce(payer_nonce),
                KeyType::Schnorr,
                KeyType::Schnorr,
            ),
        ];
        let witness = WitnessSet::sign(&message, zone, &signers);
        Ok(PublicTransaction::new(message, witness))
    }
}

/// What the chain holds at a program address, checked against the pinned guest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VerifiedProgram {
    /// The program's address in base58, as LEZ prints account ids.
    pub program_account_id: String,
    /// The same 32 bytes in hex, as the swap components carry them.
    pub program_account_id_hex: String,
    pub image_id: String,
    pub immutable: bool,
    pub first_segment: String,
}

/// Why an address is not the escrow program.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProgramMismatch {
    #[error("no program header is stored at this address")]
    NoHeader,
    #[error("the program at this address has image id {found}, not the pinned {pinned}")]
    ImageId { found: String, pinned: String },
    #[error("the program at this address is mutable: its deployer can replace its code")]
    Mutable,
}

/// Checks a header account's loader state against the pinned guest.
///
/// # Errors
///
/// [`ProgramMismatch`] when the address is not an immutable deployment of the
/// pinned image id.
pub fn check_header(
    program_account_id: AccountId,
    loader_state: &[u8],
    pinned: &ProgramId,
) -> Result<VerifiedProgram, ProgramMismatch> {
    let header =
        ProgramHeader::from_loader_actor_state(loader_state).ok_or(ProgramMismatch::NoHeader)?;
    if header.image_id != *pinned {
        return Err(ProgramMismatch::ImageId {
            found: image_id_hex(&header.image_id),
            pinned: image_id_hex(pinned),
        });
    }
    if !header.immutable {
        return Err(ProgramMismatch::Mutable);
    }
    Ok(VerifiedProgram {
        program_account_id: program_account_id.to_string(),
        program_account_id_hex: hex::encode(program_account_id.value()),
        image_id: image_id_hex(&header.image_id),
        immutable: header.immutable,
        first_segment: header.program_first_segment.to_string(),
    })
}

/// Reads the header at `program_account_id` and checks it.
///
/// # Errors
///
/// On an RPC failure, or with a [`ProgramMismatch`].
pub async fn verify_deployed(
    rpc: &SequencerRpc,
    program_account_id: AccountId,
    pinned: &ProgramId,
) -> Result<VerifiedProgram> {
    let state = loader_state(rpc, program_account_id).await?;
    Ok(check_header(program_account_id, &state, pinned)?)
}

async fn loader_state(rpc: &SequencerRpc, account_id: AccountId) -> Result<Vec<u8>> {
    Ok(rpc
        .account_view(Actor::new(account_id, PROGRAM_LOADER_ACCOUNT_ID))
        .await?
        .map(|account| account.data.actor_state(PROGRAM_LOADER_ACCOUNT_ID).to_vec())
        .unwrap_or_default())
}

/// One included loader transaction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StepReport {
    pub target: String,
    pub transaction_hash: String,
    pub gas_exec: u64,
    pub gas_stor: u64,
    pub fee_paid: String,
}

/// The outcome of a deployment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DeploymentReport {
    pub channel_id: String,
    pub program: VerifiedProgram,
    pub payer_account_id: String,
    /// The loader transactions this run sent; empty when the program was
    /// already deployed.
    pub transactions: Vec<StepReport>,
    /// The account every swap of this deployment with the all-zero swap id
    /// would use: a fixed vector for a client to cross-check its derivation.
    pub escrow_account_of_zero_swap_id: String,
}

/// Deploys the guest, or finishes or confirms an earlier deployment by the
/// same payer, and verifies the header.
///
/// A step whose target already holds the loader state it would write is not
/// sent again. A transaction that is included but reverted ends the run: the
/// receipt is in the error.
///
/// # Errors
///
/// On an RPC failure, a reverted or timed-out step, or a header that is not
/// the pinned guest.
pub async fn deploy(
    rpc: &SequencerRpc,
    artifact: &EscrowArtifact,
    plan: &DeploymentPlan,
    timeout: std::time::Duration,
) -> Result<DeploymentReport> {
    let deadline = tokio::time::Instant::now() + timeout;
    let zone = rpc.zone_id().await?;
    let mut transactions = Vec::new();
    for step in plan.steps() {
        let existing = loader_state(rpc, step.target).await?;
        if !existing.is_empty() {
            if existing != expected_loader_state(&step, artifact) {
                bail!(
                    "account {} already holds other loader state than this deployment writes",
                    step.target
                );
            }
            continue;
        }
        let payer_nonce = rpc.nonce(plan.payer_account_id()).await?;
        let transaction = plan.transaction(&step, payer_nonce, &zone)?;
        let hash = rpc.send_transaction(&transaction).await?;
        let receipt = await_receipt(rpc, &hash, deadline).await?;
        if !receipt.success {
            bail!(
                "loader transaction {} for {} was included but reverted (fee charged: {})",
                hex::encode(hash),
                step.target,
                fee_paid(&receipt)
            );
        }
        transactions.push(StepReport {
            target: step.target.to_string(),
            transaction_hash: hex::encode(hash),
            gas_exec: receipt.fee.gas_exec,
            gas_stor: receipt.fee.gas_stor,
            fee_paid: fee_paid(&receipt).to_string(),
        });
    }
    let program = verify_deployed(rpc, plan.program_account_id(), &artifact.image_id).await?;
    Ok(DeploymentReport {
        channel_id: rpc.channel_id().await?,
        program,
        payer_account_id: plan.payer_account_id().to_string(),
        transactions,
        escrow_account_of_zero_swap_id: escrow_account_id(&plan.program_account_id(), &[0; 32])
            .to_string(),
    })
}

/// What a receipt's fee fields say the payer paid.
#[must_use]
pub const fn fee_paid(receipt: &TransactionReceipt) -> u128 {
    receipt.fee.fee_base + receipt.fee.tip
}

fn expected_loader_state(step: &LoaderStep, artifact: &EscrowArtifact) -> Vec<u8> {
    match &step.message {
        LoaderMessage::WriteSegment {
            bytecode,
            next_segment,
        } => ProgramSegment {
            bytecode: bytecode.clone(),
            next_segment: *next_segment,
        }
        .to_loader_actor_state(),
        LoaderMessage::CreateHeader {
            first_segment,
            immutable,
        } => ProgramHeader {
            image_id: artifact.image_id,
            program_first_segment: *first_segment,
            immutable: *immutable,
        }
        .to_loader_actor_state(),
        other => unreachable!("the plan sends no {other:?}"),
    }
}

async fn await_receipt(
    rpc: &SequencerRpc,
    hash: &[u8; 32],
    deadline: tokio::time::Instant,
) -> Result<TransactionReceipt> {
    loop {
        if let Some(receipt) = rpc.transaction_receipt(hash).await? {
            return Ok(receipt);
        }
        if tokio::time::Instant::now() >= deadline {
            bail!(
                "transaction {} was not included before the timeout; run the deployment again to continue",
                hex::encode(hash)
            );
        }
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    }
}

/// Reads a 32-byte account secret from a file holding its 64 hex digits.
///
/// # Errors
///
/// When the file is unreadable or holds anything else.
pub fn read_secret_file(path: &std::path::Path) -> Result<PublicAccountSecret> {
    let text = Zeroizing::new(
        std::fs::read_to_string(path)
            .with_context(|| format!("cannot read the payer secret file {}", path.display()))?,
    );
    let mut bytes = Zeroizing::new([0_u8; 32]);
    hex::decode_to_slice(text.trim(), bytes.as_mut())
        .map_err(|_| anyhow!("the payer secret file must hold 64 hex digits"))?;
    Ok(PublicAccountSecret::new(*bytes))
}

#[cfg(test)]
mod tests;
