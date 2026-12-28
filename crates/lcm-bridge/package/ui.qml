import QtQuick 2.15
import QtQuick.Controls 2.15
import QtQuick.Layouts 1.15
import Qt.labs.platform 1.0 as Native
import Vedder.vesc.vescinterface 1.0
import Vedder.vesc.utility 1.0

Rectangle {
    id: root
    anchors.fill: parent
    color: dark ? "#101120" : "#f6f5fa"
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
    property bool writeConfirmed: false
    property var pendingTx: null
    property int bridgeTxState: 0
    property int bridgeTxSlot: -1
    property bool confirmClear: false
    property bool watchingExisting: false
    property double lastRebootAt: 0
    property bool checkAppForReboot: false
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
    function slotMatches(bytes, slot, expected) {
        if (!expected || expected.length !== 4096 || (slot !== 0 && slot !== 1)) return false
        var start = slot * 4096
        for (var i = 0; i < 4096; ++i)
            if (bytes[start + i] !== expected[i]) return false
        return true
    }
    function openImage(url) {
        if (busy) return
        confirming = false
        message = ""
        writeConfirmed = false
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
        if (pendingTx && (pendingTx.version !== v || !slotMatches(bytes, pendingTx.slot, pendingTx.bytes)))
            pendingTx = null
        fileError = ""
        filename = path.split("/").pop()
        image = bytes
        version = v
    }

    function finish(text, error) {
        phase = "idle"
        pending = 0
        checkAppForReboot = false
        message = text
        failed = error
        nextPoll = 0
    }
    function clearBridgeState() {
        bridgeTxState = 0
        bridgeTxSlot = -1
        confirmClear = false
    }
    function watchBridge() {
        if (busy || !connected || !bridgeReady || bridgeTxState < 2 || bridgeTxSlot < 0) return
        confirming = false
        confirmClear = false
        var matchesPending = !!pendingTx && pendingTx.slot === bridgeTxSlot
        watchingExisting = !matchesPending
        targetSlot = bridgeTxSlot
        phase = "flash"
        var now = Date.now()
        deadline = now + 30000
        lastRebootAt = now
        attempts = 0
        checkAppForReboot = false
        failed = false
        message = bridgeTxState === 3 ? "Watching slot " + slotName(targetSlot) + " write. Keep power on."
                                      : "Watching armed slot " + slotName(targetSlot) + " update. Keep power on."
        nextPoll = 0
    }
    function clearBridge() {
        if (busy || !connected || !bridgeReady || bridgeTxState < 2) return
        if (!confirmClear) {
            confirmClear = true
            message = bridgeTxState === 3
                    ? "Write is in progress. Clearing stops the bridge and could interrupt an active transfer; keep power on."
                    : "Clearing stops the bridge and could interrupt an active transfer; keep power on."
            failed = true
            return
        }
        confirmClear = false
        phase = "reset"
        failed = false
        deadline = Date.now() + 5000
        message = "Clearing the bridge…"
        send([0x04])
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
        if (busy || !connected || !bridgeReady || !image || writeConfirmed || !confirming) return
        confirming = false
        clearBridgeState()
        watchingExisting = false
        checkAppForReboot = false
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
            else if (phase === "reset") finish("Bridge reset unconfirmed. Check the connection.", true)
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
        if (phase === "reset") return
        send([phase === "preflight" || (phase === "flash" && !checkAppForReboot) ? 0x13 : 1])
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
        } else if (phase === "flash" && checkAppForReboot) {
            if (loader && fresh) {
                checkAppForReboot = false
            } else if (app && fresh && !watchingExisting && attempts < 6) {
                checkAppForReboot = false
                lastRebootAt = now
                reboot()
            } else if (!app) {
                checkAppForReboot = false
            }
        }
    }
    function sendPage() {
        var start = targetSlot * 4096
        if (page === 32) {
            var sum = crc(image, start, start + 4096, 0)
            pendingTx = {
                slot: targetSlot,
                version: version,
                bytes: new Uint8Array(image.subarray(start, start + 4096))
            }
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
    function progressReply(b, now) {
        if (b.length !== 14 || b[1] > 5 || b[2] > 1) {
            finish("Unexpected bridge status. Check the package.", true)
            return
        }
        var state = b[1]
        if (phase === "preflight") {
            if (state === 2 || state === 3) {
                bridgeTxState = state
                bridgeTxSlot = b[2]
                writes = b[3]
                confirmClear = false
                finish(state === 3
                       ? "Slot " + slotName(b[2]) + " write is in progress (" + b[3] + " sent). Watch it finish or clear the bridge."
                       : "Slot " + slotName(b[2]) + " update is already armed. Watch it finish or clear the bridge.", true)
                return
            }
            clearBridgeState()
            if (state === 4 && pendingTx && b[2] === pendingTx.slot
                    && u32(b, 10) === pendingTx.version && b[3] >= 32) {
                targetSlot = pendingTx.slot
                writes = b[3]
                writeConfirmed = true
                lastCommit = "Slot " + slotName(pendingTx.slot) + "  ·  v" + pendingTx.version
                pendingTx = null
                startCheck()
                return
            }
            if (state === 5 && pendingTx && b[2] === pendingTx.slot) {
                pendingTx = null
                finish("Previous slot " + slotName(b[2]) + " update failed. Check the board before retrying.", true)
                return
            }
            pendingTx = null
            phase = "probe"
            frames = -1
            message = "Waiting for the loader to choose a slot…"
            return
        }
        if (b[2] !== targetSlot || state < 2 || state === 5) {
            clearBridgeState()
            pendingTx = null
            watchingExisting = false
            finish("Transfer stopped. Check the slot and version before retrying.", true)
            return
        }
        writes = b[3]
        if (state === 3) {
            checkAppForReboot = false
            message = "Writing slot " + slotName(targetSlot) + ". Keep power on."
        }
        if (state === 4) {
            var confirmedVer = u32(b, 10)
            var expectedVer = watchingExisting ? confirmedVer
                            : pendingTx && pendingTx.slot === targetSlot ? pendingTx.version : version
            clearBridgeState()
            if (!confirmedVer || confirmedVer !== expectedVer || writes < 32) {
                pendingTx = null
                watchingExisting = false
                finish("The loader confirmation didn’t match this update.", true)
                return
            }
            lastCommit = "Slot " + slotName(targetSlot) + "  ·  v" + confirmedVer
            if (!watchingExisting) writeConfirmed = true
            pendingTx = null
            watchingExisting = false
            startCheck()
        } else if (state === 2 && !writes && !watchingExisting && attempts < 6
                   && now - lastRebootAt >= 2500) {
            checkAppForReboot = true
        }
    }
    function receive(data) {
        var b = new Uint8Array(data)
        if (!pending || b[0] !== pending) return
        var now = Date.now()
        if (now - sentAt >= 3000 || (busy && now >= deadline)) {
            tick(now)
            return
        }
        pending = 0
        if (b[0] === 1) return statusReply(b, now)
        if (b[0] === 0x13) return progressReply(b, now)
        var expected = b[0] === 2 ? 10 : b[0] === 0x11 ? page : 0
        if (b.length !== 2 || b[1] !== expected) {
            if (b[0] === 0x12) pendingTx = null
            finish("Bridge rejected the request. Check the connection and retry.", true)
            return
        }
        if (b[0] === 2) return
        if (b[0] === 0x04) {
            clearBridgeState()
            pendingTx = null
            watchingExisting = false
            finish("Bridge cleared.", false)
            return
        }
        if (b[0] === 0x12) {
            phase = "flash"
            message = "Waiting for slot " + slotName(targetSlot) + ". Keep power on."
            deadline = now + 30000
            lastRebootAt = now
            attempts = 0
            frames = -1
            checkAppForReboot = false
            watchingExisting = false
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
            root.writeConfirmed = false
            root.lastCommit = ""
            root.pendingTx = null
            root.clearBridgeState()
            root.watchingExisting = false
            root.confirming = false
            root.finish(root.busy ? "Connection changed. Reconnect to check the bridge." : "", root.busy)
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

    // The package installs a single QML file. Draw the landscape once at the
    // width of the tab, keeping it independent of the live UART counters.
    component Trail: Canvas {
        onWidthChanged: requestPaint()
        onHeightChanged: requestPaint()
        onPaint: {
            if (!width || !height) return
            var c = getContext("2d")
            c.save()
            c.scale(width / 400, height / 156)
            function shape(fill, xy) {
                c.beginPath()
                c.moveTo(xy[0], xy[1])
                for (var i = 2; i < xy.length; i += 2) c.lineTo(xy[i], xy[i+1])
                c.closePath()
                c.fillStyle = fill
                c.fill()
            }
            function disc(fill, x, y, r) {
                c.beginPath()
                c.arc(x, y, r, 0, Math.PI * 2)
                c.fillStyle = fill
                c.fill()
            }
            function beam(x, y, r, color) {
                var glow = c.createRadialGradient(x, y, 0, x, y, r)
                glow.addColorStop(0, color)
                glow.addColorStop(1, "transparent")
                disc(glow, x, y, r)
            }

            var sky = c.createLinearGradient(0, 0, 0, 124)
            sky.addColorStop(0, "#26244d")
            sky.addColorStop(0.36, "#664982")
            sky.addColorStop(0.68, "#d87789")
            sky.addColorStop(0.94, "#ffc28e")
            c.fillStyle = sky
            c.fillRect(0, 0, 400, 156)
            beam(314, 65, 121, "#ff9364")
            for (var i = 1; i <= 48; ++i)
                disc("#a5fff5e5", i * 137 % 397, i * i * 31 % 71, i % 5 ? 0.55 : 1)
            var sun = c.createLinearGradient(0, 21, 0, 97)
            sun.addColorStop(0, "#fff4bf")
            sun.addColorStop(1, "#ff9c6b")
            disc(sun, 315, 64, 39)
            shape("#8cf59b91", [266,52, 351,50, 378,52])
            shape("#adfcaf98", [243,62, 316,59, 369,62])
            shape("#ffae8d", [268,73, 318,71, 364,73])

            // Backlit ridgelines and forest.
            shape("#9e5b80", [0,80, 93,72, 134,88, 163,76, 179,80, 235,48, 246,56,
                  253,55, 274,71, 286,73, 298,80, 337,58, 346,60, 400,31, 400,156, 0,156])
            shape("#e2928e", [235,48, 246,56, 253,55, 274,71, 256,63, 247,64, 241,59, 231,64])
            shape("#674578", [0,58, 35,75, 59,68, 100,85, 122,83, 169,103, 228,78,
                  250,84, 260,81, 287,92, 335,73, 359,52, 372,54, 400,41, 400,156, 0,156])
            shape("#413563", [0,65, 53,89, 67,86, 133,109, 201,115, 282,105, 333,89,
                  365,84, 400,61, 400,156, 0,156])
            function fir(x, y, h, fill) {
                var w = h * 0.2
                shape(fill, [x,y-h, x+w*0.56,y-h*0.52, x+w*0.27,y-h*0.56,
                    x+w*0.8,y-h*0.27, x+w*0.44,y-h*0.32, x+w,y, x-w,y,
                    x-w*0.44,y-h*0.32, x-w*0.8,y-h*0.27, x-w*0.27,y-h*0.56, x-w*0.56,y-h*0.52])
            }
            for (i = 0; i < 92; ++i) {
                var x = i * 4.5
                fir(x, 128 - Math.abs(x-190)*0.22, 7 + (i*17)%14, "#302a50")
            }
            shape("#201e3a", [0,75, 69,108, 140,128, 244,125, 324,100, 400,76, 400,156, 0,156])
            for (i = 0; i < 10; ++i) {
                fir(i*12, 116+i*3, 35 + (i*19)%35 - i*3, "#17182d")
                fir(403-i*11, 92+i*5, 54 + (i*13)%27 - i*5, "#17182d")
            }
            shape("#101120", [0,118, 44,130, 104,137, 194,140, 304,122, 370,102, 400,99, 400,156, 0,156])
            shape("#604562", [126,144, 215,136, 254,129, 327,117, 359,107, 311,125, 258,132, 223,142])

            // Rail, tire, hub and lights, pitched up the trail.
            c.translate(210, 107)
            c.rotate(-0.105)
            shape("#0b0c18", [-115,-10, -107,-15, -38,-12, -25,-6, 25,-6, 38,-12,
                  107,-15, 115,-10, 110,1, 70,11, -70,11, -110,1])
            shape("#e79c87", [-112,-11, -107,-15, -38,-12, -45,-10])
            shape("#ffeece", [41,-10, 107,-15, 111,-12])
            disc("#b88691", 0,0,33)
            disc("#090b16", 0,0,31.8)
            c.save()
            for (i = 0; i < 32; ++i) {
                c.rotate(Math.PI/16)
                shape("#282943", [-2,-30, 2,-30, 3,-26, -1,-26])
            }
            c.restore()
            disc("#47405d", 0,0,21)
            disc("#17182a", 0,0,19.4)
            c.save()
            for (i = 0; i < 12; ++i) {
                c.rotate(Math.PI/6)
                disc("#848096", 0,17,0.9)
            }
            c.restore()
            disc("#c37368", 0,0,14)
            disc("#25233a", 0,0,12.5)
            shape("#814458", [-104,-6, -40,-5, 45,-5, 104,-7, 96,0, 60,6, -60,6, -96,0])
            shape("#fa8958", [-104,-7, -23,-5, 40,-5, 104,-8, 96,-2, 60,2, -60,2, -96,-2])
            shape("#ffcf98", [-100,-7, -43,-7, 46,-6, 103,-8, 94,-6, -45,-5])
            disc("#101222", 0,-1,8)
            disc("#a6a2ad", 0,-1,4.5)
            disc("#343247", 0,-1,2.6)
            for (i = -1; i <= 1; i += 2) {
                disc("#452339", i*36,-2,1.8)
                disc("#452339", i*65,-3,1.8)
            }
            for (i = 0; i < 10; ++i) {
                c.fillStyle = "#b8faff"
                c.fillRect(52 + i * 3, -10 - i*0.16, 2, 1.6)
            }
            beam(-111,-6,19,"#ff3753")
            disc("#ff7572",-111,-6,3.4)
            var light = c.createLinearGradient(110,0,196,0)
            light.addColorStop(0, "#a1baf5ff")
            light.addColorStop(1, "#00baf5ff")
            shape(light, [110,-8, 205,-20, 205,7, 110,-4])
            beam(112,-6,22,"#93eeff")
            disc("#f4ffff",112,-6,3.8)
            c.restore()
        }
    }
    readonly property color hostBackground: Utility.getAppHexColor("normalBackground")
    readonly property bool dark: hostBackground.hslLightness < 0.5
    readonly property color ink: dark ? "#faf9ff" : "#211e36"
    readonly property color secondary: dark ? "#b6b4ca" : "#615c73"
    readonly property color line: dark ? "#39374c" : "#d9d6e4"
    readonly property color surface: dark ? "#232236" : "#ffffff"
    readonly property color peach: "#ffad7e"
    readonly property color good: dark ? "#75e5c1" : "#087353"
    readonly property color warning: dark ? "#ffb08c" : "#a33411"
    readonly property bool transferring: phase === "upload" || phase === "flash"
    readonly property bool checking: phase === "check"
    readonly property int margin: width < 360 ? 16 : 20

    component Copy: Text {
        color: root.ink
        font.pixelSize: 13
        textFormat: Text.PlainText
        wrapMode: Text.Wrap
    }

    component Icon: Canvas {
        property string kind
        property color tint
        implicitWidth: 20
        implicitHeight: 20
        onTintChanged: requestPaint()
        onKindChanged: requestPaint()
        onPaint: {
            var c = getContext("2d")
            c.clearRect(0,0,width,height)
            c.save()
            c.scale(width / 24, height / 24)
            c.strokeStyle = tint
            c.lineWidth = 2
            c.lineCap = c.lineJoin = "round"
            function stroke(points) {
                c.beginPath()
                c.moveTo(points[0],points[1])
                for (var i = 2; i < points.length; i += 2) c.lineTo(points[i], points[i+1])
                c.stroke()
            }
            switch (kind) {
            case "check": stroke([4,12, 10,18, 20,6]); break
            case "pulse": stroke([1,12, 6,12, 10,4, 14,20, 18,12, 23,12]); break
            case "upload":
                stroke([12,15, 12,3]); stroke([7,8, 12,3, 17,8])
                stroke([3,15, 3,20, 21,20, 21,15]); break
            case "folder":
                stroke([2,18, 2,5, 9,5, 12,8, 21,8, 21,18, 2,18]); break
            case "file":
                stroke([5,21, 5,3, 14,3, 19,8, 19,21, 5,21])
                stroke([14,3, 14,8, 19,8]); stroke([9,13, 15,13]); stroke([9,17, 13,17]); break
            }
            c.restore()
        }
    }

    component Action: AbstractButton {
        id: action
        property bool primary: false
        property bool flat: false
        property string symbol
        implicitWidth: label.implicitWidth + (flat ? 8 : 24)
        implicitHeight: 44
        focusPolicy: Qt.StrongFocus
        opacity: enabled ? 1 : 0.55
        contentItem: Item {
            Row {
                id: label
                anchors.centerIn: parent
                spacing: 7
                Icon {
                    visible: !!action.symbol
                    kind: action.symbol
                    tint: caption.color
                    width: 18; height: 18
                }
                Copy {
                    id: caption
                    anchors.verticalCenter: parent.verticalCenter
                    text: action.text
                    font.pixelSize: action.primary && action.symbol ? 15 : 13
                    font.weight: Font.DemiBold
                    color: action.primary ? "#27192a" : action.flat && root.dark ? root.peach : root.ink
                }
            }
        }
        background: Rectangle {
            radius: 12
            color: action.down ? action.primary ? "#ff9263" : root.line
                   : action.primary ? root.peach : action.flat ? "transparent" : root.surface
            border.width: action.visualFocus ? 2 : action.primary || action.flat ? 0 : 1
            border.color: action.visualFocus ? root.ink : root.line
        }
    }

    Flickable {
        id: view
        anchors.fill: parent
        clip: true
        contentWidth: width
        boundsBehavior: Flickable.StopAtBounds
        contentHeight: body.implicitHeight + 16
        ScrollBar.vertical: ScrollBar { policy: ScrollBar.AsNeeded }
        ColumnLayout {
            id: body
            width: Math.min(490, view.width)
            x: (view.width - width) / 2
            spacing: 0
            Trail {
                Layout.fillWidth: true
                Layout.preferredHeight: Math.round(body.width * 0.39)
                Copy {
                    x: root.margin
                    y: Math.round(parent.height * 0.086)
                    text: "Ferrous Wheel"
                    color: "#fff9f1"
                    font.pixelSize: Math.round(parent.width * 0.075)
                    font.weight: Font.Black
                    font.italic: true
                    font.letterSpacing: -0.8
                }
            }
            ColumnLayout {
                Layout.fillWidth: true
                Layout.leftMargin: root.margin
                Layout.rightMargin: root.margin
                spacing: 10
                RowLayout {
                    Layout.topMargin: 12
                    Layout.fillWidth: true
                    spacing: 8
                    ColumnLayout {
                        Layout.fillWidth: true
                        spacing: 4
                        RowLayout {
                            spacing: 8
                            Rectangle {
                                width: 9; height: 9; radius: 5
                                color: !root.connected ? root.secondary : root.busy ? root.peach
                                       : root.live ? root.good : root.secondary
                            }
                            Copy {
                                Layout.fillWidth: true
                                font.pixelSize: 16
                                font.weight: Font.DemiBold
                                text: !root.connected ? "Disconnected" : root.checking ? "Checking app"
                                      : root.transferring ? "Updating LCM" : root.linkState
                            }
                        }
                        Copy {
                            Layout.fillWidth: true
                            color: root.secondary
                            font.pixelSize: 12
                            text: !root.bridgeReady ? "Connect to the LCM bridge"
                                  : root.frames < 0 ? "UART ready" : "UART ready  ·  " + root.frames + " frames"
                        }
                    }
                    Action {
                        text: root.checking ? "Checking…" : "Run check"
                        symbol: "pulse"
                        enabled: root.connected && root.bridgeReady && !root.busy && !root.confirming
                        onClicked: root.startCheck()
                    }
                }
                Copy {
                    Layout.fillWidth: true
                    visible: !!root.message && (root.busy || root.failed || root.live)
                    text: root.message
                    color: root.failed ? root.warning : root.busy ? root.secondary : root.good
                }
                RowLayout {
                    id: progress
                    visible: root.transferring || root.checking
                    spacing: 10
                    readonly property real fraction: root.checking ? (root.samples ? Math.min(1, (root.lastSample-root.firstSample)/4000) : 0)
                                                     : Math.min(1, (root.phase === "upload" ? root.page : root.writes)/32)
                    Rectangle {
                        Layout.fillWidth: true
                        height: 6; radius: 3
                        color: root.line
                        Rectangle {
                            height: parent.height; radius: 3
                            width: parent.width * progress.fraction
                            color: root.checking ? root.good : root.peach
                        }
                    }
                    Copy {
                        font.weight: Font.DemiBold
                        text: root.checking ? Math.floor(progress.fraction * 4) + " / 4 s"
                              : root.phase === "upload" ? root.page + " / 32" : root.writes + " sent"
                    }
                }
                Rectangle { Layout.fillWidth: true; height: 1; color: root.line; Layout.topMargin: 3 }
                RowLayout {
                    Layout.fillWidth: true
                    Layout.topMargin: 3
                    Copy { text: "Firmware"; font.pixelSize: 17; font.weight: Font.DemiBold }
                    Copy {
                        Layout.fillWidth: true
                        visible: !!root.lastCommit && !root.writeConfirmed
                        horizontalAlignment: Text.AlignRight
                        text: "Last write   " + root.lastCommit
                        font.pixelSize: 12
                        color: root.secondary
                    }
                }
                Rectangle {
                    visible: !!root.image
                    Layout.fillWidth: true
                    implicitHeight: fileInfo.implicitHeight + 14
                    color: root.surface
                    radius: 12
                    RowLayout {
                        anchors.fill: parent
                        anchors.leftMargin: 12
                        anchors.rightMargin: 10
                        spacing: 10
                        Icon { kind: "file"; tint: root.secondary; width: 22; height: 22 }
                        ColumnLayout {
                            id: fileInfo
                            spacing: 3
                            Layout.fillWidth: true
                            Layout.minimumWidth: 0
                            Copy {
                                Layout.fillWidth: true
                                Layout.minimumWidth: 0
                                wrapMode: Text.NoWrap
                                elide: Text.ElideMiddle
                                text: root.filename
                                font.weight: Font.DemiBold
                            }
                            RowLayout {
                                spacing: 4
                                Icon { kind: "check"; tint: root.good; width: 13; height: 13 }
                                Copy {
                                    Layout.fillWidth: true
                                    text: root.writeConfirmed ? "Written to " + root.lastCommit : "Checksums passed"
                                    font.pixelSize: 12
                                    color: root.good
                                }
                            }
                        }
                        Action {
                            visible: !root.busy && !root.confirming
                            text: "Change"
                            flat: true
                            onClicked: picker.open()
                        }
                    }
                }
                Copy {
                    Layout.fillWidth: true
                    visible: !root.image || root.confirming
                    color: root.fileError ? root.warning : root.secondary
                    text: root.confirming ? "Install v" + root.version + "? Use a trusted file for this board. Keep power on through restart."
                          : root.fileError || "Choose an .lcm file for this board. The loader selects the inactive slot."
                }
                RowLayout {
                    visible: !root.busy && root.bridgeTxState >= 2
                    Layout.fillWidth: true
                    spacing: 8
                    Action {
                        objectName: "watchBridge"
                        Layout.fillWidth: true
                        visible: !root.confirmClear
                        text: "Watch update"
                        symbol: "pulse"
                        primary: true
                        enabled: root.connected && root.bridgeReady
                        onClicked: root.watchBridge()
                    }
                    Action {
                        objectName: "clearBridge"
                        Layout.fillWidth: root.confirmClear
                        text: root.confirmClear ? "Confirm clear" : "Clear bridge"
                        enabled: root.connected && root.bridgeReady
                        onClicked: root.clearBridge()
                    }
                    Action {
                        objectName: "cancelClear"
                        visible: root.confirmClear
                        text: "Cancel"
                        onClicked: {
                            root.confirmClear = false
                            root.message = ""
                            root.failed = false
                        }
                    }
                }
                RowLayout {
                    visible: !root.busy && !root.writeConfirmed && root.bridgeTxState < 2
                    Layout.fillWidth: true
                    spacing: 8
                    Action {
                        objectName: "chooseOrConfirm"
                        Layout.fillWidth: true
                        visible: !root.image || root.confirming
                        text: root.confirming ? "Confirm install" : "Choose firmware"
                        symbol: root.confirming ? "upload" : "folder"
                        primary: true
                        onClicked: root.confirming ? root.startUpload() : picker.open()
                    }
                    Action {
                        objectName: "installOrCancel"
                        Layout.fillWidth: !root.confirming
                        visible: !!root.image
                        text: root.confirming ? "Cancel" : "Install v" + root.version + "…"
                        symbol: root.confirming ? "" : "upload"
                        primary: !root.confirming
                        enabled: root.connected && root.bridgeReady && !!root.image && !root.busy && !root.writeConfirmed && root.bridgeTxState < 2
                        onClicked: root.confirming = !root.confirming
                    }
                }
                Rectangle { Layout.fillWidth: true; Layout.topMargin: 5; height: 1; color: root.line }
                RowLayout {
                    Layout.fillWidth: true
                    Layout.topMargin: 3
                    spacing: 12
                    ColumnLayout {
                        Layout.fillWidth: true
                        spacing: 4
                        Copy { text: "Next boot"; font.pixelSize: 16; font.weight: Font.DemiBold }
                        Copy {
                            Layout.fillWidth: true
                            color: root.secondary
                            font.pixelSize: 12
                            text: root.selectedSlot < 0 ? "Preview only" : "Slot " + root.slotName(root.selectedSlot) + " preview only"
                        }
                    }
                    Rectangle {
                        implicitWidth: 148
                        implicitHeight: 46
                        radius: 13
                        color: root.surface
                        border.color: root.line
                        Row {
                            anchors.centerIn: parent
                            Repeater {
                                model: 2
                                Action {
                                    width: 70; height: 40
                                    text: "Slot " + root.slotName(index)
                                    enabled: !root.busy
                                    flat: !primary
                                    Accessible.checkable: true
                                    Accessible.checked: primary
                                    primary: root.selectedSlot === index
                                    objectName: "bootSlot" + root.slotName(index)
                                    onClicked: root.selectSlot(index)
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}
