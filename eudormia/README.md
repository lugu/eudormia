# Eudormia

Eudormia validates a TOML weekly blocking schedule, applies the current state,
and arms exactly one Linux `timerfd` for the next change—there is no polling
loop. During a blocked period, each non-exempt device's first LAN-to-WAN
connection grants five minutes of access, followed by a ten-minute cooldown.
This state is maintained by nftables timed sets, so it needs no userspace timer
or polling. On OpenWrt it discovers the active WAN device from the default route and
the LAN device through `ubus`, then installs an atomic, dedicated `inet
eudormia` nftables table. While blocked, that table drops only LAN-to-WAN
forwarding; it does not modify firewall4's generated rules.

Copy `eudormia.toml.example` to `/etc/eudormia.toml`. Each `[[block]]` names one
or more lowercase weekdays plus `start` and `end` in `HH:MM` local time. A period
such as `21:00` to `07:00` crosses midnight. The start is inclusive and the end
is exclusive. Add a top-level `exempt_macs = ["aa:bb:cc:dd:ee:ff"]` list to
allow named devices at all times.

`Firewall` and `OneShotTimer` remain explicit platform boundaries.

Run `cargo test`, or start the daemon with `cargo run -- /path/to/config.toml`.

## Web schedule editor

Milestone 2 serves an embedded, dependency-free editor at `http://router:8080`
while the daemon is running. It exposes `GET` and `PUT /api/schedule`; the JSON
document is `{ "blocks": [{ "days": ["monday"], "start": "21:00", "end":
"07:00" }], "exemptMacs": ["aa:bb:cc:dd:ee:ff"] }`. A successful PUT validates the complete schedule and exemptions, atomically
replaces the TOML file, and immediately reconciles the live firewall and its
next timer edge. Set `EUDORMIA_LISTEN=127.0.0.1:8080` (or another address) to
restrict or change the listener.

## PIN and system controls

Set `pin = "1234"` in the initial TOML configuration to require a four-digit
administrator PIN. It is converted to a salted, iterated SHA-256 verifier on
the next configuration save; `pin_hash` is the persisted form. Successful
login issues an HttpOnly, SameSite session cookie and attempts from the same
address are limited to one per second. Schedule and control APIs require that
session when a PIN is configured. The UI can pause control for three hours,
stop it persistently, or reset/debug it. Pause/stop state is stored in TOML;
reset tears down the dedicated nftables table, reapplies the current policy,
and returns its diagnostic. All expirations use the existing one-shot timer.
