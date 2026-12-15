import SwiftUI

/// The Scout app-icon tile (the home-screen icon's artwork, rounded like an
/// app icon) for the connection screens. Decorative only.
struct ScoutIconView: View {
    /// Rendered width in points (the tile is square).
    var size: CGFloat = 72

    var body: some View {
        Image("ScoutTile")
            .resizable()
            .interpolation(.high)
            .scaledToFit()
            .clipShape(RoundedRectangle(cornerRadius: size * 0.225, style: .continuous))
            .frame(width: size, height: size)
            .accessibilityHidden(true)
    }
}
