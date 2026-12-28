# PintV LCM flasher

Build a private factory image and check it without connecting a board.
The flasher uses Rust and the HK32F030MF4P6 target included in probe-rs 0.32.0.
It needs no Python, external pack, OpenOCD or separate probe-rs installation.

```sh
cargo xtask pintv
TOOL="$CARGO_TARGET_DIR/debug/lcm-flash"
B="$CARGO_TARGET_DIR/thumbv6m-none-eabi/release"
"$TOOL" --help
```

**Bench only.** The [firmware](../lcm-fw/README.md) disables charging and
requires parked Refloat replies for button shutdown. Physical programming and
power behavior still need testing. Use an isolated spare, motor and charger
disconnected, stable power through reset and an independent cutoff. Confirm
the chip marking before attaching. Do not use a rideable board.

## Offline

Choose a private directory outside the checkout. Keep one factory file per
device and retain the original loader binary. Anyone with the factory image
or a backup containing its key can authorize updates. Files must be new and
are created with owner-only access on Unix.

```sh
PRIVATE=$(mktemp -d "$HOME/pintv.XXXXXXXX")
cp "$B/pintv-loader.bin" "$PRIVATE/loader.bin"
"$TOOL" factory "$PRIVATE/loader.bin" 1 "$B/pintv-a.bin" "$B/pintv-b.bin" "$PRIVATE/factory.bin"
"$TOOL" plan "$PRIVATE/factory.bin" "$PRIVATE/loader.bin"
```

`plan` checks the loader against the trusted copy, validates slot A and the
empty slot B, assembles the flash algorithm in the target SRAM map and stages
all 128 pages in memory. The vendor pack declares an erased value of `0xaa`.
The factory format explicitly pads with `0xff`. All bytes are supplied and
verified. Confirm physical erase and programming behavior on the spare.

## ST-Link over SWD

`list` enumerates probes without attaching. Set `PROBE` to the exact
`VID:PID:SERIAL` it prints. A missing or duplicate serial blocks attachment.
SWD access can interrupt a running controller. The tool checks for a Cortex-M0
and checks the family ID when its debug clock is enabled. Neither identifies
the exact board revision.

```sh
"$TOOL" list
"$TOOL" inspect --probe "$PROBE"
"$TOOL" backup --probe "$PROBE" "$PRIVATE/original.bin"
"$TOOL" verify --probe "$PROBE" "$PRIVATE/original.bin"
```

Keep the printed backup SHA-256 separately. A backup contains two matching
reads of the 16 KiB main flash. It excludes EEPROM and option bytes. Stop if
the original firmware cannot be read or the restore path is unproven.

`install` and `restore` replace **all main flash**. Both require `--write`, an
unprotected target and a `--current` file matching the current main flash
byte for byte. They use sector erase, program one page at a time and read back the
entire image. After a verified write the tool resets the target. It may run
as soon as the probe disconnects. Neither grants mass erase permission or changes option bytes.
See `"$TOOL" install --help` and `"$TOOL" restore --help` for the required
arguments. For a restore, first back up the current contents to a new file.
Pass that file as `--current` and the original backup's recorded digest as
`--sha256`. A successful readback confirms storage only. Check boot separately.

## Direct UART

**A fresh SWD install leaves UART updates disabled.** The loader requires
`FLASH_WRPR = 0xffff0000` after reset. That setting protects the first 8 KiB
and prevents full SWD replacement. Provisioning those option bytes is a
separate hardware step pending validation. Use `inspect` to check the register.

On a provisioned spare, use the original factory file, a higher version, both
new app binaries and an exclusive serial port. Hold the button for four
seconds at startup and release to enter maintenance. The loader requests the
inactive slot over 115200 8N1. Stock Refloat provides telemetry only.

```sh
"$TOOL" uart "$PRIVATE/factory.bin" 2 "$B/pintv-a.bin" "$B/pintv-b.bin" "$PORT"
```

The loader verifies the application before committing its manifest. Confirm
the running firmware separately after reset. A direct UART update cannot
replace the loader.
