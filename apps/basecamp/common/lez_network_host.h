#ifndef LEZ_NETWORK_HOST_H
#define LEZ_NETWORK_HOST_H

// The LEZ network's Bedrock node, hosted by Basecamp: the LEZ Network desk asks
// Basecamp's blockchain_module (the Bedrock node as a Logos module) to start
// when the stack configures it.
//
//   LEZ_NETWORK_NODE_CONFIG       the node's node-config.yaml (absolute path)
//   LEZ_NETWORK_NODE_DEPLOYMENT   its deployment settings (absolute path)
//
// The LEZ indexer is not hosted here: no Logos indexer module targets LEZ
// v0.4.x, so the stack runs upstream's indexer_service beside this Basecamp
// (deploy/compose.yaml, service indexer).
//
// start() returns what it did, as one JSON object, for the desk to show.

#include <QJsonDocument>
#include <QJsonObject>
#include <QString>

namespace lez_network_host {

inline QString report(const QJsonObject& status)
{
    const QString line = QString::fromUtf8(QJsonDocument(status).toJson(QJsonDocument::Compact));
    qInfo("lez_network_host: %s", qPrintable(line));
    return line;
}

// `refused` (when given) is set when Basecamp refused the call, which the
// caller tries again (a module backend's first calls can be refused while
// Basecamp registers it).
template <typename Chain>
QString start(Chain& chain, bool* refused = nullptr)
{
    QJsonObject status;
    const QString config = qEnvironmentVariable("LEZ_NETWORK_NODE_CONFIG");
    if (!config.isEmpty()) {
        logos::CallError error;
        const auto result = chain.start(config, qEnvironmentVariable("LEZ_NETWORK_NODE_DEPLOYMENT"), &error);
        // A LogosResult call can carry Basecamp's refusal as its error rather
        // than in its CallError (lez_zcash_host::refusedResult).
        const bool wasRefused = !error.ok()
            || (!result.success && result.template getError<QString>().contains(QLatin1String("token not recognized")));
        if (wasRefused && refused) *refused = true;
        status.insert(QStringLiteral("network_node"),
                      wasRefused       ? QStringLiteral("not started: the call was refused")
                      : result.success ? QStringLiteral("started")
                                       : QStringLiteral("not started: ") + result.template getError<QString>());
    }
    if (status.isEmpty()) status.insert(QStringLiteral("hosts"), QStringLiteral("nothing configured"));
    return report(status);
}

} // namespace lez_network_host

#endif
