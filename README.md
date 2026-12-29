<img src="assets/icon.svg" width="96" height="96" alt="">

# twin

Stops AI agents from duplicating code.

When an agent writes a function your repo already has, twin tells it, even when the two were written differently.
It runs on your machine: no server, no API, and your code goes nowhere.

Reads TypeScript, JavaScript and Python.

## How it works

<img src="assets/how-it-works.svg" width="100%" alt="twin stops AI from writing the same code twice. Claude writes a function, prefix_to_mask. The twin hook places it on a map of every function in the repo, where it lands next to dotted_netmask, which does the same job with different code. The hook then tells Claude to use the existing one.">

Run `twin index` once and turn on [the hooks](#with-claude-code). From then on this happens by itself, on every edit Claude makes and every Bash command it runs. An exact copy in an edit is stopped before it is written; one that a Bash command wrote is reported right after.

The picture shows twin's real output on the `requests` library, with the code and the message shortened.

## How long it takes

| What | When it runs | Time |
|---|---|---:|
| `twin guard` | Before each edit and after each Bash command, which wait for it | 0.05 s |
| `twin advise` | After each edit, in the background, and after each Bash command that adds a function | 0.7 s |
| `twin find` | When you ask | 0.7 s |
| `twin check` | When you ask, here with one new function | 0.8 s |
| `twin scan` | When you ask | 0.05 s |
| `twin index`, the first time | Once per repo | 28 s |
| `twin index`, with nothing new | When you ask | 0.05 s |

Median times for twin 0.1.1 on `requests` (624 functions), on a MacBook Air with an Apple M5. On Django (30,345 functions), `twin guard` takes 0.4 s. The first index takes longer the more code there is.

## Use

```sh
./install.sh                      # needs Rust: https://rustup.rs
cd ~/some-repo
twin index                        # once per repo; the first time takes minutes
twin find "format a weekday"      # what do we already have?
twin check                        # what does my branch add that already exists?
twin scan                         # exact copies in the repo, then the closest pairs (--tests: in tests too)
```

On x86-64 Linux with glibc 2.34 or newer (Debian 12, Ubuntu 22.04), there is a build that needs no Rust:

```sh
curl -sSfL https://github.com/Anggel7x/twin/releases/latest/download/twin-linux-x64.tar.gz | tar xz -C ~/.local/bin
```

`--json` prints JSON. `--max-seconds 60` stops embedding after a minute; the next run continues.

A score ranks matches. It is no proof: there is always a closest match, so read the code.

## With Claude Code

In the repo's `.claude/settings.json`:

```json
{
  "hooks": {
    "PreToolUse": [
      { "matcher": "Write|Edit|MultiEdit", "hooks": [{ "type": "command", "command": "twin guard", "timeout": 2 }] }
    ],
    "PostToolUse": [
      { "matcher": "Write|Edit|MultiEdit", "hooks": [{ "type": "command", "command": "twin advise", "async": true }] },
      { "matcher": "Bash", "hooks": [{ "type": "command", "command": "twin guard", "timeout": 2 }, { "type": "command", "command": "twin advise", "timeout": 10 }] }
    ],
    "PostToolUseFailure": [
      { "matcher": "Bash", "hooks": [{ "type": "command", "command": "twin guard", "timeout": 2 }, { "type": "command", "command": "twin advise", "timeout": 10 }] }
    ]
  }
}
```

- `twin guard` denies an edit that adds an exact copy. The edit waits for it, so it loads no model and gives up after 1 second.
- After a Bash command, `twin guard` reports the exact copies the command wrote. What a command will write can't be known beforehand, so it can't stop them.
- `twin advise` tells the agent which functions are closest to the ones it added.

After an edit `twin advise` runs in the background. In a session you type in, Claude Code passes on what it says at your next message; in a `claude -p` run, at the agent's next step. After Bash it runs in the foreground, so the agent hears it at once; a command that added no function waits about 0.1 s. In `claude -p` runs you can make it `async` there too: only advice on the very last command is lost.

After Bash, both look at the repo of the current folder and of each path in the command, in the files changed since the command started. Each function is told once per session, and at most 10 per command.

They leave out code that git brought with a switch, a pull, a merge or a rebase, copies that were there before a rename changed both, and a command that wrote more than 50 source files, such as a codemod. They miss what a command in the background writes later, and a repo that the command names only through a loop variable. `twin check` sees all of it.

Claude Code reads the hooks of the folder a session starts in, and of no other. When you start sessions in a folder above your repos, put the hooks there too.

Both do nothing in a repo without an index, and neither ever fails an edit.

Hooks see code that is already written. To save that work, also tell agents in `CLAUDE.md` to run `twin find "<what it does>"` before writing a helper.

## When a copy is right

- Put `twin: allow <reason>` in a comment right above the function.
- Leave folders out with `.twin.json` in the repo's root: `{ "ignore": ["registry/"] }`.

Pages and routes of Next.js, routes and migrations of Python frameworks, and methods such as `__init__` are never called copies.

## Where things are

| What | Where |
|---|---|
| The model, EmbeddingGemma 2 (Apache 2.0, 207 MB) | `~/.cache/twin/models` |
| One index per repo, shared by its clones and worktrees | `~/.cache/twin/repos` |

An index holds embeddings by the hash of the code they came from. Which functions exist is read from the working copy each time, so an index is never out of date and is safe to delete.

`TWIN_HOME` moves both, `TWIN_MODEL_DIR` only the model. On a Mac, twin uses the GPU, and the CPU when the GPU does not answer within 10 seconds. `TWIN_DEVICE=cpu` leaves the GPU alone.

## Work on it

```sh
cargo test
cargo run --release --example eval -- ~/some-indexed-repo
./release-linux.sh                # the Linux build, in Docker
```

The evaluation hides functions written twice among a real repo's own. Run it before changing the model, the prompts or the ranking.
