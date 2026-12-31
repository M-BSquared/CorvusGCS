//! What a comparison of flights comes to: the numbers held against each other,
//! which parameters count as changed and which signals may stand together. The
//! Compare view and the log tools of the MCP server use the same rules.

/// The logs compared at once.
pub const MAX_LOGS: usize = 4;

/// What is made of a signal over a stretch of time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum How {
    Highest,
    /// The value furthest from zero, without its sign.
    Largest,
    Average,
    /// What it lost from the first to the last sample.
    Used,
}

/// Name, signal and what is made of it.
pub const FACTS: [(&str, &str, How); 11] = [
    ("Highest altitude", "altitude", How::Highest),
    ("Highest ground speed", "groundspeed", How::Highest),
    ("Highest airspeed", "airspeed", How::Highest),
    ("Largest roll", "roll", How::Largest),
    ("Largest pitch", "pitch", How::Largest),
    ("Peak vibration", "vibration", How::Highest),
    ("Average throttle", "throttle", How::Average),
    ("Average battery voltage", "voltage", How::Average),
    ("Peak current", "current", How::Highest),
    ("Battery used", "remaining", How::Used),
    ("Average wind", "wind", How::Average),
];

/// One number of the samples from `range.0` to `range.1`; `None` without any.
pub fn fact(x: &[f64], y: &[f64], range: (f64, f64), how: How) -> Option<f64> {
    let inside: Vec<f64> = x
        .iter()
        .zip(y)
        .filter(|(x, y)| **x >= range.0 && **x <= range.1 && y.is_finite())
        .map(|(_, y)| *y)
        .collect();
    let (first, last) = (*inside.first()?, *inside.last()?);
    Some(match how {
        How::Highest => inside.iter().copied().fold(f64::MIN, f64::max),
        How::Largest => inside.iter().fold(0.0, |a, v| f64::max(a, v.abs())),
        How::Average => inside.iter().sum::<f64>() / inside.len() as f64,
        How::Used => first - last,
    })
}

/// Whether two values of a parameter count as different. A recording and an
/// on-board log round a float differently.
pub fn differ(a: f64, b: f64) -> bool {
    (a - b).abs() > 1e-5 * a.abs().max(b.abs()).max(1e-3)
}

/// Whether a signal of this scope (`all`, `stack` or `log`) means the same in
/// two logs, each named by its autopilot and its format.
pub fn comparable(scope: &str, a: (&str, &str), b: (&str, &str)) -> bool {
    match scope {
        "all" => true,
        "stack" => a.0 == b.0,
        _ => a == b,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_number_is_taken_inside_the_stretch_only() {
        let (x, y) = ([0.0, 1.0, 2.0, 3.0], [9.0, -4.0, 2.0, f64::NAN]);
        assert_eq!(fact(&x, &y, (1.0, 3.0), How::Highest), Some(2.0));
        assert_eq!(fact(&x, &y, (1.0, 3.0), How::Largest), Some(4.0));
        assert_eq!(fact(&x, &y, (1.0, 3.0), How::Average), Some(-1.0));
        assert_eq!(fact(&x, &y, (0.0, 3.0), How::Used), Some(7.0));
        assert_eq!(fact(&x, &y, (3.0, 9.0), How::Highest), None);
    }

    #[test]
    fn rounding_is_not_a_change() {
        assert!(!differ(0.15, 0.150_000_006));
        assert!(differ(0.15, 0.1501));
        assert!(!differ(0.0, 0.0));
    }

    #[test]
    fn a_signal_of_one_format_stays_in_it() {
        let (px4, ap, tlog) = (("PX4", "log"), ("ArduPilot", "log"), ("PX4", "tlog"));
        assert!(comparable("all", px4, ap));
        assert!(!comparable("stack", px4, ap) && comparable("stack", px4, tlog));
        assert!(!comparable("log", px4, tlog) && comparable("log", px4, px4));
    }
}
