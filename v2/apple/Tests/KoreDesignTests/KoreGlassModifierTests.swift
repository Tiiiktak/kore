#if os(macOS)
import AppKit
import SwiftUI
import XCTest
@testable import KoreDesign

/// Reports the `koreInsideGlassSurface` value its subtree sees.
private struct InsideGlassProbe: View {
    @Environment(\.koreInsideGlassSurface) private var insideGlass
    let record: (Bool) -> Void

    var body: some View {
        record(insideGlass)
        return Color.clear.frame(width: 10, height: 10)
    }
}

@MainActor
final class KoreGlassModifierTests: XCTestCase {
    /// Renders `view` in an offscreen window and returns every value the probe saw.
    private func render<V: View>(_ view: V) -> [Bool] {
        _ = NSApplication.shared
        let window = NSWindow(
            contentRect: NSRect(x: 0, y: 0, width: 100, height: 100),
            styleMask: [.titled], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        let hosting = NSHostingView(rootView: view)
        hosting.frame = window.contentView!.bounds
        window.contentView!.addSubview(hosting)
        hosting.layoutSubtreeIfNeeded()
        window.displayIfNeeded()
        window.close()
        return seen
    }

    private var seen: [Bool] = []
    private func probe() -> InsideGlassProbe { InsideGlassProbe { [unowned self] in self.seen.append($0) } }

    override func setUp() {
        seen = []
    }

    /// Finding 8: Glass and Classic both mark their subtree, so nesting behaves the same.
    func testSurfaceMarksSubtreeInGlassAndClassic() {
        for style in KoreAppearanceStyle.allCases {
            seen = []
            let values = render(
                probe()
                    .koreGlassSurface(in: Capsule())
                    .environment(\.koreAppearanceStyle, style)
            )
            XCTAssertEqual(values.last, true, "\(style)")
        }
    }

    func testIdentityVariantDoesNotMarkSubtree() {
        let values = render(probe().koreGlassSurface(.identity, in: Capsule()))
        XCTAssertEqual(values.last, false)
    }

    func testUnwrappedContentIsNotInsideGlass() {
        XCTAssertEqual(render(probe()).last, false)
    }

    func testNestedSurfaceKeepsTheFlag() {
        for style in KoreAppearanceStyle.allCases {
            seen = []
            let values = render(
                probe()
                    .koreGlassSurface(in: Capsule())
                    .padding()
                    .koreGlassSurface(in: RoundedRectangle(cornerRadius: 12))
                    .environment(\.koreAppearanceStyle, style)
            )
            XCTAssertEqual(values.last, true, "\(style)")
        }
    }
}
#endif
