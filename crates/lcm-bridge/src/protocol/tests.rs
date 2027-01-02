use super::*;
use crate::state::SettingsPhase;
use crate::ui_session::{UiUpdateError, UiUpdatePhase};
use lcm_protocol::PAGE_SIZE;
use lcm_protocol::bridge::{UPDATE_STATUS_REPLY_LEN, UpdateStatus};
use lcm_protocol::update as layout;
use std::{format, string::ToString};

const UI_FLAG_SETTINGS_ATTEMPTED: u8 = 1 << 2;

const UI_QML: &str = include_str!("../../package/ui.qml");

fn assert_qml_property(name: &str, value: impl std::fmt::Display) {
    assert_qml_property_in(UI_QML, name, &value.to_string());
}

fn assert_qml_property_in(source: &str, name: &str, value: &str) {
    let property = format!("readonly property int {name}: {value}");
    assert!(
        source.lines().any(|line| line.trim() == property),
        "ui.qml is missing exact property `{property}`"
    );
}

fn assert_qml_object_field(object: &str, name: &str, value: impl std::fmt::Display) {
    assert_qml_object_field_in(UI_QML, object, name, &value.to_string());
}

fn assert_qml_object_field_in(source: &str, object: &str, name: &str, value: &str) {
    let declaration = format!("readonly property var {object}:");
    let start = source
        .find(&declaration)
        .unwrap_or_else(|| panic!("ui.qml is missing `{declaration}`"));
    let tail = &source[start..];
    let (_, tail) = tail
        .split_once("({")
        .unwrap_or_else(|| panic!("ui.qml object `{object}` has no opening `({{`"));
    let end = tail
        .find("})")
        .unwrap_or_else(|| panic!("ui.qml object `{object}` is not closed"));
    let found = tail[..end]
        .split(',')
        .filter_map(|part| part.split_once(':'))
        .any(|(field_name, field_value)| field_name.trim() == name && field_value.trim() == value);
    assert!(
        found,
        "ui.qml `{object}` is missing exact `{name}: {value}`"
    );
}

fn qml_object_offset(source: &str, object: &str, name: &str) -> usize {
    let declaration = format!("readonly property var {object}:");
    let start = source
        .find(&declaration)
        .expect("QML offset object is present");
    let tail = &source[start..];
    let (_, tail) = tail.split_once("({").expect("QML offset object opens");
    let end = tail.find("})").expect("QML offset object closes");
    let value = tail[..end]
        .split(',')
        .filter_map(|part| part.split_once(':'))
        .find_map(|(field, value)| (field.trim() == name).then_some(value.trim()))
        .expect("QML offset field is present");
    value.strip_prefix("0x").map_or_else(
        || value.parse().expect("decimal QML offset"),
        |hex| usize::from_str_radix(hex, 16).expect("hexadecimal QML offset"),
    )
}

#[test]
fn encode_ack_and_status_enforces_bounds_without_panicking() {
    let mut ack = [0xa5_u8; ACK_LEN];
    assert_eq!(encode_ack(&mut ack, CMD_UPDATE_RESET, 0), ACK_LEN);
    assert_eq!(ack, [CMD_UPDATE_RESET, 0]);

    let status = StatusSnapshot {
        uart_status: UartStatus::Ready,
        rx_bytes: 0x0102_0304,
        tx_bytes: 0x0506_0708,
        rx_frames: 0x090a_0b0c,
        last_frame: &[0x02, 0x01, 0xaa, 0xbb, 0xcc, 0x03],
        last_frame_len: 6,
    };
    let mut tiny = [0xa5_u8; STATUS_HEADER_LEN + 5];
    assert_eq!(encode_status(&mut tiny, &status), None);
    assert!(tiny.iter().all(|&b| b == 0xa5));

    let mut exact = [0xa5_u8; STATUS_HEADER_LEN + 6];
    assert_eq!(encode_status(&mut exact, &status), Some(exact.len()));
    assert_eq!(
        exact,
        [
            CMD_STATUS,
            UartStatus::Ready.id(),
            0x04,
            0x03,
            0x02,
            0x01,
            0x08,
            0x07,
            0x06,
            0x05,
            0x0c,
            0x0b,
            0x0a,
            0x09,
            6,
            0x02,
            0x01,
            0xaa,
            0xbb,
            0xcc,
            0x03,
        ]
    );
}

#[test]
fn update_status_command_encodes_live_staging_and_preflights_reply() {
    let mut bridge = BridgeState::new();
    let packet = [CMD_UPDATE_STATUS];
    let mut short = [0xa5_u8; UPDATE_STATUS_REPLY_LEN - 1];
    assert_eq!(handle_command(&mut bridge, &packet, &mut short), None);
    assert!(short.iter().all(|&b| b == 0xa5));

    let mut reply = [0xa5_u8; UPDATE_STATUS_REPLY_LEN + 2];
    assert_eq!(
        handle_command(&mut bridge, &packet, &mut reply),
        Some(UPDATE_STATUS_REPLY_LEN)
    );
    assert_eq!(
        &reply[..UPDATE_STATUS_REPLY_LEN],
        &[CMD_UPDATE_STATUS, 0, 0, 0xff, 0, 0, 0, 0, 0, 0, 0, 0]
    );

    let image = crate::support::fallback(4);
    bridge
        .update_arm_fallback(image, lcm_protocol::crc(image))
        .unwrap();
    let current_version = 0x1234_5678_u32;
    let mut request = [0_u8; layout::REQUEST_LEN];
    request[2..7].copy_from_slice(&layout::FRAME_PREFIX);
    request[8] = 9;
    request[9..13].copy_from_slice(&current_version.to_le_bytes());
    assert!(vesc_protocol::seal_short_frame(&mut request));
    let mut tx = [0_u8; MAX_TX_CHUNK];
    let mut offset = 0;
    let crate::state::TxAction::SendPage { generation, page } =
        bridge.process_rx_until_action(&request, &mut offset, &mut tx)
    else {
        panic!("expected an armed update to serve the requested page");
    };
    bridge.record_update_sent(
        generation,
        page,
        u16::try_from(layout::RESPONSE_LEN).unwrap(),
    );
    assert_eq!(
        handle_command(&mut bridge, &packet, &mut reply),
        Some(UPDATE_STATUS_REPLY_LEN)
    );
    assert_eq!(
        &reply[..UPDATE_STATUS_REPLY_LEN],
        &[
            CMD_UPDATE_STATUS,
            3,
            1,
            9,
            0x78,
            0x56,
            0x34,
            0x12,
            0,
            0,
            0,
            0
        ]
    );
    assert_eq!(&reply[UPDATE_STATUS_REPLY_LEN..], &[0xa5, 0xa5]);
    assert_eq!(
        UpdateStatus::decode(&reply[..UPDATE_STATUS_REPLY_LEN]),
        Ok(bridge.update_snapshot())
    );
}

#[test]
fn enum_wire_codes_match_protocol() {
    assert_eq!(u8::from(UartStatus::NotStarted), 0);
    assert_eq!(u8::from(UartStatus::Ready), 1);
    assert_eq!(u8::from(UartStatus::Unavailable), 2);
    assert_eq!(u8::from(UartStatus::Busy), 3);
    assert_eq!(u8::from(UartStatus::Rejected), 4);

    assert_eq!(u8::from(OtaState::Idle), 0);
    assert_eq!(u8::from(OtaState::Loading), 1);
    assert_eq!(u8::from(OtaState::Armed), 2);
    assert_eq!(u8::from(OtaState::Sending), 3);
    assert_eq!(u8::from(OtaState::Done), 4);
    assert_eq!(u8::from(OtaState::Error), 5);

    assert!(!OtaState::Idle.is_active());
    assert!(!OtaState::Loading.is_active());
    assert!(OtaState::Armed.is_active());
    assert!(OtaState::Sending.is_active());
    assert!(!OtaState::Done.is_active());
    assert!(!OtaState::Error.is_active());

    assert_eq!(
        UartStatus::from_error(UartError::Unavailable),
        UartStatus::Unavailable
    );
    assert_eq!(UartStatus::from_error(UartError::Busy), UartStatus::Busy);
    assert_eq!(
        UartStatus::from_error(UartError::Rejected),
        UartStatus::Rejected
    );
    assert_eq!(
        UartStatus::from_error(UartError::BufferTooLong),
        UartStatus::Rejected
    );
    assert_eq!(
        UartStatus::from_error(UartError::InvalidRead),
        UartStatus::Rejected
    );
}

#[test]
fn qml_source_contract_command_and_layout_constants_match_rust_protocol() {
    for (name, value) in [
        ("none", UiUpdateError::None.id()),
        ("firmwareFailed", UiUpdateError::FirmwareFailed.id()),
        ("versionMismatch", UiUpdateError::VersionMismatch.id()),
        ("unconfirmed", UiUpdateError::Unconfirmed.id()),
        ("interrupted", UiUpdateError::Interrupted.id()),
    ] {
        assert_qml_object_field("updateErrorCode", name, value);
    }
    assert_qml_object_field("uiPollFlag", "updateErrorShift", 5);
    assert_qml_object_field("uiPollFlag", "updateErrorMask", "0xe0");
    for (name, value) in [
        ("status", CMD_STATUS),
        ("hello", CMD_HELLO),
        ("updateBegin", CMD_UPDATE_BEGIN),
        ("updatePage", CMD_UPDATE_PAGE),
        ("updateArm", CMD_UPDATE_ARM),
        ("updateStatus", CMD_UPDATE_STATUS),
        ("enterRecovery", CMD_UPDATE_ENTER_OTA),
        ("updateReset", CMD_UPDATE_RESET),
        ("updateEmbedded", CMD_UPDATE_EMBEDDED),
        ("settingsGet", CMD_SETTINGS_GET),
        ("settingsSet", CMD_SETTINGS_SET),
        ("settingsPoll", CMD_SETTINGS_POLL),
        ("settingsCancel", CMD_SETTINGS_CANCEL),
        ("ui", CMD_UI_SESSION),
    ] {
        assert_qml_object_field("cmd", name, format_args!("0x{value:02x}"));
    }

    assert_qml_property("appPageCount", layout::APP_PAGES_U8);
    assert_qml_property("appPageSizeBytes", PAGE_SIZE);
    assert_qml_property("appSlotSizeBytes", layout::APP_SLOT_SIZE);
    assert_qml_property("appManifestOffsetBytes", layout::APP_BODY_SIZE);
    assert_qml_property("appBaseAddress", format_args!("0x{:08x}", layout::APP_BASE));
    assert_qml_property("updateStatusReplyLength", UPDATE_STATUS_REPLY_LEN);
    assert_qml_property("helloReplyLength", HELLO_LEN);
    assert_qml_property("settingsReplyLength", SETTINGS_ACK_LEN);
    assert_qml_property("settingsPollReplyLength", SETTINGS_POLL_LEN);
    assert_qml_property("uiPollReplyLength", UI_POLL_REPLY_LEN);
    assert_qml_property("embeddedInfoReplyLength", EMBEDDED_INFO_LEN);
    assert_qml_property("statusHeaderLength", STATUS_HEADER_LEN);
    assert_qml_property("maxCapturedFrameLength", MAX_CAPTURED_FRAME);
    assert_qml_property("liveFrameMaxAgeMs", LIVE_FRAME_MAX_AGE_MS);
    assert_qml_property(
        "maxBrightnessPercent",
        lcm_protocol::settings::BRIGHTNESS_MAX_PCT,
    );
    assert_qml_property(
        "headlightPresetCount",
        lcm_protocol::settings::HEADLIGHT_PRESET_COUNT,
    );
    assert_qml_property("effectCount", lcm_protocol::settings::EFFECT_COUNT);
    assert_qml_property("minimumDutyPercent", lcm_protocol::settings::DUTY_ALARM_MIN);
    assert_qml_property("maximumDutyPercent", lcm_protocol::settings::DUTY_ALARM_MAX);
    for (name, offset) in [
        ("appBase", layout::MANIFEST_APP_BASE_OFFSET),
        ("version", layout::MANIFEST_VERSION_OFFSET),
        ("bodySize", layout::MANIFEST_BODY_SIZE_OFFSET),
        ("entryPc", layout::MANIFEST_ENTRY_PC_OFFSET),
        ("fieldsLength", layout::MANIFEST_FIELDS_LEN),
        ("crc", layout::MANIFEST_CRC_OFFSET),
    ] {
        assert_qml_object_field("manifestOffset", name, offset);
    }
    for (name, offset) in [
        ("entryPc", layout::BL_ENTRY_PC_OFFSET),
        ("bodyLength", layout::BL_BODY_LEN_OFFSET),
        ("checksum", layout::BL_FNV_OFFSET),
    ] {
        assert_qml_object_field("bootloaderOffset", name, offset);
    }
    assert_qml_property("appCodeOffsetBytes", layout::APP_CODE_OFFSET);
    assert_qml_property("minimumAppBodySizeBytes", layout::MIN_APP_LEN);
    assert_qml_property("minimumBootloaderImageSizeBytes", layout::BL_MIN_LEN);
    assert_qml_property("bootloaderHeaderSizeBytes", layout::BL_HEADER_LEN);
}

#[test]
fn qml_source_contract_status_codes_match_rust_protocol() {
    for (name, value) in [
        ("notStarted", u8::from(UartStatus::NotStarted)),
        ("ready", u8::from(UartStatus::Ready)),
        ("unavailable", u8::from(UartStatus::Unavailable)),
        ("busy", u8::from(UartStatus::Busy)),
        ("rejected", u8::from(UartStatus::Rejected)),
    ] {
        assert_qml_object_field("uartStatusCode", name, value);
    }
    for (name, value) in [
        ("none", u8::from(FrameKind::None)),
        ("app", u8::from(FrameKind::App)),
        ("loader", u8::from(FrameKind::Loader)),
    ] {
        assert_qml_object_field("frameKindCode", name, value);
    }
    for (name, value) in [
        ("idle", u8::from(OtaState::Idle)),
        ("loading", u8::from(OtaState::Loading)),
        ("armed", u8::from(OtaState::Armed)),
        ("sending", u8::from(OtaState::Sending)),
        ("done", u8::from(OtaState::Done)),
        ("error", u8::from(OtaState::Error)),
    ] {
        assert_qml_object_field("updateStateCode", name, value);
    }
    for (name, value) in [
        ("queued", u8::from(SettingsAck::Queued)),
        ("busyUpdate", u8::from(SettingsAck::BusyOta)),
        ("busyRequest", u8::from(SettingsAck::BusyRequest)),
        ("uartUnavailable", u8::from(SettingsAck::UartUnavailable)),
        ("notRead", u8::from(SettingsAck::NotRead)),
        ("invalidValue", u8::from(SettingsAck::InvalidValue)),
        ("notRequested", u8::from(SettingsAck::NotRequested)),
    ] {
        assert_qml_object_field("settingsReplyCode", name, value);
    }
    for (name, value) in [
        ("idle", u8::from(SettingsPhase::Idle)),
        ("queued", u8::from(SettingsPhase::Queued)),
        ("waitingReply", u8::from(SettingsPhase::WaitingReply)),
        ("done", u8::from(SettingsPhase::Done)),
        ("timeout", u8::from(SettingsPhase::Timeout)),
        ("unsupported", u8::from(SettingsPhase::Unsupported)),
    ] {
        assert_qml_object_field("settingsPollPhaseCode", name, value);
    }
}

#[test]
fn ui_reply_codes_match_rust_protocol() {
    for (name, value) in [
        ("ok", lcm_protocol::settings::SettingsStatus::Ok),
        (
            "notStationary",
            lcm_protocol::settings::SettingsStatus::NotStationary,
        ),
        (
            "staleTelemetry",
            lcm_protocol::settings::SettingsStatus::StaleTelemetry,
        ),
        ("locked", lcm_protocol::settings::SettingsStatus::Locked),
        (
            "padsActive",
            lcm_protocol::settings::SettingsStatus::PadsActive,
        ),
        (
            "menuActive",
            lcm_protocol::settings::SettingsStatus::MenuActive,
        ),
        (
            "faultActive",
            lcm_protocol::settings::SettingsStatus::FaultActive,
        ),
        (
            "invalidValue",
            lcm_protocol::settings::SettingsStatus::InvalidValue,
        ),
        (
            "saveFailed",
            lcm_protocol::settings::SettingsStatus::SaveFailed,
        ),
    ] {
        assert_qml_object_field("settingsStatusCode", name, u8::from(value));
    }
}

#[test]
fn qml_source_contract_settings_protocol_constants_match_rust() {
    use lcm_protocol::settings::{self, SettingsOp};

    for (name, value) in [
        ("get", SettingsOp::Get.id()),
        ("setBrightness", SettingsOp::SetBrightness.id()),
        ("setBarEffect", SettingsOp::SetBarEffect.id()),
        ("setDutyAlarm", SettingsOp::SetDutyAlarm.id()),
        ("setIdleTimeout", SettingsOp::SetIdleTimeout.id()),
        ("setLights", SettingsOp::SetLights.id()),
        ("setSound", SettingsOp::SetSound.id()),
        ("setPersonalColor", SettingsOp::SetPersonalColor.id()),
        (
            "previewPersonalColor",
            SettingsOp::PreviewPersonalColor.id(),
        ),
    ] {
        assert_qml_object_field("settingsOpCode", name, value);
    }
    for (name, value) in [
        ("canWrite", settings::GUARD_CAN_WRITE),
        ("telemetryFresh", settings::GUARD_TELEMETRY_FRESH),
        ("stationary", settings::GUARD_STATIONARY),
        ("locked", settings::GUARD_LOCKED),
        ("padsActive", settings::GUARD_PADS_ACTIVE),
        ("menuActive", settings::GUARD_MENU_ACTIVE),
        ("faultActive", settings::GUARD_FAULT_ACTIVE),
        ("prefsSaved", settings::GUARD_PREFS_SAVED),
    ] {
        assert_qml_object_field("settingsGuardFlag", name, format_args!("0x{value:02x}"));
    }
    for (name, value) in [
        ("beep", settings::PREF_BEEP),
        ("headlights", settings::PREF_HEADLIGHTS),
        ("statusLeds", settings::PREF_STATUS_LEDS),
        ("dutyAlerts", settings::PREF_DUTY_ALERTS),
        ("idleTimeout", settings::PREF_IDLE_TIMEOUT),
    ] {
        assert_qml_object_field("settingsPrefFlag", name, format_args!("0x{value:02x}"));
    }
    for (name, value) in [
        ("lcmLive", 1_u8),
        ("watchingExisting", 1 << 1),
        ("settingsAttempted", UI_FLAG_SETTINGS_ATTEMPTED),
        ("previewUnsupported", 1 << 3),
        ("settingsLoaded", 1 << 4),
    ] {
        assert_qml_object_field("uiPollFlag", name, format_args!("0x{value:02x}"));
    }
    assert_qml_property(
        "settingsPreviewFlag",
        format_args!("0x{:02x}", settings::BAR_EFFECT_PREVIEW_FLAG),
    );
    assert_qml_property(
        "settingsClearPreviewValue",
        format_args!("0x{:02x}", settings::BAR_EFFECT_CLEAR_PREVIEW),
    );
    assert_qml_property(
        "settingsPrefFlagsMask",
        format_args!("0x{:02x}", settings::PREF_FLAGS_MASK),
    );
    assert_qml_object_field("settingsKindCode", "none", 0xff);

    let mutated = UI_QML.replace("setBarEffect: 2", "setBarEffect: 9");
    assert!(
        std::panic::catch_unwind(|| {
            assert_qml_object_field_in(&mutated, "settingsOpCode", "setBarEffect", "2");
        })
        .is_err()
    );
}

#[test]
fn qml_source_contract_request_offsets_and_header_lengths_match_rust() {
    assert_qml_property("uiIntentHeaderLength", UI_INTENT_ACK_LEN);
    assert_qml_property("uiPageHeaderLength", UI_PREFIX_LEN);
    for (request_name, expected) in [
        ("command", 0),
        ("subcommand", 1),
        ("sessionTokenLow", 2),
        ("sessionTokenHigh", 3),
    ] {
        assert_eq!(
            qml_object_offset(UI_QML, "uiRequestOffset", request_name),
            expected
        );
    }
    for (reply_name, expected) in [
        ("command", 0),
        ("subcommand", 1),
        ("sessionTokenLow", 3),
        ("sessionTokenHigh", 4),
    ] {
        assert_eq!(
            qml_object_offset(UI_QML, "uiReplyOffset", reply_name),
            expected
        );
    }
    for (name, expected) in [
        ("requestId", 4),
        ("intentKind", 5),
        ("page", 4),
        ("intentPayload", UI_INTENT_ACK_LEN),
        ("pageData", UI_PREFIX_LEN),
    ] {
        assert_eq!(qml_object_offset(UI_QML, "uiRequestOffset", name), expected);
    }
    let mutated = UI_QML.replace("pageData: 5", "pageData: 4");
    assert!(
        std::panic::catch_unwind(|| {
            assert_eq!(
                qml_object_offset(&mutated, "uiRequestOffset", "pageData"),
                UI_PREFIX_LEN
            );
        })
        .is_err()
    );
}

#[test]
fn qml_source_offsets_select_expected_hello_reply_bytes() {
    let hello = HelloSnapshot {
        uart_status: UartStatus::Ready,
        rx_frames: 0x4433_2211,
        rx_age_ms: 0x6655,
        frame_kind: FrameKind::App,
        ota_state: OtaState::Armed,
    };
    let reply = HelloReply {
        hello,
        embedded_version: Some(0xddcc_bbaa),
        settings_ack_status: 0x77,
        settings_seq: 0x88,
        settings_phase: 0x99,
    };
    let mut encoded = [0; HELLO_LEN];
    assert_eq!(encode_hello_into(&mut encoded, reply), HELLO_LEN);

    let byte = |name| encoded[qml_object_offset(UI_QML, "helloOffset", name)];
    assert_eq!(byte("command"), CMD_HELLO);
    assert_eq!(byte("uartStatus"), UartStatus::Ready.id());
    let rx_frames = qml_object_offset(UI_QML, "helloOffset", "rxFrames");
    assert_eq!(
        u32::from_le_bytes(encoded[rx_frames..rx_frames + 4].try_into().unwrap()),
        hello.rx_frames
    );
    assert_eq!(byte("rxAgeLow"), 0x55);
    assert_eq!(byte("rxAgeHigh"), 0x66);
    assert_eq!(byte("frameKind"), FrameKind::App.id());
    assert_eq!(byte("embeddedPresence"), PRESENCE_PRESENT);
    let version = qml_object_offset(UI_QML, "helloOffset", "embeddedVersion");
    assert_eq!(
        u32::from_le_bytes(encoded[version..version + 4].try_into().unwrap()),
        0xddcc_bbaa
    );
    assert_eq!(byte("updateState"), OtaState::Armed.id());
    assert_eq!(byte("settingsPollPhase"), 0x99);

    let mutated = UI_QML.replace("rxAgeHigh: 7", "rxAgeHigh: 6");
    let wrong_age_high = qml_object_offset(&mutated, "helloOffset", "rxAgeHigh");
    assert!(std::panic::catch_unwind(|| assert_eq!(encoded[wrong_age_high], 0x66)).is_err());
}

#[test]
fn qml_source_offsets_select_expected_ui_snapshot_bytes() {
    use lcm_protocol::settings::{SettingsSnapshot, SettingsSnapshotFields, SettingsStatus};

    let cached = SettingsSnapshot::from_trusted_parts(SettingsSnapshotFields {
        guard_flags: 0xa1,
        pref_flags: 0x12,
        headlight_preset: 3,
        headlight_brightness: 91,
        idle_effect: 7,
        ride_effect: 13,
        duty_alert_pct: 87,
        personal_color_hue: 0x49,
    });
    let snapshot = UiSnapshot {
        update_phase: UiUpdatePhase::ExternalLoading,
        update: UpdateStatus {
            state: OtaState::Sending,
            pages_sent: 0x22,
            req_page: 0,
            req_version: 0x1413_1211,
            confirm_version: 0x2423_2221,
        },
        target_version: 0x3433_3231,
        upload_page: 0x41,
        flags: crate::state::UiSnapshotFlags::from_bits_for_test(0x1f | (3 << 5)),
        settings_current: Some(SettingsIntentKind::Commit),
        settings: SettingsPollSnapshot {
            phase: SettingsPhase::Done,
            seq: 0x42,
            op: 0x52,
            has_snapshot: true,
            status: SettingsStatus::SaveFailed,
            snapshot: &cached,
        },
        uart_status: UartStatus::Ready,
    };
    let mut encoded = [0; MAX_REPLY_LEN];
    assert_eq!(
        encode_ui_snapshot(&mut encoded, SessionToken::from_raw(0x7654), snapshot),
        Some(UI_POLL_REPLY_LEN)
    );

    let byte = |name| encoded[qml_object_offset(UI_QML, "uiReplyOffset", name)];
    assert_eq!(byte("command"), CMD_UI_SESSION);
    assert_eq!(byte("subcommand"), UI_POLL);
    assert_eq!(byte("status"), UI_STATUS_OK);
    assert_eq!(byte("sessionTokenLow"), 0x54);
    assert_eq!(byte("sessionTokenHigh"), 0x76);
    assert_eq!(byte("uiPhase"), UiUpdatePhase::ExternalLoading.id());
    assert_eq!(byte("updateState"), OtaState::Sending.id());
    assert_eq!(byte("pagesSent"), 0x22);
    assert_eq!(byte("uploadPage"), 0x41);
    let version = qml_object_offset(UI_QML, "uiReplyOffset", "confirmedVersion");
    assert_eq!(
        u32::from_le_bytes(encoded[version..version + 4].try_into().unwrap()),
        0x2423_2221
    );
    for (name, expected) in [
        ("settingsPollPhase", SettingsPhase::Done.id()),
        ("settingsOp", 0x52),
        ("settingsStatus", SettingsStatus::SaveFailed.id()),
        ("settingsGuardFlags", 0xa1),
        ("settingsPrefFlags", 0x12),
        ("settingsPreset", 3),
        ("settingsHeadlightPct", 91),
        ("settingsIdleEffect", 7),
        ("settingsRideEffect", 13),
        ("settingsDutyPct", 87),
        ("settingsPersonalHue", 0x49),
        ("pollFlags", 0x7f),
        ("uartStatus", UartStatus::Ready.id()),
        ("settingsKind", 3),
    ] {
        assert_eq!(byte(name), expected, "QML offset {name}");
    }

    let mutated = UI_QML.replace("settingsKind: 36", "settingsKind: 35");
    let wrong_kind = qml_object_offset(&mutated, "uiReplyOffset", "settingsKind");
    assert!(std::panic::catch_unwind(|| assert_eq!(encoded[wrong_kind], 3)).is_err());
}

#[test]
fn qml_source_contract_legacy_reply_codes_match_rust_protocol() {
    for (name, value) in [
        ("armed", UPDATE_ARM_STARTED),
        ("alreadyActive", UPDATE_ARM_ALREADY_ACTIVE),
    ] {
        assert_qml_object_field("embeddedReplyCode", name, value);
    }
    for (name, value) in [("absent", PRESENCE_ABSENT), ("present", PRESENCE_PRESENT)] {
        assert_qml_object_field("presenceCode", name, value);
    }
    for (name, value) in [
        ("unavailable", PRESENCE_ABSENT),
        ("available", PRESENCE_PRESENT),
    ] {
        assert_qml_object_field("embeddedInfoCode", name, value);
    }
    for (name, value) in [
        ("started", UPDATE_BEGIN_STARTED),
        ("rejected", UPDATE_BEGIN_REJECTED),
    ] {
        assert_qml_object_field("updateBeginReplyCode", name, value);
    }
    assert_qml_object_field(
        "settingsOpCode",
        "get",
        lcm_protocol::settings::SettingsOp::Get.id(),
    );
    assert!(UI_QML.contains("b[helloOffset.updateState] > updateStateCode.error"));
    assert!(
        UI_QML.contains("b[helloOffset.settingsPollPhase] > settingsPollPhaseCode.unsupported")
    );
    assert_qml_object_field(
        "helloAction",
        "autoReadSettings",
        HELLO_ACTION_AUTO_SETTINGS,
    );
    assert_qml_object_field("embeddedAction", "arm", EMBEDDED_ACTION_ARM);
}

fn ui_token(reply: &[u8]) -> u16 {
    u16::from_le_bytes([reply[3], reply[4]])
}

fn ui_poll(state: &mut BridgeState, token: u16) -> ([u8; MAX_REPLY_LEN], usize) {
    let token_bytes = token.to_le_bytes();
    let packet = [CMD_UI_SESSION, UI_POLL, token_bytes[0], token_bytes[1]];
    let mut reply = [0; MAX_REPLY_LEN];
    let len = handle_command(state, &packet, &mut reply).unwrap();
    (reply, len)
}

#[test]
fn ui_session_rotates_token_and_cancels_an_in_flight_settings_request() {
    let mut state = BridgeState::new();
    let mut reply = [0; MAX_REPLY_LEN];
    let len = handle_command(&mut state, &[CMD_UI_SESSION, UI_OPEN], &mut reply).unwrap();
    assert_eq!(len, UI_PREFIX_LEN);
    let first_token = ui_token(&reply);
    let token_bytes = first_token.to_le_bytes();

    let read = [
        CMD_UI_SESSION,
        UI_INTENT,
        token_bytes[0],
        token_bytes[1],
        1,
        UI_SETTINGS,
        0,
        0,
        0,
    ];
    assert_eq!(
        handle_command(&mut state, &read, &mut reply),
        Some(UI_INTENT_ACK_LEN)
    );
    assert_eq!(reply[2], UI_STATUS_OK);

    let begin = [
        CMD_UI_SESSION,
        UI_INTENT,
        read[2],
        read[3],
        2,
        UI_BEGIN_IMAGE,
        7,
        0,
        0,
        0,
        0,
        0,
    ];
    assert_eq!(
        handle_command(&mut state, &begin, &mut reply),
        Some(UI_INTENT_ACK_LEN)
    );
    assert_eq!(reply[2], UI_STATUS_BUSY);

    let len = handle_command(&mut state, &[CMD_UI_SESSION, UI_OPEN], &mut reply).unwrap();
    assert_eq!(len, UI_PREFIX_LEN);
    let second_token = ui_token(&reply);
    assert_ne!(first_token, second_token);
    assert_eq!(state.update_snapshot().state, OtaState::Idle);

    let (stale_reply, stale_len) = ui_poll(&mut state, first_token);
    assert_eq!(stale_len, UI_PREFIX_LEN);
    assert_eq!(stale_reply[2], UI_STATUS_STALE);
    let (current, current_len) = ui_poll(&mut state, second_token);
    assert_eq!(current_len, UI_POLL_REPLY_LEN);
    assert_eq!(current[2], UI_STATUS_OK);
    assert_eq!(current[5], UiUpdatePhase::Idle.id());
}

#[test]
fn ui_file_upload_is_ordered_idempotent_and_reopened_partial_upload_is_reset() {
    let mut state = BridgeState::new();
    let mut reply = [0; MAX_REPLY_LEN];
    handle_command(&mut state, &[CMD_UI_SESSION, UI_OPEN], &mut reply).unwrap();
    let token = ui_token(&reply);
    let begin = [
        CMD_UI_SESSION,
        UI_INTENT,
        reply[3],
        reply[4],
        1,
        UI_BEGIN_IMAGE,
        7,
        0,
        0,
        0,
        0x37,
        0x9d,
    ];
    assert_eq!(
        handle_command(&mut state, &begin, &mut reply),
        Some(UI_INTENT_ACK_LEN)
    );
    assert_eq!(reply[2], UI_STATUS_OK);

    let mut page = std::vec![CMD_UI_SESSION, UI_PAGE, begin[2], begin[3], 0];
    page.extend_from_slice(&[0x5a; PAGE_SIZE]);
    assert_eq!(
        handle_command(&mut state, &page, &mut reply),
        Some(UI_PREFIX_LEN + 1)
    );
    assert_eq!(reply[2], UI_STATUS_OK);
    let (poll, poll_len) = ui_poll(&mut state, token);
    assert_eq!(poll_len, UI_POLL_REPLY_LEN);
    assert_eq!(poll[5], UiUpdatePhase::Uploading.id());
    assert_eq!(poll[8], 1);

    assert_eq!(
        handle_command(&mut state, &page, &mut reply),
        Some(UI_PREFIX_LEN + 1)
    );
    assert_eq!(reply[2], UI_STATUS_DUPLICATE);

    let old_token = token;
    handle_command(&mut state, &[CMD_UI_SESSION, UI_OPEN], &mut reply).unwrap();
    assert_ne!(ui_token(&reply), old_token);
    assert_eq!(state.update_snapshot().state, OtaState::Idle);
    let (current, current_len) = ui_poll(&mut state, ui_token(&reply));
    assert_eq!(current_len, UI_POLL_REPLY_LEN);
    assert_eq!(current[5], UiUpdatePhase::Idle.id());
}

#[test]
fn final_upload_page_can_only_be_replayed_after_the_image_is_verified() {
    let image = crate::support::valid_image(7, 0x5a);
    let crc = lcm_protocol::crc(&image);
    for (expected_crc, final_status, replay_status, final_phase) in [
        (
            crc,
            UI_STATUS_OK,
            UI_STATUS_DUPLICATE,
            UiUpdatePhase::Waiting,
        ),
        (
            crc ^ 1,
            UI_STATUS_INVALID,
            UI_STATUS_STATE,
            UiUpdatePhase::Error,
        ),
    ] {
        let mut state = BridgeState::new();
        let mut reply = [0; MAX_REPLY_LEN];
        command(&mut state, &[CMD_UI_SESSION, UI_OPEN], &mut reply);
        let token = SessionToken::from_raw(ui_token(&reply));
        let mut begin = [0; 6];
        begin[..4].copy_from_slice(&7_u32.to_le_bytes());
        begin[4..].copy_from_slice(&expected_crc.to_le_bytes());
        assert_eq!(
            intent(&mut state, token, 1, UI_BEGIN_IMAGE, &begin, &mut reply),
            UI_STATUS_OK
        );

        let [lo, hi] = token.as_u16().to_le_bytes();
        let mut packet = [0; 5 + PAGE_SIZE];
        packet[..4].copy_from_slice(&[CMD_UI_SESSION, UI_PAGE, lo, hi]);
        for (page, bytes) in image.as_chunks::<PAGE_SIZE>().0.iter().enumerate() {
            let page = u8::try_from(page).unwrap();
            packet[4] = page;
            packet[5..].copy_from_slice(bytes);
            assert_eq!(command(&mut state, &packet, &mut reply), UI_PREFIX_LEN + 1);
            let expected = if page == layout::MANIFEST_PAGE_INDEX {
                final_status
            } else {
                UI_STATUS_OK
            };
            assert_eq!(reply[2], expected);
        }

        let staged = state.update_snapshot();
        // Model a lost final-page reply and a retry after the QML request timeout.
        state.tick_ui(3_000);
        assert_eq!(command(&mut state, &packet, &mut reply), UI_PREFIX_LEN + 1);
        assert_eq!(reply[2], replay_status);
        assert_eq!(state.update_snapshot(), staged);
        let (poll, _) = ui_poll(&mut state, token.as_u16());
        assert_eq!(poll[5], final_phase.id());
        assert_eq!(poll[8], layout::APP_PAGES_U8);
    }
}

#[test]
fn ui_settings_are_serialized_in_bridge_and_session_open_cancels_them() {
    let mut state = BridgeState::new();
    let mut reply = [0; MAX_REPLY_LEN];
    handle_command(&mut state, &[CMD_UI_SESSION, UI_OPEN], &mut reply).unwrap();
    let token = ui_token(&reply);
    let read = [
        CMD_UI_SESSION,
        UI_INTENT,
        reply[3],
        reply[4],
        1,
        UI_SETTINGS,
        0,
        0,
        0,
    ];
    assert_eq!(
        handle_command(&mut state, &read, &mut reply),
        Some(UI_INTENT_ACK_LEN)
    );
    assert_eq!(reply[2], UI_STATUS_OK);

    let (current, current_len) = ui_poll(&mut state, token);
    assert_eq!(current_len, UI_POLL_REPLY_LEN);
    assert_eq!(current[21], SettingsPhase::Queued.id());
    assert_eq!(current[36], 0);
    assert_ne!(current[34] & UI_FLAG_SETTINGS_ATTEMPTED, 0);

    handle_command(&mut state, &[CMD_UI_SESSION, UI_OPEN], &mut reply).unwrap();
    let reopened = ui_token(&reply);
    let (current, current_len) = ui_poll(&mut state, reopened);
    assert_eq!(current_len, UI_POLL_REPLY_LEN);
    assert_eq!(current[21], SettingsPhase::Idle.id());
    assert_eq!(current[36], 0xff);
    assert_eq!(current[34] & UI_FLAG_SETTINGS_ATTEMPTED, 0);
}

#[test]
fn qml_source_contract_keeps_update_and_settings_intents_on_session_command() {
    assert!(UI_QML.contains("sendUiIntent(uiIntent.beginImage"));
    assert!(UI_QML.contains("settingsIntent(uiSettingsKind.commit"));
    assert!(UI_QML.contains("settingsIntent(uiSettingsKind.preview"));
    assert!(!UI_QML.contains("send([cmd.updateBegin"));
    assert!(!UI_QML.contains("send([cmd.updateStatus"));
    assert!(!UI_QML.contains("send([cmd.settingsGet"));
    assert!(!UI_QML.contains("send([cmd.settingsPoll"));
    assert!(!UI_QML.contains("function requestRestart"));
    assert!(!UI_QML.contains("property double deadline"));
    assert_eq!(UI_QML.matches("property bool confirming:").count(), 1);
}

fn command(state: &mut BridgeState, packet: &[u8], reply: &mut [u8; MAX_REPLY_LEN]) -> usize {
    handle_command(state, packet, reply)
        .unwrap_or_else(|| panic!("UI-session packet was not decoded: {packet:?}"))
}

fn intent(
    state: &mut BridgeState,
    token: SessionToken,
    request_id: u8,
    kind: u8,
    args: &[u8],
    reply: &mut [u8; MAX_REPLY_LEN],
) -> u8 {
    let token_bytes = token.as_u16().to_le_bytes();
    let mut packet = std::vec::Vec::with_capacity(6 + args.len());
    packet.extend_from_slice(&[
        CMD_UI_SESSION,
        UI_INTENT,
        token_bytes[0],
        token_bytes[1],
        request_id,
        kind,
    ]);
    packet.extend_from_slice(args);
    assert_eq!(command(state, &packet, reply), UI_INTENT_ACK_LEN);
    assert_eq!(&reply[..2], &[CMD_UI_SESSION, UI_INTENT]);
    assert_eq!(reply[5], request_id);
    reply[2]
}

#[test]
fn settings_intent_construction_checks_the_kind_and_wire_operand() {
    use SettingsIntentKind::{ClearPreview, Commit, Preview, Read};

    for op in 0..=u8::MAX {
        for value in 0..=u8::MAX {
            let expected_kind = match (op, value) {
                (0, 0) => Some(Read),
                (2, 0xff) => Some(ClearPreview),
                (2, 0x80..=0x98) | (8, _) => Some(Preview),
                (1, 0..=3) | (2, 0..=24) | (3, 70 | 80 | 90 | 95) | (4..=6, 0..=1) | (7, _) => {
                    Some(Commit)
                }
                _ => None,
            };
            for kind in [Read, Preview, ClearPreview, Commit] {
                assert_eq!(
                    SettingsIntent::from_raw(kind, op, value).is_some(),
                    Some(kind) == expected_kind,
                    "{kind:?}, {op:#04x}, {value:#04x}"
                );
            }
        }
    }
}

#[test]
fn mismatched_settings_intents_are_rejected_without_renewing_the_lease() {
    for args in [[0, 1, 0], [1, 2, 4], [2, 2, 0x84], [3, 8, 42], [4, 0, 0]] {
        let mut state = BridgeState::new();
        let token = state.ui_open().token;
        let [lo, hi] = token.as_u16().to_le_bytes();
        let mut reply = [0; MAX_REPLY_LEN];
        state.tick_ui(9_999);
        assert_eq!(
            intent(&mut state, token, 42, UI_SETTINGS, &args, &mut reply),
            UI_STATUS_INVALID,
            "{args:?}"
        );
        assert_eq!(
            &reply[..UI_INTENT_ACK_LEN],
            &[CMD_UI_SESSION, UI_INTENT, UI_STATUS_INVALID, lo, hi, 42]
        );
        assert_eq!(state.settings_snapshot().phase, SettingsPhase::Idle);
        assert_eq!(state.settings_snapshot().seq, 0);
        state.tick_ui(1);
        let (poll, len) = ui_poll(&mut state, token.as_u16());
        assert_eq!(
            &poll[..len],
            &[CMD_UI_SESSION, UI_POLL, UI_STATUS_STALE, lo, hi]
        );
    }
}

#[test]
fn ui_session_packet_shapes_are_decoded_and_replied_to_by_handle_command() {
    // The packets below are built independently and exercise the Rust parser.
    // They do not execute or prove QML's JavaScript packet constructors.
    let mut state = BridgeState::new();
    let mut reply = [0; MAX_REPLY_LEN];
    assert_eq!(
        command(&mut state, &[CMD_UI_SESSION, UI_OPEN], &mut reply),
        UI_PREFIX_LEN
    );
    assert_eq!(&reply[..3], &[CMD_UI_SESSION, UI_OPEN, UI_STATUS_OK]);
    let token = SessionToken::from_raw(u16::from_le_bytes([reply[3], reply[4]]));

    let token_bytes = token.as_u16().to_le_bytes();
    let poll = [CMD_UI_SESSION, UI_POLL, token_bytes[0], token_bytes[1]];
    assert_eq!(command(&mut state, &poll, &mut reply), UI_POLL_REPLY_LEN);
    assert_eq!(&reply[..3], &[CMD_UI_SESSION, UI_POLL, UI_STATUS_OK]);
    assert_eq!(command(&mut state, &[CMD_HELLO], &mut reply), HELLO_LEN);
    assert_eq!(reply[0], CMD_HELLO);

    assert_eq!(
        intent(&mut state, token, 1, UI_SETTINGS, &[0, 0, 0], &mut reply),
        UI_STATUS_OK
    );
    assert_eq!(
        intent(&mut state, token, 2, UI_CANCEL_SETTINGS, &[], &mut reply),
        UI_STATUS_OK
    );
    for (request_id, args) in [(3, [1, 2, 0x84]), (4, [2, 2, 0xff]), (5, [3, 2, 3])] {
        assert_eq!(
            intent(
                &mut state,
                token,
                request_id,
                UI_SETTINGS,
                &args,
                &mut reply
            ),
            UI_STATUS_STATE
        );
    }

    assert_eq!(
        intent(
            &mut state,
            token,
            6,
            UI_BEGIN_IMAGE,
            &[2, 0, 0, 0, 0x34, 0x12],
            &mut reply,
        ),
        UI_STATUS_OK
    );
    let mut page = std::vec![0; 5 + PAGE_SIZE];
    page[..5].copy_from_slice(&[CMD_UI_SESSION, UI_PAGE, token_bytes[0], token_bytes[1], 0]);
    assert_eq!(command(&mut state, &page, &mut reply), UI_PREFIX_LEN + 1);
    assert_eq!(reply[1], UI_PAGE);
    assert_eq!(reply[5], 0);
    assert_eq!(
        intent(&mut state, token, 7, UI_RESET_UPDATE, &[], &mut reply),
        UI_STATUS_OK
    );

    // Remaining protocol intents are parsed even when state preconditions fail.
    // The ACK preserves the request ID used by a QML caller for correlation.
    let mut fresh = BridgeState::new();
    assert_eq!(
        command(&mut fresh, &[CMD_UI_SESSION, UI_OPEN], &mut reply),
        UI_PREFIX_LEN
    );
    let fresh_token = SessionToken::from_raw(u16::from_le_bytes([reply[3], reply[4]]));
    let arm_status = intent(&mut fresh, fresh_token, 8, UI_ARM_EMBEDDED, &[], &mut reply);
    assert_eq!(
        arm_status,
        if crate::embedded::EMBEDDED_APP.is_some() {
            UI_STATUS_OK
        } else {
            UI_STATUS_INVALID
        }
    );
    assert_eq!(
        intent(
            &mut fresh,
            fresh_token,
            9,
            UI_RETRY_RECOVERY,
            &[],
            &mut reply,
        ),
        UI_STATUS_STATE
    );
}

#[test]
fn ui_open_adopts_external_loading_and_can_reset_only_after_session_open() {
    let mut state = BridgeState::new();
    state.update_begin();
    let mut reply = [0; MAX_REPLY_LEN];
    handle_command(&mut state, &[CMD_UI_SESSION, UI_OPEN], &mut reply).unwrap();
    let token = ui_token(&reply);
    let (snapshot, len) = ui_poll(&mut state, token);
    assert_eq!(len, UI_POLL_REPLY_LEN);
    assert_eq!(snapshot[5], UiUpdatePhase::ExternalLoading.id());
    assert_eq!(snapshot[6], OtaState::Loading.id());

    let token_bytes = token.to_le_bytes();
    let reset = [
        CMD_UI_SESSION,
        UI_INTENT,
        token_bytes[0],
        token_bytes[1],
        1,
        UI_RESET_UPDATE,
    ];
    assert_eq!(
        handle_command(&mut state, &reset, &mut reply),
        Some(UI_INTENT_ACK_LEN)
    );
    assert_eq!(reply[2], UI_STATUS_OK);
    assert_eq!(state.update_snapshot().state, OtaState::Idle);
}

#[test]
fn ui_commands_preflight_reply_space_before_mutating_session_state() {
    let mut state = BridgeState::new();
    let mut short = [0xa5; UI_PREFIX_LEN - 1];
    assert_eq!(
        handle_command(&mut state, &[CMD_UI_SESSION, UI_OPEN], &mut short),
        None
    );

    let mut reply = [0; MAX_REPLY_LEN];
    handle_command(&mut state, &[CMD_UI_SESSION, UI_OPEN], &mut reply).unwrap();
    assert_eq!(ui_token(&reply), 1);
    let token = ui_token(&reply);
    let token_bytes = token.to_le_bytes();
    let begin = [
        CMD_UI_SESSION,
        UI_INTENT,
        token_bytes[0],
        token_bytes[1],
        1,
        UI_BEGIN_IMAGE,
        7,
        0,
        0,
        0,
        0,
        0,
    ];
    let mut short = [0xa5; UI_INTENT_ACK_LEN - 1];
    assert_eq!(handle_command(&mut state, &begin, &mut short), None);
    assert_eq!(state.update_snapshot().state, OtaState::Idle);
}

#[test]
fn abandoned_legacy_loading_upload_expires_before_reopened_ui_settings() {
    let mut state = BridgeState::new();
    state.update_begin();

    let mut reply = [0; MAX_REPLY_LEN];
    handle_command(&mut state, &[CMD_UI_SESSION, UI_OPEN], &mut reply).unwrap();
    let first_token = ui_token(&reply);
    let (snapshot, len) = ui_poll(&mut state, first_token);
    assert_eq!(len, UI_POLL_REPLY_LEN);
    assert_eq!(snapshot[5], UiUpdatePhase::ExternalLoading.id());

    state.tick_ui(30_000);
    state.tick_ui(30_000);
    state.tick_ui(30_000);
    assert_eq!(state.update_snapshot().state, OtaState::Idle);

    handle_command(&mut state, &[CMD_UI_SESSION, UI_OPEN], &mut reply).unwrap();
    let token = ui_token(&reply);
    let token_bytes = token.to_le_bytes();
    let read = [
        CMD_UI_SESSION,
        UI_INTENT,
        token_bytes[0],
        token_bytes[1],
        1,
        UI_SETTINGS,
        0,
        0,
        0,
    ];
    assert_eq!(
        handle_command(&mut state, &read, &mut reply),
        Some(UI_INTENT_ACK_LEN)
    );
    assert_eq!(reply[2], UI_STATUS_OK);
}

#[test]
fn qml_source_contract_assertions_reject_numeric_prefixes() {
    let qml =
        "readonly property int appPageCount: 1120\nreadonly property var cmd: ({ status: 12 })";
    assert!(
        std::panic::catch_unwind(|| assert_qml_property_in(qml, "appPageCount", "112")).is_err()
    );
    assert!(
        std::panic::catch_unwind(|| assert_qml_object_field_in(qml, "cmd", "status", "1")).is_err()
    );
}

#[cfg(not(target_arch = "arm"))]
mod properties;
