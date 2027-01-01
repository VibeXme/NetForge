//! What a rule means, without touching Windows.

use std::path::{Component, Path, Prefix};

use multi_nic::Adapter;
use serde::{Deserialize, Serialize};

/// Stands for the adapter that has this role now.
pub const DEFAULT: &str = "default";
pub const PRIORITY: &str = "priority";

/// How soon routers and Wi-Fi should send a program's packets.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tier {
    Voice,
    Game,
    Normal,
    Bulk,
}

impl Tier {
    /// The mark in each packet: EF, CS4, none, CS1.
    pub fn dscp(self) -> u8 {
        match self {
            Tier::Voice => 46,
            Tier::Game => 32,
            Tier::Normal => 0,
            Tier::Bulk => 8,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Rule {
    /// The full path of a program, or of a folder with programs.
    pub exe: String,
    /// An adapter's id, or a role. Its group's choice comes first.
    pub adapter: String,
    /// Without its adapter the program gets no internet at all.
    #[serde(default)]
    pub strict: bool,
    /// Downloads keep off the adapter while it runs.
    #[serde(default)]
    pub game: bool,
    /// Programs that it starts follow it.
    #[serde(default)]
    pub children: bool,
    #[serde(default)]
    pub group: Option<String>,
    #[serde(default)]
    pub tier: Option<Tier>,
}

/// Programs that share one connection.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Group {
    pub name: String,
    pub adapter: String,
    #[serde(default)]
    pub tier: Option<Tier>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Setup {
    /// The adapter for everything without a rule. Windows chooses when there is none.
    pub default: Option<String>,
    pub priority: Option<String>,
    pub groups: Vec<Group>,
    pub rules: Vec<Rule>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Profile {
    pub name: String,
    pub setup: Setup,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub on: bool,
    /// Go on while NetForge is closed.
    pub background: bool,
    /// Mark packets by tier, and slow downloads down for programs in the upper tiers.
    pub qos: bool,
    /// Only slow downloads down, for routers that can't stand marked packets.
    pub unmarked: bool,
    #[serde(flatten)]
    pub setup: Setup,
    pub profiles: Vec<Profile>,
}

impl Default for Config {
    fn default() -> Self {
        Config { on: true, background: false, qos: false, unmarked: false, setup: Setup::default(), profiles: vec![] }
    }
}

impl Setup {
    /// The adapter's id. `None` leaves the choice to Windows.
    pub fn adapter<'a>(&'a self, rule: &'a Rule) -> Option<&'a str> {
        let wanted = self.group(rule).map_or(rule.adapter.as_str(), |g| &g.adapter);
        match wanted {
            DEFAULT => self.default.as_deref(),
            PRIORITY => self.priority.as_deref(),
            id => Some(id),
        }
    }

    pub fn tier(&self, rule: &Rule) -> Tier {
        let fast = || if self.priority.is_some() && self.adapter(rule) == self.priority.as_deref() { Tier::Game } else { Tier::Normal };
        rule.tier.or_else(|| self.group(rule)?.tier).unwrap_or_else(fast)
    }

    fn group(&self, rule: &Rule) -> Option<&Group> {
        self.groups.iter().find(|g| Some(&g.name) == rule.group.as_ref())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Active,
    /// The adapter is offline, so Windows chooses another.
    Waiting,
    /// The adapter is offline, and strict cuts the program off.
    Blocked,
    Failed,
    /// Routing is off, or waits for NetForge to open.
    Off,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// New connections leave through this adapter.
    Route { v6: bool, index: u32 },
    /// Anything that would use another adapter is refused.
    Only { v6: bool, index: u32 },
    /// Everything outside this PC is refused.
    Block { v6: bool },
}

pub const MOST: usize = 64;
/// Programs that all rules together may cover, as folders and launchers can bring many.
pub const PROGRAMS: usize = 400;

/// `adapter` is the one that the rule asks for, if it is connected.
pub fn plan(rule: &Rule, adapter: Option<&Adapter>) -> (State, Vec<Action>) {
    let Some(a) = adapter.filter(|a| a.is_online()) else {
        return if rule.strict { (State::Blocked, vec![Action::Block { v6: false }, Action::Block { v6: true }]) } else { (State::Waiting, vec![]) };
    };
    let mut out = vec![];
    for (v6, has) in [(false, !a.ipv4.is_empty()), (true, !a.ipv6.is_empty())] {
        if !has {
            // Otherwise this half of the traffic would quietly use another adapter.
            out.push(Action::Block { v6 });
            continue;
        }
        out.push(Action::Route { v6, index: a.index });
        if rule.strict {
            out.push(Action::Only { v6, index: a.index });
        }
    }
    (State::Active, out)
}

/// Any program of this user can send rules, so the service refuses those that could harm Windows.
pub fn check(config: &Config, windows: &Path) -> Result<(), String> {
    if config.profiles.len() > 20 {
        return Err("at most 20 profiles are possible".into());
    }
    check_setup(&config.setup, windows)?;
    config.profiles.iter().try_for_each(|p| check_setup(&p.setup, windows))
}

fn check_setup(s: &Setup, windows: &Path) -> Result<(), String> {
    if s.rules.len() > MOST || s.groups.len() > MOST {
        return Err(format!("at most {MOST} rules are possible"));
    }
    for (i, r) in s.rules.iter().enumerate() {
        check_path(&r.exe, windows)?;
        if s.rules[..i].iter().any(|o| o.exe.eq_ignore_ascii_case(&r.exe)) {
            return Err(format!("{} has two rules", r.exe));
        }
    }
    Ok(())
}

pub fn is_program(path: &str) -> bool {
    Path::new(path).extension().is_some_and(|e| e.eq_ignore_ascii_case("exe"))
}

/// Whether a program or folder may have a rule.
pub fn check_path(text: &str, windows: &Path) -> Result<(), String> {
    let path = Path::new(text);
    let mut parts = path.components();
    let local = matches!(parts.next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_))) && matches!(parts.next(), Some(Component::RootDir));
    if !local || path.components().any(|c| c == Component::ParentDir) || text.len() > 1000 || text.contains(['\r', '\n']) {
        return Err(format!("{text} isn't the full path of a program or folder"));
    }
    let low = text.to_lowercase().replace('/', "\\");
    let low = low.trim_end_matches('\\');
    let windows = windows.to_string_lossy().to_lowercase();
    let is_folder = !is_program(text);
    // A folder that also holds Windows' own programs is too wide.
    let wide = is_folder && (parts.count() < 2 || low.ends_with("\\appdata") || low.ends_with("\\appdata\\local") || low.ends_with("\\programdata\\microsoft") || low.ends_with("\\program files\\windowsapps"));
    if wide {
        return Err(format!("{text} holds too much. Choose the folder of one game or program"));
    }
    if low == windows || low.starts_with(&format!("{}\\", windows.trim_end_matches('\\'))) || low.contains("\\windows defender") {
        return Err("Windows' own programs can't have rules, as that could cut off updates or protection".into());
    }
    if !is_folder && low.rsplit('\\').next().is_some_and(|n| n.starts_with("netforge")) {
        return Err("NetForge chooses its connections itself".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use multi_nic::Kind;

    use super::*;

    fn adapter(v4: bool, v6: bool) -> Adapter {
        Adapter {
            id: "a".into(), name: "A".into(), index: 7, kind: Kind::Ethernet,
            ipv4: if v4 { vec!["10.0.0.2".parse().unwrap()] } else { vec![] }, ipv6: if v6 { vec!["2001:db8::2".parse().unwrap()] } else { vec![] },
            gateway: Some("10.0.0.1".parse().unwrap()), link_bps: 0, rx_bytes: 0, tx_bytes: 0,
        }
    }

    fn rule(exe: &str, strict: bool) -> Rule {
        Rule { exe: exe.into(), adapter: "a".into(), strict, ..Default::default() }
    }

    #[test]
    fn plans() {
        use Action::*;
        let (soft, strict) = (rule("", false), rule("", true));
        assert_eq!(plan(&soft, None), (State::Waiting, vec![]));
        assert_eq!(plan(&strict, None), (State::Blocked, vec![Block { v6: false }, Block { v6: true }]));
        assert_eq!(plan(&strict, Some(&Adapter { gateway: None, ..adapter(true, true) })).0, State::Blocked);
        assert_eq!(plan(&soft, Some(&adapter(true, false))).1, [Route { v6: false, index: 7 }, Block { v6: true }]);
        let all = [Route { v6: false, index: 7 }, Only { v6: false, index: 7 }, Route { v6: true, index: 7 }, Only { v6: true, index: 7 }];
        assert_eq!(plan(&strict, Some(&adapter(true, true))).1, all);
    }

    #[test]
    fn roles_groups_and_tiers() {
        let mut s = Setup { priority: Some("fast".into()), groups: vec![Group { name: "Play".into(), adapter: PRIORITY.into(), tier: Some(Tier::Voice) }], ..Default::default() };
        let by = |adapter: &str| Rule { adapter: adapter.into(), ..Default::default() };
        assert_eq!((s.adapter(&by("x")), s.adapter(&by(PRIORITY)), s.adapter(&by(DEFAULT))), (Some("x"), Some("fast"), None));
        assert_eq!((s.tier(&by("x")), s.tier(&by(PRIORITY)), s.tier(&by("fast")), s.tier(&by(DEFAULT))), (Tier::Normal, Tier::Game, Tier::Game, Tier::Normal));
        let member = Rule { group: Some("Play".into()), ..by("x") };
        assert_eq!((s.adapter(&member), s.tier(&member)), (Some("fast"), Tier::Voice));
        assert_eq!(s.tier(&Rule { tier: Some(Tier::Bulk), ..member.clone() }), Tier::Bulk);
        // All programs on the priority connection move together.
        s.priority = Some("other".into());
        assert_eq!(s.adapter(&member), Some("other"));
    }

    #[test]
    fn refuses_harmful_rules() {
        let windows = Path::new(r"C:\Windows");
        let ok = |path: &str| check_path(path, windows).is_ok();
        assert!(ok(r"D:\Games\a b\game.exe") && ok(r"C:\WindowsApps\x.exe") && ok(r"D:\Games\Some Game") && ok(r"C:\Program Files\Steam"));
        for bad in ["game.exe", r"\\server\x.exe", r"\\?\C:\x.exe", r"C:x.exe", r"c:\windows\System32\svchost.exe", "C:/Windows/explorer.exe", r"C:\a\..\Windows\x.exe",
            r"C:\ProgramData\Microsoft\Windows Defender\Platform\1\MsMpEng.exe", r"D:\x\netforge-desktop.exe", r"C:\", r"C:\Program Files", r"C:\Windows", r"C:\windows\", "C:\\a\\b\nc.exe"] {
            assert!(!ok(bad), "{bad}");
        }
        let two = Setup { rules: vec![rule(r"D:\a.exe", true), rule(r"d:\A.exe", false)], ..Default::default() };
        assert!(check(&Config { setup: two.clone(), ..Default::default() }, windows).is_err());
        assert!(check(&Config { profiles: vec![Profile { name: "x".into(), setup: two }], ..Default::default() }, windows).is_err());
    }
}
