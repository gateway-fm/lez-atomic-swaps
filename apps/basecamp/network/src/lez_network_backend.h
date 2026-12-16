#pragma once

#include "rep_lez_network_source.h"
#include "logos_module_context.h"

class LezNetworkBackend : public LezNetworkSimpleSource,
                          public LogosModuleContext
{
public:
    QString status() override;
    void onContextReady() override;

private:
    void startNode();
    static constexpr int kStartAttempts = 60;
    int startAttempts_ = 0;
    QString status_;
};
