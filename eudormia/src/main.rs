#[cfg(target_os = "linux")]
use eudormia::{local_time_of_week, LinuxTimer};
use eudormia::{Config, Controller, Interfaces, NftablesFirewall};
use std::{env, process};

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
    let schedule = Config::load(path)?.schedule()?;
    let timer = LinuxTimer::new()?;
    let interfaces = Interfaces::detect()?;
    let firewall = NftablesFirewall::new(interfaces.lan, interfaces.wan);
    let mut controller = Controller::new(schedule, firewall, timer);
    controller.start(local_time_of_week()?)?;
    loop {
        controller.timer_mut().wait()?;
        controller.on_timer_fired(local_time_of_week()?)?;
    }
}

#[cfg(not(target_os = "linux"))]
fn run(_path: &str) -> Result<(), Box<dyn std::error::Error>> {
    Err("Eudormia's runtime requires Linux timerfd".into())
}
