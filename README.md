# harn

Harn is a coding agent. The server listens on loopback. Clients attach to that server.

One server hosts many isolated conversation runtimes. Each runtime owns its transcript,
event cursor, active turn, model settings, tools, and user-input requests.
The model runs through [SuperGlue](../superglue). File tools run in [Sandy](../sandy) bubblewrap.

Writing: [If the sandbox is missing, the agent tool stays off](https://blog.nyoung.dev/posts/if-the-sandbox-is-missing-the-tool-does-not-run/) · [Pick the agent's lane before the expensive model starts](https://blog.nyoung.dev/posts/pick-the-lane-before-the-turn-starts/)

## Warning

The server accepts a loopback address only. A public bind fails before the socket opens.

File tools and background processes use bubblewrap. A missing namespace returns an error and leaves the target unchanged. Network stays off inside the sandbox. The sandbox binds the workspace and explicit runtime paths only. It never mounts the host root.

`host_bins` names programs that one shell command may run on the host. `docker` is the only accepted name. The Docker socket stays on the host. Set `host_bins = []` to keep every command inside bubblewrap.

Set `shell_host = true` to run the `shell` tool as the server user. The child inherits the server environment, so Docker follows Colima and `~/.docker`. File tools and `process_start` stay in bubblewrap. A destructive host command asks for approval unless `skip_approvals` is on. A general shell allow does not cover that ask.

Keep provider keys in the environment. Leave them out of `config.toml`, logs, and commits.

## Layout

| Path | Role |
| --- | --- |
| [`crates/harn`](crates/harn) | Server, turn loop, and `harn` CLI |
| [`crates/harn-protocol`](crates/harn-protocol) | Protobuf codec and event frames |
| [`crates/harn-sandbox`](crates/harn-sandbox) | Bubblewrap file and shell operations |
| [`crates/harn-tui`](crates/harn-tui) | OpenTUI client (Bun) |
| [`proto/harn.proto`](proto/harn.proto) | Wire schema, package `harn.v1` |

The Rust workspace members are `harn`, `harn-protocol`, `harn-sandbox`, and `harn-lua`. The TUI is a separate Bun package.

## Requirements

- Rust `1.100.1` (`rust-toolchain.toml` pins the channel)
- `sccache` on `PATH`
- `mold` on Linux
- This repo at `projects/harnv2`, next to `projects/superglue` and `projects/sandy`
- `bwrap` on the host (file tools fail closed without it)
- A provider key for the selected model (the default model needs `OPENAI_API_KEY`)
- Bun, when you run the TUI

`crates/harn` depends on `../../../superglue`. `crates/harn-sandbox` depends on `../../../sandy`. Place this repo at `projects/harnv2` so those paths resolve.

## Start the server

1. Export the provider key for the model you will use.
2. From this directory, run:

```bash
cargo run -p harn -- server
```

The process prints `listening 127.0.0.1:4097`. Press Ctrl-C to stop it.

`bacon` restarts that same command when sources change. `bacon check`, `bacon clippy`, and `bacon test` stay available.

Useful flags:

```bash
cargo run -p harn -- server --host 127.0.0.1 --port 4097 --model openai:gpt-6-luna
cargo run -p harn -- --debug server
```

`RUST_LOG` overrides `--debug`.

Set `HARN_WORKSPACE` to the directory tools and project rules use. An empty value uses the directory that started the server.

## Start the TUI

1. Start the server.
2. Run `harn` with no command.

`harn` and `harn tui` open the terminal client. `bun` must be on `PATH`. The client uses the listen address from config. Pass another base URL with `--url`:

```bash
harn tui --url http://127.0.0.1:4097
```

From the repository root, `just harn` starts the server and the TUI together. It writes server output to `$HARN_HOME/logs/server.log`, or `~/.harn/logs/server.log` by default. This prevents server logs from corrupting the TUI frame.

You can also start the client from the package:

```bash
cd crates/harn-tui
bun install
bun run dev
```

The package default is `http://127.0.0.1:4097`. Pass another base URL with `--url`:

```bash
bun run dev -- --url http://127.0.0.1:4097
```

`bun run start` runs the client once. `bun run dev` watches files and regenerates protobuf first.

## Use an editor with ACP

`harn acp` speaks the Agent Client Protocol on stdio. Zed and Neovim can use it as a custom agent. The bridge talks to the loopback server. Turn logic stays on the server.

**Warning:** Delegated file, terminal, and MCP calls run in the editor process. They run outside bubblewrap. The approval gate still runs. `client://` and `mcp://` need an exact rule. `skip_approvals` does not cover them.

Standalone `harn` and `harn tui` do not offer those capabilities. Their file and shell tools stay in bubblewrap. An editor session uses the editor filesystem, terminal, or MCP servers only when that editor offers them.

Stdout carries JSON-RPC only. Logs go to stderr and `$HARN_HOME/logs/acp.log`. A server that this command starts writes to `$HARN_HOME/logs/server.log`. A server that is already running stays up when the bridge exits.

1. Install the `harn` binary on `PATH`.
2. Run `harn acp`. Pass `--url` when the server is not on the config listen address.

Set the flag `false` to keep editor file, shell, and MCP tools in bubblewrap:

```toml
[acp]
delegate_client_capabilities = false
```

Session modes are `ask` and `trusted`. `ask` uses the normal approval gate. `trusted` allows gated tools for that conversation. `client://`, `mcp://`, and Charlotte stay on the gate.

### Zed

Add a custom agent in Zed settings. `command` is the `harn` binary.

```json
{
  "agent_servers": {
    "harn": {
      "type": "custom",
      "command": "harn",
      "args": ["acp"]
    }
  }
}
```

Open the agent and start one session. The working directory is the conversation workspace.

## Run inside Herdr

The TUI reports `idle`, `working`, and `blocked` states when it runs in a Herdr pane.
Herdr can then show notifications and wait for Harn without reading the screen.

Install `harn` on `PATH` so Herdr can restore the selected conversation:

```bash
cargo install --path crates/harn
```

Herdr `0.9.2` or later restores the conversation with `harn tui --conversation <id>`.
Earlier Herdr versions still receive lifecycle state.

Link the local launcher plugin from the Harn repository root:

```bash
herdr plugin link "$PWD/crates/harn-tui/herdr"
```

The plugin adds an **Open Harn TUI** workspace action and a split-pane entrypoint.
Start the Harn server before you use either launcher. The plugin does not start the server.

Slash commands in the composer:

| Command | Effect |
| --- | --- |
| `/help` | List commands and skills |
| `/config` | Open the command palette |
| `/conversations` | Switch conversations |
| `/new` | Start a new session |
| `/clear` | Delete all visible conversation history after confirmation |
| `/compact` | Summarize older messages. Trailing text is the instruction |
| `/fork` | Copy the current path into a new session |
| `/branch` | Continue from an earlier user message |

Session commands are available when the `sessions` plugin is enabled.

A skill is a directory `<id>/SKILL.md`. The directory name and the file name match without case. The command id is lowercase letters, digits, and `-`. Optional front matter holds `description`. The server expands the body when a client invokes the skill.

| Directory | Role |
| --- | --- |
| `$HARN_HOME/skills`, or `~/.harn/skills` | User skills |
| `<workspace>/.harn/skills` | Project skills |

A project skill with the same id replaces the user skill. The workspace is the server workdir. `HARN_WORKSPACE` replaces it. An empty value uses the directory that started the server.

`GET /v1/skills` returns id, description, and tier. The body stays on the server until `GET /v1/skills/{id}` or an invoke. `PUT /v1/skills/{id}` creates or replaces a skill at an explicit `user` or `project` tier. `DELETE /v1/skills/{id}?tier=user|project` removes only that tier.

`harn skills` prints the catalog. `harn skill show ID` prints one body. `harn skill set ID --tier user|project` writes a skill (body from `--body-file` or stdin). `harn skill rm ID --tier user|project` deletes one tier. `harn skill ID [args]` expands the body and starts a turn. The TUI slash picker uses the catalog and posts `InvokeSkill`.

The `skills` plugin adds one model-callable tool named `skill` with actions `list`, `get`, `upsert`, and `delete`. Writes require an explicit `tier` of `user` or `project`. The plugin prompt tells the model to use only that tool for skill work, unless the user names another product skill format.

## Conversations

Use `conversation` for one durable message tree.
Use `turn` for one model request and response.
Use `conversation runtime` for the live state that serves one conversation.
Use `client connection` for a client attachment.

The conversation API uses one event stream per conversation.
The TUI reports its selected conversation through the focus route. The server uses this signal only to release focus-owned plugin resources from the previous runtime.

Internal conversations support backend work, such as classification.
They persist with `visibility=internal` and stay hidden from normal listings.

Enable `sessions` in `plugins` to store conversations in `$HARN_HOME/sessions/--<workspace>--/<timestamp>_<id>.jsonl`. `HARN_HOME` defaults to `~/.harn`. `HARN_SESSION_DIR` replaces the conversation root.

On boot, the plugin opens the newest file for this workspace.
The compatibility `/new` command starts an empty conversation.
The next user message creates the new file.

`/compact` summarizes older messages and keeps the recent tail. `/fork` copies the current path into a new file. `/branch` continues from an earlier user message and writes a short summary of the path you left.

The TUI log is `~/.harn/logs/tui.log`. Set `HARN_TUI_LOG` to `error`, `warn`, `info`, or `debug`. The default level is `info`.

### Correlation ids

Use these two ids to follow one turn across stores:

| Id | Names |
| --- | --- |
| `conversation_id` | The session file under `$HARN_HOME/sessions/`, the HTTP conversation path, and each event envelope |
| `command_id` | One client command inside that session, the matching JSONL rows, and the server turn span |

A debug lookup is: find the conversation file by `conversation_id`, then grep `command_id` in that file and in the server log. The TUI log also records both ids on submit and event lines.

## Background agents

The `agents` plugin adds one model-callable tool with these actions:

| Action | Effect |
| --- | --- |
| `spawn` | Start one Explorer or Generic child in the background |
| `list` | List child status for the current parent |
| `status` | Read one child status |
| `wait` | Wait for one child result |
| `cancel` | Stop one child |
| `resume` | Continue a failed, cancelled, or interrupted child |

Explorer has only `read` and `ls`. It cannot write files, run shell commands, fetch URLs, ask the user, or spawn children.

Generic inherits enabled parent tools except `agents` and `ask_user`. Primary-only plugins, such as Charlotte, do not start in child runtimes. Its shell and process tools use the strict Sandy workspace sandbox.

Each parent can run at most four children. The server runs at most eight children. Each child has a 256-round tool limit and a 30-minute wall-clock limit.

Child metadata and transcripts are durable. A restart marks active children as `interrupted`. Resume keeps the child transcript and increments its run number. Child ids are scoped to their parent.

Approval requests show the child label in the TUI. The parent answers the request. Child results are bounded and marked as untrusted before delivery to the next parent turn.

The TUI shows live child status and results in the Background agents panel. Press `Ctrl+A` to cancel the first active child. Press `Ctrl+R` to resume the first failed, cancelled, or interrupted child.

Generic children can change workspace files through approved tools. Review concurrent child writes before starting several Generic tasks.

## Talk from the CLI

Run these against a live server. `--url` defaults to the listen address in config.

| Command | Effect |
| --- | --- |
| `harn` | Open the terminal client |
| `harn tui` | Open the terminal client |
| `harn plugins` | Print known plugin ids and whether config enables them |
| `harn info` | Print server info |
| `harn session` | Print the session id, the leaf id, and the entry count |
| `harn session show` | Same as `harn session` |
| `harn session new` | Start a new session |
| `harn session compact` | Summarize older messages |
| `harn session fork` | Copy the current path into a new session |
| `harn session branch ID` | Continue from an entry id |
| `harn chat` | Read prompts and print replies |
| `harn run "query"` | Run one query without interactive user input |
| `harn submit "text"` | Start one turn |
| `harn skills` | List skill ids, descriptions, and tiers |
| `harn skill show ID` | Print one skill body |
| `harn skill set ID --tier user` or `project` | Create or replace a skill |
| `harn skill rm ID --tier user` or `project` | Delete a skill at one tier |
| `harn skill ID [args]` | Expand a skill and start one turn |
| `harn cancel` | Cancel the active turn |
| `harn event follow` | Print the log, then follow new frames |
| `harn event consume` | Print one event after `--after`, then exit |
| `harn event hello` | Send hello |
| `harn event ping` | Send ping |
| `harn event send NAME` | Send one named event |

`--source` names the event origin. The CLI default is `cli`. The TUI sends `tui`. The server writes `server` on events it creates.

In `harn chat`, the prompt is on stderr and the reply is on stdout. Type `/quit`, close stdin, or press Ctrl-C to leave. Ctrl-C also cancels the active turn.

`harn run "query"` creates an internal conversation, waits for the final reply, and prints it to stdout. It omits the `ask_user` tool for that turn.

Repeat `--meta KEY=VALUE` on `harn event send`. At most 16 pairs. Keys and values are short tokens.

## Configuration

Load order, lowest first:

1. Built-in defaults
2. `config.toml`
3. `config.lua`
4. Environment variables
5. CLI flags (`--host`, `--port`, `--model`)

A missing default file is fine. `HARN_CONFIG` must name a file that exists.

Search order for the file:

1. `HARN_CONFIG`
2. `$XDG_CONFIG_HOME/harn/config.toml`
3. `~/.config/harn/config.toml`

The file is at most 64 KiB. Unknown keys are rejected.
The TUI `/config` page writes registered plugin settings to this file.
Restart Harn after a plugin setting changes.
Connection values, provider keys, and other sensitive values stay in the environment.

### Lua

Harn has three layers.

- The Rust kernel holds the sandbox, auth, the protocol, the turn loop, and the Lua VM.
- A Rust engine owns one real effect. `porque`, Charlotte, sessions, and the model client are engines.
- Lua owns behavior that changes often. That is config, permissions, middleware, automations, small tools, and tests.

Lua can change policy, prompts, tool gates, schedules, and small tools.
Lua cannot replace an engine.
Porque stays the `porque` plugin. Its store, embedder, and Graphiti client need network and disk.
The Lua VM has no `io`, `os`, `require`, or sockets.
Lua can enable Porque, set `[plugin_settings.porque]`, and edit the prompt in `on_prompt`.
Lua cannot open Graphiti, choose an embedder, or run consolidation.
A named host call such as `harn.porque.recall` would be a reviewed Rust change.
The same split applies to Charlotte, the sandbox, sessions, and the model client.

Harn loads Lua from the user config directory.
It does not run Lua from the workspace.

Search order for that directory:

1. `HARN_LUA_DIR`
2. `$XDG_CONFIG_HOME/harn`
3. `~/.config/harn`

`config.lua` overlays `config.toml`.
`middleware/*.lua` registers turn hooks.
`automations/*.lua` registers schedules and event handlers.
`tools/*.lua` registers small tools with `harn.tool`.
`tests/*.lua` holds `harn.test` cases. `harn lua test` runs them.

A behavior proposal lives under `$HARN_HOME/proposals/<id>/behavior`.
The loop may write `prompt.lua`, `roles.lua`, and `middleware/<name>.lua`.
`harn lua propose` writes one of those files.
`harn lua failure` writes the failure record for that file.
`harn lua show` prints the failure record and that one file.
It does not print the session transcript.
`harn lua eval` runs `turns/evals` and writes the stamp when the suite passes.
`harn lua accept` copies the behavior files into the user Lua directory after that stamp exists.
Permissions, config, checks, and `harn.note` stay unread. A failed stamp leaves the active files in place.
`/config` still writes `config.toml`.

A project package loads only from `lua_packages` in `config.toml` or from `HARN_LUA_PACKAGES`.
`HARN_LUA_PACKAGES` is a comma-separated list. It replaces the file list.
Harn canonicalizes each path. A symlink package is rejected.
User files load first. Package files load after them.
A package cannot turn a user deny into an allow.

`harn.role`, `harn.prompt`, and `harn.check` record policy when the file loads.
They do not spawn a process or call a tool.
`harn.role` accepts `generic`, `explorer`, `implementer`, `tester`, or `reviewer`.
Explorer instructions must include `done: yes`.
Reviewer instructions must include `verdict: accept` and `verdict: reject`.
The swarm still checks those lines. Lua cannot choose a new done rule.
The tool list can only narrow the Rust ceiling for that role.
Explorer stays inside `read`, `ls`, and `grep`.
A tool outside the ceiling is dropped.
A list that keeps no tools fails the load.
`harn.prompt` replaces the primary identity.
`harn.note` appends text after the orchestrate note.
The Rust note stays. The lead tool list stays.
A behavior proposal cannot call `harn.note`.
An empty or oversized note fails the load and keeps the previous files.
`harn.check` sets the `code` command or the `config` path.
A `verify:` note or a `config_path:` note still overrides one run.
The approval gate still runs for `shell` and `read`.
Tool lists intersect across the two layers.
A package cannot restore a tool the user removed.
Instruction text, identity text, and check strings use the user value when the user set one.
Otherwise they use the package value.
Otherwise they use the Rust default.
Examples live in `examples/lua/`.
Harn does not load that directory.

A Lua permission rule sits beside `[[capabilities.rules]]`.
A deny from either source denies the tool.
`skip_approvals` still overrides a deny in `config.toml`.
A Lua deny still blocks the tool.
`destructive://`, `credential://`, `client://`, and `mcp://` still need an exact rule.
A Lua preset cannot allow those resources.

Each `.lua` file is at most 64 KiB.
A bad reload keeps the last valid files.
An explicit `plugins` list must include `lua`.
An embedded Mancer window does not load this plugin.
A Lua tool still passes the approval gate and `on_tool_before`.
Its `run` function can call `harn.kv`, `harn.log`, and `ctx:dispatch`.
It cannot spawn a process or open a socket.

```toml
listen = "127.0.0.1:4097"
model = "openai:gpt-6-luna"
plugins = ["tools-core", "fetch", "plan", "skills", "sessions", "keel", "user-input", "processes", "agents", "dispatcher", "lua"]
thinking = "none"
max_tool_rounds = 50
tool_loop_rounds = 250
host_bins = ["docker"]
shell_host = false
```

| Key | Default | Notes |
| --- | --- | --- |
| `listen` | `127.0.0.1:4097` | Loopback socket only |
| `model` | `openai:gpt-6-luna` | A name with no provider prefix uses OpenAI |
| `plugins` | `["tools-core", "fetch", "plan", "skills", "sessions", "keel", "user-input", "processes", "agents", "dispatcher", "lua"]` | Ids in call order. `agents`, `dispatcher`, and `porque` require `sessions`. An explicit list must include `lua` to keep the Lua loader. `[]` enables none. `keel` is idle until `KEEL_DB` is set |
| `thinking` | `none` | Sent as `reasoning_effort` |
| `max_tool_rounds` | `50` | Model calls in one turn, from 1 through 10000 |
| `tool_loop_rounds` | `250` | Tool rounds in the chat ToolLoop lane, from 1 through 10000 |
| `host_bins` | `["docker"]` | Host programs for one shell command. Only `docker`. `[]` disables the broker |
| `shell_host` | `false` | Run `shell` as the server user. Destructive commands still ask |
| `[acp].delegate_client_capabilities` | `true` | Editor file, terminal, and MCP calls when the editor offers them. They run outside bubblewrap. Standalone sessions stay in bubblewrap |

Thinking levels: `none`, `minimal`, `low`, `medium`, `high`, `xhigh`, `max`.

### Host shell

**Warning:** Host shell runs commands as the user who started the server. A command can read the process environment, including provider keys. The destructive classifier is a best-effort ask list. It is not a sandbox.

```toml
shell_host = true
```

- The shell child inherits the server environment. Docker uses `HOME`, `DOCKER_HOST`, and `~/.docker`.
- File tools and background processes stay in bubblewrap.
- A destructive command asks for approval. A `shell` rule of `*` does not cover that ask. `skip_approvals` still skips it.
- Restart Harn after the setting changes.

To change the setting from the TUI:

1. Open `/config`.
2. Select **core**, then **Host shell**.
3. Confirm to turn it on. Select it again to turn it off.
4. Restart Harn to apply the change.

The TUI writes the setting with `PUT /v1/config/core`.

### Skip tool approvals

**Warning:** This setting lets the model run most tools without a prompt. This includes shell, file writes, processes, and fetch.

Charlotte tools never use this bypass. Unattended browser activation requires an exact capability rule. Charlotte's private-address guard also stays active.

```toml
[capabilities]
skip_approvals = true
```

- The setting applies to interactive turns and unattended turns (CLI `run`, agents, dispatcher).
- Bubblewrap and workspace path containment still apply.
- The server logs a warning at boot when the setting is on.

To change the setting from the TUI:

1. Open `/config`.
2. Select **Permissions → Tool approvals**, then **Skip tool approvals**.
3. Confirm to turn it on. Select it again to turn it off.
4. Restart Harn to apply the change.

The TUI writes the setting with `PUT /v1/config/core`.

| Variable | Overrides |
| --- | --- |
| `HARN_LISTEN` | `listen` |
| `HARN_MODEL` | `model` |
| `HARN_PLUGINS` | `plugins`, comma-separated |
| `HARN_THINKING` | `thinking` |
| `HARN_MAX_TOOL_ROUNDS` | `max_tool_rounds` |
| `HARN_TOOL_LOOP_ROUNDS` | `tool_loop_rounds` |
| `HARN_HOST_BINS` | `host_bins`, comma-separated. A blank value does not override the file |
| `HARN_SHELL_HOST` | `shell_host`. Use `true` or `false` |
| `HARN_WORKSPACE` | Tool root and project rules directory |
| `HARN_HOME` | User directory, default `~/.harn` |
| `HARN_SESSION_DIR` | Session directory, replacing `$HARN_HOME/sessions` |
| `HARN_RULES_DIR` | User rules directory |
| `OPENAI_API_KEY` | OpenAI key. Also used by `GET /v1/models` when no gateway key is set |
| `OPENAI_BASE_URL` | OpenAI base URL for turns and for the model catalog |
| `SUPERGLUE_GATEWAY_URL` | SuperGlue gateway base URL (for example `https://gateway.myharn.sh`) |
| `SUPERGLUE_GATEWAY_KEY` | SuperGlue gateway key. When set, `GET /v1/models` uses the gateway |

`GET /v1/models` calls the gateway when `SUPERGLUE_GATEWAY_KEY` is set. The URL is `SUPERGLUE_GATEWAY_MODELS_URL`, then `SUPERGLUE_GATEWAY_ORIGIN_URL` or `SUPERGLUE_GATEWAY_URL`, otherwise `https://gateway.myharn.sh/v1/models`. When that key is absent, `OPENAI_API_KEY` or `OPENAI_BASE_URL` loads `https://api.openai.com/v1/models` (or the configured base). Bare OpenAI ids gain an `openai:` prefix. When both `SUPERGLUE_GATEWAY_URL` and `SUPERGLUE_GATEWAY_KEY` are set, Harn routes every provider (including `anthropic:*` and `typesafe:*`) through the gateway. When the gateway route is absent, chat uses direct provider keys. The catalog call fails when neither a gateway key nor an OpenAI key or base URL is set. The turn still runs.

## Keel

The `keel` plugin is in the default list. The `keel` feature is on by default. `--no-default-features` removes the plugin.

Leave `KEEL_DB` unset to keep the plugin idle. The server still starts.

Set all three variables to open the store:

- `KEEL_DB` is the SQLite file. This process is the only writer.
- `KEEL_POLICY` is a signed policy file.
- `KEEL_VERIFYING_KEY` is the 32-byte public key, as hex.

`KEEL_MODEL` must be unset or `scripted`. A set `KEEL_DB` with a missing policy, a bad key, or another model id fails startup with `keel is not configured`.

## Porque memory

The `porque` plugin is optional. Build Harn with the feature before you enable the plugin:

```bash
cargo run -p harn --features porque -- server
```

Add `porque` after `sessions` in the plugin list:

```toml
plugins = ["tools-core", "fetch", "plan", "skills", "sessions", "porque", "keel", "user-input", "processes", "agents", "dispatcher", "lua"]
```

Set `PORQUE_DATABASE_URL` to a dedicated Porque Postgres database. The plugin runs Porque migrations during server startup. Startup fails if the database is unavailable.

The plugin retrieves memory before each model call. It persists the user and assistant messages after the model call. Harn remains the model and tool owner, so the plugin does not use Porque's internal turn completer. When `OPENAI_API_KEY` is set, Porque uses its LLM only to extract facts and patterns from the completed turn.

Redis, Qdrant, Graphiti, and their Porque environment variables remain optional. A retrieval or persistence failure disables memory for that turn. It does not prevent Harn from committing the conversation history.

Porque exposes its behavior and model choices through `/config`:

```toml
[plugin_settings.porque]
consolidation_enabled = false
graphiti_ingest_enabled = true
graphiti_max_facts = 10
graphiti_read_timeout_ms = 5000
graphiti_ingest_timeout_ms = 15000
openai_model = "openai:gpt-4o-mini"
embedding_model = "openai:text-embedding-3-small"
embedder_kind = "openai"
system_one_model = "typesafe:jev-latest"
```

Database, Redis, Qdrant, Graphiti URL, OpenAI key, and TypeSafe key values remain environment-only.
The model controls use the existing Harn gateway model catalog. Porque accepts
standard embedding IDs such as `openai:text-embedding-3-small`.

Changing the embedding model or vector dimensions requires a Qdrant re-index.

## Charlotte web tools

The optional `charlotte` feature initially adds only `enable_headed_browser`.

After approval, this tool opens one visible browser context. It then hides itself and reveals `web_search` plus `agentic_crawl` in the same turn.

```bash
cargo run -p harn --features charlotte -- server
```

Enable the plugin:

```toml
plugins = ["tools-core", "fetch", "plan", "skills", "sessions", "charlotte", "keel", "user-input", "processes", "agents", "dispatcher", "lua"]

[plugin_settings.charlotte]
browser_backend = "playwright"
search_backend = "searxng"
respect_robots = true
host_allowlist = ""
headless = false
max_search_results = 8
max_crawl_pages = 50
max_crawl_steps = 50
navigation_timeout_seconds = 30
crawl_timeout_seconds = 180
```

Install Chromium for the `playwright-rs` driver. Run SearXNG at `http://127.0.0.1:18088`, or set `search_backend = "browser"`.

Keep connection values in the environment:

- `CHARLOTTE_SEARXNG_URL`
- `CHARLOTTE_SEARXNG_REQUEST_TIMEOUT_SECS` (default `120`)
- `OBSCURA_CDP_URL`
- `CHARLOTTE_STORAGE_STATE_PATH`
- `CHARLOTTE_CREDENTIALS_FILE`
- Provider keys that SuperGlue uses

Harn forces private-address blocking. It removes URL credentials, queries, fragments, search queries, goals, form inputs, and extraction schemas from approvals and events.

Interactive activation asks for approval by default. The `skip_approvals` setting cannot bypass Charlotte tools.

### 1Password credentials

Charlotte can use origin-bound profiles from [`lockbox`](../lockbox). Install the
`op` CLI. Enable **Integrate with 1Password CLI** in the 1Password desktop app.

Generate the file from one vault. See [Generate a profile file](../lockbox/README.md#generate-a-profile-file).

Or create the file by hand:

```toml
[[profile]]
alias = "github"
provider = "onepassword"
origins = ["https://github.com"]

[profile.fields]
username = "op://Agents/GitHub/username"
password = "op://Agents/GitHub/password"
```

```bash
chmod 600 ~/.config/harn/credentials.toml
export CHARLOTTE_CREDENTIALS_FILE="$HOME/.config/harn/credentials.toml"
```

Restart Harn. The Charlotte prompt lists only the alias and its allowed origins.
The model passes `credential = "github"` to `agentic_crawl`. Harn asks for
approval before `lockbox` reads any value.

Do not put secrets in `inputs`. Use `inputs` only for non-secret form values.
Each credential call stays on its approved seed origin. This rule also applies
when a profile lists more than one origin. Charlotte checks the origin in the
same browser operation that types the value.

Use a dedicated 1Password vault for agent credentials. An approved website can
read values after Charlotte types them into its page.

Unattended activation requires the following exact rule:

```toml
[[capabilities.rules]]
tool = "enable_headed_browser"
resource = "browser://headed"
decision = "allow"

[[capabilities.rules]]
tool = "web_search"
resource = "search://public-web"
decision = "allow"

[[capabilities.rules]]
tool = "agentic_crawl"
resource = "https://example.com"
decision = "allow"

[[capabilities.rules]]
tool = "agentic_crawl"
resource = "credential://github/https://github.com"
decision = "allow"
```

Later web calls require their own rules. Credential resources always require an
exact rule. A wildcard rule cannot approve them.

Harn creates no page or conversation context before activation. Each activated primary conversation gets one isolated context.

Activation stays in memory. Restarts, forks, new conversations, Explorer runtimes, and Generic runtimes start disabled.
Selecting or creating another conversation closes the previous headed context and resets its Charlotte runtime to disabled. Selecting that conversation again requires a new activation.

Server shutdown closes conversation contexts before it closes the browser host.

## Ideas engine

The optional `ideas` feature enables `porque` and `charlotte/library` together. It provides shared `CharlotteIdeaResearcher` and `BubblewrapIdeaTester` adapters plus the `ideas` plugin (`ideas_start`, `ideas_read`, `ideas_expand`, `ideas_followups`, `ideas_outcome`).

```bash
cargo run -p harn --features ideas -- server
```

Add `ideas` after `porque` in `plugins`:

```toml
plugins = ["tools-core", "fetch", "plan", "skills", "sessions", "porque", "ideas", "keel", "user-input", "processes", "agents", "dispatcher", "lua"]
```

| Tool | Parameters | Purpose |
| --- | --- | --- |
| `ideas_start` | `topic` (required string, 1–500 chars) | Start a deep run asynchronously and return `run_id` |
| `ideas_read` | `run_id` (optional UUID), `limit` (optional 1–50, default 10) | Inspect one run's stage, counts, queries, idea rows (`id`, claim, mechanism, status, sources, `parent_idea_id`), and expansion summaries, or list recent runs |
| `ideas_expand` | `idea_id` (required UUID), `generate_followups` (optional boolean, default `false`) | Expand research on one stored idea and save the cited report; optionally start a follow-on ideas run |
| `ideas_followups` | `idea_id` (required UUID) | Start a background ideas run that generates refinements and next mechanisms from any stored idea |
| `ideas_outcome` | `idea_id` (required UUID), `outcome` (`confirmed`, `dismissed`, `tested_ok`, `tested_failed`), `note` (optional string) | Record user feedback or confirmation on one idea |

- Code tests run through `harn_sandbox::start_background` with no network, a clean environment, and one temporary directory.
- `ideas_start` (`ideas://start`), `ideas_expand` (`ideas://expand`), `ideas_followups` (`ideas://followups`), and `ideas_outcome` (`ideas://outcome/<outcome>`) require explicit approval; `skip_approvals` does not bypass them.
- Real embeddings (`embedder_kind = "openai"` and `OPENAI_API_KEY`) are required.

To run the live 3-topic blind comparison against a single-prompt baseline:

```bash
CHARLOTTE_WEB_SEARCH_COOLDOWN_SECS=1 cargo test -p harn --features ideas --test ideas_blind_eval -- --ignored --nocapture
```

## User input

The `user-input` plugin adds the model-callable `ask_user` tool. It is enabled by default with the other built-in plugins:

```toml
plugins = ["tools-core", "fetch", "plan", "skills", "sessions", "keel", "user-input", "processes", "agents", "dispatcher", "lua"]
```

The tool can ask for text, a boolean choice, or one value from a bounded dropdown. The server keeps pending questions in memory for the active turn. A server restart drops those questions.

## Dispatcher

The default `dispatcher` plugin starts work in a new visible conversation.
It requires the `sessions` plugin.
The model can call `dispatch` to create work and `schedules` to list, pause, resume, or cancel it.
The TUI **Plugin settings** panel lists schedules and provides the same management actions.

Send JSON to `POST /v1/dispatch`:

```json
{
  "id": "daily-review",
  "name": "Daily review",
  "prompt": "Review open work and propose the next action.",
  "wake_at_ms": 1760000000000,
  "rrule": "FREQ=DAILY;COUNT=10",
  "timezone": "America/Los_Angeles"
}
```

The `id` is an idempotency key.
The same input returns the stored job.
Different input with the same `id` returns a conflict.

Omit all time fields to start now.
Use `wake_at_ms` alone for a one-shot job.
Use `interval_ms` for a fixed interval of at least 60 seconds.
Use `rrule` for an RFC 5545 rule with `COUNT` or `UNTIL`.
The `wake_at_ms` value is the recurrence start.
Use `delay_ms` in place of `wake_at_ms` to start after a delay. The maximum delay is about 10 years.

The `dispatch` tool takes `delay_ms` or `wake_at`.
`wake_at` is a future RFC 3339 time with a UTC offset, such as `2027-01-15T09:00:00-08:00`.
The default time zone is `UTC`.

Each occurrence creates a new conversation and starts an unattended turn.
Harn stores at most 1,024 jobs in `<session-root>/.dispatcher/jobs.json`.
The store uses mode `0600` on Unix.

Harn advances a recurring job before it starts the conversation.
This prevents a restart from starting the same occurrence twice.
Harn coalesces missed recurring occurrences into one run.
An interrupted one-shot job becomes failed after restart.

## Fetch

The default configuration enables the `fetch` plugin for HTTP and HTTPS GET requests.

```toml
plugins = ["tools-core", "fetch", "plan", "skills", "sessions", "keel", "user-input", "processes", "agents", "dispatcher", "lua"]
```

The tool can reach loopback and private-network addresses. Disable it if the model must not access those services. The request timeout is 15 seconds, redirects are limited to 5, and the response body is limited to 10 MiB. The tool does not send request headers or URL credentials.

## Plans

The default `plan` plugin adds notepad's `plan` tool.

The model can list, read, commit, update, and delete saved implementation plans.

Use `update` to rewrite the plan body on the same public plan id.
Use `delete` to remove a plan from the registry.

Harn stores the registry at `$HARN_HOME/plans/registry.json`.

The tool does not write workspace files. Default approval allows it.

## Background processes

The default `processes` plugin adds five model-callable tools:

| Tool | Effect |
| --- | --- |
| `process_start` | Start a command that stays up and return an opaque process id. Use this instead of `shell` for a long-running process |
| `process_list` | List process ids and states for the current conversation |
| `process_stop` | Stop one process |
| `process_restart` | Stop and start one process with its original command |
| `process_status` | Return state and bounded stdout and stderr |

Each conversation owns its process registry. A process stops when its conversation runtime ends.
Each conversation can retain at most eight process ids. Each output stream retains at most 256 KiB.
The command must pass the existing destructive-command check.

The plugin always fails closed unless Bubblewrap supports both network and process namespaces.
Only `HARN_WORKSPACE` is writable. The sandbox uses a clean environment and no network.
A `docker` command that `host_bins` allows on the host is refused here. It does not start.
The process id is not an operating-system PID.

## Rules

Markdown rules join the system prompt.

| Directory | Role |
| --- | --- |
| `$HARN_RULES_DIR`, or `$HARN_HOME/rules`, or `~/.harn/rules` | User rules |
| `<workspace>/.harn/rules` | Project rules |

A project file with the same id replaces the user file. Extensions are `.md`, `.mdc`, and `.txt`.

A file with `alwaysApply: true` is always attached. A `paths` glob is attached when the user text contains `@path` and that path matches. A rule needs one of those to join the prompt.

```markdown
---
id: rust-craft
category: craft
alwaysApply: false
paths: ["**/*.rs"]
---

Use `Result` for expected failures.
```

`id` defaults to the file stem. `category` defaults to `general`.

## Tools

The built-in file plugin id is `tools-core`. Each file tool runs in bubblewrap. A relative path starts at the workspace root.

| Tool | Effect |
| --- | --- |
| `read` | Read a line window from one text file. Default is 200 lines from line 1. Returned text stops at 256 KiB |
| `ls` | List names under a directory. Default depth is 2 |
| `grep` | Search workspace text with ripgrep. Up to 200 matches |
| `write` | Create or replace one whole text file |
| `apply_patch` | Update, add, or delete files with one patch document |
| `delete` | Delete one file |
| `shell` | Run one command that must exit in the workspace root. With `shell_host`, the command runs as the server user. A process that stays up is `process_start` |

`apply_patch` uses this document shape:

```text
*** Begin Patch
*** Update File: path/to/file.rs
@@
 context
-old line
+new line
*** Add File: path/to/new.rs
+line
*** Delete File: path/to/old.rs
*** End Patch
```

Rules:

- Every body line starts with a space, `-`, or `+`.
- `@@` is optional seek context. It is not a unified-diff line range.
- A failed hunk writes no files.
- Cap: 256 KiB, 8 files, 32 hunks.

A command that wipes `/` or the workspace is refused and does not start. Stdout and stderr each stop at 256 KiB. A tool error is a short JSON value and does not include file contents.

## HTTP API

All routes are on the loopback listener.

| Method | Path | Body |
| --- | --- | --- |
| `GET` | `/health` | JSON `{"ok":true}` |
| `GET` | `/v1/info` | Protobuf `ServerInfo` |
| `GET` | `/v1/models` | Protobuf `ModelList` |
| `GET` | `/v1/skills` | Protobuf `SkillList` |
| `GET` | `/v1/skills/{id}` | Protobuf `SkillDetail` |
| `PUT` | `/v1/skills/{id}` | Protobuf `SkillUpsert`, response `SkillWriteResult` |
| `DELETE` | `/v1/skills/{id}?tier=user` or `project` | Empty body on success |
| `GET` | `/v1/paths` | Protobuf `PathList` for the mention picker |
| `GET` | `/v1/events?after=N` | Length-prefixed event stream |
| `POST` | `/v1/command` | Protobuf `UiCommand`, response `CommandAck` |
| `GET` | `/v1/conversations` | Visible `ConversationList` |
| `POST` | `/v1/conversations` | `CreateConversation`, response `ConversationRef` |
| `GET` | `/v1/conversations/{id}` | `ConversationSnapshot` |
| `PUT` | `/v1/conversations/{id}/focus` | Select a conversation and release focus-owned resources from the previous runtime |
| `GET` | `/v1/conversations/{id}/events?after=N` | Conversation event stream |
| `POST` | `/v1/conversations/{id}/command` | Targeted `UiCommand`, response `CommandAck` |
| `POST` | `/v1/dispatch` | JSON immediate or scheduled dispatch |
| `GET` | `/v1/schedules` | JSON schedule list |
| `POST` | `/v1/schedules/{id}/pause` | Pause one scheduled job |
| `POST` | `/v1/schedules/{id}/resume` | Resume one paused job |
| `DELETE` | `/v1/schedules/{id}` | Delete one job |

Command and info bodies use `Content-Type: application/x-protobuf`. The event stream requires `Accept: application/x-harn-events`.
Dispatcher routes use `Content-Type: application/json`.

Each event frame is 4 little-endian length bytes plus one `AgentEventEnvelope`. The payload cap is 1 MiB. `after` asks for frames with a sequence greater than that value.

`UiCommand` carries `hello`, `ping`, `send`, `submit`, `invoke_skill`, `cancel`, `set_model`, or `set_thinking`.
One turn may be in flight per conversation.
A second `submit` is rejected only within that conversation.

## Develop

```bash
cargo fmt --all --check
cargo clippy --workspace --locked --all-targets --all-features -- -D warnings
bash scripts/check-max-lines.sh
cargo test --workspace --locked
```

The CI setup action pins each sibling crate to one commit. A sibling change can need a new pin in `.github/actions/setup/action.yml`.

Fuzz smoke, from `fuzz`, on nightly with `cargo-fuzz` 0.13.2:

```bash
cp ../Cargo.lock Cargo.lock
cargo fuzz build --codegen-units 16
cargo fuzz run --codegen-units 16 frame_decoder -- -max_total_time=30 -timeout=10
cargo fuzz run --codegen-units 16 check_command -- -max_total_time=30 -timeout=10
cargo fuzz run --codegen-units 16 permissions -- -max_total_time=30 -timeout=10
```

Mutation tests:

```bash
cargo mutants -p harn-protocol -p harn-lua --in-place --timeout 30
cargo mutants -p harn-sandbox --in-place --timeout 30
cargo mutants -p harn --in-place --timeout 60
```

A timeout counts as caught when `mutants.out/missed.txt` is empty.

TUI checks, from `crates/harn-tui`:

```bash
bun test
bun run typecheck
bun run lint
```

`bun run proto:generate` writes the TypeScript messages from `proto/harn.proto`. The `dev`, `start`, and `test` scripts run that step first.

## License

The workspace license is MIT.
