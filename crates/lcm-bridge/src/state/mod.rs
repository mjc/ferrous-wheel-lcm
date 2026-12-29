//! Shared bridge state between the UART polling worker and BLE app-data handler.

mod stage0_session;
#[cfg(test)]
mod tests;

use core::num::NonZeroU8;

use lcm_protocol::recovery::RESPONSE_LEN;
use vesc_protocol::ShortFrameDecoder;
use vescpkg_rs::SystemInstant;

use self::stage0_session::Stage0Session;
use crate::app_id::AppIdState;
use crate::boot_slot::BootSlotRequest;
use crate::ota::{OtaTransfer, SessionGen};
use crate::protocol::{
    MAX_CAPTURED_FRAME, MAX_TX_CHUNK, OtaState, RX_RING_CAP, RecoveryEvent, Stage0PageStatus,
    UartStatus,
};
use crate::ring::RingBuffer;
use crate::staging::{ArmError as Stage0ArmError, SessionGen as Stage0SessionGen};

/// Most recently captured valid short VESC frame seen on the LCM UART.
#[cfg_attr(test, derive(Debug, PartialEq, Eq))]
struct CapturedFrame {
    bytes: [u8; MAX_CAPTURED_FRAME],
    len: u8,
}

impl CapturedFrame {
    #[cfg(test)]
    const fn new() -> Self {
        Self {
            bytes: [0; MAX_CAPTURED_FRAME],
            len: 0,
        }
    }

    fn init_in_place() -> impl vescpkg_rs::pin_init::Init<Self, core::convert::Infallible> {
        vescpkg_rs::init_in_place!(Self {
            bytes: vescpkg_rs::init_zeroed_bytes(),
            len: 0,
        })
    }

    fn record(&mut self, frame: &[u8]) -> bool {
        let (Some(dst), Ok(len_u8)) =
            (self.bytes.get_mut(..frame.len()), u8::try_from(frame.len()))
        else {
            return false;
        };
        dst.copy_from_slice(frame);
        self.len = len_u8;
        true
    }

    fn as_slice(&self) -> &[u8] {
        self.bytes.get(..usize::from(self.len)).unwrap_or(&[])
    }

    fn clear(&mut self) {
        self.len = 0;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PendingTxKind {
    Empty,
    Immediate(NonZeroU8),
    OnAppPoll(NonZeroU8),
}

/// Single-slot staging buffer for raw bytes queued by `CMD_SEND_RAW`.
#[cfg_attr(test, derive(Debug, PartialEq, Eq))]
struct PendingTx {
    buf: [u8; MAX_TX_CHUNK],
    kind: PendingTxKind,
}

impl PendingTx {
    #[cfg(test)]
    const fn new() -> Self {
        Self {
            buf: [0; MAX_TX_CHUNK],
            kind: PendingTxKind::Empty,
        }
    }

    fn init_in_place() -> impl vescpkg_rs::pin_init::Init<Self, core::convert::Infallible> {
        vescpkg_rs::init_in_place!(Self {
            buf: vescpkg_rs::init_zeroed_bytes(),
            kind: PendingTxKind::Empty,
        })
    }

    fn queue(&mut self, bytes: &[u8], wait_poll: bool) -> Option<NonZeroU8> {
        if self.kind != PendingTxKind::Empty {
            return None;
        }
        let len = u8::try_from(bytes.len()).ok().and_then(NonZeroU8::new)?;
        let dst = self.buf.get_mut(..bytes.len())?;
        dst.copy_from_slice(bytes);
        self.kind = if wait_poll {
            PendingTxKind::OnAppPoll(len)
        } else {
            PendingTxKind::Immediate(len)
        };
        Some(len)
    }

    fn take_immediate_into(&mut self, out: &mut [u8; RESPONSE_LEN]) -> Option<NonZeroU8> {
        let PendingTxKind::Immediate(len) = self.kind else {
            return None;
        };
        Some(self.take_len_into(len, out))
    }

    fn take_poll_into(&mut self, out: &mut [u8; RESPONSE_LEN]) -> Option<NonZeroU8> {
        let PendingTxKind::OnAppPoll(len) = self.kind else {
            return None;
        };
        Some(self.take_len_into(len, out))
    }

    fn take_len_into(&mut self, len: NonZeroU8, out: &mut [u8; RESPONSE_LEN]) -> NonZeroU8 {
        self.kind = PendingTxKind::Empty;
        let count = usize::from(len.get());
        if let (Some(src), Some(dst)) = (self.buf.get(..count), out.get_mut(..count)) {
            dst.copy_from_slice(src);
        }
        len
    }

    #[cfg(test)]
    fn take_any(&mut self, out: &mut [u8; MAX_TX_CHUNK]) -> usize {
        let len = match self.kind {
            PendingTxKind::Empty => return 0,
            PendingTxKind::Immediate(len) | PendingTxKind::OnAppPoll(len) => len,
        };
        self.kind = PendingTxKind::Empty;
        let count = usize::from(len.get());
        if let (Some(src), Some(dst)) = (self.buf.get(..count), out.get_mut(..count)) {
            dst.copy_from_slice(src);
        }
        count
    }

    fn clear_poll_control(&mut self) {
        if let PendingTxKind::OnAppPoll(_) = self.kind {
            self.kind = PendingTxKind::Empty;
        }
    }

    fn clear(&mut self) {
        self.kind = PendingTxKind::Empty;
    }
}

/// Compact TX action returned from a short worker state phase.
#[derive(Clone, Copy)]
#[cfg_attr(test, derive(Debug, PartialEq, Eq))]
pub(crate) enum TxAction {
    None,
    Recovery {
        generation: SessionGen,
    },
    BootSlot {
        seq: u8,
    },
    Stage0Recovery {
        generation: Stage0SessionGen,
        page: lcm_protocol::stage0::Stage0PageIndex,
    },
    Raw {
        len: NonZeroU8,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Stage0Snapshot {
    pub(crate) state: OtaState,
    pub(crate) pages_sent: u8,
    pub(crate) req_page: u8,
    pub(crate) req_version: u32,
    pub(crate) confirm_version: u32,
}

/// Read-only snapshot of bridge status counters and latest captured frame for `CMD_STATUS`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StatusSnapshot<'a> {
    pub(crate) uart_status: UartStatus,
    pub(crate) rx_bytes: u32,
    pub(crate) tx_bytes: u32,
    pub(crate) rx_frames: u32,
    pub(crate) last_frame: &'a [u8],
}

/// Shared state between the UART polling worker and BLE `COMM_CUSTOM_APP_DATA`.
pub struct BridgeState {
    uart_status: UartStatus,
    rx_bytes: u32,
    tx_bytes: u32,
    rx_frames: u32,
    last_frame: CapturedFrame,
    parser: ShortFrameDecoder<MAX_CAPTURED_FRAME>,
    rx_ring: RingBuffer<RX_RING_CAP>,
    pending_tx: PendingTx,
    ota: OtaTransfer,
    boot_slot: BootSlotRequest,
    app_id: AppIdState,
    stage0: Stage0Session,
}

#[cfg(test)]
impl Default for BridgeState {
    fn default() -> Self {
        Self::new()
    }
}

impl BridgeState {
    /// Initialize [`BridgeState`] directly in loader-owned heap memory without
    /// staging the OTA buffers on the `LispBM` init thread stack.
    pub(crate) fn init_in_place() -> impl vescpkg_rs::pin_init::Init<Self, core::convert::Infallible>
    {
        vescpkg_rs::init_in_place!(Self {
            uart_status: UartStatus::NotStarted,
            rx_bytes: 0,
            tx_bytes: 0,
            rx_frames: 0,
            last_frame: CapturedFrame::init_in_place(),
            parser: ShortFrameDecoder::new(),
            rx_ring: RingBuffer::init_in_place(),
            pending_tx: PendingTx::init_in_place(),
            ota: OtaTransfer::init_in_place(),
            boot_slot: BootSlotRequest::init_in_place(),
            app_id: AppIdState::init_in_place(),
            stage0: Stage0Session::init_in_place(),
        })
    }

    /// Create a fresh bridge state with empty buffers.
    #[cfg(test)]
    #[must_use]
    pub const fn new() -> Self {
        Self {
            uart_status: UartStatus::NotStarted,
            rx_bytes: 0,
            tx_bytes: 0,
            rx_frames: 0,
            last_frame: CapturedFrame::new(),
            parser: ShortFrameDecoder::new(),
            rx_ring: RingBuffer::new(),
            pending_tx: PendingTx::new(),
            ota: OtaTransfer::new(),
            boot_slot: BootSlotRequest::new(),
            app_id: AppIdState::new(),
            stage0: Stage0Session::new(),
        }
    }

    fn push_rx_byte_deferred(
        &mut self,
        byte: u8,
        now: SystemInstant,
        ota_reply: &mut [u8; RESPONSE_LEN],
    ) -> TxAction {
        self.rx_bytes = self.rx_bytes.wrapping_add(1);
        self.rx_ring.push(byte);
        let Ok(Some(frame)) = self.parser.push(byte) else {
            return TxAction::None;
        };
        self.rx_frames = self.rx_frames.wrapping_add(1);
        let recorded = self.last_frame.record(frame);
        // The app drains RX before every request, then listens for just 25 ms.
        // Answer the next CRC-checked GET_VALUES or Refloat poll in this tick.
        if recorded && is_app_poll_frame(self.last_frame.as_slice()) {
            let enter = self.stage0.take_enter_ota_into(ota_reply);
            if let TxAction::Raw { .. } = enter {
                return enter;
            }
            if let Some(len) = self.pending_tx.take_poll_into(ota_reply) {
                return TxAction::Raw { len };
            }
            if !self.ota.is_active() {
                if let Some(seq) = self.boot_slot.on_app_poll(ota_reply) {
                    return TxAction::BootSlot { seq };
                }
                if !self.boot_slot.is_active()
                    && let Some(len) = self.app_id.take_query_into(ota_reply)
                {
                    return TxAction::Raw { len };
                }
            }
        }
        if recorded
            && let Some(payload) = vesc_protocol::parse_short_frame(self.last_frame.as_slice())
            && let Some(stage0_event) = lcm_protocol::stage0::decode_request_payload(payload)
        {
            self.pending_tx.clear_poll_control();
            self.app_id.clear();
            return self.stage0.handle_rx_event(
                stage0_event,
                self.last_frame.as_slice(),
                ota_reply,
            );
        }
        let Some(event) = recorded
            .then(|| RecoveryEvent::parse_verified_short_frame(self.last_frame.as_slice()))
            .flatten()
        else {
            return TxAction::None;
        };
        if let RecoveryEvent::AppId(identity) = event {
            self.app_id.record(identity, now);
            return TxAction::None;
        }
        if let RecoveryEvent::BootSlotAck(ack) = event {
            if ack.status == lcm_protocol::recovery::BootSlotStatus::Switching {
                self.app_id.clear();
            }
            self.boot_slot.on_ack(ack);
            return TxAction::None;
        }
        // Any loader frame indicates a transition out of the running app.
        self.app_id.clear();
        if self.ota.handle_recovery_event(event, ota_reply) {
            return TxAction::Recovery {
                generation: self.ota.generation(),
            };
        }
        TxAction::None
    }

    /// Record one received byte from the LCM UART. Returns an immediate OTA
    /// `RESPONSE_LEN` frame if an armed/sending transfer matched a loader `REQUEST`.
    #[cfg(test)]
    pub fn push_rx_byte(&mut self, byte: u8, ota_reply: &mut [u8; RESPONSE_LEN]) -> bool {
        match self.push_rx_byte_deferred(byte, SystemInstant::from_ticks(0), ota_reply) {
            TxAction::Recovery { generation } => {
                self.ota.record_response_sent(generation);
                true
            }
            TxAction::BootSlot { seq } => {
                self.boot_slot
                    .record_sent(seq, lcm_protocol::recovery::BOOT_SLOT_SWITCH_LEN);
                true
            }
            TxAction::Stage0Recovery { generation, page } => {
                self.record_stage0_sent(generation, page, lcm_protocol::stage0::RESPONSE_LEN);
                true
            }
            TxAction::None | TxAction::Raw { .. } => false,
        }
    }

    /// Advance through `chunk[*offset..]` until a recovery response is prepared
    /// in `tx_buf` or all bytes have been consumed.
    pub(crate) fn process_rx_until_action(
        &mut self,
        chunk: &[u8],
        offset: &mut usize,
        now: SystemInstant,
        tx_buf: &mut [u8; RESPONSE_LEN],
    ) -> TxAction {
        let Some(remaining) = chunk.get(*offset..) else {
            return TxAction::None;
        };
        for &byte in remaining {
            *offset = offset.saturating_add(1);
            let action = self.push_rx_byte_deferred(byte, now, tx_buf);
            match action {
                TxAction::None => {}
                TxAction::Recovery { .. }
                | TxAction::Stage0Recovery { .. }
                | TxAction::BootSlot { .. }
                | TxAction::Raw { .. } => return action,
            }
        }
        TxAction::None
    }

    /// Queue raw bytes to be sent to the LCM UART on the next worker tick.
    /// `BENCH_REBOOT_FRAME` and `stage0::ENTER_OTA_FRAME` are held until the
    /// next CRC-checked app poll so they land inside the app's receive window.
    pub fn queue_tx(&mut self, bytes: &[u8]) -> Option<u8> {
        let wait_poll = bytes == lcm_protocol::recovery::BENCH_REBOOT_FRAME
            || bytes == lcm_protocol::stage0::ENTER_OTA_FRAME;
        self.pending_tx.queue(bytes, wait_poll).map(NonZeroU8::get)
    }

    pub(crate) fn set_uart_status(&mut self, status: UartStatus) {
        self.uart_status = status;
    }

    pub(crate) fn record_tx_bytes(&mut self, written: usize) {
        if let Ok(written_u32) = u32::try_from(written) {
            self.tx_bytes = self.tx_bytes.wrapping_add(written_u32);
        }
    }

    pub(crate) fn record_recovery_sent(&mut self, generation: SessionGen, written: usize) {
        self.record_tx_bytes(written);
        self.ota.record_response_sent(generation);
    }

    pub(crate) fn record_boot_slot_sent(&mut self, seq: u8, written: usize) {
        self.record_tx_bytes(written);
        self.boot_slot.record_sent(seq, written);
    }

    pub(crate) fn record_stage0_sent(
        &mut self,
        generation: Stage0SessionGen,
        page: lcm_protocol::stage0::Stage0PageIndex,
        written: usize,
    ) {
        self.record_tx_bytes(written);
        self.stage0.record_sent(generation, page, written);
    }

    pub(crate) fn clear_pending_control_tx(&mut self) {
        self.pending_tx.clear_poll_control();
    }

    pub(crate) fn queue_stage0_enter_ota(&mut self) -> bool {
        if self.stage0.queue_enter_ota() {
            self.app_id.clear();
            true
        } else {
            false
        }
    }

    pub(crate) fn stage0_begin(&mut self) {
        self.ota.reset();
        self.stage0.begin();
        self.pending_tx.clear_poll_control();
        self.boot_slot.clear();
        self.app_id.clear();
    }

    pub(crate) fn stage0_write_page(
        &mut self,
        page: lcm_protocol::stage0::Stage0PageIndex,
        bytes: &[u8; lcm_protocol::recovery::PAGE_SIZE],
    ) -> Stage0PageStatus {
        self.stage0.write_page(page, bytes)
    }

    pub(crate) fn stage0_arm(&mut self, crc32: u32, crc16: u16) -> Result<(), Stage0ArmError> {
        self.stage0.arm(crc32, crc16)
    }

    pub(crate) fn stage0_reset(&mut self) {
        self.stage0.reset();
        self.pending_tx.clear_poll_control();
    }

    pub(crate) const fn stage0_snapshot(&self) -> Stage0Snapshot {
        self.stage0.snapshot()
    }

    pub(crate) fn take_pending_tx_action(&mut self, out: &mut [u8; RESPONSE_LEN]) -> TxAction {
        if let Some(len) = self.pending_tx.take_immediate_into(out) {
            return TxAction::Raw { len };
        }
        TxAction::None
    }

    #[cfg(test)]
    pub(crate) fn take_pending_tx(&mut self, out: &mut [u8; MAX_TX_CHUNK]) -> usize {
        self.pending_tx.take_any(out)
    }

    pub(crate) fn drain_rx(&mut self, out: &mut [u8]) -> usize {
        self.rx_ring.drain(out)
    }

    pub(crate) fn reset_stats(&mut self) {
        self.rx_bytes = 0;
        self.tx_bytes = 0;
        self.rx_frames = 0;
        self.last_frame.clear();
        self.parser.reset();
        self.rx_ring.clear();
        self.pending_tx.clear();
        self.ota.reset();
        self.boot_slot.clear();
        self.app_id.clear();
        self.stage0_reset();
    }

    pub(crate) const fn is_ota_active(&self) -> bool {
        self.ota.is_active() || self.boot_slot.is_active() || self.stage0.is_armed()
    }

    pub(crate) fn status_snapshot(&self) -> StatusSnapshot<'_> {
        StatusSnapshot {
            uart_status: self.uart_status,
            rx_bytes: self.rx_bytes,
            tx_bytes: self.tx_bytes,
            rx_frames: self.rx_frames,
            last_frame: self.last_frame.as_slice(),
        }
    }

    pub(crate) const fn ota(&self) -> &OtaTransfer {
        &self.ota
    }

    pub(crate) fn ota_mut(&mut self) -> &mut OtaTransfer {
        &mut self.ota
    }

    pub(crate) const fn boot_slot(&self) -> &BootSlotRequest {
        &self.boot_slot
    }

    pub(crate) fn boot_slot_mut(&mut self) -> &mut BootSlotRequest {
        &mut self.boot_slot
    }

    pub(crate) const fn app_id(&self) -> &AppIdState {
        &self.app_id
    }

    pub(crate) fn app_id_mut(&mut self) -> &mut AppIdState {
        &mut self.app_id
    }
}

fn is_app_poll_frame(frame: &[u8]) -> bool {
    let Some((&3, body)) = frame.split_last() else {
        return false;
    };
    if let [2, 1, 4, _, _] = body {
        return true;
    }
    if let [2, _, 36, 101, 24, ..] = body {
        return true;
    }
    false
}
