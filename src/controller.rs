use crate::{
    config::ControlState,
    firewall::Firewall,
    schedule::{Schedule, SchedulePhase, TimeOfWeek, MINUTES_PER_WEEK, WIND_DOWN_STEPS},
    timer::OneShotTimer,
};

/// Snapshot of live controller phase, traffic shaper mode, and OpenWrt warnings.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LiveStatus {
    pub phase: String,
    pub shaper: String,
    pub flow_offloading_warning: bool,
}

impl LiveStatus {
    pub fn to_json(&self) -> String {
        format!(
            "{{\"phase\":{},\"shaper\":{},\"flowOffloadingWarning\":{}}}",
            json_quote(&self.phase),
            json_quote(&self.shaper),
            self.flow_offloading_warning
        )
    }
}

fn json_quote(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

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
    control: ControlState,
    flow_offloading_warning: bool,
}

impl<F: Firewall, T: OneShotTimer> Controller<F, T> {
    pub fn new(schedule: Schedule, firewall: F, timer: T) -> Self {
        Self {
            schedule,
            exempt_macs: Vec::new(),
            firewall,
            timer,
            control: ControlState::Active,
            flow_offloading_warning: false,
        }
    }
    pub fn with_exempt_macs(mut self, exempt_macs: Vec<String>) -> Self {
        self.exempt_macs = exempt_macs;
        self
    }
    pub fn with_flow_offloading_warning(mut self, warning: bool) -> Self {
        self.flow_offloading_warning = warning;
        self
    }
    pub fn start(&mut self, now: TimeOfWeek) -> Result<(), ControllerError> {
        self.reconcile(now)
    }
    pub fn with_control(mut self, control: ControlState) -> Self {
        self.control = control;
        self
    }
    pub fn control(&self) -> &ControlState {
        &self.control
    }
    /// Returns the current live phase, traffic shaper mode, and OpenWrt warnings.
    pub fn status(&self, now: TimeOfWeek, unix_now: i64) -> LiveStatus {
        let phase = match self.control {
            ControlState::Stopped => "Stopped".into(),
            ControlState::PausedUntil(until) if until > unix_now => "Paused".into(),
            _ => match self.schedule.phase(now) {
                SchedulePhase::Normal => "Normal".into(),
                SchedulePhase::WindDown { step } => {
                    format!("Wind-Down (Step {step}/{WIND_DOWN_STEPS})")
                }
                SchedulePhase::Rest => "Rest".into(),
            },
        };
        let shaper = if self.firewall.shaper_available() {
            "active".into()
        } else {
            "Rest-only fallback".into()
        };
        LiveStatus {
            phase,
            shaper,
            flow_offloading_warning: self.flow_offloading_warning,
        }
    }
    /// Updates a persisted control mode. `unix_now` keeps a paused mode valid
    /// across restarts; its wake-up still uses the existing one-shot timer.
    pub fn set_control(
        &mut self,
        control: ControlState,
        now: TimeOfWeek,
        unix_now: i64,
    ) -> Result<(), ControllerError> {
        let previous = std::mem::replace(&mut self.control, control);
        if let Err(error) = self.reconcile_at(now, unix_now) {
            self.control = previous;
            let _ = self.reconcile_at(now, unix_now);
            return Err(error);
        }
        Ok(())
    }
    pub fn reconcile_at(&mut self, now: TimeOfWeek, unix_now: i64) -> Result<(), ControllerError> {
        if matches!(self.control, ControlState::PausedUntil(until) if until <= unix_now) {
            self.control = ControlState::Active;
        }
        self.reconcile_inner(now, unix_now)
    }
    pub fn reset_and_diagnose(
        &mut self,
        now: TimeOfWeek,
        unix_now: i64,
    ) -> Result<String, ControllerError> {
        self.firewall.teardown()?;
        self.reconcile_at(now, unix_now)?;
        Ok(self.firewall.diagnostic()?)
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
        self.replace_policy_at(schedule, exempt_macs, now, i64::MAX)
    }
    pub fn replace_policy_at(
        &mut self,
        schedule: Schedule,
        exempt_macs: Vec<String>,
        now: TimeOfWeek,
        unix_now: i64,
    ) -> Result<(), ControllerError> {
        let previous_schedule = std::mem::replace(&mut self.schedule, schedule);
        let previous_macs = std::mem::replace(&mut self.exempt_macs, exempt_macs);
        if let Err(error) = self.reconcile_at(now, unix_now) {
            self.schedule = previous_schedule;
            self.exempt_macs = previous_macs;
            let _ = self.reconcile_at(now, unix_now);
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
        self.reconcile_inner(now, i64::MAX)
    }
    fn reconcile_inner(&mut self, now: TimeOfWeek, unix_now: i64) -> Result<(), ControllerError> {
        let suspended = match self.control {
            ControlState::Stopped => true,
            ControlState::PausedUntil(until) => until > unix_now,
            ControlState::Active => false,
        };
        let phase = if suspended {
            SchedulePhase::Normal
        } else {
            self.schedule.phase(now)
        };
        eprintln!(
            "eudormia: reconcile schedule: phase={phase:?}, exemptions={}, minute_of_week={}",
            self.exempt_macs.len(),
            now.minute_of_week()
        );
        self.firewall.apply_phase(phase, &self.exempt_macs)?;
        let next = match self.control {
            ControlState::PausedUntil(until) if until > unix_now => {
                Some(((until - unix_now + 59) / 60) as u16)
            }
            ControlState::Stopped => None,
            _ => self.schedule.minutes_until_change(now),
        };
        match next {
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
            wind_down_minutes: 0,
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
    fn wind_down_steps_arm_one_timer_edge_per_step() {
        let schedule = Schedule::new(&[BlockPeriod {
            days: vec![Weekday::Monday],
            start_minute: 21 * 60,
            end_minute: 7 * 60,
            wind_down_minutes: 40,
        }])
        .unwrap();
        let mut controller =
            Controller::new(schedule, FakeFirewall::default(), FakeTimer::default());
        controller
            .start(TimeOfWeek::new(Weekday::Monday, 20, 0).unwrap())
            .unwrap();
        assert_eq!(controller.firewall().phase(), SchedulePhase::Normal);
        assert_eq!(
            controller.timer().deadline(),
            Some(TimeOfWeek::new(Weekday::Monday, 20, 20).unwrap())
        );

        controller
            .on_timer_fired(TimeOfWeek::new(Weekday::Monday, 20, 20).unwrap())
            .unwrap();
        assert_eq!(
            controller.firewall().phase(),
            SchedulePhase::WindDown { step: 1 }
        );
        assert_eq!(
            controller.timer().deadline(),
            Some(TimeOfWeek::new(Weekday::Monday, 20, 30).unwrap())
        );

        controller
            .on_timer_fired(TimeOfWeek::new(Weekday::Monday, 21, 0).unwrap())
            .unwrap();
        assert_eq!(controller.firewall().phase(), SchedulePhase::Rest);
        assert!(controller.firewall().is_blocked());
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
            wind_down_minutes: 0,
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
            wind_down_minutes: 0,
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
    #[test]
    fn pause_and_stop_override_schedule_without_polling() {
        let schedule = Schedule::new(&[BlockPeriod {
            days: vec![Weekday::Monday],
            start_minute: 0,
            end_minute: 60,
            wind_down_minutes: 0,
        }])
        .unwrap();
        let mut controller =
            Controller::new(schedule, FakeFirewall::default(), FakeTimer::default());
        let now = TimeOfWeek::new(Weekday::Monday, 0, 0).unwrap();
        controller
            .set_control(ControlState::PausedUntil(1_180), now, 100)
            .unwrap();
        assert!(!controller.firewall().is_blocked());
        assert_eq!(
            controller.timer().deadline(),
            Some(TimeOfWeek::new(Weekday::Monday, 0, 18).unwrap())
        );
        controller
            .set_control(ControlState::Stopped, now, 100)
            .unwrap();
        assert_eq!(controller.timer().deadline(), None);
    }

    #[test]
    fn reset_tears_down_then_reconciles_and_reports_diagnostic() {
        let schedule = Schedule::new(&[BlockPeriod {
            days: vec![Weekday::Monday],
            start_minute: 0,
            end_minute: 60,
            wind_down_minutes: 0,
        }])
        .unwrap();
        let mut controller =
            Controller::new(schedule, FakeFirewall::default(), FakeTimer::default());
        let report = controller
            .reset_and_diagnose(TimeOfWeek::new(Weekday::Monday, 0, 0).unwrap(), 0)
            .unwrap();
        assert_eq!(controller.firewall().teardowns(), 1);
        assert!(controller.firewall().is_blocked());
        assert!(report.contains("blocked=true"));
    }

    #[test]
    fn live_status_reports_phase_shaper_and_flow_offloading_warning() {
        let schedule = Schedule::new(&[BlockPeriod {
            days: vec![Weekday::Monday],
            start_minute: 21 * 60,
            end_minute: 7 * 60,
            wind_down_minutes: 40,
        }])
        .unwrap();
        let mut controller = Controller::new(
            schedule,
            FakeFirewall::default().with_shaper_available(true),
            FakeTimer::default(),
        )
        .with_flow_offloading_warning(true);

        let normal = controller.status(TimeOfWeek::new(Weekday::Monday, 20, 0).unwrap(), 100);
        assert_eq!(
            normal.to_json(),
            r#"{"phase":"Normal","shaper":"active","flowOffloadingWarning":true}"#
        );

        let wind_down = controller.status(TimeOfWeek::new(Weekday::Monday, 20, 35).unwrap(), 100);
        assert_eq!(
            wind_down.to_json(),
            r#"{"phase":"Wind-Down (Step 2/4)","shaper":"active","flowOffloadingWarning":true}"#
        );

        let rest = controller.status(TimeOfWeek::new(Weekday::Monday, 21, 0).unwrap(), 100);
        assert_eq!(
            rest.to_json(),
            r#"{"phase":"Rest","shaper":"active","flowOffloadingWarning":true}"#
        );

        controller
            .set_control(
                ControlState::PausedUntil(500),
                TimeOfWeek::new(Weekday::Monday, 21, 0).unwrap(),
                100,
            )
            .unwrap();
        let paused = controller.status(TimeOfWeek::new(Weekday::Monday, 21, 0).unwrap(), 100);
        assert_eq!(paused.phase, "Paused");

        let fallback_controller = Controller::new(
            Schedule::default(),
            FakeFirewall::default().with_shaper_available(false),
            FakeTimer::default(),
        );
        let fallback =
            fallback_controller.status(TimeOfWeek::new(Weekday::Monday, 12, 0).unwrap(), 100);
        assert_eq!(
            fallback.to_json(),
            r#"{"phase":"Normal","shaper":"Rest-only fallback","flowOffloadingWarning":false}"#
        );
    }
}
