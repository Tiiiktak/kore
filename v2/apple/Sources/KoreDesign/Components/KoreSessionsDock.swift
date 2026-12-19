import SwiftUI

/// Sketch of the iOS Sessions list 3-piece dock (docs/LIQUID_GLASS_DESIGN.md §4.4).
/// Compiles on both platforms; only the iOS app uses it.
struct SessionsBottomDock: View {
    @Binding var isAgentFocusActive: Bool
    @Namespace private var dockNS
    let onSettings: () -> Void
    let onSearch: () -> Void
    let onFilter: () -> Void

    var body: some View {
        KoreGlassContainer(spacing: 10) {
            HStack(spacing: 10) {
                Button(action: onSettings) {
                    Image(systemName: "gear")
                        .frame(width: 44, height: 44)
                }
                .koreGlassSurface(.interactive(), in: .circle)
                .koreGlassID("settings", in: dockNS)

                Spacer()

                HStack(spacing: 0) {
                    Button(action: onSearch) {
                        Image(systemName: "magnifyingglass").frame(width: 44, height: 44)
                    }
                    Button(action: onFilter) {
                        Image(systemName: "line.3.horizontal.decrease").frame(width: 44, height: 44)
                    }
                }
                .koreGlassSurface(.interactive(), in: .capsule)
                .koreGlassID("search-filter", in: dockNS)

                Button {
                    withAnimation(.spring(response: 0.28, dampingFraction: 0.85)) {
                        isAgentFocusActive.toggle()
                    }
                } label: {
                    Image(systemName: "eye.fill")
                        .foregroundStyle(isAgentFocusActive ? Color.white : Color.primary)
                        .frame(width: 44, height: 44)
                }
                .koreGlassSurface(
                    isAgentFocusActive
                        ? .tinted(Color(koreHex: KorePalette.ctaFill), interactive: true)
                        : .interactive(),
                    in: .circle
                )
                .koreGlassID("eye-toggle", in: dockNS)
            }
            .buttonStyle(.plain)
            .padding(.horizontal, 16)
            // Research: anchored 12–16pt above the bottom safe area.
            .padding(.bottom, 12)
        }
    }
}

extension View {
    /// Anchors `SessionsBottomDock` above the bottom safe area through `koreSafeAreaBar`, so the
    /// list scrolls under it (docs §2 row 14).
    func sessionsBottomDock(
        isAgentFocusActive: Binding<Bool>,
        onSettings: @escaping () -> Void,
        onSearch: @escaping () -> Void,
        onFilter: @escaping () -> Void
    ) -> some View {
        koreSafeAreaBar(edge: .bottom) {
            SessionsBottomDock(
                isAgentFocusActive: isAgentFocusActive,
                onSettings: onSettings,
                onSearch: onSearch,
                onFilter: onFilter
            )
        }
    }
}
