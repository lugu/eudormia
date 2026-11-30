#[cfg(target_os = "linux")]
use eudormia::{local_time_of_week, LinuxTimer};
use eudormia::{Config, ControlState, Controller, Interfaces, NftablesFirewall, WebAction};
#[cfg(target_os = "linux")]
use std::os::fd::AsRawFd;
use std::{
    env, process,
    sync::{Arc, Mutex},
};

fn main() {
    let path = env::args()
        .nth(1)
        .unwrap_or_else(|| "/etc/eudormia.toml".into());
    match run(&path) {
        Ok(()) => {}
        Err(error) => {
            eprintln!("eudormia: {error}");
            process::exit(2);
        }
    }
}

#[cfg(target_os = "linux")]
fn run(path: &str) -> Result<(), Box<dyn std::error::Error>> {
    let config = Config::load(path)?;
    let schedule = config.schedule()?;
    let timer = LinuxTimer::new()?;
    let interfaces = Interfaces::detect()?;
    let flow_offloading_warning = eudormia::detect_flow_offloading() == Some(true);
    if flow_offloading_warning {
        eprintln!(
            "eudormia: warning: OpenWrt flow_offloading is enabled; Wind-Down latency shaping may be bypassed. Disable it with: uci set firewall.@defaults[0].flow_offloading='0' && uci commit firewall && /etc/init.d/firewall restart"
        );
    }
    let firewall = NftablesFirewall::new(interfaces.lan, interfaces.wan);
    let mut initial = Controller::new(schedule, firewall, timer)
        .with_exempt_macs(config.exempt_macs().to_vec())
        .with_control(config.control.clone())
        .with_flow_offloading_warning(flow_offloading_warning);
    initial.reconcile_at(local_time_of_week()?, unix_now())?;
    let controller = Arc::new(Mutex::new(initial));
    let timer_fd = controller
        .lock()
        .map_err(|_| "controller lock poisoned")?
        .timer()
        .as_raw_fd();
    let web_controller = Arc::clone(&controller);
    let web_path = path.to_owned();
    std::thread::spawn(move || {
        if let Err(error) = eudormia::serve_web(web_path, config, move |next, action| {
            let mut controller = web_controller
                .lock()
                .map_err(|_| "controller lock poisoned".to_string())?;
            let now = local_time_of_week().map_err(|error| error.to_string())?;
            match action {
                WebAction::Schedule => controller
                    .replace_policy_at(
                        next.schedule().map_err(|e| e.to_string())?,
                        next.exempt_macs().to_vec(),
                        now,
                        unix_now(),
                    )
                    .map(|_| "Schedule active".into())
                    .map_err(|e| e.to_string()),
                WebAction::Pause | WebAction::Stop => controller
                    .set_control(next.control.clone(), now, unix_now())
                    .map(|_| "Control state applied".into())
                    .map_err(|e| e.to_string()),
                WebAction::Reset => controller
                    .reset_and_diagnose(now, unix_now())
                    .map_err(|e| e.to_string()),
                WebAction::Status => Ok(controller.status(now, unix_now()).to_json()),
            }
        }) {
            eprintln!("eudormia: web server stopped: {error}");
        }
    });
    loop {
        let mut event = libc::pollfd {
            fd: timer_fd,
            events: libc::POLLIN,
            revents: 0,
        };
        if unsafe { libc::poll(&mut event, 1, -1) } < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        if event.revents & libc::POLLIN != 0 {
            let mut controller = controller.lock().map_err(|_| "controller lock poisoned")?;
            // A concurrent UI update may have rearmed the timer after the
            // outer poll returned. Recheck while holding the controller lock
            // before doing the blocking read.
            let mut ready = libc::pollfd {
                fd: timer_fd,
                events: libc::POLLIN,
                revents: 0,
            };
            if unsafe { libc::poll(&mut ready, 1, 0) } < 0 {
                return Err(std::io::Error::last_os_error().into());
            }
            if ready.revents & libc::POLLIN != 0 {
                controller.timer().wait()?;
                let unix_now = unix_now();
                let expired_pause = matches!(controller.control(), ControlState::PausedUntil(until) if *until <= unix_now);
                controller.reconcile_at(local_time_of_week()?, unix_now)?;
                if expired_pause {
                    let mut persisted = Config::load(path)?;
                    if matches!(persisted.control, ControlState::PausedUntil(until) if until <= unix_now)
                    {
                        persisted.control = ControlState::Active;
                        persisted.save_atomic(path)?;
                        eprintln!("eudormia: pause expired; persisted active control state");
                    }
                }
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

#[cfg(not(target_os = "linux"))]
fn run(_path: &str) -> Result<(), Box<dyn std::error::Error>> {
    Err("Eudormia's runtime requires Linux timerfd".into())
}
