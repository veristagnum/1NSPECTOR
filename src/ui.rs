//! Drawing. One sidebar of sections on the left, one list of facts on the right.

use std::sync::OnceLock;
use std::time::Instant;

use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::app::{App, Kind, Phase, Zone};
use crate::facts::{self, SECS};

// ---------------------------------------------------------------- colours

const BG: u32 = 0x101215;
const FG: u32 = 0xd9dde3;
const HI: u32 = 0xf3f5f8;
const DIM: u32 = 0xa3aab4;
const FAINT: u32 = 0x848b95;
const RULE: u32 = 0x22272e;
const CYAN: u32 = 0x5fafff;
const AMBER: u32 = 0xffb84d;
const RED: u32 = 0xff6b6b;
const GREEN: u32 = 0x5fd7af;
const BEAT_ON: u32 = 0x9fd0ff;
const BEAT_OFF: u32 = 0x3a6a9a;
const SIDE_ON: u32 = 0x1c2a3a;
const SIDE_IDLE: u32 = 0x181c22;
const ROW_ON: u32 = 0x19222d;
const ROW_IDLE: u32 = 0x15191e;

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
        (Phase::Queued, _) => Mark { m: "◌", color: FAINT, rank: 2 },
        (Phase::NotTested, None) => Mark { m: "-", color: FAINT, rank: 0 },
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
        (Phase::NotTested, _) => ("not tested · r to test".into(), FAINT),
        (Phase::Queued, _) => ("queued".into(), FAINT),
        (Phase::Running(_), _) => ("running…".into(), FAINT),
        (Phase::Idle, None) => (String::new(), FAINT),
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
const MAX_OUT: usize = 12;

pub fn draw(f: &mut Frame, app: &mut App) {
    let area = f.area();
    fill(f.buffer_mut(), area, BG);
    if area.height < 6 || area.width < 24 {
        f.render_widget(Line::styled("1nspector: window too small", st(DIM)), area);
        return;
    }
    app.hits = Default::default();

    let footer = Rect { x: area.x, y: area.bottom() - 1, width: area.width, height: 1 };
    let rule = Rect { y: footer.y - 1, height: 1, ..footer };
    let body = Rect { height: area.height - 2, ..area };
    draw_rule(f.buffer_mut(), rule);
    draw_footer(f, footer);

    if area.width < NARROW {
        // Narrow: sections become one row of tabs above the facts.
        let tabs = Rect { x: body.x + 1, y: body.y, width: body.width.saturating_sub(2), height: 1 };
        draw_tabs(f, app, tabs);
        draw_rule(f.buffer_mut(), Rect { y: body.y + 1, height: 1, ..body });
        let main = Rect { x: body.x + 1, y: body.y + 2, width: body.width.saturating_sub(2), height: body.height.saturating_sub(2) };
        draw_facts(f, app, main, 12);
    } else {
        let side = Rect { x: body.x + 1, y: body.y + 1, width: SIDE_W - 2, height: body.height.saturating_sub(1) };
        draw_sections(f, app, side);
        let line = Rect { x: body.x + SIDE_W, y: body.y, width: 1, height: body.height };
        for y in line.y..line.bottom() {
            f.buffer_mut()[(line.x, y)].set_symbol("│").set_fg(c(RULE));
        }
        let main = Rect {
            x: body.x + SIDE_W + 2,
            y: body.y + 1,
            width: body.width.saturating_sub(SIDE_W + 4),
            height: body.height.saturating_sub(1),
        };
        draw_facts(f, app, main, 16);
    }
}

fn draw_rule(buf: &mut Buffer, r: Rect) {
    for x in r.x..r.right() {
        buf[(x, r.y)].set_symbol("─").set_fg(c(RULE));
    }
}

fn draw_footer(f: &mut Frame, r: Rect) {
    let key = |k: &'static str| Span::styled(k, st(CYAN).add_modifier(Modifier::BOLD));
    let txt = |t: &'static str| Span::styled(t, st(DIM));
    let left = Line::from(vec![Span::raw("  "), key("↑↓"), txt(" move    "), key("←→"), txt(" out / in    "), key("r"), txt(" re-run")]);
    f.render_widget(left, r);
    let right = Line::from(vec![key("q"), txt(" quit  ")]);
    let w = right.width() as u16;
    if r.width > w + 40 {
        f.render_widget(right, Rect { x: r.right() - w, width: w, ..r });
    }
}

fn section_mark(app: &App, s: usize) -> Option<Mark> {
    let keys: Vec<(usize, usize)> =
        app.facts_in(s).into_iter().flat_map(|fi| (0..app.facts[fi].tools.len()).map(move |ti| (fi, ti))).collect();
    worst(app, &keys).filter(|m| m.m != "◌")
}

fn draw_sections(f: &mut Frame, app: &mut App, r: Rect) {
    let z0 = app.zone == Zone::Sections;
    for (i, name) in SECS.iter().enumerate() {
        let y = r.y + i as u16;
        if y >= r.bottom() {
            break;
        }
        let row = Rect { x: r.x, y, width: r.width, height: 1 };
        let on = i == app.sec;
        if on {
            fill(f.buffer_mut(), row, if z0 { SIDE_ON } else { SIDE_IDLE });
        }
        let cursor = if on && z0 { "›" } else { " " };
        let name_style = if on { st(HI).add_modifier(Modifier::BOLD) } else { st(DIM) };
        let m = section_mark(app, i);
        let w = r.width as usize;
        let line = Line::from(vec![
            Span::styled(format!(" {cursor} "), st(CYAN)),
            Span::styled(pad(name, w.saturating_sub(6)), name_style),
            Span::styled(m.as_ref().map(|m| m.m).unwrap_or(" "), st(m.as_ref().map(|m| m.color).unwrap_or(FG))),
            Span::raw(" "),
        ]);
        f.render_widget(line, row);
        app.hits.sections.push((row, i));
    }
}

fn draw_tabs(f: &mut Frame, app: &mut App, r: Rect) {
    let z0 = app.zone == Zone::Sections;
    let mut x = r.x;
    for (i, name) in SECS.iter().enumerate() {
        let on = i == app.sec;
        let m = section_mark(app, i);
        let label = match &m {
            Some(m) => format!(" {name} {} ", m.m),
            None => format!(" {name} "),
        };
        let w = width(&label) as u16;
        if x + w > r.right() {
            break;
        }
        let cell = Rect { x, y: r.y, width: w, height: 1 };
        let style = if on { st(HI).bg(c(if z0 { SIDE_ON } else { SIDE_IDLE })).add_modifier(Modifier::BOLD) } else { st(DIM) };
        f.render_widget(Span::styled(label, style), cell);
        app.hits.sections.push((cell, i));
        x += w + 1;
    }
}

struct Out {
    line: Line<'static>,
    row: usize,
    head: bool,
}

fn draw_facts(f: &mut Frame, app: &mut App, r: Rect, name_w: usize) {
    let w = r.width as usize;
    let z1 = app.zone == Zone::Facts;
    let rows = app.facts_in(app.sec);
    let si = app.sel_idx();
    let mut out: Vec<Out> = Vec::new();

    for (j, &fi) in rows.iter().enumerate() {
        let fact = &app.facts[fi];
        let open = app.open[fi];
        let keys: Vec<(usize, usize)> = (0..fact.tools.len()).map(|ti| (fi, ti)).collect();
        let (main_t, val, val_c) = row_value(app, fi);
        let lead = match (worst(app, &keys), mark(app, fi, main_t)) {
            (Some(w), m) if w.rank >= 3 && w.rank > m.rank => w,
            (_, m) => m,
        };
        let more = if fact.tools.len() > 1 && !open { format!("+{}", fact.tools.len() - 1) } else { String::new() };
        let val_w = w.saturating_sub(1 + 3 + name_w + width(&more) + 3);
        let gap = w.saturating_sub(1 + 3 + name_w + width(&fit(&val, val_w)) + width(&more) + 1);
        let on = j == si;
        let val_style = if on && z1 { st(val_c).add_modifier(Modifier::BOLD) } else { st(val_c) };
        out.push(Out {
            line: Line::from(vec![
                Span::raw(" "),
                Span::styled(format!("{:<3}", lead.m), st(lead.color)),
                Span::styled(pad(fact.name, name_w), st(DIM)),
                Span::styled(fit(&val, val_w), val_style),
                Span::raw(" ".repeat(gap)),
                Span::styled(more, st(FAINT)),
                Span::raw(" "),
            ]),
            row: j,
            head: true,
        });

        if open {
            let indent = 4;
            let inner = w.saturating_sub(indent + 2).max(10);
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
                let head_w = indent + 2 + width(name) + 1 + 2;
                let meta = fit(&meta, w.saturating_sub(head_w + 2));
                let gap = w.saturating_sub(head_w + width(&meta) + 1);
                let pre = " ".repeat(indent);
                out.push(Out {
                    line: Line::from(vec![
                        Span::raw(pre.clone()),
                        Span::styled("▪ ", st(color)),
                        Span::styled(name.to_string(), st(color).add_modifier(Modifier::BOLD)),
                        Span::raw(" "),
                        Span::styled(format!("{:<2}", tm.m.trim()), st(tm.color)),
                        Span::raw(" ".repeat(gap)),
                        Span::styled(meta, st(FAINT)),
                        Span::raw(" "),
                    ]),
                    row: j,
                    head: false,
                });
                let body = " ".repeat(indent + 2);
                for (k, l) in wrap(&format!("$ {}", tool.cmd), inner).into_iter().enumerate() {
                    let l = if k == 0 { l } else { format!("  {l}") };
                    out.push(Out { line: Line::from(vec![Span::raw(body.clone()), Span::styled(l, st(DIM))]), row: j, head: false });
                }
                match &run.last {
                    Some(d) => {
                        let text = if !d.out.trim().is_empty() { d.out.trim_end().to_string() } else { d.err.trim_end().to_string() };
                        let text_c = if d.out.trim().is_empty() && !d.err.trim().is_empty() { RED } else { FG };
                        let text = if text.is_empty() { "(no output)".to_string() } else { text };
                        let all = wrap(&text, inner);
                        let n = all.len();
                        for l in all.into_iter().take(MAX_OUT) {
                            out.push(Out {
                                line: Line::from(vec![Span::raw(body.clone()), Span::styled(l, st(text_c))]),
                                row: j,
                                head: false,
                            });
                        }
                        if n > MAX_OUT {
                            out.push(Out {
                                line: Line::from(vec![
                                    Span::raw(body.clone()),
                                    Span::styled(format!("… {} more lines", n - MAX_OUT), st(FAINT)),
                                ]),
                                row: j,
                                head: false,
                            });
                        }
                        let note = match &d.kind {
                            Kind::Ok(v) => v.warn.as_ref().map(|why| (format!("! {why}"), AMBER)),
                            Kind::Unknown(why) => Some((format!("? {why}"), AMBER)),
                            Kind::Failed(why) if facts::first(&text) == Some(why.trim()) => None,
                            Kind::Failed(why) => Some((format!("✗ {why}"), RED)),
                        };
                        if let Some((note, nc)) = note {
                            for l in wrap(&note, inner) {
                                out.push(Out {
                                    line: Line::from(vec![Span::raw(body.clone()), Span::styled(l, st(nc))]),
                                    row: j,
                                    head: false,
                                });
                            }
                        }
                    }
                    None => {
                        let (v, vc) = tool_value(app, fi, ti);
                        out.push(Out { line: Line::from(vec![Span::raw(body.clone()), Span::styled(v, st(vc))]), row: j, head: false });
                    }
                }
                if ti + 1 < fact.tools.len() {
                    out.push(Out { line: Line::raw(""), row: j, head: false });
                }
            }
            out.push(Out { line: Line::raw(""), row: j, head: false });
        }
    }

    // Keep the selected row, and as much of its tools as fits, in view.
    let h = r.height as usize;
    let first = out.iter().position(|o| o.row == si).unwrap_or(0);
    let last = out.iter().rposition(|o| o.row == si).unwrap_or(first);
    if first < app.scroll {
        app.scroll = first;
    } else if last >= app.scroll + h {
        app.scroll = (last + 1 - h).min(first);
    }
    app.scroll = app.scroll.min(out.len().saturating_sub(h));

    app.hits.facts_area = r;
    for (i, o) in out.iter().skip(app.scroll).take(h).enumerate() {
        let y = r.y + i as u16;
        let row = Rect { x: r.x, y, width: r.width, height: 1 };
        if o.row == si {
            fill(f.buffer_mut(), row, if z1 { ROW_ON } else { ROW_IDLE });
        }
        if o.head {
            app.hits.rows.push((y, o.row));
        }
        f.render_widget(o.line.clone(), row);
    }
    if out.len() > h {
        // A thin scroll hint on the right edge.
        let pos = r.y + ((app.scroll * (h - 1)) / out.len().saturating_sub(h).max(1)).min(h - 1) as u16;
        f.buffer_mut()[(r.right(), pos)].set_symbol("▐").set_fg(c(RULE));
    }
}
