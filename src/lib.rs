//! Eudormia's Milestone 1 scheduling core.
//!
//! The core deliberately has no polling loop: it evaluates a schedule on start
//! and after each one-shot timer notification, then arms exactly one next edge.

pub mod config;
pub mod controller;
pub mod firewall;
pub mod network;
pub mod schedule;
pub mod security;
pub mod shaper;
pub mod timer;
pub mod web;

pub use config::{Config, ConfigError, ControlState};
pub use controller::{Controller, ControllerError, LiveStatus};
pub use firewall::{FakeFirewall, Firewall, FirewallError, NftablesFirewall};
pub use network::{detect_flow_offloading, parse_flow_offloading, Interfaces, NetworkError};
pub use schedule::{Schedule, ScheduleError, SchedulePhase, TimeOfWeek, Weekday, WIND_DOWN_STEPS};
pub use shaper::{
    FakeShaper, LatencyStep, LinuxTcShaper, ShaperCapabilities, ShaperError, TrafficShaper,
    NETEM_PACKET_LIMIT,
};
#[cfg(target_os = "linux")]
pub use timer::{local_time_of_week, LinuxTimer};
pub use timer::{FakeTimer, OneShotTimer, TimerError};
pub use web::{serve as serve_web, WebAction};
