#pragma once

#include "rep_lez_atomic_swap_maker_source.h"
#include "logos_module_context.h"
#include "local_json_rpc_client.h"
#include "logos_chat_bridge.h"

#include <memory>

class LezAtomicSwapMakerBackend : public LezAtomicSwapMakerSimpleSource,
                                  public LogosModuleContext
{
public:
    LezAtomicSwapMakerBackend();
    ~LezAtomicSwapMakerBackend() override;
    QString health() override;
    QString chatStatus() override;
    QString resetChat() override;
    QString btcMarket(QString walletId) override;
    // Publishes an offer of any pair, Bitcoin, Zcash or Monero (the name predates Zcash).
    QString btcPublishOffer(QString requestId, QString walletId, QString pair, QString direction,
                            QString minimumForeignUnits, QString maximumForeignUnits,
                            QString offerTtlSeconds, QString lezUnitsPerLot,
                            QString foreignUnitsPerLot) override;
    QString btcWithdrawOffer(QString requestId, QString walletId, QString offerId) override;
    QString btcSwapAction(QString requestId, QString walletId, QString swapId,
                          QString action) override;
    QString history() override;
    QString monitor(QString swapId) override;
    QString claim(QString requestId, QString swapId, QString expectedGeneration) override;
    QString refund(QString requestId, QString swapId, QString expectedGeneration) override;
    void onContextReady() override;

private:
    LocalJsonRpcClient rpc_;
    // Same socket, with the budget a market snapshot needs on a Node with history.
    LocalJsonRpcClient snapshotRpc_;
    std::unique_ptr<LogosChatBridge> chat_;
    void startRole();
    static constexpr int kStartAttempts = 60;
    bool signerStarted_ = false;
    bool nodeStarted_ = false;
    int startAttempts_ = 0;
};
