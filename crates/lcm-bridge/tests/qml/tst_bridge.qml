import QtQuick 2.15
import QtTest 1.2
import Vedder.vesc.vescinterface 1.0
import Vedder.vesc.utility 1.0

TestCase {
    name: "Bridge"
    width: 320
    height: 480
    when: windowShown
    property var ui
    readonly property var poll: [2, 1, 4, 0x40, 0x84, 3]
    function init() {
        VescIf.connected = true
        VescIf.sent = []
        var c = Qt.createComponent("../../package/ui.qml")
        compare(c.status, Component.Ready, c.errorString())
        ui = createTemporaryObject(c, this, {visible: false})
        verify(ui)
    }
    function reply(bytes) {
        VescIf.customAppDataReceived(new Uint8Array(bytes).buffer)
    }
    function request(cmd) {
        ui.tick(ui.nextPoll || Date.now())
        var packet = VescIf.sent.shift()
        verify(packet !== undefined, "No request in " + ui.phase)
        compare(packet[0], cmd)
        return packet
    }
    function status(n, frame) {
        return [1, 1, 0,0,0,0, 0,0,0,0, n,0,0,0, frame.length].concat(frame)
    }
    function hello(n, ageMs, kind, embPresent, embVer, otaState, settingsAck, settingsSeq, settingsPhase) {
        if (ageMs === undefined) ageMs = 40
        if (kind === undefined) kind = 1
        if (embPresent === undefined) embPresent = 0
        if (embVer === undefined) embVer = 0
        if (otaState === undefined) otaState = 0
        if (settingsAck === undefined) settingsAck = 0xff
        if (settingsSeq === undefined) settingsSeq = 0
        if (settingsPhase === undefined) settingsPhase = 0
        return [
            2, 1,
            n & 255, (n >> 8) & 255, (n >> 16) & 255, (n >> 24) & 255,
            ageMs & 255, (ageMs >> 8) & 255,
            kind, embPresent,
            embVer & 255, (embVer >> 8) & 255, (embVer >> 16) & 255, (embVer >> 24) & 255,
            otaState, settingsAck, settingsSeq, settingsPhase
        ]
    }
    function firmware(appVersion) {
        if (appVersion === undefined) appVersion = 19
        var file = new Uint8Array(14336)
        var view = new DataView(file.buffer)
        var base = 0x08000800
        file.set([80,86,65,80,80,48,48,52], 0)
        file.set([0xfe, 0xe7], 8)
        var manifest = 14208
        file.set([80,86,65,80,80,48,48,52], manifest)
        view.setUint32(manifest + 8, base, true)
        view.setUint32(manifest + 12, appVersion, true)
        view.setUint32(manifest + 16, 256, true)
        view.setUint32(manifest + 20, base + 9, true)
        var sum = ui.crc(file, manifest, manifest + 24, 0)
        sum = ui.crc(file, 0, manifest, sum)
        view.setUint16(14334, sum, false)
        return file
    }
    function choose(file) {
        Utility.contents = file.buffer
        ui.openImage("file:///tmp/test.lcm")
    }
    function test_firstInstallWarning() {
        visible = true
        ui.visible = true
        ui.nextPoll = Date.now() + 60000
        var warning = findChild(ui, "firstInstallWarning")
        var picker = findChild(ui, "chooseOrConfirm")
        verify(!warning.visible)
        function sample(time, frames, frame) {
            ui.statusReply(new Uint8Array(status(frames, frame)), time)
        }
        // A cached poll is not evidence of traffic on this connection.
        sample(1000, 42, poll)
        sample(3999, 42, poll)
        verify(!warning.visible)
        sample(4000, 42, poll)
        tryVerify(function() { return warning && warning.visible && warning.height > 0
            && picker.mapToItem(ui, 0, picker.height).y <= ui.height })
        verify(warning.mapToItem(ui, 0, warning.height).y <= picker.mapToItem(ui, 0, 0).y)
        choose(firmware())
        verify(warning.visible)
        sample(4750, 43, poll)
        verify(ui.live && !warning.visible)
        sample(9000, 43, poll)
        verify(!ui.live && !warning.visible)
        VescIf.connected = false
        VescIf.portConnectedChanged()
        verify(!warning.visible)
        VescIf.connected = true
        VescIf.portConnectedChanged()
        sample(10000, 0, [])
        verify(!warning.visible)
        sample(13000, 0, [])
        verify(warning.visible)
        sample(13750, 1, [2,11,36,245,80,86,3,0,111,6,0,0,0,0,0,3])
        verify(!warning.visible)
        compare(VescIf.sent.length, 0)
        visible = false
    }
    function test_firmwareUploadArmStatusAndEnter() {
        choose(firmware())
        compare(ui.version, 19)
        request(2)
        reply(hello(1))
        ui.confirming = true
        ui.startUpload()
        compare(Array.from(request(0x33)), [0x33])
        reply([0x33, 0, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0])
        compare(Array.from(request(0x30)), [0x30])
        reply([0x30, 0])
        for (var i = 0; i < 112; ++i) {
            var packet = request(0x31)
            compare(packet.length, 130)
            compare(packet[1], i)
            compare(packet.subarray(2), ui.image.subarray(i * 128, (i + 1) * 128))
            reply([0x31, i])
        }
        var arm = request(0x32)
        var c16 = ui.crc(ui.image, 0, ui.image.length, 0)
        compare(Array.from(arm), [0x32, (c16 >> 8) & 255, c16 & 255])
        reply([0x32, 0])
        compare(Array.from(request(0x33)), [0x33])
        reply([0x33, 2, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0])
        compare(Array.from(request(0x34)), [0x34])
        reply([0x34, 0])
        verify(ui.phase === "waiting")
        compare(Array.from(request(0x33)), [0x33])
        reply([0x33, 3, 12, 7, 5, 0, 0, 0, 0, 0, 0, 0])
        compare(ui.phase, "waiting")
        compare(Array.from(request(0x33)), [0x33])
        reply([0x33, 4, 112, 111, 5, 0, 0, 0, 19, 0, 0, 0])
        compare(ui.phase, "idle")
        verify(ui.writeConfirmed)
        compare(ui.lastCommit, "v19")
    }
    function slotBImage(blLen, entryOff) {
        var file = new Uint8Array(14336)
        file.fill(0xff)
        var view = new DataView(file.buffer)
        var base = 0x08000800
        var manifest = 14208
        var magic = "FWB2"
        for (var i = 0; i < 4; i++) file[i] = magic.charCodeAt(i)
        var entry = base + entryOff + 1
        view.setUint32(4, entry, true)
        view.setUint16(8, blLen, true)
        file[10] = 1
        file[11] = 16
        file[16] = 0xfe
        file[17] = 0xe7
        var h = 0x811c9dc5
        for (var j = 0; j < blLen; j++) {
            if (j === 12) j = 16
            if (j >= blLen) break
            h = Math.imul((h ^ file[j]) >>> 0, 0x01000193) >>> 0
        }
        view.setUint32(12, h, true)
        var m = "PVAPP004"
        for (var k = 0; k < 8; k++) file[manifest + k] = m.charCodeAt(k)
        view.setUint32(manifest + 8, base, true)
        view.setUint32(manifest + 12, 99, true)
        view.setUint32(manifest + 16, 32, true)
        view.setUint32(manifest + 20, entry, true)
        var sum = ui.crc(file, manifest, manifest + 24, 0)
        sum = ui.crc(file, 0, manifest, sum)
        view.setUint16(14334, sum, false)
        return file
    }
    function test_slotBEntryBoundedByBlLen() {
        choose(slotBImage(18, 18))
        compare(ui.image, null)
        verify(ui.fileError.indexOf("Invalid") >= 0)
        choose(slotBImage(18, 16))
        verify(ui.image !== null)
        compare(ui.version, 99)
    }
    function test_updatePhysicalRecoveryFromReadyAndErrors() {
        // Invalid image missing PVAPP004 body marker must be rejected.
        var bad = firmware()
        bad[0] = 0
        var sum = ui.crc(bad, 14208, 14232, 0)
        sum = ui.crc(bad, 0, 14208, sum)
        new DataView(bad.buffer).setUint16(14334, sum, false)
        choose(bad)
        compare(ui.image, null)
        verify(ui.fileError.indexOf(".lcm") >= 0)

        var loader = [2,11,36,245,80,86,3,0,111,1,0,0,0]
        var lcrc = ui.crc(loader, 2, loader.length, 0)
        loader = loader.concat([lcrc >> 8, lcrc & 255, 3])
        ui.statusReply(new Uint8Array(status(1, poll)), 1000)
        ui.statusReply(new Uint8Array(status(2, loader)), 1100)
        compare(ui.linkState,"Recovery mode")
        compare(VescIf.sent.length, 0)

        // Recovery may already be sending pages before the first status reply.
        choose(firmware())
        ui.confirming = true
        ui.startUpload()
        request(0x33); reply([0x33, 0, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0])
        request(0x30); reply([0x30, 0])
        for (var i = 0; i < 112; ++i) { request(0x31); reply([0x31, i]) }
        request(0x32); reply([0x32, 0])
        request(0x33); reply([0x33, 3, 42, 41, 1, 0, 0, 0, 0, 0, 0, 0])
        compare(ui.phase, "waiting")
        request(0x33); reply([0x33, 4, 112, 111, 1, 0, 0, 0, 19, 0, 0, 0])
        compare(ui.phase, "idle")
        verify(ui.writeConfirmed)
        compare(ui.lastCommit, "v19")

        // Done with < 112 pages must fail instead of claiming success.
        choose(firmware())
        ui.confirming = true
        ui.startUpload()
        request(0x33); reply([0x33, 0, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0])
        request(0x30); reply([0x30, 0])
        for (var j = 0; j < 112; ++j) { request(0x31); reply([0x31, j]) }
        request(0x32); reply([0x32, 0])
        request(0x33); reply([0x33, 2, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0])
        request(0x34); reply([0x34, 0])
        request(0x33); reply([0x33, 4, 5, 4, 1, 0, 0, 0, 19, 0, 0, 0])
        compare(ui.phase, "idle")
        verify(ui.failed)
        verify(!ui.writeConfirmed)

        // Error and unexpected idle status after a restart must fail cleanly.
        choose(firmware())
        ui.confirming = true
        ui.startUpload()
        request(0x33); reply([0x33, 0, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0])
        request(0x30); reply([0x30, 0])
        for (var k = 0; k < 112; ++k) { request(0x31); reply([0x31, k]) }
        request(0x32); reply([0x32, 0])
        request(0x33); reply([0x33, 2, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0])
        request(0x34); reply([0x34, 0])
        request(0x33); reply([0x33, 5, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0])
        compare(ui.phase, "idle")
        verify(ui.failed)

        choose(firmware())
        ui.confirming = true
        ui.startUpload()
        request(0x33); reply([0x33, 0, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0])
        request(0x30); reply([0x30, 0])
        for (var m = 0; m < 112; ++m) { request(0x31); reply([0x31, m]) }
        request(0x32); reply([0x32, 0])
        request(0x33); reply([0x33, 2, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0])
        request(0x34); reply([0x34, 0])
        request(0x33); reply([0x33, 0, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0])
        compare(ui.phase, "idle")
        verify(ui.failed)
    }
    function test_updatePreflightWatchAndClearArmedSession() {
        choose(firmware())
        request(2)
        reply(hello(1))
        // Preflight detects an already-armed session: blocks clobber and offers Watch / Clear.
        ui.confirming = true
        ui.startUpload()
        compare(Array.from(request(0x33)), [0x33])
        reply([0x33, 2, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0])
        compare(ui.phase, "idle")
        verify(ui.failed)
        compare(ui.bridgeTxState, 2)
        // Two-click confirmed Clear sends CMD_UPDATE_RESET (0x35).
        ui.clearBridge()
        verify(ui.confirmClear)
        compare(VescIf.sent.length, 0)
        ui.clearBridge()
        compare(Array.from(request(0x35)), [0x35])
        reply([0x35, 0])
        compare(ui.bridgeTxState, 0)
        verify(!ui.failed)

        // Preflight detects an actively Sending session: Watch follows it to Done.
        ui.confirming = true
        ui.startUpload()
        request(0x33)
        reply([0x33, 3, 55, 54, 1, 0, 0, 0, 0, 0, 0, 0])
        compare(ui.bridgeTxState, 3)
        ui.watchBridge()
        compare(ui.phase, "waiting")
        verify(ui.watchingExisting)
        request(0x33)
        reply([0x33, 4, 112, 111, 1, 0, 0, 0, 21, 0, 0, 0])
        compare(ui.phase, "idle")
        compare(ui.lastCommit, "v21")
        verify(!ui.writeConfirmed)
    }
    function test_confirmAndCancel() {
        choose(firmware())
        request(2)
        reply(hello(1))
        ui.startUpload()
        verify(!ui.busy)
        var review = findChild(ui, "installOrCancel")
        verify(review.enabled)
        review.clicked()
        verify(ui.confirming && !ui.busy)
        review.clicked()
        verify(!ui.confirming && !ui.busy)
        compare(VescIf.sent.length, 0)
        review.clicked()
        findChild(ui, "chooseOrConfirm").clicked()
        compare(ui.phase, "preflight")
    }
    function test_compactControls() {
        visible = true
        ui.visible = true
        ui.nextPoll = Date.now() + 60000
        ui.bridgeReady = true
        choose(firmware())
        var review = findChild(ui, "installOrCancel")
        var confirm = findChild(ui, "chooseOrConfirm")
        tryVerify(function() { return review.visible && review.width > 0
            && review.mapToItem(ui, 0, review.height).y <= ui.height })
        mouseClick(review)
        tryVerify(function() { return ui.confirming && confirm.visible && confirm.width > 0 })
        verify(confirm.mapToItem(ui, 0, 0).y + confirm.height <= ui.height)
        mouseClick(review)
        verify(!ui.confirming)
        compare(VescIf.sent.length, 0)
        visible = false
    }
    function test_rejectCorruptionAndFactory() {
        compare(ui.crc([49,50,51,52,53,54,55,56,57], 0, 9, 0), 0x31c3)
        var file = firmware()
        choose(file)
        compare(ui.version, 19)
        file[4300] ^= 1
        choose(file)
        compare(ui.image, null)
        choose(new Uint8Array(8192))
        compare(ui.image, null)
        choose(new Uint8Array(16384))
        compare(ui.image, null)
        compare(VescIf.sent.length, 0)
    }

    function test_pageAckMismatch() {
        choose(firmware())
        request(2); reply(hello(1))
        ui.confirming = true
        ui.startUpload()
        request(0x33); reply([0x33, 0, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0])
        request(0x30); reply([0x30, 0])
        request(0x31); reply([0x31, 1])
        verify(ui.failed && !ui.busy && !ui.writeConfirmed)
        compare(VescIf.sent.length, 0)
    }
    function test_disconnectDuringUpload() {
        choose(firmware())
        request(2); reply(hello(1))
        ui.confirming = true
        ui.startUpload()
        request(0x33)
        VescIf.connected = false
        VescIf.portConnectedChanged()
        reply([0x33, 0, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0])
        verify(!ui.bridgeReady && !ui.busy && !ui.writeConfirmed)
        compare(VescIf.sent.length, 0)
    }
    function test_watchRejectsWrongVersion() {
        ui.phase = "waiting"
        ui.deadline = Date.now() + 5000
        ui.version = 19
        request(0x33)
        reply([0x33, 4, 112, 111, 1, 0, 0, 0, 18, 0, 0, 0])
        verify(ui.failed && !ui.writeConfirmed)
    }

    function test_fileAcceptedDuringSettingsRead() {
        visible = ui.visible = true
        compare(Array.from(request(2)), [2, 1])
        reply(hello(1, 40, 1, 1, 2, 0, 0, 1, 1))
        // The native dialog can return after a settings request has started.
        var file = firmware(19)
        choose(file)
        verify(!ui.useEmbedded && ui.settingsBusy)
        compare(ui.image, file)
        compare(ui.version, 19)
        var review = findChild(ui, "installOrCancel")
        verify(!review.enabled)
        request(0x42); reply(settingsPollReply(5, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 70))
        ui.nextPoll = Date.now() + 2000
        var confirm = findChild(ui, "chooseOrConfirm")
        tryVerify(function() { return review.enabled && review.width > 0 })
        mouseClick(review)
        tryVerify(function() { return confirm.visible && confirm.width > 0 && review.x >= confirm.width })
        mouseClick(confirm)
        request(0x33); reply([0x33, 0, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0])
        request(0x30); reply([0x30, 0])
        compare(request(0x31).subarray(2), file.subarray(0, 128))
        visible = false
    }

    function stageBundledUpdate() {
        request(2); reply(hello(1, 40, 1, 1, 2))
        findChild(ui, "installOrCancel").clicked()
        findChild(ui, "chooseOrConfirm").clicked()
        request(0x33); reply([0x33, 0, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0])
        compare(Array.from(request(0x36)), [0x36, 1])
        reply([0x36, 0])
    }
    function test_restartRetriesStopAtFirstPage() {
        stageBundledUpdate()
        verify(ui.deadline - Date.now() > 40000)
        var armed = [0x33, 2, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0]
        request(0x33); reply(armed)
        request(0x34); reply([0x34, 0])
        request(0x33); reply(armed)
        compare(VescIf.sent.length, 0)
        ui.retryAfter = Date.now()
        request(0x33); reply(armed)
        request(0x34); reply([0x34, 0])
        request(0x33); reply([0x33, 3, 1, 111, 1, 0, 0, 0, 0, 0, 0, 0])
        ui.retryAfter = Date.now()
        request(0x33); reply([0x33, 4, 112, 110, 1, 0, 0, 0, 2, 0, 0, 0])
        verify(ui.writeConfirmed)
        compare(VescIf.sent.length, 0)
    }
    function test_missedRestartOffersManualRecovery() {
        stageBundledUpdate()
        var header = findChild(ui, "headerStatus")
        compare(header.text, "Updating LCM")
        var armed = [0x33, 2, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0]
        for (var i = 0; i < 6; ++i) {
            ui.retryAfter = Date.now()
            request(0x33); reply(armed)
            request(0x34); reply([0x34, 0])
            // Fast 150 ms status polling tracks bootloader progress without waiting 1 s.
            verify(ui.nextPoll - Date.now() <= 250)
            compare(header.text, "Updating LCM")
        }
        ui.retryAfter = Date.now()
        request(0x33); reply(armed)
        compare(ui.phase, "ready")
        request(0x33); reply(armed)
        compare(VescIf.sent.length, 0)

        // Manual Restart LCM retries up to maxRestarts times instead of a single attempt.
        ui.enterRecovery()
        request(0x34); reply([0x34, 0])
        compare(ui.restartsLeft, ui.maxRestarts - 1)
        ui.retryAfter = Date.now()
        request(0x33); reply(armed)
        request(0x34); reply([0x34, 0])
        compare(ui.restartsLeft, ui.maxRestarts - 2)
        request(0x33); reply([0x33, 3, 7, 5, 1, 0, 0, 0, 0, 0, 0, 0])
        request(0x33); reply([0x33, 4, 112, 110, 1, 0, 0, 0, 2, 0, 0, 0])
        verify(ui.writeConfirmed)
    }
    function test_watchNeverRestartsAnExistingSession() {
        ui.bridgeReady = true
        ui.bridgeTxState = 2
        ui.watchBridge()
        request(0x33); reply([0x33, 2, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0])
        compare(ui.phase, "ready")
        compare(VescIf.sent.length, 0)
    }

    function test_staleArmAckCannotStartAnInstall() {
        request(2); reply(hello(1))
        ui.pending = 0x36
        ui.sentAt = Date.now()
        reply([0x36, 0])
        verify(!ui.busy && !ui.writeConfirmed)
        compare(VescIf.sent.length, 0)
    }

    function test_filePreventsAnAutomaticReadBeforeInstall() {
        choose(firmware(19))
        compare(Array.from(request(2)), [2])
        reply(hello(1, 40, 1, 1, 2))
        verify(!ui.settingsBusy && !ui.useEmbedded)
        compare(ui.version, 19)
    }

    function test_bundledFirmwareArmAndInstall() {
        request(2)
        reply(hello(1, 40, 1, 1, 1))
        verify(ui.useEmbedded)
        compare(ui.version, 1)
        ui.confirming = true
        ui.startUpload()
        compare(Array.from(request(0x33)), [0x33])
        reply([0x33, 0, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0])
        compare(Array.from(request(0x36)), [0x36, 1])
        reply([0x36, 0])
        compare(Array.from(request(0x33)), [0x33])
        reply([0x33, 2, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0])
        compare(Array.from(request(0x34)), [0x34])
        reply([0x34, 0])
        compare(Array.from(request(0x33)), [0x33])
        reply([0x33, 4, 112, 111, 1, 0, 0, 0, 1, 0, 0, 0])
        compare(ui.phase, "idle")
        verify(ui.writeConfirmed)
        compare(ui.lastCommit, "v1")
    }

    function test_timeoutAndInvalidStatus() {
        choose(firmware())
        request(2); reply(hello(1))
        ui.confirming = true
        ui.startUpload()
        request(0x33)
        reply([0x33, 6, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0])
        verify(ui.failed && !ui.busy)
        compare(VescIf.sent.length, 0)
        ui.confirming = true
        ui.startUpload()
        request(0x33)
        ui.tick(ui.sentAt + 3000)
        verify(ui.failed && !ui.busy && !ui.bridgeReady)
    }

    function test_trailRideAnimationLifecycle() {
        visible = true
        ui.visible = true
        ui.nextPoll = Date.now() + 60000
        var hero = findChild(ui, "trailHero")
        verify(hero)
        verify(!hero.rideLoaded && !hero.rideRunning)

        // Entering active LCM flash loads and runs the night-ride scene.
        ui.deadline = Date.now() + 60000
        ui.phase = "waiting"
        ui.updateState = 3
        ui.pagesSent = 0
        tryVerify(function() { return hero.rideLoaded && hero.rideRunning })
        ui.pagesSent = 54
        wait(60)
        verify(hero.rideLoaded && hero.rideRunning)

        // Match receive()'s exact assignment order: updateState=4 before pagesSent=112 & writeConfirmed=true.
        ui.updateState = 4
        ui.pagesSent = 112
        ui.writeConfirmed = true
        ui.phase = "idle"
        verify(hero.rideLoaded && hero.finishMode)

        // Starting fresh / disconnecting unloads ride layers back to static sunset.
        VescIf.connected = false
        VescIf.portConnectedChanged()
        verify(!hero.rideLoaded && !hero.rideRunning && !hero.finishMode)
        visible = false
    }

    function settingsPollReply(phase, seq, op, hasSnap, st, guard, pref, preset, hlPct, idleFx, rideFx, duty, hue) {
        return [0x42, phase, seq, op, hasSnap, st, guard, pref, preset, hlPct, idleFx, rideFx, duty, hue || 0]
    }

    function test_directSettingsReadEditAndSafety() {
        visible = true
        ui.visible = true
        request(2)
        reply(hello(1, 40, 0))

        var lights = findChild(ui, "toggleLights")
        var sound = findChild(ui, "toggleSound")
        var banner = findChild(ui, "settingsBanner")

        // Before reading board state, edits are disabled.
        verify(!ui.settingsLoaded)
        verify(!lights.enabled && !sound.enabled)
        verify(!findChild(ui, "settingsControls").visible)

        // Read actual state from board.
        ui.settingsRead()
        compare(Array.from(request(0x40)), [0x40])
        reply([0x40, 0, 1])
        verify(ui.settingsBusy)
        // WaitingReply keeps polling until Done.
        compare(Array.from(request(0x42)), [0x42])
        reply(settingsPollReply(2, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 70))
        verify(ui.settingsBusy)
        // Stale seq must be ignored.
        compare(Array.from(request(0x42)), [0x42])
        reply(settingsPollReply(3, 9, 0, 1, 0, 0x87, 0x1f, 3, 15, 1, 1, 95))
        verify(ui.settingsBusy && !ui.settingsLoaded)
        // Matching seq loads actual snapshot (defaults: Full 100%, Idle Battery / Ride Rainbow, 70%, Idle On).
        compare(Array.from(request(0x42)), [0x42])
        reply(settingsPollReply(3, 1, 0, 1, 0, 0x87, 0x1f, 0, 100, 2, 5, 70))
        verify(!ui.settingsBusy && ui.settingsLoaded && ui.settingsCanWrite)
        verify(lights.enabled && sound.enabled)
        compare(ui.settingsPreset, 0)
        compare(ui.settingsIdleEffect, 2)
        compare(ui.settingsRideEffect, 5)
        compare(ui.settingsDutyPct, 70)
        verify(ui.settingsIdleOn)

        // The 40% button sends wire preset 2.
        var medium = findChild(ui, "brightnessChoice2")
        verify(medium.enabled)
        medium.clicked()
        compare(Array.from(request(0x41)), [0x41, 1, 2])
        reply([0x41, 0, 2])
        compare(Array.from(request(0x42)), [0x42])
        reply(settingsPollReply(3, 2, 1, 1, 0, 0x87, 0x1f, 2, 40, 2, 5, 70))
        compare(ui.settingsPreset, 2)
        compare(ui.settingsHeadlightPct, 40)
        compare(ui.settingsMessage, "Saved")

        // Retired legacy effect IDs are hidden when not active on the board.
        var effectsPopup = findChild(ui, "effects")
        findChild(ui, "barEffect").clicked()
        tryVerify(function() { return effectsPopup.opened })
        var grid = effectsPopup.contentItem
        for (var retired of [3, 5, 8, 11, 14, 15, 18, 19]) {
            verify(!findChild(grid, "effectChoice" + retired), "retired id " + retired + " should be hidden")
        }

        // Tapping an effect sends a transient preview; closing without Apply clears it.
        findChild(grid, "effectChoice4").clicked()
        compare(ui.settingsDraftEffect, 4)
        compare(Array.from(request(0x41)), [0x41, 2, 0x84])
        reply([0x41, 0, 3])
        compare(Array.from(request(0x42)), [0x42])
        reply(settingsPollReply(3, 3, 2, 1, 0, 0x87, 0x1f, 2, 40, 2, 5, 70, 0))
        compare(ui.settingsMessage, "Saved")
        effectsPopup.close()
        tryVerify(function() { return !effectsPopup.opened })
        compare(Array.from(request(0x41)), [0x41, 2, 0xff])
        reply([0x41, 0, 4])
        compare(Array.from(request(0x42)), [0x42])
        reply(settingsPollReply(3, 4, 2, 1, 0, 0x87, 0x1f, 2, 40, 2, 5, 70, 0))

        // Apply while a preview is still in flight queues commit without sending 0xff.
        findChild(ui, "barEffect").clicked()
        tryVerify(function() { return effectsPopup.opened })
        findChild(grid, "effectChoice21").clicked()
        compare(Array.from(request(0x41)), [0x41, 2, 0x80 | 21])
        var applyEffectBtn = findChild(grid, "applyEffect")
        verify(applyEffectBtn.enabled)
        applyEffectBtn.clicked()
        tryVerify(function() { return !effectsPopup.opened })
        reply([0x41, 0, 5])
        compare(Array.from(request(0x42)), [0x42])
        reply(settingsPollReply(3, 5, 2, 1, 0, 0x87, 0x1f, 2, 40, 2, 5, 70, 0))
        compare(Array.from(request(0x41)), [0x41, 2, 21])
        reply([0x41, 0, 6])
        compare(Array.from(request(0x42)), [0x42])
        reply(settingsPollReply(3, 6, 2, 1, 0, 0x87, 0x1f, 2, 40, 21, 21, 70, 0))
        compare(ui.settingsIdleEffect, 21)
        compare(ui.settingsRideEffect, 21)

        // Personal color picker previews live, clears on Cancel, and queues Apply.
        var colorPopup = findChild(ui, "personalColorPopup")
        findChild(ui, "personalColor").clicked()
        tryVerify(function() { return colorPopup.opened })
        var colorContent = colorPopup.contentItem
        findChild(colorContent, "hueSwatch128").clicked()
        compare(Array.from(request(0x41)), [0x41, 8, 128])
        reply([0x41, 0, 7])
        compare(Array.from(request(0x42)), [0x42])
        reply(settingsPollReply(3, 7, 8, 1, 0, 0x87, 0x1f, 2, 40, 21, 21, 70, 0))
        colorPopup.close()
        tryVerify(function() { return !colorPopup.opened })
        compare(Array.from(request(0x41)), [0x41, 2, 0xff])
        reply([0x41, 0, 8])
        compare(Array.from(request(0x42)), [0x42])
        reply(settingsPollReply(3, 8, 2, 1, 0, 0x87, 0x1f, 2, 40, 21, 21, 70, 0))

        findChild(ui, "personalColor").clicked()
        tryVerify(function() { return colorPopup.opened })
        findChild(colorContent, "hueSwatch85").clicked()
        compare(Array.from(request(0x41)), [0x41, 8, 85])
        var applyColorBtn = findChild(colorContent, "applyColor")
        verify(applyColorBtn.enabled)
        applyColorBtn.clicked()
        tryVerify(function() { return !colorPopup.opened })
        reply([0x41, 0, 9])
        compare(Array.from(request(0x42)), [0x42])
        reply(settingsPollReply(3, 9, 8, 1, 0, 0x87, 0x1f, 2, 40, 21, 21, 70, 0))
        compare(Array.from(request(0x41)), [0x41, 7, 85])
        reply([0x41, 0, 10])
        compare(Array.from(request(0x42)), [0x42])
        reply(settingsPollReply(3, 10, 7, 1, 0, 0x87, 0x1f, 2, 40, 21, 21, 70, 85))
        compare(ui.settingsPersonalHue, 85)

        // Matching sPhase 3 poll refreshes live state, and stale "Saved" hides when !live.
        findChild(ui, "dutyChoice90").clicked()
        compare(Array.from(request(0x41)), [0x41, 3, 90])
        reply([0x41, 0, 11])
        compare(Array.from(request(0x42)), [0x42])
        ui.live = false
        ui.lastApp = 1000
        reply(settingsPollReply(3, 11, 3, 1, 0, 0x87, 0x1f, 2, 40, 21, 21, 90, 85))
        compare(ui.settingsDutyPct, 90)
        verify(ui.live)
        var headerStatus = findChild(ui, "settingsHeaderStatus")
        compare(headerStatus.text, "Saved")
        ui.live = false
        compare(headerStatus.text, "")
        ui.live = true

        findChild(ui, "toggleIdle").clicked()
        compare(Array.from(request(0x41)), [0x41, 4, 0])
        reply([0x41, 0, 12])
        compare(Array.from(request(0x42)), [0x42])
        reply(settingsPollReply(3, 12, 4, 1, 0, 0x87, 0x0f, 2, 40, 21, 21, 90, 85))
        verify(!ui.settingsIdleOn)

        // SaveFailed must NOT claim saved and must display actual board values.
        lights.clicked()
        compare(Array.from(request(0x41)), [0x41, 5, 0])
        reply([0x41, 0, 13])
        compare(Array.from(request(0x42)), [0x42])
        reply(settingsPollReply(3, 13, 5, 1, 8, 0x07, 0x0f, 2, 40, 21, 21, 90, 85))
        verify(ui.settingsFailed)
        verify(banner.text.indexOf("survive a restart") >= 0)
        verify(ui.settingsHeadlightsOn)

        // Read-only state (moving) AND !prefsSaved combines both messages.
        ui.settingsRead()
        request(0x40); reply([0x40, 0, 14])
        request(0x42); reply(settingsPollReply(3, 14, 0, 1, 0, 0x02, 0x0f, 2, 40, 3, 3, 90, 85))
        verify(!ui.settingsCanWrite && !lights.enabled && !sound.enabled)
        verify(banner.text.indexOf("moving") >= 0)
        verify(banner.text.indexOf("Changes may be lost on restart.") >= 0)

        // A retired ID currently active on the board remains visible in the picker.
        findChild(ui, "barEffect").clicked()
        tryVerify(function() { return effectsPopup.opened })
        verify(findChild(grid, "effectChoice3"))
        effectsPopup.close()
        tryVerify(function() { return !effectsPopup.opened })

        // Preview InvalidValue degrades silently so Apply still works on older boards.
        ui.settingsRead()
        request(0x40); reply([0x40, 0, 15])
        request(0x42); reply(settingsPollReply(3, 15, 0, 1, 0, 0x87, 0x0f, 2, 40, 2, 5, 70, 0))
        findChild(ui, "barEffect").clicked()
        tryVerify(function() { return effectsPopup.opened })
        findChild(grid, "effectChoice4").clicked()
        compare(Array.from(request(0x41)), [0x41, 2, 0x84])
        reply([0x41, 0, 16])
        request(0x42); reply(settingsPollReply(3, 16, 2, 1, 7, 0x87, 0x0f, 2, 40, 2, 5, 70, 0))
        verify(ui.settingsPreviewUnsupported && !ui.settingsFailed && ui.settingsLoaded)
        applyEffectBtn.clicked()
        tryVerify(function() { return !effectsPopup.opened })
        compare(Array.from(request(0x41)), [0x41, 2, 4])
        reply([0x41, 0, 17])
        request(0x42); reply(settingsPollReply(3, 17, 2, 1, 0, 0x87, 0x0f, 2, 40, 4, 4, 70, 0))
        compare(ui.settingsIdleEffect, 4)

        // sPhase === 0 reports failure instead of silently returning to idle.
        ui.settingsRead()
        request(0x40); reply([0x40, 0, 18])
        request(0x42); reply(settingsPollReply(0, 18, 0, 0, 0, 0, 0, 0, 0, 0, 0, 70, 0))
        verify(ui.settingsFailed && banner.text.indexOf("interrupted") >= 0)

        // Invalid settingsPoll length clears settingsSeq.
        ui.settingsRead()
        request(0x40); reply([0x40, 0, 19])
        request(0x42); reply([0x42, 3, 19, 0, 1, 0, 0x87, 0x1f, 0, 100, 2, 5, 70])
        verify(ui.settingsFailed && ui.settingsSeq === 0)

        // ACK error 4 clears settingsLoaded.
        ui.settingsRead()
        request(0x40); reply([0x40, 0, 20])
        request(0x42); reply(settingsPollReply(3, 20, 0, 1, 0, 0x87, 0x1f, 0, 100, 2, 5, 70, 0))
        verify(ui.settingsLoaded)
        ui.settingsWrite(5, 0)
        request(0x41); reply([0x41, 4, 0])
        verify(!ui.settingsLoaded && ui.settingsFailed)

        // settingsDeadline timeout sends cmd.settingsCancel when !pending.
        ui.settingsRead()
        request(0x40); reply([0x40, 0, 21])
        compare(ui.pending, 0)
        ui.tick(ui.settingsDeadline)
        var cancelPkt = VescIf.sent.shift()
        verify(cancelPkt !== undefined)
        compare(Array.from(cancelPkt), [0x43])
        verify(ui.settingsTimedOut && ui.settingsFailed && !ui.settingsLoaded)
        reply([0x43])

        // Unsupported firmware disables edits with explicit upgrade message.
        ui.settingsRead()
        request(0x40); reply([0x40, 0, 22])
        request(0x42); reply(settingsPollReply(5, 22, 0, 0, 0, 0, 0, 0, 0, 0, 0, 70))
        verify(ui.settingsUnsupported && !ui.settingsEditable)
        verify(banner.text.indexOf("LCM v0.0.2") >= 0)
        verify(!findChild(ui, "settingsControls").visible)

        // Timeout reports error cleanly.
        ui.settingsRead()
        request(0x40); reply([0x40, 0, 23])
        request(0x42); reply(settingsPollReply(4, 23, 0, 1, 0, 0x82, 0x0f, 2, 40, 3, 3, 90))
        verify(ui.settingsTimedOut && ui.settingsFailed)
        verify(banner.text.indexOf("No settings reply") >= 0)

        // Disconnect clears all settings state.
        VescIf.connected = false
        VescIf.portConnectedChanged()
        verify(!ui.settingsLoaded && !ui.settingsUnsupported && !ui.settingsTimedOut && !ui.settingsBusy)
        visible = false
    }

    function test_settingsAndFirmwareAreMutuallyExclusive() {
        choose(firmware())
        request(2)
        reply(hello(1))
        ui.settingsRead()
        compare(Array.from(request(0x40)), [0x40])
        reply([0x40, 0, 1])
        verify(ui.settingsBusy)
        var install = findChild(ui, "installOrCancel")
        verify(!install.enabled)
        ui.confirming = true
        ui.startUpload()
        verify(!ui.busy)
        request(0x42)
        reply(settingsPollReply(3, 1, 0, 1, 0, 0x87, 0x1f, 0, 100, 2, 5, 70))
        verify(!ui.settingsBusy && install.enabled)
        visible = false
    }

    function test_automaticSettingsReadAndFirmwareOptions() {
        visible = true
        ui.visible = true
        compare(Array.from(request(2)), [2, 1])
        reply(hello(1, 40, 1, 1, 2, 0, 0, 1, 1))
        request(0x42); reply(settingsPollReply(5, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 70))
        verify(ui.settingsUnsupported)
        compare(Array.from(request(2)), [2])
        reply(hello(3))
        compare(Array.from(request(2)), [2])
        reply(hello(4))
        ui.nextPoll = Date.now() + 60000
        verify(!findChild(ui, "selectionStatus").visible)
        choose(firmware(19))
        var more = findChild(ui, "changeFirmware")
        tryVerify(function() { return more.visible && more.width >= 44 })
        mouseClick(more)
        var menu = findChild(ui, "firmwareMenu")
        tryVerify(function() { return menu.opened })
        verify(menu.x >= 8 && menu.x + menu.width <= ui.width - 8,
               "firmwareMenu x out of bounds: " + menu.x + " w=" + menu.width + " ui.w=" + ui.width)
        verify(menu.y >= 8 && menu.y + menu.height <= ui.height - 8,
               "firmwareMenu y out of bounds: " + menu.y + " h=" + menu.height + " ui.h=" + ui.height)
        verify(findChild(menu.contentItem, "chooseFile").visible)
        mouseClick(findChild(menu.contentItem, "restoreBundle"))
        verify(ui.useEmbedded && !ui.image && !ui.confirming)
        compare(ui.version, 2)
        compare(VescIf.sent.length, 0)
        visible = false
    }

    function test_singleScreen_data() {
        return [{tag: "compact", w: 320, h: 480},
                {tag: "phone", w: 390, h: 680},
                {tag: "large", w: 428, h: 762}]
    }
    function test_singleScreen(data) {
        width = data.w
        height = data.h
        visible = true
        ui.visible = true
        compare(Array.from(request(2)), [2, 1])
        reply(hello(1, 40, 1, 1, 2, 0, 0, 1, 1))
        request(0x42); reply(settingsPollReply(3, 1, 0, 1, 0, 0x87, 0x1f, 0, 100, 2, 5, 70))
        ui.nextPoll = Date.now() + 60000
        tryVerify(function() { return findChild(ui, "toggleIdle").height >= 44 })
        tryVerify(function() { return findChild(ui, "settingsControls").width > 0 })
        for (var name of ["installOrCancel", "changeFirmware", "toggleLights", "toggleSound",
                          "brightnessChoice0", "barEffect", "personalColor", "dutyChoice95", "toggleIdle"]) {
            var button = findChild(ui, name)
            var pos = button.mapToItem(ui, button.width, button.height)
            verify(button.visible && button.enabled && button.height >= 44, name)
            verify(pos.y <= ui.height && pos.x <= ui.width, name + " " + pos)
        }
        var effects = findChild(ui, "effects")
        findChild(ui, "barEffect").clicked()
        tryVerify(function() { return effects.opened })
        verify(effects.y >= 0 && effects.y + effects.height <= ui.height)
        verify(findChild(effects.contentItem, "effectChoice24").visible)
        for (var retired of [3, 5, 8, 11, 14, 15, 18, 19]) {
            verify(!findChild(effects.contentItem, "effectChoice" + retired), "retired id " + retired)
        }
        effects.close()
        var colorPopup = findChild(ui, "personalColorPopup")
        findChild(ui, "personalColor").clicked()
        tryVerify(function() { return colorPopup.opened })
        verify(colorPopup.y >= 0 && colorPopup.y + colorPopup.height <= ui.height)
        var applyColor = findChild(colorPopup.contentItem, "applyColor")
        verify(applyColor.visible && applyColor.height >= 44)
        colorPopup.close()
        var sound = findChild(ui, "toggleSound")
        var demoToggle = findChild(ui, "demoToggle")
        var top = sound.mapToItem(ui, 0, 0).y
        ui.nextPoll = 0
        sound.clicked()
        compare(Array.from(request(0x41)), [0x41, 6, 0])
        verify(!sound.enabled && sound.on)
        verify(demoToggle.visible && !demoToggle.enabled)
        waitForPolish(findChild(ui, "mainControls"))
        compare(sound.mapToItem(ui, 0, 0).y, top)
        reply([0x41, 0, 2])
        request(0x42); reply(settingsPollReply(3, 2, 6, 1, 0, 0x87, 0x1e, 0, 100, 2, 5, 70, 0))
        verify(!sound.on && sound.enabled && demoToggle.enabled)
        width = 320
        height = 480
        visible = false
    }

    function test_versionLabelFormatting() {
        compare(ui.formatVersion(1), "v1")
        compare(ui.formatVersion(2), "v0.0.2")
        compare(ui.formatVersion(19), "v19")

        var installBtn = findChild(ui, "installOrCancel")
        var confirmBtn = findChild(ui, "chooseOrConfirm")
        var statusLabel = findChild(ui, "selectionStatus")

        // Bundled firmware ID 2 renders as v0.0.2 across filename, buttons, and completion.
        request(2)
        reply(hello(1, 40, 1, 1, 2))
        verify(ui.useEmbedded)
        compare(ui.version, 2)
        compare(ui.filename, "Universal LCM v0.0.2 (bundled)")
        compare(installBtn.text, "Install v0.0.2")
        ui.confirming = true
        compare(confirmBtn.text, "Install v0.0.2")
        compare(statusLabel.text, "Press install one more time to continue. Do not power the board off during install.")
        ui.startUpload()
        compare(Array.from(request(0x33)), [0x33])
        reply([0x33, 0, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0])
        compare(Array.from(request(0x36)), [0x36, 1])
        reply([0x36, 0])
        compare(Array.from(request(0x33)), [0x33])
        reply([0x33, 2, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0])
        request(0x34); reply([0x34, 0])
        request(0x33); reply([0x33, 4, 112, 111, 1, 0, 0, 0, 2, 0, 0, 0])
        verify(ui.writeConfirmed)
        compare(ui.lastCommit, "v0.0.2")
        compare(statusLabel.text, "Installed v0.0.2")
        var installedStatus = findChild(ui, "installedStatus")
        var moreBtn = findChild(ui, "changeFirmware")
        visible = true
        ui.visible = true
        verify(!statusLabel.visible && installedStatus.visible)
        compare(installedStatus.text, "Installed v0.0.2")
        verify(installedStatus.parent === moreBtn.parent)
        visible = false

        // File-selected firmware ID 2 uses v0.0.2 and still enforces raw integer version checks.
        VescIf.connected = false; VescIf.portConnectedChanged()
        VescIf.connected = true; VescIf.portConnectedChanged()
        choose(firmware(2))
        compare(ui.version, 2)
        compare(installBtn.text, "Install v0.0.2")
        ui.bridgeReady = true
        ui.confirming = true
        compare(confirmBtn.text, "Install v0.0.2")
        compare(statusLabel.text, "Press install one more time to continue. Do not power the board off during install.")
        ui.confirming = false
        ui.phase = "waiting"
        ui.deadline = Date.now() + 5000
        request(0x33)
        reply([0x33, 4, 112, 111, 1, 0, 0, 0, 1, 0, 0, 0])
        verify(ui.failed && !ui.writeConfirmed)

        // Other IDs keep their existing formatting.
        choose(firmware(19))
        compare(ui.version, 19)
        compare(installBtn.text, "Install v19")
        ui.confirming = true
        compare(confirmBtn.text, "Install v19")
    }

    function test_demoModeOfflineSettingsAndExit() {
        visible = true
        ui.visible = true
        VescIf.connected = false
        VescIf.portConnectedChanged()

        var hero = findChild(ui, "trailHero")
        var header = findChild(ui, "headerStatus")
        var toggle = findChild(ui, "demoToggle")
        var badge = findChild(ui, "demoBadge")
        var settingsPanel = findChild(ui, "settingsPanel")
        var settingsControls = findChild(ui, "settingsControls")
        var settingsRefresh = findChild(ui, "settingsRefresh")
        var settingsBanner = findChild(ui, "settingsBanner")
        var settingsHeaderStatus = findChild(ui, "settingsHeaderStatus")

        verify(hero && header && toggle && badge && settingsPanel && settingsControls
               && settingsRefresh && settingsBanner && settingsHeaderStatus)
        verify(!findChild(ui, "demoPanel"))
        verify(!findChild(ui, "demoSlider"))
        tryVerify(function() { return toggle.visible && toggle.enabled && toggle.width > 0 })
        compare(toggle.text, "Demo")
        verify(toggle.mapToItem(ui, toggle.width, 0).x <= ui.width)
        verify(!badge.visible && !hero.rideLoaded && !hero.rideRunning)
        verify(!settingsControls.visible)

        // Enter demo mode while offline on a compact 320x480 screen.
        mouseClick(toggle)
        tryVerify(function() {
            return ui.demoMode && settingsPanel.visible && settingsControls.visible
                && settingsControls.width > 0 && settingsControls.height > 0
                && findChild(ui, "toggleIdle").height >= 44
                && findChild(ui, "brightnessChoice0").height >= 44
                && findChild(ui, "dutyChoice95").height >= 44
        })
        waitForPolish(findChild(ui, "mainControls"))
        compare(toggle.text, "Exit demo")
        compare(header.text, "Demo mode")
        verify(badge.visible && !hero.rideLoaded && !hero.rideRunning)
        verify(!settingsRefresh.visible)
        compare(settingsBanner.text, "")
        compare(settingsHeaderStatus.text, "")
        verify(toggle.mapToItem(ui, 0, toggle.height).y <= ui.height)
        for (var name of ["toggleLights", "toggleSound", "brightnessChoice0",
                          "barEffect", "personalColor", "dutyChoice95", "toggleIdle"]) {
            var btn = findChild(ui, name)
            var pos = btn.mapToItem(ui, btn.width, btn.height)
            verify(btn.visible && btn.enabled && btn.height >= 44, name)
            verify(pos.y <= ui.height && pos.x <= ui.width, name + " " + pos)
        }

        // Defaults in demo mode are isolated from real settings state.
        compare(ui.demoPrefFlags, 0x1f)
        compare(ui.demoPreset, 0)
        compare(ui.demoHeadlightPct, 100)
        compare(ui.demoIdleEffect, 2)
        compare(ui.demoRideEffect, 5)
        compare(ui.demoDutyPct, 80)
        compare(ui.demoPersonalHue, 0)
        verify(!ui.settingsLoaded)

        // Toggle Lights, Sound, and Idle shutoff locally.
        var lights = findChild(ui, "toggleLights")
        var sound = findChild(ui, "toggleSound")
        var idle = findChild(ui, "toggleIdle")
        verify(lights.on && sound.on && idle.on)
        lights.clicked()
        verify(!lights.on && !ui.settingsHeadlightsOn && !ui.settingsStatusLedsOn)
        sound.clicked()
        verify(!sound.on && !ui.settingsSoundOn)
        idle.clicked()
        verify(!idle.on && !ui.settingsIdleOn)
        lights.clicked()
        verify(lights.on && ui.settingsHeadlightsOn && ui.settingsStatusLedsOn)

        // Change Brightness and Duty alarm locally.
        findChild(ui, "brightnessChoice2").clicked()
        compare(ui.demoPreset, 2)
        compare(ui.demoHeadlightPct, 40)
        findChild(ui, "dutyChoice90").clicked()
        compare(ui.demoDutyPct, 90)
        verify(ui.settingsDutyAlertsOn)

        // Preview/clear op flags on op 2 are ignored in demo mode.
        ui.applyDemoSetting(2, 0x84)
        compare(ui.demoIdleEffect, 2)
        ui.applyDemoSetting(2, 0xff)
        compare(ui.demoIdleEffect, 2)

        // Open Bar effect popup: cancel leaves value unchanged; apply updates demo state.
        var effectsPopup = findChild(ui, "effects")
        var barBtn = findChild(ui, "barEffect")
        barBtn.clicked()
        tryVerify(function() { return effectsPopup.opened })
        verify(effectsPopup.y >= 0 && effectsPopup.y + effectsPopup.height <= ui.height)
        findChild(effectsPopup.contentItem, "effectChoice4").clicked()
        compare(ui.demoIdleEffect, 2)
        effectsPopup.close()
        tryVerify(function() { return !effectsPopup.opened })
        compare(ui.demoIdleEffect, 2)

        barBtn.clicked()
        tryVerify(function() { return effectsPopup.opened })
        findChild(effectsPopup.contentItem, "effectChoice4").clicked()
        findChild(effectsPopup.contentItem, "applyEffect").clicked()
        tryVerify(function() { return !effectsPopup.opened })
        compare(ui.demoIdleEffect, 4)
        compare(ui.demoRideEffect, 4)
        verify(ui.settingsStatusLedsOn)

        barBtn.clicked()
        tryVerify(function() { return effectsPopup.opened })
        findChild(effectsPopup.contentItem, "effectChoice0").clicked()
        findChild(effectsPopup.contentItem, "applyEffect").clicked()
        tryVerify(function() { return !effectsPopup.opened })
        compare(ui.demoIdleEffect, 0)
        compare(ui.demoRideEffect, 0)
        verify(!ui.settingsStatusLedsOn)

        // Open Personal color popup: cancel leaves hue unchanged; apply updates demo hue.
        var colorPopup = findChild(ui, "personalColorPopup")
        var colorBtn = findChild(ui, "personalColor")
        colorBtn.clicked()
        tryVerify(function() { return colorPopup.opened })
        verify(colorPopup.y >= 0 && colorPopup.y + colorPopup.height <= ui.height)
        findChild(colorPopup.contentItem, "hueSwatch128").clicked()
        compare(ui.demoPersonalHue, 0)
        colorPopup.close()
        tryVerify(function() { return !colorPopup.opened })
        compare(ui.demoPersonalHue, 0)

        colorBtn.clicked()
        tryVerify(function() { return colorPopup.opened })
        findChild(colorPopup.contentItem, "hueSwatch128").clicked()
        findChild(colorPopup.contentItem, "applyColor").clicked()
        tryVerify(function() { return !colorPopup.opened })
        compare(ui.demoPersonalHue, 128)
        compare(colorBtn.text, ui.hueLabel(128))

        // Manual tick while in demo sends zero commands and leaves real state untouched.
        ui.tick(Date.now())
        compare(VescIf.sent.length, 0)
        verify(!ui.settingsLoaded)
        compare(ui.settingsPrefFlags, 0)
        compare(ui.settingsPreset, 0)
        compare(ui.settingsHeadlightPct, 0)
        compare(ui.settingsIdleEffect, 0)
        compare(ui.settingsRideEffect, 0)
        compare(ui.settingsDutyPct, 70)
        compare(ui.settingsPersonalHue, 0)

        // Exit demo cleanly back to offline waiting state.
        mouseClick(toggle)
        tryVerify(function() { return !ui.demoMode && !settingsControls.visible })
        compare(toggle.text, "Demo")
        verify(!badge.visible && settingsRefresh.visible)
        verify(!hero.rideLoaded && !hero.rideRunning && !hero.finishMode)
        compare(VescIf.sent.length, 0)

        // Re-entering demo resets fake settings back to defaults.
        mouseClick(toggle)
        verify(ui.demoMode)
        compare(ui.demoPrefFlags, 0x1f)
        compare(ui.demoPreset, 0)
        compare(ui.demoHeadlightPct, 100)
        compare(ui.demoIdleEffect, 2)
        compare(ui.demoRideEffect, 5)
        compare(ui.demoDutyPct, 80)
        compare(ui.demoPersonalHue, 0)
        ui.exitDemo()
        compare(VescIf.sent.length, 0)
        visible = false
    }

    function test_demoModeIsolationAndGuards() {
        visible = true
        ui.visible = true
        ui.nextPoll = Date.now() + 60000
        ui.bridgeReady = true
        choose(firmware(2))
        var hero = findChild(ui, "trailHero")
        var toggle = findChild(ui, "demoToggle")
        var changeBtn = findChild(ui, "changeFirmware")
        var installBtn = findChild(ui, "installOrCancel")
        var confirmBtn = findChild(ui, "chooseOrConfirm")
        var originalImage = ui.image

        // Cannot enter demo while confirming, busy, or with an active bridge transfer.
        ui.confirming = true
        ui.enterDemo()
        verify(!ui.demoMode && !toggle.visible)
        ui.confirming = false

        ui.bridgeTxState = 2
        ui.enterDemo()
        verify(!ui.demoMode && !toggle.visible)
        ui.bridgeTxState = 0

        ui.phase = "waiting"
        ui.deadline = Date.now() + 5000
        ui.enterDemo()
        verify(!ui.demoMode && !toggle.visible)
        ui.phase = "idle"

        // Enter demo with a real firmware selected: selection stays untouched and real actions are blocked.
        ui.enterDemo()
        verify(ui.demoMode)
        verify(!changeBtn.visible && !installBtn.visible && !confirmBtn.visible)
        verify(!hero.rideLoaded && !hero.rideRunning)

        // Attempt to override selection or trigger hardware/update commands in demo.
        ui.openImage("file:///tmp/other.lcm")
        verify(ui.image === originalImage)
        compare(ui.filename, "test.lcm")
        compare(ui.version, 2)

        // In-flight idle poll reply received during demo clears pending without mutating selection.
        ui.pending = 0x36
        ui.sentAt = Date.now()
        reply([0x36, 1, 1, 0, 0, 0])
        compare(ui.pending, 0)
        verify(!ui.useEmbedded && ui.image === originalImage && ui.version === 2)

        ui.confirming = true
        ui.startUpload()
        compare(ui.phase, "idle")
        ui.confirming = false

        ui.bridgeTxState = 2
        ui.watchBridge()
        compare(ui.phase, "idle")
        ui.clearBridge()
        compare(ui.phase, "idle")
        ui.bridgeTxState = 0

        ui.enterRecovery()
        compare(ui.phase, "idle")
        ui.tick(Date.now())
        compare(VescIf.sent.length, 0)
        verify(!ui.writeConfirmed)
        compare(ui.pagesSent, 0)
        compare(ui.updateState, 0)

        // Exit demo: normal update UI and selection are preserved.
        ui.exitDemo()
        verify(!ui.demoMode && !hero.rideLoaded && !hero.finishMode)
        verify(ui.image === originalImage)
        compare(ui.filename, "test.lcm")
        compare(ui.version, 2)
        tryVerify(function() { return changeBtn.visible && installBtn.visible })
        compare(installBtn.text, "Install v0.0.2")

        // Entering and exiting demo after a completed real install preserves status.
        ui.writeConfirmed = true
        ui.lastCommit = "v0.0.2"
        ui.updateState = 4
        ui.pagesSent = 112
        ui.enterDemo()
        verify(ui.demoMode)
        ui.exitDemo()
        verify(ui.writeConfirmed)
        compare(ui.lastCommit, "v0.0.2")
        compare(VescIf.sent.length, 0)
        visible = false
    }
    function test_demoAndSettingsAreMutuallyExclusive() {
        visible = true
        ui.visible = true
        request(2)
        reply(hello(1))
        ui.settingsRead()
        request(0x40)
        ui.enterDemo()
        verify(!ui.demoMode)
        reply([0x40, 0, 1])
        request(0x42)
        reply(settingsPollReply(3, 1, 0, 1, 0, 0x87, 0x0e, 2, 40, 4, 4, 90, 85))
        verify(ui.settingsEditable)

        var settingsPanel = findChild(ui, "settingsPanel")
        var settingsControls = findChild(ui, "settingsControls")
        var settingsRefresh = findChild(ui, "settingsRefresh")
        var barBtn = findChild(ui, "barEffect")
        var colorBtn = findChild(ui, "personalColor")

        ui.enterDemo()
        verify(ui.demoMode && !ui.settingsEditable && ui.displaySettingsEditable)
        verify(settingsPanel.visible && settingsControls.visible && !settingsRefresh.visible)
        // Demo displays its own defaults instead of real settings.
        compare(ui.displayIdleEffect, 2)
        compare(ui.displayPersonalHue, 0)
        compare(ui.displayHeadlightPct, 100)
        compare(ui.displayDutyPct, 80)
        compare(barBtn.text, ui.effectName(2))
        compare(colorBtn.text, ui.hueLabel(0))

        // Mutating fake settings and blocking real reads/writes sends zero commands.
        ui.settingsRead()
        ui.settingsWrite(5, 0)
        ui.settingsWrite(6, 0)
        ui.settingsWrite(1, 3)
        ui.settingsWrite(3, 95)
        ui.settingsWrite(4, 0)
        ui.queueSettingsOp("applyEffect", 21)
        ui.queueSettingsOp("applyHue", 200)
        ui.tick(Date.now() + 10000)
        verify(!ui.settingsBusy)
        compare(VescIf.sent.length, 0)

        // Real settings values are untouched.
        compare(ui.settingsPrefFlags, 0x0e)
        compare(ui.settingsPreset, 2)
        compare(ui.settingsHeadlightPct, 40)
        compare(ui.settingsIdleEffect, 4)
        compare(ui.settingsRideEffect, 4)
        compare(ui.settingsDutyPct, 90)
        compare(ui.settingsPersonalHue, 85)

        // Exiting demo restores real settings display and draft state.
        ui.exitDemo()
        verify(settingsPanel.visible && settingsControls.visible && settingsRefresh.visible)
        compare(ui.displayIdleEffect, 4)
        compare(ui.displayPersonalHue, 85)
        compare(ui.displayHeadlightPct, 40)
        compare(ui.displayDutyPct, 90)
        compare(ui.settingsDraftEffect, 4)
        compare(ui.settingsDraftHue, 85)
        compare(barBtn.text, ui.effectName(4))
        compare(colorBtn.text, ui.hueLabel(85))
        compare(VescIf.sent.length, 0)
        visible = false
    }

    function test_backgroundStatusCannotSwallowSettingsClicksOrRestoreStaleValues() {
        choose(firmware())
        request(2)
        reply(hello(1))
        request(2)
        ui.settingsRead()
        verify(ui.settingsBusy)
        reply(hello(2))
        request(0x40)
        reply([0x40, 0, 1])
        request(0x42)
        reply(settingsPollReply(3, 1, 0, 1, 0, 0x87, 0x1f, 0, 100, 2, 5, 70))
        request(2)
        ui.settingsWrite(6, 0)
        verify(ui.settingsBusy)
        reply(hello(3))
        compare(Array.from(request(0x41)), [0x41, 6, 0])
        ui.tick(ui.sentAt + 3001)
        verify(!ui.settingsLoaded && !ui.settingsBusy)
        request(2)
        reply(hello(4))
        verify(!ui.settingsEditable)
    }

    function test_missingSnapshotAndStaleOperationNeverConfirmWrites() {
        request(2)
        reply(hello(1))
        ui.settingsRead()
        request(0x40)
        reply([0x40, 0, 1])
        request(0x42)
        reply(settingsPollReply(3, 1, 0, 1, 0, 0x87, 0x1f, 0, 100, 2, 5, 70))
        ui.settingsWrite(3, 80)
        request(0x41)
        reply([0x41, 0, 2])
        request(0x42)
        reply(settingsPollReply(3, 2, 0, 1, 0, 0x87, 0x1f, 0, 100, 2, 5, 70))
        verify(ui.settingsBusy)
        request(0x42)
        reply(settingsPollReply(3, 2, 3, 0, 0, 0x87, 0x1f, 0, 100, 2, 5, 70))
        verify(ui.settingsFailed && !ui.settingsLoaded && !ui.settingsEditable)
    }

    function test_firmwareButtonWaitingAndEmptyBundle() {
        visible = true
        ui.visible = true
        var more = findChild(ui, "changeFirmware")
        var chooseBtn = findChild(ui, "chooseOrConfirm")
        var installBtn = findChild(ui, "installOrCancel")
        verify(more.visible && more.enabled)
        verify(chooseBtn.visible && !chooseBtn.enabled)
        compare(chooseBtn.text, "Install")
        compare(chooseBtn.symbol, "upload")
        chooseBtn.clicked()
        compare(VescIf.sent.length, 0)

        request(2); reply(hello(1, 40, 1, 0, 0))
        verify(ui.embeddedChecked && ui.embeddedVersion === 0 && !ui.hasSelection)
        verify(more.visible && chooseBtn.visible && chooseBtn.enabled)
        compare(chooseBtn.text, "Choose firmware")
        compare(chooseBtn.symbol, "folder")

        // Confirmed bundled firmware replaces Choose firmware with Install v0.0.2.
        reply([0x36, 1, 2, 0, 0, 0]) // Ignored without pending; reset to test fresh bundle reply.
        VescIf.connected = false; VescIf.portConnectedChanged()
        VescIf.connected = true; VescIf.portConnectedChanged()
        request(2); reply(hello(1, 40, 1, 1, 2))
        verify(more.visible && installBtn.visible)
        compare(installBtn.text, "Install v0.0.2")
        verify(!chooseBtn.visible)
        visible = false
    }

    function test_settingsCancelAndAckInvalidValue() {
        visible = true
        ui.visible = true
        request(2); reply(hello(1))
        var refreshBtn = findChild(ui, "settingsRefresh")

        // Tapping Cancel while reading sends settingsCancel and clears pending.
        ui.settingsRead()
        request(0x40)
        verify(ui.settingsBusy)
        compare(refreshBtn.text, "Cancel")
        refreshBtn.clicked()
        var cancelPkt = VescIf.sent.shift()
        verify(cancelPkt !== undefined)
        compare(Array.from(cancelPkt), [0x43])
        verify(!ui.settingsBusy && ui.settingsFailed && !ui.settingsLoaded)
        compare(ui.pending, 0x43)
        reply([0x43])

        // settingsCancel() while polling also cancels cleanly.
        ui.settingsRead()
        request(0x40); reply([0x40, 0, 2])
        request(0x42)
        ui.settingsCancel()
        cancelPkt = VescIf.sent.shift()
        verify(cancelPkt !== undefined)
        compare(Array.from(cancelPkt), [0x43])
        verify(!ui.settingsBusy && ui.settingsFailed)
        reply([0x43])

        // ACK error 5 during preview marks settingsPreviewUnsupported without failing settings.
        ui.settingsRead()
        request(0x40); reply([0x40, 0, 3])
        request(0x42); reply(settingsPollReply(3, 3, 0, 1, 0, 0x87, 0x1f, 0, 100, 2, 5, 70, 0))
        verify(!ui.settingsPreviewUnsupported)
        ui.queueSettingsOp("previewEffect", 4)
        request(0x41); reply([0x41, 5, 0])
        verify(ui.settingsPreviewUnsupported && !ui.settingsFailed && ui.settingsLoaded)
        visible = false
    }

    function test_queuedApplyFailsWhenPreviewPollTurnsReadOnly() {
        visible = true
        ui.visible = true
        request(2); reply(hello(1))
        ui.settingsRead()
        request(0x40); reply([0x40, 0, 1])
        request(0x42); reply(settingsPollReply(3, 1, 0, 1, 0, 0x87, 0x1f, 0, 100, 2, 5, 70, 0))

        // Queued applyEffect while preview is in flight must report failure if guard turns read-only.
        ui.queueSettingsOp("previewEffect", 4)
        request(0x41); reply([0x41, 0, 2])
        request(0x42)
        ui.queueSettingsOp("applyEffect", 4)
        compare(ui.settingsPendingKind, "applyEffect")
        reply(settingsPollReply(3, 2, 2, 1, 0, 0x02, 0x1f, 0, 100, 2, 5, 70, 0))
        verify(!ui.settingsBusy && ui.settingsFailed)
        verify(ui.settingsMessage.indexOf("moving") >= 0)
        compare(ui.settingsPendingKind, "")
        verify(!ui.settingsPreviewActive)

        // Same for queued applyHue.
        ui.settingsRead()
        request(0x40); reply([0x40, 0, 3])
        request(0x42); reply(settingsPollReply(3, 3, 0, 1, 0, 0x87, 0x1f, 0, 100, 2, 5, 70, 0))
        ui.queueSettingsOp("previewHue", 128)
        request(0x41); reply([0x41, 0, 4])
        request(0x42)
        ui.queueSettingsOp("applyHue", 128)
        reply(settingsPollReply(3, 4, 8, 1, 0, 0x02, 0x1f, 0, 100, 2, 5, 70, 0))
        verify(!ui.settingsBusy && ui.settingsFailed)
        verify(ui.settingsMessage.indexOf("moving") >= 0)
        compare(ui.settingsPendingKind, "")
        visible = false
    }

    function test_settingsDeadlineCancelsWhenPendingIsSettingsCmd() {
        request(2); reply(hello(1))
        ui.settingsRead()
        request(0x40)
        compare(ui.pending, 0x40)
        ui.tick(ui.settingsDeadline)
        var cancelPkt = VescIf.sent.shift()
        verify(cancelPkt !== undefined)
        compare(Array.from(cancelPkt), [0x43])
        verify(ui.settingsTimedOut && ui.settingsFailed && !ui.settingsLoaded)
        reply([0x43])

        ui.settingsRead()
        request(0x40); reply([0x40, 0, 2])
        request(0x42)
        compare(ui.pending, 0x42)
        ui.tick(ui.settingsDeadline)
        cancelPkt = VescIf.sent.shift()
        verify(cancelPkt !== undefined)
        compare(Array.from(cancelPkt), [0x43])
        verify(ui.settingsTimedOut && ui.settingsFailed)
    }

    function test_postInstallIdleTimeoutKeepsCompletedHero() {
        visible = true
        ui.visible = true
        var hero = findChild(ui, "trailHero")
        stageBundledUpdate()
        request(0x33); reply([0x33, 2, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0])
        request(0x34); reply([0x34, 0])
        request(0x33); reply([0x33, 3, 54, 53, 1, 0, 0, 0, 0, 0, 0, 0])
        tryVerify(function() { return hero.rideLoaded })
        request(0x33); reply([0x33, 4, 112, 111, 1, 0, 0, 0, 2, 0, 0, 0])
        verify(ui.writeConfirmed && !ui.failed && !ui.busy && hero.rideLoaded && hero.finishMode)

        // Post-install idle status poll timeout must not set failed or tear down the hero.
        ui.live = false
        ui.nextPoll = 0
        request(0x02)
        ui.tick(ui.sentAt + 3000)
        compare(ui.pending, 0)
        verify(ui.writeConfirmed && !ui.failed && !ui.busy)
        verify(hero.rideLoaded && !hero.aborted)
        visible = false
    }

    function test_hueBarPointerAndKeyboard() {
        visible = true
        ui.visible = true
        request(2); reply(hello(1))
        ui.settingsRead()
        request(0x40); reply([0x40, 0, 1])
        request(0x42); reply(settingsPollReply(3, 1, 0, 1, 0, 0x87, 0x1f, 0, 100, 2, 5, 70, 0))
        ui.nextPoll = Date.now() + 60000

        var colorPopup = findChild(ui, "personalColorPopup")
        findChild(ui, "personalColor").clicked()
        tryVerify(function() { return colorPopup.opened })
        var hueBar = findChild(colorPopup.contentItem, "hueBar")
        verify(hueBar && hueBar.width > 40)

        // Click near center selects mid-range hue and sends previewHue.
        mousePress(hueBar, Math.round(hueBar.width / 2), Math.round(hueBar.height / 2))
        verify(ui.settingsDraftHue > 100 && ui.settingsDraftHue < 155)
        var first = VescIf.sent.shift()
        verify(first !== undefined)
        compare(Array.from(first), [0x41, 8, ui.settingsDraftHue])
        reply([0x41, 0, 2])
        request(0x42); reply(settingsPollReply(3, 2, 8, 1, 0, 0x87, 0x1f, 0, 100, 2, 5, 70, 0))

        // Drag to right edge sets hue 255.
        mouseMove(hueBar, hueBar.width - 1, Math.round(hueBar.height / 2))
        mouseRelease(hueBar, hueBar.width - 1, Math.round(hueBar.height / 2))
        compare(ui.settingsDraftHue, 255)
        var dragPkt = VescIf.sent.shift()
        verify(dragPkt !== undefined)
        compare(Array.from(dragPkt), [0x41, 8, 255])
        reply([0x41, 0, 3])
        request(0x42); reply(settingsPollReply(3, 3, 8, 1, 0, 0x87, 0x1f, 0, 100, 2, 5, 70, 0))

        // Left/Right arrow keys step hue by 4.
        hueBar.forceActiveFocus()
        keyClick(Qt.Key_Left)
        compare(ui.settingsDraftHue, 251)
        var leftPkt = VescIf.sent.shift()
        verify(leftPkt !== undefined)
        compare(Array.from(leftPkt), [0x41, 8, 251])
        reply([0x41, 0, 4])
        request(0x42); reply(settingsPollReply(3, 4, 8, 1, 0, 0x87, 0x1f, 0, 100, 2, 5, 70, 0))

        keyClick(Qt.Key_Right)
        compare(ui.settingsDraftHue, 255)
        var rightPkt = VescIf.sent.shift()
        verify(rightPkt !== undefined)
        compare(Array.from(rightPkt), [0x41, 8, 255])
        colorPopup.close()
        visible = false
    }

    function test_readyDiscardAndCancelDiscard() {
        visible = true
        ui.visible = true
        ui.bridgeReady = true
        ui.phase = "ready"
        ui.message = "Firmware ready. Restart the LCM to install it."
        ui.deadline = Date.now() + 60000

        var enterBtn = findChild(ui, "enterRecovery")
        var discardBtn = findChild(ui, "discardUpdate")
        var cancelBtn = findChild(ui, "cancelDiscard")
        verify(enterBtn && discardBtn && cancelBtn)
        verify(enterBtn.visible && discardBtn.visible && !cancelBtn.visible)

        // First tap enters confirmation, Cancel restores ready message.
        discardBtn.clicked()
        verify(ui.confirmClear && cancelBtn.visible && !enterBtn.visible)
        compare(discardBtn.text, "Confirm discard")
        cancelBtn.clicked()
        verify(!ui.confirmClear && !ui.failed && enterBtn.visible)
        compare(ui.message, "Firmware ready. Restart the LCM to install it.")

        // Two taps confirm discard and send CMD_UPDATE_RESET (0x35).
        discardBtn.clicked()
        discardBtn.clicked()
        compare(Array.from(request(0x35)), [0x35])
        reply([0x35, 0])
        compare(ui.phase, "idle")
        verify(!ui.failed)
        visible = false
    }

    function test_startupHandshakePollsImmediately() {
        var t = Date.now()
        // A single [0x02, 0x01] hello reply marks bridgeReady, live, embeddedChecked,
        // and immediately enters settings polling without extra round-trips.
        ui.tick(t)
        compare(Array.from(VescIf.sent.shift()), [0x02, 0x01])
        reply(hello(42, 35, 1, 1, 2, 0, 0, 1, 1))
        verify(ui.bridgeReady && ui.live && ui.embeddedChecked && ui.useEmbedded)
        compare(ui.embeddedVersion, 2)
        compare(ui.seenFrames, 1)
        compare(ui.linkState, "LCM connected")
        verify(ui.settingsAttempted && ui.settingsBusy && ui.settingsPhase === "polling")
        compare(ui.settingsSeq, 1)
        verify(ui.nextPoll - Date.now() <= 50)

        // settingsPoll runs on 50 ms intervals.
        ui.tick(ui.nextPoll)
        compare(Array.from(VescIf.sent.shift()), [0x42])
        reply(settingsPollReply(2, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 70))
        verify(ui.nextPoll - Date.now() <= 50)
        ui.tick(ui.nextPoll)
        compare(Array.from(VescIf.sent.shift()), [0x42])
        reply(settingsPollReply(3, 1, 0, 1, 0, 0x87, 0x1f, 0, 100, 2, 5, 70))
        verify(ui.settingsLoaded)

        // Steady-state idle polls send read-only [0x02] at 750 ms; missing LCM backs off after showInstallHint.
        ui.tick(Date.now())
        compare(Array.from(VescIf.sent.shift()), [0x02])
        verify(ui.nextPoll - Date.now() >= 700)
        reply(hello(43, 35, 1, 1, 2))
        ui.live = false
        ui.showInstallHint = true
        ui.nextPoll = 0
        var t2 = Date.now()
        ui.tick(t2)
        compare(Array.from(VescIf.sent.shift()), [0x02])
        verify(ui.nextPoll - t2 >= 700)
    }

    function test_helloRejectsStaleCachedFramesForLivenessAndWarning() {
        visible = true
        ui.visible = true
        ui.nextPoll = Date.now() + 60000
        var warning = findChild(ui, "firstInstallWarning")
        verify(!warning.visible)

        // A stale cached frame (rx_age_ms >= 1500) must never mark the LCM live or hide the warning.
        ui.helloReply(new Uint8Array(hello(42, 1500, 1, 1, 2)), 1000)
        verify(ui.bridgeReady && !ui.live && !ui.lcmSeen && !warning.visible)
        compare(ui.seenFrames, 0)
        ui.helloReply(new Uint8Array(hello(42, 4500, 1, 1, 2)), 4000)
        verify(!ui.live && !ui.lcmSeen && ui.showInstallHint && warning.visible)

        // Fresh bridge-measured age immediately clears the warning and sets live.
        ui.helloReply(new Uint8Array(hello(43, 120, 1, 1, 2)), 4500)
        verify(ui.live && ui.lcmSeen && !warning.visible)
        compare(ui.seenFrames, 1)
        // lastApp reflects bridge-reported rx_age_ms so dropout detection doesn't lag.
        compare(ui.lastApp, 4380)
        ui.tick(5880)
        verify(!ui.live)
        visible = false
    }
}
