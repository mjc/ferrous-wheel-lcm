//! Short VESC frames. See lukash/refloat 4d800386f2 src/lcm.c and src/state.c.
use crate::{Board, MAX_FRAME};

const POLL: [u8; 3] = [36, 101, 24];
const VALUES: u8 = 4;

/// Rejected packet. Invalid input never counts as a successful poll.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// Missing delimiter, bad CRC, or incorrect frame length.
    Frame,
    /// Unsupported command or invalid telemetry fields.
    Payload,
    /// No matching request in flight.
    Unexpected,
}

/// Meaning of the state-dependent byte in a Refloat reply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Motion {
    /// Stopped or charging.
    Parked {
        /// Absolute pitch, zero when lift detection is disabled.
        pitch: u8,
    },
    /// Running, including tiltback, wheelslip, darkride or flywheel.
    Riding {
        /// Absolute motor duty in percent.
        duty: u8,
        /// Darkride reverses the lights.
        inverted: bool,
    },
}

/// Source of a telemetry sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// External light module poll.
    Refloat,
    /// Generic VESC GET_VALUES fallback.
    Vesc,
}

/// One complete sample. No pointers into the receive buffer survive decoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Telemetry {
    /// Wire format.
    pub source: Source,
    /// State used for display only.
    pub motion: Motion,
    /// Low four bits of Refloat state, absent on fallback.
    pub state: Option<u8>,
    /// Left and right contacts as a bitmask.
    pub pads: u8,
    /// Refloat handtest flag.
    pub handtest: bool,
    /// Motor fault code.
    pub fault: u8,
    /// Electrical RPM.
    pub erpm: i32,
    /// Signed battery current in hundredths of an amp.
    pub input_centiamps: i32,
    /// Pack voltage in tenths of a volt.
    pub decivolts: u16,
    /// Riding light, idle light and status bar percentages.
    pub brightness: Option<[u8; 3]>,
}

/// A disabled external module is an explicit response with no telemetry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reply {
    /// Refloat returned the header alone.
    Disabled,
    /// Validated telemetry.
    Sample(Telemetry),
}

// Bitwise XMODEM avoids a 512-byte lookup table.
/// VESC UART CRC-16/XMODEM.
pub const fn crc(mut bytes: &[u8]) -> u16 {
    let mut crc = 0u16;
    while let Some((&byte, rest)) = bytes.split_first() {
        bytes = rest;
        crc ^= (byte as u16) << 8;
        let mut bits = 8;
        while bits != 0 {
            bits -= 1;
            crc = (crc << 1) ^ if crc & 0x8000 != 0 { 0x1021 } else { 0 };
        }
    }
    crc
}

/// Decode exactly one UART frame. The receive driver must discard partial
/// frames on timeout or overrun. Optional relay bytes never dispatch commands.
pub fn decode(frame: &[u8]) -> Result<Reply, Error> {
    let [2, len, body @ .., hi, lo, 3] = frame else {
        return Err(Error::Frame);
    };
    if frame.len() > MAX_FRAME
        || usize::from(*len) != body.len()
        || crc(body) != u16::from_be_bytes([*hi, *lo])
    {
        return Err(Error::Frame);
    }
    if body == POLL {
        return Ok(Reply::Disabled);
    }
    if body.first() == Some(&VALUES) {
        return values(body).map(Reply::Sample);
    }
    let &[
        36,
        101,
        24,
        flags,
        fault,
        level,
        rh,
        rl,
        ch,
        cl,
        vh,
        vl,
        ref rest @ ..,
    ] = body
    else {
        return Err(Error::Payload);
    };
    let state = flags & 15;
    let motion = match state {
        1..=5 if level <= 100 => Motion::Riding {
            duty: level,
            inverted: state == 4,
        },
        0 | 6..=15 if level <= 180 => Motion::Parked { pitch: level },
        _ => return Err(Error::Payload),
    };
    let brightness = match *rest {
        [] => None,
        [a @ 0..=100, b @ 0..=100, c @ 0..=100, ..] => Some([a, b, c]),
        _ => return Err(Error::Payload),
    };
    if flags & 0x40 != 0 {
        return Err(Error::Payload);
    }
    Ok(Reply::Sample(Telemetry {
        source: Source::Refloat,
        motion,
        state: Some(state),
        pads: (flags >> 4) & 3,
        handtest: flags & 128 != 0,
        fault,
        erpm: i32::from(i16::from_be_bytes([rh, rl])),
        input_centiamps: i32::from(i16::from_be_bytes([ch, cl])) * 100,
        decivolts: voltage(vh, vl)?,
        brightness,
    }))
}

// Inlining lets the LCM keep just the validity check when it needs no display.
#[inline(always)]
fn voltage(hi: u8, lo: u8) -> Result<u16, Error> {
    let v = i16::from_be_bytes([hi, lo]);
    if v <= 0 {
        return Err(Error::Payload);
    }
    Ok(v as u16)
}

fn values(body: &[u8]) -> Result<Telemetry, Error> {
    // Through the fault byte of the full GET_VALUES response. Later firmware
    // appends PID, controller ID, temperatures, d/q voltages and status.
    let bytes: &[u8; 54] = body.first_chunk().ok_or(Error::Payload)?;
    let input_centiamps = i32::from_be_bytes([bytes[9], bytes[10], bytes[11], bytes[12]]);
    let permille = i16::from_be_bytes([bytes[21], bytes[22]]).unsigned_abs();
    if permille > 1000 {
        return Err(Error::Payload);
    }
    let erpm = i32::from_be_bytes([bytes[23], bytes[24], bytes[25], bytes[26]]);
    let motion = if erpm.unsigned_abs() > 100 || input_centiamps.unsigned_abs() > 100 {
        Motion::Riding {
            duty: (permille / 10) as u8,
            inverted: false,
        }
    } else {
        Motion::Parked { pitch: 0 }
    };
    Ok(Telemetry {
        source: Source::Vesc,
        motion,
        state: None,
        pads: 0,
        handtest: false,
        fault: bytes[53],
        erpm,
        input_centiamps,
        decivolts: voltage(bytes[27], bytes[28])?,
        brightness: None,
    })
}

const fn finish(frame: &mut [u8]) {
    let (header, rest) = frame.split_at_mut(2);
    let (body, tail) = rest.split_at_mut(rest.len() - 3);
    header[0] = 2;
    header[1] = body.len() as u8;
    let [hi, lo] = crc(body).to_be_bytes();
    tail.copy_from_slice(&[hi, lo, 3]);
}

// All poll requests are constant. Store complete frames in flash, including
// the terminating NUL of the optional Refloat device name and the wire CRC.
const fn poll<const N: usize>(name: &[u8]) -> [u8; N] {
    let mut frame = [0; N];
    let (_, rest) = frame.split_at_mut(2);
    let (cmd, rest) = rest.split_at_mut(POLL.len());
    cmd.copy_from_slice(&POLL);
    let (id, _) = rest.split_at_mut(rest.len() - 3);
    id.copy_from_slice(name);
    finish(&mut frame);
    frame
}

const GET_VALUES: [u8; 6] = {
    let mut frame = [0, 0, VALUES, 0, 0, 0];
    finish(&mut frame);
    frame
};

/// Encode a Refloat charging notification from measured tenths of volts and amps.
/// Only boards with validated charger sensing should send this.
pub fn encode_charge(active: bool, decivolts: i16, deciamps: i16) -> [u8; 14] {
    let [vh, vl] = decivolts.to_be_bytes();
    let [ch, cl] = deciamps.to_be_bytes();
    let mut out = [
        0,
        0,
        36,
        101,
        28,
        151,
        u8::from(active),
        vh,
        vl,
        ch,
        cl,
        0,
        0,
        0,
    ];
    finish(&mut out);
    out
}

/// Single outstanding request. Start a new slot only after a reply or timeout.
#[derive(Default)]
pub struct Link {
    pending: Option<Source>,
    identified: bool,
    misses: u8,
    fallback_slots: u8,
}

impl Link {
    /// Return the next short packet. After three missed polls or a disabled
    /// response, spend 49 slots on GET_VALUES before rechecking Refloat.
    pub fn request(&mut self, board: Board) -> &'static [u8] {
        if self.pending == Some(Source::Refloat) {
            self.misses += 1;
            if self.misses >= 3 {
                self.fallback();
            }
        }
        if self.fallback_slots > 0 {
            self.fallback_slots -= 1;
            self.pending = Some(Source::Vesc);
            return &GET_VALUES;
        }
        self.pending = Some(Source::Refloat);
        if self.identified {
            return &const { poll::<8>(b"") };
        }
        match board {
            Board::PintV => &const { poll::<20>(b"PintV_0_1_0\0") },
            Board::Xrv => &const { poll::<18>(b"XRV_0_1_0\0") },
            Board::Gtv => &const { poll::<18>(b"GTV_0_1_0\0") },
            Board::AdvP42a | Board::AdvDg40 => &const { poll::<18>(b"ADV_0_1_0\0") },
            Board::Adv2 => &const { poll::<19>(b"ADV2_0_1_0\0") },
        }
    }

    fn fallback(&mut self) {
        self.identified = false;
        self.fallback_slots = 49;
        self.misses = 2;
    }

    /// Accept one matching reply. A corrupt packet leaves the slot pending.
    pub fn receive(&mut self, frame: &[u8]) -> Result<Option<Telemetry>, Error> {
        let reply = decode(frame)?;
        let source = match reply {
            Reply::Disabled => Source::Refloat,
            Reply::Sample(t) => t.source,
        };
        if self.pending != Some(source) {
            return Err(Error::Unexpected);
        }
        self.pending = None;
        match reply {
            Reply::Disabled => {
                self.fallback();
                Ok(None)
            }
            Reply::Sample(t) => {
                if source == Source::Refloat {
                    self.identified = true;
                    self.misses = 0;
                }
                Ok(Some(t))
            }
        }
    }
}
