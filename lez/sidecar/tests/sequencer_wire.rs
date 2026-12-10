//! `HttpSequencer` against the in-process sequencer: every method's request
//! parameters and response, as literal JSON of the LEZ v0.4.1 sequencer RPC.

mod support;

use jsonrpsee::{
    core::client::ClientT as _,
    http_client::{HttpClient, HttpClientBuilder},
    rpc_params,
};
use lee::{Account, AccountId, Actor};
use lee_core::account::Nonce;
use lez_sidecar::{
    sequencer_client::{
        FeeStateQuote, LeeTransaction, SendFailure, SequencerApi as _, SequencerError,
        SequencerStatus, TransactionHash, TransactionInclusion,
    },
    transactions::native_transfer,
};
use serde_json::{Value, json};
use support::{
    account_of,
    fake_sequencer::{FIRST_BLOCK_TIMESTAMP_MS, FakeSequencer, receipt},
    signed,
};

const PROGRAM: AccountId = AccountId::new([0xE5; 32]);

fn raw(sequencer: &FakeSequencer) -> HttpClient {
    HttpClientBuilder::default().build(sequencer.url()).unwrap()
}

/// The parameters of the last request of `method`.
fn last_params(sequencer: &FakeSequencer, method: &str) -> Value {
    sequencer
        .requests()
        .into_iter()
        .rev()
        .find(|(name, _)| name == method)
        .map(|(_, params)| params)
        .expect("the method was called")
}

#[tokio::test]
async fn parameterless_methods_have_the_v041_shapes() {
    let sequencer = FakeSequencer::start().await;
    let client = sequencer.client();
    let raw = raw(&sequencer);
    sequencer.chain().head = 9;

    client.check_health().await.unwrap();
    assert_eq!(
        raw.request::<Value, _>("checkHealth", rpc_params![])
            .await
            .unwrap(),
        Value::Null
    );

    // The channel id is a hex string.
    assert_eq!(client.channel_id().await.unwrap(), [2; 32]);
    assert_eq!(
        raw.request::<Value, _>("getChannelId", rpc_params![])
            .await
            .unwrap(),
        json!("0202020202020202020202020202020202020202020202020202020202020202")
    );

    // The zone id is a hex string: by default the zone of the channel and
    // the genesis block.
    let zone = sequencer.chain().zone();
    assert_eq!(
        zone,
        lez_sidecar::transactions::genesis_zone(&[2; 32], &support::fake_sequencer::block_hash(1))
    );
    assert_eq!(client.zone_id().await.unwrap(), zone);
    assert_eq!(
        raw.request::<Value, _>("getZoneId", rpc_params![])
            .await
            .unwrap(),
        json!(hex::encode(zone))
    );

    assert_eq!(client.last_block_id().await.unwrap(), 9);
    assert_eq!(
        raw.request::<Value, _>("getLastBlockId", rpc_params![])
            .await
            .unwrap(),
        json!(9)
    );

    assert_eq!(
        client.status().await.unwrap(),
        SequencerStatus::Online {
            height: 9,
            is_our_turn: true
        }
    );
    assert_eq!(
        raw.request::<Value, _>("getSequencerStatus", rpc_params![])
            .await
            .unwrap(),
        json!({"state": "online", "height": 9, "isOurTurn": true})
    );

    assert_eq!(
        client.fee_state().await.unwrap(),
        FeeStateQuote {
            height: 9,
            base_fee_exec: 8,
            base_fee_stor: 8,
            next_base_fee_exec_floor: 7,
            next_base_fee_exec_ceiling: 9,
            next_base_fee_stor_floor: 7,
            next_base_fee_stor_ceiling: 9,
            max_gas_exec: 30_000_000,
            max_gas_stor: 1_000_000,
        }
    );
    assert_eq!(
        raw.request::<Value, _>("getFeeState", rpc_params![])
            .await
            .unwrap(),
        json!({
            "height": 9,
            "base_fee_exec": 8,
            "base_fee_stor": 8,
            "next_base_fee_exec_floor": 7,
            "next_base_fee_exec_ceiling": 9,
            "next_base_fee_stor_floor": 7,
            "next_base_fee_stor_ceiling": 9,
            "max_gas_exec": 30_000_000,
            "max_gas_stor": 1_000_000,
        })
    );
    for method in [
        "checkHealth",
        "getChannelId",
        "getZoneId",
        "getLastBlockId",
        "getSequencerStatus",
        "getFeeState",
    ] {
        // No parameters at all.
        assert_eq!(last_params(&sequencer, method), Value::Null, "{method}");
    }

    sequencer.chain().healthy = false;
    assert_eq!(
        client.check_health().await.unwrap_err(),
        SequencerError::Refused {
            code: -32_603,
            message: "unhealthy".to_owned()
        }
    );
}

#[tokio::test]
async fn account_methods_have_the_v041_shapes() {
    let sequencer = FakeSequencer::start().await;
    let client = sequencer.client();
    let raw = raw(&sequencer);
    let account_id = AccountId::new([7; 32]);
    let mut account = Account::funded(1_000).with_actor_state(PROGRAM, vec![1, 2, 3].into());
    account.nonce = Nonce(5);
    sequencer.set_account(account_id, account.clone());
    let base58 = "US517G5965aydkZ46HS38QLi7UQiSojurfbQfKCELFx";
    assert_eq!(account_id.to_string(), base58);

    // An account id is a base58 string; an account that does not exist is null.
    assert_eq!(
        client.account(account_id).await.unwrap(),
        Some(account.clone())
    );
    assert_eq!(last_params(&sequencer, "getAccount"), json!([base58]));
    assert_eq!(client.account(AccountId::new([8; 32])).await.unwrap(), None);
    let wire: Value = raw
        .request("getAccount", rpc_params![base58])
        .await
        .unwrap();
    assert_eq!(wire, account_json());

    // An actor selects one program's state; the view carries the nonce and
    // only that state.
    let actor = Actor::new(account_id, PROGRAM);
    let view = client.account_view(actor).await.unwrap().unwrap();
    assert_eq!(view, account.project([PROGRAM]));
    assert_eq!(view.nonce, Nonce(5));
    assert_eq!(view.data.native_balance().unwrap(), 0);
    assert_eq!(
        last_params(&sequencer, "getAccountView"),
        json!([{"account_id": base58, "program_account_id": PROGRAM.to_string()}])
    );
    let wire: Value = raw
        .request(
            "getAccountView",
            rpc_params![json!({"account_id": base58, "program_account_id": PROGRAM.to_string()})],
        )
        .await
        .unwrap();
    assert_eq!(wire, account_view_json());

    // One array of account ids in, one nonce per id out, in order.
    assert_eq!(
        client
            .accounts_nonces(vec![account_id, AccountId::new([8; 32])])
            .await
            .unwrap(),
        vec![5, 0]
    );
    assert_eq!(
        last_params(&sequencer, "getAccountsNonces"),
        json!([[base58, AccountId::new([8; 32]).to_string()]])
    );
    let wire: Value = raw
        .request("getAccountsNonces", rpc_params![vec![base58]])
        .await
        .unwrap();
    assert_eq!(wire, nonces_json());
}

/// An account: its nonce as a number and each program's state as an array
/// of bytes under the program's base58 account id. The native balance is
/// the state under the native token program (32 zero bytes): 16 bytes,
/// little endian.
fn account_json() -> Value {
    json!({
        "nonce": 5,
        "data": {"actor_states": {
            "11111111111111111111111111111111":
                [232, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
            "GURgmxeLRJ1swjHDtQhQdTjguNB6EZDmxSdGM3GC6Hrt": [1, 2, 3],
        }},
    })
}

fn account_view_json() -> Value {
    json!({
        "nonce": 5,
        "data": {"actor_states": {
            "GURgmxeLRJ1swjHDtQhQdTjguNB6EZDmxSdGM3GC6Hrt": [1, 2, 3],
        }},
    })
}

fn nonces_json() -> Value {
    json!([5])
}

#[tokio::test]
#[allow(
    clippy::too_many_lines,
    reason = "one transaction is followed through every transaction method"
)]
async fn transaction_methods_have_the_v041_shapes() {
    let sequencer = FakeSequencer::start().await;
    let client = sequencer.client();
    let raw = raw(&sequencer);
    let transaction = LeeTransaction::Public(signed(
        native_transfer(account_of(21), account_of(22), 1, 0, None),
        21,
    ));
    let hash = transaction.hash();
    let hash_hex = hex::encode(hash.0);
    let base64 = serde_json::to_value(&transaction).unwrap();
    // A transaction is one base64 string of the tagged borsh: tag 0 is a
    // public transaction.
    {
        use base64::Engine as _;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(base64.as_str().unwrap())
            .unwrap();
        assert_eq!(bytes[0], 0);
        assert_eq!(
            &bytes[1..],
            transaction.as_public().unwrap().to_bytes().as_slice()
        );
    }

    // sendTransaction: one base64 string in, the 64-hex hash out.
    assert_eq!(
        client.send_transaction(transaction.clone()).await.unwrap(),
        hash
    );
    assert_eq!(last_params(&sequencer, "sendTransaction"), json!([base64]));
    assert_eq!(
        raw.request::<Value, _>("sendTransaction", rpc_params![base64.clone()])
            .await
            .unwrap(),
        json!(hash_hex)
    );

    // Admitted and not included: both lookups answer null.
    assert_eq!(client.transaction(hash).await.unwrap(), None);
    assert_eq!(client.transaction_receipt(hash).await.unwrap(), None);
    assert_eq!(last_params(&sequencer, "getTransaction"), json!([hash_hex]));
    assert_eq!(
        last_params(&sequencer, "getTransactionReceipt"),
        json!([hash_hex])
    );
    for method in ["getTransaction", "getTransactionReceipt"] {
        assert_eq!(
            raw.request::<Value, _>(method, rpc_params![hash_hex.clone()])
                .await
                .unwrap(),
            Value::Null
        );
    }
    assert_eq!(
        TransactionInclusion::read(&client, hash).await.unwrap(),
        TransactionInclusion::NotFound
    );

    // Included and reverted: [base64, block id], and a receipt whose
    // `success` is false.
    let block_id = sequencer.include(hash, false);
    assert_eq!(block_id, 2);
    assert_eq!(
        client.transaction(hash).await.unwrap(),
        Some((transaction.clone(), 2))
    );
    assert_eq!(
        client.transaction_receipt(hash).await.unwrap(),
        Some(receipt(false))
    );
    assert_eq!(
        raw.request::<Value, _>("getTransaction", rpc_params![hash_hex.clone()])
            .await
            .unwrap(),
        json!([base64, 2])
    );
    assert_eq!(
        raw.request::<Value, _>("getTransactionReceipt", rpc_params![hash_hex.clone()])
            .await
            .unwrap(),
        json!({
            "success": false,
            "fee": {
                "gas_exec": 100_000,
                "gas_stor": 400,
                "fee_base": 803_200,
                "tip": 0,
                "refund": 5_730_000,
            }
        })
    );
    assert_eq!(
        TransactionInclusion::read(&client, hash).await.unwrap(),
        TransactionInclusion::Reverted {
            block_id: 2,
            receipt: receipt(false)
        }
    );

    // getBlock: the block id in, one base64 string of the borsh block out;
    // null for a height without a block.
    let block = client.block(2).await.unwrap().unwrap();
    assert_eq!(last_params(&sequencer, "getBlock"), json!([2]));
    assert_eq!(block.header.block_id, 2);
    assert_eq!(block.header.timestamp, FIRST_BLOCK_TIMESTAMP_MS + 1_000);
    assert_eq!(block.transactions, vec![transaction.clone()]);
    assert_eq!(block.receipts, vec![receipt(false)]);
    assert_eq!(
        block.inclusion_of(hash),
        Some(TransactionInclusion::Reverted {
            block_id: 2,
            receipt: receipt(false)
        })
    );
    assert_eq!(block.inclusion_of(TransactionHash([9; 32])), None);
    assert_eq!(
        raw.request::<Value, _>("getBlock", rpc_params![2])
            .await
            .unwrap(),
        serde_json::to_value(&block).unwrap()
    );
    assert!(serde_json::to_value(&block).unwrap().is_string());
    assert_eq!(client.block(3).await.unwrap(), None);
    assert_eq!(
        raw.request::<Value, _>("getBlock", rpc_params![3])
            .await
            .unwrap(),
        Value::Null
    );

    // A refused send carries the sequencer's code and message.
    sequencer.fail_sends(Some((-32_602, "Nonces do not name exactly the signers")));
    let refused = client.send_transaction(transaction).await.unwrap_err();
    assert_eq!(
        refused,
        SequencerError::Refused {
            code: -32_602,
            message: "Nonces do not name exactly the signers".to_owned()
        }
    );
    assert_eq!(refused.send_failure(), SendFailure::Refused);
    // No server at all is a transport failure: admission unknown.
    let url = sequencer.url();
    drop(sequencer);
    let gone = lez_sidecar::sequencer_client::HttpSequencer::with_request_timeout(
        &url.parse().unwrap(),
        std::time::Duration::from_millis(500),
    )
    .unwrap();
    let error = gone.last_block_id().await.unwrap_err();
    assert!(matches!(error, SequencerError::Transport(_)), "{error:?}");
    assert_eq!(error.send_failure(), SendFailure::Ambiguous);
}
