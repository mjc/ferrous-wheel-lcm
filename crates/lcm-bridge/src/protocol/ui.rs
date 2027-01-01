//! Session-scoped UI command decoding, handling, and reply encoding.

use vesc_protocol::LeReader;

use crate::state::{
    BridgeState, PageDecision, SessionError, SessionToken, SettingsIntent, SettingsIntentKind,
    SettingsRequest, UiSnapshot,
};

use super::{
    CMD_UI_SESSION, UI_ARM_EMBEDDED, UI_BEGIN_IMAGE, UI_CANCEL_SETTINGS, UI_INTENT,
    UI_INTENT_ACK_LEN, UI_OPEN, UI_PAGE, UI_POLL, UI_POLL_REPLY_LEN, UI_PREFIX_LEN,
    UI_RESET_UPDATE, UI_RETRY_RECOVERY, UI_SETTINGS, UI_STATUS_BUSY, UI_STATUS_DUPLICATE,
    UI_STATUS_IGNORED, UI_STATUS_INVALID, UI_STATUS_OK, UI_STATUS_QUEUED, UI_STATUS_STALE,
    UI_STATUS_STATE,
};

/// Session-scoped UI command envelope. Existing `0x30..=0x43` commands stay unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiCommand<'a> {
    Open,
    Poll {
        token: u16,
    },
    Page {
        token: u16,
        page: u8,
        bytes: &'a [u8],
    },
    Intent {
        token: u16,
        request_id: u8,
        kind: u8,
        args: &'a [u8],
    },
}

pub(super) fn parse_command<'a>(reader: &mut LeReader<'a>) -> Option<UiCommand<'a>> {
    let subcommand = reader.read_u8().ok()?;
    match subcommand {
        UI_OPEN => reader.is_empty().then_some(UiCommand::Open),
        UI_POLL => {
            let token = u16::from_le_bytes(reader.read_array::<2>().ok()?);
            reader.is_empty().then_some(UiCommand::Poll { token })
        }
        UI_PAGE => {
            let token = u16::from_le_bytes(reader.read_array::<2>().ok()?);
            let page = reader.read_u8().ok()?;
            Some(UiCommand::Page {
                token,
                page,
                bytes: reader.rest(),
            })
        }
        UI_INTENT => {
            let token = u16::from_le_bytes(reader.read_array::<2>().ok()?);
            let request_id = reader.read_u8().ok()?;
            let kind = reader.read_u8().ok()?;
            Some(UiCommand::Intent {
                token,
                request_id,
                kind,
                args: reader.rest(),
            })
        }
        _ => None,
    }
}

pub(super) fn handle_command(
    state: &mut BridgeState,
    command: UiCommand<'_>,
    reply: &mut [u8],
) -> Option<usize> {
    let required_len = match command {
        UiCommand::Open => UI_PREFIX_LEN,
        UiCommand::Poll { .. } => UI_POLL_REPLY_LEN,
        UiCommand::Page { .. } => UI_PREFIX_LEN + 1,
        UiCommand::Intent { .. } => UI_INTENT_ACK_LEN,
    };
    reply.get(..required_len)?;
    match command {
        UiCommand::Open => {
            let opened = state.ui_open();
            encode_prefix(reply, UI_OPEN, UI_STATUS_OK, opened.token.as_u16())
        }
        UiCommand::Poll { token } => {
            let session_token = SessionToken::from_raw(token);
            let Some(snapshot) = state.ui_snapshot(session_token) else {
                return encode_prefix(reply, UI_POLL, UI_STATUS_STALE, token);
            };
            encode_snapshot(reply, session_token, snapshot)
        }
        UiCommand::Page { token, page, bytes } => {
            let session_token = SessionToken::from_raw(token);
            let (status, echoed_page) = match <&[u8; lcm_protocol::PAGE_SIZE]>::try_from(bytes) {
                Ok(bytes) => match state.ui_accept_page(session_token, page, bytes) {
                    Ok(PageDecision::Accepted | PageDecision::Complete { .. }) => {
                        (UI_STATUS_OK, page)
                    }
                    Ok(PageDecision::Duplicate) => (UI_STATUS_DUPLICATE, page),
                    Err(error) => (error_status(error), page),
                },
                Err(_) => (UI_STATUS_INVALID, page),
            };
            let (prefix, _) = reply.split_first_chunk_mut::<UI_PREFIX_LEN>()?;
            let token_bytes = token.to_le_bytes();
            *prefix = [
                CMD_UI_SESSION,
                UI_PAGE,
                status,
                token_bytes[0],
                token_bytes[1],
            ];
            let (_, rest) = reply.split_at_mut(UI_PREFIX_LEN);
            let page_dst = rest.first_mut()?;
            *page_dst = echoed_page;
            Some(UI_PREFIX_LEN + 1)
        }
        UiCommand::Intent {
            token,
            request_id,
            kind,
            args,
        } => {
            let status = handle_intent(state, SessionToken::from_raw(token), kind, args);
            encode_intent_ack(reply, status, token, request_id)
        }
    }
}

fn handle_intent(state: &mut BridgeState, token: SessionToken, kind: u8, args: &[u8]) -> u8 {
    match kind {
        UI_BEGIN_IMAGE => {
            let Ok(args) = <&[u8; 6]>::try_from(args) else {
                return UI_STATUS_INVALID;
            };
            let version = u32::from_le_bytes([args[0], args[1], args[2], args[3]]);
            let crc16 = u16::from_le_bytes([args[4], args[5]]);
            match state.ui_begin_image(token, version, crc16) {
                Ok(()) => UI_STATUS_OK,
                Err(error) => error_status(error),
            }
        }
        UI_ARM_EMBEDDED if args.is_empty() => match state.ui_arm_embedded(token) {
            Ok(()) => UI_STATUS_OK,
            Err(error) => error_status(error),
        },
        UI_RETRY_RECOVERY if args.is_empty() => match state.ui_retry_recovery(token) {
            Ok(()) => UI_STATUS_OK,
            Err(error) => error_status(error),
        },
        UI_RESET_UPDATE if args.is_empty() => match state.ui_reset_update(token) {
            Ok(()) => UI_STATUS_OK,
            Err(error) => error_status(error),
        },
        UI_CANCEL_SETTINGS if args.is_empty() => match state.ui_cancel_settings(token) {
            Ok(()) => UI_STATUS_OK,
            Err(error) => error_status(error),
        },
        UI_SETTINGS => {
            let [raw_kind, op, value] = args else {
                return UI_STATUS_INVALID;
            };
            let kind = match raw_kind {
                0 => SettingsIntentKind::Read,
                1 => SettingsIntentKind::Preview,
                2 => SettingsIntentKind::ClearPreview,
                3 => SettingsIntentKind::Commit,
                _ => return UI_STATUS_INVALID,
            };
            let intent = SettingsIntent::new(kind, *op, *value);
            match state.ui_queue_settings(token, intent) {
                Ok(SettingsRequest::Start(_)) => UI_STATUS_OK,
                Ok(SettingsRequest::Queued) => UI_STATUS_QUEUED,
                Ok(SettingsRequest::Ignored) => UI_STATUS_IGNORED,
                Err(error) => error_status(error),
            }
        }
        _ => UI_STATUS_INVALID,
    }
}

fn error_status(error: SessionError) -> u8 {
    match error {
        SessionError::StaleToken => UI_STATUS_STALE,
        SessionError::Busy | SessionError::SettingsBusy => UI_STATUS_BUSY,
        SessionError::InvalidImage | SessionError::InvalidIntent | SessionError::PageOutOfRange => {
            UI_STATUS_INVALID
        }
        SessionError::NotUploading
        | SessionError::NotRead
        | SessionError::PageOutOfOrder
        | SessionError::NotReady => UI_STATUS_STATE,
    }
}

fn encode_prefix(reply: &mut [u8], subcommand: u8, status: u8, token: u16) -> Option<usize> {
    let (prefix, _) = reply.split_first_chunk_mut::<UI_PREFIX_LEN>()?;
    let token_bytes = token.to_le_bytes();
    *prefix = [
        CMD_UI_SESSION,
        subcommand,
        status,
        token_bytes[0],
        token_bytes[1],
    ];
    Some(UI_PREFIX_LEN)
}

fn encode_intent_ack(reply: &mut [u8], status: u8, token: u16, request_id: u8) -> Option<usize> {
    let (dst, _) = reply.split_first_chunk_mut::<UI_INTENT_ACK_LEN>()?;
    let token_bytes = token.to_le_bytes();
    *dst = [
        CMD_UI_SESSION,
        UI_INTENT,
        status,
        token_bytes[0],
        token_bytes[1],
        request_id,
    ];
    Some(UI_INTENT_ACK_LEN)
}

pub(super) fn encode_snapshot(
    reply: &mut [u8],
    token: SessionToken,
    snapshot: UiSnapshot<'_>,
) -> Option<usize> {
    let (dst, _) = reply.split_first_chunk_mut::<UI_POLL_REPLY_LEN>()?;
    let update = snapshot.update;
    let settings = snapshot.settings;
    let cached = settings.snapshot;
    let req_version = update.req_version.to_le_bytes();
    let confirm_version = update.confirm_version.to_le_bytes();
    let target_version = snapshot.target_version.to_le_bytes();
    let token = token.as_u16().to_le_bytes();
    let settings_kind = snapshot
        .settings_current
        .map_or(0xff, |intent| match intent.kind {
            SettingsIntentKind::Read => 0,
            SettingsIntentKind::Preview => 1,
            SettingsIntentKind::ClearPreview => 2,
            SettingsIntentKind::Commit => 3,
        });
    let flags = snapshot.flags.bits();
    *dst = [
        CMD_UI_SESSION,
        UI_POLL,
        UI_STATUS_OK,
        token[0],
        token[1],
        snapshot.update_phase.id(),
        update.state.id(),
        update.pages_sent,
        snapshot.upload_page,
        req_version[0],
        req_version[1],
        req_version[2],
        req_version[3],
        confirm_version[0],
        confirm_version[1],
        confirm_version[2],
        confirm_version[3],
        target_version[0],
        target_version[1],
        target_version[2],
        target_version[3],
        settings.phase.id(),
        settings.seq,
        settings.op,
        u8::from(settings.has_snapshot),
        settings.status.id(),
        cached.guard_flags(),
        cached.pref_flags(),
        cached.headlight_preset(),
        cached.headlight_brightness(),
        cached.idle_effect(),
        cached.ride_effect(),
        cached.duty_alert_pct(),
        cached.personal_color_hue(),
        flags,
        snapshot.uart_status.id(),
        settings_kind,
    ];
    Some(UI_POLL_REPLY_LEN)
}
