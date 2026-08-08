//! OpenWrt interface discovery without configuration defaults.

use std::process::Command;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Interfaces {
    pub lan: String,
    pub wan: String,
}

#[derive(Debug)]
pub struct NetworkError(pub String);

impl std::fmt::Display for NetworkError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "network discovery failed: {}", self.0)
    }
}
impl std::error::Error for NetworkError {}

impl Interfaces {
    pub fn detect() -> Result<Self, NetworkError> {
        let wan = command_output("ip", &["route", "show", "default"]).and_then(|output| {
            parse_default_route(&output)
                .ok_or_else(|| NetworkError("no default route device".into()))
        })?;
        let lan = command_output("ubus", &["call", "network.interface.lan", "status"]).and_then(
            |output| {
                parse_lan_status(&output)
                    .ok_or_else(|| NetworkError("LAN status has no l3_device/device".into()))
            },
        )?;
        Ok(Self { lan, wan })
    }
}

fn command_output(program: &str, args: &[&str]) -> Result<String, NetworkError> {
    let output = Command::new(program)
        .args(args)
        .output()
        .map_err(|error| NetworkError(format!("could not execute {program}: {error}")))?;
    if !output.status.success() {
        return Err(NetworkError(format!(
            "{program} exited with {}",
            output.status
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

pub(crate) fn parse_default_route(output: &str) -> Option<String> {
    output.lines().find_map(|line| {
        let fields: Vec<_> = line.split_whitespace().collect();
        fields
            .windows(2)
            .find(|pair| pair[0] == "dev")
            .map(|pair| pair[1].to_owned())
    })
}

pub(crate) fn parse_lan_status(output: &str) -> Option<String> {
    ["l3_device", "device"]
        .into_iter()
        .find_map(|key| json_string(output, key))
}

fn json_string(input: &str, key: &str) -> Option<String> {
    let needle = format!("\"{key}\"");
    let value = input.find(&needle).and_then(|start| {
        input[start + needle.len()..]
            .split_once(':')
            .map(|(_, value)| value.trim_start())
    })?;
    let value = value.strip_prefix('"')?;
    value
        .split_once('"')
        .map(|(value, _)| value.to_owned())
        .filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_physical_wan_from_default_route() {
        assert_eq!(
            parse_default_route("default via 192.0.2.1 dev pppoe-wan proto static\n"),
            Some("pppoe-wan".into())
        );
    }
    #[test]
    fn prefers_l3_lan_device() {
        assert_eq!(
            parse_lan_status(r#"{ "device": "lan", "l3_device": "br-lan" }"#),
            Some("br-lan".into())
        );
    }
}
