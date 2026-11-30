use crate::{
    schedule::SchedulePhase,
    shaper::{LatencyStep, LinuxTcShaper, TrafficShaper},
};
use std::{
    fmt,
    io::Write,
    process::{Command, Stdio},
};

#[derive(Debug, Eq, PartialEq)]
pub struct FirewallError(pub String);
impl fmt::Display for FirewallError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "firewall operation failed: {}", self.0)
    }
}
impl std::error::Error for FirewallError {}

/// Applies the global forwarding policy. Implementations must make this update
/// atomically so traffic never sees a partially-installed rule set.
pub trait Firewall {
    fn set_global_block(
        &mut self,
        blocked: bool,
        exempt_macs: &[String],
    ) -> Result<(), FirewallError>;
    fn apply_phase(
        &mut self,
        phase: SchedulePhase,
        exempt_macs: &[String],
    ) -> Result<(), FirewallError> {
        self.set_global_block(phase == SchedulePhase::Rest, exempt_macs)
    }
    fn teardown(&mut self) -> Result<(), FirewallError> {
        self.set_global_block(false, &[])
    }
    fn diagnostic(&self) -> Result<String, FirewallError> {
        Ok("firewall policy reconciled".into())
    }
    fn shaper_available(&self) -> bool {
        false
    }
}

/// Firewall backend for OpenWrt's nftables stack with optional `tc` Wind-Down shaping.
///
/// Blocking rules live in `table inet eudormia`, replaced atomically via `nft -f -`.
/// Persistent DNS-populated domain sets (`high_dopamine_v4`, `high_dopamine_v6`)
/// and Wind-Down `meta priority` rules live in `table inet eudormia_sets`, where
/// only the chain is flushed so `dnsmasq-full` `nftset` entries survive transitions.
pub struct NftablesFirewall {
    lan_interface: String,
    wan_interface: String,
    nft_path: String,
    shaper: LinuxTcShaper,
}

impl NftablesFirewall {
    /// Uses the conventional OpenWrt device names. Routers with different
    /// device names should use [`Self::new`].
    pub fn openwrt() -> Self {
        Self::new("br-lan", "wan")
    }

    pub fn new(lan_interface: impl Into<String>, wan_interface: impl Into<String>) -> Self {
        let lan_interface = lan_interface.into();
        let wan_interface = wan_interface.into();
        let shaper = LinuxTcShaper::detect(&wan_interface);
        Self {
            lan_interface,
            wan_interface,
            nft_path: "nft".into(),
            shaper,
        }
    }

    pub fn with_shaper(mut self, shaper: LinuxTcShaper) -> Self {
        self.shaper = shaper;
        self
    }

    pub fn shaper(&self) -> &LinuxTcShaper {
        &self.shaper
    }

    #[cfg(test)]
    fn ruleset(&self, blocked: bool, exempt_macs: &[String]) -> String {
        let phase = if blocked {
            SchedulePhase::Rest
        } else {
            SchedulePhase::Normal
        };
        self.ruleset_for_phase(phase, exempt_macs)
    }

    pub fn ruleset_for_phase(&self, phase: SchedulePhase, exempt_macs: &[String]) -> String {
        // Interface names are supplied by the local administrator, but nft
        // strings cannot contain quotes or newlines. Rejecting them prevents
        // configuration from becoming nft source injection.
        let lan = nft_string(&self.lan_interface).expect("validated before nft invocation");
        let wan = nft_string(&self.wan_interface).expect("validated before nft invocation");
        let exempt_macs_list = exempt_macs
            .iter()
            .map(|mac| nft_string(mac).expect("validated before nft invocation"))
            .collect::<Vec<_>>()
            .join(", ");

        let mut script = String::from(
            "table inet eudormia_sets {\n\
             \x20   set high_dopamine_v4 { type ipv4_addr; flags timeout; timeout 24h; }\n\
             \x20   set high_dopamine_v6 { type ipv6_addr; flags timeout; timeout 24h; }\n\
             \x20   set exempt_macs { type ether_addr; }\n\
             \x20   chain wind_down {\n\
             \x20       type filter hook forward priority filter - 2; policy accept;\n\
             \x20   }\n\
             }\n\
             flush set inet eudormia_sets exempt_macs\n\
             flush chain inet eudormia_sets wind_down\n",
        );

        if let SchedulePhase::WindDown { step } = phase {
            let latency = LatencyStep::for_step(step);
            if !exempt_macs.is_empty() {
                script.push_str(&format!(
                    "add element inet eudormia_sets exempt_macs {{ {exempt_macs_list} }}\n"
                ));
                script.push_str(&format!(
                    "add rule inet eudormia_sets wind_down iifname {lan} oifname {wan} ether saddr @exempt_macs meta priority set 1:1 counter accept comment \"eudormia wind-down MAC exemption\"\n"
                ));
            }
            script.push_str(&format!(
                "add rule inet eudormia_sets wind_down iifname {lan} oifname {wan} ip daddr @high_dopamine_v4 meta priority set 1:3 counter accept comment \"eudormia wind-down high-dopamine v4\"\n"
            ));
            script.push_str(&format!(
                "add rule inet eudormia_sets wind_down iifname {lan} oifname {wan} ip6 daddr @high_dopamine_v6 meta priority set 1:3 counter accept comment \"eudormia wind-down high-dopamine v6\"\n"
            ));
            if latency.general_delay_ms > 0 {
                script.push_str(&format!(
                    "add rule inet eudormia_sets wind_down iifname {lan} oifname {wan} meta priority set 1:2 counter accept comment \"eudormia wind-down general\"\n"
                ));
            }
        }

        let rest_rules = if phase == SchedulePhase::Rest {
            format!(
                "        iifname {lan} oifname {wan} ether saddr @exempt_macs counter accept comment \"eudormia MAC exemption\"\n\
                 \x20       iifname {lan} oifname {wan} ether saddr @on_demand_active counter accept comment \"eudormia five-minute access\"\n\
                 \x20       iifname {lan} oifname {wan} ether saddr @on_demand_cooldown counter drop comment \"eudormia ten-minute cooldown\"\n\
                 \x20       iifname {lan} oifname {wan} add @on_demand_active {{ ether saddr timeout 5m }} add @on_demand_cooldown {{ ether saddr timeout 15m }} counter accept comment \"eudormia on-demand access\"\n"
            )
        } else {
            String::new()
        };

        script.push_str(&format!(
            "destroy table inet eudormia\n\
             table inet eudormia {{\n\
             \x20   set exempt_macs {{ type ether_addr; elements = {{ {exempt_macs_list} }} }}\n\
             \x20   set on_demand_active {{ type ether_addr; flags dynamic,timeout; }}\n\
             \x20   set on_demand_cooldown {{ type ether_addr; flags dynamic,timeout; }}\n\
             \x20   chain forward {{\n\
             \x20       type filter hook forward priority filter - 1; policy accept;\n\
             {rest_rules}    }}\n\
             }}\n"
        ));
        script
    }

    fn apply_nft(&self, ruleset: &str) -> Result<(), FirewallError> {
        let mut child = Command::new(&self.nft_path)
            .args(["-f", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| FirewallError(format!("could not execute nft: {error}")))?;
        child
            .stdin
            .take()
            .expect("piped stdin")
            .write_all(ruleset.as_bytes())
            .map_err(|error| FirewallError(format!("could not send rules to nft: {error}")))?;
        let output = child
            .wait_with_output()
            .map_err(|error| FirewallError(format!("could not wait for nft: {error}")))?;
        if output.status.success() {
            Ok(())
        } else {
            Err(FirewallError(format!(
                "nft rejected Eudormia rules: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )))
        }
    }
}

impl Firewall for NftablesFirewall {
    fn set_global_block(
        &mut self,
        blocked: bool,
        exempt_macs: &[String],
    ) -> Result<(), FirewallError> {
        let phase = if blocked {
            SchedulePhase::Rest
        } else {
            SchedulePhase::Normal
        };
        self.apply_phase(phase, exempt_macs)
    }

    fn apply_phase(
        &mut self,
        phase: SchedulePhase,
        exempt_macs: &[String],
    ) -> Result<(), FirewallError> {
        if nft_string(&self.lan_interface).is_none()
            || nft_string(&self.wan_interface).is_none()
            || exempt_macs
                .iter()
                .any(|mac| !crate::config::is_mac_address(mac))
        {
            return Err(FirewallError(
                "interface names may not contain quotes, backslashes, or newlines".into(),
            ));
        }

        let requested = if matches!(phase, SchedulePhase::WindDown { .. })
            && !self.shaper.is_available()
        {
            SchedulePhase::Normal
        } else {
            phase
        };

        self.shaper
            .apply_phase(requested)
            .map_err(|error| FirewallError(error.to_string()))?;

        let effective = if matches!(requested, SchedulePhase::WindDown { .. })
            && !self.shaper.is_available()
        {
            SchedulePhase::Normal
        } else {
            requested
        };

        let ruleset = self.ruleset_for_phase(effective, exempt_macs);
        eprintln!(
            "eudormia: applying nftables policy: phase={effective:?}, exemptions={}",
            exempt_macs.len()
        );
        self.apply_nft(&ruleset)?;
        eprintln!("eudormia: nftables policy applied successfully");
        Ok(())
    }

    fn teardown(&mut self) -> Result<(), FirewallError> {
        self.shaper
            .teardown()
            .map_err(|error| FirewallError(error.to_string()))?;
        let _ = Command::new(&self.nft_path)
            .args(["flush", "chain", "inet", "eudormia_sets", "wind_down"])
            .output();
        let output = Command::new(&self.nft_path)
            .args(["delete", "table", "inet", "eudormia"])
            .output()
            .map_err(|e| FirewallError(format!("could not execute nft: {e}")))?;
        // A missing table is already a successful teardown from our point of view.
        if output.status.success()
            || String::from_utf8_lossy(&output.stderr).contains("No such file")
        {
            Ok(())
        } else {
            Err(FirewallError(format!(
                "could not remove Eudormia table: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )))
        }
    }

    fn diagnostic(&self) -> Result<String, FirewallError> {
        Ok(format!(
            "nftables policy reconciled for LAN {} to WAN {}; {}",
            self.lan_interface,
            self.wan_interface,
            self.shaper.diagnostic()
        ))
    }

    fn shaper_available(&self) -> bool {
        self.shaper.is_available()
    }
}

fn nft_string(value: &str) -> Option<String> {
    (!value.is_empty() && !value.contains(['"', '\\', '\n', '\r'])).then(|| format!("\"{value}\""))
}

/// In-memory firewall for tests and for wiring the controller without router I/O.
#[derive(Debug, Default)]
pub struct FakeFirewall {
    blocked: bool,
    phase: SchedulePhase,
    transitions: Vec<bool>,
    phase_transitions: Vec<SchedulePhase>,
    fail_next: Option<String>,
    exempt_macs: Vec<String>,
    teardowns: usize,
    shaper_available: bool,
}

impl FakeFirewall {
    pub fn with_shaper_available(mut self, available: bool) -> Self {
        self.shaper_available = available;
        self
    }
    pub fn is_blocked(&self) -> bool {
        self.blocked
    }
    pub fn phase(&self) -> SchedulePhase {
        self.phase
    }
    pub fn transitions(&self) -> &[bool] {
        &self.transitions
    }
    pub fn phase_transitions(&self) -> &[SchedulePhase] {
        &self.phase_transitions
    }
    pub fn fail_next(&mut self, message: impl Into<String>) {
        self.fail_next = Some(message.into());
    }
    pub fn exempt_macs(&self) -> &[String] {
        &self.exempt_macs
    }
    pub fn teardowns(&self) -> usize {
        self.teardowns
    }
}

impl Firewall for FakeFirewall {
    fn set_global_block(
        &mut self,
        blocked: bool,
        exempt_macs: &[String],
    ) -> Result<(), FirewallError> {
        let phase = if blocked {
            SchedulePhase::Rest
        } else {
            SchedulePhase::Normal
        };
        self.apply_phase(phase, exempt_macs)
    }
    fn apply_phase(
        &mut self,
        phase: SchedulePhase,
        exempt_macs: &[String],
    ) -> Result<(), FirewallError> {
        if let Some(message) = self.fail_next.take() {
            return Err(FirewallError(message));
        }
        let blocked = phase == SchedulePhase::Rest;
        self.blocked = blocked;
        self.phase = phase;
        self.exempt_macs = exempt_macs.to_vec();
        self.transitions.push(blocked);
        self.phase_transitions.push(phase);
        Ok(())
    }
    fn teardown(&mut self) -> Result<(), FirewallError> {
        self.teardowns += 1;
        self.blocked = false;
        self.phase = SchedulePhase::Normal;
        Ok(())
    }
    fn diagnostic(&self) -> Result<String, FirewallError> {
        Ok(format!(
            "fake firewall: blocked={}, phase={:?}",
            self.blocked, self.phase
        ))
    }
    fn shaper_available(&self) -> bool {
        self.shaper_available
    }
}

impl fmt::Display for FakeFirewall {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "fake firewall (blocked={}, phase={:?})",
            self.blocked, self.phase
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocked_ruleset_is_a_dedicated_lan_to_wan_rule() {
        let rules = NftablesFirewall::new("br-lan", "pppoe-wan")
            .ruleset(true, &["aa:bb:cc:dd:ee:ff".into()]);
        assert!(rules.contains("table inet eudormia_sets"));
        assert!(rules.contains("set high_dopamine_v4 { type ipv4_addr; flags timeout; timeout 24h; }"));
        assert!(rules.contains("set high_dopamine_v6 { type ipv6_addr; flags timeout; timeout 24h; }"));
        assert!(rules.contains("destroy table inet eudormia"));
        assert!(rules.contains("table inet eudormia"));
        assert!(rules.contains("iifname \"br-lan\" oifname \"pppoe-wan\""));
        assert!(rules.contains("priority filter - 1"));
        assert!(rules.contains("ether saddr @exempt_macs"));
        assert!(rules.contains("timeout 5m"));
        assert!(rules.contains("timeout 15m"));
    }

    #[test]
    fn allowed_ruleset_keeps_the_dedicated_hook_without_a_drop_rule() {
        let rules = NftablesFirewall::openwrt().ruleset(false, &[]);
        assert!(rules.contains("chain forward"));
        assert!(!rules.contains(" drop comment"));
        assert!(!rules.contains("meta priority set"));
    }

    #[test]
    fn wind_down_ruleset_marks_high_dopamine_and_general_priorities() {
        let fw = NftablesFirewall::new("br-lan", "pppoe-wan");
        let step1 = fw.ruleset_for_phase(
            SchedulePhase::WindDown { step: 1 },
            &["aa:bb:cc:dd:ee:ff".into()],
        );
        assert!(step1.contains("table inet eudormia_sets"));
        assert!(!step1.contains("destroy table inet eudormia_sets"));
        assert!(step1.contains("ether saddr @exempt_macs meta priority set 1:1"));
        assert!(step1.contains("ip daddr @high_dopamine_v4 meta priority set 1:3"));
        assert!(step1.contains("ip6 daddr @high_dopamine_v6 meta priority set 1:3"));
        assert!(!step1.contains("meta priority set 1:2"));

        let step2 = fw.ruleset_for_phase(SchedulePhase::WindDown { step: 2 }, &[]);
        assert!(step2.contains("ip daddr @high_dopamine_v4 meta priority set 1:3"));
        assert!(step2.contains("meta priority set 1:2"));
    }

    #[test]
    fn rejects_unsafe_interface_names() {
        assert!(nft_string("wan\"; flush ruleset").is_none());
    }

    #[test]
    fn one_off_sets_allow_packet_path_updates() {
        let rules = NftablesFirewall::openwrt().ruleset(true, &[]);
        assert!(rules.contains("set on_demand_active { type ether_addr; flags dynamic,timeout; }"));
        assert!(
            rules.contains("set on_demand_cooldown { type ether_addr; flags dynamic,timeout; }")
        );
        assert!(rules.contains("timeout 5m"));
        assert!(rules.contains("timeout 15m"));
    }
}
