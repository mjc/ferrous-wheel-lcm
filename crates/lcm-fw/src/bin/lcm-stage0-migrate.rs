//! One-shot migrator for legacy Slot A.
#![cfg_attr(target_os = "none", no_std, no_main)]

#[cfg(not(target_os = "none"))]
fn main() {}

#[path = "../stage0_migrate.rs"]
mod migrator;
