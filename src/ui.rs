//! Drawing. One sidebar of sections on the left, one list of facts on the right.

use std::sync::OnceLock;
use std::time::Instant;

use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::app::{App, Focus, Kind, Phase};
use crate::facts::{self, SECS};

// ---------------------------------------------------------------- colours

// Three planes: recessed chrome (sidebar, footer, open tools), the content
// plane, and raised cards. Each step is two greys apart in 256-colour mode,
// so the planes stay apart in Terminal.app too.
const WELL: u32 = 0x0b0d10; // 232
const APP: u32 = 0x1a1d22; // 234
const CARD: u32 = 0x2e3238; // 236
const CARD_SEL: u32 = 0x414752; // 238
const FG: u32 = 0xd9dde3; // 253
const HI: u32 = 0xf3f5f8; // 255
const LABEL: u32 = 0xb2b9c2; // 249
const META: u32 = 0x8f96a0; // 246
const CYAN: u32 = 0x5fafff;
const AMBER: u32 = 0xffb84d;
const RED: u32 = 0xff6b6b;
const GREEN: u32 = 0x5fd7af;
const BEAT_ON: u32 = 0x9fd0ff;
const BEAT_OFF: u32 = 0x5f87af;

const PALETTE: [u32; 6] = [0xc3a6ff, 0x5fd7af, 0xff8fc6, 0xa8d65c, 0xe0c3a0, 0x7fd3d3];

fn tool_color(name: &str) -> Option<u32> {
    Some(match name {
        "ping" => 0x5fd7af,
        "dig" => 0xc3a6ff,
        "nc" => 0xff8fc6,
        "curl" => 0xa8d65c,
        "arp" | "ip" => 0xe0c3a0,
        _ => return None,
    })
}

/// 24-bit colour where the terminal says it supports it, the nearest of 256 otherwise.
fn c(hex: u32) -> Color {
    static TRUE: OnceLock<bool> = OnceLock::new();
    let truecolor = *TRUE.get_or_init(|| {
        let ct = std::env::var("COLORTERM").unwrap_or_default();
        let tp = std::env::var("TERM_PROGRAM").unwrap_or_default();
        ct.contains("truecolor") || ct.contains("24bit") || ["iTerm.app", "WezTerm", "vscode", "ghostty", "kitty"].contains(&tp.as_str())
    });
    let (r, g, b) = ((hex >> 16) as u8, (hex >> 8) as u8, hex as u8);
    if truecolor { Color::Rgb(r, g, b) } else { Color::Indexed(to256(r, g, b)) }
}

fn to256(r: u8, g: u8, b: u8) -> u8 {
    const LV: [i32; 6] = [0, 95, 135, 175, 215, 255];
    let q = |v: u8| -> usize {
        if v < 48 {
            0
        } else if v < 115 {
            1
        } else {
            ((v - 35) / 40) as usize
        }
    };
    let (qr, qg, qb) = (q(r), q(g), q(b));
    let d = |x: i32, y: i32, z: i32| (x - r as i32).pow(2) + (y - g as i32).pow(2) + (z - b as i32).pow(2);
    let cube = d(LV[qr], LV[qg], LV[qb]);
    let avg = (r as i32 + g as i32 + b as i32) / 3;
    let gi = ((avg - 8) / 10).clamp(0, 23);
    let gv = 8 + 10 * gi;
    if d(gv, gv, gv) < cube { 232 + gi as u8 } else { 16 + 36 * qr as u8 + 6 * qg as u8 + qb as u8 }
}

fn st(fg: u32) -> Style {
    Style::new().fg(c(fg))
}

// ---------------------------------------------------------------- marks

const SPIN: [char; 4] = ['◐', '◓', '◑', '◒'];

struct Mark {
    m: &'static str,
    color: u32,
    rank: u8,
}

fn spin() -> &'static str {
    static T0: OnceLock<Instant> = OnceLock::new();
    let i = (T0.get_or_init(Instant::now).elapsed().as_millis() / 120) as usize % 4;
    ["◐", "◓", "◑", "◒"][i.min(SPIN.len() - 1)]
}

/// State fidelity: ✗ failed, ? unknown, ! worth a look, ◌ queued, spinner running,
/// - not tested, ✓ actively tested, blank = a plain fact. ● is a live heartbeat.
fn mark(app: &App, fi: usize, ti: usize) -> Mark {
    let tool = &app.facts[fi].tools[ti];
    let r = &app.runs[fi][ti];
    let live = tool.hb && app.facts[fi].sec == app.sec && r.last.is_some();
    match (&r.phase, &r.last) {
        (Phase::Running(_), _) if live => Mark { m: "●", color: BEAT_ON, rank: 1 },
        (Phase::Running(_), _) => Mark { m: spin(), color: CYAN, rank: 2 },
        (Phase::Queued, _) => Mark { m: "◌", color: META, rank: 2 },
        (Phase::NotTested, None) => Mark { m: "-", color: META, rank: 0 },
        (_, Some(d)) => match &d.kind {
            Kind::Failed(_) => Mark { m: "✗", color: RED, rank: 5 },
            Kind::Unknown(_) => Mark { m: "?", color: AMBER, rank: 4 },
            Kind::Ok(v) if v.warn.is_some() => Mark { m: "!", color: AMBER, rank: 3 },
            Kind::Ok(_) if live => {
                let fresh = d.ended.elapsed().as_millis() < 300;
                Mark { m: "●", color: if fresh { BEAT_ON } else { BEAT_OFF }, rank: 1 }
            }
            Kind::Ok(_) if tool.probe => Mark { m: "✓", color: GREEN, rank: 1 },
            Kind::Ok(_) => Mark { m: " ", color: FG, rank: 0 },
        },
        _ => Mark { m: " ", color: FG, rank: 0 },
    }
}

fn worst(app: &App, keys: &[(usize, usize)]) -> Option<Mark> {
    keys.iter().map(|&(f, t)| mark(app, f, t)).filter(|m| m.rank >= 2).max_by_key(|m| m.rank)
}

/// The value a row shows: from its first tool that answered.
fn row_value(app: &App, fi: usize) -> (usize, String, u32) {
    let runs = &app.runs[fi];
    if let Some(ti) = runs.iter().position(|r| matches!(&r.last, Some(d) if matches!(d.kind, Kind::Ok(_))))
        && let Some(Kind::Ok(v)) = runs[ti].last.as_ref().map(|d| &d.kind)
    {
        return (ti, v.text.clone(), if v.warn.is_some() { AMBER } else { FG });
    }
    let (text, color) = tool_value(app, fi, 0);
    (0, text, color)
}

fn tool_value(app: &App, fi: usize, ti: usize) -> (String, u32) {
    let r = &app.runs[fi][ti];
    match (&r.phase, &r.last) {
        (_, Some(d)) => match &d.kind {
            Kind::Ok(v) => (v.text.clone(), if v.warn.is_some() { AMBER } else { FG }),
            Kind::Unknown(why) => (why.clone(), AMBER),
            Kind::Failed(why) => (why.clone(), RED),
        },
        (Phase::NotTested, _) => ("not tested · r to test".into(), META),
        (Phase::Queued, _) => ("queued".into(), META),
        (Phase::Running(_), _) => ("running…".into(), META),
        (Phase::Idle, None) => (String::new(), META),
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
    out.push('…');
    out
}

fn pad(s: &str, w: usize) -> String {
    let s = fit(s, w);
    let n = w.saturating_sub(width(&s));
    s + &" ".repeat(n)
}

/// Break `s` into lines of at most `w` columns.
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

fn wrap(s: &str, w: usize) -> Vec<String> {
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

fn fill(buf: &mut Buffer, area: Rect, bg: u32) {
    buf.set_style(area, Style::new().bg(c(bg)));
}

// ---------------------------------------------------------------- layout

const SIDE_W: u16 = 20;
const NARROW: u16 = 64;
const MAX_OUT: usize = 14;
const CARD_MIN: usize = 26;
const CARD_GAP: usize = 2;
const CARD_H: usize = 3;

pub fn draw(f: &mut Frame, app: &mut App) {
    let area = f.area();
    fill(f.buffer_mut(), area, WELL);
    if area.height < 8 || area.width < 24 {
        f.render_widget(Line::styled("1nspector: window too small", st(LABEL)), area);
        return;
    }
    app.hits = Default::default();

    let footer = Rect { x: area.x, y: area.bottom() - 1, width: area.width, height: 1 };
    let body = Rect { height: area.height - 1, ..area };
    app.narrow = area.width < NARROW;
    draw_footer(f, app, footer);

    if area.width < NARROW {
        // Narrow: sections become one row of tabs above the facts.
        let tabs = Rect { height: 1, ..body };
        draw_tabs(f, app, tabs);
        let plane = Rect { y: body.y + 1, height: body.height - 1, ..body };
        fill(f.buffer_mut(), plane, APP);
        let main = Rect { x: plane.x + 1, y: plane.y + 1, width: plane.width.saturating_sub(2), height: plane.height.saturating_sub(1) };
        draw_facts(f, app, main);
    } else {
        let side = Rect { width: SIDE_W, ..body };
        draw_sections(f, app, side);
        let plane = Rect { x: body.x + SIDE_W, width: body.width - SIDE_W, ..body };
        fill(f.buffer_mut(), plane, APP);
        let main = Rect { x: plane.x + 2, y: plane.y + 1, width: plane.width.saturating_sub(4), height: plane.height.saturating_sub(1) };
        draw_facts(f, app, main);
    }
}

fn draw_footer(f: &mut Frame, app: &App, r: Rect) {
    let hints: &[(&str, &str)] = match (app.focus, app.narrow) {
        (Focus::Sidebar, false) => &[("↑↓", "section"), ("→", "cards"), ("r", "re-run section")],
        (Focus::Sidebar, true) => &[("←→", "section"), ("↓", "cards"), ("r", "re-run section")],
        (Focus::Card(_), false) => &[("←→", "card"), ("↑↓", "row"), ("⏎", "open"), ("esc", "sections"), ("r", "re-run")],
        (Focus::Card(_), true) => &[("←→", "card"), ("⏎", "open"), ("esc", "tabs"), ("r", "re-run")],
        (Focus::Open(_), _) => &[("↑↓", "scroll"), ("←→", "other card"), ("⏎", "close"), ("r", "re-run")],
    };
    let mut spans = vec![Span::raw("  ")];
    for (k, t) in hints {
        spans.push(Span::styled(k.to_string(), st(CYAN).add_modifier(Modifier::BOLD)));
        spans.push(Span::styled(format!(" {t}    "), st(META)));
    }
    let key = |k: &'static str| Span::styled(k, st(CYAN).add_modifier(Modifier::BOLD));
    let txt = |t: &'static str| Span::styled(t, st(META));
    let left = Line::from(spans);
    let left_w = left.width() as u16;
    f.render_widget(left, r);
    let right = Line::from(vec![key("q"), txt(" quit  ")]);
    let w = right.width() as u16;
    if r.width > w + left_w {
        f.render_widget(right, Rect { x: r.right() - w, width: w, ..r });
    }
}

fn section_mark(app: &App, s: usize) -> Option<Mark> {
    let keys: Vec<(usize, usize)> =
        app.facts_in(s).into_iter().flat_map(|fi| (0..app.facts[fi].tools.len()).map(move |ti| (fi, ti))).collect();
    worst(app, &keys).filter(|m| m.m != "◌")
}

/// The selected section is a tab on the content plane, joined to it on the right.
fn draw_sections(f: &mut Frame, app: &mut App, r: Rect) {
    let z0 = app.focus == Focus::Sidebar;
    for (i, name) in SECS.iter().enumerate() {
        let y = r.y + 1 + i as u16;
        if y >= r.bottom() {
            break;
        }
        let row = Rect { x: r.x, y, width: r.width, height: 1 };
        let on = i == app.sec;
        if on {
            fill(f.buffer_mut(), row, APP);
        }
        let bar = match (on, z0) {
            (true, true) => Span::styled("▌", st(CYAN)),
            (true, false) => Span::styled("▌", st(META)),
            _ => Span::raw(" "),
        };
        let name_style = match (on, z0) {
            (true, true) => st(HI).add_modifier(Modifier::BOLD),
            (true, false) => st(FG).add_modifier(Modifier::BOLD),
            _ => st(LABEL),
        };
        let m = section_mark(app, i);
        let w = r.width as usize;
        let line = Line::from(vec![
            bar,
            Span::raw("  "),
            Span::styled(pad(name, w.saturating_sub(6)), name_style),
            Span::styled(m.as_ref().map(|m| m.m).unwrap_or(" "), st(m.as_ref().map(|m| m.color).unwrap_or(FG))),
            Span::raw("  "),
        ]);
        f.render_widget(line, row);
        app.hits.sections.push((row, i));
    }
}

fn draw_tabs(f: &mut Frame, app: &mut App, r: Rect) {
    let z0 = app.focus == Focus::Sidebar;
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
        let on = i == app.sec;
        let w = width(&label) as u16;
        if x + w > r.right() {
            break;
        }
        let cell = Rect { x, y: r.y, width: w, height: 1 };
        let style = match (on, z0) {
            (true, true) => st(HI).bg(c(APP)).add_modifier(Modifier::BOLD),
            (true, false) => st(FG).bg(c(APP)).add_modifier(Modifier::BOLD),
            _ => st(LABEL),
        };
        f.render_widget(Span::styled(label, style), cell);
        app.hits.sections.push((cell, i));
        x += w + 1;
    }
}

/// One screen line of the facts area: part of a row of cards, or a line of the open tools.
enum Item {
    Cards { first: usize, line: usize },
    Panel(Line<'static>),
    Gap,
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
        f.render_widget(Line::styled(fit(note, w), st(META)), Rect { height: 1, ..r });
        app.max_scroll = 0;
        return;
    }
    let n = rows.len().max(1);
    let cols = ((w + CARD_GAP) / (CARD_MIN + CARD_GAP)).clamp(1, 4).min(n);
    let card_w = (w - CARD_GAP * (cols - 1)) / cols;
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
            items.push(Item::Gap);
            for l in panel(app, rows[si], w) {
                items.push(Item::Panel(l));
            }
        }
        if has_sel {
            sel_span = (top, items.len() - 1);
        }
    }

    // Scroll the focused card, and as much of its open tools as fits, into view,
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

    app.hits.facts_area = r;
    for (i, item) in items.iter().enumerate().skip(app.scroll).take(h) {
        let y = r.y + (i - app.scroll) as u16;
        match item {
            Item::Gap => {}
            Item::Panel(l) => {
                let row = Rect { x: r.x, y, width: r.width, height: 1 };
                fill(f.buffer_mut(), row, WELL);
                f.render_widget(l.clone(), row);
                // The open card's focus bar runs down the panel's left edge.
                f.buffer_mut()[(r.x, y)].set_symbol("▌").set_fg(c(CYAN));
            }
            Item::Cards { first, line } => {
                for (k, j) in (*first..(*first + cols).min(rows.len())).enumerate() {
                    let x = r.x + (k * (card_w + CARD_GAP)) as u16;
                    let cell = Rect { x, y, width: card_w as u16, height: 1 };
                    let on = j == si;
                    fill(f.buffer_mut(), cell, if on { CARD_SEL } else { CARD });
                    f.render_widget(card_line(app, rows[j], *line, card_w, on), cell);
                    if *line == 0 {
                        let full = Rect { x, y, width: card_w as u16, height: CARD_H as u16 };
                        app.hits.cards.push((full, j));
                    }
                }
            }
        }
    }
    if items.len() > h {
        let pos = r.y + ((app.scroll * (h - 1)) / items.len().saturating_sub(h).max(1)).min(h - 1) as u16;
        let sx = (r.right() + 1).min(f.area().right() - 1);
        f.buffer_mut()[(sx, pos)].set_symbol("▐").set_fg(c(CARD));
    }
}

/// A card: label and mark, then the value over up to two lines, then how many more tools.
fn card_line(app: &App, fi: usize, line: usize, w: usize, on: bool) -> Line<'static> {
    let fact = &app.facts[fi];
    let keys: Vec<(usize, usize)> = (0..fact.tools.len()).map(|ti| (fi, ti)).collect();
    let (main_t, val, val_c) = row_value(app, fi);
    let lead = match (worst(app, &keys), mark(app, fi, main_t)) {
        (Some(wm), m) if wm.rank >= 3 && wm.rank > m.rank => wm,
        (_, m) => m,
    };
    let bar = if on { Span::styled("▌", st(CYAN)) } else { Span::raw(" ") };
    let inner = w.saturating_sub(4);
    let more = if fact.tools.len() > 1 { format!("+{} tools", fact.tools.len() - 1) } else { String::new() };
    let meta_c = if on { LABEL } else { META };
    let label_c = if on { FG } else { LABEL };
    let val_style = if on && val_c == FG { st(HI).add_modifier(Modifier::BOLD) } else { st(val_c) };
    let parts = wrap_words(&val, inner);
    match line {
        0 => {
            let m = lead.m.trim().to_string();
            let gap = inner.saturating_sub(width(fact.name) + width(&m));
            Line::from(vec![
                bar,
                Span::raw(" "),
                Span::styled(fit(fact.name, inner.saturating_sub(2)), st(label_c)),
                Span::raw(" ".repeat(gap)),
                Span::styled(m, st(lead.color)),
            ])
        }
        1 => Line::from(vec![bar, Span::raw(" "), Span::styled(fit(parts.first().map(String::as_str).unwrap_or(""), inner), val_style)]),
        _ => {
            let room = inner.saturating_sub(if more.is_empty() { 0 } else { width(&more) + 2 });
            let rest = if parts.len() > 1 { parts[1..].join(" ") } else { String::new() };
            let rest = fit(&rest, room);
            let gap = inner.saturating_sub(width(&rest) + width(&more));
            Line::from(vec![bar, Span::raw(" "), Span::styled(rest, val_style), Span::raw(" ".repeat(gap)), Span::styled(more, st(meta_c))])
        }
    }
}

/// The open fact's tools: each raw command, what it printed, and how it ended.
fn panel(app: &App, fi: usize, w: usize) -> Vec<Line<'static>> {
    let fact = &app.facts[fi];
    let pad2 = "  ";
    let inner = w.saturating_sub(4).max(10);
    let mut out = vec![Line::raw("")];
    let mut used: Vec<u32> = Vec::new();
    for ti in 0..fact.tools.len() {
        let tool = &fact.tools[ti];
        let name = tool_name(tool.cmd);
        let color = tool_color(name)
            .filter(|c| !used.contains(c))
            .unwrap_or_else(|| *PALETTE.iter().find(|c| !used.contains(c)).unwrap_or(&PALETTE[ti % PALETTE.len()]));
        used.push(color);
        let run = &app.runs[fi][ti];
        let tm = mark(app, fi, ti);
        let meta = match &run.last {
            Some(d) => match d.rc {
                Some(rc) => format!("exit {rc} · {} ms · {}", d.ms, d.at),
                None => format!("{} ms · {}", d.ms, d.at),
            },
            None => String::new(),
        };
        let head_w = 2 + 2 + width(name) + 1 + 2;
        let meta = fit(&meta, w.saturating_sub(head_w + 2));
        let gap = w.saturating_sub(head_w + width(&meta) + 2);
        out.push(Line::from(vec![
            Span::raw(pad2),
            Span::styled("■ ", st(color)),
            Span::styled(name.to_string(), st(color).add_modifier(Modifier::BOLD)),
            Span::raw(" "),
            Span::styled(format!("{:<2}", tm.m.trim()), st(tm.color)),
            Span::raw(" ".repeat(gap)),
            Span::styled(meta, st(META)),
            Span::raw(pad2),
        ]));
        let body = "    ";
        for (k, l) in wrap(&format!("$ {}", tool.cmd), inner - 2).into_iter().enumerate() {
            let l = if k == 0 { l } else { format!("  {l}") };
            out.push(Line::from(vec![Span::raw(body), Span::styled(l, st(LABEL))]));
        }
        match &run.last {
            Some(d) => {
                let text = if !d.out.trim().is_empty() { d.out.trim_end().to_string() } else { d.err.trim_end().to_string() };
                let text_c = if d.out.trim().is_empty() && !d.err.trim().is_empty() { RED } else { FG };
                let text = if text.is_empty() { "(no output)".to_string() } else { text };
                let all = clip(&text, inner - 2);
                let n = all.len();
                for l in all.into_iter().take(MAX_OUT) {
                    out.push(Line::from(vec![Span::raw(body), Span::styled(l, st(text_c))]));
                }
                if n > MAX_OUT {
                    out.push(Line::from(vec![Span::raw(body), Span::styled(format!("… {} more lines", n - MAX_OUT), st(META))]));
                }
                let note = match &d.kind {
                    Kind::Ok(v) => v.warn.as_ref().map(|why| (format!("! {why}"), AMBER)),
                    Kind::Unknown(why) => Some((format!("? {why}"), AMBER)),
                    Kind::Failed(why) if facts::first(&text) == Some(why.trim()) => None,
                    Kind::Failed(why) => Some((format!("✗ {why}"), RED)),
                };
                if let Some((note, nc)) = note {
                    for l in wrap(&note, inner - 2) {
                        out.push(Line::from(vec![Span::raw(body), Span::styled(l, st(nc))]));
                    }
                }
            }
            None => {
                let (v, vc) = tool_value(app, fi, ti);
                out.push(Line::from(vec![Span::raw(body), Span::styled(v, st(vc))]));
            }
        }
        out.push(Line::raw(""));
    }
    out
}
