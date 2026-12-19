import SwiftUI

public extension EnvironmentValues {
    @Entry var koreAppearanceStyle: KoreAppearanceStyle = .glass
    @Entry var koreAdvancedAppearance: KoreAdvancedAppearance = KoreAdvancedAppearance()
    @Entry var koreTheme: KoreTheme = .merinoLight
    @Entry var korePaneDensity: KorePaneDensity = .comfortable
    @Entry var koreToolbarLayout: KoreToolbarLayout = .verticalLeft
    @Entry var koreToolbarBehavior: KoreToolbarBehavior = .always
    @Entry var korePaneHeaderVisibility: KorePaneHeaderVisibility = .always
    @Entry var koreAnimationStyle: KoreAnimationStyle = .snappy
    /// `true` inside any `koreGlassSurface` (glass, material or opaque). Nested surfaces then draw
    /// no backdrop and `koreGlassButton` uses a non-glass style, in every appearance mode.
    @Entry var koreInsideGlassSurface: Bool = false
}
