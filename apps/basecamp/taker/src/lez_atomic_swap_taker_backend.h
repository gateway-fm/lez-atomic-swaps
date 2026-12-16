#pragma once

#include "rep_lez_atomic_swap_taker_source.h"
#include "logos_module_context.h"
#include "local_json_rpc_client.h"
#include <QJsonArray>
#include <QSet>
#include "logos_chat_bridge.h"

#include <functional>
#include <memory>

class LezAtomicSwapTakerBackend : public LezAtomicSwapTakerSimpleSource,
                                  public LogosModuleContext
{
public:
    LezAtomicSwapTakerBackend();
    ~LezAtomicSwapTakerBackend() override;
    QString health() override;
    QString chatStatus() override;
    QString connectChat(QString peerAddress) override;
    QString connectOffer(QString makerIdentity, QString offerId) override;
    QString resetChat() override;
    QString btcMarket(QString walletId) override;
    QString btcTakeOffer(QString requestId, QString walletId, QString offerId,
                         QString foreignUnits) override;
    QString btcSwapAction(QString requestId, QString walletId, QString swapId,
                          QString action) override;
    QString listOffers(QString pair, QString direction) override;
    QString initiate(QString requestId, QString offerId, QString pair, QString direction,
                     QString makerIdentity, QString signedEnvelopeSha256, QString foreignUnits,
                     QString expectedLezUnits, QString logosOfferAnnouncementBase64) override;
    QString listSwaps() override;
    QString monitor(QString swapId) override;
    QString claim(QString requestId, QString swapId, QString expectedGeneration) override;
    QString refund(QString requestId, QString swapId, QString expectedGeneration) override;
    void onContextReady() override;

private:
    QJsonArray logosOffers();
    QString offThread(const std::function<QString()>& call);

    LocalJsonRpcClient rpc_;
    // Same socket, with the budget a market snapshot needs on a Node with history.
    LocalJsonRpcClient snapshotRpc_;
    // Same socket as rpc_, with the budget a take or a lock needs.
    LocalJsonRpcClient slowRpc_;
    QSet<QString> lockedSwaps_;
    std::unique_ptr<LogosChatBridge> chat_;
    void startRole();
    static constexpr int kStartAttempts = 60;
    bool signerStarted_ = false;
    bool nodeStarted_ = false;
    int startAttempts_ = 0;
};
