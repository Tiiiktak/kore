import SwiftUI

/// The iOS Sessions list 3-piece Liquid Glass dock (docs/LIQUID_GLASS_DESIGN.md §4.4).
/// Compiles on both platforms; used by the iOS / iPadOS app.
public struct SessionsBottomDock: View {
    @Binding var isAgentFocusActive: Bool
    var isSearchActive: Bool
    var isFilterActive: Bool
    @Namespace private var dockNS
    let onSettings: () -> Void
    let onSearch: () -> Void
    let onFilter: () -> Void

    public init(
        isAgentFocusActive: Binding<Bool>,
        isSearchActive: Bool = false,
        isFilterActive: Bool = false,
        onSettings: @escaping () -> Void,
        onSearch: @escaping () -> Void,
        onFilter: @escaping () -> Void
    ) {
        self._isAgentFocusActive = isAgentFocusActive
        self.isSearchActive = isSearchActive
        self.isFilterActive = isFilterActive
        self.onSettings = onSettings
        self.onSearch = onSearch
        self.onFilter = onFilter
    }

    public var body: some View {
        KoreGlassContainer(spacing: 10) {
            HStack(spacing: 10) {
                Button(action: onSettings) {
                    Image(systemName: "gear")
                        .font(.system(size: 18, weight: .regular))
                        .foregroundStyle(Color.primary)
                        .frame(width: 44, height: 44)
                        .contentShape(Circle())
                }
                .koreGlassSurface(.interactive(), in: .circle)
                .koreGlassID("settings", in: dockNS)
                .accessibilityLabel("Settings")

                Spacer()

                HStack(spacing: 0) {
                    Button(action: onSearch) {
                        Image(systemName: "magnifyingglass")
                            .font(.system(size: 17, weight: .regular))
                            .foregroundStyle(isSearchActive ? Color(koreHex: KorePalette.accent) : Color.primary)
                            .frame(width: 46, height: 44)
                            .contentShape(Rectangle())
                    }
                    .accessibilityLabel("Search Sessions")

                    Button(action: onFilter) {
                        Image(systemName: "line.3.horizontal.decrease")
                            .font(.system(size: 17, weight: .regular))
                            .foregroundStyle(isFilterActive ? Color(koreHex: KorePalette.accent) : Color.primary)
                            .frame(width: 46, height: 44)
                            .contentShape(Rectangle())
                    }
                    .accessibilityLabel("Filter Sessions")
                }
                .koreGlassSurface(.interactive(), in: .capsule)
                .koreGlassID("search-filter", in: dockNS)

                Button {
                    withAnimation(.spring(response: 0.28, dampingFraction: 0.85)) {
                        isAgentFocusActive.toggle()
                    }
                } label: {
                    Image(systemName: "eye.fill")
                        .font(.system(size: 17, weight: .regular))
                        .foregroundStyle(isAgentFocusActive ? Color.white : Color.primary)
                        .frame(width: 44, height: 44)
                        .contentShape(Circle())
                }
                .koreGlassSurface(
                    isAgentFocusActive
                        ? .tinted(Color(koreHex: KorePalette.ctaFill), interactive: true)
                        : .interactive(),
                    in: .circle
                )
                .koreGlassID("eye-toggle", in: dockNS)
                .accessibilityLabel(isAgentFocusActive ? "Show All Tabs" : "Agent Focus Mode")
            }
            .buttonStyle(.plain)
            .padding(.horizontal, 16)
            // Spec §2.1: anchored 12–16pt above the bottom safe area.
            .padding(.bottom, 12)
        }
    }
}

public extension View {
    /// Anchors `SessionsBottomDock` above the bottom safe area through `koreSafeAreaBar`, so the
    /// list scrolls under it (docs §2 row 14).
    func sessionsBottomDock(
        isAgentFocusActive: Binding<Bool>,
        isSearchActive: Bool = false,
        isFilterActive: Bool = false,
        onSettings: @escaping () -> Void,
        onSearch: @escaping () -> Void,
        onFilter: @escaping () -> Void
    ) -> some View {
        koreSafeAreaBar(edge: .bottom) {
            SessionsBottomDock(
                isAgentFocusActive: isAgentFocusActive,
                isSearchActive: isSearchActive,
                isFilterActive: isFilterActive,
                onSettings: onSettings,
                onSearch: onSearch,
                onFilter: onFilter
            )
        }
    }
}
