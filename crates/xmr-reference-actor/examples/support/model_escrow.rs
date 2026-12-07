//! The in-memory LEZ escrow the actor layer's examples and tests run tags 13
//! to 17 against. The escrow's sidecars run inside the Node containers and
//! are not reachable from the host, so this model enforces the guest's rules
//! instead: states `Funded`, `XmrClaimAuthorized`, `Claimed`, `Refunded` and
//! `Punished`, the claim-partial commitment check of tag 14, the BIP340 check
//! of the claim and refund signatures under the per-swap aggregate keys, tags
//! 13 to 15 before R, tag 16 from R with no end, tag 17 from P (ADR 0218)
//! (`compat/lez-v0.2-provisional/escrow/src/lib.rs`).

use anyhow::{Context as _, Result, ensure};
use lez_xmr_swap_sdk::XmrLezInitializePlanV1;
use secp256k1::{Message, Secp256k1, XOnlyPublicKey, schnorr};
use sha2::{Digest as _, Sha256};

/// The escrow guest's tag-14 commitment domain
/// (`compat/lez-v0.2-provisional/escrow/src/lib.rs`).
pub const CLAIM_PARTIAL_DOMAIN: &[u8] = b"logos.gateway.lez-xmr.claim-partial-commitment.v1\0";

/// A stand-in for the funding transaction id a tag-13 lock gets.
fn funding_transaction_id(swap_id: &[u8; 32]) -> [u8; 32] {
    Sha256::new()
        .chain_update(b"lez-xmr-model-escrow\0lez-fund-tx\0")
        .chain_update(swap_id)
        .finalize()
        .into()
}

/// The escrow states tags 13 to 17 move between. The guest records a tag 17
/// as `Claimed`; the model names it `Punished` to tell the branches apart.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EscrowState {
    Funded,
    XmrClaimAuthorized,
    Claimed,
    Refunded,
    Punished,
}

/// An in-memory stand-in for the LEZ v0.2 escrow's native-XMR instructions.
pub struct ModelEscrow {
    pub plan: XmrLezInitializePlanV1,
    pub state: EscrowState,
    pub funded_at_ms: u64,
    pub funding_transaction: [u8; 32],
    pub claim_partial: Option<[u8; 32]>,
    pub claim_signature: Option<[u8; 64]>,
    pub refund_signature: Option<[u8; 64]>,
}

/// What anyone reads from the escrow account and its transactions.
pub struct PublicEscrow {
    pub claim_partial: Option<[u8; 32]>,
    pub claim_signature: Option<[u8; 64]>,
    pub refund_signature: Option<[u8; 64]>,
}

impl ModelEscrow {
    /// Tag 13 `InitializeNativeXmr` and the native fund, before R.
    pub fn lock(plan: XmrLezInitializePlanV1, signer: [u8; 32], now_ms: u64) -> Result<Self> {
        ensure!(
            signer == plan.depositor_account(),
            "tag 13 is the Taker owner's"
        );
        ensure!(
            now_ms < plan.refund_at_ms(),
            "tag 13 is valid only before R"
        );
        ensure!(plan.claim_partial_commitment() != [0; 32] && plan.amount() > 0);
        let funding_transaction = funding_transaction_id(&plan.swap_id());
        Ok(Self {
            plan,
            state: EscrowState::Funded,
            funded_at_ms: now_ms,
            funding_transaction,
            claim_partial: None,
            claim_signature: None,
            refund_signature: None,
        })
    }

    /// Tag 14 `AuthorizeNativeXmrClaim`: Funded to `XmrClaimAuthorized`.
    pub fn authorize_claim(
        &mut self,
        signer: [u8; 32],
        partial: [u8; 32],
        now_ms: u64,
    ) -> Result<()> {
        ensure!(
            signer == self.plan.depositor_account(),
            "tag 14 is the Taker owner's"
        );
        ensure!(
            now_ms < self.plan.refund_at_ms(),
            "tag 14 is valid only before R"
        );
        ensure!(
            self.state == EscrowState::Funded,
            "the escrow is {:?}, not Funded",
            self.state
        );
        let commitment: [u8; 32] = Sha256::new()
            .chain_update(CLAIM_PARTIAL_DOMAIN)
            .chain_update(self.plan.claim_partial_context_binding())
            .chain_update(partial)
            .finalize()
            .into();
        ensure!(
            partial != [0; 32] && commitment == self.plan.claim_partial_commitment(),
            "the claim partial does not open the stored commitment"
        );
        self.claim_partial = Some(partial);
        self.state = EscrowState::XmrClaimAuthorized;
        Ok(())
    }

    /// Tag 15 `ClaimNativeXmr`: `XmrClaimAuthorized` to Claimed, before R.
    pub fn claim(&mut self, signature: [u8; 64], now_ms: u64) -> Result<()> {
        ensure!(
            now_ms < self.plan.refund_at_ms(),
            "tag 15 is valid only before R"
        );
        ensure!(
            self.state == EscrowState::XmrClaimAuthorized,
            "the escrow is {:?}, not XmrClaimAuthorized",
            self.state
        );
        verify_bip340(
            self.plan.claim_aggregate_x_only_key(),
            self.plan.claim_message_hash(),
            signature,
        )?;
        self.claim_signature = Some(signature);
        self.state = EscrowState::Claimed;
        Ok(())
    }

    /// Tag 16 `RefundNativeXmr`: Funded or `XmrClaimAuthorized` to Refunded,
    /// from R with no end; from P it races tag 17 (ADR 0218).
    pub fn refund(&mut self, signature: [u8; 64], now_ms: u64) -> Result<()> {
        ensure!(
            now_ms >= self.plan.refund_at_ms(),
            "tag 16 is valid only from R"
        );
        ensure!(
            matches!(
                self.state,
                EscrowState::Funded | EscrowState::XmrClaimAuthorized
            ),
            "the escrow is {:?}",
            self.state
        );
        verify_bip340(
            self.plan.refund_aggregate_x_only_key(),
            self.plan.refund_message_hash(),
            signature,
        )?;
        self.refund_signature = Some(signature);
        self.state = EscrowState::Refunded;
        Ok(())
    }

    /// Tag 17 `PunishNativeXmr`: from P, by the Maker's owner.
    pub fn punish(&mut self, signer: [u8; 32], now_ms: u64) -> Result<()> {
        ensure!(
            signer == self.plan.claimant_account(),
            "tag 17 is the Maker owner's"
        );
        ensure!(
            now_ms >= self.plan.punish_at_ms(),
            "tag 17 is valid only from P"
        );
        ensure!(
            matches!(
                self.state,
                EscrowState::Funded | EscrowState::XmrClaimAuthorized
            ),
            "the escrow is {:?}",
            self.state
        );
        self.state = EscrowState::Punished;
        Ok(())
    }

    pub const fn public_view(&self) -> PublicEscrow {
        PublicEscrow {
            claim_partial: self.claim_partial,
            claim_signature: self.claim_signature,
            refund_signature: self.refund_signature,
        }
    }
}

pub fn verify_bip340(x_only_key: [u8; 32], message: [u8; 32], signature: [u8; 64]) -> Result<()> {
    Secp256k1::verification_only()
        .verify_schnorr(
            &schnorr::Signature::from_slice(&signature)?,
            &Message::from_digest(message),
            &XOnlyPublicKey::from_slice(&x_only_key)?,
        )
        .context("the signature does not verify under the aggregate key")
}
