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
    function firmware(appVersion) {
        if (appVersion === undefined) appVersion = 19
        var file = new Uint8Array(13824)
        var view = new DataView(file.buffer)
        var base = 0x08000a00
        view.setUint32(0, 0x20000800, true)
        for (var i = 4; i < 192; i += 4) view.setUint32(i, base + 201, true)
        file.set([80,86,65,80,80,48,48,51], 192)
        var manifest = 13696
        file.set([80,86,65,80,80,48,48,51], manifest)
        view.setUint32(manifest + 8, base, true)
        view.setUint32(manifest + 12, appVersion, true)
        view.setUint32(manifest + 16, 256, true)
        var sum = ui.crc(file, manifest, manifest + 20, 0)
        sum = ui.crc(file, 0, manifest, sum)
        view.setUint16(13822, sum, false)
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
        sample(13750, 1, [2,11,36,245,80,86,3,0,107,6,0,0,0,0,0,3])
        verify(!warning.visible)
        compare(VescIf.sent.length, 0)
        visible = false
    }
    function test_firmwareUploadArmStatusAndEnter() {
        choose(firmware())
        compare(ui.version, 19)
        request(1)
        reply(status(1, poll))
        ui.confirming = true
        ui.startUpload()
        compare(Array.from(request(0x33)), [0x33])
        reply([0x33, 0, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0])
        compare(Array.from(request(0x30)), [0x30])
        reply([0x30, 0])
        for (var i = 0; i < 108; ++i) {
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
        reply([0x33, 4, 108, 107, 5, 0, 0, 0, 19, 0, 0, 0])
        compare(ui.phase, "idle")
        verify(ui.writeConfirmed)
        compare(ui.lastCommit, "v19")
    }
    function test_updatePhysicalRecoveryFromReadyAndErrors() {
        // Invalid image missing PVAPP003 body marker must be rejected.
        var bad = firmware()
        bad[192] = 0
        var sum = ui.crc(bad, 13696, 13716, 0)
        sum = ui.crc(bad, 0, 13696, sum)
        new DataView(bad.buffer).setUint16(13822, sum, false)
        choose(bad)
        compare(ui.image, null)
        verify(ui.fileError.indexOf(".lcm") >= 0)

        var loader = [2,11,36,245,80,86,3,0,107,1,0,0,0]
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
        for (var i = 0; i < 108; ++i) { request(0x31); reply([0x31, i]) }
        request(0x32); reply([0x32, 0])
        request(0x33); reply([0x33, 3, 42, 41, 1, 0, 0, 0, 0, 0, 0, 0])
        compare(ui.phase, "waiting")
        request(0x33); reply([0x33, 4, 108, 107, 1, 0, 0, 0, 19, 0, 0, 0])
        compare(ui.phase, "idle")
        verify(ui.writeConfirmed)
        compare(ui.lastCommit, "v19")

        // Done with < 108 pages must fail instead of claiming success.
        choose(firmware())
        ui.confirming = true
        ui.startUpload()
        request(0x33); reply([0x33, 0, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0])
        request(0x30); reply([0x30, 0])
        for (var j = 0; j < 108; ++j) { request(0x31); reply([0x31, j]) }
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
        for (var k = 0; k < 108; ++k) { request(0x31); reply([0x31, k]) }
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
        for (var m = 0; m < 108; ++m) { request(0x31); reply([0x31, m]) }
        request(0x32); reply([0x32, 0])
        request(0x33); reply([0x33, 2, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0])
        request(0x34); reply([0x34, 0])
        request(0x33); reply([0x33, 0, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0])
        compare(ui.phase, "idle")
        verify(ui.failed)
    }
    function test_updatePreflightWatchAndClearArmedSession() {
        choose(firmware())
        request(1)
        reply(status(1, poll))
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
        reply([0x33, 4, 108, 107, 1, 0, 0, 0, 21, 0, 0, 0])
        compare(ui.phase, "idle")
        compare(ui.lastCommit, "v21")
        verify(!ui.writeConfirmed)
    }
    function test_confirmAndCancel() {
        choose(firmware())
        request(1)
        reply(status(1, poll))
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
        request(1); reply(status(1, poll))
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
        request(1); reply(status(1, poll))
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
        reply([0x33, 4, 108, 107, 1, 0, 0, 0, 18, 0, 0, 0])
        verify(ui.failed && !ui.writeConfirmed)
    }

    function test_fileAcceptedDuringSettingsRead() {
        visible = ui.visible = true
        request(1); reply(status(1, poll))
        request(0x36); reply([0x36, 1, 2, 0, 0, 0])
        request(1); reply(status(2, poll))
        ui.nextPoll = 0
        request(0x40)
        // The native dialog can return after a settings request has started.
        var file = firmware(19)
        choose(file)
        verify(!ui.useEmbedded && ui.settingsBusy)
        compare(ui.image, file)
        compare(ui.version, 19)
        var review = findChild(ui, "installOrCancel")
        verify(!review.enabled)
        reply([0x40, 0, 1])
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
        request(1); reply(status(1, poll))
        request(0x36); reply([0x36, 1, 2, 0, 0, 0])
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
        request(0x33); reply([0x33, 3, 1, 107, 1, 0, 0, 0, 0, 0, 0, 0])
        ui.retryAfter = Date.now()
        request(0x33); reply([0x33, 4, 108, 106, 1, 0, 0, 0, 2, 0, 0, 0])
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
        request(0x33); reply([0x33, 4, 108, 106, 1, 0, 0, 0, 2, 0, 0, 0])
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
        request(1); reply(status(1, poll))
        request(0x36); reply([0x36, 0])
        verify(!ui.busy && !ui.writeConfirmed)
        compare(VescIf.sent.length, 0)
    }

    function test_filePreventsAnAutomaticReadBeforeInstall() {
        request(1); reply(status(1, poll))
        request(0x36); reply([0x36, 1, 2, 0, 0, 0])
        request(1); reply(status(2, poll))
        ui.nextPoll = 0
        choose(firmware(19))
        request(1); reply(status(3, poll))
        verify(!ui.settingsBusy && !ui.useEmbedded)
        compare(ui.version, 19)
    }

    function test_bundledFirmwareArmAndInstall() {
        request(1)
        reply(status(1, poll))
        compare(Array.from(request(0x36)), [0x36])
        reply([0x36, 1, 1, 0, 0, 0])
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
        reply([0x33, 4, 108, 107, 1, 0, 0, 0, 1, 0, 0, 0])
        compare(ui.phase, "idle")
        verify(ui.writeConfirmed)
        compare(ui.lastCommit, "v1")
    }

    function test_timeoutAndInvalidStatus() {
        choose(firmware())
        request(1); reply(status(1, poll))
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

        // Match receive()'s exact assignment order: updateState=4 before pagesSent=108 & writeConfirmed=true.
        ui.updateState = 4
        ui.pagesSent = 108
        ui.writeConfirmed = true
        ui.phase = "idle"
        verify(hero.rideLoaded && hero.finishMode)

        // Starting fresh / disconnecting unloads ride layers back to static sunset.
        VescIf.connected = false
        VescIf.portConnectedChanged()
        verify(!hero.rideLoaded && !hero.rideRunning && !hero.finishMode)
        visible = false
    }

    function settingsPollReply(phase, seq, op, hasSnap, st, guard, pref, preset, hlPct, idleFx, rideFx, duty) {
        return [0x42, phase, seq, op, hasSnap, st, guard, pref, preset, hlPct, idleFx, rideFx, duty]
    }

    function test_directSettingsReadEditAndSafety() {
        visible = true
        ui.visible = true
        request(1)
        reply(status(1, poll))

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

        // Choosing an effect only changes the draft until Apply.
        findChild(ui, "barEffect").clicked()
        var grid = findChild(ui, "effects").contentItem
        findChild(grid, "effectChoice3").clicked()
        compare(ui.settingsDraftEffect, 3)
        compare(VescIf.sent.length, 0)
        findChild(grid, "applyEffect").clicked()
        compare(Array.from(request(0x41)), [0x41, 2, 3])
        reply([0x41, 0, 3])
        compare(Array.from(request(0x42)), [0x42])
        reply(settingsPollReply(3, 3, 2, 1, 0, 0x87, 0x1f, 2, 40, 3, 3, 70))
        compare(ui.settingsIdleEffect, 3)
        compare(ui.settingsRideEffect, 3)

        findChild(ui, "dutyChoice90").clicked()
        compare(Array.from(request(0x41)), [0x41, 3, 90])
        reply([0x41, 0, 4])
        compare(Array.from(request(0x42)), [0x42])
        reply(settingsPollReply(3, 4, 3, 1, 0, 0x87, 0x1f, 2, 40, 3, 3, 90))
        compare(ui.settingsDutyPct, 90)

        findChild(ui, "toggleIdle").clicked()
        compare(Array.from(request(0x41)), [0x41, 4, 0])
        reply([0x41, 0, 5])
        compare(Array.from(request(0x42)), [0x42])
        reply(settingsPollReply(3, 5, 4, 1, 0, 0x87, 0x0f, 2, 40, 3, 3, 90))
        verify(!ui.settingsIdleOn)

        // SaveFailed must NOT claim saved and must display actual board values.
        lights.clicked()
        compare(Array.from(request(0x41)), [0x41, 5, 0])
        reply([0x41, 0, 6])
        compare(Array.from(request(0x42)), [0x42])
        reply(settingsPollReply(3, 6, 5, 1, 8, 0x07, 0x0f, 2, 40, 3, 3, 90))
        verify(ui.settingsFailed)
        verify(banner.text.indexOf("survive a restart") >= 0)
        verify(ui.settingsHeadlightsOn)

        // Read-only state (moving) disables toggles and choices.
        ui.settingsRead()
        request(0x40); reply([0x40, 0, 7])
        request(0x42); reply(settingsPollReply(3, 7, 0, 1, 0, 0x82, 0x0f, 2, 40, 3, 3, 90))
        verify(!ui.settingsCanWrite && !lights.enabled && !sound.enabled)
        verify(banner.text.indexOf("moving") >= 0)

        // Unsupported firmware disables edits with explicit upgrade message.
        ui.settingsRead()
        request(0x40); reply([0x40, 0, 8])
        request(0x42); reply(settingsPollReply(5, 8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 70))
        verify(ui.settingsUnsupported && !ui.settingsEditable)
        verify(banner.text.indexOf("LCM v0.2") >= 0)
        verify(!findChild(ui, "settingsControls").visible)

        // Timeout reports error cleanly.
        ui.settingsRead()
        request(0x40); reply([0x40, 0, 9])
        request(0x42); reply(settingsPollReply(4, 9, 0, 1, 0, 0x82, 0x0f, 2, 40, 3, 3, 90))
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
        request(1)
        reply(status(1, poll))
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
        request(1); reply(status(1, poll))
        request(0x36); reply([0x36, 1, 2, 0, 0, 0])
        request(1); reply(status(2, poll))
        ui.nextPoll = 0 // Keep synthetic ticks within the fresh frame window.
        request(0x40); reply([0x40, 0, 1])
        request(0x42); reply(settingsPollReply(5, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 70))
        verify(ui.settingsUnsupported)
        request(1); reply(status(3, poll))
        request(1); reply(status(4, poll))
        ui.nextPoll = Date.now() + 60000
        verify(!findChild(ui, "selectionStatus").visible)
        choose(firmware(19))
        var more = findChild(ui, "changeFirmware")
        tryVerify(function() { return more.visible && more.width >= 44 })
        mouseClick(more)
        var menu = findChild(ui, "firmwareMenu")
        tryVerify(function() { return menu.opened })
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
        request(1); reply(status(1, poll))
        request(0x36); reply([0x36, 1, 2, 0, 0, 0])
        request(1); reply(status(2, poll))
        ui.nextPoll = 0 // Keep synthetic ticks within the fresh frame window.
        request(0x40); reply([0x40, 0, 1])
        request(0x42); reply(settingsPollReply(3, 1, 0, 1, 0, 0x87, 0x1f, 0, 100, 2, 5, 70))
        ui.nextPoll = Date.now() + 60000
        tryVerify(function() { return findChild(ui, "toggleIdle").height >= 44 })
        tryVerify(function() { return findChild(ui, "settingsControls").width > 0 })
        for (var name of ["installOrCancel", "changeFirmware", "toggleLights", "toggleSound",
                          "brightnessChoice0", "barEffect", "dutyChoice95", "toggleIdle"]) {
            var button = findChild(ui, name)
            var pos = button.mapToItem(ui, button.width, button.height)
            verify(button.visible && button.enabled && button.height >= 44, name)
            verify(pos.y <= ui.height && pos.x <= ui.width, name + " " + pos)
        }
        var effects = findChild(ui, "effects")
        findChild(ui, "barEffect").clicked()
        tryVerify(function() { return effects.opened })
        verify(effects.y >= 0 && effects.y + effects.height <= ui.height)
        verify(findChild(effects.contentItem, "effectChoice26").visible)
        effects.close()
        var sound = findChild(ui, "toggleSound")
        var top = sound.mapToItem(ui, 0, 0).y
        ui.nextPoll = 0
        sound.clicked()
        compare(Array.from(request(0x41)), [0x41, 6, 0])
        verify(!sound.enabled && sound.on)
        waitForPolish(findChild(ui, "mainControls"))
        compare(sound.mapToItem(ui, 0, 0).y, top)
        reply([0x41, 0, 2])
        request(0x42); reply(settingsPollReply(3, 2, 6, 1, 0, 0x87, 0x1e, 0, 100, 2, 5, 70))
        verify(!sound.on && sound.enabled)
        width = 320
        height = 480
        visible = false
    }

    function test_versionLabelFormatting() {
        compare(ui.formatVersion(1), "v1")
        compare(ui.formatVersion(2), "v0.2")
        compare(ui.formatVersion(19), "v19")

        var installBtn = findChild(ui, "installOrCancel")
        var confirmBtn = findChild(ui, "chooseOrConfirm")
        var statusLabel = findChild(ui, "selectionStatus")

        // Bundled firmware ID 2 renders as v0.2 across filename, buttons, and completion.
        request(1)
        reply(status(1, poll))
        compare(Array.from(request(0x36)), [0x36])
        reply([0x36, 1, 2, 0, 0, 0])
        verify(ui.useEmbedded)
        compare(ui.version, 2)
        compare(ui.filename, "Universal LCM v0.2 (bundled)")
        compare(installBtn.text, "Install v0.2")
        ui.confirming = true
        compare(confirmBtn.text, "Install v0.2")
        ui.startUpload()
        compare(Array.from(request(0x33)), [0x33])
        reply([0x33, 0, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0])
        compare(Array.from(request(0x36)), [0x36, 1])
        reply([0x36, 0])
        compare(Array.from(request(0x33)), [0x33])
        reply([0x33, 2, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0])
        request(0x34); reply([0x34, 0])
        request(0x33); reply([0x33, 4, 108, 107, 1, 0, 0, 0, 2, 0, 0, 0])
        verify(ui.writeConfirmed)
        compare(ui.lastCommit, "v0.2")
        compare(statusLabel.text, "Installed v0.2")

        // File-selected firmware ID 2 uses v0.2 and still enforces raw integer version checks.
        VescIf.connected = false; VescIf.portConnectedChanged()
        VescIf.connected = true; VescIf.portConnectedChanged()
        choose(firmware(2))
        compare(ui.version, 2)
        compare(installBtn.text, "Install v0.2")
        ui.bridgeReady = true
        ui.confirming = true
        compare(confirmBtn.text, "Install v0.2")
        ui.confirming = false
        ui.phase = "waiting"
        ui.deadline = Date.now() + 5000
        request(0x33)
        reply([0x33, 4, 108, 107, 1, 0, 0, 0, 1, 0, 0, 0])
        verify(ui.failed && !ui.writeConfirmed)

        // Other IDs keep their existing formatting.
        choose(firmware(19))
        compare(ui.version, 19)
        compare(installBtn.text, "Install v19")
        ui.confirming = true
        compare(confirmBtn.text, "Install v19")
    }

    function test_demoModeOfflineScrubAndExit() {
        visible = true
        ui.visible = true
        VescIf.connected = false
        VescIf.portConnectedChanged()

        var hero = findChild(ui, "trailHero")
        var toggle = findChild(ui, "demoToggle")
        var badge = findChild(ui, "demoBadge")
        var panel = findChild(ui, "demoPanel")
        var slider = findChild(ui, "demoSlider")
        var label = findChild(ui, "demoProgressLabel")

        verify(hero && toggle && badge && panel && slider && label)
        tryVerify(function() { return toggle.visible && toggle.enabled && toggle.width > 0 })
        compare(toggle.text, "Demo")
        verify(toggle.mapToItem(ui, toggle.width, 0).x <= ui.width)
        verify(!panel.visible && !badge.visible && !hero.rideLoaded && !hero.scrubbing)

        // Enter demo mode while offline on a compact 320x480 screen.
        mouseClick(toggle)
        tryVerify(function() {
            return ui.demoMode && panel.visible && panel.height > 0 && slider.width > 0
                && hero.rideLoaded && hero.rideRunning
                && panel.mapToItem(ui, 0, 0).y >= hero.mapToItem(ui, 0, hero.height).y
        })
        compare(toggle.text, "Exit demo")
        verify(badge.visible && hero.scrubbing)
        verify(panel.mapToItem(ui, 0, panel.height).y <= ui.height)
        verify(toggle.mapToItem(ui, 0, toggle.height).y <= ui.height)
        compare(slider.from, 0)
        compare(slider.to, 108)
        compare(label.text, "0 / 108")

        var sunsetSky = findChild(hero, "sunsetSky")
        var nightSky = findChild(hero, "nightSky")
        var dawnSky = findChild(hero, "dawnSky")
        verify(sunsetSky && nightSky && dawnSky)
        var leds = []
        for (var i = 0; i < 10; ++i) {
            var led = findChild(hero, "progressLed" + i)
            verify(led, "missing progressLed" + i)
            leds.push(led)
        }

        // Endpoint 0: sunset, all LEDs off.
        compare(sunsetSky.opacity, 1)
        compare(nightSky.opacity, 0)
        compare(dawnSky.opacity, 0)
        for (i = 0; i < 10; ++i) {
            compare(leds[i].cyanOpacity, 0)
            compare(leds[i].greenOpacity, 0)
        }

        // Scrub forward to 54: night sky, first 5 LEDs lit cyan, none green.
        slider.value = 54
        compare(ui.demoPage, 54)
        compare(label.text, "54 / 108")
        compare(nightSky.opacity, 1)
        for (i = 0; i < 5; ++i) {
            compare(leds[i].cyanOpacity, 1)
            compare(leds[i].greenOpacity, 0)
        }
        for (i = 5; i < 10; ++i) {
            compare(leds[i].cyanOpacity, 0)
            compare(leds[i].greenOpacity, 0)
        }

        // Endpoint 108: dawn sky, all 10 LEDs lit cyan, no green fake-completion sweep.
        slider.value = 108
        compare(ui.demoPage, 108)
        compare(label.text, "108 / 108")
        compare(dawnSky.opacity, 1)
        compare(nightSky.opacity, 0)
        for (i = 0; i < 10; ++i) {
            compare(leds[i].cyanOpacity, 1)
            compare(leds[i].greenOpacity, 0)
        }
        verify(!ui.writeConfirmed)
        compare(ui.lastCommit, "")
        compare(ui.phase, "idle")
        compare(ui.updateState, 0)
        compare(ui.pagesSent, 0)

        // Scrub backward to 27, then back to 0.
        slider.value = 27
        compare(ui.demoPage, 27)
        compare(label.text, "27 / 108")
        compare(leds[0].cyanOpacity, 1)
        compare(leds[1].cyanOpacity, 1)
        verify(leds[2].cyanOpacity > 0)
        for (i = 3; i < 10; ++i) compare(leds[i].cyanOpacity, 0)
        for (i = 0; i < 10; ++i) compare(leds[i].greenOpacity, 0)

        slider.value = 0
        compare(ui.demoPage, 0)
        compare(label.text, "0 / 108")
        compare(sunsetSky.opacity, 1)
        compare(dawnSky.opacity, 0)
        for (i = 0; i < 10; ++i) {
            compare(leds[i].cyanOpacity, 0)
            compare(leds[i].greenOpacity, 0)
        }

        // Pointer click and keyboard arrows scrub slider cleanly.
        mouseClick(slider, slider.width - 10, slider.height / 2)
        compare(ui.demoPage, 108)
        compare(label.text, "108 / 108")
        mouseClick(slider, slider.width / 2, slider.height / 2)
        compare(ui.demoPage, 54)
        compare(label.text, "54 / 108")
        mouseClick(slider, 10, slider.height / 2)
        compare(ui.demoPage, 0)
        slider.forceActiveFocus()
        keyClick(Qt.Key_Right)
        compare(ui.demoPage, 1)
        keyClick(Qt.Key_Left)
        compare(ui.demoPage, 0)

        // Manual tick while in demo sends zero commands.
        ui.tick(Date.now())
        compare(VescIf.sent.length, 0)

        // Leave demo cleanly back to idle sunset.
        mouseClick(toggle)
        tryVerify(function() { return !ui.demoMode && !panel.visible && !hero.rideLoaded })
        compare(toggle.text, "Demo")
        compare(ui.demoPage, 0)
        verify(!badge.visible && !hero.rideRunning && !hero.finishMode)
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
        tryVerify(function() { return hero.rideLoaded })

        ui.setDemoPage(999)
        compare(ui.demoPage, 108)
        ui.setDemoPage(-5)
        compare(ui.demoPage, 0)
        ui.setDemoPage(72)
        compare(ui.demoPage, 72)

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
        compare(installBtn.text, "Install v0.2")

        // Entering and exiting demo after a completed real install preserves status without replaying finish.
        ui.writeConfirmed = true
        ui.lastCommit = "v0.2"
        ui.updateState = 4
        ui.pagesSent = 108
        ui.enterDemo()
        verify(ui.demoMode && !hero.completed)
        tryVerify(function() { return hero.rideLoaded && hero.rideRunning })
        ui.exitDemo()
        verify(!hero.rideLoaded && !hero.rideRunning && !hero.finishMode)
        verify(ui.writeConfirmed)
        compare(ui.lastCommit, "v0.2")
        compare(VescIf.sent.length, 0)
        visible = false
    }
    function test_demoAndSettingsAreMutuallyExclusive() {
        visible = true
        ui.visible = true
        request(1)
        reply(status(1, poll))
        ui.settingsRead()
        request(0x40)
        ui.enterDemo()
        verify(!ui.demoMode)
        reply([0x40, 0, 1])
        request(0x42)
        reply(settingsPollReply(3, 1, 0, 1, 0, 0x87, 0x1f, 0, 100, 2, 5, 70))
        verify(ui.settingsEditable)
        ui.enterDemo()
        verify(ui.demoMode && !ui.settingsEditable)
        verify(!findChild(ui, "settingsPanel").visible)
        ui.settingsRead()
        ui.settingsWrite(5, 0)
        ui.tick(Date.now() + 10000)
        verify(!ui.settingsBusy)
        compare(VescIf.sent.length, 0)
        ui.exitDemo()
        verify(findChild(ui, "settingsPanel").visible)
        visible = false
    }

    function test_backgroundStatusCannotSwallowSettingsClicksOrRestoreStaleValues() {
        choose(firmware())
        request(1)
        reply(status(1, poll))
        request(1)
        ui.settingsRead()
        verify(ui.settingsBusy)
        reply(status(2, poll))
        request(0x40)
        reply([0x40, 0, 1])
        request(0x42)
        reply(settingsPollReply(3, 1, 0, 1, 0, 0x87, 0x1f, 0, 100, 2, 5, 70))
        request(1)
        ui.settingsWrite(6, 0)
        verify(ui.settingsBusy)
        reply(status(3, poll))
        compare(Array.from(request(0x41)), [0x41, 6, 0])
        ui.tick(ui.sentAt + 3001)
        verify(!ui.settingsLoaded && !ui.settingsBusy)
        request(1)
        reply(status(4, poll))
        verify(!ui.settingsEditable)
    }

    function test_missingSnapshotAndStaleOperationNeverConfirmWrites() {
        request(1)
        reply(status(1, poll))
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
}
