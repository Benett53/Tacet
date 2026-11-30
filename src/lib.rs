//! Tacet — a gate between the microphone and the programs that record it.
//!
//! The binary is a thin shell around this library, so tests reach every
//! module without duplicating the module tree.

pub mod audio;
pub mod autostart;
pub mod config;
pub mod filter;
pub mod hotkeys;
pub mod identity;
pub mod instance;
pub mod notify;
pub mod pngutil;
pub mod tray;
pub mod ui;
pub mod update;
