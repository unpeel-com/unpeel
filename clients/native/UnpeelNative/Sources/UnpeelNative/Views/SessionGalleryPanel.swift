//
//  SessionGalleryPanel.swift
//  UnpeelNative
//
//  Desktop session gallery: every image the session's agent captured
//  (browser/computer screenshots, downloads), images added from the phone,
//  and the videos, 3D models (SessionGalleryMedia), and documents
//  (SessionGalleryDocuments) an agent published with `add_to_gallery`, read straight from the session's on-disk artifacts
//  (SessionArtifactStore) — the desktop twin of the iOS
//  BrowserGalleryPanel. Opened from the photo button at the trailing edge
//  of the terminal title bar (TerminalArea). This is a view of the agent's
//  own output, not a file browser.
//

import AppKit
import ImageIO
import SwiftUI

/// Title-bar chip that opens the gallery popover, split like
/// WorkspaceOpenMenu (styled the same glass chip so the two sit together
/// naturally): the photo side opens the gallery, the chevron side drops a
/// screenshot menu (capture area / window / full screen into the session's
/// uploads).
struct SessionGalleryButton: View {
    let sessionID: String
    let cache: SurfaceCache
    /// Ghost presentation for the pane's top-right corner group: bare
    /// glyphs, muted → foreground on hover, no chip material or fill at
    /// rest, matching the pane control glyphs. Behavior is identical.
    var ghost = false
    /// Set when the pane belongs to another Host (or another local
    /// workspace's worker) that advertises `artifact.list` + `artifact.read`:
    /// the same panel is then fed over the Host protocol. Nil = this Mac's
    /// own disk, exactly as before.
    var remoteRuntime: RemoteHostRuntime? = nil

    @State private var showingGallery = false
    @StateObject private var remoteSources = RemoteArtifactSourceHolder()
    @State private var hovering = false
    @State private var chevronHovering = false
    @State private var pulsing = false
    @State private var screenshotMenu = SessionScreenshotMenuController()
    @State private var revealOnOpen: URL?

    var body: some View {
        HStack(spacing: 0) {
            Button {
                pulsing = false
                revealOnOpen = nil
                showingGallery.toggle()
            } label: {
                Image(systemName: "photo.on.rectangle")
                    .font(.system(size: ghost ? 10.5 : 11.5, weight: ghost ? .semibold : .medium))
                    .foregroundStyle(hovering ? Theme.foreground : Theme.mutedForeground)
                    .frame(width: ghost ? 24 : 32, height: ghost ? 22 : 26)
                    .background(hovering && !ghost ? Theme.hoverRow.opacity(0.45) : .clear)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .onHover { hovering = $0 }
            .help("Artifacts")
            .accessibilityLabel("Artifacts")
            .popover(isPresented: $showingGallery, arrowEdge: .bottom) {
                SessionGalleryPanel(
                    sessionID: sessionID,
                    cache: cache,
                    revealOnOpen: revealOnOpen,
                    remote: currentRemoteSource,
                    onClose: { showingGallery = false }
                )
                // The popover reuses its content view's state storage across
                // presentations, which silently discards the panel's
                // seeded-at-init selection. A new identity per screenshot
                // guarantees the fresh shot opens on its detail view.
                .id(revealOnOpen)
            }

            // Screenshots shoot this Mac's screen into its own session dir,
            // so the capture menu exists only for local sessions.
            if !ghost && remoteRuntime == nil {
                Rectangle()
                    .fill(Theme.foreground.opacity(0.10))
                    .frame(width: 1, height: 14)
                    .allowsHitTesting(false)
            }

            if remoteRuntime == nil {
            Button {
                screenshotMenu.onCapture = { mode in startCapture(mode) }
                screenshotMenu.present()
            } label: {
                Image(systemName: "chevron.down")
                    .font(.system(size: ghost ? 8 : 9, weight: .semibold))
                    .foregroundStyle(chevronHovering ? Theme.foreground : Theme.mutedForeground)
                    .frame(width: ghost ? 16 : 25, height: ghost ? 22 : 26)
                    .background(chevronHovering && !ghost ? Theme.hoverRow.opacity(0.45) : .clear)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .background(SessionScreenshotMenuAnchor(controller: screenshotMenu))
            .onHover { chevronHovering = $0 }
            .help("Take screenshot")
            .accessibilityLabel("Take screenshot")
            }
        }
        .frame(height: ghost ? 22 : 26)
        .clipShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
        .contentShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
        .modifier(GalleryChipBackground(enabled: !ghost))
        .scaleEffect(pulsing ? 1.08 : 1)
        .animation(.spring(response: 0.3, dampingFraction: 0.5), value: pulsing)
        .animation(.easeInOut(duration: 0.12), value: hovering)
        .animation(.easeInOut(duration: 0.12), value: chevronHovering)
        .task(id: sessionID) {
            if remoteRuntime != nil {
                await watchForNewRemoteCaptures()
            } else {
                await watchForNewCaptures()
            }
        }
        // Session ▸ Take Screenshot… (⌘⇧S): only the displayed session's
        // chip is mounted, so this targets the right session for free.
        .onReceive(
            NotificationCenter.default.publisher(for: .unpeelTakeSessionScreenshot)
        ) { _ in
            guard remoteRuntime == nil else { return }
            startCapture(.area)
        }
    }

    private var currentRemoteSource: RemoteArtifactSource? {
        remoteRuntime.map { remoteSources.source(sessionID: sessionID, runtime: $0, cache: cache) }
    }

    /// The remote twin of `watchForNewCaptures`: the same pulse, from the
    /// Host's listing instead of the local disk. Polls less often because
    /// each sample is a Host round-trip (possibly over Link).
    @MainActor
    private func watchForNewRemoteCaptures() async {
        var baseline: Int64 = -1
        while !Task.isCancelled {
            if let source = currentRemoteSource,
               let list = try? await source.list() {
                let newest = list
                    .filter { SessionArtifactStore.captureKinds.contains($0.kind) }
                    .map { Int64($0.modifiedAt.timeIntervalSince1970 * 1000) }
                    .max() ?? 0
                if baseline < 0 || showingGallery {
                    baseline = max(baseline, newest)
                } else if newest > baseline {
                    baseline = newest
                    pulsing = true
                    try? await Task.sleep(nanoseconds: 2_200_000_000)
                    pulsing = false
                }
            }
            try? await Task.sleep(nanoseconds: 5_000_000_000)
        }
    }

    /// Take a screenshot and open the gallery on the fresh shot — its
    /// detail view carries Add to prompt / markup. Shared by the chevron
    /// dropdown and the ⌘⇧S menu item.
    private func startCapture(_ mode: SessionScreenshotCapture.Mode) {
        SessionScreenshotCapture.capture(mode, sessionID: sessionID) { url in
            guard let url else { return }
            revealOnOpen = url
            showingGallery = true
        }
    }

    /// The same pulse the iOS gallery button does (`watchForNewScreenshots`
    /// in RemoteGhosttyTerminalView — keep the two in step): poll the
    /// session's captures, pulse when one newer than the last-seen appears.
    /// The first sample only establishes the floor, so pre-existing
    /// screenshots never pulse; while the gallery is open the new tile is
    /// already visible, so arrivals are absorbed silently.
    @MainActor
    private func watchForNewCaptures() async {
        let sessionID = sessionID
        var baseline: Int64 = -1
        while !Task.isCancelled {
            let newest = await Task.detached(priority: .utility) {
                SessionArtifactStore.latestCaptureUnixMs(sessionID)
            }.value
            if baseline < 0 || showingGallery {
                baseline = max(baseline, newest)
            } else if newest > baseline {
                baseline = newest
                pulsing = true
                try? await Task.sleep(nanoseconds: 2_200_000_000)
                pulsing = false
            }
            try? await Task.sleep(nanoseconds: 2_000_000_000)
        }
    }
}

/// The same flat material treatment WorkspaceOpenMenu uses for its chip
/// (no Liquid Glass — its drop shadow clutters the titlebar strip).
private struct GalleryChipBackground: ViewModifier {
    var enabled = true

    @ViewBuilder
    func body(content: Content) -> some View {
        if enabled {
            content
                .background(.ultraThinMaterial, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
                .overlay(
                    RoundedRectangle(cornerRadius: 10, style: .continuous)
                        .strokeBorder(Theme.foreground.opacity(0.08))
                )
        } else {
            content
        }
    }
}

struct SessionGalleryPanel: View {
    let sessionID: String
    let cache: SurfaceCache
    /// When set, the panel opens straight on this artifact's detail view
    /// (used right after a title-bar screenshot lands in uploads).
    var revealOnOpen: URL?
    /// Non-nil for a remote Host's session: list, bytes, and delete go over
    /// the Host protocol into a local cache; the UI is identical.
    var remote: RemoteArtifactSource?
    var onClose: () -> Void = {}

    /// Resolve `revealOnOpen` synchronously so a fresh presentation renders
    /// the image detail as its very first frame — never the grid.
    init(
        sessionID: String,
        cache: SurfaceCache,
        revealOnOpen: URL? = nil,
        remote: RemoteArtifactSource? = nil,
        onClose: @escaping () -> Void = {}
    ) {
        self.sessionID = sessionID
        self.cache = cache
        self.revealOnOpen = revealOnOpen
        self.remote = remote
        self.onClose = onClose
        if let revealOnOpen, remote == nil {
            let target = revealOnOpen.resolvingSymlinksInPath().path
            let list = SessionArtifactStore.list(sessionID)
            let hit = list.first(where: { $0.url.resolvingSymlinksInPath().path == target })
            if let hit {
                _artifacts = State(initialValue: list)
                _selected = State(initialValue: hit)
            }
        }
    }

    @State private var artifacts: [SessionArtifact] = []
    /// Keyed by `versionID`, so an artifact replaced under the same name
    /// gets a fresh thumbnail instead of the stale one.
    @State private var thumbnails: [String: NSImage] = [:]
    @State private var videoDurations: [String: Double] = [:]
    /// Versions whose thumbnail could not be produced (an unreadable model,
    /// a codec AVFoundation lacks): the tile shows its kind glyph instead of
    /// spinning forever.
    @State private var failedThumbnails: Set<String> = []
    /// Remote only: versions whose bytes are in the local cache. Video,
    /// model, and document tiles render from the cached file once present,
    /// and the detail swaps its download bar for the viewer.
    @State private var cachedVersions: Set<String> = []
    @State private var remoteListing = false
    @State private var selected: SessionArtifact?
    @State private var detailImage: NSImage?

    // Markup state (arrows + crop, mirroring the iOS gallery detail view).
    // `workingCG` is the full-resolution bitmap all edits apply to; a crop
    // replaces it (baking any arrows first, like iOS), so `croppedSinceLoad`
    // plus pending arrows together mean "export an annotated copy".
    @State private var workingCG: CGImage?
    @State private var arrows: [GalleryArrow] = []
    @State private var liveArrow: GalleryArrow?
    @State private var arrowMode = false
    @State private var arrowColorHex: UInt32 = 0xEF4444
    @State private var cropMode = false
    @State private var cropSelection: CGRect?
    @State private var croppedSinceLoad = false
    /// The working bitmap is a Mark up snapshot of the 3D viewer: it exists
    /// only in memory, so it always exports as a new image.
    @State private var modelSnapshot = false
    /// Line to the live SCNView for Mark up (the viewer re-points it).
    @State private var sceneHandle = GallerySceneHandle()
    @State private var uploadingMarkup = false

    private let columns = Array(repeating: GridItem(.flexible(), spacing: 8), count: 3)
    /// Live refresh while the popover is open — the agent may still be
    /// capturing. A metadata-only scan of a handful of dirs, so it's cheap.
    private let refresh = Timer.publish(every: 2, on: .main, in: .common).autoconnect()

    var body: some View {
        Group {
            if let selected {
                detail(selected)
            } else {
                gallery
            }
        }
        .frame(width: 460, height: 500)
        .task(id: sessionID) {
            reload()
            applyRevealOnOpen()
        }
        // .task does not re-run when a popover re-presents a kept-alive
        // content view; onAppear does fire per presentation.
        .onAppear {
            reload()
            applyRevealOnOpen()
        }
        .onChange(of: revealOnOpen) { _ in
            reload()
            applyRevealOnOpen()
        }
        .onReceive(refresh) { _ in reload() }
    }

    // MARK: - Grid

    private var gallery: some View {
        VStack(spacing: 0) {
            HStack {
                Text("Artifacts")
                    .font(.system(size: 13, weight: .semibold))
                    .foregroundStyle(Theme.foreground)
                Spacer()
                if !artifacts.isEmpty {
                    Text("\(artifacts.count)")
                        .font(.system(size: 11, weight: .medium))
                        .foregroundStyle(Theme.mutedForeground)
                }
            }
            .padding(.horizontal, 14)
            .padding(.top, 12)
            .padding(.bottom, 8)

            if artifacts.isEmpty {
                emptyState
            } else {
                ScrollView {
                    LazyVGrid(columns: columns, spacing: 8) {
                        ForEach(artifacts) { artifact in
                            GalleryTile(
                                artifact: artifact,
                                image: thumbnails[artifact.versionID],
                                duration: videoDurations[artifact.versionID],
                                failed: failedThumbnails.contains(artifact.versionID)
                                    || awaitsRemoteBytes(artifact)
                            )
                                .onTapGesture { open(artifact) }
                                .task(id: thumbnailTaskID(artifact)) { await loadThumbnail(artifact) }
                                .contextMenu { artifactMenu(artifact) }
                        }
                    }
                    .padding(.horizontal, 12)
                    .padding(.bottom, 12)
                }
            }
        }
    }

    private var emptyState: some View {
        VStack(spacing: 10) {
            Image(systemName: "photo.on.rectangle")
                .font(.system(size: 28, weight: .light))
                .foregroundStyle(Theme.mutedForeground)
            Text("Nothing here yet")
                .font(.system(size: 12, weight: .medium))
                .foregroundStyle(Theme.mutedForeground)
            Text("Screenshots the agent's browser and computer tools capture, videos, 3D models, and documents it publishes, and images added from your phone show up here.")
                .font(.system(size: 11))
                .foregroundStyle(Theme.foreground.opacity(0.4))
                .multilineTextAlignment(.center)
                .padding(.horizontal, 40)
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    // MARK: - Detail

    private func detail(_ artifact: SessionArtifact) -> some View {
        VStack(spacing: 0) {
            HStack(spacing: 8) {
                Button {
                    closeDetail()
                } label: {
                    Image(systemName: "chevron.left")
                        .font(.system(size: 11, weight: .semibold))
                        .foregroundStyle(Theme.foreground)
                        .frame(width: 24, height: 24)
                        .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityLabel("Back to Artifacts")
                Text(artifact.name)
                    .font(.system(size: 12, weight: .medium))
                    .foregroundStyle(Theme.foreground)
                    .lineLimit(1)
                    .truncationMode(.middle)
                Spacer(minLength: 8)
                Text(artifact.modifiedAt.formatted(date: .abbreviated, time: .shortened))
                    .font(.system(size: 10.5))
                    .foregroundStyle(Theme.mutedForeground)
            }
            .padding(.horizontal, 10)
            .padding(.vertical, 8)

            ZStack {
                if let remote, !cachedVersions.contains(artifact.versionID) {
                    RemoteArtifactDownloadView(source: remote, artifact: artifact) {
                        cachedVersions.insert(artifact.versionID)
                    }
                } else if artifact.isModel {
                    // The viewer stays mounted under a Mark up snapshot so
                    // "Back to model" returns to the exact same pose.
                    GalleryModelViewer(url: artifact.url, handle: sceneHandle)
                        .id(artifact.versionID)
                        .clipShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
                        .opacity(workingCG == nil ? 1 : 0)
                        .allowsHitTesting(workingCG == nil)
                    if let detailImage, let workingCG {
                        annotatableImage(detailImage, workingCG)
                    }
                } else if let detailImage, let workingCG {
                    annotatableImage(detailImage, workingCG)
                } else if artifact.isVideo {
                    GalleryVideoPlayer(url: artifact.url)
                        .id(artifact.versionID)
                        .clipShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
                } else if artifact.isDocument {
                    GalleryDocumentViewer(artifact: artifact)
                        .id(artifact.versionID)
                } else if artifact.isImage {
                    ProgressView()
                        .controlSize(.small)
                } else {
                    VStack(spacing: 6) {
                        Image(systemName: "arrow.down.doc")
                            .font(.system(size: 26, weight: .light))
                        Text((artifact.name as NSString).pathExtension.uppercased())
                            .font(.system(size: 11, weight: .semibold))
                    }
                    .foregroundStyle(Theme.mutedForeground)
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .padding(.horizontal, 12)
            .task(id: detailTaskID(artifact)) { await loadDetail(artifact) }

            if workingCG != nil {
                markupControls
            } else if artifact.isModel, remote == nil || cachedVersions.contains(artifact.versionID) {
                modelMarkupEntry
            }

            HStack(spacing: 8) {
                if canAddToPrompt {
                    EditorButton(title: "Add to prompt", variant: .primary, size: .small) {
                        addToPrompt(artifact)
                    }
                }
                if remote == nil {
                    GalleryActionButton(title: "Reveal in Finder", systemImage: "magnifyingglass") {
                        NSWorkspace.shared.activateFileViewerSelecting([artifact.url])
                    }
                }
                Spacer(minLength: 0)
                if canDelete {
                    GalleryActionButton(title: "Delete", systemImage: "trash", destructive: true) {
                        delete(artifact)
                    }
                }
            }
            .padding(.horizontal, 12)
            .padding(.vertical, 10)
        }
    }

    private func annotatableImage(_ image: NSImage, _ cg: CGImage) -> some View {
        GalleryAnnotatableImage(
            image: image,
            pixelSize: CGSize(width: cg.width, height: cg.height),
            arrows: arrows,
            liveArrow: liveArrow,
            cropSelection: cropMode ? cropSelection : nil,
            interactive: arrowMode || cropMode,
            onDrag: handleMarkupDrag
        )
    }

    /// The 3D detail's tools strip: "Mark up" freezes the model as posed
    /// into an image and hands it to the same Arrows/Crop editor images use.
    /// The model file itself is never touched.
    private var modelMarkupEntry: some View {
        HStack(spacing: 8) {
            GalleryActionButton(title: "Mark up", systemImage: "arrow.up.right") {
                beginModelMarkup()
            }
            Text("Drag to orbit, then mark up what you see")
                .font(.system(size: 10.5))
                .foregroundStyle(Theme.mutedForeground)
                .lineLimit(1)
            Spacer(minLength: 0)
        }
        .padding(.horizontal, 12)
        .padding(.top, 8)
    }

    private func beginModelMarkup() {
        guard let cg = sceneHandle.snapshot() else {
            NSSound.beep()
            return
        }
        arrows = []
        liveArrow = nil
        cropMode = false
        cropSelection = nil
        croppedSinceLoad = false
        workingCG = cg
        detailImage = NSImage(cgImage: cg, size: .zero)
        modelSnapshot = true
        arrowMode = true
    }

    /// Drop the snapshot and its markup; the still-mounted viewer reappears
    /// in the pose it was captured from.
    private func endModelMarkup() {
        detailImage = nil
        workingCG = nil
        arrows = []
        liveArrow = nil
        arrowMode = false
        cropMode = false
        cropSelection = nil
        croppedSinceLoad = false
        modelSnapshot = false
    }

    // MARK: - Markup (arrows + crop)

    /// The tools strip between image and footer: mode entry when idle,
    /// palette + undo/clear/done in arrow mode, apply/cancel in crop mode.
    @ViewBuilder
    private var markupControls: some View {
        Group {
            if arrowMode {
                HStack(spacing: 8) {
                    ForEach(GalleryMarkup.palette, id: \.self) { hex in
                        Button {
                            arrowColorHex = hex
                        } label: {
                            Circle()
                                .fill(GalleryMarkup.color(hex))
                                .frame(width: 16, height: 16)
                                .overlay(
                                    Circle().strokeBorder(
                                        Theme.foreground.opacity(arrowColorHex == hex ? 0.95 : 0.25),
                                        lineWidth: arrowColorHex == hex ? 2 : 1
                                    )
                                )
                                .contentShape(Circle())
                        }
                        .buttonStyle(.plain)
                        .accessibilityLabel("Arrow color")
                    }
                    Text("Drag on the image to draw")
                        .font(.system(size: 10.5))
                        .foregroundStyle(Theme.mutedForeground)
                        .lineLimit(1)
                    Spacer(minLength: 8)
                    GalleryActionButton(title: "Undo", systemImage: "arrow.uturn.backward") {
                        if !arrows.isEmpty { arrows.removeLast() }
                    }
                    GalleryActionButton(title: "Done", systemImage: "checkmark") {
                        arrowMode = false
                    }
                }
            } else if cropMode {
                HStack(spacing: 8) {
                    Text("Drag on the image to select the crop")
                        .font(.system(size: 10.5))
                        .foregroundStyle(Theme.mutedForeground)
                        .lineLimit(1)
                    Spacer(minLength: 8)
                    GalleryActionButton(title: "Apply", systemImage: "checkmark") {
                        applyCrop()
                    }
                    GalleryActionButton(title: "Cancel", systemImage: "xmark") {
                        cropMode = false
                        cropSelection = nil
                    }
                }
            } else {
                HStack(spacing: 8) {
                    GalleryActionButton(title: "Arrows", systemImage: "arrow.up.right") {
                        arrowMode = true
                    }
                    GalleryActionButton(title: "Crop", systemImage: "crop") {
                        cropMode = true
                        cropSelection = nil
                    }
                    if !arrows.isEmpty {
                        GalleryActionButton(title: "Clear markup", systemImage: "trash") {
                            arrows.removeAll()
                        }
                    }
                    if modelSnapshot {
                        GalleryActionButton(title: "Back to model", systemImage: "cube") {
                            endModelMarkup()
                        }
                    }
                    Spacer(minLength: 0)
                    if hasEdits {
                        Text("Add to prompt attaches the annotated copy")
                            .font(.system(size: 10.5))
                            .foregroundStyle(Theme.mutedForeground)
                            .lineLimit(1)
                    }
                }
            }
        }
        .padding(.horizontal, 12)
        .padding(.top, 8)
    }

    private var hasEdits: Bool {
        croppedSinceLoad || !arrows.isEmpty || modelSnapshot
    }

    /// One drag stream, interpreted per mode: crop drags rubber-band the
    /// selection; arrow drags preview live and commit on release (same 8pt
    /// minimum as iOS, measured in fitted points).
    private func handleMarkupDrag(
        start: CGPoint,
        current: CGPoint,
        fitted: CGSize,
        ended: Bool
    ) {
        if cropMode {
            cropSelection = CGRect(
                x: min(start.x, current.x),
                y: min(start.y, current.y),
                width: abs(current.x - start.x),
                height: abs(current.y - start.y)
            )
        } else if arrowMode {
            if ended {
                liveArrow = nil
                let dx = (current.x - start.x) * fitted.width
                let dy = (current.y - start.y) * fitted.height
                if hypot(dx, dy) > 8 {
                    arrows.append(
                        GalleryArrow(start: start, end: current, colorHex: arrowColorHex)
                    )
                }
            } else {
                liveArrow = GalleryArrow(start: start, end: current, colorHex: arrowColorHex)
            }
        }
    }

    /// Commit the crop selection: bake any arrows first (so they survive the
    /// crop, like iOS), then swap the working bitmap for the cropped one.
    private func applyCrop() {
        defer {
            cropMode = false
            cropSelection = nil
        }
        guard let cg = workingCG,
              let rect = cropSelection,
              rect.width > 0.01, rect.height > 0.01
        else { return }
        let baked = GalleryMarkup.flatten(cg, arrows: arrows)
        guard let cropped = GalleryMarkup.crop(baked, normalizedRect: rect) else { return }
        workingCG = cropped
        detailImage = NSImage(cgImage: cropped, size: .zero)
        arrows = []
        croppedSinceLoad = true
    }

    private func closeDetail() {
        selected = nil
        resetMarkup()
    }

    /// Jump straight to the detail view of the artifact `revealOnOpen`
    /// points at (a screenshot that just landed). No-op when it isn't in
    /// the loaded list (yet) or is already showing.
    private func applyRevealOnOpen() {
        guard let revealOnOpen else { return }
        let target = revealOnOpen.resolvingSymlinksInPath().path
        guard selected?.url.resolvingSymlinksInPath().path != target else { return }
        guard let artifact = artifacts.first(where: {
            $0.url.resolvingSymlinksInPath().path == target
        }) else { return }
        open(artifact)
    }

    private func resetMarkup() {
        detailImage = nil
        workingCG = nil
        arrows = []
        liveArrow = nil
        arrowMode = false
        cropMode = false
        cropSelection = nil
        croppedSinceLoad = false
        modelSnapshot = false
    }

    /// Flatten the current edits at full resolution and save them as a new
    /// `uploads/` artifact (the same kind phone-annotated images land in), so
    /// the annotated copy shows up in the gallery and the original stays
    /// untouched. Returns nil when there's nothing to export or saving fails.
    private func exportEditedCopy(of artifact: SessionArtifact) -> URL? {
        guard hasEdits, let cg = workingCG else { return nil }
        let final = GalleryMarkup.flatten(cg, arrows: arrows)
        guard let data = GalleryMarkup.pngData(final),
              let dir = SessionArtifactStore.kindDir(sessionID, kind: "uploads")
        else { return nil }
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        let base = (artifact.name as NSString).deletingPathExtension
        let stamp = UInt64(Date().timeIntervalSince1970 * 1000)
        let url = dir.appendingPathComponent("\(base)-annotated-\(stamp).png")
        do {
            try data.write(to: url, options: .atomic)
        } catch {
            return nil
        }
        return url
    }

    @ViewBuilder
    private func artifactMenu(_ artifact: SessionArtifact) -> some View {
        if canAddToPrompt {
            Button {
                addToPrompt(artifact)
            } label: {
                Label("Add to prompt", systemImage: "paperclip")
            }
        }
        Button {
            open(artifact)
        } label: {
            Label("Open", systemImage: "arrow.up.left.and.arrow.down.right")
        }
        if remote == nil {
            Button {
                NSWorkspace.shared.activateFileViewerSelecting([artifact.url])
            } label: {
                Label("Reveal in Finder", systemImage: "magnifyingglass")
            }
        }
        if canDelete {
            Divider()
            Button(role: .destructive) {
                delete(artifact)
            } label: {
                Label("Delete", systemImage: "trash")
            }
        }
    }

    // MARK: - Actions

    /// The displayed session's terminal pane exists whenever the session is
    /// live and mounted; a stopped session has nowhere to type.
    /// Remote listings carry no Host-side path to paste, so a remote session
    /// offers Add to prompt only for a marked-up copy (an image, or a 3D
    /// Mark up snapshot), which is uploaded to the Host first — and only
    /// when the Host advertises attachment upload.
    private var canAddToPrompt: Bool {
        if let remote {
            return hasEdits && workingCG != nil && !uploadingMarkup
                && remote.uploadImage != nil
                && (remote.hasPromptTarget?() ?? false)
        }
        return cache.existingPane(for: sessionID) != nil
    }

    private var canDelete: Bool {
        remote?.canDelete ?? true
    }

    /// Remote video/model/document bytes are fetched on open, not for the
    /// grid: until then the tile shows its kind glyph.
    private func awaitsRemoteBytes(_ artifact: SessionArtifact) -> Bool {
        remote != nil && !artifact.isImage && !cachedVersions.contains(artifact.versionID)
    }

    /// Re-run a non-image tile's thumbnail once its file lands in the cache.
    private func thumbnailTaskID(_ artifact: SessionArtifact) -> String {
        guard remote != nil, !artifact.isImage else { return artifact.versionID }
        return "\(artifact.versionID)|\(cachedVersions.contains(artifact.versionID))"
    }

    private func detailTaskID(_ artifact: SessionArtifact) -> String {
        guard remote != nil else { return artifact.versionID }
        return "\(artifact.versionID)|\(cachedVersions.contains(artifact.versionID))"
    }

    /// Type the artifact's path into the session's prompt, exactly like
    /// dropping the file on the terminal, and close the gallery. When the
    /// image carries markup (arrows/crop), an annotated copy is exported
    /// first and its path is attached instead of the original.
    private func addToPrompt(_ artifact: SessionArtifact) {
        if let remote {
            addMarkupToRemotePrompt(remote)
            return
        }
        guard let pane = cache.existingPane(for: sessionID) else { return }
        let url = exportEditedCopy(of: artifact) ?? artifact.url
        pane.insertAttachablePath(url.path)
        onClose()
    }

    /// Remote twin of the export: the flattened PNG goes to the Host as an
    /// attachment upload — which files it under this Session's Artifacts,
    /// like a local annotated copy — and the returned Host path is pasted.
    private func addMarkupToRemotePrompt(_ remote: RemoteArtifactSource) {
        guard hasEdits, let cg = workingCG, let upload = remote.uploadImage,
              let data = GalleryMarkup.pngData(GalleryMarkup.flatten(cg, arrows: arrows))
        else { return }
        uploadingMarkup = true
        Task {
            defer { uploadingMarkup = false }
            do {
                let path = try await upload(data)
                if remote.insertPath?(path) == true {
                    onClose()
                } else {
                    NSSound.beep()
                }
                reload()
            } catch is CancellationError {
            } catch {
                let alert = NSAlert()
                alert.messageText = "Couldn’t attach the marked-up image"
                alert.informativeText = error.localizedDescription
                alert.runModal()
            }
        }
    }

    /// Images, videos, and 3D models open in place; anything else
    /// (downloads: PDFs, files) opens in its default app.
    private func open(_ artifact: SessionArtifact) {
        if artifact.opensInGallery {
            selected = artifact
        } else if let remote {
            Task {
                if let url = try? await remote.ensureLocal(artifact) {
                    NSWorkspace.shared.open(url)
                }
            }
        } else {
            NSWorkspace.shared.open(artifact.url)
        }
    }

    private func delete(_ artifact: SessionArtifact) {
        if let remote {
            Task {
                try? await remote.delete(artifact)
                reload()
            }
        } else {
            try? SessionArtifactStore.delete(sessionID, kind: artifact.kind, name: artifact.name)
        }
        thumbnails[artifact.versionID] = nil
        if selected?.id == artifact.id {
            closeDetail()
        }
        if remote == nil { reload() }
    }

    // MARK: - Loading

    private func reload() {
        guard let remote else {
            apply(SessionArtifactStore.list(sessionID))
            return
        }
        // One Host listing at a time; a slow link must not stack polls.
        guard !remoteListing else { return }
        remoteListing = true
        Task {
            defer { remoteListing = false }
            guard let list = try? await remote.list() else { return }
            cachedVersions = Set(list.filter { remote.isCached($0) }.map(\.versionID))
            if list != artifacts { remote.pruneCache(keeping: list) }
            apply(list)
        }
    }

    private func apply(_ list: [SessionArtifact]) {
        guard list != artifacts else { return }
        artifacts = list
        let ids = Set(list.map(\.id))
        let versions = Set(list.map(\.versionID))
        thumbnails = thumbnails.filter { versions.contains($0.key) }
        videoDurations = videoDurations.filter { versions.contains($0.key) }
        failedThumbnails = failedThumbnails.intersection(versions)
        if let selected, !ids.contains(selected.id) {
            closeDetail()
        } else if let selected,
                  let current = list.first(where: { $0.id == selected.id }),
                  current.versionID != selected.versionID {
            // Replaced in place (`add_to_gallery` with `replace`): follow the
            // new bytes; the detail's task is keyed by versionID and reloads.
            self.selected = current
        }
    }

    private func loadThumbnail(_ artifact: SessionArtifact) async {
        let key = artifact.versionID
        // Non-PDF documents tile as a type glyph + name; nothing to render.
        guard artifact.opensInGallery, !artifact.isDocument || artifact.isPDF,
              thumbnails[key] == nil
        else { return }
        if let remote {
            if artifact.isImage {
                // Images download for their tile (bounded); anything bigger
                // keeps the glyph until opened.
                guard artifact.size <= RemoteArtifactSource.imageThumbnailByteLimit,
                      (try? await remote.ensureLocal(artifact)) != nil
                else {
                    failedThumbnails.insert(key)
                    return
                }
                cachedVersions.insert(key)
            } else if !cachedVersions.contains(key) {
                return
            }
        }
        let url = artifact.url
        var duration: Double?
        let cgImage: CGImage?
        if artifact.isVideo {
            (cgImage, duration) = await Task.detached(priority: .utility) {
                await SessionArtifactMediaLoader.videoThumbnail(url: url, maxDim: 480)
            }.value
        } else if artifact.isModel {
            cgImage = await Task.detached(priority: .utility) {
                SessionArtifactMediaLoader.modelThumbnail(url: url, pixelSize: 480)
            }.value
        } else if artifact.isPDF {
            cgImage = await Task.detached(priority: .utility) {
                SessionArtifactDocumentLoader.pdfThumbnail(url: url, maxDim: 480)
            }.value
        } else {
            cgImage = await Task.detached(priority: .utility) {
                SessionArtifactImageLoader.decode(url: url, maxDim: 480)
            }.value
        }
        guard artifacts.contains(where: { $0.versionID == key }) else { return }
        if let duration { videoDurations[key] = duration }
        if let cgImage {
            thumbnails[key] = NSImage(cgImage: cgImage, size: .zero)
        } else {
            failedThumbnails.insert(key)
        }
    }

    /// Loads the working bitmap for the detail view. Near-native resolution
    /// (capped for memory sanity) because it's also the base every markup
    /// export flattens onto — a grid-thumbnail decode here would make
    /// annotated exports a downgrade.
    private func loadDetail(_ artifact: SessionArtifact) async {
        resetMarkup()
        guard artifact.isImage else { return }
        if remote != nil, !cachedVersions.contains(artifact.versionID) { return }
        let url = artifact.url
        let cgImage = await Task.detached(priority: .userInitiated) {
            SessionArtifactImageLoader.decode(url: url, maxDim: 4096)
        }.value
        guard let cgImage, selected?.versionID == artifact.versionID else { return }
        workingCG = cgImage
        detailImage = NSImage(cgImage: cgImage, size: .zero)
    }
}

/// Downsampled image decode for gallery tiles and the detail view, safe to
/// call off the main actor.
enum SessionArtifactImageLoader {
    nonisolated static func decode(url: URL, maxDim: Int) -> CGImage? {
        guard let source = CGImageSourceCreateWithURL(
            url as CFURL,
            [kCGImageSourceShouldCache: false] as CFDictionary
        ) else { return nil }
        let options = [
            kCGImageSourceCreateThumbnailFromImageAlways: true,
            kCGImageSourceCreateThumbnailWithTransform: true,
            kCGImageSourceThumbnailMaxPixelSize: maxDim,
        ] as CFDictionary
        return CGImageSourceCreateThumbnailAtIndex(source, 0, options)
    }
}

/// Square grid tile: image fills edge-to-edge; videos show their first
/// frame and models a rendered view, both badged; other artifacts show a
/// download-doc glyph with the extension (same anatomy as the iOS tiles).
/// The placeholder is the same square as the final tile, so nothing jumps.
private struct GalleryTile: View {
    let artifact: SessionArtifact
    let image: NSImage?
    var duration: Double?
    var failed = false

    var body: some View {
        ZStack {
            if let image {
                GeometryReader { geo in
                    Image(nsImage: image)
                        .resizable()
                        // A rendered model or a PDF page is an object on the
                        // tile, not a photo to crop edge to edge.
                        .aspectRatio(contentMode: artifact.isModel || artifact.isPDF ? .fit : .fill)
                        .frame(width: geo.size.width, height: geo.size.height)
                        .clipped()
                }
            } else if artifact.isDocument && (!artifact.isPDF || failed) {
                VStack(spacing: 5) {
                    Image(systemName: artifact.documentSymbol)
                        .font(.system(size: 20, weight: .light))
                    Text(artifact.name)
                        .font(.system(size: 9.5, weight: .medium))
                        .lineLimit(2)
                        .truncationMode(.middle)
                        .multilineTextAlignment(.center)
                        .padding(.horizontal, 8)
                }
                .foregroundStyle(Theme.mutedForeground)
            } else if failed && (artifact.isVideo || artifact.isModel) {
                Image(systemName: artifact.isModel ? "cube" : "film")
                    .font(.system(size: 20, weight: .light))
                    .foregroundStyle(Theme.mutedForeground)
            } else if artifact.opensInGallery && !failed {
                ProgressView()
                    .controlSize(.small)
            } else {
                VStack(spacing: 4) {
                    Image(systemName: "arrow.down.doc")
                        .font(.system(size: 18, weight: .light))
                    Text((artifact.name as NSString).pathExtension.uppercased())
                        .font(.system(size: 9, weight: .semibold))
                }
                .foregroundStyle(Theme.mutedForeground)
            }
        }
        .aspectRatio(1, contentMode: .fit)
        .frame(maxWidth: .infinity)
        .overlay(alignment: .bottomLeading) {
            GalleryKindBadge(artifact: artifact, duration: duration)
        }
        .background(Theme.foreground.opacity(0.06))
        .clipShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 10, style: .continuous)
                .strokeBorder(Theme.foreground.opacity(0.08))
        )
        .contentShape(RoundedRectangle(cornerRadius: 10, style: .continuous))
    }
}

/// Small bordered action button, matching the RestartRecommendedBar anatomy.
private struct GalleryActionButton: View {
    let title: String
    let systemImage: String
    var destructive = false
    let action: () -> Void

    @State private var hovering = false

    var body: some View {
        Button(action: action) {
            HStack(spacing: 5) {
                Image(systemName: systemImage)
                    .font(.system(size: 10, weight: .semibold))
                Text(title)
                    .font(.system(size: 11, weight: .semibold))
            }
            .foregroundStyle(destructive ? Color.red.opacity(0.9) : Theme.foreground)
            .padding(.horizontal, 9)
            .frame(height: 24)
            .background(
                RoundedRectangle(cornerRadius: 6, style: .continuous)
                    .fill(Theme.foreground.opacity(hovering ? 0.13 : 0.08))
            )
            .overlay(
                RoundedRectangle(cornerRadius: 6, style: .continuous)
                    .strokeBorder(Theme.foreground.opacity(0.10))
            )
            .contentShape(RoundedRectangle(cornerRadius: 6, style: .continuous))
        }
        .buttonStyle(.plain)
        .onHover { hovering = $0 }
        .accessibilityLabel(title)
    }
}

/// Keeps one RemoteArtifactSource per session for the button's lifetime, so
/// in-flight downloads and their progress survive the popover closing.
/// Deliberately not @Published: handing out the cached source from `body`
/// must not invalidate the view.
@MainActor
final class RemoteArtifactSourceHolder: ObservableObject {
    private var current: RemoteArtifactSource?
    private weak var runtime: RemoteHostRuntime?

    func source(sessionID: String, runtime: RemoteHostRuntime, cache: SurfaceCache) -> RemoteArtifactSource {
        if let current, current.sessionID == sessionID, self.runtime === runtime {
            return current
        }
        let source = RemoteArtifactSource(sessionID: sessionID, runtime: runtime, cache: cache)
        current = source
        self.runtime = runtime
        return source
    }
}

/// The detail's placeholder while a remote artifact's bytes stream into
/// the cache: a determinate bar in the same frame the viewer will fill.
private struct RemoteArtifactDownloadView: View {
    @ObservedObject var source: RemoteArtifactSource
    let artifact: SessionArtifact
    let onReady: () -> Void

    @State private var failed = false

    var body: some View {
        VStack(spacing: 10) {
            if failed {
                Image(systemName: "exclamationmark.triangle")
                    .font(.system(size: 22, weight: .light))
                    .foregroundStyle(Theme.mutedForeground)
                Text("Couldn't download from the Host")
                    .font(.system(size: 11, weight: .medium))
                    .foregroundStyle(Theme.mutedForeground)
                GalleryActionButton(title: "Retry", systemImage: "arrow.clockwise") {
                    failed = false
                }
            } else {
                ProgressView(value: source.progress[artifact.versionID] ?? 0)
                    .progressViewStyle(.linear)
                    .frame(width: 180)
                Text("Downloading \(ByteCountFormatter.string(fromByteCount: Int64(artifact.size), countStyle: .file))")
                    .font(.system(size: 10.5))
                    .foregroundStyle(Theme.mutedForeground)
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .task(id: failed) {
            guard !failed else { return }
            do {
                _ = try await source.ensureLocal(artifact)
                onReady()
            } catch {
                if !Task.isCancelled { failed = true }
            }
        }
    }
}
