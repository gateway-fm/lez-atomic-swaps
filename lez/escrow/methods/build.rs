use std::collections::HashMap;
use std::path::{Path, PathBuf};

const RISC0_GUEST_BUILDER_TAG: &str =
    "r0.1.94.1@sha256:c2f63fdd720337c0727e05c5e1733083baba04c00a864a89b0e3f4f8d92617be";
const GUEST_PACKAGE: &str = "lez-escrow-guest";
const GUEST_BINARY: &str = "lez_escrow";
const RISC0_TARGET_TRIPLE: &str = "riscv32im-risc0-zkvm-elf";

fn main() {
    if let Ok(overridden) = std::env::var("RISC0_DOCKER_CONTAINER_TAG") {
        assert_eq!(
            overridden, RISC0_GUEST_BUILDER_TAG,
            "RISC0_DOCKER_CONTAINER_TAG must not select a different on-chain program",
        );
    }

    println!("cargo:rerun-if-env-changed=LEZ_ESCROW_PREBUILT_GUEST_ELF");
    if let Ok(prebuilt) = std::env::var("LEZ_ESCROW_PREBUILT_GUEST_ELF") {
        embed_prebuilt(Path::new(&prebuilt));
        return;
    }

    // The Docker context is `lez/escrow`: the guest and the program crate it
    // depends on by path.
    let docker = risc0_build::DockerOptionsBuilder::default()
        .root_dir("..")
        .docker_container_tag(RISC0_GUEST_BUILDER_TAG)
        .build()
        .expect("valid canonical Risc0 Docker options");
    let guest = risc0_build::GuestOptionsBuilder::default()
        .use_docker(docker)
        .build()
        .expect("valid canonical Risc0 guest options");
    let mut guests = HashMap::new();
    guests.insert(GUEST_PACKAGE, guest);
    risc0_build::embed_methods_with_options(guests);
}

/// Embeds a guest program binary built elsewhere by the same digest-pinned
/// builder image.
///
/// That image exists only for amd64: an x86-64 job builds the guest with it
/// natively, and an arm64 job that builds this crate and the deployer takes
/// the file instead of running the image under emulation. The ImageID
/// computed from the file must be the one pinned in
/// `guest/deployment-manifest.toml`, the file is placed where risc0-build
/// would have written it, and the generated constants are the ones risc0-build
/// generates.
fn embed_prebuilt(binary_path: &Path) {
    println!("cargo:rerun-if-changed={}", binary_path.display());
    println!("cargo:rerun-if-changed=guest/deployment-manifest.toml");
    let binary = std::fs::read(binary_path).expect("readable prebuilt guest program binary");
    assert!(!binary.is_empty(), "prebuilt guest program binary is empty");

    let crate_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let manifest = std::fs::read_to_string(crate_dir.join("guest/deployment-manifest.toml"))
        .expect("readable deployment manifest");
    let expected_id = manifest_string(&manifest, "image_id");

    let digest = risc0_binfmt::ProgramBinary::decode(&binary)
        .expect("a RISC Zero program binary")
        .compute_image_id()
        .expect("a computable ImageID");
    let words: [u32; 8] = *digest.as_words().first_chunk().expect("eight words");
    let image_id: String = digest
        .as_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    assert_eq!(
        image_id, expected_id,
        "the prebuilt guest is not the pinned on-chain program"
    );

    let path = guest_output_dir()
        .join(GUEST_PACKAGE)
        .join(RISC0_TARGET_TRIPLE)
        .join("docker")
        .join(format!("{GUEST_BINARY}.bin"));
    std::fs::create_dir_all(path.parent().expect("guest output directory"))
        .expect("guest output directory");
    std::fs::write(&path, &binary).expect("writable guest output");
    let path = path.to_str().expect("utf-8 guest output path");
    assert!(!path.contains('#'), "method path cannot include #: {path}");

    let upper = GUEST_BINARY.to_uppercase();
    let methods = format!(
        "pub const {upper}_ELF: &[u8] = include_bytes!({path:?});\n\
         pub const {upper}_PATH: &str = {path:?};\n\
         pub const {upper}_ID: [u32; 8] = {words:?};\n"
    );
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    std::fs::write(out_dir.join("methods.rs"), methods).expect("writable methods.rs");
}

/// `riscv-guest/<this crate>` under the cargo target directory, as
/// risc0-build resolves it.
fn guest_output_dir() -> PathBuf {
    let package = std::env::var("CARGO_PKG_NAME").expect("CARGO_PKG_NAME");
    if let Some(target_dir) = std::env::var_os("CARGO_TARGET_DIR")
        .map(PathBuf::from)
        .filter(|target_dir| target_dir.is_absolute())
    {
        return target_dir.join("riscv-guest").join(package);
    }
    let mut dir = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
    loop {
        let is_target = dir.join(".rustc_info.json").exists()
            || dir.join("CACHEDIR.TAG").exists()
            || (dir.file_name().is_some_and(|name| name == "target")
                && dir
                    .parent()
                    .is_some_and(|parent| parent.join("Cargo.toml").exists()));
        if is_target {
            return dir.join("riscv-guest").join(package);
        }
        assert!(dir.pop(), "cannot find the cargo target directory");
    }
}

/// `key = "value"` from the manifest.
fn manifest_string(manifest: &str, key: &str) -> String {
    let line = manifest
        .lines()
        .map(str::trim)
        .find(|line| line.starts_with(key) && line[key.len()..].trim_start().starts_with('='))
        .unwrap_or_else(|| panic!("deployment-manifest.toml has no {key}"));
    let value = line.split_once('=').expect("key = value").1.trim();
    value.trim_matches('"').to_owned()
}
