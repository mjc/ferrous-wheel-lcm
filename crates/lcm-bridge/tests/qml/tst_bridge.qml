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
    property int token: 0x1234

    function init() {
        VescIf.connected = true
        VescIf.sent = []
        VescIf.sessionToken = 0
        var c = Qt.createComponent("../../package/ui.qml")
        compare(c.status, Component.Ready, c.errorString())
        ui = createTemporaryObject(c, this, {visible: false})
        verify(ui)
    }

    function sent() {
        var packet = VescIf.sent.shift()
        verify(packet !== undefined, "No packet; phase=" + ui.phase + " pending=" + ui.pending)
        return packet
    }

    function deliver(bytes) {
        VescIf.customAppDataReceived(new Uint8Array(bytes).buffer)
    }

    function openSession() {
        ui.tick(Date.now())
        compare(Array.from(sent()), [0x44, 0])
        deliver(VescIf.openSessionReply(token))
        compare(ui.sessionToken, token)
    }

    function helloReply(frames, ageMs, kind) {
        return [2, 1, frames & 255, (frames >> 8) & 255, 0, 0,
            ageMs & 255, ageMs >> 8, kind === undefined ? 0 : kind,
            0, 0, 0, 0, 0, 0, 0xff, 0, 0]
    }

    // Current 0x44 poll snapshot. The bridge requires a valid settings range
    // even when no settings operation is active.
    function snapshot(phase, state, pages, page, flags, settingsPhase, preset) {
        var b = new Array(37).fill(0)
        b[0] = 0x44; b[1] = 1; b[2] = 0
        b[3] = token & 255; b[4] = token >> 8
        b[5] = phase || 0; b[6] = state || 0; b[7] = pages || 0; b[8] = page || 0
        b[21] = settingsPhase || 0
        b[28] = preset || 0; b[29] = preset ? 40 : 100
        b[30] = 2; b[31] = 5; b[32] = 70
        b[34] = flags || 0; b[35] = 1
        return b
    }

    function ready(live) {
        openSession()
        ui.nextHello = Date.now() + 60000
        ui.nextPoll = 0
        ui.tick(Date.now())
        compare(Array.from(sent()), [0x44, 1, token & 255, token >> 8])
        deliver(snapshot(0, 0, 0, 0, live ? 1 : 0, 0, 0))
        verify(ui.bridgeReady)
        // The production poll timer can race a test case on the offscreen
        // runner. Leave each scenario at a deterministic idle boundary.
        ui.clearPending()
        ui.settingsCurrentKind = 255
        ui.settingsExpectedKind = 255
        ui.nextHello = Date.now() + 60000
        ui.nextPoll = 0
        VescIf.sent = []
    }

    function intent(kind) {
        var p = sent()
        compare(p[0], 0x44)
        compare(p[1], 3)
        compare(p[2] | (p[3] << 8), token)
        verify(p[4] > 0, "request id must be nonzero")
        compare(p[5], kind)
        return p
    }

    function intentReply(p, status) {
        var response = VescIf.intentReply(p, status)
        verify(response !== null, "intent request must match the opened session and carry a request id")
        deliver(response)
    }

    function firmware(version) {
        var file = new Uint8Array(14336)
        var view = new DataView(file.buffer)
        var base = 0x08000800, manifest = 14208
        file.set([80,86,65,80,80,48,48,52], 0)
        file.set([0xfe, 0xe7], 8)
        file.set([80,86,65,80,80,48,48,52], manifest)
        view.setUint32(manifest + 8, base, true)
        view.setUint32(manifest + 12, version || 19, true)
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

    function test_openUsesSessionAndMatchingPollToken() {
        openSession()
        ui.nextHello = Date.now() + 60000
        ui.tick(Date.now())
        var poll = sent()
        compare(Array.from(poll), [0x44, 1, token & 255, token >> 8])
        var wrongToken = snapshot(0, 0, 0, 0, 1, 0, 0)
        wrongToken[3] ^= 0xff
        deliver(wrongToken)
        verify(ui.pending, "poll reply with a different session token must be ignored")
        deliver(snapshot(0, 0, 0, 0, 1, 0, 0))
        compare(ui.pending, 0)
        verify(ui.bridgeReady && ui.live)
    }

    function test_helloStillUpdatesLivenessAfterOpen() {
        openSession()
        ui.tick(Date.now())
        compare(Array.from(sent()), [2])
        deliver(helloReply(7, 40, 1))
        compare(ui.seenFrames, 1)
        verify(ui.live)
    }

    function test_imageValidationAndSelection() {
        choose(firmware(19))
        compare(ui.version, 19)
        verify(ui.image !== null)
        var bad = firmware(19)
        bad[0] = 0
        choose(bad)
        compare(ui.image, null)
        verify(ui.fileError.indexOf(".lcm") >= 0)
    }

    function test_imageUploadUsesIntentRequestAndTokenMatchedPageAck() {
        ready(false)
        choose(firmware(19))
        verify(ui.hasSelection, "selection was not accepted: " + ui.fileError)
        verify(ui.bridgeReady, "bridge did not become ready")
        ui.confirming = true
        ui.startUpload()
        var begin = intent(0)
        compare(begin[6], 19)
        intentReply(begin, 0)
        var page = sent()
        compare(page[0], 0x44)
        compare(page[1], 2)
        compare(page[2] | (page[3] << 8), token)
        compare(page[4], 0)
        compare(page.length, 133)
        var wrongId = [0x44, 2, 0, page[2], page[3], 1]
        deliver(wrongId)
        verify(ui.pending, "page acknowledgement for another page must be ignored")
        deliver(VescIf.pageReply(page, 0))
        compare(ui.page, 1)
        compare(sent()[4], 1)
    }

    function test_embeddedUpdateArmAndSnapshotConfirmation() {
        ready(false)
        ui.embeddedVersion = 2
        ui.selectBundle()
        verify(ui.hasSelection && ui.bridgeReady)
        ui.confirming = true
        ui.startUpload()
        var arm = intent(1)
        intentReply(arm, 0)
        compare(ui.pending, 0)
        ui.nextHello = Date.now() + 60000
        ui.tick(Date.now())
        compare(Array.from(sent()), [0x44, 1, token & 255, token >> 8])
        deliver(snapshot(3, 2, 0, 0, 0, 0, 0))
        compare(ui.phase, "ready")
        verify(ui.bridgeTxState === 2)
    }

    function test_updateRecoveryAndCompletionComeFromSnapshot() {
        ready(false)
        var recovery = snapshot(4, 3, 42, 41, 0, 0, 0)
        ui.nextHello = Date.now() + 60000
        ui.tick(Date.now())
        sent()
        deliver(recovery)
        compare(ui.linkState, "Recovery mode")
        compare(ui.phase, "sending")
        ui.nextPoll = 0
        ui.tick(Date.now())
        sent()
        var done = snapshot(5, 4, 112, 111, 1, 0, 0)
        done[13] = 19
        deliver(done)
        verify(ui.writeConfirmed)
        compare(ui.lastCommit, "v19")
    }

    function test_settingsReadAndCommitUseMatchedIntentIds() {
        ready(true)
        ui.settingsRead()
        var read = intent(4)
        compare(Array.from(read.slice(6, 9)), [0, 0, 0])
        intentReply(read, 0)
        ui.nextHello = Date.now() + 60000
        ui.nextPoll = 0
        ui.tick(Date.now())
        sent()
        var loaded = snapshot(0, 0, 0, 0, 0x15, 3, 0)
        loaded[26] = 0x87; loaded[27] = 0x1f
        loaded[29] = 100; loaded[30] = 2; loaded[31] = 5; loaded[32] = 70
        loaded[36] = 255
        deliver(loaded)
        verify(ui.settingsLoaded && !ui.settingsBusy)
        ui.settingsWrite(1, 2)
        var write = intent(4)
        verify(write[4] !== read[4], "each settings intent needs a fresh request id")
        compare(Array.from(write.slice(6, 9)), [3, 1, 2])
        intentReply(write, 0)
        ui.nextPoll = 0
        ui.tick(Date.now())
        sent()
        var saved = snapshot(0, 0, 0, 0, 0x15, 3, 2)
        saved[23] = 1; saved[25] = 0; saved[26] = 0x87; saved[27] = 0x1f
        saved[36] = 255
        deliver(saved)
        compare(ui.settingsPreset, 2)
        compare(ui.settingsMessage, "Saved")
    }

    function test_staleIntentAckCannotCompleteNewRequest() {
        ready(false)
        choose(firmware(19))
        ui.confirming = true
        ui.startUpload()
        var begin = intent(0)
        var stale = [0x44, 3, 0, begin[2], begin[3], begin[4] + 1]
        deliver(stale)
        verify(ui.pending, "ack with a different request id must not clear pending intent")
        intentReply(begin, 0)
        compare(sent()[1], 2)
    }
}
