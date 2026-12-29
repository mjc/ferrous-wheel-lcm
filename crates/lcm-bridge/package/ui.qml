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

    // Bridge command opcodes shared across status, OTA, slot-switch, and app-ID flows.
    readonly property var cmd: ({
        status: 0x01, sendRaw: 0x02, reset: 0x04,
        otaBegin: 0x10, otaPage: 0x11, otaArm: 0x12, otaStatus: 0x13,
        slotSet: 0x20, slotStatus: 0x21, slotCancel: 0x22,
        appIdQuery: 0x23, appIdStatus: 0x24,
        stage0Begin: 0x30, stage0Page: 0x31, stage0Arm: 0x32,
        stage0Status: 0x33, stage0EnterOta: 0x34, stage0Reset: 0x35
    })

    // Next boot asks a bench-ota app via CMD_BOOT_SLOT_SET/STATUS; selectedSlot
    // updates only after a fresh verified AppIdentity confirms the target slot.
    property int selectedSlot: -1
    property int bootSlotConfirm: -1
    property int bootSlotTarget: -1
    property int bootSlotSeq: 0
    property int bootSlotValidMask: -1
    property int bootSlotPrevSlot: -1
    property bool bootSlotSeenApp: false
    property bool bootSlotSeenLoader: false
    property bool bootSlotPing: false
    property bool bootSlotVerifyNeedApp: false
    property bool bootSlotVerifyIsSwitching: false
    property bool bootSlotOfferReboot: false
    property bool rebootNewestSent: false
    property string bootSlotNotice
    property bool bootSlotError: false
    property double nextRebootAt: 0
    function bootSlotInvalid(slot) {
        return bootSlotValidMask >= 0 && ((bootSlotValidMask & (1 << slot)) === 0)
    }
    function selectSlot(slot) {
        if (busy || !connected || !bridgeReady || confirming || (slot !== 0 && slot !== 1)) return
        if (bootSlotInvalid(slot)) return
        bootSlotConfirm = slot
        bootSlotNotice = ""
        bootSlotError = false
    }
    function cancelSlotConfirm() {
        bootSlotConfirm = -1
    }
    function resetSlotFlags(full) {
        bootSlotTarget = -1
        bootSlotSeq = 0
        bootSlotSeenApp = false
        bootSlotSeenLoader = false
        bootSlotPing = false
        bootSlotVerifyNeedApp = false
        bootSlotVerifyIsSwitching = false
        rebootNewestSent = false
        if (full) {
            selectedSlot = -1
            bootSlotConfirm = -1
            bootSlotValidMask = -1
            bootSlotPrevSlot = -1
            bootSlotOfferReboot = false
            bootSlotNotice = ""
            bootSlotError = false
            nextRebootAt = 0
        }
    }
    function beginSlotPhase(nextPhase, target, notice, resetTraffic) {
        bootSlotConfirm = -1
        bootSlotPrevSlot = runningSlot
        selectedSlot = -1
        clearAppId()
        resetSlotFlags(false)
        phase = nextPhase
        bootSlotTarget = target
        bootSlotOfferReboot = false
        bootSlotError = false
        bootSlotNotice = notice
        attempts = 0
        nextRebootAt = 0
        if (resetTraffic) clearTraffic()
        failed = false
        message = ""
        deadline = Date.now() + 15000
        nextPoll = 0
    }
    function confirmSlotChange() {
        var slot = bootSlotConfirm
        if (busy || !connected || !bridgeReady || confirming || (slot !== 0 && slot !== 1)) return
        if (bootSlotInvalid(slot)) return
        beginSlotPhase("bootSlot", slot, "Sending…", false)
    }
    function startRebootNewest() {
        if (busy || !connected || !bridgeReady || confirming) return
        beginSlotPhase("rebootNewest", -1, "Restarting to newest…", true)
    }
    function finishBootSlot(text, error, offerReboot) {
        var shouldCancel = phase === "bootSlot" && bootSlotSeq > 0 && error
        phase = "idle"
        pending = 0
        resetSlotFlags(false)
        appIdPolling = false
        if (offerReboot !== undefined) bootSlotOfferReboot = offerReboot
        bootSlotNotice = text
        bootSlotError = error
        failed = false
        message = ""
        nextPoll = 0
        if (shouldCancel && connected)
            commands.sendCustomAppData(new Uint8Array([cmd.slotCancel]).buffer)
    }
    function failAppIdUnsupported() {
        appIdSupported = false
        appIdPolling = false
        if (phase === "bootSlotVerify")
            finishBootSlot("Switch unverified (update bridge)", true)
        else if (phase === "rebootNewest")
            finishBootSlot("Restart unverified (update bridge)", true, true)
    }
    function pollAppId(now, windowMs, retryMs, timeoutFn) {
        if (!appIdPolling) {
            appIdPolling = true
            appIdPollUntil = now + windowMs
            nextPoll = nextAppIdPoll = now + 250
            send([cmd.appIdQuery])
            return true
        }
        if (now >= nextAppIdPoll) {
            if (now >= appIdPollUntil) {
                appIdPolling = false
                if (timeoutFn) {
                    timeoutFn()
                    return true
                }
                if (phase === "rebootNewest") {
                    nextPoll = now + 100
                    return false
                }
                nextPoll = now + 100
                send([cmd.appIdStatus])
                return true
            }
            nextAppIdPoll = now + retryMs
            nextPoll = now + 100
            send([cmd.appIdStatus])
            return true
        }
        return false
    }
    property int runningSlot: -1
    property double runningVersion: 0
    property double runningSeenAt: 0
    property bool appIdQueried: false
    property bool appIdPolling: false
    property double appIdPollUntil: 0
    property double nextAppIdPoll: 0
    property bool appIdSupported: true
    function clearAppId() {
        appIdQueried = false
        runningSlot = -1
        runningVersion = 0
        runningSeenAt = 0
        appIdPolling = false
        appIdPollUntil = 0
        nextAppIdPoll = 0
    }
    function resetBootSlot() {
        resetSlotFlags(true)
    }

    property var image: null
    property string imageKind: "legacy"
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
    property int knownSlot: -1
    property double knownVersion: 0
    property int page: 0
    property int writes: 0
    property string lastCommit
    property bool writeConfirmed: false
    property var pendingTx: null
    property int bridgeTxState: 0
    property int bridgeTxSlot: -1
    property bool bridgeTxIsStage0: false
    property bool confirmClear: false
    property bool watchingExisting: false
    property double lastRebootAt: 0
    property bool checkAppForReboot: false
    property bool bridgeReady: false
    property double listeningSince: 0
    property bool lcmSeen: false
    property bool showInstallHint: false
    property string linkState: "Waiting for bridge"
    property double frames: -1
    property int seenFrames: 0
    property double lastApp: 0
    property bool live: false

    function slotName(slot) { return slot === 0 ? "A" : "B" }
    function slotLabel(slot) { return "Slot " + slotName(slot) }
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
    function crc32(bytes) {
        var sum = 0xffffffff
        for (var i = 0; i < bytes.length; ++i) {
            sum ^= bytes[i]
            for (var bit = 0; bit < 8; ++bit)
                sum = (sum >>> 1) ^ ((sum & 1) ? 0xedb88320 : 0)
        }
        return (~sum) >>> 0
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
        fileError = "Choose a valid .lcm file."
        var path = decodeURIComponent(url.toString()).replace(/^file:\/\//, "")
        if (Qt.platform.os === "windows") path = path.replace(/^\/([A-Za-z]:)/, "$1")
        if (!/\.(lcm|bin)$/i.test(path)) return
        var bytes = new Uint8Array(Utility.readAllFromFile(path))
        if (bytes.length === 13824) {
            var manifest = 13696
            var stageVersion = u32(bytes, manifest + 12)
            var bodySize = u32(bytes, manifest + 16)
            var appCrc = crc(bytes, manifest, manifest + 20, 0)
            appCrc = crc(bytes, 0, manifest, appCrc)
            var stageVectorsOk = u32(bytes, 0) === 0x20000800
                && tag(bytes, 192, "PVAPP003")
                && bodySize >= 202 && bodySize <= 13696
            for (var vi = 4; stageVectorsOk && vi < 192; vi += 4) {
                var vpc = u32(bytes, vi) - 0x08000a00
                if (!(vpc & 1) || vpc < 201 || vpc >= bodySize) stageVectorsOk = false
            }
            if (!stageVectorsOk || !tag(bytes, manifest, "PVAPP003")
                    || u32(bytes, manifest + 8) !== 0x08000a00
                    || !stageVersion
                    || bytes[13822] * 256 + bytes[13823] !== appCrc) {
                fileError = "Invalid Rev 3 firmware image. Export a new .lcm file."
                return
            }
            image = bytes
            imageKind = "stage0"
            filename = path.split("/").pop()
            version = stageVersion
            fileError = ""
            return
        }
        if (!/\.lcm$/i.test(path)) return
        if (bytes.length !== 8192) return
        var v = slotVersion(bytes, 0)
        if (!v || v !== slotVersion(bytes, 1)) {
            fileError = "Invalid firmware. Export a new .lcm file."
            return
        }
        if (pendingTx && (pendingTx.version !== v || !slotMatches(bytes, pendingTx.slot, pendingTx.bytes)))
            pendingTx = null
        fileError = ""
        filename = path.split("/").pop()
        image = bytes
        imageKind = "legacy"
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
        bridgeTxIsStage0 = false
        confirmClear = false
    }
    function watchBridge() {
        if (busy || !connected || !bridgeReady || bridgeTxState < 2) return
        if (bridgeTxIsStage0) {
            confirming = false
            confirmClear = false
            watchingExisting = true
            var sending = bridgeTxState === 3
            clearBridgeState()
            phase = sending ? "stage0Wait" : "stage0Ready"
            deadline = Date.now() + 120000
            failed = false
            message = sending
                    ? "Watching Rev 3 write (" + stage0PagesSent + " / 108). Keep power on."
                    : "Rev 3 image armed. Enter recovery when the controller is ready."
            nextPoll = 0
            return
        }
        if (bridgeTxSlot < 0) return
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
        if (!connected || !bridgeReady) return
        var activeStage0 = phase === "stage0Ready"
        if (!activeStage0 && (busy || bridgeTxState < 2)) return
        if (!confirmClear) {
            confirmClear = true
            message = !activeStage0 && bridgeTxState === 3
                    ? "Write is in progress. Clearing stops the bridge and could interrupt an active transfer; keep power on."
                    : "Clearing stops the bridge and could interrupt an active transfer; keep power on."
            failed = true
            return
        }
        var useStage0Reset = activeStage0 || bridgeTxIsStage0
        confirmClear = false
        phase = "reset"
        failed = false
        deadline = Date.now() + 5000
        message = "Clearing the bridge…"
        send([useStage0Reset ? cmd.stage0Reset : cmd.reset])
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
        seenFrames = 0
        clearAppId()
        clearTraffic()
        linkState = "Waiting for bridge"
    }
    function send(bytes) {
        pending = bytes[0]
        sentAt = Date.now()
        commands.sendCustomAppData(new Uint8Array(bytes).buffer)
    }
    function recordCommit(slot, confirmedVersion, markImage) {
        lastCommit = slotLabel(slot) + "  ·  v" + confirmedVersion
        if (markImage) writeConfirmed = true
        pendingTx = null
        watchingExisting = false
        seenFrames = 0
        clearTraffic()
        finish("", false)
    }
    function startUpload() {
        if (busy || !connected || !bridgeReady || !image || writeConfirmed || !confirming) return
        confirming = false
        if (imageKind === "stage0") {
            clearAppId()
            clearBridgeState()
            watchingExisting = false
            stage0State = 0
            stage0PagesSent = 0
            stage0RequestedPage = 255
            stage0ConfirmVersion = 0
            phase = "stage0Preflight"
            page = writes = 0
            failed = false
            message = "Checking the bridge…"
            deadline = Date.now() + 15000
            nextPoll = 0
            send([cmd.stage0Status])
            return
        }
        knownSlot = runningSlot
        knownVersion = runningVersion
        resetBootSlot()
        clearAppId()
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

    function sendStage0Page() {
        if (page >= 108) {
            var c32 = crc32(image)
            var c16 = crc(image, 0, image.length, 0)
            send([cmd.stage0Arm, c32 & 255, (c32 >>> 8) & 255,
                  (c32 >>> 16) & 255, (c32 >>> 24) & 255, c16 >> 8, c16 & 255])
            return
        }
        var packet = new Uint8Array(130)
        packet[0] = cmd.stage0Page
        packet[1] = page
        packet.set(image.subarray(page * 128, (page + 1) * 128), 2)
        send(packet)
    }

    function enterStage0Recovery() {
        if (!connected || phase !== "stage0Ready") return
        phase = "stage0Enter"
        send([cmd.stage0EnterOta])
    }
    property int stage0State: 0
    property int stage0PagesSent: 0
    property int stage0RequestedPage: 255
    property double stage0ConfirmVersion: 0

    // One outstanding exchange. Only the loader's fresh manifest request can
    // select the image. The bridge keeps an old request in OTA_STATUS.
    function tick(now) {
        if (!connected) return
        if (live && now - lastApp >= 1500) {
            live = false
            linkState = "Waiting for LCM"
        }
        if (runningSlot >= 0 && (!live || now - runningSeenAt >= 10000)) clearAppId()
        if (busy && now >= deadline) {
            if (phase === "probe") finish("No loader reply. Start in maintenance mode and retry.", true)
            else if (phase === "reset") finish("Bridge reset unconfirmed. Check the connection.", true)
            else if (phase === "bootSlot")
                finishBootSlot(bootSlotSeenApp ? "App ack timed out" : "No app traffic", true)
            else if (phase === "bootSlotVerify")
                finishBootSlot(
                    bootSlotVerifyNeedApp
                        ? "No app after restart"
                        : bootSlotVerifyIsSwitching
                            ? "Restarted, but running slot unverified"
                            : "Running slot unverified",
                    true,
                    bootSlotVerifyIsSwitching
                )
            else if (phase === "rebootNewest")
                finishBootSlot("No restart confirmed. Power-cycle board for newest.", true, true)
            else finish("Update unconfirmed. Keep power on and check the bridge.", true)
            return
        }
        if (pending) {
            if (now - sentAt >= 3000) {
                if (pending === cmd.appIdQuery || pending === cmd.appIdStatus) {
                    pending = 0
                    failAppIdUnsupported()
                    return
                }
                if (phase === "bootSlot" && pending === cmd.slotSet && !bootSlotPing) {
                    bootSlotPing = true
                    pending = 0
                    send([cmd.status])
                    return
                }
                resetLink()
                if (phase === "bootSlot" || phase === "bootSlotVerify" || phase === "rebootNewest")
                    finishBootSlot("No bridge reply", true)
                else finish(busy ? "No bridge reply. Keep power on." : "", true)
            }
            return
        }
        if (now < nextPoll) return
        nextPoll = now + (busy ? 200 : 750)
        if (phase === "stage0Wait" || phase === "stage0Ready") {
            nextPoll = now + 1000
            send([cmd.stage0Status])
        } else if (phase === "bootSlot") {
            if (bootSlotPing) send([cmd.status])
            else if (!bootSlotSeq) send([cmd.slotSet, bootSlotTarget])
            else send([cmd.slotStatus])
        } else if (phase === "bootSlotVerify") {
            if (bootSlotVerifyNeedApp) {
                send([cmd.status])
            } else if (!appIdSupported) {
                finishBootSlot("Switch unverified (update bridge)", true)
            } else if (!pollAppId(now, 2500, 500, function() {
                finishBootSlot(
                    bootSlotVerifyIsSwitching
                        ? "Restarted, but running slot unverified"
                        : "Running slot unverified",
                    true,
                    bootSlotVerifyIsSwitching
                )
            })) {
                send([cmd.status])
            }
        } else if (phase === "rebootNewest") {
            if (attempts < 3 && !bootSlotSeenLoader && now >= nextRebootAt && !appIdPolling) {
                // Wait past the loader's ~3 s bench poll window + app boot before retrying.
                nextRebootAt = now + 5500
                rebootNewestSent = true
                nextPoll = now + 500
                reboot()
            } else if ((rebootNewestSent && appIdSupported) && pollAppId(now, 1500, 500, null)) {
                return
            } else {
                send([cmd.status])
            }
        } else if (!busy && bridgeReady && appIdSupported) {
            // Refresh identified apps before expiry. Legacy apps get one probe.
            var wantQuery = live && !appIdPolling && (!appIdQueried
                    || (runningSlot >= 0 && now - runningSeenAt >= 7000))
            if (wantQuery) appIdQueried = true
            if ((wantQuery || appIdPolling) && pollAppId(now, 2000, 750, null)) return
            send([cmd.status])
        } else if (phase === "reset") {
            return
        } else {
            send([phase === "preflight" || (phase === "flash" && !checkAppForReboot) ? cmd.otaStatus : cmd.status])
        }
    }
    function reboot() {
        clearAppId()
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
        if (!bridgeReady) listeningSince = now
        bridgeReady = true
        if (phase === "bootSlot" && bootSlotPing) {
            finishBootSlot("Update bridge package", true)
            return
        }
        var n = u32(b, 10)
        var fresh = frames >= 0 && n > frames
        frames = n
        // CMD_STATUS contains only CRC-checked short frames.
        var f = b.subarray(15)
        var framed = f[0] === 2 && f[1] + 5 === f.length && f[f.length - 1] === 3
        var legacyLoader = framed && f.length === 16 && f[2] === 36 && f[3] === 245
                           && f[4] === 80 && f[5] === 86 && f[6] === 1
        var rev3Loader = framed && f.length === 16 && f[2] === 36 && f[3] === 245
                         && f[4] === 80 && f[5] === 86 && f[6] === 3
        var loader = legacyLoader || rev3Loader
        var app = framed && ((f.length === 6 && f[2] === 4)
                  || (f[2] === 36 && f[3] === 101 && f[4] === 24))
        // Ignore cached frames. Once we see fresh traffic, treat later
        // dropouts as link errors for the rest of this connection.
        if (fresh && (app || loader)) lcmSeen = true
        showInstallHint = !lcmSeen && now - listeningSince >= 3000
        if (fresh && app) {
            lastApp = now
            ++seenFrames
        }
        if (fresh && loader) clearAppId()
        live = app && lastApp > 0 && now - lastApp < 1500
        linkState = live ? "LCM connected" : loader && fresh ? "Loader ready" : "Waiting for LCM"
        if (phase === "bootSlotVerify" && fresh && app && bootSlotVerifyNeedApp) {
            bootSlotVerifyNeedApp = false
            nextPoll = 0
        } else if (phase === "rebootNewest" && fresh && loader) {
            bootSlotSeenLoader = true
        } else if (phase === "probe" && fresh) {
            if (rev3Loader) {
                finish("Rev 3 Stage 0 detected. Choose a Rev 3 .lcm file.", true)
                return
            }
            if (legacyLoader && f[7] < 2 && f[8] === 31) {
                var previous = u32(f, 9)
                var delta = (version - previous) >>> 0
                if (previous && (!delta || delta >= 0x80000000)) {
                    finish("Loader reports v" + previous + ". Choose a newer file.", true)
                    return
                }
                targetSlot = f[7]
                phase = "upload"
                deadline = now + 90000
                message = "Uploading v" + version + " for slot " + slotName(targetSlot)
                        + (previous ? "  ·  current v" + previous : "")
                send([cmd.otaBegin, targetSlot, version, version >>> 8, version >>> 16, version >>> 24])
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
            send([cmd.otaArm, sum >> 8, sum & 255])
            return
        }
        var packet = new Uint8Array(130)
        packet[0] = cmd.otaPage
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
                       ? slotLabel(b[2]) + " write is in progress (" + b[3] + " sent). Watch it finish or clear the bridge."
                       : slotLabel(b[2]) + " update is already armed. Watch it finish or clear the bridge.", true)
                return
            }
            clearBridgeState()
            if (state === 4 && pendingTx && b[2] === pendingTx.slot
                    && u32(b, 10) === pendingTx.version && b[3] >= 32) {
                targetSlot = pendingTx.slot
                writes = b[3]
                recordCommit(pendingTx.slot, pendingTx.version, true)
                return
            }
            if (state === 5 && pendingTx && b[2] === pendingTx.slot) {
                pendingTx = null
                finish("Previous " + slotLabel(b[2]) + " update failed. Check the board before retrying.", true)
                return
            }
            pendingTx = null
            if (knownSlot >= 0 && knownVersion > 0) {
                var delta = (version - knownVersion) >>> 0
                if (!delta || delta >= 0x80000000) {
                    finish("App reports v" + knownVersion + ". Choose a newer file.", true)
                    return
                }
                targetSlot = 1 - knownSlot
                phase = "upload"
                deadline = now + 90000
                message = "Uploading v" + version + " for " + slotLabel(targetSlot)
                        + "  ·  current v" + knownVersion
                send([cmd.otaBegin, targetSlot, version, version >>> 8, version >>> 16, version >>> 24])
                return
            }
            phase = "probe"
            frames = -1
            message = "Waiting for loader…"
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
            message = "Writing " + slotLabel(targetSlot) + ". Keep power on."
        }
        if (state === 4) {
            var confirmedVer = u32(b, 10)
            var expectedVer = watchingExisting ? confirmedVer
                            : pendingTx && pendingTx.slot === targetSlot ? pendingTx.version : version
            clearBridgeState()
            if (!confirmedVer || confirmedVer !== expectedVer || writes < 32) {
                pendingTx = null
                watchingExisting = false
                finish("Slot or version mismatch. Check the update.", true)
                return
            }
            recordCommit(targetSlot, confirmedVer, !watchingExisting)
        } else if (state === 2 && !writes && !watchingExisting && attempts < 6
                   && now - lastRebootAt >= 2500) {
            checkAppForReboot = true
        }
    }
    function bootSlotReply(b, now) {
        if (b[0] === 0x20) {
            if (b.length !== 3) {
                finishBootSlot("Unexpected bridge reply", true)
                return
            }
            if (b[1] === 0 && b[2] > 0) {
                bootSlotSeq = b[2]
                bootSlotNotice = "Waiting for app…"
                nextPoll = 0
            } else if (b[1] === 1) {
                finishBootSlot("Invalid slot", true)
            } else if (b[1] === 2) {
                finishBootSlot("Update in progress", true)
            } else {
                finishBootSlot("Bridge rejected request", true)
            }
            return
        }
        if (b.length !== 6 || b[1] > 5 || b[2] !== bootSlotTarget || b[3] !== bootSlotSeq) {
            finishBootSlot("Unexpected bridge status", true)
            return
        }
        var state = b[1]
        var slot = b[2]
        if (state === 1) {
            bootSlotNotice = "Waiting for app…"
        } else if (state === 2) {
            bootSlotSeenApp = true
            bootSlotNotice = "Switching to Slot " + slotName(slot) + "…"
        } else if (state === 3) {
            if ((b[4] !== 0 && b[4] !== 1) || !(b[5] & (1 << slot))) {
                finishBootSlot("Unexpected confirmation", true)
                return
            }
            var switching = b[4] === 0
            bootSlotValidMask = b[5]
            phase = "bootSlotVerify"
            bootSlotSeq = 0
            bootSlotSeenApp = false
            bootSlotVerifyIsSwitching = switching
            bootSlotVerifyNeedApp = switching
            clearAppId()
            if (switching) clearTraffic()
            deadline = now + (switching ? 12000 : 5000)
            bootSlotNotice = switching
                ? "Restarting into " + slotLabel(slot) + "…"
                : "Verifying " + slotLabel(slot) + "…"
            nextPoll = switching ? now + 500 : 0
        } else if (state === 4) {
            bootSlotValidMask = b[5]
            if (b[4] === 2) finishBootSlot(slotLabel(slot) + " invalid", true)
            else finishBootSlot("Slot change rejected", true)
        } else if (state === 5) {
            finishBootSlot("App does not support slot switch", true, true)
        }
    }
    function appIdReply(b, now) {
        var verifying = phase === "bootSlotVerify" || phase === "rebootNewest"
        if (busy && !verifying) return
        if (b[0] === cmd.appIdQuery) {
            if (b.length !== 2 || b[1] !== 0) {
                if (b.length !== 2 || b[1] > 2) failAppIdUnsupported()
                else appIdPolling = false
            } else {
                appIdPolling = true
                appIdPollUntil = now + (phase === "rebootNewest" ? 1500 : 2500)
                nextPoll = nextAppIdPoll = now + 250
            }
            return
        }
        if (b.length !== 8 || b[1] > 1) {
            clearAppId()
            return
        }
        if (b[1] === 0) {
            runningSlot = -1
            runningVersion = 0
            runningSeenAt = 0
            return
        }
        var ver = u32(b, 4)
        if (b[2] > 1 || b[3] === 0 || ver === 0) {
            clearAppId()
            return
        }
        if (phase === "rebootNewest") {
            // Do not flicker the pre-reboot slot back onto screen while waiting for restart.
            appIdPolling = false
            if (bootSlotPrevSlot < 0 || b[2] !== bootSlotPrevSlot || bootSlotSeenLoader) {
                appIdQueried = true
                runningSlot = b[2]
                runningVersion = ver
                runningSeenAt = now
                selectedSlot = runningSlot
                finishBootSlot("Running " + slotLabel(runningSlot), false, false)
            }
            return
        }
        appIdQueried = true
        runningSlot = b[2]
        runningVersion = ver
        runningSeenAt = now
        appIdPolling = false
        if (phase === "bootSlotVerify") {
            if (runningSlot === bootSlotTarget) {
                selectedSlot = runningSlot
                finishBootSlot(slotLabel(runningSlot) + " running", false, false)
            } else {
                selectedSlot = -1
                finishBootSlot("Switch failed: " + slotLabel(runningSlot) + " running", true)
            }
            return
        }
        if (selectedSlot >= 0) {
            bootSlotError = runningSlot !== selectedSlot
            bootSlotNotice = bootSlotError
                    ? "Slot " + slotName(selectedSlot) + " requested, " + slotName(runningSlot) + " running"
                    : ""
            selectedSlot = -1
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
        if (b[0] === cmd.stage0Status) {
            if (b.length !== 12) { finish("Unexpected Rev 3 status.", true); return }
            stage0State = b[1]
            stage0PagesSent = b[2]
            stage0RequestedPage = b[3]
            stage0ConfirmVersion = u32(b, 8)
            if (phase === "stage0Preflight") {
                if (stage0State === 2 || stage0State === 3) {
                    bridgeTxState = stage0State
                    bridgeTxSlot = 0
                    bridgeTxIsStage0 = true
                    confirmClear = false
                    finish(stage0State === 3
                           ? "Rev 3 write is in progress (" + stage0PagesSent + " / 108). Watch it finish or clear the bridge."
                           : "Rev 3 update is already armed. Watch it finish or clear the bridge.", true)
                    return
                }
                phase = "stage0Begin"
                page = writes = 0
                message = "Preparing Rev 3 single-slot upload…"
                deadline = now + 120000
                send([cmd.stage0Begin])
                return
            }
            var stage0Active = phase === "stage0Wait" || phase === "stage0Ready"
            if (stage0Active && stage0State === 4) {
                var expectedStage0Ver = watchingExisting ? stage0ConfirmVersion : version
                if (stage0ConfirmVersion > 0 && stage0ConfirmVersion === expectedStage0Ver && stage0PagesSent >= 108) {
                    if (!watchingExisting) writeConfirmed = true
                    lastCommit = "Rev 3 v" + stage0ConfirmVersion
                    watchingExisting = false
                    finish("Rev 3 image installed.", false)
                } else {
                    watchingExisting = false
                    finish("Rev 3 reported an incomplete or mismatched installation.", true)
                }
            } else if (stage0Active && stage0State === 3) {
                phase = "stage0Wait"
                confirmClear = false
                message = "Stage 0 is receiving pages (" + stage0PagesSent + " / 108). Keep power on."
            } else if (stage0Active && stage0State === 5) {
                watchingExisting = false
                finish("Rev 3 update failed. Check the board before retrying.", true)
            } else if (stage0Active && (stage0State === 0 || stage0State === 1)) {
                watchingExisting = false
                finish("Bridge reset before Rev 3 update completed. Retry.", true)
            } else if (phase === "stage0Wait" && stage0State === 2) {
                phase = "stage0Ready"
                message = "Rev 3 image armed. Enter recovery when the controller is ready."
            }
            return
        }
        if (b[0] === cmd.status) return statusReply(b, now)
        if (b[0] === cmd.otaStatus) return progressReply(b, now)
        if (b[0] === cmd.slotSet || b[0] === cmd.slotStatus) return bootSlotReply(b, now)
        if (b[0] === cmd.appIdQuery || b[0] === cmd.appIdStatus) return appIdReply(b, now)
        if (b[0] === cmd.slotCancel) return
        var expected = b[0] === cmd.sendRaw ? 10
                     : b[0] === cmd.otaPage || b[0] === cmd.stage0Page ? page : 0
        if (b.length !== 2 || b[1] !== expected) {
            if ((phase === "bootSlot" || phase === "rebootNewest") && b[0] === cmd.sendRaw) return
            if (b[0] === cmd.otaArm) pendingTx = null
            if (b[0] === cmd.stage0Begin && b[1] === 1) {
                bridgeTxState = 2
                bridgeTxSlot = 0
                bridgeTxIsStage0 = true
                confirmClear = false
                finish("Another update is already active on the bridge. Watch it finish or clear the bridge.", true)
                return
            }
            finish("Bridge rejected the request. Reconnect and retry.", true)
            return
        }
        if (b[0] === cmd.sendRaw) return
        if (b[0] === cmd.stage0Begin) {
            phase = "stage0Upload"
            page = 0
            sendStage0Page()
            return
        }
        if (b[0] === cmd.stage0Page) {
            ++page
            if (page % 9 === 0) message = "Uploading Rev 3 page " + page + " / 108"
            sendStage0Page()
            return
        }
        if (b[0] === cmd.stage0Arm) {
            phase = "stage0Wait"
            nextPoll = now
            send([cmd.stage0Status])
            return
        }
        if (b[0] === cmd.stage0EnterOta) {
            phase = "stage0Wait"
            message = "Recovery request queued. Waiting for Stage 0…"
            nextPoll = now + 1000
            return
        }
        if (b[0] === cmd.reset || b[0] === cmd.stage0Reset) {
            clearBridgeState()
            stage0State = 0
            stage0PagesSent = 0
            stage0RequestedPage = 255
            stage0ConfirmVersion = 0
            pendingTx = null
            watchingExisting = false
            finish("Bridge cleared.", false)
            return
        }
        if (b[0] === cmd.otaArm) {
            phase = "flash"
            message = "Waiting for " + slotLabel(targetSlot) + ". Keep power on."
            deadline = now + 30000
            lastRebootAt = now
            attempts = 0
            checkAppForReboot = false
            watchingExisting = false
            clearTraffic()
        } else {
            if (b[0] === cmd.otaPage) ++page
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
            root.lcmSeen = false
            root.resetLink()
            root.appIdSupported = true
            root.resetBootSlot()
            root.writeConfirmed = false
            root.lastCommit = ""
            root.pendingTx = null
            root.clearBridgeState()
            root.stage0State = 0
            root.stage0PagesSent = 0
            root.stage0RequestedPage = 255
            root.stage0ConfirmVersion = 0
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
    readonly property bool transferring: phase === "upload" || phase === "flash" || phase === "stage0Upload"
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
                            text: !root.bridgeReady ? "Connect to the LCM bridge"
                                  : root.seenFrames + (root.seenFrames === 1 ? " frame" : " frames")
                        }
                        Copy {
                            objectName: "runningAppIdentity"
                            Layout.fillWidth: true
                            opacity: root.runningSlot >= 0 && root.runningVersion > 0 ? 1 : 0
                            color: root.good
                            font.pixelSize: 12
                            font.weight: Font.DemiBold
                            text: root.runningSlot >= 0 && root.runningVersion > 0
                                  ? "Running v" + root.runningVersion + "  ·  " + root.slotLabel(root.runningSlot)
                                  : " "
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
                    readonly property real fraction: Math.min(1, (root.phase === "stage0Upload" ? root.page : root.phase === "upload" ? root.page : root.writes)/(root.phase === "stage0Upload" ? 108 : 32))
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
                        text: root.phase === "stage0Upload" ? root.page + " / 108" : root.phase === "upload" ? root.page + " / 32" : root.writes + " sent"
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
                    visible: root.phase === "stage0Ready"
                    Layout.fillWidth: true
                    spacing: 8
                    Action {
                        objectName: "enterStage0Recovery"
                        Layout.fillWidth: true
                        visible: !root.confirmClear
                        primary: true
                        text: "Enter recovery"
                        enabled: root.connected
                        onClicked: root.enterStage0Recovery()
                    }
                    Action {
                        objectName: "clearStage0Bridge"
                        Layout.fillWidth: root.confirmClear
                        text: root.confirmClear ? "Confirm clear" : "Clear bridge"
                        enabled: root.connected && root.bridgeReady
                        onClicked: root.clearBridge()
                    }
                    Action {
                        objectName: "cancelStage0Clear"
                        visible: root.confirmClear
                        text: "Cancel"
                        onClicked: {
                            root.confirmClear = false
                            root.message = "Rev 3 image armed. Enter recovery when the controller is ready."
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
                        text: root.confirming ? "Install v" + root.version : "Choose firmware"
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
                        Copy { Layout.fillWidth: true; text: "Next boot"; font.pixelSize: 16; font.weight: Font.DemiBold }
                        Copy {
                            Layout.fillWidth: true
                            color: root.bootSlotError ? root.warning : root.selectedSlot >= 0 && !root.busy ? root.good : root.secondary
                            font.pixelSize: 12
                            visible: !!root.bootSlotNotice
                            text: root.bootSlotNotice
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
                                    enabled: !root.busy && root.connected && root.bridgeReady && !root.confirming && !root.bootSlotInvalid(index)
                                    flat: !primary
                                    Accessible.checkable: true
                                    Accessible.checked: primary
                                    primary: (root.bootSlotConfirm >= 0 ? root.bootSlotConfirm
                                              : root.selectedSlot >= 0 ? root.selectedSlot
                                              : root.runningSlot) === index
                                    objectName: "bootSlot" + root.slotName(index)
                                    onClicked: root.selectSlot(index)
                                }
                            }
                        }
                    }
                }
                RowLayout {
                    objectName: "bootSlotConfirmRow"
                    visible: root.bootSlotConfirm >= 0 && !root.busy && !root.confirming
                    Layout.fillWidth: true
                    spacing: 8
                    Item { Layout.fillWidth: true }
                    Action {
                        objectName: "bootSlotCancel"
                        text: "Cancel"
                        flat: true
                        onClicked: root.cancelSlotConfirm()
                    }
                    Action {
                        objectName: "bootSlotConfirmButton"
                        text: "Switch"
                        primary: true
                        onClicked: root.confirmSlotChange()
                    }
                }
                RowLayout {
                    objectName: "bootSlotRebootRow"
                    visible: root.bootSlotOfferReboot && !root.busy && !root.confirming && root.connected && root.bridgeReady
                    Layout.fillWidth: true
                    spacing: 8
                    Copy {
                        Layout.fillWidth: true
                        font.pixelSize: 12
                        color: root.secondary
                        text: "Older app? Restart back to newest, or power-cycle."
                    }
                    Action {
                        objectName: "rebootNewestButton"
                        text: "Restart to newest"
                        onClicked: root.startRebootNewest()
                    }
                }
            }
        }
    }
}
