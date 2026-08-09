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
    fn teardown(&mut self) -> Result<(), FirewallError> {
        self.set_global_block(false, &[])
    }
    fn diagnostic(&self) -> Result<String, FirewallError> {
        Ok("firewall policy reconciled".into())
    }
}

/// Firewall backend for OpenWrt's nftables stack.
///
/// The rule lives in its own `inet eudormia` table, rather than editing
/// firewall4's generated table.  Replacing that small table through `nft -f`
/// is one transaction, so a state change cannot expose a partially-installed
/// policy.
pub struct NftablesFirewall {
    lan_interface: String,
    wan_interface: String,
    nft_path: String,
}

impl NftablesFirewall {
    /// Uses the conventional OpenWrt device names.  Routers with different
    /// device names should use [`Self::new`].
    pub fn openwrt() -> Self {
        Self::new("br-lan", "wan")
    }

    pub fn new(lan_interface: impl Into<String>, wan_interface: impl Into<String>) -> Self {
        Self {
            lan_interface: lan_interface.into(),
            wan_interface: wan_interface.into(),
            nft_path: "nft".into(),
        }
    }

    fn ruleset(&self, blocked: bool, exempt_macs: &[String]) -> String {
        // Interface names are supplied by the local administrator, but nft
        // strings cannot contain quotes or newlines.  Rejecting them prevents
        // configuration from becoming nft source injection.
        let lan = nft_string(&self.lan_interface).expect("validated before nft invocation");
        let wan = nft_string(&self.wan_interface).expect("validated before nft invocation");
        let exempt_macs = exempt_macs
            .iter()
            .map(|mac| nft_string(mac).expect("validated before nft invocation"))
            .collect::<Vec<_>>()
            .join(", ");
        let rule = if blocked {
            format!(
                "        iifname {lan} oifname {wan} ether saddr @exempt_macs counter accept comment \"eudormia MAC exemption\"\n        iifname {lan} oifname {wan} ether saddr @on_demand_active counter accept comment \"eudormia five-minute access\"\n        iifname {lan} oifname {wan} ether saddr @on_demand_cooldown counter drop comment \"eudormia ten-minute cooldown\"\n        iifname {lan} oifname {wan} add @on_demand_active {{ ether saddr timeout 5m }} add @on_demand_cooldown {{ ether saddr timeout 15m }} counter accept comment \"eudormia on-demand access\"\n"
            )
        } else {
            String::new()
        };
        format!(
            "destroy table inet eudormia\ntable inet eudormia {{\n    set exempt_macs {{ type ether_addr; elements = {{ {exempt_macs} }} }}\n    set on_demand_active {{ type ether_addr; flags dynamic,timeout; }}\n    set on_demand_cooldown {{ type ether_addr; flags dynamic,timeout; }}\n    chain forward {{\n        type filter hook forward priority filter - 1; policy accept;\n{rule}    }}\n}}\n"
        )
    }
}

impl Firewall for NftablesFirewall {
    fn set_global_block(
        &mut self,
        blocked: bool,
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
        let ruleset = self.ruleset(blocked, exempt_macs);
        eprintln!(
            "eudormia: applying nftables policy: blocked={blocked}, exemptions={}",
            exempt_macs.len()
        );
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
            eprintln!("eudormia: nftables policy applied successfully");
            Ok(())
        } else {
            Err(FirewallError(format!(
                "nft rejected Eudormia rules: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )))
        }
    }
    fn teardown(&mut self) -> Result<(), FirewallError> {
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
            "nftables policy reconciled for LAN {} to WAN {}",
            self.lan_interface, self.wan_interface
        ))
    }
}

fn nft_string(value: &str) -> Option<String> {
    (!value.is_empty() && !value.contains(['"', '\\', '\n', '\r'])).then(|| format!("\"{value}\""))
}

/// In-memory firewall for tests and for wiring the controller without router I/O.
#[derive(Debug, Default)]
pub struct FakeFirewall {
    blocked: bool,
    transitions: Vec<bool>,
    fail_next: Option<String>,
    exempt_macs: Vec<String>,
    teardowns: usize,
}

impl FakeFirewall {
    pub fn is_blocked(&self) -> bool {
        self.blocked
    }
    pub fn transitions(&self) -> &[bool] {
        &self.transitions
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
        if let Some(message) = self.fail_next.take() {
            return Err(FirewallError(message));
        }
        self.blocked = blocked;
        self.exempt_macs = exempt_macs.to_vec();
        self.transitions.push(blocked);
        Ok(())
    }
    fn teardown(&mut self) -> Result<(), FirewallError> {
        self.teardowns += 1;
        self.blocked = false;
        Ok(())
    }
    fn diagnostic(&self) -> Result<String, FirewallError> {
        Ok(format!("fake firewall: blocked={}", self.blocked))
    }
}

impl fmt::Display for FakeFirewall {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "fake firewall (blocked={})", self.blocked)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocked_ruleset_is_a_dedicated_lan_to_wan_rule() {
        let rules = NftablesFirewall::new("br-lan", "pppoe-wan")
            .ruleset(true, &["aa:bb:cc:dd:ee:ff".into()]);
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
