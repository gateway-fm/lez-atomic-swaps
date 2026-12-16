#include "lez_atomic_swap_taker_backend.h"
#include "logos_sdk.h"
#include "node_market.h"
#include "lez_role_node.h"
#include "lez_role_signer.h"

#include <QCoreApplication>
#include <QJsonArray>
#include <QTimer>
#include <QJsonDocument>
#include <QJsonObject>
#include <QRegularExpression>
#include <QSet>

#include <atomic>
#include <thread>

namespace {
constexpr qsizetype kMaximumOfferAnnouncementBytes = 32 * 1024;

QString compact(const QJsonObject& value)
{
    return QString::fromUtf8(QJsonDocument(value).toJson(QJsonDocument::Compact));
}

bool exactUnsigned(const QString& value, qulonglong& result)
{
    bool ok = false;
    result = value.toULongLong(&ok, 10);
    return ok && result <= 9007199254740991ULL && QString::number(result) == value;
}

QString invalid()
{
    return QStringLiteral("{\"ok\":false,\"code\":\"invalid_input\",\"message\":\"Review fields are invalid or exceed the exact UI range\"}");
}

QString unavailable()
{
    return QStringLiteral("{\"ok\":false,\"code\":\"offer_unavailable\",\"message\":\"The selected signed offer is no longer live\"}");
}

QString evidenceFailure(const QString& code, const QString& message)
{
    return compact({{"ok", false}, {"code", code}, {"message", message}});
}

// The Taker Node settles as one identity (the wallet `taker-zurich-01` of
// the local market); the desk shows it as its only wallet.
const node_market::TakerWallet kTakerWallet{QStringLiteral("taker-zurich-01"),
                                            QStringLiteral("Zurich Wallet 01")};
}

LezAtomicSwapTakerBackend::LezAtomicSwapTakerBackend()
    : rpc_(QStringLiteral("LEZ_TAKER_RPC_SOCKET"))
    , snapshotRpc_(QStringLiteral("LEZ_TAKER_RPC_SOCKET"), LocalJsonRpcClient::kMarketSnapshotBytes)
    , slowRpc_(QStringLiteral("LEZ_TAKER_RPC_SOCKET"), LocalJsonRpcClient::kMarketSnapshotBytes, 3000, 240000)
    , chat_(std::make_unique<LogosChatBridge>(QStringLiteral("taker"), this))
{
    (void)qEnvironmentVariable("LEZ_TAKER_RPC_SOCKET");
}

LezAtomicSwapTakerBackend::~LezAtomicSwapTakerBackend() = default;

void LezAtomicSwapTakerBackend::onContextReady()
{
    startRole();
    chat_->initialise<logos::CallError>(modules().chat_module, modules().delivery_module);
}

void LezAtomicSwapTakerBackend::startRole()
{
    // The Taker's LEZ signer, in Basecamp's lez_core (lez_role_signer.h), and
    // the Taker Node, from its installed package (lez_taker_node), launched
    // and supervised by Basecamp's lez_swap_node (lez_role_node.h). Basecamp
    // 0.4.0 can refuse a module backend's first calls ("auth token not
    // recognized") while it registers the backend: a step whose call failed
    // is tried again every two seconds, for two minutes.
    if (!signerStarted_)
        signerStarted_ = lez_role_signer::start(modules().lez_core, modules().lez_swap_node, QStringLiteral("taker"));
    if (!nodeStarted_)
        nodeStarted_ = lez_role_node::start(modules().lez_taker_node, modules().lez_swap_node, QStringLiteral("taker"));
    if ((!signerStarted_ || !nodeStarted_) && ++startAttempts_ < kStartAttempts)
        QTimer::singleShot(2000, this, [this] { startRole(); });
}

QString LezAtomicSwapTakerBackend::health()
{
    return lez_role_node::withLauncherRefusal(modules().lez_swap_node, QStringLiteral("taker"),
                                              rpc_.call("taker_health", "{\"schema_version\":1}"));
}

QString LezAtomicSwapTakerBackend::chatStatus()
{
    return chat_->statusJson();
}

QString LezAtomicSwapTakerBackend::connectChat(QString peerAddress)
{
    return chat_->connectPeer(peerAddress);
}

QString LezAtomicSwapTakerBackend::connectOffer(QString makerIdentity, QString offerId)
{
    return chat_->connectOffer(makerIdentity, offerId);
}

QString LezAtomicSwapTakerBackend::resetChat()
{
    return chat_->resetSession();
}

// The Logos transport's offers, Bitcoin, Zcash and Monero: what the desk's Chat
// gateway holds from Logos Delivery (none when the gateway is not configured).
QJsonArray LezAtomicSwapTakerBackend::logosOffers()
{
    QJsonArray offers;
    for (const QString pair : {QStringLiteral("Bitcoin"), QStringLiteral("Zcash"), QStringLiteral("Monero")}) {
        for (const QString direction : {QStringLiteral("TakerSellsForeign"), QStringLiteral("TakerSellsLez")}) {
            const QJsonObject reply = QJsonDocument::fromJson(chat_->listOffers(pair, direction).toUtf8()).object();
            for (const QJsonValue& offer : reply.value("result").toObject().value("offers").toArray())
                offers.append(offer);
        }
    }
    return offers;
}

// A take whose Chat rounds travel through this desk's Logos Chat bridge, whose
// timers run on this thread: the call runs on a worker thread while this
// thread's event loop keeps the bridge moving frames.
QString LezAtomicSwapTakerBackend::offThread(const std::function<QString()>& call)
{
    QString reply;
    std::atomic<bool> answered{false};
    std::thread worker([&] {
        reply = call();
        answered = true;
        QMetaObject::invokeMethod(this, [] {}, Qt::QueuedConnection);  // wakes the loop below
    });
    while (!answered) QCoreApplication::processEvents(QEventLoop::WaitForMoreEvents);
    worker.join();
    return reply;
}

QString LezAtomicSwapTakerBackend::btcMarket(QString walletId)
{
    if (walletId != kTakerWallet.id) {
        return evidenceFailure(QStringLiteral("invalid_btc_market_request"),
            QStringLiteral("This desk settles as the Node's own identity"));
    }
    return lez_role_node::withLauncherRefusal(modules().lez_swap_node, QStringLiteral("taker"),
        node_market::takerSnapshot(snapshotRpc_, kTakerWallet, lockedSwaps_, logosOffers()));
}

QString LezAtomicSwapTakerBackend::btcTakeOffer(
    QString requestId, QString walletId, QString offerId, QString foreignUnits)
{
    static const QRegularExpression requestPattern(
        QStringLiteral("^ui-taker-[a-z-]{2,24}-[0-9]{13}$"));
    static const QRegularExpression offerPattern(QStringLiteral("^[A-Za-z0-9._-]{8,64}$"));
    qulonglong amount = 0;
    if (!requestPattern.match(requestId).hasMatch() || walletId != kTakerWallet.id
        || !offerPattern.match(offerId).hasMatch()) {
        return evidenceFailure(QStringLiteral("invalid_btc_market_request"),
            QStringLiteral("The selected wallet or offer is invalid"));
    }
    if (!exactUnsigned(foreignUnits, amount)) return invalid();
    // The reply embeds a market snapshot: the snapshot budget applies. An offer
    // from Logos Delivery is taken over a Chat conversation with its Maker.
    const QJsonArray logos = logosOffers();
    for (const QJsonValue& view : logos) {
        if (view.toObject().value("offer").toObject().value("id").toString() != offerId) continue;
        (void)chat_->connectOffer(view.toObject().value("maker_identity").toString(), offerId);
        return offThread([&] {
            return node_market::takerTake(snapshotRpc_, slowRpc_, kTakerWallet, requestId, offerId,
                                          static_cast<qint64>(amount), lockedSwaps_, logos);
        });
    }
    return node_market::takerTake(snapshotRpc_, slowRpc_, kTakerWallet, requestId, offerId,
                                  static_cast<qint64>(amount), lockedSwaps_);
}

QString LezAtomicSwapTakerBackend::btcSwapAction(
    QString requestId, QString walletId, QString swapId, QString action)
{
    // A swap action is named after its swap, not the clock, so a retry replays.
    // A Bitcoin swap id is 64 hex; a ZEC swap id is the one the Nodes derive
    // at take time (`zec-<64 hex>`), so the id and its 16-character tag in
    // the request id take the Node's identifier charset.
    static const QRegularExpression requestPattern(
        QStringLiteral("^ui-taker-[a-z-]{2,24}-[A-Za-z0-9._-]{1,16}$"));
    static const QRegularExpression swapPattern(QStringLiteral("^[A-Za-z0-9._-]{8,128}$"));
    if (!requestPattern.match(requestId).hasMatch() || walletId != kTakerWallet.id
        || !swapPattern.match(swapId).hasMatch()) {
        return evidenceFailure(QStringLiteral("invalid_btc_market_request"),
            QStringLiteral("That Taker action is not available"));
    }
    return node_market::takerAction(snapshotRpc_, slowRpc_, kTakerWallet, requestId, swapId, action,
                                    lockedSwaps_);
}

QString LezAtomicSwapTakerBackend::listOffers(QString pair, QString direction)
{
    return chat_->listOffers(pair, direction);
}

QString LezAtomicSwapTakerBackend::initiate(
    QString requestId, QString offerId, QString pair, QString direction, QString makerIdentity,
    QString signedEnvelopeSha256, QString foreignUnits, QString expectedLezUnits,
    QString logosOfferAnnouncementBase64)
{
    qulonglong foreign = 0, lez = 0;
    if (!exactUnsigned(foreignUnits, foreign) || !exactUnsigned(expectedLezUnits, lez)) return invalid();
    const QByteArray digest = QByteArray::fromHex(signedEnvelopeSha256.toLatin1());
    if (digest.size() != 32 || QString::fromLatin1(digest.toHex()) != signedEnvelopeSha256) return invalid();
    QJsonParseError selectionError;
    const QJsonDocument selectionDocument = QJsonDocument::fromJson(
        chat_->selectOffer(makerIdentity, offerId).toUtf8(), &selectionError);
    if (selectionError.error != QJsonParseError::NoError || !selectionDocument.isObject())
        return unavailable();
    const QJsonObject selectionEnvelope = selectionDocument.object();
    const QString refreshed = selectionEnvelope.value(QStringLiteral("result"))
                                  .toObject()
                                  .value(QStringLiteral("selected"))
                                  .toObject()
                                  .value(QStringLiteral("announcement_base64"))
                                  .toString();
    if (!selectionEnvelope.value(QStringLiteral("ok")).toBool(false) || refreshed.isEmpty())
        return unavailable();
    logosOfferAnnouncementBase64 = refreshed;
    const QByteArray announcement = QByteArray::fromBase64(
        logosOfferAnnouncementBase64.toLatin1(), QByteArray::AbortOnBase64DecodingErrors);
    if (announcement.isEmpty() || announcement.size() > kMaximumOfferAnnouncementBytes
        || announcement.toBase64() != logosOfferAnnouncementBase64.toLatin1()) return invalid();
    QJsonArray digestBytes;
    for (const char byte : digest) digestBytes.append(static_cast<unsigned char>(byte));
    const QString request = compact({{"schema_version", 1},
        {"request_id", requestId}, {"offer_id", offerId},
        {"route", QJsonObject{{"pair", pair}, {"direction", direction}}},
        {"maker_identity", makerIdentity}, {"signed_envelope_sha256", digestBytes},
        {"foreign_units", static_cast<qint64>(foreign)}, {"expected_lez_units", static_cast<qint64>(lez)},
        {"logos_offer_announcement_base64", logosOfferAnnouncementBase64}});
    // As long as the main take waits (slowRpc_), off the bridge's thread.
    return offThread([&] { return slowRpc_.call("taker_swap_initiate_v1", request); });
}

QString LezAtomicSwapTakerBackend::listSwaps()
{
    return rpc_.call("taker_swap_list_v1", "{\"schema_version\":1}");
}

QString LezAtomicSwapTakerBackend::monitor(QString swapId)
{
    return rpc_.call("taker_swap_monitor_v1", compact({{"schema_version", 1}, {"swap_id", swapId}}));
}

QString LezAtomicSwapTakerBackend::claim(QString requestId, QString swapId,
                                         QString expectedGeneration)
{
    qulonglong generation = 0;
    if (!exactUnsigned(expectedGeneration, generation)) return invalid();
    return rpc_.call("taker_swap_claim_v1", compact({{"schema_version", 1}, {"request_id", requestId},
        {"swap_id", swapId}, {"expected_generation", static_cast<qint64>(generation)}}));
}

QString LezAtomicSwapTakerBackend::refund(QString requestId, QString swapId,
                                          QString expectedGeneration)
{
    qulonglong generation = 0;
    if (!exactUnsigned(expectedGeneration, generation)) return invalid();
    return rpc_.call("taker_swap_refund_v1", compact({{"schema_version", 1}, {"request_id", requestId},
        {"swap_id", swapId}, {"expected_generation", static_cast<qint64>(generation)}}));
}
