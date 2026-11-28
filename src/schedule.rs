use std::fmt;

pub const MINUTES_PER_DAY: u16 = 24 * 60;
pub const MINUTES_PER_WEEK: u16 = 7 * MINUTES_PER_DAY;
pub const WIND_DOWN_STEPS: u8 = 4;

/// Policy phase active during a given minute of the week.
#[derive(Clone, Copy, Debug, Default, Eq, Ord, PartialEq, PartialOrd)]
pub enum SchedulePhase {
    #[default]
    Normal,
    /// Discrete progressive latency step (`1..=WIND_DOWN_STEPS`) before `Rest`.
    WindDown { step: u8 },
    /// Full rest period with 5-minute on-demand access and 10-minute cooldown.
    Rest,
}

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
    /// Optional Wind-Down duration in minutes immediately preceding `start_minute`.
    /// A value of `0` preserves Rest-only behavior.
    pub wind_down_minutes: u16,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Schedule {
    /// Active phase for every minute in a representative Monday-based week.
    phases: [SchedulePhase; MINUTES_PER_WEEK as usize],
}

impl Default for Schedule {
    fn default() -> Self {
        Self {
            phases: [SchedulePhase::Normal; MINUTES_PER_WEEK as usize],
        }
    }
}

#[derive(Debug, Eq, PartialEq)]
pub enum ScheduleError {
    EmptyDays,
    EmptyOrFullDayPeriod,
    InvalidTime { hour: u8, minute: u8 },
    InvalidWindDown(u16),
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
            Self::InvalidWindDown(minutes) => write!(
                f,
                "invalid wind_down_minutes {minutes}; must be less than {MINUTES_PER_DAY}"
            ),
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
            if period.wind_down_minutes >= MINUTES_PER_DAY {
                return Err(ScheduleError::InvalidWindDown(period.wind_down_minutes));
            }
            for &day in &period.days {
                let start = day.index() * MINUTES_PER_DAY + period.start_minute;
                let length = if period.end_minute > period.start_minute {
                    period.end_minute - period.start_minute
                } else {
                    MINUTES_PER_DAY - period.start_minute + period.end_minute
                };
                for offset in 0..length {
                    let minute = ((start + offset) % MINUTES_PER_WEEK) as usize;
                    schedule.phases[minute] = schedule.phases[minute].max(SchedulePhase::Rest);
                }
                if period.wind_down_minutes > 0 {
                    let wind_down_start =
                        (start + MINUTES_PER_WEEK - period.wind_down_minutes) % MINUTES_PER_WEEK;
                    for offset in 0..period.wind_down_minutes {
                        let step = ((offset as u32 * WIND_DOWN_STEPS as u32)
                            / period.wind_down_minutes as u32)
                            as u8
                            + 1;
                        let phase = SchedulePhase::WindDown {
                            step: step.min(WIND_DOWN_STEPS),
                        };
                        let minute = ((wind_down_start + offset) % MINUTES_PER_WEEK) as usize;
                        schedule.phases[minute] = schedule.phases[minute].max(phase);
                    }
                }
            }
        }
        Ok(schedule)
    }

    pub fn phase(&self, at: TimeOfWeek) -> SchedulePhase {
        self.phases[at.0 as usize]
    }

    pub fn is_blocked(&self, at: TimeOfWeek) -> bool {
        self.phase(at) == SchedulePhase::Rest
    }

    /// Minutes until the next change in schedule phase, wrapping to next week.
    /// Returns `None` for a schedule with a constant phase all week.
    pub fn minutes_until_change(&self, at: TimeOfWeek) -> Option<u16> {
        let state = self.phase(at);
        for delta in 1..=MINUTES_PER_WEEK {
            let minute = ((at.0 + delta) % MINUTES_PER_WEEK) as usize;
            if self.phases[minute] != state {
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
            wind_down_minutes: 0,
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

    #[test]
    fn wind_down_emits_discrete_steps_and_timer_edges() {
        let schedule = Schedule::new(&[BlockPeriod {
            days: vec![Weekday::Monday],
            start_minute: 21 * 60,
            end_minute: 7 * 60,
            wind_down_minutes: 40,
        }])
        .unwrap();
        assert_eq!(
            schedule.phase(TimeOfWeek::new(Weekday::Monday, 20, 19).unwrap()),
            SchedulePhase::Normal
        );
        assert_eq!(
            schedule.phase(TimeOfWeek::new(Weekday::Monday, 20, 20).unwrap()),
            SchedulePhase::WindDown { step: 1 }
        );
        assert_eq!(
            schedule.minutes_until_change(TimeOfWeek::new(Weekday::Monday, 20, 20).unwrap()),
            Some(10)
        );
        assert_eq!(
            schedule.phase(TimeOfWeek::new(Weekday::Monday, 20, 30).unwrap()),
            SchedulePhase::WindDown { step: 2 }
        );
        assert_eq!(
            schedule.phase(TimeOfWeek::new(Weekday::Monday, 20, 40).unwrap()),
            SchedulePhase::WindDown { step: 3 }
        );
        assert_eq!(
            schedule.phase(TimeOfWeek::new(Weekday::Monday, 20, 50).unwrap()),
            SchedulePhase::WindDown { step: 4 }
        );
        assert_eq!(
            schedule.phase(TimeOfWeek::new(Weekday::Monday, 21, 0).unwrap()),
            SchedulePhase::Rest
        );
        assert!(schedule.is_blocked(TimeOfWeek::new(Weekday::Monday, 21, 0).unwrap()));
        assert!(!schedule.is_blocked(TimeOfWeek::new(Weekday::Monday, 20, 50).unwrap()));
    }

    #[test]
    fn wind_down_wraps_across_week_boundary_and_rest_takes_precedence() {
        let schedule = Schedule::new(&[BlockPeriod {
            days: vec![Weekday::Monday],
            start_minute: 15,
            end_minute: 60,
            wind_down_minutes: 40,
        }])
        .unwrap();
        assert_eq!(
            schedule.phase(TimeOfWeek::new(Weekday::Sunday, 23, 35).unwrap()),
            SchedulePhase::WindDown { step: 1 }
        );
        assert_eq!(
            schedule.phase(TimeOfWeek::new(Weekday::Monday, 0, 14).unwrap()),
            SchedulePhase::WindDown { step: 4 }
        );
        assert_eq!(
            schedule.phase(TimeOfWeek::new(Weekday::Monday, 0, 15).unwrap()),
            SchedulePhase::Rest
        );
    }
}
