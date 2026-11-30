//! Dependency-free HTTP UI, including optional PIN sessions.
use crate::{security, Config, ControlState};
use std::{
    collections::HashMap,
    env,
    fs::File,
    io::{self, Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const UI: &str = r#"<!doctype html><meta name=viewport content="width=device-width,initial-scale=1"><title>Eudormia</title><style>body{font:16px/1.45 system-ui,sans-serif;max-width:760px;margin:2rem auto;padding:0 1rem;color:#1f2933}input,button,textarea{margin:.2rem;padding:.35rem}input.wd{width:4.5rem}fieldset{margin:.6rem 0;border:1px solid #d9e2ec;border-radius:6px}.card{display:flex;flex-wrap:wrap;gap:.75rem;align-items:center;padding:.75rem 1rem;margin:.75rem 0;background:#f4f7f9;border:1px solid #d9e2ec;border-radius:6px}.pill{padding:.2rem .6rem;border-radius:999px;font-weight:600;background:#e4ecf2;color:#1f2933}.pill.wind{background:#fef3c7;color:#78350f}.pill.rest{background:#e0e7ff;color:#312e81}.pill.paused{background:#e5e7eb;color:#374151}.muted{color:#52606d;font-size:.95rem}.warn{padding:.75rem 1rem;margin:.75rem 0;background:#fffbeb;border:1px solid #f59e0b;border-radius:6px;color:#78350f;font-size:.92rem}code{font-family:ui-monospace,monospace;font-size:.88em}#status{min-height:1.5em;color:#334e68}</style><h1>Eudormia</h1><section id=login hidden><p>Enter administrator PIN</p><input id=pin inputmode=numeric maxlength=4 type=password><button onclick=signIn()>Sign in</button></section><section id=app hidden><div id=live class=card><span id=phase class=pill>Phase: ...</span><span id=shaper class=muted>Shaper: ...</span></div><div id=warn class=warn hidden>Warning: OpenWrt <code>flow_offloading</code> is enabled and may bypass Wind-Down latency shaping. Disable it with: <code>uci set firewall.@defaults[0].flow_offloading='0' &amp;&amp; uci commit firewall &amp;&amp; /etc/init.d/firewall restart</code></div><h2>Schedule</h2><main id=blocks></main><fieldset><legend>Always allowed MAC addresses</legend><textarea id=macs rows=4 cols=30></textarea></fieldset><p><button id=add>Add block</button><button id=save>Save schedule</button></p><h2>System control</h2><p><button onclick=act('pause')>Pause 3 hours</button><button onclick=act('stop')>Stop permanently</button><button onclick=act('reset')>Reset / debug</button><button onclick=logout()>Sign out</button></p></section><p id=status></p><script>const days=['monday','tuesday','wednesday','thursday','friday','saturday','sunday'],root=document.querySelector('#blocks'),status=document.querySelector('#status'),macs=document.querySelector('#macs'),phaseEl=document.querySelector('#phase'),shaperEl=document.querySelector('#shaper'),warnEl=document.querySelector('#warn');async function api(u,o={}){let r=await fetch(u,o);if(r.status==401){showLogin();throw Error('Sign in required')}if(!r.ok)throw Error(await r.text());return r}function showLogin(){login.hidden=false;app.hidden=true}function row(b={days:[],start:'21:00',end:'07:00',windDownMinutes:0}){let f=document.createElement('fieldset');f.innerHTML=days.map(d=>`<label><input type=checkbox value=${d} ${b.days.includes(d)?'checked':''}>${d.slice(0,3)}</label> `).join('')+`<br>From <input type=time class=start value=${b.start}> to <input type=time class=end value=${b.end}> Wind-Down (min) <input type=number class=wd min=0 max=720 step=5 value=${b.windDownMinutes||0}> <button class=remove>Remove</button>`;f.querySelector('.remove').onclick=()=>f.remove();root.append(f)}async function loadStatus(){let s=await(await api('/api/status')).json();phaseEl.textContent='Phase: '+s.phase;phaseEl.className='pill '+(s.phase.startsWith('Wind-Down')?'wind':s.phase=='Rest'?'rest':s.phase=='Paused'||s.phase=='Stopped'?'paused':'normal');shaperEl.textContent='Shaper: '+s.shaper;warnEl.hidden=!s.flowOffloadingWarning}async function load(){let x=await(await api('/api/schedule')).json();root.innerHTML='';x.blocks.forEach(row);macs.value=(x.exemptMacs||[]).join('\n');await loadStatus();app.hidden=false}async function signIn(){try{await api('/api/login',{method:'POST',headers:{'content-type':'application/json'},body:JSON.stringify({pin:pin.value})});login.hidden=true;load()}catch(e){status.textContent=e.message}}async function act(x){try{status.textContent=await(await api('/api/control/'+x,{method:'POST'})).text();await loadStatus()}catch(e){status.textContent=e.message}}async function logout(){await fetch('/api/logout',{method:'POST'});showLogin()}add.onclick=()=>row();save.onclick=async()=>{try{let blocks=[...root.children].map(f=>({days:[...f.querySelectorAll('input[type=checkbox]:checked')].map(x=>x.value),start:f.querySelector('.start').value,end:f.querySelector('.end').value,windDownMinutes:Math.max(0,parseInt(f.querySelector('.wd').value,10)||0)})),exemptMacs=macs.value.split(/\s+/).filter(Boolean);await api('/api/schedule',{method:'PUT',headers:{'content-type':'application/json'},body:JSON.stringify({blocks,exemptMacs})});await loadStatus();status.textContent='Saved and active.'}catch(e){status.textContent=e.message}};load().catch(()=>showLogin())</script>"#;

pub enum WebAction {
    Schedule,
    Pause,
    Stop,
    Reset,
    Status,
}
struct Auth {
    pin: Option<String>,
    sessions: HashMap<String, Instant>,
    attempts: HashMap<String, Instant>,
}
impl Auth {
    fn new(pin: Option<String>) -> Self {
        Self {
            pin,
            sessions: HashMap::new(),
            attempts: HashMap::new(),
        }
    }
    fn required(&self) -> bool {
        self.pin.is_some()
    }
    fn allowed(&mut self, headers: &str) -> bool {
        if !self.required() {
            return true;
        };
        self.sessions
            .retain(|_, v| v.elapsed() < Duration::from_secs(8 * 3600));
        cookie(headers, "eudormia_session").is_some_and(|s| self.sessions.contains_key(s))
    }
    fn login(&mut self, peer: &str, pin: &str) -> Result<Option<String>, u16> {
        let now = Instant::now();
        if self
            .attempts
            .get(peer)
            .is_some_and(|v| now.duration_since(*v) < Duration::from_secs(1))
        {
            return Err(429);
        };
        self.attempts.insert(peer.into(), now);
        match &self.pin {
            None => Ok(None),
            Some(hash) if security::verify_pin(pin, hash) => {
                let token = random_token()?;
                self.sessions.insert(token.clone(), now);
                Ok(Some(token))
            }
            _ => Err(401),
        }
    }
    fn logout(&mut self, headers: &str) {
        if let Some(token) = cookie(headers, "eudormia_session") {
            self.sessions.remove(token);
        }
    }
}

pub fn serve(
    config_path: impl AsRef<Path>,
    mut active: Config,
    mut apply: impl FnMut(&Config, WebAction) -> Result<String, String>,
) -> io::Result<()> {
    let address = env::var("EUDORMIA_LISTEN").unwrap_or_else(|_| "0.0.0.0:8080".into());
    let listener = TcpListener::bind(&address)?;
    let mut auth = Auth::new(active.pin_hash.clone());
    eprintln!("eudormia: web interface listening on http://{address}");
    for connection in listener.incoming() {
        match connection {
            Ok(mut stream) => {
                stream.set_read_timeout(Some(Duration::from_secs(10)))?;
                if let Err(e) = handle(
                    &mut stream,
                    config_path.as_ref(),
                    &mut active,
                    &mut auth,
                    &mut apply,
                ) {
                    let _ = respond(
                        &mut stream,
                        500,
                        "text/plain",
                        &format!("Internal server error: {e}"),
                        None,
                    );
                }
            }
            Err(e) => eprintln!("eudormia: web accept failed: {e}"),
        }
    }
    Ok(())
}
fn handle(
    stream: &mut TcpStream,
    path: &Path,
    active: &mut Config,
    auth: &mut Auth,
    apply: &mut impl FnMut(&Config, WebAction) -> Result<String, String>,
) -> io::Result<()> {
    let request = read_request(stream)?;
    let (head, body) = request.split_once("\r\n\r\n").unwrap_or((&request, ""));
    let mut p = head.lines().next().unwrap_or("").split_whitespace();
    let (method, route) = (p.next().unwrap_or(""), p.next().unwrap_or(""));
    let headers = head.lines().skip(1).collect::<Vec<_>>().join("\n");
    if method == "GET" && route == "/" {
        return respond(stream, 200, "text/html; charset=utf-8", UI, None);
    }
    if method == "POST" && route == "/api/login" {
        let pin = json_pin(body).unwrap_or_default();
        return match auth.login(
            &stream
                .peer_addr()
                .map(|p| p.ip().to_string())
                .unwrap_or_default(),
            &pin,
        ) {
            Ok(token) => respond(stream, 200, "text/plain", "Signed in", token.as_deref()),
            Err(s) => respond(
                stream,
                s,
                "text/plain",
                if s == 429 {
                    "Try again in one second"
                } else {
                    "Invalid PIN"
                },
                None,
            ),
        };
    }
    if method == "POST" && route == "/api/logout" {
        auth.logout(&headers);
        return respond_logout(stream);
    }
    if route.starts_with("/api/") && !auth.allowed(&headers) {
        return respond(stream, 401, "text/plain", "Authentication required", None);
    }
    if matches!(active.control, ControlState::PausedUntil(until) if until <= unix_now()) {
        let mut next = active.clone();
        next.control = ControlState::Active;
        let result = next
            .save_atomic(path)
            .map_err(|error| error.to_string())
            .and_then(|_| apply(&next, WebAction::Pause));
        if let Err(error) = result {
            return respond(
                stream,
                500,
                "text/plain",
                &format!("Could not expire pause: {error}"),
                None,
            );
        }
        *active = next;
        eprintln!("eudormia: expired pause persisted and control resumed");
    }
    match (method, route) {
        ("GET", "/api/status") => match apply(active, WebAction::Status) {
            Ok(reply) => respond(stream, 200, "application/json", &reply, None),
            Err(error) => respond(
                stream,
                500,
                "text/plain",
                &format!("Status failed: {error}"),
                None,
            ),
        },
        ("GET", "/api/schedule") => {
            respond(stream, 200, "application/json", &active.to_json(), None)
        }
        ("PUT", "/api/schedule") => match Config::from_json(body) {
            Ok(mut next) => {
                next.pin_hash = active.pin_hash.clone();
                next.control = active.control.clone();
                update(path, active, next, WebAction::Schedule, apply, stream)
            }
            Err(e) => respond(stream, 400, "text/plain", &e.to_string(), None),
        },
        ("GET", "/api/control") => respond(
            stream,
            200,
            "text/plain",
            &control_text(&active.control),
            None,
        ),
        ("POST", "/api/control/pause") => {
            let mut next = active.clone();
            next.control = ControlState::PausedUntil(unix_now() + 3 * 60 * 60);
            update(path, active, next, WebAction::Pause, apply, stream)
        }
        ("POST", "/api/control/stop") => {
            let mut next = active.clone();
            next.control = ControlState::Stopped;
            update(path, active, next, WebAction::Stop, apply, stream)
        }
        ("POST", "/api/control/reset") => match apply(active, WebAction::Reset) {
            Ok(reply) => respond(stream, 200, "text/plain", &reply, None),
            Err(error) => respond(
                stream,
                500,
                "text/plain",
                &format!("Reset failed: {error}"),
                None,
            ),
        },
        _ => respond(stream, 404, "text/plain", "Not found", None),
    }
}
fn update(
    path: &Path,
    active: &mut Config,
    next: Config,
    action: WebAction,
    apply: &mut impl FnMut(&Config, WebAction) -> Result<String, String>,
    stream: &mut TcpStream,
) -> io::Result<()> {
    if let Err(e) = next.save_atomic(path) {
        return respond(stream, 400, "text/plain", &e.to_string(), None);
    }
    match apply(&next, action) {
        Ok(reply) => {
            *active = next;
            respond(stream, 200, "text/plain", &reply, None)
        }
        Err(e) => {
            let _ = active.save_atomic(path);
            respond(
                stream,
                500,
                "text/plain",
                &format!("Could not apply change: {e}; configuration rolled back"),
                None,
            )
        }
    }
}
fn control_text(c: &ControlState) -> String {
    match c {
        ControlState::Active => "Control active".into(),
        ControlState::Stopped => "Traffic control stopped permanently".into(),
        ControlState::PausedUntil(u) => format!("Traffic control paused until {u}"),
    }
}
fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}
fn cookie<'a>(h: &'a str, name: &str) -> Option<&'a str> {
    h.lines()
        .find(|l| l.to_ascii_lowercase().starts_with("cookie:"))
        .and_then(|l| l.split_once(':'))
        .and_then(|(_, v)| {
            v.split(';')
                .map(str::trim)
                .find_map(|v| v.strip_prefix(&format!("{name}=")))
        })
}
fn random_token() -> Result<String, u16> {
    let mut b = [0u8; 32];
    File::open("/dev/urandom")
        .map_err(|_| 500u16)?
        .read_exact(&mut b)
        .map_err(|_| 500u16)?;
    Ok(b.iter().map(|b| format!("{b:02x}")).collect())
}
fn json_pin(body: &str) -> Option<String> {
    body.split_once("\"pin\"")?
        .1
        .split_once(':')?
        .1
        .trim_start()
        .strip_prefix('"')?
        .split_once('"')
        .map(|v| v.0.to_string())
}
fn read_request(s: &mut TcpStream) -> io::Result<String> {
    let mut b = Vec::new();
    let mut c = [0; 1024];
    let end = loop {
        let n = s.read(&mut c)?;
        if n == 0 {
            return Ok(String::from_utf8_lossy(&b).into_owned());
        }
        b.extend_from_slice(&c[..n]);
        if let Some(i) = b.windows(4).position(|v| v == b"\r\n\r\n") {
            break i + 4;
        }
        if b.len() > 16 * 1024 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "HTTP headers are too large",
            ));
        }
    };
    let h = String::from_utf8_lossy(&b[..end]);
    let n = h
        .lines()
        .find_map(|l| {
            let (a, v) = l.split_once(':')?;
            a.eq_ignore_ascii_case("content-length").then_some(v)
        })
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(0);
    if n > 64 * 1024 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "request body is too large",
        ));
    }
    while b.len() < end + n {
        let n = s.read(&mut c)?;
        if n == 0 {
            break;
        }
        b.extend_from_slice(&c[..n])
    }
    Ok(String::from_utf8_lossy(&b).into_owned())
}
fn respond(
    s: &mut TcpStream,
    status: u16,
    kind: &str,
    body: &str,
    token: Option<&str>,
) -> io::Result<()> {
    let phrase = match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        429 => "Too Many Requests",
        _ => "Internal Server Error",
    };
    let cookie = token
        .map(|v| format!("Set-Cookie: eudormia_session={v}; HttpOnly; SameSite=Strict; Path=/\r\n"))
        .unwrap_or_default();
    write!(s,"HTTP/1.1 {status} {phrase}\r\nContent-Type: {kind}\r\n{cookie}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len())
}
fn respond_logout(s: &mut TcpStream) -> io::Result<()> {
    write!(s, "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nSet-Cookie: eudormia_session=; HttpOnly; SameSite=Strict; Path=/; Max-Age=0\r\nContent-Length: 10\r\nConnection: close\r\n\r\nSigned out")
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pin_auth_is_rate_limited_and_sessioned() {
        let h = security::hash_pin("1234").unwrap();
        let mut a = Auth::new(Some(h));
        assert_eq!(a.login("x", "0000"), Err(401));
        a.attempts.insert("x".into(), Instant::now());
        assert_eq!(a.login("x", "1234"), Err(429));
        let mut b = Auth::new(None);
        assert!(b.allowed(""));
    }
    #[test]
    fn secure_cookie_is_parsed() {
        assert_eq!(
            cookie("Cookie: x=1; eudormia_session=abc", "eudormia_session"),
            Some("abc")
        );
    }
    #[test]
    fn logout_revokes_server_session() {
        let mut auth = Auth::new(Some(security::hash_pin("1234").unwrap()));
        let token = auth.login("x", "1234").unwrap().unwrap();
        let headers = format!("Cookie: eudormia_session={token}");
        assert!(auth.allowed(&headers));
        auth.logout(&headers);
        assert!(!auth.allowed(&headers));
    }
    #[test]
    fn api_status_and_wind_down_schedule_round_trip() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let path = std::env::temp_dir().join(format!(
            "eudormia-web-test-{}.toml",
            std::process::id()
        ));
        let mut active = Config::default();
        let mut auth = Auth::new(None);

        let put_body = r#"{"blocks":[{"days":["monday","tuesday"],"start":"21:00","end":"07:00","windDownMinutes":45}],"exemptMacs":[]}"#;
        let send = |raw: &str, active: &mut Config, auth: &mut Auth| {
            let mut client = TcpStream::connect(addr).unwrap();
            client.write_all(raw.as_bytes()).unwrap();
            let (mut server, _) = listener.accept().unwrap();
            let mut apply = |_cfg: &Config, action: WebAction| match action {
                WebAction::Status => Ok(
                    r#"{"phase":"Wind-Down (Step 2/4)","shaper":"active","flowOffloadingWarning":true}"#
                        .to_string(),
                ),
                _ => Ok("Schedule active".to_string()),
            };
            handle(&mut server, &path, active, auth, &mut apply).unwrap();
            drop(server);
            let mut response = String::new();
            client.read_to_string(&mut response).unwrap();
            response
        };

        let put_req = format!(
            "PUT /api/schedule HTTP/1.1\r\nHost: localhost\r\nContent-Length: {}\r\n\r\n{}",
            put_body.len(),
            put_body
        );
        let put_resp = send(&put_req, &mut active, &mut auth);
        assert!(put_resp.starts_with("HTTP/1.1 200 OK"));
        assert_eq!(active.block.len(), 1);
        assert_eq!(active.block[0].wind_down_minutes, 45);

        let get_resp = send(
            "GET /api/schedule HTTP/1.1\r\nHost: localhost\r\n\r\n",
            &mut active,
            &mut auth,
        );
        assert!(get_resp.starts_with("HTTP/1.1 200 OK"));
        assert!(get_resp.contains("\"windDownMinutes\":45"));

        let status_resp = send(
            "GET /api/status HTTP/1.1\r\nHost: localhost\r\n\r\n",
            &mut active,
            &mut auth,
        );
        assert!(status_resp.starts_with("HTTP/1.1 200 OK"));
        assert!(status_resp.contains("Content-Type: application/json"));
        assert!(status_resp.contains("\"phase\":\"Wind-Down (Step 2/4)\""));
        assert!(status_resp.contains("\"shaper\":\"active\""));
        assert!(status_resp.contains("\"flowOffloadingWarning\":true"));

        assert!(UI.contains("Wind-Down (min)"));
        assert!(UI.contains("/api/status"));
        let _ = std::fs::remove_file(path);
    }
}
