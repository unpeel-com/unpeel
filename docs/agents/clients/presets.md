<!-- Split out of the repo-root AGENTS.md (2026-08-05). The root AGENTS.md holds the map, hard rules, and invariants; this file is the full detail for its topic. -->

## Presets and Quick Presets

Preset model (`Preset` in `crates/unpeel-core/src/state.rs`):

- `id`, `label`, `command`, `project_id` (optional), `enabled`, `quick_launch`.
  `enabled` turns a command off without deleting it: a disabled command is
  kept and editable but is not offered by launchers or preset starts.

Where presets are stored (since the overlay migration, 2026-08-08):

- **`~/.unpeel/app-state.json` `presets` is the single source of truth — the
  array order is the command order.** Both UIs read and write the shared file: the app
  edits it through `PresetStateFile.swift` (raw-JSON read-modify-write that
  preserves unmodelled keys, atomic temp+rename — the Swift twin of the Rust
  `app_state::edit`), and the CLI (`unpeel presets`) through `app_state::edit`.
  The app notices CLI writes via its FSEvents watcher on the file.
- The one-time fold: `migrateOverlayPresetsToSharedFile` (UnpeelStore) folds
  the legacy UserDefaults overlay (`unpeel.native.presets` added/edited/
  removedIDs + `unpeel.native.presetOrder`) into the file at launch and sets
  the top-level marker `native_preset_overlay_migrated: true`. The overlay
  keys are left in place (defaults are shared by bundle id — an older build
  running side by side must keep its state) but are never read again once
  the marker is set; every reader (app `rebuildPresets`, the CLI's
  `fallback_presets`, `unpeel presets list`) skips overlay presets when the
  marker is present. A file that exists but fails the typed decode is never
  folded over (`allowFold` guard). **Do not add new preset UserDefaults
  overlays or client-side preset caches — edit the file.**
- Un-migrated installs (app not yet run since the change): `unpeel presets
  list` shows overlay-held presets read-only, tagged "in the app — open it
  once to migrate".
- The native app is **global-presets-only** by design: Tauri-era
  project-scoped rows (`project_id != null`) are dropped from its view on
  decode but preserved in the file across rewrites. It does not read the
  Tauri-era per-project `<project>/.unpeel.json` presets.

Quick preset selection rules (`Presets.swift`):

- Any non-empty command can be marked `quick_launch` (`sanitized()` mirrors the Host's `sanitize_preset_quick_launch`): catalog agents follow their descriptor flag, and plain custom commands get their own chip (keyed `custom:<preset id>`, drawn with the terminal glyph and named after the label). Only the blank-terminal pseudo-preset is excluded.
- Quick access is selected once per agent. The
  sidebar strip shows **one chip per agent** (`collectQuickPresetGroups` →
  `QuickPresetGroup`): one command launches directly; multiple commands
  render the chip as a dropdown menu
  (`QuickPresetMenuChip` in `SidebarView.swift`).
- A blank-terminal pseudo-preset (`command == ""`) launches a plain shell instead of an agent CLI.

### Commands

GitHub sign-in and Git identity live in Settings → Git; see [Git settings](git-settings.md).

Settings ▸ **Commands** is the presets list for the selected Host, including
local loopback: one row per saved global command, in the `presets` array
order. Commands are added, edited, reordered, starred for Quick Launch,
turned on or off (`enabled`), and removed through `settings.presets.set`;
the shared preset array stays the single truth and preserves unknown fields
and legacy project rows. The older Agents, Plugins, Presets, Agents & Apps,
and MCP Settings routes open Commands; the Sessions use and Browser use
routes open Agent access.

A command whose executable is a known agent (it matches an entry in
bootstrap's `workspaceSettings.availableAgents`) shows that agent's **Unpeel
integration** (hooks + the `unpeel` MCP server registered in the CLI's own
configuration, once per Host) inline: whether one exists
(`integrationInstallable`), whether it is installed (`integrationInstalled`),
what the installer edits (`integrationSummary`), and the provider's own
registration command for hand setup (`integrationManualCommand`, with the
Host's `mcpShimPath`). Its **Install integration** runs the Host's
`integrations.install` verb. Hooks are the busy/idle authority; a runtime
with declared screen rules reads busy/idle from the screen without them, and
detection alone grants identity.

Unpeel does not install agent CLIs: commands run exactly as typed, and the
user installs the CLIs themselves. `availableAgents` still reports whether
each agent's binary is installed on the Host (never inferred from local
PATH). The Plugins page, plugin activation (`plugin_activation`,
`settings.plugins.set`), plugin order (`plugin_order`,
`settings.plugins.order`), and the update checks
(`settings.plugins.updates.read`, `GET /mobile/plugin-updates`) were removed
with Unpeel Apps. A one-time Host migration folded them into the presets
array: generated agent defaults became saved presets, the stored plugin order
became the array order, and deactivated entries became `enabled: false`.

Legacy UserDefaults preset migration and first-run usage seeding continue to
fold into the shared file once; no new Controller-side preset overlay is added.

The preset wire carries optional `projectID` for legacy rows. Controllers show
only global rows; editing, removing, and reordering global commands preserve
project overrides, including overrides that reuse a global preset ID.

For a private-home UI snapshot, combine `UNPEEL_SNAPSHOT` with
`UNPEEL_OPEN_SETTINGS=agents` to open Settings ▸ Commands.
