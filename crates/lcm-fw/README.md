# HK32F030MF4P6 firmware

`cargo vesc lcm build` builds the LCM bootloader and application images, checks their flash and RAM sections, audits them, and creates update and factory images. The [Update Bridge](../lcm-bridge) runs on the ESC.

| Region | Start | Bytes | Contents |
| --- | --- | ---: | --- |
| Bootloader | `0x0800_0000` | 2,560 | Startup, image checks and recovery |
| App body | `0x0800_0A00` | 13,696 | Vectors, marker and executable code |
| App manifest | `0x0800_3F80` | 128 | Version, length and integrity checks |

## Boot and recovery

The [bootloader](src/bin/lcm-bootloader.rs) initializes the clocks, pins, millisecond tick and UART. On a normal start it checks the app, locks the GPIO configuration, starts the watchdog and jumps to the app. A watchdog or software reset gives the Update Bridge a short opportunity to serve a replacement.

Hold the button for four seconds at startup to open the longer recovery window. An invalid app also opens that window. The bootloader requests the manifest first. Once it accepts that manifest it invalidates the one in flash, writes the 107 body pages, checks the vectors and body checksum, then writes the new manifest. It sends the installed version back over UART.

If recovery times out before the bootloader invalidates a valid app, the existing app can still boot. With no valid app, the bootloader releases the power latch. The next startup retries recovery. The standard build requires writable app pages. The `bench-ota` build skips the protection check in software and allows recovery requests without fresh parked telemetry unless the last known state was unsafe.

## App

The [board adapter](src/app_board.rs) claims `BootPeripherals` for the tick and UART, starts headlight PWM and runs the [app](src/app/mod.rs). The `Platform` trait lets the terminal simulator run the same controller. The app returns an `AppAction` on each step to continue, enter recovery or shut down.

With idle timeout enabled and continuous parked telemetry, the idle timer enters Parked after about four seconds, Dozing after about two minutes and a shutdown warning after about ten minutes. The warning lasts about a second. See [power.rs](src/power.rs) for the tick thresholds and guards.

## HK32F030MF4P6 pinout (TSSOP-20)

| Pin | Function | Mode / safety constraint |
| --- | --- | --- |
| `PA1` | Status LED | Push-pull output, active-low |
| `PA2` | Power latch | Push-pull output, active-high |
| `PA3` | Buzzer | Push-pull output, active-high |
| `PB4` | Headlight / taillight PWM | `TIM1_CH2N` `AF3`, 100 Hz inverted |
| `PB5` | `SWCLK` | Strictly preserved (compile-time checked) |
| `PC3` | Power button | Input with internal pull-up, active-low |
| `PC4` | `ADC1` input | Analog `AF7` |
| `PC5` | Charge control | ADV2 leaves this pin floating. PintV holds it LOW. |
| `PC6` | Reverse headlight direction | Push-pull output, LOW at boot |
| `PC7` | Forward headlight direction | Push-pull output, LOW at boot |
| `PD1` | `USART1` TX | `AF1` push-pull, 115200 8N1 |
| `PD2` | `ADC1` input | Analog `AF7` |
| `PD3` | `ADC1` input | Analog `AF7` |
| `PD4` | 10-LED WS2812 status bar | Push-pull output (medium speed), GRB order |
| `PD5` | `SWDIO` | Strictly preserved (compile-time checked) |
| `PD6` | `USART1` RX | `AF1` open-drain, 115200 8N1 |

The [ADV2 schematic](https://github.com/techfoundrynz/floatwheel/blob/9888c74205ff950d33b591bc81daededbddb17f5/ADV2/Docs/ADV2_LCM_ESC_Core.PDF) shows `PC5` and `PD2` sharing `CHG_IN`. We have not verified continuity on a physical board. The bootloader sets the pin mode, so an app update alone cannot change it.

## Run the checks

```sh
cargo test --locked --workspace --all-targets
cargo test --locked -p lcm-fw --features emulator --test firmware_emulator
cargo vesc lcm build
cargo vesc lcm size
cargo run --locked -p lcm-fw --example lcm-sim -- --board adv2 --interactive
```

The Unicorn tests execute the linked Cortex-M0 firmware, including recovery after interrupted page writes. The size probe measures a subset of the software for six board profiles. Only `cargo vesc lcm build` produces the installable images.
