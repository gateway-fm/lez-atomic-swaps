//! The LEZ v0.4.1 account an aggregate BIP-340 key signs for: the public
//! account whose nonce-0 key is that x-only key
//! (`lez_escrow::witnessed_account_id`), the account a witnessed claim and the
//! XMR claim and refund are signed and paid from. A role account is derived
//! from its account secret instead (`lez-local-actor-identity`).

use std::{
    error::Error,
    ffi::OsString,
    fmt::{self, Display, Formatter},
    process::ExitCode,
};

use lee::PublicKey;
use lez_escrow::witnessed_account_id;
use serde::Serialize;

const SCHEMA: &str = "lez-v0.4-witnessed-account-id";
const VERSION: u8 = 1;

#[derive(Debug, PartialEq, Eq)]
enum CliError {
    Usage,
    NonCanonicalPublicKey,
    ZeroPublicKey,
    InvalidPublicKey,
    Serialization,
}

impl Display for CliError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::Usage => formatter.write_str(
                "expected exactly one canonical lowercase 32-byte x-only public-key argument",
            ),
            Self::NonCanonicalPublicKey => formatter
                .write_str("public key must be exactly 64 lowercase hexadecimal characters"),
            Self::ZeroPublicKey => formatter.write_str("the all-zero public key is forbidden"),
            Self::InvalidPublicKey => formatter.write_str("invalid x-only BIP-340 public key"),
            Self::Serialization => formatter.write_str("could not serialize public result"),
        }
    }
}

impl Error for CliError {}

#[derive(Debug, PartialEq, Eq, Serialize)]
struct PublicAccountMapping {
    schema: &'static str,
    version: u8,
    x_only_public_key: String,
    account_id: String,
}

fn parse_argument(mut arguments: impl Iterator<Item = OsString>) -> Result<String, CliError> {
    let argument = arguments.next().ok_or(CliError::Usage)?;
    if arguments.next().is_some() {
        return Err(CliError::Usage);
    }
    argument
        .into_string()
        .map_err(|_| CliError::NonCanonicalPublicKey)
}

fn derive_mapping(input: &str) -> Result<PublicAccountMapping, CliError> {
    if input.len() != 64
        || !input
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    {
        return Err(CliError::NonCanonicalPublicKey);
    }

    let mut key_bytes = [0_u8; 32];
    hex::decode_to_slice(input, &mut key_bytes).map_err(|_| CliError::NonCanonicalPublicKey)?;
    if key_bytes == [0; 32] {
        return Err(CliError::ZeroPublicKey);
    }

    // A key that is not on the curve never signs: its account could be paid
    // but never spend.
    PublicKey::try_new(key_bytes).map_err(|_| CliError::InvalidPublicKey)?;
    let account_id = witnessed_account_id(&key_bytes);

    Ok(PublicAccountMapping {
        schema: SCHEMA,
        version: VERSION,
        x_only_public_key: input.to_owned(),
        account_id: hex::encode(account_id.into_value()),
    })
}

fn execute(arguments: impl IntoIterator<Item = OsString>) -> Result<String, CliError> {
    let input = parse_argument(arguments.into_iter())?;
    let mapping = derive_mapping(&input)?;
    serde_json::to_string(&mapping).map_err(|_| CliError::Serialization)
}

fn main() -> ExitCode {
    match execute(std::env::args_os().skip(1)) {
        Ok(output) => {
            println!("{output}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GENERATOR_X: &str = "79be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798";
    const GENERATOR_ACCOUNT: [u8; 32] = [
        0x2e, 0xb4, 0x0a, 0x09, 0x2c, 0x08, 0x55, 0x64, 0xb4, 0x53, 0x4f, 0x20, 0xad, 0xfd, 0xc2,
        0xe1, 0xb4, 0x2e, 0x2b, 0x8e, 0x92, 0xa2, 0xe8, 0xe0, 0x95, 0x5c, 0x6a, 0xed, 0x23, 0x0e,
        0x00, 0x8a,
    ];
    const INVALID_X: &str = "eefdea4cdb677750a420fee807eacf21eb9898ae79b9768766e4faa04a2d4a34";

    #[test]
    fn emits_one_canonical_public_json_object() {
        let output = execute([OsString::from(GENERATOR_X)]).unwrap();

        assert_eq!(output.lines().count(), 1);
        assert_eq!(
            output,
            concat!(
                r#"{"schema":"lez-v0.4-witnessed-account-id","version":1,"#,
                r#""x_only_public_key":"79be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798","#,
                r#""account_id":"2eb40a092c085564b4534f20adfdc2e1b42e2b8e92a2e8e0955c6aed230e008a"}"#
            )
        );
    }

    /// The account of the generator's x-only key is the one the escrow
    /// derives for an aggregate key and the one the key's nonce-0 key state
    /// gives under LEZ v0.4.1, not the v0.2 hash of the public key
    /// (`af31cf25..`).
    #[test]
    fn the_account_is_the_escrows_witnessed_account() {
        let mut key = [0_u8; 32];
        hex::decode_to_slice(GENERATOR_X, &mut key).unwrap();
        assert_eq!(witnessed_account_id(&key).into_value(), GENERATOR_ACCOUNT);
        assert_eq!(
            lee::AccountId::for_initial_key(&lez_escrow::witnessed_key_state(&key)),
            Some(lee::AccountId::new(GENERATOR_ACCOUNT))
        );
        assert_ne!(
            hex::encode(GENERATOR_ACCOUNT),
            "af31cf2514f1ffb48b310d21703897d0accb8fb77ca0c98742f901881165a26e"
        );
    }

    #[test]
    fn rejects_noncanonical_and_invalid_public_keys() {
        assert_eq!(derive_mapping("00"), Err(CliError::NonCanonicalPublicKey));
        assert_eq!(
            derive_mapping(&GENERATOR_X.to_uppercase()),
            Err(CliError::NonCanonicalPublicKey)
        );
        assert_eq!(
            derive_mapping(&"0".repeat(64)),
            Err(CliError::ZeroPublicKey)
        );
        assert_eq!(derive_mapping(INVALID_X), Err(CliError::InvalidPublicKey));
    }

    #[test]
    fn accepts_exactly_one_argument() {
        assert_eq!(execute([]), Err(CliError::Usage));
        assert_eq!(
            execute([OsString::from(GENERATOR_X), OsString::from(GENERATOR_X)]),
            Err(CliError::Usage)
        );
    }
}
