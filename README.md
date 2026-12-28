# Ferrous Wheel

Ferrous Wheel is **experimental firmware** for the Light Control Module (LCM)
on PintV and Floatwheel ADV2 boards. With over-the-air (OTA) updates enabled,
you can install new versions of Ferrous Wheel from your phone over Bluetooth
without opening the board again.

> [!CAUTION]
> **The first install requires an ST-Link.** Flashing Ferrous Wheel replaces
> the firmware on your LCM. Back it up first. A failed flash can prevent the
> board from turning on.
>
> The OTA bridge replaces [Refloat](https://github.com/lukash/refloat) on the
> motor controller. **Remember to reinstall Refloat before riding.**

## How OTA updates work

An ST-Link flash replaces the bootloader and both app slots. An OTA update
changes just one Ferrous Wheel app slot. You can also update one slot over
a [wired UART connection](crates/lcm-flash/README.md#direct-uart-and-ble-ota).

For an OTA update, your phone sends the new app to the bridge on the motor
controller. The bridge checks the entire app before the LCM starts writing.
From there, the update can finish even if Bluetooth drops.

If the old version is running in **Slot B**,
the bootloader writes the new version to **Slot A**. It reads back each page
and checks the complete image before marking it bootable. If the write stops
halfway through, the old version is still in Slot B.

If the new app hangs long enough for the watchdog to expire, the LCM boots
the old version once. You can also [switch back manually](#switch-between-ferrous-wheel-versions).

| Current version | Select Slot A | Old version | New version after OTA |
| :---: | :---: | :---: | :---: |
| <img src="docs/images/ios-running-slot-b.png" width="180" alt="VESC Tool shows the current Ferrous Wheel app running in Slot B"> | <img src="docs/images/ios-switch-confirm.png" width="180" alt="Slot A selected with Cancel and Switch buttons"> | <img src="docs/images/ios-running-slot-a.png" width="180" alt="VESC Tool confirms the older Ferrous Wheel app running in Slot A"> | <img src="docs/images/ios-written-v9.png" width="180" alt="VESC Tool confirms the new Ferrous Wheel app was written to Slot A and is running"> |

## First install over ST-Link

Check the [LCM pinout](crates/lcm-fw/README.md#hk32f030mf4p6-pinout-tssop-20)
against your hardware. The chip marking alone doesn’t identify the board.
The firmware keeps `PC5` low and doesn’t detect charging yet.

The default build leaves OTA updates disabled after an ST-Link install.
For phone updates and slot switching, [build the `bench-ota` firmware](#build-the-bridge-and-ota-file)
for your board. This build also allows a long button press to shut down the
board when Refloat telemetry is missing.

Disconnect the motor and charger. Use stable power with an independent
cutoff. **Verify your backup before erasing anything.** Both app slots are
for Ferrous Wheel. To restore the original LCM firmware, you’ll need your
backup and an ST-Link.

- [Floatwheel LCM guide on pev.dev](https://pev.dev/t/floatwheel-lcm-adv-gtv-xrv-pintv/1024) and [ST-Link wiring video](https://www.youtube.com/watch?v=HjifFrMBG-E&t=411s)
- [Build a private factory image](crates/lcm-flash/README.md#offline) and [back up, flash or restore over SWD](crates/lcm-flash/README.md#st-link-over-swd)

## OTA updates with VESC Tool

The screenshots above show VESC Tool on iOS connected to an ADV2 with an
ADV200 motor controller.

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

When both slots contain valid Ferrous Wheel apps, you can boot the old version
once. A normal power cycle starts the newest valid version again.

- Hold the **power button** at startup. Release it when the green LED starts
  blinking rapidly, about 1.5 seconds in. At 4 seconds the LED turns solid
  green and the LCM enters maintenance mode.
- In **VESC Tool**, select a slot under **Next boot** and tap **Switch**.
  Check the running version after the restart. Older apps may only offer
  **Restart to newest**.

## Development

Run these commands from the repo root in `devenv shell`. The
[firmware guide](crates/lcm-fw/README.md) covers the Rust implementation,
Refloat telemetry, lights, buzzer and shutdown logic.

### Build the bridge and OTA file

Set `BOARD` to `pintv` or `adv2` to match your LCM.

```sh
BOARD=pintv
cargo vescpkg build -p lcm-bridge
cargo xtask lcm-build --board "$BOARD" --bench-ota --out-dir "target/$BOARD"
```

Set `FACTORY` to the path of this LCM’s private factory bundle and `VERSION`
to a number newer than both installed versions.

```sh
cargo run --locked -p lcm-flash -- ota export "$FACTORY" "$VERSION" \
  "target/$BOARD/lcm-a.bin" "target/$BOARD/lcm-b.bin" \
  "target/$BOARD-v$VERSION.lcm"
```

The `.lcm` contains both app images. It excludes the bootloader and device
key. Keep factory bundles, keys and backups outside the repo.

### Simulator and tests

```sh
cargo run --locked -p lcm-fw --example lcm-sim -- --board adv2 --demo
cargo test --locked --workspace
cargo test --locked -p lcm-fw --features emulator --test emulator
```

Use `--interactive` instead of `--demo` to supply telemetry. The VESC Tool
tab tests require `qmltestrunner` on your `PATH`.

```sh
q=crates/lcm-bridge/tests/qml
QT_QPA_PLATFORM=offscreen qmltestrunner -input "$q" -import "$q"
```
