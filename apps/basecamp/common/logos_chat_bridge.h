#pragma once

#include "local_json_rpc_client.h"

#include <QByteArray>
#include <QJsonObject>
#include <QHash>
#include <QObject>
#include <QPointer>
#include <QSet>
#include <QString>
#include <QTimer>
#include <QVariantList>
#include <QVariantMap>

#include <functional>
#include <utility>

class LogosChatBridge final : public QObject
{
public:
    explicit LogosChatBridge(QString role, QObject* parent = nullptr);
    ~LogosChatBridge() override;

    // CallError is the SDK's logos::CallError, named by the caller, which
    // includes logos_sdk.h (this header does not).
    template <typename CallError, typename ChatClient, typename DeliveryClient>
    void initialise(ChatClient& chat, DeliveryClient& delivery)
    {
        if (initialised_ || initStarted_) return;
        initStarted_ = true;
        QPointer<LogosChatBridge> self(this);
        chat.on("delivery_state_changed", [self](const QVariantList& values) {
            if (self) self->deliveryStateChanged(values);
        });
        chat.on("conversation_created", [self](const QVariantList& values) {
            if (self) self->conversationCreated(values);
        });
        chat.on("message_received", [self](const QVariantList& values) {
            if (self) self->messageReceived(values);
        });
        delivery.on("messageReceived", [self](const QVariantList& values) {
            if (self) self->offerMessageReceived(values);
        });
        delivery.on("connectionStateChanged", [self](const QVariantList& values) {
            if (self) self->offerConnectionStateChanged(values);
        });

        sendMessage_ = [&chat](const QString& conversationId, const QString& content) {
            const auto result = chat.send_message(conversationId, content);
            return std::pair<bool, QString>{result.success,
                result.success ? QString() : result.template getError<QString>()};
        };
        createConversation_ = [&chat](const QString& peerAddress) {
            const auto result = chat.create_conversation(peerAddress);
            return std::pair<bool, QString>{result.success,
                result.success ? result.template getValue<QString>()
                               : result.template getError<QString>()};
        };
        getAddress_ = [&chat] { return chat.get_address(); };
        shutdown_ = [&chat] { (void)chat.shutdown(); };
        subscribeOffers_ = [&delivery](const QString& topic) {
            const auto result = delivery.subscribe(topic);
            return std::pair<bool, QString>{result.success,
                result.success ? QString() : result.template getError<QString>()};
        };
        // The Delivery node's libp2p peer id (delivery_module getNodeInfo),
        // which a Taker's node needs to dial the Maker's.
        deliveryPeerId_ = [&delivery] {
            const auto result = delivery.getNodeInfo(QStringLiteral("PeerId"));
            return result.success ? result.template getValue<QString>() : QString();
        };
        sendOffer_ = [&delivery](const QString& topic, const QByteArray& payload) {
            const auto result = delivery.send(topic, payload);
            return std::pair<bool, QString>{result.success,
                result.success ? QString() : result.template getError<QString>()};
        };

        QString preset = qEnvironmentVariable("LEZ_LOGOS_CHAT_PRESET");
        if (preset.isEmpty()) preset = QStringLiteral("logos.test");
        if (preset != QStringLiteral("logos.test") && preset != QStringLiteral("logos.dev")) {
            state_ = QStringLiteral("error: invalid LEZ_LOGOS_CHAT_PRESET");
            return;
        }
        // chat_module v0.4.0 takes its config as the typed ChatConfig record.
        typename ChatClient::ChatConfig config;
        config.delivery_preset = preset;
        config.log_level = QStringLiteral("info");
        // A Delivery network of the parties' own instead of the preset's
        // public fleet is chat_module's own setting: it reads delivery_module's
        // createNode JSON from the file LOGOS_CHAT_DELIVERY_CONFIG_PATH names
        // (the Basecamp image's entrypoint writes it from LEZ_LOGOS_DELIVERY_CONFIG).
        initChat_ = [&chat, config] {
            CallError error;
            const auto result = chat.init(config, &error);
            // Basecamp 0.4.0 can refuse a backend's first calls while it
            // registers the backend's token, either in the CallError or as the
            // result's error ("call to 'chat_module' rejected: token not
            // recognized (re-exchange failed)"): a refused call did not run.
            if (!error.ok()
                || (!result.success && refusedResult(result.template getError<QString>())))
                return InitOutcome::Refused;
            return result.success ? InitOutcome::Initialised : InitOutcome::Failed;
        };
        tryInit(kInitAttempts);
    }

    // A result-carried refusal of a call by Basecamp 0.4.0 (lez_zcash_host.h).
    [[nodiscard]] static bool refusedResult(const QString& error)
    {
        return error.contains(QLatin1String("token not recognized"));
    }

    [[nodiscard]] QString statusJson() const;
    [[nodiscard]] QString connectPeer(const QString& peerAddress);
    [[nodiscard]] QString connectOffer(const QString& makerIdentity, const QString& offerId);
    [[nodiscard]] QString selectOffer(const QString& makerIdentity, const QString& offerId);
    [[nodiscard]] QString listOffers(const QString& pair, const QString& direction);
    [[nodiscard]] QString resetSession();

private:
    enum class InitOutcome { Initialised, Refused, Failed };
    // A refused init is tried again every two seconds for two minutes, as the
    // Zcash Node and LEZ Network desks do for their first calls.
    static constexpr int kInitAttempts = 60;
    static constexpr int kInitRetryMs = 2000;
    void tryInit(int attemptsLeft);
    void deliveryStateChanged(const QVariantList& values);
    void conversationCreated(const QVariantList& values);
    void messageReceived(const QVariantList& values);
    void offerMessageReceived(const QVariantList& values);
    void offerConnectionStateChanged(const QVariantList& values);
    void subscribeOfferTopic();
    void broadcastOffers();
    void createPeerConversation();
    [[nodiscard]] bool bindSession(const QString& conversationId, const QString& peerAddress);
    void pollOutbox();
    void ingest(const QString& conversationId, const QString& sender, const QString& content);
    [[nodiscard]] bool validInboundFrameEnvelope(const QString& content) const;
    [[nodiscard]] bool validText(const QString& value, qsizetype maximum) const;
    [[nodiscard]] QString response(bool ok, const QString& code, const QJsonObject& result) const;

    QString role_;
    LocalJsonRpcClient gatewayRpc_;
    LocalJsonRpcClient makerRpc_;
    QTimer pollTimer_;
    QTimer offerTimer_;
    QString state_ = QStringLiteral("not_initialised");
    QString localAddress_;
    QString peerAddress_;
    QString conversationId_;
    QString offerBroadcastCursor_;
    bool initialised_ = false;
    bool initStarted_ = false;
    std::function<InitOutcome()> initChat_;
    bool online_ = false;
    bool sessionBound_ = false;
    bool offerSubscribed_ = false;
    bool polling_ = false;
    bool broadcastingOffers_ = false;
    int pendingOfferIngests_ = 0;
    int bindRetryTicks_ = 0;
    int sendRetryTicks_ = 0;
    int sendFailureCount_ = 0;
    QHash<QString, QString> makerPeers_;
    QSet<QString> boundConversations_;
    std::function<std::pair<bool, QString>(const QString&, const QString&)> sendMessage_;
    std::function<std::pair<bool, QString>(const QString&)> createConversation_;
    std::function<QString()> getAddress_;
    std::function<QString()> deliveryPeerId_;
    QString deliveryPeer_;
    std::function<std::pair<bool, QString>(const QString&)> subscribeOffers_;
    std::function<std::pair<bool, QString>(const QString&, const QByteArray&)> sendOffer_;
    // The owning backend destroys this member before its LogosModuleContext
    // base, so these generated-module closures remain valid through shutdown.
    std::function<void()> shutdown_;
};
