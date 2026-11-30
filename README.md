# Eudormia

[eudormia.org](https://eudormia.org/) — Router-level evening Wind-Down and bedtime Rest schedules for OpenWrt.

Eudormia is a zero-polling Rust daemon for OpenWrt routers with a single external crate (`libc`). It applies network-wide policies to every Wi-Fi device with no client app or configuration.

## How it works

Eudormia validates a TOML weekly schedule, applies the current policy, and arms one Linux `timerfd` for the next phase change. The daemon sleeps at 0% idle CPU between transitions.

1. **Wind-Down (optional progressive latency)**: Set `wind_down_minutes` on any `[[block]]` to run four discrete latency steps before Rest. Eudormia installs a 3-band `tc` `prio` + `sch_netem` (`limit 500`) tree on the Wide Area Network (WAN) egress interface and classifies packets in `nftables` via `meta priority`.
   - Step 1: high-dopamine platforms `+120 ms`, general traffic `+0 ms`.
   - Step 2: high-dopamine platforms `+350 ms`, general traffic `+120 ms`.
   - Step 3: high-dopamine platforms `+800 ms`, general traffic `+350 ms`.
   - Step 4: high-dopamine platforms `+1800 ms`, general traffic `+800 ms`.
   If `tc` or `sch_netem` is unavailable on the router, Eudormia logs a diagnostic message and falls back to Rest-only mode automatically.
2. **Adaptive domain sets (`dnsmasq-full` `nftset`)**: Eudormia declares persistent sets `high_dopamine_v4` and `high_dopamine_v6` inside `table inet eudormia_sets`. Copy [`openwrt/dnsmasq-eudormia.conf`](openwrt/dnsmasq-eudormia.conf) to `/etc/dnsmasq.d/eudormia.conf` so `dnsmasq-full` populates those sets locally at Domain Name System (DNS) resolution time for YouTube, TikTok, and Instagram while leaving Wikipedia and educational domains untouched. No packet payload inspection or cloud lookup occurs.
3. **Rest (on-demand cooldowns)**: During Rest, each non-exempt Local Area Network (LAN) device gets five minutes of access on its first connection, followed by a ten-minute drop window. Kernel `nftables` timed sets (`on_demand_active` and `on_demand_cooldown`) enforce this in `table inet eudormia` without userspace timers or edits to OpenWrt `firewall4`.

## Install on OpenWrt in 2 Minutes

Download the prebuilt static musl binary for your router architecture from [GitHub Releases](https://github.com/lugu/eudormia/releases) (`x86_64`, `aarch64`, or `armv7`).

```sh
# 1. Pick your router architecture: aarch64-musl, armv7-musleabihf, or x86_64-musl
ARCH="aarch64-musl"
BASE="https://github.com/lugu/eudormia/releases/latest/download"

# 2. Install the binary, procd service, and starter schedule
wget -O /usr/bin/eudormia "$BASE/eudormia-linux-$ARCH"
chmod +x /usr/bin/eudormia
wget -O /etc/init.d/eudormia "$BASE/eudormia.init"
chmod +x /etc/init.d/eudormia
wget -O /etc/eudormia.toml "$BASE/eudormia.toml.example"

# 3. Enable and start Eudormia
/etc/init.d/eudormia enable
/etc/init.d/eudormia start
```

Open `http://router:8080` to edit schedules, set Wind-Down minutes, and view the live phase.

For MIPS routers (`mips` or `mipsel`), build a package with the OpenWrt Software Development Kit (SDK) using [`openwrt/Makefile`](openwrt/Makefile) or Rust nightly `-Z build-std`.

## OpenWrt requirements

- **Rest-only mode**: Stock OpenWrt with `nftables` (`firewall4`) and `ubus`.
- **Wind-Down latency shaping**: Install `kmod-sched-netem` and `tc-tiny` (or `tc-full`). Disable software and hardware flow offloading so shaped flows pass through the `forward` hook:

```sh
uci set firewall.@defaults[0].flow_offloading='0'
uci set firewall.@defaults[0].flow_offloading_hw='0'
uci commit firewall
/etc/init.d/firewall restart
```

- **Adaptive domain sets**: Replace `dnsmasq` with `dnsmasq-full` and install [`openwrt/dnsmasq-eudormia.conf`](openwrt/dnsmasq-eudormia.conf):

```sh
opkg update
opkg install kmod-sched-netem tc-tiny
opkg remove dnsmasq && opkg install dnsmasq-full
cp openwrt/dnsmasq-eudormia.conf /tmp/dnsmasq.d/eudormia.conf
/etc/init.d/dnsmasq restart
```

## Configuration

Copy [`eudormia.toml.example`](eudormia.toml.example) to `/etc/eudormia.toml`:

```toml
# exempt_macs = ["aa:bb:cc:dd:ee:ff"]
# pin = "1234"

[[block]]
days = ["monday", "tuesday", "wednesday", "thursday", "friday"]
start = "21:00"
end = "07:00"
wind_down_minutes = 45
```

- Each `[[block]]` lists lowercase weekdays plus `start` and `end` in 24-hour local time (`HH:MM`).
- A period such as `21:00` to `07:00` crosses midnight. `start` is inclusive and `end` is exclusive.
- `wind_down_minutes` is optional and defaults to `0` (Rest-only mode).
- `exempt_macs` lists Media Access Control (MAC) addresses that bypass Wind-Down and Rest at all times.

Run unit tests with `cargo test`, or start the daemon with `cargo run -- /path/to/eudormia.toml`.

## Web schedule editor and PIN controls

Eudormia serves a dependency-free web interface at `http://router:8080` (override with `EUDORMIA_LISTEN=127.0.0.1:8080`).

- `GET /api/status` returns the live phase (`Normal`, `Wind-Down (Step X/4)`, `Rest`, `Paused`, or `Stopped`), traffic shaper capability (`active` or `Rest-only fallback`), and any OpenWrt `flow_offloading` warning.
- `GET` and `PUT /api/schedule` read and atomically replace `/etc/eudormia.toml` (including per-block `Wind-Down (min)` durations), then reconcile the firewall, traffic shaper, and next `timerfd` edge immediately.
- Set `pin = "1234"` in the initial TOML file to require a four-digit administrator PIN. Eudormia converts it to a salted, iterated SHA-256 `pin_hash` on the next save, issues an `HttpOnly`/`SameSite=Strict` session cookie, and rate-limits login attempts to one per second per address.
- System controls support a 3-hour Pause, persistent Stop, and Reset/Debug diagnostics.

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE).
