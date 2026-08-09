use crate::schedule::TimeOfWeek;
#[cfg(target_os = "linux")]
use std::{
    io,
    mem::MaybeUninit,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
};

#[derive(Debug, Eq, PartialEq)]
pub struct TimerError(pub String);
impl std::fmt::Display for TimerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "timer operation failed: {}", self.0)
    }
}
impl std::error::Error for TimerError {}

/// A one-shot OS timer. The host event loop invokes the controller when it fires.
/// No periodic tick or sleep loop is part of this interface.
pub trait OneShotTimer {
    fn arm(&mut self, deadline: TimeOfWeek) -> Result<(), TimerError>;
    fn disarm(&mut self) -> Result<(), TimerError>;
}

/// Linux `timerfd` one-shot timer.  The caller waits on its file descriptor;
/// no periodic wakeup or sleep-based polling is used.
#[cfg(target_os = "linux")]
pub struct LinuxTimer {
    fd: OwnedFd,
}

#[cfg(target_os = "linux")]
impl LinuxTimer {
    pub fn new() -> Result<Self, TimerError> {
        let fd = unsafe { libc::timerfd_create(libc::CLOCK_REALTIME, libc::TFD_CLOEXEC) };
        if fd < 0 {
            return Err(os_error("could not create timerfd"));
        }
        Ok(Self {
            fd: unsafe { OwnedFd::from_raw_fd(fd) },
        })
    }

    /// Blocks until the currently armed one-shot timer expires.
    pub fn wait(&self) -> Result<(), TimerError> {
        let mut expirations = 0_u64;
        loop {
            let result = unsafe {
                libc::read(
                    self.fd.as_raw_fd(),
                    (&mut expirations as *mut u64).cast(),
                    std::mem::size_of::<u64>(),
                )
            };
            if result == std::mem::size_of::<u64>() as isize {
                return Ok(());
            }
            if result < 0 && io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(os_error("could not read timerfd"));
        }
    }
}

#[cfg(target_os = "linux")]
impl AsRawFd for LinuxTimer {
    fn as_raw_fd(&self) -> std::os::fd::RawFd {
        self.fd.as_raw_fd()
    }
}

#[cfg(target_os = "linux")]
impl OneShotTimer for LinuxTimer {
    fn arm(&mut self, deadline: TimeOfWeek) -> Result<(), TimerError> {
        let seconds = seconds_until(deadline)?;
        let spec = libc::itimerspec {
            it_interval: libc::timespec {
                tv_sec: 0,
                tv_nsec: 0,
            },
            it_value: libc::timespec {
                tv_sec: seconds,
                tv_nsec: 0,
            },
        };
        if unsafe { libc::timerfd_settime(self.fd.as_raw_fd(), 0, &spec, std::ptr::null_mut()) } < 0
        {
            return Err(os_error("could not arm timerfd"));
        }
        Ok(())
    }

    fn disarm(&mut self) -> Result<(), TimerError> {
        let spec = libc::itimerspec {
            it_interval: libc::timespec {
                tv_sec: 0,
                tv_nsec: 0,
            },
            it_value: libc::timespec {
                tv_sec: 0,
                tv_nsec: 0,
            },
        };
        if unsafe { libc::timerfd_settime(self.fd.as_raw_fd(), 0, &spec, std::ptr::null_mut()) } < 0
        {
            return Err(os_error("could not disarm timerfd"));
        }
        Ok(())
    }
}

/// Current local civil minute, suitable for the weekly schedule.
#[cfg(target_os = "linux")]
pub fn local_time_of_week() -> Result<TimeOfWeek, TimerError> {
    let now = unsafe { libc::time(std::ptr::null_mut()) };
    let local = local_tm(now)?;
    // libc uses Sunday=0; the schedule is Monday=0.
    let weekday = ((local.tm_wday + 6) % 7) as u16;
    Ok(TimeOfWeek::from_week_minute(
        weekday * 24 * 60 + local.tm_hour as u16 * 60 + local.tm_min as u16,
    ))
}

#[cfg(target_os = "linux")]
fn seconds_until(deadline: TimeOfWeek) -> Result<libc::time_t, TimerError> {
    let now = unsafe { libc::time(std::ptr::null_mut()) };
    let mut target = local_tm(now)?;
    let current_week_minute = ((target.tm_wday + 6) % 7) as u16 * 24 * 60
        + target.tm_hour as u16 * 60
        + target.tm_min as u16;
    let mut remaining_minutes =
        (deadline.minute_of_week() + 7 * 24 * 60 - current_week_minute) % (7 * 24 * 60);
    // `arm` is always given a future edge.  Keep this defensive fallback so a
    // caller cannot accidentally turn an equal civil time into an immediate
    // repeated firing.
    if remaining_minutes == 0 {
        remaining_minutes = 7 * 24 * 60;
    }
    let days = remaining_minutes / (24 * 60);
    target.tm_mday += days as i32;
    target.tm_hour = (deadline.minute_of_week() % (24 * 60) / 60) as i32;
    target.tm_min = (deadline.minute_of_week() % 60) as i32;
    target.tm_sec = 0;
    target.tm_isdst = -1;
    let when = unsafe { libc::mktime(&mut target) };
    if when == -1 {
        return Err(TimerError("could not convert local timer deadline".into()));
    }
    // A DST transition can normalize a civil minute.  Never leave a disarmed
    // timer behind if that normalization lands at or before the current time.
    Ok((when - now).max(1))
}

#[cfg(target_os = "linux")]
fn local_tm(time: libc::time_t) -> Result<libc::tm, TimerError> {
    let mut result = MaybeUninit::<libc::tm>::zeroed();
    if unsafe { libc::localtime_r(&time, result.as_mut_ptr()) }.is_null() {
        Err(os_error("could not read local time"))
    } else {
        Ok(unsafe { result.assume_init() })
    }
}

#[cfg(target_os = "linux")]
fn os_error(context: &str) -> TimerError {
    TimerError(format!("{context}: {}", io::Error::last_os_error()))
}

#[derive(Debug, Default)]
pub struct FakeTimer {
    deadline: Option<TimeOfWeek>,
    arms: Vec<TimeOfWeek>,
    fail_next: Option<String>,
}

impl FakeTimer {
    pub fn deadline(&self) -> Option<TimeOfWeek> {
        self.deadline
    }
    pub fn arms(&self) -> &[TimeOfWeek] {
        &self.arms
    }
    pub fn fail_next(&mut self, message: impl Into<String>) {
        self.fail_next = Some(message.into());
    }
}

impl OneShotTimer for FakeTimer {
    fn arm(&mut self, deadline: TimeOfWeek) -> Result<(), TimerError> {
        if let Some(message) = self.fail_next.take() {
            return Err(TimerError(message));
        }
        self.deadline = Some(deadline);
        self.arms.push(deadline);
        Ok(())
    }
    fn disarm(&mut self) -> Result<(), TimerError> {
        self.deadline = None;
        Ok(())
    }
}
