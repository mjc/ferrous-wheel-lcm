# LCM commands

From the repository's devenv, use `cargo vesc lcm`. The underlying tool is `lcm-flash`.

## Build firmware and update images

```sh
cargo vesc lcm build
cargo vesc lcm size
images="$CARGO_TARGET_DIR/thumbv6m-none-eabi/release"
cargo vesc lcm audit --app "$images/lcm-app.bin"
cargo vesc lcm update bundle "$images/lcm-shim.bin" "$images/lcm-bootloader.bin" 3 "$images/lcm-app.bin" lcm-factory-v3.bin
```

The default build audits and creates the universal shim, bootloader, updater, and app images. Release **v0.0.2** uses numeric image ID `2` in the manifest and installation confirmation. `size` checks the universal size probe. Pass `--version 3` to set the version in generated `.lcm` and factory files. To package a custom app binary linked at `0x0800_0800`, use `cargo vesc lcm build --version 3 --app app.bin --output custom-v3.lcm`. The 14,336-byte `.lcm` file is for VESC Tool. The 16,384-byte factory bundle includes the shim and bootloader and is only for first installation or physical recovery.

For a quick ARM release ELF build, use `cargo build -p lcm-fw`.

## Install an app

The following commands write to the LCM. Check the board, image and target before starting. Keep power connected until the LCM confirms the installed version.

```sh
cargo vesc lcm update ble --help
cargo vesc lcm update uart --help
```

- `cargo vesc lcm update ble --usb 3 "$images/lcm-app.bin"` uses the Update Bridge over a USB connection to the ESC. Use the device selector shown in the help for Bluetooth.
- `cargo vesc lcm update uart 3 "$images/lcm-app.bin" /dev/ttyUSB0` serves pages directly to an LCM in recovery. Replace the example port with the connected adapter.
- `cargo vesc lcm update reset --usb` discards the bridge session. This can interrupt an active transfer. It cannot restore the previous app.

## ST-Link over SWD

Isolate the motor and charger. Check the [pinout](../lcm-fw/README.md#hk32f030mf4p6-pinout-tssop-20) against the board and use a stable power source with an independent cutoff. Reset can release the power latch. SWD can interrupt a running controller. Check the reported voltage and resolve any unexpected reading before programming.

The read commands below select the only attached ST-Link. Pass `--probe VID:PID:SERIAL` to select one explicitly. The chip family check cannot identify the exact board revision.

```sh
cargo vesc lcm probe list
cargo vesc lcm probe inspect --json
cargo vesc lcm probe backup original.bin
cargo vesc lcm probe verify original.bin
```

Keep the backup and printed SHA-256 digest separately. A backup contains two matching reads of the 16 KiB main flash. It excludes EEPROM and option bytes. Stop if the original image cannot be read or verified.

Check the full image offline with `cargo vesc lcm flash --dry-run adv2-factory-v3.bin`. This checks the vectors, runs the Thumb audit and plans all 128 pages without accessing a probe. The `update bundle` command also validates the bootloader and app regions separately.

Both `flash` and `probe restore` replace **all main flash**. For a normal write the tool requires an explicit probe, `--write`, unprotected flash and a `--current` backup matching the board. For a restore, supply the original backup's recorded digest with `--sha256`. Review the exact arguments with

```sh
cargo vesc lcm flash --help
cargo vesc lcm probe restore --help
```

The tool restricts writes to main flash, reads the image back and checks that option bytes remain unchanged. Verify boot separately. If a write fails, keep the original backup, save the partial contents to a new file and verify it before retrying. Stop if you cannot obtain a stable readback.
