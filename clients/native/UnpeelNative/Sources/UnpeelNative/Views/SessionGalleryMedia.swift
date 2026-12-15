//
//  SessionGalleryMedia.swift
//  UnpeelNative
//
//  Video and 3D-model support for the session gallery (SessionGalleryPanel).
//  Agents publish these with `artifacts add_to_gallery` next to their
//  screenshots: a demo recording, a generated USDZ/OBJ/STL/PLY. The gallery
//  previews them in place — a first-frame or rendered thumbnail on the tile,
//  then an AVKit player or an orbitable SceneKit view in the detail — so the
//  review surface stays "look at what the agent made", never a file browser.
//  Markup (arrows/crop) stays images-only.
//

import AppKit
import AVFoundation
import AVKit
import Metal
import ModelIO
import SceneKit
import SceneKit.ModelIO
import SwiftUI

/// Off-main thumbnail producers for the non-image gallery kinds.
enum SessionArtifactMediaLoader {
    /// First frame of a video, downscaled for a grid tile, plus its duration
    /// (cheap: both come from the container's metadata and one decode).
    nonisolated static func videoThumbnail(url: URL, maxDim: Int) async -> (CGImage?, Double?) {
        let asset = AVURLAsset(url: url)
        let generator = AVAssetImageGenerator(asset: asset)
        // Portrait phone recordings carry their rotation as a track
        // transform; without this the tile shows them sideways.
        generator.appliesPreferredTrackTransform = true
        generator.maximumSize = CGSize(width: maxDim, height: maxDim)
        // Any nearby keyframe is fine for a tile and avoids decoding a GOP.
        generator.requestedTimeToleranceBefore = .zero
        generator.requestedTimeToleranceAfter = CMTime(seconds: 1, preferredTimescale: 600)
        let image = try? await generator.image(at: .zero).image
        var seconds: Double?
        if let duration = try? await asset.load(.duration), duration.isNumeric {
            let value = duration.seconds
            if value.isFinite, value > 0 { seconds = value }
        }
        return (image, seconds)
    }

    /// Render a model to a transparent square bitmap with SceneKit's
    /// offscreen renderer. Nil when the file cannot be read or no GPU is
    /// available; the tile then falls back to a neutral cube glyph.
    nonisolated static func modelThumbnail(url: URL, pixelSize: Int) -> CGImage? {
        guard let loaded = loadScene(url: url),
              let device = MTLCreateSystemDefaultDevice()
        else { return nil }
        let renderer = SCNRenderer(device: device, options: nil)
        renderer.scene = loaded.scene
        renderer.pointOfView = loaded.camera
        renderer.autoenablesDefaultLighting = true
        loaded.scene.background.contents = NSColor.clear
        let image = renderer.snapshot(
            atTime: 0,
            with: CGSize(width: pixelSize, height: pixelSize),
            antialiasingMode: .multisampling4X
        )
        return image.cgImage(forProposedRect: nil, context: nil, hints: nil)
    }

    /// Load a model into a scene with a camera framed on its bounds. USDZ
    /// goes through SceneKit directly (keeps its materials and animation);
    /// OBJ/STL/PLY go through Model I/O, which is what reads those formats.
    nonisolated static func loadScene(url: URL) -> GalleryLoadedScene? {
        let ext = url.pathExtension.lowercased()
        var scene: SCNScene?
        if ext == "usdz" {
            scene = try? SCNScene(url: url, options: nil)
        }
        if scene == nil, MDLAsset.canImportFileExtension(ext) {
            let asset = MDLAsset(url: url)
            asset.loadTextures()
            // STL (and some OBJ/PLY) carry no normals; without them default
            // lighting draws a flat silhouette.
            for case let mesh as MDLMesh in asset.childObjects(of: MDLMesh.self)
            where mesh.vertexAttributeData(forAttributeNamed: MDLVertexAttributeNormal) == nil {
                mesh.addNormals(withAttributeNamed: MDLVertexAttributeNormal, creaseThreshold: 0.5)
            }
            if asset.count > 0 {
                let loaded = SCNScene(mdlAsset: asset)
                // OBJ/STL exports often have inconsistent winding; draw both
                // sides so a model never shows up as only its inside walls.
                loaded.rootNode.enumerateHierarchy { node, _ in
                    node.geometry?.materials.forEach { $0.isDoubleSided = true }
                }
                scene = loaded
            }
        }
        guard let scene, !scene.rootNode.childNodes.isEmpty else { return nil }
        return frame(scene)
    }

    /// Add a camera that looks at the model's bounding sphere from a
    /// three-quarter angle above, far enough back that the whole model fits.
    nonisolated private static func frame(_ scene: SCNScene) -> GalleryLoadedScene {
        let sphere = scene.rootNode.boundingSphere
        let center = simd_float3(Float(sphere.center.x), Float(sphere.center.y), Float(sphere.center.z))
        let radius = max(Float(sphere.radius), 0.001)
        let fieldOfView: Float = 35
        let camera = SCNCamera()
        camera.fieldOfView = CGFloat(fieldOfView)
        camera.zNear = Double(radius) * 0.01
        camera.zFar = Double(radius) * 100
        let node = SCNNode()
        node.camera = camera
        let distance = radius / sin(fieldOfView * .pi / 360) * 1.15
        let direction = simd_normalize(simd_float3(0.55, 0.4, 1))
        node.simdPosition = center + direction * distance
        node.simdLook(at: center)
        scene.rootNode.addChildNode(node)
        return GalleryLoadedScene(scene: scene, camera: node, target: sphere.center)
    }
}

/// A scene built on a background thread and handed to the main actor once.
/// SceneKit objects are not Sendable; nothing touches this off-main after
/// the hand-off, which is what makes the unchecked conformance sound.
final class GalleryLoadedScene: @unchecked Sendable {
    let scene: SCNScene
    let camera: SCNNode
    let target: SCNVector3

    init(scene: SCNScene, camera: SCNNode, target: SCNVector3) {
        self.scene = scene
        self.camera = camera
        self.target = target
    }
}

/// "0:07" / "1:02:03" for the tile badge.
enum GalleryDuration {
    static func label(_ seconds: Double) -> String {
        let total = Int(seconds.rounded())
        let hours = total / 3600
        let minutes = (total % 3600) / 60
        let secs = total % 60
        if hours > 0 {
            return String(format: "%d:%02d:%02d", hours, minutes, secs)
        }
        return String(format: "%d:%02d", minutes, secs)
    }
}

/// Small corner badge marking a tile as a video (play glyph + duration) or a
/// 3D model, so non-image tiles read at a glance without opening them.
struct GalleryKindBadge: View {
    let artifact: SessionArtifact
    let duration: Double?

    var body: some View {
        if artifact.isVideo || artifact.isModel {
            HStack(spacing: 3) {
                if artifact.isVideo {
                    Image(systemName: "play.fill")
                        .font(.system(size: 7.5, weight: .bold))
                    if let duration {
                        Text(GalleryDuration.label(duration))
                            .font(.system(size: 9, weight: .semibold).monospacedDigit())
                    }
                } else {
                    Text("3D")
                        .font(.system(size: 9, weight: .bold))
                }
            }
            .foregroundStyle(Color.white)
            .padding(.horizontal, 5)
            .frame(height: 16)
            .background(Capsule().fill(Color.black.opacity(0.55)))
            .padding(5)
            .allowsHitTesting(false)
        }
    }
}

/// Inline AVKit player for a gallery video. Starts playing on open, like
/// Quick Look; pauses and drops the player when the detail goes away (back,
/// another artifact, or the popover closing) so audio never outlives it.
/// Callers key it with `.id(artifact.versionID)` so a replaced file reloads.
struct GalleryVideoPlayer: NSViewRepresentable {
    let url: URL

    func makeNSView(context: Context) -> AVPlayerView {
        let view = AVPlayerView()
        view.controlsStyle = .inline
        view.videoGravity = .resizeAspect
        view.showsFullScreenToggleButton = true
        let player = AVPlayer(url: url)
        view.player = player
        player.play()
        return view
    }

    func updateNSView(_ view: AVPlayerView, context: Context) {}

    static func dismantleNSView(_ view: AVPlayerView, coordinator: ()) {
        view.player?.pause()
        view.player = nil
    }
}

/// Orbitable model viewer: loads the scene off the main thread, then shows
/// it in an SCNView with the standard camera control (drag to orbit, scroll
/// or pinch to zoom). The neutral glyph covers files SceneKit cannot read.
struct GalleryModelViewer: View {
    let url: URL
    /// Receives the live SCNView so Mark up can snapshot the current pose.
    var handle: GallerySceneHandle?

    @State private var loaded: GalleryLoadedScene?
    @State private var failed = false

    var body: some View {
        ZStack {
            if let loaded {
                GallerySceneView(loaded: loaded, handle: handle)
            } else if failed {
                VStack(spacing: 6) {
                    Image(systemName: "cube")
                        .font(.system(size: 26, weight: .light))
                    Text("This model could not be displayed")
                        .font(.system(size: 11, weight: .medium))
                }
                .foregroundStyle(Theme.mutedForeground)
            } else {
                ProgressView()
                    .controlSize(.small)
            }
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .task(id: url) {
            let url = url
            let result = await Task.detached(priority: .userInitiated) {
                SessionArtifactMediaLoader.loadScene(url: url)
            }.value
            guard !Task.isCancelled else { return }
            loaded = result
            failed = result == nil
        }
    }
}

private struct GallerySceneView: NSViewRepresentable {
    let loaded: GalleryLoadedScene
    let handle: GallerySceneHandle?

    func makeNSView(context: Context) -> SCNView {
        let view = GalleryOpaqueSCNView(frame: .zero)
        view.scene = loaded.scene
        view.pointOfView = loaded.camera
        view.allowsCameraControl = true
        view.autoenablesDefaultLighting = true
        view.antialiasingMode = .multisampling4X
        // Opaque, in the window background color: a Mark up snapshot of a
        // clear scene comes out transparent (white once flattened elsewhere),
        // so the backdrop is painted into the scene itself and the image an
        // agent receives matches what the person saw.
        view.applyBackdrop()
        // Orbit around the model's center, not the world origin.
        view.defaultCameraController.target = loaded.target
        handle?.view = view
        return view
    }

    func updateNSView(_ view: SCNView, context: Context) {
        handle?.view = view
    }
}

/// SCNView whose scene background tracks the window background color across
/// light/dark switches (the scene stores a resolved, static color).
final class GalleryOpaqueSCNView: SCNView {
    func applyBackdrop() {
        var color = NSColor.windowBackgroundColor
        effectiveAppearance.performAsCurrentDrawingAppearance {
            color = NSColor(cgColor: NSColor.windowBackgroundColor.cgColor) ?? .windowBackgroundColor
        }
        backgroundColor = color
        scene?.background.contents = color
    }

    override func viewDidChangeEffectiveAppearance() {
        super.viewDidChangeEffectiveAppearance()
        applyBackdrop()
    }
}

/// A weak line to the model viewer's SCNView, owned by the gallery detail,
/// so "Mark up" can capture exactly what the user has orbited to. The model
/// itself is never modified.
@MainActor
final class GallerySceneHandle {
    weak var view: SCNView?

    var isReady: Bool { view?.scene != nil }

    /// The view as currently posed, at its backing pixel size. The scene's
    /// backdrop is already opaque (GalleryOpaqueSCNView); flattening onto the
    /// same color is a guard so no alpha hole can ever reach the agent.
    func snapshot() -> CGImage? {
        guard let view, view.scene != nil,
              let rendered = view.snapshot().cgImage(forProposedRect: nil, context: nil, hints: nil)
        else { return nil }
        let scale = view.window?.backingScaleFactor ?? NSScreen.main?.backingScaleFactor ?? 2
        let width = max(Int((view.bounds.width * scale).rounded()), 1)
        let height = max(Int((view.bounds.height * scale).rounded()), 1)
        var background = NSColor.windowBackgroundColor.cgColor
        view.effectiveAppearance.performAsCurrentDrawingAppearance {
            background = NSColor.windowBackgroundColor.cgColor
        }
        guard let context = CGContext(
            data: nil,
            width: width,
            height: height,
            bitsPerComponent: 8,
            bytesPerRow: 0,
            space: CGColorSpace(name: CGColorSpace.sRGB) ?? CGColorSpaceCreateDeviceRGB(),
            bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
        ) else { return rendered }
        let rect = CGRect(x: 0, y: 0, width: width, height: height)
        context.setFillColor(background)
        context.fill(rect)
        context.interpolationQuality = .high
        context.draw(rendered, in: rect)
        return context.makeImage()
    }
}
