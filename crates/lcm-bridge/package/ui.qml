import QtQuick 2.15
import QtQuick.Controls 2.15
import QtQuick.Layouts 1.15
import QtQuick.Templates 2.15 as T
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
        updateEmbedded: 0x36,
        settingsGet: 0x40, settingsSet: 0x41, settingsPoll: 0x42,
        settingsCancel: 0x43
    })

    // Brightness presets use descending wire IDs. Show levels from low to high.
    readonly property var brightnessLevels: [15, 40, 70, 100]
    readonly property var effectNames: [
        "Off", "Solid", "Battery", "Knight Rider", "Fire", "Rainbow",
        "Breathe", "Expand", "Implode", "Sparkle", "Comet", "Police",
        "Wave", "Classic", "Rainbow Scan", "Rainbow Mirror", "Rainbow Bar",
        "The Fuzz", "Scroll 120", "Comp. Wave", "Personal Scan",
        "Temper", "Aurora", "Flux", "Interference", "Eddy Current", "Weld"
    ]
    readonly property var hiddenEffects: [3, 5, 8, 11, 14, 15, 18, 19]
    readonly property var colorSwatches: [0, 20, 36, 85, 128, 170, 200, 228]
    readonly property var dutyStops: [70, 80, 90, 95]

    property bool settingsAttempted: false
    property string settingsPhase: "idle" // "idle" | "sending" | "polling"
    readonly property bool settingsBusy: settingsPhase !== "idle"
    property int settingsSeq: 0
    property int settingsOp: 0
    property double settingsDeadline: 0
    property bool settingsLoaded: false
    property bool settingsUnsupported: false
    property bool settingsTimedOut: false
    property int settingsStatus: 0
    property int settingsGuardFlags: 0
    property int settingsPrefFlags: 0
    property int settingsPreset: 0
    property int settingsHeadlightPct: 0
    property int settingsIdleEffect: 0
    property int settingsRideEffect: 0
    property int settingsDutyPct: 70
    property int settingsPersonalHue: 0
    property int settingsDraftEffect: 2
    property int settingsDraftHue: 0
    property bool settingsPreviewActive: false
    property bool settingsPreviewCommitted: false
    property string settingsPendingKind: "" // "" | "previewEffect" | "previewHue" | "clearPreview" | "applyEffect" | "applyHue"
    property int settingsPendingVal: 0
    property string settingsInFlightKind: "" // "" | "preview" | "clear" | "commit"
    property bool settingsPreviewUnsupported: false
    property string settingsMessage: ""
    property bool settingsFailed: false

    readonly property var visibleEffects: {
        var list = []
        for (var i = 0; i < effectNames.length; ++i) {
            if (hiddenEffects.indexOf(i) < 0 || settingsIdleEffect === i)
                list.push(i)
        }
        return list
    }

    readonly property bool settingsCanWrite: settingsLoaded && (settingsGuardFlags & 0x01) !== 0
    readonly property bool settingsPrefsSaved: settingsLoaded && (settingsGuardFlags & 0x80) !== 0
    readonly property bool settingsSoundOn: (settingsPrefFlags & 0x01) !== 0
    readonly property bool settingsHeadlightsOn: (settingsPrefFlags & 0x02) !== 0
    readonly property bool settingsStatusLedsOn: (settingsPrefFlags & 0x04) !== 0
    readonly property bool settingsDutyAlertsOn: (settingsPrefFlags & 0x08) !== 0
    readonly property bool settingsIdleOn: (settingsPrefFlags & 0x10) !== 0
    readonly property bool settingsEditable: settingsAvailable && settingsCanWrite && !settingsUnsupported
        && (!lastApp || live)
    readonly property bool settingsCanEditPopup: !confirming && !demoMode && connected && bridgeReady
        && !busy && bridgeTxState < 2 && settingsCanWrite && !settingsUnsupported
        && (!lastApp || live)
        && (settingsBusy
            ? (settingsInFlightKind === "preview" || settingsInFlightKind === "clear")
            : (!pending || pending === cmd.status || pending === cmd.updateEmbedded))

    function hueRgb(hue) {
        var h = Math.max(0, Math.min(255, Math.round(hue)))
        var region = Math.floor(h / 43)
        var rem = h - region * 43
        var ramp = (rem * 6) & 0xff
        function scale255(s) { return (255 * (s + (s >> 7))) >> 8 }
        var rising = scale255(ramp)
        var falling = scale255(255 - ramp)
        switch (region) {
        case 0: return [255, rising, 0]
        case 1: return [falling, 255, 0]
        case 2: return [0, 255, rising]
        case 3: return [0, falling, 255]
        case 4: return [rising, 0, 255]
        default: return [255, 0, falling]
        }
    }
    function hueColor(hue) {
        var c = hueRgb(hue)
        return Qt.rgba(c[0] / 255, c[1] / 255, c[2] / 255, 1)
    }
    function hueHex(hue) {
        var c = hueRgb(hue)
        function hx(n) { return (n < 16 ? "0" : "") + n.toString(16).toUpperCase() }
        return "#" + hx(c[0]) + hx(c[1]) + hx(c[2])
    }
    function hueLabel(hue) {
        return hue === 0 ? "Default" : hueHex(hue)
    }
    function settingsGuardReason() {
        if (!settingsLoaded) return ""
        var g = settingsGuardFlags
        if ((g & 0x02) === 0) return "Read-only: waiting for fresh telemetry."
        if ((g & 0x08) !== 0) return "Read-only: board is locked."
        if ((g & 0x40) !== 0) return "Read-only: fault active."
        if ((g & 0x04) === 0) return "Read-only: board is moving."
        if ((g & 0x10) !== 0) return "Read-only: footpad active."
        if ((g & 0x20) !== 0) return "Read-only: local menu is open."
        return ""
    }
    function settingsBannerText() {
        var reason = settingsGuardReason()
        var unsaved = !settingsPrefsSaved ? "Changes may be lost on restart." : ""
        if (reason && unsaved) return reason + " " + unsaved
        return reason || unsaved
    }
    function settingsStatusError(code) {
        switch (code) {
        case 1: return "Not saved: board is moving."
        case 2: return "Not saved: telemetry is stale."
        case 3: return "Not saved: board is locked."
        case 4: return "Not saved: footpad active."
        case 5: return "Not saved: local menu is open."
        case 6: return "Not saved: fault active."
        case 7: return "Not saved: invalid value."
        case 8: return "Changes won’t survive a restart. Try again."
        default: return "Not saved."
        }
    }
    function effectName(id) {
        return id >= 0 && id < effectNames.length ? effectNames[id] : ("#" + id)
    }
    function clearPendingSettings() {
        settingsPendingKind = ""
        settingsPendingVal = 0
    }
    function resetPreviewState() {
        settingsPreviewActive = false
        settingsPreviewCommitted = false
        settingsInFlightKind = ""
        clearPendingSettings()
    }
    function queueSettingsOp(kind, val) {
        if ((kind === "previewEffect" || kind === "previewHue") && settingsPreviewUnsupported)
            return
        if (kind === "clearPreview" && settingsPreviewUnsupported) {
            settingsPreviewActive = false
            return
        }
        if (settingsEditable) {
            dispatchSettingsOp(kind, val)
            return
        }
        if (settingsBusy && connected && bridgeReady && settingsCanWrite && !settingsUnsupported
                && !busy && !confirming && !demoMode && bridgeTxState < 2 && (!lastApp || live)) {
            if ((settingsPendingKind === "applyEffect" || settingsPendingKind === "applyHue")
                    && (kind === "previewEffect" || kind === "previewHue" || kind === "clearPreview"))
                return
            settingsPendingKind = kind
            settingsPendingVal = val
        }
    }
    function dispatchSettingsOp(kind, val) {
        if (kind === "previewEffect") {
            settingsOp = 2
            settingsSeq = 0
            settingsTimedOut = false
            settingsInFlightKind = "preview"
            settingsPreviewActive = true
            settingsPhase = "sending"
            settingsDeadline = Date.now() + 4000
            send([cmd.settingsSet, 2, 0x80 | val])
        } else if (kind === "previewHue") {
            settingsOp = 8
            settingsSeq = 0
            settingsTimedOut = false
            settingsInFlightKind = "preview"
            settingsPreviewActive = true
            settingsPhase = "sending"
            settingsDeadline = Date.now() + 4000
            send([cmd.settingsSet, 8, val])
        } else if (kind === "clearPreview") {
            settingsOp = 2
            settingsSeq = 0
            settingsTimedOut = false
            settingsInFlightKind = "clear"
            settingsPreviewActive = false
            settingsPhase = "sending"
            settingsDeadline = Date.now() + 4000
            send([cmd.settingsSet, 2, 0xff])
        } else if (kind === "applyEffect") {
            settingsPreviewActive = false
            settingsWrite(2, val)
        } else if (kind === "applyHue") {
            settingsPreviewActive = false
            settingsWrite(7, val)
        }
    }
    function flushPendingSettings() {
        if (!settingsPendingKind) return
        var kind = settingsPendingKind
        var val = settingsPendingVal
        clearPendingSettings()
        if (!settingsEditable) return
        if ((kind === "previewEffect" || kind === "previewHue" || kind === "clearPreview")
                && settingsPreviewUnsupported)
            return
        dispatchSettingsOp(kind, val)
    }
    function selectBundle() {
        if (!embeddedVersion || busy || settingsBusy || demoMode) return
        image = null
        version = embeddedVersion
        useEmbedded = true
        filename = "Universal LCM " + formatVersion(version) + " (bundled)"
        confirming = writeConfirmed = false
        fileError = ""
    }
    function resetSettings() {
        resetPreviewState()
        effects.close()
        personalColor.close()
        firmwareMenu.close()
        settingsAttempted = false
        settingsPhase = "idle"
        settingsSeq = 0
        settingsOp = 0
        settingsDeadline = 0
        settingsLoaded = false
        settingsUnsupported = false
        settingsTimedOut = false
        settingsStatus = 0
        settingsGuardFlags = 0
        settingsPrefFlags = 0
        settingsPreset = 0
        settingsHeadlightPct = 0
        settingsIdleEffect = 0
        settingsRideEffect = 0
        settingsDutyPct = 70
        settingsPersonalHue = 0
        settingsDraftEffect = 2
        settingsDraftHue = 0
        settingsPreviewUnsupported = false
        settingsMessage = ""
        settingsFailed = false
    }
    function finishSettings(text, error) {
        settingsPhase = "idle"
        settingsInFlightKind = ""
        settingsMessage = text
        settingsFailed = error
        nextPoll = 0
        if (!error) flushPendingSettings()
        else clearPendingSettings()
    }
    function finishPreview(shouldFlush) {
        settingsPhase = "idle"
        settingsInFlightKind = ""
        nextPoll = 0
        if (shouldFlush) flushPendingSettings()
        else clearPendingSettings()
    }
    function applySettingsSnapshot(b) {
        settingsGuardFlags = b[6]
        settingsPrefFlags = b[7]
        settingsPreset = b[8]
        settingsHeadlightPct = b[9]
        settingsIdleEffect = b[10]
        settingsRideEffect = b[11]
        settingsDutyPct = b[12]
        settingsPersonalHue = b[13]
        settingsLoaded = true
    }
    // A tap supersedes an idle status or bundle query. receive() ignores
    // the displaced reply because it has a different command byte.
    readonly property bool settingsAvailable: !confirming && !demoMode && connected && bridgeReady
        && !busy && bridgeTxState < 2 && !settingsBusy
        && (!pending || pending === cmd.status || pending === cmd.updateEmbedded)
    function settingsRead() {
        if (!settingsAvailable) return
        settingsAttempted = true
        settingsInFlightKind = ""
        settingsOp = 0
        settingsSeq = 0
        settingsUnsupported = false
        settingsTimedOut = false
        settingsPhase = "sending"
        settingsFailed = false
        settingsMessage = "Reading…"
        settingsDeadline = Date.now() + 4000
        send([cmd.settingsGet])
    }
    function settingsWrite(op, value) {
        if (!settingsEditable) return
        settingsInFlightKind = "commit"
        settingsOp = op
        settingsSeq = 0
        settingsTimedOut = false
        settingsPhase = "sending"
        settingsFailed = false
        settingsMessage = "Saving…"
        settingsDeadline = Date.now() + 4000
        send([cmd.settingsSet, op, value])
    }
    function settingsCancel() {
        if (!connected || !settingsBusy) return
        if (pending === cmd.settingsGet || pending === cmd.settingsSet || pending === cmd.settingsPoll)
            pending = 0
        resetPreviewState()
        settingsPhase = "idle"
        settingsSeq = 0
        settingsLoaded = false
        settingsMessage = settingsOp ? "Save unconfirmed. Read the board again." : "Read cancelled."
        settingsFailed = true
        if (!pending) send([cmd.settingsCancel])
    }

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
        // A native picker can return during a settings read. Selection is local.
        // startUpload still serializes all bridge writes with settings traffic.
        if (busy || demoMode) return
        failed = false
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
        if (demoMode || settingsBusy || busy || !connected || !bridgeReady || bridgeTxState < 2) return
        confirming = false
        confirmClear = false
        resetSettings()
        watchingExisting = true
        restartsLeft = 0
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
        if (demoMode || settingsBusy || !connected || !bridgeReady) return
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
        resetSettings()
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
        if (demoMode) return
        pending = bytes[0]
        sentAt = Date.now()
        commands.sendCustomAppData(new Uint8Array(bytes).buffer)
    }
    function startUpload() {
        if (demoMode || busy || settingsBusy || !connected || !bridgeReady || !hasSelection || writeConfirmed || !confirming || bridgeTxState >= 2) return
        confirming = false
        clearBridgeState()
        watchingExisting = false
        updateState = 0
        pagesSent = 0
        confirmedVersion = 0
        resetSettings()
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

    // Match the BLE updater. Only a newly staged, explicitly confirmed image
    // gets automatic recovery requests. Watching an existing session is passive.
    readonly property int maxRestarts: 6
    property int restartsLeft: 0
    property double retryAfter: 0

    function startTransfer(now) {
        nextPoll = 0
        phase = "waiting"
        restartsLeft = maxRestarts
        retryAfter = 0
        deadline = now + 45000
        message = "Checking LCM update status…"
        send([cmd.updateStatus])
    }

    function requestRestart() {
        nextPoll = 0
        phase = "restarting"
        message = "Waiting for the LCM to restart…"
        send([cmd.enterRecovery])
    }

    function enterRecovery() {
        if (demoMode || !connected || phase !== "ready" || confirmClear) return
        restartsLeft = maxRestarts - 1
        deadline = Date.now() + 45000
        requestRestart()
    }
    property int updateState: 0
    property int pagesSent: 0
    property double confirmedVersion: 0
    property bool demoMode: false
    property int demoPage: 0

    function formatVersion(id) {
        return id === 2 ? "v0.2" : "v" + id
    }
    function enterDemo() {
        if (busy || settingsBusy || confirming || bridgeTxState >= 2) return
        demoPage = 0
        demoMode = true
    }
    function exitDemo() {
        demoMode = false
        demoPage = 0
    }
    function setDemoPage(value) {
        var clamped = Math.max(0, Math.min(108, Math.round(value)))
        if (demoPage !== clamped) demoPage = clamped
    }
    onDemoModeChanged: if (demoSlider.value !== demoPage) demoSlider.value = demoPage
    onDemoPageChanged: if (demoSlider.value !== demoPage) demoSlider.value = demoPage

    function tick(now) {
        if (!connected || demoMode) return
        if (live && now - lastApp >= 1500) {
            live = false
            linkState = "Waiting for LCM"
        }
        if (busy && now >= deadline) {
            if (phase === "reset") finish("Discard unconfirmed. Check the connection.", true)
            else finish("Update unconfirmed. Keep power on and check the bridge.", true)
            return
        }
        if (settingsBusy && now >= settingsDeadline) {
            var canCancel = !pending
            settingsTimedOut = true
            settingsLoaded = false
            settingsSeq = 0
            pending = 0
            resetPreviewState()
            if (canCancel) send([cmd.settingsCancel])
            finishSettings("No settings reply from the LCM. Check the connection and retry.", true)
            return
        }
        if (pending) {
            if (now - sentAt >= 3000) {
                var wasSettings = settingsBusy
                resetLink()
                if (wasSettings) {
                    settingsTimedOut = true
                    settingsSeq = 0
                    finishSettings("No bridge reply. Check the connection and retry.", true)
                }
                finish(busy ? "No bridge reply. Keep power on." : "", true)
            }
            return
        }
        if (now < nextPoll) return
        nextPoll = now + (busy ? 200 : 750)
        if (phase === "waiting" || phase === "ready") {
            nextPoll = now + (phase === "waiting" ? 150 : 1000)
            send([cmd.updateStatus])
        } else if (settingsPhase === "polling") {
            nextPoll = now + 200
            send([cmd.settingsPoll])
        } else if (!busy && bridgeReady && !embeddedChecked && !image && !confirming) {
            send([cmd.updateEmbedded])
        } else if (live && !settingsAttempted && settingsAvailable
                   && !firmwareMenu.visible && !picker.visible && (!image || writeConfirmed)) {
            settingsRead()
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
                  || (f.length === 8 && f[2] === 65)
                  || (f[2] === 36 && f[3] === 101 && f[4] === 24)
                  || ((f.length === 20 || f.length === 21) && f[2] === 36 && f[3] === 245 && f[4] === 80 && f[5] === 86 && f[6] === 252))
        // Ignore cached frames. Once we see fresh traffic, treat later
        // dropouts as link errors for the rest of this connection.
        if (fresh && (app || loader)) lcmSeen = true
        showInstallHint = !lcmSeen && now - listeningSince >= 3000
        if (fresh && loader && settingsLoaded && !settingsBusy) resetSettings()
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
        if (demoMode) {
            pending = 0
            return
        }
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
                    lastCommit = formatVersion(confirmedVersion)
                    watchingExisting = false
                    finish("Firmware installed.", false)
                } else {
                    watchingExisting = false
                    finish("The LCM reported an incomplete installation or a different version.", true)
                }
            } else if (monitoring && updateState === 3) {
                phase = "waiting"
                restartsLeft = 0
                confirmClear = false
                message = "Installing firmware (" + pagesSent + " / 108). Keep power on."
            } else if (monitoring && updateState === 5) {
                watchingExisting = false
                finish("Update failed. Check the board before retrying.", true)
            } else if (monitoring && (updateState === 0 || updateState === 1)) {
                watchingExisting = false
                finish("Bridge reset before update completed. Retry.", true)
            } else if (phase === "waiting" && updateState === 2) {
                if (now < retryAfter) return
                if (pagesSent === 0 && restartsLeft > 0) {
                    --restartsLeft
                    requestRestart()
                } else {
                    phase = "ready"
                    deadline = now + 120000
                    message = "LCM hasn’t restarted. Park the board, release both footpads and retry, or hold the power button for four seconds at startup."
                }
            }
            return
        }
        if (b[0] === cmd.status) return statusReply(b, now)
        if (b[0] === cmd.settingsGet || b[0] === cmd.settingsSet) {
            if (b.length !== 3) {
                finishSettings("Unexpected settings reply.", true)
                return
            }
            if (b[1] !== 0) {
                if ((settingsInFlightKind === "preview" || settingsInFlightKind === "clear") && b[1] === 5) {
                    settingsPreviewUnsupported = true
                    settingsPreviewActive = false
                    finishPreview(true)
                    return
                }
                var err = "Settings unavailable."
                if (b[1] === 1) err = "Wait for the firmware update to finish."
                else if (b[1] === 2) err = "Another settings request is in flight."
                else if (b[1] === 3) err = "UART is unavailable."
                else if (b[1] === 4) {
                    settingsLoaded = false
                    err = "Read the board before changing settings."
                }
                else if (b[1] === 5) err = "Invalid setting value."
                resetPreviewState()
                finishSettings(err, true)
                return
            }
            settingsSeq = b[2]
            settingsPhase = "polling"
            settingsDeadline = now + 3500
            nextPoll = now + 100
            return
        }
        if (b[0] === cmd.settingsCancel) {
            return
        }
        if (b[0] === cmd.settingsPoll) {
            if (b.length !== 14 || b[1] > 5 || b[5] > 8 || b[8] > 3 || b[9] > 100 || b[10] > 26 || b[11] > 26 || b[12] < 70 || b[12] > 95) {
                settingsSeq = 0
                resetPreviewState()
                finishSettings("Unexpected settings status.", true)
                return
            }
            if (settingsPhase !== "polling") return
            if (b[2] !== settingsSeq || b[3] !== settingsOp) return
            var sPhase = b[1]
            if (sPhase === 1 || sPhase === 2) {
                nextPoll = now + 200
                return
            }
            if (sPhase === 5) {
                settingsLoaded = false
                settingsUnsupported = true
                settingsTimedOut = false
                settingsSeq = 0
                resetPreviewState()
                finishSettings("This LCM app can’t change settings remotely. Update to LCM v0.2 or later.", true)
                return
            }
            if (sPhase === 4) {
                settingsTimedOut = true
                settingsSeq = 0
                settingsLoaded = false
                resetPreviewState()
                finishSettings("No settings reply from the LCM. Check the connection and retry.", true)
                return
            }
            if (sPhase === 3) {
                if (b[4] !== 1) {
                    settingsLoaded = false
                    settingsSeq = 0
                    resetPreviewState()
                    finishSettings("No settings returned. Read the board again.", true)
                    return
                }
                lastApp = now
                live = true
                linkState = "LCM connected"
                var inFlight = settingsInFlightKind
                settingsStatus = b[5]
                settingsUnsupported = false
                settingsTimedOut = false
                settingsSeq = 0
                if (inFlight === "preview" || inFlight === "clear") {
                    if (settingsStatus === 7) {
                        settingsPreviewUnsupported = true
                        settingsPreviewActive = false
                    } else if (settingsStatus === 0) {
                        applySettingsSnapshot(b)
                    } else {
                        settingsPreviewActive = false
                    }
                    finishPreview(true)
                    return
                }
                applySettingsSnapshot(b)
                if (settingsStatus !== 0) {
                    resetPreviewState()
                    finishSettings(settingsStatusError(settingsStatus), true)
                } else if (b[3] === 0) {
                    finishSettings(settingsGuardReason(), false)
                } else if (settingsPrefsSaved) {
                    finishSettings("Saved", false)
                } else {
                    finishSettings("Save unconfirmed. Read the board again.", true)
                }
                return
            }
            settingsSeq = 0
            resetPreviewState()
            finishSettings("Request interrupted. Read the board again.", true)
            return
        }
        if (b[0] === cmd.updateEmbedded) {
            if (phase !== "armEmbedded") {
                if (b.length !== 6) return
                embeddedChecked = true
                embeddedVersion = b[1] === 1 ? u32(b, 2) : 0
                if (embeddedVersion > 0 && !image && !fileError && !busy) {
                    selectBundle()
                }
                return
            }
            if (b.length === 2 && b[1] === 0) {
                startTransfer(now)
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
            startTransfer(now)
            return
        }
        if (b[0] === cmd.enterRecovery) {
            phase = "waiting"
            retryAfter = now + 1500
            message = "Waiting for the LCM to restart…"
            nextPoll = now + 150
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
        running: root.connected && !root.demoMode && (root.busy || root.settingsBusy || (root.visible && Qt.application.state === Qt.ApplicationActive))
        onTriggered: root.tick(Date.now())
    }
    Native.FileDialog {
        id: picker
        title: "Choose LCM firmware"
        nameFilters: Qt.platform.os === "ios" ? ["All files (*)"] : ["Firmware updates (*.lcm *.bin)"]
        onAccepted: root.openImage(file)
    }

    // The package installs a single QML file. While idle, a single static Canvas
    // renders the CutOut sunset with zero timers. During an active update, a
    // lazy-loaded layered scene animates sunset -> night -> dawn from real page
    // progress using paint-once canvases composited by the scene graph.
    component Trail: Item {
        id: trail
        clip: true
        property bool active: false
        property bool scrubbing: false
        property real progress: 0
        property bool completed: false
        property bool holding: false
        property bool aborted: false

        readonly property real kx: width / 400
        readonly property real ky: (height + 2) / 156
        property bool rideLoaded: false
        property bool rideRunning: false
        property bool finishMode: false

        readonly property var ridgeSpecs: [
            { v: 2.2, warm: "#d57268", cold: "#3c4377", top: 54, h: [72,66,71,59,67,81,71,80,78,62,76,85,91,94,92,86,78,65,74,70] },
            { v: 4.5, warm: "#9a4d64", cold: "#2b3263", top: 66, h: [75,74,71,79,81,74,85,83,91,85,78,91,97,103,97,94,85,83,79,72] },
            { v: 8.0, warm: "#663952", cold: "#1e244c", top: 62, h: [67,72,75,83,87,81,89,94,98,90,94,101,108,106,103,99,92,89,85,77] },
            { v: 14.0, warm: "#39253f", cold: "#141938", top: 66, h: [72,80,83,89,86,90,98,101,96,104,108,109,113,112,108,105,101,94,96,86] },
            { v: 24.0, warm: "#191422", cold: "#0b0e22", top: 80, h: [86,89,95,97,100,98,102,107,110,112,117,119,120,118,116,114,109,105,102,97] }
        ]

        function rng(seed) {
            var s = seed
            return function() {
                s = s * 16807 % 2147483647
                return s / 2147483647
            }
        }
        function shape(c, fill, xy) {
            c.beginPath()
            c.moveTo(xy[0], xy[1])
            for (var i = 2; i < xy.length; i += 2) c.lineTo(xy[i], xy[i + 1])
            c.closePath()
            c.fillStyle = fill
            c.fill()
        }
        function disc(c, fill, x, y, r) {
            c.beginPath()
            c.arc(x, y, r, 0, Math.PI * 2)
            c.fillStyle = fill
            c.fill()
        }
        function beam(c, x, y, r, color) {
            var glow = c.createRadialGradient(x, y, 0, x, y, r)
            glow.addColorStop(0, color)
            glow.addColorStop(1, "transparent")
            disc(c, glow, x, y, r)
        }
        function wash(c, stops, h) {
            var g = c.createLinearGradient(0, 0, 0, h || 156)
            for (var i = 0; i < stops.length; ++i) g.addColorStop(stops[i][0], stops[i][1])
            c.fillStyle = g
            c.fillRect(0, 0, 400, 156)
        }
        function ridgeYs(h, seedOffset) {
            var r = rng(727 + seedOffset)
            var ys = []
            for (var x = 0; x < 400; ++x) {
                var k = Math.floor(x / 20)
                var n = h[(k + 1) % 20]
                ys.push(h[k] + (n - h[k]) * (x / 20 - k)
                        + Math.sin(x * Math.PI / 10 + h[0])
                        + 0.6 * Math.sin(x * Math.PI * 53 / 200)
                        + 1.8 * r())
            }
            return ys
        }
        function syncMode() {
            if (aborted) {
                rideRunning = false
                finishMode = false
                rideLoaded = false
                return
            }
            if (active) {
                if (!rideLoaded) {
                    rideLoaded = true
                }
                finishMode = false
                rideRunning = true
                if (rideLoader.item) rideLoader.item.beginRide(progress)
            } else if (completed && rideLoaded && !scrubbing) {
                if (!finishMode) {
                    finishMode = true
                    rideRunning = true
                    if (rideLoader.item) rideLoader.item.beginFinish()
                }
            } else if (!completed && !holding) {
                rideRunning = false
                finishMode = false
                rideLoaded = false
            }
        }
        onActiveChanged: syncMode()
        onScrubbingChanged: {
            if (!scrubbing && !active && !holding) {
                rideRunning = false
                finishMode = false
                rideLoaded = false
            } else {
                syncMode()
            }
        }
        onProgressChanged: if (scrubbing && rideLoader.item) rideLoader.item.setProgress(progress)
        onCompletedChanged: syncMode()
        onHoldingChanged: syncMode()
        onAbortedChanged: syncMode()

        Rectangle { anchors.fill: parent; color: "#151322" }

        // Static parked sunset (used while idle; stays behind loader during handoff).
        Canvas {
            id: idleArt
            anchors.fill: parent
            visible: !trail.rideLoaded || rideLoader.status !== Loader.Ready
            onWidthChanged: if (visible) requestPaint()
            onHeightChanged: if (visible) requestPaint()
            onVisibleChanged: if (visible) requestPaint()
            onPaint: {
                if (!width || !height) return
                var c = getContext("2d")
                c.save()
                c.scale(trail.kx, trail.ky)
                var random = trail.rng(727)
                trail.wash(c, [[0, "#151322"], [0.28, "#49335d"], [0.52, "#b75d76"], [0.68, "#ffae75"]], 148)
                for (var i = 0; i < 112; ++i)
                    trail.disc(c, "#99fff1da", random() * 400, random() * 79, 0.22 + random() * 0.48)

                c.save()
                c.scale(1.32, 1)
                var glow = c.createRadialGradient(205, 87, 0, 205, 87, 93)
                glow.addColorStop(0, "#ffda92")
                glow.addColorStop(0.65, "#50ff9d6c")
                glow.addColorStop(1, "#00ff8d60")
                trail.disc(c, glow, 205, 87, 93)
                c.restore()
                trail.disc(c, "#fff1be", 267, 85, 24)
                c.fillStyle = "#55ffecce"
                c.fillRect(192, 61, 45, 0.8)
                c.fillRect(218, 65, 32, 0.8)
                c.fillRect(231, 74, 14, 0.8)
                c.fillRect(307, 57, 45, 0.8)
                c.fillRect(338, 61, 38, 0.8)

                function ridge(color, heights) {
                    c.beginPath()
                    c.moveTo(0, 156)
                    var step = 400 / (heights.length - 1)
                    for (var x = 0; x < 400; ++x) {
                        var k = Math.floor(x / step)
                        var y = heights[k] + (heights[k + 1] - heights[k]) * (x / step - k)
                        y += Math.sin(x * 0.32 + heights[0]) + 0.6 * Math.sin(x * 0.83) + 1.8 * random()
                        c.lineTo(x, y)
                    }
                    c.lineTo(400, heights[heights.length - 1])
                    c.lineTo(400, 156)
                    c.fillStyle = color
                    c.fill()
                }
                ridge("#d57268", [72,66,71,59,67,81,71,80,78,62,76,85,91,94,92,86,78,65,74,70,57])
                ridge("#9a4d64", [75,74,71,79,81,74,85,83,91,85,78,91,97,103,97,94,85,83,79,72,63])
                ridge("#663952", [67,72,75,83,87,81,89,94,98,90,94,101,108,106,103,99,92,89,85,77,74])
                ridge("#39253f", [72,80,83,89,86,90,98,101,96,104,108,109,113,112,108,105,101,94,96,86,81])
                ridge("#191422", [86,89,95,97,100,98,102,107,110,112,117,119,120,118,116,114,109,105,102,97,92])

                var dusk = c.createLinearGradient(0, 0, 236, 0)
                dusk.addColorStop(0, "#ba151322")
                dusk.addColorStop(0.7, "#50151322")
                dusk.addColorStop(1, "#00151322")
                c.fillStyle = dusk
                c.fillRect(0, 0, 236, 156)

                function swPath() {
                    c.beginPath()
                    c.moveTo(269, 108)
                    c.bezierCurveTo(239, 112, 296, 114, 262, 119)
                    c.bezierCurveTo(208, 126, 216, 129, 254, 133)
                    c.bezierCurveTo(296, 139, 269, 147, 220, 156)
                }
                c.lineCap = "round"
                for (i = 0; i < 5; ++i) {
                    swPath()
                    c.lineWidth = 15 - i * 3
                    c.strokeStyle = "#12ff895d"
                    c.stroke()
                }
                var road = c.createLinearGradient(0, 108, 0, 156)
                road.addColorStop(0, "#ffefc1")
                road.addColorStop(0.65, "#ffae75")
                road.addColorStop(1, "#fa755e")
                swPath()
                c.lineTo(236, 156)
                c.bezierCurveTo(290, 146, 301, 137, 254, 131)
                c.bezierCurveTo(223, 128, 217, 127, 262, 120)
                c.bezierCurveTo(299, 114, 241, 112, 269, 108)
                c.fillStyle = road
                c.fill()

                for (i = 0; i < 29; ++i) {
                    var fx = 192 + random() * 208
                    var fy = 116 + random() * 29 - Math.abs(fx - 260) * 0.08
                    trail.beam(c, fx, fy, 2.1, "#9fffbb59")
                    trail.disc(c, "#ffdf9c", fx, fy, 0.34 + random() * 0.38)
                }
                var shade = c.createLinearGradient(0, 136, 0, 156)
                shade.addColorStop(0, "#00151322")
                shade.addColorStop(1, "#151322")
                c.fillStyle = shade
                c.fillRect(0, 136, 400, 20)

                c.save()
                c.translate(112, 142)
                c.scale(1, 0.07)
                trail.beam(c, 0, 0, 91, "#bb080715")
                c.restore()

                c.translate(112, 117)
                c.scale(0.76, 0.76)
                c.rotate(-0.105)
                trail.shape(c, "#0b0c18", [-115,-10, -107,-15, -38,-12, -25,-6, 25,-6, 38,-12,
                    107,-15, 115,-10, 110,1, 70,11, -70,11, -110,1])
                trail.shape(c, "#e79c87", [-112,-11, -107,-15, -38,-12, -45,-10])
                trail.shape(c, "#ffeece", [41,-10, 107,-15, 111,-12])
                trail.disc(c, "#b88691", 0, 0, 33)
                trail.disc(c, "#090b16", 0, 0, 31.8)
                c.save()
                for (i = 0; i < 32; ++i) {
                    c.rotate(Math.PI / 16)
                    trail.shape(c, "#282943", [-2,-30, 2,-30, 3,-26, -1,-26])
                }
                c.restore()
                trail.disc(c, "#47405d", 0, 0, 21)
                trail.disc(c, "#17182a", 0, 0, 19.4)
                c.save()
                for (i = 0; i < 12; ++i) {
                    c.rotate(Math.PI / 6)
                    trail.disc(c, "#848096", 0, 17, 0.9)
                }
                c.restore()
                trail.disc(c, "#c37368", 0, 0, 14)
                trail.disc(c, "#25233a", 0, 0, 12.5)
                trail.shape(c, "#814458", [-104,-6, -40,-5, 45,-5, 104,-7, 96,0, 60,6, -60,6, -96,0])
                trail.shape(c, "#fa8958", [-104,-7, -23,-5, 40,-5, 104,-8, 96,-2, 60,2, -60,2, -96,-2])
                trail.shape(c, "#ffcf98", [-100,-7, -43,-7, 46,-6, 103,-8, 94,-6, -45,-5])
                trail.disc(c, "#101222", 0, -1, 8)
                trail.disc(c, "#a6a2ad", 0, -1, 4.5)
                trail.disc(c, "#343247", 0, -1, 2.6)
                for (i = -1; i <= 1; i += 2) {
                    trail.disc(c, "#452339", i * 36, -2, 1.8)
                    trail.disc(c, "#452339", i * 65, -3, 1.8)
                }
                for (i = 0; i < 10; ++i) {
                    c.fillStyle = "#b8faff"
                    c.fillRect(52 + i * 3, -10 - i * 0.16, 2, 1.6)
                }
                trail.beam(c, -111, -6, 19, "#ff3753")
                trail.disc(c, "#ff7572", -111, -6, 3.4)
                var light = c.createLinearGradient(110, 0, 196, 0)
                light.addColorStop(0, "#a1baf5ff")
                light.addColorStop(1, "#00baf5ff")
                trail.shape(c, light, [110,-8, 205,-20, 205,7, 110,-4])
                trail.beam(c, 112, -6, 22, "#93eeff")
                trail.disc(c, "#f4ffff", 112, -6, 3.8)
                c.restore()
            }
        }

        // Layered night-ride scene, only instantiated while updating or settling.
        Loader {
            id: rideLoader
            anchors.fill: parent
            active: trail.rideLoaded
            sourceComponent: rideScene
            onLoaded: {
                if (trail.finishMode) item.beginFinish()
                else item.beginRide(trail.progress)
            }
        }

        Component {
            id: rideScene
            Item {
                id: scene
                anchors.fill: parent
                property real p: 0
                property real go: 0
                property real ride: 0
                property real dist: 0
                property real t: 0
                property real done: -1
                property double lastMs: 0
                property real aur1Sy: 1
                property real boardAngle: -6
                property var flySpecs: []

                function smooth(a, b, x) {
                    var u = Math.max(0, Math.min(1, (x - a) / (b - a)))
                    return u * u * (3 - 2 * u)
                }
                function beginRide(initialP) {
                    if (done >= 0) {
                        p = Math.max(0, Math.min(1, initialP))
                        go = 0; ride = 0; dist = 0; t = 0; done = -1
                    } else if (t === 0) {
                        p = Math.max(0, Math.min(1, initialP))
                    }
                    lastMs = Date.now()
                    applyFrame()
                }
                function setProgress(nextP) {
                    p = Math.max(0, Math.min(1, nextP))
                    if (done >= 0) done = -1
                    applyFrame()
                }
                function beginFinish() {
                    if (done < 0) done = 0
                    lastMs = Date.now()
                    applyFrame()
                }
                function stepFrame() {
                    var now = Date.now()
                    var dt = lastMs > 0 ? Math.min(0.05, Math.max(0.001, (now - lastMs) / 1000)) : 0.016
                    lastMs = now
                    t += dt
                    var target = trail.finishMode ? 1 : Math.max(0, Math.min(1, trail.progress))
                    if (trail.scrubbing) p = target
                    else p += (target - p) * Math.min(1, dt * 4)
                    var on = trail.active && !trail.finishMode
                    go += ((on ? 1 : 0) - go) * Math.min(1, dt * (on ? 1.1 : 1.6))
                    if (on) ride = Math.min(1, ride + dt / 2.2)
                    dist += 90 * go * dt
                    if (trail.finishMode) {
                        done += dt
                        if (go < 0.002 && Math.abs(1 - p) < 0.002 && done >= 1.8) {
                            go = 0
                            p = 1
                            done = 2.0
                            applyFrame()
                            trail.rideRunning = false
                            return
                        }
                    }
                    applyFrame()
                }
                function applyFrame() {
                    var kx = trail.kx, ky = trail.ky
                    var n = smooth(0.08, 0.34, p) * (1 - smooth(0.76, 0.93, p))
                    var late = p > 0.55
                    var day = smooth(0.74, 0.97, p)
                    sunsetSky.opacity = late ? 0 : 1
                    dawnSky.opacity = late ? 1 : 0
                    nightSky.opacity = n
                    for (var ti = 0; ti < 3; ++ti) {
                        var tw = twinklesRep.itemAt(ti)
                        if (tw) tw.opacity = n * (0.45 + 0.55 * Math.sin(t * (0.9 + ti * 0.37) + ti * 2.1))
                    }
                    var a = smooth(0.24, 0.42, p) * (1 - smooth(0.66, 0.82, p))
                    aur1.x = (-60 + 14 * Math.sin(t * 0.16)) * kx
                    aur1.y = (2 * Math.sin(t * 0.31)) * ky
                    aur1Sy = 1 + 0.05 * Math.sin(t * 0.43)
                    aur1.opacity = a * (0.72 + 0.28 * Math.sin(t * 0.5))
                    aur2.x = (-60 - 18 * Math.sin(t * 0.12 + 1)) * kx
                    aur2.opacity = a * (0.5 + 0.35 * Math.sin(t * 0.37 + 2))

                    moonCanvas.x = (310 + 30 - 62 * smooth(0.15, 0.9, p)) * kx
                    moonCanvas.y = (8 + 62 - 62 * Math.sin(Math.PI * smooth(0.12, 0.88, p) * 0.98 + 0.02) - 4) * ky
                    moonCanvas.opacity = n

                    var q = ((t * 0.11) % 1) * 9
                    starCanvas.opacity = q < 1 ? a * Math.sin(q * Math.PI) : 0
                    starCanvas.x = (150 + q * 120) * kx
                    starCanvas.y = (14 + q * 26) * ky

                    sunCanvas.x = (60 + (late ? 22 : 0)) * kx
                    sunCanvas.y = (-60 + (late ? 52 - 62 * day : 58 * smooth(0, 0.28, p))) * ky
                    sunCanvas.opacity = late ? day : 1 - smooth(0.2, 0.32, p)
                    cloudsBox.opacity = late ? day : 1 - smooth(0.05, 0.25, p)

                    for (var ri = 0; ri < 5; ++ri) {
                        var rb = ridgesRep.itemAt(ri)
                        if (rb) {
                            rb.x = -((dist * trail.ridgeSpecs[ri].v / 90) % 400) * kx
                            rb.coldOpacity = n * 0.98
                        }
                    }

                    roadCanvas.opacity = 1 - ride
                    var rise = (1 - ride) * 34
                    pinesCanvas.opacity = ride
                    pinesCanvas.x = -((dist * 0.5) % 400) * kx
                    pinesCanvas.y = (70 + rise * 0.4) * ky
                    groundCanvas.opacity = ride
                    groundCanvas.x = -(dist % 400) * kx
                    roadColdRect.opacity = ride * n * 0.8
                    grassCanvas.opacity = ride
                    grassCanvas.x = -((dist * 1.5) % 400) * kx
                    grassCanvas.y = (138 + rise) * ky

                    var bob = go * (Math.sin(t * 2.3) * 0.7 + Math.sin(t * 5.1) * 0.25)
                    boardBox.y = bob * 0.35 * ky
                    boardAngle = -6 * (1 - ride) - ride * 1.1 + go * Math.sin(t * 1.35) * 0.8
                    wheelCanvas.rotation = (dist / 25) * 57.2957795
                    lightCanvas.opacity = 0.42 + 0.58 * n
                    poolCanvas.opacity = ride * n * (0.55 + 0.05 * Math.sin(t * 9))

                    for (var li = 0; li < 10; ++li) {
                        var led = ledsRep.itemAt(li)
                        if (!led) continue
                        var lit = Math.max(0, Math.min(1, p * 10 - li))
                        var head = lit > 0 && lit < 1
                        var sweep = done < 0 ? 0 : smooth(li * 0.07, li * 0.07 + 0.25, done)
                        led.cyanOpacity = (1 - sweep) * (head ? 0.35 + 0.65 * (0.5 + 0.5 * Math.sin(t * 5)) : lit)
                        led.greenOpacity = sweep
                    }
                    for (var fi = 0; fi < flySpecs.length; ++fi) {
                        var fl = fliesRep.itemAt(fi)
                        if (!fl) continue
                        var fs = flySpecs[fi]
                        var fx = ((fs.x - dist * 0.42 * fs.z) % 430 + 430) % 430 - 15
                        fl.x = (fx + 7 * Math.sin(t * fs.r + fs.a) - 5) * kx
                        fl.y = (fs.y + 6 * Math.sin(t * fs.r * 1.3 + fs.a * 2) - 5) * ky
                        fl.opacity = Math.max(0, Math.sin(t * fs.r * 1.7 + fs.a)) * (0.25 + 0.75 * n) * (1 - day * 0.8)
                    }
                }

                Component.onCompleted: {
                    var r = trail.rng(9137)
                    var list = []
                    for (var i = 0; i < 13; ++i) {
                        list.push({
                            x: r() * 430, y: 112 + r() * 34,
                            a: r() * 6.28, r: 0.5 + r() * 0.7, z: 0.5 + r() * 0.7
                        })
                    }
                    flySpecs = list
                    applyFrame()
                }
                onWidthChanged: applyFrame()
                onHeightChanged: applyFrame()

                Timer {
                    interval: 16
                    repeat: true
                    running: trail.rideRunning && trail.visible && root.visible && Qt.application.state === Qt.ApplicationActive
                    onRunningChanged: if (running) scene.lastMs = Date.now()
                    onTriggered: scene.stepFrame()
                }

                // ── Sky: sunset, dawn and night stacked
                Canvas {
                    id: sunsetSky
                    objectName: "sunsetSky"
                    x: 0; y: 0; width: 400 * trail.kx; height: 156 * trail.ky
                    onWidthChanged: requestPaint(); onHeightChanged: requestPaint()
                    onPaint: {
                        if (!width || !height) return
                        var c = getContext("2d")
                        c.clearRect(0, 0, width, height)
                        c.save(); c.scale(trail.kx, trail.ky)
                        var r = trail.rng(727)
                        trail.wash(c, [[0, "#151322"], [0.28, "#49335d"], [0.52, "#b75d76"], [0.68, "#ffae75"]], 148)
                        for (var i = 0; i < 112; ++i)
                            trail.disc(c, "#99fff1da", r() * 400, r() * 79, 0.22 + r() * 0.48)
                        c.restore()
                    }
                }
                Rectangle {
                    id: dawnSky
                    objectName: "dawnSky"
                    x: 0; y: 0; width: 400 * trail.kx; height: 156 * trail.ky
                    opacity: 0
                    gradient: Gradient {
                        GradientStop { position: 0.0; color: "#33406f" }
                        GradientStop { position: 0.21; color: "#6d6a9f" }
                        GradientStop { position: 0.40; color: "#d58fa3" }
                        GradientStop { position: 0.53; color: "#ffc39a" }
                        GradientStop { position: 0.66; color: "#ffe6b4" }
                        GradientStop { position: 1.0; color: "#ffe6b4" }
                    }
                }
                Canvas {
                    id: nightSky
                    objectName: "nightSky"
                    x: 0; y: 0; width: 400 * trail.kx; height: 156 * trail.ky
                    opacity: 0
                    onWidthChanged: requestPaint(); onHeightChanged: requestPaint()
                    onPaint: {
                        if (!width || !height) return
                        var c = getContext("2d")
                        c.clearRect(0, 0, width, height)
                        c.save(); c.scale(trail.kx, trail.ky)
                        var r = trail.rng(1729)
                        trail.wash(c, [[0, "#060818"], [0.3, "#0e1537"], [0.55, "#232b5e"], [0.75, "#4a4a80"]], 148)
                        c.save(); c.translate(235, 42); c.rotate(-0.42)
                        var mwCols = ["#12a9a6ff", "#12ffd9e0", "#128fc7ff"]
                        for (var i = 0; i < 26; ++i) {
                            var mx = (r() - 0.5) * 430
                            c.save(); c.translate(mx, (r() - 0.5) * 12); c.scale(2.6, 1)
                            trail.beam(c, 0, 0, 9 + r() * 9, mwCols[i % 3])
                            c.restore()
                        }
                        var mwStars = ["#55e9e8ff", "#77e9e8ff", "#99e9e8ff"]
                        for (i = 0; i < 520; ++i) {
                            var my = (r() + r() + r() - 1.5) * 24
                            trail.disc(c, mwStars[i % 3], (r() - 0.5) * 460, my, 0.12 + r() * 0.24)
                        }
                        c.restore()
                        var stCols = ["#ccffffff", "#cccfe0ff", "#ccffe9cf"]
                        for (i = 0; i < 150; ++i)
                            trail.disc(c, stCols[i % 3], r() * 400, r() * 100, 0.18 + Math.pow(r(), 5) * 0.75)
                        c.restore()
                    }
                }
                Repeater {
                    id: twinklesRep
                    model: 3
                    Canvas {
                        x: 0; y: 0; width: 400 * trail.kx; height: 90 * trail.ky
                        opacity: 0
                        onWidthChanged: requestPaint(); onHeightChanged: requestPaint()
                        onPaint: {
                            if (!width || !height) return
                            var c = getContext("2d")
                            c.clearRect(0, 0, width, height)
                            c.save(); c.scale(trail.kx, trail.ky)
                            var r = trail.rng(2301 + index * 97)
                            for (var i = 0; i < 9; ++i) {
                                var sx = r() * 400, sy = 4 + r() * 68
                                trail.beam(c, sx, sy, 3.2, "#66cfe2ff")
                                trail.disc(c, "#ffffff", sx, sy, 0.62)
                            }
                            c.restore()
                        }
                    }
                }

                // Aurora curtains painted in native pixel columns to avoid vertical seams.
                function paintAurora(c, w, h, a, b, base, amp) {
                    c.clearRect(0, 0, w, h)
                    var ky = trail.ky
                    var cols = Math.ceil(w)
                    for (var px = 0; px < cols; ++px) {
                        var x = -60 + (px / cols) * 520
                        var y = base + amp * Math.sin(x * 0.021 + a) + amp * 0.45 * Math.sin(x * 0.053 + a * 2)
                        var hgt = 40 + 15 * Math.sin(x * 0.037 + b) + 6 * Math.sin(x * 0.19 + a) + 4 * Math.sin(x * 0.43)
                        var edge = Math.min(1, Math.min((x + 60) / 70, (460 - x) / 70))
                        var s = Math.max(0, 0.55 + 0.45 * Math.sin(x * 0.017 + b))
                              * (0.75 + 0.25 * Math.sin(x * 0.29 + a)) * edge
                        if (s <= 0.002) continue
                        var y0 = (y - hgt) * ky
                        var y1 = (y + 7) * ky
                        var g = c.createLinearGradient(0, y0, 0, y1)
                        g.addColorStop(0, "rgba(160,107,255,0)")
                        g.addColorStop(0.35, "rgba(154,108,255," + (0.20 * s).toFixed(3) + ")")
                        g.addColorStop(0.75, "rgba(95,230,196," + (0.50 * s).toFixed(3) + ")")
                        g.addColorStop(0.92, "rgba(184,255,224," + (0.62 * s).toFixed(3) + ")")
                        g.addColorStop(1, "rgba(117,229,193,0)")
                        c.fillStyle = g
                        c.fillRect(px, y0, 1, y1 - y0)
                    }
                }
                Canvas {
                    id: aur1
                    x: -60 * trail.kx; y: 0; width: 520 * trail.kx; height: 112 * trail.ky
                    opacity: 0
                    transform: Scale { origin.y: aur1.height * 0.5; yScale: scene.aur1Sy }
                    onWidthChanged: requestPaint(); onHeightChanged: requestPaint()
                    onPaint: if (width && height) scene.paintAurora(getContext("2d"), width, height, 0.6, 2.1, 66, 8)
                }
                Canvas {
                    id: aur2
                    x: -60 * trail.kx; y: 0; width: 520 * trail.kx; height: 112 * trail.ky
                    opacity: 0
                    onWidthChanged: requestPaint(); onHeightChanged: requestPaint()
                    onPaint: if (width && height) scene.paintAurora(getContext("2d"), width, height, 3.1, 0.4, 53, 10)
                }
                Canvas {
                    id: moonCanvas
                    x: 310 * trail.kx; y: 8 * trail.ky; width: 60 * trail.kx; height: 60 * trail.ky
                    opacity: 0
                    onWidthChanged: requestPaint(); onHeightChanged: requestPaint()
                    onPaint: {
                        if (!width || !height) return
                        var c = getContext("2d")
                        c.clearRect(0, 0, width, height)
                        c.save(); c.scale(trail.kx, trail.ky); c.translate(-310, -8)
                        trail.beam(c, 340, 38, 29, "#55dfe6ff")
                        trail.disc(c, "#f7f3e4", 340, 38, 8.4)
                        trail.disc(c, "#dcd6cc", 337, 36, 1.7)
                        trail.disc(c, "#dcd6cc", 342.5, 40.5, 2.2)
                        trail.disc(c, "#e3ddd2", 343, 34, 1.1)
                        c.restore()
                    }
                }
                Canvas {
                    id: starCanvas
                    x: 0; y: 0; width: 60 * trail.kx; height: 10 * trail.ky
                    transformOrigin: Item.TopLeft
                    rotation: 12
                    opacity: 0
                    onWidthChanged: requestPaint(); onHeightChanged: requestPaint()
                    onPaint: {
                        if (!width || !height) return
                        var c = getContext("2d")
                        c.clearRect(0, 0, width, height)
                        c.save(); c.scale(trail.kx, trail.ky)
                        var g = c.createLinearGradient(0, 0, 56, 0)
                        g.addColorStop(0, "#00cfe2ff")
                        g.addColorStop(1, "#ffffff")
                        trail.shape(c, g, [0, 5, 56, 4.4, 56, 5.6])
                        trail.beam(c, 55, 5, 3.5, "#ccffffff")
                        c.restore()
                    }
                }
                Canvas {
                    id: sunCanvas
                    x: 60 * trail.kx; y: -60 * trail.ky; width: 414 * trail.kx; height: 300 * trail.ky
                    onWidthChanged: requestPaint(); onHeightChanged: requestPaint()
                    onPaint: {
                        if (!width || !height) return
                        var c = getContext("2d")
                        c.clearRect(0, 0, width, height)
                        c.save(); c.scale(trail.kx, trail.ky); c.translate(-60, 60)
                        c.save(); c.scale(1.32, 1)
                        var g = c.createRadialGradient(205, 87, 0, 205, 87, 93)
                        g.addColorStop(0, "#ffda92")
                        g.addColorStop(0.65, "#50ff9d6c")
                        g.addColorStop(1, "#00ff8d60")
                        trail.disc(c, g, 205, 87, 93)
                        c.restore()
                        trail.disc(c, "#fff1be", 267, 85, 24)
                        c.restore()
                    }
                }
                Item {
                    id: cloudsBox
                    anchors.fill: parent
                    Repeater {
                        model: [[192,61,45], [218,65,32], [231,74,14], [307,57,45], [338,61,38]]
                        Rectangle {
                            x: modelData[0] * trail.kx
                            y: modelData[1] * trail.ky
                            width: modelData[2] * trail.kx
                            height: Math.max(1, 0.8 * trail.ky)
                            color: "#55ffecce"
                        }
                    }
                }

                // ── Ridges: wrapped silhouettes scrolling with parallax
                Repeater {
                    id: ridgesRep
                    model: trail.ridgeSpecs
                    Item {
                        id: ridgePair
                        x: 0; y: modelData.top * trail.ky
                        width: 800 * trail.kx
                        height: (156 - modelData.top) * trail.ky
                        property real coldOpacity: 0
                        readonly property var ys: trail.ridgeYs(modelData.h, index * 31)
                        function paintRidge(c, col, rim) {
                            c.clearRect(0, 0, width, height)
                            c.save(); c.scale(trail.kx, trail.ky); c.translate(0, -modelData.top)
                            c.beginPath()
                            c.moveTo(0, 156)
                            for (var x = 0; x <= 800; ++x) c.lineTo(x, ys[x % 400])
                            c.lineTo(800, 156)
                            c.fillStyle = col
                            c.fill()
                            if (rim) {
                                c.beginPath()
                                for (x = 0; x <= 800; ++x) c.lineTo(x, ys[x % 400] + 0.3)
                                c.strokeStyle = rim
                                c.lineWidth = 0.6
                                c.stroke()
                            }
                            c.restore()
                        }
                        Canvas {
                            anchors.fill: parent
                            onWidthChanged: requestPaint(); onHeightChanged: requestPaint()
                            onPaint: if (width && height) ridgePair.paintRidge(getContext("2d"), modelData.warm, null)
                        }
                        Canvas {
                            anchors.fill: parent
                            opacity: ridgePair.coldOpacity
                            onWidthChanged: requestPaint(); onHeightChanged: requestPaint()
                            onPaint: if (width && height) ridgePair.paintRidge(getContext("2d"), modelData.cold, "#228fa4e8")
                        }
                    }
                }
                Rectangle {
                    x: 0; y: 0; width: 236 * trail.kx; height: 156 * trail.ky
                    gradient: Gradient {
                        orientation: Gradient.Horizontal
                        GradientStop { position: 0.0; color: "#ba151322" }
                        GradientStop { position: 0.7; color: "#50151322" }
                        GradientStop { position: 1.0; color: "#00151322" }
                    }
                }

                // ── Parked switchbacks: fade as the ride begins
                Canvas {
                    id: roadCanvas
                    x: 0; y: 100 * trail.ky; width: 400 * trail.kx; height: 56 * trail.ky
                    onWidthChanged: requestPaint(); onHeightChanged: requestPaint()
                    onPaint: {
                        if (!width || !height) return
                        var c = getContext("2d")
                        c.clearRect(0, 0, width, height)
                        c.save(); c.scale(trail.kx, trail.ky); c.translate(0, -100)
                        function swPath() {
                            c.beginPath()
                            c.moveTo(269, 108)
                            c.bezierCurveTo(239, 112, 296, 114, 262, 119)
                            c.bezierCurveTo(208, 126, 216, 129, 254, 133)
                            c.bezierCurveTo(296, 139, 269, 147, 220, 156)
                        }
                        c.lineCap = "round"
                        for (var i = 0; i < 5; ++i) {
                            swPath(); c.lineWidth = 15 - i * 3; c.strokeStyle = "#12ff895d"; c.stroke()
                        }
                        var g = c.createLinearGradient(0, 108, 0, 156)
                        g.addColorStop(0, "#ffefc1"); g.addColorStop(0.65, "#ffae75"); g.addColorStop(1, "#fa755e")
                        swPath()
                        c.lineTo(236, 156)
                        c.bezierCurveTo(290, 146, 301, 137, 254, 131)
                        c.bezierCurveTo(223, 128, 217, 127, 262, 120)
                        c.bezierCurveTo(299, 114, 241, 112, 269, 108)
                        c.fillStyle = g; c.fill()
                        var s = c.createLinearGradient(0, 136, 0, 156)
                        s.addColorStop(0, "#00151322"); s.addColorStop(1, "#151322")
                        c.fillStyle = s; c.fillRect(0, 136, 400, 20)
                        c.restore()
                    }
                }

                // ── Ride foreground: pines, ground trail, night tint
                function wrapDraw(x, r, fn) {
                    fn(x); fn(x + 400)
                    if (x < r) fn(x + 800)
                    if (x > 400 - r) fn(x - 400)
                }
                Canvas {
                    id: pinesCanvas
                    x: 0; y: 70 * trail.ky; width: 800 * trail.kx; height: 86 * trail.ky
                    opacity: 0
                    onWidthChanged: requestPaint(); onHeightChanged: requestPaint()
                    onPaint: {
                        if (!width || !height) return
                        var c = getContext("2d")
                        c.clearRect(0, 0, width, height)
                        c.save(); c.scale(trail.kx, trail.ky); c.translate(0, -70)
                        var r = trail.rng(4421)
                        var x = 8
                        while (x < 392) {
                            var h = 13 + Math.pow(r(), 1.7) * 42
                            var w = h * (0.17 + r() * 0.05)
                            var n = 5 + Math.floor(h / 8)
                            var j = []
                            for (var k = 0; k < n; ++k) j.push(r())
                            scene.wrapDraw(x, 20, function(X) {
                                var pts = [X, 143 - h]
                                for (var i = 1; i <= n; ++i)
                                    pts.push(X + w * (i / n) * (0.85 + 0.3 * j[i - 1]), 143 - h + h * 0.92 * i / n,
                                             X + w * (i / n) * 0.5, 143 - h + h * 0.92 * i / n - 0.6)
                                for (i = n; i > 0; --i)
                                    pts.push(X - w * (i / n) * 0.5, 143 - h + h * 0.92 * i / n - 0.6,
                                             X - w * (i / n) * (0.8 + 0.35 * j[n - i]), 143 - h + h * 0.92 * i / n)
                                trail.shape(c, "#0c0b19", pts)
                                c.fillRect(X - 0.7, 140, 1.4, 4)
                            })
                            x += r() < 0.24 ? 42 + r() * 46 : 5 + r() * 13
                        }
                        c.restore()
                    }
                }
                Canvas {
                    id: groundCanvas
                    x: 0; y: 136 * trail.ky; width: 800 * trail.kx; height: 20 * trail.ky
                    opacity: 0
                    onWidthChanged: requestPaint(); onHeightChanged: requestPaint()
                    onPaint: {
                        if (!width || !height) return
                        var c = getContext("2d")
                        c.clearRect(0, 0, width, height)
                        c.save(); c.scale(trail.kx, trail.ky); c.translate(0, -136)
                        c.fillStyle = "#0b0a17"; c.fillRect(0, 142, 800, 14)
                        var g = c.createLinearGradient(0, 141.4, 0, 149)
                        g.addColorStop(0, "#f2a47e"); g.addColorStop(0.16, "#a35d66"); g.addColorStop(1, "#002b1c33")
                        c.fillStyle = g; c.fillRect(0, 141.6, 800, 7.5)
                        var r = trail.rng(5503)
                        for (var i = 0; i < 60; ++i) {
                            var gx = r() * 400, gy = 143.4 + r() * 4.4, gw = 2 + r() * 9
                            var col = i % 3 ? "#661a1126" : "#44ffd9ac"
                            scene.wrapDraw(gx, 12, function(X) { c.fillStyle = col; c.fillRect(X, gy, gw, 0.6) })
                        }
                        c.restore()
                    }
                }
                Rectangle {
                    id: roadColdRect
                    x: 0; y: 141.5 * trail.ky; width: 400 * trail.kx; height: 8 * trail.ky
                    opacity: 0
                    gradient: Gradient {
                        GradientStop { position: 0.0; color: "#182046" }
                        GradientStop { position: 1.0; color: "#000b0e22" }
                    }
                }

                // ── Ground shadow & headlight pool
                Canvas {
                    x: 10 * trail.kx; y: 130 * trail.ky; width: 204 * trail.kx; height: 24 * trail.ky
                    onWidthChanged: requestPaint(); onHeightChanged: requestPaint()
                    onPaint: {
                        if (!width || !height) return
                        var c = getContext("2d")
                        c.clearRect(0, 0, width, height)
                        c.save(); c.scale(trail.kx, trail.ky); c.translate(-10, -130)
                        c.translate(112, 142); c.scale(1, 0.07)
                        trail.beam(c, 0, 0, 91, "#bb080715")
                        c.restore()
                    }
                }
                Canvas {
                    id: poolCanvas
                    x: 185 * trail.kx; y: 136 * trail.ky; width: 200 * trail.kx; height: 14 * trail.ky
                    opacity: 0
                    onWidthChanged: requestPaint(); onHeightChanged: requestPaint()
                    onPaint: {
                        if (!width || !height) return
                        var c = getContext("2d")
                        c.clearRect(0, 0, width, height)
                        c.save(); c.scale(trail.kx, trail.ky); c.translate(-185, -136)
                        c.translate(262, 143); c.scale(1, 0.075)
                        trail.beam(c, 0, 0, 72, "#ccd9f7ff")
                        c.restore()
                    }
                }

                // ── Board: split so the wheel turns and the 10 LEDs show real pages
                Item {
                    id: boardBox
                    x: 0; y: 0; width: parent.width; height: parent.height
                    transform: Rotation {
                        origin.x: 112 * trail.kx
                        origin.y: 142 * trail.ky
                        angle: scene.boardAngle
                    }
                    Canvas {
                        x: 10 * trail.kx; y: 85 * trail.ky; width: 204 * trail.kx; height: 64 * trail.ky
                        onWidthChanged: requestPaint(); onHeightChanged: requestPaint()
                        onPaint: {
                            if (!width || !height) return
                            var c = getContext("2d")
                            c.clearRect(0, 0, width, height)
                            c.save(); c.scale(trail.kx, trail.ky); c.translate(102, 32); c.scale(0.76, 0.76)
                            trail.shape(c, "#0b0c18", [-115,-10,-107,-15,-38,-12,-25,-6,25,-6,38,-12,
                                107,-15,115,-10,110,1,70,11,-70,11,-110,1])
                            trail.shape(c, "#e79c87", [-112,-11,-107,-15,-38,-12,-45,-10])
                            trail.shape(c, "#ffeece", [41,-10,107,-15,111,-12])
                            c.restore()
                        }
                    }
                    Canvas {
                        id: wheelCanvas
                        x: 86 * trail.kx; y: 91 * trail.ky; width: 52 * trail.kx; height: 52 * trail.ky
                        transformOrigin: Item.Center
                        onWidthChanged: requestPaint(); onHeightChanged: requestPaint()
                        onPaint: {
                            if (!width || !height) return
                            var c = getContext("2d")
                            c.clearRect(0, 0, width, height)
                            c.save(); c.scale(trail.kx, trail.ky); c.translate(26, 26); c.scale(0.76, 0.76)
                            trail.disc(c, "#b88691", 0, 0, 33)
                            trail.disc(c, "#090b16", 0, 0, 31.8)
                            c.save()
                            for (var i = 0; i < 32; ++i) {
                                c.rotate(Math.PI / 16)
                                trail.shape(c, "#343654", [-2,-30, 2,-30, 3,-26, -1,-26])
                            }
                            c.restore()
                            trail.disc(c, "#47405d", 0, 0, 21)
                            trail.disc(c, "#17182a", 0, 0, 19.4)
                            c.save()
                            for (i = 0; i < 12; ++i) {
                                c.rotate(Math.PI / 6)
                                trail.disc(c, "#848096", 0, 17, 0.9)
                            }
                            c.restore()
                            trail.disc(c, "#c37368", 0, 0, 14)
                            trail.disc(c, "#25233a", 0, 0, 12.5)
                            c.save()
                            for (i = 0; i < 5; ++i) {
                                c.rotate(Math.PI * 0.4)
                                trail.shape(c, "#5b5673", [-1.4,-12, 1.4,-12, 0.9,-7, -0.9,-7])
                            }
                            c.restore()
                            c.restore()
                        }
                    }
                    Canvas {
                        id: lightCanvas
                        x: 150 * trail.kx; y: 55 * trail.ky; width: 250 * trail.kx; height: 110 * trail.ky
                        opacity: 0.42
                        onWidthChanged: requestPaint(); onHeightChanged: requestPaint()
                        onPaint: {
                            if (!width || !height) return
                            var c = getContext("2d")
                            c.clearRect(0, 0, width, height)
                            c.save(); c.scale(trail.kx, trail.ky); c.translate(-38, 62); c.scale(0.76, 0.76)
                            var g = c.createLinearGradient(110, 0, 330, 0)
                            g.addColorStop(0, "#b0d3fbff")
                            g.addColorStop(0.35, "#44baf5ff")
                            g.addColorStop(1, "#00baf5ff")
                            for (var i = 0; i < 5; ++i) {
                                c.globalAlpha = 0.34
                                var k = 1 + i * 0.55
                                trail.shape(c, g, [111,-8, 340,-8 - 9 * k, 340,-1 + 9 * k, 111,-4])
                            }
                            c.globalAlpha = 1
                            c.restore()
                        }
                    }
                    Canvas {
                        x: 10 * trail.kx; y: 85 * trail.ky; width: 204 * trail.kx; height: 64 * trail.ky
                        onWidthChanged: requestPaint(); onHeightChanged: requestPaint()
                        onPaint: {
                            if (!width || !height) return
                            var c = getContext("2d")
                            c.clearRect(0, 0, width, height)
                            c.save(); c.scale(trail.kx, trail.ky); c.translate(102, 32); c.scale(0.76, 0.76)
                            trail.shape(c, "#814458", [-104,-6,-40,-5,45,-5,104,-7,96,0,60,6,-60,6,-96,0])
                            trail.shape(c, "#fa8958", [-104,-7,-23,-5,40,-5,104,-8,96,-2,60,2,-60,2,-96,-2])
                            trail.shape(c, "#ffcf98", [-100,-7,-43,-7,46,-6,103,-8,94,-6,-45,-5])
                            trail.disc(c, "#101222", 0, -1, 8)
                            trail.disc(c, "#a6a2ad", 0, -1, 4.5)
                            trail.disc(c, "#343247", 0, -1, 2.6)
                            for (var s = -1; s <= 1; s += 2) {
                                trail.disc(c, "#452339", s * 36, -2, 1.8)
                                trail.disc(c, "#452339", s * 65, -3, 1.8)
                            }
                            for (var i = 0; i < 10; ++i) {
                                c.fillStyle = "#33222f"
                                c.fillRect(50 + i * 4, -11.2 - i * 0.16, 3, 2.4)
                            }
                            trail.beam(c, -111, -6, 19, "#ff3753")
                            trail.disc(c, "#ff7572", -111, -6, 3.4)
                            trail.beam(c, 112, -6, 22, "#93eeff")
                            trail.disc(c, "#f4ffff", 112, -6, 3.8)
                            c.restore()
                        }
                    }
                    // 10 live progress LEDs aligned directly over the board's LED bar recesses.
                    Repeater {
                        id: ledsRep
                        model: 10
                        Item {
                            id: ledItem
                            objectName: "progressLed" + index
                            property real cyanOpacity: 0
                            property real greenOpacity: 0
                            x: (150 + index * 3.04) * trail.kx
                            y: (108.488 - index * 0.1216) * trail.ky
                            width: 2.28 * trail.kx
                            height: 1.824 * trail.ky
                            Item {
                                anchors.fill: parent
                                opacity: ledItem.cyanOpacity
                                Rectangle {
                                    anchors.centerIn: parent
                                    width: 9.5 * trail.kx; height: 9.5 * trail.ky
                                    radius: width * 0.5; color: "#1cc9fbff"
                                }
                                Rectangle {
                                    anchors.centerIn: parent
                                    width: 5.5 * trail.kx; height: 5.5 * trail.ky
                                    radius: width * 0.5; color: "#3ac9fbff"
                                }
                                Rectangle { anchors.fill: parent; color: "#c9fbff" }
                            }
                            Item {
                                anchors.fill: parent
                                opacity: ledItem.greenOpacity
                                Rectangle {
                                    anchors.centerIn: parent
                                    width: 9.5 * trail.kx; height: 9.5 * trail.ky
                                    radius: width * 0.5; color: "#1c75e5a0"
                                }
                                Rectangle {
                                    anchors.centerIn: parent
                                    width: 5.5 * trail.kx; height: 5.5 * trail.ky
                                    radius: width * 0.5; color: "#3a75e5a0"
                                }
                                Rectangle { anchors.fill: parent; color: "#75e5a0" }
                            }
                        }
                    }
                }

                // Drifting fireflies (pure scene-graph items, zero extra textures).
                Repeater {
                    id: fliesRep
                    model: 13
                    Item {
                        width: 10 * trail.kx; height: 10 * trail.ky
                        opacity: 0
                        Rectangle {
                            anchors.centerIn: parent
                            width: 9 * trail.kx; height: 9 * trail.ky
                            radius: width * 0.5; color: "#18ffd27a"
                        }
                        Rectangle {
                            anchors.centerIn: parent
                            width: 5 * trail.kx; height: 5 * trail.ky
                            radius: width * 0.5; color: "#38ffd27a"
                        }
                        Rectangle {
                            anchors.centerIn: parent
                            width: Math.max(1.5, 1.5 * trail.kx); height: Math.max(1.5, 1.5 * trail.ky)
                            radius: width * 0.5; color: "#fff0b8"
                        }
                    }
                }

                // Foreground grass tufts scrolling fastest.
                Canvas {
                    id: grassCanvas
                    x: 0; y: 138 * trail.ky; width: 800 * trail.kx; height: 18 * trail.ky
                    opacity: 0
                    onWidthChanged: requestPaint(); onHeightChanged: requestPaint()
                    onPaint: {
                        if (!width || !height) return
                        var c = getContext("2d")
                        c.clearRect(0, 0, width, height)
                        c.save(); c.scale(trail.kx, trail.ky); c.translate(0, -138)
                        c.strokeStyle = "#060510"; c.lineCap = "round"
                        var r = trail.rng(7717)
                        for (var i = 0; i < 34; ++i) {
                            var gx = r() * 400
                            var n = 5 + Math.floor(r() * 7)
                            var q = []
                            for (var qi = 0; qi < 12; ++qi) q.push(r())
                            scene.wrapDraw(gx, 16, function(X) {
                                for (var k = 0; k < n; ++k) {
                                    var h = 3 + q[k] * 7
                                    c.lineWidth = 0.9
                                    c.beginPath()
                                    c.moveTo(X + k * 1.5, 157)
                                    c.quadraticCurveTo(X + k * 1.5, 157 - h * 0.6,
                                                       X + k * 1.5 + (q[(k + 5) % 12] - 0.35) * 6, 157 - h)
                                    c.stroke()
                                }
                            })
                        }
                        c.fillStyle = "#060510"; c.fillRect(0, 154, 800, 3)
                        c.restore()
                    }
                }
            }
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
            case "prev": stroke([15,6, 9,12, 15,18]); break
            case "next": stroke([9,6, 15,12, 9,18]); break
            case "refresh":
                c.beginPath(); c.arc(12, 12, 7, 0.5, Math.PI * 1.9); c.stroke()
                stroke([16,4, 19,7, 15,9]); break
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

    readonly property int gap: height < 560 ? 6 : height < 660 ? 10 : 14
    readonly property int rowHeight: Math.max(44, Math.min(66, Math.floor((height - 340) / 6)))
    readonly property int labelWidth: width < 360 ? 82 : 104
    readonly property int inset: width < 360 ? 9 : 14

    component SwitchRow: AbstractButton {
        id: control
        property bool on
        Layout.fillWidth: true
        Layout.preferredWidth: 1
        implicitHeight: root.rowHeight
        enabled: root.settingsEditable
        Accessible.role: Accessible.CheckBox
        Accessible.checked: on
        Accessible.name: text
        contentItem: RowLayout {
            spacing: 4
            Copy {
                Layout.fillWidth: true
                text: control.text
                font.pixelSize: root.width < 360 ? 13 : 15
                font.weight: Font.Medium
            }
            Rectangle {
                implicitWidth: 40
                implicitHeight: 24
                radius: 12
                color: control.on ? root.peach : root.line
                Rectangle {
                    x: control.on ? 19 : 3
                    y: 3
                    width: 18; height: 18; radius: 9
                    color: control.on ? "#281c2a" : root.ink
                }
            }
        }
        background: Rectangle {
            radius: 8
            color: control.down ? root.line : "transparent"
            border.width: control.visualFocus ? 2 : 0
            border.color: root.peach
        }
    }

    component Rule: Rectangle {
        Layout.fillWidth: true
        implicitHeight: 1
        color: root.line
    }

    component Levels: RowLayout {
        id: levels
        property string title
        property var options
        property int current
        property int operation
        property bool active: true
        Layout.fillWidth: true
        Layout.preferredHeight: root.rowHeight
        spacing: 0
        Column {
            Layout.preferredWidth: root.labelWidth
            Copy {
                text: levels.title
                font.pixelSize: root.width < 360 ? 13 : 15
                font.weight: Font.Medium
            }
            Copy {
                visible: !levels.active || levels.options.indexOf(levels.current) < 0
                text: levels.active ? levels.current + "%" : "Off"
                color: root.secondary
            }
        }
        Rectangle {
            Layout.fillWidth: true
            implicitHeight: 38
            color: root.color
            radius: 10
            RowLayout {
                anchors.centerIn: parent
                width: parent.width - 4
                height: 44
                spacing: 0
                Repeater {
                    model: levels.options
                    AbstractButton {
                        id: choice
                        readonly property int value: levels.operation === 1 ? 3 - index : modelData
                        readonly property bool selected: levels.active && levels.current === modelData
                        objectName: (levels.operation === 1 ? "brightnessChoice" : "dutyChoice") + value
                        Layout.fillWidth: true
                        Layout.preferredWidth: 1
                        Layout.fillHeight: true
                        enabled: root.settingsEditable
                        text: modelData + "%"
                        Accessible.name: levels.title + " " + text
                        Accessible.role: Accessible.RadioButton
                        Accessible.checked: selected
                        onClicked: root.settingsWrite(levels.operation, value)
                        contentItem: Copy {
                            text: choice.text
                            horizontalAlignment: Text.AlignHCenter
                            verticalAlignment: Text.AlignVCenter
                            font.pixelSize: root.width < 360 ? 12 : 13
                            font.weight: choice.selected ? Font.Bold : Font.Medium
                            color: choice.selected ? "#27192a" : root.secondary
                        }
                        background: Rectangle {
                            radius: 8
                            color: choice.selected ? root.peach : choice.down ? root.line : "transparent"
                            border.width: choice.visualFocus ? 2 : 0
                            border.color: root.ink
                        }
                        topInset: 5
                        bottomInset: 5
                    }
                }
            }
        }
    }

    Popup {
        id: firmwareMenu
        objectName: "firmwareMenu"
        parent: root
        x: more.mapToItem(root, more.width, 0).x - width
        y: Math.min(root.height - height - 8, more.mapToItem(root, 0, more.height).y + 5)
        width: Math.min(260, root.width - 24)
        modal: true
        focus: true
        padding: 6
        Overlay.modal: Rectangle { color: root.dark ? "#99090812" : "#55151322" }
        background: Rectangle { radius: 14; color: root.surface; border.color: root.line }
        contentItem: ColumnLayout {
            spacing: 2
            Action {
                objectName: "chooseFile"
                Layout.fillWidth: true
                flat: true
                symbol: "folder"
                text: "Choose firmware file…"
                onClicked: { firmwareMenu.close(); picker.open() }
            }
            Action {
                objectName: "restoreBundle"
                Layout.fillWidth: true
                visible: root.embeddedVersion > 0 && !root.useEmbedded
                flat: true
                text: "Use bundled " + root.formatVersion(root.embeddedVersion)
                onClicked: { firmwareMenu.close(); root.selectBundle() }
            }
        }
    }

    Popup {
        id: effects
        objectName: "effects"
        parent: root
        x: (root.width - width) / 2
        y: (root.height - height) / 2
        width: Math.min(440, root.width - 16)
        padding: root.inset
        modal: true
        focus: true
        Overlay.modal: Rectangle { color: root.dark ? "#99090812" : "#55151322" }
        onClosed: {
            if (!root.settingsPreviewCommitted
                    && (root.settingsPreviewActive || root.settingsPendingKind === "previewEffect")) {
                root.queueSettingsOp("clearPreview", 0)
            }
        }
        background: Rectangle { radius: 18; color: root.surface; border.color: root.line }
        contentItem: ColumnLayout {
            spacing: 8
            Copy { text: "Bar effect"; font.pixelSize: 18; font.weight: Font.DemiBold }
            GridLayout {
                columns: 3
                columnSpacing: 4
                rowSpacing: 4
                Layout.fillWidth: true
                Repeater {
                    model: root.visibleEffects
                    AbstractButton {
                        id: effect
                        objectName: "effectChoice" + modelData
                        readonly property bool selected: root.settingsDraftEffect === modelData
                        text: root.effectName(modelData)
                        Layout.fillWidth: true
                        Layout.preferredWidth: 1
                        implicitHeight: Math.max(32, Math.min(44, Math.floor((root.height - 196) / 7)))
                        enabled: root.settingsCanEditPopup
                        onClicked: {
                            root.settingsDraftEffect = modelData
                            root.queueSettingsOp("previewEffect", modelData)
                        }
                        Accessible.role: Accessible.RadioButton
                        Accessible.checked: selected
                        contentItem: Copy {
                            text: effect.text
                            font.pixelSize: root.width < 360 ? 11 : 13
                            font.weight: Font.Medium
                            color: effect.selected ? "#27192a" : root.ink
                            horizontalAlignment: Text.AlignHCenter
                            verticalAlignment: Text.AlignVCenter
                            elide: Text.ElideRight
                        }
                        background: Rectangle {
                            color: effect.selected ? root.peach : effect.down ? root.line : root.color
                            radius: 8
                            border.color: effect.visualFocus ? root.ink : "transparent"
                        }
                    }
                }
            }
            Copy {
                Layout.fillWidth: true
                color: root.secondary
                text: root.settingsDraftEffect === 2
                      ? (root.settingsIdleEffect === 2 && root.settingsRideEffect !== 5
                         ? "Shows " + root.effectName(root.settingsRideEffect) + " while riding."
                         : "Shows Rainbow while riding.")
                      : root.settingsDraftEffect === 0 ? "Turns off the status bar."
                      : root.settingsDraftEffect === root.settingsIdleEffect && root.settingsIdleEffect !== root.settingsRideEffect
                        ? "Shows " + root.effectName(root.settingsRideEffect) + " while riding."
                        : "Uses the same effect at rest and while riding."
            }
            Copy {
                Layout.fillWidth: true
                visible: !root.settingsCanEditPopup && !root.settingsPreviewCommitted
                color: root.warning
                font.pixelSize: 12
                text: root.settingsGuardReason() || "Waiting for the LCM…"
            }
            RowLayout {
                Layout.fillWidth: true
                Action { text: "Cancel"; flat: true; onClicked: effects.close() }
                Action {
                    objectName: "applyEffect"
                    Layout.fillWidth: true
                    primary: true
                    enabled: root.settingsCanEditPopup || root.settingsPreviewCommitted
                    text: "Apply effect"
                    onClicked: {
                        root.settingsPreviewCommitted = true
                        effects.close()
                        root.queueSettingsOp("applyEffect", root.settingsDraftEffect)
                    }
                }
            }
        }
    }

    Popup {
        id: personalColor
        objectName: "personalColorPopup"
        parent: root
        x: (root.width - width) / 2
        y: (root.height - height) / 2
        width: Math.min(440, root.width - 16)
        padding: root.inset
        modal: true
        focus: true
        Overlay.modal: Rectangle { color: root.dark ? "#99090812" : "#55151322" }
        onClosed: {
            if (!root.settingsPreviewCommitted
                    && (root.settingsPreviewActive || root.settingsPendingKind === "previewHue")) {
                root.queueSettingsOp("clearPreview", 0)
            }
        }
        background: Rectangle { radius: 18; color: root.surface; border.color: root.line }
        contentItem: ColumnLayout {
            spacing: 10
            Copy { text: "Personal color"; font.pixelSize: 18; font.weight: Font.DemiBold }
            RowLayout {
                Layout.fillWidth: true
                spacing: 12
                Rectangle {
                    width: 44
                    height: 44
                    radius: 12
                    color: root.hueColor(root.settingsDraftHue)
                    border.width: 1
                    border.color: root.dark ? "#55ffffff" : "#33000000"
                }
                ColumnLayout {
                    Layout.fillWidth: true
                    spacing: 2
                    Copy {
                        objectName: "colorHexReadout"
                        text: root.hueHex(root.settingsDraftHue)
                        font.pixelSize: 16
                        font.weight: Font.DemiBold
                    }
                    Copy {
                        color: root.secondary
                        font.pixelSize: 12
                        text: root.settingsDraftHue === 0
                              ? "Default red · Hue 0"
                              : "Hue " + root.settingsDraftHue
                    }
                }
            }
            Item {
                id: hueBar
                objectName: "hueBar"
                Layout.fillWidth: true
                implicitHeight: 44
                focus: root.settingsCanEditPopup
                Accessible.role: Accessible.Slider
                Accessible.name: "Personal color hue"
                Keys.onLeftPressed: if (root.settingsCanEditPopup) {
                    var h = Math.max(0, root.settingsDraftHue - 4)
                    root.settingsDraftHue = h
                    root.queueSettingsOp("previewHue", h)
                }
                Keys.onRightPressed: if (root.settingsCanEditPopup) {
                    var h = Math.min(255, root.settingsDraftHue + 4)
                    root.settingsDraftHue = h
                    root.queueSettingsOp("previewHue", h)
                }
                Canvas {
                    anchors.fill: parent
                    onWidthChanged: requestPaint()
                    onHeightChanged: requestPaint()
                    onPaint: {
                        if (!width || !height) return
                        var c = getContext("2d")
                        c.clearRect(0, 0, width, height)
                        c.save()
                        var r = 10
                        c.beginPath()
                        c.moveTo(r, 0)
                        c.lineTo(width - r, 0)
                        c.arcTo(width, 0, width, r, r)
                        c.lineTo(width, height - r)
                        c.arcTo(width, height, width - r, height, r)
                        c.lineTo(r, height)
                        c.arcTo(0, height, 0, height - r, r)
                        c.lineTo(0, r)
                        c.arcTo(0, 0, r, 0, r)
                        c.closePath()
                        c.clip()
                        for (var h = 0; h < 256; ++h) {
                            var rgb = root.hueRgb(h)
                            c.fillStyle = "rgb(" + rgb[0] + "," + rgb[1] + "," + rgb[2] + ")"
                            var x0 = (h / 256) * width
                            var x1 = ((h + 1) / 256) * width
                            c.fillRect(x0, 0, (x1 - x0) + 0.5, height)
                        }
                        c.restore()
                    }
                }
                Rectangle {
                    anchors.fill: parent
                    radius: 10
                    color: "transparent"
                    border.width: hueBar.activeFocus ? 2 : 1
                    border.color: hueBar.activeFocus ? root.ink : root.line
                }
                Rectangle {
                    x: Math.round((root.settingsDraftHue / 255) * Math.max(0, hueBar.width - width))
                    anchors.verticalCenter: parent.verticalCenter
                    width: 22
                    height: 22
                    radius: 11
                    color: root.hueColor(root.settingsDraftHue)
                    border.width: 3
                    border.color: "#ffffff"
                    Rectangle {
                        anchors.fill: parent
                        anchors.margins: -1
                        radius: 12
                        color: "transparent"
                        border.width: 1
                        border.color: "#66000000"
                    }
                }
                MouseArea {
                    anchors.fill: parent
                    enabled: root.settingsCanEditPopup
                    function pickHue(mx) {
                        var w = Math.max(1, hueBar.width - 22)
                        var u = Math.max(0, Math.min(1, (mx - 11) / w))
                        var h = Math.round(u * 255)
                        if (h !== root.settingsDraftHue) {
                            root.settingsDraftHue = h
                            root.queueSettingsOp("previewHue", h)
                        }
                    }
                    onPressed: pickHue(mouse.x)
                    onPositionChanged: if (pressed) pickHue(mouse.x)
                }
            }
            GridLayout {
                columns: 4
                columnSpacing: 6
                rowSpacing: 6
                Layout.fillWidth: true
                Repeater {
                    model: root.colorSwatches
                    AbstractButton {
                        id: swatchBtn
                        objectName: "hueSwatch" + modelData
                        readonly property bool selected: root.settingsDraftHue === modelData
                        Layout.fillWidth: true
                        Layout.preferredWidth: 1
                        implicitHeight: 44
                        enabled: root.settingsCanEditPopup
                        Accessible.role: Accessible.RadioButton
                        Accessible.checked: selected
                        Accessible.name: modelData === 0 ? "Default red" : "Hue " + modelData
                        onClicked: {
                            root.settingsDraftHue = modelData
                            root.queueSettingsOp("previewHue", modelData)
                        }
                        background: Rectangle {
                            radius: 10
                            color: root.hueColor(modelData)
                            border.width: swatchBtn.selected || swatchBtn.visualFocus ? 3 : 1
                            border.color: swatchBtn.selected || swatchBtn.visualFocus
                                          ? root.ink : (root.dark ? "#44ffffff" : "#33000000")
                        }
                        contentItem: Copy {
                            visible: modelData === 0
                            text: "Default"
                            font.pixelSize: 11
                            font.weight: Font.Bold
                            color: "#ffffff"
                            horizontalAlignment: Text.AlignHCenter
                            verticalAlignment: Text.AlignVCenter
                        }
                    }
                }
            }
            Copy {
                Layout.fillWidth: true
                color: root.secondary
                font.pixelSize: 12
                text: "Tints Solid, Breathe, Expand, Sparkle, Comet, Wave, Classic, Personal Scan, and footpads."
            }
            Copy {
                Layout.fillWidth: true
                visible: !root.settingsCanEditPopup && !root.settingsPreviewCommitted
                color: root.warning
                font.pixelSize: 12
                text: root.settingsGuardReason() || "Waiting for the LCM…"
            }
            RowLayout {
                Layout.fillWidth: true
                Action { text: "Cancel"; flat: true; onClicked: personalColor.close() }
                Action {
                    objectName: "applyColor"
                    Layout.fillWidth: true
                    primary: true
                    enabled: root.settingsCanEditPopup || root.settingsPreviewCommitted
                    text: "Apply color"
                    onClicked: {
                        root.settingsPreviewCommitted = true
                        personalColor.close()
                        root.queueSettingsOp("applyHue", root.settingsDraftHue)
                    }
                }
            }
        }
    }

    Item {
        id: view
        anchors.fill: parent
        ColumnLayout {
            id: body
            width: Math.min(490, view.width)
            x: (view.width - width) / 2
            spacing: 0
            Trail {
                id: hero
                objectName: "trailHero"
                Layout.fillWidth: true
                Layout.preferredHeight: Math.max(0, Math.min(Math.round(body.width * 0.39),
                    root.height - controls.implicitHeight - root.gap))
                visible: root.height - controls.implicitHeight >= 72
                active: root.demoMode || root.transferring
                scrubbing: root.demoMode
                progress: (root.demoMode ? root.demoPage : root.progressPages) / 108
                completed: !root.demoMode && (root.writeConfirmed
                           || (!root.failed && root.updateState === 4 && root.pagesSent === 108))
                holding: !root.demoMode && root.busy && root.phase !== "ready"
                aborted: !root.demoMode && (root.failed || !root.connected || root.phase === "ready")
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
                Rectangle {
                    objectName: "demoBadge"
                    visible: root.demoMode
                    anchors.right: parent.right
                    anchors.top: parent.top
                    anchors.rightMargin: root.margin
                    anchors.topMargin: Math.round(parent.height * 0.086)
                    width: demoBadgeText.implicitWidth + 14
                    height: 22
                    radius: 11
                    color: "#cc151322"
                    border.width: 1
                    border.color: root.peach
                    Copy {
                        id: demoBadgeText
                        anchors.centerIn: parent
                        text: "DEMO"
                        color: "#fff9f1"
                        font.pixelSize: 11
                        font.weight: Font.DemiBold
                        font.letterSpacing: 0.6
                    }
                }
            }
            ColumnLayout {
                id: controls
                objectName: "mainControls"
                Layout.fillWidth: true
                Layout.leftMargin: root.margin
                Layout.rightMargin: root.margin
                spacing: root.gap
                RowLayout {
                    Layout.topMargin: root.gap
                    Layout.fillWidth: true
                    spacing: 8
                    ColumnLayout {
                        Layout.fillWidth: true
                        Layout.minimumHeight: 44
                        spacing: 4
                        RowLayout {
                            spacing: 8
                            Rectangle {
                                width: 9; height: 9; radius: 5
                                color: root.demoMode ? root.peach
                                       : !root.connected ? root.secondary : root.busy ? root.peach
                                       : root.live ? root.good : root.secondary
                            }
                            Copy {
                                objectName: "headerStatus"
                                Layout.fillWidth: true
                                font.pixelSize: 16
                                font.weight: Font.DemiBold
                                text: root.demoMode ? "Demo mode"
                                      : !root.connected ? "Disconnected"
                                      : root.phase === "reset" ? "Discarding update"
                                      : root.busy && root.phase !== "ready" ? "Updating LCM"
                                      : root.linkState
                            }
                        }
                        Copy {
                            Layout.fillWidth: true
                            color: root.secondary
                            font.pixelSize: 12
                            text: root.demoMode ? "Preview only · No hardware commands"
                                  : !root.bridgeReady ? "Connect to the Update Bridge"
                                  : root.seenFrames + (root.seenFrames === 1 ? " frame" : " frames")
                        }
                    }
                    Action {
                        objectName: "demoToggle"
                        visible: root.demoMode || (!root.busy && !root.confirming && root.bridgeTxState < 2)
                        enabled: root.demoMode || !root.settingsBusy
                        text: root.demoMode ? "Exit demo" : "Demo"
                        onClicked: root.demoMode ? root.exitDemo() : root.enterDemo()
                    }
                }
                Rectangle {
                    id: demoPanel
                    objectName: "demoPanel"
                    visible: root.demoMode
                    Layout.fillWidth: true
                    implicitHeight: demoContent.implicitHeight + 24
                    color: root.surface
                    radius: 12
                    border.width: 1
                    border.color: root.line
                    ColumnLayout {
                        id: demoContent
                        anchors.fill: parent
                        anchors.margins: 12
                        spacing: 6
                        RowLayout {
                            Layout.fillWidth: true
                            Copy {
                                Layout.fillWidth: true
                                text: "Animation preview"
                                font.weight: Font.DemiBold
                            }
                            Copy {
                                objectName: "demoProgressLabel"
                                text: root.demoPage + " / 108"
                                font.weight: Font.DemiBold
                            }
                        }
                        T.Slider {
                            id: demoSlider
                            objectName: "demoSlider"
                            Layout.fillWidth: true
                            implicitHeight: 32
                            from: 0
                            to: 108
                            stepSize: 1
                            snapMode: T.Slider.SnapAlways
                            value: root.demoPage
                            focusPolicy: Qt.StrongFocus
                            Accessible.name: "Demo progress pages"
                            onMoved: root.setDemoPage(value)
                            onValueChanged: if (root.demoMode) root.setDemoPage(value)
                            background: Rectangle {
                                x: demoSlider.leftPadding + demoSlider.handle.width / 2
                                y: demoSlider.topPadding + demoSlider.availableHeight / 2 - height / 2
                                width: Math.max(0, demoSlider.availableWidth - demoSlider.handle.width)
                                height: 6
                                radius: 3
                                color: root.line
                                Rectangle {
                                    width: demoSlider.visualPosition * parent.width
                                    height: parent.height
                                    radius: 3
                                    color: root.peach
                                }
                            }
                            handle: Rectangle {
                                x: demoSlider.leftPadding + demoSlider.visualPosition * (demoSlider.availableWidth - width)
                                y: demoSlider.topPadding + demoSlider.availableHeight / 2 - height / 2
                                width: 20
                                height: 20
                                radius: 10
                                color: demoSlider.pressed ? "#ff9263" : root.peach
                                border.width: demoSlider.visualFocus ? 2 : 1
                                border.color: demoSlider.visualFocus ? root.ink : root.surface
                            }
                        }
                        RowLayout {
                            Layout.fillWidth: true
                            Copy {
                                text: "0"
                                font.pixelSize: 11
                                color: root.secondary
                            }
                            Item { Layout.fillWidth: true }
                            Copy {
                                text: "108 pages"
                                font.pixelSize: 11
                                color: root.secondary
                            }
                        }
                    }
                }
                Copy {
                    Layout.fillWidth: true
                    visible: !root.demoMode && !!root.message && !root.writeConfirmed && !root.confirming && (root.busy || root.failed || root.live)
                    text: root.message
                    color: root.failed ? root.warning : root.busy ? root.secondary : root.good
                }
                RowLayout {
                    id: progress
                    visible: !root.demoMode && root.transferring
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
                RowLayout {
                    objectName: "firstInstallWarning"
                    visible: !root.demoMode && root.showInstallHint && !root.busy && !root.confirming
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
                Copy {
                    objectName: "selectionStatus"
                    Layout.fillWidth: true
                    visible: !root.demoMode && !root.busy && root.bridgeTxState < 2
                             && !(root.writeConfirmed && root.hasSelection && !root.confirming)
                             && (root.confirming || !!root.fileError || !!root.image || root.writeConfirmed)
                    color: root.fileError ? root.warning : root.writeConfirmed ? root.good : root.secondary
                    text: root.fileError || (root.writeConfirmed ? "Installed " + root.lastCommit
                          : root.confirming ? "Restart the LCM and install " + root.filename + "? Keep the board parked and powered on."
                          : root.filename)
                    maximumLineCount: root.confirming ? 4 : 2
                    elide: Text.ElideMiddle
                }
                RowLayout {
                    visible: !root.demoMode && !root.busy && root.bridgeTxState >= 2
                    Layout.fillWidth: true
                    spacing: 8
                    Action {
                        objectName: "watchBridge"
                        Layout.fillWidth: true
                        visible: !root.confirmClear
                        text: "Watch update"
                        symbol: "pulse"
                        primary: true
                        enabled: root.connected && root.bridgeReady && !root.settingsBusy
                        onClicked: root.watchBridge()
                    }
                    Action {
                        objectName: "clearBridge"
                        Layout.fillWidth: root.confirmClear
                        text: root.confirmClear ? "Confirm discard" : "Discard update"
                        enabled: root.connected && root.bridgeReady && !root.settingsBusy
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
                    visible: !root.demoMode && root.phase === "ready"
                    Layout.fillWidth: true
                    spacing: 8
                    Action {
                        objectName: "enterRecovery"
                        Layout.fillWidth: true
                        visible: !root.confirmClear
                        primary: true
                        text: "Restart LCM"
                        enabled: root.connected && !root.settingsBusy
                        onClicked: root.enterRecovery()
                    }
                    Action {
                        objectName: "discardUpdate"
                        Layout.fillWidth: root.confirmClear
                        text: root.confirmClear ? "Confirm discard" : "Discard update"
                        enabled: root.connected && root.bridgeReady && !root.settingsBusy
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
                    visible: !root.demoMode && !root.busy && root.bridgeTxState < 2
                    Layout.fillWidth: true
                    spacing: 8
                    Action {
                        objectName: "chooseOrConfirm"
                        Layout.fillWidth: true
                        visible: !root.hasSelection || root.confirming
                        text: root.confirming ? "Install " + root.formatVersion(root.version) : "Choose firmware"
                        symbol: root.confirming ? "upload" : "folder"
                        primary: true
                        enabled: !root.settingsBusy
                        onClicked: root.confirming ? root.startUpload() : picker.open()
                    }
                    Action {
                        objectName: "installOrCancel"
                        Layout.fillWidth: !root.confirming
                        visible: root.hasSelection && !root.writeConfirmed
                        text: root.confirming ? "Cancel" : "Install " + root.formatVersion(root.version)
                        symbol: root.confirming ? "" : "upload"
                        primary: !root.confirming
                        enabled: root.connected && root.bridgeReady && !root.settingsBusy
                        onClicked: root.confirming = !root.confirming
                    }
                    Copy {
                        objectName: "installedStatus"
                        Layout.fillWidth: true
                        visible: root.writeConfirmed && root.hasSelection && !root.confirming
                        color: root.good
                        text: "Installed " + root.lastCommit
                        elide: Text.ElideRight
                    }
                    Item { visible: root.writeConfirmed && !root.hasSelection; Layout.fillWidth: true }
                    Action {
                        id: more
                        objectName: "changeFirmware"
                        Layout.preferredWidth: 48
                        visible: !root.confirming && (root.hasSelection || root.embeddedVersion > 0)
                        enabled: !root.settingsBusy
                        Accessible.name: "Firmware options"
                        text: "•••"
                        onClicked: firmwareMenu.open()
                    }
                }
                ColumnLayout {
                    objectName: "settingsPanel"
                    visible: !root.demoMode && !root.busy && !root.confirming && root.bridgeTxState < 2
                             && !root.showInstallHint
                    Layout.fillWidth: true
                    spacing: 0
                    RowLayout {
                        Layout.fillWidth: true
                        Copy {
                            text: "Settings"
                            font.pixelSize: 18
                            font.weight: Font.DemiBold
                        }
                        Copy {
                            objectName: "settingsHeaderStatus"
                            Layout.fillWidth: true
                            horizontalAlignment: Text.AlignRight
                            color: root.good
                            text: root.settingsBusy && root.settingsInFlightKind !== "preview" && root.settingsInFlightKind !== "clear"
                                  ? root.settingsMessage
                                  : (root.live && root.settingsOp && root.settingsLoaded && !root.settingsFailed
                                     && root.settingsMessage !== "" ? root.settingsMessage : "")
                        }
                        Action {
                            objectName: "settingsRefresh"
                            flat: true
                            Layout.minimumWidth: 44
                            text: root.settingsBusy ? "Cancel" : root.settingsFailed && !root.settingsUnsupported ? "Retry" : ""
                            symbol: root.settingsBusy ? "" : "refresh"
                            Accessible.name: root.settingsBusy ? "Cancel" : "Refresh settings"
                            enabled: root.settingsBusy || root.settingsAvailable
                            onClicked: root.settingsBusy ? root.settingsCancel() : root.settingsRead()
                        }
                    }
                    Copy {
                        objectName: "settingsBanner"
                        Layout.fillWidth: true
                        visible: !!text
                        Layout.bottomMargin: root.gap
                        color: root.settingsFailed || (root.settingsLoaded && !root.settingsCanWrite)
                               ? root.warning : root.secondary
                        text: !root.connected ? "Connect to the board to see settings."
                              : !root.bridgeReady ? "Waiting for the Update Bridge…"
                              : root.settingsBusy ? ""
                              : root.settingsFailed ? root.settingsMessage
                              : root.lastApp && !root.live ? "Waiting for the LCM…"
                              : !root.settingsLoaded ? "Waiting for the LCM…"
                              : root.settingsBannerText()
                    }
                    Rectangle {
                        objectName: "settingsControls"
                        visible: root.settingsLoaded
                        Layout.fillWidth: true
                        implicitHeight: rows.implicitHeight + 8
                        color: root.surface
                        radius: 16
                        ColumnLayout {
                            id: rows
                            anchors.fill: parent
                            anchors.margins: 4
                            anchors.leftMargin: root.inset
                            anchors.rightMargin: root.inset
                            spacing: 0
                            RowLayout {
                                Layout.fillWidth: true
                                spacing: root.inset
                                SwitchRow {
                                    objectName: "toggleLights"
                                    text: "Lights"
                                    on: root.settingsHeadlightsOn
                                    onClicked: root.settingsWrite(5, on ? 0 : 1)
                                }
                                Rectangle { implicitWidth: 1; implicitHeight: 24; color: root.line }
                                SwitchRow {
                                    objectName: "toggleSound"
                                    text: "Sound"
                                    on: root.settingsSoundOn
                                    onClicked: root.settingsWrite(6, on ? 0 : 1)
                                }
                            }
                            Rule {}
                            Levels {
                                title: "Brightness"
                                options: root.brightnessLevels
                                current: root.settingsHeadlightPct
                                operation: 1
                            }
                            Rule {}
                            AbstractButton {
                                id: bar
                                objectName: "barEffect"
                                Layout.fillWidth: true
                                implicitHeight: root.rowHeight
                                enabled: root.settingsEditable
                                text: root.effectName(root.settingsIdleEffect)
                                Accessible.name: "Bar effect " + text
                                onClicked: {
                                    root.settingsDraftEffect = root.settingsIdleEffect
                                    root.settingsPreviewCommitted = false
                                    root.settingsPreviewActive = false
                                    effects.open()
                                }
                                contentItem: RowLayout {
                                    Copy {
                                        text: "Bar effect"
                                        font.pixelSize: root.width < 360 ? 13 : 15
                                        font.weight: Font.Medium
                                    }
                                    Copy {
                                        Layout.fillWidth: true
                                        text: !root.settingsStatusLedsOn ? "Off" : bar.text + (root.settingsIdleEffect === root.settingsRideEffect
                                            ? "" : " / " + root.effectName(root.settingsRideEffect))
                                        horizontalAlignment: Text.AlignRight
                                        color: root.dark ? root.peach : root.warning
                                    }
                                    Icon { kind: "next"; tint: root.dark ? root.peach : root.warning; implicitWidth: 16; implicitHeight: 16 }
                                }
                                background: Rectangle {
                                    color: bar.down ? root.line : "transparent"
                                    border.color: bar.visualFocus ? root.peach : "transparent"
                                    radius: 8
                                }
                            }
                            Rule {}
                            AbstractButton {
                                id: colorRow
                                objectName: "personalColor"
                                Layout.fillWidth: true
                                implicitHeight: root.rowHeight
                                enabled: root.settingsEditable
                                text: root.hueLabel(root.settingsPersonalHue)
                                Accessible.name: "Color " + text
                                onClicked: {
                                    root.settingsDraftHue = root.settingsPersonalHue
                                    root.settingsPreviewCommitted = false
                                    root.settingsPreviewActive = false
                                    personalColor.open()
                                }
                                contentItem: RowLayout {
                                    spacing: 8
                                    Copy {
                                        text: "Color"
                                        font.pixelSize: root.width < 360 ? 13 : 15
                                        font.weight: Font.Medium
                                    }
                                    Item { Layout.fillWidth: true }
                                    Rectangle {
                                        width: 14
                                        height: 14
                                        radius: 7
                                        color: root.hueColor(root.settingsPersonalHue)
                                        border.width: 1
                                        border.color: root.dark ? "#55ffffff" : "#44000000"
                                    }
                                    Copy {
                                        text: colorRow.text
                                        color: root.dark ? root.peach : root.warning
                                    }
                                    Icon { kind: "next"; tint: root.dark ? root.peach : root.warning; implicitWidth: 16; implicitHeight: 16 }
                                }
                                background: Rectangle {
                                    color: colorRow.down ? root.line : "transparent"
                                    border.color: colorRow.visualFocus ? root.peach : "transparent"
                                    radius: 8
                                }
                            }
                            Rule {}
                            Levels {
                                title: "Duty alarm"
                                options: root.dutyStops
                                current: root.settingsDutyPct
                                active: root.settingsDutyAlertsOn
                                operation: 3
                            }
                            Rule {}
                            SwitchRow {
                                objectName: "toggleIdle"
                                text: "Idle shutoff"
                                on: root.settingsIdleOn
                                onClicked: root.settingsWrite(4, on ? 0 : 1)
                            }
                        }
                    }
                }
            }
        }
    }
}
