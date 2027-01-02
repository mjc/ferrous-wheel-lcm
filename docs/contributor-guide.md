# Navigating the firmware

Start in [`run_app`](../crates/lcm-fw/src/app_board.rs). It passes controller replies to [`App::observe_frame`](../crates/lcm-fw/src/app/mod.rs) and calls `App::tick_1ms` to update the board. The `Platform` trait lets the same app drive hardware or run in a host test.

## Follow a light bar frame

To make the bar react to telemetry, follow the existing high-duty warning.

1. [`TelemetryTracker::ingest`](../crates/lcm-fw/src/app/telemetry.rs) saves a `DisplaySample`. On a lighting tick, the app puts the current sample, preferences and board state into [`LightingInput`](../crates/lcm-fw/src/app/lighting/mod.rs).
2. [`bar.rs`](../crates/lcm-fw/src/app/lighting/bar.rs) checks the configured duty-alert threshold and calls [`Display::high_duty_override`](../crates/lcm-core/src/display.rs) with the rider’s motion. This is where the warning takes priority over the usual ride effect.
3. [`overlays.rs`](../crates/lcm-fw/src/app/lighting/overlays.rs) decides when a menu, fault or shutdown indication covers the base scene. [`render_pixels_mode`](../crates/lcm-fw/src/app/lighting/mod.rs) also handles frames with no telemetry and sends the final pixels to `Platform::show_pixels`.
4. [`status_bar.rs`](../crates/lcm-fw/src/status_bar.rs) converts the ten RGB pixels to the strip’s GRB wire order.

For a new selectable animation, start with [`Effect` and `Animator`](../crates/lcm-core/src/anim/mod.rs). Keep existing effect IDs stable so saved settings still select the same pattern. Check [`EFFECT_COUNT`](../crates/lcm-protocol/src/settings.rs) and the [bridge’s effect list](../crates/lcm-bridge/package/ui.qml) when adding an ID.

For controller-rendered effects, see [Drive the ten-pixel bar from Refloat](refloat-pixels.md).

## Find other controls

| What you want to change | Where to look |
| --- | --- |
| Button presses and settings | [Button input](../crates/lcm-fw/src/input.rs), [menu](../crates/lcm-fw/src/menu/mod.rs), [remote settings](../crates/lcm-fw/src/app/remote.rs) and [saved preferences](../crates/lcm-fw/src/app/eeprom_prefs.rs) |
| Headlight direction and dimming | [Headlight decisions](../crates/lcm-fw/src/app/lighting/headlights.rs) and [lift and roll detection](../crates/lcm-fw/src/app/imu.rs) |
| Idle and shutdown behavior | [Power states](../crates/lcm-fw/src/power.rs), [charging and pack voltage](../crates/lcm-fw/src/app/charge.rs) and [BMS signals](../crates/lcm-fw/src/app/bms.rs) |
| Audible alerts | [Buzzer](../crates/lcm-fw/src/buzzer/mod.rs) |

## Test a change

For a light bar change, start with [scene priority tests](../crates/lcm-fw/src/app/tests/scenes.rs) and [lighting tests](../crates/lcm-fw/src/app/tests/lighting.rs). Check what happens when a fault interrupts the effect and when telemetry stops. Tracker tests live alongside [telemetry](../crates/lcm-fw/src/app/telemetry/tests.rs), [charging](../crates/lcm-fw/src/app/charge/tests.rs) and [orientation](../crates/lcm-fw/src/app/imu/tests.rs).

The [firmware README](../crates/lcm-fw/README.md#run-the-checks) lists the simulator, build and test commands. The [emulator tests](../crates/lcm-fw/tests/firmware_emulator) run the compiled ARM firmware and measure stack use for each effect.

## Cortex-M0 zero-cost Rust rules

Keep firmware and bridge state types small and predictable on Thumb-1 (`lcm-app`, `lcm-bootloader`) and Thumb-2 (`lcm-bridge`):

1. **Tag enum plus fixed-offset fields.** Use a 1-byte payload-free tag enum alongside fixed-offset fields instead of packing `u16` timers or buffers inside enum variants, avoiding Thumb-1 24-bit byte-shifts and double-nested matches.
2. **Niche-pack 1-byte optionals.** Prefer `Option<NonZeroU*>` or `Option<UnitOrReprU8Enum>`. Avoid `Option<Option<NonZeroU8>>`, which loses the niche; `checked_sub(1)` can beat matching `Option<NonZeroU8>` before subtracting.
3. **Mutate enums in place.** Match `&mut self.phase` in place and never copy multi-byte `align(2)` enums by value, which triggers `__aeabi_uread4` calls and duplicate matches.
4. **Be deliberate with inlining.** Keep single-call hot HAL helpers small or non-`#[inline(always)]` so they neither bloat callers nor force unexpected outlining.
5. **Gate test-only enums.** Mark test-only projection enums `#[cfg(test)]`.
6. **Verify every change.** Run `cargo vesc lcm size`, compare `rust-nm -S` output against the baseline, and run `cargo vescpkg build -p lcm-bridge` to confirm zero `rust_begin_unwind` or `__aeabi_u*` symbols (including `__aeabi_uread4` and `__aeabi_uwrite4`).
