mod support;

use std::{sync::Arc, time::Duration};

use async_trait::async_trait;
use lee::{
    Account, AccountId, PublicTransaction,
    public_transaction::{Message, WitnessSet},
};
use lee_core::{
    account::Nonce,
    program::{PROGRAM_LOADER_ACCOUNT_ID, ProgramHeader},
    signing_key::signature_program_id,
};
use lez_bridge_client::{BridgeClient, BridgeClientConfig, BridgeClientError, SidecarCapability};
use lez_bridge_protocol::{
    DescribeRuntimeRequest, Hex32, MessageContext, Participant, RequestId, RunId,
    RuntimeCompatibility, RuntimeDescriptor,
};
use lez_escrow::{ClaimAuthority, ESCROW_STATE_VERSION, EscrowState, EscrowStatus};
use lez_sidecar::{
    DescribeServerCapability, DescribeServerConfig, DescribeServerHandle, HealthProbe,
    NativePrepareError, NonceSource as _, OfficialNodeRpc, PINNED_ESCROW_IMAGE_ID, RuntimeBoundary,
    RuntimeBoundaryError, RuntimeHealth, decode_official_public_transaction,
    sequencer_client::{LeeTransaction, SequencerApi as _, TransactionHash, TransactionInclusion},
    start_describe_server,
    transactions::{EscrowAddress, genesis_zone, native_transfer},
};
use program_loader_core::{LoaderActorState as _, ProgramSegment};
use support::{
    account_of,
    fake_sequencer::{FakeSequencer, receipt},
    h, hex32, signed,
};

const CAPABILITY: &str = "describe-test-capability-00000001";

fn signer(byte: u8) -> (AccountId, Hex32) {
    let account_id = account_of(byte);
    (account_id, hex32(account_id))
}

/// The zone of the descriptor's channel `h(2)` and genesis block `h(3)`.
fn zone() -> [u8; 32] {
    genesis_zone(&[2; 32], &[3; 32])
}

fn runtime(role: Participant, signer_account_id: Hex32) -> RuntimeDescriptor {
    RuntimeDescriptor::new(
        role,
        RuntimeCompatibility::LeeV0_4_1,
        h(1),
        h(2),
        h(3),
        h(4),
        signer_account_id,
    )
}

fn bridge_client(
    endpoint: &str,
    capability: &str,
    run_id: RunId,
    expected_runtime: RuntimeDescriptor,
) -> BridgeClient {
    BridgeClient::connect(BridgeClientConfig::new(
        endpoint,
        SidecarCapability::new(capability).unwrap(),
        run_id,
        expected_runtime,
        Duration::from_secs(2),
    ))
    .unwrap()
}

async fn start_healthy_taker_server(run_id: RunId) -> (DescribeServerHandle, RuntimeDescriptor) {
    let (official_signer, signer_id) = signer(11);
    let descriptor = runtime(Participant::Taker, signer_id);
    let boundary = RuntimeBoundary::new(
        descriptor.clone(),
        Participant::Taker,
        official_signer,
        Arc::new(FixedHealth {
            channel_id: [2; 32],
            zone_id: zone(),
            healthy: true,
        }),
    )
    .unwrap();
    let server = start_describe_server(
        DescribeServerConfig::new(run_id, DescribeServerCapability::new(CAPABILITY).unwrap()),
        Arc::new(boundary),
    )
    .await
    .unwrap();
    (server, descriptor)
}

#[derive(Debug)]
struct FixedHealth {
    channel_id: [u8; 32],
    zone_id: [u8; 32],
    healthy: bool,
}

#[async_trait]
impl HealthProbe for FixedHealth {
    async fn check_health(&self) -> Result<RuntimeHealth, RuntimeBoundaryError> {
        if self.healthy {
            Ok(RuntimeHealth::new(self.channel_id, self.zone_id))
        } else {
            Err(RuntimeBoundaryError::NodeUnavailable)
        }
    }
}

#[tokio::test]
async fn accepts_only_the_exact_lee_v0_4_role_signer_and_channel() {
    let (official_signer, signer_id) = signer(7);
    let descriptor = runtime(Participant::Maker, signer_id);
    let boundary = RuntimeBoundary::new(
        descriptor.clone(),
        Participant::Maker,
        official_signer,
        Arc::new(FixedHealth {
            channel_id: [2; 32],
            zone_id: zone(),
            healthy: true,
        }),
    )
    .unwrap();

    assert_eq!(boundary.describe(), &descriptor);
    boundary.verify_health().await.unwrap();

    let (wrong_signer, _) = signer(8);
    assert_eq!(
        RuntimeBoundary::new(
            descriptor.clone(),
            Participant::Maker,
            wrong_signer,
            Arc::new(FixedHealth {
                channel_id: [2; 32],
                zone_id: zone(),
                healthy: true,
            }),
        )
        .unwrap_err(),
        RuntimeBoundaryError::WrongSigner,
    );
    assert_eq!(
        RuntimeBoundary::new(
            descriptor.clone(),
            Participant::Taker,
            official_signer,
            Arc::new(FixedHealth {
                channel_id: [2; 32],
                zone_id: zone(),
                healthy: true,
            }),
        )
        .unwrap_err(),
        RuntimeBoundaryError::WrongRole,
    );

    // The strings of the earlier LEZ releases no longer name a runtime.
    for legacy in ["\"nssa_v0_1_2\"", "\"lee_v0_2_0\""] {
        assert!(serde_json::from_str::<RuntimeCompatibility>(legacy).is_err());
    }
    assert_eq!(
        serde_json::to_string(&RuntimeCompatibility::LeeV0_4_1).unwrap(),
        "\"lee_v0_4_1\""
    );
    let mut zero_program = descriptor.clone();
    zero_program.escrow_program_id = h(0);
    assert_eq!(
        RuntimeBoundary::new(
            zero_program,
            Participant::Maker,
            official_signer,
            Arc::new(FixedHealth {
                channel_id: [2; 32],
                zone_id: zone(),
                healthy: true,
            }),
        )
        .unwrap_err(),
        RuntimeBoundaryError::InvalidRuntimeIdentity,
    );

    let wrong_channel = RuntimeBoundary::new(
        descriptor,
        Participant::Maker,
        official_signer,
        Arc::new(FixedHealth {
            channel_id: [9; 32],
            zone_id: zone(),
            healthy: true,
        }),
    )
    .unwrap();
    assert_eq!(
        wrong_channel.verify_health().await.unwrap_err(),
        RuntimeBoundaryError::WrongChannel,
    );

    // A sequencer on the descriptor's channel that verifies signatures in
    // another zone (a chain recreated on the channel) is refused.
    let (official_signer, signer_id) = signer(11);
    let wrong_zone = RuntimeBoundary::new(
        runtime(Participant::Maker, signer_id),
        Participant::Maker,
        official_signer,
        Arc::new(FixedHealth {
            channel_id: [2; 32],
            zone_id: genesis_zone(&[2; 32], &[9; 32]),
            healthy: true,
        }),
    )
    .unwrap();
    assert_eq!(
        wrong_zone.verify_health().await.unwrap_err(),
        RuntimeBoundaryError::WrongZone,
    );
}

#[tokio::test]
async fn health_gates_an_authenticated_role_bound_describe_only_server() {
    let (official_signer, signer_id) = signer(11);
    let run_id = RunId::new("describe-run-0001").unwrap();
    let (server, descriptor) = start_healthy_taker_server(run_id.clone()).await;
    let client = bridge_client(
        server.endpoint(),
        CAPABILITY,
        run_id.clone(),
        descriptor.clone(),
    );

    let response = client
        .describe_runtime(DescribeRuntimeRequest::new(MessageContext::new(
            run_id,
            RequestId::new("describe-0001").unwrap(),
            Participant::Taker,
        )))
        .await
        .unwrap();
    assert_eq!(response.runtime, descriptor);
    server.stop().await.unwrap();

    let unhealthy = RuntimeBoundary::new(
        runtime(Participant::Taker, signer_id),
        Participant::Taker,
        official_signer,
        Arc::new(FixedHealth {
            channel_id: [2; 32],
            zone_id: zone(),
            healthy: false,
        }),
    )
    .unwrap();
    assert!(matches!(
        start_describe_server(
            DescribeServerConfig::new(
                RunId::new("unhealthy-run-0001").unwrap(),
                DescribeServerCapability::new(CAPABILITY).unwrap(),
            ),
            Arc::new(unhealthy),
        )
        .await,
        Err(lez_sidecar::DescribeServerError::Runtime(
            RuntimeBoundaryError::NodeUnavailable
        ))
    ));
}

#[tokio::test]
async fn bearer_run_and_role_cross_wiring_fails_at_the_http_boundary() {
    let run_id = RunId::new("describe-run-0001").unwrap();
    let (server, descriptor) = start_healthy_taker_server(run_id.clone()).await;
    let wrong_capability = bridge_client(
        server.endpoint(),
        "wrong-describe-test-capability-0001",
        run_id.clone(),
        descriptor.clone(),
    );
    assert!(matches!(
        wrong_capability
            .describe_runtime(DescribeRuntimeRequest::new(MessageContext::new(
                run_id.clone(),
                RequestId::new("describe-wrong-capability").unwrap(),
                Participant::Taker,
            )))
            .await,
        Err(BridgeClientError::Transport { .. })
    ));

    let wrong_run = RunId::new("describe-wrong-run").unwrap();
    let wrong_run_client = bridge_client(
        server.endpoint(),
        CAPABILITY,
        wrong_run.clone(),
        descriptor.clone(),
    );
    assert!(matches!(
        wrong_run_client
            .describe_runtime(DescribeRuntimeRequest::new(MessageContext::new(
                wrong_run,
                RequestId::new("describe-wrong-run").unwrap(),
                Participant::Taker,
            )))
            .await,
        Err(BridgeClientError::Transport { .. })
    ));

    let wrong_role_runtime = runtime(Participant::Maker, descriptor.signer_account_id);
    let wrong_role_client = bridge_client(
        server.endpoint(),
        CAPABILITY,
        run_id.clone(),
        wrong_role_runtime,
    );
    assert!(matches!(
        wrong_role_client
            .describe_runtime(DescribeRuntimeRequest::new(MessageContext::new(
                run_id,
                RequestId::new("describe-wrong-role").unwrap(),
                Participant::Maker,
            )))
            .await,
        Err(BridgeClientError::Transport { .. })
    ));
    server.stop().await.unwrap();
}

#[test]
fn decodes_only_canonical_well_formed_lee_public_transactions() {
    let account_id = account_of(17);
    let transaction = signed(native_transfer(account_id, account_of(18), 1, 0, None), 17);
    let exact_bytes = transaction.to_bytes();
    // The exact bytes are the borsh of the public transaction, without the
    // `LeeTransaction` tag the sequencer's RPC adds.
    assert_eq!(exact_bytes, borsh::to_vec(&transaction).unwrap());
    assert_eq!(
        decode_official_public_transaction(&exact_bytes).unwrap(),
        transaction
    );
    assert_eq!(
        borsh::to_vec(&LeeTransaction::Public(transaction.clone())).unwrap()[1..],
        exact_bytes[..]
    );

    let refused = |transaction: &PublicTransaction| {
        assert_eq!(
            decode_official_public_transaction(&transaction.to_bytes()).unwrap_err(),
            RuntimeBoundaryError::InvalidOfficialTransaction
        );
    };
    // No witness for the signer the message names.
    refused(&PublicTransaction::new(
        transaction.message().clone(),
        WitnessSet::from_raw_parts(Vec::new()),
    ));
    // Authentication data that cannot authenticate the signer on any head:
    // the initial key of another account.
    let other = signed(
        native_transfer(account_of(19), account_of(18), 1, 0, None),
        19,
    );
    refused(&PublicTransaction::new(
        transaction.message().clone(),
        other.witness_set().clone(),
    ));
    // Signer authority over an actor of an account that does not sign.
    let mut unsigned_authority: Message = transaction.message().clone();
    unsigned_authority.public_context.actors.insert(
        lee::Actor::native_balance(account_of(18)),
        lee::Authority::Signer,
    );
    refused(&PublicTransaction::new(
        unsigned_authority,
        transaction.witness_set().clone(),
    ));
    // Trailing bytes, and nothing at all.
    let mut trailing = exact_bytes;
    trailing.push(0);
    for bytes in [trailing.as_slice(), &[]] {
        assert_eq!(
            decode_official_public_transaction(bytes).unwrap_err(),
            RuntimeBoundaryError::InvalidOfficialTransaction
        );
    }
}

#[test]
fn local_node_route_accepts_only_explicit_loopback_http_endpoints() {
    for endpoint in [
        "http://localhost:3040/",
        "https://127.0.0.1:3040/",
        "http://127.0.0.1/",
        "http://user@127.0.0.1:3040/",
        "http://127.0.0.1:3040/path",
    ] {
        assert_eq!(
            OfficialNodeRpc::connect_local(endpoint).unwrap_err(),
            RuntimeBoundaryError::InvalidNodeEndpoint
        );
    }
    let node = OfficialNodeRpc::connect_local("http://127.0.0.1:1/").unwrap();
    assert!(node.is_local_profile());
}

#[test]
fn official_public_node_route_accepts_only_the_exact_testnet_origin() {
    let node = OfficialNodeRpc::connect_official_public("https://testnet.lez.logos.co/").unwrap();
    assert!(!node.is_local_profile());
    for endpoint in [
        "https://testnet.lez.logos.co",
        "http://testnet.lez.logos.co/",
        "https://user@testnet.lez.logos.co/",
        "https://testnet.lez.logos.co/path",
        "https://testnet.lez.logos.co/?query=1",
        "https://testnet.lez.logos.co/#fragment",
        "https://example.com/",
        "http://127.0.0.1:3040/",
    ] {
        assert_eq!(
            OfficialNodeRpc::connect_official_public(endpoint).unwrap_err(),
            RuntimeBoundaryError::InvalidNodeEndpoint
        );
    }
}

// ---------------------------------------------------------------------
// The node boundary against the in-process LEZ v0.4.1 sequencer.

const HEADER_ACCOUNT: AccountId = AccountId::new([0x5A; 32]);
const IMAGE_ID: [u32; 8] = [7; 8];

fn header(immutable: bool) -> ProgramHeader {
    ProgramHeader {
        image_id: IMAGE_ID,
        program_first_segment: AccountId::new([0x5B; 32]),
        immutable,
    }
}

fn loader_account(state: Vec<u8>) -> Account {
    Account::default().with_actor_state(PROGRAM_LOADER_ACCOUNT_ID, state.into())
}

async fn node() -> (FakeSequencer, OfficialNodeRpc) {
    let sequencer = FakeSequencer::start().await;
    let node = OfficialNodeRpc::connect_local(&sequencer.url()).unwrap();
    (sequencer, node)
}

#[tokio::test]
async fn the_escrow_program_is_trusted_only_under_the_pinned_immutable_header() {
    let (sequencer, node) = node().await;
    // No account at all, and an account the loader holds nothing on.
    assert_eq!(node.program_header(HEADER_ACCOUNT).await.unwrap(), None);
    assert_eq!(
        node.verify_escrow_program(HEADER_ACCOUNT, IMAGE_ID)
            .await
            .unwrap_err(),
        RuntimeBoundaryError::EscrowProgramAbsent
    );
    sequencer.set_account(HEADER_ACCOUNT, Account::funded(5));
    assert_eq!(
        node.verify_escrow_program(HEADER_ACCOUNT, IMAGE_ID)
            .await
            .unwrap_err(),
        RuntimeBoundaryError::EscrowProgramAbsent
    );

    // A bytecode segment is not a header.
    sequencer.set_account(
        HEADER_ACCOUNT,
        loader_account(
            ProgramSegment {
                bytecode: vec![1, 2, 3],
                next_segment: None,
            }
            .to_loader_actor_state(),
        ),
    );
    assert_eq!(
        node.verify_escrow_program(HEADER_ACCOUNT, IMAGE_ID)
            .await
            .unwrap_err(),
        RuntimeBoundaryError::EscrowProgramNotAHeader
    );

    // A header that can still be updated names no fixed code.
    sequencer.set_account(
        HEADER_ACCOUNT,
        loader_account(header(false).to_loader_actor_state()),
    );
    assert_eq!(
        node.program_header(HEADER_ACCOUNT).await.unwrap(),
        Some(header(false))
    );
    assert_eq!(
        node.verify_escrow_program(HEADER_ACCOUNT, IMAGE_ID)
            .await
            .unwrap_err(),
        RuntimeBoundaryError::EscrowProgramMutable
    );

    sequencer.set_account(
        HEADER_ACCOUNT,
        loader_account(header(true).to_loader_actor_state()),
    );
    // Another image id than the pinned one.
    assert_eq!(
        node.verify_escrow_program(HEADER_ACCOUNT, [8; 8])
            .await
            .unwrap_err(),
        RuntimeBoundaryError::EscrowProgramImageMismatch
    );
    node.verify_escrow_program(HEADER_ACCOUNT, IMAGE_ID)
        .await
        .unwrap();
    // The header is read through the loader's actor on the program account.
    assert!(sequencer.requests().contains(&(
        "getAccountView".to_owned(),
        serde_json::json!([{
            "account_id": HEADER_ACCOUNT.to_string(),
            "program_account_id": PROGRAM_LOADER_ACCOUNT_ID.to_string(),
        }])
    )));

    sequencer.chain().healthy = false;
    sequencer.fail_sends(None);
    drop(sequencer);
    assert_eq!(
        node.program_header(HEADER_ACCOUNT).await.unwrap_err(),
        RuntimeBoundaryError::NodeUnavailable
    );
}

fn escrow_fixture() -> (EscrowAddress, EscrowState) {
    let address = EscrowAddress::new(HEADER_ACCOUNT, [4; 32]);
    let state = EscrowState {
        version: ESCROW_STATE_VERSION,
        swap_id: [4; 32],
        terms_hash: [5; 32],
        claim_authority: ClaimAuthority::Sha256Preimage {
            secret_digest: [6; 32],
        },
        depositor: account_of(21),
        claimant: account_of(22),
        amount: 75,
        refund_at: 1_850_000_000_123,
        status: EscrowStatus::Funded,
    };
    (address, state)
}

#[tokio::test]
async fn one_escrow_account_gives_the_state_and_the_custody_at_one_tip() {
    let (sequencer, node) = node().await;
    let (address, state) = escrow_fixture();
    // Before the initialization nothing exists.
    let facts = node
        .native_escrow_facts(address, account_of(21), account_of(22))
        .await
        .unwrap();
    assert_eq!(facts.escrow_state().unwrap(), None);
    assert_eq!(facts.custody_balance().unwrap(), 0);
    assert_eq!(facts.depositor_balance().unwrap(), 0);
    assert_eq!(facts.sequencer_tip(), 1);
    assert_eq!(facts.channel_id(), [2; 32]);

    sequencer.set_account(
        address.account(),
        Account::funded(75).with_actor_state(HEADER_ACCOUNT, borsh::to_vec(&state).unwrap().into()),
    );
    sequencer.set_account(account_of(21), Account::funded(1_000));
    sequencer.chain().head = 4;
    let facts = node
        .native_escrow_facts(address, account_of(21), account_of(22))
        .await
        .unwrap();
    assert_eq!(facts.escrow_state().unwrap(), Some(state));
    assert_eq!(facts.custody_balance().unwrap(), 75);
    assert_eq!(facts.depositor_balance().unwrap(), 1_000);
    assert_eq!(facts.claimant_balance().unwrap(), 0);
    assert_eq!(facts.sequencer_tip(), 4);
    assert_eq!(
        facts.tip_timestamp_ms(),
        support::fake_sequencer::FIRST_BLOCK_TIMESTAMP_MS + 3_000
    );
    // The three accounts are read between two reads of the head height.
    let methods: Vec<String> = sequencer
        .requests()
        .into_iter()
        .map(|(method, _)| method)
        .collect();
    let genesis = sequencer.client().block(1).await.unwrap().unwrap();
    assert_eq!(facts.genesis_block_hash(), genesis.header.hash);
    let tail = &methods[methods.len() - 6..];
    assert_eq!(
        tail,
        [
            "getLastBlockId",
            "getBlock",
            "getAccount",
            "getAccount",
            "getAccount",
            "getLastBlockId"
        ]
    );
    assert_eq!(node.native_balance(account_of(21)).await.unwrap(), 1_000);

    // A state the escrow program does not write is not read as "absent".
    sequencer.set_account(
        address.account(),
        Account::funded(75).with_actor_state(HEADER_ACCOUNT, vec![0xFF, 0xFF].into()),
    );
    let facts = node
        .native_escrow_facts(address, account_of(21), account_of(22))
        .await
        .unwrap();
    assert_eq!(
        facts.escrow_state().unwrap_err(),
        RuntimeBoundaryError::InvalidAccountState
    );
}

#[test]
fn the_pinned_image_id_is_the_deployment_manifests() {
    let bytes: Vec<u8> = PINNED_ESCROW_IMAGE_ID
        .iter()
        .flat_map(|word| word.to_le_bytes())
        .collect();
    let manifest = include_str!("../../escrow/methods/guest/deployment-manifest.toml");
    assert!(manifest.contains(&format!("\nimage_id = \"{}\"\n", hex::encode(&bytes))));
    assert_eq!(
        hex::encode(bytes),
        "d0cebc709adc3b78dde805913247cbdccc9e3b55022903e8b8ab965f100fcc8d"
    );
}

#[tokio::test]
async fn a_header_without_the_pinned_image_id_is_refused() {
    let (sequencer, node) = node().await;
    let header = |image_id| {
        loader_account(
            ProgramHeader {
                image_id,
                ..header(true)
            }
            .to_loader_actor_state(),
        )
    };
    sequencer.set_account(HEADER_ACCOUNT, header(IMAGE_ID));
    assert_eq!(
        node.verify_pinned_escrow_program(HEADER_ACCOUNT)
            .await
            .unwrap_err(),
        RuntimeBoundaryError::EscrowProgramImageMismatch
    );
    sequencer.set_account(HEADER_ACCOUNT, header(PINNED_ESCROW_IMAGE_ID));
    node.verify_pinned_escrow_program(HEADER_ACCOUNT)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_sequencer_whose_zone_is_not_its_channel_and_genesis_is_refused() {
    let (sequencer, node) = node().await;
    let (address, _) = escrow_fixture();
    let genesis = sequencer.client().block(1).await.unwrap().unwrap();
    let health = node.check_health().await.unwrap();
    assert_eq!(
        health.zone_id(),
        &genesis_zone(&[2; 32], &genesis.header.hash)
    );
    let _facts = node
        .native_escrow_facts(address, account_of(21), account_of(22))
        .await
        .unwrap();

    // getZoneId names a zone the channel and the genesis block do not give:
    // what the sidecar signs would not verify there, so nothing is read for
    // planning.
    sequencer.chain().zone_id = Some([9; 32]);
    assert_eq!(
        node.native_escrow_facts(address, account_of(21), account_of(22))
            .await
            .unwrap_err(),
        RuntimeBoundaryError::WrongZone
    );
}

#[tokio::test]
async fn inclusion_is_three_way_and_a_reverted_transaction_ends_the_wait() {
    let (sequencer, node) = node().await;
    let transfer = |nonce| {
        support::prepared(&signed(
            native_transfer(account_of(21), account_of(22), 1, nonce, None),
            21,
        ))
    };
    let (applied, reverted, absent) = (transfer(0), transfer(1), transfer(2));

    for transaction in [&applied, &reverted] {
        node.submit_prepared_transaction(transaction).await.unwrap();
        // Admitted is not included.
        assert_eq!(
            node.prepared_transaction_inclusion(transaction)
                .await
                .unwrap(),
            TransactionInclusion::NotFound
        );
    }
    let hash = |prepared: &lez_bridge_protocol::PreparedTransaction| {
        TransactionHash(*prepared.transaction_id.as_bytes())
    };
    let applied_block = sequencer.include(hash(&applied), true);
    let reverted_block = sequencer.include(hash(&reverted), false);
    assert_eq!(
        node.prepared_transaction_inclusion(&applied).await.unwrap(),
        TransactionInclusion::Succeeded {
            block_id: applied_block,
            receipt: receipt(true)
        }
    );
    // Included and reverted: found by `getTransaction` like any other, told
    // apart only by its receipt. The wait ends at once with that answer.
    let outcome = node
        .wait_prepared_transaction_inclusion(&reverted)
        .await
        .unwrap();
    assert_eq!(
        outcome,
        TransactionInclusion::Reverted {
            block_id: reverted_block,
            receipt: receipt(false)
        }
    );
    assert_eq!(
        node.prepared_transaction_inclusion(&absent).await.unwrap(),
        TransactionInclusion::NotFound
    );
    // Both consumed their signer's nonce.
    assert_eq!(node.account_nonce(account_of(21)).await.unwrap(), 2);

    // Other bytes under the prepared id are a substitution.
    let mut substituted = absent.clone();
    substituted.transaction_id = applied.transaction_id;
    assert_eq!(
        node.prepared_transaction_inclusion(&substituted)
            .await
            .unwrap_err(),
        RuntimeBoundaryError::WrongTransactionId
    );
    let (transaction, block, receipt) = sequencer.chain().included[&hash(&applied)].clone();
    let _ = transaction;
    let other = LeeTransaction::Public(
        lee::PublicTransaction::from_bytes(absent.exact_bytes.as_slice()).unwrap(),
    );
    sequencer
        .chain()
        .included
        .insert(hash(&applied), (other, block, receipt));
    assert_eq!(
        node.prepared_transaction_inclusion(&applied)
            .await
            .unwrap_err(),
        RuntimeBoundaryError::WrongIncludedTransaction
    );
}

#[tokio::test]
async fn a_send_is_refused_only_by_the_codes_that_precede_the_mempool() {
    let (sequencer, node) = node().await;
    let transaction = support::prepared(&signed(
        native_transfer(account_of(21), account_of(22), 1, 0, None),
        21,
    ));
    for (code, error) in [
        (-32_602, RuntimeBoundaryError::TransactionRefused),
        (-31_900, RuntimeBoundaryError::NodeUnavailable),
        (-31_902, RuntimeBoundaryError::NodeUnavailable),
        (-32_603, RuntimeBoundaryError::NodeUnavailable),
    ] {
        sequencer.fail_sends(Some((code, "refused")));
        assert_eq!(
            node.submit_prepared_transaction(&transaction)
                .await
                .unwrap_err(),
            error
        );
    }
    sequencer.fail_sends(None);
    node.submit_prepared_transaction(&transaction)
        .await
        .unwrap();
    // What was sent is the tagged `LeeTransaction::Public` of the exact bytes.
    let sent =
        sequencer.chain().pending[&TransactionHash(*transaction.transaction_id.as_bytes())].clone();
    assert_eq!(
        sent.as_public().unwrap().to_bytes(),
        transaction.exact_bytes.as_slice()
    );
}

#[tokio::test]
async fn the_nonce_source_reads_the_nonce_and_the_stored_key_in_one_view() {
    let (sequencer, node) = node().await;
    let account = account_of(21);
    // An account that does not exist: nonce 0, no key.
    assert_eq!(
        node.account_signing_state(account).await.unwrap(),
        (0, None)
    );
    let key = support::stored_key(21, 3).unwrap();
    let mut with_key = Account::funded(9).with_actor_state(signature_program_id(), key.encode());
    with_key.nonce = Nonce(3);
    sequencer.set_account(account, with_key);
    assert_eq!(
        node.account_signing_state(account).await.unwrap(),
        (3, Some(key))
    );
    assert_eq!(node.account_nonce(account).await.unwrap(), 3);
    assert!(sequencer.requests().contains(&(
        "getAccountView".to_owned(),
        serde_json::json!([{
            "account_id": account.to_string(),
            "program_account_id": signature_program_id().to_string(),
        }])
    )));

    // Above nonce 0 a missing or undecodable key is an error: nothing may be
    // signed without it.
    for state in [Vec::new(), vec![9, 9, 9]] {
        let mut broken = Account::funded(9).with_actor_state(signature_program_id(), state.into());
        broken.nonce = Nonce(3);
        sequencer.set_account(account, broken);
        assert_eq!(
            node.account_signing_state(account).await.unwrap_err(),
            NativePrepareError::SigningKeyUnavailable
        );
    }
}
