# MAVLink routing: interface reference

What Corvus GCS does with the one link to the aircraft when other stations
and other programs want the same stream, and the contract anything building
on that behaviour can rely on.

For the operator's version of this, see
[Connect to the aircraft](https://m-bsquared.github.io/CorvusGCS/guide/connect.html#qgroundcontrol)
in the documentation. This file is the interface: the routing rules, the two
transports, the endpoint syntax, the command gate, the loop and identity
guards, the config block, the status fields and the endpoints.
Implementation lives in `src/core/src/forwarder.rs` and the wiring in
`src/core/src/vehicle.rs`, whose module documentation carries the reasoning
behind each rule.

---

## 1. What the router does

Corvus holds the one link to the aircraft (serial, UDP or TCP) and every
other party attaches to Corvus. Three kinds of attachment exist:

| Kind | Who | How it starts |
|---|---|---|
| UDP target | QGroundControl at its own default port, or any entry of the endpoint list | Corvus speaks first: to `host:port`, to the `endpoints` list, and to any peer it learned |
| TCP client | Mission Planner, MAVProxy, a second Corvus, a mavlink-router | The station connects to the port the operator opened |
| Dialled endpoint | A mavlink-router or a station that cannot be reached inbound | Corvus connects, from a `tcp:` entry of `endpoints` |

Frames flow by these rules:

| Frame | Where it goes |
|---|---|
| Received from the aircraft | Every UDP target and every TCP station |
| Transmitted by Corvus itself on the vehicle link (its heartbeat, parameter requests, mission uploads) | The same destinations, byte for byte, so a second station sees the whole conversation and does not repeat it |
| From a UDP station | The aircraft (when the command gate allows it) and every TCP station |
| From a TCP station | The aircraft (when the command gate allows it) and every other TCP station |

Two details are deliberate:

- Nothing is ever sent back to the connection it came from. A UDP datagram
  from the mirror's own bound address is dropped; a TCP frame is handed to
  every station except the one that sent it.
- The UDP mirror carries only what the aircraft and Corvus themselves send.
  Station to station routing happens over TCP: a frame from one station is
  not re-broadcast to the other UDP endpoints.

A station that stops reading never stalls the link. Every station feeds from
a bounded queue that drops the oldest frame first (512 per TCP station,
2000 on the outbound path), and one write to a TCP station may take at most
2 seconds before that station is dropped. The vehicle link's receive path
only appends to those queues and never waits on a station.

Inbound bytes are split into whole MAVLink frames before anything is routed
or injected, so a truncated or garbage datagram cannot put a partial frame
on the uplink, and a sender of nothing but garbage cannot grow its buffer.

---

## 2. The two transports

### UDP mirror

Unchanged in shape from the second-station mirror it grew from:

- One socket bound to `listen_host:listen_port` (default `127.0.0.1:14551`;
  `0` asks for any free port, and a busy port falls back to a free one with
  a notice on the LINK tab).
- Sends to `host:port` (default `127.0.0.1:14550`, the UDP link
  QGroundControl opens on its own), to every UDP entry of `endpoints`, and
  to every learned peer.
- A peer is learned only when a datagram containing a whole frame arrives
  from it, and is forgotten after 30 seconds of silence.
- Names that do not resolve are retried every 30 seconds.

### TCP listener

- Off unless `tcp_listen_port` is 1 to 65535; `0`, the default, keeps it
  off. The LINK tab switch **Accept TCP connections** and its port field
  **Port stations connect to** write this key: a first tick with the field
  empty (or 0, or anything that is not a port) opens 5760, the port Mission
  Planner and MAVProxy expect for a ground station's TCP link. Clearing the
  field and leaving it, or switching TCP off, closes the listener.
- Ticking the switch also sends `enabled: true`: the whole card switches on
  and **Mirror this link over UDP** lights up with it. That switch is the
  card's master switch, and with `enabled` off no forwarder is built,
  neither the UDP mirror nor the TCP listener (see the config block below).
- Binds `tcp_listen_host` (default `127.0.0.1`, this laptop only). A busy
  port falls back to a free one, and `tcp_notice` says which.
- Accepts any number of stations. Each connection gets a reader thread, a
  writer thread and a bounded queue of its own, and appears in `tcp_peers`.

### Dialled endpoints

An `endpoints` entry with the `tcp:` prefix is a station Corvus connects to:

- `tcp:host` or `tcp:host:port`; the port is optional and 14550 without one.
- One thread per endpoint dials it, serves the connection, and redials with
  the bridge's reconnect backoff and jitter when it is lost.
- One dial attempt is bounded to 2 seconds, so a dead host cannot hold
  `stop`, and the name is resolved afresh on every attempt.
- A dialled endpoint is a station like any other: it appears in `tcp_peers`
  and obeys the same command gate.

---

## 3. Endpoint syntax

`endpoints` holds strings. One unusable line is ignored with a warning and
costs that line, not the feature:

| Entry | Transport | Notes |
|---|---|---|
| `host` | UDP | Port 14550 without one |
| `host:port` | UDP | Exactly as before |
| `udp:host[:port]` | UDP | The same as a bare string, said explicitly |
| `tcp:host[:port]` | TCP, dialled | Port 14550 without one |

- The port must be 1 to 65535.
- An entry naming the mirror's own UDP listen address is ignored.
- A `tcp:` entry naming the router's own TCP port is refused with a loop
  notice.
- Host names are resolved once; the ones that fail are retried every 30
  seconds.

---

## 4. The command gate

`allow_commands` (the LINK tab's **Let it command the aircraft**) is the
operator's single switch, and it means the same everywhere: frames from a
station are put on the aircraft's uplink, or they are not.

| Transport | May command when |
|---|---|
| UDP peer | `allow_commands` is on **and** the address is a configured endpoint (the default `127.0.0.1:14550` counts as one) |
| TCP station, connected client or dialled endpoint | `allow_commands` is on |

A TCP connection was opened deliberately: a client dialled the port the
operator chose, or Corvus dialled a configured endpoint. That is why the UDP
rule, only a configured endpoint may command, does not apply to it: on UDP a
peer is anyone who happened to send a datagram.

What a refused frame does:

- UDP, commanding on, peer not configured: the frame is still routed to the
  TCP stations, the datagram is counted in `commands_refused`, the address
  appears in `commands_refused_from`, and one warning names the configured
  endpoints and says to add the address if it should command.
- UDP, commanding off: the frame is routed to the TCP stations and never
  injected, and is not counted as refused; there is no gate to refuse
  through.
- TCP, commanding off: every frame is still routed to the other stations,
  counted in `tcp_commands_refused`, and the station gets one warning that
  says the switch is off.
- Frames under MAVLink system 254 are never injected, whatever the switches
  say (see below).

---

## 5. Loop and identity guards

- **System 254 is Corvus'.** Corvus transmits as system 254, component 190.
  A frame from a station under 254 is neither routed nor injected; the first
  one latches `sysid_conflict` and logs the QGroundControl setting to
  change. The latch clears when the forwarder restarts, and the station's
  frames flow as soon as it transmits under its own id.
- **The vehicle link's own address is never mirrored to.** A target that is
  the socket Corvus receives the aircraft on (SITL and QGroundControl both
  default to UDP 14550) is skipped, `loop_blocked` names it, and the notice
  says to choose another forwarding port, for example 14560.
- **The router never dials its own TCP port.** A `tcp:` endpoint that would
  be the router's own listener is refused; `tcp_notice` names it.
- **Nothing is sent back to its source.** A UDP datagram from the mirror's
  own bound address is dropped; a TCP frame is handed to every station
  except the one it came from.
- **The receive path drops looped frames.** An identical frame arriving
  twice within 0.3 seconds is dropped before it is read (the bridge's
  duplicate window), so a looped acknowledgement cannot confirm a command
  twice.

---

## 6. Config block

`~/.corvus/config.json`, every key optional. A file written before TCP
routing existed loads exactly as it did:

```json
{
  "forwarding": {
    "enabled": true,
    "host": "127.0.0.1",
    "port": 14550,
    "listen_host": "127.0.0.1",
    "listen_port": 14551,
    "endpoints": ["tcp:10.0.0.7:5760", "192.168.1.30:14560"],
    "allow_commands": false,
    "tcp_listen_host": "127.0.0.1",
    "tcp_listen_port": 0
  }
}
```

| Key | Default | Meaning |
|---|---|---|
| `enabled` | `false` | The LINK tab's **Mirror this link over UDP**, and the card's master switch: with it off no forwarder is built, neither the UDP mirror nor the TCP listener. Ticking **Accept TCP connections** sets it too |
| `host`, `port` | `127.0.0.1`, `14550` | Where the mirror sends by default: the UDP link QGroundControl opens on its own |
| `listen_host`, `listen_port` | `127.0.0.1`, `14551` | The UDP socket Corvus binds to hear from stations; `0` asks for any free port, a busy port falls back to a free one |
| `endpoints` | `[]` | Extra targets; bare and `udp:` entries are UDP, `tcp:` entries are dialled |
| `allow_commands` | `false` | The command gate, **Let it command the aircraft** |
| `tcp_listen_host` | `127.0.0.1` | Where the TCP listener binds; `127.0.0.1` is this laptop only |
| `tcp_listen_port` | `0` | The TCP listener, **Accept TCP connections** with **Port stations connect to**: `0` keeps it off, 1 to 65535 opens it, a busy port falls back to a free one. The tab writes 5760 on a first tick with an empty field; the key itself keeps `0` meaning off |

`enabled` and `allow_commands` decide whether a station may command an
aircraft, so they accept a genuine boolean only: `"true"` in quotes reads as
not set, never as yes. A port outside its range is dropped rather than
guessed at.

---

## 7. Status

### `GET /api/forwarding`

Read-only; decides nothing. One answer: the mirror's frozen status fields
with the routing fields merged in at the top level. No name collides and a
frozen key is never overridden.

```json
{
  "running": true,
  "host": "127.0.0.1",
  "port": 14550,
  "listen_host": "127.0.0.1",
  "listen_port": 14551,
  "listen_port_requested": 14551,
  "allow_commands": false,
  "endpoints": ["127.0.0.1:14550", "192.168.1.30:14560"],
  "peers": ["127.0.0.1:14562"],
  "targets": ["127.0.0.1:14550", "127.0.0.1:14562"],
  "frames_sent": 12034,
  "datagrams_received": 412,
  "frames_injected": 0,
  "dropped": 3,
  "sysid_conflict": false,
  "commands_refused": 0,
  "commands_refused_from": [],
  "loop_blocked": "",
  "notice": "",
  "error": "",

  "tcp_running": true,
  "tcp_listen_host": "127.0.0.1",
  "tcp_listen_port": 14552,
  "tcp_listen_port_requested": 14552,
  "tcp_peers": ["127.0.0.1:49152"],
  "tcp_frames_sent": 11988,
  "tcp_frames_received": 12,
  "tcp_commands_refused": 12,
  "own_frames_mirrored": 4501,
  "tcp_notice": "",
  "tcp_error": ""
}
```

| Field | Meaning |
|---|---|
| `running` | The UDP mirror is up |
| `host`, `port` | Where the mirror sends by default |
| `listen_host`, `listen_port` | The UDP socket actually bound, not always the one requested |
| `listen_port_requested` | The UDP port asked for |
| `allow_commands` | The command gate |
| `endpoints` | The configured UDP targets, the default target first; `tcp:` entries are not listed here, they appear in `tcp_peers` once connected |
| `peers` | UDP peers learned from whole frames, not yet forgotten |
| `targets` | The UDP addresses actually being sent to |
| `frames_sent` | Frames sent to UDP targets |
| `datagrams_received` | UDP datagrams received from stations |
| `frames_injected` | Frames put on the aircraft's uplink |
| `dropped` | Frames the outbound queue could not keep, plus failed UDP sends |
| `sysid_conflict` | A station transmitted as system 254 (latched) |
| `commands_refused` | Datagrams from UDP stations refused because they are not configured endpoints, counted while commanding is on |
| `commands_refused_from` | The UDP addresses refused |
| `loop_blocked` | The UDP target skipped because it is the vehicle link's own port |
| `notice` | The UDP busy-port fallback, or the loop text |
| `error` | The UDP bind error, empty when up |
| `tcp_running` | The TCP listener is up |
| `tcp_listen_host`, `tcp_listen_port` | The TCP socket actually bound, not always the one requested |
| `tcp_listen_port_requested` | The TCP port asked for |
| `tcp_peers` | The connected and dialled stations, `host:port` |
| `tcp_frames_sent` | Frames written to TCP stations |
| `tcp_frames_received` | Frames received from TCP stations |
| `tcp_commands_refused` | Frames from TCP stations refused while commanding is off |
| `own_frames_mirrored` | Frames Corvus itself sent on the vehicle link and mirrored to the stations |
| `tcp_notice` | The TCP busy-port fallback, or the own-route loop text |
| `tcp_error` | The TCP bind error, empty when up |

While no forwarder is running, the same keys answer from the configuration,
with the counters at zero.

### `POST /api/forwarding`

Accepts the config keys and restarts the forwarder with them. The write is
persisted to the `forwarding` block; the old forwarder is stopped and the
new one started before the answer, which is
`{"ok": true, "status": ...}` with the status above.

- `enabled`, `allow_commands`: real booleans, anything else is refused with
  `must be true or false`.
- `port`: 1 to 65535, else `port must be 1-65535`.
- `listen_port`: 0 to 65535, else `listen_port must be 0-65535`.
- `tcp_listen_port`: 0 to 65535 (0 keeps the listener off), else
  `tcp_listen_port must be 0-65535`.
- `host`, `listen_host`, `tcp_listen_host`: non-empty strings, trimmed; a
  blank one is ignored rather than clearing the key.
- `endpoints`: an array of strings; blank entries are dropped.

A forwarder that could not bind answers 409 with its error. A write that
could not be saved is still applied and answers with the warning
`set for this session but not saved`.

---

## 8. What it will not do

- **It never injects a frame under system 254**, Corvus' own id, whatever the
  switches say.
- **It never sends a frame back to the connection it came from.**
- **It never mirrors into the vehicle link's own socket, and never dials its
  own TCP port.**
- **It never lets an unconfigured UDP peer command**, whatever the switch
  says.
- **It never lets a station stall the aircraft's link.** Queues are bounded
  and writes are timed; a station that stops draining is dropped and the
  newest frames survive it.
- **It never blocks the vehicle path.** The bridge's sinks only append to
  bounded queues that sender threads drain.
- **It never leaves anything behind.** `Forwarder::stop`, which `Drop` also
  calls, joins every thread and closes every socket, connection and queue.

---

## 9. Worked examples

### QGroundControl over UDP, zero configuration

LINK tab: tick **Mirror this link over UDP** and start QGroundControl. Its
own UDP link on 14550 is mirrored from the first frame, and the default
target counts as a configured endpoint, so with **Let it command the
aircraft** on it can command. Give it its own system ID (255 is fine); if
you forget, the LINK tab names the setting. Config:

```json
{ "forwarding": { "enabled": true, "allow_commands": true } }
```

### Mission Planner over TCP

LINK tab: tick **Accept TCP connections**. With the field empty it opens
5760, the port Mission Planner and MAVProxy expect, so there is nothing to
type; type another port into **Port stations connect to** if you want one.
In Mission Planner add a TCP link to `127.0.0.1:5760`. It sees everything,
Corvus' own frames included. With commanding off, every frame it sends is
counted in `tcp_commands_refused` and warned about once; with it on,
Mission Planner can arm and change modes like a second pilot.

### Chained through a mavlink-router

The aircraft's companion computer runs mavlink-router and Corvus' vehicle
link is one of its endpoints, say `tcp:192.168.1.20:5760` (the router's TCP
server, on by default). The field tent needs the same stream and nothing
there can be dialled inbound, so a second mavlink-router at `10.0.0.7`
collects the tent's laptops and Corvus dials it:

```json
{ "forwarding": { "enabled": true, "allow_commands": true,
                  "endpoints": ["tcp:10.0.0.7:5760"] } }
```

Corvus dials, redials with backoff when the connection drops, and the tent
sees the whole conversation: the aircraft's frames, Corvus' own frames, and,
with `allow_commands` on, the tent's stations' frames reach the aircraft.

### A telemetry-only station

A screen in the van has to show the flight and never touch it. Share the
link and leave **Let it command the aircraft** off. The screen receives
everything; whatever it sends is refused (over TCP it is counted and warned
about once, over UDP it is never injected, and a UDP peer that is not in the
endpoint list could not command even with the switch on). The tlog on the
Corvus laptop still records the whole stream.

---

## 10. Tests

| File | Covers |
|---|---|
| `src/core/src/forwarder.rs` (unit tests) | The endpoint prefixes and the default port, the framing buffer and its bound, the per-station queue and its bound |
| `src/core/tests/forwarder_scenarios.rs` | The UDP half: the frozen scenarios of the Python forwarder over real loopback sockets (mirroring, learned peers, the command gate, the loop and system id guards) |
| `src/core/tests/forwarder_routing_scenarios.rs` | The router half over real loopback sockets: what TCP stations receive and from whom, whose frames reach the vehicle, a station that never drains, dialled and redialled endpoints, the busy-port fallback, the exact routing key set, and that `stop` leaves nothing behind |
| `src/core/tests/forwarding_routes.rs` | The routes: the off status carrying the router defaults, `POST` validating and persisting the router keys, the merged running status, and a config block building the router it asks for |

A live check with a second station on a real network is the operator's.
