//! `lez-genesis-identity`: what the devnet's genesis needs to know about a LEZ
//! v0.4.0 public account, from the account's 32-byte secret.
//!
//! ```text
//! lez-genesis-identity --secret-file <file>      print the identity of the secret in <file>
//! lez-genesis-identity --mint <directory>        make a new secret and write its identity
//! ```
//!
//! The secret file holds the 64 hex digits of the secret (what the LEZ wallet
//! takes as `wallet account import public --secret`). The identity is one JSON
//! object on stdout:
//!
//! ```json
//! {"account_id":"<base58>","account_id_hex":"<64 hex>","initial_key":"<66 hex>"}
//! ```
//!
//! `initial_key` is the account's nonce-0 key state (`lee::signature::initial_key`),
//! the value a sequencer genesis `supply_account` action names as
//! `recipient.identified.key`; `account_id` is `lee::signature::public_account_id`.
//!
//! `--mint` writes `<directory>/lez-signer.key` (the secret, owner-only) and
//! `<directory>/identity.json` (the object above), and refuses a directory
//! that already holds either. The secret never appears on a command line or
//! in the output.

use std::{
    fs,
    io::Write as _,
    os::unix::fs::OpenOptionsExt as _,
    path::{Path, PathBuf},
    process::ExitCode,
};

use lee::signature::{PublicAccountSecret, initial_key, public_account_id};

const SECRET_FILE: &str = "lez-signer.key";
const IDENTITY_FILE: &str = "identity.json";

fn identity_json(secret: &PublicAccountSecret) -> String {
    let account = public_account_id(secret);
    let account_hex: String = account
        .value()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!(
        "{{\"account_id\":\"{account}\",\"account_id_hex\":\"{account_hex}\",\"initial_key\":\"{}\"}}",
        initial_key(secret)
    )
}

fn read_secret(path: &Path) -> Result<PublicAccountSecret, String> {
    let text =
        fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let text = text.trim();
    if text.len() != 64 {
        return Err(format!(
            "{} does not hold the 64 hex digits of a secret",
            path.display()
        ));
    }
    text.parse().map_err(|_e| {
        format!(
            "{} does not hold the 64 hex digits of a secret",
            path.display()
        )
    })
}

fn mint(directory: &Path) -> Result<String, String> {
    fs::create_dir_all(directory)
        .map_err(|e| format!("cannot create {}: {e}", directory.display()))?;
    let secret_path = directory.join(SECRET_FILE);
    let identity_path = directory.join(IDENTITY_FILE);
    if secret_path.exists() || identity_path.exists() {
        return Err(format!("{} already holds an identity", directory.display()));
    }
    let secret = PublicAccountSecret::new_os_random();
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&secret_path)
        .map_err(|e| format!("cannot create {}: {e}", secret_path.display()))?;
    writeln!(file, "{secret}")
        .map_err(|e| format!("cannot write {}: {e}", secret_path.display()))?;
    let identity = identity_json(&secret);
    fs::write(&identity_path, format!("{identity}\n"))
        .map_err(|e| format!("cannot write {}: {e}", identity_path.display()))?;
    Ok(identity)
}

fn run(args: &[String]) -> Result<String, String> {
    match args {
        [flag, path] if flag == "--secret-file" => {
            Ok(identity_json(&read_secret(&PathBuf::from(path))?))
        }
        [flag, directory] if flag == "--mint" => mint(&PathBuf::from(directory)),
        _ => {
            Err("usage: lez-genesis-identity --secret-file <file> | --mint <directory>".to_owned())
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match run(&args) {
        Ok(identity) => {
            println!("{identity}");
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("lez-genesis-identity: {message}");
            ExitCode::from(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// LEZ v0.4.1's own example (`examples/program_deployment/README.md`):
    /// `wallet account import public --secret 10a2…7c4d` prints this account.
    #[test]
    fn upstream_vector() {
        let secret: PublicAccountSecret =
            "10a26a9aec7d34b82364eeae45c5294dbb0a764b000b94eeb9b58511dc487c4d"
                .parse()
                .unwrap();
        let identity = identity_json(&secret);
        assert!(
            identity
                .starts_with("{\"account_id\":\"7VDm7YRPvimbZgCzuFqCGf6RwPsTV3XY5W9DzT71oain\","),
            "{identity}"
        );
        let key = initial_key(&secret).to_string();
        assert_eq!(key.len(), 66);
        assert!(
            key.starts_with("00"),
            "the initial key is a Schnorr key state: {key}"
        );
        assert!(
            identity.ends_with(&format!("\"initial_key\":\"{key}\"}}")),
            "{identity}"
        );
        // the id is the id of that initial key, as the genesis derives it
        assert_eq!(
            lee::AccountId::for_initial_key(&initial_key(&secret)).unwrap(),
            public_account_id(&secret)
        );
    }

    #[test]
    fn mint_writes_a_readable_identity_once() {
        let directory =
            std::env::temp_dir().join(format!("lez-genesis-identity-{}", std::process::id()));
        let _unused = fs::remove_dir_all(&directory);
        let minted = mint(&directory).unwrap();
        assert_eq!(
            identity_json(&read_secret(&directory.join(SECRET_FILE)).unwrap()),
            minted
        );
        assert_eq!(
            fs::read_to_string(directory.join(IDENTITY_FILE))
                .unwrap()
                .trim(),
            minted
        );
        assert!(
            mint(&directory).is_err(),
            "a second mint must not replace the secret"
        );
        fs::remove_dir_all(&directory).unwrap();
    }
}
