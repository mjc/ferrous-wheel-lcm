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
  # The pinned `cargo vesc` accepts only its listed short commands. This local
  # dispatcher adds LCM while forwarding the existing commands unchanged.
  scripts.cargo-vesc.exec = ''
    if [ "$#" -gt 0 ] && [ "$1" = vesc ]; then
      shift
    fi

    if [ "$#" -eq 0 ]; then
      exec cargo vescpkg --help
    fi

    case "$1" in
      lcm)
        shift
        exec cargo run --locked -p lcm-flash -- "$@"
        ;;
      test)
        shift
        exec cargo test "$@"
        ;;
      --local)
        if [ "$#" -eq 3 ] && [ "$3" = --help ]; then
          exec cargo vescpkg "$@"
        fi
        printf '%s\n' 'cargo vesc: usage: cargo vesc --local <namespace> --help (help only)' >&2
        exit 2
        ;;
      *)
        exec cargo vescpkg "$@"
        ;;
    esac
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
