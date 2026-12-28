pragma Singleton
import QtQuick 2.15
QtObject {
    property bool connected: true
    property var sent: []
    signal portConnectedChanged()
    signal customAppDataReceived(var data)
    function commands() { return this }
    function isPortConnected() { return connected }
    function sendCustomAppData(data) { sent.push(new Uint8Array(data)) }
}
