# Ferrous Wheel

Unofficial Rust firmware and development tools for the Floatwheel LCM.
The LCM holds power on, handles the power button, polls the motor controller
for Refloat telemetry, and decides when a shutdown request can proceed.
It also drives the buzzer, status bar, and headlights. A dual-slot loader
keeps a fallback application available during updates.

## Try it without a board

Enter the [devenv](https://devenv.sh/) shell and run the ADV2 demo.

```sh
devenv shell
cargo run --locked -p lcm-fw --example lcm-sim -- --board adv2 --demo
```

Use `--interactive` in place of `--demo` to feed the simulator your own
telemetry. The simulator runs the display logic on your computer. To run
the compiled Cortex-M0 images against emulated peripherals, use the
Unicorn test below.

## Build and test

Run these commands from the repository root inside the same shell.
The first build fetches the shared Rust SDK and protocol crates from a
pinned revision of [vesc-rust](https://github.com/mjc/vesc-rust).
The shell builds only the Rust `cargo-vescpkg` CLI from that source. It needs
no sibling checkout, Qt, or VESC Tool. Run `cargo vescpkg doctor` to check
the ARM toolchain without connecting a controller.

| Goal | Command |
| --- | --- |
| Build and audit the ADV2 loader and both slots | `cargo xtask lcm-build --board adv2 --out-dir target/adv2` |
| Build and audit the PintV and ADV2 bench profiles | `cargo xtask lcm` |
| Run the host tests | `cargo test --locked --workspace` |
| Exercise the firmware in Unicorn | `cargo test --locked -p lcm-fw --features emulator --test emulator` |
| Compare size probes for six board profiles | `cargo xtask lcm-size` |
| See the flasher commands | `cargo run --locked -p lcm-flash -- --help` |

## VESC bridge

The [bridge](crates/lcm-bridge/src/lib.rs) runs on the motor controller.
On ADV200 it uses the external UART to talk to the LCM and leaves the
internal BLE UART available to the host. To build the bridge ELF, run

```sh
cargo build --locked --release -p lcm-bridge --target thumbv7em-none-eabihf
```

To produce a `.vescpkg` archive, run the Rust CLI included in the shell
from this workspace.

```sh
cargo vescpkg build -p lcm-bridge
```

Building the package leaves the controller untouched. Installing a native
package replaces the one running on the controller.

## Hardware status

Use an isolated bench setup for firmware testing. Read the
[firmware guide](crates/lcm-fw/README.md) and
[flasher guide](crates/lcm-flash/README.md) before connecting hardware.
Keep factory images, backups, and device keys outside the checkout.

Charging detection and reporting are planned. The current firmware keeps
`PC5` low. The [ADV2 BMS](https://github.com/techfoundrynz/floatwheel/blob/9888c74205ff950d33b591bc81daededbddb17f5/ADV2/BMS/Source/App/power_app.c#L125-L186)
controls the charge path. The [stock ADV2 LCM code](https://github.com/techfoundrynz/floatwheel/blob/9888c74205ff950d33b591bc81daededbddb17f5/ADV2/LCM/Code/App/task.c#L1435-L1467)
reads charge status. A successful build or emulator run cannot verify
the wiring or power behavior of a particular board.
