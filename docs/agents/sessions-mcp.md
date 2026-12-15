<!-- Split out of the repo-root AGENTS.md (2026-08-05). The root AGENTS.md holds the map, hard rules, and invariants; this file is the full detail for its topic. -->

## Built-in Unpeel MCP server

`unpeel-host __mcp__` is one MCP server named **`unpeel`**. Do not call the
whole server “Sessions MCP” or rename it “Agents MCP”: `sessions` and `agents`
are sibling domains with different identities. A Session is the Host-owned
terminal container; an agent is a recognized runtime occurrence currently
occupying one. The other domains are `workspace`, `artifacts`, and
`browser`. The `apps` and `skills` domains were removed together with Unpeel
Apps (see "Apps and skills removed" below).

**Compatibility gate:** Settings ▸ Features ▸ Sessions use
(`AppFeature.sessionsMcp`, `UNPEEL_DEV_SESSIONS_MCP=1`; shipped, no longer
listed as experimental since 2026-09-08) still owns
the saved `mcp_enabled` bit. For compatibility that one bit enables
`sessions`, `agents`, `workspace`, and `artifacts`; do not rename the persisted
field, environment variable, feature id, or provider config filenames. Existing
live Sessions keep their launch-time domain set until the runtime/MCP client is
restarted. Transcript display settings remain under Settings ▸ Transcripts.

Terminal messaging may later become channel-based — terminal↔terminal is the
default today; see the private "sessions-mcp-channels" design record. Every
`send_text` delivery carries `[message from id:<sender>, channel: terminal]`.
Route inter-session text through
`deliver_text_to_terminal`; do not bake “the other end is a PTY” into future
channel semantics.

> **Unified surface (2026-07-18, renamed 2026-07-25):** `unpeel-host __mcp__`
> is now the single
> **`unpeel`** MCP server for all built-in capabilities (named `unpeel-mcp`
> until 2026-07-25; the old name lives on only as pruned legacy config
> entries and in the pre-rename config *file names*, which are kept so
> restart commands recorded by older sessions keep resolving): **one action-enum
> tool per domain** — `sessions`, `agents`, `workspace`, `artifacts`,
> and `browser` — instead of one server per domain
> with a dozen tools each. Schemas are terse (~1.5k tokens for both domains,
> enforced by a byte-ceiling test in `mcp_host.rs`); full per-action docs load
> lazily via `{"action":"help"}`. A domain is advertised only if the caller's
> saved domain grant (`mcp_enabled` / `browser_mcp_enabled`) is set — a session launched without a domain never
> pays its context cost — and
> per-call gates still apply live. Legacy per-tool names and the standalone
> `__browser_mcp__` argv keep working for sessions launched pre-unification.
> The separate `*_client_registered` fields are setup evidence: the user has
> installed that runtime's Unpeel integration on this Host
> (`~/.unpeel/integrations/<runtime>.json`), the runtime declares the domain,
> and the launch granted it. They stay false for a blank shell and for a
> runtime whose integration was never installed; a CLI configured by hand
> with `unpeel-host __mcp__` still receives only the saved grants.
> Registration is **one persistent entry per provider**, written only by the
> explicit integration install (never by a launch): every provider points at
> the same shim `~/.unpeel/bin/unpeel-mcp` (claude user-scope `~/.claude.json`,
> codex `[mcp_servers.unpeel]` in `config.toml`, Kimi Code `~/.kimi-code/
> mcp.json`, cursor `~/.cursor/mcp.json`, cline's user MCP settings, kiro
> `settings/mcp.json`, fx `~/.fx/mcp.json`, muse's plugin manifest). The shim
> runs `__mcp_gate__ unified`; the gate reads the calling Session's manifest
> grants and serves no tools outside a hosted Session, which is what makes a
> global registration safe. Persistent configs prune the Unpeel-owned
> pre-rename `unpeel-mcp`/`unpeel-sessions`/`unpeel-browser` entries.
>

- Server: `crates/unpeel-core/src/mcp_host.rs`, run as `unpeel-host __mcp__`. Speaks MCP JSON-RPC over stdio; hand-rolled, no SDK dependency. The `unpeel` CLI is a second client of the same dispatcher (`mcp_host::call_tool`, `unpeel mcp …` and the family verbs in `docs/agents/cli.md`), so an agent working from the shell gets identical identity, grants, and write approvals — including `unpeel send` from inside a Session.
- It talks directly to per-session artifacts (`manifest.json`, `output.bin`, `session.sock`) under `~/.unpeel/app-sessions/`; it does not need the app running, only the session hosts.
- Each provider/client starts its own stdio sidecar process. This is
  intentionally not embedded in the long-lived `unpeel serve` worker: MCP
  connection lifetime follows the agent client, while Host authority follows
  the workspace. Reusable implementation stays in `unpeel-core`; workspace
  policy, approvals, and semantic effects converge on the worker/capability
  adapters, while terminal data operations may remain direct to Session
  artifacts and `session.sock`.
- Caller identity comes from `UNPEEL_SESSION_ID` in the inherited env; when a
  launcher strips the environment from its MCP children (cursor-agent does),
  `self_session_id` falls back to walking the server's process ancestry against
  the running manifests — the hosted login shell (`manifest.pid`) is an
  ancestor of everything the session's agent spawns, and only a
  start-time-verified `PidIdentity::Matches` ancestor grants identity (fail
  closed on recycled pids and unverifiable legacy manifests). Writing into the
  calling session's own terminal is refused.
- `agents.read_transcript` uses the shared provider transcript API in
  `crates/unpeel-core/src/transcripts/mod.rs`, so adapter/parser changes affect
  MCP and remote clients together. It refuses a transcript when the observed
  runtime occupant is not bound to the saved launch runtime.

Advertised ownership (old mixed `sessions` spellings remain decode-only):

- `sessions`: `current`, `list`, `inspect`, `read_screen`, `read_output`,
  `wait_for_text`, `send_text`, `send_keys`, `report`. This domain reports
  terminal/container state only; `inspect` no
  longer smuggles in provider transcript or agent identity.
- `agents`: `list`, `get`, `read_transcript`, `wait`. Every action targets one
  explicit recognized occurrence; the unreleased group-wide wait and summary
  actions were removed. `list` returns an occurrence-bound `agent_ref`
  (`session_id`, runtime id, pid/start time, runtime launch generation).
  Follow-up operations validate it so a replacement foreground process cannot
  be mistaken for the same agent. `session_id` remains a weaker compatibility
  target.
- `workspace`: `list_presets`, `create_worktree`, `list_worktrees`.
  Worktree creation remains opt-in and never launches a Session.
- `artifacts`: `add_to_gallery` for a caller-owned gallery item: an image
  (PNG/JPEG/GIF/WebP, 32 MiB), a video (MP4/M4V/MOV), or a 3D model
  (USDZ/OBJ/STL/PLY), or a document (Markdown, text, CSV, JSON, PDF), the
  non-images up to 512 MiB and copied as a stream after a header check
  (`session_artifacts::publish_local_media`). The apps call this panel
  **Artifacts** (it was "Gallery"); the action keeps its `add_to_gallery`
  name for compatibility. `replace=<name>`
  swaps an item the session added before in place (same name, same file type,
  atomic rename), so Controllers update it instead of listing a second copy.

Session creation and closing remain user-only. Stale start/delegate/close tool
calls are refused. Legacy mixed action names and per-tool names continue to
dispatch where safe for already-running/cached clients, but are absent from
the new schemas. `list_group` remains an organizational compatibility query;
`report_to_group` aliases `report` and uses the ordinary write policy. The
unreleased group-wide wait/summary spellings are intentionally not retained.

Preset/worktree effects and write-approval prompts are Host-owned: the
worker answers `POST /mcp/*` on its own hook port and mirrors approvals to
the app through the `approval.present` platform callback (answers return
over the Host approval verb). The native `MCPBridge.swift` compatibility
adapter was retired 2026-09-03; the historical route contract below is the
worker's.

- Bridge: `crates/unpeel-serve` hook port, authenticated `POST /mcp/*`
  calls. Public effects use `list-presets`,
  `create-worktree`, `list-worktrees`, and `approve-write`
  (`approve-app-open` went away with Apps);
  `start-session` remains reserved for user/controller launches. Approval routes reply asynchronously (150s bridge ceiling, ~130s
  MCP client timeout). The MCP host tries launch-time `UNPEEL_APP_PORT`, then
  `~/.unpeel/app-ports` newest-first. Headless `unpeel serve` Hosts serve the
  same routes and the same shared approval queue.
- Auth: unlike hook routes, `/mcp/*` requires the `x-unpeel-auth` header matching `<UNPEEL_HOME>/mcp/auth-token` (0600; the workspace worker mints it at start and the MCP host mints it on first use via `mcp_auth::ensure_auth_token`, so a fresh workspace home never reaches its first approval prompt without one — that gap broke every agent write in a new workspace until 2026-09-16) — the endpoints can launch arbitrary commands, and localhost is reachable by browser CSRF.
- Worktree creation maps onto the same native path as its UI verb. The MCP host defaults `project_id` to the calling session's project.

> **Security scope (2026-08-14): these are cooperative controls, not
> same-UID isolation.** Hosted commands run as the user's account and are not
> sandboxed by Unpeel. The `0700` Unpeel home and `0600` MCP token protect
> against other local users and browser-origin CSRF; they do not stop code in
> a hosted session from reading same-user state or discovering local sockets.
> Consequently the Ask/Deny rules below govern agents that use
> the supported MCP surface, but must never be described as a security boundary
> against malicious shell code. A hard boundary requires a Host-owned broker
> plus OS-enforced session confinement.

Cooperative access policy — **open reads, approval-controlled writes to every
other session** (reworked 2026-08-31):

- **Reads are open across ALL sessions.** Any enabled caller can `list_sessions`/`inspect_session`/read any session in any project (`McpSecurity::permits_manifest` = caller known and not internally `Off`). The old project/worktree reach machinery was removed from the gate; `McpScope`/`mcp_default_access` survive only as decode-tolerant legacy fields (an explicit per-session `Off` override in `mcp_orchestrators` still disables a session's tools entirely).
- **Sidebar groups are organizational only.** Project roots, plain groups, and worktrees remain useful filing and layout context, but moving a session never grants or revokes authority.
- **Every write to another session goes through the app-wide write policy** stored under the compatibility key `AppState.mcp_nonchild_write_access` (`ask` default / `deny` / `allow`, `McpNonChildWriteAccess` in `state.rs`), re-read per call so changes apply live. Under `ask`, `require_session(_, Write)` first checks the persisted pair map `AppState.mcp_write_approvals` (`caller id → [target ids]`, directional); on a miss it POSTs `/mcp/approve-write` to the app with a 130s read timeout (`request_write_approval`) and the user answers the approval prompt — Allow persists the pair, Deny fails the tool call with a clear "don't retry" message. Prompts are FIFO and identical pairs coalesce; the exited-target check runs before the prompt so a dead session never asks.
- **Agent access roles (per session, sidebar right-click ▸ Agent access).** Stored as `AppState.mcp_orchestrators[<session id>] = { role, reach }` and re-read per call, so a change reaches a running agent without a restart. Roles: `read` (default, no entry), `send` (**Write** — writes to any other session skip the Ask prompt; Never allow still denies), `manage` (**Create & remove** — Write plus `sessions create` and `sessions close`). Retired lineage spellings (`write`, `orchestrator`, bare-string grants) decode as inert Read. The menu shows only for agent sessions on this Mac's own Host (the grant lives in that Host's app-state); remote Hosts have no grant verb yet.
- **Session lifecycle is user-owned by default.** Without `manage`, `create`/`close` (and the stale `start_session`/`delegate_*` names) refuse with a pointer to the role. `create` launches a preset (id or label, project-scoped first), a raw `command`, or a plain shell, in the caller's cwd and project unless given, and stamps `spawned_by = <caller id>`; `close` runs `session_ops::remove_session` only on a session whose `spawned_by` is the caller and never the caller itself. Both actions are always advertised because providers cache `tools/list`; the gate is at call time. A caller replaced by Resume gets a new id, so it loses removal rights over helpers it created before.
- **Legacy lineage is decode-only.** `parent_session_id`, `session_parents`, and the remote protocol's `parentSessionID` remain tolerated for older manifests/controllers, but current hosts never write or enforce them and current clients render sessions flat.
- **Unified approval prompts, answerable from controllers:**
  `/mcp/approve-write|browser|computer` share one pending queue
  (`PendingMcpApproval` in `MCPApprovalCenter.swift`; route handlers keep fast
  paths). Desktop and phone both show an in-pane overlay on the Session the
  grant is about (write: the destination, otherwise the caller) plus that
  Session's attention badge — never a floating window and never
  `NSAlert.runModal()`, which stalls queued main-actor work including mobile
  bootstrap. Pending prompts ride every Controller bootstrap as
  `pendingApprovals` — the HTTP `/mobile` route sets it in the route context,
  and the framed gateway route (`host.sock`, the path a window scoped to a
  sibling local workspace uses) stamps it onto the disk-built body
  (`ApprovalHub::decorate_bootstrap`; before 0.7.3 that path could answer
  prompts but was never told about them, so a scoped workspace showed no
  prompt anywhere). Answers go through `POST /mobile/approvals/answer` /
  the live `approval.answer` gateway route; first answer wins. A prompt
  nobody answers within the Host's 125 s window resolves as `timedOut: true`
  (not a decline): the MCP host tells the agent nothing was sent and to ask
  the user, instead of "the user declined". A leftover
  `mcp_app_open_approvals` key in `app-state.json` is ignored.
- **Approval lifecycle:** pairs live in `~/.unpeel/app-state.json`; an in-place Resume Agent after the managed runtime returns to its shell keeps the same Session id and therefore needs no migration. Replacement Resume/handoff paths snapshot the map before `pruneNativeState` and re-add every pair under the new Session id (both directions), using the same read-before-prune discipline as the carried access grant.
- **No launch injection (0.7):** a launch runs the preset command as typed; `SessionHostLaunch.mcp_enabled` only records the saved Sessions-domain grant in the manifest. The MCP server reaches an agent solely through its installed integration (the shim registered in the provider's own global config) — never through a flag, an environment gate, or a per-session config file. The manifest still records `mcp_enabled` and `mcp_client_registered` as distinct facts; the latter now means "the provider's config points at the shim".
- **Native UI:** Settings ▸ Agent access (Sessions section) explains open reads and per-target
  write approval, offers the app-wide write policy and gallery toggle, and lists approved
  Session-write pairs with per-entry Revoke. Changes
  apply live; nothing here drives a restart banner.

> **Removed (2026-06-22):** the per-project MCP *block* feature (`mcp_blocked_projects`, `Project.mcp_blocked`, the Settings "Block individual projects" section, host/bridge block gates) is gone. The native `AppStateFile`/`Project` decoders still tolerate the old `mcp_blocked*` keys for backward-compatible reads, but nothing writes or enforces them.

Registration per provider (all through the explicitly installed integration,
`docs/agents/providers.md` has the per-CLI file paths):

- The shim (`integrations::install::write_mcp_shim`) is rewritten by every
  integration install and by the worker's post-upgrade refresh, so it always
  execs the current `unpeel-host`; inside a hosted shell it prefers the
  exported `UNPEEL_HOST_BIN`.
- Launchers that strip their MCP children's environment (codex, cursor-agent,
  muse) get identity from `self_session_id`'s process-ancestry fallback; Kiro
  v3 passes only a declared env block, so its entry forwards the generic
  `UNPEEL_*` variables; fx and Claude inherit the hosted environment.
- Per-Session grants never appear in any config file: the gate reads
  `sessions_mcp_enabled()`/`browser_mcp_enabled()` from the calling Session's
  manifest per call. The older `UNPEEL_*_MCP_ENABLED` environment grants and
  the runtime-local aliases remain readable for configurations older builds
  wrote around a launch.

## Session schedules (`sessions` schedule / schedules / unschedule)

A schedule is bound to one Session: when it is due, the workspace worker
types its text into that Session through the same terminal recipe as
`send_text`, so the agent already there runs it as an ordinary turn
(sidebar, transcript, busy/idle, notifications, Stop). It replaces agents
writing OS scheduler jobs (launchd, cron) that ran invisible headless copies.

- Storage: `<UNPEEL_HOME>/schedules.json` (`unpeel_core::schedules`), flock
  `schedules.lock`, atomic writes, unknown keys kept; every write announces
  `state_bus::Change::Schedules` (`"schedules"`). Timing kinds: `daily`
  (local `HH:MM`, optional ISO weekdays), `interval` (≥ 5 min), `once`.
- Runner: `unpeel-serve` `schedule_runner.rs`, every 15 s from the worker
  tick. Due and idle → delivered. Busy/blocked/starting → retried for up to
  an hour, then skipped. Stopped → for a **user** schedule
  (`created_by: "user"`), resumed first (the Controller's Resume — which
  mints a new Session id, so `session_ops` re-points `schedules.json` to
  the replacement; an agent that quit to its live shell gets Resume Agent),
  then delivered once its agent is idle; not back within 3 min → `skipped:
  the agent didn't come back up`. The user set the schedule up, so bringing
  its agent back is the scheduled action, not a surprise one. An **agent's**
  schedule (`created_by: "session:<id>"`) never restarts anything: stopped
  → `skipped: session stopped`, agent quit → `skipped: no agent running`
  (both stay enabled). Removed → disabled at once. Missed by more than 12 h while the Host was off →
  skipped; a shorter outage catches up once. Results land in
  `last_result` (`delivered` / `skipped: …` / `failed: …`).
- A schedule is a message **to an agent**, never a shell command: creating
  one requires an agent Session (launched as an agent, or one running in it
  now). When it comes due and nothing can bring an agent back (a plain
  shell with no resumable agent) it is skipped as `skipped: no agent
  running` — nothing is ever typed into a shell. The message arrives with a
  `[scheduled message, id:…, <when>]` header line; another agent's schedule
  arrives as `[scheduled message from id:<creator>, id:…, <when>]`.
  Text starting with `/` (`/loop 5m …`, `/compact`) is a command for the
  agent and is typed bare, so the slash command still runs — only for user
  schedules and an agent's schedule on its own Session. Another agent's
  slash command is refused at creation and, if one exists anyway, headered
  (never run as a command).
- Policy: an agent may schedule its own Session without a prompt (a
  delayed, user-visible reminder, not a self-write loop); another Session
  follows the `send_text` write policy at creation, when the agent edits it
  (anything but a pause), and again at every delivery — there without a
  prompt (`mcp_host::session_write_allowed_without_prompt`: Ask without a
  remembered approval is no), skipping as `skipped: write access revoked`
  (not disabled, so re-granting resumes it). Session ids are validated
  (`controller_api::valid_session_id`) on every MCP schedule path and in
  the runner; hand-edited invalid entries are hidden from every reader and
  never run, but stay in the file untouched. Agents update/remove only schedules
  that target their Session or that they created. Cooperative, like the rest
  of the policy: hosted commands can edit the file directly.
- Surfaces: MCP `sessions` actions `schedule` (create; `schedule_id` to
  update text/timing/`enabled`), `schedules`, `unschedule`;
  `unpeel schedules` (inside a Session it takes the MCP path); the Mac app
  (Local scope) reads the file, shows a clock badge on the bound Session, a
  per-schedule submenu, and Activity ▸ Scheduled, and makes the user's
  pause/resume/send-now/remove edits under the same lock.
- Host protocol (minor 27): bootstrap `schedules` (`schedules.read`) and
  `POST /mobile/schedules` (`schedules.set`: create / pause / resume /
  runNow / remove), shared by both Host kinds through
  `schedules::controller_response`. Controller-created schedules are
  `created_by: "user"`. The phone shows a clock on the bound Session and a
  Schedules section (with Add) in its organize sheet; the Mac's remote scope
  does not consume it yet.

## Apps and skills removed

Unpeel Apps (Markdown, Files, Diffs, Usage, and the App Kit) were removed from
the product, and with them the `apps` MCP domain (`list`, `describe`,
`search`, `context`, `open`), the root `skills` registry, App runtime
detection and branding, the `app-title.json` / `app-context.json` markers,
the hosted-App `/notify/<session_id>` alert route, the managed
`~/.unpeel/apps/bin` launch PATH entry, and the companion-Session panel
bindings `apps.open` created. `sessions.current` still reports the caller's
four direct spatial neighbors; a neighbor is now always a terminal or agent
Session. An MCP client that cached the old tool list gets an error result
for `apps`/`skills`; neither is advertised.

## Dual-era MCP transport (Cloudflare/MCP v2 review, 2026-08-23)

The local stdio server accepts both the shipped initialize-era protocol and
the 2026-07-28 discovery protocol described in Cloudflare's MCP v2 review:

- legacy `initialize`, `tools/list`, and `tools/call` response shapes remain
  unchanged for existing CLIs;
- modern clients start with `server/discover` and send
  `params._meta["io.modelcontextprotocol/protocolVersion"]` plus the client
  capabilities object on every request;
- unsupported versions fail with `-32022`; every modern success includes
  `resultType:"complete"` and server-info metadata;
- discovery/tool-list caching is `ttlMs:0`, `cacheScope:"private"`, because
  authorization is caller/Host-specific.

Do **not** advertise `io.modelcontextprotocol/ui`: Unpeel serves no MCP Apps
iframe resources. Streamable-HTTP method headers and
OAuth are irrelevant to this local stdio transport. In-flight cancellation is
implemented (2026-08-23) as a reader/worker split, deliberately **not** full
concurrent dispatch: tool calls run strictly in submission order on one
worker thread, because pipelined callers depend on that ordering and one
caller's verbs must never race each other. The reader thread stays live to answer fast protocol methods
(`ping`, `tools/list`, discovery) and to observe `notifications/cancelled`:
cancelling a queued call skips it, cancelling the in-flight call unwinds its
poll loop within ~250ms (`mcp_cancel::bail_if_cancelled` in every wait
loop), and the response is dropped per spec. A cancellation cannot interrupt
a blocking approval-bridge read, but the approved effect is suppressed at
the post-approval boundary — an approval answered after cancellation never
types into the target. EOF still drains the queue
completely, so piped batch callers keep exact sequential behavior. Process
proof: `crates/unpeel-host/tests/mcp_cancel_process.rs`.
MRTR/input-required should be added only for actual MCP-client elicitation,
not as a replacement for Unpeel's Host/Controller approval UI.

**Tasks and progress (0.8.1).** A long call can run as an MCP task
(`mcp_tasks.rs` state, `mcp_tasks_wire.rs` wire). 2025-11-25 clients see the
`tasks` capability in `initialize` and `execution.taskSupport: "optional"` on
the `browser` tool; a `tools/call` with `params.task` is answered at once with
`{task}` and runs on its own thread (outside the ordered worker queue: a task is
asynchronous by request), with `tasks/get`, `tasks/result` (blocks until
terminal, `_meta["io.modelcontextprotocol/related-task"]`), `tasks/list`,
and `tasks/cancel`. 2026-07-28 clients get the
`io.modelcontextprotocol/tasks` extension in `server/discover`; the server
answers `resultType: "task"` only to a request that declares the extension and
only for `browser` `request_takeover` and `request_input` (the calls that wait
on a person),
and serves `tasks/get` (terminal states inline `result`/`error`) and
`tasks/cancel`; without the extension those methods answer `-32021`.
Cancelling a task flips the same `mcp_cancel` token, so `request_takeover`
and `request_input` withdraw their request. Tasks live in memory for the server process (TTL 30
min). A tool reports state through `mcp_progress::report`: a task's
`statusMessage`, and `notifications/progress` on the request's
`_meta.progressToken` for plain calls and 2025 tasks (2026 tasks carry no
progress, per the extension).

References: `https://blog.cloudflare.com/mcp-v2/` and the official
`https://modelcontextprotocol.io/specification/2026-07-28/server/discover` /
`basic/versioning` / `server/utilities/caching` sections.

Debugging: `mcp-host` lines in `~/.unpeel/hooks/trace.log`. Test with `printf '...' | unpeel-host __mcp__`.
