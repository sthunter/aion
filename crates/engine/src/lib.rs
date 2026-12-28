//! Core of Aion: library configuration, JavaScript sounds and patterns,
//! SuperCollider engines, and the types every command reports with.

// The tests in here use the same helpers as those in `tests`.
#[cfg(test)]
extern crate self as aion_engine;

pub mod analyze;
pub mod check;
pub mod config;
pub mod diagnostic;
pub mod engines;
pub mod export;
pub mod init;
pub mod js;
pub mod live;
pub mod master;
pub mod meter;
pub mod midi;
pub mod osc;
pub mod pattern;
pub mod play;
mod process;
mod reload;
pub mod render;
pub mod report;
pub mod sclang;
pub mod supercollider;
pub mod timeline;
pub mod wav;
