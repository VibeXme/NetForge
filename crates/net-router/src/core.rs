//! Keeps the rules, and keeps Windows in step with them as adapters and programs come and go.

use std::collections::{BTreeMap, HashMap};
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use multi_nic::{Adapter, Kind};
use serde::{Deserialize, Serialize};

use crate::metric::Choice;
use crate::programs::{self, Process};
use crate::rules::{Action, Config, PROGRAMS, Rule, State, Tier, check, is_program, plan};

/// Everything Windows should do for us. The default value is nothing at all.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Wanted {
    pub programs: Vec<(String, Vec<Action>)>,
    /// The adapter for everything else.
    pub default: Option<Choice>,
    /// Programs, and the mark for their packets.
    pub marks: Vec<(String, u8)>,
}

#[derive(Debug, Default)]
pub struct Outcome {
    /// For each program.
    pub programs: Vec<Option<String>>,
    pub default: Option<String>,
}

pub trait Enforcer: Send {
    /// Replaces all that was wanted before.
    fn apply(&mut self, wanted: &Wanted) -> io::Result<Outcome>;
    /// What went wrong later, in the background.
    fn problem(&self) -> Option<String> {
        None
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Status {
    #[serde(flatten)]
    pub rule: Rule,
    pub state: State,
    pub why: Option<String>,
    /// The adapter it leads to now, once roles and groups are looked up.
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub effective: Option<Tier>,
    /// All programs that it covers.
    #[serde(default)]
    pub programs: Vec<String>,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    #[serde(flatten)]
    config: Config,
    /// What each launcher has started before, so that these are ready at their next start.
    learned: BTreeMap<String, Vec<String>>,
}

/// The app reports more often than this while it is open.
const AWAY: Duration = Duration::from_secs(10);
const RESCAN: Duration = Duration::from_secs(60);
/// A launcher opens links in them, which doesn't make them part of a game.
const BROWSERS: [&str; 8] = ["chrome.exe", "msedge.exe", "firefox.exe", "brave.exe", "opera.exe", "vivaldi.exe", "msedgewebview2.exe", "arc.exe"];

pub struct Core<E> {
    enforcer: E,
    file: PathBuf,
    windows: PathBuf,
    saved: Saved,
    status: Vec<Status>,
    applied: Option<Wanted>,
    problems: Vec<String>,
    seen: Option<Instant>,
    /// Programs in the rules' folders, and when that was looked up.
    folders: HashMap<String, (Instant, Vec<String>)>,
    /// Running programs that belong to a rule through whoever started them.
    family: HashMap<u32, (String, u64, Instant)>,
}

impl<E: Enforcer> Core<E> {
    pub fn open(enforcer: E, file: PathBuf, windows: PathBuf) -> io::Result<Self> {
        let saved = match std::fs::read(&file) {
            // Before version 0.2 the file was just a list of rules, which always stayed on.
            Ok(text) => match serde_json::from_slice::<Vec<Rule>>(&text) {
                Ok(rules) => {
                    let mut config = Config { background: !rules.is_empty(), ..Default::default() };
                    config.setup.rules = rules;
                    Saved { config, ..Default::default() }
                }
                Err(_) => serde_json::from_slice(&text)?,
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => Saved::default(),
            Err(e) => return Err(e),
        };
        Ok(Core { enforcer, file, windows, saved, status: vec![], applied: None, problems: vec![], seen: None, folders: HashMap::new(), family: HashMap::new() })
    }

    pub fn status(&self) -> &[Status] {
        &self.status
    }

    pub fn config(&self) -> &Config {
        &self.saved.config
    }

    pub fn problems(&self) -> Vec<String> {
        self.problems.iter().cloned().chain(self.enforcer.problem()).collect()
    }

    /// Whether rules depend on which programs run.
    pub fn watches(&self) -> bool {
        self.active() && self.saved.config.setup.rules.iter().any(|r| r.children || !is_program(&r.exe))
    }

    /// The app is open.
    pub fn hello(&mut self) {
        self.seen = Some(Instant::now());
    }

    pub fn bye(&mut self) {
        self.seen = None;
    }

    pub fn active(&self) -> bool {
        self.saved.config.on && (self.saved.config.background || self.seen.is_some_and(|s| s.elapsed() < AWAY))
    }

    pub fn set(&mut self, config: Config) -> Result<(), String> {
        check(&config, &self.windows)?;
        let old = std::mem::replace(&mut self.saved.config, config);
        let Saved { config, learned } = &mut self.saved;
        learned.retain(|exe, _| config.setup.rules.iter().any(|r| r.children && r.exe == *exe));
        if let Err(e) = self.save() {
            self.saved.config = old;
            return Err(format!("the rules couldn't be saved: {e}"));
        }
        self.applied = None;
        Ok(())
    }

    fn save(&self) -> io::Result<()> {
        let new = self.file.with_extension("new");
        std::fs::write(&new, serde_json::to_vec_pretty(&self.saved)?)?;
        std::fs::rename(&new, &self.file)
    }

    /// Finds the programs of each rule. A program's own rule beats a folder, and a folder beats its launcher.
    fn programs(&mut self, running: &[Process]) -> Vec<Vec<String>> {
        let rules = &self.saved.config.setup.rules;
        let now = Instant::now();
        let by_id: HashMap<u32, &Process> = running.iter().map(|p| (p.id, p)).collect();
        // Starters may be gone before what they started is noticed.
        self.family.retain(|id, f| {
            if by_id.get(id).is_some_and(|p| p.start == f.1) {
                f.2 = now;
            }
            f.2.elapsed() < AWAY && rules.iter().any(|r| r.children && r.exe == f.0)
        });
        let mut news = false;
        let mut sorted: Vec<&Process> = running.iter().collect();
        sorted.sort_by_key(|p| p.start);
        for p in sorted {
            if self.family.get(&p.id).is_some_and(|f| f.1 == p.start) {
                continue;
            }
            let starts = |r: &&Rule| r.children && covers(&r.exe, &p.path);
            // The number of an ended starter may belong to a younger program by now.
            let parent = self.family.get(&p.parent).filter(|f| f.1 <= p.start).map(|f| f.0.clone());
            let Some(rule) = rules.iter().find(starts).map(|r| r.exe.clone()).or(parent) else { continue };
            self.family.insert(p.id, (rule.clone(), p.start, now));
            let name = p.path.rsplit('\\').next().unwrap_or_default().to_lowercase();
            if !covers(&rule, &p.path) && !BROWSERS.contains(&&*name) && programs::allowed(&p.path, &self.windows) {
                let known = self.saved.learned.entry(rule).or_default();
                if known.len() < 100 && !known.iter().any(|k| k.eq_ignore_ascii_case(&p.path)) {
                    known.push(p.path.clone());
                    news = true;
                }
            }
        }
        self.folders.retain(|f, _| rules.iter().any(|r| r.exe == *f));
        for r in rules.iter().filter(|r| !is_program(&r.exe)) {
            let found = self.folders.entry(r.exe.clone()).or_insert_with(|| (now, programs::inside(Path::new(&r.exe), &self.windows)));
            if found.0.elapsed() > RESCAN {
                *found = (now, programs::inside(Path::new(&r.exe), &self.windows));
            }
            for p in running.iter().filter(|p| covers_path(&r.exe, &p.path) && programs::allowed(&p.path, &self.windows)) {
                if !found.1.iter().any(|f| f.eq_ignore_ascii_case(&p.path)) {
                    found.1.push(p.path.clone());
                }
            }
        }
        let mut taken: HashMap<String, usize> = HashMap::new();
        let mut out = vec![vec![]; rules.len()];
        let mut take = |i: usize, path: &str| {
            if taken.len() < PROGRAMS && taken.insert(path.to_lowercase(), i).is_none() {
                out[i].push(path.to_owned());
            }
        };
        let own = rules.iter().enumerate().filter(|r| is_program(&r.1.exe));
        own.for_each(|(i, r)| take(i, &r.exe));
        for (i, r) in rules.iter().enumerate() {
            self.folders.get(&r.exe).into_iter().flat_map(|f| &f.1).for_each(|p| take(i, p));
        }
        for (i, r) in rules.iter().enumerate().filter(|r| r.1.children) {
            self.saved.learned.get(&r.exe).into_iter().flatten().for_each(|p| take(i, p));
        }
        if news && let Err(e) = self.save() {
            self.problems = vec![format!("the rules couldn't be saved: {e}")];
        }
        out
    }

    /// Cheap when nothing has changed.
    pub fn refresh(&mut self, adapters: &[Adapter], running: &[Process]) {
        let programs = self.programs(running);
        let config = &self.saved.config;
        let setup = &config.setup;
        let find = |id: Option<&str>| adapters.iter().find(|a| Some(a.id.as_str()) == id);
        let active = self.active();
        let mut wanted = Wanted::default();
        let mut next = vec![];
        for (rule, programs) in setup.rules.iter().zip(programs) {
            let target = setup.adapter(rule);
            let (state, actions) = match target {
                _ if !active => (State::Off, vec![]),
                None => (State::Active, vec![]),
                id => plan(rule, find(id)),
            };
            let tier = setup.tier(rule);
            let at = wanted.programs.len();
            if active {
                // A program that isn't there can't have a rule yet.
                wanted.programs.extend(programs.iter().filter(|p| !actions.is_empty() && Path::new(p).is_file()).map(|p| (p.clone(), actions.clone())));
                if config.qos && !config.unmarked && tier != Tier::Normal {
                    wanted.marks.extend(programs.iter().map(|p| (p.clone(), tier.dscp())));
                }
            }
            next.push((at..wanted.programs.len(), Status { rule: rule.clone(), state, why: None, target: target.map(Into::into), effective: Some(tier), programs }));
        }
        if active {
            wanted.default = find(setup.default.as_deref()).filter(|a| a.is_online()).map(|d| {
                let others = adapters.iter().filter(|a| a.kind != Kind::Virtual && a.is_online() && a.id != d.id);
                (d.index, others.map(|a| a.index).collect())
            });
            if config.qos && !config.unmarked {
                // By name, as these run from NetForge's own folder, which can be anywhere.
                wanted.marks.extend(["netforge-desktop.exe", "yt-dlp.exe"].map(|p| (p.into(), Tier::Bulk.dscp())));
            }
        }
        if self.applied.as_ref() == Some(&wanted) {
            for ((_, s), old) in next.iter_mut().zip(&self.status) {
                (s.state, s.why) = (old.state, old.why.clone());
            }
            self.status = next.into_iter().map(|n| n.1).collect();
            return;
        }
        let result = self.enforcer.apply(&wanted);
        // After a failure of everything, the next round tries again.
        self.applied = result.is_ok().then_some(wanted);
        let mut everything = None;
        let outcome = result.unwrap_or_else(|e| {
            everything = Some(e.to_string());
            Outcome::default()
        });
        for (range, s) in &mut next {
            let failed = outcome.programs.get(range.clone()).into_iter().flatten().flatten().next().or(everything.as_ref().filter(|_| active));
            if let Some(why) = failed {
                (s.state, s.why) = (State::Failed, Some(why.clone()));
            }
        }
        self.problems = [everything, outcome.default].into_iter().flatten().collect();
        self.status = next.into_iter().map(|n| n.1).collect();
    }

    /// The rules stay saved, for the next start.
    pub fn stop(&mut self) -> io::Result<()> {
        self.applied = None;
        self.enforcer.apply(&Wanted::default()).map(|_| ())
    }
}

fn covers_path(folder: &str, path: &str) -> bool {
    let (folder, path) = (folder.trim_end_matches('\\').to_lowercase(), path.to_lowercase());
    path.strip_prefix(&folder).is_some_and(|rest| rest.starts_with('\\'))
}

/// Whether a rule is for this path itself, and not through a launcher.
fn covers(rule: &str, path: &str) -> bool {
    if is_program(rule) { rule.eq_ignore_ascii_case(path) } else { covers_path(rule, path) }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::rules::{DEFAULT, Group, PRIORITY, Setup};

    /// Remembers what it was told. Fails for programs with "bad" in their name.
    #[derive(Clone, Default)]
    pub struct Fake(pub Arc<Mutex<Vec<Wanted>>>);

    impl Enforcer for Fake {
        fn apply(&mut self, wanted: &Wanted) -> io::Result<Outcome> {
            self.0.lock().unwrap().push(wanted.clone());
            let programs = wanted.programs.iter().map(|p| p.0.contains("bad").then(|| "no".into())).collect();
            Ok(Outcome { programs, ..Default::default() })
        }
    }

    fn adapter(id: &str, index: u32) -> Adapter {
        Adapter {
            id: id.into(), name: id.into(), index, kind: Kind::Ethernet, ipv4: vec!["10.0.0.2".parse().unwrap()], ipv6: vec![],
            gateway: Some("10.0.0.1".parse().unwrap()), link_bps: 0, rx_bytes: 0, tx_bytes: 0,
        }
    }

    fn config(rules: Vec<Rule>) -> Config {
        Config { background: true, setup: Setup { rules, ..Default::default() }, ..Default::default() }
    }

    struct Place(tempfile::TempDir, Fake);

    impl Place {
        fn new() -> Self {
            Place(tempfile::tempdir().unwrap(), Fake::default())
        }
        fn exe(&self, name: &str) -> String {
            let p = self.0.path().join(name);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, "").unwrap();
            p.to_str().unwrap().into()
        }
        fn open(&self) -> Core<Fake> {
            Core::open(self.1.clone(), self.0.path().join("rules.json"), r"C:\Windows".into()).unwrap()
        }
        fn told(&self) -> Vec<Wanted> {
            std::mem::take(&mut self.1.0.lock().unwrap())
        }
    }

    fn rule(exe: &str, adapter: &str, strict: bool) -> Rule {
        Rule { exe: exe.into(), adapter: adapter.into(), strict, ..Default::default() }
    }

    fn states(c: &Core<Fake>) -> Vec<State> {
        c.status().iter().map(|s| s.state).collect()
    }

    #[test]
    fn follows_adapters_and_survives_a_restart() {
        let at = Place::new();
        let mut c = at.open();
        c.set(config(vec![rule(&at.exe("game.exe"), "a", true), rule(&at.exe("bad.exe"), "a", true)])).unwrap();
        c.refresh(&[adapter("a", 7)], &[]);
        assert_eq!(states(&c), [State::Active, State::Failed]);
        c.refresh(&[adapter("a", 7)], &[]);
        assert_eq!(states(&c), [State::Active, State::Failed]);
        assert_eq!(at.told().len(), 1, "told Windows again for nothing");
        c.refresh(&[], &[]);
        assert_eq!(states(&c), [State::Blocked, State::Failed]);
        assert!(c.set(config(vec![rule("game.exe", "a", true)])).is_err());

        let mut c = at.open();
        c.refresh(&[adapter("a", 7)], &[]);
        assert_eq!(states(&c), [State::Active, State::Failed], "the rules were lost");
        at.told();
        c.stop().unwrap();
        assert_eq!(at.told(), [Wanted::default()]);
    }

    #[test]
    fn leaves_nothing_when_off_or_when_the_app_is_closed() {
        let at = Place::new();
        let mut c = at.open();
        let mut wish = config(vec![rule(&at.exe("game.exe"), "a", true)]);
        wish.setup.default = Some("b".into());
        wish.qos = true;
        let all = [adapter("a", 7), adapter("b", 8)];
        for (on, background, hello, want) in [(true, true, false, true), (true, false, false, false), (true, false, true, true), (false, true, true, false)] {
            c.set(Config { on, background, ..wish.clone() }).unwrap();
            c.seen = None;
            if hello { c.hello() }
            c.refresh(&all, &[]);
            let told = at.told().pop().unwrap();
            assert_eq!(told != Wanted::default(), want, "{on} {background} {hello}");
            assert_eq!(told.default, want.then(|| (8, vec![7])));
            assert_eq!(states(&c), [if want { State::Active } else { State::Off }]);
        }
    }

    #[test]
    fn reads_the_old_file() {
        let at = Place::new();
        std::fs::write(at.0.path().join("rules.json"), r#"[{"exe":"D:\\a.exe","adapter":"x","strict":true,"game":true}]"#).unwrap();
        let c = at.open();
        assert!(c.config().background && c.config().setup.rules[0].game);
    }

    #[test]
    fn groups_folders_and_launchers() {
        let at = Place::new();
        let (launcher, voice, tool) = (at.exe("launcher.exe"), at.exe("voice.exe"), at.exe(r"Game\bin\tool.exe"));
        at.exe(r"Game\start.exe");
        let folder = at.0.path().join("Game").to_str().unwrap().to_owned();
        let mut wish = config(vec![
            Rule { children: true, ..rule(&launcher, PRIORITY, false) },
            Rule { group: Some("Play".into()), ..rule(&voice, "a", false) },
            rule(&folder, "b", false),
            rule(&tool, DEFAULT, false),
        ]);
        wish.setup.priority = Some("a".into());
        wish.setup.groups = vec![Group { name: "Play".into(), adapter: PRIORITY.into(), tier: Some(Tier::Voice) }];
        wish.qos = true;
        let mut c = at.open();
        c.set(wish).unwrap();
        let all = [adapter("a", 7), adapter("b", 8)];
        let (game, late, other, browser) = (at.exe(r"Else\game.exe"), at.exe(r"Else\late.exe"), at.exe("other.exe"), at.exe("chrome.exe"));
        let p = |id, parent, path: &str, start| Process { id, parent, path: path.into(), start };
        let shell = p(1, 0, r"C:\Windows\System32\cmd.exe", 1);
        // Started through a program of Windows, and a stranger that got the number of an older one.
        c.refresh(&all, &[shell.clone(), p(10, 1, &launcher, 10), p(11, 10, r"C:\Windows\System32\cmd.exe", 11), p(12, 11, &game, 12), p(13, 10, &browser, 13), p(14, 10, &other, 5)]);
        assert_eq!(c.status()[0].programs, [launcher.clone(), game.clone()]);
        // The launcher has ended, and its game starts something.
        c.refresh(&all, &[shell, p(20, 12, &late, 20)]);
        let told = at.told().pop().unwrap();
        let on = |exe: &str| told.programs.iter().find(|p| p.0.eq_ignore_ascii_case(exe)).map(|p| p.1[0]);
        let to = |index| Some(Action::Route { v6: false, index });
        assert_eq!((on(&launcher), on(&game), on(&late), on(&voice)), (to(7), to(7), to(7), to(7)));
        assert_eq!((on(&format!(r"{folder}\start.exe")), on(&tool), on(&other), on(&browser)), (to(8), None, None, None));
        let mark = |exe: &str| told.marks.iter().find(|m| m.0 == exe).map(|m| m.1);
        assert_eq!((mark(&game), mark(&voice), mark(&tool), mark("netforge-desktop.exe")), (Some(32), Some(46), None, Some(8)));
        // Known from the start the next time.
        assert_eq!(at.open().saved.learned[&launcher], [game, late]);
    }
}
