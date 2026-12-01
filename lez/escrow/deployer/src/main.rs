//! `lez-escrow-deployer`: deploy the pinned escrow guest to a LEZ v0.4.1
//! sequencer on a loopback endpoint, or check a deployed address against it.

#![forbid(unsafe_code)]

use std::{path::PathBuf, time::Duration};

use anyhow::{Context as _, Result};
use clap::{Parser, Subcommand};
use lee::AccountId;
use lez_escrow_deployer::{
    DeploymentPlan, EscrowArtifact, deploy, read_secret_file, rpc::SequencerRpc, verify_deployed,
};
use serde_json::json;

#[derive(Debug, Parser)]
#[command(about = "Deploys and verifies the LEZ escrow program (LEZ v0.4.1 program loader)")]
struct Arguments {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Print the embedded guest's identity. No RPC, no mutation.
    Inspect,
    /// Print the address a payer's deployment has. No RPC, no mutation.
    Address {
        /// File holding the payer account's secret as 64 hex digits.
        #[arg(long)]
        payer_secret_file: PathBuf,
    },
    /// Deploy the guest as an immutable program, or continue or confirm the
    /// payer's earlier deployment, and verify the header.
    Deploy {
        /// `http://<literal loopback address>:<port>` of the sequencer RPC.
        #[arg(long)]
        rpc_url: String,
        /// File holding the funded payer account's secret as 64 hex digits.
        #[arg(long)]
        payer_secret_file: PathBuf,
        /// Maximum wall time for the whole deployment.
        #[arg(long, default_value_t = 600)]
        timeout_seconds: u64,
    },
    /// Check that an address is an immutable deployment of the pinned guest.
    Verify {
        /// `http://<literal loopback address>:<port>` of the sequencer RPC.
        #[arg(long)]
        rpc_url: String,
        /// The program's address, in base58.
        #[arg(long)]
        program_account_id: String,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    let arguments = Arguments::parse();
    let artifact = EscrowArtifact::embedded()?;
    let output = match arguments.command {
        Command::Inspect => json!({
            "program": "lez_escrow",
            "lez_tag": "v0.4.1",
            "image_id": artifact.image_id_hex(),
            "binary_sha256": artifact.binary_sha256(),
            "binary_bytes": artifact.binary.len(),
            "user_elf_bytes": artifact.user_elf.len(),
            "segments": artifact.segment_count(),
        }),
        Command::Address { payer_secret_file } => {
            let plan = DeploymentPlan::new(&artifact, read_secret_file(&payer_secret_file)?)?;
            json!({
                "program_account_id": plan.program_account_id().to_string(),
                "program_account_id_hex": hex::encode(plan.program_account_id().value()),
                "payer_account_id": plan.payer_account_id().to_string(),
                "image_id": artifact.image_id_hex(),
            })
        }
        Command::Deploy {
            rpc_url,
            payer_secret_file,
            timeout_seconds,
        } => {
            let plan = DeploymentPlan::new(&artifact, read_secret_file(&payer_secret_file)?)?;
            let rpc = SequencerRpc::connect(&rpc_url)?;
            let report =
                deploy(&rpc, &artifact, &plan, Duration::from_secs(timeout_seconds)).await?;
            serde_json::to_value(report)?
        }
        Command::Verify {
            rpc_url,
            program_account_id,
        } => {
            let program_account_id: AccountId = program_account_id
                .parse()
                .ok()
                .context("the program account id must be base58 of 32 bytes")?;
            let rpc = SequencerRpc::connect(&rpc_url)?;
            serde_json::to_value(
                verify_deployed(&rpc, program_account_id, &artifact.image_id).await?,
            )?
        }
    };
    println!("{}", serde_json::to_string_pretty(&output)?);
    Ok(())
}
