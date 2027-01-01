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
        b[36] = 255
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

    function pollSnapshot(bytes) {
        ui.nextHello = Date.now() + 60000
        ui.nextPoll = 0
        ui.tick(Date.now())
        compare(Array.from(sent()), [0x44, 1, token & 255, token >> 8])
        deliver(bytes)
        // Keep the production timer out of the way between manually delivered
        // replies. Each test still starts real user intents and poll requests.
        ui.nextPoll = Date.now() + 60000
        ui.schedulePoll()
    }

    function loadSettings(bytes) {
        ui.settingsRead()
        var read = intent(4)
        compare(read[6], 0)
        intentReply(read, 0)
        pollSnapshot(bytes)
        verify(ui.settingsLoaded && !ui.settingsBusy)
    }

    function settingPayload(packet, kind, op, value) {
        compare(packet[5], 4)
        compare(Array.from(packet.slice(6, 9)), [kind, op, value])
    }

    function actionWithText(item, text) {
        if (!item) return null
        if (item.text === text && item.enabled !== undefined) return item
        var children = item.children || []
        for (var i = 0; i < children.length; ++i) {
            var found = actionWithText(children[i], text)
            if (found) return found
        }
        return null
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

    function settingsSnapshot(guard, prefs, preset, flags) {
        var b = snapshot(0, 0, 0, 0, flags === undefined ? 0x15 : flags, 3, preset || 0)
        b[23] = 0
        b[25] = 0
        b[26] = guard === undefined ? 0x87 : guard
        b[27] = prefs === undefined ? 0x1f : prefs
        b[28] = preset || 0
        b[29] = [100, 70, 40, 15][preset || 0]
        b[30] = 2
        b[31] = 5
        b[32] = 70
        b[33] = 0
        b[36] = 255
        return b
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
        verify(ui.bridgeReady && ui.live)
        ui.clearPending()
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

    function test_imageUploadStreamsEveryPageAndConfirmsCompletion() {
        ready(false)
        choose(firmware(19))
        verify(ui.hasSelection, "selection was not accepted: " + ui.fileError)
        verify(ui.bridgeReady, "bridge did not become ready")
        ui.confirming = true
        ui.startUpload()
        var begin = intent(0)
        compare(begin[6], 19)
        intentReply(begin, 0)
        compare(ui.phase, "upload")
        verify(ui.transferring, "the acknowledged begin must expose upload progress")
        compare(ui.progressPages, 0)
        compare(ui.message, "Uploading page 0 / 112")
        var page = sent()
        compare(page[0], 0x44)
        compare(page[1], 2)
        compare(page[2] | (page[3] << 8), token)
        compare(page[4], 0)
        compare(page.length, 133)
        compare(Array.from(page.slice(5)), Array.from(ui.image.slice(0, ui.appPageSizeBytes)))
        var wrongId = [0x44, 2, 0, page[2], page[3], 1]
        deliver(wrongId)
        verify(ui.pending, "page acknowledgement for another page must be ignored")

        // A delayed acknowledgement must not advance or retry early. Once it
        // is lost, the bridge retries the exact same page once.
        ui.tick(ui.sentAt + ui.requestTimeoutMs - 1)
        verify(ui.pending)
        compare(VescIf.sent.length, 0)
        ui.tick(ui.sentAt + ui.requestTimeoutMs)
        var retry = sent()
        compare(Array.from(retry), Array.from(page))
        compare(ui.page, 0)
        deliver(VescIf.pageReply(retry, 0))
        compare(ui.page, 1)
        compare(ui.progressPages, 1)
        verify(ui.transferring)

        compare(ui.appPageCount, 112, "the complete firmware image has 112 pages")
        for (var i = 1; i < 112; ++i) {
            page = sent()
            compare(page[4], i)
            compare(page.length, ui.appPageSizeBytes + 5)
            compare(Array.from(page.slice(5)),
                    Array.from(ui.image.slice(i * ui.appPageSizeBytes, (i + 1) * ui.appPageSizeBytes)))
            if (i === 37) {
                ui.tick(ui.sentAt + ui.requestTimeoutMs - 1)
                verify(ui.pending, "a delayed page reply must keep the current page pending")
                compare(VescIf.sent.length, 0)
            }
            deliver(VescIf.pageReply(page, 0))
            compare(ui.page, i + 1)
        }
        compare(ui.page, 112)
        verify(!ui.writeConfirmed, "page ACKs alone do not confirm installation")

        ui.nextPoll = 0
        ui.tick(Date.now())
        compare(Array.from(sent()), [0x44, 1, token & 255, token >> 8])
        var done = snapshot(5, 4, 112, 111, 1, 0, 0)
        done[13] = 19
        deliver(done)
        verify(ui.writeConfirmed && !ui.failed)
        compare(ui.lastCommit, "v19")
    }

    function test_imageUploadPageFailureDoesNotConfirm() {
        ready(false)
        choose(firmware(19))
        ui.confirming = true
        ui.startUpload()
        var begin = intent(0)
        intentReply(begin, 0)
        var page = sent()
        compare(page[4], 0)
        deliver(VescIf.pageReply(page, 3))
        verify(ui.failed && !ui.writeConfirmed)
        compare(ui.page, 0)
        compare(ui.phase, "idle")
        compare(VescIf.sent.length, 0)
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

    function test_slotBEntryIsBoundedByDeclaredBody() {
        function slotB(bodyLength, entryOffset) {
            var file = new Uint8Array(14336)
            file.fill(0xff)
            var view = new DataView(file.buffer), base = 0x08000800, manifest = 14208
            file.set([70, 87, 66, 50], 0)
            view.setUint32(4, base + entryOffset + 1, true)
            view.setUint16(8, bodyLength, true)
            file[10] = 1; file[11] = 16
            file[16] = 0xfe; file[17] = 0xe7
            var hash = 0x811c9dc5
            for (var i = 0; i < bodyLength; ++i) {
                if (i === 12) i = 16
                if (i >= bodyLength) break
                hash = Math.imul((hash ^ file[i]) >>> 0, 0x01000193) >>> 0
            }
            view.setUint32(12, hash, true)
            file.set([80, 86, 65, 80, 80, 48, 48, 52], manifest)
            view.setUint32(manifest + 8, base, true)
            view.setUint32(manifest + 12, 99, true)
            view.setUint32(manifest + 16, 32, true)
            view.setUint32(manifest + 20, base + entryOffset + 1, true)
            var sum = ui.crc(file, manifest, manifest + 24, 0)
            sum = ui.crc(file, 0, manifest, sum)
            view.setUint16(14334, sum, false)
            return file
        }
        choose(slotB(18, 18))
        compare(ui.image, null)
        verify(ui.fileError.indexOf("Invalid") >= 0)
        choose(slotB(18, 16))
        verify(ui.image !== null)
        compare(ui.version, 99)
        compare(VescIf.sent.length, 0)
    }

    function test_corruptAndFactoryImagesAreRejectedWithoutTraffic() {
        compare(ui.crc([49,50,51,52,53,54,55,56,57], 0, 9, 0), 0x31c3)
        var file = firmware(19)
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

    function test_cancelReviewAndDisconnectClearTransfer() {
        ready(false)
        choose(firmware(19))
        ui.startUpload()
        verify(!ui.busy)
        var review = findChild(ui, "installOrCancel")
        review.clicked()
        verify(ui.confirming && !ui.busy)
        review.clicked()
        verify(!ui.confirming && !ui.busy)
        compare(VescIf.sent.length, 0)

        ui.confirming = true
        ui.startUpload()
        intent(0)
        VescIf.connected = false
        VescIf.portConnectedChanged()
        verify(!ui.bridgeReady && !ui.busy && !ui.writeConfirmed)
        compare(ui.sessionToken, 0)
        compare(VescIf.sent.length, 0)
    }

    function test_lateIntentReplyAfterTimeoutCannotStartPageUpload() {
        ready(false)
        choose(firmware(19))
        ui.confirming = true
        ui.startUpload()
        var begin = intent(0)
        ui.tick(ui.sentAt + ui.requestTimeoutMs)
        verify(!ui.pending && ui.failed && !ui.writeConfirmed)
        intentReply(begin, 0) // stale request id is ignored after timeout
        compare(VescIf.sent.length, 0)
        verify(!ui.writeConfirmed)
    }

    function test_wrongConfirmedVersionFailsUpdate() {
        ready(false)
        choose(firmware(19))
        // The bridge reports an incomplete or mismatched image as its error phase.
        ui.nextPoll = 0
        ui.tick(Date.now())
        sent()
        var wrong = snapshot(6, 4, 112, 111, 0x40, 0, 0)
        wrong[13] = 18
        deliver(wrong)
        verify(ui.failed && !ui.writeConfirmed)
    }

    function test_readyDiscardConfirmationCanCancelOrReset() {
        ready(false)
        visible = true
        ui.visible = true
        ui.nextPoll = 0
        ui.tick(Date.now()); sent()
        deliver(snapshot(3, 2, 0, 0, 0, 0, 0))
        compare(ui.phase, "ready")
        var enter = findChild(ui, "enterRecovery")
        var discard = findChild(ui, "discardUpdate")
        var cancel = findChild(ui, "cancelDiscard")
        verify(enter.visible && discard.visible && !cancel.visible)
        mouseClick(enter)
        var recovery = intent(2)
        compare(recovery[5], 2)
        intentReply(recovery, 0)
        ui.nextPoll = Date.now() + 60000
        ui.schedulePoll()

        mouseClick(discard)
        verify(ui.confirmClear && cancel.visible && !enter.visible)
        mouseClick(cancel)
        verify(!ui.confirmClear && !ui.failed && enter.visible)
        mouseClick(discard)
        verify(ui.confirmClear)
        mouseClick(discard)
        var reset = intent(3)
        compare(reset[5], 3)
        intentReply(reset, 0)
        compare(ui.phase, "idle")
        verify(!ui.failed)
    }

    function test_settingsGuardBlocksWritesAndCancelIsMatchedIntent() {
        ready(true)
        ui.settingsRead()
        var read = intent(4)
        compare(read[6], 0)
        intentReply(read, 0)
        ui.nextPoll = 0
        ui.tick(Date.now()); sent()
        deliver(settingsSnapshot(0, 0x1f, 0))
        verify(ui.settingsLoaded && !ui.settingsCanWrite)
        ui.settingsWrite(6, 0)
        compare(VescIf.sent.length, 0)

        ui.settingsRead()
        var secondRead = intent(4)
        intentReply(secondRead, 0)
        ui.settingsCancel()
        var cancel = intent(5)
        compare(cancel[5], 5)
        intentReply(cancel, 0)
        verify(!ui.settingsBusy)
    }

    function test_settingsReadTimeoutDoesNotApplyLateReply() {
        ready(true)
        choose(firmware(19))
        ui.settingsRead()
        var read = intent(4)
        ui.tick(ui.sentAt + ui.requestTimeoutMs)
        verify(ui.settingsTimedOut && ui.settingsFailed && !ui.settingsLoaded)
        intentReply(read, 0)
        verify(!ui.settingsLoaded)
        compare(VescIf.sent.length, 0)
    }

    function test_settingsWriteTimeoutAndLateAckCannotReviveSave() {
        ready(true)
        loadSettings(settingsSnapshot())
        visible = true
        ui.visible = true
        ui.nextPoll = Date.now() + 60000
        ui.schedulePoll()

        var brightness = findChild(ui, "brightnessChoice2")
        verify(brightness.enabled)
        brightness.clicked()
        verify(VescIf.sent.length > 0, "brightness control did not send its settings intent")
        var write = intent(4)
        settingPayload(write, 3, 1, 2)
        ui.tick(ui.sentAt + ui.requestTimeoutMs)
        verify(ui.settingsTimedOut && ui.settingsFailed && !ui.settingsLoaded && !ui.settingsBusy)
        compare(ui.sessionToken, 0)
        intentReply(write, 0)
        verify(!ui.settingsLoaded && !ui.writeConfirmed)
        compare(VescIf.sent.length, 0)

        // A late write ACK must not satisfy a new read after the session opens again.
        ui.nextPoll = 0
        verify(ui.connected && ui.sessionToken === 0 && ui.pending === 0,
               "write timeout should leave a connected, unopened bridge")
        ui.tick(Date.now())
        verify(VescIf.sent.length > 0,
               "connected bridge did not reopen; nextPoll=" + ui.nextPoll + " pending=" + ui.pending)
        compare(Array.from(sent()), [0x44, 0])
        deliver(VescIf.openSessionReply(token))
        ui.nextHello = Date.now() + 60000
        pollSnapshot(snapshot(0, 0, 0, 0, 1, 0, 0))
        ui.settingsRead()
        verify(VescIf.sent.length > 0, "settings refresh did not send its read intent")
        var read = intent(4)
        verify(read[4] !== write[4], "the new operation must use a new request id")
        intentReply(write, 0)
        verify(ui.pending && ui.pendingSubcommand === 3 && ui.settingsBusy)
        intentReply(read, 0)
        pollSnapshot(settingsSnapshot())
        verify(ui.settingsLoaded && !ui.settingsBusy && !ui.settingsFailed)
        compare(ui.settingsPreset, 0)
        visible = false
    }

    function test_settingsControlsCommitValuesAndCancelPreview() {
        ready(true)
        loadSettings(settingsSnapshot())
        visible = true
        ui.visible = true
        ui.nextPoll = Date.now() + 60000
        ui.schedulePoll()

        var lights = findChild(ui, "toggleLights")
        var sound = findChild(ui, "toggleSound")
        var idle = findChild(ui, "toggleIdle")
        verify(lights.enabled && sound.enabled && idle.enabled)

        lights.clicked()
        var write = intent(4)
        settingPayload(write, 3, 5, 0)
        intentReply(write, 0)
        pollSnapshot(settingsSnapshot(0x87, 0x19, 0))
        verify(!ui.settingsHeadlightsOn && !ui.settingsStatusLedsOn)

        sound.clicked()
        write = intent(4)
        settingPayload(write, 3, 6, 0)
        intentReply(write, 0)
        pollSnapshot(settingsSnapshot(0x87, 0x18, 0))
        verify(!ui.settingsSoundOn)

        findChild(ui, "brightnessChoice2").clicked()
        write = intent(4)
        settingPayload(write, 3, 1, 2)
        intentReply(write, 0)
        pollSnapshot(settingsSnapshot(0x87, 0x18, 2))
        compare(ui.settingsPreset, 2)
        compare(ui.settingsHeadlightPct, 40)

        findChild(ui, "dutyChoice90").clicked()
        write = intent(4)
        settingPayload(write, 3, 3, 90)
        intentReply(write, 0)
        var savedDuty = settingsSnapshot(0x87, 0x18, 2)
        savedDuty[32] = 90
        pollSnapshot(savedDuty)
        compare(ui.settingsDutyPct, 90)

        idle.clicked()
        write = intent(4)
        settingPayload(write, 3, 4, 0)
        intentReply(write, 0)
        pollSnapshot(settingsSnapshot(0x87, 0x08, 2))
        verify(!ui.settingsIdleOn)

        var effects = findChild(ui, "effects")
        findChild(ui, "barEffect").clicked()
        tryVerify(function() { return effects.opened })
        findChild(effects.contentItem, "effectChoice4").clicked()
        var preview = intent(4)
        settingPayload(preview, 1, 2, 0x84)
        intentReply(preview, 0)
        pollSnapshot(settingsSnapshot(0x87, 0x08, 2))
        verify(ui.settingsPreviewActive)

        var cancel = actionWithText(effects.contentItem, "Cancel")
        verify(cancel, "the popup should expose its user-facing Cancel button")
        cancel.clicked()
        tryVerify(function() { return !effects.opened })
        var clear = intent(4)
        settingPayload(clear, 2, 2, 0xff)
        intentReply(clear, 0)
        pollSnapshot(settingsSnapshot(0x87, 0x08, 2))
        verify(!ui.settingsPreviewActive)
        visible = false
    }

    function test_settingsPopupQueuesCommitAndConfirmsIt() {
        ready(true)
        loadSettings(settingsSnapshot())
        visible = true
        ui.visible = true
        ui.nextPoll = Date.now() + 60000
        ui.schedulePoll()

        var popup = findChild(ui, "effects")
        findChild(ui, "barEffect").clicked()
        tryVerify(function() { return popup.opened })
        findChild(popup.contentItem, "effectChoice4").clicked()
        var preview = intent(4)
        settingPayload(preview, 1, 2, 0x84)
        var apply = findChild(popup.contentItem, "applyEffect")
        verify(apply.enabled)
        apply.clicked()
        tryVerify(function() { return !popup.opened })
        compare(ui.settingsQueued[0], 3)
        verify(ui.settingsBusy && ui.settingsPreviewCommitted)

        intentReply(preview, 6)
        var commit = intent(4)
        settingPayload(commit, 3, 2, 4)
        intentReply(commit, 0)
        var saved = settingsSnapshot(0x87, 0x1f, 0)
        saved[30] = 4
        saved[31] = 4
        pollSnapshot(saved)
        compare(ui.settingsIdleEffect, 4)
        compare(ui.settingsRideEffect, 4)
        compare(ui.settingsMessage, "Saved")
        verify(!ui.settingsBusy && ui.settingsQueued === null)
        visible = false
    }

    function test_queuedSettingsCommitFailsWhenSnapshotTurnsReadOnly() {
        ready(true)
        loadSettings(settingsSnapshot())
        visible = true
        ui.visible = true
        ui.nextPoll = Date.now() + 60000
        ui.schedulePoll()

        var popup = findChild(ui, "effects")
        findChild(ui, "barEffect").clicked()
        tryVerify(function() { return popup.opened })
        findChild(popup.contentItem, "effectChoice4").clicked()
        var preview = intent(4)
        findChild(popup.contentItem, "applyEffect").clicked()
        intentReply(preview, 0)
        var commit = intent(4)
        settingPayload(commit, 3, 2, 4)
        intentReply(commit, 0)
        var moving = settingsSnapshot(0x02, 0x1f, 0)
        moving[25] = 1
        pollSnapshot(moving)
        verify(ui.settingsLoaded && !ui.settingsCanWrite && !ui.settingsEditable)
        verify(ui.settingsFailed)
        verify(ui.settingsMessage.indexOf("moving") >= 0)
        verify(!findChild(ui, "toggleLights").enabled)
        verify(!ui.settingsPreviewActive)
        visible = false
    }

    function test_settingsSaveFailureAndUnsupportedBridgeState() {
        ready(true)
        loadSettings(settingsSnapshot())
        visible = true
        ui.visible = true
        ui.nextPoll = Date.now() + 60000
        ui.schedulePoll()

        findChild(ui, "dutyChoice90").clicked()
        var write = intent(4)
        settingPayload(write, 3, 3, 90)
        intentReply(write, 0)
        var failed = settingsSnapshot(0x07, 0x1f, 0)
        failed[25] = 8
        pollSnapshot(failed)
        verify(ui.settingsFailed && ui.settingsLoaded)
        verify(ui.settingsMessage.indexOf("survive a restart") >= 0)
        compare(ui.settingsDutyPct, 70)
        verify(!ui.settingsPrefsSaved)

        findChild(ui, "dutyChoice95").clicked()
        write = intent(4)
        settingPayload(write, 3, 3, 95)
        intentReply(write, 0)
        var unsupported = settingsSnapshot(0, 0, 0, 0x05)
        unsupported[21] = 5
        pollSnapshot(unsupported)
        verify(ui.settingsUnsupported && ui.settingsFailed)
        verify(!ui.settingsEditable && !findChild(ui, "settingsControls").visible)
        verify(findChild(ui, "settingsBanner").text.indexOf("LCM v0.0.2") >= 0)
        visible = false
    }

    function test_backgroundPollCannotSwallowSettingsControlClick() {
        ready(true)
        loadSettings(settingsSnapshot())
        visible = true
        ui.visible = true
        ui.nextHello = Date.now() + 60000
        ui.nextPoll = 0
        ui.tick(Date.now())
        var background = sent()
        compare(Array.from(background), [0x44, 1, token & 255, token >> 8])

        findChild(ui, "brightnessChoice2").clicked()
        var write = intent(4)
        settingPayload(write, 3, 1, 2)
        var stale = settingsSnapshot(0x87, 0x1f, 3)
        deliver(stale)
        verify(ui.settingsBusy && ui.pendingSubcommand === 3)
        compare(ui.settingsPreset, 0)
        intentReply(write, 0)
        pollSnapshot(settingsSnapshot(0x87, 0x1f, 2))
        compare(ui.settingsPreset, 2)
        verify(!ui.settingsBusy && ui.settingsMessage === "Saved")
        visible = false
    }

    function test_pickerReturnDuringSettingsReadKeepsSelectionAndBusyState() {
        ready(true)
        visible = true
        ui.visible = true
        ui.settingsRead()
        var read = intent(4)
        verify(ui.settingsBusy)
        choose(firmware(19)) // Native.FileDialog.accepted calls this same entrypoint.
        verify(ui.hasSelection && ui.settingsBusy)
        compare(ui.version, 19)
        var install = findChild(ui, "installOrCancel")
        verify(!install.enabled)

        intentReply(read, 0)
        pollSnapshot(settingsSnapshot())
        verify(ui.hasSelection && ui.settingsLoaded && !ui.settingsBusy)
        verify(install.enabled)
        install.clicked()
        verify(ui.confirming && !ui.busy)
        compare(VescIf.sent.length, 0)
        visible = false
    }

    function test_demoSettingsStayOfflineAndIndependent() {
        visible = true
        ui.visible = true
        VescIf.connected = false
        VescIf.portConnectedChanged()
        var toggle = findChild(ui, "demoToggle")
        verify(toggle.visible && toggle.enabled)
        toggle.clicked()
        tryVerify(function() { return ui.demoMode })
        compare(ui.demoPrefFlags, 0x1f)

        findChild(ui, "toggleLights").clicked()
        verify(!ui.settingsHeadlightsOn && !ui.settingsStatusLedsOn)
        findChild(ui, "toggleSound").clicked()
        verify(!ui.settingsSoundOn)
        findChild(ui, "toggleIdle").clicked()
        verify(!ui.settingsIdleOn)
        findChild(ui, "brightnessChoice2").clicked()
        findChild(ui, "dutyChoice90").clicked()
        compare(ui.demoPreset, 2)
        compare(ui.demoHeadlightPct, 40)
        compare(ui.demoDutyPct, 90)

        var effects = findChild(ui, "effects")
        findChild(ui, "barEffect").clicked()
        tryVerify(function() { return effects.opened })
        findChild(effects.contentItem, "effectChoice4").clicked()
        compare(ui.demoIdleEffect, 2)
        var cancel = actionWithText(effects.contentItem, "Cancel")
        verify(cancel)
        cancel.clicked()
        tryVerify(function() { return !effects.opened })
        compare(ui.demoIdleEffect, 2)

        findChild(ui, "barEffect").clicked()
        tryVerify(function() { return effects.opened })
        findChild(effects.contentItem, "effectChoice4").clicked()
        findChild(effects.contentItem, "applyEffect").clicked()
        compare(ui.demoIdleEffect, 4)
        compare(ui.demoRideEffect, 4)

        var colors = findChild(ui, "personalColorPopup")
        findChild(ui, "personalColor").clicked()
        tryVerify(function() { return colors.opened })
        findChild(colors.contentItem, "hueSwatch128").clicked()
        compare(ui.demoPersonalHue, 0)
        cancel = actionWithText(colors.contentItem, "Cancel")
        verify(cancel)
        cancel.clicked()
        tryVerify(function() { return !colors.opened })
        compare(ui.demoPersonalHue, 0)

        findChild(ui, "personalColor").clicked()
        tryVerify(function() { return colors.opened })
        findChild(colors.contentItem, "hueSwatch128").clicked()
        findChild(colors.contentItem, "applyColor").clicked()
        compare(ui.demoPersonalHue, 128)
        verify(!ui.settingsLoaded)
        ui.tick(Date.now() + 10000)
        compare(VescIf.sent.length, 0)
        toggle.clicked()
        tryVerify(function() { return !ui.demoMode })
        toggle.clicked()
        tryVerify(function() { return ui.demoMode })
        compare(ui.demoPrefFlags, 0x1f)
        compare(ui.demoPreset, 0)
        compare(ui.demoHeadlightPct, 100)
        compare(ui.demoIdleEffect, 2)
        compare(ui.demoRideEffect, 5)
        compare(ui.demoDutyPct, 80)
        compare(ui.demoPersonalHue, 0)
        toggle.clicked()
        tryVerify(function() { return !ui.demoMode })
        compare(VescIf.sent.length, 0)
        visible = false
    }

    function test_demoModeGuardedDuringUpdateAndPreservesSelection() {
        ready(false)
        choose(firmware(2))
        var selected = ui.image
        ui.confirming = true
        ui.enterDemo()
        verify(!ui.demoMode)
        ui.confirming = false
        ui.enterDemo()
        verify(ui.demoMode)
        ui.openImage("file:///tmp/other.lcm")
        verify(ui.image === selected)
        ui.startUpload()
        compare(ui.phase, "idle")
        ui.exitDemo()
        verify(!ui.demoMode && ui.image === selected)
        compare(ui.version, 2)
        compare(VescIf.sent.length, 0)
    }

    function test_compactViewportControlsRemainReachable() {
        ready(false)
        choose(firmware(19))
        VescIf.connected = false
        VescIf.portConnectedChanged()
        visible = true
        ui.visible = true
        var toggle = findChild(ui, "demoToggle")
        verify(toggle.visible && toggle.enabled && toggle.height >= 44)
        for (var size of [{w: 320, h: 480}, {w: 390, h: 680}, {w: 428, h: 762}]) {
            width = size.w; height = size.h
            waitForPolish(ui)
            toggle.clicked()
            tryVerify(function() { return ui.demoMode })
            waitForPolish(ui)
            for (var name of ["toggleLights", "toggleSound", "brightnessChoice0",
                              "barEffect", "personalColor", "dutyChoice95", "toggleIdle"]) {
                var button = findChild(ui, name)
                verify(button && button.visible && button.enabled && button.height > 0, name)
                var topLeft = button.mapToItem(ui, 0, 0)
                var bottomRight = button.mapToItem(ui, button.width, button.height)
                verify(topLeft.x >= 0 && topLeft.y >= 0
                       && bottomRight.x <= ui.width && bottomRight.y <= ui.height, name)
            }

            findChild(ui, "toggleSound").clicked()
            verify(!ui.settingsSoundOn)
            findChild(ui, "brightnessChoice2").clicked()
            compare(ui.demoHeadlightPct, 40)
            findChild(ui, "dutyChoice95").clicked()
            compare(ui.demoDutyPct, 95)

            var effects = findChild(ui, "effects")
            findChild(ui, "barEffect").clicked()
            tryVerify(function() { return effects.opened })
            verify(effects.x >= 0 && effects.x + effects.width <= ui.width
                   && effects.y >= 0 && effects.y + effects.height <= ui.height)
            findChild(effects.contentItem, "effectChoice4").clicked()
            findChild(effects.contentItem, "applyEffect").clicked()
            compare(ui.demoIdleEffect, 4)

            var colors = findChild(ui, "personalColorPopup")
            findChild(ui, "personalColor").clicked()
            tryVerify(function() { return colors.opened })
            verify(colors.x >= 0 && colors.x + colors.width <= ui.width
                   && colors.y >= 0 && colors.y + colors.height <= ui.height)
            findChild(colors.contentItem, "hueSwatch128").clicked()
            findChild(colors.contentItem, "applyColor").clicked()
            compare(ui.demoPersonalHue, 128)

            findChild(ui, "toggleIdle").clicked()
            verify(!ui.settingsIdleOn)
            toggle.clicked()
            tryVerify(function() { return !ui.demoMode })
            toggle.clicked()
            tryVerify(function() { return ui.demoMode })
            compare(ui.demoPreset, 0)
            compare(ui.demoHeadlightPct, 100)
            compare(ui.demoIdleEffect, 2)
            compare(ui.demoRideEffect, 5)
            compare(ui.demoDutyPct, 80)
            compare(ui.demoPersonalHue, 0)
            toggle.clicked()
            tryVerify(function() { return !ui.demoMode })
        }
        width = 320; height = 480; visible = false
        ui.visible = false
    }

    function test_hueBarPointerAndKeyboardInput() {
        ready(true)
        ui.settingsRead()
        intentReply(intent(4), 0)
        ui.nextPoll = 0
        ui.tick(Date.now()); sent()
        deliver(settingsSnapshot())
        visible = true; ui.visible = true
        var popup = findChild(ui, "personalColorPopup")
        findChild(ui, "personalColor").clicked()
        tryVerify(function() { return popup.opened })
        var hue = findChild(popup.contentItem, "hueBar")
        verify(hue && hue.width > 40)
        mouseClick(hue, Math.round(hue.width / 2), Math.round(hue.height / 2))
        verify(ui.settingsDraftHue > 100 && ui.settingsDraftHue < 155)
        var preview = intent(4)
        compare(preview[6], 1)
        compare(preview[8], ui.settingsDraftHue)
        intentReply(preview, 0)
        pollSnapshot(settingsSnapshot())

        hue.forceActiveFocus()
        keyClick(Qt.Key_Right)
        compare(ui.settingsDraftHue, 132)
        var right = intent(4)
        settingPayload(right, 1, 8, 132)
        intentReply(right, 0)
        pollSnapshot(settingsSnapshot())
        keyClick(Qt.Key_Left)
        compare(ui.settingsDraftHue, 128)
        var left = intent(4)
        settingPayload(left, 1, 8, 128)
        intentReply(left, 0)
        pollSnapshot(settingsSnapshot())
        popup.close()
        visible = false
    }

    function test_updateSnapshotLoadsAndFinishesRideAnimation() {
        ready(false)
        visible = true; ui.visible = true
        var hero = findChild(ui, "trailHero")
        verify(hero && !hero.rideLoaded && !hero.rideRunning)
        ui.nextPoll = 0
        ui.tick(Date.now()); sent()
        deliver(snapshot(4, 3, 0, 0, 0, 0, 0))
        tryVerify(function() { return hero.rideLoaded && hero.rideRunning })
        ui.nextPoll = 0
        ui.tick(Date.now()); sent()
        var done = snapshot(5, 4, 112, 111, 1, 0, 0)
        done[13] = 2
        deliver(done)
        tryVerify(function() { return ui.writeConfirmed && hero.completed })
        verify(ui.writeConfirmed && hero.completed && !ui.failed)
        VescIf.connected = false
        VescIf.portConnectedChanged()
        verify(!hero.rideLoaded && !hero.rideRunning && !hero.finishMode)
        visible = false
    }

    function test_preflightWatchesArmedSessionWithoutStartingAnotherUpdate() {
        ready(false)
        ui.nextPoll = 0
        ui.tick(Date.now()); sent()
        deliver(snapshot(0, 2, 0, 0, 0, 0, 0))
        ui.clearPending()
        ui.nextPoll = Date.now() + 60000
        VescIf.sent = []
        choose(firmware(19))
        ui.confirming = true
        ui.startUpload()
        verify(!ui.pending, "preflight busy=" + ui.busy + " pending=" + ui.pending
               + " tx=" + ui.bridgeTxState + " phase=" + ui.phase)
        compare(VescIf.sent.length, 0)
        ui.watchBridge()
        compare(ui.sessionToken, 0)
        ui.tick(Date.now())
        compare(Array.from(sent()), [0x44, 0])
        deliver(VescIf.openSessionReply(token))
        ui.nextPoll = 0
        ui.tick(Date.now())
        sent()
        deliver(snapshot(0, 2, 0, 0, 3, 0, 0))
        verify(ui.watchingExisting)
        verify(!ui.writeConfirmed && !ui.failed)
        compare(VescIf.sent.length, 0)
    }

    function test_wrongPageAckIsIgnoredAndDoesNotAdvanceUpload() {
        ready(false)
        choose(firmware(19))
        ui.confirming = true
        ui.startUpload()
        var begin = intent(0)
        intentReply(begin, 0)
        var page = sent()
        var wrongPage = VescIf.pageReply(page, 0)
        wrongPage[5] = 1
        deliver(wrongPage)
        compare(ui.page, 0)
        verify(ui.pending, "ack for another page must leave the current page pending")
        deliver(VescIf.pageReply(page, 0))
        compare(ui.page, 1)
        verify(ui.pending)
    }

    function test_staleHelloFrameDoesNotMarkLcmLive() {
        openSession()
        ui.nextHello = 0
        ui.tick(Date.now())
        compare(Array.from(sent()), [2])
        deliver(helloReply(42, 1500, 1))
        verify(ui.bridgeReady && !ui.live && !ui.lcmSeen)
        compare(ui.seenFrames, 0)
        ui.nextHello = 0
        ui.nextPoll = 0
        ui.tick(Date.now())
        compare(Array.from(sent()), [2])
        deliver(helloReply(43, 120, 1))
        verify(ui.live && ui.lcmSeen)
        compare(ui.seenFrames, 1)
    }

    function test_slowHelloReplyIsFollowedByActiveSnapshotPoll() {
        openSession()
        var helloSentAt = 10000
        ui.nextHello = 0
        ui.nextPoll = 0
        ui.tick(helloSentAt)
        compare(Array.from(sent()), [2])

        // The 200 ms reply arrives after the 150 ms waiting interval.
        ui.clearPending()
        ui.helloReply(new Uint8Array(helloReply(7, 40, 1)), helloSentAt + 200)
        ui.tick(helloSentAt + 200)
        compare(Array.from(sent()), [0x44, 1, token & 255, token >> 8])
        deliver(snapshot(1, 1, 0, 7, 0, 0, 0))
        compare(ui.phase, "upload")
        compare(ui.page, 7)
        compare(ui.message, "Uploading page 7 / 112")
    }

    function test_firstInstallWarningTracksFreshTrafficAndReconnect() {
        visible = true
        ui.visible = true
        var warning = findChild(ui, "firstInstallWarning")
        verify(warning)
        ui.helloReply(new Uint8Array(helloReply(42, 1500, 1)), 1000)
        verify(!ui.lcmSeen && !ui.showInstallHint && !warning.visible)
        ui.helloReply(new Uint8Array(helloReply(42, 1500, 1)), 3999)
        verify(!ui.lcmSeen && !ui.showInstallHint && !warning.visible)
        ui.helloReply(new Uint8Array(helloReply(42, 1500, 1)), 4000)
        verify(!ui.lcmSeen && ui.showInstallHint && warning.visible)
        ui.helloReply(new Uint8Array(helloReply(43, 40, 1)), 4001)
        verify(ui.lcmSeen && !ui.showInstallHint && !warning.visible)
        VescIf.connected = false
        VescIf.portConnectedChanged()
        VescIf.connected = true
        VescIf.portConnectedChanged()
        verify(!ui.lcmSeen && !ui.showInstallHint && !warning.visible)
        visible = false
    }

    function test_malformedSettingsSnapshotFailsClosed() {
        ready(true)
        ui.settingsRead()
        var read = intent(4)
        intentReply(read, 0)
        ui.nextPoll = 0
        ui.tick(Date.now()); sent()
        var invalid = settingsSnapshot()
        invalid[29] = 101
        deliver(invalid)
        verify(!ui.settingsLoaded && ui.failed)
        verify(ui.message.indexOf("Unexpected bridge state") >= 0)
    }

    function test_demoBlocksBridgeActionsAndKeepsRealSelection() {
        ready(false)
        choose(firmware(2))
        var selected = ui.image
        ui.enterDemo()
        verify(ui.demoMode)
        ui.watchBridge()
        ui.clearBridge()
        ui.enterRecovery()
        ui.startUpload()
        ui.tick(Date.now() + 10000)
        compare(VescIf.sent.length, 0)
        verify(ui.image === selected && !ui.writeConfirmed)
        ui.exitDemo()
        verify(!ui.demoMode && ui.image === selected)
    }

    function test_demoEffectAndHuePopupsApplyLocally() {
        visible = true
        ui.visible = true
        findChild(ui, "demoToggle").clicked()
        tryVerify(function() { return ui.demoMode })
        var effectPopup = findChild(ui, "effects")
        findChild(ui, "barEffect").clicked()
        tryVerify(function() { return effectPopup.opened })
        findChild(effectPopup.contentItem, "effectChoice4").clicked()
        findChild(effectPopup.contentItem, "applyEffect").clicked()
        compare(ui.demoIdleEffect, 4)
        compare(ui.demoRideEffect, 4)

        var colorPopup = findChild(ui, "personalColorPopup")
        findChild(ui, "personalColor").clicked()
        tryVerify(function() { return colorPopup.opened })
        findChild(colorPopup.contentItem, "hueSwatch128").clicked()
        findChild(colorPopup.contentItem, "applyColor").clicked()
        compare(ui.demoPersonalHue, 128)
        compare(VescIf.sent.length, 0)
        findChild(ui, "demoToggle").clicked()
        tryVerify(function() { return !ui.demoMode })
        visible = false
    }

    function test_disconnectAbortsRideAndClearsCompletion() {
        ready(false)
        visible = true; ui.visible = true
        var hero = findChild(ui, "trailHero")
        ui.nextPoll = 0
        ui.tick(Date.now()); sent()
        deliver(snapshot(4, 3, 25, 24, 0, 0, 0))
        tryVerify(function() { return hero.rideLoaded && hero.rideRunning })
        VescIf.connected = false
        VescIf.portConnectedChanged()
        verify(!hero.rideLoaded && !hero.rideRunning && !hero.finishMode)
        verify(!ui.bridgeReady && !ui.writeConfirmed)
        visible = false
    }

    function test_embeddedArmRejectLeavesUpdateUnconfirmed() {
        ready(false)
        ui.embeddedVersion = 2
        ui.selectBundle()
        ui.confirming = true
        ui.startUpload()
        var arm = intent(1)
        intentReply(arm, 3)
        verify(ui.failed && !ui.writeConfirmed && ui.hasSelection)
        compare(ui.phase, "idle")
        compare(VescIf.sent.length, 0)
    }

    function test_settingsCancelInvalidatesOutstandingReadReply() {
        ready(true)
        ui.settingsRead()
        var read = intent(4)
        ui.settingsCancel()
        var cancel = intent(5)
        intentReply(cancel, 0)
        intentReply(read, 0) // out-of-order late reply must not revive the cancelled read
        verify(!ui.settingsBusy && !ui.settingsLoaded && ui.settingsFailed)
        compare(VescIf.sent.length, 0)
    }
    function test_installEnablesUartAndVerifiesReadback() {
        VescIf.configReads = 0
        VescIf.configWrites = 0
        VescIf.appConf.app = 0
        VescIf.appConf.baud = 9600
        ui.enableUartAfterInstall()
        compare(VescIf.configReads, 1)
        VescIf.appConf.updated()
        compare(VescIf.appConf.app, 3)
        compare(VescIf.appConf.baud, 115200)
        compare(VescIf.configWrites, 1)
        VescIf.ackReceived("App config write OK")
        compare(VescIf.configReads, 2)
        VescIf.appConf.updated()
        compare(ui.message, "Firmware installed. UART enabled.")
    }

    function test_installPreservesPpmAndRejectsUnsupportedMode() {
        VescIf.configWrites = 0
        VescIf.appConf.app = 1
        VescIf.appConf.baud = 115200
        ui.enableUartAfterInstall()
        VescIf.appConf.updated()
        compare(VescIf.appConf.app, 4)
        compare(VescIf.configWrites, 1)
        ui.uartConfigPhase = ""
        VescIf.appConf.app = 6
        ui.enableUartAfterInstall()
        VescIf.appConf.updated()
        compare(VescIf.appConf.app, 6)
        compare(VescIf.configWrites, 1)
        compare(ui.message, "Firmware installed. Enable UART in VESC app settings.")
        verify(ui.uartStatusVisible)
    }

    function test_confirmedInstallStartsUartSetupOnce() {
        VescIf.configReads = 0
        VescIf.configWrites = 0
        VescIf.appConf.app = 3
        VescIf.appConf.baud = 115200
        ui.uiPhase = ui.uiPhaseCode.done
        ui.watchingExisting = false
        ui.showUpdatePhase(ui.uiPhaseCode.sending)
        compare(VescIf.configReads, 1)
        verify(ui.uartStatusVisible)
        VescIf.appConf.updated()
        compare(VescIf.configWrites, 0)
        compare(ui.message, "Firmware installed. UART enabled.")
        verify(ui.uartStatusVisible)
        ui.showUpdatePhase(ui.uiPhaseCode.done)
        compare(VescIf.configReads, 1)
    }

}
