# sefirah

The host side the harnesses share: the session host, durable, multi-client sessions of an agent loop
([`am-agent-loop`](https://github.com/Allied-Mastercomputer/zaratul)) served in the session protocol
([`am-session-proto`](https://github.com/Allied-Mastercomputer/bethel)). It names no application; a harness fills its
ports and builds its agents. Around it, the server of a harness API and the session methods served by it.

## Crates

| Crate | What it is |
|---|---|
| `am-session-host` | `Sessions` (the API) and `LocalSessions` (a session-protocol client per frontend) over a sessions folder. A session's turns run on an API model through the host's own loop, or on the Claude Code program and the person's own login; a chat may move between the two, and its journal is the record either way |
| `am-session-mcp` | The person's MCP servers for a session's agent: `mcpServers` files from the person's own to the project's, stdio and HTTP servers, their tools offered as `mcp__<server>__<tool>` |
| `am-session-tools` | The tools of a session served to a program that runs its turns: MCP over local HTTP, one address and token per turn, calls that wait as long as a person takes to approve them |
| `am-session-serve` | The `harness/session/*` methods of a harness API ([`am-session-api`](https://github.com/Allied-Mastercomputer/bethel)) served by `Sessions`: `register` adds every handler to a host router; a harness names its workspaces and reads attached units through the `Workspaces` port |
| `am-model-serve` | The `harness/model/*` methods of a harness API ([`am-model-api`](https://github.com/Allied-Mastercomputer/bethel)): runners, profiles, routes and effort read from the harness's own settings files and written back into them, checked first and with their comments kept. A harness gives its files, kinds of work and drivers through the `ModelConfig` port |
| `am-project-serve` | The `harness/project/*` methods of a harness API ([`am-project-api`](https://github.com/Allied-Mastercomputer/bethel)): the projects of this machine over the harness's registry, opened, listed and forgotten, and trusted only after a review of the settings that start a program. A harness gives its project file, its settings files and the settings that need trust through the `ProjectHost` port |
| `am-settings-serve` | The `harness/settings/*` methods of a harness API ([`am-settings-api`](https://github.com/Allied-Mastercomputer/bethel)): the settings a harness declares, read from its own files with the layer that sets each, and changed or reset together, checked on the whole configuration first and with comments kept. A harness gives its layers, declarations, defaults and check through the `SettingsHost` port |
| `am-run-serve` | The `harness/run/*` methods of a harness API ([`am-run-api`](https://github.com/Allied-Mastercomputer/bethel)): runs listed over every workspace, read, stopped and resumed, and followed with one look at a time for all who watch the same one. A harness gives its runs, a cheap stamp that says when one may have moved, and the two commands through the `RunHost` port |
| `am-changes-serve` | The `harness/changes/follow` stream of a harness API ([`am-changes-api`](https://github.com/Allied-Mastercomputer/bethel)): which run, session, settings or project changed, found with one look at a time for all who follow and none while no one does, and marked so that whoever comes back knows whether anything was missed. A harness gives its runs, its registry, the files of its settings and its own changes through the `ChangeHost` port |
| `am-search-serve` | The `harness/search/query` method of a harness API ([`am-search-api`](https://github.com/Allied-Mastercomputer/bethel)): what a workspace holds, found by name while a person types, each kind with its own limit and the exact name first. A harness gives its hits through the `SearchHost` port, and may find them with `Names`, a matcher that ignores case and marks |
| `am-daemon` | The daemon of a harness on its machine, the one server every client connects to: one per state folder, found by the clients of the machine through a file only its owner reads, and a log that outlives the terminal it was started from. `Tail` follows a file of lines as it grows. It serves nothing itself, so a client can use it without a web server |
| `am-remote-server` | The server of a harness API around a host router (`am-remote`): `POST /api/<namespace>/<method>`, one WebSocket at `/api/mux` for every stream (numbered items, resume after a seq), `/api/openapi.json` and `/api/schemas`, the web app's files; one bound address (no wildcard), a token printed at start traded for a signed 30-day cookie at `/connect` (or sent as a bearer token), a Host and Origin fence; its own runtime, handlers on the blocking pool; `/api/docs` is a page of the whole documentation, drawn by a viewer the program carries, which works with no network and reaches no other server. `register` answers the handshake (`harness/system/hello`), and `register_logs` follows the logs a harness gives through the `LogHost` port (`harness/system/logs`). `cargo run -p am-remote-server --example docs` serves the page of the shared groups |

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
