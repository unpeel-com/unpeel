import AVFoundation
import AVKit
import CryptoKit
import Foundation
import ModelIO
import SceneKit
import SceneKit.ModelIO
import SwiftUI
import UIKit
import UnpeelShared

// Videos and 3D models in the session gallery. Images keep their own
// path (grid thumbnails from the Host's downscaled JPEG, the markup viewer);
// everything here is for the larger media an agent can publish with
// `artifacts add_to_gallery`, which the phone streams to a cache file in
// offset-addressed chunks and never holds in memory whole.

/// What a gallery artifact is, by file extension (the Host accepts exactly
/// these extensions, so the name is authoritative).
enum GalleryMediaKind: Equatable, Sendable {
    case image
    case video
    case model
    case document(GalleryDocumentType)
    case other

    static let imageExtensions: Set<String> = ["png", "jpg", "jpeg", "gif", "webp"]
    static let videoExtensions: Set<String> = ["mp4", "m4v", "mov"]
    static let modelExtensions: Set<String> = ["usdz", "obj", "stl", "ply"]

    static func classify(name: String) -> GalleryMediaKind {
        let ext = (name as NSString).pathExtension.lowercased()
        if imageExtensions.contains(ext) { return .image }
        if videoExtensions.contains(ext) { return .video }
        if modelExtensions.contains(ext) { return .model }
        if let document = GalleryDocumentType.classify(name: name) { return .document(document) }
        return .other
    }

    init(_ artifact: RemoteBrowserArtifact) {
        self = Self.classify(name: artifact.name)
    }

    /// Downloaded to a cache file and viewed natively (not the image viewer).
    var isStreamedMedia: Bool {
        switch self {
        case .video, .model, .document: true
        case .image, .other: false
        }
    }
}

/// Where a downloaded video/model lives on the phone. The file name carries
/// the artifact's size and modified time, so an `add_to_gallery replace`
/// (same name, new bytes) is a new cache entry rather than a stale hit.
enum GalleryMediaCache {
    static var defaultRoot: URL {
        FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask)[0]
            .appendingPathComponent("GalleryMedia", isDirectory: true)
    }

    /// Stable per (session, kind, name), independent of the bytes: every
    /// version of one artifact shares it, which is how stale versions are
    /// found and removed.
    static func identityPrefix(sessionID: String, kind: String, name: String) -> String {
        let digest = SHA256.hash(data: Data("\(sessionID)\u{0}\(kind)\u{0}\(name)".utf8))
        return digest.prefix(12).map { String(format: "%02x", $0) }.joined()
    }

    static func fileName(sessionID: String, artifact: RemoteBrowserArtifact) -> String {
        let prefix = identityPrefix(sessionID: sessionID, kind: artifact.kind, name: artifact.name)
        let ext = (artifact.name as NSString).pathExtension.lowercased()
        let base = "\(prefix)-\(artifact.size)-\(artifact.modifiedAtUnixMs)"
        // Keep the real extension: AVFoundation and ModelIO pick the decoder
        // from it.
        return ext.isEmpty ? base : "\(base).\(ext)"
    }

    static func fileURL(
        sessionID: String,
        artifact: RemoteBrowserArtifact,
        root: URL = defaultRoot
    ) -> URL {
        root.appendingPathComponent(fileName(sessionID: sessionID, artifact: artifact))
    }

    static func partialURL(for fileURL: URL) -> URL {
        fileURL.appendingPathExtension("part")
    }

    /// The finished cache file, only when it is complete (its size matches
    /// the listing).
    static func cachedFile(
        sessionID: String,
        artifact: RemoteBrowserArtifact,
        root: URL = defaultRoot
    ) -> URL? {
        let url = fileURL(sessionID: sessionID, artifact: artifact, root: root)
        guard let size = fileSize(url), size == artifact.size else { return nil }
        return url
    }

    /// Delete older versions (and their partials) of the same artifact.
    static func removeStaleVersions(
        sessionID: String,
        artifact: RemoteBrowserArtifact,
        root: URL = defaultRoot
    ) {
        let prefix = identityPrefix(sessionID: sessionID, kind: artifact.kind, name: artifact.name) + "-"
        let current = fileName(sessionID: sessionID, artifact: artifact)
        let keep: Set<String> = [current, current + ".part"]
        guard let names = try? FileManager.default.contentsOfDirectory(atPath: root.path) else { return }
        for name in names where name.hasPrefix(prefix) && !keep.contains(name) {
            try? FileManager.default.removeItem(at: root.appendingPathComponent(name))
        }
    }

    static func fileSize(_ url: URL) -> UInt64? {
        guard let attributes = try? FileManager.default.attributesOfItem(atPath: url.path),
              let size = attributes[.size] as? NSNumber
        else { return nil }
        return size.uint64Value
    }
}

enum GalleryMediaDownloadError: Error, LocalizedError, Equatable {
    case changedOnHost
    case noProgress
    case undecodableChunk

    var errorDescription: String? {
        switch self {
        case .changedOnHost:
            "This file changed on the Host while downloading. Close and open it again."
        case .noProgress:
            "The Host stopped sending this file before it finished."
        case .undecodableChunk:
            "The Host sent data the phone couldn't read."
        }
    }
}

/// One slice the Host returned for `offset`.
struct GalleryMediaChunk: Sendable {
    let bytes: Data
    let totalSize: UInt64
}

/// Streams an artifact to `destination` slice by slice: appends to a
/// `.part` file (resuming from whatever an earlier, interrupted download left),
/// checks for cancellation between slices, and renames into place only when
/// complete. Never holds more than one slice in memory.
enum GalleryMediaDownloader {
    static func download(
        to destination: URL,
        expectedSize: UInt64,
        fetch: @Sendable (UInt64) async throws -> GalleryMediaChunk,
        progress: @Sendable (UInt64, UInt64) async -> Void = { _, _ in }
    ) async throws -> URL {
        let fileManager = FileManager.default
        if GalleryMediaCache.fileSize(destination) == expectedSize {
            await progress(expectedSize, expectedSize)
            return destination
        }
        try fileManager.createDirectory(
            at: destination.deletingLastPathComponent(),
            withIntermediateDirectories: true
        )
        let partial = GalleryMediaCache.partialURL(for: destination)
        var offset = GalleryMediaCache.fileSize(partial) ?? 0
        if offset > expectedSize || !fileManager.fileExists(atPath: partial.path) {
            try? fileManager.removeItem(at: partial)
            fileManager.createFile(atPath: partial.path, contents: nil)
            offset = 0
        }
        let handle = try FileHandle(forWritingTo: partial)
        defer { try? handle.close() }
        try handle.seekToEnd()
        await progress(offset, expectedSize)

        while offset < expectedSize {
            try Task.checkCancellation()
            let chunk = try await fetch(offset)
            if chunk.totalSize != expectedSize {
                // A `replace` landed mid-download: these bytes belong to a
                // different version. Drop them rather than splice versions.
                try? handle.close()
                try? fileManager.removeItem(at: partial)
                throw GalleryMediaDownloadError.changedOnHost
            }
            guard !chunk.bytes.isEmpty else { throw GalleryMediaDownloadError.noProgress }
            let usable = chunk.bytes.prefix(Int(expectedSize - offset))
            try handle.write(contentsOf: usable)
            offset += UInt64(usable.count)
            await progress(offset, expectedSize)
        }
        try handle.close()
        try? fileManager.removeItem(at: destination)
        try fileManager.moveItem(at: partial, to: destination)
        return destination
    }
}

/// Decodes a model file into a SceneKit scene. USDZ goes through SceneKit
/// directly; OBJ/STL/PLY through ModelIO, with normals added when the file
/// has none so default lighting shades them instead of drawing flat blobs.
enum GalleryModelLoader {
    static func scene(from url: URL) throws -> SCNScene {
        if url.pathExtension.lowercased() == "usdz" {
            return try SCNScene(url: url, options: nil)
        }
        let asset = MDLAsset(url: url)
        guard asset.count > 0 else { throw CocoaError(.fileReadCorruptFile) }
        asset.loadTextures()
        for case let mesh as MDLMesh in asset.childObjects(of: MDLMesh.self)
        where mesh.vertexAttributeData(forAttributeNamed: MDLVertexAttributeNormal) == nil {
            mesh.addNormals(withAttributeNamed: MDLVertexAttributeNormal, creaseThreshold: 0.5)
        }
        let scene = SCNScene(mdlAsset: asset)
        // OBJ/STL exports often have inconsistent winding; draw both sides so
        // a model never shows up as only its inside walls.
        scene.rootNode.enumerateHierarchy { node, _ in
            node.geometry?.materials.forEach { $0.isDoubleSided = true }
        }
        return scene
    }

    /// A camera that fits the whole model: framed on its bounding sphere
    /// using the horizontal field of view (a portrait phone is the narrow
    /// axis), from a three-quarter angle above.
    static func framingCamera(for scene: SCNScene) -> (node: SCNNode, center: SCNVector3)? {
        let (center, radius) = scene.rootNode.boundingSphere
        guard radius > 0, radius.isFinite else { return nil }
        let fieldOfView: Float = 40
        let camera = SCNCamera()
        camera.projectionDirection = .horizontal
        camera.fieldOfView = CGFloat(fieldOfView)
        camera.zNear = Double(radius) * 0.01
        camera.zFar = Double(radius) * 100
        let node = SCNNode()
        node.camera = camera
        let distance = radius / sin(fieldOfView * .pi / 360) * 1.25
        let direction = simd_normalize(simd_float3(0.55, 0.4, 1))
        node.simdPosition = simd_float3(center.x, center.y, center.z) + direction * distance
        node.look(at: center)
        return (node, center)
    }
}

/// Grid thumbnails for already-downloaded media: a video's first frame, or
/// a SceneKit render of a model (skipped for very large models, where
/// decoding just for a tile is not cheap).
enum GalleryMediaThumbnailer {
    static let maximumModelSnapshotBytes: UInt64 = 64 * 1024 * 1024

    static func thumbnail(for url: URL, kind: GalleryMediaKind, maxDimension: CGFloat = 512) async -> UIImage? {
        switch kind {
        case .video:
            let generator = AVAssetImageGenerator(asset: AVURLAsset(url: url))
            generator.appliesPreferredTrackTransform = true
            generator.maximumSize = CGSize(width: maxDimension, height: maxDimension)
            guard let frame = try? await generator.image(at: .zero) else { return nil }
            return UIImage(cgImage: frame.image)
        case .model:
            guard let size = GalleryMediaCache.fileSize(url), size <= maximumModelSnapshotBytes else {
                return nil
            }
            return await Task.detached(priority: .utility) {
                modelSnapshot(url: url, side: maxDimension)
            }.value
        case .image, .document, .other:
            return nil
        }
    }

    private static func modelSnapshot(url: URL, side: CGFloat) -> UIImage? {
        guard let scene = try? GalleryModelLoader.scene(from: url),
              let device = MTLCreateSystemDefaultDevice()
        else { return nil }
        let (center, radius) = scene.rootNode.boundingSphere
        guard radius > 0, radius.isFinite else { return nil }
        let camera = SCNCamera()
        camera.zNear = Double(radius) * 0.01
        camera.zFar = Double(radius) * 20
        let cameraNode = SCNNode()
        cameraNode.camera = camera
        let distance = radius * 2.6
        cameraNode.position = SCNVector3(
            center.x + distance * 0.55,
            center.y + distance * 0.45,
            center.z + distance * 0.70
        )
        cameraNode.look(at: center)
        scene.rootNode.addChildNode(cameraNode)
        scene.background.contents = UIColor(white: 0.12, alpha: 1)

        let renderer = SCNRenderer(device: device, options: nil)
        renderer.scene = scene
        renderer.pointOfView = cameraNode
        renderer.autoenablesDefaultLighting = true
        return renderer.snapshot(
            atTime: 0,
            with: CGSize(width: side, height: side),
            antialiasingMode: .multisampling4X
        )
    }
}

/// Download state for one open video/model viewer.
@MainActor
final class GalleryMediaLoader: ObservableObject {
    enum Phase: Equatable {
        case downloading(done: UInt64, total: UInt64)
        case ready(URL)
        case failed(String)
    }

    @Published private(set) var phase: Phase = .downloading(done: 0, total: 0)

    func load(client: RemoteMacClient, sessionID: String, artifact: RemoteBrowserArtifact) async {
        if let cached = GalleryMediaCache.cachedFile(sessionID: sessionID, artifact: artifact) {
            phase = .ready(cached)
            return
        }
        phase = .downloading(done: 0, total: artifact.size)
        GalleryMediaCache.removeStaleVersions(sessionID: sessionID, artifact: artifact)
        let destination = GalleryMediaCache.fileURL(sessionID: sessionID, artifact: artifact)
        let kind = artifact.kind
        let name = artifact.name
        do {
            let url = try await GalleryMediaDownloader.download(
                to: destination,
                expectedSize: artifact.size,
                fetch: { offset in
                    let chunk = try await client.browserArtifactChunk(
                        sessionID: sessionID,
                        kind: kind,
                        name: name,
                        offset: offset
                    )
                    guard let bytes = Data(base64Encoded: chunk.dataBase64) else {
                        throw GalleryMediaDownloadError.undecodableChunk
                    }
                    return GalleryMediaChunk(bytes: bytes, totalSize: chunk.totalSize)
                },
                progress: { [weak self] done, total in
                    await self?.setProgress(done: done, total: total)
                }
            )
            phase = .ready(url)
        } catch is CancellationError {
            // Viewer closed: the partial file stays for a later resume.
        } catch {
            if Task.isCancelled { return }
            phase = .failed(
                (error as? RemoteMacClientError)?.description ?? error.localizedDescription
            )
        }
    }

    private func setProgress(done: UInt64, total: UInt64) {
        if case .ready = phase { return }
        phase = .downloading(done: done, total: total)
    }
}

/// Full-screen-ish viewer for an artifact video, 3D model, or document:
/// downloads with a visible byte progress bar, then plays the video with
/// AVKit's full controls, shows the model in an orbitable SceneKit view, or
/// renders the document read-only.
struct GalleryMediaDetailView: View {
    let client: RemoteMacClient
    let sessionID: String
    let artifact: RemoteBrowserArtifact
    let kind: GalleryMediaKind
    /// Attach a marked-up model snapshot to the composer (the image
    /// viewer's "Add to message" path).
    var onApply: (Data, String) -> Void = { _, _ in }

    @Environment(\.dismiss) private var dismiss
    @StateObject private var loader = GalleryMediaLoader()
    @StateObject private var snapshotter = GalleryModelSnapshotter()
    @State private var attempt = 0
    @State private var markupSnapshot: GalleryModelSnapshot?

    var body: some View {
        ZStack {
            Color.black.ignoresSafeArea()
            VStack(spacing: 0) {
                HStack(spacing: 12) {
                    Button { dismiss() } label: {
                        Image(systemName: "xmark")
                            .font(.system(size: 15, weight: .semibold))
                            .foregroundStyle(.white)
                            .frame(width: 40, height: 40)
                            .background(.ultraThinMaterial, in: Circle())
                    }
                    Text(artifact.name)
                        .font(.system(size: 14, weight: .semibold))
                        .foregroundStyle(.white.opacity(0.85))
                        .lineLimit(1)
                        .truncationMode(.middle)
                        .frame(maxWidth: .infinity)
                    if kind == .model, case .ready = loader.phase, snapshotter.isReady {
                        Button {
                            if let image = snapshotter.snapshot() {
                                markupSnapshot = GalleryModelSnapshot(image: image)
                            }
                        } label: {
                            Image(systemName: "pencil.tip.crop.circle")
                                .font(.system(size: 15, weight: .semibold))
                                .foregroundStyle(.white)
                                .frame(width: 40, height: 40)
                                .background(.ultraThinMaterial, in: Circle())
                        }
                        .accessibilityLabel("Mark up")
                    }
                    if case .ready(let url) = loader.phase {
                        ShareLink(item: url) {
                            Image(systemName: "square.and.arrow.up")
                                .font(.system(size: 15, weight: .semibold))
                                .foregroundStyle(.white)
                                .frame(width: 40, height: 40)
                                .background(.ultraThinMaterial, in: Circle())
                        }
                    } else {
                        Color.clear.frame(width: 40, height: 40)
                    }
                }
                .padding(.horizontal, 16)
                .padding(.top, 14)
                .padding(.bottom, 8)

                mediaArea
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
            }
        }
        // Cancelled when the sheet closes; the partial file is kept.
        .task(id: attempt) {
            await loader.load(client: client, sessionID: sessionID, artifact: artifact)
        }
        // The image viewer's own crop/arrows editor on the current pose.
        .fullScreenCover(item: $markupSnapshot) { snapshot in
            BrowserArtifactDetailView(
                client: client,
                sessionID: sessionID,
                artifact: RemoteBrowserArtifact(
                    kind: artifact.kind,
                    name: (artifact.name as NSString).deletingPathExtension + "-view.png",
                    size: 0,
                    modifiedAtUnixMs: 0
                ),
                preloaded: nil,
                snapshot: snapshot.image,
                onApply: { data, contentType in
                    markupSnapshot = nil
                    onApply(data, contentType)
                }
            )
            .environment(\.colorScheme, .dark)
        }
    }

    @ViewBuilder
    private var mediaArea: some View {
        switch loader.phase {
        case .downloading(let done, let total):
            VStack(spacing: 14) {
                Image(systemName: downloadGlyph)
                    .font(.system(size: 34, weight: .light))
                    .foregroundStyle(.white.opacity(0.55))
                ProgressView(value: Double(done), total: Double(max(total, 1)))
                    .tint(.white)
                    .frame(maxWidth: 260)
                Text("\(GalleryMediaFormat.bytes(done)) of \(GalleryMediaFormat.bytes(total))")
                    .font(.system(size: 12.5, weight: .medium).monospacedDigit())
                    .foregroundStyle(.white.opacity(0.6))
            }
            .padding(24)
        case .failed(let message):
            VStack(spacing: 14) {
                Text(message)
                    .font(.system(size: 14))
                    .foregroundStyle(.white.opacity(0.75))
                    .multilineTextAlignment(.center)
                Button("Try again") { attempt += 1 }
                    .font(.system(size: 14, weight: .semibold))
                    .buttonStyle(.bordered)
                    .tint(.white)
            }
            .padding(24)
        case .ready(let url):
            switch kind {
            case .video:
                GalleryVideoPlayerView(url: url)
                    .ignoresSafeArea(edges: .bottom)
            case .document(let type):
                GalleryDocumentView(url: url, type: type)
                    .ignoresSafeArea(edges: .bottom)
            default:
                GalleryModelView(url: url, snapshotter: snapshotter)
                    .ignoresSafeArea(edges: .bottom)
            }
        }
    }

    private var downloadGlyph: String {
        switch kind {
        case .video: "play.rectangle"
        case .document(let type): type.systemImage
        default: "cube"
        }
    }
}

enum GalleryMediaFormat {
    static func bytes(_ count: UInt64) -> String {
        ByteCountFormatter.string(fromByteCount: Int64(clamping: count), countStyle: .file)
    }
}

/// AVKit's stock player (scrubbing, AirPlay, PiP, full screen) over the
/// cached file; it fits the available space and follows rotation.
private struct GalleryVideoPlayerView: UIViewControllerRepresentable {
    let url: URL

    func makeUIViewController(context: Context) -> AVPlayerViewController {
        let controller = AVPlayerViewController()
        controller.player = AVPlayer(url: url)
        controller.videoGravity = .resizeAspect
        controller.view.backgroundColor = .black
        return controller
    }

    func updateUIViewController(_ controller: AVPlayerViewController, context: Context) {
        if (controller.player?.currentItem?.asset as? AVURLAsset)?.url != url {
            controller.player = AVPlayer(url: url)
        }
    }

    static func dismantleUIViewController(_ controller: AVPlayerViewController, coordinator: ()) {
        controller.player?.pause()
    }
}

/// SceneKit view with the built-in camera control: one finger orbits,
/// pinch zooms, two fingers pan.
/// One frozen render of the model, handed to the markup editor.
struct GalleryModelSnapshot: Identifiable {
    let id = UUID()
    let image: UIImage
}

/// The SwiftUI side's handle on the SCNView inside `GalleryModelView`, so
/// "Mark up" can capture exactly the pose the user orbited to.
@MainActor
final class GalleryModelSnapshotter: ObservableObject {
    @Published fileprivate(set) var isReady = false
    fileprivate weak var view: SCNView?

    func snapshot() -> UIImage? {
        guard let view, view.scene != nil, view.bounds.width > 0 else { return nil }
        return view.snapshot()
    }
}

private struct GalleryModelView: UIViewRepresentable {
    let url: URL
    let snapshotter: GalleryModelSnapshotter

    func makeUIView(context: Context) -> UIView {
        let container = UIView()
        container.backgroundColor = UIColor(white: 0.08, alpha: 1)
        let scnView = SCNView()
        scnView.translatesAutoresizingMaskIntoConstraints = false
        // Opaque, same as the container: a Mark up snapshot keeps the
        // background the person saw instead of coming out transparent/white.
        scnView.backgroundColor = UIColor(white: 0.08, alpha: 1)
        scnView.allowsCameraControl = true
        scnView.autoenablesDefaultLighting = true
        scnView.antialiasingMode = .multisampling4X
        container.addSubview(scnView)
        snapshotter.view = scnView
        NSLayoutConstraint.activate([
            scnView.leadingAnchor.constraint(equalTo: container.leadingAnchor),
            scnView.trailingAnchor.constraint(equalTo: container.trailingAnchor),
            scnView.topAnchor.constraint(equalTo: container.topAnchor),
            scnView.bottomAnchor.constraint(equalTo: container.bottomAnchor),
        ])

        let spinner = UIActivityIndicatorView(style: .medium)
        spinner.color = .white
        spinner.translatesAutoresizingMaskIntoConstraints = false
        spinner.startAnimating()
        container.addSubview(spinner)
        NSLayoutConstraint.activate([
            spinner.centerXAnchor.constraint(equalTo: container.centerXAnchor),
            spinner.centerYAnchor.constraint(equalTo: container.centerYAnchor),
        ])

        let fileURL = url
        let snapshotter = snapshotter
        // Decode off the main thread; a large OBJ can take a moment.
        Task.detached(priority: .userInitiated) {
            let scene = try? GalleryModelLoader.scene(from: fileURL)
            await MainActor.run {
                spinner.removeFromSuperview()
                if let scene {
                    let framing = GalleryModelLoader.framingCamera(for: scene)
                    if let framing { scene.rootNode.addChildNode(framing.node) }
                    scene.background.contents = UIColor(white: 0.08, alpha: 1)
                    scnView.scene = scene
                    // The point of view must be in the scene already.
                    if let framing {
                        scnView.pointOfView = framing.node
                        // Orbit around the model, not the world origin.
                        scnView.defaultCameraController.target = framing.center
                    }
                    snapshotter.isReady = true
                } else {
                    let label = UILabel()
                    label.text = "Couldn't open this model"
                    label.textColor = UIColor(white: 1, alpha: 0.65)
                    label.font = .systemFont(ofSize: 14)
                    label.translatesAutoresizingMaskIntoConstraints = false
                    container.addSubview(label)
                    NSLayoutConstraint.activate([
                        label.centerXAnchor.constraint(equalTo: container.centerXAnchor),
                        label.centerYAnchor.constraint(equalTo: container.centerYAnchor),
                    ])
                }
            }
        }
        return container
    }

    func updateUIView(_ view: UIView, context: Context) {}
}
