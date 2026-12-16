//! The sidecar's transaction builders against a real LEZ v0.4.1 standalone
//! sequencer: deploy of the escrow and the check of its pinned, immutable
//! header, a hashlock swap claimed with a real fee, a witnessed claim paid
//! from the aggregate account's budget, a refund, a deliberately reverted
//! transaction classified by its receipt, and a transaction signed in another
//! zone, which the sequencer refuses.
//!
//! Needs two files the repository does not build in a plain `cargo test`, so
//! the test is ignored unless both are named:
//!
//! - `LEZ_SEQUENCER_SERVICE_BIN`: `sequencer_service` of LEZ v0.4.1 built with
//!   the `standalone` feature;
//! - `LEZ_ESCROW_PROGRAM_BIN`: the escrow guest's program binary
//!   (`lez_escrow.bin`, built by `lez/escrow/methods`).
//!
//! The standalone sequencer has no indexer; finalized observation is
//! exercised by the in-process fixtures.

use std::{
    borrow::Cow,
    collections::BTreeMap,
    net::TcpListener,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use lee::{
    AccountId, Actor, Authority, FeeDeclaration, PrivateKey, PublicAccountEvidence, PublicKey,
    PublicTransaction, Signature,
    program::Program,
    public_transaction::{Message as TransactionMessage, WitnessSet},
    signature::{PublicAccountSecret, Signer, initial_key, public_account_id},
};
use lee_core::{
    account::Nonce,
    program::{PROGRAM_LOADER_ACCOUNT_ID, ProgramHeader},
    signing_key::KeyType,
};
use lez_escrow::{
    ESCROW_GAS_LIMIT, EscrowState, EscrowStatus, Message, WITNESSED_FEE_BUDGET, max_fee_for,
    witnessed_account_id,
};
use lez_sidecar::{
    NonceSource as _, OfficialNodeRpc, PINNED_ESCROW_IMAGE_ID,
    message_signer::{KeyFileSigner, MessageSigner as _, witness_binds},
    sequencer_client::{
        HttpSequencer, LeeTransaction, SendFailure, SequencerApi, SequencerStatus,
        TransactionInclusion, TransactionReceipt,
    },
    transactions::{
        AggregateSubmissionFacts, EscrowAddress, aggregate_signed_digest,
        aggregate_submission_is_safe, aggregate_witness, genesis_zone, native_transfer,
    },
};
use program_loader_core::{LoaderActorState as _, build_segments, segment_count};
use sha2::{Digest as _, Sha256};

const DEPOSITOR: [u8; 32] = [0x51; 32];
const CLAIMANT: [u8; 32] = [0x52; 32];
const STRANGER: [u8; 32] = [0x53; 32];
const HEADER: [u8; 32] = [0x5A; 32];
const AGGREGATE_KEY: [u8; 32] = [0x61; 32];
const GENESIS_BALANCE: u64 = 10_000_000_000;
const AMOUNT: u128 = 1_000_000;
const PREIMAGE: [u8; 32] = [12; 32];
const TERMS: [u8; 32] = [13; 32];

struct Sequencer {
    child: Child,
    _home: tempfile::TempDir,
    client: HttpSequencer,
}

impl Drop for Sequencer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .expect("bind")
        .local_addr()
        .expect("address")
        .port()
}

fn now_ms() -> u64 {
    u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_millis(),
    )
    .expect("fits")
}

fn account(secret: [u8; 32]) -> AccountId {
    public_account_id(&PublicAccountSecret::new(secret))
}

async fn start_sequencer(binary: &Path, funded: &[[u8; 32]]) -> Sequencer {
    let home = tempfile::tempdir().expect("tempdir");
    let actions: Vec<serde_json::Value> = funded
        .iter()
        .map(|secret| {
            serde_json::json!({"supply_account": {
                "recipient": {"identified": {
                    "key": initial_key(&PublicAccountSecret::new(*secret)).to_string()}},
                "balance": GENESIS_BALANCE,
            }})
        })
        .collect();
    let config = serde_json::json!({
        "home": ".",
        "max_num_tx_in_block": 20,
        "mempool_max_size": 1000,
        "block_create_timeout": "1s",
        "retry_pending_blocks_timeout": "5s",
        "bedrock_config": {
            "channel_id": "01".repeat(32),
            "node_url": "http://127.0.0.1:1",
        },
        "genesis": {
            "channel_params": {
                "minimum_sequencer_stake": 149,
                "posting_timeframe": 300,
                "posting_timeout": 25,
                "max_block_size": 1_048_576,
                "finality_depth": 35,
            },
            // The genesis salt makes the genesis block hash, and with it the
            // zone, this chain's own.
            "salt": "11".repeat(32),
            "actions": actions,
        },
    });
    let config_path = home.path().join("network.json");
    std::fs::write(&config_path, serde_json::to_vec_pretty(&config).unwrap()).unwrap();
    let node_home = home.path().join("home");
    let setup = Command::new(binary)
        .args(["setup"])
        .arg(&node_home)
        .arg("--config")
        .arg(&config_path)
        .args(["--funding-public-key", &"2e".repeat(32), "--create-channel"])
        .output()
        .expect("run setup");
    assert!(
        setup.status.success(),
        "setup failed: {}",
        String::from_utf8_lossy(&setup.stderr)
    );
    let port = free_port();
    let log = std::fs::File::create(home.path().join("sequencer.log")).unwrap();
    let child = Command::new(binary)
        .arg("start")
        .arg(&node_home)
        .args(["--rpc-listen-address", &format!("127.0.0.1:{port}")])
        .env("RUST_LOG", "info,risc0_zkvm=warn,kameo=warn")
        .stdout(Stdio::from(log.try_clone().unwrap()))
        .stderr(Stdio::from(log))
        .spawn()
        .expect("start the sequencer");
    let client = HttpSequencer::new(&format!("http://127.0.0.1:{port}/").parse().unwrap()).unwrap();
    let sequencer = Sequencer {
        child,
        _home: home,
        client,
    };
    for _ in 0..120 {
        if matches!(
            sequencer.client.status().await,
            Ok(SequencerStatus::Online { .. })
        ) {
            sequencer.client.check_health().await.expect("healthy");
            return sequencer;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    panic!("the standalone sequencer did not come online");
}

struct Included {
    inclusion: TransactionInclusion,
    bytes: u64,
}

impl Included {
    fn receipt(&self) -> TransactionReceipt {
        match self.inclusion {
            TransactionInclusion::Succeeded { receipt, .. }
            | TransactionInclusion::Reverted { receipt, .. } => receipt,
            TransactionInclusion::NotFound => panic!("not included"),
        }
    }
}

async fn submit(client: &HttpSequencer, name: &str, transaction: PublicTransaction) -> Included {
    let transaction = LeeTransaction::from(transaction);
    let bytes = transaction.charged_bytes();
    let hash = transaction.hash();
    let admitted = client
        .send_transaction(transaction)
        .await
        .unwrap_or_else(|error| panic!("{name}: not admitted: {error}"));
    assert_eq!(admitted, hash, "{name}: the sequencer's hash is ours");
    for _ in 0..120 {
        let inclusion = TransactionInclusion::read(client, hash)
            .await
            .expect("read");
        if inclusion != TransactionInclusion::NotFound {
            let included = Included { inclusion, bytes };
            let receipt = included.receipt();
            assert_eq!(
                receipt.fee.gas_stor, bytes,
                "{name}: storage gas is the size"
            );
            println!(
                "{name}: {} bytes, success={}, gas_exec={}, gas_stor={}, fee_base={}, tip={}, refund={}",
                bytes,
                receipt.success,
                receipt.fee.gas_exec,
                receipt.fee.gas_stor,
                receipt.fee.fee_base,
                receipt.fee.tip,
                receipt.fee.refund,
            );
            return included;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    panic!("{name}: not included");
}

async fn nonce(client: &HttpSequencer, account_id: AccountId) -> u128 {
    client
        .accounts_nonces(vec![account_id])
        .await
        .expect("nonce")[0]
}

async fn balance(client: &HttpSequencer, account_id: AccountId) -> u128 {
    client
        .account(account_id)
        .await
        .expect("account")
        .map_or(0, |account| account.data.native_balance().expect("balance"))
}

async fn escrow_state(client: &HttpSequencer, escrow: &EscrowAddress) -> Option<EscrowState> {
    let account = client.account_view(escrow.actor()).await.expect("view")?;
    let bytes = account.data.actor_state(escrow.program);
    (!bytes.is_empty()).then(|| borsh::from_slice(bytes).expect("escrow state"))
}

/// Signs `message` as the role account `secret` through the key-file signer,
/// in `zone`, and checks the entry against the key the account holds on
/// chain, as the planner does.
async fn role_signed(
    client: &HttpSequencer,
    zone: &[u8; 32],
    secret: [u8; 32],
    build: impl FnOnce(AccountId, u128) -> TransactionMessage,
) -> PublicTransaction {
    let signer = KeyFileSigner::new(zeroize::Zeroizing::new(secret));
    let account_id = signer.account_id();
    let node = OfficialNodeRpc::from_sequencer(Arc::new(client.clone()), true);
    let (nonce, stored_key) = node
        .account_signing_state(account_id)
        .await
        .expect("signing state");
    let message = build(account_id, nonce);
    let witness = signer.witness(&message, zone).expect("witness");
    assert!(witness_binds(
        &witness, &message, zone, account_id, stored_key
    ));
    PublicTransaction::new(message, witness)
}

/// A minimal loader client: one `WriteSegment` per chunk, tail to head, then
/// `CreateHeaderOf` pinning the image id, immutable. Each target account
/// signs for itself; `payer` co-signs and pays.
async fn deploy(
    client: &HttpSequencer,
    zone: &[u8; 32],
    program: &Program,
    payer: [u8; 32],
) -> AccountId {
    let user_elf = program.user_elf().expect("user elf");
    let segment_secrets: Vec<[u8; 32]> = (0..segment_count(&user_elf))
        .map(|index| [0x70 + u8::try_from(index).unwrap(); 32])
        .collect();
    let segment_ids: Vec<AccountId> = segment_secrets.iter().map(|s| account(*s)).collect();
    let chain = build_segments(&user_elf, &segment_ids).expect("segments");
    let payer_secret = PublicAccountSecret::new(payer);
    let payer_id = public_account_id(&payer_secret);

    let send = |target_secret: [u8; 32],
                message: program_loader_core::Message,
                reads: Vec<AccountId>,
                payer_nonce: u128| {
        let target_secret = PublicAccountSecret::new(target_secret);
        let target = public_account_id(&target_secret);
        let mut actors = vec![(
            Actor::new(target, PROGRAM_LOADER_ACCOUNT_ID),
            Authority::Signer,
        )];
        actors.extend(
            reads
                .into_iter()
                .map(|id| (Actor::new(id, PROGRAM_LOADER_ACCOUNT_ID), Authority::None)),
        );
        let gas_limit = 2_000_000;
        let body = borsh::to_vec(&message).unwrap();
        let max_fee = (u128::from(gas_limit) + body.len() as u128 + 2_048) * 64;
        let message = TransactionMessage::new(
            Actor::new(target, PROGRAM_LOADER_ACCOUNT_ID),
            body,
            actors,
            BTreeMap::from([(target, Nonce(0)), (payer_id, Nonce(payer_nonce))]),
            Some(FeeDeclaration::new(payer_id, gas_limit, 0, max_fee)),
            vec![PublicAccountEvidence::Key(initial_key(&target_secret))],
        );
        let witness = WitnessSet::sign(
            &message,
            zone,
            &[
                Signer::new(&target_secret, Nonce(0), KeyType::Schnorr, KeyType::Schnorr),
                Signer::new(
                    &payer_secret,
                    Nonce(payer_nonce),
                    KeyType::Schnorr,
                    KeyType::Schnorr,
                ),
            ],
        );
        PublicTransaction::new(message, witness)
    };

    for (index, segment) in chain.into_iter().enumerate().rev() {
        let reads = segment.next_segment.into_iter().collect();
        let transaction = send(
            segment_secrets[index],
            program_loader_core::Message::WriteSegment {
                bytecode: segment.bytecode,
                next_segment: segment.next_segment,
            },
            reads,
            nonce(client, payer_id).await,
        );
        let included = submit(client, &format!("deploy segment {index}"), transaction).await;
        assert!(included.receipt().success, "segment {index} reverted");
    }
    let transaction = send(
        HEADER,
        program_loader_core::Message::CreateHeaderOf {
            first_segment: segment_ids[0],
            image_id: program.id(),
            immutable: true,
        },
        segment_ids.clone(),
        nonce(client, payer_id).await,
    );
    let included = submit(client, "deploy header", transaction).await;
    assert!(included.receipt().success, "the header reverted");
    account(HEADER)
}

fn files() -> Option<(PathBuf, PathBuf)> {
    Some((
        std::env::var_os("LEZ_SEQUENCER_SERVICE_BIN")?.into(),
        std::env::var_os("LEZ_ESCROW_PROGRAM_BIN")?.into(),
    ))
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs LEZ_SEQUENCER_SERVICE_BIN and LEZ_ESCROW_PROGRAM_BIN"]
#[allow(clippy::too_many_lines)]
async fn the_builders_drive_an_escrow_on_a_standalone_sequencer() {
    let (sequencer_binary, program_binary) =
        files().expect("LEZ_SEQUENCER_SERVICE_BIN and LEZ_ESCROW_PROGRAM_BIN must be set");
    let program = Program::new(Cow::Owned(
        std::fs::read(program_binary).expect("program binary"),
    ))
    .expect("a risc0 program binary");
    let sequencer = start_sequencer(&sequencer_binary, &[DEPOSITOR, CLAIMANT, STRANGER]).await;
    let client = &sequencer.client;
    let quote = client.fee_state().await.expect("fee state");
    println!(
        "fee state: base_fee_exec={}, base_fee_stor={}",
        quote.base_fee_exec, quote.base_fee_stor
    );
    let channel = client.channel_id().await.expect("channel");
    assert_eq!(channel, [1; 32]);
    // The zone every signature binds to is the one of the channel and the
    // genesis block, as the sidecar derives it from its runtime descriptor.
    let genesis = client.block(1).await.expect("genesis").expect("block 1");
    let zone = client.zone_id().await.expect("zone");
    assert_eq!(zone, genesis_zone(&channel, &genesis.header.hash));
    println!("zone: {}", hex::encode(zone));
    let node = OfficialNodeRpc::from_sequencer(Arc::new(client.clone()), true);
    let (depositor, claimant) = (account(DEPOSITOR), account(CLAIMANT));
    assert_eq!(
        balance(client, depositor).await,
        u128::from(GENESIS_BALANCE)
    );

    // Deploy, then verify the header the way a counterparty must.
    let program_id = deploy(client, &zone, &program, STRANGER).await;
    let header_account = client
        .account_view(Actor::new(program_id, PROGRAM_LOADER_ACCOUNT_ID))
        .await
        .expect("header view")
        .expect("a header account");
    let header = ProgramHeader::from_loader_actor_state(
        header_account.data.actor_state(PROGRAM_LOADER_ACCOUNT_ID),
    )
    .expect("a program header");
    assert_eq!(header.image_id, program.id());
    assert!(header.immutable);
    // The program is the one this tree pins, and the sidecar's check of the
    // header accepts it.
    assert_eq!(program.id(), PINNED_ESCROW_IMAGE_ID);
    node.verify_pinned_escrow_program(program_id)
        .await
        .expect("the pinned, immutable escrow");
    println!(
        "escrow program account: {}",
        hex::encode(program_id.value())
    );

    // A transaction signed in another zone verifies nowhere on this chain:
    // the sequencer refuses it before its mempool.
    let foreign = role_signed(client, &[0x5B; 32], STRANGER, |id, n| {
        native_transfer(id, account(DEPOSITOR), 1, n, None)
    })
    .await;
    let refusal = client
        .send_transaction(LeeTransaction::from(foreign))
        .await
        .expect_err("a transaction of another zone is refused");
    assert_eq!(refusal.send_failure(), SendFailure::Refused, "{refusal}");
    println!("transaction signed in another zone: refused ({refusal})");

    let far = now_ms() + 3_600_000;

    // Hashlock: initialize, fund, claim with a real fee.
    let hashlock = EscrowAddress::new(program_id, [0xA1; 32]);
    let initialize = Message::InitializeNative {
        swap_id: hashlock.swap_id,
        terms_hash: TERMS,
        secret_digest: Sha256::digest(PREIMAGE).into(),
        depositor,
        claimant,
        amount: AMOUNT,
        refund_at: far,
    };
    let before = balance(client, depositor).await;
    let included = submit(
        client,
        "InitializeNative",
        role_signed(client, &zone, DEPOSITOR, |id, n| {
            hashlock.initialize(&initialize, id, n)
        })
        .await,
    )
    .await;
    assert!(included.receipt().success);
    assert_eq!(
        escrow_state(client, &hashlock).await.unwrap().status,
        EscrowStatus::Empty
    );
    assert_eq!(
        before - balance(client, depositor).await,
        included.receipt().fee.paid(),
        "an initialization costs exactly its fee"
    );

    let before = balance(client, depositor).await;
    let included = submit(
        client,
        "FundNative (hashlock)",
        role_signed(client, &zone, DEPOSITOR, |id, n| hashlock.fund(id, n, &[])).await,
    )
    .await;
    assert!(included.receipt().success);
    assert_eq!(
        escrow_state(client, &hashlock).await.unwrap().status,
        EscrowStatus::Funded
    );
    assert_eq!(balance(client, hashlock.account()).await, AMOUNT);
    assert_eq!(
        before - balance(client, depositor).await,
        AMOUNT + included.receipt().fee.paid()
    );

    // A claim with the wrong preimage is INCLUDED and reverted: charged the
    // whole gas limit, the nonce spent, nothing else changed.
    let claimant_before = balance(client, claimant).await;
    let nonce_before = nonce(client, claimant).await;
    let reverted = submit(
        client,
        "ClaimNative with a wrong preimage",
        role_signed(client, &zone, CLAIMANT, |id, n| {
            hashlock.claim_with_preimage([0; 32], id, n)
        })
        .await,
    )
    .await;
    assert!(
        matches!(reverted.inclusion, TransactionInclusion::Reverted { .. }),
        "{:?}",
        reverted.inclusion
    );
    assert_eq!(reverted.receipt().fee.gas_exec, ESCROW_GAS_LIMIT);
    assert_eq!(nonce(client, claimant).await, nonce_before + 1);
    assert_eq!(
        claimant_before - balance(client, claimant).await,
        reverted.receipt().fee.paid()
    );
    assert_eq!(
        escrow_state(client, &hashlock).await.unwrap().status,
        EscrowStatus::Funded
    );
    assert_eq!(balance(client, hashlock.account()).await, AMOUNT);

    // The real claim, re-planned at the live nonce.
    let claimant_before = balance(client, claimant).await;
    let included = submit(
        client,
        "ClaimNative",
        role_signed(client, &zone, CLAIMANT, |id, n| {
            hashlock.claim_with_preimage(PREIMAGE, id, n)
        })
        .await,
    )
    .await;
    assert!(included.receipt().success);
    assert!(included.bytes <= lez_escrow::ESCROW_TRANSACTION_BYTES_BOUND);
    assert!(included.receipt().fee.paid() <= max_fee_for(ESCROW_GAS_LIMIT));
    assert_eq!(
        escrow_state(client, &hashlock).await.unwrap().status,
        EscrowStatus::Claimed
    );
    assert_eq!(
        balance(client, claimant).await,
        claimant_before + AMOUNT - included.receipt().fee.paid()
    );
    assert_eq!(balance(client, hashlock.account()).await, 0);

    // Witnessed: the claim is signed by the aggregate key alone and paid from
    // the budget funding gave the aggregate account.
    let aggregate_private = PrivateKey::try_new(AGGREGATE_KEY).unwrap();
    let x_only = *PublicKey::new_from_private_key(&aggregate_private).value();
    let aggregate = witnessed_account_id(&x_only);
    let witnessed = EscrowAddress::new(program_id, [0xA2; 32]);
    let initialize = Message::InitializeNativeWitnessed {
        swap_id: witnessed.swap_id,
        terms_hash: TERMS,
        aggregate_x_only_public_key: x_only,
        depositor,
        claimant,
        amount: AMOUNT,
        refund_at: far,
        claim_fee_budget: WITNESSED_FEE_BUDGET,
    };
    // The claim's bytes and signature exist before anything is on chain.
    let claim = witnessed.aggregate_ending(
        &Message::ClaimNativeWitnessed {
            swap_id: witnessed.swap_id,
        },
        &x_only,
        claimant,
    );
    let signature = Signature::new(
        &aggregate_private,
        &aggregate_signed_digest(&claim, &zone, &x_only),
    )
    .value;
    let claim = PublicTransaction::new(claim, aggregate_witness(&x_only, &signature));

    assert!(
        submit(
            client,
            "InitializeNativeWitnessed",
            role_signed(client, &zone, DEPOSITOR, |id, n| witnessed.initialize(
                &initialize,
                id,
                n
            ))
            .await,
        )
        .await
        .receipt()
        .success
    );
    let before = balance(client, depositor).await;
    let included = submit(
        client,
        "FundNative (witnessed)",
        role_signed(client, &zone, DEPOSITOR, |id, n| {
            witnessed.fund(id, n, &[x_only])
        })
        .await,
    )
    .await;
    assert!(included.receipt().success);
    assert_eq!(balance(client, aggregate).await, WITNESSED_FEE_BUDGET);
    assert_eq!(
        before - balance(client, depositor).await,
        AMOUNT + WITNESSED_FEE_BUDGET + included.receipt().fee.paid()
    );

    // Never speculative: the state, custody, budget, nonce and margin first.
    let state = escrow_state(client, &witnessed).await.unwrap();
    aggregate_submission_is_safe(
        &Message::ClaimNativeWitnessed {
            swap_id: witnessed.swap_id,
        },
        &AggregateSubmissionFacts {
            state: &state,
            custody_balance: balance(client, witnessed.account()).await,
            aggregate_balance: balance(client, aggregate).await,
            aggregate_nonce: nonce(client, aggregate).await,
            newest_block_timestamp_ms: now_ms(),
        },
    )
    .expect("the witnessed claim is safe to submit");
    let claimant_before = balance(client, claimant).await;
    let included = submit(client, "ClaimNativeWitnessed (aggregate-signed)", claim).await;
    assert!(included.receipt().success);
    assert_eq!(
        escrow_state(client, &witnessed).await.unwrap().status,
        EscrowStatus::Claimed
    );
    // The claimant paid nothing; the aggregate account keeps the remainder.
    assert_eq!(balance(client, claimant).await, claimant_before + AMOUNT);
    assert_eq!(
        balance(client, aggregate).await,
        WITNESSED_FEE_BUDGET - included.receipt().fee.paid()
    );
    assert_eq!(nonce(client, aggregate).await, 1);

    // Refund: open from the refund time, sent by a third party.
    let refundable = EscrowAddress::new(program_id, [0xA3; 32]);
    let refund_at = now_ms() + 15_000;
    let initialize = Message::InitializeNative {
        swap_id: refundable.swap_id,
        terms_hash: TERMS,
        secret_digest: Sha256::digest(PREIMAGE).into(),
        depositor,
        claimant,
        amount: AMOUNT,
        refund_at,
    };
    assert!(
        submit(
            client,
            "InitializeNative (refund swap)",
            role_signed(client, &zone, DEPOSITOR, |id, n| refundable.initialize(
                &initialize,
                id,
                n
            ))
            .await,
        )
        .await
        .receipt()
        .success
    );
    assert!(
        submit(
            client,
            "FundNative (refund swap)",
            role_signed(client, &zone, DEPOSITOR, |id, n| refundable.fund(
                id,
                n,
                &[]
            ))
            .await,
        )
        .await
        .receipt()
        .success
    );
    while now_ms() < refund_at + 3_000 {
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    let depositor_before = balance(client, depositor).await;
    let included = submit(
        client,
        "RefundNative",
        role_signed(client, &zone, STRANGER, |id, n| {
            refundable.refund(id, depositor, n)
        })
        .await,
    )
    .await;
    assert!(included.receipt().success);
    assert_eq!(
        escrow_state(client, &refundable).await.unwrap().status,
        EscrowStatus::Refunded
    );
    assert_eq!(balance(client, depositor).await, depositor_before + AMOUNT);
}
