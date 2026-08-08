#[cfg(target_os = "linux")]
use eudormia::{local_time_of_week, LinuxTimer};
use eudormia::{Config, Controller, Interfaces, NftablesFirewall};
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
    let firewall = NftablesFirewall::new(interfaces.lan, interfaces.wan);
    let mut initial =
        Controller::new(schedule, firewall, timer).with_exempt_macs(config.exempt_macs().to_vec());
    initial.start(local_time_of_week()?)?;
    let controller = Arc::new(Mutex::new(initial));
    let timer_fd = controller
        .lock()
        .map_err(|_| "controller lock poisoned")?
        .timer()
        .as_raw_fd();
    let web_controller = Arc::clone(&controller);
    let web_path = path.to_owned();
    std::thread::spawn(move || {
        if let Err(error) = eudormia::serve_web(web_path, config, move |next| {
            let schedule = next.schedule().map_err(|error| error.to_string())?;
            let mut controller = web_controller
                .lock()
                .map_err(|_| "controller lock poisoned".to_string())?;
            controller
                .replace_policy(
                    schedule,
                    next.exempt_macs().to_vec(),
                    local_time_of_week().map_err(|error| error.to_string())?,
                )
                .map_err(|error| error.to_string())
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
                controller.on_timer_fired(local_time_of_week()?)?;
            }
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn run(_path: &str) -> Result<(), Box<dyn std::error::Error>> {
    Err("Eudormia's runtime requires Linux timerfd".into())
}
