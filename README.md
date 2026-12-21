<img src="assets/icon.svg" width="96" height="96" alt="">

# twin

Finds functions that already exist in your repo, even when they were written differently.
It runs on your machine: no server, no API, and your code goes nowhere.

Reads TypeScript, JavaScript and Python.

## How it works

<img src="assets/how-it-works.svg" width="100%" alt="A new function is first compared as code, without its name, comments and formatting. If it is an exact copy, twin check reports it and twin guard stops the edit. If not, twin compares what it does with every function in the repo and lists the closest ones, each with a score. twin find does the same for a question, by meaning and by shared words.">

The functions and scores are twin's own output for a small sample repo.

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
      { "matcher": "Write|Edit|MultiEdit", "hooks": [{ "type": "command", "command": "twin advise", "async": true }] }
    ]
  }
}
```

- `twin guard` denies an edit that adds an exact copy. The edit waits for it, so it loads no model and gives up after 1 second.
- `twin advise` runs in the background and tells the agent which functions are closest to the ones it added.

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
