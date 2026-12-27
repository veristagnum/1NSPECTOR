//! Drawing. A dark frame (header, sections, keys) around a lighter sheet of cards.
//! Opening a card joins it to a panel that shows each raw command and its output.

use std::sync::OnceLock;
use std::time::Instant;

use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::app::{App, Focus, Kind, Phase};
use crate::facts::SECS;

// ---------------------------------------------------------------- colours

/// One colour, chosen twice: its xterm-256 index (Terminal.app, most ssh
/// sessions) and its 24-bit value. The 256 palette has no tinted dark greys,
/// so the pairs are picked by hand, not rounded from one another.
#[derive(Clone, Copy, PartialEq)]
struct Ink(u8, u32);

// Planes, back to front: the frame around everything, which is also the well
// that raw output sits in; the sheet the cards are drawn on; then the fills
// that mark where you are. Frame and sheet are two greys apart in 256-colour
// mode, so they stay apart in Terminal.app too.
const FRAME: Ink = Ink(232, 0x0f1117);
const SHEET: Ink = Ink(234, 0x1c1f29);
const PILL: Ink = Ink(237, 0x353a4a);
const FOCUS: Ink = Ink(61, 0x5b60b6);

// Lines: card outlines and the empty part of a meter.
const LINE: Ink = Ink(239, 0x4c5266);
const TRACK: Ink = Ink(237, 0x393e4e);

// Text, loudest first.
const HI: Ink = Ink(255, 0xf2f4fa);
const FG: Ink = Ink(252, 0xd0d4e0);
const LABEL: Ink = Ink(249, 0xb1b6c5);
const META: Ink = Ink(245, 0x888d9e);
const FAINT: Ink = Ink(243, 0x717688);

// The accent says "you are here"; the other three say how a check went.
const ACCENT: Ink = Ink(147, 0xaab2ff);
const GREEN: Ink = Ink(114, 0x8cd790);
const AMBER: Ink = Ink(215, 0xffb567);
const RED: Ink = Ink(203, 0xff6b6b);
const BEAT_OFF: Ink = Ink(60, 0x5d6290);

fn c(ink: Ink) -> Color {
    static TRUE: OnceLock<bool> = OnceLock::new();
    let truecolor = *TRUE.get_or_init(|| {
        let ct = std::env::var("COLORTERM").unwrap_or_default();
        let tp = std::env::var("TERM_PROGRAM").unwrap_or_default();
        ct.contains("truecolor") || ct.contains("24bit") || ["iTerm.app", "WezTerm", "vscode", "ghostty", "kitty"].contains(&tp.as_str())
    });
    if truecolor { Color::Rgb((ink.1 >> 16) as u8, (ink.1 >> 8) as u8, ink.1 as u8) } else { Color::Indexed(ink.0) }
}

fn st(fg: Ink) -> Style {
    Style::new().fg(c(fg))
}

fn bold(fg: Ink) -> Style {
    st(fg).add_modifier(Modifier::BOLD)
}

fn fill(buf: &mut Buffer, area: Rect, bg: Ink) {
    buf.set_style(area, Style::new().bg(c(bg)));
}

// ---------------------------------------------------------------- marks

struct Mark {
    m: &'static str,
    ink: Ink,
    rank: u8,
}

fn spin() -> &'static str {
    static T0: OnceLock<Instant> = OnceLock::new();
    let i = (T0.get_or_init(Instant::now).elapsed().as_millis() / 120) as usize % 4;
    ["◐", "◓", "◑", "◒"][i]
}

/// State fidelity: ✗ failed, ? unknown, ! worth a look, ◌ queued, spinner running,
/// - not tested, ✓ actively tested, blank = a plain fact. ● is a live heartbeat.
fn mark(app: &App, fi: usize, ti: usize) -> Mark {
    let tool = &app.facts[fi].tools[ti];
    let r = &app.runs[fi][ti];
    let live = tool.hb && app.facts[fi].sec == app.sec && r.last.is_some();
    match (&r.phase, &r.last) {
        (Phase::Running(_), _) if live => Mark { m: "●", ink: ACCENT, rank: 1 },
        (Phase::Running(_), _) => Mark { m: spin(), ink: ACCENT, rank: 2 },
        (Phase::Queued, _) => Mark { m: "◌", ink: META, rank: 2 },
        (Phase::NotTested, None) => Mark { m: "-", ink: META, rank: 0 },
        (_, Some(d)) => match &d.kind {
            Kind::Failed(_) => Mark { m: "✗", ink: RED, rank: 5 },
            Kind::Unknown(_) => Mark { m: "?", ink: AMBER, rank: 4 },
            Kind::Ok(v) if v.warn.is_some() => Mark { m: "!", ink: AMBER, rank: 3 },
            Kind::Ok(_) if live => {
                let fresh = d.ended.elapsed().as_millis() < 300;
                Mark { m: "●", ink: if fresh { ACCENT } else { BEAT_OFF }, rank: 1 }
            }
            Kind::Ok(_) if tool.probe => Mark { m: "✓", ink: GREEN, rank: 1 },
            Kind::Ok(_) => Mark { m: " ", ink: FG, rank: 0 },
        },
        _ => Mark { m: " ", ink: FG, rank: 0 },
    }
}

fn worst(app: &App, keys: &[(usize, usize)]) -> Option<Mark> {
    keys.iter().map(|&(f, t)| mark(app, f, t)).filter(|m| m.rank >= 2).max_by_key(|m| m.rank)
}

/// What a tool has to say right now, and in which ink.
struct Reading {
    text: String,
    ink: Ink,
    meter: Option<f32>,
    /// A value the tool gave, as opposed to why there is none yet.
    known: bool,
}

fn tool_reading(app: &App, fi: usize, ti: usize) -> Reading {
    let r = &app.runs[fi][ti];
    let (text, ink, meter, known) = match (&r.phase, &r.last) {
        (_, Some(d)) => match &d.kind {
            Kind::Ok(v) => (v.text.clone(), if v.warn.is_some() { AMBER } else { HI }, v.meter, true),
            Kind::Unknown(why) => (why.clone(), AMBER, None, false),
            Kind::Failed(why) => (why.clone(), RED, None, false),
        },
        (Phase::NotTested, _) => ("not tested · press r to test".into(), META, None, false),
        (Phase::Queued, _) => ("queued".into(), META, None, false),
        (Phase::Running(_), _) => ("running…".into(), META, None, false),
        (Phase::Idle, None) => (String::new(), META, None, false),
    };
    Reading { text, ink, meter, known }
}

/// The reading a card shows: from its first tool that answered.
fn fact_reading(app: &App, fi: usize) -> (usize, Reading) {
    let answered = |r: &crate::app::Run| matches!(&r.last, Some(d) if matches!(d.kind, Kind::Ok(_)));
    let ti = app.runs[fi].iter().position(answered).unwrap_or(0);
    (ti, tool_reading(app, fi, ti))
}

/// The one mark a card wears: its own reading's, unless another of its tools has worse news.
fn lead(app: &App, fi: usize) -> Mark {
    let keys: Vec<(usize, usize)> = (0..app.facts[fi].tools.len()).map(|ti| (fi, ti)).collect();
    let (main_t, _) = fact_reading(app, fi);
    match (worst(app, &keys), mark(app, fi, main_t)) {
        (Some(wm), m) if wm.rank >= 3 && wm.rank > m.rank => wm,
        (_, m) => m,
    }
}

fn tool_name(cmd: &str) -> &str {
    let w = cmd.split_whitespace().find(|w| *w != "sudo" && *w != "." && !w.contains('=')).unwrap_or(cmd);
    w.rsplit('/').next().unwrap_or(w)
}

// ---------------------------------------------------------------- text helpers

fn width(s: &str) -> usize {
    UnicodeWidthStr::width(s)
}

/// Cut `s` to at most `w` columns, ending in … when cut.
fn fit(s: &str, w: usize) -> String {
    if width(s) <= w {
        return s.to_string();
    }
    let mut out = String::new();
    let mut used = 0;
    for ch in s.chars() {
        let cw = ch.width().unwrap_or(0);
        if used + cw + 1 > w {
            break;
        }
        out.push(ch);
        used += cw;
    }
    if w > 0 {
        out.push('…');
    }
    out
}

fn pad(s: &str, w: usize) -> String {
    let s = fit(s, w);
    let n = w.saturating_sub(width(&s));
    s + &" ".repeat(n)
}

/// Fill `spans` out with spaces to exactly `w` columns.
fn padded(mut spans: Vec<Span<'static>>, w: usize) -> Vec<Span<'static>> {
    let used: usize = spans.iter().map(Span::width).sum();
    spans.push(Span::raw(" ".repeat(w.saturating_sub(used))));
    spans
}

fn expand_tabs(line: &str) -> String {
    let mut out = String::new();
    let mut col = 0;
    for ch in line.chars() {
        if ch == '\t' {
            let n = 8 - col % 8;
            out.push_str(&" ".repeat(n));
            col += n;
        } else {
            out.push(ch);
            col += ch.width().unwrap_or(0);
        }
    }
    out
}

/// Command output keeps its columns: long lines are cut, not wrapped.
fn clip(s: &str, w: usize) -> Vec<String> {
    s.lines().map(|l| fit(&expand_tabs(l), w)).collect()
}

/// Break `s` at spaces into lines of at most `w` columns.
fn wrap_words(s: &str, w: usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    for word in s.split(' ').filter(|x| !x.is_empty()) {
        let need = if cur.is_empty() { width(word) } else { width(&cur) + 1 + width(word) };
        if need > w && !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
        if !cur.is_empty() {
            cur.push(' ');
        }
        cur.push_str(word);
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Break `s` into lines of at most `w` columns, mid-word if need be.
fn wrap(s: &str, w: usize) -> Vec<String> {
    let w = w.max(1);
    let mut out = Vec::new();
    for line in s.lines() {
        let line = line.replace('\t', "    ");
        if line.is_empty() {
            out.push(String::new());
            continue;
        }
        let mut cur = String::new();
        let mut used = 0;
        for ch in line.chars() {
            let cw = ch.width().unwrap_or(0);
            if used + cw > w && !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
                used = 0;
            }
            cur.push(ch);
            used += cw;
        }
        out.push(cur);
    }
    out
}

// ---------------------------------------------------------------- layout

const SIDE_W: u16 = 20;
const NARROW: u16 = 64;
const MAX_OUT: usize = 14;
const CARD_MIN: usize = 26;
const CARD_MAX: usize = 40;
const CARD_GAP: usize = 2;
const CARD_H: usize = 5;

pub fn draw(f: &mut Frame, app: &mut App) {
    let area = f.area();
    fill(f.buffer_mut(), area, FRAME);
    if area.height < 8 || area.width < 24 {
        f.render_widget(Line::styled("1nspector: window too small", st(LABEL)), area);
        return;
    }
    app.hits = Default::default();
    app.narrow = area.width < NARROW;

    // A short window gives its header row to the facts.
    let head: u16 = if area.height >= 12 { 1 } else { 0 };
    let footer = Rect { x: area.x, y: area.bottom() - 1, width: area.width, height: 1 };
    let body = Rect { y: area.y + head, height: area.height - 1 - head, ..area };
    if head > 0 {
        draw_header(f, app, Rect { height: 1, ..area });
    }
    draw_footer(f, app, footer);

    if app.narrow {
        // Narrow: sections become one row of tabs above the facts.
        draw_tabs(f, app, Rect { height: 1, ..body });
        let sheet = Rect { y: body.y + 1, height: body.height - 1, ..body };
        fill(f.buffer_mut(), sheet, SHEET);
        let main = Rect { x: sheet.x + 1, y: sheet.y + 1, width: sheet.width.saturating_sub(2), height: sheet.height.saturating_sub(1) };
        draw_facts(f, app, main);
    } else {
        draw_sections(f, app, Rect { width: SIDE_W, ..body });
        let sheet = Rect { x: body.x + SIDE_W, width: body.width - SIDE_W, ..body };
        fill(f.buffer_mut(), sheet, SHEET);
        let main = Rect { x: sheet.x + 2, y: sheet.y + 1, width: sheet.width.saturating_sub(4), height: sheet.height.saturating_sub(1) };
        draw_facts(f, app, main);
    }
}

/// Which machine this is, and how it looks as a whole, before any detail.
fn draw_header(f: &mut Frame, app: &App, r: Rect) {
    let edge: u16 = if app.narrow { 1 } else { 2 };
    let brand = Line::from(vec![Span::styled("1", bold(ACCENT)), Span::styled("NSPECTOR", bold(HI))]);
    let brand_w = brand.width() as u16;
    f.render_widget(brand, Rect { x: r.x + edge, width: brand_w.min(r.width - edge), ..r });

    let (mut pending, mut failed, mut unknown, mut look) = (0, 0, 0, 0);
    for fi in 0..app.facts.len() {
        match lead(app, fi).rank {
            5 => failed += 1,
            4 => unknown += 1,
            3 => look += 1,
            2 => pending += 1,
            _ => {}
        }
    }
    let mut right = vec![if pending > 0 {
        Span::styled(format!("{} reading {pending} of {}", spin(), app.facts.len()), st(ACCENT))
    } else {
        Span::styled(format!("{} facts", app.facts.len()), st(META))
    }];
    for (n, m, ink) in [(failed, "✗", RED), (unknown, "?", AMBER), (look, "!", AMBER)] {
        if n > 0 {
            right.push(Span::raw("   "));
            right.push(Span::styled(format!("{m} {n}"), st(ink)));
        }
    }
    let right = Line::from(right);
    let right_w = right.width() as u16;
    let left_end = r.x + edge + brand_w;
    let mut right_x = r.right();
    if r.width > edge * 2 + brand_w + 2 + right_w {
        right_x = r.right() - edge - right_w;
        f.render_widget(right, Rect { x: right_x, width: right_w, ..r });
    }

    // The machine's name lines up with the cards below it.
    let x = if app.narrow { left_end + 2 } else { r.x + SIDE_W + 2 };
    let room = right_x.saturating_sub(x + 2) as usize;
    if app.host.is_empty() || room < width(&app.host) {
        return;
    }
    let mut spans = vec![Span::styled(app.host.clone(), bold(FG))];
    let os = app.facts.iter().position(|f| f.name == "OS").map(|fi| fact_reading(app, fi).1).filter(|rd| rd.known);
    if let Some(os) = os
        && width(&app.host) + 2 + width(&os.text) <= room
    {
        spans.push(Span::styled(format!("  {}", os.text), st(META)));
    }
    f.render_widget(Line::from(spans), Rect { x, width: room as u16, ..r });
}

/// The keys that do something right now, drawn as key caps.
fn draw_footer(f: &mut Frame, app: &App, r: Rect) {
    let hints: &[(&str, &str)] = match (app.focus, app.narrow) {
        (Focus::Sidebar, false) => &[("↑↓", "section"), ("→", "cards"), ("r", "re-run section")],
        (Focus::Sidebar, true) => &[("←→", "section"), ("↓", "cards"), ("r", "re-run section")],
        // The key that matters most comes first: a narrow window shows only as many as fit.
        (Focus::Card(_), false) => &[("enter", "open"), ("←→", "card"), ("↑↓", "row"), ("esc", "sections"), ("r", "re-run")],
        (Focus::Card(_), true) => &[("enter", "open"), ("←→", "card"), ("esc", "tabs"), ("r", "re-run")],
        (Focus::Open(_), _) => &[("enter", "close"), ("↑↓", "scroll"), ("←→", "other card"), ("r", "re-run")],
    };
    let cap = |k: &str| Span::styled(format!(" {k} "), bold(HI).bg(c(PILL)));
    let edge: u16 = if app.narrow { 1 } else { 2 };
    let quit = Line::from(vec![cap("q"), Span::styled(" quit", st(META))]);
    let quit_w = quit.width() as u16;
    let room = r.width.saturating_sub(edge * 2 + quit_w + 2) as usize;
    let mut spans: Vec<Span> = Vec::new();
    let mut used = 0;
    for (k, t) in hints {
        let w = width(k) + 2 + 1 + width(t);
        let gap = if used == 0 { 0 } else { 3 };
        if used + gap + w > room {
            break;
        }
        spans.push(Span::raw(" ".repeat(gap)));
        spans.push(cap(k));
        spans.push(Span::styled(format!(" {t}"), st(META)));
        used += gap + w;
    }
    f.render_widget(Line::from(spans), Rect { x: r.x + edge, width: used as u16, ..r });
    if r.width > edge * 2 + quit_w {
        f.render_widget(quit, Rect { x: r.right() - edge - quit_w, width: quit_w, ..r });
    }
}

fn section_mark(app: &App, s: usize) -> Option<Mark> {
    let keys: Vec<(usize, usize)> =
        app.facts_in(s).into_iter().flat_map(|fi| (0..app.facts[fi].tools.len()).map(move |ti| (fi, ti))).collect();
    worst(app, &keys).filter(|m| m.m != "◌")
}

/// How the current section looks: filled with the accent while the keys act on
/// the sections, a quiet grey once they have moved on to its cards.
fn section_style(on: bool, focused: bool) -> (Option<Ink>, Style) {
    match (on, focused) {
        (true, true) => (Some(FOCUS), bold(HI)),
        (true, false) => (Some(PILL), bold(HI)),
        _ => (None, st(LABEL)),
    }
}

const LEGEND: [(&str, Ink, &str); 5] =
    [("●", ACCENT, "live"), ("✓", GREEN, "tested, works"), ("!", AMBER, "worth a look"), ("?", AMBER, "unknown"), ("✗", RED, "failed")];

fn draw_sections(f: &mut Frame, app: &mut App, r: Rect) {
    let focused = app.focus == Focus::Sidebar;
    let n = SECS.len() as u16;
    let top = r.y + 1;
    // A line of air between sections when the window is tall enough for it.
    let step = if r.bottom().saturating_sub(top) >= n * 2 - 1 { 2 } else { 1 };
    for (i, name) in SECS.iter().enumerate() {
        let y = top + i as u16 * step;
        if y >= r.bottom() {
            break;
        }
        let pill = Rect { x: r.x + 1, y, width: r.width - 2, height: 1 };
        let on = i == app.sec;
        let (bg, name_style) = section_style(on, focused);
        if let Some(bg) = bg {
            fill(f.buffer_mut(), pill, bg);
        }
        let m = section_mark(app, i);
        let mark_style = match &m {
            Some(_) if on && focused => bold(HI),
            Some(m) => st(m.ink),
            None => Style::new(),
        };
        let line = Line::from(vec![
            Span::raw(" "),
            Span::styled(pad(name, pill.width as usize - 4), name_style),
            Span::raw(" "),
            Span::styled(m.as_ref().map(|m| m.m).unwrap_or(" "), mark_style),
        ]);
        f.render_widget(line, pill);
        app.hits.sections.push((Rect { x: r.x, y, width: r.width, height: 1 }, i));
    }

    // What the marks mean, where there is room under the sections.
    let last = top + (n - 1) * step;
    let y0 = r.bottom().saturating_sub(LEGEND.len() as u16 + 1);
    if y0 >= last + 3 {
        for (k, (m, ink, text)) in LEGEND.iter().enumerate() {
            let line = Line::from(vec![Span::styled(*m, st(*ink)), Span::styled(format!(" {text}"), st(FAINT))]);
            f.render_widget(line, Rect { x: r.x + 2, y: y0 + k as u16, width: r.width - 3, height: 1 });
        }
    }
}

fn draw_tabs(f: &mut Frame, app: &mut App, r: Rect) {
    let focused = app.focus == Focus::Sidebar;
    let room = r.width.saturating_sub(1) as usize;
    // Marks first; if the tabs do not fit, drop the marks, then start the row
    // late enough that the current section is always on screen.
    let with_marks: Vec<String> = SECS
        .iter()
        .enumerate()
        .map(|(i, name)| match section_mark(app, i) {
            Some(m) => format!(" {name} {} ", m.m),
            None => format!(" {name} "),
        })
        .collect();
    let total = |l: &[String]| l.iter().map(|x| width(x) + 1).sum::<usize>();
    let labels = if total(&with_marks) <= room { with_marks } else { SECS.iter().map(|n| format!(" {n} ")).collect() };
    let mut skip = 0;
    while skip < app.sec && total(&labels[skip..=app.sec]) > room {
        skip += 1;
    }
    let mut x = r.x + 1;
    for (i, label) in labels.into_iter().enumerate().skip(skip) {
        let w = width(&label) as u16;
        if x + w > r.right() {
            break;
        }
        let cell = Rect { x, y: r.y, width: w, height: 1 };
        let (bg, style) = section_style(i == app.sec, focused);
        if let Some(bg) = bg {
            fill(f.buffer_mut(), cell, bg);
        }
        f.render_widget(Span::styled(label, style), cell);
        app.hits.sections.push((cell, i));
        x += w + 1;
    }
}

// ---------------------------------------------------------------- facts

/// One screen line of the facts area.
enum Item {
    /// Line `line` of the row of cards that starts at card `first`.
    Cards {
        first: usize,
        line: usize,
    },
    /// The top edge of the open panel, left open under the card in column `col`.
    Join {
        col: usize,
    },
    Panel(PanelLine),
    PanelEnd,
    Gap,
}

/// A line inside the open panel. The lines of a well hold a raw command and its output.
struct PanelLine {
    line: Line<'static>,
    well: bool,
}

/// How far a card stands out: not at all, under the keys, or open onto its panel.
#[derive(Clone, Copy, PartialEq)]
enum Lift {
    Idle,
    Focus,
    /// Open, as a tab on top of a wider panel.
    Tab,
    /// Open, and as wide as its panel: one outline with a rule across it.
    Whole,
}

fn draw_facts(f: &mut Frame, app: &mut App, r: Rect) {
    let w = r.width as usize;
    let rows = app.facts_in(app.sec);
    let focused = app.card();
    let si = focused.unwrap_or(usize::MAX);
    let open = matches!(app.focus, Focus::Open(_));
    app.hits.facts_area = r;
    if rows.is_empty() {
        let note = "Nothing here: this machine has none of the tools this section looks for.";
        for (k, l) in wrap_words(note, w).into_iter().enumerate().take(r.height as usize) {
            f.render_widget(Line::styled(l, st(META)), Rect { y: r.y + k as u16, height: 1, ..r });
        }
        app.max_scroll = 0;
        return;
    }
    // Every section uses the same grid, so a card is the same size wherever it is.
    let cols = ((w + CARD_GAP) / (CARD_MIN + CARD_GAP)).clamp(1, 4);
    let room = w.saturating_sub(CARD_GAP * (cols - 1));
    // The cards share the width; the first few take the odd columns, so a row ends flush.
    let (card_w, extra) = if room / cols >= CARD_MAX { (CARD_MAX, 0) } else { (room / cols, room % cols) };
    let row_w = card_w * cols + extra + CARD_GAP * (cols - 1);
    // Where the card in column `k` starts, and how wide it is.
    let span = |k: usize| (r.x + (k * (card_w + CARD_GAP) + k.min(extra)) as u16, (card_w + (k < extra) as usize) as u16);
    app.cols = cols;

    let mut items: Vec<Item> = Vec::new();
    let mut sel_span = (0, 0);
    for first in (0..rows.len()).step_by(cols) {
        let has_sel = (first..first + cols).contains(&si);
        if first > 0 {
            items.push(Item::Gap);
        }
        let top = items.len();
        for line in 0..CARD_H {
            items.push(Item::Cards { first, line });
        }
        if has_sel && open {
            if cols > 1 {
                items.push(Item::Join { col: si - first });
            }
            items.extend(panel(app, rows[si], row_w.saturating_sub(6)).into_iter().map(Item::Panel));
            items.push(Item::PanelEnd);
        }
        if has_sel {
            sel_span = (top, items.len() - 1);
        }
    }

    // Scroll the focused card, and as much of its open panel as fits, into view,
    // but only when focus has just moved, so scrolling by hand is not undone.
    let h = r.height as usize;
    app.view_h = h;
    app.max_scroll = items.len().saturating_sub(h);
    if std::mem::take(&mut app.follow) && focused.is_some() {
        let (top, bottom) = sel_span;
        if top < app.scroll || bottom - top + 1 > h {
            app.scroll = top;
        } else if bottom >= app.scroll + h {
            app.scroll = bottom + 1 - h;
        }
    }
    app.scroll = app.scroll.min(app.max_scroll);

    let edge = st(ACCENT);
    let (px0, px1) = (r.x, r.x + row_w as u16 - 1);
    for (i, item) in items.iter().enumerate().skip(app.scroll).take(h) {
        let y = r.y + (i - app.scroll) as u16;
        let across = Rect { x: px0, y, width: row_w as u16, height: 1 };
        match item {
            Item::Gap => {}
            Item::Cards { first, line } => {
                for (k, j) in (*first..(*first + cols).min(rows.len())).enumerate() {
                    let (x, width) = span(k);
                    let cell = Rect { x, y, width, height: 1 };
                    let lift = match (j == si, open) {
                        (true, true) if cols > 1 => Lift::Tab,
                        (true, true) => Lift::Whole,
                        (true, false) => Lift::Focus,
                        _ => Lift::Idle,
                    };
                    f.render_widget(card_line(app, rows[j], *line, width as usize, lift), cell);
                    app.hits.cards.push((cell, j));
                }
            }
            // The open card has no bottom edge: its outline runs on into the panel's.
            Item::Join { col } => {
                let (cx0, width) = span(*col);
                let cx1 = cx0 + width - 1;
                let line: String = (px0..=px1)
                    .map(|x| match x {
                        x if x == px0 => ['╭', '│'][(x == cx0) as usize],
                        x if x == px1 => ['╮', '│'][(x == cx1) as usize],
                        x if x == cx0 => '╯',
                        x if x == cx1 => '╰',
                        x if x > cx0 && x < cx1 => ' ',
                        _ => '─',
                    })
                    .collect();
                f.render_widget(Line::styled(line, edge), across);
            }
            Item::Panel(p) => {
                let inner = Rect { x: px0 + 3, y, width: (row_w as u16).saturating_sub(6), height: 1 };
                if p.well {
                    fill(f.buffer_mut(), inner, FRAME);
                }
                f.render_widget(p.line.clone(), inner);
                for x in [px0, px1] {
                    f.buffer_mut()[(x, y)].set_symbol("│").set_style(edge);
                }
            }
            Item::PanelEnd => {
                f.render_widget(Line::styled(format!("╰{}╯", "─".repeat(row_w.saturating_sub(2))), edge), across);
            }
        }
    }

    if items.len() > h {
        let thumb = (h * h / items.len()).max(1);
        let at = app.scroll * (h - thumb) / app.max_scroll.max(1);
        let x = (r.right() + 1).min(f.area().right() - 1);
        for k in 0..h {
            let (sym, ink) = if (at..at + thumb).contains(&k) { ("┃", META) } else { ("│", TRACK) };
            f.buffer_mut()[(x, r.y + k as u16)].set_symbol(sym).set_fg(c(ink));
        }
    }
}

/// A card is an outline five lines tall: its name and mark on the top edge, then
/// its reading, then a meter or the rest of the reading, then the tools behind it.
fn card_line(app: &App, fi: usize, line: usize, w: usize, lift: Lift) -> Line<'static> {
    let fact = &app.facts[fi];
    let edge = st(if lift == Lift::Idle { LINE } else { ACCENT });
    match line {
        0 => {
            let lead = lead(app, fi);
            let m = lead.m.trim();
            // The name sits over the card's text, and the mark over its right edge.
            let tail = if m.is_empty() { 1 } else { width(m) + 3 };
            let name = fit(fact.name, w.saturating_sub(4 + tail));
            let rule = w.saturating_sub(3 + width(&name) + tail);
            let mut spans = vec![
                Span::styled("╭ ", edge),
                Span::styled(name, if lift == Lift::Idle { st(LABEL) } else { bold(HI) }),
                Span::styled(format!(" {}", "─".repeat(rule)), edge),
            ];
            if !m.is_empty() {
                spans.push(Span::styled(format!(" {m} "), st(lead.ink)));
            }
            spans.push(Span::styled("╮", edge));
            Line::from(spans)
        }
        l if l + 1 == CARD_H => {
            let (left, mid, right) = match lift {
                Lift::Tab => ('│', ' ', '│'),
                Lift::Whole => ('├', '─', '┤'),
                _ => ('╰', '─', '╯'),
            };
            Line::styled(format!("{left}{}{right}", mid.to_string().repeat(w.saturating_sub(2))), edge)
        }
        l => {
            let mut spans = vec![Span::styled("│ ", edge)];
            spans.extend(card_body(app, fi, l - 1, w.saturating_sub(4)));
            spans.push(Span::styled(" │", edge));
            Line::from(spans)
        }
    }
}

fn card_body(app: &App, fi: usize, row: usize, inner: usize) -> Vec<Span<'static>> {
    let (_, rd) = fact_reading(app, fi);
    // "41 GiB free · 91% used": the first part is the headline, the rest supports it.
    let (head, sub) = rd.text.split_once(" · ").unwrap_or((rd.text.as_str(), ""));
    let head_style = if rd.known { bold(rd.ink) } else { st(rd.ink) };
    // A headline that fits is shown as written; a long one breaks at spaces onto the second line.
    let lines = if width(head) <= inner { vec![head.to_string()] } else { wrap_words(head, inner) };
    let wrapped = lines.len() > 1;
    let spans = match row {
        0 => {
            let first = fit(lines.first().map(String::as_str).unwrap_or(""), inner);
            let first_w = width(&first);
            let mut spans = vec![Span::styled(first, head_style)];
            // Beside a meter the second line is taken, so the rest sits on the right.
            if rd.meter.is_some() && !wrapped && !sub.is_empty() && first_w + 2 + width(sub) <= inner {
                spans.push(Span::raw(" ".repeat(inner - first_w - width(sub))));
                spans.push(Span::styled(sub.to_string(), st(META)));
            }
            spans
        }
        1 => match rd.meter {
            Some(share) => meter(share, inner, if rd.ink == AMBER { AMBER } else { ACCENT }),
            None if wrapped => vec![Span::styled(fit(&lines[1..].join(" "), inner), head_style)],
            None => vec![Span::styled(fit(sub, inner), st(META))],
        },
        _ => chips(app, fi, inner),
    };
    padded(spans, inner)
}

/// A line that fills from the left in half-cell steps.
fn meter(share: f32, n: usize, ink: Ink) -> Vec<Span<'static>> {
    if n == 0 {
        return Vec::new();
    }
    let share = share.clamp(0.0, 1.0);
    let mut halves = (share * (2 * n) as f32).round() as usize;
    if share > 0.0 {
        halves = halves.max(1);
    }
    let (full, half) = (halves / 2, halves % 2);
    let rest = n - full - half;
    let mut spans = vec![Span::styled("━".repeat(full) + ["", "╸"][half], st(ink))];
    if rest > 0 {
        let track = if half == 0 && full > 0 { format!("╺{}", "━".repeat(rest - 1)) } else { "━".repeat(rest) };
        spans.push(Span::styled(track, st(TRACK)));
    }
    spans
}

/// The tools behind a card, by name, each with its mark when it has something to say.
fn chips(app: &App, fi: usize, room: usize) -> Vec<Span<'static>> {
    let mut names: Vec<(&str, Option<Mark>)> = Vec::new();
    for (ti, tool) in app.facts[fi].tools.iter().enumerate() {
        let name = tool_name(tool.cmd);
        let m = Some(mark(app, fi, ti)).filter(|m| m.rank >= 2 || m.m == "✓");
        let rank = |m: &Option<Mark>| m.as_ref().map_or(0, |m| m.rank);
        match names.iter_mut().find(|(n, _)| *n == name) {
            Some((_, old)) if rank(&m) > rank(old) => *old = m,
            Some(_) => {}
            None => names.push((name, m)),
        }
    }
    let chip_w = |(name, m): &(&str, Option<Mark>)| width(name) + m.as_ref().map_or(0, |m| 1 + width(m.m));
    let all_fit = names.iter().map(chip_w).sum::<usize>() + 2 * names.len().saturating_sub(1) <= room;
    let mut spans = Vec::new();
    let mut used = 0;
    for (i, chip) in names.iter().enumerate() {
        let gap = if i == 0 { 0 } else { 2 };
        let more = format!("+{}", names.len() - i);
        // Keep room to say how many more there are.
        let after = if i + 1 < names.len() { 2 + width(&more) } else { 0 };
        if !all_fit && used + gap + chip_w(chip) + after > room {
            if used + gap + width(&more) <= room {
                spans.push(Span::styled(format!("{}{more}", " ".repeat(gap)), st(FAINT)));
            }
            break;
        }
        spans.push(Span::styled(format!("{}{}", " ".repeat(gap), chip.0), st(FAINT)));
        if let Some(m) = &chip.1 {
            spans.push(Span::styled(format!(" {}", m.m), st(m.ink)));
        }
        used += gap + chip_w(chip);
    }
    spans
}

/// The open fact's tools: what each one says, then its raw command and what that
/// printed in a darker well, and how the run ended.
fn panel(app: &App, fi: usize, cw: usize) -> Vec<PanelLine> {
    let fact = &app.facts[fi];
    let cw = cw.max(12);
    let plain = |line: Line<'static>| PanelLine { line, well: false };
    let well = |spans: Vec<Span<'static>>| {
        let mut all = vec![Span::raw("  ")];
        all.extend(spans);
        PanelLine { line: Line::from(all), well: true }
    };
    let name_w = fact.tools.iter().map(|t| width(tool_name(t.cmd))).max().unwrap_or(0).min(16);
    let left = 2 + name_w + 2;
    let well_w = cw.saturating_sub(4);
    let mut out = vec![plain(Line::raw(""))];
    for (ti, tool) in fact.tools.iter().enumerate() {
        let run = &app.runs[fi][ti];
        let tm = mark(app, fi, ti);
        let rd = tool_reading(app, fi, ti);
        let meta = match &run.last {
            Some(d) => match d.rc {
                Some(rc) => format!("exit {rc} · {} ms · {}", d.ms, d.at),
                None => format!("{} ms · {}", d.ms, d.at),
            },
            None => String::new(),
        };
        // How and when it ended sits on the right, or on a line of its own when the reading needs the room.
        let beside = left + width(&rd.text) + 2 + width(&meta) <= cw;
        let text = fit(&rd.text, cw.saturating_sub(left));
        let mut head =
            vec![Span::styled(pad(tm.m.trim(), 2), st(tm.ink)), Span::styled(pad(tool_name(tool.cmd), name_w), bold(HI)), Span::raw("  ")];
        if beside {
            head.push(Span::raw(" ".repeat(cw - left - width(&text) - width(&meta))));
            head.insert(3, Span::styled(text, st(if rd.ink == HI { FG } else { rd.ink })));
            head.push(Span::styled(meta, st(META)));
            out.push(plain(Line::from(head)));
        } else {
            head.push(Span::styled(text, st(if rd.ink == HI { FG } else { rd.ink })));
            out.push(plain(Line::from(head)));
            if !meta.is_empty() {
                out.push(plain(Line::from(vec![Span::raw(" ".repeat(left)), Span::styled(fit(&meta, cw.saturating_sub(left)), st(META))])));
            }
        }

        for (k, l) in wrap(tool.cmd, well_w.saturating_sub(2)).into_iter().enumerate() {
            let prompt = if k == 0 { Span::styled("$ ", st(ACCENT)) } else { Span::raw("  ") };
            out.push(well(vec![prompt, Span::styled(l, bold(HI))]));
        }
        if let Some(d) = &run.last {
            let from_err = d.out.trim().is_empty() && !d.err.trim().is_empty();
            let text = if from_err { d.err.trim_end() } else { d.out.trim_end() };
            let (text, ink) = match (text.is_empty(), from_err) {
                (true, _) => ("(no output)", META),
                (_, true) => (text, RED),
                _ => (text, FG),
            };
            let all = clip(text, well_w);
            let n = all.len();
            for l in all.into_iter().take(MAX_OUT) {
                out.push(well(vec![Span::styled(l, st(ink))]));
            }
            if n > MAX_OUT {
                out.push(well(vec![Span::styled(format!("… {} more lines", n - MAX_OUT), st(META))]));
            }
            // Why a reading is worth a look, in words.
            if let Kind::Ok(v) = &d.kind
                && let Some(why) = &v.warn
            {
                for l in wrap_words(why, cw.saturating_sub(2)) {
                    out.push(plain(Line::from(vec![Span::raw("  "), Span::styled(l, st(AMBER))])));
                }
            }
        }
        out.push(plain(Line::raw("")));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::Done;
    use crate::facts::Val;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn text(spans: &[Span]) -> String {
        spans.iter().map(|s| s.content.as_ref()).collect()
    }

    /// An app where every tool has answered, without running anything.
    fn answered() -> App {
        let mut app = App::new();
        app.host = "a1f".into();
        for fi in 0..app.facts.len() {
            for ti in 0..app.facts[fi].tools.len() {
                let kind = match (fi + ti) % 4 {
                    0 => Kind::Ok(Val {
                        text: "41 GiB free · 91% used".into(),
                        warn: Some("Less than a tenth is free.".into()),
                        meter: Some(0.91),
                    }),
                    1 => Kind::Ok(Val { text: "configured 1.1.1.1, 8.8.8.8, 2606:4700:4700::1111".into(), warn: None, meter: None }),
                    2 => Kind::Unknown("mpstat not installed".into()),
                    _ => Kind::Failed("exit 2".into()),
                };
                let out = "Filesystem      Size  Used Avail Use% Mounted on\n/dev/vda        252G  9.3G   60G  14% /\n".repeat(10);
                app.runs[fi][ti].phase = Phase::Idle;
                app.runs[fi][ti].last =
                    Some(Done { kind, rc: Some(0), out, err: String::new(), ms: 12, at: "09:27:44".into(), ended: Instant::now() });
            }
        }
        app
    }

    fn screen(app: &mut App, w: u16, h: u16) -> Vec<String> {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| draw(f, app)).unwrap();
        let buf = t.backend().buffer();
        (0..h).map(|y| (0..w).map(|x| buf[(x, y)].symbol()).collect()).collect()
    }

    #[test]
    fn meter_fills_in_half_cells() {
        assert_eq!(text(&meter(0.0, 4, ACCENT)), "━━━━");
        assert_eq!(text(&meter(0.01, 4, ACCENT)), "╸━━━", "anything above nothing shows");
        assert_eq!(text(&meter(0.5, 4, ACCENT)), "━━╺━");
        assert_eq!(text(&meter(0.6, 4, ACCENT)), "━━╸━");
        assert_eq!(text(&meter(1.0, 4, ACCENT)), "━━━━");
        assert_eq!(meter(1.0, 4, ACCENT).len(), 1, "a full meter has no track");
        assert!(meter(0.5, 0, ACCENT).is_empty());
    }

    #[test]
    fn a_card_shows_its_tools_by_name() {
        let app = answered();
        let fi = app.facts.iter().position(|f| f.name == "Usage").unwrap();
        let line = text(&chips(&app, fi, 40));
        assert!(line.contains("top"), "{line}");
        assert!(width(&line) <= 40);
        assert!(width(&text(&chips(&app, fi, 5))) <= 5, "never wider than the card");
    }

    #[test]
    fn every_card_line_is_exactly_as_wide_as_the_card() {
        let app = answered();
        for fi in 0..app.facts.len() {
            for w in [22, 26, 31, 40] {
                for lift in [Lift::Idle, Lift::Focus, Lift::Tab, Lift::Whole] {
                    for line in 0..CARD_H {
                        assert_eq!(card_line(&app, fi, line, w, lift).width(), w, "{} line {line} at {w}", app.facts[fi].name);
                    }
                }
            }
        }
    }

    #[test]
    fn an_open_card_runs_into_its_panel() {
        let mut app = answered();
        app.sec = 1;
        app.focus = Focus::Open(1);
        app.follow = true;
        let rows = screen(&mut app, 120, 30);
        // On the join line the card's corners turn outwards: ╯ comes before ╰.
        let at = |r: &str, c: char| r.chars().position(|x| x == c);
        let join = rows.iter().position(|r| matches!((at(r, '╯'), at(r, '╰')), (Some(l), Some(r)) if l < r)).expect("a join line");
        let line: Vec<char> = rows[join].chars().collect();
        let above: Vec<char> = rows[join - 1].chars().collect();
        let (l, r) = (at(&rows[join], '╯').unwrap(), at(&rows[join], '╰').unwrap());
        assert_eq!((above[l], above[r]), ('│', '│'), "the card's sides come down into the corners");
        assert!(line[l + 1..r].iter().all(|c| *c == ' '), "nothing closes the card off from its panel");
        assert_eq!(rows[join + 1].chars().filter(|c| *c == '│').count(), 2, "the panel has its own two sides");
    }

    #[test]
    fn one_column_joins_card_and_panel_with_a_rule() {
        let mut app = answered();
        app.focus = Focus::Open(0);
        app.follow = true;
        let rows = screen(&mut app, 44, 24);
        assert!(rows.iter().any(|r| r.contains('├') && r.contains('┤')));
        assert!(!rows.iter().any(|r| r.contains('╯') && r.contains('╭')), "no tab: the card is as wide as the panel");
    }

    #[test]
    fn draws_at_any_size_and_focus() {
        let mut app = answered();
        for w in [24, 44, 63, 64, 100, 120, 200] {
            for h in [8, 11, 12, 24, 50] {
                for sec in 0..SECS.len() {
                    app.sec = sec;
                    let n = app.facts_in(sec).len();
                    let mut all = vec![Focus::Sidebar];
                    all.extend((0..n).flat_map(|i| [Focus::Card(i), Focus::Open(i)]));
                    for focus in all {
                        app.focus = focus;
                        app.follow = true;
                        app.scroll = 0;
                        screen(&mut app, w, h);
                        app.scroll = app.max_scroll;
                        screen(&mut app, w, h);
                    }
                }
            }
        }
    }
}
