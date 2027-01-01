//! Against the installed service, as the app uses it. Needs no administrator rights. Your settings come back afterwards.
//! Only two connections online at once show that programs are really kept apart.

mod common;

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use common::{act, copy, tcp};
use multi_nic::{Adapter, AdapterSource, System};
use net_router::link::{Answer, Ask, PIPE, ask};
use net_router::rules::{Config, DEFAULT, Group, PRIORITY, Rule, Setup, State};

fn set(config: Config) -> Answer {
    let a = ask(PIPE, &Ask::Set { config }).unwrap();
    assert_eq!((&a.error, a.problems.len()), (&None, 0), "{:?}", a.problems);
    a
}

struct Restore(Config);

impl Drop for Restore {
    fn drop(&mut self) {
        set(self.0.clone());
    }
}

#[test]
#[ignore = "a copy of this test uses it"]
fn acts_as_a_program() {
    common::acting();
}

/// How Windows ranks the adapters, in words of any language.
fn ranks() -> String {
    String::from_utf8_lossy(&Command::new("netsh").args(["interface", "ipv4", "show", "interfaces"]).output().unwrap().stdout).into_owned()
}

#[test]
#[ignore = "needs the installed service and the internet"]
fn programs_keep_to_their_adapter() {
    let before = ask(PIPE, &Ask::Status).unwrap();
    let _restore = Restore(before.config.clone());
    set(Config { on: false, ..Default::default() });
    let ranked = ranks();
    let dir = tempfile::tempdir().unwrap();
    let (curl, me) = (Path::new(r"C:\Windows\System32\curl.exe"), std::env::current_exe().unwrap());
    let exe = |name: &str, of: &Path| copy(dir.path(), name, of);
    let (web, game, free, free_udp) = (exe("web.exe", curl), exe("game.exe", &me), exe("free.exe", curl), exe("free-udp.exe", &me));
    let (launcher, started) = (exe(r"launcher\launcher.exe", &me), exe(r"elsewhere\started.exe", &me));
    let inside = exe(r"Some Game\bin\inside.exe", curl);
    let folder = dir.path().join("Some Game").to_str().unwrap().to_owned();

    let online: Vec<Adapter> = System.list().unwrap().into_iter().filter(|a| a.is_online() && !a.ipv4.is_empty()).collect();
    println!("{} connections online", online.len());
    let mut bad = vec![];
    let mut see = |what: String, got: Option<String>, want: Option<&str>| {
        let right = got.as_deref() == want;
        println!("{} {what}: {}", if right { "ok   " } else { "WRONG" }, got.as_deref().unwrap_or("no internet"));
        if !right {
            bad.push(what);
        }
    };
    let rule = |exe: &str, adapter: &str| Rule { exe: exe.into(), adapter: adapter.into(), strict: true, ..Default::default() };
    let setup = Setup {
        groups: vec![Group { name: "Play".into(), adapter: PRIORITY.into(), tier: None }],
        rules: vec![
            Rule { group: Some("Play".into()), ..rule(&web, DEFAULT) },
            rule(&game, PRIORITY),
            rule(&folder, PRIORITY),
            Rule { children: true, ..rule(&launcher, PRIORITY) },
        ],
        ..Default::default()
    };
    // Each connection is the fast one once, and the default once.
    for (i, fast) in online.iter().enumerate() {
        let other = &online[(i + 1) % online.len()];
        let (fast_ip, other_ip) = (fast.ipv4[0].to_string(), other.ipv4[0].to_string());
        let a = set(Config { setup: Setup { default: Some(other.id.clone()), priority: Some(fast.id.clone()), ..setup.clone() }, ..Default::default() });
        assert!(a.active && a.rules.iter().all(|r| r.state == State::Active && r.why.is_none()), "{:?}", a.rules);
        // The first start only makes the program known.
        act(&launcher, &started);
        std::thread::sleep(Duration::from_millis(600));
        let name = format!("priority {}, default {}", fast.name, other.name);
        see(format!("{name}: TCP of a program in the group"), tcp(&web), Some(&fast_ip));
        see(format!("{name}: UDP of a game"), act(&game, "udp"), Some(&fast_ip));
        see(format!("{name}: TCP from a game's folder"), tcp(&inside), Some(&fast_ip));
        see(format!("{name}: UDP of what a launcher started"), act(&started, "udp"), Some(&fast_ip));
        see(format!("{name}: TCP without a rule"), tcp(&free), Some(&other_ip));
        see(format!("{name}: UDP without a rule"), act(&free_udp, "udp"), Some(&other_ip));
    }
    // What Windows itself says about who sent through which address.
    ask(PIPE, &Ask::Traffic).unwrap();
    std::thread::sleep(Duration::from_secs(1));
    act(&game, "udp");
    let flows = ask(PIPE, &Ask::Traffic).unwrap();
    assert_eq!(flows.error, None);
    println!("traffic seen: {:?}", flows.traffic.iter().map(|f| (f.path.as_deref().unwrap_or("ended").rsplit('\\').next().unwrap(), f.local, f.rx, f.tx)).collect::<Vec<_>>());

    let gone = set(Config { setup: Setup { priority: Some("gone".into()), ..setup.clone() }, ..Default::default() });
    assert!(gone.rules.iter().all(|r| r.state == State::Blocked));
    see("strict without its connection: TCP".into(), tcp(&web), None);
    see("strict without its connection: UDP".into(), act(&game, "udp"), None);
    std::thread::sleep(Duration::from_secs(3));
    see("still blocked after 3 seconds".into(), tcp(&web), None);
    let soft = Setup { priority: Some("gone".into()), rules: vec![Rule { strict: false, ..rule(&web, PRIORITY) }], ..Default::default() };
    assert_eq!(set(Config { setup: soft, ..Default::default() }).rules[0].state, State::Waiting);
    let usual = tcp(&free);
    see("failover without its connection".into(), tcp(&web), usual.as_deref());

    let off = Config { on: false, setup: Setup { default: online.last().map(|a| a.id.clone()), priority: Some("gone".into()), ..setup }, ..Default::default() };
    set(Config { on: true, ..off.clone() });
    set(off.clone());
    see("switched off: TCP".into(), tcp(&web), usual.as_deref());
    see("switched off: UDP".into(), act(&game, "udp"), usual.as_deref());
    assert_eq!(ranks(), ranked, "Windows' own order of connections didn't come back");
    set(Config { on: true, ..off });
    see("NetForge open".into(), tcp(&web), None);
    assert!(!ask(PIPE, &Ask::Bye).unwrap().active);
    see("NetForge closed".into(), tcp(&web), usual.as_deref());
    assert_eq!(ranks(), ranked, "Windows' own order of connections didn't come back");
    assert!(bad.is_empty(), "wrong: {bad:#?}");
}

#[test]
#[ignore = "needs the installed service and the internet"]
fn counts_traffic() {
    ask(PIPE, &Ask::Traffic).unwrap();
    std::thread::sleep(Duration::from_secs(1));
    for a in System.list().unwrap().iter().filter(|a| a.is_online() && !a.ipv4.is_empty()) {
        let here = a.ipv4[0].to_string();
        let mut curl = Command::new("curl").args(["-sk", "--interface", &here, "--limit-rate", "300k", "--max-time", "7", "-o", "NUL", "https://speed.cloudflare.com/__down?bytes=3000000"]).spawn().unwrap();
        let mut got = None;
        for _ in 0..5 {
            std::thread::sleep(Duration::from_secs(1));
            let all = ask(PIPE, &Ask::Traffic).unwrap().traffic;
            got = all.into_iter().find(|f| f.pid == curl.id() && f.path.is_some()).or(got);
        }
        let code = curl.wait().unwrap();
        println!("{}: {code}, {got:?}", a.name);
        let f = got.expect("no traffic seen");
        assert!(f.local.to_string() == here && f.rx > 300_000);
    }
}
