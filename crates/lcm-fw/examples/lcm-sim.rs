//! Terminal ANSI truecolor LED-bar visualizer driving the real [`lcm_fw::app::App`].
//!
//! Run on the host with:
//! ```text
//! cargo run --locked -p lcm-fw --example lcm-sim -- --demo
//! cargo run --locked -p lcm-fw --example lcm-sim -- --board adv2 --interactive
//! cargo run --locked -p lcm-fw --example lcm-sim -- --demo --delay-ms 0 --no-ansi
//! ```

#![forbid(unsafe_code)]
#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(
    not(test),
    deny(
        clippy::as_conversions,
        clippy::cast_lossless,
        clippy::cast_possible_truncation,
        clippy::cast_possible_wrap,
        clippy::cast_sign_loss
    )
)]

#[cfg(target_os = "none")]
fn main() {}

#[cfg(not(target_os = "none"))]
fn main() -> std::process::ExitCode {
    sim::entry()
}

#[cfg(not(target_os = "none"))]
mod sim {
    use core::fmt::Write as _;
    use hk32f030m::EepromRegion;
    use lcm_core::{Headlight, HeadlightDrive, MAX_FRAME, RefloatState, anim::BAR_PIXELS};
    use lcm_fw::app::{App, AppAction, Platform};
    use refloat_protocol::{
        Decivolts, FootpadState, LCM_POLL_HEADER, LcmBrightness, LcmExtension, LcmFlags,
        LcmPollReply, LcmSample, POLL_FRAME_OVERHEAD, Percent, PitchDegrees, Relay,
        encode_lcm_poll_reply_frame_into,
    };
    use std::io::{self, BufRead, Write};
    use std::process::ExitCode;
    use std::thread;
    use std::time::Duration;
    use vesc_protocol::parse_short_frame;
    use vesc_protocol::telemetry::{SelectiveValuesLcm, VALUES_SETUP_LCM_FRAME_LEN};

    /// State of charge reported unless a scenario sets its own.
    const DEFAULT_BATTERY_PCT: u8 = 80;
    const DEFAULT_BRIGHTNESS: [u8; 3] = [85, 25, 100];
    const DEFAULT_DEMO_DELAY_MS: u64 = 80;
    // One tick to debounce the press, 31 parked samples, and up to five slow
    // polls, which land on every eighth tick.
    const SHUTDOWN_HOLD_TICKS: usize = 37;
    // Battery polls take every other slow slot, so this dwell always catches one.
    const BATTERY_POLL_TICKS: usize = 16;

    /// Target board profile selected on the CLI.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum SimBoard {
        PintV,
        Adv2,
    }

    /// Execution mode selected on the CLI.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum SimMode {
        Demo,
        Interactive,
    }

    /// Parsed CLI configuration.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct CliConfig {
        pub board: SimBoard,
        pub mode: SimMode,
        pub delay_ms: u64,
        pub ansi: bool,
        pub show_help: bool,
    }

    impl Default for CliConfig {
        fn default() -> Self {
            Self {
                board: SimBoard::PintV,
                mode: SimMode::Demo,
                delay_ms: DEFAULT_DEMO_DELAY_MS,
                ansi: true,
                show_help: false,
            }
        }
    }

    /// Parse CLI arguments without external dependencies.
    pub fn parse_args<I, S>(args: I) -> Result<CliConfig, String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut config = CliConfig::default();
        let mut delay_override = None;
        let mut iter = args.into_iter();
        while let Some(arg) = iter.next() {
            match arg.as_ref() {
                "--board" => {
                    let value = iter.next().ok_or_else(|| {
                        "missing value for --board (expected pintv|adv2)".to_owned()
                    })?;
                    config.board = match value.as_ref() {
                        "pintv" => SimBoard::PintV,
                        "adv2" => SimBoard::Adv2,
                        other => {
                            return Err(format!("unknown board '{other}' (expected pintv|adv2)"));
                        }
                    };
                }
                "--demo" => {
                    config.mode = SimMode::Demo;
                }
                "--interactive" => {
                    config.mode = SimMode::Interactive;
                }
                "--delay-ms" => {
                    let value = iter.next().ok_or_else(|| {
                        "missing value for --delay-ms (expected integer ms)".to_owned()
                    })?;
                    let ms = value.as_ref().parse::<u64>().map_err(|_| {
                        format!(
                            "invalid --delay-ms value '{}' (expected u64)",
                            value.as_ref()
                        )
                    })?;
                    delay_override = Some(ms);
                }
                "--no-ansi" => {
                    config.ansi = false;
                }
                "--help" | "-h" => {
                    config.show_help = true;
                }
                other => {
                    return Err(format!("unknown argument '{other}' (try --help)"));
                }
            }
        }
        config.delay_ms = match (config.mode, delay_override) {
            (_, Some(ms)) => ms,
            (SimMode::Demo, None) => DEFAULT_DEMO_DELAY_MS,
            (SimMode::Interactive, None) => 0,
        };
        Ok(config)
    }

    pub fn cli_usage() -> &'static str {
        "\
Usage: lcm-sim [OPTIONS]

Options:
  --board pintv|adv2   Select board profile and battery curve (default: pintv)
  --demo               Run scripted telemetry tour (default)
  --interactive        Read line commands from stdin
  --delay-ms <u64>     Delay between rendered ticks in ms (default: 80 demo, 0 interactive)
  --no-ansi            Render deterministic plain text instead of ANSI truecolor
  -h, --help           Show this help text"
    }

    pub fn interactive_help() -> &'static str {
        "\
Commands:
  standby
  park [v=600] [pads=0..3] [pitch=0]
  ride [v=600] [erpm=1200] [duty=40] [dark=0|1] [fault=0]
  vesc [v=600] [erpm=0] [duty=0] [fault=0]
  click
  hold [ticks=37]
  step [n=1]
  help
  quit"
    }

    /// Validated Refloat `COMMAND_LCM_POLL` frame parameters.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct RefloatSpec {
        pub state: RefloatState,
        pub pads: u8,
        pub handtest: bool,
        pub fault: u8,
        pub level: u8,
        pub erpm: i16,
        pub input_amps: i16,
        pub decivolts: u16,
        pub battery_pct: u8,
        pub brightness: [u8; 3],
    }

    impl RefloatSpec {
        pub const fn parked(decivolts: u16, pads: u8, pitch: u8) -> Self {
            Self {
                state: RefloatState::FaultStartup,
                pads,
                handtest: false,
                fault: 0,
                level: pitch,
                erpm: 0,
                input_amps: 0,
                decivolts,
                battery_pct: DEFAULT_BATTERY_PCT,
                brightness: DEFAULT_BRIGHTNESS,
            }
        }

        pub const fn riding(decivolts: u16, erpm: i16, duty: u8, dark: bool, fault: u8) -> Self {
            Self {
                state: if dark {
                    RefloatState::RunningUpsideDown
                } else {
                    RefloatState::Running
                },
                pads: 0b11,
                handtest: false,
                fault,
                level: duty,
                erpm,
                input_amps: if erpm == 0 { 0 } else { 5 },
                decivolts,
                battery_pct: DEFAULT_BATTERY_PCT,
                brightness: DEFAULT_BRIGHTNESS,
            }
        }

        #[expect(
            clippy::expect_used,
            reason = "simulator fixture encoding asserts validated test specs"
        )]
        pub fn encode_frame(self) -> [u8; 20] {
            let mut frame = [0u8; 20];
            let flags = LcmFlags {
                state: self.state,
                footpad: FootpadState::from_wire_id(self.pads & 0b11).unwrap_or(FootpadState::None),
                handtest: self.handtest,
            };
            let voltage = Decivolts::try_new(self.decivolts)
                .expect("RefloatSpec decivolts must be in 1..=32767");
            let brightness = LcmBrightness::parse(self.brightness)
                .expect("RefloatSpec brightness must be in 0..=100");
            let sample = LcmSample::try_new(
                flags,
                self.fault,
                self.level,
                self.erpm,
                self.input_amps,
                voltage,
                LcmExtension::Lighting {
                    brightness,
                    relay: Relay::EMPTY,
                },
            )
            .expect("RefloatSpec level must be valid for state");
            let written =
                encode_lcm_poll_reply_frame_into(&LcmPollReply::Active(sample), &mut frame);
            debug_assert_eq!(written, Ok(frame.len()));
            frame
        }

        /// Encode the controller's own view of this ride, including its battery charge.
        pub fn encode_values_frame(self) -> [u8; VALUES_SETUP_LCM_FRAME_LEN] {
            // The level byte holds pitch while parked.
            let duty = if self.state.is_riding() {
                self.level
            } else {
                0
            };
            SelectiveValuesLcm {
                input_centiamps: i32::from(self.input_amps) * 100,
                duty_permille: i16::from(duty) * 10,
                erpm: i32::from(self.erpm),
                decivolts: self.decivolts,
                battery_permille: u16::from(self.battery_pct) * 10,
                fault: self.fault,
            }
            .encode_frame()
        }
    }

    /// Validated VESC `COMM_GET_VALUES_SETUP_SELECTIVE` frame parameters.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct VescSpec {
        pub decivolts: u16,
        pub erpm: i32,
        pub duty: u8,
        pub fault: u8,
    }

    impl VescSpec {
        pub fn encode_frame(self) -> [u8; VALUES_SETUP_LCM_FRAME_LEN] {
            let duty_permille = i16::from(self.duty.min(100)) * 10;
            SelectiveValuesLcm {
                input_centiamps: if self.erpm.unsigned_abs() > 100 {
                    400
                } else {
                    0
                },
                duty_permille: if self.erpm < 0 {
                    -duty_permille
                } else {
                    duty_permille
                },
                erpm: self.erpm,
                decivolts: self.decivolts.min(Decivolts::MAX_RAW),
                battery_permille: u16::from(DEFAULT_BATTERY_PCT) * 10,
                fault: self.fault,
            }
            .encode_frame()
        }
    }

    /// Encode the short Refloat reply announcing the external LCM module is disabled.
    pub fn encode_refloat_disabled_frame() -> [u8; POLL_FRAME_OVERHEAD] {
        let mut frame = [0u8; POLL_FRAME_OVERHEAD];
        let written = encode_lcm_poll_reply_frame_into(&LcmPollReply::Disabled, &mut frame);
        debug_assert_eq!(written, Ok(frame.len()));
        frame
    }

    /// Simulated telemetry backend attached to [`SimPlatform`].
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum TelemetrySource {
        Standby,
        Refloat(RefloatSpec),
        Vesc(VescSpec),
    }

    /// Host [`Platform`] implementation that speaks real short VESC/Refloat frames.
    pub struct SimPlatform {
        source: TelemetrySource,
        button: bool,
        led: bool,
        buzzer: bool,
        elapsed_ms: u64,
        pub pets: usize,
        pub headlight: Headlight,
        pub pixels: [[u8; 3]; BAR_PIXELS],
        pub last_link_note: Option<&'static str>,
    }

    impl Default for SimPlatform {
        fn default() -> Self {
            Self {
                source: TelemetrySource::Standby,
                button: false,
                led: false,
                buzzer: false,
                elapsed_ms: 0,
                pets: 0,
                headlight: Headlight::OFF,
                pixels: [[0; 3]; BAR_PIXELS],
                last_link_note: None,
            }
        }
    }

    impl SimPlatform {
        pub fn set_source(&mut self, source: TelemetrySource) {
            self.source = source;
        }
    }

    fn copy_reply(bytes: &[u8], rx: &mut [u8]) -> Option<usize> {
        let dst = rx.get_mut(..bytes.len())?;
        dst.copy_from_slice(bytes);
        Some(bytes.len())
    }

    impl Platform for SimPlatform {
        fn pet_watchdog(&mut self) {
            self.pets = self.pets.saturating_add(1);
        }

        fn set_status_led(&mut self, on: bool) {
            self.led = on;
        }
        fn set_buzzer(&mut self, on: bool) {
            self.buzzer = on;
        }
        fn delay_ms(&mut self, ms: u32) {
            self.elapsed_ms += u64::from(ms);
        }
        fn button_pressed(&self) -> bool {
            self.button
        }
        type WriteError = ();
        fn read_eeprom_into<const N: usize>(
            &mut self,
            _: EepromRegion<N>,
            _: &mut [u8; N],
        ) -> bool {
            false
        }
        fn write_eeprom<const N: usize>(
            &mut self,
            _: EepromRegion<N>,
            _: &[u8; N],
        ) -> Result<(), Self::WriteError> {
            Err(())
        }
        fn exchange_uart_frame(&mut self, request: &[u8], rx: &mut [u8]) -> Option<usize> {
            self.last_link_note = None;
            let req_body = parse_short_frame(request)?;
            let is_refloat_poll = req_body.starts_with(&LCM_POLL_HEADER);
            let is_values_poll = request == lcm_core::VALUES_SETUP_SELECTIVE_REQUEST_FRAME;

            match self.source {
                TelemetrySource::Refloat(spec) if is_refloat_poll => {
                    copy_reply(&spec.encode_frame(), rx)
                }
                TelemetrySource::Refloat(spec) if is_values_poll => {
                    copy_reply(&spec.encode_values_frame(), rx)
                }
                TelemetrySource::Vesc(spec) if is_values_poll => {
                    copy_reply(&spec.encode_frame(), rx)
                }
                TelemetrySource::Vesc(_) if is_refloat_poll => {
                    self.last_link_note = Some("(Refloat->VESC fallback)");
                    copy_reply(&encode_refloat_disabled_frame(), rx)
                }
                // IMU polls go unanswered: the simulated board has no orientation.
                TelemetrySource::Standby
                | TelemetrySource::Refloat(_)
                | TelemetrySource::Vesc(_) => None,
            }
        }

        fn set_headlights(&mut self, level: Headlight) {
            self.headlight = level;
        }

        fn show_pixels(&mut self, pixels: &[[u8; 3]; BAR_PIXELS]) {
            self.pixels = *pixels;
        }
    }

    /// Snapshot of one rendered simulation tick.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct FrameSnapshot {
        pub tick: usize,
        pub pixels: [[u8; 3]; BAR_PIXELS],
        pub headlight: Headlight,
        pub status_led_on: bool,
        pub buzzer_on: bool,
        pub button_held: bool,
        pub label: String,
    }

    /// Format one simulation snapshot as ANSI truecolor or deterministic plain text.
    pub fn format_frame(snap: &FrameSnapshot, ansi: bool) -> String {
        let mut out = String::with_capacity(if ansi { 280 } else { 180 });
        let _ = write!(out, "{:03} ", snap.tick);

        if ansi {
            out.push('|');
            for &[r, g, b] in &snap.pixels {
                let _ = write!(out, "\x1b[48;2;{r};{g};{b}m  \x1b[0m");
            }
            out.push('|');
        } else {
            for &[r, g, b] in &snap.pixels {
                let _ = write!(out, "[{r},{g},{b}]");
            }
        }

        let (hl_dir, hl_pct) = match snap.headlight.drive() {
            HeadlightDrive::Forward(pct) => ("FWD", pct.get()),
            HeadlightDrive::Reverse(pct) => ("REV", pct.get()),
            HeadlightDrive::Off => ("OFF", 0),
        };
        let led = if snap.status_led_on { "ON " } else { "off" };
        let buz = if snap.buzzer_on { "BEEP" } else { "----" };
        let btn = if snap.button_held { "HELD" } else { "up  " };

        let _ = write!(
            out,
            " HL:{hl_dir} {hl_pct:>3}% LED:{led} BUZ:{buz} BTN:{btn} | {}",
            snap.label
        );
        out
    }

    /// One interactive command parsed from stdin.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum SimCommand {
        Standby,
        Park {
            decivolts: u16,
            pads: u8,
            pitch: u8,
        },
        Ride {
            decivolts: u16,
            erpm: i16,
            duty: u8,
            dark: bool,
            fault: u8,
        },
        Vesc {
            decivolts: u16,
            erpm: i32,
            duty: u8,
            fault: u8,
        },
        Click,
        Hold {
            ticks: usize,
        },
        Step {
            ticks: usize,
        },
        Help,
        Quit,
    }

    fn parse_kv(token: &str) -> Result<(&str, &str), String> {
        token
            .split_once('=')
            .ok_or_else(|| format!("expected key=value parameter, got '{token}'"))
    }

    fn parse_voltage_dv(raw: &str) -> Result<u16, String> {
        let dv = raw
            .parse::<u16>()
            .map_err(|_| format!("invalid voltage '{raw}' (expected 1..=32767 dV)"))?;
        Decivolts::try_new(dv)
            .map(Decivolts::get)
            .ok_or_else(|| format!("voltage {dv} out of range (expected 1..=32767 dV)"))
    }

    fn parse_percent(raw: &str, name: &str) -> Result<u8, String> {
        let pct = raw
            .parse::<u8>()
            .map_err(|_| format!("invalid {name} '{raw}' (expected 0..=100)"))?;
        Percent::try_new(pct)
            .map(Percent::get)
            .ok_or_else(|| format!("{name} {pct} out of range (expected 0..=100)"))
    }

    fn parse_bool_flag(raw: &str, name: &str) -> Result<bool, String> {
        match raw {
            "0" | "false" => Ok(false),
            "1" | "true" => Ok(true),
            other => Err(format!("invalid {name} '{other}' (expected 0|1)")),
        }
    }

    /// Parse one interactive line command. Returns `Ok(None)` for blank lines or comments.
    pub fn parse_command(line: &str) -> Result<Option<SimCommand>, String> {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            return Ok(None);
        }
        let mut parts = trimmed.split_whitespace();
        let Some(cmd) = parts.next() else {
            return Ok(None);
        };
        match cmd {
            "standby" => {
                if let Some(extra) = parts.next() {
                    return Err(format!("standby takes no arguments (got '{extra}')"));
                }
                Ok(Some(SimCommand::Standby))
            }
            "park" => {
                let mut decivolts = 600u16;
                let mut pads = 0u8;
                let mut pitch = 0u8;
                for tok in parts {
                    let (key, val) = parse_kv(tok)?;
                    match key {
                        "v" => decivolts = parse_voltage_dv(val)?,
                        "pads" => {
                            let parsed = val
                                .parse::<u8>()
                                .map_err(|_| format!("invalid pads '{val}' (expected 0..=3)"))?;
                            pads = FootpadState::from_wire_id(parsed)
                                .map(FootpadState::id)
                                .ok_or_else(|| {
                                    format!("pads {parsed} out of range (expected 0..=3)")
                                })?;
                        }
                        "pitch" => {
                            let parsed = val
                                .parse::<u8>()
                                .map_err(|_| format!("invalid pitch '{val}' (expected 0..=180)"))?;
                            pitch = PitchDegrees::try_new(parsed)
                                .map(PitchDegrees::get)
                                .ok_or_else(|| {
                                    format!("pitch {parsed} out of range (expected 0..=180)")
                                })?;
                        }
                        other => return Err(format!("unknown park parameter '{other}'")),
                    }
                }
                Ok(Some(SimCommand::Park {
                    decivolts,
                    pads,
                    pitch,
                }))
            }
            "ride" => {
                let mut decivolts = 600u16;
                let mut erpm = 1200i16;
                let mut duty = 40u8;
                let mut dark = false;
                let mut fault = 0u8;
                for tok in parts {
                    let (key, val) = parse_kv(tok)?;
                    match key {
                        "v" => decivolts = parse_voltage_dv(val)?,
                        "erpm" => {
                            erpm = val
                                .parse::<i16>()
                                .map_err(|_| format!("invalid erpm '{val}' (expected i16)"))?;
                        }
                        "duty" => duty = parse_percent(val, "duty")?,
                        "dark" => dark = parse_bool_flag(val, "dark")?,
                        "fault" => {
                            fault = val
                                .parse::<u8>()
                                .map_err(|_| format!("invalid fault '{val}' (expected 0..=255)"))?;
                        }
                        other => return Err(format!("unknown ride parameter '{other}'")),
                    }
                }
                Ok(Some(SimCommand::Ride {
                    decivolts,
                    erpm,
                    duty,
                    dark,
                    fault,
                }))
            }
            "vesc" => {
                let mut decivolts = 600u16;
                let mut erpm = 0i32;
                let mut duty = 0u8;
                let mut fault = 0u8;
                for tok in parts {
                    let (key, val) = parse_kv(tok)?;
                    match key {
                        "v" => decivolts = parse_voltage_dv(val)?,
                        "erpm" => {
                            erpm = val
                                .parse::<i32>()
                                .map_err(|_| format!("invalid erpm '{val}' (expected i32)"))?;
                        }
                        "duty" => duty = parse_percent(val, "duty")?,
                        "fault" => {
                            fault = val
                                .parse::<u8>()
                                .map_err(|_| format!("invalid fault '{val}' (expected 0..=255)"))?;
                        }
                        other => return Err(format!("unknown vesc parameter '{other}'")),
                    }
                }
                Ok(Some(SimCommand::Vesc {
                    decivolts,
                    erpm,
                    duty,
                    fault,
                }))
            }
            "click" => {
                if let Some(extra) = parts.next() {
                    return Err(format!("click takes no arguments (got '{extra}')"));
                }
                Ok(Some(SimCommand::Click))
            }
            "hold" => {
                let mut ticks = SHUTDOWN_HOLD_TICKS;
                for tok in parts {
                    let raw = if let Some((key, val)) = tok.split_once('=') {
                        if key != "ticks" {
                            return Err(format!("unknown hold parameter '{key}'"));
                        }
                        val
                    } else {
                        tok
                    };
                    ticks = raw.parse::<usize>().map_err(|_| {
                        format!("invalid hold ticks '{raw}' (expected positive integer)")
                    })?;
                    if ticks == 0 {
                        return Err("hold ticks must be >= 1".to_owned());
                    }
                }
                Ok(Some(SimCommand::Hold { ticks }))
            }
            "step" => {
                let mut ticks = 1usize;
                for tok in parts {
                    let raw = if let Some((key, val)) = tok.split_once('=') {
                        if key != "n" {
                            return Err(format!("unknown step parameter '{key}'"));
                        }
                        val
                    } else {
                        tok
                    };
                    ticks = raw.parse::<usize>().map_err(|_| {
                        format!("invalid step count '{raw}' (expected positive integer)")
                    })?;
                    if ticks == 0 {
                        return Err("step count must be >= 1".to_owned());
                    }
                }
                Ok(Some(SimCommand::Step { ticks }))
            }
            "help" | "?" => Ok(Some(SimCommand::Help)),
            "quit" | "exit" => Ok(Some(SimCommand::Quit)),
            other => Err(format!("unknown command '{other}' (try help)")),
        }
    }

    fn pads_label(pads: u8) -> &'static str {
        match pads & 0b11 {
            0 => "clear",
            1 => "L",
            2 => "R",
            _ => "L+R",
        }
    }

    fn describe_source(source: TelemetrySource) -> String {
        match source {
            TelemetrySource::Standby => "Standby".to_owned(),
            TelemetrySource::Refloat(spec) => {
                if spec.fault != 0 {
                    format!("Fault {}", spec.fault)
                } else if spec.state.is_riding() {
                    let dark = if spec.state.is_darkride() {
                        " dark"
                    } else {
                        ""
                    };
                    format!("Riding {} ERPM {}%{dark}", spec.erpm, spec.level)
                } else if spec.pads != 0 {
                    format!("Refloat Parked (pads={})", pads_label(spec.pads))
                } else if spec.level != 0 {
                    format!("Refloat Parked (pitch={})", spec.level)
                } else {
                    format!("Refloat Parked ({:.1}V)", f32::from(spec.decivolts) / 10.0)
                }
            }
            TelemetrySource::Vesc(spec) => {
                if spec.fault != 0 {
                    format!("VESC Fault {}", spec.fault)
                } else {
                    format!(
                        "VESC ({:.1}V {} ERPM {}%)",
                        f32::from(spec.decivolts) / 10.0,
                        spec.erpm,
                        spec.duty
                    )
                }
            }
        }
    }

    /// Simulation runner wrapping one real universal [`App`] instance.
    pub struct Simulator {
        board: SimBoard,
        app: App,
        platform: SimPlatform,
        frame_buf: [u8; MAX_FRAME],
        tick: usize,
        label: String,
        ansi: bool,
        delay_ms: u64,
    }

    /// Summary returned when a simulation terminates or completes a script.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct SimSummary {
        pub last_step: AppAction,
        pub ticks: usize,
        pub simulated_ms: u64,
        pub watchdog_pets: usize,
    }

    impl Simulator {
        pub fn new(board: SimBoard, ansi: bool, delay_ms: u64) -> Self {
            let mut platform = SimPlatform::default();
            Self {
                board,
                app: App::new(&mut platform),
                platform,
                frame_buf: [0u8; MAX_FRAME],
                tick: 0,
                label: "Standby".to_owned(),
                ansi,
                delay_ms,
            }
        }

        pub fn set_scenario(&mut self, source: TelemetrySource, label: String) {
            self.platform.set_source(source);
            self.label = label;
        }

        pub fn set_button_held(&mut self, held: bool) {
            self.platform.button = held;
        }

        pub fn tick_once(&mut self, override_label: Option<&str>) -> (AppAction, String) {
            let step = self.app.step(&mut self.platform, &mut self.frame_buf);
            self.tick = self.tick.saturating_add(1);

            let base_label = match step {
                AppAction::Shutdown => "Shutdown",
                AppAction::EnterOta => "Enter recovery",
                AppAction::Continue => override_label.unwrap_or(&self.label),
            };
            let full_label = match (step, self.platform.last_link_note) {
                (AppAction::Continue, Some(note)) => format!("{base_label} {note}"),
                _ => base_label.to_owned(),
            };

            let snap = FrameSnapshot {
                tick: self.tick,
                pixels: self.platform.pixels,
                headlight: self.platform.headlight,
                status_led_on: self.platform.led,
                buzzer_on: self.platform.buzzer,
                button_held: self.platform.button,
                label: full_label,
            };
            let rendered = format_frame(&snap, self.ansi);
            if self.delay_ms > 0 {
                thread::sleep(Duration::from_millis(self.delay_ms));
            }
            (step, rendered)
        }

        pub fn summary(&self, last_step: AppAction) -> SimSummary {
            SimSummary {
                last_step,
                ticks: self.tick,
                simulated_ms: self.platform.elapsed_ms,
                watchdog_pets: self.platform.pets,
            }
        }
    }

    const fn nominal_pack_dv(board: SimBoard) -> u16 {
        match board {
            SimBoard::PintV => 610,
            SimBoard::Adv2 => 820,
        }
    }

    /// Resting pack voltage and state of charge for each sweep step.
    pub fn battery_sweep_points(board: SimBoard) -> &'static [(u16, u8)] {
        match board {
            SimBoard::PintV => &[
                (625, 100),
                (598, 88),
                (578, 72),
                (555, 53),
                (530, 35),
                (512, 18),
                (498, 11),
                (465, 4),
            ],
            SimBoard::Adv2 => &[
                (835, 100),
                (802, 85),
                (772, 66),
                (742, 46),
                (710, 25),
                (680, 13),
                (655, 7),
                (615, 3),
            ],
        }
    }

    fn run_step_emit<W: Write>(
        sim: &mut Simulator,
        out: &mut W,
        override_label: Option<&str>,
    ) -> io::Result<AppAction> {
        let (step, line) = sim.tick_once(override_label);
        writeln!(out, "{line}")?;
        out.flush()?;
        Ok(step)
    }

    /// Press for two ticks, then stay released until the multi-click window
    /// expires and the firmware commits the single click.
    fn run_click<W: Write>(
        sim: &mut Simulator,
        out: &mut W,
        press_label: &str,
        release_label: Option<&str>,
    ) -> io::Result<AppAction> {
        let commit_ticks =
            u32::from(lcm_fw::input::INTER_CLICK_MS).div_ceil(lcm_fw::power::IDLE_TICK_MS) + 1;
        for (held, ticks, label) in [
            (true, 2, Some(press_label)),
            (false, commit_ticks, release_label),
        ] {
            sim.set_button_held(held);
            for _ in 0..ticks {
                let step = run_step_emit(sim, out, label)?;
                if step != AppAction::Continue {
                    return Ok(step);
                }
            }
        }
        Ok(AppAction::Continue)
    }

    /// Run the scripted demo tour across all major LCM states, ending in guarded shutdown.
    pub fn run_demo<W: Write>(sim: &mut Simulator, out: &mut W) -> io::Result<SimSummary> {
        let board = sim.board;
        let full_dv = nominal_pack_dv(board);

        writeln!(
            out,
            "=== lcm-sim demo | board={board:?} | {} | delay={}ms ===",
            if sim.ansi {
                "ANSI truecolor"
            } else {
                "plain ASCII"
            },
            sim.delay_ms
        )?;

        // 1. Standby (2 ticks keep Link in Unidentified so the first Refloat poll connects cleanly
        //    on tick 3 without entering the 49-slot VESC fallback window).
        sim.set_scenario(TelemetrySource::Standby, "Standby".to_owned());
        for _ in 0..2 {
            let step = run_step_emit(sim, out, None)?;
            if step != AppAction::Continue {
                return Ok(sim.summary(step));
            }
        }

        // 2. Refloat parked: idle, left pad, right pad, both pads, lift hide.
        let parked_phases = [
            (0b00, 0, "Refloat Parked (idle)"),
            (0b01, 0, "Refloat Parked (pads=L)"),
            (0b10, 0, "Refloat Parked (pads=R)"),
            (0b11, 0, "Refloat Parked (pads=L+R)"),
            (0b00, 90, "Refloat Parked (lift pitch=90)"),
        ];
        for (pads, pitch, label) in parked_phases {
            sim.set_scenario(
                TelemetrySource::Refloat(RefloatSpec::parked(full_dv, pads, pitch)),
                label.to_owned(),
            );
            for _ in 0..2 {
                let step = run_step_emit(sim, out, None)?;
                if step != AppAction::Continue {
                    return Ok(sim.summary(step));
                }
            }
        }

        // 3. Riding forward, reverse, and darkride (inverted).
        let riding_phases = [
            (1200i16, 40u8, false, "Riding FWD 1200 ERPM 40%"),
            (-1200i16, 45u8, false, "Riding REV -1200 ERPM 45%"),
            (-1200i16, 45u8, true, "Riding Darkride -1200 ERPM 45%"),
        ];
        for (erpm, duty, dark, label) in riding_phases {
            sim.set_scenario(
                TelemetrySource::Refloat(RefloatSpec::riding(full_dv, erpm, duty, dark, 0)),
                label.to_owned(),
            );
            for _ in 0..2 {
                let step = run_step_emit(sim, out, None)?;
                if step != AppAction::Continue {
                    return Ok(sim.summary(step));
                }
            }
        }

        // 4. Battery sweep 100%..~5% (parked, pads clear).
        for &(dv, battery_pct) in battery_sweep_points(board) {
            let label = format!(
                "Battery Sweep ~{battery_pct}% ({:.1}V)",
                f32::from(dv) / 10.0
            );
            sim.set_scenario(
                TelemetrySource::Refloat(RefloatSpec {
                    battery_pct,
                    ..RefloatSpec::parked(dv, 0, 0)
                }),
                label,
            );
            for _ in 0..BATTERY_POLL_TICKS {
                let step = run_step_emit(sim, out, None)?;
                if step != AppAction::Continue {
                    return Ok(sim.summary(step));
                }
            }
        }

        // 5. Duty warning 75%..92% plus alarm hysteresis release.
        let duty_phases = [
            (75u8, 1usize, "Duty Warning 75%"),
            (84u8, 1usize, "Duty Warning 84%"),
            (92u8, 4usize, "Duty Alarm 92%"),
            (86u8, 2usize, "Duty Alarm Latched 86%"),
            (80u8, 1usize, "Duty Warning 80% (cleared)"),
        ];
        for (duty, count, label) in duty_phases {
            sim.set_scenario(
                TelemetrySource::Refloat(RefloatSpec::riding(full_dv, 2400, duty, false, 0)),
                label.to_owned(),
            );
            for _ in 0..count {
                let step = run_step_emit(sim, out, None)?;
                if step != AppAction::Continue {
                    return Ok(sim.summary(step));
                }
            }
        }

        // 6. Motor fault.
        sim.set_scenario(
            TelemetrySource::Refloat(RefloatSpec::riding(full_dv, 0, 0, false, 3)),
            "Fault 3".to_owned(),
        );
        for _ in 0..2 {
            let step = run_step_emit(sim, out, None)?;
            if step != AppAction::Continue {
                return Ok(sim.summary(step));
            }
        }

        // 7. Short-click headlight toggle off and back on.
        sim.set_scenario(
            TelemetrySource::Refloat(RefloatSpec::parked(full_dv, 0, 0)),
            "Headlight Toggle (idle)".to_owned(),
        );
        sim.set_button_held(false);
        let step = run_step_emit(sim, out, None)?;
        if step != AppAction::Continue {
            return Ok(sim.summary(step));
        }
        for action in ["off", "on"] {
            let press_label = format!("Short-Click (toggle {action})");
            let step = run_click(sim, out, &press_label, None)?;
            if step != AppAction::Continue {
                return Ok(sim.summary(step));
            }
            let label = format!("Headlights toggled {action}");
            let step = run_step_emit(sim, out, Some(&label))?;
            if step != AppAction::Continue {
                return Ok(sim.summary(step));
            }
        }

        // 8. Guarded shutdown (already released above, hold for 31 parked samples).
        sim.set_scenario(
            TelemetrySource::Refloat(RefloatSpec::parked(full_dv, 0, 0)),
            "Guarded Shutdown Hold".to_owned(),
        );
        sim.set_button_held(true);
        let mut last = AppAction::Continue;
        for hold_idx in 1..=SHUTDOWN_HOLD_TICKS {
            let label = format!("Guarded Shutdown Hold ({hold_idx}/{SHUTDOWN_HOLD_TICKS})");
            last = run_step_emit(sim, out, Some(&label))?;
            if last != AppAction::Continue {
                break;
            }
        }
        sim.set_button_held(false);

        let summary = sim.summary(last);
        writeln!(
            out,
            "=== done | result={:?} | ticks={} | sim={}ms | wdt_pets={} ===",
            summary.last_step, summary.ticks, summary.simulated_ms, summary.watchdog_pets
        )?;
        out.flush()?;
        Ok(summary)
    }

    /// Run an interactive command loop reading line commands from `input`.
    pub fn run_interactive<R: BufRead, W: Write>(
        sim: &mut Simulator,
        input: R,
        out: &mut W,
        prompt: bool,
    ) -> io::Result<SimSummary> {
        let board = sim.board;
        writeln!(
            out,
            "=== lcm-sim interactive | board={board:?} | {} (type 'help') ===",
            if sim.ansi {
                "ANSI truecolor"
            } else {
                "plain ASCII"
            }
        )?;

        let mut last = AppAction::Continue;
        let mut lines = input.lines();
        loop {
            if prompt {
                write!(out, "lcm-sim> ")?;
                out.flush()?;
            }
            let Some(line_res) = lines.next() else {
                break;
            };
            let line = line_res?;
            let cmd = match parse_command(&line) {
                Ok(Some(cmd)) => cmd,
                Ok(None) => continue,
                Err(err) => {
                    writeln!(out, "error: {err}")?;
                    continue;
                }
            };
            match cmd {
                SimCommand::Standby => {
                    sim.set_scenario(TelemetrySource::Standby, "Standby".to_owned());
                    last = run_step_emit(sim, out, None)?;
                }
                SimCommand::Park {
                    decivolts,
                    pads,
                    pitch,
                } => {
                    let src = TelemetrySource::Refloat(RefloatSpec::parked(decivolts, pads, pitch));
                    let label = describe_source(src);
                    sim.set_scenario(src, label);
                    last = run_step_emit(sim, out, None)?;
                }
                SimCommand::Ride {
                    decivolts,
                    erpm,
                    duty,
                    dark,
                    fault,
                } => {
                    let src = TelemetrySource::Refloat(RefloatSpec::riding(
                        decivolts, erpm, duty, dark, fault,
                    ));
                    let label = describe_source(src);
                    sim.set_scenario(src, label);
                    last = run_step_emit(sim, out, None)?;
                }
                SimCommand::Vesc {
                    decivolts,
                    erpm,
                    duty,
                    fault,
                } => {
                    let src = TelemetrySource::Vesc(VescSpec {
                        decivolts,
                        erpm,
                        duty,
                        fault,
                    });
                    let label = describe_source(src);
                    sim.set_scenario(src, label);
                    last = run_step_emit(sim, out, None)?;
                }
                SimCommand::Click => {
                    sim.set_button_held(false);
                    last = run_step_emit(sim, out, Some("Click (release)"))?;
                    if last == AppAction::Continue {
                        last = run_click(sim, out, "Click (press)", Some("Click (toggle)"))?;
                    }
                }
                SimCommand::Hold { ticks } => {
                    sim.set_button_held(true);
                    for i in 1..=ticks {
                        let label = format!("Hold ({i}/{ticks})");
                        last = run_step_emit(sim, out, Some(&label))?;
                        if last != AppAction::Continue {
                            break;
                        }
                    }
                    sim.set_button_held(false);
                }
                SimCommand::Step { ticks } => {
                    sim.set_button_held(false);
                    for _ in 0..ticks {
                        last = run_step_emit(sim, out, None)?;
                        if last != AppAction::Continue {
                            break;
                        }
                    }
                }
                SimCommand::Help => {
                    writeln!(out, "{}", interactive_help())?;
                }
                SimCommand::Quit => {
                    break;
                }
            }
            if last != AppAction::Continue {
                break;
            }
        }
        let summary = sim.summary(last);
        writeln!(
            out,
            "=== done | result={:?} | ticks={} | sim={}ms | wdt_pets={} ===",
            summary.last_step, summary.ticks, summary.simulated_ms, summary.watchdog_pets
        )?;
        out.flush()?;
        Ok(summary)
    }

    fn execute(config: CliConfig) -> io::Result<SimSummary> {
        let mut sim = Simulator::new(config.board, config.ansi, config.delay_ms);
        let stdout = io::stdout();
        let mut out = stdout.lock();
        match config.mode {
            SimMode::Demo => run_demo(&mut sim, &mut out),
            SimMode::Interactive => {
                let stdin = io::stdin();
                let is_tty = io::IsTerminal::is_terminal(&stdin);
                run_interactive(&mut sim, stdin.lock(), &mut out, is_tty)
            }
        }
    }

    pub fn entry() -> ExitCode {
        let config = match parse_args(std::env::args().skip(1)) {
            Ok(cfg) => cfg,
            Err(err) => {
                eprintln!("lcm-sim: {err}");
                return ExitCode::FAILURE;
            }
        };
        if config.show_help {
            println!("{}", cli_usage());
            return ExitCode::SUCCESS;
        }
        let result = execute(config);
        match result {
            Ok(_) => ExitCode::SUCCESS,
            Err(err) if err.kind() == io::ErrorKind::BrokenPipe => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("lcm-sim: I/O error: {err}");
                ExitCode::FAILURE
            }
        }
    }
}

#[cfg(all(test, not(target_os = "none")))]
mod tests {
    use crate::sim::{
        CliConfig, FrameSnapshot, RefloatSpec, SimBoard, SimCommand, SimMode, Simulator, VescSpec,
        battery_sweep_points, format_frame, parse_args, parse_command, run_demo, run_interactive,
    };
    use lcm_core::{Headlight, Link, Motion, Percent, Reply, Telemetry, anim::BAR_PIXELS};
    use lcm_fw::app::AppAction;
    use std::io::Cursor;

    #[test]
    fn cli_parser_handles_defaults_and_flags() {
        assert_eq!(parse_args::<[&str; 0], _>([]), Ok(CliConfig::default()));
        assert_eq!(
            parse_args(["--board", "adv2", "--demo", "--delay-ms", "0", "--no-ansi"]),
            Ok(CliConfig {
                board: SimBoard::Adv2,
                mode: SimMode::Demo,
                delay_ms: 0,
                ansi: false,
                show_help: false,
            })
        );
        assert_eq!(
            parse_args(["--interactive"]),
            Ok(CliConfig {
                board: SimBoard::PintV,
                mode: SimMode::Interactive,
                delay_ms: 0,
                ansi: true,
                show_help: false,
            })
        );
        assert!(parse_args(["--board", "unknown"]).is_err());
        assert!(parse_args(["--delay-ms", "abc"]).is_err());
        assert!(parse_args(["--bogus"]).is_err());
    }

    #[test]
    fn command_parser_covers_all_commands_and_rejects_invalid_inputs() {
        assert_eq!(parse_command(""), Ok(None));
        assert_eq!(parse_command("# comment"), Ok(None));
        assert_eq!(parse_command("standby"), Ok(Some(SimCommand::Standby)));
        assert_eq!(
            parse_command("park v=580 pads=3 pitch=15"),
            Ok(Some(SimCommand::Park {
                decivolts: 580,
                pads: 3,
                pitch: 15,
            }))
        );
        assert_eq!(
            parse_command("ride v=600 erpm=-1200 duty=92 dark=1 fault=3"),
            Ok(Some(SimCommand::Ride {
                decivolts: 600,
                erpm: -1200,
                duty: 92,
                dark: true,
                fault: 3,
            }))
        );
        assert_eq!(
            parse_command("vesc v=590 erpm=800 duty=25 fault=2"),
            Ok(Some(SimCommand::Vesc {
                decivolts: 590,
                erpm: 800,
                duty: 25,
                fault: 2,
            }))
        );
        assert_eq!(parse_command("click"), Ok(Some(SimCommand::Click)));
        assert_eq!(
            parse_command("hold"),
            Ok(Some(SimCommand::Hold { ticks: 37 }))
        );
        assert_eq!(
            parse_command("hold ticks=12"),
            Ok(Some(SimCommand::Hold { ticks: 12 }))
        );
        assert_eq!(
            parse_command("hold 10"),
            Ok(Some(SimCommand::Hold { ticks: 10 }))
        );
        assert_eq!(
            parse_command("step 4"),
            Ok(Some(SimCommand::Step { ticks: 4 }))
        );
        assert_eq!(
            parse_command("step n=3"),
            Ok(Some(SimCommand::Step { ticks: 3 }))
        );
        assert_eq!(parse_command("help"), Ok(Some(SimCommand::Help)));
        assert_eq!(parse_command("quit"), Ok(Some(SimCommand::Quit)));

        assert!(parse_command("fly").is_err());
        assert!(parse_command("park pads=4").is_err());
        assert!(parse_command("park v=0").is_err());
        assert!(parse_command("park pitch=181").is_err());
        assert!(parse_command("ride duty=101").is_err());
        assert!(parse_command("ride dark=maybe").is_err());
        assert!(parse_command("hold 0").is_err());
        assert!(parse_command("step n=0").is_err());
        assert!(parse_command("standby extra").is_err());
        assert!(parse_command("click extra").is_err());
    }

    #[test]
    fn frame_formatter_emits_truecolor_or_plain_ascii() {
        let mut pixels = [[0u8; 3]; BAR_PIXELS];
        pixels[0] = [255, 0, 0];
        pixels[5] = [0, 32, 24];
        let snap = FrameSnapshot {
            tick: 7,
            pixels,
            headlight: Headlight::reverse(
                Percent::try_new(85).expect("valid reverse headlight level"),
            ),
            status_led_on: true,
            buzzer_on: true,
            button_held: true,
            label: "Duty Alarm 92%".to_owned(),
        };

        let ansi = format_frame(&snap, true);
        assert!(ansi.contains("\x1b[48;2;255;0;0m  \x1b[0m"));
        assert!(ansi.contains("\x1b[48;2;0;32;24m  \x1b[0m"));
        assert!(ansi.contains("HL:REV  85%"));
        assert!(ansi.contains("LED:ON "));
        assert!(ansi.contains("BUZ:BEEP"));
        assert!(ansi.contains("BTN:HELD"));
        assert!(ansi.contains("Duty Alarm 92%"));

        let plain = format_frame(&snap, false);
        assert!(!plain.contains('\x1b'));
        assert!(plain.contains("[255,0,0]"));
        assert!(plain.contains("[0,32,24]"));
        assert!(plain.contains("HL:REV  85%"));

        let off_snap = FrameSnapshot {
            headlight: Headlight::OFF,
            status_led_on: false,
            buzzer_on: false,
            button_held: false,
            ..snap
        };
        let off_plain = format_frame(&off_snap, false);
        assert!(off_plain.contains("HL:OFF   0%"));
        assert!(off_plain.contains("LED:off"));
        assert!(off_plain.contains("BUZ:----"));
        assert!(off_plain.contains("BTN:up  "));
    }

    fn decode(link: &mut Link, frame: &[u8]) -> Option<(Telemetry, Option<u8>)> {
        let body = vesc_protocol::parse_short_frame(frame)?;
        let mut slot = None;
        match link.receive(body, &mut slot)? {
            Reply::Sample {
                telemetry, battery, ..
            } => Some((*telemetry, battery.map(Percent::get))),
            Reply::Disabled => None,
        }
    }

    #[test]
    fn encoded_frames_decode_via_lcm_core() {
        let mut link = Link::new();

        let _ = link.request_universal();
        let parked = RefloatSpec::parked(600, 0b10, 0);
        let (sample, battery) =
            decode(&mut link, &parked.encode_frame()).expect("valid parked frame");
        assert_eq!(sample.decivolts.get(), 600);
        assert_eq!(battery, None);

        let _ = link.request_universal();
        let riding = RefloatSpec::riding(590, -1200, 92, true, 3);
        let (sample, _) = decode(&mut link, &riding.encode_frame()).expect("valid riding frame");
        assert_eq!(sample.erpm, -1200);

        // The controller reports the same ride, plus the scenario's battery charge.
        link.expect_settings_telemetry();
        let values = RefloatSpec {
            battery_pct: 35,
            ..riding
        }
        .encode_values_frame();
        let (sample, battery) = decode(&mut link, &values).expect("valid battery frame");
        assert_eq!(
            sample.motion,
            Motion::Riding {
                duty: 92,
                inverted: false
            }
        );
        assert_eq!((sample.erpm, sample.decivolts.get()), (-1200, 590));
        assert_eq!(battery, Some(35));

        // Pitch must not leak into the duty field while parked.
        link.expect_settings_telemetry();
        let lifted = RefloatSpec::parked(600, 0, 180).encode_values_frame();
        let (sample, _) = decode(&mut link, &lifted).expect("valid lifted frame");
        assert_eq!(sample.motion, Motion::Parked { pitch: 0 });

        link.expect_settings_telemetry();
        let vesc = VescSpec {
            decivolts: 580,
            erpm: 1500,
            duty: 45,
            fault: 0,
        }
        .encode_frame();
        let (sample, _) = decode(&mut link, &vesc).expect("valid vesc frame");
        assert_eq!((sample.erpm, sample.decivolts.get()), (1500, 580));
    }

    #[test]
    fn demo_runs_to_guarded_shutdown_for_pintv_and_adv2() {
        for (name, board, res) in [
            ("pintv", SimBoard::PintV, {
                let mut sim = Simulator::new(SimBoard::PintV, false, 0);
                let mut buf = Vec::new();
                let summary = run_demo(&mut sim, &mut buf).expect("pintv demo");
                (summary, String::from_utf8(buf).expect("utf8"))
            }),
            ("adv2", SimBoard::Adv2, {
                let mut sim = Simulator::new(SimBoard::Adv2, false, 0);
                let mut buf = Vec::new();
                let summary = run_demo(&mut sim, &mut buf).expect("adv2 demo");
                (summary, String::from_utf8(buf).expect("utf8"))
            }),
        ] {
            let (summary, output) = res;
            assert_eq!(
                summary.last_step,
                AppAction::Shutdown,
                "{name} did not shut down"
            );
            assert!(
                !output.contains('\x1b'),
                "{name} emitted ANSI in --no-ansi mode"
            );
            assert!(output.contains("Standby"), "{name}");
            assert!(output.contains("pads=L+R"), "{name}");
            assert!(output.contains("Riding FWD"), "{name}");
            assert!(output.contains("Duty Alarm 92%"), "{name}");
            assert!(output.contains("Fault 3"), "{name}");
            assert!(!output.contains("awaiting Refloat"), "{name}");
            // At 5% and below the critical alert replaces the gauge.
            for &(_, pct) in battery_sweep_points(board).iter().filter(|p| p.1 > 5) {
                let label = format!("Battery Sweep ~{pct}% ");
                let line = output
                    .lines()
                    .rfind(|line| line.contains(&label))
                    .expect("sweep step");
                let lit = BAR_PIXELS - line.matches("[0,0,0]").count();
                assert_eq!(lit, usize::from(pct.div_ceil(10)), "{name}: {line}");
            }
            assert!(
                output.contains("HL:OFF   0%"),
                "{name} headlight click did not turn off"
            );
            assert!(
                output.contains("BUZ:BEEP"),
                "{name} alarm buzzer never fired"
            );
            assert!(output.contains("Shutdown"), "{name}");
        }
    }

    #[test]
    fn interactive_session_handles_click_fault_vesc_and_shutdown() {
        let script = "\
standby
park v=600 pads=3 pitch=0
ride v=600 erpm=1200 duty=92 fault=3
park v=600 pads=0 pitch=0
click
hold
";
        let mut sim = Simulator::new(SimBoard::PintV, false, 0);
        let mut buf = Vec::new();
        let summary = run_interactive(&mut sim, Cursor::new(script), &mut buf, false)
            .expect("interactive session");
        let output = String::from_utf8(buf).expect("utf8");
        assert_eq!(summary.last_step, AppAction::Shutdown);
        assert!(output.contains("Standby"));
        assert!(output.contains("pads=L+R"));
        assert!(output.contains("Fault 3"));
        // The toggle commits on the last click tick, then the lamp takes 520 ms to fade.
        // Check mid-hold, before shutdown itself turns the headlight off.
        let post_click = output
            .lines()
            .find(|line| line.contains("Hold (20/37)"))
            .expect("hold after click");
        assert!(post_click.contains("HL:OFF   0%"), "{post_click}");
        assert!(output.contains("Shutdown"));

        // Exercise VESC fallback path cleanly (2% per fader step reaches 100% in 50 steps).
        let vesc_script = "vesc v=600 erpm=1500 duty=45\nstep 52\nquit\n";
        let mut vesc_sim = Simulator::new(SimBoard::PintV, false, 0);
        let mut vesc_buf = Vec::new();
        let vesc_summary = run_interactive(
            &mut vesc_sim,
            Cursor::new(vesc_script),
            &mut vesc_buf,
            false,
        )
        .expect("vesc session");
        let vesc_out = String::from_utf8(vesc_buf).expect("utf8");
        assert_eq!(vesc_summary.last_step, AppAction::Continue);
        assert!(vesc_out.contains("VESC (60.0V 1500 ERPM 45%)"));
        assert!(vesc_out.contains("HL:FWD   8%") && vesc_out.contains("HL:FWD 100%"));
    }
}
