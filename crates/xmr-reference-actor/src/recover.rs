//! An operator's recovery of a swap's Monero without the adaptor journal
//! (`xmr-reference-actor recover-monero`).
//!
//! The shared spend key is rebuilt from what a role root keeps (its Monero
//! share and the shared view key), Stage A, Stage B and the public LEZ
//! signature that reveals the other share: the Maker's tag-15 claim
//! signature for the Taker (with the claim partial tag 14 published), the
//! Taker's tag-16 refund signature for the Maker. That is the SDK's
//! `XmrActivatedAgreementV1::recover_claim_spend_key` and
//! `recover_refund_spend_key`; no adaptor journal is read. With the role's
//! monerod and wallet-rpc the tool then reconciles the shared output on the
//! chain by its key image (`status`), and sweeps it to the role wallet only
//! when it is proven unspent with nothing in the pool (`sweep`). No private
//! key is ever printed.

use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context as _, Result, bail, ensure};
use clap::ValueEnum;
use lez_adaptor_role_runner::{ValidatedSession, read_final_signature_packet_bytes};
use lez_xmr_monero_adapter::{
    LoopbackRpcEndpoint, MoneroChainIdentityAttestor, MoneroRegtestMining,
    MoneroRegtestWalletEffects, MoneroWalletRpcLock, SharedSweepReconciliation,
    SubmittedMoneroSweep,
};
use lez_xmr_swap_sdk::{
    CrossCurveScalar, MAX_XMR_ACTIVATION_WIRE_BYTES, MAX_XMR_AGREEMENT_WIRE_BYTES,
    MoneroPrivateViewKey, ReconstructedMoneroSpendKey, XmrActivatedAgreementV1, XmrAgreementV1,
};
use serde_json::json;
use sha2::{Digest as _, Sha256};
use zeroize::Zeroizing;

use crate::{
    ActorRole, VIEW_KEY_FILE, XMR_SHARE_FILE, XMR_STAGE_A_FILE, XMR_STAGE_B_FILE,
    agreement_monero_identity, agreement_monero_network, agreement_restore_height,
    open_private_directory, read_private_manifest_at, read_secret_hex_at,
};

/// How long the tool waits for the role's wallet-rpc lock.
const WALLET_LOCK_WAIT: Duration = Duration::from_mins(1);
const MAX_LOGIN_BYTES: u64 = 256;
const MAX_PACKET_BYTES: usize = 4 * 1024;

/// What `recover-monero` does.
#[derive(Clone, Copy, Debug, Eq, PartialEq, ValueEnum)]
pub enum RecoverMoneroMode {
    /// Rebuild the spend key and check it opens the shared address; no RPC.
    Key,
    /// Also reconcile the shared output on the chain; sends nothing.
    Status,
    /// Reconcile, and sweep to the role wallet only if the output is proven
    /// unspent with nothing in the pool.
    Sweep,
}

/// The role's monerod and wallet-rpc, for `status` and `sweep`.
#[derive(Clone, Debug)]
pub struct RecoverMoneroRpc {
    pub monerod_url: String,
    pub monerod_login_file: PathBuf,
    pub wallet_rpc_url: String,
    pub wallet_rpc_login_file: PathBuf,
    pub role_wallet: String,
    pub role_wallet_password_file: Option<PathBuf>,
    pub wallet_name: String,
    pub wallet_password_file: Option<PathBuf>,
    pub restore_height: Option<u64>,
    pub wallet_lock_file: Option<PathBuf>,
}

/// One `recover-monero` invocation.
#[derive(Clone, Debug)]
pub struct RecoverMoneroRequest {
    pub role: ActorRole,
    pub private_root: PathBuf,
    pub agreement_stage_a: Option<PathBuf>,
    pub activation_stage_b: Option<PathBuf>,
    pub lez_signature: Option<String>,
    pub lez_signature_packet: Option<PathBuf>,
    pub published_claim_partial: Option<String>,
    pub mode: RecoverMoneroMode,
    pub rpc: Option<RecoverMoneroRpc>,
}

/// The password of the Taker Node's claim wallet files
/// (`xmr-<swap>-claim-<attempt>`), derived from the Taker's own share, which
/// the Maker never learns. The Taker Node and this tool derive it the same
/// way, so the tool opens the wallet files the Node made.
#[must_use]
pub fn xmr_taker_claim_wallet_password(share: &[u8; 32]) -> Zeroizing<String> {
    let digest = Sha256::new()
        .chain_update(b"lez-xmr-taker-claim-wallet-password/v1\0")
        .chain_update(share)
        .finalize();
    Zeroizing::new(hex::encode(digest))
}

/// What the retained files give: the agreement, its activation, the view key
/// and the share.
pub(crate) struct RetainedSwap {
    pub(crate) agreement: XmrAgreementV1,
    pub(crate) activation: XmrActivatedAgreementV1,
    view: Zeroizing<[u8; 32]>,
    share: Zeroizing<[u8; 32]>,
}

impl RetainedSwap {
    /// Reads the role root's share and view key and the two stages; nothing
    /// else, and never the adaptor journal.
    pub(crate) fn open(
        role: ActorRole,
        private_root: &Path,
        stage_a: Option<&Path>,
        stage_b: Option<&Path>,
    ) -> Result<Self> {
        let root = open_private_directory(private_root, "private role root")?;
        ensure!(
            read_private_manifest_at(&root)?.role() == role,
            "the private role root is not the {role:?}'s"
        );
        let view = read_secret_hex_at(&root, VIEW_KEY_FILE, "Monero view key")?;
        let share = read_secret_hex_at(&root, XMR_SHARE_FILE, "Monero share")?;
        let read = |path: Option<&Path>, name: &str, max: usize, label: &str| -> Result<Vec<u8>> {
            let path = path.map_or_else(|| private_root.join(name), Path::to_path_buf);
            let bytes =
                fs::read(&path).with_context(|| format!("read {label} {}", path.display()))?;
            ensure!(bytes.len() <= max, "{label} is oversized");
            Ok(bytes)
        };
        let agreement = XmrAgreementV1::from_wire(&read(
            stage_a,
            XMR_STAGE_A_FILE,
            MAX_XMR_AGREEMENT_WIRE_BYTES,
            "Stage A",
        )?)
        .context("Stage A is invalid")?;
        let activation = XmrActivatedAgreementV1::from_wire(
            &agreement,
            &read(
                stage_b,
                XMR_STAGE_B_FILE,
                MAX_XMR_ACTIVATION_WIRE_BYTES,
                "Stage B",
            )?,
            &MoneroPrivateViewKey::from_monero_little_endian(*view)
                .context("the Monero view key is invalid")?,
        )
        .context("Stage B is invalid or not this view key's")?;
        Ok(Self {
            agreement,
            activation,
            view,
            share,
        })
    }

    fn view_key(&self) -> Result<MoneroPrivateViewKey> {
        MoneroPrivateViewKey::from_monero_little_endian(*self.view)
            .context("the Monero view key is invalid")
    }

    /// The shared spend key: the Taker's after the Maker's claim (its tag-15
    /// `signature` and the claim `partial` tag 14 published), the Maker's
    /// after the Taker's refund (its tag-16 `signature`).
    pub(crate) fn spend_key(
        &self,
        role: ActorRole,
        signature: [u8; 64],
        partial: Option<[u8; 32]>,
    ) -> Result<ReconstructedMoneroSpendKey> {
        let share = CrossCurveScalar::from_monero_little_endian(*self.share)
            .context("the Monero share is invalid")?;
        match role {
            ActorRole::Taker => self
                .activation
                .recover_claim_spend_key(
                    &self.agreement,
                    share,
                    partial.context(
                        "the Taker's key needs --published-claim-partial (tag 14's partial)",
                    )?,
                    signature,
                )
                .context(
                    "the tag-15 signature and the published partial do not open the shared address",
                ),
            ActorRole::Maker => {
                ensure!(
                    partial.is_none(),
                    "the Maker's key needs no claim partial: only the Taker's tag-16 signature"
                );
                self.activation
                    .recover_refund_spend_key(&self.agreement, share, signature)
                    .context("the tag-16 signature does not open the shared address")
            }
        }
    }
}

fn hex_array<const N: usize>(text: &str, label: &str) -> Result<[u8; N]> {
    let mut bytes = [0_u8; N];
    hex::decode_to_slice(text.trim(), &mut bytes)
        .with_context(|| format!("{label} is not {N} bytes of hex"))?;
    Ok(bytes)
}

fn endpoint(url: &str, login_file: &Path, label: &str) -> Result<LoopbackRpcEndpoint> {
    let login = read_login(login_file, label)?;
    let (user, password) = login
        .split_once(':')
        .with_context(|| format!("the {label} login is not user:password"))?;
    LoopbackRpcEndpoint::new(url, user, password)
        .with_context(|| format!("the {label} endpoint is invalid"))
}

/// Reads an operator-named login or password file. A path with a `..`
/// component is refused; the rest is canonicalised and must name a regular
/// file, so a directory, a device or a FIFO is refused before anything is
/// read from it.
fn read_login(path: &Path, label: &str) -> Result<Zeroizing<String>> {
    ensure!(
        !path
            .components()
            .any(|component| component == std::path::Component::ParentDir),
        "the {label} file {} has a `..` component",
        path.display()
    );
    let path = fs::canonicalize(path)
        .with_context(|| format!("resolve the {label} file {}", path.display()))?;
    let metadata = fs::metadata(&path)
        .with_context(|| format!("inspect the {label} file {}", path.display()))?;
    ensure!(
        metadata.is_file(),
        "the {label} file {} is not a regular file",
        path.display()
    );
    let bytes = Zeroizing::new(
        fs::read(&path).with_context(|| format!("read the {label} file {}", path.display()))?,
    );
    ensure!(
        u64::try_from(bytes.len()).unwrap_or(u64::MAX) <= MAX_LOGIN_BYTES,
        "the {label} file is oversized"
    );
    let text = std::str::from_utf8(&bytes).with_context(|| format!("the {label} is not text"))?;
    Ok(Zeroizing::new(
        text.trim_end_matches(['\n', '\r']).to_owned(),
    ))
}

/// Runs `recover-monero` and prints its secret-free report.
///
/// # Errors
///
/// Fails when a retained file is missing or not this swap's, the signature
/// (or the partial) does not open the shared address, or an RPC fails.
pub fn recover_monero(request: &RecoverMoneroRequest) -> Result<()> {
    let report = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("start the runtime")?
        .block_on(recover_monero_report(request))?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}

/// The report `recover-monero` prints.
///
/// # Errors
///
/// As [`recover_monero`].
pub async fn recover_monero_report(request: &RecoverMoneroRequest) -> Result<serde_json::Value> {
    let retained = RetainedSwap::open(
        request.role,
        &request.private_root,
        request.agreement_stage_a.as_deref(),
        request.activation_stage_b.as_deref(),
    )?;
    let signature = match (&request.lez_signature, &request.lez_signature_packet) {
        (Some(text), None) => hex_array::<64>(text, "--lez-signature")?,
        (None, Some(packet)) => {
            let agreement = &retained.agreement;
            let descriptor = match request.role {
                ActorRole::Taker => agreement.claim_session_descriptor(),
                ActorRole::Maker => agreement.refund_session_descriptor(),
            };
            let session = ValidatedSession::from_untweaked_context(
                descriptor.context().context("the session descriptor")?,
            )
            .context("the session")?;
            let bytes = fs::read(packet)
                .with_context(|| format!("read the signature packet {}", packet.display()))?;
            ensure!(
                bytes.len() <= MAX_PACKET_BYTES,
                "the signature packet is oversized"
            );
            read_final_signature_packet_bytes(&bytes, &session)
                .context("the signature packet is not this swap's")?
        }
        _ => bail!("give exactly one of --lez-signature and --lez-signature-packet"),
    };
    let partial = request
        .published_claim_partial
        .as_deref()
        .map(|text| hex_array::<32>(text, "--published-claim-partial"))
        .transpose()?;
    let key = retained.spend_key(request.role, signature, partial)?;
    let agreement = &retained.agreement;
    let mut report = json!({
        "role": format!("{:?}", request.role).to_lowercase(),
        "swap_id": hex::encode(agreement.body().swap_id()),
        "shared_address": agreement.shared_address().address_string(),
        "public_spend_key": hex::encode(key.public_key()),
        "key_opens_shared_address":
            key.public_key() == agreement.shared_address().public_spend_key(),
        "adaptor_journal_read": false,
    });
    if request.mode == RecoverMoneroMode::Key {
        return Ok(report);
    }
    let rpc = request
        .rpc
        .as_ref()
        .context("status and sweep need the role's monerod and wallet-rpc")?;
    report["monero"] =
        reconcile_and_sweep(request, rpc, &retained, key, signature, partial).await?;
    Ok(report)
}

/// The password of the wallet the sweep restores: the file's when given,
/// otherwise the Taker's claim wallet password derived from its share; the
/// Maker's has no such default.
fn sweep_wallet_password(
    rpc: &RecoverMoneroRpc,
    role: ActorRole,
    retained: &RetainedSwap,
) -> Result<Zeroizing<String>> {
    match (&rpc.wallet_password_file, role) {
        (Some(path), _) => read_login(path, "wallet password"),
        (None, ActorRole::Taker) => Ok(xmr_taker_claim_wallet_password(&retained.share)),
        (None, ActorRole::Maker) => {
            bail!("the Maker's sweep wallet needs --wallet-password-file")
        }
    }
}

fn sweep_report(state: &str, sweep: &SubmittedMoneroSweep) -> serde_json::Value {
    json!({
        "state": state,
        "transaction_id": hex::encode(sweep.transaction_id().0),
        "received_piconero": sweep.received_amount_piconero(),
        "fee_piconero": sweep.fee_piconero(),
    })
}

async fn reconcile_and_sweep(
    request: &RecoverMoneroRequest,
    rpc: &RecoverMoneroRpc,
    retained: &RetainedSwap,
    key: ReconstructedMoneroSpendKey,
    signature: [u8; 64],
    partial: Option<[u8; 32]>,
) -> Result<serde_json::Value> {
    let agreement = &retained.agreement;
    let daemon = endpoint(&rpc.monerod_url, &rpc.monerod_login_file, "monerod login")?;
    let wallet = endpoint(
        &rpc.wallet_rpc_url,
        &rpc.wallet_rpc_login_file,
        "wallet-rpc login",
    )?;
    let network = agreement_monero_network(agreement);
    let attestor = MoneroChainIdentityAttestor::new(network, &daemon)?;
    attestor
        .verify_daemon_current()
        .await
        .context("the role's Monero daemon")?;
    let restore_height = match rpc.restore_height {
        Some(height) => height,
        None => agreement_restore_height(agreement, &attestor).await?,
    };
    let wallet_password = sweep_wallet_password(rpc, request.role, retained)?;
    let role_password = rpc
        .role_wallet_password_file
        .as_deref()
        .map(|path| read_login(path, "role wallet password"))
        .transpose()?
        .unwrap_or_default();
    let _lock = rpc
        .wallet_lock_file
        .as_deref()
        .map(|path| MoneroWalletRpcLock::acquire_within(path, WALLET_LOCK_WAIT))
        .transpose()
        .context("lock the role's wallet-rpc")?;
    let effects = MoneroRegtestWalletEffects::new(&daemon, &wallet)?
        .with_role_wallet(rpc.role_wallet.clone(), role_password.to_string())?;
    let destination = effects.primary_standard_address().await?;
    ensure!(
        network.admits_address(&destination),
        "the role wallet's address is not on the swap's Monero network"
    );
    let amount = agreement.body().monero().amount_piconero();
    let reconciled = effects
        .reconcile_shared_sweep(
            agreement.shared_address(),
            key,
            retained.view_key()?,
            rpc.wallet_name.clone(),
            wallet_password.to_string(),
            restore_height,
            amount,
        )
        .await;
    let outcome = match reconciled {
        Ok(SharedSweepReconciliation::Unspent) if request.mode == RecoverMoneroMode::Sweep => {
            let swept = effects
                .restore_shared_and_sweep_once(
                    agreement.shared_address(),
                    retained.spend_key(request.role, signature, partial)?,
                    retained.view_key()?,
                    rpc.wallet_name.clone(),
                    wallet_password.to_string(),
                    restore_height,
                    amount,
                    destination,
                )
                .await;
            match swept {
                Ok(sweep) => {
                    // Regtest only: nothing else mines there.
                    if let Some(mining) = MoneroRegtestMining::where_the_role_mines(
                        agreement_monero_identity(agreement)?,
                        &daemon,
                    )
                    .await?
                    {
                        effects.mine_confirmations(&mining, destination).await?;
                    }
                    Ok(sweep_report("swept", &sweep))
                }
                Err(error) => Err(anyhow::Error::new(error).context(
                    "the sweep failed; run `status` with the same --wallet-name before anything else",
                )),
            }
        }
        Ok(SharedSweepReconciliation::Unspent) => Ok(json!({ "state": "unspent" })),
        Ok(SharedSweepReconciliation::SpendPending) => Ok(json!({ "state": "spend_pending" })),
        Ok(SharedSweepReconciliation::OutputNotFound) => Ok(json!({ "state": "output_not_found" })),
        Ok(SharedSweepReconciliation::Spent(sweep)) => Ok(sweep_report("spent", &sweep)),
        Err(error) => Err(anyhow::Error::new(error).context("reconcile the shared output")),
    };
    // The role wallet is what every other user of this wallet-rpc expects.
    let _ = effects.open_role_wallet().await;
    let mut outcome = outcome?;
    outcome["wallet_name"] = rpc.wallet_name.clone().into();
    outcome["restore_height"] = restore_height.into();
    outcome["destination_address"] = destination.to_string().into();
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use lez_adaptor_role_runner::{
        Role, ValidatedSession, accept_published_peer_partial_and_adapt,
        read_final_signature_packet,
    };

    use super::*;
    use crate::{
        XMR_ADAPTOR_JOURNAL_FILE, XmrMakerCeremony, XmrTakerCeremony,
        reserve::{accept_xmr_maker_stage_a, tests::reserve},
    };

    #[test]
    fn a_login_path_that_is_not_a_regular_file_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let refused = read_login(dir.path(), "monerod login").unwrap_err();
        assert!(
            refused.to_string().contains("is not a regular file"),
            "{refused:#}"
        );
        let missing = read_login(&dir.path().join("absent"), "monerod login").unwrap_err();
        assert!(
            missing
                .to_string()
                .contains("resolve the monerod login file"),
            "{missing:#}"
        );

        let login = dir.path().join("login");
        fs::write(&login, "user:password\n").unwrap();
        assert_eq!(
            read_login(&login, "monerod login").unwrap().as_str(),
            "user:password"
        );
        fs::create_dir(dir.path().join("sub")).unwrap();
        let through_parent = dir.path().join("sub").join("..").join("login");
        let traversal = read_login(&through_parent, "monerod login").unwrap_err();
        assert!(
            traversal.to_string().contains("has a `..` component"),
            "{traversal:#}"
        );
    }

    fn share_of(root: &Path) -> Zeroizing<[u8; 32]> {
        let root = open_private_directory(root, "role root").unwrap();
        read_secret_hex_at(&root, XMR_SHARE_FILE, "share").unwrap()
    }

    /// Both roles of one activated swap, with the Maker's tag-15 claim
    /// signature (completed from the Taker's published partial) and the
    /// Taker's tag-16 refund signature; then both adaptor journals are
    /// deleted.
    #[allow(clippy::type_complexity)]
    fn activated_swap_without_journals()
    -> (crate::reserve::tests::Round, [u8; 32], [u8; 64], [u8; 64]) {
        let round = reserve();
        let stage_a = round
            .check(&round.maker, &crate::reserve::tests::taker_check())
            .unwrap();
        accept_xmr_maker_stage_a(&round.maker_root, &stage_a).unwrap();
        let mut taker = XmrTakerCeremony::open(&round.taker_root).unwrap();
        let mut maker = XmrMakerCeremony::open(&round.maker_root).unwrap();
        let taker_commitments = taker.commitments().unwrap();
        let maker_commitments = maker.reserve_round(&taker_commitments).unwrap();
        taker.accept_maker_commitments(&maker_commitments).unwrap();
        let taker_nonces = taker.nonces().unwrap();
        let (maker_nonces, maker_partials) = maker.nonce_round(&taker_nonces).unwrap();
        let taker_refund_partial = taker.sign(&maker_nonces).unwrap();
        let stage_b = taker.finish(&maker_partials).unwrap();
        let (presignature, maker_signature) = maker
            .partial_round(
                &taker_refund_partial,
                &stage_b.unsigned_stage_b_wire,
                stage_b.taker_stage_b_signature,
            )
            .unwrap();
        let activated_wire = taker.activate(presignature, maker_signature).unwrap();
        let activated = maker.accept_activation(&activated_wire).unwrap();
        let partial = *taker.claim_partial().unwrap();
        let agreement =
            XmrAgreementV1::from_wire(&fs::read(round.taker_root.join(XMR_STAGE_A_FILE)).unwrap())
                .unwrap();

        // Tag 15: the Maker completes the claim from the published partial.
        let claim = ValidatedSession::from_untweaked_context(
            agreement.claim_session_descriptor().context().unwrap(),
        )
        .unwrap();
        let packet = round.maker_root.join("claim-final-signature.json");
        accept_published_peer_partial_and_adapt(
            &round.maker_root.join(XMR_ADAPTOR_JOURNAL_FILE),
            &claim,
            Role::Maker,
            partial,
            CrossCurveScalar::from_monero_little_endian(*share_of(&round.maker_root))
                .unwrap()
                .adaptor_scalar_big_endian(),
            &packet,
        )
        .unwrap();
        let claim_signature = read_final_signature_packet(&packet, &claim).unwrap();
        // Tag 16: the Taker completes Stage B's refund pre-signature.
        let refund_signature = lez_adaptor_signature::adapt_presignature(
            &agreement.refund_session_descriptor().context().unwrap(),
            activated.body().refund_presignature(),
            CrossCurveScalar::from_monero_little_endian(*share_of(&round.taker_root))
                .unwrap()
                .adaptor_scalar_big_endian(),
        )
        .unwrap();
        drop((taker, maker));
        for root in [&round.taker_root, &round.maker_root] {
            fs::remove_file(root.join(XMR_ADAPTOR_JOURNAL_FILE)).unwrap();
        }
        (round, partial, claim_signature, refund_signature)
    }

    fn request(
        role: ActorRole,
        root: &Path,
        signature: [u8; 64],
        partial: Option<[u8; 32]>,
    ) -> RecoverMoneroRequest {
        RecoverMoneroRequest {
            role,
            private_root: root.to_path_buf(),
            agreement_stage_a: None,
            activation_stage_b: None,
            lez_signature: Some(hex::encode(signature)),
            lez_signature_packet: None,
            published_claim_partial: partial.map(hex::encode),
            mode: RecoverMoneroMode::Key,
            rpc: None,
        }
    }

    /// With the adaptor journals gone, each role rebuilds the shared spend
    /// key from its role root (share, view key, Stage A, Stage B) and the
    /// public LEZ data alone; a wrong partial, the other session's signature
    /// or a missing partial opens nothing, and no journal is made again.
    #[tokio::test]
    async fn each_role_rebuilds_the_spend_key_from_its_retained_files_alone() {
        let (round, partial, claim_signature, refund_signature) = activated_swap_without_journals();
        for (role, root, signature, partial) in [
            (
                ActorRole::Taker,
                &round.taker_root,
                claim_signature,
                Some(partial),
            ),
            (ActorRole::Maker, &round.maker_root, refund_signature, None),
        ] {
            let report = recover_monero_report(&request(role, root, signature, partial))
                .await
                .unwrap();
            assert_eq!(report["key_opens_shared_address"], true, "{role:?}");
            assert_eq!(report["adaptor_journal_read"], false);
            let agreement =
                XmrAgreementV1::from_wire(&fs::read(root.join(XMR_STAGE_A_FILE)).unwrap()).unwrap();
            assert_eq!(
                report["public_spend_key"],
                hex::encode(agreement.shared_address().public_spend_key())
            );
            assert!(!report.to_string().contains(&hex::encode(*share_of(root))));
            assert!(!root.join(XMR_ADAPTOR_JOURNAL_FILE).exists());
        }
        let mut other = partial;
        other[0] ^= 1;
        for refused in [
            request(
                ActorRole::Taker,
                &round.taker_root,
                claim_signature,
                Some(other),
            ),
            request(ActorRole::Taker, &round.taker_root, claim_signature, None),
            request(
                ActorRole::Taker,
                &round.taker_root,
                refund_signature,
                Some(partial),
            ),
            request(ActorRole::Maker, &round.maker_root, claim_signature, None),
            // A role root is only its own role's.
            request(ActorRole::Maker, &round.taker_root, refund_signature, None),
        ] {
            assert!(recover_monero_report(&refused).await.is_err());
        }
        // The signature as the Node keeps it, a final-signature packet of
        // the right session only.
        let packet = round.maker_root.join("claim-final-signature.json");
        let mut from_packet = request(
            ActorRole::Taker,
            &round.taker_root,
            claim_signature,
            Some(partial),
        );
        from_packet.lez_signature = None;
        from_packet.lez_signature_packet = Some(packet.clone());
        assert_eq!(
            recover_monero_report(&from_packet).await.unwrap()["key_opens_shared_address"],
            true
        );
        let mut crossed = request(ActorRole::Maker, &round.maker_root, refund_signature, None);
        crossed.lez_signature = None;
        crossed.lez_signature_packet = Some(packet);
        assert!(recover_monero_report(&crossed).await.is_err());
        // status and sweep need the role's RPC.
        let mut status = request(ActorRole::Maker, &round.maker_root, refund_signature, None);
        status.mode = RecoverMoneroMode::Status;
        assert!(recover_monero_report(&status).await.is_err());
    }

    #[test]
    fn the_cli_takes_the_documented_flags() {
        use clap::Parser as _;
        let cli = crate::Cli::try_parse_from([
            "xmr-reference-actor",
            "recover-monero",
            "taker",
            "--private-root",
            "/var/lib/lez/taker/swaps/s/xmr",
            "--lez-signature",
            &"11".repeat(64),
            "--published-claim-partial",
            &"22".repeat(32),
            "--mode",
            "sweep",
            "--monerod-url",
            "http://127.0.0.1:18081/",
            "--monerod-login-file",
            "/run/daemon.login",
            "--wallet-rpc-url",
            "http://127.0.0.1:18083/",
            "--wallet-rpc-login-file",
            "/run/wallet.login",
            "--role-wallet",
            "taker",
            "--wallet-name",
            "xmr-s-claim-1",
            "--wallet-lock-file",
            "/var/lib/lez/taker/monero-rpc/wallet.lock",
        ])
        .unwrap();
        assert!(matches!(
            cli.action,
            crate::Action::RecoverMonero {
                mode: RecoverMoneroMode::Sweep,
                ..
            }
        ));
    }
}
