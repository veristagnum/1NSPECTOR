//! What 1NSPECTOR knows how to ask, and how to read the answers.
//!
//! Each fact (a row in the UI) has one or more tools. Every tool is a plain
//! shell command that a person could type themselves, plus a small parser
//! that turns its output into a short, human-readable value.

pub const SECS: [&str; 6] = ["System", "CPU", "Memory", "Disk", "Network", "Services"];

const SYSTEM: usize = 0;
const CPU: usize = 1;
const MEMORY: usize = 2;
const DISK: usize = 3;
const NETWORK: usize = 4;
const SERVICES: usize = 5;

/// A value read from a tool's output, with an optional reason to take a look.
#[derive(Clone, Debug)]
pub struct Val {
    pub text: String,
    pub warn: Option<String>,
    /// For a value that is a share of something (disk used, CPU busy): 0 to 1.
    pub meter: Option<f32>,
}

pub type Parse = fn(&str) -> Option<Val>;

pub struct Tool {
    pub cmd: &'static str,
    pub parse: Parse,
    /// Re-run once a second while its section is on screen.
    pub hb: bool,
    /// Sends packets to other machines, so it only runs when asked (r).
    pub probe: bool,
    pub timeout_s: u64,
    /// Exit status 1 with no output is an answer, not a failure (grep, command -v).
    pub none: Option<(&'static str, &'static str)>,
}

impl Tool {
    fn hb(mut self) -> Self {
        self.hb = true;
        self
    }
    fn probe(mut self) -> Self {
        self.probe = true;
        self
    }
    fn none(mut self, value: &'static str, why: &'static str) -> Self {
        self.none = Some((value, why));
        self
    }
}

fn t(cmd: &'static str, parse: Parse) -> Tool {
    Tool { cmd, parse, hb: false, probe: false, timeout_s: 10, none: None }
}

pub struct Fact {
    pub sec: usize,
    pub name: &'static str,
    pub tools: Vec<Tool>,
    /// A shell test: the fact only shows on machines where it succeeds,
    /// so a machine without Docker simply has no Docker cards.
    pub needs: Option<&'static str>,
}

impl Fact {
    fn when(mut self, test: &'static str) -> Self {
        self.needs = Some(test);
        self
    }
}

fn f(sec: usize, name: &'static str, tools: Vec<Tool>) -> Fact {
    Fact { sec, name, tools, needs: None }
}

pub fn all() -> Vec<Fact> {
    let mut facts = if cfg!(target_os = "macos") { mac() } else { linux() };
    facts.extend(anywhere());
    present(facts)
}

/// Keep the facts whose `needs` test passes, checked in one shell run.
fn present(facts: Vec<Fact>) -> Vec<Fact> {
    let script: String = facts.iter().enumerate().filter_map(|(i, f)| f.needs.map(|t| format!("if {t}; then echo {i}; fi\n"))).collect();
    if script.is_empty() {
        return facts;
    }
    let out = crate::run::run(&script, std::time::Duration::from_secs(5)).out;
    let ok: Vec<usize> = out.lines().filter_map(|l| l.trim().parse().ok()).collect();
    facts.into_iter().enumerate().filter(|(i, f)| f.needs.is_none() || ok.contains(i)).map(|(_, f)| f).collect()
}

const HAS_DOCKER: &str = "command -v docker >/dev/null 2>&1";
/// Container cards only make sense when the engine answers.
const DOCKER_UP: &str = "command -v docker >/dev/null 2>&1 && docker info >/dev/null 2>&1";

/// Service managers and container tools that can be on any machine.
fn anywhere() -> Vec<Fact> {
    vec![
        f(SERVICES, "Docker engine", vec![t("docker info --format '{{.ServerVersion}}|{{.ContainersRunning}}|{{.Images}}'", |s| {
            let w: Vec<&str> = first(s)?.split('|').collect();
            ok(format!("v{} · {} running · {} image(s)", w.first()?, w.get(1)?, w.get(2)?))
        })])
        .when(HAS_DOCKER),
        f(SERVICES, "Containers", vec![
            t("docker ps --format '{{.Names}}  {{.Status}}'", containers),
            t("docker ps --all --filter status=exited --format '{{.Names}}  {{.Status}}'", |s| match lines(s).count() {
                0 => ok("none stopped"),
                n => ok(format!("{n} stopped")),
            }),
        ])
        .when(DOCKER_UP),
        f(SERVICES, "Compose", vec![t("docker compose ls", |s| match rows(s) {
            r if r.is_empty() => ok("no projects running"),
            r => ok(format!("{} project(s): {}", r.len(), names(&r, 3))),
        })])
        .when("docker compose version >/dev/null 2>&1 && docker info >/dev/null 2>&1"),
        f(SERVICES, "Podman", vec![t("podman ps --format '{{.Names}}  {{.Status}}'", containers)]).when("command -v podman >/dev/null 2>&1"),
        f(SERVICES, "OpenShell", vec![
            t("openshell status", |s| ok(first(s)?)),
            t("openshell gateway list", |s| match rows(s).len() {
                0 => warn("no gateway registered", "OpenShell has no registered gateway."),
                n => ok(format!("{n} gateway(s)")),
            }),
        ])
        .when("command -v openshell >/dev/null 2>&1"),
        f(SERVICES, "Sandboxes", vec![t("openshell sandbox list", |s| match rows(s) {
            r if r.is_empty() => ok("none"),
            r => ok(format!("{}: {}", r.len(), names(&r, 3))),
        })])
        .when("command -v openshell >/dev/null 2>&1"),
        // Windows services, seen from WSL. 1nspector does not run natively on Windows yet.
        f(SERVICES, "Windows", vec![
            t("powershell.exe -NoProfile -Command \"(Get-Service | Where-Object Status -eq 'Running').Count\"", |s| {
                ok(format!("{} services running", first(s)?))
            }),
            t(
                "powershell.exe -NoProfile -Command \"Get-Service | Where-Object { $_.StartType -eq 'Automatic' -and $_.Status -ne 'Running' } | Select-Object -ExpandProperty Name\"",
                |s| match lines(s).collect::<Vec<_>>() {
                    v if v.is_empty() => ok("every automatic service is running"),
                    v => warn(format!("{} automatic but stopped", v.len()), format!("Set to start automatically but not running: {}", v.join(", "))),
                },
            ),
        ])
        .when("command -v powershell.exe >/dev/null 2>&1"),
    ]
}

// ---------------------------------------------------------------- macOS

fn mac() -> Vec<Fact> {
    vec![
        f(
            SYSTEM,
            "Host name",
            vec![
                t("hostname", |s| ok(first(s)?)),
                t("scutil --get ComputerName", |s| ok(format!("{} · Finder, AirDrop", first(s)?))),
                t("scutil --get LocalHostName", |s| ok(format!("{}.local · Bonjour", first(s)?))),
            ],
        ),
        f(
            SYSTEM,
            "OS",
            vec![
                t("sw_vers", |s| {
                    let name = after(s, "ProductName:")?;
                    let ver = after(s, "ProductVersion:")?;
                    match after(s, "BuildVersion:") {
                        Some(b) => ok(format!("{name} {ver} ({b})")),
                        None => ok(format!("{name} {ver}")),
                    }
                }),
                t("uname -sr", |s| ok(format!("{} · kernel", first(s)?))),
            ],
        ),
        f(
            SYSTEM,
            "Up for",
            vec![
                t("uptime", bsd_uptime),
                t("sysctl -n kern.boottime", |s| {
                    let (_, date) = s.split_once("} ")?;
                    ok(format!("booted {}", squeeze(date)))
                }),
            ],
        ),
        f(SYSTEM, "Time now", vec![t("date '+%a %d %b %H:%M:%S %Z'", clock).hb(), t("sntp -t 2 time.apple.com", sntp).probe()]),
        f(
            CPU,
            "Cores",
            vec![
                t("sysctl -n hw.ncpu", |s| ok(first(s)?)),
                t("sysctl -n hw.perflevel0.physicalcpu hw.perflevel1.physicalcpu", |s| {
                    let mut l = lines(s);
                    let p = l.next()?;
                    let e = l.next()?;
                    ok(format!("{p} performance + {e} efficiency"))
                }),
            ],
        ),
        f(
            CPU,
            "Load",
            vec![
                t("sysctl -n vm.loadavg", |s| {
                    let s = s.trim().trim_start_matches('{').trim_end_matches('}');
                    loadavg(s)
                })
                .hb(),
            ],
        ),
        f(
            CPU,
            "Usage",
            vec![
                t("top -l 2 -n 0 -s 1 | grep 'CPU usage' | tail -1", |s| {
                    let user = num_before(s, "% user")?;
                    let sys = num_before(s, "% sys")?;
                    let idle = num_before(s, "% idle")?;
                    usage(100.0 - idle, user, sys)
                }),
                t("ps -A -o %cpu= | awk '{s+=$1} END {print s}'", |s| {
                    let n: f64 = first(s)?.parse().ok()?;
                    ok(format!("{n:.0}% summed over all cores"))
                })
                .hb(),
            ],
        ),
        f(
            MEMORY,
            "Installed",
            vec![t("sysctl -n hw.memsize", |s| {
                let b: f64 = first(s)?.parse().ok()?;
                ok(gib(b))
            })],
        ),
        f(
            MEMORY,
            "In use",
            vec![
                t("vm_stat", |s| {
                    let page: f64 = s.split("page size of ").nth(1)?.split_whitespace().next()?.parse().ok()?;
                    let pages = |k: &str| -> Option<f64> { after(s, k)?.trim_end_matches('.').parse().ok() };
                    let used =
                        pages("Pages active:")? + pages("Pages wired down:")? + pages("Pages occupied by compressor:").unwrap_or(0.0);
                    ok(format!("{} active + wired + compressed", gib(used * page)))
                })
                .hb(),
                t("top -l 1 -n 0 | grep PhysMem", |s| ok(after(s, "PhysMem:")?.trim_end_matches('.').to_string())),
            ],
        ),
        f(
            MEMORY,
            "Swap",
            vec![
                t("sysctl -n vm.swapusage", |s| {
                    let total = size(s.split("total = ").nth(1)?.split_whitespace().next()?)?;
                    let used = size(s.split("used = ").nth(1)?.split_whitespace().next()?)?;
                    swap(used, total)
                })
                .hb(),
            ],
        ),
        f(
            DISK,
            "System disk",
            vec![
                t("df -h /System/Volumes/Data", df),
                t("diskutil info / | grep 'Container Free Space'", |s| {
                    let v = after(s, "Container Free Space:")?;
                    let v = v.split('(').next()?.trim();
                    ok(format!("{v} incl. purgeable"))
                }),
            ],
        ),
        f(
            DISK,
            "Last backup",
            vec![
                t("tmutil latestbackup", |s| {
                    let path = first(s)?;
                    let name = path.rsplit('/').next()?;
                    let stem = name.split('.').next()?;
                    ok(backup_stamp(stem).unwrap_or_else(|| stem.to_string()))
                }),
                t("tmutil destinationinfo", |s| {
                    if s.contains("No destinations") {
                        return warn("no backup disk set up", "Time Machine has no backup disk, so nothing is being backed up.");
                    }
                    ok(format!("to {}", after(s, "Name")?.trim_start_matches(':').trim()))
                }),
            ],
        ),
        f(
            NETWORK,
            "Address",
            vec![
                t("ipconfig getifaddr en0", |s| ok(format!("{} · en0", first(s)?))),
                t("ifconfig en0", |s| {
                    let mtu = s.split("mtu ").nth(1)?.split_whitespace().next()?;
                    match after(s, "status:") {
                        Some(st) => ok(format!("MTU {mtu} · {st}")),
                        None => ok(format!("MTU {mtu}")),
                    }
                }),
            ],
        ),
        f(
            NETWORK,
            "Gateway",
            vec![
                t("route -n get default", |s| {
                    let gw = after(s, "gateway:")?;
                    match after(s, "interface:") {
                        Some(i) => ok(format!("{gw} · via {i}")),
                        None => ok(gw),
                    }
                }),
                t("arp -n $(route -n get default | awk '/gateway:/ {print $2}')", |s| {
                    let mac = s.split(" at ").nth(1)?.split_whitespace().next()?;
                    if mac.contains("incomplete") {
                        return warn("no answer on the local network", "The gateway did not answer an ARP request.");
                    }
                    ok(format!("seen at {mac}"))
                }),
                t("ping -c 3 -W 1000 $(route -n get default | awk '/gateway:/ {print $2}')", ping).probe(),
            ],
        ),
        f(
            NETWORK,
            "DNS",
            vec![
                t("scutil --dns | awk '/nameserver/ {print $3}' | sort -u", |s| {
                    let all: Vec<&str> = lines(s).collect();
                    if all.is_empty() {
                        return warn("none configured", "No DNS servers are set, so names will not resolve.");
                    }
                    ok(format!("configured {}", all.join(", ")))
                }),
                t("dig www.apple.com", dig).probe(),
            ],
        ),
        f(
            NETWORK,
            "Internet",
            vec![
                t("ping -c 3 -W 1000 1.1.1.1", ping).probe(),
                t("dig +short www.apple.com", dig_short).probe(),
                t("nc -z -G 3 www.apple.com 443", |_| ok("TCP 443 open")).probe(),
                t("curl -sS -o /dev/null -m 8 -w '%{http_code} %{time_total}s' https://www.apple.com", curl).probe(),
            ],
        ),
        f(
            SERVICES,
            "launchd",
            vec![t("launchctl list", |s| {
                let r = rows(s);
                let running = r.iter().filter(|l| l.split_whitespace().next().is_some_and(|p| p != "-")).count();
                ok(format!("{running} running · {} loaded", r.len()))
            })],
        ),
        f(SERVICES, "Homebrew", vec![t("brew services list", brew_services)]).when("command -v brew >/dev/null 2>&1"),
    ]
}

// ---------------------------------------------------------------- Linux

fn linux() -> Vec<Fact> {
    vec![
        f(
            SYSTEM,
            "Host name",
            vec![t("hostname", |s| ok(first(s)?)), t("hostnamectl --static", |s| ok(format!("{} · static name", first(s)?)))],
        ),
        f(
            SYSTEM,
            "OS",
            vec![
                t(". /etc/os-release && echo \"$PRETTY_NAME\"", |s| ok(first(s)?)),
                t("uname -sr", |s| ok(format!("{} · kernel", first(s)?))),
            ],
        ),
        f(
            SYSTEM,
            "Up for",
            vec![
                t("uptime -p", |s| {
                    let s = first(s)?.trim_start_matches("up ");
                    let parts: Vec<String> = s
                        .split(',')
                        .map(|p| {
                            p.trim().replace(" hours", " h").replace(" hour", " h").replace(" minutes", " min").replace(" minute", " min")
                        })
                        .filter(|p| !p.is_empty())
                        .take(2)
                        .collect();
                    ok(parts.join(" "))
                }),
                t("who -b", |s| ok(format!("booted {}", squeeze(after(s, "system boot")?)))),
            ],
        ),
        f(
            SYSTEM,
            "Time now",
            vec![
                t("date '+%a %d %b %H:%M:%S %Z'", clock).hb(),
                t("timedatectl show -p NTPSynchronized --value", |s| match first(s)? {
                    "yes" => ok("synced by NTP"),
                    _ => warn("not synced", "The clock is not synced with a time server, so it may drift."),
                }),
            ],
        ),
        f(CPU, "Cores", vec![t("nproc", |s| ok(first(s)?)), t("lscpu | grep '^CPU(s):'", |s| ok(after(s, "CPU(s):")?))]),
        f(CPU, "Load", vec![t("cat /proc/loadavg", loadavg).hb()]),
        f(
            CPU,
            "Usage",
            vec![
                t("top -bn2 -d0.5 | grep '%Cpu' | tail -1", |s| {
                    let user = num_before(s, " us")?;
                    let sys = num_before(s, " sy")?;
                    let idle = num_before(s, " id")?;
                    usage(100.0 - idle, user, sys)
                }),
                t("mpstat 1 1", |s| {
                    let line = s.lines().rfind(|l| l.contains(" all "))?;
                    let idle: f64 = line.split_whitespace().last()?.parse().ok()?;
                    ok(format!("{:.0}% busy", 100.0 - idle))
                }),
            ],
        ),
        f(
            MEMORY,
            "Installed",
            vec![
                t("grep MemTotal /proc/meminfo", |s| {
                    let kb: f64 = after(s, "MemTotal:")?.split_whitespace().next()?.parse().ok()?;
                    ok(gib(kb * 1024.0))
                }),
                t("free -h | sed -n 2p", |s| ok(format!("{} available", unit(s.split_whitespace().nth(6)?)))),
            ],
        ),
        f(
            MEMORY,
            "In use",
            vec![
                t("free -b | sed -n 2p", |s| {
                    let w: Vec<f64> = s.split_whitespace().skip(1).filter_map(|x| x.parse().ok()).collect();
                    let (total, used) = (*w.first()?, *w.get(1)?);
                    metered(ok(format!("{} / {} ({:.0}%)", gib(used), gib(total), used / total * 100.0)), used / total)
                })
                .hb(),
                t("grep MemAvailable /proc/meminfo", |s| {
                    let kb: f64 = after(s, "MemAvailable:")?.split_whitespace().next()?.parse().ok()?;
                    ok(format!("{} available", gib(kb * 1024.0)))
                })
                .hb(),
            ],
        ),
        f(
            MEMORY,
            "Swap",
            vec![
                t("swapon --show --noheadings", |s| {
                    let Some(l) = first(s) else { return ok("no swap") };
                    let w: Vec<&str> = l.split_whitespace().collect();
                    ok(format!("{} at {}", unit(w.get(2)?), w.first()?))
                }),
                t("free -b | grep Swap", |s| {
                    let w: Vec<f64> = s.split_whitespace().skip(1).filter_map(|x| x.parse().ok()).collect();
                    swap(*w.get(1)?, *w.first()?)
                }),
            ],
        ),
        f(DISK, "System disk", vec![t("df -h /", df)]),
        f(
            DISK,
            "Last backup",
            vec![
                t("command -v restic borg rsnapshot timeshift duplicity", |s| {
                    let names: Vec<&str> = lines(s).map(|l| l.rsplit('/').next().unwrap_or(l)).collect();
                    ok(format!("installed: {}", names.join(", ")))
                })
                .none("no backup tool found", "None of restic, borg, rsnapshot, timeshift or duplicity is installed."),
                t("systemctl list-timers --all --no-pager | grep -iE 'backup|restic|borg|snapper|timeshift'", |s| {
                    ok(format!("{} backup timer(s)", lines(s).count()))
                })
                .none("no backup timer", "No scheduled backup job was found."),
            ],
        ),
        f(
            NETWORK,
            "Address",
            vec![
                t("ip -4 -br addr show scope global", |s| {
                    let w: Vec<&str> = first(s)?.split_whitespace().collect();
                    ok(format!("{} · {}", w.get(2)?, w.first()?))
                }),
                t("ip route get 1.1.1.1", |s| {
                    let src = word_after(s, "src")?;
                    match word_after(s, "dev") {
                        Some(d) => ok(format!("src {src} · dev {d}")),
                        None => ok(format!("src {src}")),
                    }
                }),
            ],
        ),
        f(
            NETWORK,
            "Gateway",
            vec![
                t("ip route show default", |s| {
                    let Some(gw) = word_after(s, "via") else {
                        return warn("no default route", "Without a default route this machine cannot reach other networks.");
                    };
                    match word_after(s, "dev") {
                        Some(d) => ok(format!("{gw} · dev {d}")),
                        None => ok(gw),
                    }
                }),
                t("ip neigh show $(ip route show default | awk '{print $3; exit}')", |s| {
                    let l = first(s)?;
                    let state = l.split_whitespace().last()?;
                    let text = match word_after(l, "lladdr") {
                        Some(m) => format!("{state} · {m}"),
                        None => state.to_string(),
                    };
                    if state == "FAILED" || state == "INCOMPLETE" {
                        return warn(text, "The gateway did not answer on the local network.");
                    }
                    ok(text)
                }),
                t("ping -c 3 -W 1 $(ip route show default | awk '{print $3; exit}')", ping).probe(),
            ],
        ),
        f(
            NETWORK,
            "DNS",
            vec![
                t("resolvectl dns", |s| {
                    let all: Vec<&str> =
                        s.lines().filter_map(|l| l.split_once(':').map(|(_, v)| v.trim())).filter(|v| !v.is_empty()).collect();
                    if all.is_empty() {
                        return warn("none configured", "No DNS servers are set, so names will not resolve.");
                    }
                    ok(format!("configured {}", all.join(", ")))
                }),
                t("grep '^nameserver' /etc/resolv.conf", |s| {
                    let all: Vec<&str> = lines(s).filter_map(|l| l.split_whitespace().nth(1)).collect();
                    ok(format!("resolv.conf: {}", all.join(", ")))
                })
                .none("none in resolv.conf", "/etc/resolv.conf lists no nameserver."),
                t("dig www.apple.com", dig).probe(),
            ],
        ),
        f(
            NETWORK,
            "Internet",
            vec![
                t("ping -c 3 -W 1 1.1.1.1", ping).probe(),
                t("dig +short www.apple.com", dig_short).probe(),
                t("nc -z -w 3 www.apple.com 443", |_| ok("TCP 443 open")).probe(),
                t("curl -sS -o /dev/null -m 8 -w '%{http_code} %{time_total}s' https://www.apple.com", curl).probe(),
            ],
        ),
        f(
            SERVICES,
            "Running",
            vec![t("systemctl list-units --type=service --state=running --no-pager --no-legend --plain", |s| {
                let r: Vec<&str> = lines(s).collect();
                ok(format!("{} services", r.len()))
            })],
        )
        .when(SYSTEMD),
        f(
            SERVICES,
            "Failed",
            vec![t("systemctl list-units --type=service --state=failed --no-pager --no-legend --plain", |s| {
                let r: Vec<&str> = lines(s).collect();
                if r.is_empty() {
                    return ok("none");
                }
                let n: Vec<&str> = r.iter().filter_map(|l| l.split_whitespace().next()).map(|u| u.trim_end_matches(".service")).collect();
                warn(format!("{}: {}", n.len(), n.join(", ")), "These services stopped with an error.")
            })],
        )
        .when(SYSTEMD),
        f(
            SERVICES,
            "Start at boot",
            vec![t("systemctl list-unit-files --type=service --state=enabled --no-pager --no-legend", |s| {
                ok(format!("{} services", lines(s).count()))
            })],
        )
        .when(SYSTEMD),
        f(
            SERVICES,
            "Services",
            vec![t("service --status-all", |s| {
                let up = s.lines().filter(|l| l.contains("[ + ]")).count();
                let down = s.lines().filter(|l| l.contains("[ - ]")).count();
                ok(format!("{up} running · {down} stopped"))
            })],
        )
        .when("command -v service >/dev/null 2>&1 && [ ! -d /run/systemd/system ]"),
    ]
}

// ---------------------------------------------------------------- readers

const SYSTEMD: &str = "[ -d /run/systemd/system ]";

/// Output rows without a header line ("NAME …", "PID …", "Name …").
fn rows(s: &str) -> Vec<&str> {
    let mut l: Vec<&str> = lines(s).collect();
    if l.first().is_some_and(|h| {
        let w = h.split_whitespace().next().unwrap_or("");
        w.len() > 1 && (w.chars().all(|c| c.is_ascii_uppercase()) || ["Name", "PID"].contains(&w))
    }) {
        l.remove(0);
    }
    l
}

/// The first word of up to `n` rows, then "…" if there are more.
fn names(rows: &[&str], n: usize) -> String {
    let mut out: Vec<&str> = rows.iter().take(n).filter_map(|r| r.split_whitespace().next()).collect();
    if rows.len() > n {
        out.push("…");
    }
    out.join(", ")
}

fn containers(s: &str) -> Option<Val> {
    let r: Vec<&str> = lines(s).collect();
    if r.is_empty() {
        return ok("none running");
    }
    let bad: Vec<&str> =
        r.iter().filter(|l| l.contains("(unhealthy)") || l.contains("Restarting")).filter_map(|l| l.split_whitespace().next()).collect();
    let text = format!("{} running: {}", r.len(), names(&r, 3));
    if !bad.is_empty() {
        return warn(text, format!("Unhealthy or restarting: {}", bad.join(", ")));
    }
    ok(text)
}

fn brew_services(s: &str) -> Option<Val> {
    let r = rows(s);
    let status = |l: &&str| l.split_whitespace().nth(1).unwrap_or("").to_string();
    let started = r.iter().filter(|l| status(l) == "started").count();
    let errors: Vec<&str> = r.iter().filter(|l| status(l) == "error").filter_map(|l| l.split_whitespace().next()).collect();
    let text = format!("{started} started · {} known", r.len());
    if !errors.is_empty() {
        return warn(text, format!("Failed to start: {}", errors.join(", ")));
    }
    ok(text)
}

fn ok(s: impl Into<String>) -> Option<Val> {
    Some(Val { text: s.into(), warn: None, meter: None })
}

fn warn(s: impl Into<String>, why: impl Into<String>) -> Option<Val> {
    Some(Val { text: s.into(), warn: Some(why.into()), meter: None })
}

/// The same value, drawn with a meter filled to `share` (0 to 1).
fn metered(v: Option<Val>, share: f64) -> Option<Val> {
    v.map(|v| Val { meter: Some(share.clamp(0.0, 1.0) as f32), ..v })
}

fn lines(s: &str) -> impl Iterator<Item = &str> {
    s.lines().map(str::trim).filter(|l| !l.is_empty())
}

pub fn first(s: &str) -> Option<&str> {
    lines(s).next()
}

pub fn last(s: &str) -> Option<&str> {
    lines(s).last()
}

/// The rest of the first line that contains `key`.
fn after<'a>(s: &'a str, key: &str) -> Option<&'a str> {
    s.lines().find_map(|l| l.find(key).map(|i| l[i + key.len()..].trim())).filter(|v| !v.is_empty())
}

/// The whitespace-separated word that follows `key`.
fn word_after<'a>(s: &'a str, key: &str) -> Option<&'a str> {
    let mut w = s.split_whitespace();
    while let Some(x) = w.next() {
        if x == key {
            return w.next();
        }
    }
    None
}

fn squeeze(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The number that ends right before `key`, as in "12.5% user".
fn num_before(s: &str, key: &str) -> Option<f64> {
    let head = &s[..s.find(key)?];
    let start = head.char_indices().rev().find(|(_, c)| !(c.is_ascii_digit() || *c == '.')).map(|(i, c)| i + c.len_utf8()).unwrap_or(0);
    head[start..].parse().ok()
}

fn gib(bytes: f64) -> String {
    let g = bytes / 1_073_741_824.0;
    if g >= 10.0 || (g - g.round()).abs() < 0.05 { format!("{g:.0} GiB") } else { format!("{g:.1} GiB") }
}

/// "41Gi" → "41 GiB", "6.6G" → "6.6 GiB".
fn unit(s: &str) -> String {
    let n = s.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    let u = &s[n.len()..];
    let u = match u.trim_end_matches('i').trim_end_matches('B') {
        "K" => "KiB",
        "M" => "MiB",
        "G" => "GiB",
        "T" => "TiB",
        "" => "B",
        x => x,
    };
    format!("{n} {u}")
}

/// "1840.25M" → bytes.
fn size(s: &str) -> Option<f64> {
    let n = s.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    let v: f64 = n.parse().ok()?;
    let m = match &s[n.len()..] {
        "K" => 1024.0,
        "M" => 1_048_576.0,
        "G" => 1_073_741_824.0,
        _ => 1.0,
    };
    Some(v * m)
}

fn bsd_uptime(s: &str) -> Option<Val> {
    let rest = &s[s.find("up ")? + 3..];
    let end = match rest.find(" user") {
        Some(e) => rest[..e].rfind(',').unwrap_or(e),
        None => rest.find(", load").unwrap_or(rest.len()),
    };
    let mut out = Vec::new();
    for part in rest[..end].split(',').map(str::trim).filter(|p| !p.is_empty()) {
        if let Some((h, m)) = part.split_once(':') {
            let h: u32 = h.trim().parse().ok()?;
            let m: u32 = m.trim().parse().ok()?;
            if h > 0 {
                out.push(format!("{h} h"));
            }
            if m > 0 || h == 0 {
                out.push(format!("{m} min"));
            }
        } else {
            let mut w = part.split_whitespace();
            let n = w.next()?;
            let u = w.next().unwrap_or("");
            let u = if u.starts_with("day") {
                if n == "1" { "day" } else { "days" }
            } else if u.starts_with("hr") {
                "h"
            } else if u.starts_with("min") {
                "min"
            } else if u.starts_with("sec") {
                "s"
            } else {
                u
            };
            out.push(format!("{n} {u}"));
        }
    }
    out.truncate(2);
    if out.is_empty() { None } else { ok(out.join(" ")) }
}

/// "Wed 23 Dec 09:31:29 UTC" → the time first, then the day.
fn clock(s: &str) -> Option<Val> {
    let line = first(s)?;
    match line.split_whitespace().collect::<Vec<_>>()[..] {
        [day, date, month, time, zone] => ok(format!("{time} {zone} · {day} {date} {month}")),
        _ => ok(line),
    }
}

fn sntp(s: &str) -> Option<Val> {
    let secs: f64 = first(s)?.split_whitespace().next()?.parse().ok()?;
    let ms = secs * 1000.0;
    let text = format!("off by {ms:+.0} ms vs time.apple.com");
    if ms.abs() > 2000.0 {
        return warn(text, "The clock is more than 2 s off. Certificates and login codes can fail.");
    }
    ok(text)
}

fn loadavg(s: &str) -> Option<Val> {
    let w: Vec<&str> = s.split_whitespace().take(3).collect();
    if w.len() < 3 {
        return None;
    }
    ok(format!("{}  {}  {} · over 1, 5, 15 min", w[0], w[1], w[2]))
}

fn usage(busy: f64, user: f64, sys: f64) -> Option<Val> {
    let text = format!("{busy:.0}% busy · user {user:.0}% · system {sys:.0}%");
    let v = if busy > 90.0 { warn(text, "The CPU is almost fully busy.") } else { ok(text) };
    metered(v, busy / 100.0)
}

fn swap(used: f64, total: f64) -> Option<Val> {
    if total <= 0.0 {
        return ok("no swap");
    }
    if used <= 0.0 {
        return metered(ok(format!("none used of {}", gib(total))), 0.0);
    }
    let text = format!("{} / {} used", gib(used), gib(total));
    let v = if used / total > 0.5 { warn(text, "Over half of swap is in use: memory was tight recently.") } else { ok(text) };
    metered(v, used / total)
}

fn df(s: &str) -> Option<Val> {
    let w: Vec<&str> = s.lines().nth(1)?.split_whitespace().collect();
    let avail = unit(w.get(3)?);
    let pct = w.get(4)?;
    let n: f64 = pct.trim_end_matches('%').parse().ok()?;
    let text = format!("{avail} free · {pct} used");
    let v = if n >= 90.0 {
        warn(text, "Less than a tenth is free. Updates and swap need space, and can fail when the disk is this full.")
    } else {
        ok(text)
    };
    metered(v, n / 100.0)
}

/// "2026-12-20-101010" → "2026-12-20 10:10".
fn backup_stamp(s: &str) -> Option<String> {
    let (date, time) = (s.get(..10)?, s.get(11..15)?);
    if !time.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some(format!("{date} {}:{}", &time[..2], &time[2..]))
}

fn ping(s: &str) -> Option<Val> {
    let line = s.lines().find(|l| l.contains("packets transmitted"))?;
    let nums: Vec<&str> = line.split(',').filter_map(|p| p.split_whitespace().next()).collect();
    let (tx, rx) = (nums.first()?, nums.get(1)?);
    match s.lines().find(|l| l.contains("min/avg/max")) {
        Some(rtt) => {
            let avg = rtt.split('=').nth(1)?.trim().split('/').nth(1)?;
            ok(format!("{rx}/{tx} replies · {avg} ms"))
        }
        None => ok(format!("{rx}/{tx} replies")),
    }
}

fn dig(s: &str) -> Option<Val> {
    let ms = after(s, "Query time:")?.split_whitespace().next()?;
    match after(s, "SERVER:") {
        Some(srv) => ok(format!("answered by {} in {ms} ms", srv.split('#').next()?)),
        None => ok(format!("answered in {ms} ms")),
    }
}

fn dig_short(s: &str) -> Option<Val> {
    match last(s) {
        Some(ip) => ok(format!("resolves to {ip}")),
        None => warn("no answer", "The name did not resolve to an address."),
    }
}

fn curl(s: &str) -> Option<Val> {
    let mut w = first(s)?.split_whitespace();
    let code = w.next()?;
    let secs: f64 = w.next()?.trim_end_matches('s').parse().ok()?;
    let text = format!("HTTP {code} · {secs:.2} s");
    if code.starts_with('4') || code.starts_with('5') || code == "000" {
        return warn(text, "The server answered, but not with a page.");
    }
    ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readers() {
        assert_eq!(bsd_uptime("23:24  up 7 days,  4:09, 2 users, load averages: 2.41 2.10 1.98").unwrap().text, "7 days 4 h");
        assert_eq!(bsd_uptime("9:01  up 14 mins, 1 user, load averages: 1 1 1").unwrap().text, "14 min");
        assert_eq!(bsd_uptime("9:01  up 3:05, 1 user, load averages: 1 1 1").unwrap().text, "3 h 5 min");
        assert_eq!(num_before("CPU usage: 12.5% user, 8.25% sys, 79.3% idle", "% sys"), Some(8.25));
        assert_eq!(unit("41Gi"), "41 GiB");
        assert_eq!(unit("6.6G"), "6.6 GiB");
        let d = df("Filesystem Size Used Avail Capacity iused ifree %iused Mounted on\n/dev/disk3s5 460Gi 412Gi 41Gi 91% 3.1M 430M 1% /System/Volumes/Data").unwrap();
        assert_eq!(d.text, "41 GiB free · 91% used");
        assert!(d.warn.is_some());
        let p = ping("3 packets transmitted, 3 packets received, 0.0% packet loss\nround-trip min/avg/max/stddev = 11.2/12.4/13.9/1.1 ms")
            .unwrap();
        assert_eq!(p.text, "3/3 replies · 12.4 ms");
        let p = ping("3 packets transmitted, 3 received, 0% packet loss, time 2003ms\nrtt min/avg/max/mdev = 0.311/0.402/0.512/0.083 ms")
            .unwrap();
        assert_eq!(p.text, "3/3 replies · 0.402 ms");
        assert_eq!(swap(1840.25 * 1_048_576.0, 3072.0 * 1_048_576.0).unwrap().text, "1.8 GiB / 3 GiB used");
        assert_eq!(backup_stamp("2026-12-20-101010").unwrap(), "2026-12-20 10:10");
        assert_eq!(curl("200 0.312s").unwrap().text, "HTTP 200 · 0.31 s");
        assert_eq!(word_after("default via 10.0.0.1 dev eth0 proto dhcp", "via"), Some("10.0.0.1"));
        assert_eq!(rows("NAME STATUS\nweb Up\n").len(), 1);
        assert_eq!(rows("PID\tStatus\tLabel\n-\t0\tcom.a\n412\t0\tcom.b\n").len(), 2);
        assert_eq!(containers("web  Up 2 hours\ndb  Up 3 hours (unhealthy)\n").unwrap().warn.unwrap(), "Unhealthy or restarting: db");
        let b = brew_services("Name Status User File\npostgresql@16 started veris ~/x.plist\nredis error veris ~/y.plist\n").unwrap();
        assert_eq!(b.text, "1 started · 2 known");
        assert!(b.warn.is_some());
    }
}
