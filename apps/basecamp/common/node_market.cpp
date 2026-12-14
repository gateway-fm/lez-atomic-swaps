#include "node_market.h"

#include "local_json_rpc_client.h"

#include <QDate>
#include <QDateTime>
#include <QHash>
#include <QJsonArray>
#include <QJsonDocument>
#include <QLocale>
#include <QMutex>
#include <QPair>

namespace node_market {
namespace {

QString compact(const QJsonObject& value)
{
    return QString::fromUtf8(QJsonDocument(value).toJson(QJsonDocument::Compact));
}

QString formatBtc(qint64 sats)
{
    return QString::number(static_cast<double>(sats) / 100000000.0, 'f', 8) + " BTC";
}

// The desks render the pairs the Nodes settle themselves: Bitcoin (offers
// the Maker desk publishes) and Zcash (offers agreed at take time, 1 ZEC =
// 100 000 000 zatoshis, 8 decimals like Bitcoin) and Monero (TakerSellsLez
// only, 1 XMR = 10^12 piconero, 12 decimals). Any other pair is left out of the rows.
bool nodePair(const QString& pair)
{
    return pair == QStringLiteral("Bitcoin") || pair == QStringLiteral("Zcash") || pair == QStringLiteral("Monero");
}

QString pairSymbol(const QString& pair)
{
    if (pair == QStringLiteral("Monero")) return QStringLiteral("XMR");
    return pair == QStringLiteral("Zcash") ? QStringLiteral("ZEC") : QStringLiteral("BTC");
}

QString formatZec(qint64 zatoshis)
{
    return QString::number(static_cast<double>(zatoshis) / 100000000.0, 'f', 8) + " ZEC";
}

// Piconero as XMR with all 12 decimals, in integers (a double would round them).
QString formatXmr(qint64 piconero)
{
    return QString::number(piconero / 1000000000000LL) + QLatin1Char('.')
        + QStringLiteral("%1").arg(piconero % 1000000000000LL, 12, 10, QLatin1Char('0')) + " XMR";
}

QString formatForeign(const QString& pair, qint64 units)
{
    if (pair == QStringLiteral("Monero")) return formatXmr(units);
    return pair == QStringLiteral("Zcash") ? formatZec(units) : formatBtc(units);
}

QString formatLez(qint64 units)
{
    // "1,000 LEZ": the grouped form the desks and their suites expect.
    return QLocale(QLocale::English, QLocale::UnitedStates).toString(units) + " LEZ";
}

// Route direction as the Node serializes it → the desk's snake-case name.
QString directionName(const QString& routeDirection)
{
    return routeDirection == QStringLiteral("TakerSellsLez") ? QStringLiteral("taker_sells_lez")
                                                             : QStringLiteral("taker_sells_foreign");
}

QString directionDisplay(const QString& name, const QString& pair)
{
    return name == QStringLiteral("taker_sells_lez") ? "LEZ → " + pairSymbol(pair)
                                                     : pairSymbol(pair) + " → LEZ";
}

QJsonObject routeObject(const QString& pair, const QString& direction)
{
    return QJsonObject{{"pair", pair},
                       {"direction", direction == QStringLiteral("taker_sells_lez")
                                         ? QStringLiteral("TakerSellsLez")
                                         : QStringLiteral("TakerSellsForeign")}};
}

qint64 integerField(const QJsonObject& object, const char* key)
{
    const double value = object.value(QLatin1String(key)).toDouble(-1);
    return value >= 0 && value <= 9007199254740991.0 ? static_cast<qint64>(value) : -1;
}

// The Node's exact quote, `sats * lez_units_per_lot / foreign_units_per_lot`
// with no rounding; false when it would need fractional LEZ units.
bool quoteLez(const QJsonObject& price, qint64 bitcoinSats, qint64& lez)
{
    const qint64 lezPerLot = integerField(price, "lez_units_per_lot");
    const qint64 satsPerLot = integerField(price, "foreign_units_per_lot");
    if (lezPerLot <= 0 || satsPerLot <= 0 || bitcoinSats < 0) return false;
    qint64 numerator = 0;
    if (__builtin_mul_overflow(bitcoinSats, lezPerLot, &numerator)) return false;
    if (numerator % satsPerLot != 0) return false;
    lez = numerator / satsPerLot;
    return lez <= 9007199254740991;
}

// "0.00100000–0.01000000 BTC" for a range, or the single amount.
QString rangeDisplay(qint64 minimum, qint64 maximum, QString (*format)(qint64))
{
    return minimum == maximum ? format(maximum)
                              : format(minimum).section(' ', 0, 0) + QStringLiteral("–") + format(maximum);
}

QJsonObject offerRow(const QJsonObject& offer, const QString& state, const QString& makerLabel)
{
    const QJsonObject configuration = offer.value("pair_configuration").toObject();
    const QJsonObject price = offer.value("price").toObject();
    const QString pair = configuration.value("route").toObject().value("pair").toString();
    const QString direction = directionName(configuration.value("route").toObject().value("direction").toString());
    const qint64 minimumSats = integerField(configuration, "minimum_foreign_units");
    const qint64 maximumSats = integerField(configuration, "maximum_foreign_units");
    qint64 minimumLez = 0, maximumLez = 0;
    const bool quotable = quoteLez(price, minimumSats, minimumLez) && quoteLez(price, maximumSats, maximumLez);
    const bool takerPaysBitcoin = direction == QStringLiteral("taker_sells_foreign");
    const QString bitcoin = rangeDisplay(minimumSats, maximumSats, pair == QStringLiteral("Monero") ? formatXmr
                                                                  : pair == QStringLiteral("Zcash") ? formatZec : formatBtc);
    const QString lez = quotable ? rangeDisplay(minimumLez, maximumLez, formatLez) : QStringLiteral("unquotable");
    return QJsonObject{
        {"offer_id", offer.value("id").toString()},
        {"maker_wallet_label", makerLabel},
        {"state", state},
        {"pair", pair},
        {"pair_symbol", pairSymbol(pair)},
        {"minimum_foreign_units", minimumSats},
        {"maximum_foreign_units", maximumSats},
        {"lez_units_per_lot", integerField(price, "lez_units_per_lot")},
        {"foreign_units_per_lot", integerField(price, "foreign_units_per_lot")},
        {"bitcoin_sats", maximumSats},
        {"bitcoin_display", bitcoin},  // the foreign leg, whatever the pair (the key predates Zcash)
        {"foreign_display", bitcoin},
        {"lez_units", maximumLez},
        {"lez_display", lez},
        {"direction", direction},
        {"direction_display", directionDisplay(direction, pair)},
        {"taker_pays_display", takerPaysBitcoin ? bitcoin : lez},
        {"taker_receives_display", takerPaysBitcoin ? lez : bitcoin},
        {"expires_at_unix_seconds", offer.value("expires_at_unix_seconds")},
        {"created_at_unix_seconds", offer.value("created_at_unix_seconds")},
    };
}

// An admitted claim or refund is followed by the Node, which re-drives it by
// itself; while it lands normally the row offers nothing, so a claim that is
// landing never reads as one that failed (#112: a lone "Retry claim" was the
// only thing on the row and an owner pressed it). Once the row has stood in
// the same in-flight state this long, or the Node names why it last backed
// off, the row offers to send the same request again: the Node replays it by
// request id, so it is safe. A claim lands in about two minutes on the devnet
// and in several LEZ blocks on the public testnet; a refund that waits for
// its timelock stays longer and is told so.
constexpr qint64 kResubmitAfterSeconds = 15 * 60;

// How long this desk has seen a swap in its current Node state, in seconds.
// The desk's own memory: a restarted desk starts counting again, which only
// postpones the offer to resubmit.
qint64 secondsInState(const QString& role, const QString& swapId, const QString& state)
{
    static QMutex mutex;
    static QHash<QString, QPair<QString, qint64>> seen;
    const qint64 now = QDateTime::currentSecsSinceEpoch();
    QMutexLocker lock(&mutex);
    const QString key = role + QLatin1Char(':') + swapId;
    const auto found = seen.constFind(key);
    if (found == seen.cend() || found->first != state) {
        seen.insert(key, {state, now});
        return 0;
    }
    return now - found->second;
}

QString minutesDisplay(qint64 seconds)
{
    return QString::number(seconds / 60) + " min";
}

// A moment on this desk's clock: "16:05" today, "12 Nov 16:05" otherwise.
QString clockDisplay(qint64 unixSeconds)
{
    const QDateTime at = QDateTime::fromSecsSinceEpoch(unixSeconds);
    return at.date() == QDate::currentDate() ? at.toString(QStringLiteral("HH:mm"))
                                             : at.toString(QStringLiteral("d MMM HH:mm"));
}

// What the Node says a swap's actor waits for (`last_outcome.waiting_for`,
// #103 item 6): a refund held until finalized LEZ time passes the cutoff read
// for hours as a bare "Refund submitted" and then offered Resubmit, as if the
// Node were dead. The wait is shown only while the attempt that named it is
// recent: the Nodes attempt every few seconds, so an older outcome no longer
// stands for the swap.
constexpr qint64 kOutcomeFreshSeconds = 5 * 60;

struct SwapWait {
    QString text;         // plain words with the bound, empty when none
    bool holds = false;   // a known bound the chain has not reached yet
    QString kind;         // the Node's wait kind, for a row that names it
};

QString chainDisplay(const QString& chain)
{
    if (chain == QStringLiteral("lez")) return QStringLiteral("LEZ");
    if (chain == QStringLiteral("zcash")) return QStringLiteral("Zcash");
    return QStringLiteral("Bitcoin");
}

SwapWait swapWait(const QJsonObject& lastOutcome, const QString& role)
{
    const QJsonObject wait = lastOutcome.value("waiting_for").toObject();
    const qint64 at = integerField(lastOutcome, "at_unix_seconds");
    const qint64 now = QDateTime::currentSecsSinceEpoch();
    if (wait.isEmpty() || at <= 0 || now - at > kOutcomeFreshSeconds) return {};
    const QString kind = wait.value("kind").toString();
    const QString chain = chainDisplay(wait.value("chain").toString());
    const qint64 until = integerField(wait, "until_unix_seconds");
    const qint64 chainTime = integerField(wait, "chain_unix_seconds");
    const qint64 untilHeight = integerField(wait, "until_height");
    const qint64 chainHeight = integerField(wait, "chain_height");
    const qint64 confirmations = integerField(wait, "confirmations");
    const qint64 required = integerField(wait, "required_confirmations");
    const QString other = role == QStringLiteral("maker") ? QStringLiteral("the Taker's") : QStringLiteral("the Maker's");
    // A bound read on the chain holds while the chain's reading is short of
    // it; a bound with no reading (the agreement's own times) while this
    // desk's clock is.
    const bool timeHolds = until > 0 && (chainTime >= 0 ? chainTime < until : now < until);
    const QString nowTime = chainTime > 0 ? " (now " + clockDisplay(chainTime) + ")" : QString();
    if (kind == QStringLiteral("lez_finality_past_cutoff") && until > 0)
        return {"Waiting for LEZ finality to pass the lock cutoff " + clockDisplay(until) + nowTime, timeHolds};
    if (kind == QStringLiteral("bitcoin_time_past_cutoff") && until > 0)
        return {"Waiting for Bitcoin time to pass the lock cutoff " + clockDisplay(until)
                    + (chainTime > 0 ? " (now " + clockDisplay(chainTime)
                                           + (chainHeight > 0 ? " at height " + QString::number(chainHeight) : QString()) + ")"
                                     : QString()),
                timeHolds};
    if (kind == QStringLiteral("lez_finality_past_refund_time") && until > 0)
        return {"Waiting for LEZ finality to pass the refund time " + clockDisplay(until) + nowTime, timeHolds};
    if (kind == QStringLiteral("lez_refund_time") && until > 0)
        return {"The LEZ refund opens at " + clockDisplay(until), timeHolds};
    if (kind == QStringLiteral("bitcoin_refund_maturity") && untilHeight > 0)
        return {"Refund matures at Bitcoin height " + QString::number(untilHeight)
                    + (chainHeight >= 0 ? " (now " + QString::number(chainHeight) + ")" : QString()),
                chainHeight < 0 || chainHeight < untilHeight};
    if (kind == QStringLiteral("bitcoin_refund_confirmations") && required > 0)
        return {"Bitcoin refund confirming: " + QString::number(qMax<qint64>(confirmations, 0)) + " of "
                    + QString::number(required) + " confirmations",
                confirmations < required};
    if (kind == QStringLiteral("bitcoin_lock_confirmations") && required > 0)
        return {"The Bitcoin lock has " + QString::number(qMax<qint64>(confirmations, 0)) + " of "
                    + QString::number(required) + " confirmations",
                confirmations < required};
    if (kind == QStringLiteral("maker_lock"))
        return {"Waiting for the Maker's " + chain + " lock" + (until > 0 ? " until " + clockDisplay(until) : QString()),
                timeHolds};
    if (kind == QStringLiteral("counterparty_claim"))
        return {"Waiting for " + other + " " + chain + " claim" + (until > 0 ? " until " + clockDisplay(until) : QString()),
                timeHolds};
    if (kind == QStringLiteral("zcash_refund_height"))
        return {"Waiting for the Zcash refund height", false};
    // The Maker's follow-up LEZ claim missed the escrow's window (its refund
    // time has passed by LEZ time): nothing is sent; the Maker waits for the
    // escrow to settle, then takes its Zcash back.
    if (kind == QStringLiteral("taker_lez_refund_after_lost_claim"))
        return {"The LEZ claim missed its window" + (until > 0 ? " (" + clockDisplay(until) + ")" : QString())
                    + "; waiting for the LEZ escrow to settle before the Zcash refund" + nowTime,
                true};
    // Issue #172: the LEZ claim's nonce keeps being taken by other
    // transactions of the account; the claim is re-planned each time.
    if (kind == QStringLiteral("lez_claim_nonce_contention"))
        return {"The LEZ claim keeps losing its nonce to other transactions of this account; re-planning it"
                    + (until > 0 ? " until " + clockDisplay(until) : QString()),
                timeHolds};
    if (kind == QStringLiteral("zcash_refund_after_lost_lez_claim"))
        return {"The LEZ claim can no longer land; refunding the Zcash", true};
    // Issue #130: the Taker's admitted claim is held, nothing sent, until the
    // Zcash funding it reveals against is deep enough; the Node retries it.
    if (kind == QStringLiteral("zcash_funding_confirmations") && required > 0)
        return {"Waiting for " + QString::number(required) + " Zcash confirmations of the funding ("
                    + QString::number(qMax<qint64>(confirmations, 0)) + " so far); your Node sends the claim then",
                confirmations < required, kind};
    // A kind this desk does not know yet, by its bound.
    if (until > 0) return {"Waiting for " + chain + " until " + clockDisplay(until) + nowTime, timeHolds};
    if (untilHeight > 0)
        return {"Waiting for " + chain + " height " + QString::number(untilHeight)
                    + (chainHeight >= 0 ? " (now " + QString::number(chainHeight) + ")" : QString()),
                chainHeight < 0 || chainHeight < untilHeight};
    return {};
}

// A row the wait text may speak for: one that is running and asks nothing of
// the owner (a row with an action, or a named stop, keeps its own words).
bool waitSpeaksFor(const QString& rowState, const QString& action)
{
    return action.isEmpty() && rowState != QStringLiteral("completed") && rowState != QStringLiteral("refunded")
        && rowState != QStringLiteral("failed") && rowState != QStringLiteral("attention_required")
        && rowState != QStringLiteral("expired") && rowState != QStringLiteral("punished");
}

struct SwapRow {
    QString state;
    QString label;
    int percent = 0;
    QString detail;
    QString action;      // empty when the desk has nothing to do
    QString actionLabel;
};

// The Taker's desk states from the Taker Node's swap view; `bitcoin` and
// `lez` are that swap's exact amounts as the desk displays them. Selling
// Bitcoin the Taker locks Bitcoin and claims LEZ; selling LEZ it locks the
// LEZ escrow and claims Bitcoin. The Node's `available_action` wins over the
// lifecycle state: a refund it offers while the Maker's lock is still
// nominally awaited means the Maker missed its window.
SwapRow takerRow(const QString& nodeState, const QString& availableAction, bool locked,
                 const QString& direction, const QString& pair, const QString& bitcoin, const QString& lez,
                 qint64 lockFeeSat, const QString& attentionReason = QString(),
                 const QString& heldBy = QString(), bool claimWindowClosed = false,
                 const QString& actorPhase = QString(), qint64 secondsInFlight = 0,
                 const QString& failureClass = QString(), qint64 refundOpensAt = 0,
                 const SwapWait& wait = SwapWait())
{
    const bool sellsBitcoin = direction == QStringLiteral("taker_sells_foreign");  // sells the foreign coin
    const QString foreignChain = pair == QStringLiteral("Zcash") ? "Zcash" : "Bitcoin";
    const QString foreignTag = pair == QStringLiteral("Zcash") ? "zec" : "btc";
    const QString mine = sellsBitcoin ? bitcoin : lez;          // what this Taker locks
    const QString theirs = sellsBitcoin ? lez : bitcoin;        // what it claims
    const QString myChain = sellsBitcoin ? foreignChain : "LEZ";
    const QString theirChain = sellsBitcoin ? "LEZ" : foreignChain;
    const QString refundAction = sellsBitcoin ? "refund_" + foreignTag : "refund_lez";
    const QString claimAction = sellsBitcoin ? "claim_lez" : "claim_" + foreignTag;
    // An in-flight claim or refund offers "Resubmit" only once it looks stuck
    // (kResubmitAfterSeconds, or a failure class from the Node); until then
    // the row says it is being followed. While the Node names a wait whose
    // bound the chain has not reached (#103 item 6), nothing is stuck: the
    // row says what it waits for and until when, and offers nothing.
    // A refund cannot land before the agreement's refund time, so its clock
    // starts there when the terms name it.
    const qint64 refundSeconds = refundOpensAt > 0
        ? qMin(secondsInFlight, QDateTime::currentSecsSinceEpoch() - refundOpensAt) : secondsInFlight;
    const auto inFlight = [&](const QString& state, const QString& label, int percent, const QString& following,
                              const QString& action, const QString& verb) -> SwapRow {
        const qint64 seconds = action == refundAction ? refundSeconds : secondsInFlight;
        if (wait.holds && failureClass.isEmpty()) return {state, label, percent, wait.text, "", ""};
        if (seconds < kResubmitAfterSeconds && failureClass.isEmpty())
            return {state, label, percent, wait.text.isEmpty() ? following : wait.text, "", ""};
        const QString stuck = !failureClass.isEmpty() ? "Your Node last backed off (" + failureClass + ")"
                                                      : "No change for " + minutesDisplay(seconds);
        return {state, label, percent,
                stuck + "; " + verb + " is safe to repeat: your Node replays the same request and re-drives it",
                action, verb};
    };
    // The Node named why the row needs its owner: the account holds less LEZ
    // than the lot, so the actor refused the lock instead of submitting it.
    // No button: the Node's re-driver submits the lock by itself once the
    // account is funded, and the row goes back to its lock states.
    if (nodeState == "attention_required" && attentionReason == QStringLiteral("lez_depositor_balance_insufficient"))
        return {"attention_required", "LEZ balance too low to fund this swap", 15,
                "Your account holds less LEZ than this swap's " + lez + " lot; fund it and your Node submits the lock on its own", "", ""};
    // The LEZ lock was re-planned five times and its nonce was taken again by
    // another swap of the same account: nothing is on the chain, the Node
    // stopped this swap by name. Nothing to click: take it again later.
    if (nodeState == "attention_required" && attentionReason == QStringLiteral("lez_first_lock_replan_exhausted"))
        return {"attention_required", "LEZ lock stopped: nonce taken five times", 15,
                "Other swaps of your account kept taking this swap's LEZ nonce; nothing was locked. Take the offer again when fewer swaps are in flight", "", ""};
    // One revealing LEZ claim is in flight per Node until it is final; this
    // swap's claim waits behind another's and its own LEZ refund time is near.
    // The Node claims by itself the moment the holder's claim is final.
    if (nodeState == "attention_required" && attentionReason == QStringLiteral("lez_revealing_claim_held_near_refund"))
        return {"attention_required", "LEZ claim waiting near its deadline", 80,
                "Your Node sends one LEZ claim at a time; swap " + (heldBy.isEmpty() ? QStringLiteral("(unknown)") : heldBy.right(12))
                    + " is still finishing its claim. This swap claims as soon as that one is final", "", ""};
    // Monero (TakerSellsLez only; the words are the Taker CLI's): the Node
    // locks the LEZ itself, so there is no Lock button. Claim authorises the
    // Maker's LEZ claim, whose signature hands the Taker the Monero key; the
    // refund is valid from the refund time until the Maker's punishment
    // lands, which it can send from the punish time: whichever lands first
    // ends the swap, and after a punishment the Monero stays locked.
    if (pair == QStringLiteral("Monero")) {
        const QString punish = "; from the punish time the Maker can punish, and if its punishment lands first it takes your LEZ and the Monero stays locked";
        if (nodeState == "awaiting_first_lock")
            return {"lock_pending", "LEZ lock pending", 20,
                    "Your Node is locking your LEZ (automatic, no Lock button); the desk follows it", "", ""};
        if (attentionReason == QStringLiteral("xmr_lez_lock_unconfirmed"))
            return {"attention_required", "LEZ lock not confirmed", 15,
                    "The Maker's funding cutoff passed before your LEZ lock was seen final: your Node keeps looking for it and refunds it from the refund time if it landed", "", ""};
        if (nodeState == "expired")
            return {"expired", "Expired", 100,
                    "Your LEZ was not locked before the Maker's funding cutoff: nothing of yours is locked and this take is over", "", ""};
        if (nodeState == "awaiting_second_lock")
            return {"awaiting_maker_lock", "Waiting for the Maker's Monero", 45,
                    "Your LEZ is locked; waiting for the Maker's Monero and its 10 confirmations", "", ""};
        if (nodeState == "claim_available" && availableAction == QStringLiteral("claim"))
            return {"claim_ready", "Your Monero claim is ready", 65,
                    "Your move — Claim " + theirs + " authorises the Maker's LEZ claim; its claim hands you the Monero key and your Node sweeps the Monero",
                    "claim_xmr", "Claim " + theirs};
        if (attentionReason == QStringLiteral("xmr_claim_sweep_in_doubt"))
            return {"attention_required", "Monero sweep in doubt", 90,
                    "The Monero sweep was started and not recorded, so it is never resent: recover it by hand from the wallet file the Node names", "", ""};
        if (nodeState == "claim_in_progress" && actorPhase == QStringLiteral("claim_authorizing"))
            return {"claiming_xmr", "Claiming: authorising the Maker's LEZ claim", 75,
                    "Your Node authorises the Maker's LEZ claim on LEZ (tag 14) and follows it to finality", "", ""};
        if (nodeState == "claim_in_progress" && actorPhase == QStringLiteral("sweeping"))
            return {"claiming_xmr", "Sweeping the Monero", 90,
                    "The Maker claimed the LEZ; your Node sweeps the Monero into your wallet", "", ""};
        if (nodeState == "claim_in_progress")
            return {"claiming_xmr", "Claim authorised", 80,
                    "Waiting for the Maker to claim the LEZ (tag 15), which hands you the Monero key", "", ""};
        if (attentionReason == QStringLiteral("refund_window_closing") && availableAction == QStringLiteral("refund"))
            return {"attention_required", "Refund window closing", 70,
                    "The refund window is half over: Refund " + mine + " now" + punish, "refund_lez", "Refund " + mine};
        if (attentionReason == QStringLiteral("xmr_refund_racing_punishment") && availableAction == QStringLiteral("refund"))
            return {"attention_required", "Punish time passed", 75,
                    "Refund " + mine + " now: your refund still lands until the Maker's punishment does, and whichever lands first takes your LEZ",
                    "refund_lez", "Refund " + mine};
        if (attentionReason == QStringLiteral("xmr_maker_did_not_claim") && availableAction == QStringLiteral("refund"))
            return {"attention_required", "The Maker did not claim", 70,
                    "The Maker did not claim before the refund time, so it no longer can: Refund " + mine + " before the punish time" + punish,
                    "refund_lez", "Refund " + mine};
        if (availableAction == QStringLiteral("refund"))
            return {"refund_ready", "Refund window open", 60,
                    "Refund " + mine + " (tag 16) before the punish time" + punish, "refund_lez", "Refund " + mine};
        if (nodeState == "refund_in_progress")
            return {"refunding", "LEZ refund sent", 80, "Your LEZ refund is sent; your Node sends it again until it is final", "", ""};
        if (attentionReason == QStringLiteral("xmr_refund_not_final_by_punish_time"))
            return {"attention_required", "Refund not final", 0,
                    "Your LEZ refund was sent and did not land before the punish time: your Node sends it again until it is final; if the Maker's punishment lands first, it takes your LEZ", "", ""};
        if (attentionReason == QStringLiteral("xmr_maker_claim_scan_failing"))
            return {"attention_required", "Cannot look for the Maker's claim", 90,
                    "Your Node cannot read LEZ for the Maker's claim: if the Maker claimed before the refund time, the Monero is yours to sweep once it can again", "", ""};
        if (nodeState == "punished")
            return {"punished", "Punished", 100,
                    "The Maker's punishment landed before a refund: your LEZ is the Maker's, and the Monero stays locked", "", ""};
    }
    if (pair == QStringLiteral("Zcash")) {
        // The Taker Node has no lock RPC for ZEC: its supervisor drives the
        // actor's first lock itself (the LEZ escrow when the Taker sells LEZ,
        // the Zcash HTLC when it sells ZEC), so the desk reports it rather
        // than offering a button that cannot work.
        if (nodeState == "awaiting_first_lock")
            return {"lock_pending", myChain + " lock pending", 20,
                    sellsBitcoin ? "Your Node's supervisor funds the Zcash HTLC on its own; the desk follows it"
                                 : "Your Node's supervisor submits the LEZ escrow lock on its own; the desk follows it", "", ""};
        // Between the Taker's lock and the Maker's the Node reports
        // awaiting_second_lock with no action while the Maker is still in
        // time to lock (the generic row below); it offers Refund there only
        // once the Taker's claim window has closed with no Maker lock seen.
        // The Taker locks first, holds the secret and claims the Maker-funded
        // leg first in both directions: selling LEZ, the Maker funds Zcash and
        // the Taker claims it; selling ZEC, the Maker funds the LEZ escrow and
        // the Taker claims it. The Maker's refund of its leg comes first.
        // With both legs locked and the Taker's claim window closed with
        // nothing sent (the Node says so), the claim is no longer offered and
        // the refund is the settlement (FINDINGS 26). Not "waiting for the
        // Maker's lock": the Maker locked long ago.
        // The Maker's leg is already back (its refund ran first); the Taker's
        // refund of its own leg is the one left (Zcash rows only).
        if (nodeState == "refund_available" && availableAction == QStringLiteral("refund")
            && actorPhase == QStringLiteral("maker_leg_refunded"))
            return {"refund_ready", "Maker's " + theirChain + " refunded", 75,
                    "Refund recovers your " + mine, refundAction, "Refund " + mine};
        // The Taker's refund needs only its own deadline (selling ZEC the
        // Zcash refund height, selling LEZ the LEZ refund time), not the
        // Maker's earlier refund, and the Taker's actor records that refund
        // only once it recovers: the row says neither "the Maker refunds" nor
        // "waiting for" it, which read wrong once the Maker's leg was back.
        if (nodeState == "refund_available" && availableAction == QStringLiteral("refund") && claimWindowClosed)
            return {"refund_ready", "Claim window closed", 70,
                    sellsBitcoin ? "Refund recovers your " + mine + " at the refund height; the Maker's LEZ refund needs nothing from you"
                                 : "Refund recovers your " + mine + " at the LEZ refund time; the Maker's Zcash refund needs nothing from you",
                    refundAction, "Refund " + mine};
        // No Maker lock was seen before the Taker's claim window closed: the
        // Node offers the refund of the Taker's own leg, which lands at its
        // deadline. The Node offers no refund while the Maker can still lock.
        if (nodeState == "refund_available" && availableAction == QStringLiteral("refund"))
            return {"refund_ready", "The Maker did not lock in time", 60,
                    sellsBitcoin ? "Refund recovers your " + mine + " at the refund height"
                                 : "Refund recovers your " + mine + " at the LEZ refund time",
                    refundAction, "Refund " + mine};
        // The Taker's own refund is in flight or back; the Maker's refund of
        // its leg is the earlier one and the Node observes it. The Maker
        // missed nothing: both legs were locked and the Taker refunded by choice.
        const QString refundDetail = sellsBitcoin
            ? "Your Zcash refund is admitted; your Node broadcasts it at the refund height and follows it to a block"
            : "Your LEZ refund is admitted; your Node submits it at the LEZ refund time and follows it to finality";
        if (nodeState == "refund_in_progress" && actorPhase == QStringLiteral("maker_leg_refunded"))
            return inFlight("refunding", "Refunding " + myChain + " · the Maker's " + theirChain + " is already back", 75,
                            refundDetail, refundAction, "Resubmit refund");
        if (nodeState == "refund_in_progress")
            return inFlight("refunding", "Refunding " + myChain, 70, refundDetail, refundAction, "Resubmit refund");
        // ZEC is a hashlock, not an adaptor signature: the Taker's claim of
        // the Maker-funded leg reveals the secret and the Maker's follow-up
        // claim completes the swap (selling ZEC: the Taker claims LEZ, the
        // Maker Zcash; selling LEZ: the Taker claims Zcash, the Maker LEZ).
        if (nodeState == "claim_available")
            return {"claim_ready", "Your " + theirChain + " claim is ready", 70,
                    sellsBitcoin ? "Your move — Claim " + theirs + " reveals the secret the Maker needs for its Zcash claim"
                                 : "Your move — Claim " + theirs + " spends the Maker's Zcash HTLC and reveals the secret the Maker needs for its LEZ claim",
                    claimAction, "Claim " + theirs};
        // The submitted claim is the Taker's revealing claim: the Node keeps
        // it in flight and re-drives it until final, so the row has nothing to
        // offer (it read "Retry claim" under NEEDS YOU while the claim was
        // landing). Once it is final the Maker's follow-up claim is awaited.
        // Admitted but held by the actor until the Zcash funding is deep
        // enough (issue #130): nothing was sent yet.
        if (nodeState == "claim_in_progress" && wait.holds
            && wait.kind == QStringLiteral("zcash_funding_confirmations"))
            return {sellsBitcoin ? "claiming_lez" : "claiming_zec", "Claim queued", 80, wait.text, "", ""};
        if (nodeState == "claim_in_progress" && sellsBitcoin)
            return {"claiming_lez", "LEZ claim submitted", 85,
                    "Your Node follows the claim to finality; the Maker's follow-up Zcash claim completes the swap", "", ""};
        if (nodeState == "claim_in_progress" && actorPhase == QStringLiteral("claim_evidence_available"))
            return {"claiming_zec", "Waiting for the Maker's LEZ claim", 90,
                    "Your Zcash claim is final and revealed the secret; the Maker's LEZ claim completes the swap", "", ""};
        if (nodeState == "claim_in_progress")
            return {"claiming_zec", "Zcash claim submitted", 85,
                    "Your Node follows the claim to finality; the Maker's follow-up LEZ claim completes the swap", "", ""};
    }
    // A refund already submitted keeps its refund action (offered as "Resubmit
    // refund" once it looks stuck; the ZEC projection does this through the
    // refunded-leg phases); that row is "Refund submitted" below, never a
    // missed lock window.
    if (availableAction == QStringLiteral("refund") && nodeState != "refund_available"
        && nodeState != "refund_in_progress")
        return {"refund_ready", "The Maker missed its lock window", 60,
                "Your Node offers the recovery path; nothing else can happen on this swap",
                refundAction, "Refund " + mine};
    if (nodeState == "not_activated" || nodeState == "initiating")
        return {"preparing", "Preparing the swap", 10,
                "Reservation, funding plan, signing ceremony and actor activation run inside your Node", "", ""};
    if (nodeState == "awaiting_first_lock") {
        if (!locked)
            return {"lock_ready", "Your " + myChain + " lock is ready", 20,
                    // The lock can never be fee-bumped, so this is the one moment
                    // its fee can be declined; it used to be shown nowhere (#70).
                    sellsBitcoin
                        ? "Your move — Lock " + mine + " broadcasts the exact funding transaction your wallet signed"
                              + (lockFeeSat > 0 ? " · network fee " + QString::number(lockFeeSat) + " sat" : QString())
                        : "Your move — Lock " + mine + " submits the escrow initialization and funding your sidecar prepared",
                    sellsBitcoin ? "lock_" + foreignTag : "lock_lez", "Lock " + mine};
        return {sellsBitcoin ? "locking_" + foreignTag : "locking_lez", myChain + " lock confirming", 35,
                "Your Node observes the lock; the Maker locks " + theirChain + " once it is confirmed", "", ""};
    }
    if (nodeState == "awaiting_second_lock")
        return {"awaiting_maker_lock", "Waiting for the Maker's " + theirChain + " lock", 50,
                "The Maker's Node locks " + theirChain + " automatically after your lock confirms", "", ""};
    if (nodeState == "both_legs_locked")
        return {"claim_window_closed", "Claim window closed", 55,
                "A claim can no longer land; your Node waits for the Maker's refund, then offers yours", "", ""};
    if (nodeState == "claim_available")
        return {"claim_ready", "Your " + theirChain + " claim is ready", 70,
                "Your move — Claim " + theirs + " reveals the adaptor secret the Maker needs for its " + myChain + " claim",
                claimAction, "Claim " + theirs};
    // An admitted action stays retryable: the Node replays it by request id
    // and re-drives the actor, so a stalled claim or refund has a way back
    // other than the CLI. It is offered only once the row looks stuck: a lone
    // "Retry claim" on a claim that was landing read as a failed claim (#112).
    if (nodeState == "claim_in_progress")
        return inFlight(sellsBitcoin ? "claiming_lez" : "claiming_" + foreignTag, theirChain + " claim submitted", 85,
                        "Your Node submitted the claim and follows it; the Maker's follow-up " + myChain
                            + " claim completes the swap",
                        claimAction, "Resubmit claim");
    if (nodeState == "completed")
        return {"completed", "Completed", 100, "Both legs settled on chain", "", ""};
    if (nodeState == "refund_available")
        return {"refund_ready", "Refund available", 60,
                "The Maker did not lock in time; you may recover your " + myChain, refundAction, "Refund " + mine};
    if (nodeState == "refund_in_progress")
        return inFlight("refunding", "Refund submitted", 80,
                        "Your Node follows the refund; it lands once its timelock allows",
                        refundAction, "Resubmit refund");
    if (nodeState == "refunded")
        return {"refunded", "Refunded", 100, "Your " + myChain + " came back", "", ""};
    return {"attention_required", "Needs attention", 0,
            "The actor reports a state the desk cannot advance"
                + (attentionReason.isEmpty() ? QString() : " (" + attentionReason + ")") + "; inspect it from the CLI", "", ""};
}

// The Maker's desk states from its supervised actor's observation. Selling
// LEZ the Maker funds the LEZ escrow and claims Bitcoin; selling Bitcoin it
// locks Bitcoin and claims LEZ. The actor's `next_action` names recovery
// once the Maker's lock window is gone.
SwapRow makerRow(const QString& phase, const QString& nextAction, const QString& scheduleState,
                 const QString& direction, const QString& pair, const QString& failureClass, bool claimSent,
                 const QString& attentionReason = QString(), const QString& heldBy = QString())
{
    const bool sellsLez = direction == QStringLiteral("taker_sells_foreign");
    const QString foreignChain = pair == QStringLiteral("Zcash") ? "Zcash" : "Bitcoin";
    const QString foreignTag = pair == QStringLiteral("Zcash") ? "zec" : "btc";
    const QString myChain = sellsLez ? "LEZ" : foreignChain;      // what this Maker locks
    const QString theirChain = sellsLez ? foreignChain : "LEZ";   // what the Taker locks and the Maker claims
    // A refunded leg is reported before any recovery routing (the actor still
    // names the Taker's recovery as what is left to observe, which is not a
    // missed lock window), but one refunded leg is not an unwound swap: until
    // the actor is terminal the other leg is still owed. This desk once read
    // "100% refunded" over a Taker whose LEZ never came back.
    const bool unwound = scheduleState == QStringLiteral("terminal");
    if (phase == "refunded" || (unwound && (phase == "maker_leg_refunded" || phase == "taker_leg_refunded")))
        return {"refunded", "Refunded", 100, "The swap was unwound", "", ""};
    // A failed row is never polled again, so every "waiting" line below would
    // be a lie about it: on the public testnet a Maker failed at its own lock
    // kept reading "Funding the LEZ escrow" while the Taker claimed (#67).
    if (scheduleState == "failed" && phase != "completed")
        return {"failed", "Actor stopped", 0,
                "The supervisor gave up on this swap (" + (failureClass.isEmpty() ? QStringLiteral("no reason recorded") : failureClass)
                    + "); queue a claim or refund from the CLI to resume it", "", ""};
    // Monero (TakerSellsLez): the Maker funds Monero once the Taker's LEZ
    // lock is final, claims LEZ once the Taker authorises it, sweeps its
    // Monero back after the Taker's LEZ refund, and takes the LEZ (punish)
    // when the Taker misses its refund window; its Monero then stays at the
    // shared address for good (ADR 0217: tag 17 reveals no share).
    if (pair == QStringLiteral("Monero")) {
        if (phase == "offered")
            return {"awaiting_taker_lock", "Offered · waiting for the Taker's LEZ lock", 20,
                    "Your Node funds Monero once the Taker's LEZ lock is final; nothing to click", "", ""};
        if (phase == "taker_lock_confirmed")
            return {"funding_xmr", "Taker's LEZ lock seen · funding Monero", 45,
                    "Your Node funds the Monero leg on its own before the funding cutoff; on Stagenet its 10 confirmations then take about 25 minutes", "", ""};
        if (phase == "maker_funding_in_doubt")
            return {"attention_required", "Monero funding in doubt", 45,
                    "Your Node sent the Monero funding and does not see it confirmed in time (past the funding cutoff on regtest, past the claim deadline on Stagenet, whose 10 confirmations take about 25 minutes); it is never resent. Check the Monero wallet and the Node log", "", ""};
        if (phase == "both_legs_locked")
            return {"awaiting_taker_claim", "Monero funded · waiting for the Taker's claim", 65,
                    "The Taker authorises your LEZ claim, or refunds its LEZ from the refund time", "", ""};
        if (phase == "claim_evidence_available")
            return {"claiming_lez", "Claiming LEZ", 85,
                    "The Taker authorised your LEZ claim; your Node claims the LEZ, which hands the Taker the Monero key", "", ""};
        if (phase == "maker_recovery_available" && nextAction == QStringLiteral("refund_monero"))
            return {"recovering", "Refund sweep: recovering your Monero", 75,
                    "The Taker refunded its LEZ; your Node sweeps the Monero back into your wallet", "", ""};
        if (phase == "maker_recovery_available")
            return {"recovering", "Punish available: taking the Taker's LEZ", 75,
                    "The Taker did not refund before the punish time; your Node takes its LEZ, and your Monero stays at the swap's shared address for good: no step of the swap returns it", "", ""};
        if (phase == "punished")
            return {"punished", "Punished", 100, "Your Node took the Taker's LEZ; your Monero stays at the swap's shared address for good: no step of the swap returns it", "", ""};
        if (phase == "expired")
            return {"expired", "Expired", 100, "The funding cutoff passed with none of your Monero funded; nothing of yours is at stake", "", ""};
    }
    // The Node named why its actor is backing off: the account holds less LEZ
    // than the lot (TakerSellsForeign, where this Maker is the LEZ depositor).
    // Nothing to click: the next attempt funds the escrow once the account is.
    if (attentionReason == QStringLiteral("lez_depositor_balance_insufficient"))
        return {"attention_required", "LEZ balance too low to fund this swap", 45,
                "Your Node's account holds less LEZ than this swap's lot; fund it and the next attempt funds the escrow on its own", "", ""};
    // The Maker's LEZ lock was re-planned five times and its nonce was taken
    // again by another swap of the same account; nothing is on the chain.
    if (attentionReason == QStringLiteral("lez_first_lock_replan_exhausted"))
        return {"attention_required", "LEZ lock stopped: nonce taken five times", 45,
                "Other swaps of your Node's account kept taking this swap's LEZ nonce; nothing was locked and the Taker refunds at the deadline", "", ""};
    // One revealing LEZ claim is in flight per Node until it is final; this
    // swap's claim waits behind another's and its own LEZ refund time is near.
    if (attentionReason == QStringLiteral("lez_revealing_claim_held_near_refund"))
        return {"attention_required", "LEZ claim waiting near its deadline", 80,
                "Your Node sends one LEZ claim at a time; swap " + (heldBy.isEmpty() ? QStringLiteral("(unknown)") : heldBy.right(12))
                    + " is still finishing its claim. This swap claims as soon as that one is final", "", ""};
    if (phase == "maker_leg_refunded")
        return {"refunding", "Refunding", 80,
                "Your " + myChain + " lock came back; the Taker's " + theirChain + " refund is still owed", "", ""};
    if (phase == "taker_leg_refunded")
        return {"refunding", "Refunding", 80,
                "The Taker's " + theirChain + " lock came back; your " + myChain + " refund follows", "", ""};
    if (nextAction == QStringLiteral("recover_taker_leg"))
        return {"recovering", "Lock window missed", 55,
                "Your Node could not lock in time; it recovers once the Taker's refund is final", "", ""};
    if (nextAction == QStringLiteral("recover_maker_leg"))
        return {"recovering", "Claim window closed", 55,
                "The Taker's claim can no longer land; your Node refunds its " + myChain + " lock", "", ""};
    // ZEC (TakerSellsLez): the Maker funds Zcash second; the Taker claims it
    // first and reveals the secret, and the Maker claims LEZ with it on its
    // own. Past the Taker's claim window the Maker's Zcash refund is the
    // earlier one; its Node still watches for a late Taker claim meanwhile.
    if (nextAction == QStringLiteral("refund_zcash"))
        return {"recovering", "Refunding Zcash", 55,
                phase == "both_legs_locked"
                    ? "The Taker's Zcash claim window closed; your Node refunds its Zcash lock at the refund height and still takes a late claim's secret to LEZ"
                    : "The Taker's LEZ came back; your Node refunds its Zcash lock once the refund height is reached",
                "", ""};
    if (pair == QStringLiteral("Zcash") && !sellsLez && phase == "claim_evidence_available")
        return {"claiming_lez", claimSent ? "LEZ claim sent" : "Claiming LEZ", 85,
                claimSent ? "Your Node sent its LEZ claim with the secret the Taker's Zcash claim revealed; the swap completes when it confirms"
                          : "The Taker's Zcash claim revealed the secret; your Node claims the LEZ escrow with it", "", ""};
    if (phase == "offered" || phase == "awaiting_taker_confirmations")
        return {"awaiting_taker_lock", "Waiting for the Taker's " + theirChain + " lock", 20,
                "Your Node observes " + theirChain + "; nothing to click", "", ""};
    if (phase == "taker_lock_confirmed" || phase == "awaiting_maker_confirmations")
        return {sellsLez ? "funding_lez" : "locking_" + foreignTag, sellsLez ? "Funding the LEZ escrow" : "Locking " + foreignChain, 45,
                "Your Node locks " + myChain + " automatically now that the Taker's " + theirChain + " lock is confirmed", "", ""};
    // The Taker claims what this Maker locked (myChain); its own lock is the
    // other asset. Selling LEZ the Maker waits for the Taker's LEZ claim.
    if (phase == "both_legs_locked")
        return {"awaiting_taker_claim", "Waiting for the Taker's " + myChain + " claim", 65,
                "The Taker's revealing claim is the next step", "", ""};
    // Sent and waiting to confirm is most of this phase's life on a public
    // network; saying so is what tells a waiting Maker from a hung one.
    if (phase == "claim_evidence_available")
        return {sellsLez ? "claiming_" + foreignTag : "claiming_lez", claimSent ? theirChain + " claim sent" : "Claiming " + theirChain, 85,
                claimSent ? "Your Node sent its " + theirChain + " claim; the swap completes when it confirms"
                          : "Your Node claims " + theirChain + " with the revealed secret", "", ""};
    if (phase == "completed")
        return {"completed", "Completed", 100, "Both legs settled on chain", "", ""};
    return {"preparing", "Preparing", 10, "The actor has not observed a chain yet", "", ""};
}

// The countersigned schedule as the desk shows it beside a running swap,
// named from this role's side. The Maker's leg is locked second and refunds
// first; the Taker's leg refunds later, and the Bitcoin refund script path
// also waits for a height.
QJsonArray timelineFor(const QJsonObject& terms, const QString& role)
{
    if (terms.isEmpty()) return {};
    const bool maker = role == QStringLiteral("maker");
    const auto moment = [&terms](const char* label, const char* key) {
        return QJsonObject{{"label", QString::fromLatin1(label)},
                           {"at_unix_seconds", terms.value(QLatin1String(key))}};
    };
    return QJsonArray{
        moment(maker ? "Your lock by" : "Maker locks by", "maker_second_lock_cutoff_unix_seconds"),
        moment(maker ? "Your refund by" : "Maker refunds by", "earlier_refund_latest_unix_seconds"),
        moment(maker ? "Taker refund from" : "Your refund from", "later_refund_earliest_unix_seconds"),
        // The refund is a CSV spend: it matures that many blocks after the lock
        // confirms, so the planned height is only the earliest it can be.
        QJsonObject{{"label", "BTC refund no earlier than"}, {"height", terms.value("bitcoin_refund_height")}},
    };
}

// "0.02300000 BTC ↔ 2,300 LEZ" from the agreement's amounts.
QString amountsDisplay(const QJsonObject& terms)
{
    if (terms.isEmpty()) return {};
    return formatBtc(integerField(terms, "bitcoin_value_sat")) + QStringLiteral(" ↔ ")
        + formatLez(integerField(terms, "lez_amount"));
}

// The swap's on-chain effects as the Node's actor recorded them, each with
// the local explorer address for its chain.
QJsonArray effectsFor(const QJsonArray& effects)
{
    QJsonArray rows;
    for (const QJsonValue& candidate : effects) {
        const QJsonObject effect = candidate.toObject();
        const QString chain = effect.value("chain").toString();
        const QString id = effect.value("transaction_id").toString();
        rows.append(QJsonObject{
            {"kind", effect.value("kind")},
            {"kind_display", effect.value("kind").toString().replace('_', ' ')},
            {"chain", chain},
            {"transaction_id", id},
            {"confirmations", effect.value("confirmations")},
            {"pending", effect.value("pending").toBool()},
            // The stack runs explorers for Bitcoin and LEZ; Zcash has none here.
            {"explorer_url", chain == QStringLiteral("Bitcoin") ? QJsonValue("http://127.0.0.1:3002/tx/" + id)
                             : chain == QStringLiteral("LEZ") ? QJsonValue("http://127.0.0.1:3003/#/tx/" + id)
                                                              : QJsonValue()},
        });
    }
    return rows;
}

QJsonObject swapRowObject(const SwapRow& row, const QString& swapId, const QString& offerId,
                          const QString& direction, const QString& pair, const QString& makerLabel,
                          const QString& takerLabel, const QString& role, qint64 generation,
                          const QJsonObject& terms, const QString& fill, const QJsonArray& effects,
                          const QString& privacyGuidance = QString())
{
    const bool canAct = !row.action.isEmpty();
    // The Node's privacy guidance on a ZEC swap: a transparent claim is public.
    const QString privacy = privacyGuidance == QStringLiteral("shield_received_transparent_zec_separately")
        ? QStringLiteral("After a transparent ZEC claim, move funds to a shielded wallet address.")
        : QString();
    return QJsonObject{
        {"ui_swap_id", swapId},
        {"protocol_swap_id", swapId},
        {"offer_id", offerId},
        {"maker_wallet_label", makerLabel},
        {"taker_wallet_label", takerLabel},
        {"direction", direction},
        {"direction_display", directionDisplay(direction, pair)},
        {"pair", pair},
        {"pair_symbol", pairSymbol(pair)},
        {"privacy_display", privacy.isEmpty() ? QJsonValue() : QJsonValue(privacy)},
        {"state", row.state},
        {"state_label", row.label},
        {"progress_percent", row.percent},
        {"progress_detail", row.detail},
        {"eta_display", QJsonValue()},
        {"action_required", canAct ? QJsonValue(row.action) : QJsonValue()},
        {"action_role", canAct ? QJsonValue(role) : QJsonValue()},
        {"action_label", canAct ? QJsonValue(row.actionLabel) : QJsonValue()},
        {"can_act", canAct},
        {"progress_generation", generation},
        {"amounts_display", amountsDisplay(terms)},
        {"fill_display", fill},
        {"required_bitcoin_confirmations", terms.value("required_bitcoin_confirmations")},
        {"timeline", timelineFor(terms, role)},
        {"run_id", QJsonValue()},
        {"completed_at", QJsonValue()},
        {"effects", effectsFor(effects)},
    };
}

// The role's own wallets as the Node reports them (`*_wallet_balances_v1`):
// its Bitcoin Core wallet and its LEZ owner account. A balance the Node could
// not read shows as a dash rather than a number.
QJsonObject walletEntry(const QString& id, const QString& label, const QString& role,
                        int pending, int active, int needsAction, const QJsonObject& balances)
{
    const QJsonObject bitcoin = balances.value("bitcoin").toObject();
    const QJsonObject lez = balances.value("lez").toObject();
    const bool bitcoinKnown = bitcoin.value("state").toString() == QStringLiteral("available");
    const bool lezKnown = lez.value("state").toString() == QStringLiteral("available");
    const qint64 trusted = integerField(bitcoin, "trusted_sat");
    const qint64 pendingSats = integerField(bitcoin, "untrusted_pending_sat");
    const qint64 lezUnits = integerField(lez, "balance_atomic_units");
    QString bitcoinDisplay = bitcoinKnown ? formatBtc(trusted) : QStringLiteral("— BTC");
    if (bitcoinKnown && pendingSats > 0) bitcoinDisplay += " (+" + formatBtc(pendingSats) + " pending)";
    return QJsonObject{
        {"id", id}, {"label", label}, {"role", role},
        {"network", role == "maker" ? "LEZ private local" : "Bitcoin Core regtest"},
        {"accent", role == "maker" ? "violet" : "green"},
        {"pending_offers", pending}, {"active_swaps", active}, {"needs_action", needsAction},
        {"btc_state", bitcoin.value("state")},
        {"btc_wallet", bitcoin.value("wallet")},
        {"btc_trusted_sat", trusted},
        {"btc_pending_sat", pendingSats},
        {"btc_display", bitcoinDisplay},
        {"lez_state", lez.value("state")},
        {"lez_account", lez.value("owner_account_base58")},
        {"lez_units", lezUnits},
        {"lez_display", lezKnown ? formatLez(lezUnits) : QStringLiteral("— LEZ")},
    };
}

// The Node's balance reply, or an empty object when it cannot answer.
QJsonObject walletBalances(const LocalJsonRpcClient& rpc, const char* method, const char* request)
{
    const Reply reply = decode(rpc.call(QString::fromLatin1(method), QString::fromLatin1(request)));
    return reply.ok ? reply.result.toObject() : QJsonObject{};
}

bool exactUnsigned(const QString& value, qulonglong& result)
{
    bool ok = false;
    result = value.toULongLong(&ok, 10);
    return ok && result <= 9007199254740991ULL && QString::number(result) == value;
}

QString nodeFailure(const Reply& reply, const QString& fallback)
{
    return failure(reply.code.isEmpty() ? QStringLiteral("node_failure") : reply.code,
                   reply.message.isEmpty() ? fallback : reply.message);
}

} // namespace

Reply decode(const QString& envelope)
{
    Reply reply;
    QJsonParseError error;
    const QJsonDocument document = QJsonDocument::fromJson(envelope.toUtf8(), &error);
    if (error.error != QJsonParseError::NoError || !document.isObject()) {
        reply.code = QStringLiteral("invalid_response");
        reply.message = QStringLiteral("The Node returned an unreadable reply");
        return reply;
    }
    const QJsonObject object = document.object();
    reply.ok = object.value("ok").toBool(false);
    reply.result = object.value("result");
    reply.code = object.value("code").toString();
    reply.message = object.value("message").toString();
    return reply;
}

QString failure(const QString& code, const QString& message)
{
    return compact({{"ok", false}, {"code", code}, {"message", message}});
}

QString success(const QJsonValue& result)
{
    return compact({{"ok", true}, {"result", result}});
}

// ---------------------------------------------------------------- Taker ---

namespace {

QJsonArray takerOffers(const LocalJsonRpcClient& rpc, Reply* error)
{
    const Reply listed = decode(rpc.call("taker_offer_list_v1", "{\"schema_version\":1}"));
    if (!listed.ok) {
        if (error) *error = listed;
        return {};
    }
    return listed.result.toObject().value("offers").toArray();
}

QJsonObject takerSnapshotObject(const LocalJsonRpcClient& rpc, const TakerWallet& wallet,
                                const QSet<QString>& lockedSwaps, Reply* error,
                                const QJsonArray& logosOffers = {})
{
    QJsonArray orderBook;
    QJsonObject offersById;
    QJsonArray offers = takerOffers(rpc, error);
    for (const QJsonValue& logos : logosOffers) offers.append(logos);
    for (const QJsonValue& candidate : offers) {
        const QJsonObject view = candidate.toObject();
        const QJsonObject offer = view.value("offer").toObject();
        if (!nodePair(offer.value("pair_configuration").toObject().value("route").toObject().value("pair").toString())) continue;
        offersById.insert(offer.value("id").toString(), view);
        orderBook.append(offerRow(offer, QStringLiteral("pending"), QStringLiteral("Munich Vault 01")));
    }
    if (error && !error->code.isEmpty() && !error->ok) return {};

    QJsonArray swaps;
    int active = 0, needsAction = 0, completed = 0;
    const Reply listed = decode(rpc.call("taker_swap_list_v1", "{\"schema_version\":1}"));
    if (listed.ok) {
        for (const QJsonValue& candidate : listed.result.toObject().value("swaps").toArray()) {
            const QJsonObject swap = candidate.toObject();
            const QString pair = swap.value("route").toObject().value("pair").toString();
            if (!nodePair(pair)) continue;
            const QString swapId = swap.value("swap_id").toString();
            const QString direction = directionName(swap.value("route").toObject().value("direction").toString());
            const QString nodeState = swap.value("state").toString();
            const SwapWait wait = swapWait(swap.value("last_outcome").toObject(), QStringLiteral("taker"));
            SwapRow row = takerRow(nodeState, swap.value("available_action").toString(),
                                         lockedSwaps.contains(swapId), direction, pair,
                                         formatForeign(pair, integerField(swap, "foreign_units")),
                                         formatLez(integerField(swap, "lez_units")),
                                         integerField(swap, "bitcoin_lock_fee_sat"),
                                         swap.value("attention_reason").toString(),
                                         swap.value("revealing_claim_held_by").toString(),
                                         swap.value("claim_window_closed").toBool(),
                                         swap.value("actor_phase").toString(),
                                         secondsInState(QStringLiteral("taker"), swapId, nodeState),
                                         swap.value("last_failure_class").toString(),
                                         integerField(swap.value("terms").toObject(), "later_refund_earliest_unix_seconds"),
                                         wait);
            // A running row that asks nothing of the owner says what its
            // actor waits for, when the Node names it.
            if (!wait.text.isEmpty() && waitSpeaksFor(row.state, row.action)) row.detail = wait.text;
            // A Monero swap on Stagenet names its network and its real waits:
            // 2-minute blocks, ten confirmations for the Maker's funding and
            // ten more before the swept Monero is spendable (the devnet's
            // regtest mines them in seconds and says nothing more).
            if (pair == QStringLiteral("Monero") && swap.value("monero_network").toString() == QStringLiteral("stagenet")) {
                row.label += QStringLiteral(" · Monero Stagenet");
                if (row.state == QStringLiteral("awaiting_maker_lock"))
                    row.detail += QStringLiteral("; on Stagenet the funding and its 10 confirmations take about 25 minutes, longer on a slow stretch");
                else if (row.state == QStringLiteral("claiming_xmr"))
                    row.detail += QStringLiteral("; on Stagenet the swept Monero is spendable after 10 more confirmations, about 20 minutes");
                else if (row.state == QStringLiteral("claim_ready"))
                    row.detail += QStringLiteral("; on Stagenet the Maker's claim and your sweep follow within minutes, the sweep's 10 confirmations take about 20 more");
            }
            // A Monero sweep in doubt: the Node names the wallet that holds the spend key.
            if (swap.value("attention_reason").toString() == QStringLiteral("xmr_claim_sweep_in_doubt"))
                row.detail += " (" + swap.value("status_detail").toString() + ")";
            swaps.append(swapRowObject(row, swapId, swap.value("offer_id").toString(), direction, pair,
                                       QStringLiteral("Munich Vault 01"), wallet.label, QStringLiteral("taker"),
                                       static_cast<qint64>(swap.value("progress_generation").toDouble()),
                                       swap.value("terms").toObject(), QString(),
                                       swap.value("effects").toArray(),
                                       swap.value("privacy_guidance").toString()));
            if (row.state == "completed") ++completed;
            else if (row.state != "refunded" && row.state != "expired" && row.state != "punished") ++active;
            if (!row.action.isEmpty()) ++needsAction;
        }
    }
    return QJsonObject{
        {"schema_version", 2},
        {"kind", "node_btc_market"},
        {"role", "taker"},
        {"selected_wallet_id", wallet.id},
        {"wallets", QJsonArray{walletEntry(wallet.id, wallet.label, "taker", 0, active, needsAction,
                                           walletBalances(rpc, "taker_wallet_balances_v1", "{\"schema_version\":1}"))}},
        {"inventory", QJsonArray{}},
        {"order_book", orderBook},
        {"swaps", swaps},
        {"latest_balance_evidence", QJsonValue()},
        {"summary", QJsonObject{{"pending_offers", orderBook.size()}, {"accepted_swaps", swaps.size()},
                                {"completed_swaps", completed}}},
        {"runner_ready", true},
        {"runner_busy", false},
        {"runner_detail", "Both Nodes settle swaps themselves; no runner is involved"},
    };
}

} // namespace

QString takerSnapshot(const LocalJsonRpcClient& rpc, const TakerWallet& wallet,
                      const QSet<QString>& lockedSwaps, const QJsonArray& logosOffers)
{
    Reply error;
    const QJsonObject snapshot = takerSnapshotObject(rpc, wallet, lockedSwaps, &error, logosOffers);
    if (!error.code.isEmpty() && !error.ok) return nodeFailure(error, QStringLiteral("The Taker Node did not answer"));
    return success(snapshot);
}

QString takerTake(const LocalJsonRpcClient& rpc, const LocalJsonRpcClient& slowRpc,
                  const TakerWallet& wallet, const QString& requestId, const QString& offerId,
                  qint64 foreignUnits, const QSet<QString>& lockedSwaps,
                  const QJsonArray& logosOffers)
{
    Reply error;
    QJsonObject selected;
    QJsonArray offers = takerOffers(rpc, &error);
    for (const QJsonValue& logos : logosOffers) offers.append(logos);
    for (const QJsonValue& candidate : offers) {
        const QJsonObject view = candidate.toObject();
        if (view.value("offer").toObject().value("id").toString() == offerId) selected = view;
    }
    if (!error.code.isEmpty() && !error.ok) return nodeFailure(error, QStringLiteral("The Taker Node did not answer"));
    if (selected.isEmpty()) return failure(QStringLiteral("offer_unavailable"), QStringLiteral("That offer is no longer live"));
    const QJsonObject offer = selected.value("offer").toObject();
    const QJsonObject configuration = offer.value("pair_configuration").toObject();
    // The Node enforces the bounds at reservation; the exact quote is what it
    // expects to be told.
    qint64 lez = 0;
    if (!quoteLez(offer.value("price").toObject(), foreignUnits, lez)) {
        return failure(QStringLiteral("nonintegral_quote"),
                       QStringLiteral("That amount does not quote to whole LEZ units at the offer's price"));
    }
    QJsonObject request{
        {"schema_version", 1}, {"request_id", requestId}, {"offer_id", offerId},
        {"route", configuration.value("route")}, {"maker_identity", selected.value("maker_identity")},
        {"signed_envelope_sha256", selected.value("signed_envelope_sha256")},
        {"foreign_units", foreignUnits}, {"expected_lez_units", lez}};
    if (selected.contains("announcement_base64"))
        request.insert("logos_offer_announcement_base64", selected.value("announcement_base64"));
    const Reply initiated = decode(slowRpc.call("taker_swap_initiate_v1", compact(request)));
    if (!initiated.ok) return nodeFailure(initiated, QStringLiteral("The Taker Node could not take the offer"));
    Reply refreshError;
    QJsonObject snapshot = takerSnapshotObject(rpc, wallet, lockedSwaps, &refreshError, logosOffers);
    snapshot.insert("taken", initiated.result);
    return success(snapshot);
}

QString takerAction(const LocalJsonRpcClient& rpc, const LocalJsonRpcClient& slowRpc,
                    const TakerWallet& wallet, const QString& requestId, const QString& swapId,
                    const QString& action, QSet<QString>& lockedSwaps)
{
    Reply outcome;
    // `lock_btc` / `lock_lez` is the role's first lock on whichever chain it
    // sells; `claim_*` and `refund_*` are the generation-fenced terminal actions.
    if (action == QStringLiteral("lock_btc") || action == QStringLiteral("lock_lez")) {
        outcome = decode(slowRpc.call("taker_swap_lock_v1", compact({{"schema_version", 1}, {"swap_id", swapId}})));
        if (outcome.ok) lockedSwaps.insert(swapId);
    } else if (action.startsWith(QStringLiteral("claim_")) || action.startsWith(QStringLiteral("refund_"))) {
        const Reply monitored = decode(rpc.call("taker_swap_monitor_v1", compact({{"schema_version", 1}, {"swap_id", swapId}})));
        if (!monitored.ok) return nodeFailure(monitored, QStringLiteral("The swap could not be read"));
        const qint64 generation = static_cast<qint64>(monitored.result.toObject().value("progress_generation").toDouble());
        const char* method = action.startsWith(QStringLiteral("claim_")) ? "taker_swap_claim_v1" : "taker_swap_refund_v1";
        outcome = decode(slowRpc.call(QString::fromLatin1(method), compact({
            {"schema_version", 1}, {"request_id", requestId}, {"swap_id", swapId},
            {"expected_generation", generation}})));
    } else {
        return failure(QStringLiteral("invalid_btc_market_request"), QStringLiteral("That Taker action is not available"));
    }
    if (!outcome.ok) return nodeFailure(outcome, QStringLiteral("The Taker Node refused the action"));
    Reply refreshError;
    QJsonObject snapshot = takerSnapshotObject(rpc, wallet, lockedSwaps, &refreshError);
    snapshot.insert("action_result", outcome.result);
    return success(snapshot);
}

// ---------------------------------------------------------------- Maker ---

namespace {

QString makerOfferState(const QString& status)
{
    if (status == "active") return QStringLiteral("pending");
    if (status == "withdrawn") return QStringLiteral("withdrawn");
    if (status == "consumed" || status == "reserved") return QStringLiteral("taken");
    return status;
}

// One `{value, revision}` list entry per Bitcoin direction, keyed by the
// desk's direction name.
QHash<QString, QJsonObject> bitcoinRows(const Reply& listed)
{
    QHash<QString, QJsonObject> rows;
    if (!listed.ok) return rows;
    for (const QJsonValue& candidate : listed.result.toArray()) {
        const QJsonObject entry = candidate.toObject();
        const QJsonObject route = entry.value("value").toObject().value("route").toObject();
        if (route.value("pair").toString() == QStringLiteral("Bitcoin"))
            rows.insert(directionName(route.value("direction").toString()), entry);
    }
    return rows;
}

// The Node's stored terms per direction: what the compose card starts from.
// A direction without a stored price reports -1 lots, which the card treats
// as unset.
QJsonArray makerRoutes(const LocalJsonRpcClient& rpc)
{
    const QHash<QString, QJsonObject> pairs = bitcoinRows(decode(rpc.call("maker_pair_list", "{}")));
    const QHash<QString, QJsonObject> prices = bitcoinRows(decode(rpc.call("maker_local_price_list", "{}")));
    QJsonArray routes;
    for (auto it = pairs.cbegin(); it != pairs.cend(); ++it) {
        const QString& direction = it.key();
        const QJsonObject configuration = it.value().value("value").toObject();
        const QJsonObject price = prices.value(direction).value("value").toObject();
        routes.append(QJsonObject{
            {"direction", direction},
            {"minimum_foreign_units", integerField(configuration, "minimum_foreign_units")},
            {"maximum_foreign_units", integerField(configuration, "maximum_foreign_units")},
            {"offer_ttl_seconds", integerField(configuration, "offer_ttl_seconds")},
            {"lez_units_per_lot", integerField(price, "lez_units_per_lot")},
            {"foreign_units_per_lot", integerField(price, "foreign_units_per_lot")},
        });
    }
    return routes;
}

QJsonObject makerSnapshotObject(const LocalJsonRpcClient& rpc, const MakerWallet& wallet, Reply* error)
{
    QJsonArray inventory;
    int pending = 0;
    // The maximum each consumed offer allowed, by the swap that took it: how
    // much of the offer the Taker actually filled.
    QHash<QString, qint64> offeredBySwap;
    // Only what is rendered: the open offers, and the taken ones for each
    // swap's fill. A Node keeps every offer it ever published, and the expired
    // and withdrawn ones once pushed this snapshot past the RPC budget (#52).
    const Reply offers = decode(rpc.call("maker_offer_list", R"({"states":["active","reserved","consumed"]})"));
    if (!offers.ok) {
        if (error) *error = offers;
        return {};
    }
    for (const QJsonValue& candidate : offers.result.toArray()) {
        const QJsonObject record = candidate.toObject();
        const QJsonObject offer = record.value("offer").toObject();
        if (!nodePair(offer.value("pair_configuration").toObject().value("route").toObject().value("pair").toString())) continue;
        const QString state = makerOfferState(record.value("status").toString());
        QJsonObject row = offerRow(offer, state, wallet.label);
        row.insert("revision", record.value("revision"));
        row.insert("ui_swap_id", record.value("swap_id"));
        inventory.append(row);
        if (state == "pending") ++pending;
        if (state != "pending") offeredBySwap.insert(record.value("swap_id").toString(), integerField(offer.value("pair_configuration").toObject(), "maximum_foreign_units"));
    }
    QJsonArray swaps;
    int active = 0, completed = 0;
    const Reply history = decode(rpc.call("swap_history", "{}"));
    if (history.ok) {
        for (const QJsonValue& candidate : history.result.toArray()) {
            const QJsonObject swap = candidate.toObject();
            const QString pair = swap.value("pair").toString();
            if (!nodePair(pair)) continue;
            const QString swapId = swap.value("id").toString();
            const QString direction = directionName(swap.value("direction").toString());
            QString phase, nextAction, schedule, failureClass, attentionReason, heldBy;
            QJsonObject terms, lastOutcome;
            QJsonArray effects;
            const Reply monitored = decode(rpc.call("maker_actor_monitor_v1", compact({{"id", swapId}})));
            if (monitored.ok) {
                const QJsonObject result = monitored.result.toObject();
                schedule = result.value("schedule_state").toString();
                failureClass = result.value("last_failure_class").toString();
                attentionReason = result.value("attention_reason").toString();
                heldBy = result.value("revealing_claim_held_by").toString();
                lastOutcome = result.value("last_outcome").toObject();
                terms = result.value("terms").toObject();
                effects = result.value("effects").toArray();
                const QJsonObject observation = result.value("progress").toObject().value("observation").toObject();
                phase = observation.value("phase").toString();
                nextAction = observation.value("next_action").toString();
            }
            const qint64 taken = integerField(terms, "bitcoin_value_sat");
            const qint64 offered = offeredBySwap.value(swapId, -1);
            const QString fill = taken > 0 && offered > 0
                ? QString::number(100 * taken / offered) + "% of the " + formatBtc(offered) + " offered" : QString();
            bool claimSent = false;
            for (const QJsonValue& effect : effects)
                claimSent = claimSent || (effect.toObject().value("pending").toBool()
                                          && effect.toObject().value("kind").toString() == QStringLiteral("followup_claim"));
            SwapRow row = makerRow(phase, nextAction, schedule, direction, pair, failureClass, claimSent, attentionReason, heldBy);
            const SwapWait wait = swapWait(lastOutcome, QStringLiteral("maker"));
            if (!wait.text.isEmpty() && waitSpeaksFor(row.state, row.action)) row.detail = wait.text;
            swaps.append(swapRowObject(row, swapId, QString(), direction, pair, wallet.label,
                                       QStringLiteral("Zurich Wallet 01"), QStringLiteral("maker"), 0, terms, fill, effects));
            if (row.state == "completed") ++completed;
            else if (row.state != "refunded" && row.state != "failed" && row.state != "expired" && row.state != "punished") ++active;
        }
    }
    return QJsonObject{
        {"schema_version", 2},
        {"kind", "node_btc_market"},
        {"role", "maker"},
        {"selected_wallet_id", wallet.id},
        {"wallets", QJsonArray{walletEntry(wallet.id, wallet.label, "maker", pending, active, 0,
                                           walletBalances(rpc, "maker_wallet_balances_v1", "{}"))}},
        {"inventory", inventory},
        {"order_book", QJsonArray{}},
        {"swaps", swaps},
        {"latest_balance_evidence", QJsonValue()},
        {"summary", QJsonObject{{"pending_offers", pending}, {"accepted_swaps", swaps.size()},
                                {"completed_swaps", completed}}},
        {"routes", makerRoutes(rpc)},
        {"runner_ready", true},
        {"runner_busy", false},
        {"runner_detail", "Your Node's supervisor funds LEZ and claims Bitcoin itself"},
    };
}

qint64 revisionFor(const Reply& listed, const QString& pair, const QString& direction)
{
    for (const QJsonValue& candidate : listed.result.toArray()) {
        const QJsonObject entry = candidate.toObject();
        const QJsonObject route = entry.value("value").toObject().value("route").toObject();
        if (route.value("pair").toString() == pair
            && directionName(route.value("direction").toString()) == direction)
            return static_cast<qint64>(entry.value("revision").toDouble());
    }
    return -1;
}

} // namespace

QString makerSnapshot(const LocalJsonRpcClient& rpc, const MakerWallet& wallet)
{
    Reply error;
    const QJsonObject snapshot = makerSnapshotObject(rpc, wallet, &error);
    if (!error.code.isEmpty() && !error.ok) return nodeFailure(error, QStringLiteral("The Maker Node did not answer"));
    return success(snapshot);
}

QString makerPublish(const LocalJsonRpcClient& rpc, const MakerWallet& wallet, const QString& requestId,
                     const QString& pair, const QString& direction, const RouteTerms& terms)
{
    const QJsonObject route = routeObject(pair, direction);
    const Reply pairs = decode(rpc.call("maker_pair_list", "{}"));
    const Reply prices = decode(rpc.call("maker_local_price_list", "{}"));
    if (!pairs.ok || !prices.ok) return failure(QStringLiteral("node_failure"), QStringLiteral("The Maker Node's routes could not be read"));
    const qint64 pairRevision = revisionFor(pairs, pair, direction);
    const qint64 priceRevision = revisionFor(prices, pair, direction);
    QJsonObject routeRequest{
        {"request_id", requestId + "-route"},
        {"configuration", QJsonObject{{"route", route}, {"enabled", true}, {"price_source", "local"},
                                      {"minimum_foreign_units", terms.minimumForeignUnits},
                                      {"maximum_foreign_units", terms.maximumForeignUnits},
                                      {"offer_ttl_seconds", terms.offerTtlSeconds}}},
        {"price", QJsonObject{{"route", route}, {"lez_units_per_lot", terms.lezUnitsPerLot},
                              {"foreign_units_per_lot", terms.foreignUnitsPerLot}}},
    };
    if (pairRevision >= 0) routeRequest.insert("expected_pair_revision", pairRevision);
    if (priceRevision >= 0) routeRequest.insert("expected_price_revision", priceRevision);
    const Reply saved = decode(rpc.call("maker_local_route_save_v1", compact(routeRequest)));
    if (!saved.ok) return nodeFailure(saved, "The " + pair + " route could not be enabled");
    const QString offerId = QStringLiteral("offer-%1-%2")
                                .arg(direction == QStringLiteral("taker_sells_lez")
                                         ? "sell-" + pairSymbol(pair).toLower() : QStringLiteral("sell-lez"))
                                .arg(QDateTime::currentSecsSinceEpoch());
    // Guarded publication: exactly the revisions the save returned, or a
    // conflict if anything changed them in between.
    const QJsonObject revisions = saved.result.toObject();
    const Reply published = decode(rpc.call("maker_offer_publish_v1", compact({
        {"schema_version", 1}, {"request_id", requestId}, {"offer_id", offerId}, {"route", route},
        {"expected_pair_revision", revisions.value("pair_revision")},
        {"expected_price_revision", revisions.value("price_revision")}})));
    if (!published.ok) return nodeFailure(published, QStringLiteral("The offer could not be published"));
    Reply refreshError;
    QJsonObject snapshot = makerSnapshotObject(rpc, wallet, &refreshError);
    snapshot.insert("published_offer_id", offerId);
    return success(snapshot);
}

QString makerWithdraw(const LocalJsonRpcClient& rpc, const MakerWallet& wallet,
                      const QString& requestId, const QString& offerId)
{
    const Reply offers = decode(rpc.call("maker_offer_list", R"({"states":["active"]})"));
    if (!offers.ok) return nodeFailure(offers, QStringLiteral("The Maker Node's offers could not be read"));
    qint64 revision = -1;
    for (const QJsonValue& candidate : offers.result.toArray()) {
        const QJsonObject record = candidate.toObject();
        if (record.value("offer").toObject().value("id").toString() == offerId)
            revision = static_cast<qint64>(record.value("revision").toDouble());
    }
    if (revision < 0) return failure(QStringLiteral("offer_unavailable"), QStringLiteral("That offer is not in this Node's inventory"));
    const Reply withdrawn = decode(rpc.call("maker_offer_withdraw", compact({
        {"request_id", requestId}, {"offer_id", offerId}, {"expected_revision", revision}})));
    if (!withdrawn.ok) return nodeFailure(withdrawn, QStringLiteral("The offer could not be withdrawn"));
    Reply refreshError;
    return success(makerSnapshotObject(rpc, wallet, &refreshError));
}

} // namespace node_market
