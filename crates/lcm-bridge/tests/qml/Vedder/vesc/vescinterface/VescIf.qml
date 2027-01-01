pragma Singleton
import QtQuick 2.15
QtObject {
    property bool connected: true
    property var sent: []
    property int sessionToken: 0
    signal portConnectedChanged()
    signal customAppDataReceived(var data)
    signal ackReceived(string message)
    property var appConf: QtObject {
        property int app: 0
        property int baud: 115200
        signal updated()
        function getParamEnum(name) { return app }
        function getParamInt(name) { return baud }
        function updateParamEnum(name, value, source) { app = value }
        function updateParamInt(name, value, source) { baud = value }
    }
    property int configReads: 0
    property int configWrites: 0
    function appConfig() { return appConf }
    function getAppConf() { configReads++ }
    function setAppConf() { configWrites++ }
    function commands() { return this }
    function isPortConnected() { return connected }
    function sendCustomAppData(data) { sent.push(new Uint8Array(data)) }
    function openSessionReply(token) {
        sessionToken = token & 0xffff
        return new Uint8Array([0x44, 0, 0, sessionToken & 255, sessionToken >> 8])
    }
    function intentReply(request, status) {
        if (request[0] !== 0x44 || request[1] !== 3
                || (request[2] | (request[3] << 8)) !== sessionToken || !request[4]) return null
        return new Uint8Array([0x44, 3, status || 0, request[2], request[3], request[4]])
    }
    function pageReply(request, status) {
        if (request[0] !== 0x44 || request[1] !== 2
                || (request[2] | (request[3] << 8)) !== sessionToken) return null
        return new Uint8Array([0x44, 2, status || 0, request[2], request[3], request[4]])
    }
}
