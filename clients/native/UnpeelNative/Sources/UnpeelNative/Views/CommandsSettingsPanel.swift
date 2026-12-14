import SwiftUI
import UnpeelShared

/// Settings ▸ Commands: the selected Host's launch commands (presets), in
/// launch order. Add, edit, star for Quick Launch, switch on/off, reorder,
/// and remove — every edit is one `settings.presets.set` patch, so a remote
/// Host renders and behaves identically. A command that runs an agent CLI
/// with an installable Unpeel integration offers it inline
/// (`integrations.install`); installing agent CLIs themselves is the user's
/// business, outside Unpeel.
struct CommandsSettingsPanel: View {
    @ObservedObject var runtime: RemoteHostRuntime
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    // Only the small row modifiers observe drag publications.
    @State private var drag = CommandListDragController()
    @State private var pending: [String: Int] = [:]
    @State private var enabledOverrides: [String: Bool] = [:]
    @State private var quickOverrides: [String: Bool] = [:]
    @State private var orderOverride: [String]?
    @State private var newCommand = ""
    @State private var errorMessage: String?
    @State private var pendingIntegrations: Set<String> = []
    @State private var integrationErrors: [String: String] = [:]
    @State private var showManualSetup = false

    private var canEdit: Bool { runtime.supportsHostOperation(RemoteHostRuntime.HostOperation.presetsSet) }
    /// Older Hosts ignore `enabled`; offer the switch only where it works.
    private var canToggle: Bool {
        canEdit && runtime.supportsHostOperation(RemoteHostRuntime.HostOperation.presetsEnabled)
    }
    private var canConnect: Bool {
        runtime.supportsHostOperation(RemoteHostRuntime.HostOperation.integrationsInstall)
    }
    private var motion: Animation? {
        reduceMotion ? nil : SidebarSessionDragController.slotAnimation
    }
    private var items: [CommandSettingsItem] {
        let source = CommandSettingsList.items(in: runtime.snapshot)
        guard let orderOverride else { return source }
        let ranks = Dictionary(orderOverride.enumerated().map { ($0.element, $0.offset) }, uniquingKeysWith: min)
        return source.enumerated().sorted {
            let a = ranks[$0.element.id] ?? Int.max, b = ranks[$1.element.id] ?? Int.max
            return a == b ? $0.offset < $1.offset : a < b
        }.map(\.element)
    }
    private var hasAgentCommands: Bool { items.contains { $0.agent?.integrationInstallable == true } }
    private func isEnabled(_ item: CommandSettingsItem) -> Bool {
        enabledOverrides[item.id] ?? item.preset.enabled
    }
    private func isQuick(_ item: CommandSettingsItem) -> Bool {
        quickOverrides[item.id] ?? item.preset.quickLaunch
    }
    private func isPending(_ id: String) -> Bool { (pending[id] ?? 0) > 0 }

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            SettingsPaneHeader(
                title: "Commands",
                description: "What New Session and the + menus launch on this Host, in this order. "
                    + "Star a command for Quick Launch; switch one off to hide it from every launcher."
            )
            .padding(20)
            if let errorMessage {
                Label(errorMessage, systemImage: "exclamationmark.triangle")
                    .font(.system(size: 12)).foregroundStyle(Theme.danger).textSelection(.enabled)
                    .padding(.horizontal, 20).padding(.bottom, 12)
            }
            if runtime.snapshot == nil {
                ProgressView("Connecting to workspace…").frame(maxWidth: .infinity, maxHeight: .infinity)
            } else {
                ScrollView {
                    VStack(alignment: .leading, spacing: 5) {
                        if !canEdit {
                            Label("Update Unpeel on this Host to edit its commands.", systemImage: "info.circle")
                                .font(.system(size: 12)).foregroundStyle(Theme.mutedForeground)
                        }
                        ForEach(Array(items.enumerated()), id: \.element.id) { index, item in
                            commandRow(item)
                                .background(CommandDragAnchor(controller: drag, id: item.id))
                                .modifier(CommandRowDragEffects(controller: drag, id: item.id))
                                .transition(.opacity)
                                .accessibilityAction(named: "Move up") { moveItem(item.id, by: -1) }
                                .accessibilityAction(named: "Move down") { moveItem(item.id, by: 1) }
                                .contextMenu { rowMenu(item, index: index) }
                        }
                        if items.isEmpty {
                            Text("No commands yet. Add one below.")
                                .font(.system(size: 13)).foregroundStyle(Theme.mutedForeground)
                        }
                        if canEdit { newCommandRow.padding(.top, 8) }
                        if hasAgentCommands { manualSetup.padding(.top, 12) }
                    }
                    .padding(.horizontal, 20).padding(.bottom, 24)
                    .background(CommandDragMonitor(controller: drag, ids: items.map(\.id),
                        enabled: canEdit && !isPending("order"),
                        preview: { id in
                            guard let item = items.first(where: { $0.id == id }) else { return AnyView(EmptyView()) }
                            return AnyView(commandRow(item, preview: true))
                        }, commit: commitOrder))
                }
                .animation(motion, value: items.map(\.id))
            }
        }
        .onAppear { runtime.requestImmediateRefresh() }
        .onDisappear { drag.detach() }
        .onChange(of: runtime.snapshot?.presets) { presets in
            // Keep the dropped order until the Host publishes it: clearing on
            // any snapshot (an unrelated or pre-commit one) flicked the list
            // back to the old order. A failed save clears it in commitOrder.
            if let orderOverride, let presets,
               presets.map(\.id).filter(Set(orderOverride).contains) == orderOverride.filter(Set(presets.map(\.id)).contains) {
                self.orderOverride = nil
            } else if presets == nil {
                orderOverride = nil
            }
            let byID = Dictionary((presets ?? []).map { ($0.id, $0) }, uniquingKeysWith: { first, _ in first })
            for (id, value) in enabledOverrides where byID[id]?.enabled == value || byID[id] == nil {
                enabledOverrides.removeValue(forKey: id)
            }
            for (id, value) in quickOverrides where byID[id]?.quickLaunch == value || byID[id] == nil {
                quickOverrides.removeValue(forKey: id)
            }
        }
    }

    // MARK: Row

    private func commandRow(_ item: CommandSettingsItem, preview: Bool = false) -> some View {
        VStack(alignment: .leading, spacing: 0) {
            HStack(alignment: .top, spacing: 12) {
                ToolIconView(command: item.preset.command, size: 19)
                    .frame(width: 22, height: 24)
                    .accessibilityHidden(true)
                CommandLineEditor(
                    command: item.preset.command, isDraft: false,
                    editable: canEdit && !preview, pending: isPending(item.id),
                    onSave: { value in
                        perform(id: item.id) {
                            try await runtime.setPreset(RemotePresetPatch(presetID: item.id, command: value))
                        }
                    },
                    onCancel: {}
                ) { _ in EmptyView() }
                .background(CommandDragExclusion(controller: drag))
                .frame(maxWidth: .infinity, minHeight: 24, alignment: .leading)
                HStack(spacing: 10) {
                    integrationControl(item)
                    quickButton(item).frame(width: 22, height: 24)
                    if canToggle {
                        Toggle("Enable \(item.preset.label)", isOn: Binding(
                            get: { isEnabled(item) },
                            set: { setEnabled(item, $0) }
                        ))
                        .labelsHidden().toggleStyle(.switch).controlSize(.mini)
                        .disabled(isPending(item.id))
                        .help(isEnabled(item) ? "Hide from every launcher" : "Show in the launchers again")
                        .background(CommandDragExclusion(controller: drag))
                        .frame(width: 32, height: 24)
                    }
                }
            }
            .opacity(isEnabled(item) ? 1 : 0.55)
            if !preview { integrationDetails(item) }
        }
        .padding(.horizontal, 10).padding(.vertical, 6)
        .background(Theme.foreground.opacity(0.035), in: RoundedRectangle(cornerRadius: 7))
        .overlay(RoundedRectangle(cornerRadius: 7).strokeBorder(Theme.resizerLine.opacity(0.55), lineWidth: 1))
        .allowsHitTesting(!preview)
    }

    @ViewBuilder
    private func rowMenu(_ item: CommandSettingsItem, index: Int) -> some View {
        if index > 0 {
            Button("Move Up") { moveItem(item.id, by: -1) }.disabled(!canEdit)
        }
        if index < items.count - 1 {
            Button("Move Down") { moveItem(item.id, by: 1) }.disabled(!canEdit)
        }
        if canToggle {
            Button(isEnabled(item) ? "Turn Off" : "Turn On") { setEnabled(item, !isEnabled(item)) }
        }
        if CommandSettingsList.isRemovable(item.preset) {
            Divider()
            Button("Remove Command", role: .destructive) {
                perform(id: item.id) {
                    try await runtime.setPreset(RemotePresetPatch(presetID: item.id, removed: true))
                }
            }
            .disabled(!canEdit)
        }
    }

    private func quickButton(_ item: CommandSettingsItem) -> some View {
        Button { toggleQuick(item) } label: {
            ChromeIconView(icon: .quickPreset, size: 15)
                .foregroundStyle(isQuick(item) ? Color.accentColor : Theme.foreground.opacity(0.2))
                .frame(width: 22, height: 22)
        }
        .buttonStyle(.plain).disabled(!canEdit || isPending(item.id))
        .accessibilityLabel(isQuick(item)
            ? "Remove \(item.preset.label) from Quick Launch"
            : "Add \(item.preset.label) to Quick Launch")
        .help(isQuick(item) ? "Remove from Quick Launch" : "Add to Quick Launch")
        .background(CommandDragExclusion(controller: drag))
    }

    // MARK: Unpeel integration

    /// Inline integration state for a command that runs a known agent CLI.
    /// Installing runs the Host's `integrations.install` verb (hooks + the
    /// unpeel MCP server in the CLI's own config, once per Host).
    @ViewBuilder
    private func integrationControl(_ item: CommandSettingsItem) -> some View {
        if let agent = item.agent, agent.integrationInstallable == true {
            if pendingIntegrations.contains(agent.id) {
                ProgressView().controlSize(.small).frame(width: 22, height: 24)
            } else if item.integrationInstalled {
                Image(systemName: "checkmark.circle")
                    .font(.system(size: 12))
                    .foregroundStyle(Theme.mutedForeground)
                    .frame(width: 22, height: 24)
                    .help("Integration installed: Unpeel's hooks and MCP server are registered in \(agent.name)'s own config.")
                    .accessibilityLabel("\(agent.name) integration installed")
            } else {
                Button("Install integration") { connect(agent) }
                    .buttonStyle(.bordered).controlSize(.small)
                    .disabled(!canConnect)
                    .help(canConnect
                        ? "Register Unpeel's hooks and MCP server in \(agent.name)'s own config"
                        : "This Host does not support installing integrations")
                    .background(CommandDragExclusion(controller: drag))
            }
        }
    }

    /// Secondary text under a command whose integration is not installed:
    /// what installing edits, and the hand-setup alternative.
    @ViewBuilder
    private func integrationDetails(_ item: CommandSettingsItem) -> some View {
        if let agent = item.agent, item.offersIntegrationInstall || integrationErrors[agent.id] != nil {
            VStack(alignment: .leading, spacing: 3) {
                if item.offersIntegrationInstall {
                    Text(agent.integrationSummary
                        ?? "Registers Unpeel's hooks and the unpeel MCP server in \(agent.name)'s own configuration.")
                        .font(.system(size: 11)).foregroundStyle(Theme.mutedForeground)
                        .fixedSize(horizontal: false, vertical: true)
                    if let manual = agent.integrationManualCommand, !manual.isEmpty {
                        Text("MCP only, by hand: \(manual)")
                            .font(.system(size: 11, design: .monospaced))
                            .foregroundStyle(Theme.mutedForeground)
                            .textSelection(.enabled)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                }
                if let error = integrationErrors[agent.id] {
                    Text(error).font(.system(size: 11)).foregroundStyle(Theme.danger)
                        .textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
                }
            }
            .padding(.leading, 34).padding(.top, 2)
            .background(CommandDragExclusion(controller: drag))
        }
    }

    private func connect(_ agent: RemoteAgentSummary) {
        pendingIntegrations.insert(agent.id)
        integrationErrors.removeValue(forKey: agent.id)
        Task { @MainActor in
            defer { pendingIntegrations.remove(agent.id) }
            do {
                try await runtime.installIntegration(runtimeID: agent.id)
                runtime.requestImmediateRefresh()
            } catch {
                integrationErrors[agent.id] = error.localizedDescription
            }
        }
    }

    /// The one launcher every integration registers, and the CLI verb.
    private var manualSetup: some View {
        DisclosureGroup("Manual setup", isExpanded: $showManualSetup) {
            VStack(alignment: .leading, spacing: 6) {
                Text("Every integration points the agent's MCP config at one launcher on this Host. "
                    + "Register it with an agent's own command to get Unpeel's tools without the hooks; "
                    + "Install integration does both.")
                    .font(.system(size: 11)).foregroundStyle(Theme.mutedForeground)
                    .fixedSize(horizontal: false, vertical: true)
                if let shim = runtime.snapshot?.workspaceSettings?.mcpShimPath {
                    Text(shim).font(.system(size: 11, design: .monospaced)).textSelection(.enabled)
                }
                Text("Or from any terminal: unpeel integrations install <agent>")
                    .font(.system(size: 11, design: .monospaced)).foregroundStyle(Theme.mutedForeground)
                    .textSelection(.enabled)
            }
            .padding(.top, 4)
        }
        .font(.system(size: 12)).padding(.horizontal, 10)
    }

    // MARK: Edits

    private var newCommandRow: some View {
        HStack(spacing: 8) {
            Image(systemName: "terminal").foregroundStyle(Theme.mutedForeground)
            TextField("Add a command…", text: $newCommand).textFieldStyle(.plain).onSubmit(addCommand)
            Button("Add", action: addCommand).buttonStyle(.bordered).controlSize(.small)
                .disabled(newCommand.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty || isPending("new"))
        }
        .font(.system(size: 12)).padding(10)
    }

    private func addCommand() {
        let command = newCommand.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !command.isEmpty else { return }
        perform(id: "new") {
            try await runtime.setPreset(RemotePresetPatch(command: command))
            if newCommand == command { newCommand = "" }
        }
    }

    private func setEnabled(_ item: CommandSettingsItem, _ value: Bool) {
        withAnimation(motion) { enabledOverrides[item.id] = value }
        perform(id: item.id) {
            do { try await runtime.setPreset(RemotePresetPatch(presetID: item.id, enabled: value)) }
            catch { withAnimation(motion) { _ = enabledOverrides.removeValue(forKey: item.id) }; throw error }
        }
    }

    private func toggleQuick(_ item: CommandSettingsItem) {
        let value = !isQuick(item)
        quickOverrides[item.id] = value
        perform(id: item.id) {
            do { try await runtime.setPreset(RemotePresetPatch(presetID: item.id, quickLaunch: value)) }
            catch { quickOverrides.removeValue(forKey: item.id); throw error }
        }
    }

    private func moveItem(_ id: String, by step: Int) {
        var order = items.map(\.id)
        guard canEdit, let index = order.firstIndex(of: id), order.indices.contains(index + step) else { return }
        order.swapAt(index, index + step)
        withAnimation(motion) { commitOrder(order) }
    }

    /// `sortOrder` indexes every global row (disabled ones included), which
    /// is exactly this list.
    private func commitOrder(_ order: [String]) {
        guard let move = CommandSettingsList.move(from: items.map(\.id), to: order) else { return }
        orderOverride = order
        perform(id: "order") {
            do { try await runtime.setPreset(RemotePresetPatch(presetID: move.id, sortOrder: move.index)) }
            catch { withAnimation(motion) { orderOverride = nil }; throw error }
        }
    }

    private func perform(id: String, action: @escaping @MainActor () async throws -> Void) {
        pending[id, default: 0] += 1
        errorMessage = nil
        Task { @MainActor in
            defer { pending[id, default: 1] -= 1 }
            do { try await action() }
            catch { errorMessage = error.localizedDescription }
        }
    }
}

private struct CommandLineEditor<Actions: View>: View {
    let command: String
    let isDraft: Bool
    let editable: Bool
    let pending: Bool
    let onSave: (String) -> Void
    let onCancel: () -> Void
    @ViewBuilder let actions: (Bool) -> Actions
    @State private var text = ""
    @State private var submitted: String?
    @State private var hovering = false
    @FocusState private var focused: Bool

    var body: some View {
        GeometryReader { geometry in
            HStack(spacing: 4) {
                TextField("Launch command", text: $text)
                    .textFieldStyle(.plain).font(.system(size: 13))
                    .foregroundStyle(Theme.mutedForeground)
                    .focused($focused).onSubmit(commit).onExitCommand(perform: onCancel)
                    .disabled(!editable)
                    .frame(width: min(max(72, (text as NSString).size(withAttributes: [.font: NSFont.systemFont(ofSize: 13)]).width + 12), max(0, geometry.size.width - 22)))
                actions(hovering).buttonStyle(.plain).foregroundStyle(Theme.mutedForeground)
                Spacer(minLength: 0)
            }
        }
        .frame(height: 22)
        .contentShape(Rectangle())
        .onHover { hovering = $0 }
        .onAppear { text = command; if isDraft { focused = true } }
        .onChange(of: command) { value in if !focused { text = value }; submitted = nil }
        .onChange(of: focused) { value in if !value && !isDraft { commit() } }
        .onChange(of: pending) { value in if !value { submitted = nil } }
    }
    private func commit() {
        let value = text.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !value.isEmpty else { if !isDraft { text = command }; return }
        guard !pending, value != submitted, isDraft || value != command else { return }
        submitted = value
        onSave(value)
    }
}
