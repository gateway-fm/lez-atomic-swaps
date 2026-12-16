use lez_node_common::{
    XmrCeremonyNonceRequestV1, XmrCeremonyNonceResponseV1, XmrCeremonyPartialRequestV1,
    XmrCeremonyPartialResponseV1, XmrCeremonyReserveRequestV1, XmrCeremonyReserveResponseV1,
    XmrReserveRequestV1, XmrReserveResponseV1,
};
use lez_xmr_swap_sdk::{
    MoneroPrivateViewKey, ValidatedXmrActivationBodyV1, ValidatedXmrAgreementBodyV1,
    XmrActivatedAgreementV1, XmrAgreementV1,
};
use std::sync::OnceLock;

/// The countersigned Stage A of the checked-in seeds, which every Stage-B decoder is bound to.
const SEED_AGREEMENT: &[u8] = include_bytes!("../corpus/xmr_reserve_wire/stage-a");
/// The seeds' per-swap private view key (test material, Monero little-endian scalar).
const SEED_VIEW_KEY: [u8; 32] = [
    0x8a, 0x18, 0x03, 0x34, 0x8a, 0x79, 0x06, 0x37, 0x85, 0xf4, 0x7b, 0xff, 0xe1, 0x8b, 0x01, 0x05,
    0x00, 0x31, 0xbb, 0x6c, 0x63, 0x23, 0x87, 0xac, 0x0a, 0xf5, 0x7c, 0x9e, 0x6b, 0x91, 0xb6, 0x0f,
];

fn seed() -> &'static (XmrAgreementV1, MoneroPrivateViewKey) {
    static SEED: OnceLock<(XmrAgreementV1, MoneroPrivateViewKey)> = OnceLock::new();
    SEED.get_or_init(|| {
        (
            XmrAgreementV1::from_wire(SEED_AGREEMENT).expect("seed agreement must decode"),
            MoneroPrivateViewKey::from_monero_little_endian(SEED_VIEW_KEY)
                .expect("seed view key must decode"),
        )
    })
}

macro_rules! json_round_trip {
    ($data:expr, $($wire:ty),+) => {
        $(
            if let Ok(value) = serde_json::from_slice::<$wire>($data) {
                let encoded = serde_json::to_vec(&value).expect("decoded wire must re-encode");
                let again: $wire =
                    serde_json::from_slice(&encoded).expect("re-encoded wire must decode");
                assert!(again == value, "wire changed across re-encoding");
            }
        )+
    };
}

/// Replays one fuzz input as Monero take-time bytes from the Chat peer: the agreement and
/// activation wires the `xmr_*` methods carry (unsigned and countersigned Stage A, and Stage B
/// against the seed agreement and view key), and the JSON of each `xmr_reserve_v1` and
/// `xmr_ceremony_*_v1` request and response. Whatever decodes re-encodes to the same value.
pub fn run(data: &[u8]) {
    if let Ok(body) = ValidatedXmrAgreementBodyV1::from_unsigned_wire(data) {
        let encoded = body
            .encode_unsigned_wire()
            .expect("decoded Stage A body must re-encode");
        assert!(encoded == data, "Stage A body changed across re-encoding");
    }
    if let Ok(agreement) = XmrAgreementV1::from_wire(data) {
        let encoded = agreement
            .encode_wire()
            .expect("decoded agreement must re-encode");
        assert!(encoded == data, "agreement changed across re-encoding");
    }
    let (agreement, view_key) = seed();
    if let Ok(body) = ValidatedXmrActivationBodyV1::from_unsigned_wire(agreement, data, view_key) {
        let encoded = body
            .encode_unsigned_wire()
            .expect("decoded Stage B body must re-encode");
        assert!(encoded == data, "Stage B body changed across re-encoding");
    }
    if let Ok(activated) = XmrActivatedAgreementV1::from_wire(agreement, data, view_key) {
        let encoded = activated
            .encode_wire()
            .expect("decoded activation must re-encode");
        assert!(encoded == data, "activation changed across re-encoding");
    }
    json_round_trip!(
        data,
        XmrReserveRequestV1,
        XmrReserveResponseV1,
        XmrCeremonyReserveRequestV1,
        XmrCeremonyReserveResponseV1,
        XmrCeremonyNonceRequestV1,
        XmrCeremonyNonceResponseV1,
        XmrCeremonyPartialRequestV1,
        XmrCeremonyPartialResponseV1
    );
}
