#include "lez_zcash_node_backend.h"
#include "logos_sdk.h"

#include "lez_zcash_host.h"

#include <QTimer>

void LezZcashNodeBackend::onContextReady()
{
    startNode();
}

void LezZcashNodeBackend::startNode()
{
    // The Zcash node this Basecamp hosts (lez_zcash_host.h): configured and
    // started when the stack names its network. A refused call (Basecamp
    // 0.4.0 can refuse a module backend's first calls while it registers it)
    // is tried again every two seconds, for two minutes.
    bool refused = false;
    started_ = lez_zcash_host::start(modules().zebrad_module, &refused);
    if (refused && ++startAttempts_ < kStartAttempts)
        QTimer::singleShot(2000, this, [this] { startNode(); });
}

QString LezZcashNodeBackend::status()
{
    // What start reported, until the node has a status of its own.
    const QString node = lez_zcash_host::status(modules().zebrad_module);
    return node.contains(QStringLiteral("\"state\"")) ? node : started_;
}

QString LezZcashNodeBackend::restartNode()
{
    // The node stopped and started again in this Basecamp, its settings read
    // again; its chain stays.
    started_ = lez_zcash_host::restart(modules().zebrad_module);
    return started_;
}

QString LezZcashNodeBackend::resetChain()
{
    // A new Regtest chain under the same settings (a worn chain, or one on
    // another consensus branch).
    started_ = lez_zcash_host::resetChain(modules().zebrad_module);
    return started_;
}
