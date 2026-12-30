{pkgs, inputs, config, ...}: let
  armTargets = ["thumbv6m-none-eabi" "thumbv7em-none-eabihf"];
  # shortcut: wraps prebuilt rust-overlay 1.101.0 because upstream's arm_none.rs
  # sets `frame_pointer: FramePointer::Always` (to preserve LR across noreturn
  # calls for debugging) and `FramePointer::ratchet` is one-way so
  # `-C force-frame-pointers=no` cannot lower it; prebuilt rust-std also bakes
  # frame pointers in. Upstream lowered it to NonLeaf in rust-lang/rust
  # 555a777654 (after 1.101.0), which still keeps frame pointers in non-leaf
  # functions. Keep the jq assertion so a future bump flags the change.
  armNoFpOverlay = final: prev: let
    rustBase = prev.rust-bin.stable."1.101.0".default.override {
      extensions = ["llvm-tools-preview" "rust-src"];
    };
    armSpecs = final.runCommand "rust-arm-no-fp-specs-1.101.0" {
      nativeBuildInputs = [final.jq];
    } ''
      mkdir -p "$out"
      for target in ${final.lib.escapeShellArgs armTargets}; do
        RUSTC_BOOTSTRAP=1 ${rustBase}/bin/rustc \
          --print target-spec-json -Z unstable-options --target "$target" \
          | jq -e 'if ."frame-pointer" == "always" then ."frame-pointer" = "may-omit" else error("unexpected frame-pointer for " + $target) end' \
            --arg target "$target" > "$out/$target.json"
      done
    '';
    buildArmStd = target: final.stdenv.mkDerivation {
      name = "rust-std-no-fp-1.101.0-${target}";
      dontUnpack = true;
      buildCommand = ''
        export HOME="$TMPDIR" CARGO_HOME="$TMPDIR/cargo"
        mkdir -p "$CARGO_HOME" "$TMPDIR/ws/library" "$out/lib/rustlib/${target}/lib"
        printf '[source.crates-io]\nreplace-with = "vendored"\n[source.vendored]\ndirectory = "${rustBase}/lib/rustlib/src/rust/library/vendor"\n' > "$CARGO_HOME/config.toml"
        ln -s "${rustBase}/lib/rustlib/src/rust/library/"{core,alloc,compiler-builtins,stdarch,portable-simd} "$TMPDIR/ws/library/"
        printf 'cargo-features = ["public-dependency"]\n[workspace]\nresolver = "2"\nmembers = ["library/alloc"]\n[profile.release]\nopt-level = "z"\ncodegen-units = 1\npanic = "abort"\n[profile.release.package.compiler_builtins]\ncodegen-units = 10000\n' > "$TMPDIR/ws/Cargo.toml"
        RUSTC="${rustBase}/bin/rustc" RUSTC_BOOTSTRAP=1 CARGO_TARGET_DIR="$TMPDIR/target" \
        CARGO_ENCODED_RUSTFLAGS="-Cembed-bitcode=yes" \
          ${rustBase}/bin/cargo build --offline --release --package alloc --features compiler-builtins-mem \
            --manifest-path "$TMPDIR/ws/Cargo.toml" --target "${armSpecs}/${target}.json" -Z json-target-spec
        cp "$TMPDIR/target/${target}/release/"{build/{core,compiler_builtins,alloc}/*/out,deps}/lib{core,compiler_builtins,alloc}-*.{rlib,rmeta} \
          "$out/lib/rustlib/${target}/lib/" 2>/dev/null || true
        for c in core compiler_builtins alloc; do
          ls "$out/lib/rustlib/${target}/lib/lib$c-"*.rlib >/dev/null
          ls "$out/lib/rustlib/${target}/lib/lib$c-"*.rmeta >/dev/null
        done
      '';
    };
  in {
    rust-arm-base = rustBase;
    rust-arm-no-fp = final.runCommand "rust-arm-no-fp-1.101.0" {} ''
      cp -rs --no-preserve=mode "${rustBase}/." "$out"
      rm -rf "$out/lib/rustlib/"{${final.lib.concatStringsSep "," armTargets}}
      ${final.lib.concatMapStringsSep "\n" (t: ''ln -s "${buildArmStd t}/lib/rustlib/${t}" "$out/lib/rustlib/${t}"'') armTargets}
      rm -f "$out/bin/cargo-clippy"
      cp "${rustBase}/bin/cargo-clippy" "$out/bin/cargo-clippy"
      for tool in rustc clippy-driver rustdoc; do
        rm -f "$out/bin/$tool"
        cat > "$out/bin/$tool" <<'EOF'
      #!@BASH@
      set -euo pipefail
      args=(); rewrite=false; has_sysroot=false; next=false
      for arg in "$@"; do
        if "$next"; then
          next=false
          case "$arg" in
            thumbv6m-none-eabi|thumbv7em-none-eabihf)
              args+=("@SPECS@/$arg.json"); rewrite=true; continue ;;
          esac
        fi
        case "$arg" in
          --target) next=true ;;
          --target=thumbv6m-none-eabi|--target=thumbv7em-none-eabihf)
            args+=("--target=@SPECS@/''${arg#--target=}.json"); rewrite=true; continue ;;
          --sysroot|--sysroot=*) has_sysroot=true ;;
        esac
        args+=("$arg")
      done
      if "$rewrite"; then
        "$has_sysroot" || args+=("--sysroot" "@SYSROOT@")
        exec env RUSTC_BOOTSTRAP=1 @RUST_BASE@/bin/@TOOL@ "''${args[@]}" -Z unstable-options
      fi
      exec @RUST_BASE@/bin/@TOOL@ "''${args[@]}"
      EOF
        substituteInPlace "$out/bin/$tool" \
          --replace-fail '@BASH@' '${final.bash}/bin/bash' \
          --replace-fail '@SPECS@' '${armSpecs}' \
          --replace-fail '@SYSROOT@' "$out" \
          --replace-fail '@RUST_BASE@' '${rustBase}' \
          --replace-fail '@TOOL@' "$tool"
        chmod +x "$out/bin/$tool"
      done
    '';
  };
  rustPkgs = import inputs.nixpkgs {
    inherit (pkgs.stdenv.hostPlatform) system;
    overlays = [(import inputs.rust-overlay) armNoFpOverlay];
  };
  rust = rustPkgs.rust-arm-no-fp;
  platform = pkgs.makeRustPlatform {cargo = rustPkgs.rust-arm-base; rustc = rustPkgs.rust-arm-base;};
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
  env.RUSTC = "${rust}/bin/rustc";
  env.RUSTDOC = "${rust}/bin/rustdoc";
  env.RUSTC_WRAPPER = "";
}
