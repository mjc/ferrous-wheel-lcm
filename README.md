# Ferrous Wheel

Ferrous Wheel is experimental firmware. It runs the lights and power button on the HK32F030MF4P6 light control module (LCM). A single universal bootloader and `.lcm` app image support PintV, XRV, GTV, ADV, ADV2, Atom, and other VESC packs.

| Component | Where it runs | What it does |
| --- | --- | --- |
| Bootloader | LCM | Checks the app at startup and accepts a replacement over UART. |
| App | LCM | Drives the lights, reads the button, and manages idle shutdown. |
| Update Bridge | ESC | Buffers an app in RAM and serves pages to the bootloader. |

> [!CAUTION]
> The Update Bridge replaces Refloat on the motor controller. Reinstall Refloat before riding. The first installation needs an ST-Link and a verified backup of the original LCM firmware. A failed write can leave the board unable to turn on.

## Controls

Park the board and step off both footpad zones.

| Power button | Action |
| --- | --- |
| **1 click** | Turn the headlights, taillights, and normal status display on or off. |
| **2 clicks** | Mute or unmute button sounds and battery pips. Settings feedback and alarms stay audible. |
| **3 clicks** | Open settings at headlight brightness. |
| **Hold while parked** | Power off. Hold through the accelerating ticks until the final chirp. Release early to cancel. |
| **Hold for 4 seconds at startup** | Enter bootloader recovery. Release when the small status LED lights. |

Make two or three clicks in quick succession. The LCM waits 380 ms after a single or double click to see if another follows. The third click opens settings immediately.

### Change a setting

**Click once to advance.** You can click again immediately or take your time. One cyan LED lights for a second to identify the setting, then the bar shows its current value. The number of beeps matches the LED position, so you can also navigate without a top bar.

Tap the left or right footpad zone to change the value. You can make a change while the cyan LED is still on. The preview updates immediately.

> [!CAUTION]
> If you use single-zone start in Refloat, rest the board on its tail before pressing a footpad. The motor controller still sees those presses while you're changing settings.

| LED and beep count | Setting | Left zone | Right zone |
| --- | --- | --- | --- |
| **1** | Headlight brightness | Dimmer | Brighter |
| **2** | Status bar effect | Previous effect | Next effect |
| **3** | Duty alarm threshold | Lower | Higher |
| **4** | Idle shutoff | Off | On |

Brightness steps through 15%, 40%, 70%, and 100%. The duty alarm starts at 70% by default and can also start at 80%, 90%, or 95%. Hold one zone to scroll through the 21 bar effects.

Click once after idle shutoff to exit. You can also press both zones together or leave the controls alone for eight seconds. The menu closes if the board starts moving or loses stationary telemetry. Changes take effect immediately and save automatically.

If the controller stops replying after a working connection, the bar warns you after five missed polls without sounding the buzzer. Motor faults still sound immediately.

With sound enabled, the buzzer reports battery level in 1–4 pips at startup and when you turn off the lights. This also works on boards without a top bar, such as a stock XRV.

## Build the firmware

In this checkout's devenv, `cargo build -p lcm-fw` builds the universal bootloader and app as Cortex-M0 release ELFs.

To create installable files, run

```sh
cargo vesc lcm build
cargo vescpkg build -p lcm-bridge --features embed-app
```

The package includes the app you just built. Omit `--features embed-app` to build the bridge alone. The package build prints the path to `LCM-Update-Bridge-0.0.2.vescpkg`. `cargo vesc lcm build` builds and audits the universal bootloader and app under `$CARGO_TARGET_DIR/thumbv6m-none-eabi/release`.

| File | Use |
| --- | --- |
| `lcm-app-v0.0.2.lcm` | Universal app update for the Update Bridge in VESC Tool |
| `lcm-app.bin` | Raw app for `cargo vesc lcm update` |
| `lcm-factory-v0.0.2.bin` | Full 16 KiB universal image for first installation over SWD |
| `lcm-bootloader.bin` | Universal bootloader input for a factory image |

## Settings in VESC Tool

<p align="center">
  <img src="docs/images/vesc-tool-main.png" alt="Ferrous Wheel screen in iOS VESC Tool showing LCM connected, Install v0.0.2, and the Settings card" width="280">
  &nbsp;&nbsp;
  <img src="docs/images/vesc-tool-bar-effects.png" alt="Bar effect picker overlay in iOS VESC Tool with Rainbow Bar selected" width="280">
</p>

Open **Ferrous Wheel** in VESC Tool. The Update Bridge reads settings automatically when the LCM connects. Remote settings require LCM v0.0.2 or later.

Park the board, release both footpad zones and exit the power-button menu. You can switch **Lights**, **Sound** and **Idle shutoff** on or off, or tap a percentage for **Brightness** or **Duty alarm**. Each tap saves the change. For **Bar effect**, choose an effect and tap **Apply effect**. For **Color**, pick a hue and tap **Apply color**.

Wait for **Saved**. Tap the refresh icon beside **Settings** to read the board again after a cancelled save or a lost connection. Reinstall Refloat before riding.

### Preview settings offline

Tap **Demo** to try the settings controls without connecting to a board. Changes stay local, send no commands, and aren't saved. Tap **Exit demo** to return to the live screen.

## Install an update with VESC Tool

1. With the board parked, install the Update Bridge package on the ESC. Open **Ferrous Wheel** in VESC Tool.
2. Tap **Install v0.0.2** for the bundled app or **•••** to choose a different `.lcm` file. If the package has no bundled app, tap **Choose firmware**. Check the file and version, then confirm the installation.
3. Keep the board parked and powered with both footpads clear. The bridge requests an LCM restart once the image is ready. If automatic recovery fails, tap **Restart LCM** or hold the power button for four seconds at startup and release it when the status LED lights.
4. Wait for the LCM to confirm the version. Restore Refloat before riding.

## Recovery

The LCM has one app slot. The bootloader stays in place during app updates. It invalidates the manifest before replacing the body and commits the new manifest last. If power fails after invalidation, the bootloader waits for a valid replacement on the next start. If the recovery window expires without a valid app, the LCM powers off. Start it again to retry. There is no rollback copy.

If the ESC lost power, load the app into the Update Bridge again. If the LCM is already in recovery, it can request pages directly. A successful upload to the ESC only means the image is buffered.

Boards running the old A/B firmware need a full installation before they can use these updates. There is no in-place migration command.

See [firmware and pinout](crates/lcm-fw/README.md) for the boot sequence and [the command guide](crates/lcm-flash/README.md) for packaging and transport options.
