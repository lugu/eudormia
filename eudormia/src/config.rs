use crate::schedule::{BlockPeriod, Schedule, ScheduleError, Weekday};
use std::{fmt, fs, path::Path};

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

#[derive(Debug)]
pub enum ConfigError {
    Read(std::io::Error),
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
            Self::Read(e) => Some(e),
            Self::Schedule { source, .. } => Some(source),
            _ => None,
        }
    }
}

impl Config {
    pub fn load(path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        Self::parse(&fs::read_to_string(path).map_err(ConfigError::Read)?)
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
}
