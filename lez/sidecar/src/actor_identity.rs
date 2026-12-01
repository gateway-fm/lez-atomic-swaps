//! Local-only provisioning of a LEZ v0.4.0 public actor identity.
//!
//! An identity is one 32-byte account secret
//! (`lee::signature::PublicAccountSecret`). The account id is
//! `lee::signature::public_account_id(secret)`; the account's signing key
//! rotates with every nonce, so the identity record names the account and
//! its initial key state (the value a genesis `supply_account` action takes),
//! not one long-lived public key.

use std::{
    fs::{self, DirBuilder, File, OpenOptions, Permissions},
    io::{self, Write as _},
    os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _, PermissionsExt as _},
    path::Path,
};

use lee::signature::{PublicAccountSecret, initial_key, public_account_id};
use serde::Serialize;
use thiserror::Error;
use zeroize::Zeroizing;

/// Name of the owner-private key file: the account secret as 64 hex
/// characters and one newline (the format `KeyFileSigner` reads).
pub const PRIVATE_KEY_FILE_NAME: &str = "lez-signer.key";
/// Name of the owner-private public identity descriptor.
pub const IDENTITY_FILE_NAME: &str = "identity.json";

const SCHEMA: &str = "lez-v0.4-local-actor-identity";
const VERSION: u8 = 3;

/// Public output produced for a newly provisioned local LEZ actor.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct PublicActorIdentity {
    schema: &'static str,
    version: u8,
    account_id: String,
    account_id_hex: String,
    initial_key_state: String,
}

impl PublicActorIdentity {
    /// Returns the canonical base58 public account identifier.
    #[must_use]
    pub fn account_id(&self) -> &str {
        &self.account_id
    }

    /// Returns the account id as 64 lowercase hexadecimal characters.
    #[must_use]
    pub fn account_id_hex(&self) -> &str {
        &self.account_id_hex
    }

    /// Returns the account's initial signing key state: the 66 hexadecimal
    /// characters of its 33-byte encoding, as a genesis `supply_account`
    /// action names its recipient.
    #[must_use]
    pub fn initial_key_state(&self) -> &str {
        &self.initial_key_state
    }
}

/// Failure to provision a fresh local actor identity.
#[derive(Debug, Error)]
pub enum ActorIdentityProvisionError {
    /// The output path already exists and is never reused.
    #[error("refusing to reuse actor identity output")]
    OutputExists,
    /// The output directory could not be created privately.
    #[error("could not create owner-private actor identity directory")]
    CreateDirectory(#[source] io::Error),
    /// One of the no-clobber output files could not be created.
    #[error("could not create owner-private actor identity file")]
    CreateFile(#[source] io::Error),
    /// A generated identity could not be serialized.
    #[error("could not serialize public actor identity")]
    Serialize(#[source] serde_json::Error),
    /// A complete output could not be durably written.
    #[error("could not write owner-private actor identity")]
    Write(#[source] io::Error),
}

/// Creates a fresh account secret and writes it only to a new owner-private directory.
///
/// The secret is sourced through [`PublicAccountSecret::new_os_random`], never accepted
/// as input, and never included in the returned public identity.
///
/// # Errors
///
/// Returns an error if the output already exists or if its private files cannot be
/// created, serialized, written, and synchronized without reuse.
pub fn provision_local_actor_identity(
    output_directory: &Path,
) -> Result<PublicActorIdentity, ActorIdentityProvisionError> {
    create_output_directory(output_directory)?;

    let result = provision_in_new_directory(output_directory);
    if result.is_err() {
        let _ = fs::remove_file(output_directory.join(PRIVATE_KEY_FILE_NAME));
        let _ = fs::remove_file(output_directory.join(IDENTITY_FILE_NAME));
        let _ = fs::remove_dir(output_directory);
    }
    result
}

fn create_output_directory(path: &Path) -> Result<(), ActorIdentityProvisionError> {
    let mut builder = DirBuilder::new();
    builder.mode(0o700);
    match builder.create(path) {
        Ok(()) => {
            fs::set_permissions(path, Permissions::from_mode(0o700))
                .map_err(ActorIdentityProvisionError::CreateDirectory)?;
            Ok(())
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            Err(ActorIdentityProvisionError::OutputExists)
        }
        Err(error) => Err(ActorIdentityProvisionError::CreateDirectory(error)),
    }
}

fn provision_in_new_directory(
    output_directory: &Path,
) -> Result<PublicActorIdentity, ActorIdentityProvisionError> {
    let mut private_file =
        create_owner_private_file(&output_directory.join(PRIVATE_KEY_FILE_NAME))?;
    let mut identity_file = create_owner_private_file(&output_directory.join(IDENTITY_FILE_NAME))?;

    let secret = PublicAccountSecret::new_os_random();
    let account_id = public_account_id(&secret);
    let identity = PublicActorIdentity {
        schema: SCHEMA,
        version: VERSION,
        account_id: account_id.to_string(),
        account_id_hex: hex::encode(account_id.into_value()),
        initial_key_state: initial_key(&secret).to_string(),
    };

    let mut private_encoded = Zeroizing::new(hex::encode(secret.value()));
    private_encoded.push('\n');
    private_file
        .write_all(private_encoded.as_bytes())
        .and_then(|()| private_file.sync_all())
        .map_err(ActorIdentityProvisionError::Write)?;

    let mut public_encoded =
        serde_json::to_vec(&identity).map_err(ActorIdentityProvisionError::Serialize)?;
    public_encoded.push(b'\n');
    identity_file
        .write_all(&public_encoded)
        .and_then(|()| identity_file.sync_all())
        .map_err(ActorIdentityProvisionError::Write)?;

    File::open(output_directory)
        .and_then(|directory| directory.sync_all())
        .map_err(ActorIdentityProvisionError::Write)?;

    Ok(identity)
}

fn create_owner_private_file(path: &Path) -> Result<File, ActorIdentityProvisionError> {
    let file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(ActorIdentityProvisionError::CreateFile)?;
    file.set_permissions(Permissions::from_mode(0o600))
        .map_err(ActorIdentityProvisionError::CreateFile)?;
    Ok(file)
}
