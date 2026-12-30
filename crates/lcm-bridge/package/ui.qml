import QtQuick 2.15
import QtQuick.Controls 2.15
import QtQuick.Layouts 1.15
import Qt.labs.platform 1.0 as Native
import Vedder.vesc.vescinterface 1.0
import Vedder.vesc.utility 1.0

Rectangle {
    id: root
    anchors.fill: parent
    color: dark ? "#151322" : "#f6f5fa"
    property string tabTitle: "Ferrous Wheel"
    readonly property var commands: VescIf.commands()
    property bool connected: VescIf.isPortConnected()

    readonly property var cmd: ({
        status: 0x01,
        updateBegin: 0x30, updatePage: 0x31, updateArm: 0x32,
        updateStatus: 0x33, enterRecovery: 0x34, updateReset: 0x35,
        updateEmbedded: 0x36
    })

    property var image: null
    property bool useEmbedded: false
    property double embeddedVersion: 0
    property bool embeddedChecked: false
    readonly property bool hasSelection: !!image || useEmbedded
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
    property int page: 0
    property string lastCommit
    property bool writeConfirmed: false
    property int bridgeTxState: 0
    property bool confirmClear: false
    property bool watchingExisting: false
    property bool bridgeReady: false
    property double listeningSince: 0
    property bool lcmSeen: false
    property bool showInstallHint: false
    property string linkState: "Waiting for bridge"
    property double frames: -1
    property int seenFrames: 0
    property double lastApp: 0
    property bool live: false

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

    function openImage(url) {
        if (busy) return
        confirming = false
        message = ""
        writeConfirmed = false
        image = null
        useEmbedded = false
        version = 0
        fileError = "Choose a valid .lcm file."
        var path = decodeURIComponent(url.toString()).replace(/^file:\/\//, "")
        if (Qt.platform.os === "windows") path = path.replace(/^\/([A-Za-z]:)/, "$1")
        if (!/\.(lcm|bin)$/i.test(path)) return
        var bytes = new Uint8Array(Utility.readAllFromFile(path))
        if (bytes.length !== 13824) return
        var manifest = 13696
        var appVersion = u32(bytes, manifest + 12)
        var bodySize = u32(bytes, manifest + 16)
        var appCrc = crc(bytes, manifest, manifest + 20, 0)
        appCrc = crc(bytes, 0, manifest, appCrc)
        var vectorsOk = u32(bytes, 0) === 0x20000800
            && tag(bytes, 192, "PVAPP003")
            && bodySize >= 202 && bodySize <= 13696
        for (var vi = 4; vectorsOk && vi < 192; vi += 4) {
            var vpc = u32(bytes, vi) - 0x08000a00
            if (!(vpc & 1) || vpc < 201 || vpc >= bodySize) vectorsOk = false
        }
        if (!vectorsOk || !tag(bytes, manifest, "PVAPP003")
                || u32(bytes, manifest + 8) !== 0x08000a00
                || !appVersion
                || bytes[13822] * 256 + bytes[13823] !== appCrc) {
            fileError = "Invalid firmware image. Export a new .lcm file."
            return
        }
        image = bytes
        filename = path.split("/").pop()
        version = appVersion
        fileError = ""
    }

    function finish(text, error) {
        phase = "idle"
        pending = 0
        message = text
        failed = error
        nextPoll = 0
    }
    function clearBridgeState() {
        bridgeTxState = 0
        confirmClear = false
    }
    function watchBridge() {
        if (busy || !connected || !bridgeReady || bridgeTxState < 2) return
        confirming = false
        confirmClear = false
        watchingExisting = true
        var sending = bridgeTxState === 3
        clearBridgeState()
        phase = sending ? "waiting" : "ready"
        deadline = Date.now() + 120000
        failed = false
        message = sending
                ? "Installing firmware (" + pagesSent + " / 108). Keep power on."
                : "Firmware ready. Restart the LCM to install it."
        nextPoll = 0
    }
    function clearBridge() {
        if (!connected || !bridgeReady) return
        var ready = phase === "ready"
        if (!ready && (busy || bridgeTxState < 2)) return
        if (!confirmClear) {
            confirmClear = true
            message = !ready && bridgeTxState === 3
                    ? "The LCM is writing firmware. Discarding now may require recovery. Keep power on."
                    : "Discarding this update can interrupt a write. Keep power on."
            failed = true
            return
        }
        confirmClear = false
        phase = "reset"
        failed = false
        deadline = Date.now() + 5000
        message = "Discarding update…"
        send([cmd.updateReset])
    }
    function clearTraffic() {
        frames = -1
        live = false
        lastApp = 0
        linkState = "Waiting for LCM"
    }
    function resetLink() {
        confirming = bridgeReady = false
        showInstallHint = false
        embeddedChecked = false
        embeddedVersion = 0
        if (useEmbedded) {
            useEmbedded = false
            filename = ""
            version = 0
        }
        seenFrames = 0
        clearTraffic()
        linkState = "Waiting for bridge"
    }
    function send(bytes) {
        pending = bytes[0]
        sentAt = Date.now()
        commands.sendCustomAppData(new Uint8Array(bytes).buffer)
    }
    function startUpload() {
        if (busy || !connected || !bridgeReady || !hasSelection || writeConfirmed || !confirming || bridgeTxState >= 2) return
        confirming = false
        clearBridgeState()
        watchingExisting = false
        updateState = 0
        pagesSent = 0
        confirmedVersion = 0
        phase = "preflight"
        page = 0
        failed = false
        message = "Checking the bridge…"
        deadline = Date.now() + 15000
        nextPoll = 0
        send([cmd.updateStatus])
    }

    function sendPage() {
        if (page >= 108) {
            var c16 = crc(image, 0, image.length, 0)
            send([cmd.updateArm, (c16 >> 8) & 255, c16 & 255])
            return
        }
        var packet = new Uint8Array(130)
        packet[0] = cmd.updatePage
        packet[1] = page
        packet.set(image.subarray(page * 128, (page + 1) * 128), 2)
        send(packet)
    }

    function enterRecovery() {
        if (!connected || phase !== "ready") return
        phase = "restarting"
        send([cmd.enterRecovery])
    }
    property int updateState: 0
    property int pagesSent: 0
    property double confirmedVersion: 0

    function tick(now) {
        if (!connected) return
        if (live && now - lastApp >= 1500) {
            live = false
            linkState = "Waiting for LCM"
        }
        if (busy && now >= deadline) {
            if (phase === "reset") finish("Discard unconfirmed. Check the connection.", true)
            else finish("Update unconfirmed. Keep power on and check the bridge.", true)
            return
        }
        if (pending) {
            if (now - sentAt >= 3000) {
                resetLink()
                finish(busy ? "No bridge reply. Keep power on." : "", true)
            }
            return
        }
        if (now < nextPoll) return
        nextPoll = now + (busy ? 200 : 750)
        if (phase === "waiting" || phase === "ready") {
            nextPoll = now + 1000
            send([cmd.updateStatus])
        } else if (!busy && bridgeReady && !embeddedChecked && !image) {
            send([cmd.updateEmbedded])
        } else if (!busy) {
            send([cmd.status])
        }
    }
    function statusReply(b, now) {
        if (b.length < 15 || b.length !== 15 + b[14] || b[14] > 64 || b[1] !== 1) {
            resetLink()
            linkState = b[1] === 3 ? "UART busy" : "UART unavailable"
            if (busy) finish("Check the bridge and UART connection.", true)
            return
        }
        if (!bridgeReady) listeningSince = now
        bridgeReady = true
        var n = u32(b, 10)
        var fresh = frames >= 0 && n > frames
        frames = n
        // CMD_STATUS contains only CRC-checked short frames.
        var f = b.subarray(15)
        var framed = f[0] === 2 && f[1] + 5 === f.length && f[f.length - 1] === 3
        var loader = framed && f.length === 16 && f[2] === 36 && f[3] === 245
                         && f[4] === 80 && f[5] === 86 && f[6] === 3
        var app = framed && ((f.length === 6 && f[2] === 4)
                  || (f.length === 10 && f[2] === 51)
                  || (f[2] === 36 && f[3] === 101 && f[4] === 24))
        // Ignore cached frames. Once we see fresh traffic, treat later
        // dropouts as link errors for the rest of this connection.
        if (fresh && (app || loader)) lcmSeen = true
        showInstallHint = !lcmSeen && now - listeningSince >= 3000
        if (fresh && app) {
            lastApp = now
            ++seenFrames
        }
        live = app && lastApp > 0 && now - lastApp < 1500
        linkState = live ? "LCM connected" : loader && fresh ? "Recovery mode" : "Waiting for LCM"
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
        if (b[0] === cmd.updateStatus) {
            if (b.length !== 12 || b[1] > 5 || b[2] > 108) { finish("Unexpected status.", true); return }
            updateState = b[1]
            pagesSent = b[2]
            confirmedVersion = u32(b, 8)
            if (phase === "preflight") {
                if (updateState === 2 || updateState === 3) {
                    bridgeTxState = updateState
                    confirmClear = false
                    finish(updateState === 3
                           ? "An update is in progress (" + pagesSent + " / 108). Watch it finish or discard it."
                           : "An update is already queued. Watch it finish or discard it.", true)
                    return
                }
                if (useEmbedded) {
                    phase = "armEmbedded"
                    message = "Arming bundled firmware…"
                    deadline = now + 15000
                    send([cmd.updateEmbedded, 1])
                    return
                }
                phase = "updateBegin"
                page = 0
                message = "Preparing upload…"
                deadline = now + 120000
                send([cmd.updateBegin])
                return
            }
            var monitoring = phase === "waiting" || phase === "ready"
            if (monitoring && updateState === 4) {
                var expectedVersion = watchingExisting ? confirmedVersion : version
                if (confirmedVersion > 0 && confirmedVersion === expectedVersion && pagesSent === 108) {
                    if (!watchingExisting) writeConfirmed = true
                    lastCommit = "v" + confirmedVersion
                    watchingExisting = false
                    finish("Firmware installed.", false)
                } else {
                    watchingExisting = false
                    finish("The LCM reported an incomplete installation or a different version.", true)
                }
            } else if (monitoring && updateState === 3) {
                phase = "waiting"
                confirmClear = false
                message = "Installing firmware (" + pagesSent + " / 108). Keep power on."
            } else if (monitoring && updateState === 5) {
                watchingExisting = false
                finish("Update failed. Check the board before retrying.", true)
            } else if (monitoring && (updateState === 0 || updateState === 1)) {
                watchingExisting = false
                finish("Bridge reset before update completed. Retry.", true)
            } else if (phase === "waiting" && updateState === 2) {
                phase = "ready"
                message = "Firmware ready. Restart the LCM to install it."
            }
            return
        }
        if (b[0] === cmd.status) return statusReply(b, now)
        if (b[0] === cmd.updateEmbedded) {
            if (b.length === 6) {
                embeddedChecked = true
                embeddedVersion = b[1] === 1 ? u32(b, 2) : 0
                if (embeddedVersion > 0 && !image && !busy) {
                    useEmbedded = true
                    version = embeddedVersion
                    filename = "Universal LCM v" + embeddedVersion + " (bundled)"
                    fileError = ""
                }
                return
            }
            if (b.length === 2 && b[1] === 0) {
                phase = "waiting"
                nextPoll = now
                send([cmd.updateStatus])
                return
            }
            if (b.length === 2 && b[1] === 1) {
                bridgeTxState = 2
                confirmClear = false
                finish("Another update is already active on the bridge. Watch it finish or discard it.", true)
                return
            }
            finish("Bundled firmware unavailable. Choose a .lcm file instead.", true)
            return
        }
        var expected = b[0] === cmd.updatePage ? page : 0
        if (b.length !== 2 || b[1] !== expected) {
            if (b[0] === cmd.updateBegin && b[1] === 1) {
                bridgeTxState = 2
                confirmClear = false
                finish("Another update is already active on the bridge. Watch it finish or discard it.", true)
                return
            }
            finish("Bridge rejected the request. Reconnect and retry.", true)
            return
        }
        if (b[0] === cmd.updateBegin) {
            phase = "upload"
            page = 0
            sendPage()
            return
        }
        if (b[0] === cmd.updatePage) {
            ++page
            if (page % 9 === 0) message = "Uploading page " + page + " / 108"
            sendPage()
            return
        }
        if (b[0] === cmd.updateArm) {
            phase = "waiting"
            nextPoll = now
            send([cmd.updateStatus])
            return
        }
        if (b[0] === cmd.enterRecovery) {
            phase = "waiting"
            message = "Recovery request queued. Waiting for the bootloader…"
            nextPoll = now + 1000
            return
        }
        if (b[0] === cmd.updateReset) {
            clearBridgeState()
            updateState = 0
            pagesSent = 0
            confirmedVersion = 0
            watchingExisting = false
            finish("Update discarded.", false)
            return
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
            root.lcmSeen = false
            root.resetLink()
            root.writeConfirmed = false
            root.lastCommit = ""
            root.clearBridgeState()
            root.updateState = 0
            root.pagesSent = 0
            root.confirmedVersion = 0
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
        nameFilters: Qt.platform.os === "ios" ? ["All files (*)"] : ["Firmware updates (*.lcm *.bin)"]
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

            // Match CutOut's sunset. Use a fixed seed so resizing the tab
            // leaves every star and ridge in the same place.
            var seed = 727
            function random() {
                seed = seed * 16807 % 2147483647
                return seed / 2147483647
            }
            var sky = c.createLinearGradient(0, 0, 0, 148)
            sky.addColorStop(0, "#151322")
            sky.addColorStop(0.28, "#49335d")
            sky.addColorStop(0.52, "#b75d76")
            sky.addColorStop(0.68, "#ffae75")
            c.fillStyle = sky
            c.fillRect(0, 0, 400, 156)
            for (var i = 0; i < 112; i++)
                disc("#99fff1da", random()*400, random()*79, 0.22 + random()*0.48)

            c.save()
            c.scale(1.32, 1)
            var glow = c.createRadialGradient(205, 87, 0, 205, 87, 93)
            glow.addColorStop(0, "#ffda92")
            glow.addColorStop(0.65, "#50ff9d6c")
            glow.addColorStop(1, "#00ff8d60")
            disc(glow, 205, 87, 93)
            c.restore()
            disc("#fff1be", 267, 85, 24)
            c.fillStyle = "#55ffecce"
            c.fillRect(192, 61, 45, 0.8)
            c.fillRect(218, 65, 32, 0.8)
            c.fillRect(231, 74, 14, 0.8)
            c.fillRect(307, 57, 45, 0.8)
            c.fillRect(338, 61, 38, 0.8)

            // Sample each ridgeline at equal intervals. Small variations
            // break up the silhouettes without shipping a bitmap.
            function ridge(color, heights) {
                c.beginPath()
                c.moveTo(0,156)
                var step = 400 / (heights.length - 1)
                for (var x = 0; x < 400; x++) {
                    var k = Math.floor(x/step)
                    var y = heights[k] + (heights[k+1]-heights[k]) * (x/step-k)
                    y += Math.sin(x*0.32 + heights[0]) + 0.6*Math.sin(x*0.83) + 1.8*random()
                    c.lineTo(x,y)
                }
                c.lineTo(400,heights[heights.length-1])
                c.lineTo(400,156)
                c.fillStyle = color
                c.fill()
            }
            ridge("#d57268", [72,66,71,59,67,81,71,80,78,62,76,85,91,94,92,86,78,65,74,70,57])
            ridge("#9a4d64", [75,74,71,79,81,74,85,83,91,85,78,91,97,103,97,94,85,83,79,72,63])
            ridge("#663952", [67,72,75,83,87,81,89,94,98,90,94,101,108,106,103,99,92,89,85,77,74])
            ridge("#39253f", [72,80,83,89,86,90,98,101,96,104,108,109,113,112,108,105,101,94,96,86,81])
            ridge("#191422", [86,89,95,97,100,98,102,107,110,112,117,119,120,118,116,114,109,105,102,97,92])

            var dusk = c.createLinearGradient(0,0,236,0)
            dusk.addColorStop(0, "#ba151322")
            dusk.addColorStop(0.7, "#50151322")
            dusk.addColorStop(1, "#00151322")
            c.fillStyle = dusk
            c.fillRect(0,0,236,156)

            // The switchbacks start in the pass and widen toward the rider.
            function trail() {
                c.beginPath()
                c.moveTo(269,108)
                c.bezierCurveTo(239,112,296,114,262,119)
                c.bezierCurveTo(208,126,216,129,254,133)
                c.bezierCurveTo(296,139,269,147,220,156)
            }
            c.lineCap = "round"
            for (i = 0; i < 5; i++) {
                trail()
                c.lineWidth = 15 - i*3
                c.strokeStyle = "#12ff895d"
                c.stroke()
            }
            var road = c.createLinearGradient(0,108,0,156)
            road.addColorStop(0, "#ffefc1")
            road.addColorStop(0.65, "#ffae75")
            road.addColorStop(1, "#fa755e")
            trail()
            c.lineTo(236,156)
            c.bezierCurveTo(290,146,301,137,254,131)
            c.bezierCurveTo(223,128,217,127,262,120)
            c.bezierCurveTo(299,114,241,112,269,108)
            c.fillStyle = road
            c.fill()

            for (i = 0; i < 29; i++) {
                var x = 192 + random()*208
                var y = 116 + random()*29 - Math.abs(x-260)*0.08
                beam(x,y,2.1,"#9fffbb59")
                disc("#ffdf9c",x,y,0.34 + random()*0.38)
            }
            var shade = c.createLinearGradient(0,136,0,156)
            shade.addColorStop(0, "#00151322")
            shade.addColorStop(1, "#151322")
            c.fillStyle = shade
            c.fillRect(0,136,400,20)

            c.save()
            c.translate(112,142)
            c.scale(1, 0.07)
            beam(0, 0, 91, "#bb080715")
            c.restore()

            // Rail, tire, hub and lights, pitched up the trail.
            c.translate(112, 117)
            c.scale(0.76, 0.76)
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
    readonly property bool transferring: phase === "upload" || (phase === "waiting" && updateState === 3)
    readonly property int progressPages: phase === "upload" ? page : pagesSent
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
                                text: !root.connected ? "Disconnected"
                                      : root.transferring ? "Updating LCM" : root.linkState
                            }
                        }
                        Copy {
                            Layout.fillWidth: true
                            color: root.secondary
                            font.pixelSize: 12
                            text: !root.bridgeReady ? "Connect to the Update Bridge"
                                  : root.seenFrames + (root.seenFrames === 1 ? " frame" : " frames")
                        }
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
                    visible: root.transferring
                    spacing: 10
                    readonly property real fraction: Math.min(1, root.progressPages / 108)
                    Rectangle {
                        Layout.fillWidth: true
                        height: 6; radius: 3
                        color: root.line
                        Rectangle {
                            height: parent.height; radius: 3
                            width: parent.width * progress.fraction
                            color: root.peach
                        }
                    }
                    Copy {
                        font.weight: Font.DemiBold
                        text: root.progressPages + " / 108"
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
                RowLayout {
                    objectName: "firstInstallWarning"
                    visible: root.showInstallHint && !root.busy && !root.confirming
                    Layout.fillWidth: true
                    spacing: 10
                    Rectangle {
                        implicitWidth: 3
                        Layout.fillHeight: true
                        radius: 1.5
                        color: root.warning
                    }
                    ColumnLayout {
                        Layout.fillWidth: true
                        spacing: 3
                        Copy {
                            Layout.fillWidth: true
                            text: "First install requires an ST-Link"
                            color: root.warning
                            font.pixelSize: 15
                            font.weight: Font.Bold
                        }
                        Copy {
                            Layout.fillWidth: true
                            text: "No LCM response. If Ferrous Wheel is already installed, check the UART connection."
                        }
                    }
                }
                Rectangle {
                    visible: root.hasSelection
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
                                    text: root.writeConfirmed ? "Written to " + root.lastCommit
                                          : root.useEmbedded ? "Bundled in package" : "Checksums passed"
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
                    visible: root.confirming || !!root.fileError
                    color: root.fileError ? root.warning : root.secondary
                    text: root.confirming ? "Only install trusted firmware for this board. Keep power on until it restarts."
                          : root.fileError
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
                        text: root.confirmClear ? "Confirm discard" : "Discard update"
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
                    visible: root.phase === "ready"
                    Layout.fillWidth: true
                    spacing: 8
                    Action {
                        objectName: "enterRecovery"
                        Layout.fillWidth: true
                        visible: !root.confirmClear
                        primary: true
                        text: "Restart LCM"
                        enabled: root.connected
                        onClicked: root.enterRecovery()
                    }
                    Action {
                        objectName: "discardUpdate"
                        Layout.fillWidth: root.confirmClear
                        text: root.confirmClear ? "Confirm discard" : "Discard update"
                        enabled: root.connected && root.bridgeReady
                        onClicked: root.clearBridge()
                    }
                    Action {
                        objectName: "cancelDiscard"
                        visible: root.confirmClear
                        text: "Cancel"
                        onClicked: {
                            root.confirmClear = false
                            root.message = "Firmware ready. Restart the LCM to install it."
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
                        visible: !root.hasSelection || root.confirming
                        text: root.confirming ? "Install v" + root.version : "Choose firmware"
                        symbol: root.confirming ? "upload" : "folder"
                        primary: true
                        onClicked: root.confirming ? root.startUpload() : picker.open()
                    }
                    Action {
                        objectName: "installOrCancel"
                        Layout.fillWidth: !root.confirming
                        visible: root.hasSelection
                        text: root.confirming ? "Cancel" : "Install v" + root.version + "…"
                        symbol: root.confirming ? "" : "upload"
                        primary: !root.confirming
                        enabled: root.connected && root.bridgeReady && root.hasSelection && !root.busy && !root.writeConfirmed && root.bridgeTxState < 2
                        onClicked: root.confirming = !root.confirming
                    }
                }
            }
        }
    }
}
