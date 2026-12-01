//! Deploys to a running LEZ v0.4.0 sequencer on loopback.
//!
//! Skipped unless both variables are set:
//! `LEZ_ESCROW_TEST_RPC_URL` (for example `http://127.0.0.1:3040`) and
//! `LEZ_ESCROW_TEST_PAYER_SECRET_FILE` (64 hex digits of a funded account's
//! secret). A sequencer built with the `standalone` feature is enough.

use std::time::Duration;

use lez_escrow_deployer::{
    DeploymentPlan, EscrowArtifact, ProgramMismatch, deploy, read_secret_file, rpc::SequencerRpc,
    verify_deployed,
};

#[tokio::test]
async fn the_guest_deploys_once_and_verifies() {
    let (Ok(rpc_url), Ok(secret_file)) = (
        std::env::var("LEZ_ESCROW_TEST_RPC_URL"),
        std::env::var("LEZ_ESCROW_TEST_PAYER_SECRET_FILE"),
    ) else {
        eprintln!(
            "skipped: LEZ_ESCROW_TEST_RPC_URL and LEZ_ESCROW_TEST_PAYER_SECRET_FILE are not set"
        );
        return;
    };
    let artifact = EscrowArtifact::embedded().unwrap();
    let plan = DeploymentPlan::new(
        &artifact,
        read_secret_file(std::path::Path::new(&secret_file)).unwrap(),
    )
    .unwrap();
    let rpc = SequencerRpc::connect(&rpc_url).unwrap();

    let first = deploy(&rpc, &artifact, &plan, Duration::from_secs(600))
        .await
        .unwrap();
    assert_eq!(
        first.program.program_account_id,
        plan.program_account_id().to_string()
    );
    assert_eq!(first.program.image_id, artifact.image_id_hex());
    assert!(first.program.immutable);

    // A second run finds every account written and sends nothing.
    let second = deploy(&rpc, &artifact, &plan, Duration::from_secs(600))
        .await
        .unwrap();
    assert!(second.transactions.is_empty());
    assert_eq!(second.program, first.program);

    verify_deployed(&rpc, plan.program_account_id(), &artifact.image_id)
        .await
        .unwrap();
    // A segment account is not a program.
    let error = verify_deployed(&rpc, plan.segment_account_ids()[0], &artifact.image_id)
        .await
        .unwrap_err();
    assert_eq!(
        error.downcast_ref::<ProgramMismatch>(),
        Some(&ProgramMismatch::NoHeader)
    );
    // Nor is a deployment of another image id this one.
    let mut other = artifact.image_id;
    other[0] ^= 1;
    let error = verify_deployed(&rpc, plan.program_account_id(), &other)
        .await
        .unwrap_err();
    assert!(matches!(
        error.downcast_ref::<ProgramMismatch>(),
        Some(ProgramMismatch::ImageId { .. })
    ));
}
