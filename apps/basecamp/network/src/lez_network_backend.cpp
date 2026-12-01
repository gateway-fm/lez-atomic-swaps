#include "lez_network_backend.h"
#include "logos_sdk.h"

#include "lez_network_host.h"

void LezNetworkBackend::onContextReady()
{
    // The Bedrock node this Basecamp hosts (lez_network_host.h): it starts when
    // the stack configures it.
    status_ = lez_network_host::start(modules().blockchain_module);
}

QString LezNetworkBackend::status()
{
    return status_;
}
