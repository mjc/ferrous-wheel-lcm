# Drive the ten-pixel bar from Refloat

The standard firmware includes `pixel-stream`. On its first poll, the LCM identifies itself as `FWLCM_0_1_0+RGB1` followed by a NUL byte. A controller that ignores the suffix can keep sending normal telemetry and the LCM will run its local effects.

## Send a frame

On the Refloat side, check the device name in `lcm_poll_request`. Keep the result for subsequent polls, which omit the name. In `lcm_poll_response`, send the usual telemetry and all three brightness percentages. Use the entire relay field immediately after those percentages for these 35 bytes.

| Relay offset | Value |
| --- | --- |
| 0–3 | Hex `52 47 42 01` (ASCII `RGB` and binary version 1) |
| 4 | Sequence number, wrapping from 255 to 0 |
| 5–34 | Ten consecutive red, green, blue triples in pixel order, one byte per channel |

For example, sequence 42 with red at one end, blue at the other and the middle eight pixels dark looks like this in hex.

```text
52 47 42 01 2A
FF 00 00   00 00 00   00 00 00   00 00 00   00 00 00
00 00 00   00 00 00   00 00 00   00 00 00   00 00 FF
```

Publish a complete frame from the LED thread. Increment the sequence when that thread produces a frame, even for a steady color. Answer every poll with the latest complete frame and its sequence. Two polls may read the same frame. Refloat clears its one-shot relay after sending it, so keep the published frame separately. If another relay message needs the space, send that message alone.

Send full-range RGB. The LCM applies status brightness and converts RGB to GRB. Frames replace ordinary idle and ride effects, including Mercury. The bar's off setting, menu, charging display, duty warning, faults and shutdown still take priority.

## Timing and fallback

The first valid frame starts streaming. While streaming, the LCM can ask for the latest frame 22 and 44 ms after each 76 ms housekeeping slot. These extra requests use the same short Refloat poll. Their replies do not advance the battery, shutdown or telemetry counters.

While Refloat drives the bar, the LCM pauses the extra 50 Hz IMU requests used by Mercury. The regular orientation poll still runs every 16 slots (1.216 seconds). Headlights follow signed motor speed from normal telemetry. Reversing leaves the pixel order unchanged, so Refloat decides whether to mirror the animation.

Omit the relay to return to local lighting. A missing or invalid pixel reply also ends streaming. If the sequence stops changing, the LCM returns to local lighting after 120 ms. During a ride, Mercury can resume fast sampling as soon as the stream ends. A new sequence on a regular poll restarts streaming.

Run the linked ARM test with a simulated 30 Hz sender and check the handoff to Mercury.

```sh
cargo test -p lcm-fw --features emulator,pixel-stream,mercury --test firmware_emulator pixel_stream_30 -- --ignored --nocapture
```

See the [wire decoder](../crates/lcm-core/src/wire.rs), [frame lifetime](../crates/lcm-fw/src/app/lighting/stream.rs) and [simulated sender](../crates/lcm-fw/tests/firmware_emulator/display_tests.rs).
