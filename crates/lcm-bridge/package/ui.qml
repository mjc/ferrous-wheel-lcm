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

    // Keep the UI names aligned with lcm_protocol::bridge command IDs.
    readonly property var cmd: ({
        status: 0x01, hello: 0x02,
        updateBegin: 0x30, updatePage: 0x31, updateArm: 0x32,
        updateStatus: 0x33, enterRecovery: 0x34, updateReset: 0x35,
        updateEmbedded: 0x36,
        settingsGet: 0x40, settingsSet: 0x41, settingsPoll: 0x42,
        settingsCancel: 0x43, ui: 0x44
    })
    readonly property var uiSub: ({ open: 0, poll: 1, page: 2, intent: 3 })
    readonly property var uiIntent: ({ beginImage: 0, armEmbedded: 1, retryRecovery: 2, resetUpdate: 3, settings: 4, cancelSettings: 5 })
    readonly property var uiSettingsKind: ({ read: 0, preview: 1, clearPreview: 2, commit: 3 })
    readonly property var uiPhaseCode: ({ idle: 0, upload: 1, waiting: 2, ready: 3, sending: 4, done: 5, error: 6, externalLoading: 7 })
    readonly property var uiStatusCode: ({ ok: 0, stale: 1, busy: 2, invalid: 3, state: 4, duplicate: 5, queued: 6, ignored: 7 })
    readonly property int uiPollReplyLength: 37
    readonly property int requestTimeoutMs: 3000
    readonly property int installHintDelayMs: 3000
    readonly property int pendingPollMaxMs: 250
    readonly property int pendingPollMinMs: 10
    readonly property int pollTimerMaxMs: 1000
    readonly property int uploadProgressPageInterval: 9
    readonly property int busyPollIntervalMs: 200
    readonly property int waitingPollIntervalMs: 150
    readonly property int idlePollIntervalMs: 750
    readonly property int updatePollIntervalMs: 1000
    readonly property int liveFrameMaxAgeMs: 1500
    readonly property int appPageCount: 112
    readonly property int appPageSizeBytes: 128
    readonly property int updateStatusReplyLength: 12
    readonly property int helloReplyLength: 18
    readonly property int appSlotSizeBytes: 14336
    readonly property int appManifestOffsetBytes: 14208
    readonly property int appBaseAddress: 0x08000800
    readonly property int appCodeOffsetBytes: 8
    readonly property int minimumAppBodySizeBytes: 10
    readonly property int minimumBootloaderImageSizeBytes: 18
    readonly property int bootloaderHeaderSizeBytes: 16
    readonly property int settingsReplyLength: 3
    readonly property int settingsPollReplyLength: 14
    readonly property int embeddedInfoReplyLength: 6
    readonly property int statusHeaderLength: 15
    readonly property int maxCapturedFrameLength: 64
    readonly property int maxBrightnessPercent: 100
    readonly property int headlightPresetCount: 4
    readonly property int effectCount: 25
    readonly property int minimumDutyPercent: 70
    readonly property int maximumDutyPercent: 95
    readonly property var manifestOffset: ({
        appBase: 8, version: 12, bodySize: 16, entryPc: 20, fieldsLength: 24, crc: 126
    })
    readonly property var bootloaderOffset: ({ entryPc: 4, bodyLength: 8, checksum: 12 })
    readonly property var uartStatusCode: ({
        notStarted: 0, ready: 1, unavailable: 2, busy: 3, rejected: 4
    })
    readonly property var frameKindCode: ({ none: 0, app: 1, loader: 2 })
    readonly property var updateStateCode: ({
        idle: 0, loading: 1, armed: 2, sending: 3, done: 4, error: 5
    })
    readonly property var settingsReplyCode: ({
        queued: 0, busyUpdate: 1, busyRequest: 2, uartUnavailable: 3,
        notRead: 4, invalidValue: 5, notRequested: 255
    })
    readonly property var settingsPollPhaseCode: ({
        idle: 0, queued: 1, waitingReply: 2, done: 3, timeout: 4, unsupported: 5
    })
    readonly property var settingsStatusCode: ({
        ok: 0, notStationary: 1, staleTelemetry: 2, locked: 3, padsActive: 4,
        menuActive: 5, faultActive: 6, invalidValue: 7, saveFailed: 8
    })
    readonly property var embeddedReplyCode: ({ armed: 0, alreadyActive: 1 })
    readonly property var embeddedInfoCode: ({ unavailable: 0, available: 1 })
    readonly property var updateBeginReplyCode: ({ started: 0, rejected: 1 })
    readonly property var presenceCode: ({ absent: 0, present: 1 })
    readonly property var settingsOpCode: ({ get: 0 })
    readonly property var helloAction: ({ autoReadSettings: 1 })
    readonly property var embeddedAction: ({ arm: 1 })

    // Brightness presets use descending wire IDs. Show levels from low to high.
    readonly property var brightnessLevels: [15, 40, 70, 100]
    readonly property var effectNames: [
        "Off", "Solid", "Battery", "Knight Rider", "Fire", "Rainbow",
        "Breathe", "Expand", "Implode", "Sparkle", "Comet", "Police",
        "Wave", "Classic", "Rainbow Scan", "Rainbow Mirror", "Rainbow Bar",
        "The Fuzz", "Scroll 120", "Comp. Wave", "Personal Scan",
        "Temper", "Interference", "Eddy Current", "Weld"
    ]
    readonly property var hiddenEffects: [3, 5, 8, 11, 14, 15, 18, 19]
    readonly property var colorSwatches: [0, 20, 36, 85, 128, 170, 200, 228]
    readonly property var dutyStops: [70, 80, 90, 95]

    property bool settingsAttempted: false
    property int settingsPollPhase: 0
    property int settingsCurrentKind: 255
    readonly property bool settingsBusy: settingsCurrentKind !== 255
    property int settingsSeq: 0
    property int settingsOp: 0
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
    property bool settingsPreviewUnsupported: false
    property string settingsMessage: ""
    property bool settingsFailed: false

    readonly property string settingsInFlightKind: settingsCurrentKind === 0 ? "read"
        : settingsCurrentKind === 1 ? "preview"
        : settingsCurrentKind === 2 ? "clear"
        : settingsCurrentKind === 3 ? "commit" : ""
    readonly property var visibleEffects: {
        var list = []
        for (var i = 0; i < effectNames.length; ++i) {
            if (hiddenEffects.indexOf(i) < 0 || displayIdleEffect === i)
                list.push(i)
        }
        return list
    }

    readonly property bool displaySettingsLoaded: demoMode || settingsLoaded
    readonly property bool displaySettingsEditable: demoMode || settingsEditable
    readonly property bool displaySettingsCanEditPopup: demoMode || settingsCanEditPopup
    readonly property int displayPrefFlags: demoMode ? demoPrefFlags : settingsPrefFlags
    readonly property int displayHeadlightPct: demoMode ? demoHeadlightPct : settingsHeadlightPct
    readonly property int displayIdleEffect: demoMode ? demoIdleEffect : settingsIdleEffect
    readonly property int displayRideEffect: demoMode ? demoRideEffect : settingsRideEffect
    readonly property int displayDutyPct: demoMode ? demoDutyPct : settingsDutyPct
    readonly property int displayPersonalHue: demoMode ? demoPersonalHue : settingsPersonalHue

    readonly property bool settingsCanWrite: settingsLoaded && (settingsGuardFlags & 0x01) !== 0
    readonly property bool settingsPrefsSaved: settingsLoaded && (settingsGuardFlags & 0x80) !== 0
    readonly property bool settingsSoundOn: (displayPrefFlags & 0x01) !== 0
    readonly property bool settingsHeadlightsOn: (displayPrefFlags & 0x02) !== 0
    readonly property bool settingsStatusLedsOn: (displayPrefFlags & 0x04) !== 0
    readonly property bool settingsDutyAlertsOn: (displayPrefFlags & 0x08) !== 0
    readonly property bool settingsIdleOn: (displayPrefFlags & 0x10) !== 0
    readonly property bool settingsEditable: settingsAvailable && settingsCanWrite && !settingsUnsupported
        && (!lastApp || live)
    readonly property bool settingsCanEditPopup: !confirming && !demoMode && connected && bridgeReady
        && !busy && bridgeTxState < 2 && settingsCanWrite && !settingsUnsupported
        && (!lastApp || live)
        && (settingsBusy
            ? (settingsInFlightKind === "preview" || settingsInFlightKind === "clear")
            : (!pending || (pending === cmd.ui && pendingSubcommand === uiSub.poll)
               || pending === cmd.hello || pending === cmd.updateEmbedded))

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
        case settingsStatusCode.notStationary: return "Not saved: board is moving."
        case settingsStatusCode.staleTelemetry: return "Not saved: telemetry is stale."
        case settingsStatusCode.locked: return "Not saved: board is locked."
        case settingsStatusCode.padsActive: return "Not saved: footpad active."
        case settingsStatusCode.menuActive: return "Not saved: local menu is open."
        case settingsStatusCode.faultActive: return "Not saved: fault active."
        case settingsStatusCode.invalidValue: return "Not saved: invalid value."
        case settingsStatusCode.saveFailed: return "Changes won’t survive a restart. Try again."
        default: return "Not saved."
        }
    }
    function effectName(id) {
        return id >= 0 && id < effectNames.length ? effectNames[id] : ("#" + id)
    }
    function settingsIntent(kind, op, value) {
        if (!sessionToken) return
        var requestId = nextRequestId()
        var packet = new Uint8Array(9)
        packet[0] = cmd.ui
        packet[1] = uiSub.intent
        packet[2] = sessionToken & 255
        packet[3] = (sessionToken >> 8) & 255
        packet[4] = requestId
        packet[5] = uiIntent.settings
        packet[6] = kind
        packet[7] = op
        packet[8] = value
        commands.sendCustomAppData(packet.buffer)
    }
    function queueSettingsOp(kind, val) {
        if (demoMode) {
            if (kind === "applyEffect") applyDemoSetting(2, val)
            else if (kind === "applyHue") applyDemoSetting(7, val)
            return
        }
        if ((kind === "previewEffect" || kind === "previewHue" || kind === "clearPreview")
                && settingsPreviewUnsupported) {
            if (kind === "clearPreview") settingsPreviewActive = false
            return
        }
        if (kind === "previewEffect") {
            settingsPreviewActive = true
            settingsIntent(uiSettingsKind.preview, 2, 0x80 | val)
        } else if (kind === "previewHue") {
            settingsPreviewActive = true
            settingsIntent(uiSettingsKind.preview, 8, val)
        } else if (kind === "clearPreview") {
            settingsPreviewActive = false
            settingsIntent(uiSettingsKind.clearPreview, 2, 0xff)
        } else if (kind === "applyEffect") {
            settingsPreviewActive = false
            settingsIntent(uiSettingsKind.commit, 2, val)
        } else if (kind === "applyHue") {
            settingsPreviewActive = false
            settingsIntent(uiSettingsKind.commit, 7, val)
        }
    }
    function settingsRead() {
        if (!settingsAvailable) return
        settingsAttempted = true
        settingsIntent(uiSettingsKind.read, 0, 0)
    }
    function settingsWrite(op, value) {
        if (demoMode) {
            applyDemoSetting(op, value)
            return
        }
        if (settingsEditable) settingsIntent(uiSettingsKind.commit, op, value)
    }
    function settingsCancel() {
        if (!sessionToken || !settingsBusy) return
        var packet = [cmd.ui, uiSub.intent, sessionToken & 255, (sessionToken >> 8) & 255,
                      uiIntent.cancelSettings]
        commands.sendCustomAppData(new Uint8Array(packet).buffer)
        settingsPreviewActive = false
    }
    function settingsStatusMessage() {
        if (settingsBusy) {
            if (settingsInFlightKind === "read") return "Reading…"
            if (settingsInFlightKind === "commit") return "Saving…"
            return ""
        }
        if (settingsPollPhase === settingsPollPhaseCode.unsupported)
            return "This LCM app can’t change settings remotely. Update to LCM v0.0.2 or later."
        if (settingsPollPhase === settingsPollPhaseCode.timeout)
            return "No settings reply from the LCM. Check the connection and retry."
        if (settingsPollPhase === settingsPollPhaseCode.done && settingsOp !== settingsOpCode.get) {
            if (settingsStatus !== settingsStatusCode.ok) return settingsStatusError(settingsStatus)
            return settingsPrefsSaved ? "Saved" : "Save unconfirmed. Read the board again."
        }
        if (settingsPollPhase === settingsPollPhaseCode.done) return settingsGuardReason()
        return ""
    }
    function updateSettingsPresentation() {
        settingsUnsupported = settingsPollPhase === settingsPollPhaseCode.unsupported
        settingsTimedOut = settingsPollPhase === settingsPollPhaseCode.timeout
        settingsMessage = settingsStatusMessage()
        settingsFailed = settingsTimedOut || settingsUnsupported
            || (settingsPollPhase === settingsPollPhaseCode.done && settingsStatus !== settingsStatusCode.ok)
    }
    readonly property bool settingsAvailable: sessionToken !== 0 && !confirming && !demoMode
        && connected && bridgeReady && live && !busy && bridgeTxState < 2 && !settingsBusy
        && !pending

    property var image: null
    property bool useEmbedded: false
    property double embeddedVersion: 0
    property bool embeddedChecked: false
    readonly property bool hasSelection: !!image || useEmbedded
    property string filename
    property double version: 0
    property string fileError
    property bool confirming: false
    property bool confirming: false
    property string message: ""
    property bool failed: false
    property int pending: 0
    property int pendingSubcommand: -1
    property var pendingPacket: null
    property int pendingRetries: 0
    property int pendingRequestId: 0
    property int requestSequence: 0
    property double sentAt: 0
    property double nextPoll: 0
    property double nextHello: 0
    property int sessionToken: 0
    property int uiPhase: 0
    readonly property var uiPhaseNames: ["idle", "upload", "waiting", "ready", "sending", "done", "error", "externalLoading"]
    readonly property string phase: uiPhase >= 0 && uiPhase < uiPhaseNames.length ? uiPhaseNames[uiPhase] : "error"
    readonly property bool busy: uiPhase === 1 || uiPhase === 2 || uiPhase === 3 || uiPhase === 4 || uiPhase === 7
    property int page: 0
    property double imageCrc16: 0
    property string lastCommit: ""
    property bool writeConfirmed: false
    property int updateState: 0
    property int pagesSent: 0
    property double confirmedVersion: 0
    property double targetVersion: 0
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
        imageCrc16 = 0
        useEmbedded = false
        version = 0
        fileError = "Choose a valid .lcm file."
        var path = decodeURIComponent(url.toString()).replace(/^file:\/\//, "")
        if (Qt.platform.os === "windows") path = path.replace(/^\/([A-Za-z]:)/, "$1")
        if (!/\.(lcm|bin)$/i.test(path)) return
        var bytes = new Uint8Array(Utility.readAllFromFile(path))
        if (bytes.length !== appSlotSizeBytes) return
        var manifest = appManifestOffsetBytes
        var appVersion = u32(bytes, manifest + manifestOffset.version)
        var bodySize = u32(bytes, manifest + manifestOffset.bodySize)
        var entryPc = u32(bytes, manifest + manifestOffset.entryPc)
        var appCrc = crc(bytes, manifest, manifest + manifestOffset.fieldsLength, 0)
        appCrc = crc(bytes, 0, manifest, appCrc)
        var entryOff = (entryPc & ~1) - appBaseAddress
        var isSlotB = tag(bytes, 0, "FWB2")
        var bodyOk = false
        if (isSlotB) {
            var blLen = bytes[bootloaderOffset.bodyLength] | (bytes[bootloaderOffset.bodyLength + 1] << 8)
            if (bodySize >= minimumBootloaderImageSizeBytes && bodySize <= appManifestOffsetBytes
                    && blLen >= minimumBootloaderImageSizeBytes && blLen <= bodySize
                    && (entryPc & 1) === 1 && entryOff >= bootloaderHeaderSizeBytes && entryOff <= blLen - 2
                    && entryPc === u32(bytes, bootloaderOffset.entryPc)) {
                var h = 0x811c9dc5
                for (var i = 0; i < blLen; i++) {
                    if (i === bootloaderOffset.checksum) i += 4
                    if (i >= blLen) break
                    h = Math.imul((h ^ bytes[i]) >>> 0, 0x01000193) >>> 0
                }
                bodyOk = u32(bytes, bootloaderOffset.checksum) === h
            }
        } else {
            bodyOk = tag(bytes, 0, "PVAPP004") && bodySize >= minimumAppBodySizeBytes && bodySize <= appManifestOffsetBytes
                && (entryPc & 1) === 1 && entryOff >= appCodeOffsetBytes && entryOff <= bodySize - 2
        }
        if (!bodyOk || !tag(bytes, manifest, "PVAPP004")
                || u32(bytes, manifest + manifestOffset.appBase) !== appBaseAddress
                || !appVersion
                || bytes[manifest + manifestOffset.crc] * 256
                    + bytes[manifest + manifestOffset.crc + 1] !== appCrc) {
            fileError = "Invalid firmware image. Export a new .lcm file."
            return
        }
        image = bytes
        imageCrc16 = crc(bytes, 0, bytes.length, 0)
        filename = path.split("/").pop()
        version = appVersion
        fileError = ""
    }

    function finish(text, error) {
        pending = 0
        pendingSubcommand = -1
        pendingPacket = null
        message = text
        failed = error
        nextPoll = 0
    }
    function clearTraffic() {
        frames = -1
        live = false
        lastApp = 0
        linkState = "Waiting for LCM"
    }
    function clearUiSnapshot() {
        uiPhase = 0
        updateState = 0
        pagesSent = 0
        confirmedVersion = 0
        targetVersion = 0
        page = 0
        watchingExisting = false
        settingsCurrentKind = 255
        settingsPollPhase = settingsPollPhaseCode.idle
        settingsLoaded = false
        settingsAttempted = false
        settingsPreviewUnsupported = false
        settingsPreviewActive = false
        settingsGuardFlags = 0
        settingsPrefFlags = 0
        settingsStatus = 0
        settingsSeq = 0
        settingsOp = 0
        updateSettingsPresentation()
    }
    function resetLink() {
        sessionToken = 0
        bridgeReady = false
        showInstallHint = false
        embeddedChecked = false
        embeddedVersion = 0
        if (useEmbedded) {
            useEmbedded = false
            filename = ""
            version = 0
        }
        clearTraffic()
        clearUiSnapshot()
        linkState = "Waiting for bridge"
    }
    function send(bytes) {
        var packet = bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes)
        pending = packet[0]
        pendingSubcommand = packet[0] === cmd.ui ? packet[1] : -1
        pendingRequestId = packet[0] === cmd.ui && packet[1] === uiSub.intent ? packet[4] : 0
        pendingPacket = packet
        pendingRetries = 0
        sentAt = Date.now()
        commands.sendCustomAppData(packet.buffer)
        schedulePoll()
    }
    function sendUiIntent(kind, args) {
        if (!sessionToken) return false
        var packet = new Uint8Array(6 + args.length)
        var requestId = nextRequestId()
        packet[0] = cmd.ui
        packet[1] = uiSub.intent
        packet[2] = sessionToken & 255
        packet[3] = (sessionToken >> 8) & 255
        packet[4] = requestId
        packet[5] = kind
        packet.set(args, 6)
        send(packet)
        return true
    }
    function nextRequestId() {
        requestSequence = requestSequence >= 255 ? 1 : requestSequence + 1
        return requestSequence
    }
    function openUiSession() {
        if (!connected || pending) return
        send([cmd.ui, uiSub.open])
    }
    function selectBundle() {
        if (!embeddedVersion || busy || settingsBusy || demoMode) return
        image = null
        imageCrc16 = 0
        version = embeddedVersion
        useEmbedded = true
        filename = "Universal LCM " + formatVersion(version) + " (bundled)"
        confirming = writeConfirmed = false
        fileError = ""
    }
    function watchBridge() {
        confirmClear = false
        message = phase === "ready" ? "Firmware ready. Restart the LCM to install it."
            : "Installing firmware (" + pagesSent + " / " + appPageCount + "). Keep power on."
        failed = false
    }
    function clearBridge() {
        if (demoMode || !sessionToken || !connected || !bridgeReady) return
        var isReady = phase === "ready"
        var canDiscard = isReady || phase === "sending" || phase === "externalLoading"
            || (phase === "idle" && bridgeTxState >= 2)
        if (!isReady && busy && phase !== "sending" && phase !== "externalLoading") return
        if (!canDiscard) return
        if (!confirmClear) {
            confirmClear = true
            message = phase === "sending"
                    ? "The LCM is writing firmware. Discarding now may require recovery. Keep power on."
                    : "Discarding this update can interrupt a write. Keep power on."
            failed = true
            return
        }
        confirmClear = false
        message = "Discarding update…"
        failed = false
        if (sendUiIntent(uiIntent.resetUpdate, [])) nextPoll = 0
    }
    function startUpload() {
        if (demoMode || busy || settingsBusy || !connected || !bridgeReady || !hasSelection
                || writeConfirmed || !confirming || bridgeTxState >= 2 || !sessionToken) return
        confirming = false
        watchingExisting = false
        page = 0
        failed = false
        message = useEmbedded ? "Arming bundled firmware…" : "Preparing upload…"
        if (useEmbedded) {
            sendUiIntent(uiIntent.armEmbedded, [])
        } else {
            var versionValue = version >>> 0
            var crcValue = imageCrc16 >>> 0
            sendUiIntent(uiIntent.beginImage, [
                versionValue & 255, (versionValue >>> 8) & 255,
                (versionValue >>> 16) & 255, (versionValue >>> 24) & 255,
                crcValue & 255, (crcValue >>> 8) & 255
            ])
        }
        nextPoll = 0
    }
    function sendPage() {
        if (!image || page >= appPageCount || !sessionToken) return
        var packet = new Uint8Array(appPageSizeBytes + 5)
        packet[0] = cmd.ui
        packet[1] = uiSub.page
        packet[2] = sessionToken & 255
        packet[3] = (sessionToken >> 8) & 255
        packet[4] = page
        packet.set(image.subarray(page * appPageSizeBytes, (page + 1) * appPageSizeBytes), 5)
        send(packet)
    }
    function enterRecovery() {
        if (demoMode || !connected || phase !== "ready" || confirmClear) return
        sendUiIntent(uiIntent.retryRecovery, [])
        nextPoll = 0
    }

    function formatVersion(id) {
        return id === 2 ? "v0.0.2" : "v" + id
    }
    function applyDemoSetting(op, value) {
        if (op === 1) {
            if (value >= 0 && value <= 3) {
                demoPreset = value
                demoHeadlightPct = brightnessLevels[3 - value]
            }
        } else if (op === 2) {
            if (value === 0xff || (value & 0x80) !== 0) return
            if (value >= 0 && value < effectNames.length) {
                demoIdleEffect = value
                demoRideEffect = value === 2 ? 5 : value
                demoPrefFlags = value === 0 ? (demoPrefFlags & ~0x04) : (demoPrefFlags | 0x04)
            }
        } else if (op === 3) {
            if (dutyStops.indexOf(value) >= 0) {
                demoDutyPct = value
                demoPrefFlags |= 0x08
            }
        } else if (op === 4) {
            demoPrefFlags = value ? (demoPrefFlags | 0x10) : (demoPrefFlags & ~0x10)
        } else if (op === 5) {
            demoPrefFlags = value ? (demoPrefFlags | 0x06) : (demoPrefFlags & ~0x06)
        } else if (op === 6) {
            demoPrefFlags = value ? (demoPrefFlags | 0x01) : (demoPrefFlags & ~0x01)
        } else if (op === 7) {
            demoPersonalHue = Math.max(0, Math.min(255, Math.round(value)))
        }
    }
    function enterDemo() {
        if (busy || settingsBusy || confirming || bridgeTxState >= 2) return
        demoPrefFlags = 0x1f
        demoPreset = 0
        demoHeadlightPct = 100
        demoIdleEffect = 2
        demoRideEffect = 5
        demoDutyPct = 80
        demoPersonalHue = 0
        demoMode = true
        effects.close()
        personalColor.close()
        firmwareMenu.close()
    }
    function exitDemo() {
        effects.close()
        personalColor.close()
        firmwareMenu.close()
        demoMode = false
        settingsDraftEffect = settingsIdleEffect
        settingsDraftHue = settingsPersonalHue
    }

    function tick(now) {
        if (!connected || demoMode) return
        if (live && now - lastApp >= liveFrameMaxAgeMs) {
            live = false
            linkState = "Waiting for LCM"
        }
        if (pending) {
            if (now - sentAt >= requestTimeoutMs) {
                if (pending === cmd.ui && pendingSubcommand === uiSub.page && pendingRetries < 1) {
                    ++pendingRetries
                    sentAt = now
                    commands.sendCustomAppData(pendingPacket.buffer)
                    schedulePoll()
                    return
                }
                var timedOutCommand = pending
                pending = 0
                pendingSubcommand = -1
                pendingPacket = null
                if (timedOutCommand === cmd.hello || timedOutCommand === cmd.ui) {
                    message = "No bridge reply. Check the connection and retry."
                    failed = true
                }
                nextPoll = 0
            }
            return
        }
        if (now < nextPoll) return
        var pollInterval = busy || settingsBusy || (!live && !showInstallHint)
            ? waitingPollIntervalMs : idlePollIntervalMs
        nextPoll = now + pollInterval
        if (!sessionToken) {
            openUiSession()
            return
        }
        if (uiPhase === uiPhaseCode.upload && image && page < appPageCount && !failed) {
            sendPage()
            return
        }
        if (now >= nextHello) {
            nextHello = now + idlePollIntervalMs
            send([cmd.hello])
            return
        }
        var packet = [cmd.ui, uiSub.poll, sessionToken & 255, (sessionToken >> 8) & 255]
        send(packet)
    }
    function helloReply(b, now) {
        if (b.length !== helloReplyLength || b[1] !== uartStatusCode.ready || b[8] > frameKindCode.loader
                || b[9] > embeddedInfoCode.available || b[14] > updateStateCode.error
                || b[17] > settingsPollPhaseCode.unsupported) {
            bridgeReady = false
            live = false
            linkState = b[1] === uartStatusCode.busy ? "UART busy" : "UART unavailable"
            if (busy) {
                message = "Check the bridge and UART connection."
                failed = true
            }
            return
        }
        var wasLive = live
        if (!bridgeReady) listeningSince = now
        bridgeReady = true
        if (!embeddedChecked) {
            embeddedChecked = true
            embeddedVersion = b[9] === embeddedInfoCode.available ? u32(b, 10) : 0
            if (embeddedVersion > 0 && !image && !fileError && !busy) selectBundle()
        }
        var rxFrames = u32(b, 2)
        var rxAgeMs = b[6] | (b[7] << 8)
        var kind = b[8]
        var app = kind === frameKindCode.app
        var loader = kind === frameKindCode.loader
        var recent = rxFrames > 0 && rxAgeMs < liveFrameMaxAgeMs
        var fresh = frames < 0 || rxFrames > frames || recent
        frames = rxFrames
        if (fresh && (app || loader)) lcmSeen = true
        showInstallHint = !lcmSeen && now - listeningSince >= installHintDelayMs
        if (fresh && app) {
            lastApp = Math.max(1, now - (recent ? rxAgeMs : 0))
            if (!wasLive) ++seenFrames
        }
        live = app && lastApp > 0 && now - lastApp < liveFrameMaxAgeMs
        bridgeTxState = b[14] === updateStateCode.armed || b[14] === updateStateCode.sending
            ? b[14] : 0
        linkState = live ? "LCM connected"
            : loader && fresh ? "Recovery mode" : "Waiting for LCM"
        if (b[14] >= updateStateCode.armed) nextPoll = 0
    }
    function embeddedInfoReply(b) {
        if (b.length !== embeddedInfoReplyLength) return
        embeddedChecked = true
        embeddedVersion = b[1] === embeddedInfoCode.available ? u32(b, 2) : 0
        if (embeddedVersion > 0 && !image && !fileError && !busy) selectBundle()
        nextPoll = 0
    }
    function applyUiSnapshot(b, now) {
        if (b.length !== uiPollReplyLength || b[2] !== uiStatusCode.ok
                || (b[3] | (b[4] << 8)) !== sessionToken || b[5] > uiPhaseCode.externalLoading
                || b[6] > updateStateCode.error || b[7] > appPageCount
                || b[21] > settingsPollPhaseCode.unsupported || b[25] > settingsStatusCode.saveFailed) {
            finish("Unexpected bridge state.", true)
            return
        }
        var wasPhase = uiPhase
        uiPhase = b[5]
        updateState = b[6]
        pagesSent = b[7]
        page = b[8]
        confirmedVersion = u32(b, 13)
        targetVersion = u32(b, 17)
        bridgeTxState = updateState === updateStateCode.armed || updateState === updateStateCode.sending
            ? updateState : 0
        settingsPollPhase = b[21]
        settingsSeq = b[22]
        settingsOp = b[23]
        settingsLoaded = (b[34] & 0x10) !== 0
        settingsStatus = b[25]
        settingsGuardFlags = b[26]
        settingsPrefFlags = b[27]
        settingsPreset = b[28]
        settingsHeadlightPct = b[29]
        settingsIdleEffect = b[30]
        settingsRideEffect = b[31]
        settingsDutyPct = b[32]
        settingsPersonalHue = b[33]
        settingsAttempted = (b[34] & 0x04) !== 0
        watchingExisting = (b[34] & 0x02) !== 0
        settingsPreviewUnsupported = (b[34] & 0x08) !== 0
        if (settingsPreviewUnsupported) settingsPreviewActive = false
        settingsCurrentKind = b[36]
        var wasLive = live
        live = (b[34] & 0x01) !== 0
        if (live) {
            lastApp = now
            linkState = "LCM connected"
            if (!wasLive) ++seenFrames
            lcmSeen = true
        } else if (updateState === updateStateCode.sending) {
            linkState = "Recovery mode"
        } else {
            linkState = "Waiting for LCM"
        }
        bridgeReady = b[35] === uartStatusCode.ready
        showInstallHint = !lcmSeen && listeningSince > 0 && now - listeningSince >= installHintDelayMs
        updateSettingsPresentation()
        if (uiPhase === uiPhaseCode.done) {
            if (!watchingExisting) {
                writeConfirmed = true
                lastCommit = formatVersion(confirmedVersion)
            }
            message = "Firmware installed."
            failed = false
        } else if (uiPhase === uiPhaseCode.error) {
            message = updateState === updateStateCode.error
                ? "Update failed. Check the board before retrying."
                : "Bridge reset before update completed. Retry."
            failed = true
        } else if (uiPhase === uiPhaseCode.externalLoading) {
            message = "Another client is uploading firmware."
            failed = false
        } else if (uiPhase === uiPhaseCode.upload) {
            message = "Uploading page " + page + " / " + appPageCount
            failed = false
        } else if (uiPhase === uiPhaseCode.sending || updateState === updateStateCode.sending) {
            message = "Installing firmware (" + pagesSent + " / " + appPageCount + "). Keep power on."
            failed = false
        } else if (uiPhase === uiPhaseCode.waiting) {
            message = "Waiting for the LCM to restart…"
            failed = false
        } else if (uiPhase === uiPhaseCode.ready) {
            message = "LCM hasn’t restarted. Park the board, release both footpads and retry, or hold the power button for four seconds at startup."
            failed = false
        } else if (wasPhase !== uiPhaseCode.idle && uiPhase === uiPhaseCode.idle) {
            message = ""
            failed = false
            confirmClear = false
        }
        if (live && !settingsAttempted && !firmwareMenu.visible && !picker.visible
                && (!image || writeConfirmed) && !busy)
            settingsRead()
    }
    function receive(data) {
        var b = new Uint8Array(data)
        if (!pending) return
        if (pending === cmd.ui) {
            if (b[0] !== cmd.ui || b[1] !== pendingSubcommand) return
        } else if (b[0] !== pending) {
            return
        }
        pending = 0
        var subcommand = pendingSubcommand
        pendingSubcommand = -1
        pendingPacket = null
        pendingRetries = 0
        var now = Date.now()
        if (b[0] === cmd.hello) {
            helloReply(b, now)
        } else if (b[0] === cmd.updateEmbedded) {
            embeddedInfoReply(b)
        } else if (b[0] === cmd.ui && subcommand === uiSub.open) {
            if (b.length !== 5 || b[2] !== uiStatusCode.ok) {
                finish("Could not open the bridge session.", true)
            } else {
                sessionToken = b[3] | (b[4] << 8)
                nextPoll = 0
                message = ""
                failed = false
            }
        } else if (b[0] === cmd.ui && subcommand === uiSub.poll) {
            if (b.length >= 3 && b[2] === uiStatusCode.stale) {
                sessionToken = 0
                nextPoll = 0
            } else {
                applyUiSnapshot(b, now)
            }
        } else if (b[0] === cmd.ui && subcommand === uiSub.page) {
            if (b.length !== 6 || (b[2] !== uiStatusCode.ok && b[2] !== uiStatusCode.duplicate)
                    || b[5] !== page) {
                finish("Bridge rejected the upload page. Reconnect and retry.", true)
            } else {
                ++page
                if (page % uploadProgressPageInterval === 0 && page < appPageCount)
                    message = "Uploading page " + page + " / " + appPageCount
                if (page < appPageCount) sendPage()
                else nextPoll = 0
            }
        } else if (b[0] === cmd.ui && subcommand === uiSub.intent) {
            if (b.length !== 6 || b[5] !== pendingRequestId
                    || (b[2] !== uiStatusCode.ok && b[2] !== uiStatusCode.queued
                    && b[2] !== uiStatusCode.ignored)) {
                finish("Bridge rejected the request. Reconnect and retry.", true)
            } else {
                nextPoll = 0
            }
        }
        schedulePoll()
    }

    Connections {
        target: root.commands
        function onCustomAppDataReceived(data) {
            var wasPending = root.pending
            root.receive(data)
            if (wasPending && !root.pending) root.schedulePoll()
        }
    }
    Connections {
        target: VescIf
        function onPortConnectedChanged() {
            var wasBusy = root.busy
            root.connected = VescIf.isPortConnected()
            root.lcmSeen = false
            root.resetLink()
            root.writeConfirmed = false
            root.lastCommit = ""
            root.confirming = false
            root.message = wasBusy ? "Connection changed. Reconnect to check the bridge." : ""
            root.failed = wasBusy
            root.nextPoll = 0
            root.schedulePoll()
        }
    }
    readonly property bool pollingActive: root.connected && !root.demoMode
        && (root.busy || root.settingsBusy || (root.visible && Qt.application.state === Qt.ApplicationActive))
    function schedulePoll() {
        pollTimer.stop()
        if (!root.pollingActive) return
        var now = Date.now()
        var wait = root.pending ? Math.min(root.pendingPollMaxMs, Math.max(root.pendingPollMinMs, root.sentAt + root.requestTimeoutMs - now))
                                : Math.max(0, root.nextPoll - now)
        if (!root.pending && root.live && root.lastApp > 0)
            wait = Math.min(wait, Math.max(0, root.lastApp + root.liveFrameMaxAgeMs - now))
        if (!root.pending && !root.lcmSeen && root.bridgeReady && root.listeningSince > 0
                && !root.showInstallHint && root.listeningSince + root.installHintDelayMs > now)
            wait = Math.min(wait, root.listeningSince + root.installHintDelayMs - now)
        pollTimer.interval = Math.max(0, Math.min(root.pollTimerMaxMs, wait))
        pollTimer.start()
    }
    onPollingActiveChanged: schedulePoll()
    Timer {
        id: pollTimer
        repeat: false
        onTriggered: {
            root.tick(Date.now())
            root.schedulePoll()
        }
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
        function paintSunset(c) {
            var r = rng(727)
            wash(c, [[0, "#151322"], [0.28, "#49335d"], [0.52, "#b75d76"], [0.68, "#ffae75"]], 148)
            for (var i = 0; i < 112; ++i)
                disc(c, "#99fff1da", r() * 400, r() * 79, 0.22 + r() * 0.48)
        }
        function paintSun(c) {
            c.save()
            c.scale(1.32, 1)
            var g = c.createRadialGradient(205, 87, 0, 205, 87, 93)
            g.addColorStop(0, "#ffda92")
            g.addColorStop(0.65, "#50ff9d6c")
            g.addColorStop(1, "#00ff8d60")
            disc(c, g, 205, 87, 93)
            c.restore()
            disc(c, "#fff1be", 267, 85, 24)
        }
        function paintRoad(c) {
            function swPath() {
                c.beginPath()
                c.moveTo(269, 108)
                c.bezierCurveTo(239, 112, 296, 114, 262, 119)
                c.bezierCurveTo(208, 126, 216, 129, 254, 133)
                c.bezierCurveTo(296, 139, 269, 147, 220, 156)
            }
            c.lineCap = "round"
            for (var i = 0; i < 5; ++i) {
                swPath()
                c.lineWidth = 15 - i * 3
                c.strokeStyle = "#12ff895d"
                c.stroke()
            }
            var g = c.createLinearGradient(0, 108, 0, 156)
            g.addColorStop(0, "#ffefc1")
            g.addColorStop(0.65, "#ffae75")
            g.addColorStop(1, "#fa755e")
            swPath()
            c.lineTo(236, 156)
            c.bezierCurveTo(290, 146, 301, 137, 254, 131)
            c.bezierCurveTo(223, 128, 217, 127, 262, 120)
            c.bezierCurveTo(299, 114, 241, 112, 269, 108)
            c.fillStyle = g
            c.fill()
        }
        function paintShade(c) {
            var s = c.createLinearGradient(0, 136, 0, 156)
            s.addColorStop(0, "#00151322")
            s.addColorStop(1, "#151322")
            c.fillStyle = s
            c.fillRect(0, 136, 400, 20)
        }
        function paintShadow(c) {
            c.save()
            c.translate(112, 142)
            c.scale(1, 0.07)
            beam(c, 0, 0, 91, "#bb080715")
            c.restore()
        }
        function paintBoardBack(c) {
            shape(c, "#0b0c18", [-115,-10, -107,-15, -38,-12, -25,-6, 25,-6, 38,-12,
                107,-15, 115,-10, 110,1, 70,11, -70,11, -110,1])
            shape(c, "#e79c87", [-112,-11, -107,-15, -38,-12, -45,-10])
            shape(c, "#ffeece", [41,-10, 107,-15, 111,-12])
        }
        function paintWheel(c) {
            disc(c, "#b88691", 0, 0, 33)
            disc(c, "#090b16", 0, 0, 31.8)
            c.save()
            for (var i = 0; i < 32; ++i) {
                c.rotate(Math.PI / 16)
                shape(c, "#343654", [-2,-30, 2,-30, 3,-26, -1,-26])
            }
            c.restore()
            disc(c, "#47405d", 0, 0, 21)
            disc(c, "#17182a", 0, 0, 19.4)
            c.save()
            for (i = 0; i < 12; ++i) {
                c.rotate(Math.PI / 6)
                disc(c, "#848096", 0, 17, 0.9)
            }
            c.restore()
            disc(c, "#c37368", 0, 0, 14)
            disc(c, "#25233a", 0, 0, 12.5)
            c.save()
            for (i = 0; i < 5; ++i) {
                c.rotate(Math.PI * 0.4)
                shape(c, "#5b5673", [-1.4,-12, 1.4,-12, 0.9,-7, -0.9,-7])
            }
            c.restore()
        }
        function paintBoardFront(c, ledColor) {
            shape(c, "#814458", [-104,-6, -40,-5, 45,-5, 104,-7, 96,0, 60,6, -60,6, -96,0])
            shape(c, "#fa8958", [-104,-7, -23,-5, 40,-5, 104,-8, 96,-2, 60,2, -60,2, -96,-2])
            shape(c, "#ffcf98", [-100,-7, -43,-7, 46,-6, 103,-8, 94,-6, -45,-5])
            disc(c, "#101222", 0, -1, 8)
            disc(c, "#a6a2ad", 0, -1, 4.5)
            disc(c, "#343247", 0, -1, 2.6)
            for (var s = -1; s <= 1; s += 2) {
                disc(c, "#452339", s * 36, -2, 1.8)
                disc(c, "#452339", s * 65, -3, 1.8)
            }
            for (var i = 0; i < 10; ++i) {
                c.fillStyle = ledColor
                c.fillRect(50 + i * 4, -11.2 - i * 0.16, 3, 2.4)
            }
            beam(c, -111, -6, 19, "#ff3753")
            disc(c, "#ff7572", -111, -6, 3.4)
            beam(c, 112, -6, 22, "#93eeff")
            disc(c, "#f4ffff", 112, -6, 3.8)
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
            } else if (completed && rideLoaded) {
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
                trail.paintSunset(c)
                trail.paintSun(c)
                c.fillStyle = "#55ffecce"
                c.fillRect(192, 61, 45, 0.8)
                c.fillRect(218, 65, 32, 0.8)
                c.fillRect(231, 74, 14, 0.8)
                c.fillRect(307, 57, 45, 0.8)
                c.fillRect(338, 61, 38, 0.8)

                for (var ri = 0; ri < trail.ridgeSpecs.length; ++ri) {
                    var spec = trail.ridgeSpecs[ri]
                    var ys = trail.ridgeYs(spec.h, ri * 31)
                    c.beginPath()
                    c.moveTo(0, 156)
                    for (var x = 0; x < 400; ++x) c.lineTo(x, ys[x])
                    c.lineTo(400, ys[0])
                    c.lineTo(400, 156)
                    c.fillStyle = spec.warm
                    c.fill()
                }

                var dusk = c.createLinearGradient(0, 0, 236, 0)
                dusk.addColorStop(0, "#ba151322")
                dusk.addColorStop(0.7, "#50151322")
                dusk.addColorStop(1, "#00151322")
                c.fillStyle = dusk
                c.fillRect(0, 0, 236, 156)

                trail.paintRoad(c)
                var random = trail.rng(1727)
                for (var i = 0; i < 29; ++i) {
                    var fx = 192 + random() * 208
                    var fy = 116 + random() * 29 - Math.abs(fx - 260) * 0.08
                    trail.beam(c, fx, fy, 2.1, "#9fffbb59")
                    trail.disc(c, "#ffdf9c", fx, fy, 0.34 + random() * 0.38)
                }
                trail.paintShade(c)
                trail.paintShadow(c)

                c.translate(112, 117)
                c.scale(0.76, 0.76)
                c.rotate(-0.105)
                trail.paintBoardBack(c)
                trail.paintWheel(c)
                var light = c.createLinearGradient(110, 0, 196, 0)
                light.addColorStop(0, "#a1baf5ff")
                light.addColorStop(1, "#00baf5ff")
                trail.shape(c, light, [110,-8, 205,-20, 205,7, 110,-4])
                trail.paintBoardFront(c, "#b8faff")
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
                    p += (target - p) * Math.min(1, dt * 4)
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

                    sunCanvas.x = (146 + (late ? 22 : 0)) * kx
                    sunCanvas.y = (-8 + (late ? 52 - 62 * day : 58 * smooth(0, 0.28, p))) * ky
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
                        trail.paintSunset(c)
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
                    Item {
                        id: twinkleLayer
                        x: 0; y: 0; width: 400 * trail.kx; height: 90 * trail.ky
                        opacity: 0
                        readonly property var stars: {
                            var r = trail.rng(2301 + index * 97)
                            var list = []
                            for (var i = 0; i < 9; ++i)
                                list.push({ x: r() * 400, y: 4 + r() * 68 })
                            return list
                        }
                        Repeater {
                            model: twinkleLayer.stars
                            Item {
                                x: modelData.x * trail.kx
                                y: modelData.y * trail.ky
                                Rectangle {
                                    anchors.centerIn: parent
                                    width: 6.4 * trail.kx; height: 6.4 * trail.ky
                                    radius: width * 0.5; color: "#22cfe2ff"
                                }
                                Rectangle {
                                    anchors.centerIn: parent
                                    width: 3.4 * trail.kx; height: 3.4 * trail.ky
                                    radius: width * 0.5; color: "#44cfe2ff"
                                }
                                Rectangle {
                                    anchors.centerIn: parent
                                    width: Math.max(1.2, 1.24 * trail.kx); height: Math.max(1.2, 1.24 * trail.ky)
                                    radius: width * 0.5; color: "#ffffff"
                                }
                            }
                        }
                    }
                }

                // Aurora curtains painted in downsampled pixel columns with zero gaps.
                function paintAurora(c, w, h, a, b, base, amp) {
                    c.clearRect(0, 0, w, h)
                    var ky = trail.ky
                    var cols = Math.ceil(w)
                    var step = 3
                    for (var px = 0; px < cols; px += step) {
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
                        c.fillRect(px, y0, Math.min(step, cols - px), y1 - y0)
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
                    x: 146 * trail.kx; y: -8 * trail.ky; width: 250 * trail.kx; height: 190 * trail.ky
                    onWidthChanged: requestPaint(); onHeightChanged: requestPaint()
                    onPaint: {
                        if (!width || !height) return
                        var c = getContext("2d")
                        c.clearRect(0, 0, width, height)
                        c.save(); c.scale(trail.kx, trail.ky); c.translate(-146, 8)
                        trail.paintSun(c)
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
                        trail.paintRoad(c)
                        trail.paintShade(c)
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
                        trail.paintShadow(c)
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
                            trail.paintBoardBack(c)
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
                            trail.paintWheel(c)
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
                            trail.paintBoardFront(c, "#33222f")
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
    readonly property bool transferring: phase === "upload" || phase === "sending"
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
            case "pulse": stroke([1,12, 6,12, 10,4, 14,20, 18,12, 23,12]); break
            case "upload":
                stroke([12,15, 12,3]); stroke([7,8, 12,3, 17,8])
                stroke([3,15, 3,20, 21,20, 21,15]); break
            case "folder":
                stroke([2,18, 2,5, 9,5, 12,8, 21,8, 21,18, 2,18]); break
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
        enabled: root.displaySettingsEditable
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

    component NavRow: AbstractButton {
        id: nav
        property string title
        property string valueText: text
        property bool showSwatch: false
        property color swatchColor: "transparent"
        Layout.fillWidth: true
        implicitHeight: root.rowHeight
        enabled: root.displaySettingsEditable
        Accessible.name: title + " " + text
        contentItem: RowLayout {
            spacing: 8
            Copy {
                text: nav.title
                font.pixelSize: root.width < 360 ? 13 : 15
                font.weight: Font.Medium
            }
            Item { visible: nav.showSwatch; Layout.fillWidth: true }
            Rectangle {
                visible: nav.showSwatch
                width: 14
                height: 14
                radius: 7
                color: nav.swatchColor
                border.width: 1
                border.color: root.dark ? "#55ffffff" : "#44000000"
            }
            Copy {
                Layout.fillWidth: !nav.showSwatch
                horizontalAlignment: Text.AlignRight
                text: nav.valueText
                color: root.dark ? root.peach : root.warning
            }
            Icon { kind: "next"; tint: root.dark ? root.peach : root.warning; implicitWidth: 16; implicitHeight: 16 }
        }
        background: Rectangle {
            color: nav.down ? root.line : "transparent"
            border.color: nav.visualFocus ? root.peach : "transparent"
            radius: 8
        }
    }

    component SettingsPopup: Popup {
        id: sp
        property string title
        property string previewKind
        property string applyObjectName
        property string applyText
        property string applyOp
        property int applyValue
        property int bodySpacing: 8
        default property alias body: bodyCol.data
        parent: root
        x: (root.width - width) / 2
        y: (root.height - height) / 2
        width: Math.min(440, root.width - 16)
        padding: root.inset
        modal: true
        focus: true
        Overlay.modal: Rectangle { color: root.dark ? "#99090812" : "#55151322" }
        onClosed: {
            if (!root.demoMode && !root.settingsPreviewCommitted
                    && root.settingsPreviewActive) {
                root.queueSettingsOp("clearPreview", 0)
            }
        }
        background: Rectangle { radius: 18; color: root.surface; border.color: root.line }
        contentItem: ColumnLayout {
            spacing: sp.bodySpacing
            Copy { text: sp.title; font.pixelSize: 18; font.weight: Font.DemiBold }
            ColumnLayout {
                id: bodyCol
                Layout.fillWidth: true
                spacing: sp.bodySpacing
            }
            Copy {
                Layout.fillWidth: true
                visible: !root.displaySettingsCanEditPopup && !root.settingsPreviewCommitted
                color: root.warning
                font.pixelSize: 12
                text: root.settingsGuardReason() || "Waiting for the LCM…"
            }
            RowLayout {
                Layout.fillWidth: true
                Action { text: "Cancel"; flat: true; onClicked: sp.close() }
                Action {
                    objectName: sp.applyObjectName
                    Layout.fillWidth: true
                    primary: true
                    enabled: root.displaySettingsCanEditPopup || root.settingsPreviewCommitted
                    text: sp.applyText
                    onClicked: {
                        root.settingsPreviewCommitted = true
                        sp.close()
                        root.queueSettingsOp(sp.applyOp, sp.applyValue)
                    }
                }
            }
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
                        enabled: root.displaySettingsEditable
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
        width: Math.min(260, root.width - 24)
        modal: true
        focus: true
        padding: 6
        onAboutToShow: {
            var pos = more.mapToItem(root, more.width, more.height)
            x = Math.max(8, Math.min(root.width - width - 8, pos.x - width))
            y = Math.max(8, Math.min(root.height - height - 8, pos.y + 5))
        }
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

    SettingsPopup {
        id: effects
        objectName: "effects"
        title: "Bar effect"
        previewKind: "previewEffect"
        applyObjectName: "applyEffect"
        applyText: "Apply effect"
        applyOp: "applyEffect"
        applyValue: root.settingsDraftEffect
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
                    enabled: root.displaySettingsCanEditPopup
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
                  ? (root.displayIdleEffect === 2 && root.displayRideEffect !== 5
                     ? "Shows " + root.effectName(root.displayRideEffect) + " while riding."
                     : "Shows Rainbow while riding.")
                  : root.settingsDraftEffect === 0 ? "Turns off the status bar."
                  : root.settingsDraftEffect === root.displayIdleEffect && root.displayIdleEffect !== root.displayRideEffect
                    ? "Shows " + root.effectName(root.displayRideEffect) + " while riding."
                    : "Uses the same effect at rest and while riding."
        }
    }

    SettingsPopup {
        id: personalColor
        objectName: "personalColorPopup"
        title: "Personal color"
        previewKind: "previewHue"
        applyObjectName: "applyColor"
        applyText: "Apply color"
        applyOp: "applyHue"
        applyValue: root.settingsDraftHue
        bodySpacing: 10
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
            focus: root.displaySettingsCanEditPopup
            Accessible.role: Accessible.Slider
            Accessible.name: "Personal color hue"
            Keys.onLeftPressed: if (root.displaySettingsCanEditPopup) {
                var h = Math.max(0, root.settingsDraftHue - 4)
                root.settingsDraftHue = h
                root.queueSettingsOp("previewHue", h)
            }
            Keys.onRightPressed: if (root.displaySettingsCanEditPopup) {
                var h = Math.min(255, root.settingsDraftHue + 4)
                root.settingsDraftHue = h
                root.queueSettingsOp("previewHue", h)
            }
            Rectangle {
                anchors.fill: parent
                radius: 10
                border.width: hueBar.activeFocus ? 2 : 1
                border.color: hueBar.activeFocus ? root.ink : root.line
                gradient: Gradient {
                    orientation: Gradient.Horizontal
                    GradientStop { position: 0.0; color: root.hueColor(0) }
                    GradientStop { position: 43 / 255; color: root.hueColor(43) }
                    GradientStop { position: 86 / 255; color: root.hueColor(86) }
                    GradientStop { position: 129 / 255; color: root.hueColor(129) }
                    GradientStop { position: 172 / 255; color: root.hueColor(172) }
                    GradientStop { position: 215 / 255; color: root.hueColor(215) }
                    GradientStop { position: 1.0; color: root.hueColor(255) }
                }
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
                enabled: root.displaySettingsCanEditPopup
                function pickHue(mx) {
                    var w = Math.max(1, hueBar.width - 22)
                    var u = Math.max(0, Math.min(1, (mx - 11) / w))
                    var h = Math.round(u * 255)
                    if (h !== root.settingsDraftHue) {
                        root.settingsDraftHue = h
                        root.queueSettingsOp("previewHue", h)
                    }
                }
                onPressed: function(mouse) { pickHue(mouse.x) }
                onPositionChanged: function(mouse) { if (pressed) pickHue(mouse.x) }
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
                    enabled: root.displaySettingsCanEditPopup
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
                active: root.transferring
                progress: root.progressPages / root.appPageCount
                completed: root.writeConfirmed
                           || (!root.failed && root.updateState === root.updateStateCode.done && root.pagesSent === root.appPageCount)
                holding: root.busy && root.phase !== "ready"
                aborted: root.failed || !root.connected || root.phase === "ready"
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
                                      : root.phase === "ready" ? "Firmware ready"
                                      : root.busy ? "Updating LCM"
                                      : root.linkState
                            }
                        }
                        Copy {
                            Layout.fillWidth: true
                            color: root.secondary
                            font.pixelSize: 12
                            text: root.demoMode ? "Preview only · Changes aren't saved"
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
                    readonly property real fraction: Math.min(1, root.progressPages / root.appPageCount)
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
                        text: root.progressPages + " / " + root.appPageCount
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
                          : root.confirming ? "Press install one more time to continue. Do not power the board off during install."
                          : root.filename)
                    maximumLineCount: root.confirming ? 4 : 2
                    elide: Text.ElideMiddle
                }
                RowLayout {
                    id: recoveryRow
                    readonly property bool isReady: root.phase === "ready"
                    visible: !root.demoMode && (isReady || root.phase === "sending"
                        || root.phase === "externalLoading" || (!root.busy && root.bridgeTxState >= 2))
                    Layout.fillWidth: true
                    spacing: 8
                    Action {
                        objectName: recoveryRow.isReady ? "enterRecovery" : "watchBridge"
                        Layout.fillWidth: true
                        visible: !root.confirmClear
                        primary: true
                        text: recoveryRow.isReady ? "Restart LCM" : "Watch update"
                        symbol: recoveryRow.isReady ? "" : "pulse"
                        enabled: root.connected && (recoveryRow.isReady || root.bridgeReady) && !root.settingsBusy
                        onClicked: recoveryRow.isReady ? root.enterRecovery() : root.watchBridge()
                    }
                    Action {
                        objectName: recoveryRow.isReady ? "discardUpdate" : "clearBridge"
                        Layout.fillWidth: root.confirmClear
                        text: root.confirmClear ? "Confirm discard" : "Discard update"
                        enabled: root.connected && root.bridgeReady && !root.settingsBusy
                        onClicked: root.clearBridge()
                    }
                    Action {
                        objectName: recoveryRow.isReady ? "cancelDiscard" : "cancelClear"
                        visible: root.confirmClear
                        text: "Cancel"
                        onClicked: {
                            root.confirmClear = false
                            root.message = recoveryRow.isReady ? "Firmware ready. Restart the LCM to install it." : ""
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
                        readonly property bool pickMode: !root.confirming && root.embeddedChecked && root.embeddedVersion === 0
                        Layout.fillWidth: true
                        visible: !root.hasSelection || root.confirming
                        text: root.confirming ? "Install " + root.formatVersion(root.version) : pickMode ? "Choose firmware" : "Install"
                        symbol: pickMode ? "folder" : "upload"
                        primary: true
                        enabled: !root.settingsBusy && (root.confirming || pickMode)
                        onClicked: {
                            if (root.confirming) root.startUpload()
                            else if (pickMode) picker.open()
                        }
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
                        visible: !root.confirming
                        enabled: !root.settingsBusy
                        Accessible.name: "Firmware options"
                        text: "•••"
                        onClicked: firmwareMenu.open()
                    }
                }
                ColumnLayout {
                    objectName: "settingsPanel"
                    visible: root.demoMode || (!root.busy && !root.confirming && root.bridgeTxState < 2
                             && !root.showInstallHint)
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
                            text: root.demoMode ? ""
                                  : root.settingsBusy && root.settingsInFlightKind !== "preview" && root.settingsInFlightKind !== "clear"
                                  ? root.settingsMessage
                                  : (root.live && root.settingsOp && root.settingsLoaded && !root.settingsFailed
                                     && root.settingsMessage !== "" ? root.settingsMessage : "")
                        }
                        Action {
                            objectName: "settingsRefresh"
                            visible: !root.demoMode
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
                        text: root.demoMode ? ""
                              : !root.connected ? "Connect to the board to see settings."
                              : !root.bridgeReady ? "Waiting for the Update Bridge…"
                              : root.settingsBusy ? ""
                              : root.settingsFailed ? root.settingsMessage
                              : root.lastApp && !root.live ? "Waiting for the LCM…"
                              : !root.settingsLoaded ? "Waiting for the LCM…"
                              : root.settingsBannerText()
                    }
                    Rectangle {
                        objectName: "settingsControls"
                        visible: root.displaySettingsLoaded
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
                                current: root.displayHeadlightPct
                                operation: 1
                            }
                            Rule {}
                            NavRow {
                                objectName: "barEffect"
                                title: "Bar effect"
                                text: root.effectName(root.displayIdleEffect)
                                valueText: !root.settingsStatusLedsOn ? "Off" : text + (root.displayIdleEffect === root.displayRideEffect
                                    ? "" : " / " + root.effectName(root.displayRideEffect))
                                onClicked: {
                                    root.settingsDraftEffect = root.displayIdleEffect
                                    root.settingsPreviewCommitted = false
                                    root.settingsPreviewActive = false
                                    effects.open()
                                }
                            }
                            Rule {}
                            NavRow {
                                objectName: "personalColor"
                                title: "Color"
                                text: root.hueLabel(root.displayPersonalHue)
                                showSwatch: true
                                swatchColor: root.hueColor(root.displayPersonalHue)
                                onClicked: {
                                    root.settingsDraftHue = root.displayPersonalHue
                                    root.settingsPreviewCommitted = false
                                    root.settingsPreviewActive = false
                                    personalColor.open()
                                }
                            }
                            Rule {}
                            Levels {
                                title: "Duty alarm"
                                options: root.dutyStops
                                current: root.displayDutyPct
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
