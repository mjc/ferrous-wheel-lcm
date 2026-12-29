{pkgs, inputs, config, ...}: let
  rustPkgs = import inputs.nixpkgs {
    inherit (pkgs.stdenv.hostPlatform) system;
    overlays = [(import inputs.rust-overlay)];
  };
  rust = rustPkgs.rust-bin.stable."1.101.0".default.override {
    targets = ["thumbv6m-none-eabi" "thumbv7em-none-eabihf"];
    extensions = ["llvm-tools-preview" "rust-src"];
  };
  platform = pkgs.makeRustPlatform {cargo = rust; rustc = rust;};
  linuxLibs = pkgs.lib.optionals pkgs.stdenv.hostPlatform.isLinux [pkgs.dbus pkgs.udev];
  cargo-vescpkg = platform.buildRustPackage {
    pname = "cargo-vescpkg";
    version = "0.1.0";
    src = inputs.vesc-rust;
    cargoLock.lockFile = "${inputs.vesc-rust}/Cargo.lock";
    cargoBuildFlags = ["-p" "cargo-vescpkg"];
    nativeBuildInputs = [pkgs.pkg-config];
    buildInputs = linuxLibs;
    doCheck = false;
  };
in {
  # Stable Cargo has no per-package default target. Keep host builds native.
  scripts.cargo.exec = ''
    cargo=${rust}/bin/cargo
    case "''${1-}" in
      build|b) ;;
      *) exec "$cargo" "$@" ;;
    esac

    packages=()
    next_package=false
    release=true
    for arg in "$@"; do
      if "$next_package"; then
        packages+=("$arg")
        next_package=false
        continue
      fi
      case "$arg" in
        -p|--package) next_package=true ;;
        -p?*) packages+=("''${arg#-p}") ;;
        --package=*) packages+=("''${arg#--package=}") ;;
        --example*|--all-targets|--tests|--target|--target=*|--workspace|--all) exec "$cargo" "$@" ;;
        --release|-r|--profile|--profile=*) release=false ;;
      esac
    done
    if [ "''${packages[*]}" = lcm-fw ]; then
      set -- "$@" --target thumbv6m-none-eabi
      if "$release"; then set -- "$@" --release; fi
    fi
    exec "$cargo" "$@"
  '';

  # Extend the pinned Cargo subcommand only in this checkout.
  scripts.cargo-vesc.exec = ''
    if [ "$#" -gt 0 ] && [ "$1" = vesc ]; then
      shift
    fi
    if [ "$#" -gt 0 ] && [ "$1" = lcm ]; then
      shift
      export CARGO_VESC_LCM=1
      exec cargo run --quiet --locked -p lcm-flash -- "$@"
    fi
    upstream="${cargo-vescpkg}/bin/cargo-vesc"
    if [ "$#" -eq 1 ] && { [ "$1" = --help ] || [ "$1" = -h ]; }; then
      "$upstream" vesc "$@"
      printf '\n  cargo vesc lcm update --help        package or install LCM firmware\n'
      exit 0
    fi
    exec "$upstream" vesc "$@"
  '';

  packages = [
    rust
    cargo-vescpkg
    pkgs.cargo-binutils
    pkgs.gcc-arm-embedded-13
    pkgs.pkg-config
    pkgs.unicorn
  ] ++ linuxLibs;

  env.CARGO_TARGET_DIR = "${config.devenv.root}/target/devenv-rust-1.101.0";
  env.LIBCLANG_PATH = "${pkgs.libclang.lib}/lib";
  env.RUSTC_WRAPPER = "";
}
