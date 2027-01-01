# Ferrous Wheel

Ferrous Wheel is open-source firmware for the Floatwheel light control module (LCM). That's the part of your V-kit that handles the lights, beeper and power button.

I like a lot of what [Surfdado](https://pev.dev/t/floatwheel-lcm-adv-gtv-xrv-pintv/1024) and [MrTheConductor](https://github.com/MrTheConductor/alcm/wiki) have done with their firmware. I wanted a bunch of those features on my own board too. I also wanted to be able to try a new idea without getting the Torx bits out every time.

After the first install with an ST-Link, you can update the LCM over Bluetooth through VESC Tool.

**Alpha firmware. Tested ONLY on PintV.**

[Download v0.0.2-alpha for PintV (ZIP)](https://github.com/mjc/ferrous-wheel-lcm/releases/download/v0.0.2-alpha/Ferrous-Wheel-PintV-v0.0.2-alpha.zip) · [Installation and updates](#installation-and-updates) · [Release notes](https://github.com/mjc/ferrous-wheel-lcm/releases/tag/v0.0.2-alpha)

## What I'm working on next

I'm working on light bar effects that react to ride telemetry. The bar already shows high-duty and battery warnings. I want to see what else those ten LEDs can tell us about what the board is doing.

I wrote Ferrous Wheel from scratch in Rust. The LCM has just 16 KB of flash, so I spend a lot of time shaving a few bytes off the firmware here and there. It adds up. Even with wireless updates and a recovery bootloader, there's still room for more.

If you've ever thought “I wish the bar would show me \_\_\_ when \_\_\_,” [I'd like to hear it](https://github.com/mjc/ferrous-wheel-lcm/issues). Ideas for the lights, beeper or controls are welcome too. Tell me what you'd like your board to do. I'll worry about how to fit it.

## What's in v0.0.2-alpha

### Light bar

There are 17 options in the menu, including the battery gauge, solid colors, animations and off. You can preview an effect on the board in VESC Tool before you save it. Your personal color also applies to the footpad indicators and several of the animations.

I've probably spent an unreasonable amount of time figuring out what you can do with ten LEDs. Four effects I added are **Temper**, **Interference**, **Eddy Current** and **Weld**. Try Weld if you want to see how close ten LEDs can get to a shower of sparks.

<p>
  <img src="docs/images/vesc-tool-main.png" width="300" alt="Ferrous Wheel settings and update controls in VESC Tool">
  <img src="docs/images/vesc-tool-bar-effects.png" width="300" alt="Light bar effect picker with Rainbow Bar selected">
</p>

### Duty alarm

You can choose when the alarm starts. The default is 70% duty. The beeps come closer together as duty climbs and turn into a steady tone at 98%. Muting everyday sounds leaves the high-duty alarm on.

### Battery beeps

If you're running an animation instead of the battery gauge, you can still get a quick battery check. With sound enabled and a current battery reading from the VESC, switching the lights off gives you one beep for up to 25%, two for 26–50%, three for 51–75% or four for anything higher.

## Changing settings on the board

With the board parked, click the power button once to toggle the lights, twice to toggle sound or three times to open settings.

The menu starts at headlight brightness. Click once to move to the next setting. Use the left or right side of the front footpad to change the value.

| Setting | Choices |
| --- | --- |
| Headlight brightness | 15%, 40%, 70%, 100% |
| Light bar | Hold either side to scroll through the effects |
| Duty alarm | 70%, 80%, 90%, 95% |
| Idle shutoff | Off or on |

Leave the footpad clear for eight seconds to close the menu. The LCM saves your settings between rides.

## How I test it

I'm a software developer, and I've been testing Ferrous Wheel on my own PintV throughout development. One thing I'd rather not do to it 124 times is cut the power in the middle of a firmware update.

So I run the firmware in an emulator. One [automated test](crates/lcm-fw/tests/firmware_emulator/boot_tests.rs#L227-L388) cuts power at 124 different points during an update and checks that the incomplete firmware fails validation every time. In five of those cases, it also restarts the simulated LCM, retries the update and checks that the new firmware boots.

## Installation and updates

Unzip the PintV download and choose the file for your board.

| What you're doing | File to use |
| --- | --- |
| Installing Ferrous Wheel for the first time | Flash `lcm-factory-v0.0.2.bin` to the LCM with an ST-Link. It includes the loader and the app. |
| Updating Ferrous Wheel or previewing colors and effects | Install `LCM-Update-Bridge-0.0.2.vescpkg` on the controller using VESC Tool. |
| Using a compatible updater that asks for a separate app file | Choose `lcm-app-v0.0.2.lcm`. |

The bridge includes the same app as the factory image, so you can skip the update after a fresh install. For future updates, connect over Bluetooth or USB, park the board and keep both footpad sensors clear. Open the Ferrous Wheel tab in VESC Tool, check the version and confirm the install. Keep the board powered on until the tab confirms installation.

**The Update Bridge temporarily replaces Refloat on the controller. Reinstall Refloat and check your settings before riding.**

## Contributing

[Open an issue](https://github.com/mjc/ferrous-wheel-lcm/issues) with an idea or a bug report. If you've got a bug, please include your board, firmware version and what was happening when you noticed it.

I put a lot of work into keeping the firmware easy to follow. The [settings menu](crates/lcm-fw/src/menu/mod.rs#L39-L48) is a good place to start. Each line in the Rust `match` tells you where the next click takes you. After idle shutoff, `None` means the menu closes. If I add a fifth setting and forget to say what happens when you click past it, the compiler catches it.

If you'd like to experiment with the firmware, there's a simulator in the project. You can try out an idea without having an LCM on your desk.

For a map of the code and tests, see the [contributor guide](docs/contributor-guide.md).
