# Ferrous Wheel

Ferrous Wheel is experimental firmware. It runs the lights and power button on the HK32F030MF4P6 light control module (LCM). The firmware build produces PintV and ADV2 (ADV200) images.

| Component | Where it runs | What it does |
| --- | --- | --- |
| Bootloader | LCM | Checks the app at startup and accepts a replacement over UART. |
| App | LCM | Drives the lights, reads the button, and manages idle shutdown. |
| Update Bridge | ESC | Buffers an app in RAM and serves pages to the bootloader. |

> [!CAUTION]
> The Update Bridge replaces Refloat on the motor controller. Reinstall Refloat before riding. The first installation needs an ST-Link and a verified backup of the original LCM firmware. A failed write can leave the board unable to turn on.

## Build the firmware

In this checkout's devenv, `cargo build -p lcm-fw` builds the ADV2 bootloader and app as Cortex-M0 release ELFs. For PintV, use `cargo build -p lcm-fw --no-default-features --features pintv`.

To create installable files, run

```sh
cargo vesc lcm build
cargo vescpkg build -p lcm-bridge
```

The package build prints the path to `LCM-Update-Bridge-0.1.0.vescpkg`. `cargo vesc lcm build` builds and audits production and bench firmware for PintV and ADV2 under `$CARGO_TARGET_DIR/thumbv6m-none-eabi/release`.

| File | Use |
| --- | --- |
| `lcm-app-adv2-v1.lcm` | App update for the Update Bridge in VESC Tool |
| `lcm-app-adv2.bin` | Raw app for `cargo vesc lcm update` |
| `lcm-factory-adv2-v1.bin` | Full 16 KiB image for first installation over SWD |
| `lcm-bootloader-adv2.bin` | ADV2 bootloader input for a factory image (`lcm-bootloader-pintv.bin` for PintV) |

Files with `-bench` in the name enable development behavior. Keep those builds on the bench.

## Install an update with VESC Tool

1. With the board parked, install the Update Bridge package on the ESC. Open **Ferrous Wheel** in VESC Tool.
2. Select **Choose firmware** and open the board's `.lcm` file. Check the version and confirm the install.
3. Keep the board powered. If the app cannot enter recovery automatically, hold the power button for four seconds at startup and release it when the status LED lights.
4. Wait for the LCM to confirm the version. Restore Refloat before riding.

## Recovery

The LCM has one app slot. The bootloader stays in place during app updates. It invalidates the manifest before replacing the body and commits the new manifest last. If power fails after invalidation, the bootloader waits for a valid replacement on the next start. If the recovery window expires without a valid app, the LCM powers off. Start it again to retry. There is no rollback copy.

If the ESC lost power, load the app into the Update Bridge again. If the LCM is already in recovery, it can request pages directly. A successful upload to the ESC only means the image is buffered.

Boards running the old A/B firmware need a full installation before they can use these updates. There is no in-place migration command.

See [firmware and pinout](crates/lcm-fw/README.md) for the boot sequence and [the command guide](crates/lcm-flash/README.md) for packaging and transport options.
