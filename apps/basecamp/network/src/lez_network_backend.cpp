#include "lez_network_backend.h"
#include "logos_sdk.h"

#include "lez_network_host.h"

#include <QTimer>

void LezNetworkBackend::onContextReady()
{
    startNode();
}

void LezNetworkBackend::startNode()
{
    // The Bedrock node this Basecamp hosts (lez_network_host.h): it starts when
    // the stack configures it. A refused call (Basecamp 0.4.0 can refuse a
    // module backend's first calls while it registers it) is tried again
    // every two seconds, for two minutes.
    bool refused = false;
    status_ = lez_network_host::start(modules().blockchain_module, &refused);
    if (refused && ++startAttempts_ < kStartAttempts)
        QTimer::singleShot(2000, this, [this] { startNode(); });
}

QString LezNetworkBackend::status()
{
    return status_;
}
