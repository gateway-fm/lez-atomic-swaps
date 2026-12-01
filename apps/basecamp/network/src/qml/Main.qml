import QtQuick
import QtQuick.Controls

// The LEZ network desk: shows what this Basecamp hosts (the LEZ network's
// Bedrock node) as its backend reports it.
Item {
    id: root

    readonly property var backend: logos.module("lez_network")
    property string status: "LEZ Network"

    Component.onCompleted: {
        if (root.backend)
            logos.watch(root.backend.status(), function(value) { root.status = String(value) })
    }

    Column {
        anchors.centerIn: parent
        width: parent.width - 32
        spacing: 16

        Label {
            width: parent.width
            horizontalAlignment: Text.AlignHCenter
            wrapMode: Text.Wrap
            text: root.status
        }
    }
}
