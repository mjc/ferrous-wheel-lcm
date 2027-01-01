# Navigating the firmware

Start in [`run_app`](../crates/lcm-fw/src/app_board.rs). It passes controller replies to [`App::observe_frame`](../crates/lcm-fw/src/app/mod.rs) and calls `App::tick_1ms` to update the board. The `Platform` trait lets the same app drive hardware or run in a host test.

## Follow a light bar frame

To make the bar react to telemetry, follow the existing high-duty warning.

1. [`TelemetryTracker::ingest`](../crates/lcm-fw/src/app/telemetry.rs) saves a `DisplaySample`. On a lighting tick, the app puts the current sample, preferences and board state into [`LightingInput`](../crates/lcm-fw/src/app/lighting/mod.rs).
2. [`bar.rs`](../crates/lcm-fw/src/app/lighting/bar.rs) calls [`Display::high_duty_override`](../crates/lcm-core/src/display.rs) with the rider’s motion and configured threshold. This is where the warning takes priority over the usual ride effect.
3. [`overlays.rs`](../crates/lcm-fw/src/app/lighting/overlays.rs) decides when a menu, fault or shutdown indication covers the base scene. [`render_pixels_mode`](../crates/lcm-fw/src/app/lighting/mod.rs) also handles frames with no telemetry and sends the final pixels to `Platform::show_pixels`.
4. [`status_bar.rs`](../crates/lcm-fw/src/status_bar.rs) converts the ten RGB pixels to the strip’s GRB wire order.

For a new selectable animation, start with [`Effect` and `Animator`](../crates/lcm-core/src/anim/mod.rs). Keep existing effect IDs stable so saved settings still select the same pattern. Check [`EFFECT_COUNT`](../crates/lcm-protocol/src/settings.rs) and the [bridge’s effect list](../crates/lcm-bridge/package/ui.qml) when adding an ID.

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
