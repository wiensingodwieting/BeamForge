//! Opt-in test entry points. The desktop binary retains its existing modules.
#![cfg(feature = "security-harness")]
// This test-only crate deliberately compiles the same modules as the binary;
// GUI-only entry points are not used by the harness.
#![allow(dead_code, unused_imports)]

mod config;
mod filesystem;
mod mods;
mod platform;
mod profiles;
pub mod security_harness;
