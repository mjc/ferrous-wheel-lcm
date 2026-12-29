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
    function loader(slot, version) {
        var frame = [2,11,36,245,80,86,1,slot,31,version,0,0,0]
        var crc = ui.crc(frame, 2, frame.length, 0)
        return frame.concat([crc >> 8, crc & 255, 3])
    }
    function ota(state, slot, pages, version) {
        return [0x13,state,slot,pages,1,31,6,0,0,0,version,0,0,0]
    }
    function firmware(patchByte) {
        var file = new Uint8Array(8192)
        for (var slot = 0; slot < 2; ++slot) {
            var offset = slot * 4096
            var base = 0x08002000 + offset
            var view = new DataView(file.buffer, offset, 4096)
            view.setUint32(0, 0x20000800, true)
            for (var i = 4; i < 192; i += 4) view.setUint32(i, base + 201, true)
            file.set([80,86,65,80,80,48,48,49], offset + 192)
            if (patchByte) file[offset + 200] = patchByte
            file.set([80,73,78,84,86,48,48,49], offset + 3968)
            view.setUint32(3976, base, true)
            view.setUint32(3980, 7, true)
            view.setUint32(3984, 256, true)
            var header = ui.crc(file, offset + 3968, offset + 3988, 0)
            view.setUint16(4094, ui.crc(file, offset, offset + 3968, header))
        }
        return file
    }
    function stage0Firmware() {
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
    function chooseStage0(file) {
        Utility.contents = file.buffer
        ui.openImage("file:///tmp/rev3.bin")
    }
    function begin(state) {
        choose(firmware())
        compare(ui.version, 7)
        request(1)
        reply(status(1, poll))
        ui.confirming = true
        ui.startUpload()
        request(0x13)
        reply(ota(state, 1, 0, 0))
    }
    function probe(slot, previous) {
        begin(0)
        // The stored OTA_STATUS and a stale last_frame both point at B.
        request(1)
        reply(status(1, loader(1, 6)))
        compare(ui.targetSlot, -1)
        request(1)
        reply(status(2, poll))
        compare(Array.from(request(2)), [2,2,5,36,245,80,86,254,86,188,3])
        reply([2,10])
        request(1)
        reply(status(3, loader(slot, previous)))
    }
    function upload(slot) {
        probe(slot, 6)
        compare(Array.from(request(0x10)), [0x10,slot,7,0,0,0])
        reply([0x10,0])
        var offset = slot * 4096
        for (var i = 0; i < 32; ++i) {
            var data = request(0x11)
            compare(data.length, 130)
            compare(data[1], i)
            compare(data.subarray(2), ui.image.subarray(offset + i * 128, offset + (i+1) * 128))
            reply([0x11,i])
        }
        var crc = ui.crc(ui.image, offset, offset + 4096, 0)
        compare(Array.from(request(0x12)), [0x12,crc >> 8,crc & 255])
        reply([0x12,0])
        request(0x13)
        reply(ota(3, slot, 14, 0))
        compare(ui.writes, 14)
        request(0x13)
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
        sample(13750, 1, loader(1, 6))
        verify(!warning.visible)
        compare(VescIf.sent.length, 0)
        visible = false
    }
    function test_stage0Rev3SingleSlotUploadArmStatusAndEnter() {
        chooseStage0(stage0Firmware())
        compare(ui.imageKind, "stage0")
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
        compare(Array.from(arm), [0x32, ui.crc32(ui.image) & 255,
            (ui.crc32(ui.image) >>> 8) & 255, (ui.crc32(ui.image) >>> 16) & 255,
            (ui.crc32(ui.image) >>> 24) & 255,
            ui.crc(ui.image, 0, ui.image.length, 0) >> 8,
            ui.crc(ui.image, 0, ui.image.length, 0) & 255])
        reply([0x32, 0])
        compare(Array.from(request(0x33)), [0x33])
        reply([0x33, 2, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0])
        compare(ui.phase, "stage0Ready")
        ui.enterStage0Recovery()
        compare(Array.from(request(0x34)), [0x34])
        reply([0x34, 0])
        verify(ui.phase === "stage0Wait")
        compare(Array.from(request(0x33)), [0x33])
        reply([0x33, 3, 12, 7, 5, 0, 0, 0, 0, 0, 0, 0])
        compare(ui.phase, "stage0Wait")
        compare(Array.from(request(0x33)), [0x33])
        reply([0x33, 4, 108, 107, 5, 0, 0, 0, 19, 0, 0, 0])
        compare(ui.phase, "idle")
        verify(ui.writeConfirmed)
        compare(ui.lastCommit, "Rev 3 v19")
    }
    function test_stage0PhysicalRecoveryFromReadyAndErrors() {
        // Invalid Rev 3 image missing PVAPP003 body marker must be rejected.
        var bad = stage0Firmware()
        bad[192] = 0
        var sum = ui.crc(bad, 13696, 13716, 0)
        sum = ui.crc(bad, 0, 13696, sum)
        new DataView(bad.buffer).setUint16(13822, sum, false)
        chooseStage0(bad)
        compare(ui.image, null)
        verify(ui.fileError.indexOf(".lcm") >= 0)

        // Rev 3 Stage 0 loader frame (protocol 3) must be recognized as Loader ready,
        // and a Rev 3 body page 31 frame must NOT trigger legacy CMD_OTA_BEGIN during probe!
        var rev3Loader = [2,11,36,245,80,86,3,0,107,1,0,0,0]
        var lcrc = ui.crc(rev3Loader, 2, rev3Loader.length, 0)
        rev3Loader = rev3Loader.concat([lcrc >> 8, lcrc & 255, 3])
        ui.statusReply(new Uint8Array(status(1, poll)), 1000)
        ui.statusReply(new Uint8Array(status(2, rev3Loader)), 1100)
        compare(ui.linkState, "Loader ready")

        var rev3Page31 = [2,11,36,245,80,86,3,0,31,1,0,0,0]
        var p31crc = ui.crc(rev3Page31, 2, rev3Page31.length, 0)
        rev3Page31 = rev3Page31.concat([p31crc >> 8, p31crc & 255, 3])
        begin(0)
        request(1)
        reply(status(1, poll))
        request(1)
        reply(status(2, rev3Page31))
        compare(ui.phase, "idle")
        verify(ui.failed)
        verify(ui.message.indexOf("Rev 3") >= 0)
        compare(VescIf.sent.length, 0)

        // Physical 4 s button hold while phase === "stage0Ready" must progress Sending -> Done!
        chooseStage0(stage0Firmware())
        ui.confirming = true
        ui.startUpload()
        request(0x33); reply([0x33, 0, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0])
        request(0x30); reply([0x30, 0])
        for (var i = 0; i < 108; ++i) { request(0x31); reply([0x31, i]) }
        request(0x32); reply([0x32, 0])
        request(0x33); reply([0x33, 2, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0])
        compare(ui.phase, "stage0Ready")
        // Do NOT call enterStage0Recovery; simulate physical button recovery starting immediately.
        request(0x33); reply([0x33, 3, 42, 41, 1, 0, 0, 0, 0, 0, 0, 0])
        compare(ui.phase, "stage0Wait")
        request(0x33); reply([0x33, 4, 108, 107, 1, 0, 0, 0, 19, 0, 0, 0])
        compare(ui.phase, "idle")
        verify(ui.writeConfirmed)
        compare(ui.lastCommit, "Rev 3 v19")

        // Done with < 108 pages must fail instead of claiming success.
        chooseStage0(stage0Firmware())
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

        // Error state (5) and unexpected Idle reset (0) while stage0Ready must fail cleanly.
        chooseStage0(stage0Firmware())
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

        chooseStage0(stage0Firmware())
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
    function test_stage0PreflightWatchAndClearArmedSession() {
        chooseStage0(stage0Firmware())
        request(1)
        reply(status(1, poll))
        // Preflight detects an already-armed Rev 3 session: blocks clobber and offers Watch / Clear.
        ui.confirming = true
        ui.startUpload()
        compare(Array.from(request(0x33)), [0x33])
        reply([0x33, 2, 0, 255, 0, 0, 0, 0, 0, 0, 0, 0])
        compare(ui.phase, "idle")
        verify(ui.failed)
        compare(ui.bridgeTxState, 2)
        verify(ui.bridgeTxIsStage0)
        // Two-click confirmed Clear sends CMD_STAGE0_RESET (0x35).
        ui.clearBridge()
        verify(ui.confirmClear)
        compare(VescIf.sent.length, 0)
        ui.clearBridge()
        compare(Array.from(request(0x35)), [0x35])
        reply([0x35, 0])
        compare(ui.bridgeTxState, 0)
        verify(!ui.bridgeTxIsStage0)
        verify(!ui.failed)

        // Preflight detects an actively Sending Rev 3 session: Watch follows it to Done.
        ui.confirming = true
        ui.startUpload()
        request(0x33)
        reply([0x33, 3, 55, 54, 1, 0, 0, 0, 0, 0, 0, 0])
        compare(ui.bridgeTxState, 3)
        verify(ui.bridgeTxIsStage0)
        ui.watchBridge()
        compare(ui.phase, "stage0Wait")
        verify(ui.watchingExisting)
        request(0x33)
        reply([0x33, 4, 108, 107, 1, 0, 0, 0, 21, 0, 0, 0])
        compare(ui.phase, "idle")
        compare(ui.lastCommit, "Rev 3 v21")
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
        var slot = findChild(ui, "bootSlotB")
        tryVerify(function() { return review.visible && slot.visible && slot.width > 0
            && slot.mapToItem(ui, 0, slot.height).y <= ui.height })
        mouseClick(review)
        tryVerify(function() { return ui.confirming && confirm.visible && confirm.width > 0 })
        verify(confirm.mapToItem(ui, 0, 0).y + confirm.height <= ui.height)
        mouseClick(review)
        verify(!ui.confirming)
        compare(VescIf.sent.length, 0)
        visible = false
    }
    function test_bootSlotConfirmAndFreshIdentityVerification() {
        request(1)
        reply(status(1, poll))
        compare(ui.selectedSlot, -1)
        // Selecting a slot requires explicit confirmation before sending anything.
        ui.selectSlot(1)
        compare(ui.phase, "idle")
        compare(ui.bootSlotConfirm, 1)
        compare(VescIf.sent.length, 0)
        ui.cancelSlotConfirm()
        compare(ui.bootSlotConfirm, -1)
        compare(VescIf.sent.length, 0)
        ui.selectSlot(1)
        ui.confirmSlotChange()
        compare(ui.phase, "bootSlot")
        compare(ui.selectedSlot, -1)
        compare(Array.from(request(0x20)), [0x20, 1])
        reply([0x20, 0, 3])
        // Armed (1) waits for the app's poll — must NOT send BENCH_REBOOT_FRAME!
        request(0x21)
        reply([0x21, 1, 1, 3, 0xff, 0])
        compare(VescIf.sent.length, 0)
        request(0x21)
        reply([0x21, 2, 1, 3, 0xff, 0])
        verify(ui.bootSlotSeenApp)
        compare(ui.selectedSlot, -1)
        // Stale seq must be rejected cleanly and send cancel (0x22).
        request(0x21)
        reply([0x21, 3, 1, 2, 0, 3])
        compare(VescIf.sent.shift()[0], 0x22)
        compare(ui.phase, "idle")
        verify(ui.bootSlotError)
        compare(ui.selectedSlot, -1)
        // Switching confirmation (ack_status=0) must NOT mark success until fresh AppIdentity matches!
        ui.selectSlot(0)
        ui.confirmSlotChange()
        compare(Array.from(request(0x20)), [0x20, 0])
        reply([0x20, 0, 4])
        request(0x21)
        reply([0x21, 3, 0, 4, 0, 3])
        compare(ui.phase, "bootSlotVerify")
        verify(ui.busy)
        compare(ui.selectedSlot, -1)
        compare(ui.bootSlotValidMask, 3)
        // Cached status (same frames count) is not fresh post-restart traffic yet.
        var t = ui.nextPoll + 10
        ui.tick(t)
        compare(VescIf.sent.shift()[0], 1)
        reply(status(5, poll))
        verify(ui.bootSlotVerifyNeedApp)
        // Fresh app traffic after restart triggers 0x23/0x24 verification.
        ui.tick(ui.nextPoll + 10)
        compare(VescIf.sent.shift()[0], 1)
        reply(status(6, poll))
        verify(!ui.bootSlotVerifyNeedApp)
        request(0x23)
        reply([0x23, 0])
        ui.tick(Math.max(ui.nextPoll, ui.nextAppIdPoll))
        compare(VescIf.sent.shift()[0], 0x24)
        reply([0x24, 1, 0, 1, 5, 0, 0, 0])
        compare(ui.phase, "idle")
        compare(ui.selectedSlot, 0)
        compare(ui.runningSlot, 0)
        verify(!ui.bootSlotError)
        compare(ui.bootSlotNotice, "Slot A running")

        // AlreadyRunning (ack_status=1) also verifies fresh running identity before success.
        ui.selectSlot(0)
        ui.confirmSlotChange()
        request(0x20); reply([0x20, 0, 5])
        request(0x21); reply([0x21, 3, 0, 5, 1, 3])
        compare(ui.phase, "bootSlotVerify")
        compare(ui.selectedSlot, -1)
        request(0x23); reply([0x23, 0])
        ui.tick(Math.max(ui.nextPoll, ui.nextAppIdPoll))
        compare(VescIf.sent.shift()[0], 0x24)
        reply([0x24, 1, 0, 2, 5, 0, 0, 0])
        compare(ui.phase, "idle")
        compare(ui.selectedSlot, 0)
        verify(!ui.bootSlotError)
    }
    function test_bootSlotMismatchUnverifiedInvalidAndRebootNewestRecovery() {
        request(1)
        reply(status(1, poll))
        // 1. Switch accepted, but post-restart identity reports wrong slot (e.g. unarmed IWDG).
        ui.selectSlot(0); ui.confirmSlotChange()
        request(0x20); reply([0x20, 0, 1])
        request(0x21); reply([0x21, 3, 0, 1, 0, 3])
        request(1); reply(status(2, poll))
        request(1); reply(status(3, poll))
        request(0x23); reply([0x23, 0])
        ui.tick(Math.max(ui.nextPoll, ui.nextAppIdPoll))
        compare(VescIf.sent.shift()[0], 0x24)
        reply([0x24, 1, 1, 1, 9, 0, 0, 0])
        compare(ui.phase, "idle")
        verify(ui.bootSlotError)
        compare(ui.selectedSlot, -1)
        compare(ui.bootSlotNotice, "Switch failed: Slot B running")

        // 2. Switch restarted into an older app that does not answer 0x23: no false success,
        // reports unverified error, and offers "Restart to newest".
        ui.selectSlot(0); ui.confirmSlotChange()
        request(0x20); reply([0x20, 0, 2])
        request(0x21); reply([0x21, 3, 0, 2, 0, 3])
        request(1); reply(status(4, poll))
        request(1); reply(status(5, poll))
        request(0x23); reply([0x23, 0])
        ui.tick(Math.max(ui.nextPoll, ui.appIdPollUntil + 1))
        compare(ui.phase, "idle")
        verify(ui.bootSlotError)
        compare(ui.selectedSlot, -1)
        compare(ui.bootSlotNotice, "Restarted, but running slot unverified")
        verify(ui.bootSlotOfferReboot)

        // 3. InvalidSlot (ack_status=2) with only Slot A valid (mask 1) disables Slot B.
        ui.selectSlot(1); ui.confirmSlotChange()
        request(0x20); reply([0x20, 0, 3])
        request(0x21); reply([0x21, 4, 1, 3, 2, 1])
        compare(VescIf.sent.shift()[0], 0x22)
        verify(ui.bootSlotError)
        compare(ui.selectedSlot, -1)
        compare(ui.bootSlotValidMask, 1)
        compare(ui.bootSlotNotice, "Slot B invalid")
        verify(!findChild(ui, "bootSlotB").enabled)
        verify(findChild(ui, "bootSlotA").enabled)

        // 4. Unsupported app (state=5) offers "Restart to newest", which sends BENCH_REBOOT_FRAME
        // and verifies fresh running identity to confirm safe return to newest!
        ui.selectSlot(0); ui.confirmSlotChange()
        request(0x20); reply([0x20, 0, 4])
        request(0x21); reply([0x21, 5, 0, 4, 0xff, 0])
        compare(VescIf.sent.shift()[0], 0x22)
        verify(ui.bootSlotError)
        compare(ui.bootSlotNotice, "App does not support slot switch")
        verify(ui.bootSlotOfferReboot)
        // User clicks "Restart to newest": mutually excludes OTA while busy.
        ui.startRebootNewest()
        compare(ui.phase, "rebootNewest")
        verify(ui.busy)
        compare(Array.from(request(2)), [2,2,5,36,245,80,86,254,86,188,3])
        reply([2, 10])
        // Must NOT send a second reboot at 2.5 s while the loader's ~3 s poll window may still be active.
        ui.nextPoll = 0
        ui.tick(ui.sentAt + 2600)
        verify(VescIf.sent[0][0] !== 2)
        compare(VescIf.sent.shift()[0], 0x23)
        reply([0x23, 0])
        ui.tick(Math.max(ui.nextPoll, ui.nextAppIdPoll))
        compare(VescIf.sent.shift()[0], 0x24)
        // Stale pre-reboot identity must not flicker runningSlot back onto screen.
        ui.bootSlotPrevSlot = 0
        reply([0x24, 1, 0, 1, 7, 0, 0, 0])
        compare(ui.phase, "rebootNewest")
        compare(ui.runningSlot, -1)
        // New slot identity completes cleanly.
        request(0x23); reply([0x23, 0])
        ui.tick(Math.max(ui.nextPoll, ui.nextAppIdPoll))
        compare(VescIf.sent.shift()[0], 0x24)
        reply([0x24, 1, 1, 2, 9, 0, 0, 0])
        compare(ui.phase, "idle")
        verify(!ui.bootSlotError)
        verify(!ui.bootSlotOfferReboot)
        compare(ui.selectedSlot, 1)
        compare(ui.bootSlotNotice, "Running Slot B")

        // 5. If "Restart to newest" never confirms a reboot (e.g. stock app), guides power-cycle.
        ui.bootSlotOfferReboot = true
        ui.startRebootNewest()
        compare(Array.from(request(2)), [2,2,5,36,245,80,86,254,86,188,3])
        reply([2, 10])
        ui.tick(ui.deadline)
        compare(ui.phase, "idle")
        verify(ui.bootSlotError)
        verify(ui.bootSlotOfferReboot)
        compare(ui.bootSlotNotice, "No restart confirmed. Power-cycle board for newest.")
    }
    function test_bootSlotUnsupportedBridgeAndTimeouts() {
        request(1)
        reply(status(1, poll))
        // Older bridge drops 0x20 but still responds to 0x01.
        ui.selectSlot(0); ui.confirmSlotChange()
        request(0x20)
        ui.tick(ui.sentAt + 3001)
        compare(VescIf.sent.shift()[0], 1)
        reply(status(2, poll))
        verify(ui.bootSlotError)
        verify(ui.bridgeReady)
        compare(ui.bootSlotNotice, "Update bridge package")
        // Timeout before seeing app poll sends best-effort cancel (0x22).
        ui.selectSlot(0); ui.confirmSlotChange()
        request(0x20); reply([0x20, 0, 1])
        request(0x21); reply([0x21, 1, 0, 1, 0xff, 0])
        ui.tick(ui.deadline)
        compare(VescIf.sent.shift()[0], 0x22)
        verify(ui.bootSlotError)
        compare(ui.bootSlotNotice, "No app traffic")
        // Timeout after app poll was seen sends best-effort cancel (0x22).
        ui.selectSlot(0); ui.confirmSlotChange()
        request(0x20); reply([0x20, 0, 2])
        request(0x21); reply([0x21, 2, 0, 2, 0xff, 0])
        ui.tick(ui.deadline)
        compare(VescIf.sent.shift()[0], 0x22)
        verify(ui.bootSlotError)
        compare(ui.bootSlotNotice, "App ack timed out")
    }
    function test_rejectCorruptionAndFactory() {
        compare(ui.crc([49,50,51,52,53,54,55,56,57], 0, 9, 0), 0x31c3)
        var file = firmware()
        choose(file)
        compare(ui.version, 7)
        file[4300] ^= 1
        choose(file)
        compare(ui.image, null)
        choose(new Uint8Array(16384))
        compare(ui.image, null)
        compare(VescIf.sent.length, 0)
    }
    function test_uploadAndCheck() {
        upload(0)
        reply(ota(4, 0, 32, 7))
        compare(ui.phase, "idle")
        compare(ui.seenFrames, 0)
        compare(ui.linkState, "Waiting for LCM")
        verify(ui.lastCommit.indexOf("Slot A") >= 0)
        verify(!findChild(ui, "installOrCancel").enabled)
        verify(ui.writeConfirmed)
        var start = Date.now()
        for (var i = 0; i < 6; ++i)
            ui.statusReply(new Uint8Array(status(i, poll)), start + i * 1000)
        compare(ui.phase, "idle")
        compare(ui.seenFrames, 5)
        compare(ui.linkState, "LCM connected")
        verify(ui.live && !ui.failed)
        verify(!findChild(ui, "installOrCancel").enabled)
        VescIf.connected = false
        VescIf.portConnectedChanged()
        verify(!ui.writeConfirmed)
        compare(ui.seenFrames, 0)
    }
    function test_rejectWrongConfirmation() {
        upload(1)
        reply(ota(4, 1, 32, 8))
        verify(ui.failed)
        compare(ui.lastCommit, "")
    }
    function test_silentAppAfterCommit() {
        upload(1)
        reply(ota(4, 1, 32, 7))
        for (var i = 0; i < 8; ++i)
            ui.statusReply(new Uint8Array(status(10, poll)), Date.now() + i * 800)
        compare(ui.phase, "idle")
        verify(!ui.live)
        compare(ui.seenFrames, 0)
        compare(ui.linkState, "Waiting for LCM")
        verify(ui.lastCommit.length > 0)
    }
    function test_noOverwriteOfArmedBridge() {
        begin(2)
        verify(ui.failed)
        compare(VescIf.sent.length, 0)
    }
    function test_olderFile() {
        probe(1, 9)
        verify(ui.failed)
        compare(VescIf.sent.length, 0)
    }
    function test_wrongPageAckStopsBeforeArm() {
        probe(1, 6)
        request(0x10)
        reply([0x10,0])
        request(0x11)
        reply([0x11,1])
        verify(ui.failed)
        compare(VescIf.sent.length, 0)
    }
    function test_disconnectStopsTransfer() {
        probe(0, 6)
        request(0x10)
        VescIf.connected = false
        VescIf.portConnectedChanged()
        reply([0x10,0])
        verify(!ui.busy && ui.failed && !ui.bridgeReady)
        compare(VescIf.sent.length, 0)
    }
    function test_timeoutClearsReady() {
        request(1)
        reply(status(1, poll))
        request(1)
        ui.tick(ui.sentAt + 3001)
        verify(!ui.bridgeReady && !ui.live)
    }
    function test_refreshRunningIdentity() {
        var t = Date.now()
        ui.statusReply(new Uint8Array(status(1, poll)), t)
        ui.statusReply(new Uint8Array(status(2, poll)), t + 100)
        ui.tick(t + 200)
        compare(VescIf.sent.shift()[0], 0x23)
        reply([0x23, 0])
        request(0x24)
        reply([0x24, 1, 1, 1, 7, 0, 0, 0])
        var first = ui.runningSeenAt
        ui.statusReply(new Uint8Array(status(90, poll)), first + 8000)
        ui.tick(first + 8100)
        compare(VescIf.sent.shift()[0], 0x23)
        compare(ui.runningSlot, 1)
        reply([0x23, 0])
        request(0x24)
        reply([0x24, 1, 0, 2, 5, 0, 0, 0])
        compare(ui.runningSlot, 0)
        compare(ui.runningVersion, 5)
        ui.statusReply(new Uint8Array(status(91, loader(0, 9))), first + 9000)
        compare(ui.runningSlot, -1)
        ui.statusReply(new Uint8Array(status(92, poll)), first + 10000)
        ui.tick(first + 10100)
        compare(VescIf.sent.shift()[0], 0x23)
    }
    function test_runningAppIdentityLifecycle() {
        visible = true
        ui.visible = true
        ui.nextPoll = Date.now() + 60000
        var line = findChild(ui, "runningAppIdentity")
        verify(line)
        compare(line.opacity, 0)
        // Fresh app traffic triggers a single read-only 0x23 query.
        var t = Date.now()
        ui.statusReply(new Uint8Array(status(1, poll)), t)
        ui.statusReply(new Uint8Array(status(2, poll)), t + 100)
        verify(ui.live)
        compare(ui.runningSlot, -1)
        compare(ui.selectedSlot, -1)
        ui.nextPoll = 0
        ui.tick(t + 200)
        compare(Array.from(VescIf.sent.shift()), [0x23])
        reply([0x23, 0])
        // Poll 0x24 -> valid Slot B v7 reply.
        ui.tick(Math.max(ui.nextPoll, ui.nextAppIdPoll))
        compare(VescIf.sent.shift()[0], 0x24)
        reply([0x24, 1, 1, 1, 7, 0, 0, 0])
        compare(ui.runningSlot, 1)
        compare(ui.runningVersion, 7)
        compare(ui.selectedSlot, -1)
        verify(findChild(ui, "bootSlotB").primary)
        verify(!findChild(ui, "bootSlotA").primary)
        ui.selectSlot(0)
        verify(findChild(ui, "bootSlotA").primary)
        verify(!findChild(ui, "bootSlotB").primary)
        verify(findChild(ui, "bootSlotConfirmRow").visible)
        ui.cancelSlotConfirm()
        verify(findChild(ui, "bootSlotB").primary)
        verify(!findChild(ui, "bootSlotA").primary)
        compare(ui.lastCommit, "")
        compare(line.opacity, 1)
        compare(line.text, "Running v7  ·  Slot B")
        // Malformed 0x24 (zero version) clears unknown identity.
        ui.appIdReply(new Uint8Array([0x24, 1, 1, 2, 0, 0, 0, 0]), Date.now())
        compare(ui.runningSlot, -1)
        compare(line.opacity, 0)
        // Fresh reply followed by loss of freshness clears identity.
        var t0 = Date.now()
        ui.appIdReply(new Uint8Array([0x24, 1, 0, 3, 5, 0, 0, 0]), t0)
        compare(line.text, "Running v5  ·  Slot A")
        ui.tick(t0 + 10000)
        compare(ui.runningSlot, -1)
        compare(line.opacity, 0)
        // Loader frame clears cached running identity.
        ui.appIdReply(new Uint8Array([0x24, 1, 1, 4, 9, 0, 0, 0]), Date.now())
        compare(line.opacity, 1)
        ui.statusReply(new Uint8Array(status(3, loader(0, 9))), Date.now())
        compare(ui.runningSlot, -1)
        compare(line.opacity, 0)
        // Legacy/stock firmware: stops polling after the 2 s window and stays unknown.
        VescIf.connected = false
        VescIf.portConnectedChanged()
        VescIf.connected = true
        VescIf.portConnectedChanged()
        ui.nextPoll = Date.now() + 60000
        VescIf.sent = []
        t = Date.now()
        ui.statusReply(new Uint8Array(status(1, poll)), t)
        ui.statusReply(new Uint8Array(status(2, poll)), t + 100)
        ui.nextPoll = 0
        ui.tick(t + 200)
        compare(VescIf.sent.shift()[0], 0x23)
        reply([0x23, 0])
        ui.tick(Math.max(ui.nextPoll, ui.appIdPollUntil + 1))
        compare(VescIf.sent.shift()[0], 0x24)
        reply([0x24, 0, 0xff, 0, 0, 0, 0, 0])
        verify(!ui.appIdPolling)
        compare(ui.runningSlot, -1)
        compare(line.opacity, 0)
        // Older bridge timing out on 0x23 disables identity without dropping bridgeReady.
        VescIf.connected = false
        VescIf.portConnectedChanged()
        VescIf.connected = true
        VescIf.portConnectedChanged()
        ui.nextPoll = Date.now() + 60000
        VescIf.sent = []
        t = Date.now()
        ui.statusReply(new Uint8Array(status(1, poll)), t)
        ui.statusReply(new Uint8Array(status(2, poll)), t + 100)
        ui.nextPoll = 0
        ui.tick(t + 200)
        compare(VescIf.sent.shift()[0], 0x23)
        ui.tick(ui.sentAt + 3001)
        verify(ui.bridgeReady)
        verify(!ui.appIdSupported)
        compare(ui.runningSlot, -1)
        visible = false
    }
    function test_timeoutReconcilesDone() {
        probe(0, 6)
        request(0x10)
        reply([0x10,0])
        for (var i = 0; i < 32; ++i) {
            request(0x11)
            reply([0x11,i])
        }
        request(0x12)
        // Time out after sending CMD_OTA_ARM on the same open connection.
        ui.tick(ui.sentAt + 3001)
        verify(ui.failed && !ui.writeConfirmed && !ui.bridgeReady)
        verify(ui.pendingTx !== null)
        request(1)
        reply(status(5, poll))
        ui.confirming = true
        ui.startUpload()
        request(0x13)
        reply(ota(4, 0, 32, 7))
        compare(ui.phase, "idle")
        compare(ui.seenFrames, 0)
        verify(ui.writeConfirmed)
        verify(ui.pendingTx === null)
        verify(ui.lastCommit.indexOf("Slot A") >= 0)
        compare(VescIf.sent.length, 0)
    }
    function test_disconnectClearsPendingTx() {
        probe(0, 6)
        request(0x10)
        reply([0x10,0])
        for (var i = 0; i < 32; ++i) {
            request(0x11)
            reply([0x11,i])
        }
        request(0x12)
        verify(ui.pendingTx !== null)
        // Disconnect clears pendingTx so a different controller cannot reconcile it.
        VescIf.connected = false
        VescIf.portConnectedChanged()
        verify(ui.failed && !ui.writeConfirmed)
        verify(ui.pendingTx === null)
        VescIf.connected = true
        VescIf.portConnectedChanged()
        request(1)
        reply(status(5, poll))
        ui.confirming = true
        ui.startUpload()
        request(0x13)
        reply(ota(4, 0, 32, 7))
        compare(ui.phase, "probe")
        verify(!ui.writeConfirmed)
        compare(ui.lastCommit, "")
        compare(VescIf.sent.length, 0)
    }
    function test_sameVersionDifferentBytesClearsPendingTx() {
        probe(0, 6)
        request(0x10)
        reply([0x10,0])
        for (var i = 0; i < 32; ++i) {
            request(0x11)
            reply([0x11,i])
        }
        request(0x12)
        verify(ui.pendingTx !== null)
        compare(ui.pendingTx.bytes.length, 4096)
        // Mutating the previously staged image buffer must not mutate pendingTx.bytes.
        var savedByte = ui.pendingTx.bytes[200]
        ui.image[200] ^= 0xff
        compare(ui.pendingTx.bytes[200], savedByte)
        ui.tick(ui.sentAt + 3001)
        verify(ui.pendingTx !== null)
        // Re-selecting the exact same valid file keeps pendingTx.
        choose(firmware(0))
        compare(ui.version, 7)
        verify(ui.pendingTx !== null)
        // Selecting a different valid file with the same version clears pendingTx.
        choose(firmware(0x5a))
        compare(ui.version, 7)
        verify(ui.pendingTx === null)
        request(1)
        reply(status(5, poll))
        ui.confirming = true
        ui.startUpload()
        request(0x13)
        reply(ota(4, 0, 32, 7))
        compare(ui.phase, "probe")
        verify(!ui.writeConfirmed)
        compare(ui.lastCommit, "")
        compare(VescIf.sent.length, 0)
    }
    function test_armRejectionClearsPendingTx() {
        probe(1, 6)
        request(0x10)
        reply([0x10,0])
        for (var i = 0; i < 32; ++i) {
            request(0x11)
            reply([0x11,i])
        }
        request(0x12)
        reply([0x12,3])
        verify(ui.failed)
        verify(ui.pendingTx === null)
    }
    function test_watchExistingArmedBridge() {
        begin(2)
        compare(ui.bridgeTxState, 2)
        compare(ui.bridgeTxSlot, 1)
        ui.watchBridge()
        compare(ui.phase, "flash")
        verify(ui.watchingExisting)
        request(0x13)
        reply(ota(4, 1, 32, 9))
        compare(ui.phase, "idle")
        compare(ui.seenFrames, 0)
        verify(!ui.writeConfirmed)
        verify(ui.lastCommit.indexOf("Slot B") >= 0)
        verify(ui.lastCommit.indexOf("v9") >= 0)
        compare(ui.bridgeTxState, 0)
    }
    function test_clearArmedAndSendingBridge() {
        // Armed requires a second confirmation click because state may advance to Sending.
        begin(2)
        compare(ui.bridgeTxState, 2)
        ui.clearBridge()
        verify(ui.confirmClear)
        verify(ui.failed)
        verify(ui.message.indexOf("interrupt an active transfer") >= 0)
        compare(VescIf.sent.length, 0)
        ui.clearBridge()
        compare(Array.from(request(0x04)), [0x04])
        reply([0x04,0])
        compare(ui.bridgeTxState, 0)
        verify(!ui.confirmClear)
        verify(!ui.failed)

        // Sending requires a second confirmation click before resetting.
        ui.confirming = true
        ui.startUpload()
        request(0x13)
        reply(ota(3, 1, 12, 0))
        compare(ui.bridgeTxState, 3)
        ui.clearBridge()
        verify(ui.confirmClear)
        verify(ui.failed)
        verify(ui.message.indexOf("interrupt an active transfer") >= 0)
        compare(VescIf.sent.length, 0)
        ui.clearBridge()
        compare(Array.from(request(0x04)), [0x04])
        reply([0x04,0])
        compare(ui.bridgeTxState, 0)
        verify(!ui.confirmClear)
        verify(!ui.failed)
    }
    function test_flashWaitsForFreshAppBeforeReboot() {
        probe(0, 6)
        request(0x10)
        reply([0x10,0])
        for (var i = 0; i < 32; ++i) {
            request(0x11)
            reply([0x11,i])
        }
        request(0x12)
        reply([0x12,0])
        // Immediate Armed reply must not fire reboot while the loader window may still be active.
        request(0x13)
        reply(ota(2, 0, 0, 0))
        compare(ui.attempts, 0)
        verify(!ui.checkAppForReboot)
        // After the 2.5 s grace period, check CMD_STATUS for fresh app traffic first.
        ui.lastRebootAt = Date.now() - 2600
        request(0x13)
        reply(ota(2, 0, 0, 0))
        verify(ui.checkAppForReboot)
        // First status reply establishes baseline (not fresh) -> no reboot yet.
        request(1)
        reply(status(4, poll))
        verify(ui.checkAppForReboot)
        compare(ui.attempts, 0)
        // Next status reply shows fresh app frame -> sends reboot once, returns to 0x13 polling.
        request(1)
        reply(status(5, poll))
        compare(Array.from(request(2)), [2,2,5,36,245,80,86,254,86,188,3])
        reply([2,10])
        compare(ui.attempts, 1)
        verify(!ui.checkAppForReboot)
        request(0x13)
    }
    function test_stageBeforeRebootWhenIdentityKnown() {
        choose(firmware())
        request(1)
        reply(status(1, poll))
        ui.runningSlot = 1
        ui.runningVersion = 6
        ui.confirming = true
        ui.startUpload()
        request(0x13)
        reply(ota(0, 1, 0, 0))
        // Should skip probe/reboot and stage Slot A (1 - runningSlot) directly.
        compare(ui.phase, "upload")
        compare(ui.targetSlot, 0)
        compare(Array.from(request(0x10)), [0x10,0,7,0,0,0])
        reply([0x10,0])
        for (var i = 0; i < 32; ++i) {
            request(0x11)
            reply([0x11,i])
        }
        request(0x12)
        reply([0x12,0])
        compare(ui.phase, "flash")
    }
}
