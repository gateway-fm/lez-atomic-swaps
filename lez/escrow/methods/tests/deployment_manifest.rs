//! The built guest is the one `guest/deployment-manifest.toml` pins.

use lez_escrow_methods::{LEZ_ESCROW_ELF, LEZ_ESCROW_ID};
use sha2::{Digest as _, Sha256};

const MANIFEST: &str = include_str!("../guest/deployment-manifest.toml");

fn value(key: &str) -> &'static str {
    MANIFEST
        .lines()
        .map(str::trim)
        .find_map(|line| {
            let (name, value) = line.split_once('=')?;
            (name.trim() == key).then(|| value.trim().trim_matches('"'))
        })
        .unwrap_or_else(|| panic!("deployment-manifest.toml has no {key}"))
}

fn hex(bytes: impl IntoIterator<Item = u8>) -> String {
    bytes
        .into_iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[test]
fn the_built_guest_is_the_pinned_program() {
    assert_eq!(
        hex(LEZ_ESCROW_ID.iter().flat_map(|word| word.to_le_bytes())),
        value("image_id"),
        "the guest changed: its ImageID is not the pinned one"
    );
    assert_eq!(
        hex(Sha256::digest(LEZ_ESCROW_ELF)),
        value("binary_sha256"),
        "the program binary is not the pinned file"
    );
}

#[test]
fn the_manifest_states_the_programs_surface() {
    assert_eq!(
        value("state_version"),
        lez_escrow::ESCROW_STATE_VERSION.to_string()
    );
    // The last variant's borsh tag is the message count minus one.
    let last =
        borsh::to_vec(&lez_escrow::Message::PunishNativeXmr { swap_id: [0; 32] }).unwrap()[0];
    assert_eq!(value("message_count"), (u32::from(last) + 1).to_string());
    assert_eq!(value("lez_tag"), "v0.4.0");
    assert_eq!(value("risc0_version"), "3.1.0");
}
