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
    function choose(file) {
        Utility.contents = file.buffer
        ui.openImage("file:///tmp/test.lcm")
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
        tryVerify(function() { return review.visible && slot.visible && slot.width > 0 })
        mouseClick(slot)
        compare(ui.selectedSlot, 1)
        mouseClick(review)
        tryVerify(function() { return ui.confirming && confirm.visible && confirm.width > 0 })
        verify(confirm.mapToItem(ui, 0, 0).y + confirm.height <= ui.height)
        mouseClick(review)
        verify(!ui.confirming)
        compare(VescIf.sent.length, 0)
        visible = false
    }
    function test_previewOnly() {
        var requested = []
        ui.bootSlotRequested.connect(function(slot) { requested.push(slot) })
        compare(ui.selectedSlot, -1)
        ui.selectSlot(0)
        ui.selectSlot(1)
        compare(requested, [0,1])
        compare(ui.selectedSlot, 1)
        compare(VescIf.sent.length, 0)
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
        ui.selectSlot(1)
        upload(0)
        reply(ota(4, 0, 32, 7))
        compare(ui.phase, "check")
        verify(ui.lastCommit.indexOf("Slot A") >= 0)
        verify(!findChild(ui, "installOrCancel").enabled)
        verify(ui.writeConfirmed)
        var start = Date.now()
        for (var i = 0; i < 6; ++i)
            ui.statusReply(new Uint8Array(status(i, poll)), start + i * 1000)
        compare(ui.phase, "idle")
        verify(ui.live && !ui.failed)
        verify(!findChild(ui, "installOrCancel").enabled)
        VescIf.connected = false
        VescIf.portConnectedChanged()
        verify(!ui.writeConfirmed)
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
        ui.tick(ui.deadline)
        verify(ui.failed && !ui.live)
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
        compare(ui.phase, "check")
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
        compare(ui.phase, "check")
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
}
