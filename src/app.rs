//! State, the run queue, and what each key does.

use std::collections::VecDeque;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use ratatui::layout::Rect;

use crate::facts::{self, Fact, SECS, Val};
use crate::run::{self, Key, Outcome};

const MAX_RUNNING: usize = 4;
const BEAT: Duration = Duration::from_secs(1);

pub enum Kind {
    Ok(Val),
    /// The tool could not give an answer (not installed, no permission, timed out).
    Unknown(String),
    Failed(String),
}

pub struct Done {
    pub kind: Kind,
    pub rc: Option<i32>,
    pub out: String,
    pub err: String,
    pub ms: u64,
    pub at: String,
    pub ended: Instant,
}

#[derive(PartialEq)]
pub enum Phase {
    Idle,
    NotTested,
    Queued,
    Running(Instant),
}

pub struct Run {
    pub phase: Phase,
    pub last: Option<Done>,
}

/// The one thing the keys act on. Card indexes count within the current section.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Focus {
    Sidebar,
    Card(usize),
    /// The card with its tools shown below its row.
    Open(usize),
}

/// Screen positions from the last draw, for the mouse.
#[derive(Default)]
pub struct Hits {
    pub sections: Vec<(Rect, usize)>,
    pub facts_area: Rect,
    pub cards: Vec<(Rect, usize)>,
}

pub struct App {
    pub facts: Vec<Fact>,
    pub runs: Vec<Vec<Run>>,
    queue: VecDeque<Key>,
    running: usize,
    tx: Sender<(Key, Outcome)>,
    rx: Receiver<(Key, Outcome)>,
    pub sec: usize,
    pub focus: Focus,
    pub scroll: usize,
    /// Set when focus moves, so the next draw scrolls the focused card into view.
    pub follow: bool,
    /// From the last draw: cards per row, whether sections are tabs on top,
    /// how far the facts can scroll, and how tall the facts view is.
    pub cols: usize,
    pub narrow: bool,
    pub max_scroll: usize,
    pub view_h: usize,
    pub quit: bool,
    pub hits: Hits,
    /// This machine's short name, for the header.
    pub host: String,
}

impl App {
    pub fn new() -> Self {
        let facts = facts::all();
        let runs = facts
            .iter()
            .map(|f| f.tools.iter().map(|t| Run { phase: if t.probe { Phase::NotTested } else { Phase::Idle }, last: None }).collect())
            .collect();
        let (tx, rx) = mpsc::channel();
        let mut app = App {
            facts,
            runs,
            queue: VecDeque::new(),
            running: 0,
            tx,
            rx,
            sec: 0,
            focus: Focus::Sidebar,
            scroll: 0,
            follow: false,
            cols: 3,
            narrow: false,
            max_scroll: 0,
            view_h: 20,
            quit: false,
            hits: Hits::default(),
            host: String::new(),
        };
        for fi in 0..app.facts.len() {
            for ti in 0..app.facts[fi].tools.len() {
                if !app.facts[fi].tools[ti].probe {
                    app.enqueue((fi, ti));
                }
            }
        }
        app
    }

    // ------------------------------------------------------------ engine

    fn enqueue(&mut self, k: Key) {
        let r = &mut self.runs[k.0][k.1];
        if matches!(r.phase, Phase::Queued | Phase::Running(_)) {
            return;
        }
        r.phase = Phase::Queued;
        self.queue.push_back(k);
    }

    fn start(&mut self, k: Key) {
        let tool = &self.facts[k.0].tools[k.1];
        self.runs[k.0][k.1].phase = Phase::Running(Instant::now());
        self.running += 1;
        run::spawn(k, tool.cmd, Duration::from_secs(tool.timeout_s), self.tx.clone());
    }

    /// Collect finished runs, start queued ones, and keep heartbeats going.
    pub fn tick(&mut self) {
        while let Ok((k, o)) = self.rx.try_recv() {
            self.running = self.running.saturating_sub(1);
            self.finish(k, o);
        }
        for fi in 0..self.facts.len() {
            if self.facts[fi].sec != self.sec {
                continue;
            }
            for ti in 0..self.facts[fi].tools.len() {
                let r = &self.runs[fi][ti];
                let due = r.phase == Phase::Idle && r.last.as_ref().is_some_and(|d| d.ended.elapsed() >= BEAT);
                if self.facts[fi].tools[ti].hb && due {
                    self.start((fi, ti));
                }
            }
        }
        while self.running < MAX_RUNNING {
            let Some(k) = self.queue.pop_front() else { break };
            self.start(k);
        }
    }

    pub fn busy(&self) -> bool {
        self.running > 0 || !self.queue.is_empty()
    }

    fn finish(&mut self, k: Key, o: Outcome) {
        let tool = &self.facts[k.0].tools[k.1];
        let kind = if o.timed_out {
            Kind::Unknown(format!("timed out after {} s", tool.timeout_s))
        } else {
            match o.rc {
                Some(0) => match (tool.parse)(&o.out) {
                    Some(v) => Kind::Ok(v),
                    None if o.out.trim().is_empty() => Kind::Unknown("no output".into()),
                    None => Kind::Unknown("could not read the output".into()),
                },
                Some(1 | 127) if tool.none.is_some() && o.out.trim().is_empty() && o.err.trim().is_empty() => {
                    let (v, why) = tool.none.unwrap_or_default();
                    Kind::Ok(Val { text: v.into(), warn: Some(why.into()), meter: None })
                }
                Some(127) => Kind::Unknown(not_installed(&o.err)),
                _ if o.err.contains("booted with systemd") => Kind::Unknown("systemd is not running here".into()),
                _ if docker_down(&o.err) => Kind::Unknown("the Docker engine is not running".into()),
                Some(126) => Kind::Unknown("not allowed to run".into()),
                _ if denied(&o.err) => Kind::Unknown("needs admin or permission".into()),
                _ if o.err.contains("unknown oid") => Kind::Unknown("not available on this machine".into()),
                rc => {
                    let why = facts::first(&o.err).or_else(|| facts::last(&o.out)).map(str::to_string);
                    Kind::Failed(why.unwrap_or_else(|| match rc {
                        Some(n) => format!("exit {n}"),
                        None => "stopped by a signal".into(),
                    }))
                }
            }
        };
        let r = &mut self.runs[k.0][k.1];
        r.phase = Phase::Idle;
        r.last = Some(Done {
            kind,
            rc: o.rc,
            out: o.out,
            err: o.err,
            ms: o.ms,
            at: chrono::Local::now().format("%H:%M:%S").to_string(),
            ended: Instant::now(),
        });
    }

    /// Queue every network test that sends packets.
    pub fn run_probes(&mut self) {
        for fi in 0..self.facts.len() {
            for ti in 0..self.facts[fi].tools.len() {
                if self.facts[fi].tools[ti].probe {
                    self.enqueue((fi, ti));
                }
            }
        }
    }

    fn rerun_section(&mut self) {
        for fi in self.facts_in(self.sec) {
            for ti in 0..self.facts[fi].tools.len() {
                if !self.facts[fi].tools[ti].probe {
                    self.enqueue((fi, ti));
                }
            }
        }
    }

    fn rerun_fact(&mut self, fi: usize) {
        for ti in 0..self.facts[fi].tools.len() {
            self.enqueue((fi, ti));
        }
    }

    // ------------------------------------------------------------ navigation

    pub fn facts_in(&self, sec: usize) -> Vec<usize> {
        (0..self.facts.len()).filter(|&i| self.facts[i].sec == sec).collect()
    }

    /// The card that has focus, open or not.
    pub fn card(&self) -> Option<usize> {
        match self.focus {
            Focus::Card(i) | Focus::Open(i) => Some(i),
            Focus::Sidebar => None,
        }
    }

    fn card_fact(&self) -> Option<usize> {
        self.card().and_then(|i| self.facts_in(self.sec).get(i).copied())
    }

    fn set_focus(&mut self, f: Focus) {
        if f != self.focus {
            self.focus = f;
            self.follow = true;
        }
    }

    fn set_sec(&mut self, s: usize) {
        if s != self.sec {
            self.sec = s;
            self.scroll = 0;
        }
        if matches!(self.focus, Focus::Open(_)) {
            self.set_focus(Focus::Sidebar);
        }
    }

    fn scroll_by(&mut self, d: isize) {
        self.scroll = (self.scroll as isize + d).clamp(0, self.max_scroll as isize) as usize;
    }

    /// ← and →: walk the cards in reading order; past either end, back to the sections.
    fn walk(&mut self, d: isize) {
        let n = self.facts_in(self.sec).len() as isize;
        if n == 0 {
            return;
        }
        let open = matches!(self.focus, Focus::Open(_));
        match self.card() {
            None => self.set_focus(Focus::Card(if d > 0 { 0 } else { n as usize - 1 })),
            Some(i) => {
                let j = i as isize + d;
                if j < 0 || j >= n {
                    self.set_focus(Focus::Sidebar);
                } else if open {
                    self.set_focus(Focus::Open(j as usize));
                } else {
                    self.set_focus(Focus::Card(j as usize));
                }
            }
        }
    }

    /// ↑ and ↓ on a card: the same column in the row above or below.
    fn grid_row(&mut self, d: isize) {
        let Some(i) = self.card() else { return };
        let n = self.facts_in(self.sec).len();
        let cols = self.cols.max(1);
        let row = i / cols;
        if d < 0 {
            if row == 0 {
                if self.narrow {
                    self.set_focus(Focus::Sidebar);
                }
                return;
            }
            self.set_focus(Focus::Card(i - cols));
        } else {
            let last_row = (n - 1) / cols;
            if row == last_row {
                return;
            }
            self.set_focus(Focus::Card((i + cols).min(n - 1)));
        }
    }

    pub fn key(&mut self, k: KeyEvent) {
        if k.kind != KeyEventKind::Press {
            return;
        }
        if k.modifiers.contains(KeyModifiers::CONTROL) {
            if k.code == KeyCode::Char('c') {
                self.quit = true;
            }
            return;
        }
        let n = self.facts_in(self.sec).len();
        let last_sec = SECS.len() - 1;
        match (self.focus, k.code) {
            (_, KeyCode::Char('q')) => self.quit = true,

            // Sections. Wide: ↑↓ pick a section. Narrow: the tabs are a row, so ←→ do.
            (Focus::Sidebar, KeyCode::Up | KeyCode::Char('k')) if !self.narrow => self.set_sec(self.sec.saturating_sub(1)),
            (Focus::Sidebar, KeyCode::Down | KeyCode::Char('j')) if !self.narrow => self.set_sec((self.sec + 1).min(last_sec)),
            (Focus::Sidebar, KeyCode::Left | KeyCode::Char('h')) if self.narrow => self.set_sec(self.sec.saturating_sub(1)),
            (Focus::Sidebar, KeyCode::Right | KeyCode::Char('l')) if self.narrow => self.set_sec((self.sec + 1).min(last_sec)),
            (Focus::Sidebar, KeyCode::Down | KeyCode::Char('j') | KeyCode::Enter) if n > 0 => self.set_focus(Focus::Card(0)),
            (Focus::Sidebar, KeyCode::Right | KeyCode::Char('l')) => self.walk(1),
            (Focus::Sidebar, KeyCode::Left | KeyCode::Char('h')) => self.walk(-1),
            (Focus::Sidebar, KeyCode::Char('r')) => self.rerun_section(),

            // Cards.
            (Focus::Card(_) | Focus::Open(_), KeyCode::Right | KeyCode::Char('l')) => self.walk(1),
            (Focus::Card(_) | Focus::Open(_), KeyCode::Left | KeyCode::Char('h')) => self.walk(-1),
            (Focus::Card(_), KeyCode::Up | KeyCode::Char('k')) => self.grid_row(-1),
            (Focus::Card(_), KeyCode::Down | KeyCode::Char('j')) => self.grid_row(1),
            (Focus::Card(i), KeyCode::Enter) => self.set_focus(Focus::Open(i)),
            (Focus::Card(_), KeyCode::Esc) => self.set_focus(Focus::Sidebar),

            // An open card: ↑↓ scroll its tools, Enter or Esc close it.
            (Focus::Open(_), KeyCode::Up | KeyCode::Char('k')) => self.scroll_by(-1),
            (Focus::Open(_), KeyCode::Down | KeyCode::Char('j')) => self.scroll_by(1),
            (Focus::Open(_), KeyCode::PageUp) => self.scroll_by(-(self.view_h as isize - 2).max(1)),
            (Focus::Open(_), KeyCode::PageDown | KeyCode::Char(' ')) => self.scroll_by((self.view_h as isize - 2).max(1)),
            (Focus::Open(i), KeyCode::Enter | KeyCode::Esc) => self.set_focus(Focus::Card(i)),

            (Focus::Card(_) | Focus::Open(_), KeyCode::Char('r')) => {
                if let Some(fi) = self.card_fact() {
                    self.rerun_fact(fi);
                }
            }
            _ => {}
        }
    }

    pub fn mouse(&mut self, m: MouseEvent) {
        let (x, y) = (m.column, m.row);
        let inside = |r: Rect| x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height;
        let section = self.hits.sections.iter().find(|(r, _)| inside(*r)).map(|(_, i)| *i);
        let in_facts = inside(self.hits.facts_area);
        let card = self.hits.cards.iter().find(|(r, _)| inside(*r)).map(|(_, j)| *j);
        let open = matches!(self.focus, Focus::Open(_));
        match m.kind {
            MouseEventKind::Moved if !open => {
                if section.is_some() {
                    self.set_focus(Focus::Sidebar);
                } else if let Some(j) = card {
                    self.set_focus(Focus::Card(j));
                }
            }
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some(s) = section {
                    self.set_sec(s);
                    self.set_focus(Focus::Sidebar);
                } else if let Some(j) = card {
                    let f = if self.focus == Focus::Open(j) { Focus::Card(j) } else { Focus::Open(j) };
                    self.set_focus(f);
                }
            }
            MouseEventKind::ScrollDown if in_facts => self.scroll_by(3),
            MouseEventKind::ScrollUp if in_facts => self.scroll_by(-3),
            _ => {}
        }
    }
}

fn docker_down(err: &str) -> bool {
    let e = err.to_ascii_lowercase();
    e.contains("cannot connect to the docker daemon") || (e.contains("docker") && e.contains("daemon is running"))
}

fn denied(err: &str) -> bool {
    let e = err.to_ascii_lowercase();
    e.contains("permission denied") || e.contains("operation not permitted") || e.contains("must be run as root")
}

/// "sh: 1: mpstat: not found" → "mpstat not installed".
fn not_installed(err: &str) -> String {
    for line in err.lines() {
        if line.contains("not found") {
            let parts: Vec<&str> = line.split(':').map(str::trim).collect();
            if let Some(i) = parts.iter().position(|p| p.contains("not found"))
                && i > 0
                && !parts[i - 1].is_empty()
            {
                return format!("{} not installed", parts[i - 1]);
            }
        }
    }
    "not installed".into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::crossterm::event::KeyEvent;

    fn press(app: &mut App, keys: &[KeyCode]) {
        for k in keys {
            app.key(KeyEvent::from(*k));
        }
    }

    fn app(cols: usize, narrow: bool) -> App {
        let mut a = App::new();
        a.cols = cols;
        a.narrow = narrow;
        a
    }

    use KeyCode::{Down, Enter, Esc, Left, Right, Up};

    #[test]
    fn right_walks_the_cards_and_returns_to_the_sections() {
        let mut a = app(3, false);
        assert_eq!(a.facts_in(0).len(), 4);
        press(&mut a, &[Right]);
        assert_eq!(a.focus, Focus::Card(0));
        press(&mut a, &[Right, Right, Right]);
        assert_eq!(a.focus, Focus::Card(3));
        press(&mut a, &[Right]);
        assert_eq!(a.focus, Focus::Sidebar);
    }

    #[test]
    fn left_is_a_ring_too() {
        let mut a = app(3, false);
        press(&mut a, &[Left]);
        assert_eq!(a.focus, Focus::Card(3));
        press(&mut a, &[Left, Left, Left]);
        assert_eq!(a.focus, Focus::Card(0));
        press(&mut a, &[Left]);
        assert_eq!(a.focus, Focus::Sidebar);
    }

    #[test]
    fn up_down_move_by_grid_row() {
        let mut a = app(3, false);
        press(&mut a, &[Right, Right, Down]);
        assert_eq!(a.focus, Focus::Card(3), "OS has no card below, so the last card");
        press(&mut a, &[Up]);
        assert_eq!(a.focus, Focus::Card(0));
        press(&mut a, &[Up]);
        assert_eq!(a.focus, Focus::Card(0), "no-op at the top edge");
    }

    #[test]
    fn the_panel_follows_and_esc_steps_out() {
        let mut a = app(3, false);
        press(&mut a, &[Right, Enter]);
        assert_eq!(a.focus, Focus::Open(0));
        press(&mut a, &[Right]);
        assert_eq!(a.focus, Focus::Open(1));
        press(&mut a, &[Esc]);
        assert_eq!(a.focus, Focus::Card(1));
        press(&mut a, &[Esc]);
        assert_eq!(a.focus, Focus::Sidebar);
        press(&mut a, &[Esc]);
        assert_eq!(a.focus, Focus::Sidebar);
    }

    #[test]
    fn walking_past_the_end_closes_the_panel() {
        let mut a = app(3, false);
        press(&mut a, &[Right, Enter, Right, Right, Right, Right]);
        assert_eq!(a.focus, Focus::Sidebar);
    }

    #[test]
    fn nothing_is_remembered_across_sections() {
        let mut a = app(3, false);
        press(&mut a, &[Down, Right, Right, Esc, Up, Right]);
        assert_eq!(a.sec, 0);
        assert_eq!(a.focus, Focus::Card(0));
    }

    #[test]
    fn open_panel_scrolls_by_hand() {
        let mut a = app(3, false);
        press(&mut a, &[Right, Enter]);
        a.max_scroll = 10;
        press(&mut a, &[Down, Down, Down, Down, Down]);
        assert_eq!(a.scroll, 5);
        assert_eq!(a.focus, Focus::Open(0));
        press(&mut a, &[Enter]);
        assert_eq!(a.focus, Focus::Card(0));
    }

    #[test]
    fn narrow_tabs() {
        let mut a = app(1, true);
        press(&mut a, &[Right]);
        assert_eq!((a.sec, a.focus), (1, Focus::Sidebar));
        press(&mut a, &[Down]);
        assert_eq!(a.focus, Focus::Card(0));
        press(&mut a, &[Up]);
        assert_eq!(a.focus, Focus::Sidebar);
    }
}
