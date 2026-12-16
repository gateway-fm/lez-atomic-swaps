#pragma once

#include "rep_lez_zcash_node_source.h"
#include "logos_module_context.h"

class LezZcashNodeBackend : public LezZcashNodeSimpleSource,
                            public LogosModuleContext
{
public:
    QString status() override;
    QString restartNode() override;
    QString resetChain() override;
    void onContextReady() override;

private:
    void startNode();
    static constexpr int kStartAttempts = 60;
    int startAttempts_ = 0;
    QString started_;
};
