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
    QString status_;
};
