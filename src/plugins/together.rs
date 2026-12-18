//! Map Entities and TAK, the real plugins, through the real registry, over HTTP
//! and SSE into a real core, out to a scripted TAK server on a loopback socket. TAK is
//! both modules as the store installs them.
//! No window, no hardware, no ATAK: what ATAK would receive is what the server
//! here reads.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::{Duration, Instant};

use corvus_core::tak::cot::{Event, Framer};
use eframe::egui;
use serde_json::{json, Value};

use super::shapes::Kind;
use super::wasm::testlib;
use super::{Registry, Shape};
use crate::net::http::{self, Server};

struct Peer {
    stream: TcpStream,
    framer: Framer,
    heard: Vec<Event>,
}

impl Peer {
    fn accept(listener: &TcpListener) -> Peer {
        let (stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(Duration::from_millis(40))).unwrap();
        Peer {
            stream,
            framer: Framer::default(),
            heard: Vec::new(),
        }
    }

    fn read(&mut self) {
        let mut buf = [0u8; 8192];
        if let Ok(n) = self.stream.read(&mut buf) {
            for text in self.framer.push(&buf[..n]).events {
                if let Ok(e) = Event::parse(&text, 0.0) {
                    self.heard.push(e);
                }
            }
        }
    }

    fn markers(&self) -> Vec<&Event> {
        self.heard.iter().filter(|e| e.uid.starts_with("corvus.me.")).collect()
    }

    /// Sends an event down the wire, as a TAK client on the other end would.
    fn say(&mut self, xml: &str) {
        self.stream.write_all(xml.as_bytes()).unwrap();
    }
}

struct Rig {
    ctx: egui::Context,
    reg: Registry,
    peer: Peer,
    _core: corvus_core::Core,
    dir: std::path::PathBuf,
    _turn: std::sync::MutexGuard<'static, ()>,
}

impl Rig {
    /// Runs the registry and the server's reading until `ok` or a timeout.
    fn pump(&mut self, what: &str, mut ok: impl FnMut(&Peer) -> bool) {
        let end = Instant::now() + testlib::PATIENCE;
        while Instant::now() < end {
            self.reg.update(&self.ctx, &json!({}));
            self.peer.read();
            if ok(&self.peer) {
                return;
            }
        }
        panic!("timed out waiting for {what}; heard {:?}", self.peer.heard);
    }

    /// Runs for `secs` and returns what was heard meanwhile.
    fn quiet(&mut self, secs: f64) -> usize {
        let before = self.peer.heard.len();
        let end = Instant::now() + Duration::from_secs_f64(secs);
        while Instant::now() < end {
            self.reg.update(&self.ctx, &json!({}));
            self.peer.read();
        }
        self.peer.heard.len() - before
    }

    /// Runs the registry and the server's reading until `ok` or a timeout,
    /// handing over what the plugins drew as it stood after the last frame.
    fn pump_shapes(&mut self, what: &str, mut ok: impl FnMut(&Peer, &[Shape]) -> bool) -> Vec<Shape> {
        let end = Instant::now() + testlib::PATIENCE;
        let mut drawn: Vec<Shape> = Vec::new();
        while Instant::now() < end {
            self.reg.update(&self.ctx, &json!({}));
            self.peer.read();
            if let Some(s) = self.reg.take_shapes() {
                drawn = s;
            }
            if ok(&self.peer, &drawn) {
                return drawn;
            }
        }
        panic!("timed out waiting for {what}; heard {:?}", self.peer.heard);
    }

    fn option(&mut self, plugin: &str, key: &str, on: bool) {
        let i = self.reg.index_of(plugin).unwrap();
        self.reg.set_option(&self.ctx, &json!({}), i, key, &json!(on)).unwrap();
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

const ENTITIES: &str = r##"[
    {"id": "g1", "kind": "gate", "name": "Gate 1", "color": "#FFD60A", "lng": 11.6432, "lat": 48.0762,
     "lng2": 11.6435, "lat2": 48.0762, "base": 0, "height": 5, "note": "Fly through"},
    {"id": "t1", "kind": "tree", "name": "Old oak", "color": "#7BD389", "lng": 11.644, "lat": 48.077,
     "radius": 4, "alert": true, "height": 14, "note": ""},
    {"id": "p1", "kind": "person", "name": "Pilot", "color": "#1E8E3E", "lng": 11.645, "lat": 48.078,
     "radius": 0, "alert": false, "angle": 360, "bearing": 0, "note": ""}
]"##;

/// A core with the TAK module and a connection to a scripted server, and the
/// registry of `plugins` (all bundled ones when `None`) on top of it. `shared`
/// and `sends` are the two options.
fn rig(tag: &str, only_tak: bool, shared: bool, sends: bool) -> Rig {
    let turn = testlib::one_heavy_test_at_a_time();
    let dir = std::env::temp_dir().join(format!("corvus-together-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let core = corvus_core::CoreBuilder::new(corvus_core::Options::in_dir(&dir))
        .module(corvus_core::PluginsModule::new())
        .module(corvus_core::TakModule::new())
        .module(corvus_core::Http::new(corvus_core::HttpOptions {
            port: 0,
            ..corvus_core::HttpOptions::default()
        }))
        .build()
        .unwrap();
    core.start().unwrap();
    let port = core
        .service::<corvus_core::HttpInfo>()
        .and_then(|i| i.addr())
        .map(|a| a.port())
        .unwrap();
    let mut server = Server::local(port);
    server.key = core
        .service::<corvus_core::ApiKey>()
        .and_then(|k| http::Key::new(k.secret()));
    let save = |id: &str, settings: Value| {
        http::post_json(
            &server,
            "/api/plugins/settings",
            &json!({"id": id, "settings": settings}),
        )
        .unwrap();
    };
    save(
        "map-entities",
        json!({"entities": serde_json::from_str::<Value>(ENTITIES).unwrap(), "_options": {"share": shared}}),
    );
    save("tak", json!({"_options": {"entities": sends}}));
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let answer = http::post_json(
        &server,
        "/api/tak/connection",
        &json!({"name": "Scripted", "kind": "tcp", "host": "127.0.0.1",
            "port": listener.local_addr().unwrap().port(), "enabled": true}),
    )
    .unwrap();
    assert!(answer["connection"]["id"].is_string(), "{answer}");
    let peer = Peer::accept(&listener);
    let ctx = egui::Context::default();
    let packages = dir.join("plugins-wasm");
    std::fs::create_dir_all(&packages).unwrap();
    testlib::package(&packages, "tak", "corvus_plugin_tak");
    if !only_tak {
        testlib::package(&packages, "map-entities", "corvus_plugin_map_entities");
    }
    let mut reg = Registry::with_packages(&testlib::sandbox(), server, &ctx, &json!({}), Vec::new(), &packages);
    reg.finish_preparing();
    assert_eq!(reg.refused, []);
    Rig {
        ctx,
        reg,
        peer,
        _core: core,
        dir,
        _turn: turn,
    }
}

fn uids(p: &Peer) -> Vec<String> {
    let mut u: Vec<String> = p.markers().iter().map(|e| e.uid.clone()).collect();
    u.sort();
    u.dedup();
    u
}

#[test]
fn both_plugins_on_the_entities_reach_the_network_and_leave_it_again() {
    let mut r = rig("both", false, true, true);
    r.pump("three markers", |p| uids(p).len() == 3);
    assert_eq!(uids(&r.peer), ["corvus.me.g1", "corvus.me.p1", "corvus.me.t1"]);
    let find = |r: &Rig, uid: &str| r.peer.markers().into_iter().find(|e| e.uid == uid).cloned().unwrap();
    let gate = find(&r, "corvus.me.g1");
    assert_eq!(gate.kind, "b-m-p-s-p-i");
    assert_eq!(gate.callsign().as_deref(), Some("Gate 1"));
    assert!((gate.point.lon - 11.64335).abs() < 1e-6, "{}", gate.point.lon);
    assert!(
        gate.remarks().starts_with("Gate, 22 m wide, 5.0 m high"),
        "{}",
        gate.remarks()
    );
    assert!(gate.remarks().ends_with("Fly through"));
    assert_eq!(find(&r, "corvus.me.p1").kind, "a-f-G-U-C");
    let tree = find(&r, "corvus.me.t1");
    assert_eq!(tree.remarks(), "Tree, crown radius 4.0 m, 14 m high");

    // Nothing is sent twice while nothing changes.
    let n = r.peer.heard.len();
    assert_eq!(
        r.quiet(1.0),
        0,
        "an unchanged list is not sent again ({n} heard so far)"
    );

    // Switching the share off in Map Entities takes every marker back.
    r.option("map-entities", "share", false);
    r.pump("three delete orders", |p| {
        p.heard.iter().filter(|e| e.kind.starts_with("t-x-d-d")).count() >= 3
    });
    let mut gone: Vec<String> = r.peer.heard.iter().flat_map(Event::deletes).collect();
    gone.sort();
    gone.dedup();
    assert_eq!(gone, ["corvus.me.g1", "corvus.me.p1", "corvus.me.t1"]);

    // And on again sends them anew; switching TAK's own option off takes them back.
    let before = r.peer.markers().len();
    r.option("map-entities", "share", true);
    r.pump("the markers again", |p| p.markers().len() >= before + 3);
    r.option("tak", "entities", false);
    let deletes_before = r.peer.heard.iter().filter(|e| e.kind.starts_with("t-x-d-d")).count();
    r.pump("a second round of delete orders", |p| {
        p.heard.iter().filter(|e| e.kind.starts_with("t-x-d-d")).count() >= deletes_before + 3
    });
}

#[test]
fn each_plugin_works_alone_and_nothing_is_sent_unless_both_agree() {
    // TAK sends when asked, but Map Entities is not installed at all.
    let mut r = rig("alone", true, true, true);
    assert_eq!(r.quiet(1.5), 0, "without Map Entities nothing is sent");
    drop(r);
    // Map Entities shares, TAK is not asked to send.
    let mut r = rig("tak-off", false, true, false);
    assert_eq!(r.quiet(1.5), 0, "TAK sends nothing it was not asked to");
    drop(r);
    // TAK is asked, Map Entities does not share.
    let mut r = rig("share-off", false, false, true);
    assert_eq!(r.quiet(1.5), 0, "Map Entities shares nothing it was not asked to");
}

#[test]
fn a_contact_handed_over_becomes_a_saved_entity_and_goes_back_out_as_a_marker() {
    let mut r = rig("handover", false, true, true);
    r.pump("the first markers", |p| uids(p).len() == 3);
    // What the TAK plugin's `entity_for_contact` makes of a hostile unit. The crate itself is not linked
    // here: two plugin rlibs in one binary export the same `CORVUS_PLUGIN` symbols.
    assert!(r.reg.bus.send(
        "tak",
        "map-entities",
        json!({"op": "add", "kind": "target", "name": "HOSTILE 1", "lng": 11.6441, "lat": 48.0765,
            "note": "From TAK, a-h-G. by the road"})
    ));
    r.pump("a fourth marker", |p| uids(p).len() == 4);
    let new = uids(&r.peer)
        .into_iter()
        .find(|u| !["corvus.me.g1", "corvus.me.p1", "corvus.me.t1"].contains(&u.as_str()))
        .unwrap();
    let marker = r.peer.markers().into_iter().find(|e| e.uid == new).cloned().unwrap();
    assert_eq!(marker.callsign().as_deref(), Some("HOSTILE 1"));
    assert_eq!(
        marker.kind, "a-u-G",
        "a copy is a target, not a claim that it is hostile"
    );
    assert!(marker.remarks().contains("by the road"), "{}", marker.remarks());
    let saved = http::get_json(r.reg.server(), "/api/plugins").unwrap();
    let list = saved["settings"]["map-entities"]["entities"].as_array().unwrap();
    assert_eq!(list.len(), 4, "the copy was saved");
    assert!(list.iter().any(|e| e["name"] == "HOSTILE 1" && e["kind"] == "target"));
}

/// Routes, circles and drawings cross the network both ways: the peer's arrive
/// with their geometry and are drawn on the map; our own, placed through the
/// routes the plugin's buttons call, reach the server and come back to the
/// map, and the delete flow takes them off it again.
#[test]
fn routes_circles_and_drawings_cross_the_network_both_ways() {
    let mut r = rig("draw", true, false, false);
    let now = corvus_core::tak::service::now();
    let (t, stale) = (
        corvus_core::tak::cot::format_time(now),
        corvus_core::tak::cot::format_time(now + 300.0),
    );
    r.peer.say(&format!(
        r#"<event version="2.0" uid="PEER-R" type="b-m-r" how="h-e" time="{t}" start="{t}" stale="{stale}">
<point lat="48.0762" lon="11.6432" hae="0.0" ce="9.9" le="9.9"/>
<detail><contact callsign="Route Alfa"/>
<link uid="L1" callsign="SP" type="b-m-p-w" point="48.0762,11.6432" remarks="" relation="c"/>
<link uid="L2" callsign="" type="b-m-p-c" point="48.0772,11.6442" remarks="" relation="c"/>
<link uid="L3" callsign="VDO" type="b-m-p-w" point="48.0782,11.6452" remarks="" relation="c"/>
<link_attr method="Walking" prefix="CP" direction="Infil" routetype="Primary" order="Ascending Check Points"/></detail></event>"#
    ));
    r.peer.say(&format!(
        r#"<event version="2.0" uid="PEER-C" type="u-d-c-c" how="h-e" time="{t}" start="{t}" stale="{stale}">
<point lat="48.0765" lon="11.6445" hae="9999999.0" ce="9.9" le="9.9"/>
<detail><shape><ellipse major="393.14" minor="393.14" angle="360"/></shape>
<contact callsign="Shape 324"/><labels_on value="false"/><archive/></detail></event>"#
    ));
    let drawn = r.pump_shapes("the peer's route and circle on the map", |_, d| {
        d.iter().any(|s| s.key == "l:PEER-R") && d.iter().any(|s| s.key == "g:PEER-C")
    });
    let shape = |d: &[Shape], key: &str| d.iter().find(|s| s.key == key).cloned().unwrap();
    let route = shape(&drawn, "l:PEER-R");
    match &route.kind {
        Kind::Line { pts, dashed } => {
            assert_eq!(pts, &[[11.6432, 48.0762], [11.6442, 48.0772], [11.6452, 48.0782]]);
            assert!(!dashed);
        }
        _ => panic!("the route is a line, not {route:?}"),
    }
    assert_eq!(route.width, 3.0);
    let circle = shape(&drawn, "g:PEER-C");
    match &circle.kind {
        Kind::Polygon {
            pts,
            fill_opacity,
            outline,
            dashed,
        } => {
            assert_eq!(pts.len(), 72, "the ring of a whole circle");
            assert_eq!(pts[0][0], 11.6445, "the first corner is due north of the centre");
            let north = 48.0765 + (393.0f64 / 6_371_008.8).to_degrees();
            assert!((pts[0][1] - north).abs() < 1e-9, "the radius is the peer's");
            assert!((fill_opacity - 0.12).abs() < 1e-6);
            assert_eq!(*outline, 3.0);
            assert!(!dashed);
        }
        _ => panic!("the circle is an area, not {circle:?}"),
    }
    assert!(
        drawn
            .iter()
            .any(|s| matches!(&s.kind, Kind::Marker { at, .. } if s.key == "c:PEER-R" && *at == [11.6432, 48.0762])),
        "the route's marker sits on its first vertex"
    );

    // A peer's freehand drawing: four corners, no ellipse, a closed ring.
    r.peer.say(&format!(
        r#"<event version="2.0" uid="PEER-F" type="u-d-f" how="h-e" time="{t}" start="{t}" stale="{stale}">
<point lat="48.0700" lon="11.6400" hae="9999999.0" ce="9.9" le="9.9"/>
<detail><contact callsign="Area 51"/>
<link uid="F1" type="b-m-p-c" point="48.0700,11.6400" remarks="" relation="c"/>
<link uid="F2" type="b-m-p-c" point="48.0700,11.6440" remarks="" relation="c"/>
<link uid="F3" type="b-m-p-c" point="48.0730,11.6440" remarks="" relation="c"/>
<link uid="F4" type="b-m-p-c" point="48.0730,11.6400" remarks="" relation="c"/>
<strokeColor value="-48571"/><labels_on value="false"/></detail></event>"#
    ));
    // Two corners only: a line, not a ring.
    r.peer.say(&format!(
        r#"<event version="2.0" uid="PEER-L" type="u-d-f" how="h-e" time="{t}" start="{t}" stale="{stale}">
<point lat="48.0750" lon="11.6410" hae="9999999.0" ce="9.9" le="9.9"/>
<detail><contact callsign="Line 7"/>
<link uid="F1" type="b-m-p-c" point="48.0750,11.6410" remarks="" relation="c"/>
<link uid="F2" type="b-m-p-c" point="48.0760,11.6420" remarks="" relation="c"/>
<strokeColor value="-48571"/><labels_on value="false"/></detail></event>"#
    ));
    let drawn = r.pump_shapes("the peer's drawings on the map", |_, d| {
        d.iter().any(|s| s.key == "g:PEER-F") && d.iter().any(|s| s.key == "g:PEER-L")
    });
    let ring = shape(&drawn, "g:PEER-F");
    match &ring.kind {
        Kind::Polygon {
            pts,
            fill_opacity,
            outline,
            dashed,
        } => {
            assert_eq!(
                pts,
                &[
                    [11.6400, 48.0700],
                    [11.6440, 48.0700],
                    [11.6440, 48.0730],
                    [11.6400, 48.0730]
                ]
            );
            assert!((fill_opacity - 0.12).abs() < 1e-6);
            assert_eq!(*outline, 3.0);
            assert!(!dashed);
        }
        _ => panic!("the freehand drawing is an area, not {ring:?}"),
    }
    let line = shape(&drawn, "g:PEER-L");
    match &line.kind {
        Kind::Line { pts, dashed } => {
            assert_eq!(pts, &[[11.6410, 48.0750], [11.6420, 48.0760]]);
            assert!(!dashed);
        }
        _ => panic!("two corners are a line, not {line:?}"),
    }

    // A route and a circle of our own, placed the way the plugin's Send and
    // Place buttons place them.
    let sent = http::post_json(
        r.reg.server(),
        "/api/tak/route",
        &json!({"callsign": "Patrol", "remarks": "fly & report",
                "points": [[48.0762, 11.6432], [48.0772, 11.6442], [48.0782, 11.6452]]}),
    )
    .unwrap();
    assert_eq!(sent["sent_to"], 1, "{sent}");
    let route_uid = sent["uid"].as_str().unwrap().to_string();
    let sent = http::post_json(
        r.reg.server(),
        "/api/tak/circle",
        &json!({"callsign": "Keep out", "remarks": "restricted", "lat": 48.0765, "lon": 11.6445, "radius": 800}),
    )
    .unwrap();
    assert_eq!(sent["sent_to"], 1, "{sent}");
    let circle_uid = sent["uid"].as_str().unwrap().to_string();

    r.pump("the route on the wire", |p| {
        p.heard.iter().any(|e| e.uid == route_uid && e.kind == "b-m-r")
    });
    let route = r.peer.heard.iter().find(|e| e.uid == route_uid).cloned().unwrap();
    assert_eq!(route.callsign().as_deref(), Some("Patrol"));
    assert_eq!(
        route.points(),
        vec![[48.0762, 11.6432], [48.0772, 11.6442], [48.0782, 11.6452]]
    );
    r.pump("the circle on the wire", |p| {
        p.heard.iter().any(|e| e.uid == circle_uid && e.kind == "u-d-c-c")
    });
    let circle = r.peer.heard.iter().find(|e| e.uid == circle_uid).cloned().unwrap();
    assert_eq!(circle.ellipse(), Some((800.0, 800.0, 360.0)));

    // And what was placed is on the plugin's map again, heard from the tracks.
    let drawn = r.pump_shapes("the own route and circle on the map", |_, d| {
        d.iter().any(|s| s.key == format!("l:{route_uid}")) && d.iter().any(|s| s.key == format!("g:{circle_uid}"))
    });
    match &shape(&drawn, &format!("l:{route_uid}")).kind {
        Kind::Line { pts, .. } => assert_eq!(pts.first(), Some(&[11.6432, 48.0762])),
        _ => panic!("the own route is a line"),
    }
    assert!(matches!(
        &shape(&drawn, &format!("g:{circle_uid}")).kind,
        Kind::Polygon { .. }
    ));

    // A polygon and a rectangle of our own, placed the way the plugin's Send
    // button places them: the ring closed on the wire, and drawn from it.
    let sent = http::post_json(
        r.reg.server(),
        "/api/tak/shape",
        &json!({"kind": "polygon", "callsign": "Area 51", "remarks": "keep clear",
                "points": [[48.0700, 11.6400], [48.0700, 11.6440], [48.0730, 11.6440], [48.0730, 11.6400]]}),
    )
    .unwrap();
    assert_eq!(sent["sent_to"], 1, "{sent}");
    let polygon_uid = sent["uid"].as_str().unwrap().to_string();
    let sent = http::post_json(
        r.reg.server(),
        "/api/tak/shape",
        &json!({"kind": "rectangle", "callsign": "Hold",
                "points": [[48.0740, 11.6400], [48.0740, 11.6430], [48.0760, 11.6430], [48.0760, 11.6400]]}),
    )
    .unwrap();
    assert_eq!(sent["sent_to"], 1, "{sent}");
    let rectangle_uid = sent["uid"].as_str().unwrap().to_string();

    r.pump("the polygon on the wire", |p| {
        p.heard.iter().any(|e| e.uid == polygon_uid && e.kind == "u-d-f")
    });
    let polygon = r.peer.heard.iter().find(|e| e.uid == polygon_uid).cloned().unwrap();
    assert_eq!(polygon.callsign().as_deref(), Some("Area 51"));
    assert_eq!(
        polygon.points(),
        vec![
            [48.0700, 11.6400],
            [48.0700, 11.6440],
            [48.0730, 11.6440],
            [48.0730, 11.6400],
            [48.0700, 11.6400]
        ],
        "the ring arrives closed"
    );
    r.pump("the rectangle on the wire", |p| {
        p.heard.iter().any(|e| e.uid == rectangle_uid && e.kind == "u-d-r")
    });
    let rectangle = r.peer.heard.iter().find(|e| e.uid == rectangle_uid).cloned().unwrap();
    assert_eq!(rectangle.callsign().as_deref(), Some("Hold"));
    assert_eq!(rectangle.points().len(), 5, "four corners and the first again");

    let drawn = r.pump_shapes("the own drawings on the map", |_, d| {
        d.iter().any(|s| s.key == format!("g:{polygon_uid}")) && d.iter().any(|s| s.key == format!("g:{rectangle_uid}"))
    });
    for (uid, corners) in [
        (
            &polygon_uid,
            [
                [11.6400, 48.0700],
                [11.6440, 48.0700],
                [11.6440, 48.0730],
                [11.6400, 48.0730],
            ],
        ),
        (
            &rectangle_uid,
            [
                [11.6400, 48.0740],
                [11.6430, 48.0740],
                [11.6430, 48.0760],
                [11.6400, 48.0760],
            ],
        ),
    ] {
        match &shape(&drawn, &format!("g:{uid}")).kind {
            Kind::Polygon {
                pts,
                fill_opacity,
                outline,
                dashed,
            } => {
                assert_eq!(pts, &corners, "the ring is drawn open again: {uid}");
                assert!((fill_opacity - 0.12).abs() < 1e-6);
                assert_eq!(*outline, 3.0);
                assert!(!dashed);
            }
            _ => panic!("the own drawing {uid} is a ring"),
        }
    }

    // Deleting a peer's contacts and the placed drawings takes every shape of
    // them off the map again.
    for uid in ["PEER-R", "PEER-C", "PEER-F", "PEER-L"] {
        let gone = http::post_json(r.reg.server(), "/api/tak/delete", &json!({"uid": uid})).unwrap();
        assert_eq!(gone["removed"], json!(true), "{uid}: {gone}");
    }
    for uid in [&polygon_uid, &rectangle_uid] {
        let gone = http::post_json(r.reg.server(), "/api/tak/delete", &json!({"uid": uid})).unwrap();
        assert_eq!(gone["removed"], json!(true), "{uid}: {gone}");
    }
    let mut want = vec![
        format!("c:{circle_uid}"),
        format!("g:{circle_uid}"),
        format!("c:{route_uid}"),
        format!("l:{route_uid}"),
    ];
    want.sort();
    let drawn = r.pump_shapes("the deleted shapes to leave the map", |_, d| {
        let mut left: Vec<String> = d.iter().map(|s| s.key.clone()).collect();
        left.sort();
        left == want
    });
    assert!(
        drawn.iter().all(|s| !s.key.contains("PEER")),
        "nothing of the deleted stays: {:?}",
        drawn.iter().map(|s| s.key.as_str()).collect::<Vec<_>>()
    );
}
