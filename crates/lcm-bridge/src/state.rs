//! Shared bridge state between the UART polling worker and BLE app-data handler.

use core::num::NonZeroU8;

use lcm_protocol::recovery::RESPONSE_LEN;
use vesc_protocol::ShortFrameDecoder;
use vescpkg_rs::SystemInstant;

use crate::app_id::AppIdState;
use crate::boot_slot::BootSlotRequest;
use crate::ota::{OtaTransfer, SessionGen};
use crate::protocol::{
    MAX_CAPTURED_FRAME, MAX_TX_CHUNK, OtaState, RX_RING_CAP, RecoveryEvent, Stage0PageStatus,
    UartStatus,
};
use crate::ring::RingBuffer;
use crate::staging::{
    ArmError as Stage0ArmError, FrameStatus as Stage0FrameStatus, SessionGen as Stage0SessionGen,
    Stage0Staging, WritePageError,
};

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

/// Single-slot staging buffer for raw bytes queued by `CMD_SEND_RAW`.
#[cfg_attr(test, derive(Debug, PartialEq, Eq))]
struct PendingTx {
    buf: [u8; MAX_TX_CHUNK],
    len: Option<NonZeroU8>,
}

impl PendingTx {
    #[cfg(test)]
    const fn new() -> Self {
        Self {
            buf: [0; MAX_TX_CHUNK],
            len: None,
        }
    }

    fn init_in_place() -> impl vescpkg_rs::pin_init::Init<Self, core::convert::Infallible> {
        vescpkg_rs::init_in_place!(Self {
            buf: vescpkg_rs::init_zeroed_bytes(),
            len: None,
        })
    }

    fn queue(&mut self, bytes: &[u8]) -> Option<NonZeroU8> {
        if self.len.is_some() {
            return None;
        }
        let len = u8::try_from(bytes.len()).ok().and_then(NonZeroU8::new)?;
        let dst = self.buf.get_mut(..bytes.len())?;
        dst.copy_from_slice(bytes);
        self.len = Some(len);
        Some(len)
    }

    fn take_into(&mut self, out: &mut [u8; RESPONSE_LEN]) -> Option<NonZeroU8> {
        let len = self.len.take()?;
        let count = usize::from(len.get());
        if let (Some(src), Some(dst)) = (self.buf.get(..count), out.get_mut(..count)) {
            dst.copy_from_slice(src);
        }
        Some(len)
    }

    #[cfg(test)]
    fn take(&mut self, out: &mut [u8; MAX_TX_CHUNK]) -> usize {
        let Some(len) = self.len.take() else {
            return 0;
        };
        let len = usize::from(len.get());
        if let (Some(src), Some(dst)) = (self.buf.get(..len), out.get_mut(..len)) {
            dst.copy_from_slice(src);
        }
        len
    }

    fn clear(&mut self) {
        self.len = None;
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
    pending_tx_wait_poll: bool,
    ota: OtaTransfer,
    boot_slot: BootSlotRequest,
    app_id: AppIdState,
    stage0: Stage0Staging,
    stage0_enter_gen: Option<Stage0SessionGen>,
    stage0_state: OtaState,
    stage0_pages_sent: u8,
    stage0_req_page: u8,
    stage0_req_version: u32,
    stage0_confirm_version: u32,
}

#[cfg(test)]
impl Default for BridgeState {
    fn default() -> Self {
        Self::new()
    }
}

impl BridgeState {
    /// Initialize [`BridgeState`] directly in loader-owned heap memory without
    /// staging the 4 KiB OTA slot buffer on the `LispBM` init thread stack.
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
            pending_tx_wait_poll: false,
            ota: OtaTransfer::init_in_place(),
            boot_slot: BootSlotRequest::init_in_place(),
            app_id: AppIdState::init_in_place(),
            stage0: Stage0Staging::init_in_place(),
            stage0_enter_gen: None,
            stage0_state: OtaState::Idle,
            stage0_pages_sent: 0,
            stage0_req_page: 0xff,
            stage0_req_version: 0,
            stage0_confirm_version: 0,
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
            pending_tx_wait_poll: false,
            ota: OtaTransfer::new(),
            boot_slot: BootSlotRequest::new(),
            app_id: AppIdState::new(),
            stage0: Stage0Staging::new(),
            stage0_enter_gen: None,
            stage0_state: OtaState::Idle,
            stage0_pages_sent: 0,
            stage0_req_page: 0xff,
            stage0_req_version: 0,
            stage0_confirm_version: 0,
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
            if let Some(enter_gen) = self.stage0_enter_gen.take()
                && self.stage0.armed_generation() == Some(enter_gen)
                && let Some((dst, _)) = ota_reply
                    .split_first_chunk_mut::<{ lcm_protocol::stage0::ENTER_OTA_FRAME.len() }>()
                && let Some(len) = u8::try_from(lcm_protocol::stage0::ENTER_OTA_FRAME.len())
                    .ok()
                    .and_then(NonZeroU8::new)
            {
                dst.copy_from_slice(&lcm_protocol::stage0::ENTER_OTA_FRAME);
                return TxAction::Raw { len };
            }
            if self.pending_tx_wait_poll
                && let Some(len) = self.pending_tx.take_into(ota_reply)
            {
                self.pending_tx_wait_poll = false;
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
            return self.handle_stage0_rx_event(stage0_event, ota_reply);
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

    fn handle_stage0_rx_event(
        &mut self,
        stage0_event: lcm_protocol::stage0::Stage0WireEvent,
        ota_reply: &mut [u8; RESPONSE_LEN],
    ) -> TxAction {
        // Any Stage 0 loader frame means the LCM has already left Stage 1;
        // cancel any pending ENTER_OTA trigger so it cannot fire after flash.
        self.stage0_enter_gen = None;
        if self.pending_tx_wait_poll {
            self.pending_tx.clear();
            self.pending_tx_wait_poll = false;
        }
        self.app_id.clear();
        if self.stage0.armed_generation().is_some()
            && let Some((stage0_reply, _)) =
                ota_reply.split_first_chunk_mut::<{ lcm_protocol::stage0::RESPONSE_LEN }>()
        {
            match stage0_event {
                lcm_protocol::stage0::Stage0WireEvent::Request {
                    page,
                    current_version,
                } => {
                    self.stage0_req_page = page.as_u8();
                    self.stage0_req_version = current_version;
                    if let Stage0FrameStatus::Response { generation, page } = self
                        .stage0
                        .handle_frame(self.last_frame.as_slice(), stage0_reply)
                    {
                        self.stage0_state = OtaState::Sending;
                        return TxAction::Stage0Recovery { generation, page };
                    }
                }
                lcm_protocol::stage0::Stage0WireEvent::Confirm { version } => {
                    if let Stage0FrameStatus::Confirmed { .. } = self
                        .stage0
                        .handle_frame(self.last_frame.as_slice(), stage0_reply)
                    {
                        self.stage0_state = OtaState::Done;
                        self.stage0_pages_sent = self.stage0.served_count();
                        self.stage0_confirm_version = version.get();
                    }
                }
            }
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
    /// in `tx_buf` or all bytes have been consumed. Returns the action carrying
    /// the session generation needed to account for a completed UART write.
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
    /// next CRC-checked app poll so they land inside the app's receive window
    /// instead of being drained beforehand.
    pub fn queue_tx(&mut self, bytes: &[u8]) -> Option<u8> {
        let len = self.pending_tx.queue(bytes).map(NonZeroU8::get)?;
        self.pending_tx_wait_poll = bytes == lcm_protocol::recovery::BENCH_REBOOT_FRAME
            || bytes == lcm_protocol::stage0::ENTER_OTA_FRAME;
        Some(len)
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
        if written == lcm_protocol::stage0::RESPONSE_LEN
            && self.stage0.record_response_sent(generation, page)
        {
            self.stage0_pages_sent = self.stage0.served_count();
        }
    }

    pub(crate) fn clear_pending_control_tx(&mut self) {
        if self.pending_tx_wait_poll {
            self.pending_tx.clear();
            self.pending_tx_wait_poll = false;
        }
    }

    pub(crate) fn queue_stage0_enter_ota(&mut self) -> bool {
        let Some(generation) = self.stage0.armed_generation() else {
            return false;
        };
        self.stage0_enter_gen = Some(generation);
        self.app_id.clear();
        true
    }

    pub(crate) fn stage0_begin(&mut self) {
        self.ota.reset();
        self.stage0.begin();
        self.stage0_enter_gen = None;
        self.clear_pending_control_tx();
        self.stage0_state = OtaState::Loading;
        self.stage0_pages_sent = 0;
        self.stage0_req_page = 0xff;
        self.stage0_req_version = 0;
        self.stage0_confirm_version = 0;
        self.boot_slot.clear();
        self.app_id.clear();
    }

    pub(crate) fn stage0_write_page(
        &mut self,
        page: lcm_protocol::stage0::Stage0PageIndex,
        bytes: &[u8; lcm_protocol::recovery::PAGE_SIZE],
    ) -> Stage0PageStatus {
        match self.stage0.write_page(page, bytes) {
            Ok(()) => Stage0PageStatus::Accepted(page),
            Err(WritePageError::NotLoading) => Stage0PageStatus::Rejected,
        }
    }

    pub(crate) fn stage0_arm(&mut self, crc32: u32, crc16: u16) -> Result<(), Stage0ArmError> {
        self.stage0.arm(crc32, crc16)?;
        self.stage0_state = OtaState::Armed;
        Ok(())
    }

    pub(crate) fn stage0_reset(&mut self) {
        self.stage0.reset();
        self.stage0_enter_gen = None;
        self.clear_pending_control_tx();
        self.stage0_state = OtaState::Idle;
        self.stage0_pages_sent = 0;
        self.stage0_req_page = 0xff;
        self.stage0_req_version = 0;
        self.stage0_confirm_version = 0;
    }

    pub(crate) const fn stage0_snapshot(&self) -> Stage0Snapshot {
        Stage0Snapshot {
            state: self.stage0_state,
            pages_sent: self.stage0_pages_sent,
            req_page: self.stage0_req_page,
            req_version: self.stage0_req_version,
            confirm_version: self.stage0_confirm_version,
        }
    }

    pub(crate) fn take_pending_tx_action(&mut self, out: &mut [u8; RESPONSE_LEN]) -> TxAction {
        if self.pending_tx_wait_poll {
            return TxAction::None;
        }
        if let Some(len) = self.pending_tx.take_into(out) {
            return TxAction::Raw { len };
        }
        TxAction::None
    }

    #[cfg(test)]
    pub(crate) fn take_pending_tx(&mut self, out: &mut [u8; MAX_TX_CHUNK]) -> usize {
        self.pending_tx_wait_poll = false;
        self.pending_tx.take(out)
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
        self.pending_tx_wait_poll = false;
        self.ota.reset();
        self.boot_slot.clear();
        self.app_id.clear();
        self.stage0_reset();
    }

    pub(crate) const fn is_ota_active(&self) -> bool {
        self.ota.is_active()
            || self.boot_slot.is_active()
            || self.stage0.armed_generation().is_some()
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

#[cfg(test)]
mod tests {
    use super::*;
    use vescpkg_rs::pin_init::PtrPinWith;

    #[test]
    fn bench_reboot_waits_for_app_poll_even_when_ota_armed() {
        use lcm_protocol::recovery::{BENCH_REBOOT_FRAME, PAGE_SIZE, PAGES_PER_SLOT, SLOT_SIZE};
        let mut state = BridgeState::new();
        let mut reply = [0_u8; crate::MAX_REPLY_LEN];
        let image = [0x55_u8; SLOT_SIZE];
        let mut begin = [0_u8; 6];
        begin[0] = crate::protocol::CMD_OTA_BEGIN;
        begin[1] = 0;
        begin[2..6].copy_from_slice(&9_u32.to_le_bytes());
        assert_eq!(
            crate::handle_command(&mut state, &begin, &mut reply),
            Some(2)
        );
        for page in 0..PAGES_PER_SLOT {
            let mut pkt = [0_u8; 2 + PAGE_SIZE];
            pkt[0] = crate::protocol::CMD_OTA_PAGE;
            pkt[1] = u8::try_from(page).unwrap();
            pkt[2..].copy_from_slice(&image[page * PAGE_SIZE..(page + 1) * PAGE_SIZE]);
            assert_eq!(crate::handle_command(&mut state, &pkt, &mut reply), Some(2));
        }
        let crc = lcm_protocol::crc(&image).to_be_bytes();
        assert_eq!(
            crate::handle_command(
                &mut state,
                &[crate::protocol::CMD_OTA_ARM, crc[0], crc[1]],
                &mut reply
            ),
            Some(2)
        );
        assert!(state.is_ota_active());
        assert_eq!(state.queue_tx(&BENCH_REBOOT_FRAME), Some(10));
        let mut tx = [0_u8; RESPONSE_LEN];
        // Held until the next CRC-checked app poll.
        assert!(matches!(
            state.take_pending_tx_action(&mut tx),
            TxAction::None
        ));
        let poll = [2_u8, 1, 4, 0x40, 0x84, 3];
        let mut offset = 0;
        assert!(matches!(
            state.process_rx_until_action(&poll, &mut offset, SystemInstant::from_ticks(1), &mut tx),
            TxAction::Raw { len } if len.get() == 10
        ));
        assert_eq!(&tx[..10], &BENCH_REBOOT_FRAME);
        // Subsequent poll sees nothing left in pending_tx.
        let mut offset = 0;
        assert!(matches!(
            state.process_rx_until_action(
                &poll,
                &mut offset,
                SystemInstant::from_ticks(2),
                &mut tx
            ),
            TxAction::None
        ));
    }

    #[test]
    fn queue_tx_enforces_capacity_and_single_slot_busy_guard() {
        let mut state = BridgeState::new();
        assert_eq!(state.queue_tx(&[]), None);
        assert_eq!(state.queue_tx(&[0_u8; MAX_TX_CHUNK + 1]), None);

        assert_eq!(state.queue_tx(&[1, 2, 3]), Some(3));
        assert_eq!(state.queue_tx(&[4]), None);

        let mut out = [0_u8; MAX_TX_CHUNK];
        assert_eq!(state.take_pending_tx(&mut out), 3);
        assert_eq!(&out[..3], &[1, 2, 3]);
        assert_eq!(state.take_pending_tx(&mut out), 0);

        assert_eq!(state.queue_tx(&[4]), Some(1));
    }

    #[test]
    fn reset_stats_preserves_uart_status_and_clears_buffers() {
        let mut state = BridgeState::new();
        state.set_uart_status(UartStatus::Ready);
        let mut ota_reply = [0_u8; RESPONSE_LEN];
        assert!(!state.push_rx_byte(0xaa, &mut ota_reply));
        state.record_tx_bytes(12);
        assert_eq!(state.queue_tx(&[0x01, 0x02]), Some(2));

        state.reset_stats();
        let snap = state.status_snapshot();
        assert_eq!(snap.uart_status, UartStatus::Ready);
        assert_eq!(snap.rx_bytes, 0);
        assert_eq!(snap.tx_bytes, 0);
        assert_eq!(snap.rx_frames, 0);
        assert_eq!(snap.last_frame, []);

        let mut drained = [0_u8; 8];
        assert_eq!(state.drain_rx(&mut drained), 0);
        let mut tx = [0_u8; MAX_TX_CHUNK];
        assert_eq!(state.take_pending_tx(&mut tx), 0);
    }

    #[test]
    fn init_in_place_matches_new() {
        let pinned = std::boxed::Box::pin_with(BridgeState::init_in_place()).unwrap();
        let fresh = BridgeState::new();
        assert_eq!(pinned.status_snapshot(), fresh.status_snapshot());
        assert_eq!(pinned.stage0_snapshot(), fresh.stage0_snapshot());
        assert_eq!(pinned.ota().snapshot(), fresh.ota().snapshot());
    }

    #[test]
    fn armed_stage0_request_returns_a_144_byte_recovery_action() {
        let mut state = BridgeState::new();
        let mut body = [0x5a_u8; 256];
        body[..4].copy_from_slice(&0x2000_0800_u32.to_le_bytes());
        body[4..8].copy_from_slice(&(lcm_protocol::stage0::APP_BASE + 201).to_le_bytes());
        body[192..200].copy_from_slice(lcm_protocol::stage0::STAGE1_APP_MARKER);
        let image = lcm_protocol::stage0::package_stage0_app(
            lcm_protocol::stage0::ImageVersion::try_new(9).unwrap(),
            &body,
        )
        .unwrap();
        state.stage0_begin();
        for page in 0..lcm_protocol::stage0::APP_PAGES_U8 {
            let index = lcm_protocol::stage0::Stage0PageIndex::try_new(page).unwrap();
            let start = usize::from(page) * lcm_protocol::recovery::PAGE_SIZE;
            let bytes = <&[u8; lcm_protocol::recovery::PAGE_SIZE]>::try_from(
                &image[start..start + lcm_protocol::recovery::PAGE_SIZE],
            )
            .unwrap();
            assert_eq!(state.stage0.write_page(index, bytes), Ok(()));
        }
        let mut crc32 = u32::MAX;
        for byte in image {
            crc32 ^= u32::from(byte);
            for _ in 0..8 {
                let mask = 0_u32.wrapping_sub(crc32 & 1);
                crc32 = (crc32 >> 1) ^ (0xedb8_8320 & mask);
            }
        }
        assert_eq!(state.stage0_arm(!crc32, lcm_protocol::crc(&image)), Ok(()));

        let mut request = [0_u8; lcm_protocol::stage0::REQUEST_LEN];
        request[1] = 11;
        request[2..7].copy_from_slice(&lcm_protocol::stage0::FRAME_PREFIX);
        request[8] = 7;
        request[9..13].copy_from_slice(&5_u32.to_le_bytes());
        assert!(vesc_protocol::seal_short_frame(&mut request));
        assert!(vesc_protocol::parse_short_frame(&request).is_some());
        assert!(
            lcm_protocol::stage0::decode_request_payload(
                vesc_protocol::parse_short_frame(&request).unwrap()
            )
            .is_some()
        );
        assert!(state.stage0.armed_generation().is_some());
        let mut output = [0_u8; RESPONSE_LEN];
        let mut offset = 0;
        let action = state.process_rx_until_action(
            &request,
            &mut offset,
            SystemInstant::from_ticks(1),
            &mut output,
        );
        let TxAction::Stage0Recovery { generation, page } = action else {
            panic!("expected Stage 0 recovery action");
        };
        assert_eq!(output[1], 139);
        assert_eq!(
            &output[13..141],
            &image[7 * lcm_protocol::recovery::PAGE_SIZE..8 * lcm_protocol::recovery::PAGE_SIZE]
        );
        // A partial UART write must not advance pages_sent.
        state.record_stage0_sent(generation, page, 12);
        assert_eq!(state.stage0_snapshot().pages_sent, 0);
        state.record_stage0_sent(generation, page, lcm_protocol::stage0::RESPONSE_LEN);
        assert_eq!(state.stage0_snapshot().pages_sent, 1);
        assert!(state.is_ota_active());
    }

    #[test]
    fn processes_two_recovery_requests_in_one_64_byte_chunk_and_defers_accounting() {
        use crate::protocol::{CMD_OTA_ARM, CMD_OTA_BEGIN, CMD_OTA_PAGE};
        use lcm_protocol::recovery::PAGES_PER_SLOT;
        use lcm_protocol::recovery::{FRAME_PREFIX, PAGE_SIZE, REQUEST_LEN, SLOT_SIZE};
        use vesc_protocol::seal_short_frame;

        let mut state = BridgeState::new();
        let mut reply = [0_u8; 2 + PAGE_SIZE];
        let mut image = [0_u8; SLOT_SIZE];
        for (idx, byte) in image.iter_mut().enumerate() {
            *byte = u8::try_from(idx / PAGE_SIZE).unwrap();
        }

        // Load and arm slot 1 version 7.
        let mut begin = [0_u8; 6];
        begin[0] = CMD_OTA_BEGIN;
        begin[1] = 1;
        begin[2..6].copy_from_slice(&7_u32.to_le_bytes());
        assert_eq!(
            crate::handle_command(&mut state, &begin, &mut reply),
            Some(2)
        );
        for page in 0..PAGES_PER_SLOT {
            let mut pkt = [0_u8; 2 + PAGE_SIZE];
            pkt[0] = CMD_OTA_PAGE;
            pkt[1] = u8::try_from(page).unwrap();
            pkt[2..].copy_from_slice(&image[page * PAGE_SIZE..(page + 1) * PAGE_SIZE]);
            assert_eq!(crate::handle_command(&mut state, &pkt, &mut reply), Some(2));
        }
        let crc = lcm_protocol::crc(&image).to_be_bytes();
        assert_eq!(
            crate::handle_command(&mut state, &[CMD_OTA_ARM, crc[0], crc[1]], &mut reply),
            Some(2)
        );

        // Pack two complete 16-byte recovery requests into one 64-byte chunk.
        let mut chunk = [0xee_u8; 64];
        let make_req = |page: u8| {
            let mut req = [0_u8; REQUEST_LEN];
            req[2..7].copy_from_slice(&FRAME_PREFIX);
            req[7] = 1;
            req[8] = page;
            req[9..13].copy_from_slice(&6_u32.to_le_bytes());
            assert!(seal_short_frame(&mut req));
            req
        };
        let req1 = make_req(31);
        let req2 = make_req(0);
        chunk[..REQUEST_LEN].copy_from_slice(&req1);
        chunk[REQUEST_LEN..2 * REQUEST_LEN].copy_from_slice(&req2);

        let mut offset = 0_usize;
        let mut tx_buf = [0xa5_u8; RESPONSE_LEN];

        // First request prepared at offset 16; counter not yet incremented.
        let action1 = state.process_rx_until_action(
            &chunk,
            &mut offset,
            SystemInstant::from_ticks(0),
            &mut tx_buf,
        );
        assert_eq!(offset, REQUEST_LEN);
        let TxAction::Recovery { generation: gen1 } = action1 else {
            panic!("expected recovery action 1, got {action1:?}");
        };
        assert_eq!(tx_buf[7], 1);
        assert_eq!(tx_buf[8], 31);
        assert_eq!(&tx_buf[9..13], &6_u32.to_le_bytes());
        assert_eq!(&tx_buf[13..141], &[31_u8; PAGE_SIZE]);
        assert_eq!(state.ota().snapshot().pages_sent, 0);
        assert_eq!(state.status_snapshot().tx_bytes, 0);

        // Simulate successful UART write for request 1.
        state.record_recovery_sent(gen1, RESPONSE_LEN);
        assert_eq!(state.ota().snapshot().state, crate::OtaState::Sending);
        assert_eq!(state.ota().snapshot().pages_sent, 1);
        assert_eq!(
            state.status_snapshot().tx_bytes,
            u32::try_from(RESPONSE_LEN).unwrap()
        );

        // Second request prepared at offset 32.
        let action2 = state.process_rx_until_action(
            &chunk,
            &mut offset,
            SystemInstant::from_ticks(0),
            &mut tx_buf,
        );
        assert_eq!(offset, 2 * REQUEST_LEN);
        let TxAction::Recovery { generation: gen2 } = action2 else {
            panic!("expected recovery action 2, got {action2:?}");
        };
        assert_eq!(tx_buf[7], 1);
        assert_eq!(tx_buf[8], 0);
        assert_eq!(&tx_buf[9..13], &6_u32.to_le_bytes());
        assert_eq!(&tx_buf[13..141], &[0_u8; PAGE_SIZE]);

        // Simulate FAILED UART write: do not call record_recovery_sent.
        assert_eq!(state.ota().snapshot().pages_sent, 1);
        assert_eq!(
            state.status_snapshot().tx_bytes,
            u32::try_from(RESPONSE_LEN).unwrap()
        );
        let _ = gen2;

        // Remaining bytes in chunk produce no action and preserve offset progression.
        let action3 = state.process_rx_until_action(
            &chunk,
            &mut offset,
            SystemInstant::from_ticks(0),
            &mut tx_buf,
        );
        assert_eq!(action3, TxAction::None);
        assert_eq!(offset, chunk.len());
    }
}
