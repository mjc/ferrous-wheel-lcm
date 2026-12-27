{pkgs, inputs, config, ...}: let
  armEmbedded =
    if builtins.hasAttr "gcc-arm-embedded-13" pkgs
    then pkgs."gcc-arm-embedded-13"
    else pkgs.gcc-arm-embedded;
  system = pkgs.stdenv.hostPlatform.system;
  rustPkgs = import inputs.nixpkgs {
    inherit system;
    overlays = [(import inputs.rust-overlay)];
  };
  rustToolchain = rustPkgs.rust-bin.stable."1.101.0".default.override {
    targets = ["thumbv6m-none-eabi" "thumbv7em-none-eabihf"];
    extensions = ["llvm-tools-preview" "rust-src"];
  };
in {
  languages.rust.enable = false;

  packages = with pkgs; [
    armEmbedded
    cargo-binutils
    cargo-nextest
    coreutils
    gcc
    git
    libclang.lib
    pkg-config
    unicorn
  ] ++ [rustToolchain];

  env.CARGO_TARGET_DIR = "${config.devenv.root}/target/devenv-rust-1.101.0";
  env.LIBCLANG_PATH = "${pkgs.libclang.lib}/lib";
  # The host Cargo config can point at a cross-worktree cache with incompatible rustc metadata.
  env.RUSTC_WRAPPER = "";
}
