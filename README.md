<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/CorvusGCS_logo.png">
    <img src="assets/CorvusGCS_logo_inverted.png" width="128" alt="Corvus GCS logo">
  </picture>
</p>

<h1 align="center">Corvus GCS (CGCS)</h1>

<p align="center">
  <em>A modern, offline-first Ground Control Station for PX4 and ArduPilot autonomous aircraft.<br>
  Built for the field: a laptop, a telemetry radio, and no internet.<br>
  Loads only what it needs, so it is <strong>ready to fly in seconds, not minutes</strong>.</em>
</p>

<div align="center">
  <!-- corvus:version-badge -->
  <img src="https://img.shields.io/badge/Version-2026.12.38-f7ebe1?style=for-the-badge" height="28" alt="Version 2026.12.38" />
  <img width="8" />
  <a href="https://www.rust-lang.org/" target="_blank"><img src="https://img.shields.io/badge/%E2%80%8B-Rust-CE412B?logo=rust&logoColor=white&style=for-the-badge" height="28" alt="Rust" /></a>
  <img width="8" />
  <!-- <br>-->
  <a href="https://px4.io/" target="_blank"><img src="https://img.shields.io/badge/PX4-v1.14%20to%20v1.18-9f2dfe?logoColor=white&style=for-the-badge" height="28" alt="PX4 v1.14 to v1.18" /></a>
  <img width="8" />
  <a href="https://ardupilot.org/" target="_blank"><img src="https://img.shields.io/badge/ArduPilot-4.3%20to%204.7-e2e518?logoColor=white&style=for-the-badge" height="28" alt="ArduPilot 4.3 to 4.7" /></a>
  <br>
  <!-- <img src="https://img.shields.io/badge/%F0%9F%A4%96-Vibe%20Coded-5B2C6F?style=for-the-badge" height="28" alt="Vibe Coded" />
  <img width="8" /> -->
  <img src="https://img.shields.io/badge/Lines%20of%20Code-176k-1F6FEB?style=for-the-badge" height="28" alt="Lines of code: 176k" />
  <img width="8" />
  <img src="https://img.shields.io/badge/Tests-44k%20lines%20%C2%B7%20284%20files-18a4de?style=for-the-badge" height="28" alt="Tests: 44k lines across 284 files" />
  <img width="8" />
  <img src="https://img.shields.io/badge/%F0%9F%A4%96-Vibe%20Coded-5B2C6F?style=for-the-badge" height="28" alt="Vibe Coded" />
  <br>
  <img src="https://img.shields.io/badge/Platform-macOS%20%7C%20Linux%20%7C%20Windows-6E7681?style=for-the-badge" height="28" alt="Platform: macOS | Linux | Windows" />
  <img width="8" />
  <img src="https://img.shields.io/badge/Offline-First-b91701?style=for-the-badge" height="28" alt="Offline first" />
  <img width="8" />
  <img src="https://img.shields.io/badge/MCP-Ready-2b6cb0?style=for-the-badge" height="28" alt="MCP ready" />
  <img width="8" />
  <img src="https://img.shields.io/badge/Ready%20to%20Fly-in%20seconds-38c602?style=for-the-badge" height="28" alt="Ready to fly in seconds" />
  <img width="8" />
  <!-- <br> -->
  <a href="LICENSE.md"><img src="https://img.shields.io/badge/License-Sustainable%20Use%201.0-0c5918?style=for-the-badge" height="28" alt="License: Sustainable Use License 1.0" /></a>
</div>

<!--
  The version badge above shows a real number, and it cannot go stale: the
  pre-commit hook that bumps VERSION rewrites that badge from it in the same
  step, so the two are updated together or not at all. Do not hand-edit the
  number, and do not remove the corvus:version-badge marker; the hook finds
  the line by it. VERSION remains the single source of truth; the badge is a
  generated view of it, not a second place to maintain.
-->

<p align="center">
  <img src="assets/screenshot_flight.jpg" alt="Corvus GCS in flight: live map, flight HUD and connection workspace">
</p>

<p align="center"><em>Live map, the floating instrument panel, and the engineering workspace on the right.</em></p>


<p align="center">
  <a href="https://m-bsquared.github.io/CorvusGCS/guide/"><strong>📖 Documentation</strong></a>
  &nbsp;·&nbsp;
  <a href="https://github.com/M-BSquared/CorvusGCS/releases/latest"><strong>⬇️ Download</strong></a>
  &nbsp;·&nbsp;
  <a href="https://m-bsquared.github.io/CorvusGCS/"><strong>🌐 Website</strong></a>
</p>

---

## Contents

- [Contents](#contents)
- [What is Corvus GCS?](#what-is-corvus-gcs)
- [Features](#features)
- [Screenshots](#screenshots)
- [Install \& run](#install--run)
- [Connect to your aircraft](#connect-to-your-aircraft)
- [Documentation](#documentation)
- [Flight-stack compatibility](#flight-stack-compatibility)
- [Why this project exists](#why-this-project-exists)
- [Get involved](#get-involved)
- [About / Origins](#about--origins)
- [License](#license)

---

## What is Corvus GCS?

**Corvus GCS is a ground control station for autonomous aircraft running PX4 or
ArduPilot.** It is the software you have open on a laptop while an aircraft is
in the air: it shows you where the vehicle is, what it is doing, and lets you
talk to it over a serial telemetry radio, UDP, or TCP. INAV and Betaflight
aircraft are supported in beta, with fewer functions.

It is one native program, written in Rust, with its backend inside. There is
no server to deploy and no browser tab to manage: one window, one process, one
clean shutdown.

- **Fly and monitor**: a live map with the vehicle, its home point and its
  flown track, a floating instrument panel, and a 3D view with real terrain
  and buildings.
- **Prepare the aircraft**: motors on a drawing of your own airframe,
  parameters, calibration, radio, PID tuning and firmware, in the same window.
- **Review the flight**: download the vehicle's logs, or use the recording
  Corvus made itself, and read either in the built-in Flight Review. Add notes,
  compare flights and print the result.
- **Work in the field**: nothing loads from the internet. Maps, elevation and
  buildings can be downloaded in advance for a field with no connection.

> **Ready to fly in seconds, not minutes.** Most ground stations download the
> whole parameter set (a thousand or more values) before the interface is
> usable, which takes minutes over a 57600 baud radio. Corvus streams only the
> telemetry flying needs and fetches parameters when you open the Parameters
> page, so it is ready in seconds and stays usable on marginal links.

---

## Features

Everything here is **built and working today**. Each row links to the page of
the documentation that explains it.

| | What you get |
|---|---|
| ⚡ **Ready fast** | Flight telemetry only on connect; parameters when *you* ask for them. [More](https://m-bsquared.github.io/CorvusGCS/guide/index.html#ready-in-seconds) |
| 🛩️ **Fly** | Live map, floating flight HUD, arm / takeoff / land / return, flight modes, click the map to fly there, on-screen joystick and keyboard control, and an optional preflight checklist. [More](https://m-bsquared.github.io/CorvusGCS/guide/flying.html) |
| 🚁 **Several vehicles** | Every vehicle on the link, and on extra links such as a second radio, on one map: each with its own name, colour, marker and track. Take control of any of them from the vehicle list. [More](https://m-bsquared.github.io/CorvusGCS/guide/flying.html#vehicles) |
| 🌍 **See in 3D** | A spinnable globe, real terrain at true scale (or your own GeoTIFF or XYZ surface model, served by Corvus itself), buildings and trees from OpenStreetMap, and the aircraft drawn at its real altitude. Fly along from the cockpit or from behind the aircraft, and preview a mission before the upload. [More](https://m-bsquared.github.io/CorvusGCS/guide/3d-offline.html) |
| 📴 **Work offline** | Nothing loads from the internet. Download named areas with their elevation and buildings in advance. [More](https://m-bsquared.github.io/CorvusGCS/guide/3d-offline.html#offline) |
| 🧭 **Plan a mission** | Draw it on the map, read it as an altitude profile against the terrain, drag heights on the chart, save, upload, and fly on a second press. [More](https://m-bsquared.github.io/CorvusGCS/guide/mission.html) |
| 📡 **Connect** | Connects on its own to what is plugged in; serial, UDP and TCP by hand; link quality; automatic reconnect; share the link with other ground stations and programs over UDP and TCP. [More](https://m-bsquared.github.io/CorvusGCS/guide/connect.html) |
| 🔧 **Set up** | A first setup that walks a new controller through firmware, aircraft type, calibration and safety, airframe drawn to scale, motor test, output protocol, parameters with their defaults, guided calibration, radio, PID tuning and autotune, firmware for both stacks. [More](https://m-bsquared.github.io/CorvusGCS/guide/airframe.html) |
| 🏁 **Betaflight (Beta)** | Telemetry from a Betaflight aircraft, for example over an ExpressLRS link, and a read only look at the controller over USB: board, sensors, PIDs and rates. A BTFL shortcut in the left rail opens it while a Betaflight aircraft is connected, or always if you switch that on in Settings. [More](https://m-bsquared.github.io/CorvusGCS/guide/hardware.html#expresslrs) |
| 🧷 **INAV (Beta)** | Telemetry, modes, home and missions of an INAV aircraft, and from INAV 10 arming, return and flying to a point. What INAV cannot do over MAVLink is greyed with the reason. [More](https://m-bsquared.github.io/CorvusGCS/guide/hardware.html#inav) |
| 🛡️ **Set limits** | Maximum distance and height, return profile, a failsafe for every loss, rangefinders and optical flow with one switch, and the battery page. [More](https://m-bsquared.github.io/CorvusGCS/guide/safety.html) |
| 🛰️ **RTK and Remote ID** | Plug in a base station and corrections flow; NTRIP too. Program SiK radios. Broadcast Remote ID. [More](https://m-bsquared.github.io/CorvusGCS/guide/hardware.html) |
| 🎥 **Watch the camera** | RTSP or WebRTC cameras in floating windows you can put on a second screen. A frozen picture is never passed off as live. [More](https://m-bsquared.github.io/CorvusGCS/guide/video.html) |
| 📊 **Review flights** | Flight Review for a PX4 ULog or an ArduPilot DataFlash log (`.bin`), Telemetry Review for the recording that always exists, radio link included. Plot any signal, note what happened, compare up to four logs, save it all as a PDF. [More](https://m-bsquared.github.io/CorvusGCS/guide/analysis.html) |
| 🖥️ **Tools** | MAVLink console, SSH terminal to a companion computer with one press launch buttons, and plugins you install from Settings when you need them, each from its own repository: [Schwalby](https://github.com/M-BSquared/corvus-schwalby), [Map Entities](https://github.com/M-BSquared/corvus-map-entities) (trees, gates and devices with a range, placed on the map), the [Vibration Monitor](https://github.com/M-BSquared/corvus-vibration), [TAK](https://github.com/M-BSquared/corvus-tak) (the contacts, markers, routes and drawings of ATAK, CivTAK and WinTAK on the map, the aircraft on theirs, and its own tab beside the map for the full palette of friend, hostile, neutral and unknown markers, routes drawn click by click, circles and drawings corner by corner), the [NuttX Console](https://github.com/M-BSquared/corvus-nuttx-console) (the PX4 shell over MAVLink, as a console or in a terminal window), the [Trajectory Viewer](https://github.com/M-BSquared/corvus-trajectory-viewer) (a reference route from a file, drawn under the flown track), the [Remote ID Check](https://github.com/M-BSquared/corvus-remote-id-check) (the codes this station sends against the tables of the standard) and [AI Chat](https://github.com/M-BSquared/corvus-ai-chat) (a language model of your choice, local or hosted). A plugin runs code inside Corvus: install only what you trust, at your own risk. A plugin can have a tab of its own, and the console and SSH tabs can be switched off. [More](https://m-bsquared.github.io/CorvusGCS/guide/plugins.html) |
| 🎨 **Personalise** | Six colour themes, interface scale from 80 % to 150 %, units, your own logo, and English, German or French. A language is one file, so more can be added. [More](https://m-bsquared.github.io/CorvusGCS/guide/settings.html) |
| 💻 **Just run it** | One standalone app for macOS, Linux and Windows. No install, no server, no browser, clean shutdown every time. [More](https://m-bsquared.github.io/CorvusGCS/guide/install.html) |
| 🤖 **AI clients** | Switch on the MCP server and an AI client such as OpenCode can read the vehicle and, as far as you allow it, change parameters, fly missions, points and search patterns, or steer it directly. It reads telemetry, draws lines, arrows and areas on your map, can fly along them, and plans missions in your mission planner. It reads your flight logs: ask it to compare the last flights, or why one crashed, and it shows you the seconds that matter. It changes settings, downloads offline maps, and helps you set up a vehicle, from calibration to a motor test. The AI Chat plugin has these tools by itself and asks you before anything that changes the aircraft. One switch per kind of act, each can ask you first (once, for the session or for good), and a Stop on the map takes it all back. It can also read the contacts on a TAK network and, if you allow it, send markers, routes, circles, drawings and chat to ATAK, CivTAK and WinTAK. Plugins can add tools, and Schwalby lets the client add launch buttons you then allow. Optional, off for other programs until you switch it on, and at your own risk. [More](https://m-bsquared.github.io/CorvusGCS/guide/mcp.html) |

**Safety is built in:** parameter writes, motor tests, firmware flashing and ESC
calibration are all refused while the aircraft is armed, and the on-screen
controls never arm, change mode, or override a failsafe. A refused write is
never shown as applied.

---

## Screenshots

<table>
  <tr>
    <td width="50%"><img src="assets/screenshot_map.jpg" alt="The map filling the whole window with the side panel collapsed"><br><sub><strong>The map is the interface.</strong> Vehicle, heading, home point and the flown track.</sub></td>
    <td width="50%"><img src="assets/screenshot_mission.jpg" alt="The mission planner: waypoints, an orbit and the altitude profile"><br><sub><strong>Plan the flight.</strong> Waypoints and an orbit, with the altitude profile underneath.</sub></td>
  </tr>
  <tr>
    <td width="50%"><img src="assets/screenshot_motors.png" alt="Setup: the airframe drawn to scale with every motor"><br><sub><strong>Your airframe, drawn.</strong> Every motor at its real position, with its output and spin direction.</sub></td>
    <td width="50%"><img src="assets/screenshot_rc.png" alt="Radio Control: the transmitter drawn with every stick, switch and knob"><br><sub><strong>The transmitter, drawn.</strong> Every stick, switch and knob live against its channel.</sub></td>
  </tr>
  <tr>
    <td width="50%"><img src="assets/screenshot_flight_review.png" alt="Flight Review: flight mode timeline and ground track"><br><sub><strong>Flight Review, built in.</strong> A ULog reduced to the plots that matter.</sub></td>
    <td width="50%"><img src="assets/screenshot_ssh.jpg" alt="SSH terminals to the companion and payload computers"><br><sub><strong>On the companion computer.</strong> Real SSH terminals beside the map or on another screen.</sub></td>
  </tr>
  <tr>
    <td width="50%"><img src="assets/screenshot_live_messages.png" alt="Live Messages: every MAVLink message on the link with its rate, and the fields of ATTITUDE"><br><sub><strong>See every message.</strong> Each MAVLink message on the link with its rate, and the live fields of the one you pick.</sub></td>
    <td width="50%"><img src="assets/screenshot_map_entities.jpg" alt="The Map Entities plugin: a gate, trees and a radar placed on the map beside the flown track"><br><sub><strong>Map Entities.</strong> Gates, trees and devices with a range on the map, checked as the aircraft flies.</sub></td>
  </tr>
  <tr>
    <td width="50%"><img src="assets/screenshot_german.jpg" alt="Corvus GCS in German during a flight"><br><sub><strong>In your language.</strong> English, German and French, one file each.</sub></td>
    <td width="50%"><img src="assets/screenshot_dark.jpg" alt="Corvus GCS in flight in a dark theme"><br><sub><strong>Six themes.</strong> Two light and four dark, switched instantly.</sub></td>
  </tr>
</table>

<p align="center"><sub>Every screenshot is the real interface driven by real MAVLink. The aircraft
producing them is simulated, not airborne. The imagery is the Neubiberg test site.
More on the <a href="https://m-bsquared.github.io/CorvusGCS/#screenshots">website</a>.</sub></p>

---

## Install & run

Download the build for your machine from the
[latest release](https://github.com/M-BSquared/CorvusGCS/releases/latest) and
run it. Everything it needs is already inside.

| Platform | File | First launch |
|---|---|---|
| **macOS** 12 or later (Apple Silicon) | `Corvus_GCS-<version>-macOS-arm64.dmg` | Drag to Applications. Not notarized: allow it once under **System Settings → Privacy & Security → Open Anyway**. |
| **Linux** (x86_64) | `Corvus_GCS-<version>-x86_64.AppImage` | `chmod +x` it, then run it. |
| **Windows** (x64) | `Corvus_GCS-<version>-windows-x64.zip` | Unzip anywhere and run `Corvus GCS.exe`. SmartScreen asks once: *More info → Run anyway*. |
| **Android** (7 or later) | `Corvus_GCS-<version>-android.apk` | A full screen window in tablet mode on a Corvus GCS running on a computer. It shows the old web interface, which the native program no longer serves, so it has nothing to show for now. |

**From source** (a Rust toolchain and nothing else; [rustup](https://rustup.rs)
installs the version [`rust-toolchain.toml`](rust-toolchain.toml) names), one
command builds the interface in [`Cargo.toml` and `src/`](src), with the
backend and the MAVLink crate inside it, and opens the app:

```bash
./run.sh
```

Command-line arguments, the first start setup, Windows from source and
building the apps yourself are in the documentation:
[Install and run](https://m-bsquared.github.io/CorvusGCS/guide/install.html) ·
[Build the apps](https://m-bsquared.github.io/CorvusGCS/guide/build.html).

---

## Connect to your aircraft

Usually you do not have to. Corvus looks for a link at launch and takes the
first one it finds: a flight controller on a **USB cable**, then a **SiK
telemetry radio**, then the **ground station UDP port** (14550), where PX4 SITL
publishes. It never takes over a link that is already up. To connect by hand,
open the **LINK** tab in the side panel.

To share the aircraft's link with QGroundControl, Mission Planner or another
program, open **Share with another station** on the LINK tab. Corvus mirrors
the link over UDP as before, and now accepts TCP connections on a port and
dials out to `tcp:` endpoints in the config. Frames flow between the vehicle
and every attached station, and commands from the other station reach the
aircraft only when you allow them.

The details (what is excluded, serial and UDP/TCP strings, mavlink-router,
MAVROS, the status bar) are in
[Connect to the aircraft](https://m-bsquared.github.io/CorvusGCS/guide/connect.html).

---

## Documentation

The full documentation lives at
**[m-bsquared.github.io/CorvusGCS/guide](https://m-bsquared.github.io/CorvusGCS/guide/)**.
Its source is plain HTML in [`docs/guide`](docs/guide).

| Start | Fly | Set up | Review, tools, reference |
|---|---|---|---|
| [Overview](https://m-bsquared.github.io/CorvusGCS/guide/index.html) | [Map, HUD and flight controls](https://m-bsquared.github.io/CorvusGCS/guide/flying.html) | [Airframe and motors](https://m-bsquared.github.io/CorvusGCS/guide/airframe.html) | [Logs and Flight Review](https://m-bsquared.github.io/CorvusGCS/guide/analysis.html) |
| [Install and run](https://m-bsquared.github.io/CorvusGCS/guide/install.html) | [3D, terrain and offline maps](https://m-bsquared.github.io/CorvusGCS/guide/3d-offline.html) | [Safety, sensors and battery](https://m-bsquared.github.io/CorvusGCS/guide/safety.html) | [Console and SSH](https://m-bsquared.github.io/CorvusGCS/guide/workspace.html) |
| [Connect to the aircraft](https://m-bsquared.github.io/CorvusGCS/guide/connect.html) | [Mission planner](https://m-bsquared.github.io/CorvusGCS/guide/mission.html) | [Parameters and calibration](https://m-bsquared.github.io/CorvusGCS/guide/parameters.html) | [Plugins](https://m-bsquared.github.io/CorvusGCS/guide/plugins.html) |
| | | [Radio control and tuning](https://m-bsquared.github.io/CorvusGCS/guide/radio-tuning.html) | [Settings](https://m-bsquared.github.io/CorvusGCS/guide/settings.html) |
| | | [Telemetry radio, RTK and Remote ID](https://m-bsquared.github.io/CorvusGCS/guide/hardware.html) | [PX4 and ArduPilot](https://m-bsquared.github.io/CorvusGCS/guide/compatibility.html) |
| | | [Firmware](https://m-bsquared.github.io/CorvusGCS/guide/firmware.html) | [Network and security](https://m-bsquared.github.io/CorvusGCS/guide/security.html) |
| | | [Video and windows](https://m-bsquared.github.io/CorvusGCS/guide/video.html) | [Files, settings and variables](https://m-bsquared.github.io/CorvusGCS/guide/reference.html) |
| | | | [AI clients (MCP)](https://m-bsquared.github.io/CorvusGCS/guide/mcp.html) |

---

## Flight-stack compatibility

Primary target: **PX4 v1.16, v1.17, v1.18**, with v1.14 and v1.15 supported as
well. Secondary target: **ArduPilot 4.3 to 4.7** for Copter, Plane, Rover/Boat
and Sub. The setup pages are checked against the parameter reference of every
one of these releases, so a page offers what the firmware on the vehicle knows.
Older PX4 (v1.12, v1.13) works on a best-effort basis.

**Betaflight (Beta)** is supported for telemetry over MAVLink, for example
through an ExpressLRS link: you see where the aircraft is and how it is doing.
Betaflight takes no parameters or commands over MAVLink, so the Setup tiles that
need them are greyed out with the reason. The controller itself can be read
over USB on the Betaflight page of Setup, which its card on the Setup
overview opens. The card shows while a Betaflight aircraft is connected, a serial link
whose Flight controller is set to Betaflight, or always if you turn on Always
show Betaflight in Settings. See
[ExpressLRS and Betaflight](https://m-bsquared.github.io/CorvusGCS/guide/hardware.html#expresslrs).

**INAV (Beta)** is supported over MAVLink: telemetry, flight modes and home on
every version from 7, missions of waypoints with a return, and from INAV 10
arming, return and flying to a point. INAV does not name itself, so choose INAV
under Flight controller in the Link panel. It is set up in the INAV
Configurator. See
[INAV](https://m-bsquared.github.io/CorvusGCS/guide/hardware.html#inav).

**ExpressLRS** carries MAVLink for PX4 and ArduPilot as well, in both
directions. Choose ExpressLRS under Radio in the Link panel and set Telemetry
to the packet rate of the radio: Corvus then asks the aircraft for as much
telemetry as the link carries, so the map and the instruments stay current.
The radio and PX4 settings are in
[ExpressLRS with PX4](https://m-bsquared.github.io/CorvusGCS/guide/hardware.html#elrs-px4).

Corvus detects the stack and firmware version on connect, loads the matching
parameter set, and refuses to send a command or write a parameter the
connected firmware does not understand. Where the two stacks differ (takeoff
altitude reference, calibration commands, mission numbering, autotune), each
is handled the way that stack expects. A feature a stack lacks is greyed out
with the reason, not hidden.

On ArduPilot, set `SYSID_MYGCS` (`MAV_GCS_SYSID` from 4.5) to **254** if you
want the on-screen joystick to work; Corvus tells you when it is needed.
Everything else: [PX4 and ArduPilot](https://m-bsquared.github.io/CorvusGCS/guide/compatibility.html).

---

## Why this project exists

The ground stations I used did the job, but they got in the way. They load every
parameter before you can do anything, feel slow on a field laptop, and leave log
review to separate tools. I wanted a station that is ready in seconds, fetches
parameters only when I open them, has a flight reviewer built in, and gets the
small details right, in simulation as much as on a real aircraft. And because
no station covers every setup, you can write your own
[plugins](https://m-bsquared.github.io/CorvusGCS/guide/plugins.html) and
extend it yourself.

<sub>In my day-to-day work as a PhD researcher there is very little room for
AI-assisted, "vibe-coded" development, because the setting simply does not
allow for it. That method is nonetheless becoming a real part of how software
gets built, and the only honest way to find out where it works, where it
breaks, and how to direct it well is to use it seriously on something
non-trivial.</sub>

---

## Get involved

**Contributions, bug reports and feature wishes are very welcome.**

This project improves fastest through use. If you fly with it and something is
awkward, slow, or wrong, that is worth reporting. A short description of what
you expected and what happened is enough. The same goes for features: if your
workflow needs something Corvus does not do yet, say so. Wishes are not an
imposition here, they are the most useful input there is.

- **Found a bug?** Open an issue with the autopilot and firmware version, the
  connection type (serial / UDP / TCP), and what you were doing.
- **Want a feature?** Describe the operational problem rather than the solution.
  That usually leads somewhere better.
- **Want to contribute code?** Pull requests are welcome. `AGENTS.md` documents
  the architecture rules and conventions the codebase follows; keeping to them
  is all that is asked.
- **Improve the documentation?** Every page has a link at the bottom to
  suggest a change. The pages are plain HTML in [`docs/guide`](docs/guide);
  after editing one, run
  `cargo run -q -p corvus_tools --bin corvus-build -- guide`.
- **Just have a question?** Ask. Questions about the design decisions are
  particularly welcome, since a lot of them are deliberate.

---

## About / Origins

Corvus GCS is developed with the **Universität der Bundeswehr München** (University
of the German Federal Armed Forces, Munich), in the context of the work at
**[Chair LRT 1.1 of Prof. Dr. Matthias Gerdts](https://www.unibw.de/ingmathe/members/team)**.

It is an **AI-assisted project**, built under my direction and review,
and it is built for real field use rather than for demonstrations. See
[Why this project exists](#why-this-project-exists) for what that means in
practice and why the project is set up this way.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/CorvusGCS_logo.png">
    <img src="assets/CorvusGCS_logo_inverted.png" width="96" alt="Corvus GCS logo">
  </picture>
</p>

## License

Corvus GCS is released under the **[Sustainable Use License, Version 1.0](LICENSE.md)**,
a *fair-code* license: the source is open to read, modify and build on, but not
to resell.

**Use at your own risk.** Corvus GCS is provided as is, without any warranty, and it is
not certified flight software. You alone are responsible for every flight, and the
author accepts no liability for damage, loss or injury, as far as the law allows.

In short, and without replacing the terms in [`LICENSE.md`](LICENSE.md):

- **You may** use and modify it for your own internal business purposes, and
  for non-commercial or personal use: flying your own aircraft, research,
  teaching, and building on it are all covered.
- **You may** pass it on, provided you do so free of charge and for
  non-commercial purposes, and that whoever receives it also receives these
  terms. If you modified it, say so prominently.
- **You may not** sell it, or offer it to third parties as a paid product or
  service.

Third-party components (egui, russh, rustls, serialport-rs, SQLite, the MAVLink
message definitions and the other Rust libraries, Lucide, and the Inter and
JetBrains Mono typefaces) keep the licenses of their own authors. Map,
elevation and building data belong to their providers (Esri, OpenStreetMap
contributors, Copernicus and others) and are credited on the map itself. The
full list, with each component's license and every data source, is in the app
under **Settings > About > Credits**. The one license that asks for more than a
notice (serialport-rs, MPL 2.0) is explained in
[`assets/licenses`](assets/licenses).
The license file ships inside every app bundle as well as in the repository,
because the terms have to travel with the software.

---

<p align="center">
  <sub>Developed with the Universität der Bundeswehr München · Corvus GCS (CGCS)</sub>
</p>

<p align="center">
  <img src="assets/unibw_logo.png" width="200" alt="Universität der Bundeswehr München">
</p>
