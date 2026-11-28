//! Traffic Control (`tc`) + `sch_netem` latency shaper for Wind-Down phases.
//!
//! Installs a 3-band `prio` root qdisc on the WAN egress interface:
//! - Band `1:1`: fast / exempt / educational traffic (`fq_codel`, 0 ms added delay).
//! - Band `1:2`: general traffic (`netem` with `limit 500`).
//! - Band `1:3`: high-dopamine traffic (`netem` with `limit 500`, higher delay).
//!
//! `nftables` classifies packets into bands via `meta priority set 1:2` or `1:3`.
//! When `tc` or `sch_netem` is unavailable, the shaper degrades cleanly to
//! Rest-only mode without failing controller reconciliation.

use crate::schedule::SchedulePhase;
use std::{fmt, fs, path::Path, process::Command};

/// Upper bound on queued packets inside `sch_netem` to protect low-RAM routers.
pub const NETEM_PACKET_LIMIT: u32 = 500;

#[derive(Debug, Eq, PartialEq)]
pub struct ShaperError(pub String);

impl fmt::Display for ShaperError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "traffic shaper operation failed: {}", self.0)
    }
}

impl std::error::Error for ShaperError {}

/// Delay and jitter parameters (in milliseconds) for one Wind-Down step.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LatencyStep {
    pub general_delay_ms: u32,
    pub general_jitter_ms: u32,
    pub high_dopamine_delay_ms: u32,
    pub high_dopamine_jitter_ms: u32,
}

impl LatencyStep {
    /// Returns the progressive latency targets for a Wind-Down step (`1..=4`).
    ///
    /// High-dopamine domains ramp immediately at step 1 while general traffic
    /// starts ramping at step 2.
    pub const fn for_step(step: u8) -> Self {
        match step {
            0 => Self {
                general_delay_ms: 0,
                general_jitter_ms: 0,
                high_dopamine_delay_ms: 0,
                high_dopamine_jitter_ms: 0,
            },
            1 => Self {
                general_delay_ms: 0,
                general_jitter_ms: 0,
                high_dopamine_delay_ms: 120,
                high_dopamine_jitter_ms: 15,
            },
            2 => Self {
                general_delay_ms: 120,
                general_jitter_ms: 15,
                high_dopamine_delay_ms: 350,
                high_dopamine_jitter_ms: 35,
            },
            3 => Self {
                general_delay_ms: 350,
                general_jitter_ms: 35,
                high_dopamine_delay_ms: 800,
                high_dopamine_jitter_ms: 80,
            },
            _ => Self {
                general_delay_ms: 800,
                general_jitter_ms: 80,
                high_dopamine_delay_ms: 1800,
                high_dopamine_jitter_ms: 150,
            },
        }
    }
}

/// Detected kernel and userspace capabilities for Wind-Down latency shaping.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ShaperCapabilities {
    pub tc_available: bool,
    pub netem_available: bool,
}

impl ShaperCapabilities {
    pub const fn wind_down_supported(self) -> bool {
        self.tc_available && self.netem_available
    }
}

/// Platform boundary for applying Wind-Down latency shaping.
pub trait TrafficShaper {
    fn is_available(&self) -> bool;
    fn apply_phase(&mut self, phase: SchedulePhase) -> Result<(), ShaperError>;
    fn teardown(&mut self) -> Result<(), ShaperError>;
    fn diagnostic(&self) -> String;
}

/// Validates a Linux network interface name before passing it to `tc`.
pub fn valid_interface_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 15
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}

/// Builds the exact `tc` argument lists that install the 3-band `prio` + `netem` tree.
pub fn install_commands(wan_interface: &str, step: LatencyStep) -> Vec<Vec<String>> {
    let limit = NETEM_PACKET_LIMIT.to_string();
    let mut commands = vec![
        vec![
            "qdisc".into(),
            "replace".into(),
            "dev".into(),
            wan_interface.into(),
            "root".into(),
            "handle".into(),
            "1:".into(),
            "prio".into(),
            "bands".into(),
            "3".into(),
            "priomap".into(),
            "0".into(),
            "0".into(),
            "0".into(),
            "0".into(),
            "0".into(),
            "0".into(),
            "0".into(),
            "0".into(),
            "0".into(),
            "0".into(),
            "0".into(),
            "0".into(),
            "0".into(),
            "0".into(),
            "0".into(),
            "0".into(),
        ],
        vec![
            "qdisc".into(),
            "replace".into(),
            "dev".into(),
            wan_interface.into(),
            "parent".into(),
            "1:1".into(),
            "handle".into(),
            "10:".into(),
            "fq_codel".into(),
        ],
    ];
    commands.push(netem_command(
        wan_interface,
        "1:2",
        "20:",
        step.general_delay_ms,
        step.general_jitter_ms,
        &limit,
    ));
    commands.push(netem_command(
        wan_interface,
        "1:3",
        "30:",
        step.high_dopamine_delay_ms,
        step.high_dopamine_jitter_ms,
        &limit,
    ));
    commands
}

/// Builds the `tc` argument list that removes the root qdisc on `wan_interface`.
pub fn teardown_command(wan_interface: &str) -> Vec<String> {
    vec![
        "qdisc".into(),
        "del".into(),
        "dev".into(),
        wan_interface.into(),
        "root".into(),
    ]
}

fn netem_command(
    wan_interface: &str,
    parent: &str,
    handle: &str,
    delay_ms: u32,
    jitter_ms: u32,
    limit: &str,
) -> Vec<String> {
    let mut args = vec![
        "qdisc".into(),
        "replace".into(),
        "dev".into(),
        wan_interface.into(),
        "parent".into(),
        parent.into(),
        "handle".into(),
        handle.into(),
        "netem".into(),
        "limit".into(),
        limit.into(),
        "delay".into(),
        format!("{delay_ms}ms"),
    ];
    if delay_ms > 0 && jitter_ms > 0 {
        args.push(format!("{jitter_ms}ms"));
    }
    args
}

/// Linux `tc` + `sch_netem` shaper with automatic capability detection and
/// graceful fallback to Rest-only mode.
pub struct LinuxTcShaper {
    wan_interface: String,
    tc_path: String,
    capabilities: ShaperCapabilities,
    active_step: Option<u8>,
}

impl LinuxTcShaper {
    pub fn detect(wan_interface: impl Into<String>) -> Self {
        let wan_interface = wan_interface.into();
        let capabilities = probe_capabilities("tc");
        if !capabilities.wind_down_supported() {
            eprintln!(
                "eudormia: tc/sch_netem unavailable (tc={}, sch_netem={}); falling back to Rest-only mode",
                capabilities.tc_available, capabilities.netem_available
            );
        }
        Self {
            wan_interface,
            tc_path: "tc".into(),
            capabilities,
            active_step: None,
        }
    }

    pub fn with_capabilities(
        wan_interface: impl Into<String>,
        capabilities: ShaperCapabilities,
    ) -> Self {
        Self {
            wan_interface: wan_interface.into(),
            tc_path: "tc".into(),
            capabilities,
            active_step: None,
        }
    }

    pub fn capabilities(&self) -> ShaperCapabilities {
        self.capabilities
    }

    fn run_tc(&self, args: &[String]) -> Result<std::process::Output, ShaperError> {
        Command::new(&self.tc_path)
            .args(args)
            .output()
            .map_err(|error| ShaperError(format!("could not execute {}: {error}", self.tc_path)))
    }
}

impl TrafficShaper for LinuxTcShaper {
    fn is_available(&self) -> bool {
        self.capabilities.wind_down_supported()
    }

    fn apply_phase(&mut self, phase: SchedulePhase) -> Result<(), ShaperError> {
        if !valid_interface_name(&self.wan_interface) {
            return Err(ShaperError(format!(
                "invalid WAN interface name {:?}",
                self.wan_interface
            )));
        }
        match phase {
            SchedulePhase::WindDown { step } => {
                if !self.is_available() {
                    return Ok(());
                }
                let latency = LatencyStep::for_step(step);
                for args in install_commands(&self.wan_interface, latency) {
                    let output = match self.run_tc(&args) {
                        Ok(output) => output,
                        Err(error) => {
                            eprintln!(
                                "eudormia: tc execution failed ({error}); falling back to Rest-only mode"
                            );
                            self.capabilities.tc_available = false;
                            self.active_step = None;
                            return Ok(());
                        }
                    };
                    if !output.status.success() {
                        let stderr = String::from_utf8_lossy(&output.stderr);
                        if is_missing_netem_error(&stderr) {
                            eprintln!(
                                "eudormia: sch_netem unavailable ({}); falling back to Rest-only mode",
                                stderr.trim()
                            );
                            self.capabilities.netem_available = false;
                            self.active_step = None;
                            return Ok(());
                        }
                        return Err(ShaperError(format!(
                            "tc {} failed: {}",
                            args.join(" "),
                            stderr.trim()
                        )));
                    }
                }
                self.active_step = Some(step);
                Ok(())
            }
            SchedulePhase::Normal | SchedulePhase::Rest => {
                if self.active_step.is_some() {
                    self.teardown()?;
                }
                Ok(())
            }
        }
    }

    fn teardown(&mut self) -> Result<(), ShaperError> {
        self.active_step = None;
        if !self.is_available() {
            return Ok(());
        }
        if !valid_interface_name(&self.wan_interface) {
            return Err(ShaperError(format!(
                "invalid WAN interface name {:?}",
                self.wan_interface
            )));
        }
        let args = teardown_command(&self.wan_interface);
        let output = self.run_tc(&args)?;
        let stderr = String::from_utf8_lossy(&output.stderr);
        if output.status.success() || is_missing_qdisc_error(&stderr) {
            Ok(())
        } else {
            Err(ShaperError(format!(
                "could not remove tc root qdisc on {}: {}",
                self.wan_interface,
                stderr.trim()
            )))
        }
    }

    fn diagnostic(&self) -> String {
        if !self.is_available() {
            return format!(
                "tc shaper: Rest-only fallback (tc={}, sch_netem={})",
                self.capabilities.tc_available, self.capabilities.netem_available
            );
        }
        match self.active_step {
            Some(step) => {
                let latency = LatencyStep::for_step(step);
                format!(
                    "tc shaper: active on {} (step={}, general={}ms, high_dopamine={}ms, limit={})",
                    self.wan_interface,
                    step,
                    latency.general_delay_ms,
                    latency.high_dopamine_delay_ms,
                    NETEM_PACKET_LIMIT
                )
            }
            None => format!("tc shaper: ready on {} (idle)", self.wan_interface),
        }
    }
}

fn probe_capabilities(tc_path: &str) -> ShaperCapabilities {
    let tc_available = Command::new(tc_path)
        .arg("-V")
        .output()
        .is_ok_and(|output| output.status.success());
    let netem_available = tc_available && detect_sch_netem();
    ShaperCapabilities {
        tc_available,
        netem_available,
    }
}

fn detect_sch_netem() -> bool {
    if Path::new("/sys/module/sch_netem").exists() {
        return true;
    }
    if fs::read_to_string("/proc/modules")
        .is_ok_and(|modules| modules.lines().any(|line| line.starts_with("sch_netem ")))
    {
        return true;
    }
    Command::new("modprobe")
        .args(["-n", "sch_netem"])
        .output()
        .is_ok_and(|output| output.status.success())
}

fn is_missing_qdisc_error(stderr: &str) -> bool {
    stderr.contains("No such file")
        || stderr.contains("Cannot delete qdisc with handle of zero")
        || stderr.contains("Invalid argument")
}

fn is_missing_netem_error(stderr: &str) -> bool {
    stderr.contains("Unknown qdisc")
        || stderr.contains("Specified qdisc kind is unknown")
        || stderr.contains("No such file or directory")
}

/// In-memory shaper for unit tests.
#[derive(Debug, Default)]
pub struct FakeShaper {
    available: bool,
    applied_phases: Vec<SchedulePhase>,
    teardowns: usize,
}

impl FakeShaper {
    pub fn available() -> Self {
        Self {
            available: true,
            applied_phases: Vec::new(),
            teardowns: 0,
        }
    }

    pub fn unavailable() -> Self {
        Self {
            available: false,
            applied_phases: Vec::new(),
            teardowns: 0,
        }
    }

    pub fn applied_phases(&self) -> &[SchedulePhase] {
        &self.applied_phases
    }

    pub fn teardowns(&self) -> usize {
        self.teardowns
    }
}

impl TrafficShaper for FakeShaper {
    fn is_available(&self) -> bool {
        self.available
    }

    fn apply_phase(&mut self, phase: SchedulePhase) -> Result<(), ShaperError> {
        if !self.available && matches!(phase, SchedulePhase::WindDown { .. }) {
            return Ok(());
        }
        self.applied_phases.push(phase);
        Ok(())
    }

    fn teardown(&mut self) -> Result<(), ShaperError> {
        self.teardowns += 1;
        Ok(())
    }

    fn diagnostic(&self) -> String {
        if self.available {
            "fake shaper: available".into()
        } else {
            "fake shaper: Rest-only fallback".into()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn install_commands_configure_prio_bands_and_netem_limit_500() {
        let step = LatencyStep::for_step(2);
        let cmds = install_commands("pppoe-wan", step);
        assert_eq!(cmds.len(), 4);
        assert_eq!(
            cmds[0][..10],
            ["qdisc", "replace", "dev", "pppoe-wan", "root", "handle", "1:", "prio", "bands", "3"]
        );
        assert_eq!(
            cmds[1],
            ["qdisc", "replace", "dev", "pppoe-wan", "parent", "1:1", "handle", "10:", "fq_codel"]
        );
        assert_eq!(
            cmds[2],
            [
                "qdisc", "replace", "dev", "pppoe-wan", "parent", "1:2", "handle", "20:", "netem",
                "limit", "500", "delay", "120ms", "15ms"
            ]
        );
        assert_eq!(
            cmds[3],
            [
                "qdisc", "replace", "dev", "pppoe-wan", "parent", "1:3", "handle", "30:", "netem",
                "limit", "500", "delay", "350ms", "35ms"
            ]
        );
    }

    #[test]
    fn step_one_delays_only_high_dopamine_band() {
        let step = LatencyStep::for_step(1);
        assert_eq!(step.general_delay_ms, 0);
        assert_eq!(step.high_dopamine_delay_ms, 120);
        let cmds = install_commands("wan", step);
        assert_eq!(
            cmds[2],
            [
                "qdisc", "replace", "dev", "wan", "parent", "1:2", "handle", "20:", "netem",
                "limit", "500", "delay", "0ms"
            ]
        );
        assert_eq!(
            cmds[3],
            [
                "qdisc", "replace", "dev", "wan", "parent", "1:3", "handle", "30:", "netem",
                "limit", "500", "delay", "120ms", "15ms"
            ]
        );
    }

    #[test]
    fn unavailable_shaper_falls_back_gracefully_to_rest_only() {
        let mut shaper = LinuxTcShaper::with_capabilities(
            "wan",
            ShaperCapabilities {
                tc_available: false,
                netem_available: false,
            },
        );
        assert!(!shaper.is_available());
        assert!(shaper.apply_phase(SchedulePhase::WindDown { step: 2 }).is_ok());
        assert!(shaper.teardown().is_ok());
        assert!(shaper.diagnostic().contains("Rest-only fallback"));
    }

    #[test]
    fn rejects_invalid_wan_interface_names() {
        assert!(!valid_interface_name(""));
        assert!(!valid_interface_name("-rf"));
        assert!(!valid_interface_name("wan; rm -rf /"));
        assert!(valid_interface_name("pppoe-wan"));
        assert!(valid_interface_name("eth0.100"));
    }
}
