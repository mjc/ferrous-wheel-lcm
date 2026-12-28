# LCM bench firmware

This build targets a PintV LCM with an HK32F030M, 16 KiB of flash and 2 KiB of
SRAM. Use an isolated spare with the motor and charger disconnected, stable bench
power, an independent power cutoff and a tested SWD restore path. The pinout,
clock, flash protection and power behavior still need verification on the exact
board. Keep this build off a rideable board. Charging is disabled.

## Build and exercise the binaries

Run these commands in the project devenv on Unix.

```sh
cargo xtask lcm
B="$CARGO_TARGET_DIR/thumbv6m-none-eabi/release"
TOOL="$CARGO_TARGET_DIR/debug/lcm-flash"
"$TOOL" --help
```

The [Rust flasher](../lcm-flash/README.md) uses probe-rs for ST-Link access.
Only the optional emulator test below uses Python.

```sh
uv run --no-project --with unicorn==2.1.4 python scripts/test-lcm.py \
    "$TOOL" "$B/lcm-loader.bin" "$B/lcm-a.bin" "$B/lcm-b.bin"
```

The test runs the linked Cortex-M0 binaries with simulated peripherals and
connects the actual updater over a Unix socket. It checks boot, LED changes,
Refloat polls, guarded shutdown, refusal without write protection, interrupted
installation, retry, updates in both directions and reboot selection. The stack
figure samples SP on emulated SRAM writes. It is a regression check, not a
worst-case bound. Peripheral timings and electrical behavior need bench tests.

## What runs

A physical start on PC3 latches PA2. The app blinks the active-low PA1 status
LED and polls stock Refloat over USART1 (PD1 TX, PD6 RX, 115200 8N1). Confirm
that PA1 drives a status LED on the target revision. The RGB bar, headlight,
taillight and button menus are outside this build.

For shutdown, release the button after startup, then hold it through 31
consecutive parked Refloat replies (at least 1.5 seconds). Motion, loaded pads,
hand test, missing replies or fallback telemetry cancel the hold. With no
qualifying Refloat telemetry the button cannot turn the board off.

## Recovery and provisioning

The three binaries are packager inputs. Follow the [bench workflow](../lcm-flash/README.md)
to create a private image, plan the transfer offline and back up the original
main flash. First installation needs an ST-Link. The flasher leaves option bytes
unchanged, so installing the image alone does **not** enable UART updates.

Use non-zero 32-bit versions (`1..=u32::MAX`) that wrap modulo `2^32` with a
forward window of `1..=2^31-1`, so `1` follows `u32::MAX` while an exact
half-space jump (`2^31`) is rejected. Factory packaging creates a new 16 KiB
image containing the loader, a random per-device HMAC key, slot A and an empty
slot B padded with `0xff`. Keep this file private, offline and outside the checkout. Anyone with
the key can authorize firmware. Flash write protection does not provide secrecy.

| Region | Start | Capacity | Reserved |
| --- | --- | ---: | --- |
| Loader | 0x08000000 | 8192 B | last 32 B for key |
| A | 0x08002000 | 4096 B | last 128 B for manifest |
| B | 0x08003000 | 4096 B | last 128 B for manifest |

The loader requires a four-second startup hold followed by release and expects
FLASH_WRPR to read 0xffff0000 (lower 64 pages protected). It never changes
option bytes. Verify this mapping on the spare before attempting any write.
Updates use a direct, exclusive UART connection. Stock Refloat handles normal
telemetry only. A VESC update bridge remains future work.

The loader requests the inactive slot one 128-byte page at a time. It verifies
HMAC-SHA-256 on each response, reads back the body, checks its tag and vectors,
then writes the manifest last. After commit and readback it sends an
authenticated completion frame three times (separated by 10 ms) bound to the
device key, slot, new version and committed manifest tag. That frame proves
flash commit and readback on the keyed device, not that the new app started. If
all pages were sent and `lcm-flash uart` exits with a timeout, the loader may
have already committed the new slot and dropped the completion frame; re-running
the same version then fails with `wrong page or non-increasing version`.
Confirm the running firmware separately after reset. On boot it picks the newest
verified image using the same wrapping forward-window comparison. An
authenticated but faulty app has no automatic trial-boot rollback. Test recovery
separately.

The six-board `cargo xtask lcm-size` probe uses a different, single-app budget.
Only `cargo xtask lcm` produces these dual-slot binaries.
