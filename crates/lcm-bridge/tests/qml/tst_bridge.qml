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
    function firmware() {
        var file = new Uint8Array(13824)
        var view = new DataView(file.buffer)
        var base = 0x08000a00
        view.setUint32(0, 0x20000800, true)
        for (var i = 4; i < 192; i += 4) view.setUint32(i, base + 201, true)
        file.set([80,86,65,80,80,48,48,51], 192)
        var manifest = 13696
        file.set([80,86,65,80,80,48,48,51], manifest)
        view.setUint32(manifest + 8, base, true)
        view.setUint32(manifest + 12, 19, true)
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
        compare(ui.phase, "ready")
        ui.enterRecovery()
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

        // Physical 4 s button hold while phase === "ready" must progress Sending -> Done!
        choose(firmware())
        ui.confirming = true
        ui.startUpload()
        request(0x33); reply([0x33, 0, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0])
        request(0x30); reply([0x30, 0])
        for (var i = 0; i < 108; ++i) { request(0x31); reply([0x31, i]) }
        request(0x32); reply([0x32, 0])
        request(0x33); reply([0x33, 2, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0])
        compare(ui.phase, "ready")
        // Do NOT call enterRecovery; simulate physical button recovery starting immediately.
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
        request(0x33); reply([0x33, 4, 5, 4, 1, 0, 0, 0, 19, 0, 0, 0])
        compare(ui.phase, "idle")
        verify(ui.failed)
        verify(!ui.writeConfirmed)

        // Error state (5) and unexpected Idle reset (0) while ready must fail cleanly.
        choose(firmware())
        ui.confirming = true
        ui.startUpload()
        request(0x33); reply([0x33, 0, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0])
        request(0x30); reply([0x30, 0])
        for (var k = 0; k < 108; ++k) { request(0x31); reply([0x31, k]) }
        request(0x32); reply([0x32, 0])
        request(0x33); reply([0x33, 2, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0])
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
        compare(ui.phase, "ready")
        ui.enterRecovery()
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
}
