# Corvus GCS: Plan

The one working list for the project. Only open work is listed; finished items
are removed rather than ticked, and the decisions that closed the old audit
gaps are pinned by their tests in `src/core/tests` and `src/link/tests`
(for example `params_scenarios.rs`, `receive_scenarios.rs`,
`requests_scenarios.rs`, `setup_scenarios.rs`).

Priorities:

* **P1**: breaks PX4 SITL or a real flight, or shows the operator something
  that is not true.
* **P2**: wrong under a condition that will occur, or a missing piece an
  operator will reach for.
* **P3**: polish.

**Verify** marks a finding read from the code and the PX4 source but not yet
seen on a live PX4. Confirm it in SITL before or while fixing it.

Section 2 is what is left of the MAVLink / PX4 audit of 2026-09-22 (PX4 v1.16
to v1.18, Gazebo SITL and real hardware). Fixed since, and so not listed:

* PX4 integer parameters were read and written with the wrong encoding (every
  `INT32` read as 0; a write of `BAT1_N_CELLS = 4` stored 1082130432 while the
  echo looked confirmed), and `_HASH_CHECK` was counted as a parameter.
* Battery & Power has **Check values** (fresh read back, write again what did
  not stick, redraw from the vehicle).
* `corvus/mavlink_bridge.py` is split by protocol (parameters, missions,
  setup commands, shell, telemetry, Remote ID, plus serial ports, signing and
  the command lock), each owning its own state.
* The GCS heartbeat goes out before the vehicle is heard, so `udpout:`,
  mavlink-router server endpoints, SITL in a VM and `SYS_USB_AUTO = 1` connect.
* A vehicle that reboots under a live link is noticed (`SYSTEM_TIME` uptime
  steps back): the parameter state is dropped and the stream rates, version
  and home are asked for again.
* Fly to points puts its takeoff item at the aircraft (then home, then the
  first point), never at 0/0.
* Mission items send NaN, not 0 (north), in the yaw slot of takeoff, waypoint
  and land.
* A calibration cancel waits past PX4's interim `TEMPORARILY_REJECTED` for the
  calibration's own ACK; unused `PREFLIGHT_CALIBRATION` params are 0, not NaN.
* Parameters a firmware lacks are no longer re-requested on every page load.
* 0 mAh consumed is shown as 0; the tab PX4 appends to event-doubling
  STATUSTEXT is stripped.

Fixed on 2026-09-23 from the code and the PX4 v1.16 to v1.18 source (still to
be seen live, see 1.2):

* `COM_RC_IN_MODE`: 3 is "keep the first", 4 is "disabled"; v1.17's priority
  modes 5 to 8 are named when a vehicle holds one.
* Motors: per-output limits (`PWM_MAIN_MIN1`, `_MAX1`, `_DIS1`, `_FAIL1`, the
  same for AUX, DroneCAN and SIM) read for the pins that drive a motor; a SIM
  bank for Gazebo's `SIM_GZ_EC_*`; the DShot labels were one speed off (-5 is
  DShot150, -3 DShot600, no DShot1200); `DSHOT_MIN`.
* `BAT1_SOURCE`: -1 is Disabled, 1 is BATTERY_STATUS over MAVLink, not an ADC.
* `COM_LOW_BAT_ACT = 1`: still obeyed by v1.16 to v1.18 (returns even at the
  emergency level), deprecated and undocumented, so no longer offered; named
  when a vehicle holds it.
* A USB cable gets the UDP stream rates and the 30 s parameter budget; only a
  radio or an unidentified serial port is throttled.
* The calibration wizard no longer falls back to "starting" when its first
  `[cal]` lines beat the command's ACK.
* Reboot autopilot (`MAV_CMD_PREFLIGHT_REBOOT_SHUTDOWN` 1, disarmed only), on
  the Parameters page and after an accelerometer or compass calibration.
* Check values on Safety & Sensors, Motors, PID Tuning, Radio Control and
  Remote ID, sharing Battery & Power's code; their reads take `?fresh=1`.
* A parameter file upload no longer leaves the set at `upload_complete` (the
  editor came back empty); its progress no longer counts the echoes into the
  download counters ("3 / 1400", and a whole-file upload onto an empty cache
  declared itself complete halfway).
* The mode selector keeps the dialect's order with a live mapping.
* Mission download (From vehicle, `MISSION_REQUEST_LIST`) and progress
  (`MISSION_CURRENT`, `MISSION_ITEM_REACHED`) on the Mission page, withdrawn
  when the plan is edited or another station replaces the mission.
* NOT READY names the failing checks: the "Preflight Fail:" / "PreArm:" lines
  of the last report, asked for with `MAV_CMD_RUN_PREARM_CHECKS` when the
  vehicle says not ready without saying why.
* The scene kit's simulated PX4 answers mission downloads and sends
  MISSION_CURRENT, and no longer stops every stream (and so drops the link)
  after adopting an uploaded mission.

---

## Plugins as WebAssembly (released with v2026.11.101 on 2026-11-26)

Released: the runtime, protocol, permissions, store, the upgrade from 2026.11.81, 83 and 93, and all
eight plugins, each published from its own repository (`src/README.md`, "Plugins"). CI built every
package and tested on Linux and Windows, and on Linux, macOS and Windows the finished program loaded
all eight without opening a window. The release grew against 2026.11.93: AppImage 19.9 to 23.7 MB,
`.dmg` 12.2 to 15.4 MB, Windows zip 18.0 to 22.2 MB. Seen in the real window on macOS: the upgrade
from a 2026.11.93 state with all eight downloaded from GitHub (a local build of the released commit,
checksums as published, settings kept), all eight views, typing into AI Chat, Schwalby's shell shelf
and its terminal window (inside the main window) with a local shell, the companion dialog, the media
card and the folder import. `src/plugins/e2e.rs` runs each plugin's own work against the whole
backend and a simulated PX4.

From here on the plugin protocol only grows, a permission never loses a route and
`protocol-1.wasm.gz` is not built again. Keep the `abi-*` releases, which 2026.11.93 reads. A plugin
that needs something new raises its `min_corvus` and is published after that Corvus GCS is released.

Open:

- [ ] Start the downloaded packages by hand on each system and set the plugins up from them.
- [ ] Go back from the new release to 2026.11.93 on a station. Its plugin folders are left in place;
      starting it there again was not tried.
- [ ] What the tests cannot stand in for: a real vehicle or SITL (NuttX console and terminal view),
      Schwalby over real SSH, TAK with ATAK or a TAK server, Map Entities on both maps, the system's
      file dialog, AI Chat with a real model, and a terminal window popped out as a window of its own.
- [ ] Media cards with real drone footage (large H.265 files), HEIC photos, and on Windows and Linux
      (tried on macOS with generated pictures and an H.264 video).
- [ ] The folder import with files straight from a drone and a phone. Tried: JPEG, HEIC, TIFF and PNG
      written by macOS ImageIO and an MP4 with a location written by ffmpeg. Positions a DJI keeps
      only in the `.SRT` beside a video are not read.
- [ ] Frame time with several visible plugins on a slow field laptop (measured: one, Apple Silicon).
- [ ] Compiling in the background uses every core for a few seconds after an update of the runtime
      (all eight: 7.6 s on an Apple Silicon Mac). See on a slow field laptop that the window and the
      telemetry stay smooth meanwhile.
- [ ] A module is about 6.5 MB (2.2 MB compressed). Look at what in it can go.
- [ ] The setup shows "Remote ID Check" in English before the download, while the other plugins'
      names are translated.
- [ ] Right after the downloads in the setup one picture showed a light veil over the map. Probably
      the page fade (`kit::enter`), which starts again after 0.3 s without a frame and is unchanged
      since 2026.11.93. See whether it flashes in normal use.
- [ ] `src/plugins/wasm/fixtures/README.md` still says the frozen module may change until the first
      release. Take that part out.
- [ ] Delete the branches `wasm-plugins` here and in the eight plugin repositories. Each `main` holds
      their commits.

## 0. Rust port (state of 2026-11-11)

The native interface (`src/`) runs the backend, `corvus_core` (`src/core`, how
it was ported and the rules that still hold in `src/BACKEND_PORT.md`), in its
own process. The Python program was deleted on 2026-11-12 (the switch is done:
`tests/no_unavailable_routes.rs` shows no route of the Python server is left at
501). No artifact holds Python and nothing in the repository needs it.

Done and merged: the router, state store, settings, HTTP server, the protocols
(parameters, logs, shell, FTP, flight, setup, telemetry, missions, Remote ID,
bridge requests and status) and the dialect, the bridge, vehicle list,
forwarder, planner and fence, auto connect, the vehicle and fleet routes,
serial ports, RTK, SiK, the local shell and console, the plugin registry and
config, MCP, settings export and import, the update check, the setup schemas of
every page for both stacks, and the first parts of map data (crs, geocode, tile
sources, cache, proxy, downloader) and logs (ULog reader, flight review,
telemetry review).

### 0.0 Build speed (2026-11-11)

Done: dev, `fast` and release profiles, eframe without wgpu, workspace
dependencies, `src/link` in the workspace, the packaging scripts and CI on the
shared `target/`, with `--fast` flags. Open: `aws-lc-sys` (about 40 s of a cold
build) comes in through walkers' reqwest and cannot be dropped without
patching walkers; Windows and Linux packaging were changed without being run.
CI has no Python job left (`rust-gui`, `rust-windows`, the three bundle jobs,
`android-app`, `release`).

### 0.1 Vehicle and control (`src/core/src/vehicle.rs`)

* Fixed on 2026-12-04: `VehicleModule::start()` now honours `autoconnect.enabled` (and `udp_fallback`) when `autostart` is on and no explicit CLI or custom `mavlink_connection` is set, instead of silently dialling `udp:0.0.0.0:14550`. Direct USB flight controller serial links get `LinkBudget::Wide` and full stream/parameter budgets while non-USB serial links and `?link=elrs` keep radio budgets.
* P3 Two root crate tests in `net::backend` take their port from
  `free_port()` and can collide when run in parallel.

### 0.2 Map data (`src/core/src/mapdata/`)

* P3 A download thread can outlive `shutdown` by up to the 15 s fetch timeout;
  so can a building worker inside an Overpass call (up to 65 s), which `close`
  waits 2 s for and then lets go.
* P3 `buildings::parse_length` reads ASCII digits only; Python's `isdigit`
  also takes other scripts' digits.

### 0.3 Logs and firmware (`src/core/src/logs/`, `firmware/`)

* P3 The text Python's libraries give for a damaged firmware container (bad
  zlib data other than the header, a ZIP that fails its CRC) is not copied
  word for word; the JSON, base64 and header texts are.
* P3 `src/core/tests/data/logs` is about 5 MB (two thirds are the full reviews
  of `clean_quad` and `legacy_names`); thin it by shortening those flights in
  `tools/logs_kit.py`. `first_setup`'s private `vehicle_for_mav_type` should
  reuse the firmware module's.

### 0.4 Peripherals (`src/core/src/peripherals/`)

* P3 The Windows branches of the shell and runner are compile gated but untested. The dormant CRSF reader ELRS stays in `corvus_link` (no route in Python). ExpressLRS over MAVLink and Betaflight are ported: the serial options `?link=elrs&dtr=off&rts=off&fc=betaflight` (`serial_ports.rs`, held lines in `corvus_link` `Serial::open_held`), the generic heartbeat hint and the `betaflight` dialect (`dialect.rs`), the MSP reader (`corvus_link::plain::msp`) and its two routes (`peripherals/betaflight.rs`), all held to the Python by fixtures. Not done: a test with real hardware (an ELRS module resetting on connect, a Betaflight board over USB), none was available. SSH: the agent (`SSH_AUTH_SOCK`) is not asked for keys, only `~/.ssh/id_*` files without a passphrase; a key with a passphrase is refused as Python refused it.
* P2 ExpressLRS: the Link panel's Telemetry select (`tlm=low|high` after serial and UDP/TCP connection strings, `LinkBudget` in `protocol/requests.rs`, `921600` baud option and an `ExpressLRS TX Backpack` UDP preset) sets what is asked of the aircraft and strips query options cleanly before opening network sockets. Not seen on real hardware: whether the three budgets hold the link at 50, 250 and 333 Hz with a PX4 behind it, and a live TX Backpack over WiFi.

### 0.5 AI and plugins (`src/core/src/plugins/`, `mcp/`)

* P3 The together rigs (`src/plugins/together.rs`) pump against a 10 s wall
  clock. One full workspace run under heavy load (compile) timed a rig out
  once; five later runs were green. A CI runner under load can hit the same
  timeout, so the pump needs slack or the rigs need to run one at a time.
* P2 See the Rust side of the MCP window (heartbeat, plugin calls) against the
  running interface; test Direct Control (5 Hz, then hold) against a simulated
  vehicle, not only a fake clock.
* P2 The tools of `mcp/more.rs` (moves, orbit, patterns, heading, ROI, gimbal, photo) are held to a
  scripted PX4 over UDP (`mcp_px4_end_to_end.rs`). **Verify** on a SITL of PX4 1.16 to 1.18 and of
  ArduPilot: the yaw of `set_heading` (DO_REPOSITION in radians on PX4, CONDITION_YAW in GUIDED on
  ArduPilot), whether PX4's orbit counts its turns, the ring route that stands in for an orbit on
  ArduPilot, and DO_GIMBAL_MANAGER_PITCHYAW, which PX4 may refuse from a station that did not take
  control of the gimbal (DO_GIMBAL_MANAGER_CONFIGURE is not on the command list).
* P2 See AI Chat with a real model. Seen: the MCP card, the permissions dialog, the chat with a
  scripted model, its question dialog, the drawings on both maps. Drawings show on the Home map only, not
  in the planner, and end with the program.
* P2 The tools of `mcp/bench.rs` and `mcp/station.rs` are held to scripted vehicles. **Verify** on
  real equipment: calibration, autotune and the shell on PX4 1.16 to 1.18, calibration, autotune and
  the motor test on ArduPilot, a command over SSH, a SiK radio and an RTK receiver.
* P3 Give the plugin crates a `plugin.json` and replace the table in
  `registry.rs` by `include_str!`.
* P1 Plugin repositories (src/README.md, "Plugins as libraries"): see one through. No plugin has
  been published yet: the first release of Corvus GCS with the loader has to come first, then
  each plugin builds for it. `plugin.yml` has not run, and a library has not been loaded on Linux
  or Windows (the tests that do are in `cargo test`, so the first push says). Verified on macOS
  arm64: libraries built in another folder load in a program built here.
* P1 The plugins that were built in (Vibration Monitor, Schwalby, Map Entities, and
  since the last release NuttX Console and Trajectory Viewer) are gone after an update until they
  are installed from Settings, Plugins. Tell the operator: release notes, manual, and perhaps a
  notice where a saved config of one is found.
* P3 Take the pictures of Settings, Plugins again (`corvus-scene`, `settings-plugins`): they show the
  two lists it had before there was one.
* P3 `bundled::ENTRIES` in `src/core/src/plugins/registry.rs` still lists Vibration Monitor as bundled for the backend list (Settings hides it unless it is installed); move it to the store once the web plugin list is retired.

### 0.5a TAK (`src/core/src/tak/`, `plugins/tak/`)

Cursor on Target over UDP multicast, UDP, TCP and TLS, the contacts on the Home
map, the aircraft as a friendly drone, markers, routes, circles, drawings, chat,
and the `tak_*` MCP tools with their three permissions. Held by `tak_scenarios.rs` (a
scripted TAK server on loopback) and the unit tests of the codec. Not seen
against a real ATAK, CivTAK, WinTAK or TAK Server: the XML is what their
documentation and traces show, nothing more.

* P2 The route (`b-m-r` with its `<link>` points), the circle (`u-d-c-c` with its
  ellipse), the drawings (`u-d-f`, `u-d-r`) and the palette's marker types follow
  ATAK's documentation and traces, not a live client: verify that a route, a
  circle, a polygon and a palette marker sent from Corvus arrive in ATAK, and
  that a route, a circle and a drawing drawn in ATAK appear as a line, a circle
  and a ring here, when verifying with the item below.
* P2 Verify with ATAK or WinTAK on the same Wi-Fi (multicast 239.2.3.1:6969) and
  with a TAK Server or FreeTAKServer over TCP and TLS: that the aircraft shows as
  a drone, that a marker and a chat line sent from Corvus arrive and that the
  delete order removes a marker there.
* P2 TLS is tested only against a peer that is not TLS (it must fail with a
  reason and retry); a handshake with a server certificate and a client
  certificate needs a test certificate authority, which no crate here makes.
* P2 TLS takes PEM files. A TAK data package carries a `.p12`; reading it needs a
  PKCS#12 reader (a crate, to be justified) or a documented `openssl` step.
* P3 The TAK protocol version 1 (the protobuf framing a server may negotiate) is
  not spoken; a server that insists on it sends bytes that are counted as
  rejected. Streaming CoT XML is what every TAK Server still accepts.
* P3 Corvus' own mission and geofence are not shared as a route or a shape.
* P3 The aircraft's height is sent as the altitude above sea level in the height
  above ellipsoid field (the geoid offset, up to about 100 m, is not applied).
* P3 A connect that is waiting on an unreachable host (3 s) or a DNS answer holds
  the stop of the core for that long.
* P2 Verify Map Entities with TAK on a phone: that a gate, a tree and a radar arrive as markers with their notes, that a delete and switching the option off remove them, that a phone joining later gets them within one resend, and that "Add to Map Entities" looks right in the contact card. `src/plugins/together.rs` holds the real plugins through the real registry, HTTP and SSE, the core and a scripted TAK server on loopback (send, change, take back, each plugin alone, hand a contact over); no ATAK or WinTAK was available to run.

### 0.6 Setup schemas (`src/core/src/setup_schemas/`)

Nothing open: every setup route answers, and the frozen fixtures (`src/core/tests/data`, `setup_*_cases.rs`) hold them.

### 0.7 The switch

* P2 Not run here: the AppImage, the `.deb` and the Windows folder (their
  scripts are written to the same contract as the macOS one, which was built and
  smoke tested); CI is their first run. Check that the Windows folder and the
  AppImage start without Python on a clean machine.

### 0.8 The interface (what stands is in `src/PARITY.md`, what is open is here)

* P1 Compare each bundled plugin with its web original side by side with
  screenshots (Vibration Monitor, SSH Launcher, Map Entities, Schwalby); the
  last three items in Schwalby's list were never clicked through.
* P1 3D: not seen live on Linux, Windows, a second DPI screen and with the
  offline notice; re-measure the memory (target below 1 GB while open).
* P2 Not seen live: the crash notice screen, the console jump chip, the native
  file dialogs (the sandbox cannot click them).
* P2 Open parity items, taken out of `src/PARITY.md` (which holds only what
  stands). Not built or not checked at all:
  * Home: the flight bar for a ground vehicle (Drive, no takeoff), the
    fullscreen console (Shift+Escape).
  * Mission: the keyboard shortcuts (Esc cancels a row drag, the search, a
    pattern or the tool; Enter finishes a pattern; Delete removes the point),
    and row, profile height and marker dragging, which are unit tested only.
  * Setup: the Radio Control wizard from Next to Write to vehicle (steps 2 to
    5 rest on the model tests; the harness cannot scroll to the buttons or move
    the simulated sticks), the radio table under 580 px, the motor dialog
    border, the PID run bar.
  Built and unit tested, not seen against the real thing:
  * A mission flown against a PX4 and an ArduPilot SITL the operator runs
    (`MISSION_START` for both dialects; the simulated aircraft is gone), with
    the mission and the leg being flown on the Home map, and the plan mode's
    Esc with a vehicle (the PLAN button is greyed without one).
  * The greyed Setup tiles on a Betaflight link, and a read of a real
    controller on the Betaflight page.
  * INAV (`fc=inav`), written from the source of 7.0, 8.0, 9.1 and 10.0.0-rc2 and
    held by scripted aircraft (`inav_link.rs`): **Verify** on INAV's SITL or a
    real one the modes, home, the mission up and down, and on version 10 arm,
    return and fly to a point. Version 10 was a release candidate when this was
    written; read its final source again.
  * PX4 v1.14 and v1.15 and ArduPilot 4.7: the pages are held to the parameter
    references (`firmware_versions.rs`), no aircraft of these releases was seen.
  * Tablet mode, the hold that picks the HUD up and Full screen on a real
    touch screen; the USB gamepad with a real pad.
  * The welcome steps after the first, the update dialog against a real answer
    (the sandbox is offline), the effects of the HUD, track and top bar
    switches.
  * 3D on Linux, Windows and a second screen with another pixel density
    (listed above as well).
  * The 3D eases in motion: finer elevation and a change of the level of
    detail easing from the shape shown, buildings and trees easing with the
    ground, a finer image fading in. Held by tests and seen in still pictures
    only; look at a slope while zooming in over an own surface model.
* P2 Onboard view: play a log or a stored track back in it (the replay half of
  what the operator asked for; live and the mission preview are built). Not
  seen against a SITL the operator runs, nor with a fixed wing or VTOL.
* P2 `gilrs` is in (`control/gamepad.rs`): the Linux build host needs
  `libudev-dev` (the CI jobs install it), the machine `libudev1`. Check the
  first CI run of the AppImage and the `.deb`, and a real pad on each system.
* P2 Run `build-appimage.sh` and `build-windows.ps1` for the first time (CI is
  the first run). The language files and the core are compiled into the one
  executable; check that plugin `lang` folders are too.

### Python left in the repository

The Python program was deleted on 2026-11-12: `serve.py`, the `corvus/`
backend, the web interface (`python/src`, the web plugins, their JS tests),
the Qt window, `tests/reference`, the dump scripts, the route harness and every
test of a deleted module. The fixtures they made stay frozen in
`src/core/tests/data`. `corvus-gcs --root/--python` and `./run.sh --web`,
`--python-backend` are gone. The rest of `python/` followed the same day, and
the repository needs no Python and no `.venv` any more:

* `test_corvus_link_*.py`: pymavlink's answers (every table, enum and constant,
  a frame of every message in both versions, a damaged stream, signing, x25)
  are frozen in `src/link/tests/data/pymavlink.json.gz` and held by
  `src/link/tests/pymavlink_frozen.rs`. The PyO3 layer of `corvus_link`, which
  only the Python program used, is deleted with them.
* The packaging, bundle, manual and website tests: `src/tools/tests`.
* The build and docs helpers (`appimage_libs.py`, `png_icon.py`,
  `bundle_trim.py`, `guide.py`, `i18n.py`, `gui_soak.py`): `corvus-build`
  (`src/tools`), byte for byte where they write files.
* Gone without a successor: the simulated aircraft (`scene.py`, `scene_kit`),
  with the 3D map pictures (`src/map3d/shots`), `make_city.py` and
  `geofence_roundtrip.py` that ran on it. Open: render the five 3D views from
  the app itself (`CORVUS_GUI_3D` and `CORVUS_GUI_SHOT` already exist) and
  compare them in a Rust test.
* P2 The Android app (`android/`) is a WebView on the web interface, which is
  gone, so it has no page to show. Decide: a build of the Rust interface for
  Android, or a page the core's HTTP server serves. `src/PARITY.md` still lists
  partial rows that can no longer be compared against the web page.

## 1. Live checks

Nothing below has run against a real PX4 yet: the development machine has
neither PX4 SITL nor QGroundControl. From a source checkout, `./run.sh`.

### 1.1 PX4 SITL (Gazebo) with QGroundControl

- [ ] `make px4_sitl gz_x500`. Confirm it offers 14550 (GCS) and 14540+
      (onboard).
- [ ] Corvus on `udp:0.0.0.0:14550`: heartbeat within about 2 s, mode decoded,
      firmware version filled in (the 4 s retry may be needed on alpha builds),
      home marker within one round trip, attitude about 50 Hz and position
      about 10 Hz in the HUD.
- [ ] Forwarding on (mirror `127.0.0.1:14550`, listen `127.0.0.1:14551`,
      commands off), QGC on its default UDP link: QGC is fed and the LINK tab
      lists `127.0.0.1:14550` as a target.
- [ ] Forwarding off: exactly one of the two programs starves (Linux: the
      second bind fails; macOS: both bind, one receives nothing).
- [ ] Commands on, a disarmed mode change from QGC: injected from a configured
      address, refused (and named in the LINK tab) from an unlisted one. If QGC
      still transmits as sysid 254, the conflict warning latches.
- [ ] Routing, TCP listener on (LINK tab, "Accept TCP connections", port
      5760), a second station with a TCP link (Mission Planner or MAVProxy):
      it is fed the vehicle's frames and Corvus' own heartbeats (system 254)
      at 1 Hz, `tcp_peers` names it, and with "Let it command the aircraft"
      on a disarmed mode change from it goes through while it is refused
      when off.
- [ ] Two stations at once (QGC over UDP, one over TCP): both see the
      vehicle's frames, the TCP station also sees the UDP station's
      injected commands, and nothing loops. A `tcp:` entry in
      `forwarding.endpoints` feeds a mavlink-router the same way.
- [ ] Kill SITL for 10 s: degraded at about 3 s, reconnect at about 8 s, a
      fresh tlog per cycle. Restart SITL: home cleared, then re-requested.
- [ ] This machine: `~/.corvus/config.json` still has `udp:0.0.0.0:14540`,
      PX4's onboard port. Switch it to `udp:0.0.0.0:14550` on the LINK tab.

### 1.1a MAVLink routing findings (2026-12-02)

The second station forwarder is a router now (`src/core/src/forwarder.rs`):
a TCP listener for stations, `tcp:` endpoints dialled out with backoff,
station to station routing among TCP stations, and Corvus' own frames
mirrored byte for byte. Held by `forwarder_routing_scenarios.rs`,
`forwarding_routes.rs` and `bridge_udp.rs`; seen live by `verify` against an
`nc` station.

Updated on 2026-12-04: the LINK tab share card polls `/api/forwarding`
every second while open for live `tcp_peers` and counters without overwriting
an edited port field, `Accept TCP connections` works independently of
`Mirror this link over UDP`, `POST /api/forwarding` reconfigures unchanged
transports in place (`Forwarder::reconfigure`) without dropping attached TCP
stations, the share card's UDP and TCP strings are translated across `de`,
`fr` and `dl`, and `src/README.md` covers the router.

### 1.2 PX4 SITL: the audit findings

- [ ] Parameter encoding: read `BAT1_N_CELLS`, `COM_FLTMODE1` (-1) and
      `SYS_AUTOSTART` in Corvus and in QGC; they must agree. Write
      `BAT1_N_CELLS` from Corvus and read it in QGC.
- [ ] Battery & Power, **Check values**: change two fields, change one of
      them again from QGC, press Check values. Expect "written again,
      confirmed" for that one and the fields redrawn from the vehicle.
- [ ] Calibration: accelerometer, compass, gyro, level, baro. The wizard must
      reach "done" for each (see 2.3 for the start race), and Abort during an
      accelerometer calibration must end in "cancelled" without an error
      toast (the interim-ACK handling was written from PX4's source).
- [ ] Takeoff button, land, RTL, set home by map click, fly to points from
      the ground (the takeoff item is now at the aircraft; confirm PX4 accepts
      it with the default `MIS_DIST_1WP`).
- [ ] Mission page: upload, start, and check the aircraft keeps the heading
      mode's heading at each waypoint (yaw is now NaN).
- [ ] Reboot the vehicle from the MAVLink shell (`reboot`) with the link up:
      the console says it rebooted, the parameter editor asks for a fresh
      download, the HUD rates come back.
- [ ] `udpout:127.0.0.1:18570` straight to SITL's GCS instance connects (the
      station now speaks first).
- [ ] Position and Altitude mode without an RC transmitter: does PX4 accept
      the switch with only the on-screen joystick? Which `COM_RC_IN_MODE`
      does SITL default to?
- [ ] Motor test on `gz_x500` (actuator test in SITL). The Motors page should
      list the motors on the **Simulation** bank (`SIM_GZ_EC_FUNC1..4`) with
      their limits under the selected motor.
- [ ] Output protocol labels on a real board: set a timer to DShot600 in QGC,
      confirm Corvus reads it as DShot600 (-3).
- [ ] Check values on Motors, Safety & Sensors, PID Tuning, Radio Control and
      Remote ID: change a field in Corvus and again in QGC, press Check values.
- [ ] Reboot autopilot from the Parameters page and after an accelerometer
      calibration: accepted disarmed, refused armed, the parameters are read
      again after the restart.
- [ ] Mission download: upload a mission from QGC, press From vehicle on the
      Mission page, compare. Fly it: the green leg and "Flying to" follow
      MISSION_CURRENT. Upload a different mission from QGC mid-flight: Corvus
      stops claiming progress within a MISSION_CURRENT or two. Does this
      pymavlink parse MISSION_CURRENT.mission_id from SITL (it does not in the
      bundled common.xml, so the item count is the signal that fires)?
- [ ] NOT READY reasons: with a failing check (no GPS lock, or `COM_ARM_*`
      that fails), connect: the top bar counts the checks and lists them on
      hover without an arm attempt.
- [ ] Parameter file import with the editor open: the rows show the new values
      and the editor stays on the full set.
- [ ] Log download: list, download one `.ulg`, erase.
- [ ] MAVLink shell: `ver all`, `listener vehicle_status`.
- [ ] Parameter defaults over MAVLink FTP: open the parameter editor after a
      download. The note "Reading the defaults" must give way to a Default
      column, **Modified** must count the parameters off their default, and
      descriptions, units and value lists must show. So far only seen against
      the scene simulator (`tools/scene.py run parameters`), never a real PX4.

### 1.3 Real hardware

- [ ] Pixhawk on USB: autoconnect picks it, parameters download in full,
      calibration and motor test work, firmware flash via bootloader.
- [ ] SiK radio at 57600: telemetry rates stay inside the link, full parameter
      download finishes inside the 180 s budget, Check values works.
- [ ] Both at once (USB plus radio): autoconnect prefers USB and never steals
      an active link.
- [ ] Parameter defaults on real boards with PX4 v1.16, v1.17 and v1.18: the
      editor reads `/etc/extras/parameters.json.xz` over MAVLink FTP
      (`corvus/mavlink_ftp.py`, `corvus/param_metadata.py`) and shows each
      parameter's default. Not yet tried on any real board.
- [ ] A board with little flash (1 MB, PX4's constrained-flash builds) may be
      built without that file (to be confirmed per board). The editor must
      then say "Defaults are not available: this firmware was built without
      parameter metadata" instead of the defaults, and everything else must
      keep working. QGroundControl fetches the file from the web in that case;
      Corvus is offline and does not.
- [ ] The same over a SiK radio at 57600: how long the metadata download
      takes (estimate 20 to 40 s) and whether telemetry stays usable meanwhile.
- [ ] Settings, Files, **Keep a copy on this computer** (off by default): with
      it on, the second connection to the same firmware must answer
      `CalcFileCRC32` for `/etc/extras/parameters.json.xz` and read the copy
      instead of downloading (the editor says "Defaults from the copy kept on
      this computer"). Written from PX4's `MavlinkFTP.cpp`, only seen against
      the scene simulator. A firmware that refuses the checksum must fall
      back to the download and keep nothing.
- [ ] Export a `.params` file from Corvus and import it in QGroundControl, and
      the other way round.

### 1.4 ArduPilot

- [ ] Parameter defaults on real ArduPilot 4.3 to 4.7 (Copter, Plane, Rover):
      `@PARAM/param.pck?withdefaults=1` over MAVLink FTP. Only the pack parser
      has been tested, against packs built in the test suite, never against a
      live vehicle.
- [ ] Export a `.param` file and load it in Mission Planner, and the other way
      round.

---

## 2. MAVLink and PX4 (audit 2026-09-22)

### 2.1 Autotune and PID Tuning (verified online 2026-12-02)

Fixed against the PX4 v1.16 to v1.18 parameter sources and receiver, the PX4
docs and the ArduPilot 4.3 to 4.6 sources, held by `setup_tuning_cases.rs`,
`autotune_scenarios.rs`, `dialect_cases.rs` and the setup, receive and status
scenarios:

* No PX4 release carries `FW_AT_EN`: the fixed-wing autotune family is now
  detected from `FW_AT_START`/`FW_AT_APPLY` (v1.16/v1.17) or `FW_AT_APPLY`
  alone (v1.18), the page offers the v1.18 sweep fields
  (`FW_AT_SYSID_F0/F1/TIME/TYPE`), and a plane gets fixed-wing steps, a cruise
  running text and a cruise start refusal, not hover ones.
* `MAV_CMD_DO_AUTOTUNE_ENABLE` only starts a tune: PX4 ignores param1, so
  stopping is a flight mode change (HOLD first) and the progress is polled by
  re-sending the command every 2 s; a heartbeat mode change clears a running
  tune on both stacks, and ArduPilot's "AutoTune: Success" latches done. The
  mode change ends the tune only where the module aborts on it: the fixed wing
  on every version, the multicopter from v1.18 (verified in the module
  sources; v1.16 and v1.17 abort on stick input or timeout only, so there the
  stop refuses honestly, the state stays "running" because the tune truly is,
  and a pilot mode change no longer clears it either). A stale answer after a
  stop is ignored (`autotune_stale` in the setup engine), so it cannot
  resurrect the run and the poll cannot re-arm a new tune on the idle module,
  pinned by `autotune_stop_race.rs`.
* `AUTOTUNE_OPTIONS` is Plane's FLTD/FLTT bitmask (Copter has none), the
  Copter steps teach the documented test (out and back into AUTOTUNE), keep
  (land and disarm in it) and discard (disarm elsewhere) semantics, and the
  fixed-wing excitation amplitude (`FW_AT_SYSID_AMP`) is gone with v1.18.

* [ ] **P3** A version silent PX4 flying AUTO shows the raw fallback mode label
      ("SUBMODE 0") in the top bar and inside the autotune's console notes,
      where a version known vehicle resolves a proper name. Observed with a
      scripted vehicle on the real window during the tuning page verification;
      whether a real silent autopilot answers the same way is untested.
* [ ] **P2 Verify** on a SITL the operator runs: the polled progress and the
      final ACCEPTED after disarm on a PX4 of 1.16 to 1.18, the stop as a
      flight mode change on a v1.18 multicopter and on a fixed wing of any
      version, the honest refusal on a v1.16 or v1.17 multicopter (the state
      stays running while the tune truly is), the transmitter abort clearing
      the state where the module aborts, and the "AutoTune: Success" latch on
      a Copter of 4.3 to 4.6. All of it is read from the PX4 module and
      receiver sources and the docs and proven against a scripted PX4 that
      answers only when polled, never against hardware.

### 2.2 Telemetry and messages

- [ ] **P3** PX4's events protocol itself (`EVENT`, `CURRENT_EVENT_SEQUENCE`,
      decoded with the component metadata fetched over MAVLink FTP). The
      reasons for NOT READY now come from the "Preflight Fail:" text PX4 sends
      beside each arming-check event, which covers the arming checks; decoding
      the events would add the ones PX4 sends only as events (navigation mode
      availability, health warnings without a text twin). Not started, and not
      a small step: `src/link/message_definitions` has none of `EVENT` (410),
      `CURRENT_EVENT_SEQUENCE` (411), `REQUEST_EVENT` (412),
      `RESPONSE_EVENT_ERROR` (413) or `COMPONENT_METADATA` (397), and adding
      them to the generated dialect has to leave pymavlink's frozen tables
      standing; then the metadata discovery, the FTP download of the events
      `.json.xz` (the FTP client and an xz reader exist, from the parameter
      defaults), the libevents argument decoding and the lost event requests.
      It cannot be checked without a PX4 that sends events (a SITL the operator
      runs), so it waits for one.

### 2.3 Audit of the whole program (2026-12-30)

Read from the code by ten reviewers, the fixes checked by tests, for the flight
commands against a scripted vehicle. A few fixes have no test of their own
(flash port reopened, SiK retune, TAK vehicle switch, elevation switch, macOS
Quit, HTTP write limit). Nothing was seen on a live PX4 yet, and the open
findings below were read, not reproduced.

**Verify** on a SITL (v1.16, v1.17, v1.18):

- [ ] A mode PX4 refuses (Position without a position) is reported as refused.
- [ ] RTL while a command waits for its answer goes out at once.
- [ ] A takeoff refused for arming leaves the vehicle in its earlier mode.
- [ ] Autotune: the poll every 0.5 s follows a whole tune, and a tune that
      failed or ended does not start again.
- [ ] READY and NOT READY follow `can_arm_mode_flags` in SYS_STATUS.
- [ ] Quit from the macOS menu (Cmd+Q) stops the core and closes the logs.
- [ ] Flash a board over USB: the port that vanishes during the reboot is
      opened again.

**The user decides**, because a frozen fixture holds the old answer:

- [ ] **P1** ArduPilot failsafe and switch tables (`FS_EKF_THRESH`,
      `FS_GCS_ENABLE`, `FS_SHORT_ACTN`, `FS_OPTIONS`, Rover, `RCx_OPTION` 17, 29
      and 41) do not match ArduPilot's own.
- [ ] **P2** A STATUSTEXT of exactly 50, 100, ... characters, or one with a lost
      part, is dropped (`status.rs`, `chunks_time_out`).
- [ ] **P2** ArduPilot 4.5 and later: the item total of MISSION_CURRENT is one too low.
- [ ] **P2** Vibration in PX4 logs is judged by ArduPilot's limits (30 and 60);
      PX4's Flight Review uses 4.905 and 9.81.
- [ ] **P3** The default value records of a ULog (`Q`) replace the flown
      values, so `SYS_AUTOSTART` can read wrong.
- [ ] **P2** The question for the AI tool `send_command` names the command but not
      its values, so the operator allows something unseen (`ai_mcp_engine` case).
- [ ] **P3** Arming whose every ACK was lost is reported as failed although
      telemetry shows it armed; a lost parameter list request is not repeated.

Open:

- [ ] **P2** 3D map: aircraft and track stand at the ground below plus the
      height above home, which is wrong over higher or lower ground
      (`map3d/mod.rs`, `line_items`, `paint_layers`).
- [ ] **P2** 3D map: the tracks of other vehicles look the terrain up for every
      point and frame (`map/others.rs`); the flown track has a budget.
- [ ] **P2** Stop in the AI badge does not break off an upload and start or a
      takeoff that is already running (`mcp/engine.rs`).
- [ ] **P2** A fence changed by another station is not noticed (`fence_id`).
- [ ] **P2** The motor assignment is written even when the read before it lost
      answers (`control_routes.rs`, `api_motors_assign`).
- [ ] **P3** A plan upload without home on PX4 takes the altitude above home as
      above sea level; DroneCAN batteries with an id other than 0 are not
      shown; the actuator test ends after 3 s on PX4 whatever was asked.
- [ ] **P2** `COM_QC_ACT` is shown one off and `GF_SOURCE` swapped on PX4. Fixed in
      the uncommitted work of the worktree `px4-releases`, not here.
- [ ] **P2** NTRIP: a caster that hangs up is noticed only as silence, and an
      answer in chunks is not taken apart (`rtk/io.rs`).
- [ ] **P2** The firmware list calls a file from before 2026-12-30 cached although
      its release is unknown and it is fetched again, which fails offline;
      `list_cached_images` does not look into the folders of the releases.
- [ ] **P3** TAK writes `config.json` on the very first start, so a welcome closed
      unanswered does not come back. The HTTP server moves to another port only
      when the first is taken, and takes any number of connections. A reposition
      outside the geofence is not refused before it is sent. The question texts
      of AI clients are not cleaned of control characters. The RTK survey keeps
      its last frame time.
- [ ] **P3** TAK jumps with the wall clock; a failed settings write is only in
      the log; two quick switches in Settings can be stored in the wrong
      order; a log opened from the computer is capped at 128 MB.

---

## 3. Deferred (do when the trigger occurs)

Nothing waits on a trigger now. PERF-4 (the tile cache's single connection) was
done: tile fills read through a few read only connections, so a download
writing a region does not hold the map's tiles back (`mapdata/tile_cache.rs`,
tests in `mapdata_cases.rs`). ARCH-3 (splitting `CorvusHandler`) went with the
Python program; the Rust router registers each route from its own module.
