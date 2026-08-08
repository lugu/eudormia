//! Tiny dependency-light HTTP surface for the embedded schedule editor.
use crate::Config;
use std::{
    env,
    io::{self, Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
};

const UI: &str = r#"<!doctype html><meta name=viewport content="width=device-width,initial-scale=1"><title>Eudormia</title><style>body{font:16px system-ui;max-width:760px;margin:2rem auto;padding:0 1rem}input{margin:.2rem}button{padding:.4rem .7rem}fieldset{margin:.6rem 0}#status{min-height:1.5em}</style><h1>Eudormia schedule</h1><p>Each period blocks the selected days; midnight crossings are supported. A blocked device gets five minutes on its first request, then a ten-minute cooldown.</p><main id=blocks></main><fieldset><legend>Always allowed MAC addresses</legend><p>One address per line (for example <code>aa:bb:cc:dd:ee:ff</code>).</p><textarea id=macs rows=4 cols=30></textarea></fieldset><p><button id=add>Add block</button> <button id=save>Save schedule</button></p><p id=status></p><script>const days=['monday','tuesday','wednesday','thursday','friday','saturday','sunday'];const root=document.querySelector('#blocks'),status=document.querySelector('#status'),macs=document.querySelector('#macs');function row(b={days:[],start:'21:00',end:'07:00'}){let f=document.createElement('fieldset');f.innerHTML=days.map(d=>`<label><input type=checkbox value=${d} ${b.days.includes(d)?'checked':''}>${d.slice(0,3)}</label> `).join('')+`<br>From <input type=time class=start value=${b.start}> to <input type=time class=end value=${b.end}> <button class=remove>Remove</button>`;f.querySelector('.remove').onclick=()=>f.remove();root.append(f)}async function load(){let r=await fetch('/api/schedule');if(!r.ok)throw Error('Could not load schedule');let x=await r.json();x.blocks.forEach(row);macs.value=(x.exemptMacs||[]).join('\n')}document.querySelector('#add').onclick=()=>row();document.querySelector('#save').onclick=async()=>{let blocks=[...root.children].map(f=>({days:[...f.querySelectorAll('input[type=checkbox]:checked')].map(x=>x.value),start:f.querySelector('.start').value,end:f.querySelector('.end').value})),exemptMacs=macs.value.split(/\s+/).filter(Boolean);let r=await fetch('/api/schedule',{method:'PUT',headers:{'content-type':'application/json'},body:JSON.stringify({blocks,exemptMacs})});status.textContent=r.ok?'Saved. The new schedule is active now.':await r.text()};load().catch(e=>status.textContent=e.message)</script>"#;

/// Binds the editor to `EUDORMIA_LISTEN` (default `0.0.0.0:8080`) and serves
/// requests forever. `activate` is invoked only after a payload validates and
/// has been atomically persisted.
pub fn serve(
    config_path: impl AsRef<Path>,
    mut active: Config,
    mut activate: impl FnMut(&Config) -> Result<(), String>,
) -> io::Result<()> {
    let address = env::var("EUDORMIA_LISTEN").unwrap_or_else(|_| "0.0.0.0:8080".into());
    let listener = TcpListener::bind(&address)?;
    eprintln!("eudormia: web interface listening on http://{address}");
    for connection in listener.incoming() {
        match connection {
            Ok(mut stream) => {
                stream.set_read_timeout(Some(std::time::Duration::from_secs(10)))?;
                if let Err(error) = handle(
                    &mut stream,
                    config_path.as_ref(),
                    &mut active,
                    &mut activate,
                ) {
                    let _ = respond(
                        &mut stream,
                        500,
                        "text/plain",
                        &format!("Internal server error: {error}"),
                    );
                }
            }
            Err(error) => eprintln!("eudormia: web accept failed: {error}"),
        }
    }
    Ok(())
}

fn handle(
    stream: &mut TcpStream,
    path: &Path,
    active: &mut Config,
    activate: &mut impl FnMut(&Config) -> Result<(), String>,
) -> io::Result<()> {
    let request = read_request(stream)?;
    let (head, body) = request.split_once("\r\n\r\n").unwrap_or((&request, ""));
    let mut parts = head.lines().next().unwrap_or("").split_whitespace();
    match (parts.next(), parts.next()) {
        (Some("GET"), Some("/")) => {
            eprintln!("eudormia: web GET /");
            respond(stream, 200, "text/html; charset=utf-8", UI)
        }
        (Some("GET"), Some("/api/schedule")) => {
            eprintln!("eudormia: web GET /api/schedule");
            respond(stream, 200, "application/json", &active.to_json())
        }
        (Some("PUT"), Some("/api/schedule")) => match Config::from_json(body) {
            Ok(next) => {
                eprintln!(
                    "eudormia: web PUT /api/schedule: {} blocks, {} MAC exemptions",
                    next.block.len(),
                    next.exempt_macs.len()
                );
                if let Err(error) = next.save_atomic(path) {
                    return respond(stream, 400, "text/plain", &error.to_string());
                }
                if let Err(error) = activate(&next) {
                    eprintln!("eudormia: schedule activation failed: {error}");
                    let rollback = active.save_atomic(path);
                    let detail = match rollback {
                        Ok(()) => format!("Could not activate schedule: {error}; saved configuration was rolled back"),
                        Err(rollback) => format!("Could not activate schedule: {error}; rollback also failed: {rollback}"),
                    };
                    return respond(stream, 500, "text/plain", &detail);
                }
                *active = next;
                eprintln!("eudormia: schedule activated and persisted");
                respond(stream, 200, "application/json", &active.to_json())
            }
            Err(error) => respond(stream, 400, "text/plain", &error.to_string()),
        },
        _ => respond(stream, 404, "text/plain", "Not found"),
    }
}

fn read_request(stream: &mut TcpStream) -> io::Result<String> {
    let mut bytes = Vec::new();
    let mut chunk = [0_u8; 1024];
    let header_end = loop {
        let count = stream.read(&mut chunk)?;
        if count == 0 {
            return Ok(String::from_utf8_lossy(&bytes).into_owned());
        }
        bytes.extend_from_slice(&chunk[..count]);
        if let Some(position) = bytes.windows(4).position(|part| part == b"\r\n\r\n") {
            break position + 4;
        }
        if bytes.len() > 16 * 1024 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "HTTP headers are too large",
            ));
        }
    };
    let header = String::from_utf8_lossy(&bytes[..header_end]);
    let content_length = header
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length").then_some(value)
        })
        .and_then(|value| value.trim().parse::<usize>().ok())
        .unwrap_or(0);
    if content_length > 64 * 1024 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "request body is too large",
        ));
    }
    while bytes.len() < header_end + content_length {
        let count = stream.read(&mut chunk)?;
        if count == 0 {
            break;
        }
        bytes.extend_from_slice(&chunk[..count]);
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}
fn respond(stream: &mut TcpStream, status: u16, content_type: &str, body: &str) -> io::Result<()> {
    let phrase = match status {
        200 => "OK",
        400 => "Bad Request",
        404 => "Not Found",
        _ => "Internal Server Error",
    };
    write!(stream, "HTTP/1.1 {status} {phrase}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn json_round_trip_and_validation() {
        let config =
            Config::from_json(r#"{"blocks":[{"days":["monday"],"start":"21:00","end":"07:00"}]}"#)
                .unwrap();
        assert_eq!(Config::from_json(&config.to_json()).unwrap(), config);
        assert!(
            Config::from_json(r#"{"blocks":[{"days":[],"start":"21:00","end":"07:00"}]}"#).is_err()
        );
    }
}
