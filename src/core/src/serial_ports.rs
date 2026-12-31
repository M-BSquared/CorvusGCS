//! Which serial port is what (`serial_ports.py`): flight controller, radio, RTK
//! base, bootloader. Functions over a device name and its USB descriptor; none
//! of them opens a port. [`list_serial_ports`] enumerates without opening.

use std::collections::HashSet;

pub const DEFAULT_SERIAL_BAUD: u32 = 57600;

const BYID_TOKENS: [&str; 23] = [
    "px4",
    "pixhawk",
    "fmu",
    "3d_robotics",
    "3d robotics",
    "hex_proficnc",
    "arducy",
    "mro",
    "hex ",
    "usb vid:pid=26ac",
    "usb vid:pid=0483",
    "usb vid:pid=2dae",
    "usb vid:pid=3162",
    "usb vid:pid=3185",
    "usb vid:pid=1209:5740",
    "cubepilot",
    "cubeorange",
    "cubeblack",
    "cubeyellow",
    "cubepurple",
    "holybro",
    "cuav",
    "chibios",
];
const USB_SERIAL_BRIDGE_TOKENS: [&str; 4] = ["vid:pid=0403", "vid:pid=10c4", "vid:pid=1a86", "vid:pid=067b"];
const RTK_TOKENS: [&str; 7] = [
    "vid:pid=1546",
    "vid:pid=152a",
    "u-blox",
    "ublox",
    "septentrio",
    "zed-f9p",
    "simplertk",
];

fn has_any(text: &str, tokens: &[&str]) -> bool {
    let lower = text.to_lowercase();
    tokens.iter().any(|t| lower.contains(t))
}

fn word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// `\bword\b` anywhere in `text` (already lower case).
fn has_word(text: &str, word: &str, leading: bool) -> bool {
    let mut from = 0;
    while let Some(i) = text[from..].find(word) {
        let start = from + i;
        let end = start + word.len();
        let before_ok = !leading || text[..start].chars().next_back().is_none_or(|c| !word_char(c));
        let after_ok = text[end..].chars().next().is_none_or(|c| !word_char(c));
        if before_ok && after_ok {
            return true;
        }
        from = start + text[start..].chars().next().map_or(1, char::len_utf8);
    }
    false
}

fn digits_to_end(rest: &str) -> bool {
    !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit())
}

/// "PX4 BL FMU v6X", "ARK BL FPV": PX4's bootloaders carry the word BL, one
/// space, and the board. "Cube Orange BL" alone is not one of them.
pub(crate) fn names_px4_bootloader(lower: &str) -> bool {
    let word = |c: char| c.is_alphanumeric() || c == '_';
    lower.match_indices("bl ").any(|(i, m)| {
        !lower[..i].chars().next_back().is_some_and(word) && lower[i + m.len()..].chars().next().is_some_and(word)
    })
}

/// Is `device` a serial node that is never a vehicle link: the 8250 platform
/// ports, the two macOS entries that exist whether or not anything is plugged
/// in, and pseudo terminals.
pub fn is_phantom_device(device: &str) -> bool {
    let name = device.trim_matches(|c: char| c.is_whitespace() || ('\x1c'..='\x1f').contains(&c));
    if name.is_empty() {
        return true;
    }
    if name.strip_prefix("/dev/ttyS").is_some_and(digits_to_end) {
        return true;
    }
    for prefix in ["/dev/cu.", "/dev/tty."] {
        if let Some(rest) = name.strip_prefix(prefix) {
            if rest == "Bluetooth-Incoming-Port" || rest == "debug-console" {
                return true;
            }
        }
    }
    if let Some(rest) = name.strip_prefix("/dev/pts/") {
        return digits_to_end(rest);
    }
    let lower_alnum = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit() || b.is_ascii_lowercase());
    if let Some(rest) = name.strip_prefix("/dev/pty") {
        return lower_alnum(rest.strip_prefix('p').unwrap_or(rest)) || lower_alnum(rest);
    }
    name.strip_prefix("/dev/ttyp").is_some_and(lower_alnum)
}

/// Is this port a flight controller sitting in its USB bootloader? Closed
/// world on purpose: only a positive match counts, and only the descriptor is
/// read.
pub fn is_bootloader_port(_device: &str, hwid: &str, description: &str) -> bool {
    let text = format!("{hwid} {description}");
    if text.trim().is_empty() {
        return false;
    }
    let lower = text.to_lowercase();
    lower.contains("vid:pid=0483:df11")
        || names_px4_bootloader(&lower)
        || has_word(&lower, "bootloader", true)
        || has_word(&lower, "dfu", true)
        || has_word(&lower, "-bl", false)
}

/// Is this port an RTK GNSS receiver rather than something to fly?
pub fn is_rtk_device(_device: &str, hwid: &str, description: &str) -> bool {
    let text = format!("{hwid} {description}");
    !text.trim().is_empty() && has_any(&text, &RTK_TOKENS)
}

/// `usb`, `sik`, `rtk` or `unknown` from a USB descriptor string.
pub fn classify_hwid(hwid: &str) -> &'static str {
    if hwid.trim().is_empty() {
        return "unknown";
    }
    if has_any(hwid, &RTK_TOKENS) {
        return "rtk";
    }
    if has_any(hwid, &USB_SERIAL_BRIDGE_TOKENS) {
        return "sik";
    }
    if has_any(hwid, &BYID_TOKENS) {
        return "usb";
    }
    "unknown"
}

/// `usb`, `sik`, `rtk` or `unknown` for an enumerated serial port.
pub fn classify_serial_device(device: &str, hwid: &str, description: &str) -> &'static str {
    let name = device.trim_matches(|c: char| c.is_whitespace() || ('\x1c'..='\x1f').contains(&c));
    if name.is_empty() {
        return "unknown";
    }
    if is_rtk_device(name, hwid, description) {
        return "rtk";
    }
    if name.strip_prefix("/dev/ttyACM").is_some_and(digits_to_end) {
        return "usb";
    }
    if name.starts_with("/dev/serial/by-id/") && (has_any(name, &BYID_TOKENS) || has_any(name, &["ardupilot"])) {
        return "usb";
    }
    if name.strip_prefix("/dev/ttyUSB").is_some_and(digits_to_end) {
        return "sik";
    }
    let macos = ["/dev/cu.", "/dev/tty."].iter().any(|p| {
        name.strip_prefix(p)
            .is_some_and(|rest| !rest.is_empty() && !rest.contains('\n'))
    });
    if is_windows_com_port(name) || macos {
        return classify_hwid(&format!("{hwid} {description}"));
    }
    "unknown"
}

pub const SERIAL_LINES: [&str; 3] = ["on", "off", "default"];
pub const SERIAL_FIRMWARE_HINTS: [&str; 2] = ["betaflight", "inav"];
pub const SERIAL_LINKS: [&str; 1] = ["elrs"];
/// How much telemetry an ExpressLRS link carries, when it is not the usual:
/// `low` for the long range packet rates, `high` for the fast ones.
pub const SERIAL_BUDGETS: [&str; 2] = ["low", "high"];

/// What a `serial:` string says beyond the device and the baud.
///
/// `dtr` and `rts` are the control lines held while the port is open: true
/// asserts, false releases, None leaves them to the system. `firmware` names a
/// flight controller whose heartbeat does not say what it is, `link` the radio
/// the port belongs to. Both are hints; a heartbeat that names its autopilot
/// wins over them, except that INAV may report itself as ArduPilot
/// (`dialect::dialect_for_id_hinted`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SerialOptions {
    pub dtr: Option<bool>,
    pub rts: Option<bool>,
    pub firmware: String,
    pub link: String,
    /// `tlm`: the telemetry budget of the link, one of `SERIAL_BUDGETS` or
    /// empty for the radio's usual.
    pub telemetry: String,
}

impl SerialOptions {
    /// True when a control line has to be held, so the plain opener will not do.
    pub fn sets_lines(&self) -> bool {
        self.dtr.is_some() || self.rts.is_some()
    }
}

/// The text before the first `?`.
pub fn connection_base(conn: &str) -> &str {
    conn.split_once('?').map_or(conn, |(base, _)| base)
}

fn parse_query(conn: &str) -> Vec<(String, String)> {
    let query = conn.split_once('?').map_or("", |(_, q)| q);
    let mut pairs: Vec<(String, String)> = Vec::new();
    for part in query.split('&') {
        let (key, value) = part.split_once('=').unwrap_or((part, ""));
        let key = py_strip_lower(key);
        if key.is_empty() {
            continue;
        }
        let value = py_strip_lower(value);
        match pairs.iter_mut().find(|(k, _)| *k == key) {
            Some(slot) => slot.1 = value,
            None => pairs.push((key, value)),
        }
    }
    pairs
}

fn py_strip_lower(text: &str) -> String {
    text.trim().to_lowercase()
}

fn pair<'a>(pairs: &'a [(String, String)], key: &str) -> Option<&'a str> {
    pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}

fn line_state(value: Option<&str>) -> Option<bool> {
    match value {
        Some("on") => Some(true),
        Some("off") => Some(false),
        _ => None,
    }
}

/// The options of `serial:<device>:<baud>?dtr=off&rts=off&fc=betaflight`.
/// Never fails: a value that is not understood is dropped.
pub fn parse_serial_options(conn: &str) -> SerialOptions {
    let pairs = parse_query(conn);
    let firmware = pair(&pairs, "fc").unwrap_or("");
    let link = pair(&pairs, "link").unwrap_or("");
    let telemetry = pair(&pairs, "tlm").unwrap_or("");
    SerialOptions {
        dtr: line_state(pair(&pairs, "dtr")),
        rts: line_state(pair(&pairs, "rts")),
        firmware: if SERIAL_FIRMWARE_HINTS.contains(&firmware) {
            firmware.to_string()
        } else {
            String::new()
        },
        link: if SERIAL_LINKS.contains(&link) {
            link.to_string()
        } else {
            String::new()
        },
        telemetry: if SERIAL_BUDGETS.contains(&telemetry) {
            telemetry.to_string()
        } else {
            String::new()
        },
    }
}

/// The strict reading: why an option value would be ignored, or Ok.
pub fn validate_serial_options(conn: &str) -> Result<(), String> {
    let pairs = parse_query(conn);
    for key in ["dtr", "rts"] {
        if let Some(v) = pair(&pairs, key) {
            if !SERIAL_LINES.contains(&v) {
                return Err(format!("{key} must be one of: {}", SERIAL_LINES.join(", ")));
            }
        }
    }
    let fc = pair(&pairs, "fc").unwrap_or("");
    if !fc.is_empty() && !SERIAL_FIRMWARE_HINTS.contains(&fc) {
        return Err(format!("fc must be one of: {}", SERIAL_FIRMWARE_HINTS.join(", ")));
    }
    let link = pair(&pairs, "link").unwrap_or("");
    if !link.is_empty() && !SERIAL_LINKS.contains(&link) {
        return Err(format!("link must be one of: {}", SERIAL_LINKS.join(", ")));
    }
    let tlm = pair(&pairs, "tlm").unwrap_or("");
    if !tlm.is_empty() && !SERIAL_BUDGETS.contains(&tlm) {
        return Err(format!("tlm must be one of: {}", SERIAL_BUDGETS.join(", ")));
    }
    Ok(())
}

/// The `?...` tail for `options`, empty when there is nothing to say.
pub fn serial_query(options: &SerialOptions) -> String {
    let mut parts: Vec<String> = Vec::new();
    if !options.link.is_empty() {
        parts.push(format!("link={}", options.link));
    }
    for (key, state) in [("dtr", options.dtr), ("rts", options.rts)] {
        if let Some(on) = state {
            parts.push(format!("{key}={}", if on { "on" } else { "off" }));
        }
    }
    if !options.firmware.is_empty() {
        parts.push(format!("fc={}", options.firmware));
    }
    if !options.telemetry.is_empty() {
        parts.push(format!("tlm={}", options.telemetry));
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!("?{}", parts.join("&"))
    }
}

/// `serial:<device>[:<baud>][?options]` as `(device, baud)`. Never fails.
pub fn split_serial_connection(conn: &str) -> (String, u32) {
    crate::bridge::split_serial_connection(conn)
}

/// `"26AC:0032/0001"` for a USB descriptor, None when it has no ids: what a
/// port is, rather than where it is plugged in.
pub fn usb_identity(hwid: &str) -> Option<String> {
    let upper = hwid.to_ascii_uppercase();
    let at = upper.find("VID:PID=")?;
    let rest = &upper[at + 8..];
    let hex4 = |s: &str| s.len() >= 4 && s.as_bytes()[..4].iter().all(u8::is_ascii_hexdigit);
    if !hex4(rest) || rest.as_bytes().get(4) != Some(&b':') || !hex4(&rest[5..]) {
        return None;
    }
    let (vid, pid) = (&rest[..4], &rest[5..9]);
    let after = &rest[9..];
    let trimmed = after.trim_start();
    let serial = if trimmed.len() < after.len() && trimmed.starts_with("SER=") {
        let from = hwid.len() - trimmed.len() + 4;
        hwid[from..].split_whitespace().next().unwrap_or("")
    } else {
        ""
    };
    Some(format!("{vid}:{pid}/{serial}"))
}

/// Is `device` present right now, either enumerated or as a device node?
pub fn port_present(device: &str, enumerated: &[String]) -> bool {
    let name = device.trim();
    if name.is_empty() {
        return false;
    }
    if enumerated.iter().any(|other| same_port(name, other)) {
        return true;
    }
    !is_windows_com_port(name) && std::path::Path::new(name).exists()
}

/// One row of the enumeration.
#[derive(Debug, Clone, PartialEq)]
pub struct PortRow {
    pub device: String,
    pub description: String,
    pub hwid: String,
}

/// The serial ports there are, without opening any: sorted by device, phantom
/// nodes dropped. The system's own list first (USB descriptors included), a
/// `/dev` glob when that finds nothing.
pub fn list_serial_ports() -> Vec<PortRow> {
    let mut rows: Vec<PortRow> = serialport::available_ports()
        .unwrap_or_default()
        .into_iter()
        .map(|p| {
            let (description, hwid) = match &p.port_type {
                serialport::SerialPortType::UsbPort(u) => {
                    let mut hwid = format!("USB VID:PID={:04X}:{:04X}", u.vid, u.pid);
                    if let Some(serial) = &u.serial_number {
                        hwid.push_str(&format!(" SER={serial}"));
                    }
                    let description = u.product.clone().unwrap_or_else(|| p.port_name.clone());
                    (description, hwid)
                }
                _ => (String::new(), String::new()),
            };
            PortRow {
                device: p.port_name,
                description,
                hwid,
            }
        })
        .collect();
    if rows.is_empty() {
        rows = glob_devices();
    }
    rows.retain(|r| !is_phantom_device(&r.device));
    rows.sort_by(|a, b| a.device.cmp(&b.device));
    rows
}

fn glob_devices() -> Vec<PortRow> {
    let mut devices: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let scan = |dir: &str, prefixes: &[&str], out: &mut std::collections::BTreeSet<String>| {
        if let Ok(read) = std::fs::read_dir(dir) {
            for entry in read.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if prefixes.is_empty() || prefixes.iter().any(|p| name.starts_with(p)) {
                    out.insert(format!("{dir}/{name}"));
                }
            }
        }
    };
    scan(
        "/dev",
        &[
            "ttyUSB",
            "ttyACM",
            "cu.usbmodem",
            "cu.usbserial",
            "cu.SLAB_",
            "rfcomm",
            "cu.HC-",
        ],
        &mut devices,
    );
    scan("/dev/serial/by-id", &[], &mut devices);
    devices
        .into_iter()
        .map(|device| PortRow {
            device,
            description: String::new(),
            hwid: String::new(),
        })
        .collect()
}

/// `COM7` or `\\.\COM12`, in any case.
pub fn is_windows_com_port(device: &str) -> bool {
    let text = device.trim();
    let rest = text.strip_prefix("\\\\.\\").unwrap_or(text);
    let upper = rest.to_ascii_uppercase();
    match upper.strip_prefix("COM") {
        Some(digits) => !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()),
        None => false,
    }
}

/// Every spelling of `device` that names the same node, lowercased.
fn port_aliases(device: &str) -> HashSet<String> {
    let name = device.trim();
    let mut aliases = HashSet::new();
    if name.is_empty() {
        return aliases;
    }
    aliases.insert(name.to_lowercase());
    for (this, other) in [("/dev/tty.", "/dev/cu."), ("/dev/cu.", "/dev/tty.")] {
        if let Some(rest) = name.strip_prefix(this) {
            aliases.insert(format!("{other}{rest}").to_lowercase());
        }
    }
    if is_windows_com_port(name) {
        let upper = name.to_uppercase();
        aliases.insert(upper.strip_prefix("\\\\.\\").unwrap_or(&upper).to_lowercase());
    } else if name.starts_with('/') {
        if let Ok(real) = std::fs::canonicalize(name) {
            aliases.insert(real.to_string_lossy().to_lowercase());
        }
    }
    aliases
}

/// Do `a` and `b` name the same serial node? A by-id symlink and the node it
/// points at, the two halves of a macOS cu/tty pair, and `COM3` against
/// `\\.\COM3` all count as one port.
pub fn same_port(a: &str, b: &str) -> bool {
    let left = port_aliases(a);
    port_aliases(b).iter().any(|x| left.contains(x))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_telemetry_budget_is_read_checked_and_written_last() {
        let conn = "serial:/dev/ttyUSB0:460800?link=elrs&dtr=off&rts=off&tlm=low";
        let o = parse_serial_options(conn);
        assert_eq!((o.link.as_str(), o.telemetry.as_str()), ("elrs", "low"));
        assert_eq!(serial_query(&o), "?link=elrs&dtr=off&rts=off&tlm=low");
        assert!(validate_serial_options(conn).is_ok());
        assert_eq!(parse_serial_options("serial:x:1?tlm=nonsense").telemetry, "");
        assert_eq!(
            validate_serial_options("serial:x:1?tlm=nonsense").unwrap_err(),
            "tlm must be one of: low, high"
        );
        assert_eq!(
            serial_query(&parse_serial_options("serial:x:1?link=elrs")),
            "?link=elrs",
            "nothing is added by itself"
        );
    }

    #[test]
    fn boards_of_the_common_flight_controller_makers_are_flight_controllers() {
        for (hwid, product) in [
            ("USB VID:PID=2DAE:1016 SER=0001", "CubeOrange"),
            ("USB VID:PID=3162:0047 SER=0001", "Pixhawk 6X"),
            ("USB VID:PID=3185:0035", "Auterion FMU"),
            ("USB VID:PID=1209:5740 SER=00330", "MatekH743"),
            ("USB VID:PID=26AC:0011", "PX4 FMU v5.x"),
        ] {
            assert_eq!(
                classify_serial_device("/dev/cu.usbmodem1101", hwid, product),
                "usb",
                "{hwid}"
            );
            assert!(!is_bootloader_port("/dev/cu.usbmodem1101", hwid, product), "{hwid}");
        }
        assert_eq!(
            classify_serial_device("/dev/cu.usbmodem1101", "USB VID:PID=05AC:8600", "Keyboard"),
            "unknown"
        );
        assert_eq!(
            classify_serial_device("/dev/cu.usbserial-0001", "USB VID:PID=0403:6001", "FT232R"),
            "sik"
        );
    }

    #[test]
    fn names_of_one_node_are_one_port() {
        assert!(same_port("/dev/tty.usbmodem1", "/dev/cu.usbmodem1"));
        assert!(same_port("COM3", "\\\\.\\com3"));
        assert!(same_port("/dev/ttyACM0", "/DEV/TTYACM0"));
        assert!(!same_port("/dev/ttyACM0", "/dev/ttyACM1"));
        assert!(!same_port("", ""));
    }

    #[test]
    fn com_names_are_recognised_by_shape() {
        assert!(is_windows_com_port("COM7"));
        assert!(is_windows_com_port(" \\\\.\\COM12 "));
        assert!(!is_windows_com_port("COM"));
        assert!(!is_windows_com_port("/dev/ttyUSB0"));
    }

    #[test]
    fn px4_bootloaders_of_every_maker_are_recognised() {
        for name in ["PX4 BL FMU v6X.x", "ARK BL FPV.x", "ZeroOne BL X6", "BL FMU v5"] {
            assert!(is_bootloader_port("", "USB VID:PID=3185:0035", name), "{name}");
        }
        for name in ["Cube Orange BL", "PX4 FMU v6X", "Cable BLE one", "bl  fmu"] {
            assert!(!is_bootloader_port("", "", name), "{name}");
        }
    }
}
