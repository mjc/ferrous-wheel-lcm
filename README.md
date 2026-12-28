# Ferrous Wheel

Unofficial Rust firmware and tools for the Floatwheel LCM. It handles power
latching, the power button, Refloat telemetry polling, shutdown checks, the
buzzer, status LEDs, and headlights, with a dual-slot loader so a bad app update
falls back to the previous one.

> [!CAUTION]
> **First install requires an ST-Link over SWD.** Bluetooth and VESC Tool
> cannot replace stock or community bootloaders. Back up the original flash
> first and verify you can restore it — a bad flash can stop the board from
> powering on.
>
> Guides: [pev.dev LCM thread](https://pev.dev/t/floatwheel-lcm-adv-gtv-xrv-pintv/1024),
> [ST-Link wiring video](https://www.youtube.com/watch?v=HjifFrMBG-E&t=411s),
> and [Ferrous Wheel SWD steps](crates/lcm-flash/README.md#st-link-over-swd).
>
> **Do not ride with the diagnostic bridge installed.** Its `.vescpkg` replaces
> the riding package on the motor controller.

## Try the simulator

```sh
devenv shell
cargo run --locked -p lcm-fw --example lcm-sim -- --board adv2 --demo
```

Swap `--demo` for `--interactive` to send your own telemetry.

## Build and test

Run from the repo root inside `devenv shell`. The shell uses `vesc-rust` for
shared crates and `cargo-vescpkg`; no Qt or VESC Tool is needed for Rust builds.

| Task | Command |
| --- | --- |
| Build and audit ADV2 loader + both slots | `cargo xtask lcm-build --board adv2 --out-dir target/adv2` |
| Build and audit PintV + ADV2 bench profiles | `cargo xtask lcm` |
| Run host tests | `cargo test --locked --workspace` |
| Run firmware in Unicorn | `cargo test --locked -p lcm-fw --features emulator --test emulator` |
| Compare sizes across six boards | `cargo xtask lcm-size` |
| Check ARM toolchain | `cargo vescpkg doctor` |
| Flasher help | `cargo run --locked -p lcm-flash -- --help` |

## VESC bridge and VESC Tool tab

The [bridge](crates/lcm-bridge/src/lib.rs) runs on the motor controller and
forwards LCM traffic over its external UART, leaving BLE free.

```sh
cargo build --locked --release -p lcm-bridge --target thumbv7em-none-eabihf
cargo vescpkg build -p lcm-bridge
```

Building does not touch the controller. Installing the `.vescpkg` replaces
whatever package is running on it.

### Updating over Bluetooth

Bluetooth updates only replace app slots and require a Ferrous Wheel bootloader
with [updates enabled](crates/lcm-flash/README.md#direct-uart-and-ble-ota).

Export one `.lcm` containing both audited app slots (no loader or key):

```sh
cargo xtask lcm-build --board adv2 --bench-ota --out-dir target/adv2
cargo run --locked -p lcm-flash -- ota export "$FACTORY" 9 \
  target/adv2/lcm-a.bin target/adv2/lcm-b.bin target/adv2-v9.lcm
```

Open **Ferrous Wheel** in VESC Tool, pick the `.lcm`, and tap **Install**. The
tab checks layout and CRCs (not signatures or board model), stages all 32 pages
into the inactive slot when the running slot is known, and reboots once into the
loader. On legacy apps it probes the loader first. For manual maintenance, hold
the power button at startup until the LED turns solid green, then release. Keep
power on through the write.

- **Status:** shows **LCM connected**, a frame count since opening (or since the
  last write), and `Running vN · Slot A/B` on apps that answer identity queries.
  If a transfer was interrupted after arming, **Watch update** and
  **Clear bridge** let you finish or reset it.
- **Next boot (`bench-ota` only):** switches between two valid slots without
  touching the loader or EEPROM. Newest uses `SYSRESETREQ`; older stops petting
  `IWDG` (with a 5 s fallback if unarmed). Power-cycling always boots the newest
  slot. Older apps without switch support show **Restart to newest**.

| Slot B v8 running | Confirm switch | Slot A v7 running | v9 uploaded from iOS |
| :---: | :---: | :---: | :---: |
| <img src="docs/images/ios-running-slot-b.png" width="180" alt="LCM connected, Running v8 · Slot B"> | <img src="docs/images/ios-switch-confirm.png" width="180" alt="Slot A selected with Cancel and Switch"> | <img src="docs/images/ios-running-slot-a.png" width="180" alt="Running v7 · Slot A"> | <img src="docs/images/ios-written-v9.png" width="180" alt="adv2-v9.lcm written to Slot A · v9"> |

Run the QML tests with `qmltestrunner` on your `PATH`:

```sh
q=crates/lcm-bridge/tests/qml
QT_QPA_PLATFORM=offscreen qmltestrunner -input "$q" -import "$q"
```

## Safety checks and hardware status

Before writing or packaging, `lcm-flash` runs a static Thumb-1 audit blocking
Option Byte changes, SWD pin reconfiguration (`PD5`/`PB5`, `PA13`/`PA14`), and
(for apps) GPIO/Flash/RCC/`SYSCFG` writes including `PC5`. See the
[flasher guide](crates/lcm-flash/README.md) and
[firmware guide](crates/lcm-fw/README.md). Keep backups, factory images, and
keys outside the repo.

Charging detection is not implemented yet; `PC5` stays low. On ADV2, the
[BMS](https://github.com/techfoundrynz/floatwheel/blob/9888c74205ff950d33b591bc81daededbddb17f5/ADV2/BMS/Source/App/power_app.c#L125-L186)
controls the charge path and the
[stock LCM](https://github.com/techfoundrynz/floatwheel/blob/9888c74205ff950d33b591bc81daededbddb17f5/ADV2/LCM/Code/App/task.c#L1435-L1467)
reads charge status.
