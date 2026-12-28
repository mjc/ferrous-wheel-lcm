import QtQuick 2.15
import QtQuick.Controls 2.15
import QtQuick.Layouts 1.15
import Qt.labs.platform 1.0 as Native
import Vedder.vesc.vescinterface 1.0
import Vedder.vesc.utility 1.0

Rectangle {
    id: root
    anchors.fill: parent
    color: Utility.getAppHexColor("normalBackground")
    property string tabTitle: "Ferrous Wheel"
    readonly property var commands: VescIf.commands()
    property bool connected: VescIf.isPortConnected()

    // The boot preference is independent of the loader's upload destination.
    signal bootSlotRequested(int slot)
    property int selectedSlot: -1
    function selectSlot(slot) {
        if (busy || (slot !== 0 && slot !== 1)) return
        selectedSlot = slot
        bootSlotRequested(slot)
    }

    property var image: null
    property string filename
    property double version: 0
    property string fileError
    property bool confirming: false
    property string phase: "idle"
    readonly property bool busy: phase !== "idle"
    property string message
    property bool failed: false
    property int pending: 0
    property double sentAt: 0
    property double deadline: 0
    property double nextPoll: 0
    property int attempts: 0
    property int targetSlot: -1
    property int page: 0
    property int writes: 0
    property string lastCommit
    property bool bridgeReady: false
    property string linkState: "Waiting for the bridge"
    property double frames: -1
    property double lastApp: 0
    property double firstSample: 0
    property double lastSample: 0
    property int samples: 0
    property bool live: false

    function slotName(slot) { return slot === 0 ? "A" : "B" }
    function u32(bytes, offset) {
        return new DataView(bytes.buffer, bytes.byteOffset + offset, 4).getUint32(0, true)
    }
    function crc(bytes, start, end, seed) {
        var sum = seed
        for (var i = start; i < end; ++i) {
            sum ^= bytes[i] << 8
            for (var bit = 0; bit < 8; ++bit)
                sum = ((sum << 1) ^ ((sum & 0x8000) ? 0x1021 : 0)) & 0xffff
        }
        return sum
    }
    function tag(bytes, at, text) {
        for (var i = 0; i < text.length; ++i)
            if (bytes[at + i] !== text.charCodeAt(i)) return false
        return true
    }

    // lcm-flash ota export writes A then B. The loader checks the same CRC
    // over the 20-byte manifest header followed by the entire padded body.
    function slotVersion(bytes, slot) {
        var off = slot * 4096
        var m = off + 3968
        var base = 0x08002000 + off
        var size = u32(bytes, m + 16)
        if (!tag(bytes, m, "PINTV001") || !tag(bytes, off + 192, "PVAPP001")
                || u32(bytes, m + 8) !== base || u32(bytes, off) !== 0x20000800
                || size < 202 || size > 3968) return 0
        for (var i = 4; i < 192; i += 4) {
            var pc = u32(bytes, off + i) - base
            if (!(pc & 1) || pc < 201 || pc >= size) return 0
        }
        var check = crc(bytes, off, m, crc(bytes, m, m + 20, 0))
        if (check !== bytes[m + 126] * 256 + bytes[m + 127]) return 0
        return u32(bytes, m + 12)
    }
    function openImage(url) {
        if (busy) return
        confirming = false
        message = ""
        image = null
        version = 0
        fileError = "Choose an .lcm file from lcm-flash ota export."
        var path = decodeURIComponent(url.toString()).replace(/^file:\/\//, "")
        if (Qt.platform.os === "windows") path = path.replace(/^\/([A-Za-z]:)/, "$1")
        if (!/\.lcm$/i.test(path)) return
        var bytes = new Uint8Array(Utility.readAllFromFile(path))
        if (bytes.length !== 8192) return
        var v = slotVersion(bytes, 0)
        if (!v || v !== slotVersion(bytes, 1)) {
            fileError = "The slot images failed validation. Export a fresh file."
            return
        }
        fileError = ""
        filename = path.split("/").pop()
        image = bytes
        version = v
    }

    function finish(text, error) {
        phase = "idle"
        pending = 0
        message = text
        failed = error
        nextPoll = 0
    }
    function resetLink() {
        confirming = bridgeReady = live = false
        frames = -1
        lastApp = 0
        linkState = "Waiting for the bridge"
    }
    function send(bytes) {
        pending = bytes[0]
        sentAt = Date.now()
        commands.sendCustomAppData(new Uint8Array(bytes).buffer)
    }
    function startCheck() {
        confirming = false
        phase = "check"
        samples = firstSample = 0
        frames = -1
        live = failed = false
        lastApp = 0
        linkState = "Checking app traffic"
        deadline = Date.now() + 10000
        message = "Checking for steady app traffic…"
        nextPoll = 0
    }
    function startUpload() {
        if (busy || !connected || !bridgeReady || !image || !confirming) return
        confirming = false
        phase = "preflight"
        page = writes = attempts = 0
        targetSlot = -1
        failed = false
        message = "Checking the bridge…"
        deadline = Date.now() + 15000
        nextPoll = 0
    }

    // One outstanding exchange. Only the loader's fresh manifest request can
    // select the image. The bridge keeps an old request in OTA_STATUS.
    function tick(now) {
        if (!connected) return
        if (live && now - lastApp >= 1500) {
            live = false
            linkState = "Waiting for app traffic"
        }
        if (busy && now >= deadline) {
            if (phase === "check") finish("App traffic did not stay steady for 4 seconds. Check the UART link.", true)
            else if (phase === "probe") finish("No loader reply. Start in maintenance mode and retry.", true)
            else finish("Update unconfirmed. Keep power on and check the bridge.", true)
            return
        }
        if (pending) {
            if (now - sentAt >= 3000) {
                resetLink()
                finish(busy ? "Lost contact. Check the board before retrying." : "", true)
            }
            return
        }
        if (now < nextPoll) return
        nextPoll = now + (busy ? 200 : 750)
        send([phase === "flash" || phase === "preflight" ? 0x13 : 1])
    }
    function reboot() {
        ++attempts
        send([2, 2, 5, 36, 245, 80, 86, 254, 0x56, 0xbc, 3])
    }
    function statusReply(b, now) {
        if (b.length < 15 || b.length !== 15 + b[14] || b[14] > 64 || b[1] !== 1) {
            resetLink()
            linkState = b[1] === 3 ? "UART busy" : "UART unavailable"
            if (busy) finish("Check the bridge and UART connection.", true)
            return
        }
        bridgeReady = true
        var n = u32(b, 10)
        var fresh = frames >= 0 && n > frames
        frames = n
        // CMD_STATUS contains only CRC-checked short frames.
        var f = b.subarray(15)
        var framed = f[0] === 2 && f[1] + 5 === f.length && f[f.length - 1] === 3
        var loader = framed && f.length === 16 && f[2] === 36 && f[3] === 245
                     && f[4] === 80 && f[5] === 86 && f[6] === 1
        var app = framed && ((f.length === 6 && f[2] === 4)
                  || (f[2] === 36 && f[3] === 101 && f[4] === 24))
        if (fresh && app) lastApp = now
        live = app && lastApp > 0 && now - lastApp < 1500
        linkState = live ? "App responding" : loader && fresh ? "Loader ready" : "Waiting for app traffic"
        if (phase === "check") {
            if (!fresh || !app || (samples && now - lastSample > 1500)) {
                samples = firstSample = 0
            } else {
                if (!samples) firstSample = now
                lastSample = now
                ++samples
                if (samples >= 5 && now - firstSample >= 4000)
                    finish("App polls stayed steady for 4 seconds.", false)
            }
        } else if (phase === "probe" && fresh) {
            if (loader && f[7] < 2 && f[8] === 31) {
                var previous = u32(f, 9)
                var delta = (version - previous) >>> 0
                if (previous && (!delta || delta >= 0x80000000)) {
                    finish("Loader reports v" + previous + ". Choose a newer file.", true)
                    return
                }
                targetSlot = f[7]
                phase = "upload"
                deadline = now + 90000
                message = "Staging v" + version + " for slot " + slotName(targetSlot)
                        + (previous ? "  ·  current v" + previous : "")
                send([0x10, targetSlot, version, version >>> 8, version >>> 16, version >>> 24])
            } else if (app && attempts < 6) reboot()
        }
    }
    function sendPage() {
        var start = targetSlot * 4096
        if (page === 32) {
            var sum = crc(image, start, start + 4096, 0)
            send([0x12, sum >> 8, sum & 255])
            return
        }
        var packet = new Uint8Array(130)
        packet[0] = 0x11
        packet[1] = page
        start += page * 128
        packet.set(image.subarray(start, start + 128), 2)
        send(packet)
    }
    function progressReply(b) {
        if (b.length !== 14 || b[1] > 5 || b[2] > 1) {
            finish("Unexpected bridge status. Check the package.", true)
            return
        }
        var state = b[1]
        if (phase === "preflight") {
            if (state === 2 || state === 3) {
                finish("The bridge already has an update armed or in progress. Keep power on.", true)
                return
            }
            phase = "probe"
            frames = -1
            message = "Waiting for the loader to choose a slot…"
            return
        }
        if (b[2] !== targetSlot || state < 2 || state === 5) {
            finish("Transfer stopped. Check the slot and version before retrying.", true)
            return
        }
        writes = b[3]
        if (state === 3) message = "Writing slot " + slotName(targetSlot) + ". Keep power on."
        if (state === 4) {
            if (u32(b, 10) !== version || writes < 32) {
                finish("The loader confirmation didn’t match this update.", true)
                return
            }
            lastCommit = "Slot " + slotName(targetSlot) + "  ·  v" + version
            startCheck()
        } else if (state === 2 && !writes && attempts < 6) reboot()
    }
    function receive(data) {
        var b = new Uint8Array(data)
        if (!pending || b[0] !== pending) return
        if (Date.now() - sentAt >= 3000 || (busy && Date.now() >= deadline)) {
            tick(Date.now())
            return
        }
        pending = 0
        if (b[0] === 1) return statusReply(b, Date.now())
        if (b[0] === 0x13) return progressReply(b)
        var expected = b[0] === 2 ? 10 : b[0] === 0x11 ? page : 0
        if (b.length !== 2 || b[1] !== expected) {
            finish("Bridge rejected the request. Check the connection and retry.", true)
            return
        }
        if (b[0] === 2) return
        if (b[0] === 0x12) {
            phase = "flash"
            message = "Waiting for slot " + slotName(targetSlot) + ". Keep power on."
            deadline = Date.now() + 30000
            attempts = 0
            live = false
            linkState = "Waiting for app traffic"
        } else {
            if (b[0] === 0x11) ++page
            sendPage()
        }
    }

    Connections {
        target: root.commands
        function onCustomAppDataReceived(data) { root.receive(data) }
    }
    Connections {
        target: VescIf
        function onPortConnectedChanged() {
            root.connected = VescIf.isPortConnected()
            root.resetLink()
            root.selectedSlot = -1
            root.lastCommit = ""
            root.confirming = false
            root.finish(root.busy ? "Connection changed. Check the board before retrying." : "", root.busy)
        }
    }
    Timer {
        interval: 100
        repeat: true
        running: root.connected && (root.busy || (root.visible && Qt.application.state === Qt.ApplicationActive))
        onTriggered: root.tick(Date.now())
    }
    Native.FileDialog {
        id: picker
        title: "Choose LCM firmware"
        nameFilters: ["LCM updates (*.lcm)"]
        onAccepted: root.openImage(file)
    }
    readonly property color ink: Utility.getAppHexColor("lightText")
    readonly property bool dark: color.hslLightness < 0.5
    readonly property color accent: dark ? "#6ee7c7" : "#006957"
    readonly property color warning: dark ? "#ffb68d" : "#a1330a"
    readonly property color secondary: Qt.tint(ink, Qt.rgba(color.r, color.g, color.b, 0.20))

    component ActionButton: AbstractButton {
        id: action
        property bool primary: false
        implicitWidth: Math.max(76, caption.implicitWidth + 24)
        implicitHeight: 42
        opacity: enabled ? 1 : 0.52
        contentItem: Text {
            id: caption
            text: action.text
            font.bold: true
            color: action.primary && action.enabled ? root.color : root.ink
            horizontalAlignment: Text.AlignHCenter
            verticalAlignment: Text.AlignVCenter
        }
        background: Rectangle {
            radius: 8
            color: action.primary && action.enabled ? root.accent : Qt.rgba(root.ink.r, root.ink.g, root.ink.b, action.down ? 0.19 : 0.06)
            border.width: action.visualFocus ? 2 : 1
            border.color: action.visualFocus ? root.ink : Qt.rgba(root.ink.r, root.ink.g, root.ink.b, 0.26)
        }
    }

    ScrollView {
        id: view
        anchors.fill: parent
        clip: true
        contentWidth: availableWidth
        contentHeight: body.implicitHeight + 32
        ScrollBar.horizontal.policy: ScrollBar.AlwaysOff
        ColumnLayout {
            id: body
            width: Math.min(440, view.availableWidth - 32)
            x: (view.availableWidth - width) / 2
            y: 16
            spacing: 9
            RowLayout {
                Layout.fillWidth: true
                Label { color: root.ink; text: "Ferrous Wheel"; font.pixelSize: 21; font.bold: true; Layout.fillWidth: true }
                Row {
                    spacing: 3
                    Repeater {
                        model: 10
                        Rectangle {
                            width: 5; height: 15; radius: 2
                            color: root.live ? root.accent : root.secondary
                            opacity: root.live || index === 0 ? 1 : 0.24
                        }
                    }
                }
            }
            RowLayout {
                Layout.fillWidth: true
                ColumnLayout {
                    spacing: 3
                    Layout.fillWidth: true
                    Label {
                        Layout.fillWidth: true
                        wrapMode: Text.Wrap
                        font.bold: true
                        color: root.live ? root.accent : root.ink
                        text: !root.connected ? "Disconnected" : root.phase === "flash" ? "Updating LCM" : root.linkState
                    }
                    Label {
                        Layout.fillWidth: true
                        wrapMode: Text.Wrap
                        color: root.secondary
                        font.pixelSize: 13
                        text: root.bridgeReady && root.frames >= 0 ? "UART ready  ·  " + root.frames + " valid frames" : root.bridgeReady ? "UART ready" : "Connect to the LCM bridge."
                    }
                }
                ActionButton {
                    text: "Run check"
                    enabled: root.connected && root.bridgeReady && !root.busy
                    onClicked: root.startCheck()
                }
            }
            Label {
                color: root.ink
                visible: !!root.lastCommit
                text: "Last confirmed write    " + root.lastCommit
                Layout.fillWidth: true
                wrapMode: Text.Wrap
            }
            Label {
                Layout.fillWidth: true
                visible: !!root.message
                wrapMode: Text.Wrap
                color: root.failed ? root.warning : root.ink
                text: root.message
            }
            RowLayout {
                visible: root.phase === "upload" || root.phase === "flash"
                ProgressBar {
                    Layout.fillWidth: true
                    from: 0; to: 32
                    value: root.phase === "upload" ? root.page : Math.min(32, root.writes)
                }
                Label { color: root.ink; text: root.phase === "upload" ? root.page + " / 32" : root.writes + " sent" }
            }
            Rectangle { Layout.fillWidth: true; Layout.topMargin: 5; height: 1; color: root.secondary; opacity: 0.24 }
            Label { color: root.ink; text: "Firmware"; font.bold: true; font.pixelSize: 16 }
            Label {
                Layout.fillWidth: true
                color: root.ink
                textFormat: Text.PlainText
                elide: Text.ElideMiddle
                text: root.image ? "v" + root.version + "   ·   " + root.filename : "Choose an .lcm update for this board."
            }
            Label {
                Layout.fillWidth: true
                wrapMode: Text.Wrap
                color: root.fileError ? root.warning : root.secondary
                font.pixelSize: 13
                visible: !root.busy && (!!root.fileError || !!root.image)
                text: root.confirming ? "Install v" + root.version + "? Use trusted firmware for this board. The LCM will restart. Keep power connected."
                      : root.fileError || "Both slot checksums passed. The loader picks the destination."
            }
            RowLayout {
                ActionButton {
                    Layout.fillWidth: true
                    objectName: "chooseOrConfirm"
                    text: root.confirming ? "Install v" + root.version : root.image ? "Change file" : "Choose file"
                    primary: root.confirming
                    enabled: !root.busy
                    onClicked: root.confirming ? root.startUpload() : picker.open()
                }
                ActionButton {
                    Layout.fillWidth: true
                    objectName: "installOrCancel"
                    text: root.confirming ? "Cancel" : "Install…"
                    primary: enabled && !root.confirming
                    enabled: root.connected && root.bridgeReady && !!root.image && !root.busy
                    onClicked: root.confirming = !root.confirming
                }
            }
            Rectangle { Layout.fillWidth: true; Layout.topMargin: 5; height: 1; color: root.secondary; opacity: 0.24 }
            RowLayout {
                Layout.fillWidth: true
                Label { color: root.ink; text: "Next boot"; font.bold: true; font.pixelSize: 16; Layout.fillWidth: true }
                Repeater {
                    model: 2
                    ActionButton {
                        text: "Slot " + root.slotName(index)
                        enabled: !root.busy
                        primary: root.selectedSlot === index
                        onClicked: root.selectSlot(index)
                    }
                }
            }
            Label {
                Layout.fillWidth: true
                wrapMode: Text.Wrap
                font.pixelSize: 13
                color: root.secondary
                text: root.selectedSlot < 0 ? "Preview only. Boot preferences aren’t saved yet."
                      : "Slot " + root.slotName(root.selectedSlot) + " selected here only. Boot settings are unchanged."
            }
        }
    }
}
