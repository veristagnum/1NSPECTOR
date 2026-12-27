//! 1NSPECTOR: inspect this machine without remembering platform-specific commands.

mod app;
mod facts;
mod run;
mod ui;

use std::io::{self, Write};
use std::time::Duration;

use ratatui::crossterm::event::{self, DisableMouseCapture, EnableMouseCapture, Event};
use ratatui::crossterm::execute;
use ratatui::crossterm::terminal::SetTitle;

use app::{App, Kind, Phase};
use facts::SECS;

const HELP: &str = "1nspector: inspect this machine without remembering platform-specific commands.

Usage:
  1nspector            open the interactive view
  1nspector --plain    run every check once and print the results
  1nspector --plain --probe
                       also run the network tests that send packets

Keys:
  ↑ ↓     pick a section; on a card, the card above or below; in an open card, scroll
  ← →     walk the cards; past the first or last one, back to the sections
  Enter   open a card to see each raw command and its output, or close it
  Esc     close the card, then go back to the sections
  r       run again (on a card, this also runs its network tests)
  q       quit
";

fn main() -> io::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "-h" || a == "--help") {
        print!("{HELP}");
        return Ok(());
    }
    if args.iter().any(|a| a == "-V" || a == "--version") {
        println!("1nspector {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    if args.iter().any(|a| a == "--plain") {
        return plain(args.iter().any(|a| a == "--probe"));
    }

    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = execute!(io::stdout(), DisableMouseCapture);
        hook(info);
    }));
    let mut terminal = ratatui::init();
    let host = run::run("hostname -s 2>/dev/null || hostname", Duration::from_secs(2)).out.trim().to_string();
    execute!(io::stdout(), EnableMouseCapture, SetTitle(format!("{host} — 1nspector")))?;
    let result = (|| -> io::Result<()> {
        let mut app = App::new();
        app.host = host;
        loop {
            app.tick();
            terminal.draw(|f| ui::draw(f, &mut app))?;
            if event::poll(Duration::from_millis(100))? {
                loop {
                    match event::read()? {
                        Event::Key(k) => app.key(k),
                        Event::Mouse(m) => app.mouse(m),
                        _ => {}
                    }
                    if app.quit || !event::poll(Duration::ZERO)? {
                        break;
                    }
                }
            }
            if app.quit {
                return Ok(());
            }
        }
    })();
    let _ = execute!(io::stdout(), DisableMouseCapture);
    ratatui::restore();
    result
}

/// Run everything once and print one line per tool. Handy over ssh or in a log.
fn plain(probe: bool) -> io::Result<()> {
    let mut app = App::new();
    if probe {
        app.run_probes();
    }
    loop {
        app.tick();
        if !app.busy() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let mut out = io::stdout().lock();
    for (s, sec) in SECS.iter().enumerate() {
        writeln!(out, "{sec}")?;
        for fi in app.facts_in(s) {
            let fact = &app.facts[fi];
            for (ti, tool) in fact.tools.iter().enumerate() {
                let r = &app.runs[fi][ti];
                let (m, v) = match (&r.phase, &r.last) {
                    (_, Some(d)) => match &d.kind {
                        Kind::Ok(v) => (if v.warn.is_some() { "!" } else { " " }, v.text.clone()),
                        Kind::Unknown(w) => ("?", w.clone()),
                        Kind::Failed(w) => ("✗", w.clone()),
                    },
                    (Phase::NotTested, _) => ("-", "not tested (add --probe)".to_string()),
                    _ => (" ", String::new()),
                };
                let name = if ti == 0 { fact.name } else { "" };
                writeln!(out, "  {m} {name:<14} {v:<44} $ {}", tool.cmd)?;
            }
        }
        writeln!(out)?;
    }
    Ok(())
}
