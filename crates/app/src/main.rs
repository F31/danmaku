//! Rust front door entry point.

mod boot;
mod console;
mod event_hub;
mod live_status;
mod managed;
mod platforms;
mod shared;

fn main() {
    boot::run();
}
