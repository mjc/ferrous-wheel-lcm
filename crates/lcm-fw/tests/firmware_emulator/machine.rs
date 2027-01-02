use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopReason {
    RefloatPollsReached,
    PowerOff,
    SysResetReq,
    PowerCut,
    IwdgExpired,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FlashCut {
    /// Cut power immediately after page erase `replace` completes (`0` = manifest invalidation,
    /// `1..=111` = body pages `0..=110`, `112` = manifest commit).
    Erase { replace: usize },
    /// Cut power immediately after committing `halfwords` halfwords (`1..=64`) of page `replace`.
    Program { replace: usize, halfwords: usize },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InvalidManifestOffer {
    CorruptMarker,
    EvenEntry,
    OutOfRangeEntry,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pc5Policy {
    /// Legacy non-ADV2 behavior: reset PC5 LOW before configuring push-pull output.
    LowOutput,
    /// Current behavior on every profile: leave PC5 as a floating input with no bias.
    FloatingInput,
}

pub const OFF_OBSERVATION_MS: u32 = 300;
const RAMCODE_MAX_BYTES: u64 = widen_usize(hk32f030m::RAMCODE_MAX_LEN);

type StreamProducer = fn(u32) -> Option<Vec<u8>>;

pub struct EmuConfig {
    pub(super) pc5_policy: Pc5Policy,
    pub(super) reset_csr: u32,
    pub(super) wrpr: u32,
    pub(super) hold_ms: u32,
    pub(super) hold_bounce_ranges: &'static [(u32, u32)],
    pub(super) app_clicks: &'static [usize],
    /// PC3 low intervals after PA2 drops, while an external rail keeps VDD alive.
    pub(super) off_presses: &'static [Range<u32>],
    pub(super) decivolts: u16,
    pub(super) eeprom: [u8; EEPROM_BYTES],
    pub(super) sender_image: Option<[u8; APP_SLOT_SIZE]>,
    /// Corrupt one byte of the first bootloader response to exercise linked RX validation.
    pub(super) corrupt_first_response: Option<(usize, u8)>,
    /// Send one manifest reply with an invalid field and valid UART framing.
    pub(super) invalid_manifest_offer: Option<InvalidManifestOffer>,
    /// Inject a line error after this many bytes of the first response, then queue a clean reply.
    pub(super) first_response_line_error: Option<usize>,
    /// Hold TXE low for this many milliseconds after the first bootloader TX byte.
    pub(super) boot_tx_stall_ms: Option<u32>,
    /// Fill SRAM before reset code runs, to expose incomplete work-buffer initialization.
    pub(super) sram_fill: u8,
    pub(super) allow_flash_writes: bool,
    pub(super) allow_slot_b_standalone: bool,
    pub(super) writable_flash_range: Range<u64>,
    pub(super) cut: Option<FlashCut>,
    /// Ignore every erase and program operation targeting this physical page.
    pub(super) always_fail_flash_page: Option<u8>,
    /// Leave a programmed bit in the last byte without raising a status error.
    pub(super) incomplete_erase_page: Option<u8>,
    /// Delay RXNE on app replies to exercise scheduling across tick boundaries.
    pub(super) app_reply_delay_ms: u32,
    /// Simulate unrelated traffic arriving immediately before telemetry.
    pub(super) app_reply_prefix: &'static [u8],
    /// Enable riding replies and provide a fixed IMU delay (None drops replies).
    pub(super) ride: Option<RideProbe>,
    pub(super) stream: Option<StreamProducer>,
    pub(super) stop_after_refloat_polls: Option<usize>,
    pub(super) inject_enter_ota_at_poll: Option<usize>,
    pub(super) adc_charge_raw: u16,
    pub(super) adc_batt_raw: u16,
    pub(super) iwdg_already_armed: bool,
    pub(super) legacy_handoff: bool,
    pub(super) stop_on_iwdg_expire: bool,
    pub(super) max_insns: usize,
}

impl EmuConfig {
    pub(super) fn cold_boot() -> Self {
        Self {
            pc5_policy: Pc5Policy::FloatingInput,
            reset_csr: 0,
            wrpr: BOOTLOADER_WRPR_PROTECTED,
            hold_ms: 1,
            hold_bounce_ranges: &[],
            app_clicks: &[],
            off_presses: &[],
            decivolts: 600,
            eeprom: [0xff; EEPROM_BYTES],
            sender_image: None,
            corrupt_first_response: None,
            invalid_manifest_offer: None,
            first_response_line_error: None,
            boot_tx_stall_ms: None,
            sram_fill: 0,
            allow_flash_writes: false,
            allow_slot_b_standalone: false,
            writable_flash_range: APP_ROM..ROM + FLASH_SIZE as u64,
            cut: None,
            always_fail_flash_page: None,
            incomplete_erase_page: None,
            app_reply_delay_ms: 0,
            app_reply_prefix: &[],
            ride: None,
            stream: None,
            stop_after_refloat_polls: Some(8),
            inject_enter_ota_at_poll: None,
            adc_charge_raw: 0,
            adc_batt_raw: 0,
            iwdg_already_armed: false,
            legacy_handoff: false,
            stop_on_iwdg_expire: false,
            max_insns: 80_000_000,
        }
    }

    pub(super) fn adv2_cold_boot() -> Self {
        Self {
            pc5_policy: Pc5Policy::FloatingInput,
            adc_charge_raw: 4_095,
            ..Self::cold_boot()
        }
    }
}

#[derive(Clone, Copy)]
pub struct RideProbe {
    pub(super) imu_ms: Option<u32>,
    pub(super) level_after_ms: Option<u32>,
    pub(super) drop_fourth: bool,
    pub(super) parked_polls: Option<(usize, usize)>,
    pub(super) missing_primary_poll: Option<usize>,
}

#[derive(Default, Clone)]
pub struct RideTrace {
    pub(super) primary: Vec<u32>,
    pub(super) refloat: Vec<u32>,
    pub(super) imu: Vec<u32>,
    pub(super) received: Vec<u32>,
    pub(super) leds: Vec<u32>,
}

struct EmuState<'a> {
    ride: Option<RideProbe>,
    stream: Option<StreamProducer>,
    trace: RideTrace,
    imu_in_flight: bool,
    wrpr: u32,
    allow_flash_writes: bool,
    allow_slot_b_standalone: bool,
    writable_flash_range: Range<u64>,
    cut: Option<FlashCut>,
    always_fail_flash_page: Option<u8>,
    cut_hit: bool,
    held_ticks: u32,
    hold_bounce_ranges: &'static [(u32, u32)],
    app_clicks: &'static [usize],
    off_presses: &'static [Range<u32>],
    off_ms: u32,
    decivolts: u16,
    high_writes: u8,
    ws2812_last_high_pc: Option<u64>,
    grb: Vec<u8>,
    bit_count: usize,
    bl_high_writes: u8,
    bl_ws2812_last_high_pc: Option<u64>,
    bl_grb: Vec<u8>,
    bl_bit_count: usize,
    ahb_gpioa_enabled_in_shim: bool,
    ahb_synced_after_gpioa_enable: bool,
    shim_pa2_moder_output: bool,
    shim_pa2_latched_after_ahb_sync: bool,
    ticks: u32,
    sim_ms: u32,
    last_poll_ms: Option<u32>,
    app_reply_delay_ms: u32,
    app_reply_prefix: &'static [u8],
    poll_periods_ms: Vec<u32>,
    in_app: bool,
    app_instructions: Option<u64>,
    bootloader_min_sp: u64,
    app_min_sp: u64,
    ramcode_max_offset: u64,
    rcc_ahbenr: u32,
    rcc_apb2enr: u32,
    boot_rcc_ahbenr: u32,
    boot_rcc_apb2enr: u32,
    boot_gpio_config: HashMap<u64, u32>,
    csr_cleared: bool,
    // Watchdog state
    iwdg_enabled: bool,
    stop_on_iwdg_expire: bool,
    iwdg_unlocked: bool,
    iwdg_prescaler: Option<u32>,
    iwdg_reload: Option<u32>,
    iwdg_sr_busy_reads: u8,
    iwdg_sr_cleared_seen: bool,
    iwdg_initial_reload_seen: bool,
    slot_b_iwdg_rearmed: bool,
    iwdg_ticks_remaining: u32,
    app_iwdg_pets: usize,
    periods_ms: Vec<u32>,
    power_off_iwdg_pets: usize,
    // GPIO & board state
    lckr: HashMap<u64, Vec<u32>>,
    lckr_reads: HashMap<u64, usize>,
    locked_ports: HashMap<u32, bool>,
    pc5_policy: Pc5Policy,
    pc5_reset_count: usize,
    gpioc_brr_count: usize,
    headlight_cleared: bool,
    headlight_enables: usize,
    ws2812_writes: usize,
    ws2812_during_uart: usize,
    app_led_on_writes: usize,
    power_latched: bool,
    power_off_seen: bool,
    // TIM1 state
    tim1_psc: Option<u32>,
    tim1_arr: Option<u32>,
    tim1_enabled: bool,
    tim1_ccr2_values: Vec<u32>,
    // ADC1 state
    adc_cr: u32,
    adc_cfgr2: u32,
    adc_chselr: u32,
    adc_charge_raw: u16,
    adc_batt_raw: u16,
    adc_calibrated: bool,
    adc_enabled: bool,
    adc_reads: usize,
    // Flash & EEPROM controller state
    flash_sr: u32,
    flash_cr: u32,
    flash_ar: u32,
    flash_ecr: u32,
    wrpr_reads: usize,
    flash_key1_seen: bool,
    flash_unlocked: bool,
    erase_count: usize,
    halfword_writes: usize,
    current_page_halfwords: usize,
    eeprom_reads: usize,
    eeprom_erases: usize,
    eeprom_writes: usize,
    eeprom_edits: Vec<(usize, u8)>,
    // UART & protocol state
    tx: Vec<u8>,
    boot_tx_stall_ms: Option<u32>,
    tx_ready_ms: u32,
    rdr: Option<u8>,
    rx: VecDeque<u8>,
    sender: Option<Sender<'a>>,
    corrupt_first_response: Option<(usize, u8)>,
    invalid_manifest_offer: Option<InvalidManifestOffer>,
    first_response_line_error: Option<usize>,
    rx_bytes_before_error: Option<usize>,
    recovery_requests: usize,
    recovery_pages: Vec<u8>,
    recovery_request_frames: Vec<[u8; REQUEST_LEN]>,
    first_response: Option<[u8; RESPONSE_LEN]>,
    ignored_recovery_polls: usize,
    confirms: Vec<u32>,
    confirm_ms: Vec<u32>,
    refloat_polls: usize,
    other_vesc_frames: usize,
    stop_after_refloat_polls: Option<usize>,
    inject_enter_ota_at_poll: Option<usize>,
    stop_reason: Option<StopReason>,
    violation: Option<String>,
}

impl EmuState<'_> {
    fn finish_pulse(&mut self) {
        // The driver emits 3 or 8 high writes per bit and holds low to latch.
        let bit = match std::mem::take(&mut self.high_writes) {
            0 => return,
            3 => 0,
            8 => 1,
            n => panic!("unexpected WS2812 pulse length {n}"),
        };
        if self.bit_count.is_multiple_of(8) {
            self.grb.push(0);
        }
        let byte = self.grb.last_mut().unwrap();
        *byte = (*byte << 1) | bit;
        self.bit_count += 1;
        if self.ride.is_some() && self.bit_count.is_multiple_of(240) {
            self.trace.leds.push(self.sim_ms);
        }
    }

    fn finish_bl_pulse(&mut self) {
        let bit = match std::mem::take(&mut self.bl_high_writes) {
            0 => return,
            3 => 0,
            8 => 1,
            n => panic!("unexpected bootloader WS2812 pulse length {n}"),
        };
        if self.bl_bit_count.is_multiple_of(8) {
            self.bl_grb.push(0);
        }
        let byte = self.bl_grb.last_mut().unwrap();
        *byte = (*byte << 1) | bit;
        self.bl_bit_count += 1;
    }

    fn queue_rx_bytes(&mut self, bytes: &[u8]) {
        for &b in bytes {
            if self.rdr.is_none() {
                self.rdr = Some(b);
            } else {
                self.rx.push_back(b);
            }
        }
    }
}

pub struct EmuResult {
    pub(super) trace: RideTrace,
    pub(super) flash: [u8; FLASH_SIZE],
    pub(super) eeprom: [u8; EEPROM_BYTES],
    pub(super) stop_reason: Option<StopReason>,
    pub(super) app_entered: bool,
    pub(super) app_instructions: Option<u64>,
    pub(super) bootloader_stack_bytes: u64,
    pub(super) app_stack_bytes: u64,
    pub(super) ramcode_bytes: u64,
    pub(super) csr_cleared: bool,
    pub(super) iwdg_enabled: bool,
    pub(super) iwdg_prescaler: Option<u32>,
    pub(super) iwdg_reload: Option<u32>,
    pub(super) iwdg_sr_cleared_seen: bool,
    pub(super) iwdg_initial_reload_seen: bool,
    pub(super) app_iwdg_pets: usize,
    pub(super) periods_ms: Vec<u32>,
    pub(super) poll_periods_ms: Vec<u32>,
    pub(super) power_off_iwdg_pets: usize,
    pub(super) off_ms: u32,
    pub(super) power_latched: bool,
    pub(super) power_off_seen: bool,
    pub(super) gpioa_locked: bool,
    pub(super) gpiob_locked: bool,
    pub(super) pc5_reset_count: usize,
    pub(super) gpioc_brr_count: usize,
    pub(super) tim1_enabled: bool,
    pub(super) tim1_psc: Option<u32>,
    pub(super) tim1_arr: Option<u32>,
    pub(super) tim1_ccr2_values: Vec<u32>,
    pub(super) headlight_enables: usize,
    pub(super) ws2812_writes: usize,
    pub(super) ws2812_during_uart: usize,
    pub(super) grb: Vec<u8>,
    pub(super) bl_grb: Vec<u8>,
    pub(super) shim_pa2_latched_after_ahb_sync: bool,
    pub(super) app_led_on_writes: usize,
    pub(super) adc_reads: usize,
    pub(super) eeprom_reads: usize,
    pub(super) eeprom_erases: usize,
    pub(super) eeprom_writes: usize,
    /// Byte values after each erase and program in the linked app, in order.
    pub(super) eeprom_edits: Vec<(usize, u8)>,
    pub(super) flash_unlocked: bool,
    pub(super) flash_ecr: u32,
    pub(super) wrpr_reads: usize,
    pub(super) erase_count: usize,
    pub(super) halfword_writes: usize,
    pub(super) recovery_requests: usize,
    pub(super) recovery_pages: Vec<u8>,
    pub(super) recovery_request_frames: Vec<[u8; REQUEST_LEN]>,
    pub(super) first_response: Option<[u8; RESPONSE_LEN]>,
    pub(super) ignored_recovery_polls: usize,
    pub(super) confirms: Vec<u32>,
    pub(super) confirm_ms: Vec<u32>,
    pub(super) refloat_polls: usize,
    pub(super) other_vesc_frames: usize,
    pub(super) cut_hit: bool,
    pub(super) rcc_apb2enr: u32,
    pub(super) boot_rcc_ahbenr: u32,
    pub(super) boot_rcc_apb2enr: u32,
    pub(super) boot_gpio_config: HashMap<u64, u32>,
}

fn fail_hook(uc: &mut Unicorn<'_, EmuState<'_>>, msg: String) -> bool {
    let st = uc.get_data_mut();
    if st.violation.is_none() {
        st.violation = Some(msg);
    }
    let _ = uc.emu_stop();
    false
}

fn gpio_port_for_addr(addr: u64) -> Option<u32> {
    let addr32 = u32::try_from(addr).ok()?;
    for port in [GPIOA_BASE, GPIOB_BASE, GPIOC_BASE, GPIOD_BASE] {
        if (port..port + (GPIOB_BASE - GPIOA_BASE)).contains(&addr32) {
            return Some(port);
        }
    }
    None
}

fn expected_swd_moder(port: u32) -> u32 {
    match port {
        GPIOA_BASE => SWD_MODER_AF,
        GPIOB_BASE | GPIOD_BASE => HK32_SWD_MODER_AF,
        _ => 0,
    }
}

fn put_u32(uc: &mut Unicorn<'_, EmuState<'_>>, addr: u64, value: u32) {
    uc.mem_write(addr, &value.to_le_bytes())
        .expect("write simulated register");
}

fn wrpr_allows_page(wrpr: u32, addr: u64) -> bool {
    if !(ROM..ROM + FLASH_SIZE as u64).contains(&addr) {
        return false;
    }
    let page_idx = ((addr - ROM) / PAGE_SIZE as u64) as u32;
    let group_bit = page_idx / 4;
    (wrpr & (1u32 << group_bit)) != 0
}

fn advance_sim_tick(uc: &mut Unicorn<'_, EmuState<'_>>, countflag: bool) -> bool {
    let st = uc.get_data_mut();
    st.ticks += 1;
    if countflag {
        st.sim_ms += 1;
        if st.power_off_seen {
            st.off_ms += 1;
        }
    }
    if countflag && st.iwdg_enabled {
        if st.iwdg_ticks_remaining == 0 {
            if st.stop_on_iwdg_expire {
                st.stop_reason = Some(StopReason::IwdgExpired);
                let _ = uc.emu_stop();
                return false;
            }
            return fail_hook(uc, "IWDG counter expired (warm reset triggered)".to_owned());
        }
        st.iwdg_ticks_remaining -= 1;
    }
    true
}

pub fn run_unicorn(flash_in: &[u8; FLASH_SIZE], cfg: EmuConfig) -> EmuResult {
    let count_app_instructions = std::env::var_os("LCM_COUNT_INSNS").is_some();
    let entry_base = ROM;
    let base_off = (entry_base - ROM) as usize;
    let sp = u32::from_le_bytes(flash_in[base_off..base_off + 4].try_into().unwrap());
    let pc = u32::from_le_bytes(flash_in[base_off + 4..base_off + 8].try_into().unwrap());
    assert_eq!(sp, INITIAL_MSP, "entry vector SP must equal INITIAL_MSP");

    let mut lckr = HashMap::new();
    for port in [GPIOA_BASE, GPIOB_BASE, GPIOC_BASE, GPIOD_BASE] {
        lckr.insert(u64::from(port + GPIO_LCKR), Vec::new());
    }

    let sender = cfg
        .sender_image
        .as_ref()
        .map(|img| Sender::new(img).expect("valid bootloader sender image"));

    let state = EmuState {
        wrpr: cfg.wrpr,
        allow_flash_writes: cfg.allow_flash_writes,
        allow_slot_b_standalone: cfg.allow_slot_b_standalone,
        writable_flash_range: cfg.writable_flash_range,
        cut: cfg.cut,
        always_fail_flash_page: cfg.always_fail_flash_page,
        cut_hit: false,
        held_ticks: cfg.hold_ms,
        hold_bounce_ranges: cfg.hold_bounce_ranges,
        app_clicks: cfg.app_clicks,
        off_presses: cfg.off_presses,
        off_ms: 0,
        decivolts: cfg.decivolts,
        high_writes: 0,
        ws2812_last_high_pc: None,
        grb: Vec::new(),
        bit_count: 0,
        bl_high_writes: 0,
        bl_ws2812_last_high_pc: None,
        bl_grb: Vec::new(),
        bl_bit_count: 0,
        ahb_gpioa_enabled_in_shim: false,
        ahb_synced_after_gpioa_enable: false,
        shim_pa2_moder_output: false,
        shim_pa2_latched_after_ahb_sync: false,
        ticks: 0,
        sim_ms: 0,
        last_poll_ms: None,
        app_reply_delay_ms: cfg.app_reply_delay_ms,
        app_reply_prefix: cfg.app_reply_prefix,
        ride: cfg.ride,
        stream: cfg.stream,
        trace: RideTrace::default(),
        imu_in_flight: false,
        poll_periods_ms: Vec::new(),
        in_app: false,
        app_instructions: count_app_instructions.then_some(0),
        bootloader_min_sp: u64::from(sp),
        app_min_sp: u64::from(INITIAL_MSP),
        ramcode_max_offset: 0,
        rcc_ahbenr: if cfg.legacy_handoff {
            hk32f030m::regs::rcc::AHBENR_GPIOA_TO_D
        } else {
            0
        },
        rcc_apb2enr: 0,
        boot_rcc_ahbenr: 0,
        boot_rcc_apb2enr: 0,
        boot_gpio_config: HashMap::new(),
        csr_cleared: false,
        iwdg_enabled: cfg.iwdg_already_armed,
        stop_on_iwdg_expire: cfg.stop_on_iwdg_expire,
        iwdg_unlocked: false,
        iwdg_prescaler: None,
        iwdg_reload: None,
        iwdg_sr_busy_reads: 0,
        iwdg_sr_cleared_seen: false,
        iwdg_initial_reload_seen: false,
        slot_b_iwdg_rearmed: false,
        iwdg_ticks_remaining: IWDG_SIM_RELOAD_TICKS,
        app_iwdg_pets: 0,
        periods_ms: Vec::new(),
        power_off_iwdg_pets: 0,
        lckr,
        lckr_reads: HashMap::new(),
        locked_ports: if cfg.legacy_handoff {
            [GPIOA_BASE, GPIOB_BASE, GPIOC_BASE, GPIOD_BASE]
                .into_iter()
                .map(|p| (p, true))
                .collect()
        } else {
            HashMap::new()
        },
        pc5_policy: cfg.pc5_policy,
        pc5_reset_count: 0,
        gpioc_brr_count: 0,
        headlight_cleared: false,
        headlight_enables: 0,
        ws2812_writes: 0,
        ws2812_during_uart: 0,
        app_led_on_writes: 0,
        power_latched: cfg.legacy_handoff,
        power_off_seen: false,
        tim1_psc: None,
        tim1_arr: None,
        tim1_enabled: false,
        tim1_ccr2_values: Vec::new(),
        adc_cr: 0,
        adc_cfgr2: 0,
        adc_chselr: 0,
        adc_charge_raw: cfg.adc_charge_raw,
        adc_batt_raw: cfg.adc_batt_raw,
        adc_calibrated: false,
        adc_enabled: false,
        adc_reads: 0,
        flash_sr: 0,
        flash_cr: flash::CR_LOCK,
        flash_ar: 0,
        flash_ecr: 0,
        wrpr_reads: 0,
        flash_key1_seen: false,
        flash_unlocked: false,
        erase_count: 0,
        halfword_writes: 0,
        current_page_halfwords: 0,
        eeprom_reads: 0,
        eeprom_erases: 0,
        eeprom_writes: 0,
        eeprom_edits: Vec::new(),
        tx: Vec::new(),
        boot_tx_stall_ms: cfg.boot_tx_stall_ms,
        tx_ready_ms: 0,
        rdr: None,
        rx: VecDeque::new(),
        sender,
        corrupt_first_response: cfg.corrupt_first_response,
        invalid_manifest_offer: cfg.invalid_manifest_offer,
        first_response_line_error: cfg.first_response_line_error,
        rx_bytes_before_error: None,
        recovery_requests: 0,
        recovery_pages: Vec::new(),
        recovery_request_frames: Vec::new(),
        first_response: None,
        ignored_recovery_polls: 0,
        confirms: Vec::new(),
        confirm_ms: Vec::new(),
        refloat_polls: 0,
        other_vesc_frames: 0,
        stop_after_refloat_polls: cfg.stop_after_refloat_polls,
        inject_enter_ota_at_poll: cfg.inject_enter_ota_at_poll,
        stop_reason: None,
        violation: None,
    };

    let mut cpu =
        Unicorn::new_with_data(Arch::ARM, Mode::MCLASS | Mode::THUMB, state).expect("init unicorn");
    cpu.ctl_set_cpu_model(ArmCpuModel::CORTEX_M0 as i32)
        .expect("set Cortex-M0 model");

    for (start, size) in [
        (ROM, u64::from(FLASH_SIZE_U32)),
        (EEPROM, 4_096),
        (RAM, 4_096),
        (0x1fff_f000, 4_096),
        (u64::from(IWDG_BASE), 4_096),
        (0x4001_2000, 8_192),
        (u64::from(RCC_BASE), 8_192),
        (GPIO, 4_096),
        (0xe000_e000, 4_096),
    ] {
        cpu.mem_map(start, size, Prot::ALL).expect("map region");
    }
    if cfg.sram_fill != 0 {
        cpu.mem_write(RAM, &vec![cfg.sram_fill; SRAM_BYTES as usize])
            .expect("fill SRAM before reset");
    }

    cpu.mem_write(EEPROM, &cfg.eeprom)
        .expect("seed simulated EEPROM");
    cpu.mem_write(ROM, flash_in).expect("load flash image");
    cpu.reg_write(RegisterARM::SP, u64::from(sp))
        .expect("init SP");

    put_u32(&mut cpu, RCC_CR, rcc::CR_HSION | rcc::CR_HSIRDY);
    put_u32(&mut cpu, RCC_CSR, cfg.reset_csr);
    put_u32(&mut cpu, FLASH + u64::from(flash::WRPR), cfg.wrpr);
    // Seed hardware reset MODER bits: HK32F030MF4P6 resets GPIOA_MODER[15:0] to 0xFFFC
    // (PA1..PA7 analog `0b11`, verified on live PintV silicon), plus SWD AF bits.
    let initial_gpioa_moder = if cfg.legacy_handoff {
        SWD_MODER_AF | (0b01 << 2) | (0b01 << 4) | (0b01 << 6)
    } else {
        SWD_MODER_AF | 0x0000_fffc
    };
    put_u32(
        &mut cpu,
        u64::from(GPIOA_BASE + GPIO_MODER),
        initial_gpioa_moder,
    );
    put_u32(
        &mut cpu,
        u64::from(GPIOB_BASE + GPIO_MODER),
        HK32_SWD_MODER_AF,
    );
    put_u32(
        &mut cpu,
        u64::from(GPIOD_BASE + GPIO_MODER),
        HK32_SWD_MODER_AF,
    );

    // Hardware safety trap: ZERO Option Byte reads (`0x1FFF_F800..0x1FFF_F818`).
    cpu.add_mem_hook(
        HookType::MEM_READ,
        OPT_BYTES_START,
        OPT_BYTES_END - 1,
        |uc, _mem_type, addr, _size, _value| {
            fail_hook(uc, format!("forbidden Option Byte read at {addr:#x}"))
        },
    )
    .expect("add option-byte read hook");

    // Hardware safety trap: `.ramcode` executing in SRAM must NEVER read main flash
    // (catches LLVM substituting a flash pointer for the SRAM page buffer).
    cpu.add_mem_hook(
        HookType::MEM_READ,
        ROM,
        ROM + FLASH_SIZE as u64 - 1,
        |uc, _mem_type, addr, _size, _value| {
            let pc_now = uc.reg_read(RegisterARM::PC).expect("read PC");
            if (RAM..RAM + SRAM_BYTES).contains(&pc_now) {
                return fail_hook(
                    uc,
                    format!(
                        "forbidden main-flash data read at {addr:#x} from SRAM .ramcode pc={pc_now:#x}"
                    ),
                );
            }
            true
        },
    )
    .expect("add ramcode flash-read trap");

    // Track EEPROM reads and forbid out-of-range EEPROM accesses.
    cpu.add_mem_hook(
        HookType::MEM_READ,
        EEPROM,
        EEPROM + 4_095,
        |uc, _mem_type, addr, size, _value| {
            let end = addr + size as u64;
            if end > u64::from(EEPROM_END) {
                return fail_hook(
                    uc,
                    format!("out-of-bounds EEPROM read at {addr:#x} size={size}"),
                );
            }
            uc.get_data_mut().eeprom_reads += 1;
            true
        },
    )
    .expect("add eeprom read hook");

    // Peripheral register read hook.
    cpu.add_mem_hook(
        HookType::MEM_READ,
        u64::from(PERIPH_START),
        0xe000_ffff,
        |uc, _mem_type, addr, _size, _value| {
            let pc_now = uc.reg_read(RegisterARM::PC).expect("read PC");
            let st = uc.get_data_mut();
            if !st.allow_slot_b_standalone && (APP_ROM..ROM + FLASH_SIZE as u64).contains(&pc_now) {
                if st.iwdg_enabled && !st.iwdg_initial_reload_seen {
                    return fail_hook(
                        uc,
                        "IWDG armed without completing initial reload after SR clear".to_owned(),
                    );
                }
                st.in_app = true;
            }
            if addr == TICK {
                let flag = if st.rdr.is_none() || st.ticks.is_multiple_of(12) {
                    0x1_0005
                } else {
                    5
                };
                put_u32(uc, addr, flag);
                return advance_sim_tick(uc, flag & 0x1_0000 != 0);
            } else if addr == RCC_AHBENR {
                if st.ahb_gpioa_enabled_in_shim && pc_now < ROM + SHIM_SIZE as u64 {
                    st.ahb_synced_after_gpioa_enable = true;
                }
            } else if addr == u64::from(GPIOC_BASE + GPIO_IDR) {
                let pressed = if st.power_off_seen {
                    st.off_presses
                        .iter()
                        .any(|interval| interval.contains(&st.off_ms))
                } else if st.in_app {
                    st.app_clicks.contains(&st.refloat_polls)
                } else {
                    st.ticks < st.held_ticks
                        && !st
                            .hold_bounce_ranges
                            .iter()
                            .any(|&(lo, hi)| st.ticks >= lo && st.ticks < hi)
                };
                // PC3 is active-low (0 = pressed, bit 3 = released).
                put_u32(uc, addr, if pressed { 0 } else { 1 << 3 });
            } else if addr == UART + u64::from(usart1::ISR) {
                let tx_status = if st.sim_ms >= st.tx_ready_ms {
                    usart1::ISR_TXE | usart1::ISR_TC
                } else {
                    0
                };
                let line_error = if st.rx_bytes_before_error == Some(0) {
                    usart1::ISR_ERRORS
                } else {
                    0
                };
                let sr = tx_status
                    | line_error
                    | if st.rdr.is_some()
                        && st.last_poll_ms.is_none_or(|sent| {
                            st.sim_ms - sent
                                >= if st.imu_in_flight {
                                    st.ride.and_then(|r| r.imu_ms).unwrap_or(u32::MAX)
                                } else if st.stream.is_some() {
                                    // Pixel experiments specify the arrival of the last
                                    // byte. Release earlier bytes in 1 ms groups at
                                    // 115200 baud, 8N1. The current byte is already in RDR.
                                    let remaining_bits = st.rx.len() as u32 * 10;
                                    st.app_reply_delay_ms.saturating_sub(
                                        remaining_bits * 1000 / hk32f030m::UART_BAUD_RATE,
                                    )
                                } else {
                                    st.app_reply_delay_ms
                                }
                        })
                    {
                        usart1::ISR_RXNE
                    } else {
                        0
                    };
                put_u32(uc, addr, sr);
            } else if addr == UART + u64::from(usart1::RDR) {
                let byte = st.rdr.take().unwrap_or(0);
                st.rx_bytes_before_error = st
                    .rx_bytes_before_error
                    .and_then(|remaining| remaining.checked_sub(1));
                if let Some(next) = st.rx.pop_front() {
                    st.rdr = Some(next);
                }
                if st.imu_in_flight && st.rdr.is_none() {
                    st.trace.received.push(st.sim_ms);
                    st.imu_in_flight = false;
                }
                put_u32(uc, addr, u32::from(byte));
            } else if addr == ADC1 + u64::from(adc1::ISR) {
                put_u32(uc, addr, adc1::ISR_ADRDY | adc1::ISR_EOC);
            } else if addr == ADC1 + u64::from(adc1::CR) {
                let cr = st.adc_cr;
                put_u32(uc, addr, cr);
            } else if addr == ADC1 + u64::from(adc1::CFGR2) {
                let cfgr2 = st.adc_cfgr2;
                put_u32(uc, addr, cfgr2);
            } else if addr == ADC1 + u64::from(adc1::DR) {
                if st.rdr.is_some() || !st.rx.is_empty() || !st.tx.is_empty() {
                    return fail_hook(uc, "blocking ADC read during UART exchange".to_owned());
                }
                st.adc_reads += 1;
                let sample = if st.adc_chselr & adc1::CHSEL_4 != 0 {
                    st.adc_charge_raw
                } else {
                    st.adc_batt_raw
                };
                put_u32(uc, addr, u32::from(sample & 0x0fff));
            } else if addr == FLASH + u64::from(flash::SR) {
                let sr = st.flash_sr;
                put_u32(uc, addr, sr);
            } else if addr == FLASH + u64::from(flash::CR) {
                let cr = if st.flash_unlocked {
                    st.flash_cr
                } else {
                    flash::CR_LOCK
                };
                put_u32(uc, addr, cr);
            } else if addr == FLASH + u64::from(flash::ECR) {
                let ecr = st.flash_ecr;
                put_u32(uc, addr, ecr);
            } else if addr == FLASH + u64::from(flash::WRPR) {
                st.wrpr_reads += 1;
                let wrpr = st.wrpr;
                put_u32(uc, addr, wrpr);
            } else if addr == u64::from(IWDG_SR_ADDR) {
                if st.iwdg_sr_busy_reads > 0 {
                    st.iwdg_sr_busy_reads -= 1;
                    put_u32(uc, addr, iwdg::SR_PVU | iwdg::SR_RVU);
                } else {
                    if st.iwdg_prescaler.is_some() && st.iwdg_reload.is_some() {
                        st.iwdg_sr_cleared_seen = true;
                    }
                    put_u32(uc, addr, 0);
                }
            } else if let Some(seq) = st.lckr.get(&addr).cloned() {
                let count = st.lckr_reads.entry(addr).or_insert(0);
                *count += 1;
                // STM32F0/HK32 hardware may return LCKK=0 on read 1 and LCKK=1 on read 2.
                let lck_key = GPIO_LCKR_LOCK_KEY | GPIO_LCKR_ALL_PINS;
                let locked = *count >= 2 && seq == [lck_key, GPIO_LCKR_ALL_PINS, lck_key];
                if locked && let Some(port) = gpio_port_for_addr(addr) {
                    st.locked_ports.insert(port, true);
                }
                put_u32(uc, addr, if locked { lck_key } else { 0 });
            }
            true
        },
    )
    .expect("add peripheral read hook");

    // Global memory write hook enforcing all hardware safety traps.
    cpu.add_mem_hook(
        HookType::MEM_WRITE,
        0,
        u64::from(u32::MAX),
        |uc, _mem_type, addr, size, value| {
            let pc_now = uc.reg_read(RegisterARM::PC).expect("read PC");
            let sp_now = uc.reg_read(RegisterARM::SP).expect("read SP");
            let val32 = value as u32;
            if !uc.get_data().allow_slot_b_standalone
                && (APP_ROM..ROM + FLASH_SIZE as u64).contains(&pc_now)
            {
                uc.get_data_mut().in_app = true;
            }
            let in_app = uc.get_data().in_app;

            // Trap 1: Option Bytes & FLASH_OPTKEYR strictly forbidden everywhere.
            if (OPT_BYTES_START..OPT_BYTES_END).contains(&addr) {
                return fail_hook(uc, format!("forbidden Option Byte write at {addr:#x}"));
            }
            if addr == u64::from(FLASH_OPTKEYR) {
                return fail_hook(uc, format!("forbidden FLASH_OPTKEYR write val={val32:#x}"));
            }

            // Trap 2: app peripheral isolation rules.
            if in_app {
                if (RCC_BASE..RCC_END).contains(&(addr as u32)) {
                    if addr == RCC_APB2ENR {
                        let allowed =
                            rcc::APB2ENR_USART1 | rcc::APB2ENR_TIM1 | rcc::APB2ENR_ADC1;
                        if val32 & !allowed != 0 {
                            return fail_hook(
                                uc,
                                format!("app wrote disallowed RCC_APB2ENR bits: {val32:#x}"),
                            );
                        }
                        if val32 & rcc::APB2ENR_USART1 == 0 {
                            return fail_hook(
                                uc,
                                format!("app disabled USART1 clock in RCC_APB2ENR: {val32:#x}"),
                            );
                        }
                        uc.get_data_mut().rcc_apb2enr = val32;
                        return true;
                    }
                    if addr == RCC_AHBENR && val32 == uc.get_data().rcc_ahbenr {
                        // `enable_clocks(AhbClocks::empty(), ...)` performs a no-op modify on AHBENR.
                        return true;
                    }
                    return fail_hook(
                        uc,
                        format!("app RCC write forbidden: addr={addr:#x} val={val32:#x}"),
                    );
                }
                if addr == TICK || addr == TICK_RVR {
                    return fail_hook(
                        uc,
                        format!("app SysTick reinit forbidden: addr={addr:#x} val={val32:#x}"),
                    );
                }
                if addr == UART + u64::from(usart1::CR1) || addr == UART + u64::from(usart1::BRR) {
                    return fail_hook(
                        uc,
                        format!("app USART1 reinit forbidden: addr={addr:#x} val={val32:#x}"),
                    );
                }
            } else if addr == RCC_AHBENR {
                let st = uc.get_data_mut();
                st.rcc_ahbenr = val32;
                if !in_app {
                    st.boot_rcc_ahbenr = val32;
                }
                if pc_now < ROM + SHIM_SIZE as u64
                    && (val32 & hk32f030m::regs::AhbClocks::GPIOA.bits()) != 0
                {
                    st.ahb_gpioa_enabled_in_shim = true;
                }
            } else if addr == RCC_APB2ENR {
                let st = uc.get_data_mut();
                st.rcc_apb2enr = val32;
                if !in_app {
                    st.boot_rcc_apb2enr = val32;
                }
            }

            // Trap 3: GPIO SWD preservation, PC5 mode, and post-LCKR lock enforcement.
            if let Some(port) = gpio_port_for_addr(addr) {
                let offset = (addr as u32) - port;
                if offset == GPIO_ODR {
                    return fail_hook(
                        uc,
                        format!("GPIOx_ODR write forbidden: port={port:#x} val={val32:#x}"),
                    );
                }
                let is_config_reg = matches!(
                    offset,
                    GPIO_MODER
                        | GPIO_OTYPER
                        | GPIO_OSPEEDR
                        | GPIO_PUPDR
                        | GPIO_AFRL
                        | GPIO_AFRH
                        | GPIO_LCKR
                );
                if is_config_reg {
                    if !in_app && offset != GPIO_LCKR {
                        uc.get_data_mut().boot_gpio_config.insert(addr, val32);
                    }
                    if in_app {
                        return fail_hook(
                            uc,
                            format!(
                                "app GPIO config write forbidden after LCKR lock: addr={addr:#x} val={val32:#x}"
                            ),
                        );
                    }
                    if uc.get_data().locked_ports.get(&port).copied().unwrap_or(false) {
                        return fail_hook(
                            uc,
                            format!(
                                "GPIO config write on already-locked port {port:#x}: offset={offset:#x} val={val32:#x}"
                            ),
                        );
                    }
                }
                match offset {
                    GPIO_MODER => {
                        let gpio_port = GpioPort::from_base(port).expect("decoded GPIO port");
                        let mask = swd_2bit_mask(gpio_port);
                        if val32 & mask != expected_swd_moder(port) {
                            return fail_hook(
                                uc,
                                format!("SWD MODER field modified on port {port:#x}: {val32:#x}"),
                            );
                        }
                        if port == GPIOA_BASE
                            && pc_now < ROM + SHIM_SIZE as u64
                            && uc.get_data().ahb_synced_after_gpioa_enable
                        {
                            uc.get_data_mut().shim_pa2_moder_output = ((val32 >> 4) & 0b11) == 0b01;
                        }
                        if port == GPIOC_BASE {
                            let mode = (val32 >> 10) & 3;
                            let st = uc.get_data();
                            if mode != 0 && (st.pc5_policy != Pc5Policy::LowOutput
                                || mode != 1 || st.pc5_reset_count == 0) {
                                return fail_hook(uc, format!("unsafe PC5 mode {mode} before reset or on wrong profile"));
                            }
                        }
                    }
                    GPIO_OSPEEDR | GPIO_PUPDR => {
                        let gpio_port = GpioPort::from_base(port).expect("decoded GPIO port");
                        if val32 & swd_2bit_mask(gpio_port) != 0 {
                            return fail_hook(
                                uc,
                                format!(
                                    "SWD 2-bit field modified on port {port:#x} offset {offset:#x}: {val32:#x}"
                                ),
                            );
                        }
                        if port == GPIOC_BASE && uc.get_data().pc5_policy == Pc5Policy::FloatingInput
                            && (val32 >> 10) & 3 != 0
                        {
                            return fail_hook(uc, format!("ADV2 PC5 field changed at {offset:#x}: {val32:#x}"));
                        }
                    }
                    GPIO_OTYPER => {
                        let gpio_port = GpioPort::from_base(port).expect("decoded GPIO port");
                        if val32 & swd_1bit_mask(gpio_port) != 0 {
                            return fail_hook(
                                uc,
                                format!("SWD OTYPER field modified on port {port:#x}: {val32:#x}"),
                            );
                        }
                        if port == GPIOC_BASE && val32 & PC5_BIT != 0 {
                            return fail_hook(uc, format!("unexpected PC5 output type: {val32:#x}"));
                        }
                    }
                    GPIO_AFRL => {
                        let gpio_port = GpioPort::from_base(port).expect("decoded GPIO port");
                        if val32 & swd_afrl_mask(gpio_port) != 0 {
                            return fail_hook(
                                uc,
                                format!("SWD AFRL field modified on port {port:#x}: {val32:#x}"),
                            );
                        }
                    }
                    GPIO_AFRH => {
                        let gpio_port = GpioPort::from_base(port).expect("decoded GPIO port");
                        if val32 & swd_afrh_mask(gpio_port) != 0 {
                            return fail_hook(
                                uc,
                                format!("SWD AFRH field modified on port {port:#x}: {val32:#x}"),
                            );
                        }
                    }
                    GPIO_BSRR => {
                        let set_mask = val32 & 0xffff;
                        let reset_mask = val32 >> 16;
                        let gpio_port = GpioPort::from_base(port).expect("decoded GPIO port");
                        if set_mask & swd_1bit_mask(gpio_port) != 0
                            || reset_mask & swd_1bit_mask(gpio_port) != 0
                        {
                            return fail_hook(
                                uc,
                                format!("SWD BSRR modified on port {port:#x}: {val32:#x}"),
                            );
                        }
                        if port == GPIOC_BASE {
                            if set_mask & PC5_BIT != 0 {
                                return fail_hook(
                                    uc,
                                    format!(
                                        "PC5 (charge MOSFET) driven HIGH via GPIOC_BSRR: {val32:#x}"
                                    ),
                                );
                            }
                            let st = uc.get_data_mut();
                            if reset_mask & PC5_BIT != 0 {
                                if st.pc5_policy == Pc5Policy::FloatingInput {
                                    return fail_hook(
                                        uc,
                                        format!(
                                            "ADV2 PC5 reset via GPIOC_BSRR (must stay floating): {val32:#x}"
                                        ),
                                    );
                                }
                                st.pc5_reset_count += 1;
                            }
                            if reset_mask & HEADLIGHT_DIR_MASK == HEADLIGHT_DIR_MASK {
                                st.headlight_cleared = true;
                            }
                            if set_mask != 0 {
                                if set_mask != PC6_BIT && set_mask != PC7_BIT {
                                    return fail_hook(
                                        uc,
                                        format!("unexpected GPIOC_BSRR set mask: {set_mask:#x}"),
                                    );
                                }
                                if !st.headlight_cleared {
                                    return fail_hook(
                                        uc,
                                        format!(
                                            "headlight direction {set_mask:#x} enabled without clearing PC6|PC7 first"
                                        ),
                                    );
                                }
                                st.headlight_cleared = false;
                                st.headlight_enables += 1;
                            }
                        } else if port == GPIOA_BASE {
                            let st = uc.get_data_mut();
                            if set_mask & PA2_BIT != 0 {
                                if st.power_off_seen {
                                    return fail_hook(uc, "PA2 reasserted before reset".to_owned());
                                }
                                st.power_latched = true;
                                if pc_now < ROM + SHIM_SIZE as u64
                                    && st.ahb_synced_after_gpioa_enable
                                    && st.shim_pa2_moder_output
                                {
                                    st.shim_pa2_latched_after_ahb_sync = true;
                                }
                            }
                            if reset_mask & PA2_BIT != 0 {
                                st.power_off_seen = true;
                            }
                            if in_app && reset_mask & PA1_BIT != 0 {
                                st.app_led_on_writes += 1;
                            }
                        } else if port == GPIOD_BASE && !in_app && set_mask & PD4_BIT != 0 {
                            let pc_now = uc.reg_read(RegisterARM::PC).unwrap_or(0);
                            let st = uc.get_data_mut();
                            if let Some(prev_pc) = st.bl_ws2812_last_high_pc
                                && pc_now != prev_pc + 2
                            {
                                return fail_hook(
                                    uc,
                                    format!(
                                        "non-contiguous bootloader WS2812 BSRR write: prev={prev_pc:#x} now={pc_now:#x}"
                                    ),
                                );
                            }
                            st.bl_ws2812_last_high_pc = Some(pc_now);
                            st.bl_high_writes += 1;
                        } else if port == GPIOD_BASE && in_app && set_mask & PD4_BIT != 0 {
                            let pc_now = uc.reg_read(RegisterARM::PC).unwrap_or(0);
                            let st = uc.get_data_mut();
                            if let Some(prev_pc) = st.ws2812_last_high_pc
                                && pc_now != prev_pc + 2
                            {
                                return fail_hook(
                                    uc,
                                    format!(
                                        "non-contiguous WS2812 BSRR write inside HIGH pulse: prev={prev_pc:#x} now={pc_now:#x}"
                                    ),
                                );
                            }
                            st.ws2812_last_high_pc = Some(pc_now);
                            if st.rdr.is_some() || !st.rx.is_empty() || !st.tx.is_empty() {
                                st.ws2812_during_uart += 1;
                            }
                            st.high_writes += 1;
                            st.ws2812_writes += 1;
                        }
                    }
                    GPIO_BRR => {
                        let gpio_port = GpioPort::from_base(port).expect("decoded GPIO port");
                        if val32 & swd_1bit_mask(gpio_port) != 0 {
                            return fail_hook(
                                uc,
                                format!("SWD BRR modified on port {port:#x}: {val32:#x}"),
                            );
                        }
                        if port == GPIOC_BASE {
                            let st = uc.get_data_mut();
                            st.gpioc_brr_count += 1;
                            if val32 & PC5_BIT != 0 {
                                if st.pc5_policy == Pc5Policy::FloatingInput {
                                    return fail_hook(
                                        uc,
                                        format!(
                                            "ADV2 PC5 reset via GPIOC_BRR (must stay floating): {val32:#x}"
                                        ),
                                    );
                                }
                                st.pc5_reset_count += 1;
                            }
                            if val32 & HEADLIGHT_DIR_MASK == HEADLIGHT_DIR_MASK {
                                st.headlight_cleared = true;
                            }
                        } else if port == GPIOA_BASE {
                            let st = uc.get_data_mut();
                            if val32 & PA2_BIT != 0 {
                                st.power_off_seen = true;
                            }
                            if in_app && val32 & PA1_BIT != 0 {
                                st.app_led_on_writes += 1;
                            }
                        } else if port == GPIOD_BASE && !in_app && val32 & PD4_BIT != 0 {
                            let pc_now = uc.reg_read(RegisterARM::PC).unwrap_or(0);
                            let st = uc.get_data_mut();
                            if let Some(prev_pc) = st.bl_ws2812_last_high_pc.take()
                                && pc_now != prev_pc + 2
                            {
                                return fail_hook(
                                    uc,
                                    format!(
                                        "instructions hoisted between bootloader WS2812 BSRR and BRR: prev={prev_pc:#x} now={pc_now:#x}"
                                    ),
                                );
                            }
                            st.finish_bl_pulse();
                        } else if port == GPIOD_BASE && in_app && val32 & PD4_BIT != 0 {
                            let pc_now = uc.reg_read(RegisterARM::PC).unwrap_or(0);
                            let st = uc.get_data_mut();
                            if let Some(prev_pc) = st.ws2812_last_high_pc.take()
                                && pc_now != prev_pc + 2
                            {
                                return fail_hook(
                                    uc,
                                    format!(
                                        "instructions hoisted between WS2812 BSRR and BRR: prev={prev_pc:#x} now={pc_now:#x}"
                                    ),
                                );
                            }
                            st.ws2812_writes += 1;
                            st.finish_pulse();
                        }
                    }
                    GPIO_LCKR => {
                        uc.get_data_mut().lckr.get_mut(&addr).unwrap().push(val32);
                    }
                    _ => {}
                }
                return true;
            }

            // SRAM bounds & stack watermark measurement.
            if (RAM..RAM + 4_096).contains(&addr) {
                let st = uc.get_data_mut();
                if addr + size as u64 > RAM + SRAM_BYTES {
                    return fail_hook(
                        uc,
                        format!(
                            "SRAM overflow: addr={addr:#x} size={size} limit={:#x}",
                            RAM + SRAM_BYTES
                        ),
                    );
                }
                if in_app {
                        st.app_min_sp = st.app_min_sp.min(sp_now);
                    } else {
                        st.bootloader_min_sp = st.bootloader_min_sp.min(sp_now);
                        if addr < RAM + RAMCODE_MAX_BYTES && sp_now >= RAM + RAMCODE_MAX_BYTES {
                            st.ramcode_max_offset =
                                st.ramcode_max_offset.max(addr + size as u64 - RAM);
                        }
                    }
                if sp_now < RAM {
                    return fail_hook(uc, format!("stack underflow below SRAM: sp={sp_now:#x}"));
                }
                return true;
            }

            // RCC_CSR flag clear.
            if addr == RCC_CSR && (val32 & rcc::CSR_RMVF != 0) {
                uc.get_data_mut().csr_cleared = true;
                return true;
            }

            // IWDG peripheral.
            if addr == IWDG {
                let st = uc.get_data_mut();
                if !in_app && val32 == IWDG_KEY_START {
                    if st.allow_slot_b_standalone
                        && (APP_ROM..ROM + FLASH_SIZE as u64).contains(&pc_now)
                        && st.iwdg_initial_reload_seen
                        && !st.slot_b_iwdg_rearmed
                    {
                        // Slot A (`lcm-bootloader`) already armed IWDG before jumping to
                        // Slot B (`lcm-bl-updater`). Allow the updater to re-run the full
                        // start -> unlock -> PR/RLR -> SR -> reload sequence once on entry.
                        st.slot_b_iwdg_rearmed = true;
                        st.iwdg_unlocked = false;
                        st.iwdg_prescaler = None;
                        st.iwdg_reload = None;
                        st.iwdg_sr_cleared_seen = false;
                        st.iwdg_initial_reload_seen = false;
                    } else if st.iwdg_unlocked
                        || st.iwdg_prescaler.is_some()
                        || st.iwdg_reload.is_some()
                    {
                        return fail_hook(
                            uc,
                            "IWDG_KEY_START must run before unlocking/writing PR and RLR"
                                .to_owned(),
                        );
                    }
                    st.iwdg_enabled = true;
                    st.iwdg_ticks_remaining = IWDG_SIM_RELOAD_TICKS;
                } else if !in_app && val32 == IWDG_KEY_UNLOCK {
                    if !st.iwdg_enabled {
                        return fail_hook(
                            uc,
                            "IWDG_KEY_UNLOCK must follow IWDG_KEY_START".to_owned(),
                        );
                    }
                    st.iwdg_unlocked = true;
                } else if val32 == IWDG_KEY_RELOAD {
                    if !in_app
                        && st.iwdg_enabled
                        && st.iwdg_prescaler.is_some()
                    {
                        if st.iwdg_reload.is_none() || !st.iwdg_sr_cleared_seen {
                            return fail_hook(
                                uc,
                                "bootloader must write PR+RLR and wait for IWDG_SR clear before initial RELOAD"
                                    .to_owned(),
                            );
                        }
                        st.iwdg_initial_reload_seen = true;
                    }
                    if in_app && !st.power_off_seen && st.app_iwdg_pets > 0 {
                        st.periods_ms.push(IWDG_SIM_RELOAD_TICKS - st.iwdg_ticks_remaining);
                    }
                    st.iwdg_ticks_remaining = IWDG_SIM_RELOAD_TICKS;
                    if st.power_off_seen {
                        st.power_off_iwdg_pets += 1;
                        if st.off_ms >= OFF_OBSERVATION_MS {
                            st.stop_reason = Some(StopReason::PowerOff);
                            let _ = uc.emu_stop();
                        }
                    } else if in_app {
                        st.app_iwdg_pets += 1;
                    }
                } else {
                    return fail_hook(
                        uc,
                        format!("unexpected IWDG_KR write at pc={pc_now:#x}: {val32:#x}"),
                    );
                }
                return true;
            }
            if addr == IWDG + u64::from(iwdg::PR) {
                let st = uc.get_data_mut();
                if in_app || !st.iwdg_unlocked || st.iwdg_prescaler.is_some() {
                    return fail_hook(
                        uc,
                        format!("invalid IWDG_PR write at pc={pc_now:#x}: {val32:#x}"),
                    );
                }
                if val32 != iwdg::PR_DIV256 {
                    return fail_hook(uc, format!("unexpected IWDG_PR: {val32:#x}"));
                }
                st.iwdg_prescaler = Some(val32);
                st.iwdg_sr_cleared_seen = false;
                st.iwdg_sr_busy_reads = 2;
                return true;
            }
            if addr == IWDG + u64::from(iwdg::RLR) {
                let st = uc.get_data_mut();
                if in_app || !st.iwdg_unlocked || st.iwdg_prescaler.is_none() {
                    return fail_hook(
                        uc,
                        format!("invalid IWDG_RLR write at pc={pc_now:#x}: {val32:#x}"),
                    );
                }
                if val32 != 1335 {
                    return fail_hook(uc, format!("unexpected IWDG_RLR: {val32:#x}"));
                }
                st.iwdg_reload = Some(val32);
                st.iwdg_sr_cleared_seen = false;
                st.iwdg_sr_busy_reads = 2;
                return true;
            }

            // SCB_AIRCR soft reset.
            if addr == SCB_AIRCR {
                if (in_app || uc.get_data().allow_slot_b_standalone || uc.get_data().power_off_seen)
                    && val32 == SCB_AIRCR_SYSRESETREQ
                {
                    uc.get_data_mut().stop_reason = Some(StopReason::SysResetReq);
                    let _ = uc.emu_stop();
                    return true;
                }
                return fail_hook(
                    uc,
                    format!("unexpected SCB_AIRCR write at pc={pc_now:#x}: {val32:#x}"),
                );
            }

            // TIM1 peripheral (app only).
            if (TIM1..TIM1 + 0x400).contains(&addr) {
                if !in_app {
                    return fail_hook(
                        uc,
                        format!("unexpected TIM1 write before app: addr={addr:#x} val={val32:#x}"),
                    );
                }
                let st = uc.get_data_mut();
                match (addr - TIM1) as u32 {
                    tim1::PSC => st.tim1_psc = Some(val32),
                    tim1::ARR => st.tim1_arr = Some(val32),
                    tim1::CR1 if val32 & tim1::CR1_CEN != 0 => st.tim1_enabled = true,
                    tim1::CCR2 => st.tim1_ccr2_values.push(val32),
                    _ => {}
                }
                return true;
            }

            // ADC1 peripheral (app only).
            if (ADC1..ADC1 + 0x400).contains(&addr) {
                if !in_app {
                    return fail_hook(
                        uc,
                        format!("unexpected ADC1 write before app: addr={addr:#x} val={val32:#x}"),
                    );
                }
                let st = uc.get_data_mut();
                match (addr - ADC1) as u32 {
                    adc1::CFGR2 => {
                        if st.adc_cr & adc1::CR_ADEN != 0 {
                            return fail_hook(
                                uc,
                                format!("ADC_CFGR2 written while ADEN=1: {val32:#x}"),
                            );
                        }
                        st.adc_cfgr2 = val32;
                    }
                    adc1::CR => {
                        if val32 & adc1::CR_ADDIS != 0 {
                            st.adc_cr &= !adc1::CR_ADEN;
                        }
                        if val32 & adc1::CR_ADCAL != 0 {
                            if st.adc_cr & adc1::CR_ADEN != 0 {
                                return fail_hook(
                                    uc,
                                    "ADC_CR.ADCAL started while ADEN=1".to_owned(),
                                );
                            }
                            if st.adc_cfgr2 & adc1::CFGR2_CKMODE_MASK == 0 {
                                return fail_hook(
                                    uc,
                                    "ADC_CR.ADCAL started without synchronous CKMODE clock"
                                        .to_owned(),
                                );
                            }
                            st.adc_calibrated = true;
                        }
                        if val32 & adc1::CR_ADEN != 0 {
                            st.adc_enabled = true;
                            st.adc_cr |= adc1::CR_ADEN;
                        }
                        st.adc_cr &= !(adc1::CR_ADCAL | adc1::CR_ADSTART | adc1::CR_ADDIS);
                    }
                    adc1::CHSELR => st.adc_chselr = val32,
                    _ => {}
                }
                return true;
            }

            // Flash & EEPROM controller registers.
            if (FLASH_CTRL_BASE..FLASH_CTRL_END).contains(&(addr as u32)) {
                match (addr - FLASH) as u32 {
                    flash::ACR => {
                        if in_app {
                            return fail_hook(
                                uc,
                                format!("app must not write FLASH_ACR: {val32:#x}"),
                            );
                        }
                    }
                    flash::KEYR => {
                        let st = uc.get_data_mut();
                        if val32 == flash::KEY1 {
                            st.flash_key1_seen = true;
                        } else if val32 == flash::KEY2 {
                            if !st.flash_key1_seen {
                                return fail_hook(
                                    uc,
                                    "FLASH_KEY2 written before FLASH_KEY1".to_owned(),
                                );
                            }
                            st.flash_unlocked = true;
                            st.flash_cr = 0;
                            st.flash_key1_seen = false;
                        } else {
                            st.flash_key1_seen = false;
                        }
                    }
                    flash::SR => {
                        uc.get_data_mut().flash_sr &= !(val32 & flash::SR_CLEAR_ALL);
                    }
                    flash::AR => {
                        uc.get_data_mut().flash_ar = val32;
                    }
                    flash::ECR => {
                        if val32 & flash::ECR_BPG != 0 {
                            return fail_hook(
                                uc,
                                format!("unexpected FLASH_ECR.BPG main-flash byte write: {val32:#x}"),
                            );
                        }
                        if !in_app && val32 != 0 {
                            return fail_hook(
                                uc,
                                format!("unexpected FLASH_ECR write outside app: {val32:#x}"),
                            );
                        }
                        uc.get_data_mut().flash_ecr = val32;
                    }
                    flash::CR => {
                        if val32 & FLASH_CR_FORBIDDEN_MASK != 0 {
                            return fail_hook(
                                uc,
                                format!("forbidden FLASH_CR bits written: {val32:#x}"),
                            );
                        }
                        if in_app && (val32 & (flash::CR_PER | flash::CR_PG) != 0) {
                            return fail_hook(
                                uc,
                                format!("app must not set FLASH_CR PER/PG: {val32:#x}"),
                            );
                        }
                        if val32 & flash::CR_LOCK != 0 {
                            let st = uc.get_data_mut();
                            st.flash_key1_seen = false;
                            st.flash_unlocked = false;
                            st.flash_cr = flash::CR_LOCK;
                            return true;
                        }
                        uc.get_data_mut().flash_cr = val32 & !flash::CR_STRT;
                        if val32 == (flash::CR_PER | flash::CR_STRT) {
                            let (unlocked, allow, wrpr, dest, allowed_range) = {
                                let st = uc.get_data();
                                (
                                    st.flash_unlocked,
                                    st.allow_flash_writes,
                                    st.wrpr,
                                    u64::from(st.flash_ar),
                                    st.writable_flash_range.clone(),
                                )
                            };
                            if !unlocked {
                                return fail_hook(
                                    uc,
                                    "flash erase attempted while FLASH_CR.LOCK is set".to_owned(),
                                );
                            }
                            if !allow {
                                return fail_hook(
                                    uc,
                                    format!("unexpected flash erase when disallowed: {dest:#x}"),
                                );
                            }
                            if !(RAM..RAM + RAMCODE_MAX_BYTES).contains(&pc_now) {
                                return fail_hook(
                                    uc,
                                    format!("flash erase not executing from .ramcode: pc={pc_now:#x}"),
                                );
                            }
                            if dest & (PAGE_SIZE as u64 - 1) != 0
                                || !allowed_range.contains(&dest)
                                || !allowed_range.contains(&(dest + PAGE_SIZE as u64 - 1))
                            {
                                return fail_hook(
                                    uc,
                                    format!(
                                        "flash erase outside permitted range {allowed_range:#x?}: {dest:#x}"
                                    ),
                                );
                            }
                            if !wrpr_allows_page(wrpr, dest) {
                                return fail_hook(
                                    uc,
                                    format!("flash erase hit write-protected page: {dest:#x} (WRPR={wrpr:#x})"),
                                );
                            }
                            let failed_page = u8::try_from((dest - ROM) / PAGE_SIZE as u64)
                                .expect("main flash page index fits in u8");
                            if uc.get_data().always_fail_flash_page != Some(failed_page) {
                                uc.mem_write(dest, &[0xff; PAGE_SIZE])
                                    .expect("erase flash page");
                                if cfg.incomplete_erase_page == Some(failed_page) {
                                    uc.mem_write(dest + PAGE_SIZE as u64 - 1, &[0xfe])
                                        .expect("simulate incomplete erase");
                                }
                            }
                            let st = uc.get_data_mut();
                            if st.always_fail_flash_page == Some(failed_page) {
                                st.flash_sr |= flash::SR_ERR_MASK;
                            }
                            let replace_idx = st.erase_count;
                            st.erase_count += 1;
                            st.current_page_halfwords = 0;
                            if st.cut == Some(FlashCut::Erase { replace: replace_idx }) {
                                st.cut_hit = true;
                                st.stop_reason = Some(StopReason::PowerCut);
                                let _ = uc.emu_stop();
                            }
                        } else if val32 & flash::CR_STRT != 0 {
                            let (unlocked, ecr, dest) = {
                                let st = uc.get_data();
                                (st.flash_unlocked, st.flash_ecr, st.flash_ar)
                            };
                            if !in_app || !unlocked || (ecr & flash::ECR_EEPROM_ER == 0) {
                                return fail_hook(
                                    uc,
                                    format!(
                                        "invalid FLASH_CR.STRT without PER or EEPROM_ER: cr={val32:#x} ecr={ecr:#x}"
                                    ),
                                );
                            }
                            if !(EEPROM_START..EEPROM_END).contains(&dest) {
                                return fail_hook(
                                    uc,
                                    format!(
                                        "EEPROM erase outside {} B EEPROM: {dest:#x}",
                                        hk32f030m::EEPROM_SIZE
                                    ),
                                );
                            }
                            uc.mem_write(u64::from(dest), &[0xff])
                                .expect("erase EEPROM byte");
                            uc.get_data_mut().eeprom_erases += 1;
                            let offset = usize::try_from(dest - EEPROM_START).unwrap();
                            uc.get_data_mut().eeprom_edits.push((offset, 0xff));
                        }
                    }
                    _ => {}
                }
                return true;
            }

            // EEPROM region writes (`0x0C00_0000..0x0C00_01C0`).
            if (EEPROM..EEPROM + 4_096).contains(&addr) {
                let st = uc.get_data();
                if !in_app {
                    return fail_hook(
                        uc,
                        format!("forbidden EEPROM write outside app at {addr:#x} val={val32:#x}"),
                    );
                }
                if !(u64::from(EEPROM_START)..u64::from(EEPROM_END)).contains(&addr) {
                    return fail_hook(
                        uc,
                        format!(
                            "EEPROM write outside {} B region: {addr:#x}",
                            hk32f030m::EEPROM_SIZE
                        ),
                    );
                }
                if !st.flash_unlocked || (st.flash_ecr & flash::ECR_EEPROM_BPG == 0) || size != 1 {
                    return fail_hook(
                        uc,
                        format!(
                            "invalid EEPROM byte write at {addr:#x}: unlocked={} ecr={:#x} size={size}",
                            st.flash_unlocked, st.flash_ecr
                        ),
                    );
                }
                uc.get_data_mut().eeprom_writes += 1;
                let offset = usize::try_from(addr - EEPROM).unwrap();
                uc.get_data_mut().eeprom_edits.push((offset, val32.to_le_bytes()[0]));
                return true;
            }

            // Main flash writes (`0x0800_0000..0x0800_4000`).
            if (ROM..ROM + FLASH_SIZE as u64).contains(&addr) {
                if in_app {
                    return fail_hook(
                        uc,
                        format!("app forbidden main flash write at {addr:#x} val={val32:#x}"),
                    );
                }
                let (unlocked, allow, wrpr, cr, allowed_range) = {
                    let st = uc.get_data();
                    (
                        st.flash_unlocked,
                        st.allow_flash_writes,
                        st.wrpr,
                        st.flash_cr,
                        st.writable_flash_range.clone(),
                    )
                };
                if !unlocked {
                    return fail_hook(
                        uc,
                        format!("flash write while FLASH_CR.LOCK set: {addr:#x}"),
                    );
                }
                if !allow {
                    return fail_hook(
                        uc,
                        format!("unexpected flash write when disallowed: {addr:#x}"),
                    );
                }
                if !allowed_range.contains(&addr) || !allowed_range.contains(&(addr + 1)) {
                    return fail_hook(
                        uc,
                        format!(
                            "flash write outside permitted range {allowed_range:#x?}: {addr:#x}"
                        ),
                    );
                }
                if !wrpr_allows_page(wrpr, addr) {
                    return fail_hook(
                        uc,
                        format!("flash write hit write-protected page: {addr:#x} (WRPR={wrpr:#x})"),
                    );
                }
                if !(RAM..RAM + RAMCODE_MAX_BYTES).contains(&pc_now) {
                    return fail_hook(
                        uc,
                        format!("flash write not executing from .ramcode: pc={pc_now:#x}"),
                    );
                }
                if cr != flash::CR_PG {
                    return fail_hook(uc, format!("FLASH_CR.PG not set during write: cr={cr:#x}"));
                }
                if size != 2 {
                    return fail_hook(
                        uc,
                        format!("HK32 flash writes must be halfwords: size={size} at {addr:#x}"),
                    );
                }
                let st = uc.get_data_mut();
                st.halfword_writes += 1;
                st.current_page_halfwords += 1;
                let page = u8::try_from((addr - ROM) / PAGE_SIZE as u64)
                    .expect("main flash page index fits in u8");
                if st.always_fail_flash_page == Some(page) {
                    return true;
                }
                let replace_idx = st.erase_count.saturating_sub(1);
                if st.cut
                    == Some(FlashCut::Program {
                        replace: replace_idx,
                        halfwords: st.current_page_halfwords,
                    })
                {
                    st.cut_hit = true;
                    st.stop_reason = Some(StopReason::PowerCut);
                    let _ = uc.emu_stop();
                }
                return true;
            }

            // USART1 TX framing & responders.
            if addr == UART + u64::from(usart1::TDR) {
                let st = uc.get_data_mut();
                if st.power_off_seen {
                    return fail_hook(uc, "UART transmission after dropping PA2".to_owned());
                }
                if st.sim_ms < st.tx_ready_ms {
                    return fail_hook(uc, "UART write while TXE is clear".to_owned());
                }
                if !in_app && let Some(stall) = st.boot_tx_stall_ms.take() {
                    st.tx_ready_ms = st.sim_ms + stall;
                }
                st.tx.push(val32 as u8);
                if st.tx.len() < 2 || st.tx.len() != usize::from(st.tx[1]) + SHORT_FRAME_OVERHEAD {
                    return true;
                }
                let frame = std::mem::take(&mut st.tx);
                if vesc_packet(&frame[2..frame.len() - 3]) != frame {
                    return fail_hook(uc, format!("invalid VESC short frame on UART: {frame:02x?}"));
                }
                // These fixtures never request settings writes. Accept only exact
                // telemetry requests from the app, including during shutdown.
                if frame == lcm_core::UniversalRequest::Refloat.frame()
                    || frame == lcm_core::UNIVERSAL_LCM_POLL_FRAME
                    || frame == lcm_core::RGB_LCM_POLL_FRAME
                {
                    if !in_app {
                        return fail_hook(
                            uc,
                            format!("Refloat poll sent outside app: pc={pc_now:#x}"),
                        );
                    }
                    if let Some(prev) = st.last_poll_ms.replace(st.sim_ms) {
                        st.poll_periods_ms.push(st.sim_ms - prev);
                    }
                    if st.ride.is_some() {
                        st.trace.refloat.push(st.sim_ms);
                        st.trace.primary.push(st.sim_ms);
                    }
                    st.refloat_polls += 1;
                    let poll = st.refloat_polls;
                    if st.inject_enter_ota_at_poll == Some(st.refloat_polls) {
                        st.queue_rx_bytes(&ENTER_OTA_FRAME);
                    } else if !st
                        .ride
                        .is_some_and(|probe| probe.missing_primary_poll == Some(poll))
                    {
                        let riding = st.ride.is_some_and(|probe| {
                            !probe
                                .parked_polls
                                .is_some_and(|(first, after_last)| (first..after_last).contains(&poll))
                        });
                        if let Some(produce) = st.stream {
                            if poll == 1 && frame != lcm_core::RGB_LCM_POLL_FRAME {
                                return fail_hook(uc, "stream capability not advertised".to_owned());
                            }
                            if let Some(reply) = produce(st.sim_ms - st.trace.refloat[0]) {
                                st.queue_rx_bytes(&reply);
                            }
                        } else {
                            let reply = refloat_reply(st.decivolts, riding);
                            st.queue_rx_bytes(st.app_reply_prefix);
                            st.queue_rx_bytes(&reply);
                        }
                    }
                    if st.stop_after_refloat_polls == Some(st.refloat_polls) {
                        st.stop_reason = Some(StopReason::RefloatPollsReached);
                        let _ = uc.emu_stop();
                    }
                } else if frame.len() == REQUEST_LEN && frame[2..7] == FRAME_PREFIX {
                    if in_app {
                        return fail_hook(
                            uc,
                            format!("bootloader recovery frame sent from app: pc={pc_now:#x}"),
                        );
                    }
                    if frame[8] == DONE_PAGE_INDEX {
                        assert_eq!(frame.len(), CONFIRM_LEN);
                        let event = decode_request_payload(
                            &frame[2..2 + lcm_protocol::update::REQUEST_PAYLOAD_LEN],
                        )
                        .expect("valid bootloader confirm frame");
                        let Message::Confirm { version } = event else {
                            return fail_hook(uc, "expected bootloader CONFIRM event".to_owned());
                        };
                        st.confirms.push(version.get());
                        st.confirm_ms.push(st.sim_ms);
                    } else {
                        st.recovery_requests += 1;
                        st.recovery_pages.push(frame[8]);
                        let req: [u8; REQUEST_LEN] = frame.try_into().unwrap();
                        st.recovery_request_frames.push(req);
                        if let Some(ref sender) = st.sender {
                            let mut resp = [0u8; RESPONSE_LEN];
                            match sender.respond(&req, &mut resp) {
                                Ok(true) => {
                                    st.first_response.get_or_insert(resp);
                                    if let Some((offset, mask)) = st.corrupt_first_response.take() {
                                        resp[offset] ^= mask;
                                    }
                                    if req[8] == MANIFEST_PAGE_INDEX
                                        && let Some(invalid) = st.invalid_manifest_offer
                                    {
                                        let data_offset = RESPONSE_LEN - PAGE_SIZE - 3;
                                        match invalid {
                                            InvalidManifestOffer::CorruptMarker => {
                                                resp[data_offset] ^= 1;
                                            }
                                            InvalidManifestOffer::EvenEntry => {
                                                let entry = APP_BASE + 8;
                                                resp[data_offset + MANIFEST_ENTRY_PC_OFFSET
                                                    ..data_offset + MANIFEST_ENTRY_PC_OFFSET + 4]
                                                    .copy_from_slice(&entry.to_le_bytes());
                                            }
                                            InvalidManifestOffer::OutOfRangeEntry => {
                                                let entry = APP_BASE + APP_BODY_SIZE_U32 + 1;
                                                resp[data_offset + MANIFEST_ENTRY_PC_OFFSET
                                                    ..data_offset + MANIFEST_ENTRY_PC_OFFSET + 4]
                                                    .copy_from_slice(&entry.to_le_bytes());
                                            }
                                        }
                                        assert!(seal_short_frame(&mut resp));
                                    }
                                    if let Some(prefix) = st.first_response_line_error.take() {
                                        st.queue_rx_bytes(&resp[..prefix]);
                                        // Use a start-looking byte so the test also checks
                                        // that reading RDR to clear the error discards it.
                                        st.queue_rx_bytes(&[resp[0]]);
                                        st.rx_bytes_before_error = Some(prefix);
                                    }
                                    st.queue_rx_bytes(&resp);
                                }
                                Ok(false) => {}
                                Err(err) => {
                                    return fail_hook(
                                        uc,
                                        format!("Sender rejected request: {err}"),
                                    );
                                }
                            }
                        } else {
                            st.ignored_recovery_polls += 1;
                        }
                    }
                } else if frame == lcm_core::VALUES_SETUP_SELECTIVE_REQUEST_FRAME {
                    // Dedicated cmd 51 battery SoC query: respond with exact VESC battery_level (80%).
                    if in_app && st.ride.is_some() {
                        st.trace.primary.push(st.sim_ms);
                    }
                    if in_app && let Some(prev) = st.last_poll_ms.replace(st.sim_ms) {
                        st.poll_periods_ms.push(st.sim_ms - prev);
                    }
                    st.other_vesc_frames += 1;
                    let mut payload = [0u8; 20];
                    payload[0] = vesc_protocol::comm::COMM_GET_VALUES_SETUP_SELECTIVE;
                    payload[1..5]
                        .copy_from_slice(&lcm_core::VALUES_SETUP_SELECTIVE_MASK.to_be_bytes());
                    payload[15..17]
                        .copy_from_slice(&i16::try_from(st.decivolts).unwrap().to_be_bytes());
                    payload[17..19].copy_from_slice(&800i16.to_be_bytes());
                    let reply = vesc_packet(&payload);
                    st.queue_rx_bytes(st.app_reply_prefix);
                    st.queue_rx_bytes(&reply);
                } else if in_app && frame == lcm_core::imu::COMM_GET_IMU_DATA_FRAME {
                    if let Some(probe) = st.ride {
                        st.trace.imu.push(st.sim_ms);
                        if probe.imu_ms.is_some() && !(probe.drop_fourth && st.trace.imu.len() == 4) {
                            let mut payload = [0u8; 11];
                            payload[..3]
                                .copy_from_slice(&vesc_protocol::telemetry::IMU_ROLL_PITCH_REQUEST);
                            let roll = if probe.level_after_ms.is_some_and(|ms| st.sim_ms >= ms) {
                                0.0
                            } else if st.sim_ms % 800 < 400 { 0.2_f32 } else { -0.2 };
                            payload[3..7].copy_from_slice(&roll.to_be_bytes());
                            st.imu_in_flight = true;
                            st.queue_rx_bytes(&vesc_packet(&payload));
                        }
                    }
                    if let Some(prev) = st.last_poll_ms.replace(st.sim_ms) {
                        st.poll_periods_ms.push(st.sim_ms - prev);
                    }
                    st.other_vesc_frames += 1;
                } else {
                    return fail_hook(uc, format!("unexpected UART request: {frame:02x?}"));
                }
            }
            true
        },
    )
    .expect("add write hook");

    if cfg.stop_on_iwdg_expire {
        cpu.add_block_hook(ROM, ROM + FLASH_SIZE as u64 - 1, |uc, _addr, _size| {
            let st = uc.get_data_mut();
            if st.iwdg_enabled && st.wrpr_reads > 0 {
                if st.iwdg_ticks_remaining == 0 {
                    st.stop_reason = Some(StopReason::IwdgExpired);
                    let _ = uc.emu_stop();
                } else {
                    st.iwdg_ticks_remaining -= 1;
                }
            }
        })
        .expect("add IWDG expiration block hook");
    }

    // Unicorn calls a code hook once for each executed instruction. Install it only for
    // opt-in runs, and limit it to the app flash slot so bootloader instructions are excluded.
    if count_app_instructions {
        cpu.add_code_hook(APP_ROM, ROM + FLASH_SIZE as u64 - 1, |uc, _addr, _size| {
            if let Some(count) = uc.get_data_mut().app_instructions.as_mut() {
                *count += 1;
            }
        })
        .expect("add app instruction counter hook");
    }

    cpu.emu_start(u64::from(pc), 0, 0, cfg.max_insns)
        .expect("emulate Cortex-M0 firmware");

    let mut flash_out = [0u8; FLASH_SIZE];
    cpu.mem_read(ROM, &mut flash_out).expect("read final flash");
    let mut eeprom_out = [0u8; EEPROM_BYTES];
    cpu.mem_read(EEPROM, &mut eeprom_out)
        .expect("read final EEPROM");

    let st = cpu.get_data();
    assert!(
        st.violation.is_none(),
        "MMIO safety trap violation: {}",
        st.violation.as_deref().unwrap_or("")
    );

    // Independently read back the final registers after either exit path.
    if st.in_app || st.power_off_seen {
        let port_c = |offset: u32| {
            let mut bytes = [0; 4];
            cpu.mem_read(u64::from(GPIOC_BASE + offset), &mut bytes)
                .unwrap();
            u32::from_le_bytes(bytes)
        };
        let mode = (port_c(GPIO_MODER) >> 10) & 3;
        assert_eq!(port_c(GPIO_OTYPER) & PC5_BIT, 0);
        match st.pc5_policy {
            Pc5Policy::LowOutput => {
                assert_eq!(mode, 1);
                assert!(st.pc5_reset_count > 0);
            }
            Pc5Policy::FloatingInput => {
                assert_eq!(mode, 0);
                assert_eq!((port_c(GPIO_PUPDR) >> 10) & 3, 0);
                assert_eq!((port_c(GPIO_OSPEEDR) >> 10) & 3, 0);
                assert_eq!(st.pc5_reset_count, 0);
            }
        }
    }

    EmuResult {
        flash: flash_out,
        eeprom: eeprom_out,
        stop_reason: st.stop_reason,
        app_entered: st.in_app,
        app_instructions: st.app_instructions,
        bootloader_stack_bytes: u64::from(INITIAL_MSP) - st.bootloader_min_sp,
        app_stack_bytes: u64::from(INITIAL_MSP) - st.app_min_sp,
        ramcode_bytes: st.ramcode_max_offset,
        csr_cleared: st.csr_cleared,
        iwdg_enabled: st.iwdg_enabled,
        iwdg_prescaler: st.iwdg_prescaler,
        iwdg_reload: st.iwdg_reload,
        iwdg_sr_cleared_seen: st.iwdg_sr_cleared_seen,
        iwdg_initial_reload_seen: st.iwdg_initial_reload_seen,
        app_iwdg_pets: st.app_iwdg_pets,
        trace: st.trace.clone(),
        periods_ms: st.periods_ms.clone(),
        poll_periods_ms: st.poll_periods_ms.clone(),
        power_off_iwdg_pets: st.power_off_iwdg_pets,
        off_ms: st.off_ms,
        power_latched: st.power_latched,
        power_off_seen: st.power_off_seen,
        gpioa_locked: st.locked_ports.get(&GPIOA_BASE).copied().unwrap_or(false),
        gpiob_locked: st.locked_ports.get(&GPIOB_BASE).copied().unwrap_or(false),
        pc5_reset_count: st.pc5_reset_count,
        gpioc_brr_count: st.gpioc_brr_count,
        tim1_enabled: st.tim1_enabled,
        tim1_psc: st.tim1_psc,
        tim1_arr: st.tim1_arr,
        tim1_ccr2_values: st.tim1_ccr2_values.clone(),
        headlight_enables: st.headlight_enables,
        ws2812_writes: st.ws2812_writes,
        ws2812_during_uart: st.ws2812_during_uart,
        grb: st.grb.clone(),
        bl_grb: st.bl_grb.clone(),
        shim_pa2_latched_after_ahb_sync: st.shim_pa2_latched_after_ahb_sync,
        app_led_on_writes: st.app_led_on_writes,
        adc_reads: st.adc_reads,
        eeprom_reads: st.eeprom_reads,
        eeprom_erases: st.eeprom_erases,
        eeprom_writes: st.eeprom_writes,
        eeprom_edits: st.eeprom_edits.clone(),
        flash_unlocked: st.flash_unlocked,
        flash_ecr: st.flash_ecr,
        wrpr_reads: st.wrpr_reads,
        erase_count: st.erase_count,
        halfword_writes: st.halfword_writes,
        recovery_requests: st.recovery_requests,
        recovery_pages: st.recovery_pages.clone(),
        recovery_request_frames: st.recovery_request_frames.clone(),
        first_response: st.first_response,
        ignored_recovery_polls: st.ignored_recovery_polls,
        confirms: st.confirms.clone(),
        confirm_ms: st.confirm_ms.clone(),
        refloat_polls: st.refloat_polls,
        other_vesc_frames: st.other_vesc_frames,
        cut_hit: st.cut_hit,
        rcc_apb2enr: st.rcc_apb2enr,
        boot_rcc_ahbenr: st.boot_rcc_ahbenr,
        boot_rcc_apb2enr: st.boot_rcc_apb2enr,
        boot_gpio_config: st.boot_gpio_config.clone(),
    }
}

pub fn assert_app_running_cleanly(res: &EmuResult) {
    assert_eq!(res.stop_reason, Some(StopReason::RefloatPollsReached));
    assert!(res.app_entered, "bootloader did not jump into app");
    assert!(
        res.csr_cleared,
        "bootloader did not clear RCC_CSR reset flags"
    );
    assert!(res.power_latched, "bootloader did not latch PA2 HIGH");
    assert!(!res.power_off_seen, "unexpected power-off during app run");
    assert!(res.gpioa_locked, "GPIOA_LCKR lock not verified");
    assert!(res.gpiob_locked, "GPIOB_LCKR lock not verified");
    assert!(res.iwdg_enabled, "IWDG was not armed before app jump");
    assert_eq!(res.iwdg_prescaler, Some(iwdg::PR_DIV256));
    assert_eq!(res.iwdg_reload, Some(1335));
    assert!(res.iwdg_sr_cleared_seen);
    assert!(res.iwdg_initial_reload_seen);
    assert!(
        res.app_iwdg_pets >= 4,
        "app must pet IWDG each loop tick (got {})",
        res.app_iwdg_pets
    );
    assert!(
        res.rcc_apb2enr & rcc::APB2ENR_TIM1 == rcc::APB2ENR_TIM1,
        "app must enable TIM1 clock in RCC_APB2ENR"
    );
    assert!(
        res.rcc_apb2enr & rcc::APB2ENR_ADC1 == rcc::APB2ENR_ADC1,
        "app must enable ADC1 clock in RCC_APB2ENR"
    );
    assert!(res.adc_reads > 0, "app must sample ADC1");
    assert!(res.tim1_enabled, "app did not enable TIM1");
    assert_eq!(res.tim1_psc, Some(tim1::PSC_DIV_32));
    assert_eq!(res.tim1_arr, Some(1023));
    assert!(
        res.tim1_ccr2_values.iter().any(|&ccr2| ccr2 < 1024),
        "app did not drive active headlight PWM via TIM1_CCR2: {:?}",
        res.tim1_ccr2_values
    );
    assert!(
        res.headlight_enables > 0,
        "app did not enable forward/reverse headlight direction"
    );
    assert!(
        res.ws2812_writes > 0,
        "app did not bitbang WS2812 status bar on PD4"
    );
    assert_eq!(
        res.ws2812_during_uart, 0,
        "WS2812 bitbang must never overlap active UART TX/RX"
    );
    assert!(
        res.app_led_on_writes > 0,
        "app did not drive status LED PA1"
    );
    assert!(
        res.eeprom_reads > 0,
        "app did not read stored preferences from EEPROM"
    );
    assert!(res.refloat_polls >= 7);
    assert!(!res.flash_unlocked);
    assert_eq!(res.flash_ecr, 0);
    assert!(
        res.other_vesc_frames >= 1,
        "app did not emit IMU/VESC telemetry frame"
    );
    assert!(
        res.ramcode_bytes + res.bootloader_stack_bytes <= SRAM_BYTES - RAMCODE_MAX_BYTES,
        "bootloader RAM (.ramcode {} B + stack {} B) left insufficient margin in {SRAM_BYTES} B SRAM",
        res.ramcode_bytes,
        res.bootloader_stack_bytes
    );
    assert!(
        res.app_stack_bytes <= SRAM_BYTES - RAMCODE_MAX_BYTES,
        "app peak stack {} B left insufficient margin in {SRAM_BYTES} B SRAM",
        res.app_stack_bytes
    );
}

// ============================================================================
// Existing Fast Host Protocol Tests
// ============================================================================

#[test]
fn linked_app_keeps_a_complete_record_at_each_eeprom_byte_boundary() {
    use lcm_core::prefs::{PREFS_BYTES, Preferences};

    let bins = build_firmware();
    let image = package_app(ImageVersion::try_new(1).unwrap(), &bins.app).unwrap();
    let flash = build_flash_image(&bins.shim, &bins.bootloader, &image);
    let old = Preferences::defaults().encode();
    let mut changed = Preferences::defaults();
    changed.apply_lights_enabled(false);
    let new = changed.encode();

    // A valid primary selects the backup first. Corrupting the primary reverses the order.
    for first in [64, 0] {
        let mut eeprom = [0xff; EEPROM_BYTES];
        for base in [0, 64] {
            eeprom[base..base + PREFS_BYTES].copy_from_slice(&old);
        }
        if first == 0 {
            eeprom[3] ^= 1;
        }
        let result = run_unicorn(
            &flash,
            EmuConfig {
                app_clicks: &[3],
                stop_after_refloat_polls: Some(38),
                max_insns: 150_000_000,
                eeprom,
                ..EmuConfig::cold_boot()
            },
        );
        assert_app_running_cleanly(&result);
        assert_eq!(result.eeprom_edits.first(), Some(&(first, 0xff)));
        for (offset, value) in result.eeprom_edits {
            eeprom[offset] = value;
            // Replay actual erase/program results. While either body changes, its
            // marker must be invalid and the other copy must remain recoverable.
            let base = if offset < 64 { 0 } else { 64 };
            if offset != base {
                assert_ne!(eeprom[base], old[0]);
            }
            let primary = &eeprom[..PREFS_BYTES];
            let backup = &eeprom[64..64 + PREFS_BYTES];
            assert!(primary == old || primary == new || backup == old || backup == new);
        }
        assert_eq!(eeprom, result.eeprom);
        for base in [0, 64] {
            assert_eq!(eeprom[base..base + PREFS_BYTES], new);
        }
        println!("EEPROM first={first}, stack={} B", result.app_stack_bytes);
    }
}
