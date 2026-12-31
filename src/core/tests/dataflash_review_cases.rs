//! The flight review of ArduPilot's on-board log. The flights are written here
//! with the message definitions of ArduPilot 4.3 and 4.6 (`LogStructure.h`).

use corvus_core::logs::dataflash;
use corvus_core::logs::flight_review::{review_bytes, review_log};
use serde_json::Value;

const COMMON: &[(&str, &str, &str)] = &[
    ("PARM", "QNff", "TimeUS,Name,Value,Default"),
    ("MSG", "QZ", "TimeUS,Message"),
    ("MODE", "QMBB", "TimeUS,Mode,ModeNum,Rsn"),
    ("ARM", "QBIBB", "TimeUS,ArmState,ArmChecks,Forced,Method"),
    ("EV", "QB", "TimeUS,Id"),
    ("ERR", "QBB", "TimeUS,Subsys,ECode"),
    ("VIBE", "QBfffI", "TimeUS,IMU,VibeX,VibeY,VibeZ,Clip"),
    (
        "MAG",
        "QBhhhhhhhhhBI",
        "TimeUS,I,MagX,MagY,MagZ,OfsX,OfsY,OfsZ,MOX,MOY,MOZ,Health,S",
    ),
    (
        "GPS",
        "QBBIHBcLLeffffB",
        "TimeUS,I,Status,GMS,GWk,NSats,HDop,Lat,Lng,Alt,Spd,GCrs,VZ,Yaw,U",
    ),
    ("POS", "QLLfff", "TimeUS,Lat,Lng,Alt,RelHomeAlt,RelOriginAlt"),
    ("ORGN", "QBLLe", "TimeUS,Type,Lat,Lng,Alt"),
    (
        "XKF1",
        "QBccCfffffffccce",
        "TimeUS,C,Roll,Pitch,Yaw,VN,VE,VD,dPD,PN,PE,PD,GX,GY,GZ,OH",
    ),
    (
        "XKF4",
        "QBcccccfffHBIHb",
        "TimeUS,C,SV,SP,SH,SM,SVT,errRP,OFN,OFE,FS,TS,SS,GPS,PI",
    ),
    (
        "RCOU",
        "QHHHHHHHHHHHHHH",
        "TimeUS,C1,C2,C3,C4,C5,C6,C7,C8,C9,C10,C11,C12,C13,C14",
    ),
    (
        "RCIN",
        "QHHHHHHHHHHHHHH",
        "TimeUS,C1,C2,C3,C4,C5,C6,C7,C8,C9,C10,C11,C12,C13,C14",
    ),
    ("RSSI", "Qff", "TimeUS,RXRSSI,RXLQ"),
    ("DSF", "QIHIIII", "TimeUS,Dp,Blk,Bytes,FMn,FMx,FAv"),
];
const V43: &[(&str, &str, &str)] = &[
    ("VER", "QBHBBBBIZH", "TimeUS,BT,BST,Maj,Min,Pat,FWT,GH,FWS,APJ"),
    (
        "ATT",
        "QccccCCCCB",
        "TimeUS,DesRoll,Roll,DesPitch,Pitch,DesYaw,Yaw,ErrRP,ErrYaw,AEKF",
    ),
    (
        "RATE",
        "Qffffffffffff",
        "TimeUS,RDes,R,ROut,PDes,P,POut,YDes,Y,YOut,ADes,A,AOut",
    ),
    (
        "BAT",
        "QBfffffcfB",
        "TimeUS,Instance,Volt,VoltR,Curr,CurrTot,EnrgTot,Temp,Res,RemPct",
    ),
    (
        "BARO",
        "QBffcfIffB",
        "TimeUS,I,Alt,Press,Temp,CRt,SMS,Offset,GndTemp,Health",
    ),
    ("PSCN", "Qffffffff", "TimeUS,TPN,PN,DVN,TVN,VN,DAN,TAN,AN"),
    (
        "ESC",
        "QBeeffcfcf",
        "TimeUS,Instance,RPM,RawRPM,Volt,Curr,Temp,CTot,MotTemp,Err",
    ),
    (
        "PM",
        "QHHHIIHHIIIIII",
        "TimeUS,LR,NLon,NL,MaxT,Mem,Load,ErrL,IntE,ErrC,SPIC,I2CC,I2CI,Ex",
    ),
    (
        "CTUN",
        "Qffffffefffhh",
        "TimeUS,ThI,ABst,ThO,ThH,DAlt,Alt,BAlt,DSAlt,SAlt,TAlt,DCRt,CRt",
    ),
];
const V46: &[(&str, &str, &str)] = &[
    ("VER", "QBHBBBBIZHBB", "TimeUS,BT,BST,Maj,Min,Pat,FWT,GH,FWS,APJ,BU,FV"),
    ("ATT", "QffffffB", "TimeUS,DesRoll,Roll,DesPitch,Pitch,DesYaw,Yaw,AEKF"),
    (
        "RATE",
        "Qfffffffffffff",
        "TimeUS,RDes,R,ROut,PDes,P,POut,YDes,Y,YOut,ADes,A,AOut,AOutSlew",
    ),
    (
        "BAT",
        "QBfffffcfBBB",
        "TimeUS,Inst,Volt,VoltR,Curr,CurrTot,EnrgTot,Temp,Res,RemPct,H,SH",
    ),
    (
        "BARO",
        "QBfffcfIffB",
        "TimeUS,I,Alt,AltAMSL,Press,Temp,CRt,SMS,Offset,GndTemp,Health",
    ),
    ("PSCN", "Qfffffffff", "TimeUS,DPN,TPN,PN,DVN,TVN,VN,DAN,TAN,AN"),
    (
        "ESC",
        "QBffffcfcf",
        "TimeUS,Instance,RPM,RawRPM,Volt,Curr,Temp,CTot,MotTemp,Err",
    ),
    (
        "PM",
        "QHHHIIHHIIIIIIQ",
        "TimeUS,LR,NLon,NL,MaxT,Mem,Load,ErrL,InE,ErC,SPIC,I2CC,I2CI,Ex,R",
    ),
    (
        "CTUN",
        "Qffffffefffhh",
        "TimeUS,ThI,ABst,ThO,ThH,DAlt,Alt,BAlt,DSAlt,SAlt,TAlt,DCRt,CRt",
    ),
];

struct Writer {
    out: Vec<u8>,
    known: Vec<(&'static str, &'static str, &'static str)>,
}

fn width(kind: u8) -> usize {
    match kind {
        b'b' | b'B' | b'M' => 1,
        b'h' | b'H' | b'c' | b'C' => 2,
        b'i' | b'I' | b'e' | b'E' | b'f' | b'L' | b'n' => 4,
        b'Q' => 8,
        b'N' => 16,
        b'Z' => 64,
        other => panic!("{other}"),
    }
}

fn padded(text: &str, n: usize) -> Vec<u8> {
    let mut raw = text.as_bytes().to_vec();
    raw.resize(n, 0);
    raw
}

impl Writer {
    fn new(version: &'static [(&'static str, &'static str, &'static str)]) -> Writer {
        let mut w = Writer {
            out: Vec::new(),
            known: COMMON.iter().chain(version).copied().collect(),
        };
        w.define(128, 89, "FMT", "BBnNZ", "Type,Length,Name,Format,Columns");
        for (i, (name, kinds, columns)) in w.known.clone().into_iter().enumerate() {
            let len = 3 + kinds.bytes().map(width).sum::<usize>();
            w.define(i as u8 + 1, len as u8, name, kinds, columns);
        }
        w
    }

    fn define(&mut self, id: u8, len: u8, name: &str, kinds: &str, columns: &str) {
        self.out.extend([0xA3, 0x95, 128, id, len]);
        self.out.extend(padded(name, 4));
        self.out.extend(padded(kinds, 16));
        self.out.extend(padded(columns, 64));
    }

    /// One record: the named columns, everything else zero.
    fn put(&mut self, name: &str, t: f64, values: &[(&str, f64)]) {
        self.put_text(name, t, values, "");
    }

    fn put_text(&mut self, name: &str, t: f64, values: &[(&str, f64)], text: &str) {
        let id = self.known.iter().position(|k| k.0 == name).unwrap();
        let (_, kinds, columns) = self.known[id];
        for (n, _) in values {
            assert!(columns.split(',').any(|c| c == *n), "{name}.{n}");
        }
        self.out.extend([0xA3, 0x95, id as u8 + 1]);
        for (kind, column) in kinds.bytes().zip(columns.split(',')) {
            let v = values.iter().find(|(n, _)| *n == column).map_or(0.0, |(_, v)| *v);
            match kind {
                b'Q' => self.out.extend(((t * 1e6).round() as u64).to_le_bytes()),
                b'b' => self.out.extend((v as i8).to_le_bytes()),
                b'B' | b'M' => self.out.push(v as u8),
                b'h' => self.out.extend((v as i16).to_le_bytes()),
                b'H' => self.out.extend((v as u16).to_le_bytes()),
                b'c' => self.out.extend(((v * 100.0).round() as i16).to_le_bytes()),
                b'C' => self.out.extend(((v * 100.0).round() as u16).to_le_bytes()),
                b'I' => self.out.extend((v as u32).to_le_bytes()),
                b'e' => self.out.extend(((v * 100.0).round() as i32).to_le_bytes()),
                b'L' => self.out.extend(((v * 1e7).round() as i32).to_le_bytes()),
                b'f' => self.out.extend((v as f32).to_le_bytes()),
                b'N' | b'Z' => self.out.extend(padded(text, width(kind))),
                other => panic!("{other}"),
            }
        }
    }

    fn param(&mut self, name: &str, value: f64) {
        self.put_text("PARM", 1.0, &[("Value", value)], name);
    }

    fn has(&self, name: &str, column: &str) -> bool {
        self.known
            .iter()
            .any(|k| k.0 == name && k.2.split(',').any(|c| c == column))
    }
}

const ARMED_AT: f64 = 5.0;
const LANDED_AT: f64 = 65.0;
const END: f64 = 70.0;

/// How a flight departs from an uneventful one.
#[derive(Default)]
struct Flight {
    plane: bool,
    pinned: bool,
    cut: bool,
    second_core: bool,
    vibration: f64,
}

/// A minute in the air, the log running from before arming to after landing.
fn fly(version: &'static [(&'static str, &'static str, &'static str)], flight: &Flight) -> Writer {
    let mut w = Writer::new(version);
    let name = if flight.plane {
        "ArduPlane V4.6.0 (0a1b2c3d)"
    } else {
        "ArduCopter V4.6.0 (0a1b2c3d)"
    };
    let build = if flight.plane { 3.0 } else { 2.0 };
    if w.has("VER", "BU") {
        w.put_text("VER", 1.0, &[("BU", build)], name);
    } else {
        w.put_text("VER", 1.0, &[], name);
    }
    w.put_text("MSG", 1.0, &[], name);
    w.put_text("MSG", 1.0, &[], "CubeOrange 003A0027 31385119 37333335");
    if flight.plane {
        for (pin, function) in [(1, 4.0), (2, 19.0), (3, 70.0), (4, 21.0)] {
            w.param(&format!("SERVO{pin}_FUNCTION"), function);
        }
    } else {
        w.param("FRAME_CLASS", 1.0);
        // Motor 1 sits on the last pin.
        for (pin, function) in [(1, 34.0), (2, 35.0), (3, 36.0), (4, 33.0)] {
            w.param(&format!("SERVO{pin}_FUNCTION"), function);
        }
        w.param("MOT_PWM_MIN", 1000.0);
        w.param("MOT_PWM_MAX", 2000.0);
        w.param("MOT_SPIN_MAX", 0.95);
    }
    w.put("MODE", 1.0, &[("Mode", 5.0), ("ModeNum", 5.0)]);
    w.put("ORGN", 1.5, &[("Type", 1.0), ("Lat", 1.0), ("Lng", 1.0), ("Alt", 1.0)]);
    w.put(
        "ORGN",
        2.0,
        &[("Type", 0.0), ("Lat", 48.0795), ("Lng", 11.6385), ("Alt", 550.0)],
    );
    let steps = (END * 10.0) as usize;
    let mut landed = false;
    for step in 10..steps {
        let t = step as f64 / 10.0;
        if step == (ARMED_AT * 10.0) as usize {
            w.put("ARM", t, &[("ArmState", 1.0)]);
        }
        if t >= LANDED_AT && !landed {
            landed = true;
            if flight.cut {
                break;
            }
            w.put("ARM", t, &[("ArmState", 0.0)]);
        }
        let air = (ARMED_AT..LANDED_AT).contains(&t);
        let wave = (t * 0.7).sin();
        let height = if air { 20.0 } else { 0.0 };
        let yaw = (350.0 + t).rem_euclid(360.0);
        let des_yaw = if flight.plane { 0.0 } else { yaw };
        w.put(
            "ATT",
            t,
            &[
                ("DesRoll", 5.0 * wave),
                ("Roll", 5.0 * wave + 0.3),
                ("DesPitch", -4.0 * wave),
                ("Pitch", -4.0 * wave),
                ("DesYaw", des_yaw),
                ("Yaw", yaw),
            ],
        );
        w.put(
            "RATE",
            t,
            &[("RDes", 90.0 * wave), ("R", 90.0 * wave), ("P", 1.0), ("Y", 1.0)],
        );
        for core in 0..2 {
            let c = f64::from(core);
            let flown = f64::from(u8::from(flight.second_core));
            let bad = c != flown;
            let north = if bad { 9000.0 } else { 30.0 * wave };
            w.put(
                "XKF1",
                t,
                &[
                    ("C", c),
                    ("PN", north),
                    ("PE", t),
                    ("PD", -height),
                    ("VN", 2.0),
                    ("GX", 0.1),
                ],
            );
            let ratio = if bad { 3.0 } else { 0.2 };
            w.put(
                "XKF4",
                t,
                &[
                    ("C", c),
                    ("SV", ratio),
                    ("SP", ratio),
                    ("SH", ratio),
                    ("SM", ratio),
                    ("PI", flown),
                ],
            );
        }
        w.put("PSCN", t, &[("TPN", 30.0 * wave), ("TVN", 2.0)]);
        w.put(
            "VIBE",
            t,
            &[
                ("VibeX", 4.0),
                ("VibeY", 5.0),
                ("VibeZ", 6.0 + flight.vibration),
                ("Clip", 2.0),
            ],
        );
        w.put("MAG", t, &[("MagX", 200.0), ("MagY", 50.0), ("MagZ", 430.0)]);
        let fix = [
            ("Status", 3.0),
            ("NSats", 17.0),
            ("Lat", 48.0795),
            ("Lng", 11.6385),
            ("U", 1.0),
        ];
        w.put(
            "GPS",
            t,
            &[&fix[..], &[("Alt", 550.0 + height), ("Spd", 2.0), ("GCrs", 90.0)]].concat(),
        );
        w.put("POS", t, &[("Alt", 550.0 + height)]);
        if w.has("BARO", "AltAMSL") {
            w.put(
                "BARO",
                t,
                &[("Alt", height), ("AltAMSL", 551.0 + height), ("Temp", 31.5)],
            );
        } else {
            w.put("BARO", t, &[("Alt", height), ("Temp", 31.5)]);
        }
        w.put(
            "BAT",
            t,
            &[
                ("Volt", 16.0 - t / 100.0),
                ("Curr", 14.0),
                ("CurrTot", t * 4.0),
                ("RemPct", 80.0),
            ],
        );
        w.put("PM", t, &[("Load", 412.0)]);
        w.put("CTUN", t, &[("ThO", if flight.plane { 45.0 } else { 0.4 })]);
        let pwm = if air { 1450.0 } else { 1000.0 };
        let first = if flight.pinned && air { 1950.0 } else { pwm };
        w.put(
            "RCOU",
            t,
            &[("C1", pwm), ("C2", pwm), ("C3", pwm + 100.0), ("C4", first)],
        );
        w.put(
            "RCIN",
            t,
            &[("C1", 1500.0), ("C2", 1000.0), ("C3", 1500.0), ("C4", 1500.0)],
        );
        w.put("ESC", t, &[("Instance", 1.0), ("RPM", 6000.0)]);
    }
    w
}

fn review(w: &Writer) -> Value {
    let log = dataflash::read(&w.out).unwrap_or_else(|e| panic!("{e}"));
    review_log(&log, "00000012.BIN", "normal")
}

fn problems(review: &Value) -> Vec<String> {
    review["findings"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|f| matches!(f["level"].as_str(), Some("critical" | "warning")))
        .map(|f| f["text"].as_str().unwrap().to_string())
        .collect()
}

fn plot<'a>(review: &'a Value, id: &str) -> Option<&'a Value> {
    review["plots"].as_array().unwrap().iter().find(|p| p["id"] == id)
}

fn series(review: &Value, id: &str, name: &str) -> Vec<f64> {
    let p = plot(review, id).unwrap_or_else(|| panic!("no plot {id}"));
    let s = p["series"].as_array().unwrap().iter().find(|s| s["name"] == name);
    let s = s.unwrap_or_else(|| panic!("no {name} in {id}"));
    s["y"].as_array().unwrap().iter().filter_map(Value::as_f64).collect()
}

fn near(values: &[f64], want: f64) {
    assert!(!values.is_empty());
    assert!(
        values.iter().all(|v| (v - want).abs() < 0.02),
        "{:?} is not {want}",
        &values[..3]
    );
}

#[test]
fn a_clean_copter_has_every_plot_and_no_problem() {
    for version in [V43, V46] {
        let r = review(&fly(version, &Flight::default()));
        assert_eq!(problems(&r), Vec::<String>::new());
        assert_eq!(r["findings"][0]["level"], "ok");
        for id in [
            "track",
            "altitude",
            "pos_x",
            "velocity",
            "att_roll",
            "att_yaw",
            "rate_roll",
            "rate_error",
            "thrust",
            "actuators",
            "esc",
            "ekf",
            "alt_sources",
            "gps_velocity",
            "bias",
            "vibration",
            "clipping",
            "mag",
            "baro",
            "gps",
            "battery",
            "power",
            "cpu",
            "manual",
        ] {
            assert!(plot(&r, id).is_some(), "no plot {id}");
        }
        assert_eq!(r["summary"]["sys_name"], "ArduPilot");
        assert_eq!(r["summary"]["airframe"], "Copter (Quad)");
        assert_eq!(r["summary"]["sw"], "ArduCopter V4.6.0 (0a1b2c3d)");
        assert_eq!(r["summary"]["hw"], "CubeOrange");
        assert_eq!(r["summary"]["armed_s"], 60.0);
        assert_eq!(r["summary"]["truncated"], false);
        assert!(!r.to_string().contains("PX4"), "an ArduPilot review speaks of PX4");
    }
}

#[test]
fn the_values_arrive_in_the_units_of_the_plots() {
    for version in [V43, V46] {
        let r = review(&fly(version, &Flight::default()));
        near(&series(&r, "cpu", "CPU load"), 41.2);
        near(&series(&r, "esc", "ESC 2"), 6000.0);
        near(&series(&r, "power", "Remaining"), 80.0);
        near(&series(&r, "vibration", "Accel IMU 0"), 6.0);
        near(&series(&r, "ekf", "Position"), 0.2);
        near(&series(&r, "bias", "Gyro X"), 0.1);
        near(&series(&r, "mag", "Mag 0"), 0.4768);
        near(&series(&r, "manual", "Pitch stick"), 1.0);
        near(&series(&r, "gps_velocity", "GPS"), 2.0);
        let gps = series(&r, "alt_sources", "GPS altitude (MSL)");
        let baro = series(&r, "alt_sources", "Barometer altitude");
        assert!(
            (gps[300] - 570.0).abs() < 0.1 && (baro[300] - 570.0).abs() < 1.1,
            "{} {}",
            gps[300],
            baro[300]
        );
        let (roll, target) = (
            series(&r, "att_roll", "Roll estimate"),
            series(&r, "att_roll", "Roll setpoint"),
        );
        assert!(roll.iter().zip(&target).all(|(a, b)| (a - b - 0.3).abs() < 0.02));
        let (yaw, target) = (
            series(&r, "att_yaw", "Yaw estimate"),
            series(&r, "att_yaw", "Yaw setpoint"),
        );
        assert!(yaw.iter().zip(&target).all(|(a, b)| (a - b).abs() < 0.02));
        let rate = series(&r, "rate_roll", "Roll rate");
        assert!(rate.iter().copied().fold(0.0, f64::max) > 89.0);
    }
}

#[test]
fn a_flight_in_one_mode_keeps_it_to_the_end() {
    let r = review(&fly(V46, &Flight::default()));
    let modes = r["modes"].as_array().unwrap();
    assert_eq!(modes.len(), 1);
    assert_eq!(modes[0]["mode"], "LOITER");
    assert!(modes[0]["end"].as_f64().unwrap() > 68.0);
}

#[test]
fn a_mode_change_and_a_return_are_named() {
    let mut w = fly(V46, &Flight::default());
    w.put("MODE", 70.0, &[("ModeNum", 6.0)]);
    w.put("MODE", 75.0, &[("ModeNum", 99.0)]);
    w.put("MODE", 80.0, &[("ModeNum", 9.0)]);
    w.put("EV", 85.0, &[("Id", 18.0)]);
    let r = review(&w);
    let names: Vec<&str> = r["modes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["mode"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["LOITER", "RTL", "Mode 99", "LAND"]);
    let text = r["findings"].to_string();
    assert!(
        text.contains("The aircraft flew RTL") && text.contains("ArduPilot also selects that"),
        "{text}"
    );
}

#[test]
fn the_motor_on_its_limit_is_named_by_its_number_not_its_pin() {
    let r = review(&fly(
        V46,
        &Flight {
            pinned: true,
            ..Flight::default()
        },
    ));
    let found = problems(&r);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].starts_with("Motor 1 was pinned at full output"), "{found:?}");
}

#[test]
fn a_plane_is_not_judged_by_its_servos_or_a_yaw_it_does_not_command() {
    let r = review(&fly(
        V46,
        &Flight {
            plane: true,
            ..Flight::default()
        },
    ));
    assert_eq!(problems(&r), Vec::<String>::new());
    assert_eq!(plot(&r, "actuators").unwrap()["unit"], "µs");
    assert_eq!(plot(&r, "att_yaw").unwrap()["series"].as_array().unwrap().len(), 1);
    assert_eq!(r["modes"][0]["mode"], "FBWA");
    assert_eq!(r["summary"]["airframe"], "Plane");
    near(&series(&r, "thrust", "Thrust"), 0.45);
}

#[test]
fn only_the_core_the_vehicle_flew_on_is_judged() {
    let r = review(&fly(
        V46,
        &Flight {
            second_core: true,
            ..Flight::default()
        },
    ));
    assert_eq!(problems(&r), Vec::<String>::new());
    assert!(series(&r, "pos_x", "Estimate").iter().all(|v| v.abs() < 31.0));
}

#[test]
fn vibration_is_the_worst_axis() {
    let r = review(&fly(
        V46,
        &Flight {
            vibration: 40.0,
            ..Flight::default()
        },
    ));
    assert_eq!(problems(&r), ["Vibration peaked at 46 m/s²"]);
}

/// Records are read in file order, so an event is spliced in where it happened.
fn with_errors(errors: &[(f64, f64, f64)]) -> Value {
    let mut w = fly(V46, &Flight::default());
    for (t, subsystem, code) in errors {
        w.put("ERR", *t, &[("Subsys", *subsystem), ("ECode", *code)]);
    }
    review(&w)
}

#[test]
fn a_radio_failsafe_has_a_duration_and_a_message() {
    let r = with_errors(&[(30.0, 5.0, 1.0), (40.0, 5.0, 0.0)]);
    let found = problems(&r);
    assert!(found.contains(&"In failsafe for 10 s".to_string()), "{found:?}");
    assert!(
        found.contains(&"The RC link reported a signal loss in flight".to_string()),
        "{found:?}"
    );
    assert!(
        found.contains(&"1 error-level message(s) in the flight log".to_string()),
        "{found:?}"
    );
    let messages = r["messages"].to_string();
    assert!(messages.contains("Radio failsafe: triggered") && messages.contains("Radio failsafe: resolved"));
}

#[test]
fn a_battery_failsafe_ends_with_the_flight() {
    let r = with_errors(&[(55.0, 6.0, 1.0)]);
    assert!(
        problems(&r).contains(&"In failsafe for 10 s".to_string()),
        "{:?}",
        problems(&r)
    );
}

#[test]
fn a_crash_is_critical_and_a_refused_mode_is_not() {
    let r = with_errors(&[(30.0, 12.0, 1.0)]);
    assert_eq!(r["findings"][0]["level"], "critical");
    assert_eq!(
        r["findings"][0]["text"],
        "ArduPilot's own checks fired: the crash check saw a crash"
    );
    let r = with_errors(&[(30.0, 10.0, 3.0)]);
    assert_eq!(problems(&r), Vec::<String>::new());
    assert!(r["messages"].to_string().contains("Mode change to"));
}

#[test]
fn a_log_cut_in_flight_says_so_and_padding_does_not() {
    let mut w = fly(
        V46,
        &Flight {
            cut: true,
            ..Flight::default()
        },
    );
    w.put("BAT", LANDED_AT, &[("Volt", 15.0)]);
    let whole = w.out.len();
    w.out.truncate(whole - 9);
    let r = review(&w);
    assert_eq!(r["summary"]["truncated"], true);
    assert_eq!(problems(&r), ["The log ends mid-record"]);
    assert!(r["armed"][0]["end"].as_f64().unwrap() > 63.0);

    let mut w = fly(V46, &Flight::default());
    w.out.resize(w.out.len() + 4000, 0xFF);
    assert_eq!(review(&w)["summary"]["truncated"], false);
}

#[test]
fn dropped_records_are_a_note() {
    let mut w = fly(V46, &Flight::default());
    w.put("DSF", END, &[("Dp", 12.0)]);
    let r = review(&w);
    assert_eq!(problems(&r), Vec::<String>::new());
    assert!(r["findings"].to_string().contains("The logger dropped 12 record(s)"));
}

#[test]
fn a_damaged_stretch_is_skipped() {
    let mut w = fly(V46, &Flight::default());
    let middle = w.out.len() / 2;
    for (i, b) in w.out[middle..middle + 700].iter_mut().enumerate() {
        *b = (i * 37 % 251) as u8;
    }
    let r = review(&w);
    assert_eq!(problems(&r), Vec::<String>::new());
    assert!(r["summary"]["duration_s"].as_f64().unwrap() < 75.0);
}

#[test]
fn no_damage_makes_the_reader_panic() {
    let whole = fly(V43, &Flight::default()).out;
    let head = &whole[..12_000];
    for cut in (0..head.len()).step_by(41) {
        let _ = dataflash::read(&head[..cut]);
    }
    for at in 0..2_600 {
        for value in [0u8, 0x7F, 0xFF] {
            let mut bad = head.to_vec();
            bad[at] = value;
            let read = dataflash::read(&bad);
            if let (Ok(log), true) = (read, at % 7 == 0) {
                let _ = review_log(&log, "x.bin", "normal");
            }
        }
    }
}

#[test]
fn the_review_takes_the_bytes_of_either_stack() {
    let w = fly(V46, &Flight::default());
    let r = review_bytes(&w.out, "00000012.BIN", "normal").unwrap();
    assert_eq!(r["summary"]["name"], "00000012.BIN");
    let renamed = review_bytes(&w.out, "field_day.bin", "normal").unwrap();
    assert_eq!(renamed["summary"]["name"], "field_day.bin");
    let e = review_bytes(b"\xa3\x95nothing more", "x.bin", "normal").unwrap_err();
    assert!(format!("{e:?}").contains("holds no message definitions"), "{e:?}");
    let empty = Writer::new(V46);
    let e = review_bytes(&empty.out, "x.bin", "normal").unwrap_err();
    assert!(format!("{e:?}").contains("no records with a time stamp"), "{e:?}");
}

#[test]
fn a_plane_failsafe_shows_in_the_reason_of_its_mode_change() {
    let with_reason = |reason: f64| {
        let mut w = fly(
            V46,
            &Flight {
                plane: true,
                ..Flight::default()
            },
        );
        w.put("MODE", 30.0, &[("ModeNum", 11.0), ("Rsn", reason)]);
        w.put("MODE", 45.0, &[("ModeNum", 5.0), ("Rsn", 48.0)]);
        problems(&review(&w))
    };
    let found = with_reason(3.0);
    assert!(found.contains(&"In failsafe for 15 s".to_string()), "{found:?}");
    assert!(
        found.contains(&"The RC link reported a signal loss in flight".to_string()),
        "{found:?}"
    );
    assert_eq!(with_reason(4.0), ["In failsafe for 15 s"]);
    assert_eq!(with_reason(25.0), ["In failsafe for 15 s"]);
    assert_eq!(with_reason(1.0), Vec::<String>::new());
}

#[test]
fn the_servos_of_a_helicopter_are_not_motors() {
    let mut w = fly(
        V46,
        &Flight {
            pinned: true,
            ..Flight::default()
        },
    );
    w.param("FRAME_CLASS", 6.0);
    let r = review(&w);
    assert_eq!(problems(&r), Vec::<String>::new());
    assert_eq!(plot(&r, "actuators").unwrap()["unit"], "µs");
}

#[test]
fn a_fence_breach_names_the_fence() {
    let r = with_errors(&[(30.0, 9.0, 5.0)]);
    assert!(r["messages"]
        .to_string()
        .contains("Fence breach: maximum altitude, polygon"));
}

#[test]
fn the_raw_columns_carry_their_sensor_and_the_parameters() {
    let w = fly(V46, &Flight::default());
    let reviewed = corvus_core::logs::flight_review::reviewed_bytes(&w.out, "a.bin", "normal").unwrap();
    let doc = corvus_core::logs::explore::describe(&w.out, false, &reviewed.data, reviewed.base).unwrap();
    assert_eq!(doc["stack"], "ArduPilot");
    // the written flight is level from its first sample to its last
    assert_eq!(doc["anchor"], serde_json::json!({"t": 4.0, "kind": "armed"}));
    assert!(!doc["params"].as_object().unwrap().is_empty());
    let raw = doc["raw"].as_array().unwrap();
    let vibe = raw.iter().find(|m| m["name"] == "VIBE").unwrap();
    assert!(vibe["instance"].is_string(), "{vibe}");
    let keys = [
        "ATT/Roll".to_string(),
        format!("VIBE#{}/VibeX", vibe["instance"].as_str().unwrap()),
    ];
    let lines = corvus_core::logs::explore::lines(&w.out, false, &keys, reviewed.base).unwrap();
    let count = |i: usize| lines[i]["x"].as_array().unwrap().len();
    assert!(count(0) > 100 && count(1) > 10);
    assert!(lines[0]["x"][0].as_f64().unwrap().abs() < 1.0);
    for key in ["altitude", "roll", "voltage", "throttle"] {
        assert!(
            doc["signals"].as_array().unwrap().iter().any(|s| s["key"] == key),
            "{key}"
        );
    }
}
