# Ferrous Wheel

Ferrous Wheel is experimental firmware for the Floatwheel Light Control
Module (LCM). After the first install, you can update the LCM from your
phone over Bluetooth without opening the board again. The previous version
stays on the LCM in case you need to switch back.

> [!CAUTION]
> **Bench testing only.** The LCM controls power to the board. A bad flash
> can prevent the board from turning on.
>
> **You need an ST-Link for the first install.** The VESC Tool package can’t
> install Ferrous Wheel over the stock firmware.
>
> **Do not ride with the diagnostic bridge installed.** It replaces Refloat
> or whichever riding package you use on the motor controller.

## What happens during an update

Your phone sends the entire update to the bridge on the motor controller
before the LCM starts writing. Once the write starts, the bridge can finish
it even if your phone disconnects.

The LCM has two firmware slots. If you’re running v8 in **Slot B**, the
bootloader writes v9 to **Slot A**. It reads back each page and checks the
complete image before marking it bootable. If the write stops halfway
through, v8 is still in Slot B.

If v9 hangs long enough for the watchdog to expire, the LCM restarts on v8
for one boot. If v9 runs but the lights or power button behave differently
than you expect, you can [switch back manually](#switch-back).

| Running v8 | Select Slot A | Back on v7 | After installing v9 |
| :---: | :---: | :---: | :---: |
| <img src="docs/images/ios-running-slot-b.png" width="180" alt="VESC Tool shows v8 running in Slot B"> | <img src="docs/images/ios-switch-confirm.png" width="180" alt="Slot A selected with Cancel and Switch buttons"> | <img src="docs/images/ios-running-slot-a.png" width="180" alt="VESC Tool confirms v7 running in Slot A"> | <img src="docs/images/ios-written-v9.png" width="180" alt="VESC Tool confirms v9 was written to Slot A and is running"> |

## First install

The screenshots show an ADV2 with an ADV200 controller and VESC Tool on iOS.
Check the [LCM pinout](crates/lcm-fw/README.md#hk32f030mf4p6-pinout-tssop-20) against
your hardware. The chip marking alone doesn’t identify the board. The
firmware keeps `PC5` low and doesn’t detect charging yet.

For phone updates and slot switching, [build the `bench-ota` firmware](#build-the-adv2-bridge-and-update-file).
A default SWD install leaves
[wireless updates disabled](crates/lcm-flash/README.md#direct-uart-and-ble-ota).

Use a spare LCM with the motor and charger disconnected, stable power and an
independent cutoff. **Back up the original flash and verify the backup before
erasing anything.** Keep the backup and ST-Link for recovery.

- [Floatwheel LCM guide on pev.dev](https://pev.dev/t/floatwheel-lcm-adv-gtv-xrv-pintv/1024) and [ST-Link wiring video](https://www.youtube.com/watch?v=HjifFrMBG-E&t=411s)
- [Build a private factory image](crates/lcm-flash/README.md#offline) and [back up and flash over SWD](crates/lcm-flash/README.md#st-link-over-swd)

## Update from VESC Tool

1. Install the Ferrous Wheel bridge (`.vescpkg`) on the motor controller.
   Connect over Bluetooth and open **Ferrous Wheel**.
2. Wait for **LCM connected** and check the running version and slot.
3. Tap **Choose firmware**, select a newer `.lcm` for your board and confirm
   **Install**. Use a file you trust. The tab checks the file layout and
   checksums, but it can’t verify the author or the board model.
4. Keep power on through the restart. **Written to Slot A · v9** confirms the
   write. **Running v9 · Slot A** confirms the new app actually started.

If Bluetooth drops, reconnect and check the running version before retrying.
Use **Watch update** to follow a transfer already in progress. **Clear bridge**
can interrupt a write.

## Switch back

When both slots contain valid apps, you can try the older version for one
boot. A normal power cycle starts the newest valid version again.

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

### Build the ADV2 bridge and update file

```sh
cargo vescpkg build -p lcm-bridge
cargo xtask lcm-build --board adv2 --bench-ota --out-dir target/adv2
```

Set `FACTORY` to the path of the private bundle you created for this LCM.
Choose a version newer than both installed apps. This example exports v9.

```sh
cargo run --locked -p lcm-flash -- ota export "$FACTORY" 9 \
  target/adv2/lcm-a.bin target/adv2/lcm-b.bin target/adv2-v9.lcm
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
