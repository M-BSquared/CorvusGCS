//! A signing key file that holds no key is said so, whatever is in it. In a
//! file of its own because the path comes from the environment.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::time::{Duration, Instant};

use corvus_core::bridge::{Bridge, BridgeConfig};
use corvus_core::store::VehicleStateStore;

#[test]
fn sixty_four_bytes_that_are_no_hex_digits_are_refused_in_words() {
    let dir = std::env::temp_dir().join(format!("corvus-signing-key-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let key = dir.join("key");
    let text = format!("a{}b", "\u{e9}".repeat(31));
    assert_eq!(text.len(), 64);
    std::fs::write(&key, text).unwrap();
    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).unwrap();
    std::env::set_var("CORVUS_MAVLINK_SIGNING_KEY_FILE", &key);
    let store = Arc::new(VehicleStateStore::new());
    let bridge = Bridge::new(
        Arc::clone(&store),
        BridgeConfig::new("udp:127.0.0.1:0", dir.join("logs")),
    );
    bridge.start();
    let said = || {
        store
            .get("link_error")
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_default()
    };
    let end = Instant::now() + Duration::from_secs(5);
    while said().is_empty() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(5));
    }
    let text = said();
    bridge.stop();
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(
        text,
        "MAVLink signing key unusable: MAVLink signing key must be 32 raw bytes or 64 hex characters"
    );
}
