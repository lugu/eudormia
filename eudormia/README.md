# Eudormia

Eudormia validates a TOML weekly blocking schedule, applies the current state,
and arms exactly one Linux `timerfd` for the next change—there is no polling
loop. On OpenWrt it discovers the active WAN device from the default route and
the LAN device through `ubus`, then installs an atomic, dedicated `inet
eudormia` nftables table. While blocked, that table drops only LAN-to-WAN
forwarding; it does not modify firewall4's generated rules.

Copy `eudormia.toml.example` to `/etc/eudormia.toml`. Each `[[block]]` names one
or more lowercase weekdays plus `start` and `end` in `HH:MM` local time. A period
such as `21:00` to `07:00` crosses midnight. The start is inclusive and the end
is exclusive.

`Firewall` and `OneShotTimer` remain explicit platform boundaries.

Run `cargo test`, or start the daemon with `cargo run -- /path/to/config.toml`.
