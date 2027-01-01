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
        ui.clearBridge()
        verify(ui.confirmClear && cancel.visible && !enter.visible)
        mouseClick(cancel)
        verify(!ui.confirmClear && !ui.failed && enter.visible)
        ui.clearBridge(); ui.clearBridge()
        var reset = intent(3)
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

    function test_settingsReadAndWriteTimeoutsDoNotApplyLateReplies() {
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

    function test_demoSettingsStayOfflineAndIndependent() {
        VescIf.connected = false
        VescIf.portConnectedChanged()
        ui.enterDemo()
        verify(ui.demoMode)
        compare(ui.demoPrefFlags, 0x1f)
        ui.applyDemoSetting(5, 0)
        ui.applyDemoSetting(1, 2)
        ui.applyDemoSetting(2, 4)
        ui.applyDemoSetting(3, 90)
        ui.applyDemoSetting(6, 0)
        compare(ui.demoPreset, 2)
        compare(ui.demoHeadlightPct, 40)
        compare(ui.demoIdleEffect, 4)
        compare(ui.demoRideEffect, 4)
        compare(ui.demoDutyPct, 90)
        compare(ui.demoPersonalHue, 0)
        verify(!ui.settingsLoaded)
        ui.tick(Date.now() + 10000)
        compare(VescIf.sent.length, 0)
        ui.exitDemo()
        verify(!ui.demoMode)
        compare(VescIf.sent.length, 0)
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
        ready(true)
        choose(firmware(19))
        ui.settingsRead()
        intentReply(intent(4), 0)
        ui.nextPoll = 0
        ui.tick(Date.now()); sent()
        deliver(settingsSnapshot())
        visible = true
        ui.visible = true
        var install = findChild(ui, "installOrCancel")
        verify(install.visible && install.enabled && install.height >= 44)
        for (var size of [{w: 320, h: 480}, {w: 390, h: 680}, {w: 428, h: 762}]) {
            width = size.w; height = size.h
            ui.enterDemo()
            waitForPolish(ui)
            for (var name of ["toggleLights", "toggleSound", "brightnessChoice0",
                              "barEffect", "personalColor", "dutyChoice95", "toggleIdle"]) {
                var button = findChild(ui, name)
                verify(button && button.visible && button.height > 0, name)
                var bottomRight = button.mapToItem(ui, button.width, button.height)
                verify(bottomRight.x <= ui.width && bottomRight.y <= ui.height, name)
            }
            ui.exitDemo()
        }
        width = 320; height = 480; visible = false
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
        ui.enterDemo()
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
        ui.exitDemo()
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
}
