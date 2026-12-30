//! Which parameters PX4 v1.18.0 lets a command or a mission item set, from its
//! `mavlink_command_params.hpp`. One it does not use must be 0 or NaN, or the
//! command is denied and the whole mission turned down. Earlier releases ignore
//! them, so what passes here passes everywhere.

/// (command, mission item, command message): bit n allows param n + 1.
const MASKS: &[(i64, u8, u8)] = &[
    (16, 0x7B, 0x7B),
    (17, 0x7C, 0x7C),
    (19, 0x7F, 0x7F),
    (20, 0x00, 0x00),
    (21, 0x7B, 0x7B),
    (22, 0x78, 0x78),
    (31, 0x7B, 0x7B),
    (80, 0x77, 0x77),
    (84, 0x78, 0x7B),
    (85, 0x7C, 0x7F),
    (93, 0x0F, 0x0F),
    (112, 0x01, 0x01),
    (114, 0x01, 0x01),
    (176, 0x07, 0x07),
    (177, 0x03, 0x03),
    (178, 0x07, 0x07),
    (179, 0x7F, 0x7F),
    (189, 0x70, 0x70),
    (195, 0x70, 0x71),
    (196, 0x71, 0x71),
    (197, 0x01, 0x01),
    (201, 0x07, 0x07),
    (206, 0x0F, 0x0F),
    (211, 0x03, 0x03),
    (212, 0x03, 0x03),
    (214, 0x07, 0x07),
    (400, 0x03, 0x03),
    (420, 0x07, 0x07),
    (530, 0x03, 0x03),
    (532, 0x07, 0x07),
    (534, 0x07, 0x07),
    (611, 0x00, 0x70),
    (2000, 0x0F, 0x0F),
    (2001, 0x01, 0x01),
    (2003, 0x0F, 0x0F),
    (2500, 0x07, 0x07),
    (2501, 0x03, 0x03),
    (3000, 0x03, 0x03),
    (4501, 0x73, 0x00),
    (5000, 0x70, 0x00),
    (5001, 0x31, 0x01),
    (5002, 0x31, 0x01),
    (5003, 0x31, 0x01),
    (5004, 0x31, 0x01),
    (5100, 0x70, 0x00),
    (42600, 0x0F, 0x0F),
];

/// How a message carries params 5 and 6.
#[derive(Clone, Copy, PartialEq)]
pub enum Place {
    /// Floats, or the numbers of an item in MAV_FRAME_MISSION: 0 is unset.
    Plain,
    /// Degrees times 1e7: 0 is a place, only the two ends of the range are unset.
    Degrees,
}

/// The first parameter (1 to 7) PX4 v1.18.0 refuses, or None. A command its
/// table does not list is let through, as PX4 does.
pub fn refused_param(command: i64, params: &[f64; 7], mission: bool, place: Place) -> Option<usize> {
    let (_, item, message) = MASKS.iter().find(|(c, _, _)| *c == command)?;
    let mut mask = if mission { *item } else { *message };
    if command == 22 {
        mask |= 1;
    }
    (0..7)
        .find(|&i| {
            let p = params[i];
            let unset = if place == Place::Degrees && (i == 4 || i == 5) {
                p == f64::from(i32::MAX) || p == f64::from(i32::MIN)
            } else {
                p == 0.0 || p.is_nan()
            };
            !unset && mask & (1 << i) == 0
        })
        .map(|i| i + 1)
}
