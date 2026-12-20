import SwiftUI

/// Unified Kore geometric brand mark (matches `docs/assets/kore-logo.svg` and `v2/web/public/icon.svg`).
struct KoreLogoMark: View {
    var size: CGFloat = 48

    var body: some View {
        let radius = size * (28.0 / 128.0)
        ZStack {
            RoundedRectangle(cornerRadius: radius, style: .continuous)
                .fill(Color(red: 11.0 / 255.0, green: 12.0 / 255.0, blue: 15.0 / 255.0))
                .overlay(
                    RoundedRectangle(cornerRadius: radius, style: .continuous)
                        .strokeBorder(Color(red: 44.0 / 255.0, green: 45.0 / 255.0, blue: 52.0 / 255.0), lineWidth: max(1, size * 0.018))
                )
            Canvas { context, canvasSize in
                let glyphW = canvasSize.width * 0.625
                let cell = glyphW / 8.0
                let ox = (canvasSize.width - glyphW) / 2.0
                let oy = (canvasSize.height - glyphW) / 2.0
                let fill = Color(red: 215.0 / 255.0, green: 119.0 / 255.0, blue: 87.0 / 255.0)
                let rects: [(CGFloat, CGFloat, CGFloat, CGFloat)] = [
                    (2, 0, 6, 2),
                    (2, 2, 2, 2),
                    (6, 2, 2, 2),
                    (0, 4, 6, 2),
                    (2, 6, 2, 2),
                ]
                for (rx, ry, rw, rh) in rects {
                    let r = CGRect(x: ox + rx * cell, y: oy + ry * cell, width: rw * cell, height: rh * cell)
                    context.fill(Path(r), with: .color(fill))
                }
            }
        }
        .frame(width: size, height: size)
        .accessibilityHidden(true)
    }
}
