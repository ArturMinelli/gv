//! The cloud setup screen's state: which clouds gv connects to and which one is in use. Pure: no I/O
//! beyond [`Setup::detect`], which only looks at `PATH` and the saved choice (it never starts a cloud CLI).
use super::app::Cmd;
use crate::backend::provider::{all, current, enabled};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

pub struct Row {
    pub id: &'static str,
    pub cloud: &'static str,
    pub cli: &'static str,
    pub url: &'static str,
    pub found: bool,
    pub on: bool,
}

pub struct Setup {
    pub rows: Vec<Row>,
    pub cur: usize,
    /// index of the cloud in use (meaningful only while that row is `on`)
    pub active: usize,
    /// first run: esc quits instead of closing
    pub first: bool,
    pub note: Option<&'static str>,
}

impl Setup {
    /// Rows for every registered cloud. First run ticks whatever is installed; later runs show the saved set.
    pub fn detect(first: bool) -> Setup {
        let en: Vec<_> = enabled().iter().map(|p| p.id()).collect();
        let rows = all()
            .iter()
            .map(|p| {
                let l = p.labels();
                let found = p.installed();
                Row {
                    id: p.id(),
                    cloud: l.cloud,
                    cli: l.cli,
                    url: l.install_url,
                    found,
                    on: found && (first || en.contains(&p.id())),
                }
            })
            .collect();
        Setup::new(rows, current().id(), first)
    }

    pub fn new(rows: Vec<Row>, want: &str, first: bool) -> Setup {
        let active = rows
            .iter()
            .position(|r| r.on && r.id == want)
            .or_else(|| rows.iter().position(|r| r.on))
            .unwrap_or(0);
        Setup {
            cur: active,
            active,
            rows,
            first,
            note: None,
        }
    }

    /// True when at least one cloud CLI is installed.
    pub fn any_found(&self) -> bool {
        self.rows.iter().any(|r| r.found)
    }

    fn mv(&mut self, d: isize) {
        self.cur = (self.cur as isize + d).clamp(0, self.rows.len() as isize - 1) as usize;
    }

    fn toggle(&mut self) {
        let r = &self.rows[self.cur];
        if !r.found {
            self.note = Some("install it first");
        } else if r.on && self.rows.iter().filter(|r| r.on).count() == 1 {
            self.note = Some("keep at least one cloud");
        } else {
            let on = !r.on;
            self.rows[self.cur].on = on;
            if !on && self.active == self.cur {
                self.active = self.rows.iter().position(|r| r.on).unwrap_or(0);
            } else if on && !self.rows[self.active].on {
                self.active = self.cur;
            }
        }
    }

    /// Esc is handled by `App::key`; everything else lands here.
    pub fn key(&mut self, k: KeyEvent) -> Cmd {
        self.note = None;
        let ctrl = k.modifiers.contains(KeyModifiers::CONTROL);
        match k.code {
            KeyCode::Up => self.mv(-1),
            KeyCode::Down => self.mv(1),
            KeyCode::Char('k') if ctrl => self.mv(-1),
            KeyCode::Char('j') if ctrl => self.mv(1),
            KeyCode::Char(' ') => self.toggle(),
            KeyCode::Enter if !self.rows[self.cur].found => {
                if self.any_found() {
                    self.note = Some("install it first");
                }
            }
            KeyCode::Enter => {
                // an unticked row must stay off: confirm the current set instead of re-ticking it
                if self.rows[self.cur].on {
                    self.active = self.cur;
                }
                let on = self.rows.iter().filter(|r| r.on);
                return Cmd::Apply(
                    on.map(|r| r.id.to_string()).collect(),
                    self.rows[self.active].id.to_string(),
                );
            }
            _ => {}
        }
        Cmd::None
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn row(id: &'static str, found: bool, on: bool) -> Row {
        let (cloud, cli, url) = match id {
            "gcp" => (
                "Google Cloud",
                "gcloud",
                "https://cloud.google.com/sdk/docs/install",
            ),
            _ => (
                "Amazon Web Services",
                "aws",
                "https://docs.aws.amazon.com/cli/latest/userguide/getting-started-install.html",
            ),
        };
        Row {
            id,
            cloud,
            cli,
            url,
            found,
            on,
        }
    }

    pub fn both(first: bool) -> Setup {
        Setup::new(
            vec![row("gcp", true, true), row("aws", true, false)],
            "gcp",
            first,
        )
    }

    fn press(s: &mut Setup, c: KeyCode) -> Cmd {
        s.key(KeyEvent::new(c, KeyModifiers::NONE))
    }

    #[test]
    fn toggle_and_apply() {
        let mut s = both(false);
        press(&mut s, KeyCode::Down);
        press(&mut s, KeyCode::Char(' ')); // include aws; gcp stays in use
        assert!(s.rows[1].on && s.active == 0);
        assert_eq!(
            press(&mut s, KeyCode::Enter),
            Cmd::Apply(vec!["gcp".into(), "aws".into()], "aws".into())
        );
    }

    #[test]
    fn enter_on_an_unticked_row_keeps_it_off() {
        let mut s = both(false);
        s.rows[1].on = true;
        press(&mut s, KeyCode::Char(' ')); // untick gcp, cursor stays on it
        assert_eq!(
            press(&mut s, KeyCode::Enter),
            Cmd::Apply(vec!["aws".into()], "aws".into())
        );
    }

    #[test]
    fn unticking_active_moves_it_and_last_one_stays() {
        let mut s = both(false);
        s.rows[1].on = true;
        press(&mut s, KeyCode::Char(' ')); // untick gcp (active)
        assert!(!s.rows[0].on && s.active == 1);
        press(&mut s, KeyCode::Up);
        press(&mut s, KeyCode::Char(' ')); // re-ticking is fine
        press(&mut s, KeyCode::Down);
        press(&mut s, KeyCode::Char(' '));
        press(&mut s, KeyCode::Up);
        press(&mut s, KeyCode::Char(' ')); // last one: refused
        assert!(s.rows.iter().filter(|r| r.on).count() == 1);
        assert_eq!(s.note, Some("keep at least one cloud"));
    }

    #[test]
    fn missing_cli_cannot_be_ticked_or_used() {
        let mut s = Setup::new(
            vec![row("gcp", true, true), row("aws", false, false)],
            "gcp",
            true,
        );
        press(&mut s, KeyCode::Down);
        press(&mut s, KeyCode::Char(' '));
        assert!(!s.rows[1].on && s.note == Some("install it first"));
        assert_eq!(press(&mut s, KeyCode::Enter), Cmd::None);
        let mut none = Setup::new(
            vec![row("gcp", false, false), row("aws", false, false)],
            "gcp",
            true,
        );
        assert_eq!(press(&mut none, KeyCode::Enter), Cmd::None);
        assert!(!none.any_found());
    }
}
