use crate::schedule::{BlockPeriod, Schedule, ScheduleError, Weekday};
use std::{
    fmt, fs, io,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Config {
    pub block: Vec<ConfigBlock>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConfigBlock {
    pub days: Vec<Weekday>,
    pub start: String,
    pub end: String,
}

struct JsonSchedule {
    blocks: Vec<JsonBlock>,
}
struct JsonBlock {
    days: Vec<String>,
    start: String,
    end: String,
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
            output.push_str(&format!(
                "start = {:?}\nend = {:?}\n\n",
                block.start, block.end
            ));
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
            });
        }
        let config = Self { block: blocks };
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
            output.push('}');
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
                });
                continue;
            }
            let block = active
                .as_mut()
                .ok_or_else(|| syntax(number + 1, "properties must appear inside [[block]]"))?;
            let (key, value) = line
                .split_once('=')
                .ok_or_else(|| syntax(number + 1, "expected key = value"))?;
            match key.trim() {
                "days" => block.days = parse_days(value.trim(), number + 1)?,
                "start" => block.start = parse_string(value.trim(), number + 1)?,
                "end" => block.end = parse_string(value.trim(), number + 1)?,
                other => return Err(syntax(number + 1, format!("unknown key {other:?}"))),
            }
        }
        if let Some(block) = active {
            config
                .block
                .push(require_block(block, input.lines().count())?);
        }
        Ok(config)
    }
    pub fn schedule(&self) -> Result<Schedule, ConfigError> {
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
            });
        }
        Schedule::new(&periods).map_err(|source| ConfigError::Schedule { index: 0, source })
    }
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
    let inner = value
        .strip_prefix('[')
        .and_then(|v| v.strip_suffix(']'))
        .ok_or_else(|| syntax(line, "days must be an array"))?;
    inner
        .split(',')
        .filter(|s| !s.trim().is_empty())
        .map(|day| {
            let name = parse_string(day.trim(), line)?;
            Weekday::parse(&name).ok_or_else(|| syntax(line, format!("unknown weekday {name:?}")))
        })
        .collect()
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
    parser.byte(b'{')?;
    parser.ws();
    if parser.string()? != "blocks" {
        return Err(parser.error("expected blocks property"));
    }
    parser.byte(b':')?;
    parser.byte(b'[')?;
    let mut blocks = Vec::new();
    parser.ws();
    if !parser.consume(b']') {
        loop {
            blocks.push(parser.block()?);
            if parser.consume(b']') {
                break;
            }
            parser.byte(b',')?;
        }
    }
    parser.byte(b'}')?;
    parser.ws();
    if parser.at != parser.input.len() {
        return Err(parser.error("trailing JSON data"));
    }
    Ok(JsonSchedule { blocks })
}

struct JsonParser<'a> {
    input: &'a [u8],
    at: usize,
}
impl JsonParser<'_> {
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
    fn block(&mut self) -> Result<JsonBlock, ConfigError> {
        self.byte(b'{')?;
        let mut days = None;
        let mut start = None;
        let mut end = None;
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
}
