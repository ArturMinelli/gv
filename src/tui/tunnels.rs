//! Tunnel state: the `^o` form (a two-step wizard), the `^l` card, the registry snapshot and the starts in flight.
//! Pure like `app`: keys in, `Cmd`s out, no I/O.
use super::app::{Banner, Cmd};
use crate::backend::tunnel::{self, Tunnel};
use crate::model::Instance;
use crossterm::event::{KeyCode, KeyEvent};

/// Longest useful port spec: `65535:65535`.
const MAX_SPEC: usize = 11;

/// A forward to start: `local` on this machine to `remote` on `vm` in `project`.
#[derive(Debug, PartialEq)]
pub struct Forward {
    pub project: String,
    pub vm: Instance,
    pub local: u16,
    pub remote: u16,
    pub iap: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Step {
    Ports,
    Route,
}

/// The `^o` popup: a forward of one VM, being typed, connecting, or failed.
#[derive(Clone)]
pub struct Form {
    pub vm: Instance,
    /// `PORT` or `LOCAL:REMOTE`, as typed
    pub ports: String,
    pub step: Step,
    pub iap: bool,
    pub busy: bool,
    pub err: Option<Banner>,
}

impl Form {
    pub fn new(vm: Instance, iap: bool) -> Form {
        Form {
            vm,
            ports: String::new(),
            step: Step::Ports,
            iap,
            busy: false,
            err: None,
        }
    }

    /// Local port of the forward being typed, when the spec is valid.
    fn local(&self) -> Option<u16> {
        tunnel::parse_ports(&self.ports).ok().map(|p| p.0)
    }
}

#[derive(Default)]
pub struct Tunnels {
    /// registry snapshot (`tunnel::list`), refreshed about once a second by the event loop
    pub registry: Vec<(Tunnel, bool)>,
    /// starts still in flight: (vm, local, remote)
    pub starting: Vec<(String, u16, u16)>,
    /// the `^o` popup
    pub form: Option<Form>,
    /// the `^l` card; Some = open, with the selected registry row
    pub card: Option<usize>,
}

impl Tunnels {
    /// A popup is open and owns the keyboard.
    pub fn is_open(&self) -> bool {
        self.form.is_some() || self.card.is_some()
    }

    /// Selected registry row of the card, clamped to the snapshot (which can shrink under it).
    pub fn selected(&self) -> usize {
        self.card
            .unwrap_or(0)
            .min(self.registry.len().saturating_sub(1))
    }

    /// Keys inside a popup never reach the list filter.
    pub fn key(&mut self, k: KeyEvent, project: Option<&str>) -> Cmd {
        if self.form.is_some() {
            self.key_form(k, project)
        } else {
            self.key_card(k)
        }
    }

    /// Only Esc works while connecting.
    fn key_form(&mut self, k: KeyEvent, project: Option<&str>) -> Cmd {
        let Some(f) = self.form.as_mut() else {
            return Cmd::None;
        };
        if k.code == KeyCode::Esc {
            if f.step == Step::Route && !f.busy {
                f.step = Step::Ports;
                f.err = None;
            } else {
                self.form = None;
            }
            return Cmd::None;
        }
        if f.busy {
            return Cmd::None;
        }
        match (f.step, k.code) {
            (Step::Ports, KeyCode::Enter) if f.local().is_some() => f.step = Step::Route,
            (Step::Ports, KeyCode::Backspace) => {
                f.ports.pop();
            }
            (Step::Ports, KeyCode::Char(c))
                if (c.is_ascii_digit() || c == ':') && f.ports.len() < MAX_SPEC =>
            {
                f.ports.push(c);
            }
            (Step::Route, KeyCode::Enter) => return self.start(project),
            (
                Step::Route,
                KeyCode::Up
                | KeyCode::Down
                | KeyCode::Tab
                | KeyCode::BackTab
                | KeyCode::Char('i' | 'j' | 'k' | ' '),
            ) => f.iap = !f.iap,
            _ => {}
        }
        Cmd::None
    }

    fn start(&mut self, project: Option<&str>) -> Cmd {
        let (Some(f), Some(project)) = (self.form.as_mut(), project) else {
            return Cmd::None;
        };
        let Ok((local, remote)) = tunnel::parse_ports(&f.ports) else {
            return Cmd::None; // the inline error already says why
        };
        f.busy = true;
        f.err = None;
        self.starting.push((f.vm.name.clone(), local, remote));
        Cmd::Tunnel(Forward {
            project: project.into(),
            vm: f.vm.clone(),
            local,
            remote,
            iap: f.iap,
        })
    }

    fn key_card(&mut self, k: KeyEvent) -> Cmd {
        let (sel, last) = (self.selected(), self.registry.len().saturating_sub(1));
        match k.code {
            KeyCode::Esc => self.card = None,
            KeyCode::Up | KeyCode::Char('k') => self.card = Some(sel.saturating_sub(1)),
            KeyCode::Down | KeyCode::Char('j') => self.card = Some((sel + 1).min(last)),
            KeyCode::Char('x') if !self.registry.is_empty() => {
                let (t, _) = self.registry.remove(sel);
                self.card = Some(self.selected());
                return Cmd::StopTunnel(t.local);
            }
            _ => {}
        }
        Cmd::None
    }

    /// A start finished. The popup reacts only if it is still waiting on that very port:
    /// one the user closed (Esc) or reopened for another forward ignores it.
    fn waiting(&mut self, local: u16) -> Option<&mut Form> {
        self.starting.retain(|s| s.1 != local);
        self.form
            .as_mut()
            .filter(|f| f.busy && f.local() == Some(local))
    }

    /// A tunnel came up: it joins the snapshot (replacing the poll's own copy) and the popup closes.
    pub fn up(&mut self, t: &Tunnel) {
        if self.waiting(t.local).is_some() {
            self.form = None;
        }
        self.registry.retain(|(r, _)| r.local != t.local);
        self.registry.push((t.clone(), true));
    }

    /// A start failed: the popup keeps the error.
    pub fn fail(&mut self, local: u16, b: Banner) {
        if let Some(f) = self.waiting(local) {
            f.busy = false;
            f.err = Some(b);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tui::app::tests::{tun, vm};
    use crossterm::event::KeyModifiers;

    fn key(t: &mut Tunnels, code: KeyCode) -> Cmd {
        t.key(KeyEvent::new(code, KeyModifiers::NONE), Some("p1"))
    }

    fn typ(t: &mut Tunnels, s: &str) {
        s.chars().for_each(|c| {
            key(t, KeyCode::Char(c));
        });
    }

    fn open() -> Tunnels {
        Tunnels {
            form: Some(Form::new(vm("api-prod", "z", None), false)),
            ..Default::default()
        }
    }

    fn form(t: &Tunnels) -> &Form {
        t.form.as_ref().unwrap()
    }

    /// Wizard through to a started forward on `ports`.
    fn started(ports: &str) -> Tunnels {
        let mut t = open();
        typ(&mut t, ports);
        key(&mut t, KeyCode::Enter);
        assert!(matches!(key(&mut t, KeyCode::Enter), Cmd::Tunnel(_)));
        t
    }

    #[test]
    fn wizard_walks_ports_then_route() {
        let mut t = open();
        typ(&mut t, "ab"); // letters ignored
        assert_eq!(key(&mut t, KeyCode::Enter), Cmd::None); // empty: stays
        assert_eq!(form(&t).step, Step::Ports);
        typ(&mut t, "0");
        key(&mut t, KeyCode::Enter); // invalid: stays
        assert_eq!(form(&t).step, Step::Ports);
        key(&mut t, KeyCode::Backspace);
        typ(&mut t, "5433:5432");
        key(&mut t, KeyCode::Enter);
        assert_eq!(form(&t).step, Step::Route);
        assert!(!form(&t).iap);
        key(&mut t, KeyCode::Char(' '));
        key(&mut t, KeyCode::Tab);
        key(&mut t, KeyCode::Down);
        assert!(form(&t).iap); // three flips
        match key(&mut t, KeyCode::Enter) {
            Cmd::Tunnel(f) => assert_eq!(
                (f.project.as_str(), f.local, f.remote, f.iap),
                ("p1", 5433, 5432, true)
            ),
            c => panic!("{c:?}"),
        }
        assert!(form(&t).busy && t.starting.len() == 1);
    }

    #[test]
    fn ports_input_is_capped() {
        let mut t = open();
        typ(&mut t, "123456789012345");
        assert_eq!(form(&t).ports.len(), MAX_SPEC);
    }

    #[test]
    fn esc_steps_back_then_closes() {
        let mut t = open();
        typ(&mut t, "5432");
        key(&mut t, KeyCode::Enter);
        key(&mut t, KeyCode::Esc);
        assert_eq!(
            (form(&t).step, form(&t).ports.as_str()),
            (Step::Ports, "5432")
        );
        key(&mut t, KeyCode::Esc);
        assert!(t.form.is_none());
    }

    #[test]
    fn busy_ignores_everything_but_esc() {
        let mut t = started("5432");
        typ(&mut t, "9");
        assert_eq!(form(&t).ports, "5432");
        assert_eq!(key(&mut t, KeyCode::Enter), Cmd::None);
        assert_eq!(t.starting.len(), 1);
        key(&mut t, KeyCode::Esc);
        assert!(t.form.is_none());
    }

    #[test]
    fn no_project_no_start() {
        let mut t = open();
        typ(&mut t, "5432");
        key(&mut t, KeyCode::Enter);
        let c = t.key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE), None);
        assert_eq!(c, Cmd::None);
        assert!(!form(&t).busy && t.starting.is_empty());
    }

    #[test]
    fn failure_keeps_popup_on_route_and_retry_works() {
        let mut t = started("5432");
        t.fail(5432, Banner::new("in use", "pick another"));
        let f = form(&t);
        assert!(!f.busy && f.err.is_some() && f.step == Step::Route && t.starting.is_empty());
        assert!(matches!(key(&mut t, KeyCode::Enter), Cmd::Tunnel(_)));
        assert!(form(&t).err.is_none());
        t.up(&tun("api-prod", 5432));
        assert!(t.form.is_none() && t.starting.is_empty());
        assert_eq!(t.registry.len(), 1);
    }

    #[test]
    fn results_for_other_ports_or_closed_popup_are_ignored() {
        let mut t = started("5432");
        t.fail(9999, Banner::new("x", "y")); // another start's failure
        assert!(form(&t).busy);
        t.up(&tun("web-1", 9999)); // another start's success
        assert!(form(&t).busy && t.registry.len() == 1);

        key(&mut t, KeyCode::Esc); // closed: a late failure leaves no trace
        t.fail(5432, Banner::new("late", "x"));
        assert!(t.form.is_none() && t.starting.is_empty());
    }

    #[test]
    fn up_replaces_the_polled_copy() {
        let mut t = Tunnels {
            registry: vec![(tun("api-prod", 5432), true)],
            ..Default::default()
        };
        t.up(&tun("api-prod", 5432));
        assert_eq!(t.registry.len(), 1);
    }

    #[test]
    fn card_moves_clamps_and_stops() {
        let mut t = Tunnels {
            registry: vec![(tun("api-prod", 5432), true), (tun("web-1", 8080), false)],
            card: Some(0),
            ..Default::default()
        };
        key(&mut t, KeyCode::Down);
        key(&mut t, KeyCode::Down); // clamps at the last row
        assert_eq!(t.card, Some(1));
        key(&mut t, KeyCode::Char('k'));
        assert_eq!(t.card, Some(0));
        assert_eq!(key(&mut t, KeyCode::Char('x')), Cmd::StopTunnel(5432));
        assert_eq!((t.registry.len(), t.card), (1, Some(0)));
        assert_eq!(key(&mut t, KeyCode::Char('x')), Cmd::StopTunnel(8080));
        assert_eq!(key(&mut t, KeyCode::Char('x')), Cmd::None); // nothing left
        key(&mut t, KeyCode::Down); // empty list: no underflow
        assert_eq!(t.selected(), 0);
        key(&mut t, KeyCode::Esc);
        assert!(!t.is_open());
    }

    #[test]
    fn card_selection_survives_a_shrinking_snapshot() {
        let mut t = Tunnels {
            registry: vec![(tun("a", 1), true), (tun("b", 2), true)],
            card: Some(1),
            ..Default::default()
        };
        t.registry.truncate(1); // the poll found one tunnel gone
        assert_eq!(t.selected(), 0);
        assert_eq!(key(&mut t, KeyCode::Char('x')), Cmd::StopTunnel(1));
    }
}
