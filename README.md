# Ferrous Wheel

## First install requires an ST-Link

> [!CAUTION]
> **If your LCM runs stock or community firmware, you must open the board and
> install the Ferrous Wheel bootloader with an ST-Link over SWD.** You cannot
> install it through VESC Tool or Bluetooth.
>
> - **A failed flash can leave the board unable to power on.** Test on a spare
>   LCM on an isolated bench. Before erasing anything, back up the original
>   firmware, verify the backup and make sure you can restore it.
> - **Do not ride with the diagnostic bridge installed.** The `.vescpkg`
>   replaces the riding package on the motor controller.
> - **Bluetooth updates only change the LCM app.** They require a Ferrous Wheel
>   bootloader with [updates enabled](crates/lcm-flash/README.md#direct-uart-and-ble-ota).
>   Use an ST-Link to install or replace the bootloader.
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
bench firmware, then waits for fresh app traffic before requesting another
restart if staging outlasted the loader’s short boot window. For manual
maintenance, hold the power button at startup until the LED turns solid green,
then release it. The loader picks the destination. Keep power connected through
the write and the app check. If contact drops after arming, reconnecting lets
you reconcile a confirmed write or **Watch update** / **Clear bridge** on an
active transfer.

The tab passively tracks fresh app polls as **LCM connected** with a frame
count since opening (or since the last confirmed write). A fallback app can
still send polls, so the last confirmed write alone cannot tell you which slot
is running. Updated apps also answer a read-only identity query
(`Running vN · Slot A/B`) from their own verified flash manifest without
updating the loader. Legacy and stock firmware ignore the query and stay
unknown.
**Next boot** switches between two valid slots on `bench-ota` apps without
upgrading `lcm-loader` or writing flash or EEPROM. After you confirm, the
bridge asks the running app at its next poll. The app verifies both slots
and their wrapping version order: switching to the newest slot issues a
normal reset (`SYSRESETREQ`), and switching to the older slot stops petting
the already-armed watchdog (with a 5 s bounded wait so it recovers cleanly
if the watchdog is not armed). The tab confirms the switch only after a
fresh identity reply matches the target slot. Production apps ignore the
switch frame. If an older slot runs an app without switch support, use
**Restart to newest** or power-cycle the board to return to the newest slot.

#### Screenshots

Captured on iOS VESC Tool connected to a live ADV200 on the stacked
slot-switching branch. PR #1 keeps **Next boot** preview-only.

| Running v8 · Slot B | Confirm switch to Slot A | Running v7 · Slot A |
| :---: | :---: | :---: |
| <img src="docs/images/ios-running-slot-b.png" width="240" alt="iOS VESC Tool showing LCM connected, 6 frames, and Running v8 · Slot B with Slot B highlighted"> | <img src="docs/images/ios-switch-confirm.png" width="240" alt="iOS VESC Tool showing Slot A selected with Cancel and Switch buttons"> | <img src="docs/images/ios-running-slot-a.png" width="240" alt="iOS VESC Tool showing Running v7 · Slot A with Slot A highlighted and Slot A running"> |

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

Before writing or packaging, `lcm-flash` runs a static ARMv6-M (Thumb-1)
binary audit to block images that touch Option Bytes (`FLASH_OPTKEYR`,
`IOMUX`, or `FLASH_CR` option bits) or misconfigure protected pins: standalone
and loader images cannot reconfigure SWD debug pins (`PD5`/`PB5` or
`PA13`/`PA14`), and dual-slot apps cannot reconfigure GPIO registers, write
to Flash, Option Bytes, RCC, `SYSCFG`, or `GPIOC` outputs (including the `PC5`
charge path). See the [flasher guide](crates/lcm-flash/README.md) for exact
checks and `lcm-flash audit`.

Charging detection and reporting are planned. The current firmware keeps
`PC5` low. The [ADV2 BMS](https://github.com/techfoundrynz/floatwheel/blob/9888c74205ff950d33b591bc81daededbddb17f5/ADV2/BMS/Source/App/power_app.c#L125-L186)
controls the charge path. The [stock ADV2 LCM code](https://github.com/techfoundrynz/floatwheel/blob/9888c74205ff950d33b591bc81daededbddb17f5/ADV2/LCM/Code/App/task.c#L1435-L1467)
reads charge status. A successful build or emulator run cannot verify
the wiring or power behavior of a particular board.
