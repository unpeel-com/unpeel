<!-- Split out of the repo-root AGENTS.md (2026-08-05). The root AGENTS.md holds the map, hard rules, and invariants; this file is the full detail for its topic. -->

## Built-in Browser MCP (Browser Access)

Unpeel ships a second first-party MCP server that gives an agent session a real
browser. Design rationale and verified engine findings:
the private "browser-mcp-deep-check" design record (the engine has **no MCP mode of its
own** — Unpeel authors the server and owns the tool schema).

> **Security scope:** the separate browser profile isolates browsing data from
> the user's normal browser; it does not isolate the hosted process. On/Ask/Off
> and site rules are cooperative controls for agents using Browser MCP, not a
> sandbox against commands running as the same OS user. Same-user code can read
> local Unpeel state and invoke local tools outside this wrapper. Do not call
> these settings a hard security boundary.

- Server: `crates/unpeel-core/src/browser_mcp.rs`, run as
  `unpeel-host __browser_mcp__` (stdio JSON-RPC, hand-rolled like `mcp_host.rs`).
  Caller identity via `UNPEEL_SESSION_ID`. 13 tools (`browser_open`,
  `browser_snapshot`, `browser_click`, `browser_fill`, `browser_type`,
  `browser_press`, `browser_get`, `browser_screenshot`, `browser_wait`,
  `browser_scroll`, `browser_console`, `browser_close`, `browser_context`), each
  translated into one CLI invocation of the bundled `agent-browser` engine. The
  server builds the argv itself, so agents can never pass policy-overriding
  flags. `browser_context` is always callable (it explains access state); the
  rest are gated per call.
- Engine: `agent-browser` in its experimental `--native` mode
  (`AGENT_BROWSER_NATIVE=1`) — a pure-Rust CDP daemon driving the **system
  Chrome/Chromium**, no Node/Playwright/Chromium download. Verified live: open,
  snapshot refs, screenshot, allowed-domains enforcement. Binary resolution
  (`resolve_engine_binary`): `UNPEEL_BROWSER_BIN` env → sibling of `unpeel-host`
  (packaged layout) → `~/.unpeel/browser/bin/agent-browser` → PATH (dev).
  `agent-browser` is pinned to **0.34.0**. Every Unpeel Session still gets an
  independent engine daemon, `unpeel-<session-id>`, with sockets under
  `~/.unpeel/browser/sockets`; by default those daemons use pinned-tab mode to
  attach to one project-owned Chrome process, so each Session controls exactly
  one tab in the project's shared browser window.
- Remote CDP mode: a Host provisioner may write an owner-only regular file at
  `~/.unpeel/browser/remote-cdp.json` (`0600`, never a symlink):

  ```json
  {
    "schema": 1,
    "endpoint": "wss://provider.example/cdp?token=secret",
    "provider": "upstash"
  }
  ```

  When present, the same native `agent-browser` binary receives the endpoint
  through its `AGENT_BROWSER_CDP` launch environment instead of launching
  system Chrome. Authenticated `wss://` endpoints are accepted, as is a bare
  numeric port that `agent-browser` resolves strictly on loopback. The latter
  is for Host platforms that provision Chromium inside the same container;
  Upstash Browser currently uses
  `{"schema":1,"endpoint":"9222","provider":"upstash"}`. Credentialed
  endpoints are read per call, replaced with `<remote-cdp-url>` in engine
  output, never placed in argv, app-state, or a Controller DTO, and represented
  in daemon binding state only by SHA-256. Each Session attaches with pinned-tab
  semantics, so concurrent agents cannot silently take over one another's tab.
  A rotated endpoint replaces a verified browserless per-session daemon before
  the next command; switching away from a live browser binding fails closed
  until `browser_close`. The endpoint remains visible to the same Unix user through
  the environment/config file, so Browser MCP's existing cooperative-security
  caveat still applies. The provider owns browser-process/profile isolation
  and remote downloads; Unpeel still owns MCP access policy and writes screenshots into
  the Session artifact/gallery paths. Provisioning and refresh code must write
  the file atomically with `0600` permissions and must not place the provider's
  broader API key in the Box.
  Live Upstash verification on 2026-08-16 found that its SDK-minted WSS URL
  works with `playwright-core`, while `agent-browser` 0.27.0 and the
  then-pinned 0.31.1 both received HTTP 400 from that proxy. The Box-local `9222` binding
  passed the complete Browser MCP path and is the supported Upstash form until
  that client/proxy mismatch changes.
  `UNPEEL_TEST_REMOTE_CDP_URL='wss://…' scripts/verify-browser.sh`
  exercises this path end to end when a disposable provider endpoint is
  available; the ordinary smoke remains local-only when it is absent.

  An authenticated-WSS smoke test with a macOS Host, agent-browser 0.34.0,
  and a disposable [Cloudbrowser virtual browser](https://cloudbrowser.tv/virtual-browser)
  opened a test page and captured a screenshot. After `browser_close`, a
  fresh CDP connection confirmed that the Session's pinned tab was gone and
  the pre-existing tab was still open. To check cleanup with another provider,
  start with a disposable browser and a known tab, then reconnect independently
  after `browser_close` and check that only the Session's tab was removed.
- Artifacts: with the default Settings ▸ Agent access auto-gallery toggle,
  screenshots land in
  `~/.unpeel/app-sessions/<id>/artifacts/browser/screenshots/`; when disabled,
  ordinary captures land in the unlisted `.../browser/captures/` directory
  until the agent calls Sessions `add_to_gallery` (or requests the screenshot
  with `gallery: true`). In separate-per-Session mode downloads use
  `.../downloads/` via `AGENT_BROWSER_DOWNLOAD_PATH`; the default shared
  project browser keeps downloads under
  `~/.unpeel/browser/projects/<project-key>/downloads/`. Tools return their
  paths. Phone screenshot requests explicitly set `gallery: true`.
- Grants (`state.rs`, reworked 2026-07-18): `BrowserAccess` is now
  `off`/`ask`/`on` — a three-mode picker with **On
  ("Allow") as the default** (the engine uses an Unpeel-managed project
  profile with no access to the user's own browser, so it does not expose
  personal logins; Settings ▸ Agent access ▸ Browser access ▸ Off is the master disable).
  Under `ask`, a session's first browser action blocks on an approval alert
  (`/mcp/approve-browser`, `MCPBrowserApproval.swift`); Allow is remembered
  in `browser_approvals`, pruned when the session is removed and carried
  on restart. Grants are revocable in Settings ▸ Agent access. `On` serializes as
  `"on"` for wire compat; `from_state_str` accepts `"allow"` as a synonym.
  Browser MCP is also **experimental** in the native app (Settings ▸
  Features ▸ Experimental; `AppFeature.browserMcp`, env
  `UNPEEL_DEV_BROWSER_MCP=1`), gating
  the Settings ▸ Agent access page and native launch injection. Headless/CLI
  launches have no native UserDefaults feature layer, so they derive launch
  injection directly from the shared `browser_default_access` setting. There
  is still **no per-session override map** (the legacy `browser_access`
  deviations map is decode-tolerated, never written). Elevated future modes
  (shared/copied Chrome profile, live CDP) must stay opt-in. The server
  re-reads access and approvals per call, so changes apply live.
- Injection is per-session at launch (`SessionHostLaunch.browser_mcp_enabled` =
  native experimental flag on, where applicable, &&
  `browser_default_access != off`; malformed explicit access fails closed),
  recorded as the `browser_mcp_enabled` domain grant; the separate
  `browser_client_registered` bit records automatic provider setup. Since 2026-07-18
  the browser tools ride the **unified `unpeel` server** for new launches (the
  `browser` action tool, advertised only when the domain grant is set — see
  the unified-surface note in the Sessions MCP section); there is no separate
  per-provider browser config anymore. The standalone `__browser_mcp__` argv
  and the legacy per-domain config files remain for sessions launched
  pre-unification.
  Flipping the app-wide default **on** takes effect in a newly configured
  terminal (there is no per-session reload banner); **off** applies live
  through the per-call gate.
- Lifecycle: the engine daemon + project Chrome deliberately outlive the
  provider CLI, so `UnpeelStore.killAndCleanup` also spawns
  `unpeel-host __browser_cleanup__ <id>`. Cleanup explicitly closes that
  Session's pinned tab before its daemon, removes every daemon sidecar, and
  drops its project membership. Other Session tabs stay alive; the project
  owner closes Chrome only when the final live/recent Session member is gone.
  A one-hour owner idle timeout is the crash fallback. Browser access is
  app-wide, so a restart relaunches under the same global default — no
  per-session grant to carry.
- **Logins under site rules (`browser_logins.rs`).** The pinned engine
  refuses `--allowed-domains` with a profile, a CDP-attached browser, or
  `--restore` (any of them can replay a non-allowlisted origin before
  containment). So with site rules set and browsing data kept per project,
  each Session's browser is fresh, and Unpeel keeps a per-project-tree cookie
  jar instead (`~/.unpeel/browser/projects/<key>/site-logins.bin`, AES-256-GCM
  with `browser/state-key`, flocked). After each page action (and before
  close) `state save` dumps cookies into a private `tmp/` dir (the engine
  writes it 0644; read and deleted at once); only cookies for allowlisted
  hosts are kept (`.d` domain cookies need `d` or `*.d`). When a Session's
  daemon is not running, the jar is replayed with `cookies set` commands fed
  to `batch` on stdin (values never in argv), retried while a just-closed
  daemon releases its socket. Cookies only; local storage is not kept.
  `cookies set --curl <file>` is unusable here (it forces the current page's
  host) and `cookies get` only lists the current page.
- Engine options (`AppState.browser_settings`, `BrowserSettings` in
  `state.rs`): `headed` (default true — visible window; false = headless,
  screenshots still work), `allowed_domains` (engine-enforced allowlist with
  wildcards; blocks navigation, sub-resources, and WebSockets), `profile_mode`
  (`"project"`, the default, = one persistent Unpeel-managed browser
  window/profile per project tree under `~/.unpeel/browser/profiles/`, with a
  pinned tab per Session and shared cookies/logins; `"workspace"` = the same
  but one window/profile for every project in the workspace home, scope root
  `unpeel-workspace`, so an account signed in once serves every project;
  `"session"` = a separate
  ephemeral browser per Session — neither ever uses the user's own Chrome
  profile), `executable_path` (custom Chromium-based browser; empty =
  auto-detect Chrome), `show_cursor` (default true — before each
  click/fill/type-into-target the server injects a fixed-position pointer
  overlay into the page and glides it to the target's center via `get box
  --json` + `eval`, so a human watching the headed window can follow the
  agent; strictly best-effort and headed-only, `maybe_show_cursor` in
  `browser_mcp.rs`). All read per engine invocation (`load_options` in
  `browser_mcp.rs`) so Settings changes apply to the agent's next browser
  action with no restart. The server also passes the app's `theme`
  (dark/light) as the page color scheme and `AGENT_BROWSER_MAX_OUTPUT`.
- Native UI: Settings ▸ **Browser** only (engine status probe, the single
  app-wide access picker, Options — window/browsing data/clear/browser app,
  Site access rules) in `SettingsView.swift` (`BrowserSettingsPanel`). There is
  no sidebar Browser Access menu. `UnpeelStore.setDefaultBrowserAccess` /
  `updateBrowserSettings` / `clearBrowserProfiles` are the write paths.
- **The Node "full engine" mode is ruled out** (product decision 2026-07-02):
  Unpeel stays a lightweight Swift app and will never ship or require a Node
  runtime. Everything that lives only in the engine's Node/Playwright daemon
  — video recording (native `record` silently writes no file), traces,
  and the iOS Simulator path — is therefore "needs an upstream
  native-daemon contribution" (CDP `Page.startScreencast` is the natural PR),
  never "detect/enable Node". (Viewport streaming is no longer on this list:
  the pinned 0.34.0 native daemon streams frames and accepts input — see
  Browser Live below.) Deferred by choice, not blocked: action
  policies/confirmations, the engine auth vault, per-origin header injection,
  extensions.
- Debugging: `browser-mcp` lines in `~/.unpeel/hooks/trace.log`. Test with
  `printf '...' | UNPEEL_SESSION_ID=<id> unpeel-host __browser_mcp__`.
- **Host-owned install (2026-09-03, open-source prerequisite 2):** the pin
  is `protocol/browser-engine-v1.json` (`version`, `license`, the Apache-2.0
  `notice` URL + sha256, and one `{platform, url, sha256}` per
  `darwin-arm64` / `darwin-x64` / `linux-x64` / `linux-arm64`, pointing at
  the upstream GitHub release assets — byte-identical to the npm package's
  `bin/` binaries; the two darwin hashes are the ones `build-app.sh` checks).
  `unpeel_core::browser_engine` embeds it (`pinned()`) and installs the
  platform binary into `~/.unpeel/browser/bin/agent-browser`
  (`ensure_installed(home)`): accept a copy whose sha256 matches; otherwise
  stream the download over the rustls `http_fetch::get_to_file` path
  (redirects followed, 64 MiB cap, one 64 KiB read buffer straight into a
  `.part` file with an incremental sha256 — the body never exists in memory,
  so a worker that installs at start keeps its footprint; a failed or
  mismatched download removes the `.part`), verify the hash **before** the
  rename into place, write
  `LICENSE-agent-browser.txt` (hash-verified) and `agent-browser.version`
  next to it, `chmod 755`, one `browser-engine` line in
  `~/.unpeel/hooks/trace.log`. An exclusive flock on `browser/bin/.lock`
  serialises installers: a second one waits, re-verifies, and finds the
  first one's work. No Node, no npm, no JS shim, ever.
- **When it runs:** (a) `unpeel browser install [--check] [--json]`
  (`docs/agents/cli.md`); (b) the workspace worker calls `ensure_installed`
  once at start on a background thread and publishes
  `serve.json.browserEngine = {state: ready|installing|failed, version,
  path, error}` (additive; a failure is a trace line + that status, never a
  startup failure — `docs/agents/serve.md`). `UNPEEL_BROWSER_ENGINE_INSTALL=0`
  opts the worker out (state `disabled`, no thread, no network; benchmarks
  and hand-managed Hosts); (c) the MCP server resolves the
  engine per call.
- **Resolution order** (`browser_engine::resolve`, shared by the MCP server,
  the CLI verb, and `verify-browser.sh`): `UNPEEL_AGENT_BROWSER_BIN` (the
  older `UNPEEL_BROWSER_BIN` still works) → the managed
  `~/.unpeel/browser/bin/agent-browser` **only if it verifies** against the
  pin (a stale copy is skipped, not used) → `agent-browser` next to the
  running `unpeel-host` (the app bundle; a compatibility candidate until the
  repo split removes bundling) → `PATH`. A missing engine is the same
  clear MCP error as before plus the `unpeel browser install` hint and, when
  the managed copy exists but is stale, its recorded version.
- **Linux / no browser:** the engine drives a system Chrome/Chromium and
  Unpeel never installs one. `unpeel browser install [--check]` exits 4 and
  the MCP error names what was looked for (`google-chrome`,
  `google-chrome-stable`, `chromium`, `chromium-browser`, `chrome`,
  `brave-browser`, `microsoft-edge` on PATH; the `/Applications` bundles on
  macOS) when none exists. `linux-cli.yml` proves the pinned linux-x64
  binary installs and runs (`agent-browser --version`) in the same Bullseye
  image the archive is built in, and that `--check` reports the missing
  browser there.
- Bundling: none since 0.5.0 — `build-app.sh` no longer copies an engine
  or its notice into the app; the Host-installed copy is the engine, and
  Settings ▸ Agent access shows `serve.json.browserEngine` (ready / installing /
  failed / disabled with the error and the `unpeel browser install` fix).
  A copy next to `unpeel-host` is still honoured as a compatibility
  resolution candidate for older bundles.
- **Engine bump procedure:** update `version`, every `sha256`, and the
  `notice` in `protocol/browser-engine-v1.json` from the real release assets
  (`shasum -a 256` of the GitHub assets; they must equal the npm `bin/`
  files), bump `AGENT_BROWSER_EXPECTED_VERSION` + hashes in `build-app.sh`
  while bundling remains, run `cargo test -p unpeel-core browser_engine`,
  then `clients/native/verify-browser.sh` against a blank home.
- Shared-project **logins** persist in the project profile in 0.34.0 (the live
  smoke proves a cookie survives a full browser restart). Unpeel also keeps
  the engine's encrypted state save/restore enabled as a recovery layer
  (`AGENT_BROWSER_SESSION_NAME=unpeel-proj-<root>` plus a per-install
  `AGENT_BROWSER_ENCRYPTION_KEY` →
  `~/.agent-browser/sessions/*.json.enc`). This remains entirely separate
  from the user's own browser profile. Do not re-attempt cookie-DB copying;
  the old native engine's mock-keychain behavior made it unsafe and it is not
  needed for project sharing.
- **Shared project window (implemented 2026-08-17):** `profile_mode=project`
  launches one project-owner engine/Chrome with the persistent profile, reads
  its loopback WebSocket CDP endpoint, and attaches each Session's own daemon
  with `AGENT_BROWSER_PIN_TAB=1`. The binding marker contains only a project
  key plus an endpoint hash; the validated loopback endpoint and owner record
  are owner-only files under `~/.unpeel/browser/projects/<key>/`. Worktree
  projects resolve to their top-level parent, matching the existing project
  tree scoping. Site allowlists currently cannot be combined with an attached
  CDP browser, so setting site rules deliberately falls back to the separate
  per-Session browser mode and reports that limitation in `browser_context`.

## Browser Live (watch and take over)

Controllers can watch a Session's agent browser live and take control of it
(protocol minor 26, capabilities `browser.live.read` and `browser.takeover`;
`crates/unpeel-core/src/browser_live.rs`, routed by `controller_api` so both
Host kinds and every transport carry it).

- The pinned engine's native daemon streams its pinned tab over a loopback
  WebSocket whose port is in the `<socket-dir>/unpeel-<session>.stream`
  sidecar, and accepts pointer/keyboard input on the same socket. The Host
  reads the sidecar (and checks the `.pid` is alive) — it never runs
  `agent-browser stream status`, which spawns a daemon for an unknown
  session. One engine connection per Session lives in the worker, shared by
  all viewers, and closes after 30 s without a poll unless a lease is live.
- `GET /mobile/browser-live/frame` long-polls the newest JPEG frame after
  `after_seq` (latest-frame semantics are the backpressure). `GET
  /mobile/browser-live/state` reports availability and any lease.
- Both replies carry `url` (string, or null while unknown): the active tab's
  top-level URL, so a person can see which site they are typing into. It
  comes only from the engine stream's own `url` (main-frame navigation) and
  `tabs` (active tab) messages, never from page content or agent-written
  files; userinfo (`user:pass@`) and control/format characters are removed
  and it is capped at 2048 characters.
- Every engine frame is validated when it arrives (JPEG magic, a parseable
  header, at most 8192 px per edge and 16 MP) and dropped otherwise, so no
  viewer is ever served raw engine bytes; relay compaction decodes with a
  64 MiB buffer cap and is computed once per frame.
- Engine writes have a 2 s timeout, `close` shuts the socket down through a
  separate handle (never waiting on the writer), the global viewer map is
  never held across a connect or a close, and one input request translates
  to at most 4096 engine messages.
- Over Link, at most one frame long-poll per relay connection and two in
  total park a dispatch worker; further polls are answered at once
  (`wait_ms=0`: the newest frame or `unchanged`).
- `POST /mobile/browser-takeover` / `browser-takeover-end` take and return
  the Session's single control lease (default 10 min, max 30, holder re-take
  renews; `force: true`, sent only on a person's explicit Take over, moves it
  from another of the owner's Controllers). The lease records
  `lastSeenAtUnixMs`, refreshed (at most every 10 s) by the holder's frame
  polls, state reads, and input; a lease whose holder has not been seen for
  30 s has ended and is removed (`HOLDER_SILENT_MS`), so an app that quit or
  a sheet that closed mid-request never blocks the agent until expiry. The
  Mac and iPhone also hand back a grant that arrives after their view
  closed. `POST /mobile/browser-live/input` accepts typed pointer/key/text
  events only from the lease holder; the Host validates and translates them.
- While a lease is live (`<session-dir>/browser-takeover.json`), every
  Browser MCP page tool except `browser_request_takeover` and
  `browser_context` refuses with `blocked: human_takeover` — reads included
  (`snapshot`, `get`, `screenshot`, `console`, `wait`), so the agent cannot
  read what the person types (a password field's value, a 2FA code).
- **Streaming is off unless someone watches.** Browser MCP runs `stream
  disable` right after it starts a daemon (and on the project owner daemon,
  whose page nobody views), unless a Controller polled the live view in the
  last 45 s (`<session-dir>/browser-live-viewing`). The first frame poll runs
  `stream enable` (only when the daemon's pid is alive, so it never spawns
  one) and the Host switches it off again when the viewer idles out.
- **Agent asks for a person:** `browser_request_takeover {reason,
  wait_seconds≤900}` records `<session-dir>/browser-takeover-request.json`,
  POSTs `/mcp/browser-takeover-request` to the worker (one Activity entry and
  a needs-input notification with the reason, through the ordinary
  notification path), and waits until a person takes the lease and returns
  it. While the request is open the Host publishes the Session as
  attention (blocked on the user), even over a program's `working` report
  (`sessions.rs` `derive_status_with_source`). The unified `browser` tool
  declares `reason` and `wait_seconds` (its schema is closed; a test checks
  every action's parameters are declared). The live views show the reason with a Take over button
  (`takeoverRequest` in the frame/state replies). The agent is told to
  re-snapshot afterwards; it never asks for passwords in chat. Only a lease
  taken after the request answers it (`takeover_held_since`), so a leftover
  lease never reads as "took over and returned". The wait reports "waiting
  for a person" / "a person has control" as MCP progress or task status, and
  can run as an MCP task (see `sessions-mcp.md`). The worker
  notifies only for a request file that exists and is under 60 s old, shows
  the file's reason (not the POST body's), and notifies at most once per
  request id and once per 30 s per Session. Every reason — from the tool,
  the route, or a file read — goes through one sanitizer
  (`browser_live::sanitize_takeover_reason`: line breaks and whitespace runs
  become one space, control and format characters such as bidi overrides and
  zero-width characters are dropped, trimmed, capped at 280 characters).
- **Agent asks for a value:** `browser_request_input {reason, kind:
  code|text|secret, target?, submit?, wait_seconds≤900}` (also a task-capable
  wait) is for one value the agent cannot get itself — a two-factor or SMS
  code sent to the person's phone, a CAPTCHA answer. It records
  `<session-dir>/browser-input-request.json` (0600, no value), POSTs
  `/mcp/browser-input-request` (same notification path and gate as a
  takeover request, with its own throttle key; the body is the reason), and
  the Session shows as blocked. Summaries carry `browserInputRequest`
  (`{requestID, reason, kind, requestedAtUnixMs}`) and the frame/state
  replies `inputRequest`. A Controller answers with `POST
  /mobile/browser-input {sessionID, requestID, value}` (capability
  `browser.input`; 409 `no_request`/`stale_request`; the reply never echoes
  the value) or declines with `POST /mobile/browser-input-dismiss`. The
  answer goes to `<session-dir>/browser-input-answer.json` (0600), which the
  waiting call deletes as it reads it. With `target`, Unpeel types the value
  there through the engine's `batch` on stdin (never argv; then Enter with
  `submit`) and the agent is told only that it was entered; the engine's
  output is not passed on, and a failure discards the value. `target:
  "focused"` (or `focused: true`) types it as real key events (`keyboard
  type`) into whatever has focus — for a field in a cross-origin frame the
  snapshot cannot see into (Apple's sign-in) or a code split into one box
  per digit — and only when the Host's focus check says `editable` or
  `frame`; otherwise the value is discarded and the agent is told to focus
  the field (click it) and ask again. A `secret` may use it. Without
  `target`, a `code`/`text` value is returned; `secret` requires `target`.
  The value never reaches `trace.log` or any other file. The iPhone opens a
  sheet (number pad and one-time-code autofill for codes, a secure field for
  secrets) once per request; the Mac shows a card in the pane and in the
  Browser Live sheet, which never takes focus by itself.
- Frames are never written anywhere: not artifacts, gallery, logs, or the
  state bus. The engine socket itself is unauthenticated loopback, so this is
  the same cooperative boundary as the rest of Browser MCP; the lease is a
  single-driver product rule, not a sandbox.
- Real-engine proof: `cargo test -p unpeel-core
  browser_live::tests::real_engine -- --ignored` (needs Chrome and an
  installed engine).
- iPhone: the globe button in an agent Session's top bar opens the live view
  (tap = click, drag = scroll, a text field types into the page, Take over /
  Return control). Mac: right-click an agent Session (or a pane's More menu)
  ▸ **Watch browser**; mouse, scroll, drag-select, and keyboard go to the page
  while in control.
