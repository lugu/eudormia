use std::fmt;

pub const MINUTES_PER_DAY: u16 = 24 * 60;
pub const MINUTES_PER_WEEK: u16 = 7 * MINUTES_PER_DAY;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum Weekday {
    Monday,
    Tuesday,
    Wednesday,
    Thursday,
    Friday,
    Saturday,
    Sunday,
}

impl Weekday {
    pub const ALL: [Self; 7] = [
        Self::Monday,
        Self::Tuesday,
        Self::Wednesday,
        Self::Thursday,
        Self::Friday,
        Self::Saturday,
        Self::Sunday,
    ];

    pub const fn index(self) -> u16 {
        match self {
            Self::Monday => 0,
            Self::Tuesday => 1,
            Self::Wednesday => 2,
            Self::Thursday => 3,
            Self::Friday => 4,
            Self::Saturday => 5,
            Self::Sunday => 6,
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "monday" => Self::Monday,
            "tuesday" => Self::Tuesday,
            "wednesday" => Self::Wednesday,
            "thursday" => Self::Thursday,
            "friday" => Self::Friday,
            "saturday" => Self::Saturday,
            "sunday" => Self::Sunday,
            _ => return None,
        })
    }
}

impl fmt::Display for Weekday {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}",
            match self {
                Self::Monday => "monday",
                Self::Tuesday => "tuesday",
                Self::Wednesday => "wednesday",
                Self::Thursday => "thursday",
                Self::Friday => "friday",
                Self::Saturday => "saturday",
                Self::Sunday => "sunday",
            }
        )
    }
}

/// A local civil time, expressed as a minute inside a Monday-based week.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TimeOfWeek(u16);

impl TimeOfWeek {
    pub fn new(day: Weekday, hour: u8, minute: u8) -> Result<Self, ScheduleError> {
        if hour > 23 || minute > 59 {
            return Err(ScheduleError::InvalidTime { hour, minute });
        }
        Ok(Self(
            day.index() * MINUTES_PER_DAY + hour as u16 * 60 + minute as u16,
        ))
    }

    pub const fn minute_of_week(self) -> u16 {
        self.0
    }
    pub(crate) const fn from_week_minute(minute: u16) -> Self {
        Self(minute)
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BlockPeriod {
    pub days: Vec<Weekday>,
    pub start_minute: u16,
    pub end_minute: u16,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Schedule {
    /// Blocking state for every minute in a representative Monday-based week.
    blocked: [bool; MINUTES_PER_WEEK as usize],
}

impl Default for Schedule {
    fn default() -> Self {
        Self {
            blocked: [false; MINUTES_PER_WEEK as usize],
        }
    }
}

#[derive(Debug, Eq, PartialEq)]
pub enum ScheduleError {
    EmptyDays,
    EmptyOrFullDayPeriod,
    InvalidTime { hour: u8, minute: u8 },
}

impl fmt::Display for ScheduleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyDays => write!(f, "a block period must name at least one day"),
            Self::EmptyOrFullDayPeriod => {
                write!(f, "a block period may not have the same start and end time")
            }
            Self::InvalidTime { hour, minute } => {
                write!(f, "invalid local time {hour:02}:{minute:02}")
            }
        }
    }
}

impl std::error::Error for ScheduleError {}

impl Schedule {
    pub fn new(periods: &[BlockPeriod]) -> Result<Self, ScheduleError> {
        let mut schedule = Self::default();
        for period in periods {
            if period.days.is_empty() {
                return Err(ScheduleError::EmptyDays);
            }
            if period.start_minute >= MINUTES_PER_DAY || period.end_minute >= MINUTES_PER_DAY {
                return Err(ScheduleError::InvalidTime {
                    hour: 24,
                    minute: 0,
                });
            }
            if period.start_minute == period.end_minute {
                return Err(ScheduleError::EmptyOrFullDayPeriod);
            }
            for &day in &period.days {
                let start = day.index() * MINUTES_PER_DAY + period.start_minute;
                let length = if period.end_minute > period.start_minute {
                    period.end_minute - period.start_minute
                } else {
                    MINUTES_PER_DAY - period.start_minute + period.end_minute
                };
                for offset in 0..length {
                    schedule.blocked[((start + offset) % MINUTES_PER_WEEK) as usize] = true;
                }
            }
        }
        Ok(schedule)
    }

    pub fn is_blocked(&self, at: TimeOfWeek) -> bool {
        self.blocked[at.0 as usize]
    }

    /// Minutes until the next change in blocking state, wrapping to next week.
    /// Returns `None` for a schedule that is permanently allowed or blocked.
    pub fn minutes_until_change(&self, at: TimeOfWeek) -> Option<u16> {
        let state = self.is_blocked(at);
        for delta in 1..=MINUTES_PER_WEEK {
            let minute = ((at.0 + delta) % MINUTES_PER_WEEK) as usize;
            if self.blocked[minute] != state {
                return Some(delta);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weekday_period_has_exact_edges() {
        let schedule = Schedule::new(&[BlockPeriod {
            days: vec![Weekday::Monday],
            start_minute: 9 * 60,
            end_minute: 10 * 60,
        }])
        .unwrap();
        assert!(!schedule.is_blocked(TimeOfWeek::new(Weekday::Monday, 8, 59).unwrap()));
        assert!(schedule.is_blocked(TimeOfWeek::new(Weekday::Monday, 9, 0).unwrap()));
        assert!(!schedule.is_blocked(TimeOfWeek::new(Weekday::Monday, 10, 0).unwrap()));
        assert_eq!(
            schedule.minutes_until_change(TimeOfWeek::new(Weekday::Monday, 8, 30).unwrap()),
            Some(30)
        );
    }

    #[test]
    fn no_period_has_no_timer_edge() {
        assert_eq!(
            Schedule::default()
                .minutes_until_change(TimeOfWeek::new(Weekday::Sunday, 12, 0).unwrap()),
            None
        );
    }
}
