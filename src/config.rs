use crate::{
    schedule::{BlockPeriod, Schedule, ScheduleError, Weekday},
    security,
};
use std::{
    fmt, fs, io,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Config {
    pub block: Vec<ConfigBlock>,
    /// Devices which always bypass scheduled and on-demand restrictions.
    /// Values are stored in canonical lower-case `aa:bb:cc:dd:ee:ff` form.
    pub exempt_macs: Vec<String>,
    /// Salted PIN verifier, never the PIN itself.
    pub pin_hash: Option<String>,
    /// `active`, `stopped`, or an absolute Unix timestamp for a pause.
    pub control: ControlState,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum ControlState {
    #[default]
    Active,
    Stopped,
    PausedUntil(i64),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConfigBlock {
    pub days: Vec<Weekday>,
    pub start: String,
    pub end: String,
    pub wind_down_minutes: u16,
}

struct JsonSchedule {
    blocks: Vec<JsonBlock>,
    exempt_macs: Vec<String>,
}
struct JsonBlock {
    days: Vec<String>,
    start: String,
    end: String,
    wind_down_minutes: u16,
}

#[derive(Debug)]
pub enum ConfigError {
    Read(std::io::Error),
    Write(io::Error),
    Toml {
        line: usize,
        message: String,
    },
    Schedule {
        index: usize,
        source: ScheduleError,
    },
    Time {
        index: usize,
        field: &'static str,
        value: String,
    },
    Mac {
        index: usize,
        value: String,
    },
    Pin(String),
    Control(String),
}
impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read(error) => write!(f, "could not read configuration: {error}"),
            Self::Write(error) => write!(f, "could not write configuration: {error}"),
            Self::Toml { line, message } => write!(f, "configuration line {line}: {message}"),
            Self::Schedule { index, source } => write!(f, "block {index}: {source}"),
            Self::Time {
                index,
                field,
                value,
            } => write!(
                f,
                "block {index}: invalid {field} time {value:?}; expected HH:MM"
            ),
            Self::Mac { index, value } => write!(
                f,
                "exempt MAC {index}: invalid address {value:?}; expected aa:bb:cc:dd:ee:ff"
            ),
            Self::Pin(message) => write!(f, "invalid PIN configuration: {message}"),
            Self::Control(message) => write!(f, "invalid control state: {message}"),
        }
    }
}
impl std::error::Error for ConfigError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Read(e) | Self::Write(e) => Some(e),
            Self::Schedule { source, .. } => Some(source),
            _ => None,
        }
    }
}

impl Config {
    pub fn load(path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        Self::parse(&fs::read_to_string(path).map_err(ConfigError::Read)?)
    }
    /// Writes atomically, so a reboot or a concurrent reader never observes a
    /// partially written schedule.
    pub fn save_atomic(&self, path: impl AsRef<Path>) -> Result<(), ConfigError> {
        self.schedule()?;
        let path = path.as_ref();
        let parent = path.parent().unwrap_or_else(|| Path::new("."));
        let name = path
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or("eudormia.toml");
        let temporary: PathBuf = parent.join(format!(".{name}.tmp-{}", std::process::id()));
        fs::write(&temporary, self.to_toml()).map_err(ConfigError::Write)?;
        fs::rename(&temporary, path).map_err(ConfigError::Write)
    }
    pub fn to_toml(&self) -> String {
        let mut output = String::new();
        if let Some(hash) = &self.pin_hash {
            output.push_str(&format!("pin_hash = {hash:?}\n"));
        }
        match self.control {
            ControlState::Active => {}
            ControlState::Stopped => output.push_str("control = \"stopped\"\n"),
            ControlState::PausedUntil(until) => {
                output.push_str(&format!("pause_until = {until}\n"))
            }
        }
        if self.pin_hash.is_some() || self.control != ControlState::Active {
            output.push('\n');
        }
        if !self.exempt_macs.is_empty() {
            output.push_str("exempt_macs = [");
            for (index, mac) in self.exempt_macs.iter().enumerate() {
                if index != 0 {
                    output.push_str(", ");
                }
                output.push_str(&format!("{mac:?}"));
            }
            output.push_str("]\n\n");
        }
        for block in &self.block {
            output.push_str("[[block]]\n");
            output.push_str("days = [");
            for (index, day) in block.days.iter().enumerate() {
                if index != 0 {
                    output.push_str(", ");
                }
                output.push('"');
                output.push_str(&day.to_string());
                output.push('"');
            }
            output.push_str("]\n");
            output.push_str(&format!("start = {:?}\nend = {:?}\n", block.start, block.end));
            if block.wind_down_minutes > 0 {
                output.push_str(&format!(
                    "wind_down_minutes = {}\n",
                    block.wind_down_minutes
                ));
            }
            output.push('\n');
        }
        output
    }
    pub fn from_json(input: &str) -> Result<Self, ConfigError> {
        let json = parse_json_schedule(input)?;
        let mut blocks = Vec::with_capacity(json.blocks.len());
        for (index, block) in json.blocks.into_iter().enumerate() {
            let days = block
                .days
                .into_iter()
                .map(|name| {
                    Weekday::parse(&name).ok_or_else(|| {
                        syntax(0, format!("block {index}: unknown weekday {name:?}"))
                    })
                })
                .collect::<Result<Vec<_>, _>>()?;
            blocks.push(ConfigBlock {
                days,
                start: block.start,
                end: block.end,
                wind_down_minutes: block.wind_down_minutes,
            });
        }
        let config = Self {
            block: blocks,
            exempt_macs: json.exempt_macs,
            pin_hash: None,
            control: ControlState::Active,
        };
        config.validate_macs()?;
        config.schedule()?;
        Ok(config)
    }
    pub fn to_json(&self) -> String {
        let mut output = String::from("{\"blocks\":[");
        for (index, block) in self.block.iter().enumerate() {
            if index != 0 {
                output.push(',');
            }
            output.push_str("{\"days\":[");
            for (day_index, day) in block.days.iter().enumerate() {
                if day_index != 0 {
                    output.push(',');
                }
                output.push_str(&json_string(&day.to_string()));
            }
            output.push_str("] ,\"start\":");
            output.push_str(&json_string(&block.start));
            output.push_str(",\"end\":");
            output.push_str(&json_string(&block.end));
            if block.wind_down_minutes > 0 {
                output.push_str(&format!(",\"windDownMinutes\":{}", block.wind_down_minutes));
            }
            output.push('}');
        }
        output.push_str("],\"exemptMacs\":[");
        for (index, mac) in self.exempt_macs.iter().enumerate() {
            if index != 0 {
                output.push(',');
            }
            output.push_str(&json_string(mac));
        }
        output.push_str("]}");
        output
    }
    /// Parses the intentionally small TOML subset used by Eudormia's configuration.
    pub fn parse(input: &str) -> Result<Self, ConfigError> {
        let mut config = Self::default();
        let mut active: Option<ConfigBlock> = None;
        for (number, raw) in input.lines().enumerate() {
            let line = raw.split('#').next().unwrap().trim();
            if line.is_empty() {
                continue;
            }
            if line == "[[block]]" {
                if let Some(block) = active.take() {
                    config.block.push(require_block(block, number + 1)?);
                }
                active = Some(ConfigBlock {
                    days: vec![],
                    start: String::new(),
                    end: String::new(),
                    wind_down_minutes: 0,
                });
                continue;
            }
            let (key, value) = line
                .split_once('=')
                .ok_or_else(|| syntax(number + 1, "expected key = value"))?;
            if active.is_none() {
                match key.trim() {
                    "exempt_macs" => {
                        config.exempt_macs = parse_strings(value.trim(), number + 1)?;
                        continue;
                    }
                    "pin_hash" => {
                        let value = parse_string(value.trim(), number + 1)?;
                        if !valid_pin_hash(&value) {
                            return Err(ConfigError::Pin("unsupported verifier".into()));
                        };
                        config.pin_hash = Some(value);
                        continue;
                    }
                    "pin" => {
                        let pin = parse_string(value.trim(), number + 1)?;
                        config.pin_hash = Some(security::hash_pin(&pin).map_err(ConfigError::Pin)?);
                        continue;
                    }
                    "control" => {
                        let value = parse_string(value.trim(), number + 1)?;
                        config.control = match value.as_str() {
                            "active" => ControlState::Active,
                            "stopped" => ControlState::Stopped,
                            _ => {
                                return Err(ConfigError::Control(
                                    "control must be active or stopped".into(),
                                ))
                            }
                        };
                        continue;
                    }
                    "pause_until" => {
                        let until = value.trim().parse().map_err(|_| {
                            ConfigError::Control(
                                "pause_until must be an integer Unix timestamp".into(),
                            )
                        })?;
                        config.control = ControlState::PausedUntil(until);
                        continue;
                    }
                    _ => {}
                }
            }
            let block = active
                .as_mut()
                .ok_or_else(|| syntax(number + 1, "properties must appear inside [[block]]"))?;
            match key.trim() {
                "days" => block.days = parse_days(value.trim(), number + 1)?,
                "start" => block.start = parse_string(value.trim(), number + 1)?,
                "end" => block.end = parse_string(value.trim(), number + 1)?,
                "wind_down_minutes" => {
                    block.wind_down_minutes = value.trim().parse().map_err(|_| {
                        syntax(number + 1, "wind_down_minutes must be a non-negative integer")
                    })?;
                }
                other => return Err(syntax(number + 1, format!("unknown key {other:?}"))),
            }
        }
        if let Some(block) = active {
            config
                .block
                .push(require_block(block, input.lines().count())?);
        }
        config.validate_macs()?;
        Ok(config)
    }
    pub fn schedule(&self) -> Result<Schedule, ConfigError> {
        self.validate_macs()?;
        let mut periods = Vec::with_capacity(self.block.len());
        for (index, block) in self.block.iter().enumerate() {
            let start_minute = parse_time(&block.start).ok_or_else(|| ConfigError::Time {
                index,
                field: "start",
                value: block.start.clone(),
            })?;
            let end_minute = parse_time(&block.end).ok_or_else(|| ConfigError::Time {
                index,
                field: "end",
                value: block.end.clone(),
            })?;
            periods.push(BlockPeriod {
                days: block.days.clone(),
                start_minute,
                end_minute,
                wind_down_minutes: block.wind_down_minutes,
            });
        }
        Schedule::new(&periods).map_err(|source| ConfigError::Schedule { index: 0, source })
    }
    pub fn exempt_macs(&self) -> &[String] {
        &self.exempt_macs
    }
    pub fn pin_hash(&self) -> Option<&str> {
        self.pin_hash.as_deref()
    }
    pub fn set_pin(&mut self, pin: Option<&str>) -> Result<(), ConfigError> {
        self.pin_hash = pin
            .map(security::hash_pin)
            .transpose()
            .map_err(ConfigError::Pin)?;
        Ok(())
    }
    fn validate_macs(&self) -> Result<(), ConfigError> {
        for (index, mac) in self.exempt_macs.iter().enumerate() {
            if !is_mac_address(mac) {
                return Err(ConfigError::Mac {
                    index,
                    value: mac.clone(),
                });
            }
        }
        Ok(())
    }
}
fn valid_pin_hash(value: &str) -> bool {
    let mut parts = value.split('$');
    parts.next() == Some("sha256")
        && parts
            .next()
            .and_then(|rounds| rounds.parse::<u32>().ok())
            .is_some_and(|rounds| (security::MIN_ROUNDS..=security::MAX_ROUNDS).contains(&rounds))
        && parts.next().is_some()
        && parts.next().is_some()
        && parts.next().is_none()
}
fn syntax(line: usize, message: impl Into<String>) -> ConfigError {
    ConfigError::Toml {
        line,
        message: message.into(),
    }
}
fn require_block(block: ConfigBlock, line: usize) -> Result<ConfigBlock, ConfigError> {
    if block.days.is_empty() || block.start.is_empty() || block.end.is_empty() {
        return Err(syntax(line, "each [[block]] requires days, start, and end"));
    }
    Ok(block)
}
fn parse_string(value: &str, line: usize) -> Result<String, ConfigError> {
    value
        .strip_prefix('"')
        .and_then(|v| v.strip_suffix('"'))
        .map(str::to_owned)
        .ok_or_else(|| syntax(line, "expected a quoted string"))
}
fn parse_days(value: &str, line: usize) -> Result<Vec<Weekday>, ConfigError> {
    parse_strings(value, line)?
        .into_iter()
        .map(|name| {
            Weekday::parse(&name).ok_or_else(|| syntax(line, format!("unknown weekday {name:?}")))
        })
        .collect()
}
fn parse_strings(value: &str, line: usize) -> Result<Vec<String>, ConfigError> {
    let inner = value
        .strip_prefix('[')
        .and_then(|v| v.strip_suffix(']'))
        .ok_or_else(|| syntax(line, "days must be an array"))?;
    inner
        .split(',')
        .filter(|s| !s.trim().is_empty())
        .map(|value| parse_string(value.trim(), line))
        .collect()
}
pub(crate) fn is_mac_address(value: &str) -> bool {
    value.len() == 17
        && value
            .split(':')
            .all(|part| part.len() == 2 && part.bytes().all(|c| c.is_ascii_hexdigit()))
}
fn parse_time(value: &str) -> Option<u16> {
    let (hours, minutes) = value.split_once(':')?;
    if hours.len() != 2 || minutes.len() != 2 {
        return None;
    }
    let hour: u16 = hours.parse().ok()?;
    let minute: u16 = minutes.parse().ok()?;
    (hour < 24 && minute < 60).then_some(hour * 60 + minute)
}

fn json_string(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

/// A deliberately small JSON reader for the public schedule document. Keeping
/// it here avoids pulling a general-purpose runtime into the router binary.
fn parse_json_schedule(input: &str) -> Result<JsonSchedule, ConfigError> {
    let mut parser = JsonParser {
        input: input.as_bytes(),
        at: 0,
    };
    let mut blocks = Vec::new();
    let mut exempt_macs = Vec::new();
    let mut seen_blocks = false;
    parser.byte(b'{')?;
    loop {
        if parser.consume(b'}') {
            break;
        }
        let key = parser.string()?;
        parser.byte(b':')?;
        match key.as_str() {
            "blocks" => {
                if seen_blocks {
                    return Err(parser.error("duplicate blocks property"));
                }
                seen_blocks = true;
                parser.byte(b'[')?;
                if !parser.consume(b']') {
                    loop {
                        blocks.push(parser.block()?);
                        if parser.consume(b']') {
                            break;
                        }
                        parser.byte(b',')?;
                    }
                }
            }
            "exemptMacs" => exempt_macs = parser.string_array()?,
            _ => return Err(parser.error("unknown schedule property")),
        }
        if parser.consume(b'}') {
            break;
        }
        parser.byte(b',')?;
    }
    if !seen_blocks {
        return Err(parser.error("missing blocks property"));
    }
    parser.ws();
    if parser.at != parser.input.len() {
        return Err(parser.error("trailing JSON data"));
    }
    Ok(JsonSchedule {
        blocks,
        exempt_macs,
    })
}

struct JsonParser<'a> {
    input: &'a [u8],
    at: usize,
}
impl JsonParser<'_> {
    fn string_array(&mut self) -> Result<Vec<String>, ConfigError> {
        self.byte(b'[')?;
        let mut values = Vec::new();
        if !self.consume(b']') {
            loop {
                values.push(self.string()?);
                if self.consume(b']') {
                    break;
                }
                self.byte(b',')?;
            }
        }
        Ok(values)
    }
    fn ws(&mut self) {
        while self.input.get(self.at).is_some_and(u8::is_ascii_whitespace) {
            self.at += 1;
        }
    }
    fn error(&self, message: impl Into<String>) -> ConfigError {
        syntax(0, format!("invalid JSON: {}", message.into()))
    }
    fn consume(&mut self, expected: u8) -> bool {
        self.ws();
        if self.input.get(self.at) == Some(&expected) {
            self.at += 1;
            true
        } else {
            false
        }
    }
    fn byte(&mut self, expected: u8) -> Result<(), ConfigError> {
        if self.consume(expected) {
            Ok(())
        } else {
            Err(self.error(format!("expected {:?}", expected as char)))
        }
    }
    fn string(&mut self) -> Result<String, ConfigError> {
        self.byte(b'\"')?;
        let mut value = String::new();
        while let Some(&byte) = self.input.get(self.at) {
            self.at += 1;
            match byte {
                b'\"' => return Ok(value),
                b'\\' => match self.input.get(self.at).copied() {
                    Some(b'\"') => {
                        value.push('"');
                        self.at += 1;
                    }
                    Some(b'\\') => {
                        value.push('\\');
                        self.at += 1;
                    }
                    Some(b'/') => {
                        value.push('/');
                        self.at += 1;
                    }
                    Some(b'n') => {
                        value.push('\n');
                        self.at += 1;
                    }
                    Some(b'r') => {
                        value.push('\r');
                        self.at += 1;
                    }
                    Some(b't') => {
                        value.push('\t');
                        self.at += 1;
                    }
                    _ => return Err(self.error("unsupported string escape")),
                },
                0..=31 => return Err(self.error("control character in string")),
                _ => value.push(byte as char),
            }
        }
        Err(self.error("unterminated string"))
    }
    fn u16_value(&mut self) -> Result<u16, ConfigError> {
        self.ws();
        let start = self.at;
        while self
            .input
            .get(self.at)
            .is_some_and(u8::is_ascii_digit)
        {
            self.at += 1;
        }
        if self.at == start {
            return Err(self.error("expected non-negative integer"));
        }
        std::str::from_utf8(&self.input[start..self.at])
            .ok()
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| self.error("integer out of range"))
    }
    fn block(&mut self) -> Result<JsonBlock, ConfigError> {
        self.byte(b'{')?;
        let mut days = None;
        let mut start = None;
        let mut end = None;
        let mut wind_down_minutes = 0;
        loop {
            self.ws();
            if self.consume(b'}') {
                break;
            }
            let key = self.string()?;
            self.byte(b':')?;
            match key.as_str() {
                "days" => {
                    self.byte(b'[')?;
                    let mut values = Vec::new();
                    if !self.consume(b']') {
                        loop {
                            values.push(self.string()?);
                            if self.consume(b']') {
                                break;
                            }
                            self.byte(b',')?;
                        }
                    }
                    days = Some(values);
                }
                "start" => start = Some(self.string()?),
                "end" => end = Some(self.string()?),
                "windDownMinutes" => wind_down_minutes = self.u16_value()?,
                _ => return Err(self.error("unknown block property")),
            }
            if self.consume(b'}') {
                break;
            }
            self.byte(b',')?;
        }
        Ok(JsonBlock {
            days: days.ok_or_else(|| self.error("block is missing days"))?,
            start: start.ok_or_else(|| self.error("block is missing start"))?,
            end: end.ok_or_else(|| self.error("block is missing end"))?,
            wind_down_minutes,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schedule::TimeOfWeek;
    #[test]
    fn parses_toml_and_overnight_periods() {
        let config = Config::parse(
            "[[block]]\ndays = [\"monday\", \"wednesday\"]\nstart = \"22:30\"\nend = \"06:15\"",
        )
        .unwrap();
        let schedule = config.schedule().unwrap();
        assert!(schedule.is_blocked(TimeOfWeek::new(Weekday::Monday, 23, 0).unwrap()));
        assert!(schedule.is_blocked(TimeOfWeek::new(Weekday::Tuesday, 6, 14).unwrap()));
        assert!(!schedule.is_blocked(TimeOfWeek::new(Weekday::Tuesday, 6, 15).unwrap()));
    }
    #[test]
    fn rejects_bad_time() {
        let config =
            Config::parse("[[block]]\ndays = [\"monday\"]\nstart = \"9:00\"\nend = \"10:00\"")
                .unwrap();
        assert!(matches!(config.schedule(), Err(ConfigError::Time { .. })));
    }
    #[test]
    fn atomically_saves_parseable_toml() {
        let path =
            std::env::temp_dir().join(format!("eudormia-config-{}.toml", std::process::id()));
        let config =
            Config::parse("[[block]]\ndays = [\"monday\"]\nstart = \"09:00\"\nend = \"10:00\"")
                .unwrap();
        config.save_atomic(&path).unwrap();
        assert_eq!(Config::load(&path).unwrap(), config);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn validates_and_round_trips_mac_exemptions() {
        let config = Config::parse(
            "exempt_macs = [\"aa:bb:cc:dd:ee:ff\"]\n\n[[block]]\ndays = [\"monday\"]\nstart = \"09:00\"\nend = \"10:00\"",
        )
        .unwrap();
        assert_eq!(config.exempt_macs(), ["aa:bb:cc:dd:ee:ff"]);
        assert_eq!(Config::from_json(&config.to_json()).unwrap(), config);
        assert!(Config::parse("exempt_macs = [\"not-a-mac\"]").is_err());
    }
    #[test]
    fn persists_hashed_pin_and_control_state() {
        let config = Config::parse("pin = \"1234\"\ncontrol = \"stopped\"").unwrap();
        assert!(config.pin_hash().is_some());
        assert_eq!(config.control, ControlState::Stopped);
        assert!(!config.to_toml().contains("1234"));
        assert_eq!(Config::parse(&config.to_toml()).unwrap(), config);
        let paused = Config::parse("pause_until = 12345").unwrap();
        assert_eq!(paused.control, ControlState::PausedUntil(12345));
    }
    #[test]
    fn parses_and_round_trips_optional_wind_down_minutes() {
        let config = Config::parse(
            "[[block]]\ndays = [\"monday\"]\nstart = \"21:00\"\nend = \"07:00\"\nwind_down_minutes = 45",
        )
        .unwrap();
        assert_eq!(config.block[0].wind_down_minutes, 45);
        assert_eq!(Config::parse(&config.to_toml()).unwrap(), config);
        assert_eq!(Config::from_json(&config.to_json()).unwrap(), config);
    }
}
