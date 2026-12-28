# Ferrous Wheel

## Stop: first install requires an ST-Link

> [!CAUTION]
> **If your LCM runs stock or community firmware, you must open the board and
> install the Ferrous Wheel bootloader with an ST-Link over SWD.** You cannot
> install it through VESC Tool or Bluetooth. A one-off bench migration is not
> a supported install path.
>
> - **A failed flash can leave the board unable to power on.** Use an isolated
>   bench spare, not a rideable board.
> - **Back up, verify, and confirm restore before erasing.** Save a backup of
>   your original firmware (main flash only) and its SHA-256 separately outside
>   the checkout, and verify the backup first. Stop if you cannot read the chip
>   or do not have a working restore path. If a write fails, keep power
>   connected, keep the original backup, and back up and verify the partial
>   write before retrying or restoring.
> - **The VESC Tool `.vescpkg` runs on the ESC and replaces your riding
>   package.** Do not ride with the diagnostic bridge installed.
> - **Normal `.lcm` and BLE updates update app slots only.** They require an
>   installed, OTA-capable bootloader with
>   [updates enabled](crates/lcm-flash/README.md#direct-uart-and-ble-ota).
>   ST-Link is the supported route for installing or changing the bootloader.
>
> Read the [pev.dev LCM guide](https://pev.dev/t/floatwheel-lcm-adv-gtv-xrv-pintv/1024)
> and watch the [ST-Link wiring walkthrough](https://www.youtube.com/watch?v=HjifFrMBG-E&t=411s)
> before opening the board. Those guides cover community firmware. Follow the
> [Ferrous Wheel flashing instructions](crates/lcm-flash/README.md#st-link-over-swd)
> for backup, verification, restore, and ST-Link flashing steps.

Unofficial Rust firmware and development tools for the Floatwheel LCM.
The LCM holds power on, handles the power button, polls the motor controller
for Refloat telemetry, and decides when a shutdown request can proceed.
It also drives the buzzer, status bar, and headlights. A dual-slot loader
keeps a fallback application available during updates.

## Try it without a board

Enter the [devenv](https://devenv.sh/) shell and run the ADV2 demo.

```sh
devenv shell
cargo run --locked -p lcm-fw --example lcm-sim -- --board adv2 --demo
```

Use `--interactive` in place of `--demo` to feed the simulator your own
telemetry. The simulator runs the display logic on your computer. To run
the compiled Cortex-M0 images against emulated peripherals, use the
Unicorn test below.

## Build and test

Run these commands from the repository root inside the same shell.
The first build fetches the shared Rust SDK and protocol crates from a
pinned revision of [vesc-rust](https://github.com/mjc/vesc-rust).
The shell builds only the Rust `cargo-vescpkg` CLI from that source. It needs
no sibling checkout, Qt, or VESC Tool. Run `cargo vescpkg doctor` to check
the ARM toolchain without connecting a controller.

| Goal | Command |
| --- | --- |
| Build and audit the ADV2 loader and both slots | `cargo xtask lcm-build --board adv2 --out-dir target/adv2` |
| Build and audit the PintV and ADV2 bench profiles | `cargo xtask lcm` |
| Run the host tests | `cargo test --locked --workspace` |
| Exercise the firmware in Unicorn | `cargo test --locked -p lcm-fw --features emulator --test emulator` |
| Compare size probes for six board profiles | `cargo xtask lcm-size` |
| See the flasher commands | `cargo run --locked -p lcm-flash -- --help` |

## VESC bridge

The [bridge](crates/lcm-bridge/src/lib.rs) runs on the motor controller.
On ADV200 it uses the external UART to talk to the LCM and leaves the
internal BLE UART available to the host. To build the bridge ELF, run

```sh
cargo build --locked --release -p lcm-bridge --target thumbv7em-none-eabihf
```

To produce a `.vescpkg` archive, run the Rust CLI included in the shell
from this workspace.

```sh
cargo vescpkg build -p lcm-bridge
```

Building the package leaves the controller untouched. Installing a native
package replaces the one running on the controller.

### Update the LCM in VESC Tool

On an isolated bench, build both applications for the same board. Export
one `.lcm` file using that board’s private factory bundle and a newer
version number. This example uses version 7 and the ADV2 bench profile.

```sh
cargo xtask lcm-build --board adv2 --bench-ota --out-dir target/adv2
cargo run --locked -p lcm-flash -- ota export "$FACTORY" 7 \
  target/adv2/lcm-a.bin target/adv2/lcm-b.bin target/adv2-v7.lcm
```

With the bridge installed, open **Ferrous Wheel** and choose the exported
file. It contains the two app slots and excludes the loader and factory key.
Use only trusted files for your board. The tab checks the layout and CRCs.
It cannot verify the signer or identify your board model.

Select **Install…** and confirm the version. The tab requests a restart on
bench firmware. For manual maintenance, hold the power button at startup
until the LED turns solid green, then release it. The loader picks the
destination. Keep power connected through the write and the app check.

**Run check** watches for fresh app polls for four seconds. It also runs
after the loader confirms a write. A fallback app can still send polls,
so the last confirmed write alone cannot tell you which slot is running.
**Next boot** writes a one-boot preference to the last 8 bytes of the
HK32 data EEPROM (`0x0C00_01B8..0x0C00_01C0`). It requires both the
updated `lcm-loader` (flashed via ST-Link) and the updated `lcm-bridge`
`.vescpkg` on the controller. Older loaders or bridges report that an
update is needed. The choice is confirmed only after loader readback,
consumed on that single boot, and overridden by OTA updates, watchdog
fallback, or manual button fallback.

To test the tab without hardware, use Qt Quick Test with the VESC mocks
in this repository. With `qmltestrunner` on your path, run

```sh
q=crates/lcm-bridge/tests/qml
QT_QPA_PLATFORM=offscreen qmltestrunner -input "$q" -import "$q"
```

## Hardware status

Use an isolated bench setup for firmware testing. Read the
[firmware guide](crates/lcm-fw/README.md) and
[flasher guide](crates/lcm-flash/README.md) before connecting hardware.
Keep factory images, backups, and device keys outside the checkout.

Charging detection and reporting are planned. The current firmware keeps
`PC5` low. The [ADV2 BMS](https://github.com/techfoundrynz/floatwheel/blob/9888c74205ff950d33b591bc81daededbddb17f5/ADV2/BMS/Source/App/power_app.c#L125-L186)
controls the charge path. The [stock ADV2 LCM code](https://github.com/techfoundrynz/floatwheel/blob/9888c74205ff950d33b591bc81daededbddb17f5/ADV2/LCM/Code/App/task.c#L1435-L1467)
reads charge status. A successful build or emulator run cannot verify
the wiring or power behavior of a particular board.
