//! The forwarding routes: the TCP router's keys ride the same status answer
//! as the UDP mirror's frozen one, `POST /api/forwarding` validates and
//! persists them, and a settings block builds the router the config asks for.

use std::net::TcpListener;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use corvus_core::{Core, CoreBuilder, Options as CoreOptions, VehicleModule};
use serde_json::{json, Value as Json};

fn free_tcp_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

fn core_in(name: &str, config: Json) -> (Core, PathBuf) {
    let dir = std::env::temp_dir().join(format!("corvus-forwarding-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("config.json"), config.to_string()).unwrap();
    let core = CoreBuilder::new(CoreOptions::in_dir(&dir))
        .module(VehicleModule::new())
        .build()
        .unwrap();
    core.start().unwrap();
    (core, dir)
}

fn call(core: &Core, method: &str, path: &str, body: Json) -> (u16, Json) {
    let payload = if body.is_null() {
        None
    } else {
        body.as_object().cloned()
    };
    core.internal_call(method, path, payload)
}

fn forwarding_of(core: &Core) -> Json {
    call(core, "GET", "/api/forwarding", Json::Null).1
}

fn wait_for(what: &str, limit: Duration, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + limit;
    while Instant::now() < end {
        if done() {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    panic!("timed out waiting for {what}");
}

/// The `forwarding` block as it was saved to disk.
fn saved_block(dir: &std::path::Path) -> Json {
    let text = std::fs::read_to_string(dir.join("config.json")).unwrap();
    let config: Json = serde_json::from_str(&text).unwrap();
    config["forwarding"].clone()
}

#[test]
fn the_off_status_carries_the_router_defaults() {
    let (core, dir) = core_in("off", json!({"mavlink_connection": "udp:127.0.0.1:24599"}));
    let (status, answer) = call(&core, "GET", "/api/forwarding", Json::Null);
    assert_eq!(status, 200);
    assert_eq!(answer["running"], false);
    for (key, want) in [
        ("tcp_running", json!(false)),
        ("tcp_listen_host", json!("127.0.0.1")),
        ("tcp_listen_port", json!(0)),
        ("tcp_listen_port_requested", json!(0)),
        ("tcp_frames_sent", json!(0)),
        ("tcp_frames_received", json!(0)),
        ("tcp_commands_refused", json!(0)),
        ("own_frames_mirrored", json!(0)),
        ("tcp_notice", json!("")),
        ("tcp_error", json!("")),
    ] {
        assert_eq!(&answer[key], &want, "{key}");
    }
    assert_eq!(answer["tcp_peers"], json!([]));
    core.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_off_status_names_the_full_running_key_set() {
    let (core, dir) = core_in("keys", json!({"mavlink_connection": "udp:127.0.0.1:24594"}));
    let (_, answer) = call(&core, "GET", "/api/forwarding", Json::Null);
    let mut got: Vec<&str> = answer.as_object().unwrap().keys().map(|k| k.as_str()).collect();
    got.sort_unstable();
    let mut want: Vec<&str> = [
        // the frozen status() keys
        "running",
        "host",
        "port",
        "listen_host",
        "listen_port",
        "listen_port_requested",
        "allow_commands",
        "endpoints",
        "peers",
        "targets",
        "frames_sent",
        "datagrams_received",
        "frames_injected",
        "dropped",
        "sysid_conflict",
        "commands_refused",
        "commands_refused_from",
        "loop_blocked",
        "notice",
        "error",
        // the routing() keys merged at the top level
        "tcp_running",
        "tcp_listen_host",
        "tcp_listen_port",
        "tcp_listen_port_requested",
        "tcp_peers",
        "tcp_frames_sent",
        "tcp_frames_received",
        "tcp_commands_refused",
        "own_frames_mirrored",
        "tcp_notice",
        "tcp_error",
    ]
    .to_vec();
    want.sort_unstable();
    assert_eq!(
        got,
        want,
        "the off answer carries every key the running answer carries; missing: {:?}, extra: {:?}",
        want.iter().filter(|k| !got.contains(k)).collect::<Vec<_>>(),
        got.iter().filter(|k| !want.contains(k)).collect::<Vec<_>>(),
    );
    core.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn post_forwarding_validates_and_persists_the_router_keys() {
    let (core, dir) = core_in("post", json!({"mavlink_connection": "udp:127.0.0.1:24598"}));
    for (name, bad) in [
        ("over the range", json!({"tcp_listen_port": 65536})),
        ("negative", json!({"tcp_listen_port": -1})),
        ("not an integer", json!({"tcp_listen_port": "14552"})),
        ("not a number", json!({"tcp_listen_port": true})),
    ] {
        let (status, answer) = call(&core, "POST", "/api/forwarding", bad);
        assert_eq!(
            (status, answer["error"].as_str()),
            (400, Some("tcp_listen_port must be 0-65535")),
            "{name}"
        );
    }
    let (status, answer) = call(
        &core,
        "POST",
        "/api/forwarding",
        json!({"tcp_listen_port": 0, "tcp_listen_host": " 10.0.0.3 "}),
    );
    assert_eq!((status, &answer["ok"]), (200, &json!(true)), "{answer}");
    assert_eq!(answer["status"]["tcp_running"], false);
    assert_eq!(answer["status"]["tcp_listen_port"], 0);
    assert_eq!(answer["status"]["tcp_listen_port_requested"], 0);
    assert_eq!(answer["status"]["tcp_listen_host"], "10.0.0.3");
    let block = saved_block(&dir);
    assert_eq!(block["tcp_listen_port"], 0);
    assert_eq!(block["tcp_listen_host"], "10.0.0.3");

    // A host that is blank after trimming is not persisted, like `host`.
    let (status, _) = call(&core, "POST", "/api/forwarding", json!({"tcp_listen_host": "  "}));
    assert_eq!(status, 200);
    assert_eq!(saved_block(&dir)["tcp_listen_host"], "10.0.0.3");

    // The off answer of GET carries the persisted block, not the defaults.
    let answer = forwarding_of(&core);
    assert_eq!(answer["running"], false);
    assert_eq!(answer["tcp_running"], false);
    assert_eq!(answer["tcp_listen_host"], "10.0.0.3");
    assert_eq!(answer["tcp_listen_port"], 0);
    core.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_running_status_merges_the_router_keys() {
    let tcp_port = free_tcp_port();
    let (core, dir) = core_in("running", json!({"mavlink_connection": "udp:127.0.0.1:24597"}));
    let (status, answer) = call(
        &core,
        "POST",
        "/api/forwarding",
        json!({"enabled": true, "listen_port": 0, "tcp_listen_port": tcp_port}),
    );
    assert_eq!((status, &answer["ok"]), (200, &json!(true)), "{answer}");
    let st = &answer["status"];
    assert_eq!(st["running"], true);
    assert_eq!(st["tcp_running"], true);
    assert_eq!(st["tcp_listen_port"], json!(tcp_port));
    assert_eq!(st["tcp_listen_port_requested"], json!(tcp_port));
    assert_eq!(st["tcp_listen_host"], "127.0.0.1");
    assert_eq!(st["tcp_peers"], json!([]));
    let block = saved_block(&dir);
    assert_eq!(block["tcp_listen_port"], json!(tcp_port));

    // A station that dials the router's port shows up in the merged answer.
    let station = std::net::TcpStream::connect(("127.0.0.1", tcp_port)).unwrap();
    let mut answer = Json::Null;
    wait_for("the station in tcp_peers", Duration::from_secs(5), || {
        answer = forwarding_of(&core);
        answer["tcp_peers"].as_array().is_some_and(|a| !a.is_empty())
    });
    let peers = answer["tcp_peers"].as_array().unwrap();
    assert_eq!(peers.len(), 1, "{answer}");
    assert!(
        peers[0].as_str().is_some_and(|p| p.starts_with("127.0.0.1:")),
        "{answer}"
    );
    drop(station);
    core.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_forwarder_with_only_the_tcp_router_up_answers_ok() {
    let tcp_port = free_tcp_port();
    let (core, dir) = core_in("udp-down", json!({"mavlink_connection": "udp:127.0.0.1:24593"}));
    // A listen host no interface owns: the UDP mirror cannot bind, the TCP
    // router can, and only both down is a refusal.
    let (status, answer) = call(
        &core,
        "POST",
        "/api/forwarding",
        json!({
            "enabled": true,
            "listen_host": "10.255.255.1",
            "listen_port": 0,
            "tcp_listen_port": tcp_port
        }),
    );
    assert_eq!((status, &answer["ok"]), (200, &json!(true)), "{answer}");
    assert_eq!(answer["status"]["running"], false);
    assert_eq!(answer["status"]["tcp_running"], true);
    assert_eq!(answer["status"]["tcp_listen_port"], json!(tcp_port));
    assert!(
        answer["status"]["error"].as_str().is_some_and(|e| !e.is_empty()),
        "the failing UDP half stays visible: {answer}"
    );
    let answer = forwarding_of(&core);
    assert_eq!(answer["running"], false);
    assert_eq!(answer["tcp_running"], true);
    core.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_settings_block_builds_the_router_the_config_asks_for() {
    let (core, dir) = core_in(
        "file-off",
        json!({
            "mavlink_connection": "udp:127.0.0.1:24596",
            "forwarding": {
                "enabled": true,
                "listen_port": 0,
                "tcp_listen_port": 0,
                "tcp_listen_host": "10.0.0.3"
            }
        }),
    );
    let (_, answer) = call(&core, "GET", "/api/forwarding", Json::Null);
    assert_eq!(answer["running"], true, "the UDP mirror is up");
    assert_eq!(answer["tcp_running"], false, "the TCP listener is off");
    assert_eq!(answer["tcp_listen_port"], 0);
    assert_eq!(answer["tcp_listen_port_requested"], 0);
    assert_eq!(answer["tcp_listen_host"], "10.0.0.3");
    core.stop();
    let _ = std::fs::remove_dir_all(&dir);

    let tcp_port = free_tcp_port();
    let (core, dir) = core_in(
        "file-on",
        json!({
            "mavlink_connection": "udp:127.0.0.1:24595",
            "forwarding": {
                "enabled": true,
                "listen_port": 0,
                "tcp_listen_port": tcp_port
            }
        }),
    );
    let (_, answer) = call(&core, "GET", "/api/forwarding", Json::Null);
    assert_eq!(answer["running"], true);
    assert_eq!(answer["tcp_running"], true);
    assert_eq!(answer["tcp_listen_port"], json!(tcp_port));
    assert_eq!(answer["tcp_listen_port_requested"], json!(tcp_port));
    core.stop();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn tcp_router_runs_without_udp_mirror_and_saves_keep_connected_stations() {
    let tcp_port = free_tcp_port();
    let (core, dir) = core_in("tcp-alone", json!({"mavlink_connection": "udp:127.0.0.1:24592"}));
    let (status, answer) = call(
        &core,
        "POST",
        "/api/forwarding",
        json!({"enabled": false, "tcp_listen_port": tcp_port}),
    );
    assert_eq!((status, &answer["ok"]), (200, &json!(true)), "{answer}");
    assert_eq!(answer["status"]["running"], false);
    assert_eq!(answer["status"]["tcp_running"], true);
    assert_eq!(answer["status"]["error"], "");
    assert_eq!(answer["status"]["tcp_listen_port"], json!(tcp_port));

    let mut station = std::net::TcpStream::connect(("127.0.0.1", tcp_port)).unwrap();
    wait_for("the TCP station", Duration::from_secs(5), || {
        forwarding_of(&core)["tcp_peers"]
            .as_array()
            .is_some_and(|a| a.len() == 1)
    });
    let before = forwarding_of(&core)["tcp_peers"].clone();

    // Toggling commands or turning the UDP mirror on and off leaves the
    // connected TCP station undisturbed.
    for change in [
        json!({"allow_commands": true}),
        json!({"enabled": true, "listen_port": 0}),
        json!({"enabled": false}),
    ] {
        let (status, answer) = call(&core, "POST", "/api/forwarding", change);
        assert_eq!((status, &answer["ok"]), (200, &json!(true)), "{answer}");
        assert_eq!(answer["status"]["tcp_running"], true);
        assert_eq!(answer["status"]["tcp_peers"], before);
    }

    // The socket itself was never closed from underneath the peer.
    station.set_nonblocking(true).unwrap();
    let mut probe = [0u8; 1];
    assert!(
        matches!(
            std::io::Read::read(&mut station, &mut probe),
            Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock
        ),
        "station socket must remain open across UDP and permission saves"
    );

    drop(station);
    core.stop();
    let _ = std::fs::remove_dir_all(&dir);
}
