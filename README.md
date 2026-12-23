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

| Key | What it does |
| --- | --- |
| `↑` `↓` | Move within the current column: sections on the left, or the fact cards on the right in reading order |
| `→` / `Enter` | Go into the facts, then open the selected card: its raw commands, output, exit code and time show below its row, and follow the selection |
| `←` / `Esc` | Close the fact, then go back out to the sections |
| `r` | Run again. Inside a fact this also runs its network tests, which send packets and never run on their own |
| `q` | Quit |

The mouse works too: hovering over a column makes the arrow keys act there, and clicking selects or opens.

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
