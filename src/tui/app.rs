//! UI state and transitions. Pure: no backend calls, no threads.
use super::setup::Setup;
use super::tunnels::{Form, Forward, Tunnels};
use crate::backend::provider::{current, labels};
use crate::backend::tunnel::Tunnel;
use crate::model::{Action, Instance, Project};
use crate::search;
use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use std::collections::HashSet;
use std::time::{Duration, Instant};

pub struct Hit {
    pub i: usize,
    pub m: Vec<Vec<usize>>,
}

#[derive(Default)]
pub struct List {
    pub q: String,
    pub sel: usize,
    pub hits: Vec<Hit>,
}

impl List {
    pub fn refilter(&mut self, rows: &[Vec<String>]) {
        let mut v: Vec<(i32, Hit)> = rows
            .iter()
            .enumerate()
            .filter_map(|(i, r)| search::filter(&self.q, r).map(|(s, m)| (s, Hit { i, m })))
            .collect();

        v.sort_by_key(|(s, _)| -s);
        self.hits = v.into_iter().map(|x| x.1).collect();
        self.sel = self.sel.min(self.hits.len().saturating_sub(1));
    }

    pub fn mv(&mut self, d: isize) {
        let n = self.hits.len() as isize;
        if n > 0 {
            self.sel = (self.sel as isize + d).clamp(0, n - 1) as usize;
        }
    }

    pub fn cur(&self) -> Option<usize> {
        self.hits.get(self.sel).map(|h| h.i)
    }

    /// Handle navigation + typing. Returns true when the query changed.
    fn edit(&mut self, k: KeyEvent) -> bool {
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);

        match k.code {
            KeyCode::Up => self.mv(-1),
            KeyCode::Down => self.mv(1),
            KeyCode::Char('k') if ctrl => self.mv(-1),
            KeyCode::Char('j') if ctrl => self.mv(1),
            KeyCode::Char('u') if ctrl => return self.set(String::new()),
            KeyCode::Backspace => {
                let mut q = self.q.clone();
                q.pop();
                return self.set(q);
            }
            KeyCode::Char(c) if !ctrl && !k.modifiers.contains(KeyModifiers::ALT) => {
                return self.set(format!("{}{c}", self.q));
            }
            _ => {}
        }

        false
    }

    fn set(&mut self, q: String) -> bool {
        let changed = q != self.q;
        self.q = q;
        self.sel = 0;
        changed
    }
}

/// Calm user-facing error: what happened + what to do. Never raw stderr.
#[derive(Clone, Debug, PartialEq)]
pub struct Banner {
    pub title: String,
    pub hint: String,
    /// failed IAP attempt where plain ssh may still work: the failed screen's ↵ retries directly
    pub direct: bool,
    /// the failure is an expired or missing sign-in: ^a offers to run the cloud's login
    pub auth: bool,
}

impl Banner {
    pub fn new(title: impl Into<String>, hint: impl Into<String>) -> Banner {
        Banner {
            title: title.into(),
            hint: hint.into(),
            direct: false,
            auth: false,
        }
    }

    /// Classify a raw backend error; `cached` = a stale list is still on screen.
    pub fn from_raw(raw: &str, cached: bool) -> Banner {
        let l = raw.to_lowercase();
        let has = |ks: &[&str]| ks.iter().any(|k| l.contains(k));
        if crate::backend::provider::is_auth(raw) {
            Banner {
                auth: true,
                ..Banner::new(
                    "Sign-in needed",
                    format!("press ^a or run `{}`, then ^r", labels().auth_cmd),
                )
            }
        } else if has(&[
            "network",
            "resolve",
            "unreachable",
            "timed out",
            "connection",
            "offline",
            "name or service",
        ]) {
            let hint = if cached {
                "showing cached list; ^r to reload"
            } else {
                "check your connection; ^r to reload"
            };
            Banner::new(format!("Can't reach {}", labels().cloud), hint)
        } else {
            let f = crate::backend::provider::friendly(raw);
            Banner::new(f.title, f.hint)
        }
    }
}

/// A connection being established; the UI animates it until the preflight finishes.
pub struct Connecting {
    pub action: Action,
    pub vm: Instance,
    pub started: Instant,
    /// Some = the attempt failed; the connecting view shows the error and offers retry (↵) / IAP (^t) / back (esc)
    pub failed: Option<Banner>,
    /// raw stderr tail of the failure, for a dim detail block (already capped; strip control chars before drawing)
    pub detail: String,
    /// Some = connected; the view shows a short green success state until the handoff
    pub done: Option<Instant>,
    /// real stage of the attempt (set from the worker via Msg::Stage)
    pub stage: Stage,
}

impl Connecting {
    /// failed IAP attempt flagged `direct`: ↵ retries with plain ssh
    pub fn direct_retry(&self) -> bool {
        self.action == Action::SshIap
            && self.vm.ip.is_some()
            && self.failed.as_ref().is_some_and(|b| b.direct)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Stage {
    /// gcloud --dry-run running
    Preparing,
    /// ssh probe running
    Connecting,
    /// probe failed with a generic error; re-running without Control* options to see the real cause
    Diagnosing,
    /// connected, handing the terminal to ssh
    Opening,
}

pub enum Msg {
    /// preflight finished (id = which attempt): Ok = ssh channel is up, with the ssh argv for a direct
    /// handoff (empty = use gcloud); Err = raw stderr
    Connected(u64, Result<Vec<String>, String>),
    /// stage change of attempt id
    Stage(u64, Stage),
    /// fresh dry-run argv of attempt id (for a retry after a failed probe)
    Fresh(u64, String, Vec<String>),
    /// the silent background prefetch finished (never related to a connect attempt)
    Prefetched,
    Vms(String, Result<Vec<Instance>, String>),
    Projects(Result<Vec<Project>, String>),
    /// result of a detached tunnel start on this local port
    Tunnel(u16, Result<Tunnel, Banner>),
}

#[derive(Debug, PartialEq)]
pub enum Cmd {
    None,
    Quit,
    Act(Action, Instance),
    Refresh,
    /// ^a on a sign-in banner: leave the TUI, run the cloud's login on the tty, come back
    Login,
    Switch(String),
    /// ^g: open the cloud setup screen
    Cloud,
    /// setup confirmed: (enabled cloud ids, cloud in use)
    Apply(Vec<String>, String),
    Copy(String),
    /// user pressed Esc while connecting: the event loop kills the preflight
    Cancel,
    /// start a forward on a worker thread
    Tunnel(Forward),
    /// stop the tunnel on this local port
    StopTunnel(u16),
}

pub struct App {
    pub project: Option<String>,
    pub projects: Vec<Project>,
    pub vms: Vec<Instance>,
    pub stamp: Option<Instant>,
    pub fresh: bool,
    pub loaded: bool,
    pub list: List,
    pub picker: Option<List>,
    pub busy: usize,
    pub vms_busy: bool,
    pub projects_busy: bool,
    pub visited: HashSet<String>,
    pub err: Option<Banner>,
    /// err is a failure the user must dismiss (Esc); background results can't touch it
    pub pinned: bool,
    pub note: Option<String>,
    pub tick: usize,
    pub iap: bool,
    pub connecting: Option<Connecting>,
    /// tunnel popups, registry snapshot and in-flight starts
    pub tunnels: Tunnels,
    /// the cloud setup screen (first run, `^g`); owns the keyboard while open
    pub setup: Option<Setup>,
}

impl App {
    pub fn new(project: Option<String>, query: &str) -> App {
        let list = List {
            q: query.into(),
            ..Default::default()
        };

        App {
            vms_busy: project.is_some(),
            projects_busy: true,
            visited: HashSet::new(),
            project,
            projects: vec![],
            vms: vec![],
            stamp: None,
            fresh: false,
            loaded: false,
            list,
            picker: None,
            busy: 0,
            err: None,
            pinned: false,
            note: None,
            tick: 0,
            iap: false,
            connecting: None,
            tunnels: Tunnels::default(),
            setup: None,
        }
    }

    pub fn cur(&self) -> Option<&Instance> {
        self.list.cur().map(|i| &self.vms[i])
    }

    fn prows(&self) -> Vec<Vec<String>> {
        self.projects
            .iter()
            .map(|p| vec![p.name.clone(), p.id.clone()])
            .collect()
    }

    fn refilter(&mut self) {
        self.list.refilter(&search::rows(&self.vms));
    }

    pub fn set_vms(&mut self, v: Vec<Instance>, age: Duration, fresh: bool) {
        let keep = self.cur().map(|i| i.name.clone());

        self.vms = v;
        self.stamp = Some(Instant::now().checked_sub(age).unwrap_or_else(Instant::now));
        self.fresh = fresh;
        self.loaded = true;
        self.refilter();

        let pos = self
            .list
            .hits
            .iter()
            .position(|h| Some(&self.vms[h.i].name) == keep.as_ref());
        if let Some(p) = pos {
            self.list.sel = p;
        }
    }

    pub fn set_projects(&mut self, p: Vec<Project>) {
        self.projects = p;

        if let Some(mut l) = self.picker.take() {
            l.refilter(&self.prows());
            self.picker = Some(l);
        }
    }

    /// Switch project, showing its cached VMs (if any) instantly.
    pub fn switch(&mut self, id: String, cached: Option<(Vec<Instance>, Duration)>) {
        self.visited.extend(cached.as_ref().map(|_| id.clone()));
        self.vms_busy = true;
        self.project = Some(id);
        self.list = List::default();
        self.err = None;
        self.pinned = false;
        self.vms = vec![];
        self.stamp = None;
        self.loaded = false;

        match cached {
            Some((v, age)) => self.set_vms(v, age, false),
            None => self.refilter(),
        }
    }

    #[cfg(test)]
    pub fn pin(&mut self, b: Banner) {
        self.err = Some(b);
        self.pinned = true;
    }

    pub fn open_picker(&mut self) {
        let mut l = List::default();
        l.refilter(&self.prows());

        let at = self
            .projects
            .iter()
            .position(|p| Some(&p.id) == self.project.as_ref());
        if let Some(i) = at {
            l.sel = l.hits.iter().position(|h| h.i == i).unwrap_or(0);
        }

        self.picker = Some(l);
    }

    pub fn apply(&mut self, m: Msg) {
        if let Msg::Tunnel(local, r) = m {
            // not a background fetch: must not touch `busy`
            match r {
                Ok(t) => self.tunnel_up(&t),
                Err(b) => self.tunnels.fail(local, b),
            }
            return;
        }
        self.busy = self.busy.saturating_sub(1);

        match &m {
            Msg::Vms(p, _) if Some(p) == self.project.as_ref() => self.vms_busy = false,
            Msg::Projects(_) => self.projects_busy = false,
            _ => {}
        }

        match m {
            Msg::Vms(p, r) if Some(&p) == self.project.as_ref() => match r {
                Ok(v) => {
                    self.visited.insert(p);
                    if !self.pinned {
                        self.err = None;
                    }
                    self.set_vms(v, Duration::ZERO, true);
                }
                Err(_) if self.pinned => {}
                Err(e) => self.err = Some(Banner::from_raw(&e, self.loaded)),
            },
            Msg::Connected(..)
            | Msg::Stage(..)
            | Msg::Fresh(..)
            | Msg::Prefetched
            | Msg::Tunnel(..) => {} // Tunnel is folded in above; the rest are handled by the event loop
            Msg::Vms(..) => {} // stale: user switched project meanwhile
            Msg::Projects(Ok(p)) => self.set_projects(p),
            Msg::Projects(Err(_)) if self.pinned => {}
            Msg::Projects(Err(e)) => {
                self.err = Some(Banner::from_raw(&e, !self.projects.is_empty()))
            }
        }
    }

    pub fn key(&mut self, k: KeyEvent) -> Cmd {
        if k.kind == KeyEventKind::Release {
            return Cmd::None;
        }

        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        self.note = None;

        if ctrl && k.code == KeyCode::Char('c') {
            return Cmd::Quit;
        }

        if let Some(mut s) = self.setup.take() {
            if k.code == KeyCode::Esc {
                return if s.first { Cmd::Quit } else { Cmd::None }; // not first: dropped = closed
            }
            let cmd = s.key(k);
            self.setup = Some(s);
            return cmd;
        }

        if let Some(c) = self.connecting.as_ref().filter(|c| c.failed.is_some()) {
            let direct = c.direct_retry();
            let cmd = match k.code {
                KeyCode::Esc => Cmd::Cancel,
                KeyCode::Enter if direct => Cmd::Act(Action::Ssh, c.vm.clone()),
                KeyCode::Enter => Cmd::Act(c.action, c.vm.clone()),
                KeyCode::Char('t') if ctrl && c.action == Action::Ssh => {
                    Cmd::Act(Action::SshIap, c.vm.clone())
                }
                _ => Cmd::None,
            };
            if cmd == Cmd::Cancel {
                self.connecting = None;
            }
            return cmd;
        }

        if self.connecting.is_some() {
            return if k.code == KeyCode::Esc {
                self.connecting = None;
                Cmd::Cancel
            } else {
                Cmd::None
            };
        }

        if let Some(mut p) = self.picker.take() {
            match k.code {
                KeyCode::Esc | KeyCode::Tab => return Cmd::None,
                KeyCode::Char('p') if ctrl => return Cmd::None,
                KeyCode::Enter => {
                    let id = p.cur().map(|i| self.projects[i].id.clone());
                    return id.map_or(Cmd::None, Cmd::Switch);
                }
                _ => {
                    if p.edit(k) {
                        p.refilter(&self.prows());
                    }
                }
            }

            self.picker = Some(p);
            return Cmd::None;
        }

        if self.tunnels.is_open() {
            return self.tunnels.key(k, self.project.as_deref());
        }

        match k.code {
            KeyCode::Esc if self.err.is_some() => {
                self.err = None;
                self.pinned = false; // dismiss the banner first
                Cmd::None
            }
            KeyCode::Esc => Cmd::Quit,
            KeyCode::Tab => self.pick(),
            KeyCode::Char('p') if ctrl => self.pick(),
            KeyCode::Enter => self.act(if self.iap {
                Action::SshIap
            } else {
                Action::Ssh
            }),
            KeyCode::Char('t') if ctrl => self.act(Action::SshIap),
            KeyCode::Char('r') if ctrl => {
                self.vms_busy = true;
                Cmd::Refresh
            }
            KeyCode::Char('g') if ctrl => Cmd::Cloud,
            KeyCode::Char('a') if ctrl && self.err.as_ref().is_some_and(|b| b.auth) => Cmd::Login,
            KeyCode::Char('o') if ctrl => self.open_tunnel(),
            KeyCode::Char('l') if ctrl => {
                self.tunnels.card = Some(0);
                Cmd::None
            }
            KeyCode::Char('y') if ctrl => match self.cur().and_then(|i| i.ip.clone()) {
                Some(ip) => Cmd::Copy(ip),
                None => {
                    self.note = Some("✕ No external IP".into());
                    Cmd::None
                }
            },
            _ => {
                if self.list.edit(k) {
                    self.refilter();
                }
                Cmd::None
            }
        }
    }

    /// Connect to the selected VM, unless we already know it cannot work.
    fn act(&mut self, a: Action) -> Cmd {
        if let Err(g) = current().connect_ok() {
            self.pinned = false;
            self.err = Some(Banner::new(g.title, g.hint));
            return Cmd::None;
        }
        let Some(i) = self.cur().cloned() else {
            return Cmd::None;
        };
        let n = &i.name;
        self.pinned = false;
        self.err = if i.status != "RUNNING" {
            let st = i.status.to_lowercase();
            Some(Banner::new(
                format!("{n} is {st}"),
                format!("start it first: `{}`", current().start_hint(n, &i.zone)),
            ))
        } else if a == Action::Ssh && i.ip.is_none() {
            Some(Banner::new(
                format!("{n} has no external IP"),
                format!("press ^t to try via {}", labels().transport),
            ))
        } else {
            None
        };
        if self.err.is_some() {
            Cmd::None
        } else {
            Cmd::Act(a, i)
        }
    }

    fn pick(&mut self) -> Cmd {
        self.open_picker();
        Cmd::None
    }

    fn open_tunnel(&mut self) -> Cmd {
        if let Err(g) = current().connect_ok() {
            self.note = Some(format!("✕ {}", g.title));
            return Cmd::None;
        }
        let Some(i) = self.cur().cloned() else {
            return Cmd::None;
        };
        if i.status != "RUNNING" {
            self.note = Some("✕ VM is not running".into());
            return Cmd::None;
        }
        self.tunnels.form = Some(Form::new(i, self.iap));
        Cmd::None
    }

    /// A tunnel came up: the note says where it points.
    pub fn tunnel_up(&mut self, t: &Tunnel) {
        self.tunnels.up(t);
        self.note = Some(format!("⇄ {}", t.route()));
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn vm(name: &str, zone: &str, ip: Option<&str>) -> Instance {
        Instance {
            name: name.into(),
            zone: zone.into(),
            status: "RUNNING".into(),
            ip: ip.map(Into::into),
            internal_ip: None,
            machine_type: "e2-medium".into(),
        }
    }

    pub fn proj(id: &str) -> Project {
        Project {
            id: id.into(),
            name: id.to_uppercase(),
        }
    }

    pub fn app() -> App {
        let mut a = App::new(Some("p1".into()), "");
        a.set_vms(
            vec![
                vm("api-prod", "us-east1-b", Some("192.0.2.1")),
                vm("db-prod", "us-east1-c", None),
                vm("web-1", "europe-west1-b", Some("192.0.2.2")),
            ],
            Duration::from_secs(180),
            false,
        );
        a.set_projects(vec![proj("p1"), proj("p2")]);
        a
    }

    #[test]
    fn ctrl_a_logs_in_only_on_a_sign_in_banner() {
        let mut a = app();
        let ctrl = KeyModifiers::CONTROL;
        assert_eq!(press(&mut a, KeyCode::Char('a'), ctrl), Cmd::None);
        a.err = Some(Banner::new("Can't reach", "x"));
        assert_eq!(press(&mut a, KeyCode::Char('a'), ctrl), Cmd::None);
        a.err = Some(Banner::from_raw("invalid_grant: token expired", false));
        assert!(a.err.as_ref().unwrap().auth);
        assert_eq!(press(&mut a, KeyCode::Char('a'), ctrl), Cmd::Login);
    }

    fn press(a: &mut App, c: KeyCode, m: KeyModifiers) -> Cmd {
        a.key(KeyEvent::new(c, m))
    }

    fn typ(a: &mut App, s: &str) {
        for c in s.chars() {
            press(a, KeyCode::Char(c), KeyModifiers::NONE);
        }
    }

    #[test]
    fn connecting_keys() {
        let mut a = app();
        assert!(matches!(
            press(&mut a, KeyCode::Enter, KeyModifiers::NONE),
            Cmd::Act(..)
        ));

        let v = a.cur().unwrap().clone();
        let c = || Connecting {
            action: Action::Ssh,
            vm: v.clone(),
            started: Instant::now(),
            failed: None,
            detail: String::new(),
            done: None,
            stage: Stage::Preparing,
        };
        a.connecting = Some(c());
        assert_eq!(
            press(&mut a, KeyCode::Char('j'), KeyModifiers::NONE),
            Cmd::None
        );
        assert_eq!(press(&mut a, KeyCode::Enter, KeyModifiers::NONE), Cmd::None);
        assert!(a.connecting.is_some());
        assert_eq!(
            press(&mut a, KeyCode::Char('c'), KeyModifiers::CONTROL),
            Cmd::Quit
        );
        assert_eq!(press(&mut a, KeyCode::Esc, KeyModifiers::NONE), Cmd::Cancel);

        // failed state
        let fail = |act| Connecting {
            action: act,
            vm: v.clone(),
            started: Instant::now(),
            failed: Some(Banner::new("x", "y")),
            detail: String::new(),
            done: None,
            stage: Stage::Preparing,
        };
        a.connecting = Some(fail(Action::Ssh));
        assert_eq!(
            press(&mut a, KeyCode::Char('j'), KeyModifiers::NONE),
            Cmd::None
        );
        assert!(matches!(
            press(&mut a, KeyCode::Enter, KeyModifiers::NONE),
            Cmd::Act(Action::Ssh, _)
        ));
        assert!(matches!(
            press(&mut a, KeyCode::Char('t'), KeyModifiers::CONTROL),
            Cmd::Act(Action::SshIap, _)
        ));
        assert_eq!(
            press(&mut a, KeyCode::Char('c'), KeyModifiers::CONTROL),
            Cmd::Quit
        );
        assert_eq!(press(&mut a, KeyCode::Esc, KeyModifiers::NONE), Cmd::Cancel);
        assert!(a.connecting.is_none());
        a.connecting = Some(fail(Action::SshIap));
        assert_eq!(
            press(&mut a, KeyCode::Char('t'), KeyModifiers::CONTROL),
            Cmd::None
        );
        assert!(matches!(
            press(&mut a, KeyCode::Enter, KeyModifiers::NONE),
            Cmd::Act(Action::SshIap, _)
        ));
    }

    #[test]
    fn filter_and_clamp() {
        let mut a = app();
        assert_eq!(a.list.hits.len(), 3);

        a.list.sel = 2;
        typ(&mut a, "prod");
        assert_eq!(a.list.hits.len(), 2);
        assert_eq!(a.list.sel, 0);

        press(&mut a, KeyCode::Down, KeyModifiers::NONE);
        press(&mut a, KeyCode::Down, KeyModifiers::NONE);
        assert_eq!(a.list.sel, 1);

        typ(&mut a, "zzz");
        assert!(a.cur().is_none());
        assert_eq!(press(&mut a, KeyCode::Enter, KeyModifiers::NONE), Cmd::None);
    }

    #[test]
    fn actions() {
        let _pin = crate::backend::cache::PinGcp::new();
        let mut a = app();
        press(&mut a, KeyCode::Char('j'), KeyModifiers::CONTROL);

        match press(&mut a, KeyCode::Char('t'), KeyModifiers::CONTROL) {
            Cmd::Act(Action::SshIap, i) => assert_eq!(i.name, "db-prod"),
            c => panic!("{c:?}"),
        }

        press(&mut a, KeyCode::Char('y'), KeyModifiers::CONTROL);
        assert!(a.note.is_some());
        assert_eq!(press(&mut a, KeyCode::Esc, KeyModifiers::NONE), Cmd::Quit);
    }

    #[test]
    fn guards_and_banner() {
        let mut a = app();
        press(&mut a, KeyCode::Char('j'), KeyModifiers::CONTROL); // db-prod: no external ip
        assert_eq!(press(&mut a, KeyCode::Enter, KeyModifiers::NONE), Cmd::None);
        assert!(a.err.as_ref().unwrap().hint.contains("^t"));
        assert_eq!(press(&mut a, KeyCode::Esc, KeyModifiers::NONE), Cmd::None); // dismisses, no quit
        assert!(a.err.is_none());

        a.vms[1].status = "TERMINATED".into();
        assert_eq!(
            press(&mut a, KeyCode::Char('t'), KeyModifiers::CONTROL),
            Cmd::None
        );
        assert!(a.err.as_ref().unwrap().title.contains("terminated"));
    }

    #[test]
    fn pinned_banner_survives_background() {
        let mut a = app();
        a.pin(Banner::new("ssh failed", "hint"));
        a.busy = 3;
        a.apply(Msg::Vms("p1".into(), Ok(vec![])));
        assert_eq!(a.err.as_ref().unwrap().title, "ssh failed");
        a.apply(Msg::Vms("p1".into(), Err("Could not resolve host".into())));
        a.apply(Msg::Projects(Err("boom".into())));
        assert_eq!(a.err.as_ref().unwrap().title, "ssh failed");
        press(&mut a, KeyCode::Down, KeyModifiers::NONE); // other keys keep it
        assert!(a.err.is_some());
        press(&mut a, KeyCode::Esc, KeyModifiers::NONE);
        assert!(a.err.is_none() && !a.pinned);
        a.apply(Msg::Vms("p1".into(), Err("Could not resolve host".into())));
        assert!(a.err.is_some()); // unpinned errors still show
    }

    #[test]
    fn classify_errors() {
        let _pin = crate::backend::cache::PinGcp::new();
        assert_eq!(
            Banner::from_raw("invalid_grant: token expired", false).title,
            "Sign-in needed"
        );
        assert!(
            Banner::from_raw("Could not resolve host", true)
                .hint
                .contains("cached")
        );
        assert!(
            Banner::from_raw("HTTP 403 forbidden", false)
                .title
                .contains("permission")
        );
        assert!(
            !Banner::from_raw("weird\nstack trace", false)
                .title
                .contains("weird")
        );
    }

    #[test]
    fn project_switch() {
        let mut a = app();
        press(&mut a, KeyCode::Tab, KeyModifiers::NONE);
        assert_eq!(a.picker.as_ref().unwrap().sel, 0);

        typ(&mut a, "p2");
        assert_eq!(
            press(&mut a, KeyCode::Enter, KeyModifiers::NONE),
            Cmd::Switch("p2".into())
        );
        assert!(a.picker.is_none());

        a.switch(
            "p2".into(),
            Some((vec![vm("x", "z", None)], Duration::from_secs(5))),
        );
        assert_eq!(a.vms.len(), 1);
        assert!(a.list.q.is_empty());

        // stale result for the old project is ignored
        a.busy = 1;
        a.apply(Msg::Vms("p1".into(), Ok(vec![])));
        assert_eq!(a.vms.len(), 1);

        a.switch("p3".into(), None);
        assert!(a.vms.is_empty() && !a.loaded);
        assert!(a.vms_busy && a.visited.contains("p2") && !a.visited.contains("p3"));
    }

    #[test]
    fn loading_flags() {
        let mut a = App::new(Some("p1".into()), "");
        assert!(a.vms_busy && a.projects_busy);
        a.apply(Msg::Projects(Ok(vec![])));
        assert!(!a.projects_busy && a.vms_busy);
        a.apply(Msg::Vms("p1".into(), Ok(vec![])));
        assert!(!a.vms_busy && a.visited.contains("p1"));
        press(&mut a, KeyCode::Char('r'), KeyModifiers::CONTROL);
        assert!(a.vms_busy);
    }

    #[test]
    fn refresh_keeps_selection() {
        let mut a = app();
        a.list.sel = 2;
        a.busy = 1;
        a.apply(Msg::Vms(
            "p1".into(),
            Ok(vec![vm("new", "z", None), vm("web-1", "z", None)]),
        ));
        assert_eq!(a.cur().unwrap().name, "web-1");
        assert!(a.fresh);
    }

    pub fn tun(vm: &str, local: u16) -> Tunnel {
        Tunnel {
            vm: vm.into(),
            zone: "us-east1-b".into(),
            project: "p1".into(),
            local,
            remote: local,
            iap: false,
            pid: 1,
            started: 1,
            detached: true,
            provider: "gcp".into(),
        }
    }

    #[test]
    fn tunnel_keys_route_to_the_popups() {
        let mut a = app();
        press(&mut a, KeyCode::Char('o'), KeyModifiers::CONTROL);
        assert_eq!(a.tunnels.form.as_ref().unwrap().vm.name, "api-prod");
        typ(&mut a, "x"); // swallowed by the popup, not the list filter
        assert!(a.list.q.is_empty());
        typ(&mut a, "5433:5432");
        press(&mut a, KeyCode::Enter, KeyModifiers::NONE);
        assert!(matches!(
            press(&mut a, KeyCode::Enter, KeyModifiers::NONE),
            Cmd::Tunnel(f) if f.project == "p1"
        ));
        a.tunnel_up(&tun("api-prod", 5433));
        assert!(a.tunnels.form.is_none());
        assert_eq!(a.note.as_deref(), Some("⇄ localhost:5433 → api-prod:5433"));

        press(&mut a, KeyCode::Char('l'), KeyModifiers::CONTROL);
        assert_eq!(a.tunnels.card, Some(0));
        assert_eq!(
            press(&mut a, KeyCode::Char('x'), KeyModifiers::NONE),
            Cmd::StopTunnel(5433)
        );
        press(&mut a, KeyCode::Esc, KeyModifiers::NONE);
        assert!(!a.tunnels.is_open());
    }

    #[test]
    fn tunnel_needs_a_running_vm() {
        let mut a = app();
        a.vms[0].status = "TERMINATED".into();
        assert_eq!(
            press(&mut a, KeyCode::Char('o'), KeyModifiers::CONTROL),
            Cmd::None
        );
        assert!(a.tunnels.form.is_none() && a.note.as_deref() == Some("✕ VM is not running"));
    }
}
