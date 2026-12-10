# harness-host

The session host the harnesses share: durable, multi-client sessions of an agent loop
([`am-agent-loop`](https://github.com/Allied-Mastercomputer/zaratul)) served in the session protocol
([`am-session-proto`](https://github.com/Allied-Mastercomputer/bethel)). It names no application; a harness fills its
ports and builds its agents.

## Crates

| Crate | What it is |
|---|---|
| `am-session-host` | `Sessions` (the API) and `LocalSessions` (a session-protocol client per frontend) over a sessions folder |

## What a session does

- **A journal per session** (`<sessions>/<id>/journal.jsonl`): the events clients see, numbered by a consecutive
  `seq` with the time each was told, and the messages the model sees, tagged by place. The model's history is rebuilt
  from it. A tool call is durable before it runs; a journal cut by a crash is repaired on load (a torn last line is
  dropped, a turn cut short is told as failed, open calls get an unknown outcome).
- **Lifecycle**: list (from each session's `meta.json`, without starting it), open over an optional workspace folder,
  rename, pin, delete, resume on first use, fork at a seq, revert to a seq (with the workspace files the session's
  calls changed put back).
- **Clients**: several at once; follow from a seq (a snapshot, then each event and queue change); history pages; a
  detach drops one client's subscriptions only.
- **Driving**: prompts with request ids (a resend runs once); steer into the turn in flight or queue for after it
  (edit, remove, send now, move); retry; cancel; approvals once or for the rest of the session; questions from the
  agent through the `ask` tool; modes (`ask`, `plan`, `auto`).
- **Reports**: a diff per file a call changed, cost from the harness's prices, usage per turn and in total, the
  context measure, unread state, and notices of state changes for a change feed.

## What a harness supplies

- An `AgentMaker`: the model, tools, prompt and per-turn context of a session's agent (`Parts`), and a `Profile`
  (the models a session may pick, the context window, tools allowed in `auto`, the `Pricing`).
- `Ports`: the `Clock`, the `Diff` of a changed file, which workspace files are `Watched`, and `CallHook`s run around
  each call that may write (the host's own hook keeps file pre-images).
- The sessions folder (`Store::at`) and the root workspaces are kept relative to.

## Gate

`nix flake check` (fmt, clippy pedantic with `-D warnings`, rustdoc, tests, ast-grep rules, taplo, cargo-deny and the
names check). Inside amon: `devenv shell`, then `nix flake check` in this folder.

## Licence

MIT or Apache-2.0, at your option.
