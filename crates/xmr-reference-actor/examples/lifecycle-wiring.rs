//! The SDK facade `XmrPairSdk` wired to the actor layer: two LEZ/XMR swaps,
//! one completed and one refunded, each driven for both roles through
//! `publish_offer`, `discover_offers`, `negotiate`, `activate`, `resume`,
//! `advance`, `claim` and `refund`, with `XmrReferenceRoleActor` as each
//! role's `XmrRoleActorPort`.
//!
//! ```sh
//! LEZ_XMR_EXAMPLE_MONERO=off cargo run -p xmr-reference-actor --example lifecycle-wiring
//! ```
//!
//! What runs for real, on the types the Nodes run: Delivery hands the Taker
//! the Maker's offer; Chat runs the take-time rounds R1 to R6 between two
//! role roots on the actor layer's own functions (`begin_xmr_taker_role`,
//! `reserve_xmr_maker_role`, `check_xmr_taker_role`, both ceremonies, the
//! Taker's claim partial withheld in its adaptor journal) and hands both
//! roles the same negotiation envelope; each role's actor validates Stage A
//! and Stage B against its role root and view key, keeps the swap's
//! lifecycle record there, and computes every signature and key itself: the
//! Taker's tag-14 partial and tag-16 signature, the Maker's tag-15 signature
//! from Stage B and the published partial, and the Monero spend key with
//! `recover_claim_spend_key` (Taker) or `recover_refund_spend_key` (Maker).
//! Before it recovers, each recovering role restarts (a new actor, resumed
//! from the identity the application kept) and its adaptor journal is
//! deleted: the actor reads no journal after tag 14.
//!
//! What is modelled: the LEZ escrow (tags 13 to 17) and its clock, because
//! its sidecars run inside the Node containers and are not reachable from
//! the host (`examples/support/model_escrow.rs`, shared with
//! `full-lifecycle`); the Stage-A planner's LEZ facts
//! (`examples/support/take.rs`); Delivery and Chat are function calls.
//!
//! The Monero leg, `LEZ_XMR_EXAMPLE_MONERO` \[`live`\]: `live` funds the
//! shared address from the devnet regtest's funding wallet, checks the output
//! with a view-only wallet and sweeps it with the rebuilt key, against the
//! endpoints and logins `full-lifecycle` documents (regtest only); `off`
//! skips the funding, check and sweep and says so.

use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use anyhow::{Context as _, Result, anyhow, ensure};
use async_trait::async_trait;
use lez_swap_core::Participant;
use lez_swap_sdk_core::{NegotiationChannel, OfferDiscovery};
use lez_xmr_swap_sdk::{
    XmrLifecycleIdentityV1, XmrLifecyclePhaseV1, XmrNegotiationEnvelopeV1, XmrPairSdk, XmrRoleV1,
};
use sha2::{Digest as _, Sha256};
use xmr_reference_actor::{
    XMR_ADAPTOR_JOURNAL_FILE, XmrMoneroChainView, XmrReferenceActorError, XmrReferenceRoleActor,
    XmrReservationTerms, XmrRoleConfigV1,
};
use zeroize::Zeroizing;

#[path = "support/model_chains.rs"]
mod model_chains;
#[allow(dead_code)]
#[path = "support/model_escrow.rs"]
mod model_escrow;
#[path = "support/take.rs"]
mod take;

use model_chains::{ExampleChains, Ledger, Monero};
use take::{MAKER_ACCOUNT, TAKER_ACCOUNT};

/// The model LEZ clock's anchor (the take), Unix seconds.
const ANCHOR_S: u64 = 1_900_000_000;
const MAKER_AGREEMENT_KEY: [u8; 32] = [7; 32];

fn at_ms(offset_s: u64) -> u64 {
    (ANCHOR_S + offset_s) * 1_000
}

type Actor = XmrReferenceRoleActor<ExampleChains>;
type Sdk = XmrPairSdk<Board, Chat, Actor>;

fn main() -> Result<()> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(run())
}

async fn run() -> Result<()> {
    let workdir = tempfile::TempDir::new()?;
    let root = fs::canonicalize(workdir.path())?;
    let monero = Monero::from_env().await?;
    if let Monero::Off = monero {
        println!(
            "Monero leg: OFF (LEZ_XMR_EXAMPLE_MONERO=off); no funding, check or sweep is sent"
        );
    }
    monero.ensure_funds(300_000_000_000).await?;
    let world = World::new(&root, monero).await?;
    let mut outcomes = Vec::new();
    for (index, branch) in [(1, Branch::Claim), (2, Branch::Refund)] {
        outcomes.push(world.run_swap(index, branch).await?);
    }
    world.ledger.monero().finish().await?;
    println!();
    for outcome in &outcomes {
        println!("{outcome}");
    }
    println!("private_key_bytes_printed=false");
    Ok(())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Branch {
    Claim,
    Refund,
}

/// Both roles' places: their swaps' role roots, the shared ledger and the
/// adapters.
struct World {
    root: PathBuf,
    ledger: Arc<Ledger>,
    board: Board,
    chat: Chat,
}

impl World {
    async fn new(root: &Path, monero: Monero) -> Result<Self> {
        let monero_view = XmrMoneroChainView {
            genesis: monero.genesis(),
            tip_height: monero.tip_height().await?,
        };
        let config = take::role_config(&root.join("config"))?;
        let maker_swaps = take::private_dir(&root.join("maker"))?;
        let taker_swaps = take::private_dir(&root.join("taker"))?;
        Ok(Self {
            root: root.to_path_buf(),
            ledger: Ledger::new(at_ms(0), monero),
            board: Board::default(),
            chat: Chat {
                inner: Arc::new(ChatInner {
                    config,
                    maker_swaps,
                    taker_swaps,
                    monero: monero_view,
                    envelopes: Mutex::new(HashMap::new()),
                }),
            },
        })
    }

    /// A role's SDK over a new actor instance: what an application builds
    /// when it starts, and again after a restart.
    fn sdk(&self, role: XmrRoleV1) -> Sdk {
        XmrPairSdk::new(
            role,
            self.board.clone(),
            self.chat.clone(),
            self.actor(role),
        )
    }

    /// A new actor instance of `role` over its swaps' role roots.
    fn actor(&self, role: XmrRoleV1) -> Actor {
        let (swaps, account) = match role {
            XmrRoleV1::Maker => ("maker", MAKER_ACCOUNT),
            XmrRoleV1::Taker => ("taker", TAKER_ACCOUNT),
        };
        XmrReferenceRoleActor::new(
            role,
            self.root.join(swaps),
            Arc::new(ExampleChains::new(account, Arc::clone(&self.ledger))),
        )
    }

    #[allow(clippy::too_many_lines)]
    async fn run_swap(&self, index: u8, branch: Branch) -> Result<String> {
        let label = format!("swap {index} {branch:?}");
        let say = |line: &str| println!("[{label}] {line}");
        println!();
        self.ledger.set_time_ms(at_ms(0));
        let offer = Offer {
            id: format!("offer-{index}"),
            swap_id: Sha256::digest([b"lez-xmr-wiring-swap\0".as_slice(), &[index]].concat())
                .into(),
            amount_piconero: 100_000_000_000 * u64::from(index),
            lez_amount: 250 * u128::from(index),
        };

        // Delivery and Chat, before any lock.
        let maker = self.sdk(XmrRoleV1::Maker);
        let taker = self.sdk(XmrRoleV1::Taker);
        let published = maker.publish_offer(offer.clone()).await?;
        let found = taker
            .discover_offers(&())
            .await?
            .into_iter()
            .find(|candidate| candidate.id == published.id)
            .context("the Taker does not find the offer")?;
        let taker_candidate = taker.negotiate(&found, ()).await?;
        let maker_candidate = maker.negotiate(&published, ()).await?;
        ensure!(
            taker_candidate == maker_candidate,
            "the roles negotiated different stages"
        );
        say(&format!(
            "Delivery: offer {} found; Chat: R1 to R6 done, Stage A {}…, Stage B {} B",
            found.id,
            &hex::encode(taker_candidate.agreement_commitment())[..16],
            taker_candidate.activation_wire().len()
        ));
        let mut taker_swap = taker.activate(taker_candidate).await?;
        let mut maker_swap = maker.activate(maker_candidate).await?;
        let taker_identity = taker_swap.snapshot().identity();
        let maker_identity = maker_swap.snapshot().identity();
        say("both actors activated: Stage B validated with each role's view key, revision 0");

        // Tag 13, the Maker's check of it, the Monero funding and its check.
        self.ledger.set_time_ms(at_ms(30));
        let phase = taker_swap.advance().await?.phase();
        say(&format!("Taker advance: tag 13 + fund -> {phase:?}"));
        let phase = maker_swap.advance().await?.phase();
        say(&format!("Maker advance: lock final before C -> {phase:?}"));
        self.ledger.set_time_ms(at_ms(60));
        let phase = maker_swap.advance().await?.phase();
        say(&format!("Maker advance: Monero funded -> {phase:?}"));
        let phase = taker_swap.advance().await?.phase();
        say(&format!(
            "Taker advance: Monero output checked -> {phase:?}"
        ));
        ensure!(phase == XmrLifecyclePhaseV1::BothLocked);

        let outcome = match branch {
            Branch::Claim => {
                self.ledger.set_time_ms(at_ms(400));
                let phase = taker_swap.claim().await?.phase();
                say(&format!(
                    "Taker claim: tag 14 published its withheld partial -> {phase:?}"
                ));
                // The Maker restarts without its journal and claims.
                drop(maker_swap);
                self.lose_journal(XmrRoleV1::Maker, maker_identity, &say)?;
                let mut maker_swap = self.resume(XmrRoleV1::Maker, maker_identity).await?;
                let phase = maker_swap.claim().await?.phase();
                say(&format!("Maker claim: tag 14 seen -> {phase:?}"));
                self.ledger.set_time_ms(at_ms(450));
                let phase = maker_swap.claim().await?.phase();
                say(&format!(
                    "Maker claim: tag 15 from Stage B and the published partial -> {phase:?}"
                ));
                ensure!(phase == XmrLifecyclePhaseV1::Completed);
                // The Taker restarts without its journal and sweeps.
                drop(taker_swap);
                self.lose_journal(XmrRoleV1::Taker, taker_identity, &say)?;
                let mut taker_swap = self.resume(XmrRoleV1::Taker, taker_identity).await?;
                let phase = taker_swap.advance().await?.phase();
                ensure!(phase == XmrLifecyclePhaseV1::Completed);
                let sweep = self.sweep_receipt(XmrRoleV1::Taker, taker_identity)?;
                say(&format!(
                    "Taker advance: key rebuilt with recover_claim_spend_key; {sweep} -> {phase:?}"
                ));
                format!("{label}: Completed for both roles; the Taker's sweep: {sweep}")
            }
            Branch::Refund => {
                self.ledger.set_time_ms(at_ms(700));
                let unchanged = taker_swap.refund().await?.phase();
                say(&format!(
                    "Taker refund before R: nothing to do -> {unchanged:?}"
                ));
                self.ledger.set_time_ms(at_ms(750));
                let phase = taker_swap.refund().await?.phase();
                say(&format!(
                    "Taker refund: tag 16 from Stage B and its share -> {phase:?}"
                ));
                let phase = taker_swap.advance().await?.phase();
                say(&format!("Taker advance: tag 16 final -> {phase:?}"));
                ensure!(phase == XmrLifecyclePhaseV1::Refunded);
                // The Maker restarts without its journal and sweeps back.
                drop(maker_swap);
                self.lose_journal(XmrRoleV1::Maker, maker_identity, &say)?;
                let mut maker_swap = self.resume(XmrRoleV1::Maker, maker_identity).await?;
                let phase = maker_swap.advance().await?.phase();
                say(&format!("Maker advance: tag 16 seen -> {phase:?}"));
                let phase = maker_swap.advance().await?.phase();
                ensure!(phase == XmrLifecyclePhaseV1::Refunded);
                let sweep = self.sweep_receipt(XmrRoleV1::Maker, maker_identity)?;
                say(&format!(
                    "Maker advance: key rebuilt with recover_refund_spend_key; {sweep} -> {phase:?}"
                ));
                format!("{label}: Refunded for both roles; the Maker's sweep back: {sweep}")
            }
        };
        say(&format!(
            "escrow {:?}",
            self.ledger.escrow_state(offer.swap_id)
        ));
        Ok(outcome)
    }

    async fn resume(
        &self,
        role: XmrRoleV1,
        identity: XmrLifecycleIdentityV1,
    ) -> Result<lez_xmr_swap_sdk::ActiveXmrSwap<Actor>> {
        self.sdk(role)
            .resume(identity)
            .await?
            .context("the actor has no such swap")
    }

    /// A restart that lost the adaptor journal: only the role root's
    /// retained files are left.
    fn lose_journal(
        &self,
        role: XmrRoleV1,
        identity: XmrLifecycleIdentityV1,
        say: &dyn Fn(&str),
    ) -> Result<()> {
        let journal = self
            .role_root(role, identity)
            .join(XMR_ADAPTOR_JOURNAL_FILE);
        for suffix in ["", "-wal", "-shm", "-journal"] {
            let path = PathBuf::from(format!("{}{suffix}", journal.display()));
            if path.exists() {
                fs::remove_file(&path)?;
            }
        }
        ensure!(!journal.exists());
        say(&format!(
            "{role:?} restarted with its adaptor journal deleted; resumed from its identity"
        ));
        Ok(())
    }

    fn role_root(&self, role: XmrRoleV1, identity: XmrLifecycleIdentityV1) -> PathBuf {
        let swaps = match role {
            XmrRoleV1::Maker => "maker",
            XmrRoleV1::Taker => "taker",
        };
        self.root.join(swaps).join(hex::encode(identity.swap_id()))
    }

    fn sweep_receipt(&self, role: XmrRoleV1, identity: XmrLifecycleIdentityV1) -> Result<String> {
        self.actor(role)
            .record(identity.swap_id())?
            .monero_sweep
            .context("no sweep recorded")
    }
}

// ------------------------------------------------------------- Delivery

/// The Maker's offer: what the Taker needs to take it.
#[derive(Clone, Debug)]
struct Offer {
    id: String,
    swap_id: [u8; 32],
    amount_piconero: u64,
    lez_amount: u128,
}

/// An in-process offer board.
#[derive(Clone, Default)]
struct Board {
    offers: Arc<Mutex<Vec<Offer>>>,
}

#[async_trait]
impl OfferDiscovery for Board {
    type Error = XmrReferenceActorError;
    type Offer = Offer;
    type OfferRef = Offer;
    type Query = ();

    async fn publish(&self, offer: Offer) -> Result<Offer, Self::Error> {
        self.offers.lock().expect("offers").push(offer.clone());
        Ok(offer)
    }

    async fn discover(&self, (): &()) -> Result<Vec<Offer>, Self::Error> {
        Ok(self.offers.lock().expect("offers").clone())
    }
}

// ----------------------------------------------------------------- Chat

/// In-process Chat: the Taker's negotiation runs R1 to R6 against the
/// Maker's role root; the Maker's returns the envelope of the same take.
#[derive(Clone)]
struct Chat {
    inner: Arc<ChatInner>,
}

struct ChatInner {
    config: XmrRoleConfigV1,
    maker_swaps: PathBuf,
    taker_swaps: PathBuf,
    monero: XmrMoneroChainView,
    envelopes: Mutex<HashMap<String, Vec<u8>>>,
}

#[async_trait]
impl NegotiationChannel for Chat {
    type Error = XmrReferenceActorError;
    type LocalProposal = ();
    type OfferRef = Offer;

    async fn negotiate(
        &self,
        local_participant: Participant,
        offer: &Offer,
        (): (),
    ) -> Result<Vec<u8>, Self::Error> {
        let chat = &self.inner;
        if local_participant == Participant::Maker {
            return Ok(chat
                .envelopes
                .lock()
                .expect("envelopes")
                .get(&offer.id)
                .cloned()
                .ok_or_else(|| anyhow!("no take of {} yet", offer.id))?);
        }
        let name = hex::encode(offer.swap_id);
        let taken = take::take(
            &chat.config,
            &XmrReservationTerms {
                swap_id: offer.swap_id,
                amount_piconero: offer.amount_piconero,
                lez_amount: offer.lez_amount,
            },
            &Zeroizing::new(MAKER_AGREEMENT_KEY),
            chat.monero,
            ANCHOR_S,
            &chat.maker_swaps.join(&name),
            &chat.taker_swaps.join(&name),
        )?;
        let envelope = XmrNegotiationEnvelopeV1::new(taken.agreement_wire, taken.activation_wire)
            .map_err(anyhow::Error::from)?;
        let bytes = envelope.exact_bytes().to_vec();
        chat.envelopes
            .lock()
            .expect("envelopes")
            .insert(offer.id.clone(), bytes.clone());
        Ok(bytes)
    }
}
