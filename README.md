# 1NSPECTOR
A terminal tool with a TUI that lets you inspect system resources without having to remember platform-specific commands.

# Principles

- *PRESENT over TELL*: Show original inputs and outputs by system commands.
- *EASY to UNDERSTAND*: Need the least professional knowledge to understand the outputs.
- *GROW from HUMAN-INTUITIONS*: A naturally growing system alongside actual human feedback.

# Run it

```sh
git clone https://github.com/veristagnum/1nspector.git
cd 1nspector
./1nspector
```

The first run builds the tool with Cargo (about a minute). If Rust is not installed yet, the script offers to install it with [rustup](https://rustup.rs). Later runs start right away and rebuild only when the source changes.

To run it from anywhere: `ln -s "$PWD/1nspector" /usr/local/bin/1nspector`.

| Key | Sections | A card | An open card |
| --- | --- | --- | --- |
| `↑` `↓` | Pick a section | The card above / below | Scroll its tools |
| `←` `→` | Jump to the last / first card | Previous / next card. Past the first or last card, back to the sections | Same, and the open panel follows |
| `Enter` | Go to the first card | Open it: each raw command, its output, exit code and time show below its row | Close it |
| `Esc` | | Back to the sections | Close it |
| `r` | Run the section again | Run this fact again, including its network tests | Same |
| `q` | Quit | Quit | Quit |

In a narrow window the sections become a row of tabs on top: there `←` `→` pick a section and `↓` goes to the cards.

The mouse works too: hovering moves the focus, clicking a card opens or closes it, and the wheel scrolls.

## Services

The Services section shows only what this machine actually has, and leaves out the rest:

- **Linux:** systemd services (running, failed, starting at boot). On systems without systemd, it uses `service --status-all`.
- **macOS:** launchd and Homebrew services.
- **Docker** and **Podman:** the engine, running and stopped containers, and Compose projects.
- **[NVIDIA OpenShell](https://docs.nvidia.com/openshell/):** gateway health, gateways and sandboxes.
- **Windows services**, when run inside WSL, via `powershell.exe`. 1nspector does not run natively on Windows yet.

`./1nspector --plain` runs every check once and prints the results, with `--probe` to include the network tests.

## Marks

| Mark | Meaning |
| --- | --- |
| (blank) | A plain fact, read from the command shown |
| `●` | Live: re-read once a second while its section is on screen |
| `✓` | Actively tested over the network, and it worked |
| `!` | Worth a look |
| `?` | Unknown: the tool is missing, needs permission, or timed out |
| `✗` | The command failed |
| `◌` / `◐` | Queued / running |
| `-` | Not tested yet |
