# Ferrous Wheel

Ferrous Wheel is **experimental firmware** for the PintV Light Control
Module (LCM). Install the OTA-enabled build once with an ST-Link, then
update Ferrous Wheel from your phone over Bluetooth without opening the
board again. If a new version hangs, you can start the old version of
Ferrous Wheel with the power button.

> [!CAUTION]
> **ADV2 support is unverified.** The instructions below are for PintV.
>
> **The first install requires an ST-Link.** Back up your original LCM
> firmware first. A failed flash can prevent the board from turning on.
>
> The update bridge replaces [Refloat](https://github.com/lukash/refloat) on
> the motor controller. **Remember to reinstall Refloat before riding.**

## How over-the-air updates work

An over-the-air (OTA) update installs new Ferrous Wheel LCM firmware in one
of two slots. The bootloader stays in place. Third-party LCM firmware only
works with this updater if it supports Ferrous Wheel’s OTA protocol and
`.lcm` file format.

Your phone sends the new firmware to the bridge on the motor controller.
The bridge checks the full image before the LCM starts writing. From there,
the update can finish even if Bluetooth drops.

If the old version is running in **Slot B**, the bootloader writes the new
version to **Slot A**. It reads back each page and checks the complete image
before marking it bootable. If the write stops halfway through, the old
version is still in Slot B.

If the new firmware hangs long enough for the watchdog to expire, the LCM
boots the old version once. You can also [switch back manually](#switch-between-ferrous-wheel-versions).

| Current version | Select Slot A | Old version | New version after OTA |
| :---: | :---: | :---: | :---: |
| <img src="docs/images/ios-running-slot-b.png" width="180" alt="VESC Tool shows the current Ferrous Wheel firmware running in Slot B"> | <img src="docs/images/ios-switch-confirm.png" width="180" alt="Slot A selected with Cancel and Switch buttons"> | <img src="docs/images/ios-running-slot-a.png" width="180" alt="VESC Tool confirms the older Ferrous Wheel firmware running in Slot A"> | <img src="docs/images/ios-written-v9.png" width="180" alt="VESC Tool confirms the new Ferrous Wheel firmware was written to Slot A and is running"> |

## First install over ST-Link

Check the [LCM pinout](crates/lcm-fw/README.md#hk32f030mf4p6-pinout-tssop-20)
against your hardware. The chip marking alone doesn’t identify the board.
The firmware keeps `PC5` low and doesn’t detect charging yet.

The default build leaves OTA updates disabled after an ST-Link install.
For phone updates and slot switching, [build the `bench-ota` firmware](#build-the-bridge-and-ota-file)
for your board. This build also allows a long button press to shut down the
board when Refloat telemetry is missing.

Disconnect the motor and charger. Use stable power with an independent
cutoff. **Verify your backup before erasing anything.** The first flash
replaces the original LCM firmware. Restoring it requires your backup and
an ST-Link.

- [Floatwheel LCM guide on pev.dev](https://pev.dev/t/floatwheel-lcm-adv-gtv-xrv-pintv/1024) and [ST-Link wiring video](https://www.youtube.com/watch?v=HjifFrMBG-E&t=411s)
- [Build a private factory image](crates/lcm-flash/README.md#offline) and [back up, flash or restore over SWD](crates/lcm-flash/README.md#st-link-over-swd)

## OTA updates with VESC Tool

1. Install the Ferrous Wheel bridge (`.vescpkg`) on the motor controller.
   Connect over Bluetooth and open **Ferrous Wheel**.
2. Wait for **LCM connected** and check the running version and slot.
3. Tap **Choose firmware**, select a newer `.lcm` for your board and confirm
   **Install**. Use a file you trust. The tab checks the layout and checksums,
   but it can’t verify the author or board model.
4. Keep power on through the restart. **Written to** confirms the write.
   Check **Running** to make sure the new version started in the expected slot.
5. Reinstall Refloat on the motor controller.

If Bluetooth drops, reconnect and check the running version before retrying.
Use **Watch update** to follow a transfer already in progress. **Clear bridge**
can interrupt a write.

## Switch between Ferrous Wheel versions

Once both slots contain valid firmware, you can run the old version of
Ferrous Wheel until the next restart. A normal power cycle starts the newest
valid version again. Switching slots can’t restore your original LCM firmware.

- Hold the **power button** at startup. Release it when the green LED starts
  blinking rapidly, about 1.5 seconds in. At 4 seconds the LED turns solid
  green and the LCM enters maintenance mode.
- In **VESC Tool**, select a slot under **Next boot** and tap **Switch**.
  Check the running version after the restart. Older builds may only offer
  **Restart to newest**.

## Development

Run these commands from the repo root in `devenv shell`. The
[firmware guide](crates/lcm-fw/README.md) covers the Rust implementation,
Refloat telemetry, lights, buzzer and shutdown logic.

### Build the bridge and OTA file

```sh
cargo vescpkg build -p lcm-bridge
cargo xtask lcm-build --board pintv --bench-ota --out-dir "target/pintv"
```

Set `FACTORY` to the path of this LCM’s private factory bundle and `VERSION`
to a number newer than both installed versions.

```sh
cargo run --locked -p lcm-flash -- ota export "$FACTORY" "$VERSION" \
  "target/pintv/lcm-a.bin" "target/pintv/lcm-b.bin" \
  "target/pintv-v$VERSION.lcm"
```

The `.lcm` contains firmware images for both slots. It excludes the bootloader
and device key. Keep factory bundles, keys and backups outside the repo.

For wired updates, see the [UART instructions](crates/lcm-flash/README.md#direct-uart-and-ble-ota).

### Simulator and tests

```sh
cargo run --locked -p lcm-fw --example lcm-sim -- --board pintv --demo
cargo test --locked --workspace
cargo test --locked -p lcm-fw --features emulator --test emulator
```

Use `--interactive` instead of `--demo` to supply telemetry. The VESC Tool
tab tests require `qmltestrunner` on your `PATH`.

```sh
q=crates/lcm-bridge/tests/qml
QT_QPA_PLATFORM=offscreen qmltestrunner -input "$q" -import "$q"
```
