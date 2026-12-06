//! danmaku-core — shared types and pure logic for the danmaku port.
//!
//! See `rust/DECISIONS.md` (ADR-001..010) and `rust/GLOSSARY.md`.

pub mod config;
pub mod event;
pub mod log;
pub mod platform;
pub mod runtime;
pub mod text;

pub use config::Config;
pub use event::{Envelope, Event, EventData};
pub use platform::Platform;
