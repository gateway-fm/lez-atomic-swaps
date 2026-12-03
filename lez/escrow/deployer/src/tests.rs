use lee::signature::PublicAccountSecret;
use lee_core::program::ProgramHeader;
use program_loader_core::MAX_SEGMENT_DATA_LEN;

use super::*;

fn artifact() -> EscrowArtifact {
    EscrowArtifact::embedded().unwrap()
}

fn plan(payer: u8) -> DeploymentPlan {
    DeploymentPlan::new(&artifact(), PublicAccountSecret::new([payer; 32])).unwrap()
}

#[test]
fn the_embedded_guest_is_the_recorded_image_id() {
    let artifact = artifact();
    assert_eq!(artifact.image_id, LEZ_ESCROW_ID);
    assert_eq!(artifact.image_id_hex().len(), 64);
    assert_eq!(
        artifact.segment_count(),
        artifact.user_elf.len().div_ceil(MAX_SEGMENT_DATA_LEN)
    );
    // The loader stores the user ELF only; it must be what the binary holds.
    let decoded = risc0_binfmt::ProgramBinary::decode(artifact.binary).unwrap();
    assert_eq!(decoded.user_elf, artifact.user_elf.as_slice());
}

/// `key = value` of the deployment manifest, quotes stripped.
fn manifest_value(key: &str) -> &'static str {
    let manifest = include_str!("../../methods/guest/deployment-manifest.toml");
    let prefix = format!("{key} = ");
    let mut values = manifest
        .lines()
        .filter_map(|line| line.strip_prefix(prefix.as_str()));
    let value = values.next().expect("the manifest names the key");
    assert!(values.next().is_none(), "the manifest names {key} once");
    value.trim_matches('"')
}

#[test]
fn the_embedded_guest_is_the_deployment_manifests() {
    let artifact = artifact();
    let built = [
        ("binary_sha256", artifact.binary_sha256()),
        ("image_id", artifact.image_id_hex()),
        ("user_elf_bytes", artifact.user_elf.len().to_string()),
        ("segments", artifact.segment_count().to_string()),
    ];
    for (key, value) in built {
        assert_eq!(
            manifest_value(key),
            value,
            "deployment-manifest.toml {key} is not the embedded guest's (built: {key} = {value})"
        );
    }
}

#[test]
fn a_payer_deploys_one_guest_at_one_address() {
    assert_eq!(plan(1).program_account_id(), plan(1).program_account_id());
    assert_eq!(plan(1).segment_account_ids(), plan(1).segment_account_ids());
    assert_ne!(plan(1).program_account_id(), plan(2).program_account_id());

    let plan = plan(1);
    let mut accounts = plan.segment_account_ids();
    accounts.push(plan.program_account_id());
    accounts.push(plan.payer_account_id());
    let distinct: std::collections::BTreeSet<_> = accounts.iter().collect();
    assert_eq!(distinct.len(), accounts.len(), "an account is used twice");
}

#[test]
fn segments_are_written_tail_first_and_the_header_last_and_immutable() {
    let artifact = artifact();
    let plan = plan(1);
    let ids = plan.segment_account_ids();
    let steps = plan.steps();
    assert_eq!(steps.len(), ids.len() + 1);

    // Reassembling the steps in chain order gives the user ELF back.
    let mut bytes = Vec::new();
    for (index, id) in ids.iter().enumerate() {
        let step = steps.iter().find(|step| step.target == *id).unwrap();
        let LoaderMessage::WriteSegment {
            bytecode,
            next_segment,
        } = &step.message
        else {
            panic!("a segment account gets a segment");
        };
        assert_eq!(*next_segment, ids.get(index + 1).copied());
        bytes.extend_from_slice(bytecode);
    }
    assert_eq!(bytes, artifact.user_elf);

    // Each segment is written after the one it names.
    for (position, step) in steps.iter().enumerate() {
        if let LoaderMessage::WriteSegment {
            next_segment: Some(next),
            ..
        } = &step.message
        {
            let written_at = steps
                .iter()
                .position(|other| other.target == *next)
                .unwrap();
            assert!(written_at < position, "a segment precedes its successor");
        }
    }

    assert_eq!(
        steps.last().unwrap(),
        &LoaderStep {
            target: plan.program_account_id(),
            message: LoaderMessage::CreateHeader {
                first_segment: ids[0],
                immutable: true,
            },
        }
    );
}

#[test]
fn a_step_is_signed_by_its_target_and_paid_by_the_payer() {
    let plan = plan(1);
    let step = plan.steps().remove(0);
    let transaction = plan.transaction(&step, 7, &[3; 32]).unwrap();
    let message = transaction.message();

    assert_eq!(
        message.execution.root.to,
        Actor::new(step.target, PROGRAM_LOADER_ACCOUNT_ID)
    );
    assert_eq!(
        message.nonces,
        BTreeMap::from([(step.target, Nonce(0)), (plan.payer_account_id(), Nonce(7))])
    );
    let fee = message.fee.expect("a charged transaction");
    assert_eq!(fee.payer, plan.payer_account_id());
    assert_eq!(fee.gas_limit, LOADER_GAS_LIMIT);
    let bytes = u128::try_from(transaction.to_bytes().len()).unwrap();
    assert!(
        fee.max_fee >= (u128::from(fee.gas_limit) + bytes) * FEE_PRICE_CEILING,
        "the declared maximum does not cover the reserve at the price ceiling"
    );
    // Only the target carries authority; the payer signs for the fee alone.
    assert_eq!(
        message.public_context.actors,
        BTreeMap::from([(
            Actor::new(step.target, PROGRAM_LOADER_ACCOUNT_ID),
            Authority::Signer
        )])
    );
    assert_eq!(transaction.witness_set().entries().len(), 2);
}

fn header(image_id: ProgramId, immutable: bool) -> Vec<u8> {
    ProgramHeader {
        image_id,
        program_first_segment: AccountId::new([5; 32]),
        immutable,
    }
    .to_loader_actor_state()
}

#[test]
fn only_an_immutable_header_of_the_pinned_image_id_is_the_escrow() {
    let address = AccountId::new([9; 32]);
    let pinned = LEZ_ESCROW_ID;

    let verified = check_header(address, &header(pinned, true), &pinned).unwrap();
    assert_eq!(verified.program_account_id, address.to_string());
    assert_eq!(verified.program_account_id_hex, hex::encode([9_u8; 32]));
    assert_eq!(verified.image_id, image_id_hex(&pinned));
    assert!(verified.immutable);

    assert_eq!(
        check_header(address, &header(pinned, false), &pinned),
        Err(ProgramMismatch::Mutable)
    );
    let mut other = pinned;
    other[0] ^= 1;
    assert!(matches!(
        check_header(address, &header(other, true), &pinned),
        Err(ProgramMismatch::ImageId { .. })
    ));
    assert_eq!(
        check_header(address, &[], &pinned),
        Err(ProgramMismatch::NoHeader)
    );
    // A segment is not a header.
    let segment = ProgramSegment {
        bytecode: vec![1, 2, 3],
        next_segment: None,
    }
    .to_loader_actor_state();
    assert_eq!(
        check_header(address, &segment, &pinned),
        Err(ProgramMismatch::NoHeader)
    );
}

#[test]
fn the_image_id_hex_is_the_little_endian_word_bytes() {
    let id: ProgramId = [0x0403_0201, 0, 0, 0, 0, 0, 0, 0xff00_0000];
    let hex = image_id_hex(&id);
    assert!(hex.starts_with("01020304"));
    assert!(hex.ends_with("000000ff"));
}

#[test]
fn a_secret_file_holds_exactly_64_hex_digits() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("payer");
    std::fs::write(&path, format!("{}\n", "ab".repeat(32))).unwrap();
    assert_eq!(read_secret_file(&path).unwrap().value(), &[0xab; 32]);
    for bad in ["", "ab", &"ab".repeat(33), &"zz".repeat(32)] {
        std::fs::write(&path, bad).unwrap();
        assert!(read_secret_file(&path).is_err(), "{bad:?}");
    }
}
