import SwiftUI

public extension EnvironmentValues {
    @Entry var koreAppearanceStyle: KoreAppearanceStyle = .glass
    @Entry var koreTheme: KoreTheme = .merinoLight
    @Entry var korePaneDensity: KorePaneDensity = .comfortable
    @Entry var koreToolbarLayout: KoreToolbarLayout = .verticalLeft
    @Entry var koreToolbarBehavior: KoreToolbarBehavior = .always
    @Entry var korePaneHeaderVisibility: KorePaneHeaderVisibility = .always
    @Entry var koreAnimationStyle: KoreAnimationStyle = .snappy
    /// Set to `true` inside an existing glass surface to forbid nested glass-over-glass.
    @Entry var koreInsideGlassSurface: Bool = false
}
