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

/// Where the arrow keys act: 0 is the section list, 1 is the facts.
#[derive(Clone, Copy, PartialEq)]
pub enum Zone {
    Sections,
    Facts,
}

/// Screen positions from the last draw, for the mouse.
#[derive(Default)]
pub struct Hits {
    pub sections: Vec<(Rect, usize)>,
    pub facts_area: Rect,
    pub rows: Vec<(u16, usize)>,
}

pub struct App {
    pub facts: Vec<Fact>,
    pub runs: Vec<Vec<Run>>,
    queue: VecDeque<Key>,
    running: usize,
    tx: Sender<(Key, Outcome)>,
    rx: Receiver<(Key, Outcome)>,
    pub sec: usize,
    pub zone: Zone,
    pub sel: [usize; SECS.len()],
    pub open: Vec<bool>,
    pub scroll: usize,
    pub quit: bool,
    pub hits: Hits,
}

impl App {
    pub fn new() -> Self {
        let facts = facts::all();
        let runs = facts
            .iter()
            .map(|f| f.tools.iter().map(|t| Run { phase: if t.probe { Phase::NotTested } else { Phase::Idle }, last: None }).collect())
            .collect();
        let (tx, rx) = mpsc::channel();
        let open = vec![false; facts.len()];
        let mut app = App {
            facts,
            runs,
            queue: VecDeque::new(),
            running: 0,
            tx,
            rx,
            sec: 0,
            zone: Zone::Sections,
            sel: [0; SECS.len()],
            open,
            scroll: 0,
            quit: false,
            hits: Hits::default(),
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
                    Kind::Ok(Val { text: v.into(), warn: Some(why.into()) })
                }
                Some(127) => Kind::Unknown(not_installed(&o.err)),
                _ if o.err.contains("booted with systemd") => Kind::Unknown("systemd is not running here".into()),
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

    pub fn sel_idx(&self) -> usize {
        let n = self.facts_in(self.sec).len();
        self.sel[self.sec].min(n.saturating_sub(1))
    }

    fn sel_fact(&self) -> Option<usize> {
        self.facts_in(self.sec).get(self.sel_idx()).copied()
    }

    fn set_sec(&mut self, s: usize) {
        if s != self.sec {
            self.sec = s;
            self.scroll = 0;
        }
    }

    fn up_down(&mut self, d: isize) {
        match self.zone {
            Zone::Sections => {
                let s = (self.sec as isize + d).clamp(0, SECS.len() as isize - 1) as usize;
                self.set_sec(s);
            }
            Zone::Facts => {
                let n = self.facts_in(self.sec).len() as isize;
                self.sel[self.sec] = (self.sel_idx() as isize + d).clamp(0, (n - 1).max(0)) as usize;
            }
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
        match k.code {
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Up | KeyCode::Char('k') => self.up_down(-1),
            KeyCode::Down | KeyCode::Char('j') => self.up_down(1),
            KeyCode::Right | KeyCode::Char('l') => match self.zone {
                Zone::Sections => self.zone = Zone::Facts,
                Zone::Facts => {
                    if let Some(fi) = self.sel_fact() {
                        self.open[fi] = true;
                    }
                }
            },
            KeyCode::Enter => match self.zone {
                Zone::Sections => self.zone = Zone::Facts,
                Zone::Facts => {
                    if let Some(fi) = self.sel_fact() {
                        self.open[fi] = !self.open[fi];
                    }
                }
            },
            KeyCode::Left | KeyCode::Char('h') | KeyCode::Esc => {
                if self.zone == Zone::Facts {
                    match self.sel_fact() {
                        Some(fi) if self.open[fi] => self.open[fi] = false,
                        _ => self.zone = Zone::Sections,
                    }
                }
            }
            KeyCode::Char('r') => match self.zone {
                Zone::Sections => self.rerun_section(),
                Zone::Facts => {
                    if let Some(fi) = self.sel_fact() {
                        self.rerun_fact(fi);
                    }
                }
            },
            _ => {}
        }
    }

    pub fn mouse(&mut self, m: MouseEvent) {
        let (x, y) = (m.column, m.row);
        let inside = |r: Rect| x >= r.x && x < r.x + r.width && y >= r.y && y < r.y + r.height;
        let section = self.hits.sections.iter().find(|(r, _)| inside(*r)).map(|(_, i)| *i);
        let in_facts = inside(self.hits.facts_area);
        let row = if in_facts { self.hits.rows.iter().find(|(ry, _)| *ry == y).map(|(_, j)| *j) } else { None };
        match m.kind {
            MouseEventKind::Moved => {
                if section.is_some() {
                    self.zone = Zone::Sections;
                } else if in_facts {
                    self.zone = Zone::Facts;
                }
            }
            MouseEventKind::Down(MouseButton::Left) => {
                if let Some(s) = section {
                    self.set_sec(s);
                    self.zone = Zone::Sections;
                } else if let Some(j) = row {
                    if self.zone == Zone::Facts && self.sel_idx() == j {
                        if let Some(fi) = self.sel_fact() {
                            self.open[fi] = !self.open[fi];
                        }
                    } else {
                        self.sel[self.sec] = j;
                        self.zone = Zone::Facts;
                    }
                }
            }
            MouseEventKind::ScrollDown => self.up_down(1),
            MouseEventKind::ScrollUp => self.up_down(-1),
            _ => {}
        }
    }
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
