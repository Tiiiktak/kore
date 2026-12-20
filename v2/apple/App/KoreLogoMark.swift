import SwiftUI

/// Unified Kore geometric brand mark (matches `docs/assets/kore-logo.svg` and `v2/web/public/icon.svg`).
///
/// Always renders ONLY the crisp terracotta pixel mark on a 100% transparent background
/// (never a black squircle or box behind it) so it floats cleanly over sidebars, toolbars,
/// Liquid Glass surfaces, and light/dark canvases.
struct KoreLogoMark: View {
    var size: CGFloat = 48
    var tint: Color = Color(red: 215.0 / 255.0, green: 119.0 / 255.0, blue: 87.0 / 255.0)

    var body: some View {
        Canvas { context, canvasSize in
            let glyphW = min(canvasSize.width, canvasSize.height) * 0.86
            let cell = glyphW / 8.0
            let ox = (canvasSize.width - glyphW) / 2.0
            let oy = (canvasSize.height - glyphW) / 2.0
            let rects: [(CGFloat, CGFloat, CGFloat, CGFloat)] = [
                (2, 0, 6, 2),
                (2, 2, 2, 2),
                (6, 2, 2, 2),
                (0, 4, 6, 2),
                (2, 6, 2, 2),
            ]
            for (rx, ry, rw, rh) in rects {
                let r = CGRect(x: ox + rx * cell, y: oy + ry * cell, width: rw * cell, height: rh * cell)
                context.fill(Path(r), with: .color(tint))
            }
        }
        .frame(width: size, height: size)
        .background(Color.clear)
        .accessibilityHidden(true)
    }
}
