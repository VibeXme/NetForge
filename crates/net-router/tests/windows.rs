//! Against the real filter engine, so these need administrator rights. Windows drops all of it when a test ends.

use std::process::Command;

use multi_nic::{AdapterSource, System};
use net_router::core::{Enforcer, Wanted};
use net_router::enforce::Windows;
use net_router::rules::Action::*;
use net_router::wfp::{Engine, Policies};

mod common;

/// Whether this copy of curl gets an answer from the internet. Any answer counts.
fn online(curl: &str) -> bool {
    Command::new(curl).args(["-sk", "-4", "--max-time", "5", "-o", "NUL", "https://1.1.1.1/"]).status().unwrap().success()
}

#[test]
#[ignore = "needs administrator rights and the internet"]
fn windows_obeys() {
    let dir = tempfile::tempdir().unwrap();
    let copy = |n: &str| {
        let to = dir.path().join(n);
        std::fs::copy(r"C:\Windows\System32\curl.exe", &to).unwrap();
        to.to_str().unwrap().to_owned()
    };
    let (ruled, free) = (copy("ruled.exe"), copy("free.exe"));
    let here = System.list().unwrap().into_iter().find(|a| a.is_online() && !a.ipv4.is_empty()).expect("no connection");
    let index = here.index;
    assert!(online(&ruled) && online(&free), "no internet before the test");

    // This PC itself has to stay reachable behind every rule.
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/", server.local_addr().unwrap());
    std::thread::spawn(move || {
        use std::io::{Read, Write};
        for mut s in server.incoming().flatten() {
            let _ = s.read(&mut [0; 1000]);
            let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
        }
    });
    let local = || Command::new(&ruled).args(["-s", "--max-time", "5", "-o", "NUL", &url]).status().unwrap().success();

    // Every step runs and reports, as each run of this test costs a question from Windows.
    let mut bad = vec![];
    let mut see = |what: &str, want: bool, errors: Vec<String>| {
        let got = (online(&ruled), online(&free), local());
        println!("{what}: program with the rule {}, other program {}, this PC {} {errors:?}", got.0, got.1, got.2);
        if got != (want, true, true) || !errors.is_empty() {
            bad.push(what.to_owned());
        }
    };
    let policies = Policies::on().unwrap();
    let mut e = Engine::open(true).unwrap();
    let route = Route { v6: false, index };
    for (what, actions, want) in [
        ("routed to its adapter", vec![route], true),
        ("strict, on its adapter", vec![route, Only { v6: false, index }], true),
        ("strict, on another adapter", vec![Only { v6: false, index: 1 }], false),
        ("strict, adapter offline", vec![Block { v6: false }, Block { v6: true }], false),
        ("no rule", vec![], true),
    ] {
        let errors = match e.apply(&[(&ruled, actions)]) {
            Ok(each) => each.into_iter().filter_map(|r| r.err()).map(|e| e.to_string()).collect(),
            Err(e) => vec![e.to_string()],
        };
        see(what, want, errors);
    }
    let errors = e.clear().err().map(|e| e.to_string()).into_iter().collect();
    see("all removed", true, errors);
    drop(policies);
    assert!(bad.is_empty(), "wrong: {bad:?}");
}

#[test]
#[ignore = "a copy of this test uses it"]
fn acts_as_a_program() {
    common::acting();
}

/// The headers of all IPv4 packets at the network cards meanwhile.
fn packets(work: impl FnOnce()) -> Vec<Vec<u8>> {
    let dir = tempfile::tempdir().unwrap();
    let file = |n: &str| dir.path().join(n).to_str().unwrap().to_owned();
    let pktmon = |a: &[&str]| {
        let out = Command::new(r"C:\Windows\System32\pktmon.exe").args(a).output().unwrap();
        assert!(out.status.success(), "pktmon {a:?}: {}", String::from_utf8_lossy(&out.stdout));
    };
    pktmon(&["start", "--capture", "--comp", "nics", "--pkt-size", "96", "--file-name", &file("c.etl")]);
    work();
    pktmon(&["stop"]);
    pktmon(&["etl2pcap", &file("c.etl"), "--out", &file("c.pcapng")]);
    let data = std::fs::read(file("c.pcapng")).unwrap();
    // 08 00 is how Ethernet announces IPv4.
    data.windows(62).filter(|p| p[..3] == [8, 0, 0x45]).map(|p| p[2..].to_vec()).collect()
}

/// The marks of all TCP and UDP packets from here to the far end, as they were handed to the network card.
fn marks_of(work: impl FnOnce()) -> Vec<u8> {
    let mut out: Vec<u8> = packets(work).iter().filter(|p| [6, 17].contains(&p[9]) && p[16..20] == [1, 1, 1, 1]).map(|p| p[1] >> 2).collect();
    out.sort();
    out.dedup();
    out
}

#[test]
#[ignore = "needs administrator rights and the internet"]
fn marks_packets_and_cleans_up() {
    let dir = tempfile::tempdir().unwrap();
    let exe = |n: &str, of: &std::path::Path| common::copy(dir.path(), n, of);
    let (web, game) = (exe("web.exe", r"C:\Windows\System32\curl.exe".as_ref()), exe("game.exe", &std::env::current_exe().unwrap()));
    let policies = || {
        let out = Command::new("powershell").args(["-NoProfile", "-Command", "@(Get-NetQosPolicy -PolicyStore ActiveStore | Where-Object Name -like 'NetForge-*').Count"]).output().unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    };
    let (tcp, udp) = (|| drop(common::tcp(&web)), || drop(common::act(&game, "udp")));
    let mut bad = vec![];
    let mut see = |what: &str, got: String, want: &str| {
        println!("{what}: {got}");
        if got != want {
            bad.push(format!("{what}: {got} instead of {want}"));
        }
    };
    let (path, before) = (dir.path().join("marks.on"), policies());
    see("policies before", before, "0");
    let start = std::time::Instant::now();
    let mut w = Windows::open(true, dir.path()).unwrap();
    w.apply(&Wanted { marks: vec![(web.clone(), 46), (game.clone(), 32)], ..Default::default() }).unwrap();
    while policies() != "2" && start.elapsed().as_secs() < 30 {}
    println!("marking took {:?}, problem {:?}", start.elapsed(), w.problem());
    see("TCP with the mark for voice", format!("{:?}", marks_of(tcp)), "[46]");
    see("UDP with the mark for games", format!("{:?}", marks_of(udp)), "[32]");
    drop(w);
    see("policies afterwards", policies(), "0");
    see("file afterwards", path.exists().to_string(), "false");
    see("TCP afterwards", format!("{:?}", marks_of(tcp)), "[0]");
    see("UDP afterwards", format!("{:?}", marks_of(udp)), "[0]");
    assert!(bad.is_empty(), "wrong: {bad:#?}");
}

#[test]
#[ignore = "needs administrator rights and the internet"]
fn probes_the_router() {
    for a in System.list().unwrap().iter().filter(|a| a.is_online()) {
        let mut found = None;
        let seen = packets(|| found = Some(net_router::probe::probe(a)));
        let died: Vec<_> = seen.iter().filter(|p| p[9] == 1 && p[20] == 11).map(|p| (p[12..16].to_vec(), p[29] >> 2)).collect();
        println!("{}: {found:?}\n  sent back to the network card: {died:?}", a.name);
        let p = found.unwrap().unwrap();
        assert!(p.plain.0 > 15, "most answers are missing");
        assert!(died.is_empty() || p.lan != net_router::probe::Fate::Unknown || p.wan != net_router::probe::Fate::Unknown, "the routers' answers didn't get through");
    }
}
