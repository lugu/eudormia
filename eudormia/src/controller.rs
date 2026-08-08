use crate::{
    firewall::Firewall,
    schedule::{Schedule, TimeOfWeek, MINUTES_PER_WEEK},
    timer::OneShotTimer,
};

#[derive(Debug)]
pub enum ControllerError {
    Firewall(crate::firewall::FirewallError),
    Timer(crate::timer::TimerError),
}
impl std::fmt::Display for ControllerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Firewall(e) => e.fmt(f),
            Self::Timer(e) => e.fmt(f),
        }
    }
}
impl std::error::Error for ControllerError {}
impl From<crate::firewall::FirewallError> for ControllerError {
    fn from(e: crate::firewall::FirewallError) -> Self {
        Self::Firewall(e)
    }
}
impl From<crate::timer::TimerError> for ControllerError {
    fn from(e: crate::timer::TimerError) -> Self {
        Self::Timer(e)
    }
}

/// Couples schedule evaluation to firewall changes and a single next transition.
pub struct Controller<F, T> {
    schedule: Schedule,
    exempt_macs: Vec<String>,
    firewall: F,
    timer: T,
}

impl<F: Firewall, T: OneShotTimer> Controller<F, T> {
    pub fn new(schedule: Schedule, firewall: F, timer: T) -> Self {
        Self {
            schedule,
            exempt_macs: Vec::new(),
            firewall,
            timer,
        }
    }
    pub fn with_exempt_macs(mut self, exempt_macs: Vec<String>) -> Self {
        self.exempt_macs = exempt_macs;
        self
    }
    pub fn start(&mut self, now: TimeOfWeek) -> Result<(), ControllerError> {
        self.reconcile(now)
    }
    pub fn on_timer_fired(&mut self, now: TimeOfWeek) -> Result<(), ControllerError> {
        self.reconcile(now)
    }
    /// Replaces the active schedule and immediately applies its current state.
    pub fn replace_schedule(
        &mut self,
        schedule: Schedule,
        now: TimeOfWeek,
    ) -> Result<(), ControllerError> {
        let previous = std::mem::replace(&mut self.schedule, schedule);
        if let Err(error) = self.reconcile(now) {
            self.schedule = previous;
            // A firewall update can succeed before timer arming fails. Best
            // effort reconciliation restores the prior policy before the
            // caller reports the failed replacement.
            let _ = self.reconcile(now);
            return Err(error);
        }
        Ok(())
    }
    /// Replaces both schedule and MAC exemptions atomically from the caller's
    /// perspective, restoring the previous policy if application fails.
    pub fn replace_policy(
        &mut self,
        schedule: Schedule,
        exempt_macs: Vec<String>,
        now: TimeOfWeek,
    ) -> Result<(), ControllerError> {
        let previous_schedule = std::mem::replace(&mut self.schedule, schedule);
        let previous_macs = std::mem::replace(&mut self.exempt_macs, exempt_macs);
        if let Err(error) = self.reconcile(now) {
            self.schedule = previous_schedule;
            self.exempt_macs = previous_macs;
            let _ = self.reconcile(now);
            return Err(error);
        }
        Ok(())
    }
    pub fn firewall(&self) -> &F {
        &self.firewall
    }
    pub fn timer(&self) -> &T {
        &self.timer
    }
    pub fn timer_mut(&mut self) -> &mut T {
        &mut self.timer
    }
    pub fn into_parts(self) -> (F, T) {
        (self.firewall, self.timer)
    }

    fn reconcile(&mut self, now: TimeOfWeek) -> Result<(), ControllerError> {
        eprintln!(
            "eudormia: reconcile schedule: blocked={}, exemptions={}, minute_of_week={}",
            self.schedule.is_blocked(now),
            self.exempt_macs.len(),
            now.minute_of_week()
        );
        self.firewall
            .set_global_block(self.schedule.is_blocked(now), &self.exempt_macs)?;
        match self.schedule.minutes_until_change(now) {
            Some(delta) => self.timer.arm(TimeOfWeek::from_week_minute(
                (now.minute_of_week() + delta) % MINUTES_PER_WEEK,
            ))?,
            None => self.timer.disarm()?,
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        firewall::FakeFirewall,
        schedule::{BlockPeriod, Weekday},
        timer::FakeTimer,
    };

    #[test]
    fn arms_only_the_next_schedule_edge() {
        let schedule = Schedule::new(&[BlockPeriod {
            days: vec![Weekday::Monday],
            start_minute: 9 * 60,
            end_minute: 10 * 60,
        }])
        .unwrap();
        let mut controller =
            Controller::new(schedule, FakeFirewall::default(), FakeTimer::default());
        controller
            .start(TimeOfWeek::new(Weekday::Monday, 8, 30).unwrap())
            .unwrap();
        assert!(!controller.firewall().is_blocked());
        assert_eq!(
            controller.timer().deadline(),
            Some(TimeOfWeek::new(Weekday::Monday, 9, 0).unwrap())
        );
        controller
            .on_timer_fired(TimeOfWeek::new(Weekday::Monday, 9, 0).unwrap())
            .unwrap();
        assert!(controller.firewall().is_blocked());
        assert_eq!(
            controller.timer().deadline(),
            Some(TimeOfWeek::new(Weekday::Monday, 10, 0).unwrap())
        );
    }

    #[test]
    fn replacing_schedule_reconciles_immediately() {
        let mut controller = Controller::new(
            Schedule::default(),
            FakeFirewall::default(),
            FakeTimer::default(),
        );
        controller
            .start(TimeOfWeek::new(Weekday::Monday, 9, 30).unwrap())
            .unwrap();
        let replacement = Schedule::new(&[BlockPeriod {
            days: vec![Weekday::Monday],
            start_minute: 9 * 60,
            end_minute: 10 * 60,
        }])
        .unwrap();
        controller
            .replace_schedule(
                replacement,
                TimeOfWeek::new(Weekday::Monday, 9, 30).unwrap(),
            )
            .unwrap();
        assert!(controller.firewall().is_blocked());
        assert_eq!(
            controller.timer().deadline(),
            Some(TimeOfWeek::new(Weekday::Monday, 10, 0).unwrap())
        );
    }

    #[test]
    fn failed_schedule_replacement_restores_previous_firewall_state() {
        let mut timer = FakeTimer::default();
        timer.fail_next("timer failed");
        let replacement = Schedule::new(&[BlockPeriod {
            days: vec![Weekday::Monday],
            start_minute: 9 * 60,
            end_minute: 10 * 60,
        }])
        .unwrap();
        let mut controller = Controller::new(Schedule::default(), FakeFirewall::default(), timer);
        assert!(controller
            .replace_schedule(
                replacement,
                TimeOfWeek::new(Weekday::Monday, 9, 30).unwrap()
            )
            .is_err());
        assert!(!controller.firewall().is_blocked());
    }

    #[test]
    fn policy_replacement_applies_mac_exemptions() {
        let mut controller = Controller::new(
            Schedule::default(),
            FakeFirewall::default(),
            FakeTimer::default(),
        );
        controller
            .replace_policy(
                Schedule::default(),
                vec!["aa:bb:cc:dd:ee:ff".into()],
                TimeOfWeek::new(Weekday::Monday, 9, 30).unwrap(),
            )
            .unwrap();
        assert_eq!(controller.firewall().exempt_macs(), ["aa:bb:cc:dd:ee:ff"]);
    }
}
