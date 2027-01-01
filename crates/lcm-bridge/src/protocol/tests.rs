use super::*;
use crate::state::SettingsPhase;
use lcm_protocol::PAGE_SIZE;
use lcm_protocol::update as layout;
use std::format;

const UI_QML: &str = include_str!("../../package/ui.qml");

fn assert_qml_fragment(fragment: &str) {
    assert!(UI_QML.contains(fragment), "ui.qml is missing `{fragment}`");
}

fn assert_qml_object_field(object: &str, name: &str, value: impl std::fmt::Display) {
    let declaration = format!("readonly property var {object}:");
    let start = UI_QML
        .find(&declaration)
        .unwrap_or_else(|| panic!("ui.qml is missing `{declaration}`"));
    let tail = &UI_QML[start..];
    let end = tail
        .find("})")
        .unwrap_or_else(|| panic!("ui.qml object `{object}` is not closed"));
    let field = format!("{name}: {value}");
    assert!(
        tail[..end].contains(&field),
        "ui.qml `{object}` is missing `{field}`"
    );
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
fn ui_wire_constants_match_rust_protocol() {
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
    ] {
        assert_qml_fragment(&format!("{name}: 0x{value:02x}"));
    }

    assert_qml_fragment(&format!("appPageCount: {}", layout::APP_PAGES_U8));
    assert_qml_fragment(&format!("appPageSizeBytes: {PAGE_SIZE}"));
    assert_qml_fragment(&format!("appSlotSizeBytes: {}", layout::APP_SLOT_SIZE));
    assert_qml_fragment(&format!(
        "appManifestOffsetBytes: {}",
        layout::APP_BODY_SIZE
    ));
    assert_qml_fragment(&format!("appBaseAddress: 0x{:08x}", layout::APP_BASE));
    assert_qml_fragment(&format!(
        "updateStatusReplyLength: {UPDATE_STATUS_REPLY_LEN}"
    ));
    assert_qml_fragment(&format!("settingsReplyLength: {SETTINGS_ACK_LEN}"));
    assert_qml_fragment(&format!("settingsPollReplyLength: {SETTINGS_POLL_LEN}"));
    assert_qml_fragment(&format!("embeddedInfoReplyLength: {EMBEDDED_INFO_LEN}"));
    assert_qml_fragment(&format!("statusHeaderLength: {STATUS_HEADER_LEN}"));
    assert_qml_fragment(&format!("maxCapturedFrameLength: {MAX_CAPTURED_FRAME}"));
    assert_qml_fragment(&format!(
        "maxBrightnessPercent: {}",
        lcm_protocol::settings::BRIGHTNESS_MAX_PCT
    ));
    assert_qml_fragment(&format!(
        "headlightPresetCount: {}",
        lcm_protocol::settings::HEADLIGHT_PRESET_COUNT
    ));
    assert_qml_fragment(&format!(
        "effectCount: {}",
        lcm_protocol::settings::EFFECT_COUNT
    ));
    assert_qml_fragment(&format!(
        "minimumDutyPercent: {}",
        lcm_protocol::settings::DUTY_ALARM_MIN
    ));
    assert_qml_fragment(&format!(
        "maximumDutyPercent: {}",
        lcm_protocol::settings::DUTY_ALARM_MAX
    ));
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
    assert_qml_fragment(&format!("appCodeOffsetBytes: {}", layout::APP_CODE_OFFSET));
    assert_qml_fragment(&format!("minimumAppBodySizeBytes: {}", layout::MIN_APP_LEN));
    assert_qml_fragment(&format!(
        "minimumBootloaderImageSizeBytes: {}",
        layout::BL_MIN_LEN
    ));
    assert_qml_fragment(&format!(
        "bootloaderHeaderSizeBytes: {}",
        layout::BL_HEADER_LEN
    ));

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
    for (name, value) in [("armed", 0), ("alreadyActive", 1)] {
        assert_qml_object_field("embeddedReplyCode", name, value);
    }
    for (name, value) in [("unavailable", 0), ("available", 1)] {
        assert_qml_object_field("embeddedInfoCode", name, value);
    }
    for (name, value) in [("started", 0), ("rejected", 1)] {
        assert_qml_object_field("updateBeginReplyCode", name, value);
    }
    assert_qml_object_field(
        "helloAction",
        "autoReadSettings",
        HELLO_ACTION_AUTO_SETTINGS,
    );
    assert_qml_object_field("embeddedAction", "arm", EMBEDDED_ACTION_ARM);
    assert_qml_fragment("uploadProgressPageInterval: 9");
}

#[cfg(not(target_arch = "arm"))]
mod properties;
