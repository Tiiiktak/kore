# Kore Apple Design System Specification (`KoreDesign`)

**Target**: 1:1 visual and behavioral parity with **Rex** across **macOS** and **iOS / iPadOS** using **only Apple's public Liquid Glass APIs**, with a Classic fallback on macOS 15 and when the user selects Classic mode.

**Evidence conventions**:
- SDK claims cite files relative to the SDK root. `<macOS SDK>` is the output of `xcrun --sdk macosx --show-sdk-path`; `<iOS SDK>` is the output of `xcrun --sdk iphoneos --show-sdk-path`.
- Rex claims cite the Rex research files kept outside this repo: `specs/rex-mac-ui-spec.md`, `specs/rex-ios-ui-spec.md`, `specs/rex-mac-src/ui-strings.txt` (strings from the Rex macOS binary) and `specs/rex-mac-src/mac-ui-audit.json`, plus `Rex.app/Contents/Info.plist`.
- **(unverified)** marks a Rex value or behavior that those research files do not support. Treat it as a Kore proposal until it is measured against Rex.
- Repo paths are relative to the repo root (for example `v2/apple/Package.swift`).

**Deployment & SDK Baseline**:
- **Target Minimum OS**: `macOS 15.0` and `iOS 26.0`. Rex's `Info.plist` has `LSMinimumSystemVersion = 15.0` (built with `DTSDKName = macosx27.0`). The iOS 26.0 floor comes from App Store metadata quoted in `specs/rex-ios-ui-spec.md`; no Rex iOS binary was inspected. Kore already matches: `v2/apple/KoreApp.xcodeproj/project.pbxproj` sets `MACOSX_DEPLOYMENT_TARGET = 15.0` and `IPHONEOS_DEPLOYMENT_TARGET = 26.0`, and `v2/apple/Package.swift` (`swift-tools-version: 6.2`) declares `platforms: [.macOS(.v15), .iOS(.v26)]`.
- **Verified SDKs**: `MacOSX27.3.sdk`, `iPhoneOS27.3.sdk`, `iPhoneSimulator27.3.sdk` (Xcode 27.3, Swift 6.4.4).
- **Official-API-Only Policy**: Rex's macOS binary strings (`specs/rex-mac-src/ui-strings.txt`) contain custom specular rim classes (`CASDFElementLayer`, `CASDFKeyFillHighlightEffect`, `GlintPass`). Whether these wrap private Core Animation API is our inference. **Kore must not use any private Core Animation or SPI symbols.** Edge highlights come only from Apple's `NSGlassEffectView`, `UIGlassEffect` and SwiftUI `.glassEffect(_:in:)`, plus ordinary SwiftUI `strokeBorder` / `CALayer` borders where needed (for example the active pane focus border).

---

## 1. Official Apple Liquid Glass API Inventory & OS Availability

Every signature and availability attribute below was checked against `MacOSX27.3.sdk` and `iPhoneOS27.3.sdk`, and the key ones were confirmed by compiling probes for `arm64-apple-macos15.0` and `arm64-apple-ios26.0-simulator`.

**When glass arrives**: every Liquid Glass API in this document is introduced in **macOS 26.0** and **iOS 26.0**. A few refinements arrive later: `GlassButtonStyle.init(_:)` and `tabViewBottomAccessory(isEnabled:content:)` in 26.1; `GeometryProxy.concentricCornerRadii`, `NSGlassEffectView.effectIsInteractive`, `ToolbarMinimizationBehavior` and `BorderedTextFieldStyle` in 27.0. macOS 15 has none of them.

### 1.1 SDK Source Legend
- **SUICore-mac / SUICore-iOS**: `<SDK>/System/Library/Frameworks/SwiftUICore.framework/Modules/SwiftUICore.swiftmodule/arm64e-apple-{macos,ios}.swiftinterface` *(re-exported by `SwiftUI`)*
- **SUI-mac / SUI-iOS**: `<SDK>/System/Library/Frameworks/SwiftUI.framework/Modules/SwiftUI.swiftmodule/arm64e-apple-{macos,ios}.swiftinterface`
- **AK-Glass**: `<macOS SDK>/System/Library/Frameworks/AppKit.framework/Headers/NSGlassEffectView.h` *(declares both `NSGlassEffectView` and `NSGlassEffectContainerView`; there is no separate `NSGlassEffectContainerView.h`)*
- **AK-BgExt**: `AppKit.framework/Headers/NSBackgroundExtensionView.h`
- **AK-VEV**: `AppKit.framework/Headers/NSVisualEffectView.h`
- **AK-Toolbar**: `AppKit.framework/Headers/NSToolbarItem.h`
- **AK-Button**: `AppKit.framework/Headers/NSButton.h`
- **AK-AX**: `AppKit.framework/Headers/NSAccessibility.h` *(declares the `NSWorkspace` accessibility-display properties and `NSWorkspaceAccessibilityDisplayOptionsDidChangeNotification`)*
- **UK-Glass**: `<iOS SDK>/System/Library/Frameworks/UIKit.framework/Headers/UIGlassEffect.h`
- **UK-BgExt**: `UIKit.framework/Headers/UIBackgroundExtensionView.h`
- **UK-Button**: `UIKit.framework/Headers/UIButtonConfiguration.h`
- **UK-BarItem**: `UIKit.framework/Headers/UIBarButtonItem.h`
- **UK-AX**: `UIKit.framework/Headers/UIAccessibility.h`
- **PD**: `xcrun -f swift`'s toolchain `usr/lib/swift/pm/ManifestAPI/PackageDescription.swiftmodule/arm64-apple-macos.swiftinterface`

### 1.2 Availability Matrix & `if #available` Gating

Because Kore targets **macOS 15.0** and **iOS 26.0**:
- On **iOS**, all `26.0` APIs are unconditionally available; only `26.1+` and `27.0+` APIs require `if #available(iOS 26.1, *)` / `if #available(iOS 27.0, *)`.
- On **macOS**, every `26.0+` API requires `if #available(macOS 26.0, *)` with a **macOS 15 Classic fallback**; `26.1+` and `27.0+` APIs require tighter guards.
- APIs marked `unavailable` on macOS cannot be gated with `#available`; they need `#if os(iOS)`.

| API / Symbol | macOS Avail. | iOS Avail. | Guard Required? | SDK Citation | macOS 15 / Classic Fallback |
|---|---|---|---|---|---|
| `Glass` (`.regular`, `.clear`, `.identity`, `.tint(_:)`, `.interactive(_:)`) | 26.0 | 26.0 | macOS: `26.0` | `SUICore-mac`, `SUICore-iOS` | `Material` (`.ultraThinMaterial`, `.thinMaterial`, `.regularMaterial`) + optional theme tint overlay |
| `View.glassEffect(_:in:)` & `DefaultGlassEffectShape` | 26.0 | 26.0 | macOS: `26.0` | `SUICore-mac`, `SUICore-iOS` | `.background(material, in: shape)` + `0.5pt` hairline `.overlay(shape.strokeBorder(...))` |
| `GlassEffectContainer(spacing:content:)` | 26.0 | 26.0 | macOS: `26.0` | `SUICore-mac`, `SUICore-iOS` | Direct passthrough layout (`content()`) |
| `View.glassEffectID(_:in:)` | 26.0 | 26.0 | macOS: `26.0` | `SUICore-mac`, `SUICore-iOS` | `.matchedGeometryEffect(id:in:)` (macOS 11+) |
| `View.glassEffectUnion(id:namespace:)` | 26.0 | 26.0 | macOS: `26.0` | `SUICore-mac`, `SUICore-iOS` | Shared pill container background (`HStack` + single `.background(.thinMaterial, in: .capsule)`) |
| `View.glassEffectTransition(_:)` & `GlassEffectTransition` (`.matchedGeometry`, `.materialize`, `.identity`) | 26.0 | 26.0 | macOS: `26.0` | `SUICore-mac`, `SUICore-iOS` | `.transition(.opacity.combined(with: .scale(scale: 0.96)))` (or `.identity` when Reduce Motion) |
| `PrimitiveButtonStyle.glass` & `.glass(_:)` | 26.0 | 26.0 | macOS: `26.0` | `SUI-mac`, `SUI-iOS` | `.buttonStyle(.bordered)` / `.borderedProminent` (see `koreGlassButton` in §4.2) |
| `GlassButtonStyle.init(_ glass:)` | **26.1** | **26.1** | **Both: `26.1`** | `SUI-mac`, `SUI-iOS` | Prefer `.buttonStyle(.glass(glass))` static factory (available `26.0`) |
| `PrimitiveButtonStyle.glassProminent` / `GlassProminentButtonStyle` | 26.0 | 26.0 | macOS: `26.0` | `SUI-mac`, `SUI-iOS` | `.buttonStyle(.borderedProminent)` with `.buttonBorderShape(.capsule)` (macOS 14+) |
| `ToolbarSpacer(_:placement:)` & `SpacerSizing` (`.flexible`, `.fixed`) | 26.0 | 26.0 | macOS: `26.0` | `SUI-mac`, `SUI-iOS` | Omit, or use `NSToolbarItem.Identifier.flexibleSpace` in AppKit toolbars |
| `ToolbarContent.sharedBackgroundVisibility(_:)` (also on `CustomizableToolbarContent`) | 26.0 | 26.0 | macOS: `26.0` | `SUI-mac`, `SUI-iOS` | No-op (macOS 15 toolbars do not group items in shared glass capsules) |
| `View.backgroundExtensionEffect()` / `(isEnabled:)` | 26.0 | 26.0 | macOS: `26.0` | `SUI-mac`, `SUI-iOS` | Standard `.ignoresSafeArea()` under translucent sidebar `NSVisualEffectView` |
| `View.safeAreaBar(edge:alignment:spacing:content:)` | 26.0 | 26.0 | macOS: `26.0` | `SUI-mac`, `SUI-iOS` | `.safeAreaInset(edge:alignment:spacing:content:)` (macOS 12+) with `.bar` / `.thinMaterial` |
| `View.scrollEdgeEffectStyle(_:for:)` & `.scrollEdgeEffectHidden(_:for:)` (`ScrollEdgeEffectStyle`: `.automatic`, `.hard`, `.soft`) | 26.0 | 26.0 | macOS: `26.0` | `SUI-mac`, `SUI-iOS` | Linear gradient fade mask (`.mask` / top edge overlay), similar to Rex's `SettingsSoftTopScrollEdge` class (ui-strings.txt) |
| `View.tabViewBottomAccessory(content:)` | **Unavailable** | 26.0 | `#if os(iOS)` | `SUI-iOS` (`SUI-mac` marks it `@available(macOS, unavailable)`) | N/A (iOS only); the `isEnabled:` overload requires **`iOS 26.1`** |
| `View.tabBarMinimizeBehavior(_:)` & `TabBarMinimizeBehavior` | 26.0 (`.automatic` only) | 26.0 | macOS: `26.0`; `#if os(iOS)` for `.onScrollDown` / `.onScrollUp` / `.never` | `SUI-mac`, `SUI-iOS` | N/A (`.onScrollDown`, `.onScrollUp`, `.never` are `@available(macOS, unavailable)`) |
| `ConcentricRectangle`, `Edge.Corner.Style` (`.concentric`, `.concentric(minimum:)`, `.fixed(_:)`), `Shape.rect(corners:isUniform:)` | 26.0 | 26.0 | macOS: `26.0` | `SUICore-mac`, `SUICore-iOS` | `RoundedRectangle(cornerRadius: outer - padding, style: .continuous)` or `ContainerRelativeShape` (macOS 11+) |
| `View.containerShape(_ shape: some RoundedRectangularShape)` & `View.containerCornerOffset(_:sizeToFit:)` | 26.0 | 26.0 | macOS: `26.0` | `SUICore-mac`, `SUICore-iOS` | Legacy `View.containerShape<T: InsettableShape>(_ shape: T)` (macOS 12+) |
| `GeometryProxy.concentricCornerRadii` / `(in:)` | **27.0** | **27.0** | **Both: `27.0`** (`@available(anyAppleOS 27.0, *)`) | `SUICore-mac`, `SUICore-iOS` | Compute `max(minRadius, outerRadius - inset)` directly from design tokens |
| `ToolbarMinimizationBehavior` / `View.toolbarMinimizationBehavior(_:for:)` | **27.0** (`.automatic` only) | **27.0** | **Both: `27.0`** (`@available(anyAppleOS 27.0, *)`); `.onScrollDown` / `.onScrollUp` / `.never` are `@available(macOS, unavailable)` | `SUI-mac`, `SUI-iOS` | Standard `26.0` toolbar modifiers |
| `ToolbarOverflowMenu` | **Unavailable** | **27.0** | `#if os(iOS)` + `if #available(iOS 27.0, *)` | `SUI-iOS` (`SUI-mac` marks it `@available(macOS, unavailable)`) | N/A |
| `BorderedTextFieldStyle` (`.bordered`) | **27.0** | **27.0** | **Both: `27.0`** (`@available(anyAppleOS 27.0, *)`) | `SUI-mac`, `SUI-iOS` | `RoundedBorderTextFieldStyle`. It is marked `deprecated: 100000.0` ("Use BorderedTextFieldStyle with `textInputBorderShape(.roundedRectangle)`"), which is a future deprecation and produces no warning on any current OS. |
| `NSGlassEffectView` (`.style`, `.cornerRadius`, `.tintColor`, `.contentView`) | 26.0 | — | macOS: `26.0` | `AK-Glass` | `NSVisualEffectView` (`.sidebar`, `.headerView`, `.popover`, `.hudWindow`, `.menu`) + `layer.cornerRadius` |
| `NSGlassEffectView.effectIsInteractive` | **27.0** | — | **macOS: `27.0`** | `AK-Glass` | On macOS 26.x, keep interactive controls in SwiftUI (`Glass.interactive()` via `NSHostingView`) or use subtle AppKit highlight layers |
| `NSGlassEffectContainerView` (`.contentView`, `.spacing`) | 26.0 | — | macOS: `26.0` | `AK-Glass` | Plain container `NSView` (no glass pass merging on macOS 15) |
| `NSBackgroundExtensionView` (`.contentView`, `.automaticallyPlacesContentView`) | 26.0 | — | macOS: `26.0` | `AK-BgExt` | Full-bleed background `NSView` under `NSVisualEffectView` |
| `NSToolbarItem.style` (`.plain`/`.prominent`), `.backgroundTintColor`, `.badge` | 26.0 | — (`style` and `backgroundTintColor` are also `ios(26.0)` for Mac Catalyst toolbars) | macOS: `26.0` | `AK-Toolbar` | Standard `NSToolbarItem` with custom view / accent color |
| `NSButton.tintProminence`, `NSButton.borderShape` | 26.0 | — | macOS: `26.0` | `AK-Button` | Standard `NSButton.bezelStyle` + `bezelColor` |
| `UIGlassEffect` (`.init(style:)`, `.isInteractive`, `.tintColor`) & `UIGlassContainerEffect` (`.spacing`) | — | 26.0 | None on iOS 26+ | `UK-Glass` | N/A (iOS floor is 26.0) |
| `UIBackgroundExtensionView` | — | 26.0 | None on iOS 26+ | `UK-BgExt` | N/A |
| `UIButton.Configuration` (`.glass()`, `.prominentGlass()`, `.clearGlass()`, `.prominentClearGlass()`) | — | 26.0 | None on iOS 26+ | `UK-Button` | N/A |
| `UIBarButtonItem` (`.style = .prominent`, `.fixedSpace()`, `.hidesSharedBackground`, `.sharesBackground`) | — | 26.0 | None on iOS 26+ | `UK-BarItem` | N/A (`visibilityPriority` and `isPaddingRemoved` are iOS 27.0; `axisBehavior` is iOS 27.1) |
| SwiftPM `SupportedPlatform.MacOSVersion.v15` / `IOSVersion.v26` | — | — | Needs `swift-tools-version: 6.0` (`.v15`) / `6.2` (`.v26`) | `PD` | This repo uses `swift-tools-version: 6.2`, so `.macOS(.v15)` / `.iOS(.v26)` work as written |

### 1.3 Verbatim Verified Signatures (Key APIs)

The 27.3 SDK spells result-builder parameters `@SwiftUICore.ContentBuilder`, which `SUICore-mac` declares as `public typealias ContentBuilder = SwiftUICore::ViewBuilder`. Call sites are unchanged.

#### SwiftUICore (`SUICore-mac`, `SUICore-iOS`)
```swift
@available(iOS 26.0, macOS 26.0, tvOS 26.0, watchOS 26.0, *)
@available(visionOS, unavailable)
public struct Glass : Equatable, Sendable {
    public static var regular: Glass { get }
    public static var clear: Glass { get }
    public static var identity: Glass { get }
    public func tint(_ color: Color?) -> Glass
    public func interactive(_ isEnabled: Bool = true) -> Glass
}

extension View {
    @available(iOS 26.0, macOS 26.0, tvOS 26.0, watchOS 26.0, *)
    @available(visionOS, unavailable)
    nonisolated public func glassEffect(
        _ glass: Glass = .regular,
        in shape: some Shape = DefaultGlassEffectShape()
    ) -> some View

    @available(iOS 26.0, macOS 26.0, tvOS 26.0, watchOS 26.0, *)
    @available(visionOS, unavailable)
    nonisolated public func glassEffectID(
        _ id: (some (Hashable & Sendable))?,
        in namespace: Namespace.ID
    ) -> some View

    @available(iOS 26.0, macOS 26.0, tvOS 26.0, watchOS 26.0, *)
    @available(visionOS, unavailable)
    @MainActor @preconcurrency
    public func glassEffectUnion(
        id: (some (Hashable & Sendable))?,
        namespace: Namespace.ID
    ) -> some View

    @available(iOS 26.0, macOS 26.0, tvOS 26.0, watchOS 26.0, *)
    @available(visionOS, unavailable)
    @MainActor @preconcurrency
    public func glassEffectTransition(_ transition: GlassEffectTransition) -> some View
}

@available(iOS 26.0, macOS 26.0, tvOS 26.0, watchOS 26.0, *)
@available(visionOS, unavailable)
@MainActor @preconcurrency
public struct GlassEffectContainer<Content: View> : View {
    public init(spacing: CGFloat? = nil, @ContentBuilder content: () -> Content)
}

@available(iOS 26.0, macOS 26.0, tvOS 26.0, watchOS 26.0, visionOS 26.0, *)
public struct ConcentricRectangle : Shape, Animatable {
    public init()
    public init(corners: Edge.Corner.Style, isUniform: Bool = false)
    // The four-corner initializer has no `isUniform` parameter.
    public init(
        topLeadingCorner: Edge.Corner.Style = .concentric,
        topTrailingCorner: Edge.Corner.Style = .concentric,
        bottomLeadingCorner: Edge.Corner.Style = .concentric,
        bottomTrailingCorner: Edge.Corner.Style = .concentric
    )
    // Plus uniformTopCorners/uniformBottomCorners/uniformLeadingCorners/uniformTrailingCorners variants.
}

extension Edge.Corner {
    @available(iOS 26.0, macOS 26.0, tvOS 26.0, watchOS 26.0, visionOS 26.0, *)
    public struct Style : Sendable, Hashable, Animatable {   // also ExpressibleByFloatLiteral / IntegerLiteral
        public static func fixed(_ radius: CGFloat) -> Edge.Corner.Style
        public static var concentric: Edge.Corner.Style { get }
        public static func concentric(minimum: Edge.Corner.Style? = nil) -> Edge.Corner.Style
    }
}
```

#### SwiftUI (`SUI-mac`, `SUI-iOS`)
```swift
@available(iOS 26.0, macOS 26.0, tvOS 26.0, watchOS 26.0, *)
@available(visionOS, unavailable)
extension PrimitiveButtonStyle where Self == GlassButtonStyle {
    public static var glass: GlassButtonStyle { get }
    public static func glass(_ glass: Glass) -> Self
}

@available(iOS 26.0, macOS 26.0, tvOS 26.0, watchOS 26.0, *)
@available(visionOS, unavailable)
public struct GlassButtonStyle : PrimitiveButtonStyle {
    public init()
    @available(iOS 26.1, macOS 26.1, tvOS 26.1, watchOS 26.1, *)
    public init(_ glass: Glass)
}

@available(iOS 26.0, macOS 26.0, tvOS 26.0, watchOS 26.0, *)
@available(visionOS, unavailable)
extension PrimitiveButtonStyle where Self == GlassProminentButtonStyle {
    public static var glassProminent: GlassProminentButtonStyle { get }
}

@available(iOS 26.0, macOS 26.0, *)
@available(tvOS, unavailable) @available(watchOS, unavailable) @available(visionOS, unavailable)
nonisolated public struct ToolbarSpacer : ToolbarContent, CustomizableToolbarContent {
    nonisolated public init(_ sizing: SpacerSizing = .flexible, placement: ToolbarItemPlacement = .automatic)
}

@available(iOS 26.0, macOS 26.0, *)
@available(tvOS, unavailable) @available(watchOS, unavailable) @available(visionOS, unavailable)
extension ToolbarContent {
    nonisolated public func sharedBackgroundVisibility(_ visibility: Visibility) -> some ToolbarContent
}
// Same availability: extension CustomizableToolbarContent { func sharedBackgroundVisibility(_:) -> some CustomizableToolbarContent }

extension View {
    @available(iOS 26.0, macOS 26.0, tvOS 26.0, watchOS 26.0, visionOS 26.0, *)
    @MainActor @preconcurrency public func backgroundExtensionEffect() -> some View
    @available(iOS 26.0, macOS 26.0, tvOS 26.0, watchOS 26.0, visionOS 26.0, *)
    @MainActor @preconcurrency public func backgroundExtensionEffect(isEnabled: Bool) -> some View
    @available(iOS 26.0, macOS 26.0, tvOS 26.0, watchOS 26.0, visionOS 26.0, *)
    nonisolated public func safeAreaBar(edge: VerticalEdge, alignment: HorizontalAlignment = .center, spacing: CGFloat? = nil, @ContentBuilder content: () -> some View) -> some View
    @available(iOS 26.0, macOS 26.0, tvOS 26.0, watchOS 26.0, visionOS 26.0, *)
    nonisolated public func safeAreaBar(edge: HorizontalEdge, alignment: VerticalAlignment = .center, spacing: CGFloat? = nil, @ContentBuilder content: () -> some View) -> some View
}

extension View {
    @available(iOS 26.0, macOS 26.0, tvOS 26.0, watchOS 26.0, *)
    @available(visionOS, unavailable)
    nonisolated public func scrollEdgeEffectStyle(_ style: ScrollEdgeEffectStyle?, for edges: Edge.Set) -> some View
    @available(iOS 26.0, macOS 26.0, tvOS 26.0, watchOS 26.0, *)
    @available(visionOS, unavailable)
    nonisolated public func scrollEdgeEffectHidden(_ hidden: Bool = true, for edges: Edge.Set = .all) -> some View
}

extension View {
    @available(iOS 26.0, *)
    @available(macOS, unavailable) @available(tvOS, unavailable) @available(watchOS, unavailable) @available(visionOS, unavailable)
    nonisolated public func tabViewBottomAccessory<Content: View>(@ContentBuilder content: () -> Content) -> some View
    @available(iOS 26.1, *)
    @available(macOS, unavailable) @available(tvOS, unavailable) @available(watchOS, unavailable) @available(visionOS, unavailable)
    nonisolated public func tabViewBottomAccessory<Content: View>(isEnabled: Bool, @ContentBuilder content: () -> Content) -> some View
}
```

#### AppKit (`AK-Glass`) & UIKit (`UK-Glass`)
- **`NSGlassEffectView`** (`macos(26.0)`): `contentView: NSView?`, `cornerRadius: CGFloat`, `tintColor: NSColor?`, `style: NSGlassEffectView.Style` (`.regular` | `.clear`), `effectIsInteractive: Bool` (**`macos(27.0)`**, default `NO`). *Header: "`NSGlassEffectView` only guarantees the `contentView` will be placed inside the glass effect; arbitrary subviews aren't guaranteed specific behavior with regard to z-order." Never add arbitrary direct subviews.*
- **`NSGlassEffectContainerView`** (`macos(26.0)`): `contentView: NSView?`, `spacing: CGFloat`. The header says the default `0` "is sufficient for batch processing eligible glass effect views, while avoiding distortion and merging effects for other views in close proximity"; a larger `spacing` merges eligible descendants within that proximity.
- **`UIGlassEffect`** (`ios(26.0)`, unavailable on visionOS/watchOS): `init(style:)` (`.regular` | `.clear`), `isInteractive: Bool`, `tintColor: UIColor?`. Assign it to `UIVisualEffectView.effect`.
- **`UIGlassContainerEffect`** (`ios(26.0)`): `spacing: CGFloat`. Assign it to an outer `UIVisualEffectView` whose `contentView` contains inner `UIVisualEffectView(effect: UIGlassEffect)` children.

---

## 2. 1:1 Rex Surface Component Map (macOS & iOS/iPadOS)

Every Rex surface documented in `specs/rex-mac-ui-spec.md` and `specs/rex-ios-ui-spec.md` maps to an official Apple component below. The Apple components are Kore's design choice; only the Rex names, measurements and behaviors are evidence claims.

| Rex Surface | Official Liquid Glass Component (macOS 26+ / iOS 26+) | Shape & Corner Radius | Tint & Interactive Variant | Classic Fallback (macOS 15 or Classic Style) |
|---|---|---|---|---|
| **1. Window Chrome & Toolbar** *(macOS borderless `WorkspaceWindow`, traffic lights, `[◧] [◉] [⌘] [+]` cluster, optional Back/Forward)* | `NSWindow` (`.fullSizeContentView`, `titlebarAppearsTransparent = true`). Toolbar controls wrapped in `GlassEffectContainer(spacing: 8)` (`SUICore-mac`) with `.glassEffectID(_:in:)` for morphing when Eye/Back-Forward/Sidebar buttons appear or shift. Native toolbar windows (e.g., Settings/Diagnostics) use `ToolbarSpacer(.fixed/.flexible)` + `.sharedBackgroundVisibility(.automatic / .hidden)` (`SUI-mac`). | Circular buttons `28–30pt` (`.circle`) or grouped capsule (`height: 28pt`, `.capsule`) via `glassEffectUnion(id:namespace:)` for paired Back/Forward. (unverified: sizes) | `.regular.interactive()` for neutral buttons; Eye button switches to `.regular.tint(theme.accent).interactive()` when Activity mode is active (unverified on macOS; only the iOS Eye is seen turning blue). | `NSVisualEffectView` (`.headerView` / `.titlebar`, `blendingMode = .withinWindow`, `state = .followsWindowActiveState`) + flat rounded hover fill (`6pt`, unverified) and `0.5pt` hairline border. |
| **2. Sidebar** *(macOS resizable left/right sidebar, width range unverified; iPadOS 270–300pt sidebar)* | **macOS**: Outer `NSGlassEffectView` (`style = .regular`, `AK-Glass`) or SwiftUI `NavigationSplitView` sidebar column with `.backgroundExtensionEffect()` (`SUI-mac`) on the terminal detail canvas where sidebar overlaps. Scrollable tree uses `.scrollEdgeEffectStyle(.soft, for: [.top, .bottom])` (`SUI-mac`) under the top control cluster and `SidebarFooterView`. **Active tab row**: non-glass tinted pill (`ConcentricRectangle(corners: .concentric(minimum: 10))`) so it never creates glass-over-glass. **Footer bar**: `.safeAreaBar(edge: .bottom)` (`SUI-mac`). **iPadOS**: System sidebar material + bottom floating 3-piece `GlassEffectContainer`. | Outer sidebar card in floating style: `ConcentricRectangle(corners: .concentric(minimum: 14))`. Selected tab row: `RoundedRectangle(cornerRadius: 10–12, style: .continuous)` (macOS, unverified) / `12–14pt` (iPad). | Sidebar glass tinted subtly with `theme.sidebarTint` (0–15% opacity blend in Glass mode, unverified); non-interactive container (`effectIsInteractive = false`). Footer buttons sit inside the sidebar glass, so they use `.koreGlassButton()`, which picks `.borderless` inside a Kore surface (no glass over glass, §5.2). | `NSVisualEffectView` (`material = .sidebar`, `blendingMode = .behindWindow`); top/bottom scroll fades use linear gradient masks; active row uses `theme.rowSelected` fill (`#DCDCE2` light / `#2C2C2E` dark, measured on the iPad sidebar; applying it to the macOS Classic sidebar is unverified). |
| **3. Horizontal Tab Strip** *(macOS `HorizontalTabBarView` top/bottom edge, up to 5 pane icons, overflow mask, session picker)* | Anchored via `.safeAreaBar(edge: .top / .bottom)` (`SUI-mac`). Individual tab capsules and Session Picker live inside a single `GlassEffectContainer(spacing: 6)` with `.glassEffectID(tab.id, in: ns)` so reordering/closing tabs morphs smoothly. Overflow uses `.scrollEdgeEffectStyle(.soft, for: [.leading, .trailing])` (`SUI-mac`). | Active tab: `.capsule` (`height: 28pt` Compact / `32pt` Comfortable, unverified); Session picker: `.capsule`. | Active tab: `.regular.tint(theme.tabActiveTint).interactive()`; inactive tabs: **no glass** (`Glass.identity`, plain hover pill) to avoid visual clutter and GPU cost; `+` button: `.regular.interactive()` in `.circle`. | `NSVisualEffectView` (`.headerView`) strip + `0.5pt` bottom/top hairline divider + solid `theme.tabActiveFill` capsule for active tab. |
| **4. Pane Cards, Pane Headers & 5 Hover Buttons** *(Split Right, Split Down, Float, Zoom, Close)* | **Multi-pane container**: Single AppKit `NSGlassEffectContainerView` (`AK-Glass`) wrapping the split tree, modeled on Rex's `SuperSplitGlassEffectContainerView` (ui-strings.txt; how Rex configures it is unverified). Default `spacing = 0` for tiled panes (batches all pane glass passes without warping split gutters); use a small positive `spacing` (Kore choice, e.g. `6pt`) only inside a pane's floating header chrome or tightly grouped control strip. **Pane backdrop**: Glass Pane Material (Rex: `PaneGlassMaterial`) is the Glass option of Interface Style, not a separate setting (`specs/rex-mac-ui-spec.md`, Interface tab); Kore derives it as `KoreResolvedAppearance.paneMaterial`. `KorePaneGlassHostView` attaches `NSGlassEffectView` only when `wantsGlassBackdrop` is on (`style = .clear` or `.regular` per the Advanced Appearance transparency slider, `glassTintColor = theme.paneBackground` at `KoreAdvancedAppearance.paneTintOpacity`), and then makes the terminal layer non-opaque with a clear background so the glass shows. Wrap the split tree in `KorePaneGlassContainerView` (`NSGlassEffectContainerView`, `spacing = 0`). **Always header**: integrated top strip inside pane (`Glass.identity` when pane itself is glass). **On Hover / Hidden+Reveal header**: floating `GlassEffectContainer(spacing: 4)` capsule (`NativePaneFloatingHeaderContainer`) overlaying top of pane with leading title pill + trailing 5-button action capsule (`glassEffectUnion(id: "pane-actions", namespace: ns)`). | Pane card: `containerShape(.rect(cornerRadius: density.paneRadius, style: .continuous))` (`14pt` Comfortable / `8pt` Compact on macOS, unverified: research only says "generous rounding" vs "tighter radii"; `18–20pt` iPad fullscreen, `16pt` iPad windowed). Nested floating header & badges use `ConcentricRectangle(corners: .concentric(minimum: 8))` (`SUICore-mac`). Hover action buttons: `24×24pt` inside `.capsule` (unverified). | Pane backdrop: non-interactive (`effectIsInteractive = false`), optional `Fill with Program Colors` tint blend (`tintColor`). Floating hover header capsule: `.regular.interactive()` (`.clear` when pane background is dark & high-contrast). | Regular Pane Material: opaque or alpha-blended host `CALayer` fill (`theme.paneBackground`, `KorePaneGlassHostView.fillColor`) with `cornerRadius` + `0.5pt` hairline border, matching Rex's `SurfaceFillLayer` + `SurfaceStrokeLayer`. No `NSVisualEffectView` behind panes. `On Hover` header chrome uses `NSVisualEffectView` (`.hudWindow`, `cornerRadius = 12pt`) + drop shadow. |
| **5. Split Dividers & Active Pane Focus Border** | **Never glass.** Crisp interactive AppKit divider (`SuperSplitDividerNSView` pattern, `1pt` visible hairline centered inside a `6pt` or `4pt` gutter hit target (unverified), `NSCursor.resizeLeftRight` / `.resizeUpDown`). **Active Pane Border**: standard SwiftUI `.overlay(ConcentricRectangle(...).strokeBorder(accent, lineWidth: 1.5))` or `CALayer` border, never a private `CASDF*` rim. | Gutter width: `6pt` (Comfortable) / `4pt` (Compact) (unverified on macOS; iPad gutter is 6pt). Focus border matches pane card corner radius exactly. | Divider uses `theme.divider` (subtle blended line); focus border uses `theme.activePaneBorder` (configurable color & opacity; animated pulse honors Reduce Motion). | Identical on Classic & macOS 15. |
| **6. Floating Panes & Floating Taskbar** *(elevated z-order panes + 4-corner minimized capsules)* | **Floating Pane**: Dedicated `NSGlassEffectView` (`style = .regular`, `tintColor = theme.floatingTint`) inside an elevated layer (`FloatingWindowsContainerView`) with standard AppKit shadow (`NSShadow` / `CALayer.shadowOpacity`) and 8-edge resize tracking. **Floating Taskbar**: Corner `GlassEffectContainer(spacing: 8)` holding minimized pane capsules with `.glassEffectID(pane.id, in: floatNS)` and `.glassEffectTransition(.matchedGeometry)` (`SUICore-mac`) for minimize/restore morphs. | Floating pane: `RoundedRectangle(cornerRadius: 16, style: .continuous)` + `.containerShape(...)`. Minimized taskbar capsules: `.capsule` (`height: 30pt`). (unverified: both sizes) | Floating pane backdrop: `.regular`, non-interactive; taskbar capsules: `.regular.interactive()` with unread/attention tint if blocked. | `NSVisualEffectView` (`.hudWindow` / `.popover`) + `1pt` rim stroke + drop shadow; `.matchedGeometryEffect` on macOS 15. |
| **7. Zoom Pane Chrome** *(maximized pane across workspace + pinch-to-zoom)* | Reuses the exact `PaneCard` container expanded to full workspace bounds; zoom button in header transitions via `.glassEffectID("zoom", in: ns)` / spring animation (`Snappy` / `Natural` / `Off` under Reduce Motion). Displays subtle zoom-active pill inside header actions (`buttonStyle(.glassProminent)` or tinted `.glass(.regular.tint(theme.accent))`). | Workspace-inset `ConcentricRectangle(corners: .concentric(minimum: 12))` matching window inner corner. | Active zoom toggle: tinted `.regular.tint(theme.accent).interactive()`. | Solid/classic pane card + accent-filled zoom icon pill. |
| **8. Command Palette** *(Spotlight-style `NSPanel` (`SpotlightPanel`): Go to Anything / Session / Directory and sub-pages; research lists 9 pages including Root)* | Floating `NSPanel` (`level = .floating`; non-activating is unverified) hosting SwiftUI content wrapped in `.glassEffect(.regular, in: RoundedRectangle(cornerRadius: 20, style: .continuous))` (`SUICore-mac`) with `.containerShape(.rect(cornerRadius: 20))`. Search field sits at top (no extra glass box inside glass), results list uses `.scrollEdgeEffectStyle(.soft, for: [.top, .bottom])`, and bottom keyboard-hint bar (`PopoverFooterHint`) uses `.safeAreaBar(edge: .bottom)` (`SUI-mac`). | Outer panel: `20pt` continuous corner radius (`width: 600–640pt`, `maxHeight: 460pt`) (unverified). Selected row & pinned chips: `ConcentricRectangle(corners: .concentric(minimum: 8))`. Keycap badges (`KeycapsView`): `RoundedRectangle(cornerRadius: 5)` non-glass subtle fill (radius unverified). | Outer panel: `.regular` (neutral or 5% theme tint), non-interactive. Mode bar pills (`CommandPaletteModeBar`): non-glass selected fill inside panel to prevent glass-over-glass. | `NSVisualEffectView` (`.hudWindow` / `.popover`, `blendingMode = .behindWindow`, `cornerRadius = 20pt`) + `1pt` separator stroke + standard macOS panel shadow. |
| **9. Activity View / Attention Inbox** *(sidebar replacement when Eye active + standalone `ActivityPopup`)* | **In Sidebar**: Replaces session tree directly inside existing sidebar glass surface (**no second glass layer**). Group header (`By Priority` / `By Session`, `Include Idle`) uses standard segmented control or non-glass pills. **Standalone `ActivityPopup`**: `NSPopover` / floating panel with `.glassEffect(.regular, in: .rect(cornerRadius: 16))` and `.scrollEdgeEffectStyle(.soft, for: .top)`. Status capsules (`Blocked`, `Error`, `Done`) use flat semantic fills (`#E5E5EA` / semantic colors), never glass. | Row card: `ConcentricRectangle(corners: .concentric(minimum: 10))`. Status badge: `.capsule` (`.padding(.horizontal, 8).padding(.vertical, 2)`). | Unread dot `#007AFF`; `Blocked` row subtly highlighted with semantic tint when `Animate Blocked Tabs` is on (static under Reduce Motion). | `NSVisualEffectView` (`.popover`) for popup; flat `#E5E5EA` badges (dark `#2C2C2E` unverified). |
| **10. Settings Window (macOS) & Settings Sheet (iOS)** | **macOS**: Dedicated settings window with 9 categories. Rex uses an AppKit sidebar (`SettingsSidebarViewController`, `SettingsSidebarNativeMaterial`); Kore may use `NavigationSplitView`. Left sidebar has live search + Back/Forward toolbar items using `ToolbarSpacer` (`SUI-mac`). Detail scroll view applies `.scrollEdgeEffectStyle(.soft, for: .top)` (`SUI-mac`), similar to Rex's `SettingsSoftTopScrollEdge`, and `.safeAreaBar(edge: .bottom)` for reset/diagnostics bars where needed. **iOS**: Native `.sheet` (`cornerRadius ~38pt` concentric to device screen), top-right circular `.buttonStyle(.glass)` `xmark` (`40pt`), bottom `.safeAreaBar(edge: .bottom)` full-width `.glassEffect(.regular.interactive(), in: .capsule)` search field (`height: 44pt`). | macOS cards: `RoundedRectangle(cornerRadius: 10, style: .continuous)` (unverified). iOS grouped sections: `List { }.listStyle(.insetGrouped)` (`cornerRadius: 22pt`); sheet uses concentric system shape. | Neutral `.regular` glass for iOS `xmark` and bottom search pill; `.interactive()`. | macOS 15: standard sidebar (`NSVisualEffectView.Material.sidebar`) + linear top fade overlay instead of `scrollEdgeEffectStyle(.soft)`. |
| **11. Sheets, Popovers & HUD Notices** *(Insert Path, Pane Find Bar, Host Filter, Server Status, Upload List, Quick Terminal, Close Confirmation, iOS Connect Sheet)* | **Pane Find Bar (`PaneFindBarPanel`)**: Floating top-right `.glassEffect(.regular, in: .capsule)` pill (`height: 34pt`, unverified) inside pane overlay. **Popovers** (`InsertPathPopover`, `SidebarHostFilterPopover`, `ServerStatusDetailsPopover`, `UploadListPanel`): Native `NSPopover` / `.popover`, which take the system Liquid Glass look on macOS 26 (system behavior, not an SDK declaration). **HUD Notices (`FloatingNotice`)**: `.glassEffect(.regular.tint(severityTint), in: .capsule)` with `.glassEffectTransition(.materialize)`. **Quick Terminal (`NSPanel`)**: Same `NSGlassEffectView` / Glass Pane Material pipeline as main workspace, pinned to screen edge. **iOS `Connect to Remote Host` sheet**: Native iOS 26 detached `.sheet` (`.presentationDetents([.fraction(0.33)])`; research measures "~33%" of the screen; system concentric `~38pt` radius) with secondary `.buttonStyle(.glass)` `"Set Up Manually"` (`height: 52pt`) and primary `.buttonStyle(.glassProminent)` (`.tint(Color(koreHex: 0x0066FF))`) `"Pair via QR Code"` (`height: 52pt`). | Find Bar & HUD Notices: `.capsule`. Popovers: system concentric (`14–16pt`, unverified). Close Confirmation card: `RoundedRectangle(cornerRadius: 16)` (unverified). iOS Connect Sheet CTAs: `.capsule` (`height: 52pt`). | Find Bar / Popover controls: `.regular.interactive()`. Primary CTA: `.glassProminent` tinted `#0066FF`. Warning/Disconnect HUD: `.regular.tint(.orange.opacity(0.25))` (unverified). | `NSVisualEffectView` (`.popover` / `.hudWindow`) for Find Bar, HUD Notices, and Quick Terminal; `.borderedProminent` / `.bordered` buttons on macOS 15. |
| **12. iOS Session List** *(iPhone All-Tabs & Agent-Focus modes; iPad Sidebar)* | **iPhone**: Standard `ScrollView` / `List` with `.listStyle(.insetGrouped)` on `#F2F2F7` canvas (dark `#000000` unverified for this screen); white `#FFFFFF` rounded cards (`cornerRadius: 22pt`) with `0.5pt` `#E5E5EA` dividers. **List cards themselves are NOT glass**; glass is reserved for floating chrome above the list. Applies `.scrollEdgeEffectStyle(.soft, for: .bottom)` (`SUI-iOS`) so scrolling rows soften cleanly behind the floating bottom glass dock. **iPad Sidebar**: Flat `#F2F2F7` / `#111215` background with `#DCDCE2` / `#2C2C2E` rounded pill selection (`12–14pt`). | iPhone card: `22pt` continuous; row icon `28–30pt` (`7pt` radius) in All-Tabs, `32pt` (`8pt` radius) in Agent-Focus. Unread dot: `7–8pt` `#007AFF` with `1.5pt` surface-colored halo. | Content cards: solid opaque (high legibility). No glass on list rows. | N/A (iOS min OS is 26.0). |
| **13. iOS Terminal Title Pill, Key Accessory Row & Swipe-Up Composer** | **iPhone Top Bar**: Left circular `.glassEffect(.regular.interactive(), in: .circle)` Back (`40pt`, `chevron.left`) + **borderless** center title block (`Claude Code ~/code/storefront` / `storefront`) + right circular `.glassEffect(.regular.interactive(), in: .circle)` Menu (`40pt`, `ellipsis`). **iPad Top Bar**: Left-aligned `GlassEffectContainer(spacing: 8)` containing circular `sidebar.left` (`34pt`) + **Glass Title Pill** (`.glassEffect(.regular.interactive(), in: .capsule)`, `height: 36pt`) + circular `ellipsis` (`34pt`). **Software Keyboard Key Accessory Row**: Hosted in `UIInputView` (`inputAccessoryView`) or `.safeAreaBar(edge: .bottom)` when keyboard active, using a `UIVisualEffectView` whose effect is a `UIGlassContainerEffect` with `spacing = 6` (`UK-Glass`; it has no `spacing:` initializer) wrapping key pills (`Esc`, `Tab`, `Ctrl-C`, `←↓↑→`, composer grabber) with `UIGlassEffect(style: .regular)` (`isInteractive = true`). **Swipe-Up Composer**: Interactive expandable sheet docked above accessory row using `.glassEffect(.regular, in: ConcentricRectangle(corners: .concentric(minimum: 20)))`. Its `+` Photo/File and Send buttons sit inside that glass, so they use `.koreGlassButton()` / `.koreGlassButton(prominent: true)`, which resolve to `.borderless` / `.borderedProminent` there (no glass over glass, §5.2). | iPhone header buttons: `40pt` `.circle`. iPad title pill: `.capsule` (`height: 36pt`); side buttons: `34pt` `.circle`. Keycap pills: `.capsule` (`height: 32pt`, unverified; research gives a `~40–44pt` row). Composer container: `ConcentricRectangle` (`20pt` min, unverified). | Dark terminal screens apply `.preferredColorScheme(.dark)` (or theme color scheme) so `.regular` glass adapts to the dark background. Keycaps are `.interactive()`. | N/A (iOS 26.0+ only). |
| **14. iOS Bottom Bars** *(Sessions 3-Piece Dock, iPhone Pane-Switcher Dock, Tab Overview Host Picker Pill)* | **Sessions 3-Piece Dock**: Anchored `12–16pt` above the bottom safe area via `.koreSafeAreaBar(edge: .bottom)` (`.safeAreaBar`, `SUI-iOS`; Kore uses `12pt`) wrapping `GlassEffectContainer(spacing: 10)` (`SUICore-iOS`): left `44pt` `.circle` Gear button (`.glassEffect(.regular.interactive(), in: .circle)`); `Spacer()`; right `92×44pt` Search+Filter capsule (`.glassEffectUnion(id: "search-filter", namespace: ns)` + `.glassEffect(.regular.interactive(), in: .capsule)`); far-right `44pt` `.circle` Eye toggle (inactive: `.regular.interactive()`, active: `.regular.tint(Color(koreHex: 0x0066FF)).interactive()`). Research also measures `44–46pt` / `92×46pt`. **iPhone Terminal Pane-Switcher Dock** *(keyboard hidden)*: `.safeAreaBar(edge: .bottom)` + `GlassEffectContainer(spacing: 10)` holding centered dark `.glassEffect(.regular, in: .capsule)` (`height: 34pt`, inner active segment uses non-glass `rgba(255,255,255,0.26)` capsule with `matchedGeometryEffect`) + `34pt` circular `+` button (`.regular.interactive()`). **Tab Overview Host Picker Pill**: Centered `.glassEffect(.regular.interactive(), in: .capsule)` (`height: 36pt`) above session title and page dots. *(Note on `tabViewBottomAccessory` & `tabBarMinimizeBehavior`: the iOS research reads Rex's screenshots as `NavigationStack` + custom bottom docks with no `TabView` tab bar (an architecture inference from screenshots, not a binary symbol). If Kore ever adds a multi-tab root `TabView`, use `.tabViewBottomAccessory` + `.tabBarMinimizeBehavior(.onScrollDown)` (`SUI-iOS`), guarding `tabViewBottomAccessory(isEnabled:content:)` with `if #available(iOS 26.1, *)`.)* | Sessions dock: `44pt` `.circle` + `92×44pt` `.capsule` + `44pt` `.circle` (`16pt` side padding). Pane switcher: `34pt` `.capsule` + `34pt` `.circle` (`10pt` spacing). Host picker: `36pt` `.capsule`. | Eye active toggle: `#0066FF` tint + `.interactive()`. Pane-switcher & Host Picker sit on dark `#0E1117`/`#000000` canvas, where dark-scheme `.regular` glass keeps a visible edge. | N/A (iOS 26.0+ only). |

---

## 3. Design Tokens

Rex ships 41 themes with about 75 semantic tokens each, in Display P3 (`specs/rex-mac-src/mac-ui-audit.json`, `specs/rex-mac-ui-spec.md`). The hex values below are sRGB measurements from Rex iOS screenshots (`specs/rex-ios-ui-spec.md`) unless marked (unverified). `Merino Light` is the theme visible in the iOS screenshots; that it is Rex's *default* theme is unverified.

### 3.1 Color Tokens (Light / Dark & Theme Tint)

#### Core Chrome & Surface Tokens
| Semantic Token | Light (`Merino Light` / System Light) | Dark (Kore dark fallback; Rex theme name unverified) | Notes |
|---|---|---|---|
| `bg.groupedCanvas` | `#F2F2F7` | `#000000` (seen on Tab Overview and iPad gutters only) | iPhone Sessions list, Settings sheet, iPad Light sidebar |
| `bg.sidebar` | `#F2F2F7` (Classic) / `clear` + `tint(#F2F2F7, 0.12)` (Glass; opacity unverified) | `#111215` (Classic) / `clear` + `tint(#111215, 0.18)` (Glass; opacity unverified) | macOS & iPad sidebar surface |
| `bg.card` | `#FFFFFF` | `#1C1C1E` (unverified) | Grouped cards, Settings sections, Connect sheet |
| `bg.terminal` | `#FFFFFF` (`Merino Light`) / theme `background` | `#0E1117` / theme `background` | Replaces Kore's hard-coded `Color(red: 0.04, green: 0.045, blue: 0.055)` in `v2/apple/App/TerminalViewportView.swift` |
| `bg.paneGutter` | `#EBEBF0` (windowed) / `#000000` (iPad fullscreen) | `#000000` | Split gutter behind rounded pane cards |
| `bg.rowSelected` | `#DCDCE2` | `#2C2C2E` | Active sidebar tab pill (non-glass inside glass sidebar); measured on iPad |
| `bg.badgeNeutral` | `#E5E5EA` | `#2C2C2E` (unverified) | `"Blocked"` pill, Settings count pill (`"3"`) |
| `bg.modalScrim` | `rgba(0, 0, 0, 0.32)` | `rgba(0, 0, 0, 0.50)` (unverified) | Sheet / Command Palette optional dimmed backdrop |
| `separator.hairline` | `#E5E5EA` (`0.5pt`) | `rgba(255, 255, 255, 0.10)` (`0.5pt`, unverified) | Inset row dividers & Classic chrome rims |
| `border.cardActive` | `#007AFF` macOS pane focus (unverified; Rex's color is configurable and its default is not recorded) | `#FFFFFF` (`2pt` Tab Overview) / theme accent (`1.5pt` pane focus, unverified) | Active pane border (`Show/Hide Border on Active Pane`) |
| `border.cardInactive` | `rgba(0, 0, 0, 0.08)` (`0.5pt`, unverified) | `rgba(255, 255, 255, 0.08)` (`0.5pt`) | Inactive card hairline |
| `text.primary` | `#1C1C1E` | `#FFFFFF` (chrome) / `#E6EDF3` (terminal) | Titles, host headers, primary terminal text |
| `text.secondary` | `#636366` | `#D1D1D6` | Session headers, task summaries, icon chrome |
| `text.tertiary` | `#8E8E93` | `#8E8E93` / `#6E737D` | Inline `~/cwd`, settings values, working `•••` |
| `text.quaternary` | `#AEAEB2` | `#636366` (unverified) | Elapsed times (`1m`, `18m`) |
| `text.chevron` | `#C7C7CC` | `#48484A` (unverified) | List disclosure `chevron.right` |
| `accent.primary` | `#007AFF` (CTA fill `#0066FF`; research range `#0066FF`–`#0A6CFF`) | `#0A84FF` (unverified) (CTA fill `#0066FF`) | Primary CTA, Eye active glass tint, unread dot |

#### Semantic Terminal & Activity Tokens
- **Diff & Agent Highlights** (screenshot hex; Rex themes themselves are Display P3):
  - `terminal.diffAddBg`: `#D4F0DC` (Light) / `#163322` (Dark)
  - `terminal.diffDelBg`: `#FADBD8` (Light) / `#3A1B1E` (Dark)
  - `terminal.accentOrange` (Claude): `#D4603C` (Light) / `#D9603B` (Dark)
  - `terminal.accentPurple`: `#7A3CE8` (Light) / `#A871FF` (Dark)
  - `terminal.accentGreen`: `#22863A` (Light) / `#32D74B` (Dark)
- **Activity Priority & Status Badges** (strict ordering: `Blocked > Error > Done > Working > Idle`, per `specs/rex-mac-ui-spec.md`):
  - `status.unreadDot`: `#007AFF` (`7–8pt` circle + `1.5pt` parent-surface halo stroke)
  - `status.blocked`: Neutral `#E5E5EA` pill + `#3A3A3C` label (Light) / `#3A3A3C` pill + `#FFFFFF` label (Dark, unverified), optional subtle pulse when `Animate Blocked Tabs` is on
  - `status.error`: `#FF3B30` (Light) / `#FF453A` (Dark) (unverified; system red)
  - `status.done`: `#34C759` (Light) / `#30D158` (Dark) (unverified; system green) + `#007AFF` unread dot until focused
  - `status.working`: `text.tertiary` `•••` (`WorkingDots`) / `ProgressPieView` (OSC 9;4)
- **Theme Glass Tint Formula** (Rex: *"Glass panes blend the theme background colors"*; the formula below is a Kore choice, unverified against Rex):
  - `KoreAdvancedAppearance.paneTintOpacity` = `clamp(1.0 - windowTransparency, 0.08, 0.88)` for Glass Pane Material panes (window transparency and blur are Advanced Appearance settings in Rex, not theme fields); for chrome (sidebar, floating headers, palette), clamp tint opacity to `0.06...0.18` so Apple's Liquid Glass refraction and contrast adaptation remain crisp.
  - **Program Colors Wash**: When `Fill with Program Colors` is enabled, blend `programColor.opacity(0.08)` (unverified) into the pane tint (and optionally pane padding / pane header via the two granular toggles).

### 3.2 Typography Tokens

The macOS column is unverified: the Rex research records no macOS font sizes, only the `Sidebar Text Size` setting. The iOS column is measured from screenshots.

| Token | macOS Spec (unverified) | iOS / iPadOS Spec |
|---|---|---|
| `type.hostHeader` | SF Pro `13pt` Semibold (sidebar section) | SF Pro `17pt` Semibold (`.headline`) |
| `type.sessionHeader` | SF Pro `11.5pt` Medium (`Sidebar Text Size` scalable) | SF Pro `14pt` Medium (`.subheadline`) |
| `type.tabRowTitle` | SF Pro `12.5pt` Medium (`11.5pt` Small / `13.5pt` Large) | SF Pro `16pt` Medium (All-Tabs) / Semibold (Agent-Focus) |
| `type.tabRowCwd` | SF Pro `12pt` Regular, `text.tertiary`, tail-truncated | SF Pro `15–16pt` Regular, `text.tertiary` |
| `type.tabRowSummary` | SF Pro `11.5pt` Regular, `text.secondary` | SF Pro `13pt` Regular (`.footnote`) |
| `type.paneHeaderTitle` | SF Pro `12pt` Semibold + `12pt` Regular cwd (`Compact`: `11pt`) | SF Pro `15pt` Semibold (iPhone) / `13–14pt` Semibold (iPad pill) |
| `type.paneHeaderSubtitle` | — | SF Pro `12pt` (iPhone) / `10–11pt` (iPad pill) |
| `type.badge` | SF Pro `10.5pt` Semibold | SF Pro `11pt` Semibold (`.caption2`) |
| `type.elapsedTime` | SF Pro `11pt` Regular, `.monospacedDigit()` | SF Pro `12pt` Regular, `.monospacedDigit()` (monospaced digits inferred) |
| `type.paletteInput` | SF Pro `17pt` Regular | SF Pro `16pt` Regular (Settings Search) |
| `type.keycap` | SF Pro `11pt` Medium, `.monospacedDigit()` | — |
| `type.terminal` | User monospace font, configurable line-height `%`, letter spacing, ligatures. `SF Mono` is an available choice; that it is the default, the `13pt` size and the `120%` line height are unverified. | `SF Mono` / user monospace, `11–12pt` default |

### 3.3 Spacing, Radii & Concentric Geometry

| Token | Value (macOS) | Value (iOS / iPadOS) |
|---|---|---|
| `radius.windowOuter` | System macOS 26 window radius (`~16–20pt`, unverified; use `ConcentricRectangle` instead of a constant) | Device bezel / detached sheet `~38pt` (system concentric) |
| `radius.paneCard` | `14pt` (**Comfortable**) / `8pt` (**Compact**) (unverified) | `18–20pt` (iPad fullscreen) / `16pt` (iPad windowed) / `0pt` (iPhone edge-to-edge, unverified) |
| `radius.nestedControl` | `ConcentricRectangle(corners: .concentric(minimum: 8))` (Classic: `max(6, parentRadius - inset)`) | `ConcentricRectangle(corners: .concentric(minimum: 10))` |
| `radius.groupedCard` | `10pt` (Settings sections, unverified) | `22pt` (iPhone Sessions & Settings cards) |
| `radius.sidebarRowSelected` | `10pt` (unverified) | `12–14pt` (iPad sidebar pill) |
| `radius.iconBadge` | `6pt` (`20×20pt` icon, unverified) | `7pt` (`28–30pt` All-Tabs) / `8pt` (`32×32pt` Agent-Focus) |
| `radius.palettePanel` | `20pt` (unverified) | — |
| `spacing.sidebarWidth` | Drag-resizable (`SidebarResizeHandle`); default and range unverified. Kore proposal: `240pt` default, `180–380pt` range. | `270–300pt` iPad (default unverified) |
| `spacing.glassClusterGap` | `6–8pt` (`GlassEffectContainer(spacing:)`, Kore choice) | `10pt` (bottom docks & header clusters) |
| `spacing.paneMergeSpacing` | `0pt` between tiled panes (batching only); `6pt` inside floating header action clusters (Kore choice) | `8–10pt` inside header/dock `GlassEffectContainer`s |

### 3.4 Density, Toolbar Layout, Pane Header & Motion Tokens

#### Pane Density (`KorePaneDensity`: `interface.panes.density`)
Rex has Comfortable and Compact densities. Which is the default, and every metric below, are unverified Kore proposals; the only measured gutter is 6pt on iPad.

| Metric | **Comfortable** | **Compact** |
|---|---|---|
| Outer workspace margin | `8pt` | `4pt` |
| Inter-pane split gutter | `6pt` | `4pt` |
| Pane card corner radius | `14pt` | `8pt` |
| Pane header height (`Always` mode) | `32pt` | `26pt` |
| Terminal internal horizontal / vertical padding | `12pt` / `8pt` | `6pt` / `4pt` |
| Floating header pill height (`On Hover` mode) | `28pt` | `24pt` |

#### Toolbar Positions & Auto-Hide Behavior (`interface.toolbar.layout`, `ToolbarAutoHide`)
- **4 Placements**:
  1. `.verticalLeft` *(default)*: Left sidebar, traffic lights + `[◧][◉][⌘][+]` at top-left, 0–3 stacked tab icons per row.
  2. `.verticalRight`: Right sidebar. Where the traffic lights sit is unverified (Kore proposal: top-left over workspace chrome while tab list + footer move to the right edge).
  3. `.horizontalAbove`: Top horizontal tab strip (`height: 36pt` Comfortable / `32pt` Compact, unverified), traffic lights leading, up to 5 pane icons per tab, optional `Tabs Fill Available Space`.
  4. `.horizontalBelow`: Bottom horizontal tab strip anchored via `.safeAreaBar(edge: .bottom)`; traffic light position unverified (Kore proposal: top-left of window chrome).
- **3 Visibility Behaviors**:
  - `.always`: Permanently visible.
  - `.onHover`: Hidden until the pointer enters an edge trigger (`ToolbarHoverTracker`; the `8pt` hot edge is unverified) or a shortcut reveals it.
  - `.hidden`: Hidden until transiently revealed via `client.toolbar.reveal`.

#### Pane Header Visibility Modes (`interface.panes.headers`)
- `.always`: Docked header strip at top of every pane (`32pt` / `26pt`, unverified), window-draggable on empty space (`PaneHeaderWindowDragView`); action buttons appear on hover (Rex research only records "Hover/Inline").
- `.onHover`: Terminal fills 100% of pane height; hovering top edge reveals a floating Liquid Glass capsule (`NativePaneFloatingHeaderContainer`) with title + 5 action buttons.
- `.hidden`: No header chrome unless temporarily invoked by `client.pane_header.reveal`.

#### Animation Style & Inactive Pane Policy
- **Animation Style**: `.snappy` (`spring(response: 0.24, dampingFraction: 0.88)`), `.natural` (`spring(response: 0.36, dampingFraction: 0.82)`), `.off` (`nil`). Rex forces Off whenever Reduce Motion is on. The spring parameters are unverified Kore values.
- **Inactive Pane Opacity**: Rex has `Inactive Pane Content Opacity` and `Inactive Pane Surface Opacity` sliders; their defaults are unverified. Kore proposal: default both to `1.0` (do not dim inactive terminal content) so all streaming panes stay equally readable.

---

## 4. `KoreDesign` Swift Module API

`KoreDesign` is a library target in `v2/apple/Package.swift` alongside `KoreProtocol`. The package uses `swift-tools-version: 6.2` and declares `platforms: [.macOS(.v15), .iOS(.v26)]`; the `.v15` / `.v26` enum cases need tools 6.0 / 6.2 (`PD`).

The code in this section is copied from `v2/apple/Sources/KoreDesign/` and builds with no warnings for macOS (`swift build`, deployment target macOS 15) and the iOS Simulator (`xcodebuild -destination 'generic/platform=iOS Simulator'`, deployment target iOS 26). `v2/apple/Tests/KoreDesignTests` covers the resolution logic, the SwiftUI modifiers' environment propagation (through `NSHostingView`), and `KorePaneGlassHostView` in an offscreen `NSWindow` (first responder, window membership, rebuild counts, opacity, layer reset).

```text
v2/apple/Sources/KoreDesign/
├── Tokens/
│   ├── KoreAppearanceConfig.swift   // style/density/layout/header/animation enums, KorePaneMaterial, KoreAdvancedAppearance, KoreResolvedAppearance
│   └── KoreTheme.swift              // KorePalette hex tokens, Color(koreHex:), KoreTheme (+ .merinoLight, .koreDark)
├── Environment/
│   └── KoreDesignEnvironment.swift  // @Entry keys
├── Surfaces/
│   ├── KoreGlassSurface.swift       // KoreGlassContainer, .koreGlassSurface, .koreGlassButton, .koreGlassID, .koreScrollEdgeSoft, .koreSafeAreaBar
│   └── KoreGlassHostView.swift      // AppKit pane host (NSGlassEffectView or theme fill) + KorePaneGlassContainerView
└── Components/
    └── KoreSessionsDock.swift       // iOS sessions dock sketch (internal)
```

Planned, not yet written: full ANSI 0–15 theme palettes, typography tokens, `KoreTabIconView` (stacked pane icons + unread halo), `KoreActivityBadge` (Blocked/Error/Done capsules, WorkingDots, ProgressPie), and `KorePaneChrome` (Always / On Hover / Hidden header + 5 hover actions).

### 4.1 Core Types, Appearance Resolution & Environment Keys (`@Entry`)

All glass decisions go through `KoreResolvedAppearance.resolve(requested:reduceTransparency:glassAvailable:)`:
- Glass is used only when the user picked Glass, the OS has the glass APIs (macOS 26 / iOS 26), and Reduce Transparency is off.
- Reduce Transparency forces Classic with opaque surfaces, whatever the user picked.
- Glass on macOS 15 falls back to Classic material.

`Tokens/KoreAppearanceConfig.swift`:

```swift
import SwiftUI

/// Interface style chosen by the user (Rex: `interface.appearance.style`, Glass vs Classic).
public enum KoreAppearanceStyle: String, CaseIterable, Sendable, Codable {
    case glass
    case classic
}

public enum KorePaneDensity: String, CaseIterable, Sendable, Codable {
    case comfortable
    case compact

    // Metric values are Kore proposals; Rex's exact macOS values are unverified
    // (see docs/LIQUID_GLASS_DESIGN.md §3.4).
    public var paneRadius: CGFloat { self == .comfortable ? 14 : 8 }
    public var splitGutter: CGFloat { self == .comfortable ? 6 : 4 }
    public var outerMargin: CGFloat { self == .comfortable ? 8 : 4 }
    public var paneHeaderHeight: CGFloat { self == .comfortable ? 32 : 26 }
    public var terminalPaddingH: CGFloat { self == .comfortable ? 12 : 6 }
    public var terminalPaddingV: CGFloat { self == .comfortable ? 8 : 4 }
    public var floatingHeaderHeight: CGFloat { self == .comfortable ? 28 : 24 }
}

public enum KoreToolbarLayout: String, CaseIterable, Sendable, Codable {
    case verticalLeft, verticalRight, horizontalAbove, horizontalBelow
}

public enum KoreToolbarBehavior: String, CaseIterable, Sendable, Codable {
    case always, onHover, hidden
}

public enum KorePaneHeaderVisibility: String, CaseIterable, Sendable, Codable {
    case always, onHover, hidden
}

public enum KoreAnimationStyle: String, CaseIterable, Sendable, Codable {
    case snappy, natural, off

    /// Returns `nil` (no animation) for `.off` and whenever Reduce Motion is on.
    public func animation(reduceMotion: Bool) -> Animation? {
        guard !reduceMotion else { return nil }
        switch self {
        case .snappy:  return .spring(response: 0.24, dampingFraction: 0.88)
        case .natural: return .spring(response: 0.36, dampingFraction: 0.82)
        case .off:     return nil
        }
    }
}

public enum KoreGlassVariant: Sendable, Equatable {
    case regular
    case clear
    case tinted(Color, interactive: Bool = false)
    case interactive(clear: Bool = false)
    /// Explicitly suppresses glass on this surface (maps to `Glass.identity`).
    case identity
}

/// Whether the running OS has the Liquid Glass APIs (macOS 26.0 / iOS 26.0).
public enum KoreGlassSupport {
    public static var isAvailable: Bool {
        if #available(macOS 26.0, iOS 26.0, *) {
            return true
        } else {
            return false
        }
    }
}

/// Rex's pane material. It is not a separate setting: Interface Style picks it
/// (Glass → "Glass Pane Material", Classic → "Regular Pane Material").
public enum KorePaneMaterial: Sendable, Equatable {
    /// Liquid Glass pane backdrop (`NSGlassEffectView`).
    case glass
    /// Theme-colored layer fill with a hairline border.
    case regular
}

/// Rex's Advanced Appearance window settings (`AppearanceSettingsView`).
/// They belong to the appearance settings, not to a theme.
public struct KoreAdvancedAppearance: Sendable, Equatable, Codable {
    /// 0 = opaque, 1 = fully transparent. Rex's slider range is unverified.
    public var windowTransparency: Double
    /// 0 = no blur, 1 = maximum blur. Rex's slider range is unverified.
    public var backgroundBlur: Double

    public init(windowTransparency: Double = 0, backgroundBlur: Double = 0) {
        self.windowTransparency = min(max(windowTransparency, 0), 1)
        self.backgroundBlur = min(max(backgroundBlur, 0), 1)
    }

    /// Kore's pane glass tint opacity: `clamp(1 - windowTransparency, 0.08, 0.88)`.
    /// This formula is a Kore choice, not a measured Rex value.
    public var paneTintOpacity: Double {
        max(0.08, min(0.88, 1.0 - windowTransparency))
    }

    /// Tint for a Glass Pane Material backdrop.
    public func paneGlassTint(theme: KoreTheme) -> Color {
        theme.paneBackground.opacity(paneTintOpacity)
    }
}

/// The button style `koreGlassButton` applies.
public enum KoreButtonStyleKind: Sendable, Equatable {
    case glass
    case glassProminent
    case bordered
    case borderedProminent
    /// Plain button inside an existing Kore surface, so no second glass or bezel layer is drawn.
    case borderless
}

/// How a single surface is drawn after resolving style, OS support and accessibility.
public enum KoreSurfaceKind: Sendable, Equatable {
    /// No backdrop: `.identity` variant, or already inside a glass surface.
    case none
    /// Official Liquid Glass (`glassEffect` / `NSGlassEffectView`).
    case glass
    /// Classic translucent material (`Material` / `NSVisualEffectView`).
    case material
    /// Opaque theme fill (Reduce Transparency).
    case opaque
}

/// The effective appearance after applying OS support and accessibility settings.
public struct KoreResolvedAppearance: Sendable, Equatable {
    public var style: KoreAppearanceStyle
    /// `true` when Reduce Transparency is on: surfaces use opaque theme fills.
    public var usesOpaqueSurfaces: Bool

    public init(style: KoreAppearanceStyle, usesOpaqueSurfaces: Bool) {
        self.style = style
        self.usesOpaqueSurfaces = usesOpaqueSurfaces
    }

    public var usesGlass: Bool { style == .glass }

    /// - Glass is used only when requested, supported by the OS, and Reduce Transparency is off.
    /// - Reduce Transparency forces Classic with opaque surfaces.
    /// - Glass requested on macOS 15 falls back to Classic.
    public static func resolve(
        requested: KoreAppearanceStyle,
        reduceTransparency: Bool,
        glassAvailable: Bool = KoreGlassSupport.isAvailable
    ) -> KoreResolvedAppearance {
        if reduceTransparency {
            return KoreResolvedAppearance(style: .classic, usesOpaqueSurfaces: true)
        }
        if requested == .glass && glassAvailable {
            return KoreResolvedAppearance(style: .glass, usesOpaqueSurfaces: false)
        }
        return KoreResolvedAppearance(style: .classic, usesOpaqueSurfaces: false)
    }

    /// Glass in Glass style, regular in Classic style and under Reduce Transparency.
    public var paneMaterial: KorePaneMaterial { usesGlass ? .glass : .regular }

    /// `insideGlass` is `koreInsideGlassSurface`: `true` inside any Kore surface.
    public func surfaceKind(for variant: KoreGlassVariant, insideGlass: Bool) -> KoreSurfaceKind {
        if variant == .identity || insideGlass { return .none }
        if usesOpaqueSurfaces { return .opaque }
        return usesGlass ? .glass : .material
    }

    /// Buttons inside a Kore surface never add a second glass layer (docs §5.2).
    public func buttonStyleKind(prominent: Bool, insideGlass: Bool) -> KoreButtonStyleKind {
        if insideGlass { return prominent ? .borderedProminent : .borderless }
        if usesGlass { return prominent ? .glassProminent : .glass }
        return prominent ? .borderedProminent : .bordered
    }
}
```

`Tokens/KoreTheme.swift`:

```swift
import SwiftUI

/// sRGB hex tokens from docs/LIQUID_GLASS_DESIGN.md §3.1 (`0xRRGGBB`).
/// The light values are measured from Rex iOS screenshots; several dark values are
/// unverified Kore proposals (marked in the doc).
public enum KorePalette {
    public static let groupedCanvasLight: UInt32 = 0xF2F2F7
    public static let groupedCanvasDark: UInt32 = 0x000000
    public static let sidebarLight: UInt32 = 0xF2F2F7
    public static let sidebarDark: UInt32 = 0x111215
    public static let cardLight: UInt32 = 0xFFFFFF
    public static let cardDark: UInt32 = 0x1C1C1E
    public static let terminalLight: UInt32 = 0xFFFFFF
    public static let terminalDark: UInt32 = 0x0E1117
    public static let rowSelectedLight: UInt32 = 0xDCDCE2
    public static let rowSelectedDark: UInt32 = 0x2C2C2E
    public static let hairlineLight: UInt32 = 0xE5E5EA
    public static let textPrimaryLight: UInt32 = 0x1C1C1E
    public static let textPrimaryDark: UInt32 = 0xFFFFFF
    public static let textSecondaryLight: UInt32 = 0x636366
    public static let textSecondaryDark: UInt32 = 0xD1D1D6
    public static let textTertiary: UInt32 = 0x8E8E93
    public static let accent: UInt32 = 0x007AFF
    public static let ctaFill: UInt32 = 0x0066FF
}

public extension Color {
    /// Creates an sRGB color from a `0xRRGGBB` token.
    init(koreHex hex: UInt32, opacity: Double = 1) {
        self.init(
            .sRGB,
            red: Double((hex >> 16) & 0xFF) / 255,
            green: Double((hex >> 8) & 0xFF) / 255,
            blue: Double(hex & 0xFF) / 255,
            opacity: opacity
        )
    }
}

public struct KoreTheme: Sendable, Equatable {
    public var id: String
    public var name: String
    public var isDark: Bool
    public var canvasBackground: Color
    public var sidebarBackground: Color
    public var paneBackground: Color
    public var cardBackground: Color
    public var rowSelectedBackground: Color
    public var divider: Color
    public var activePaneBorder: Color
    public var primaryText: Color
    public var secondaryText: Color
    public var tertiaryText: Color
    public var accent: Color

    public init(
        id: String, name: String, isDark: Bool,
        canvasBackground: Color, sidebarBackground: Color, paneBackground: Color,
        cardBackground: Color, rowSelectedBackground: Color, divider: Color,
        activePaneBorder: Color, primaryText: Color, secondaryText: Color,
        tertiaryText: Color, accent: Color
    ) {
        self.id = id
        self.name = name
        self.isDark = isDark
        self.canvasBackground = canvasBackground
        self.sidebarBackground = sidebarBackground
        self.paneBackground = paneBackground
        self.cardBackground = cardBackground
        self.rowSelectedBackground = rowSelectedBackground
        self.divider = divider
        self.activePaneBorder = activePaneBorder
        self.primaryText = primaryText
        self.secondaryText = secondaryText
        self.tertiaryText = tertiaryText
        self.accent = accent
    }
}

public extension KoreTheme {
    /// Light theme built from the Rex iOS "Merino Light" screenshot measurements.
    static let merinoLight = KoreTheme(
        id: "merino-light",
        name: "Merino Light",
        isDark: false,
        canvasBackground: Color(koreHex: KorePalette.groupedCanvasLight),
        sidebarBackground: Color(koreHex: KorePalette.sidebarLight),
        paneBackground: Color(koreHex: KorePalette.terminalLight),
        cardBackground: Color(koreHex: KorePalette.cardLight),
        rowSelectedBackground: Color(koreHex: KorePalette.rowSelectedLight),
        divider: Color(koreHex: KorePalette.hairlineLight),
        activePaneBorder: Color(koreHex: KorePalette.accent),
        primaryText: Color(koreHex: KorePalette.textPrimaryLight),
        secondaryText: Color(koreHex: KorePalette.textSecondaryLight),
        tertiaryText: Color(koreHex: KorePalette.textTertiary),
        accent: Color(koreHex: KorePalette.accent)
    )

    /// Kore dark fallback theme (not a named Rex theme).
    static let koreDark = KoreTheme(
        id: "kore-dark",
        name: "Kore Dark",
        isDark: true,
        canvasBackground: Color(koreHex: KorePalette.groupedCanvasDark),
        sidebarBackground: Color(koreHex: KorePalette.sidebarDark),
        paneBackground: Color(koreHex: KorePalette.terminalDark),
        cardBackground: Color(koreHex: KorePalette.cardDark),
        rowSelectedBackground: Color(koreHex: KorePalette.rowSelectedDark),
        divider: Color.white.opacity(0.08),
        activePaneBorder: Color(koreHex: KorePalette.accent),
        primaryText: Color(koreHex: KorePalette.textPrimaryDark),
        secondaryText: Color(koreHex: KorePalette.textSecondaryDark),
        tertiaryText: Color(koreHex: KorePalette.textTertiary),
        accent: Color(koreHex: KorePalette.accent)
    )
}
```

`Environment/KoreDesignEnvironment.swift`:

```swift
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
```

### 4.2 Official Liquid Glass Modifiers with Classic & Accessibility Fallbacks

`Surfaces/KoreGlassSurface.swift`:

```swift
import SwiftUI

/// Wraps Apple's `GlassEffectContainer` on macOS 26+ / iOS 26+.
/// Falls back to plain layout on macOS 15, in Classic mode, and under Reduce Transparency.
public struct KoreGlassContainer<Content: View>: View {
    @Environment(\.koreAppearanceStyle) private var style
    @Environment(\.accessibilityReduceTransparency) private var reduceTransparency

    private let spacing: CGFloat?
    private let content: Content

    public init(spacing: CGFloat? = nil, @ViewBuilder content: () -> Content) {
        self.spacing = spacing
        self.content = content()
    }

    public var body: some View {
        let resolved = KoreResolvedAppearance.resolve(requested: style, reduceTransparency: reduceTransparency)
        if resolved.usesGlass, #available(macOS 26.0, iOS 26.0, *) {
            GlassEffectContainer(spacing: spacing) { content }
        } else {
            content
        }
    }
}

private struct KoreGlassSurfaceModifier<S: InsettableShape>: ViewModifier {
    @Environment(\.koreAppearanceStyle) private var style
    @Environment(\.koreTheme) private var theme
    @Environment(\.koreInsideGlassSurface) private var insideGlass
    @Environment(\.accessibilityReduceTransparency) private var reduceTransparency
    @Environment(\.colorSchemeContrast) private var contrast

    let variant: KoreGlassVariant
    let shape: S
    let classicMaterial: Material

    func body(content: Content) -> some View {
        let resolved = KoreResolvedAppearance.resolve(requested: style, reduceTransparency: reduceTransparency)
        switch resolved.surfaceKind(for: variant, insideGlass: insideGlass) {
        case .none:
            content
        case .opaque:
            // Solid surface with a crisp border when Reduce Transparency is on.
            content
                .environment(\.koreInsideGlassSurface, true)
                .background(theme.cardBackground, in: shape)
                .overlay(
                    shape.strokeBorder(
                        contrast == .increased ? theme.primaryText.opacity(0.45) : theme.divider,
                        lineWidth: contrast == .increased ? 1 : 0.5
                    )
                )
        case .glass:
            if #available(macOS 26.0, iOS 26.0, *) {
                content
                    .environment(\.koreInsideGlassSurface, true)
                    .glassEffect(resolveGlass(), in: shape)
                    .overlay {
                        if contrast == .increased {
                            shape.strokeBorder(theme.primaryText.opacity(0.35), lineWidth: 1)
                        }
                    }
            } else {
                materialSurface(content)
            }
        case .material:
            materialSurface(content)
        }
    }

    /// Classic / macOS 15 fallback.
    private func materialSurface(_ content: Content) -> some View {
        content
            .environment(\.koreInsideGlassSurface, true)
            .background(classicMaterial, in: shape)
            .overlay(
                shape.strokeBorder(
                    contrast == .increased ? theme.primaryText.opacity(0.4) : theme.divider,
                    lineWidth: contrast == .increased ? 1 : 0.5
                )
            )
    }

    @available(macOS 26.0, iOS 26.0, *)
    private func resolveGlass() -> Glass {
        switch variant {
        case .regular:
            return .regular
        case .clear:
            return .clear
        case .tinted(let color, let interactive):
            return Glass.regular.tint(color).interactive(interactive)
        case .interactive(let clear):
            return (clear ? Glass.clear : Glass.regular).interactive()
        case .identity:
            return .identity
        }
    }
}

private struct KoreGlassButtonModifier: ViewModifier {
    @Environment(\.koreAppearanceStyle) private var style
    @Environment(\.koreInsideGlassSurface) private var insideGlass
    @Environment(\.accessibilityReduceTransparency) private var reduceTransparency

    let tint: Color?
    let prominent: Bool

    @ViewBuilder
    func body(content: Content) -> some View {
        let resolved = KoreResolvedAppearance.resolve(requested: style, reduceTransparency: reduceTransparency)
        switch resolved.buttonStyleKind(prominent: prominent, insideGlass: insideGlass) {
        case .glass:
            if #available(macOS 26.0, iOS 26.0, *) {
                if let tint {
                    // `.glass(_:)` is available from 26.0; `GlassButtonStyle.init(_:)` needs 26.1.
                    content.buttonStyle(.glass(.regular.tint(tint).interactive()))
                } else {
                    content.buttonStyle(.glass)
                }
            } else {
                content.buttonStyle(.bordered).tint(tint)
            }
        case .glassProminent:
            if #available(macOS 26.0, iOS 26.0, *) {
                content.buttonStyle(.glassProminent).tint(tint)
            } else {
                content.buttonStyle(.borderedProminent).tint(tint)
            }
        case .bordered:
            content.buttonStyle(.bordered).tint(tint)
        case .borderedProminent:
            content.buttonStyle(.borderedProminent).tint(tint)
        case .borderless:
            content.buttonStyle(.borderless).tint(tint)
        }
    }
}

public extension View {
    func koreGlassSurface<S: InsettableShape>(
        _ variant: KoreGlassVariant = .regular,
        in shape: S,
        classicFallback: Material = .thinMaterial
    ) -> some View {
        modifier(KoreGlassSurfaceModifier(variant: variant, shape: shape, classicMaterial: classicFallback))
    }

    /// Glass button on macOS 26+ / iOS 26+ in Glass mode; bordered button in Classic mode.
    /// Inside a `koreGlassSurface` it uses `.borderless` (or `.borderedProminent` when prominent),
    /// so it never draws glass over glass.
    func koreGlassButton(tint: Color? = nil, prominent: Bool = false) -> some View {
        modifier(KoreGlassButtonModifier(tint: tint, prominent: prominent))
    }

    @ViewBuilder
    func koreGlassID<ID: Hashable & Sendable>(_ id: ID, in namespace: Namespace.ID) -> some View {
        if #available(macOS 26.0, iOS 26.0, *) {
            self.glassEffectID(id, in: namespace)
        } else {
            self.matchedGeometryEffect(id: id, in: namespace)
        }
    }

    /// Soft scroll edge effect on macOS 26+ / iOS 26+. No-op on macOS 15; callers that need
    /// the Classic fade add their own gradient mask.
    @ViewBuilder
    func koreScrollEdgeSoft(_ edges: Edge.Set) -> some View {
        if #available(macOS 26.0, iOS 26.0, *) {
            self.scrollEdgeEffectStyle(.soft, for: edges)
        } else {
            self
        }
    }

    /// `safeAreaBar` on macOS 26+ / iOS 26+, `safeAreaInset` on macOS 15.
    @ViewBuilder
    func koreSafeAreaBar<Bar: View>(
        edge: VerticalEdge,
        spacing: CGFloat? = nil,
        @ViewBuilder content: () -> Bar
    ) -> some View {
        if #available(macOS 26.0, iOS 26.0, *) {
            self.safeAreaBar(edge: edge, spacing: spacing, content: content)
        } else {
            self.safeAreaInset(edge: edge, spacing: spacing, content: content)
        }
    }
}
```

### 4.3 AppKit Bridge for Live Metal Panes (`NSGlassEffectView`)

For macOS split workspaces where the Metal terminal view lives inside AppKit split trees, `KorePaneGlassHostView` hosts one pane:
- It attaches Apple's `NSGlassEffectView` (`AK-Glass`) only on macOS 26+, in Glass style, with Reduce Transparency off and `wantsGlassBackdrop` on. Glass mode makes the hosted layer non-opaque with a clear background and reports it through `contentOpacityDidChange`, so the renderer can clear with alpha 0.
- Otherwise it draws a theme `fillColor` layer with a hairline border (Rex's Regular Pane Material). Under Reduce Transparency the fill is always opaque; `fillColor` defaults to `windowBackgroundColor`.
- It re-evaluates on `NSWorkspace.accessibilityDisplayOptionsDidChangeNotification` (`AK-AX`) but changes nothing unless the resolved backdrop changes. A real change moves the content between the glass `contentView` and the host with `addSubview`, which re-parents in place, so the Metal view never leaves the window and keeps first responder. `removeFromSuperview` or `contentView = nil` would detach it.
- `effectIsInteractive` is guarded with `#available(macOS 27.0, *)`.

Put all pane hosts inside one `KorePaneGlassContainerView`, which wraps the split tree in `NSGlassEffectContainerView` with `spacing = 0` on macOS 26 and a plain view on macOS 15. It picks the wrapper from the OS only, so style changes never re-parent the split tree.

`Surfaces/KoreGlassHostView.swift`:

```swift
#if os(macOS)
import AppKit

/// The accessibility display options `KorePaneGlassHostView` reacts to.
struct KoreAccessibilityDisplayOptions: Equatable {
    var reduceTransparency: Bool
    var increaseContrast: Bool

    @MainActor static func current() -> KoreAccessibilityDisplayOptions {
        let workspace = NSWorkspace.shared
        return KoreAccessibilityDisplayOptions(
            reduceTransparency: workspace.accessibilityDisplayShouldReduceTransparency,
            increaseContrast: workspace.accessibilityDisplayShouldIncreaseContrast
        )
    }
}

/// AppKit backdrop for one live Metal terminal pane (docs/LIQUID_GLASS_DESIGN.md §4.3, §5.1).
///
/// - **Glass**: the hosted content sits in `NSGlassEffectView.contentView`. Used only on macOS 26+,
///   in Glass style, with Reduce Transparency off and `wantsGlassBackdrop == true`. The hosted
///   view's layer is made non-opaque with a clear background so the glass shows, and
///   `contentOpacityDidChange(false)` tells the renderer to clear with alpha 0.
/// - **Fill**: a plain layer-backed view filled with `fillColor` plus a hairline border (Rex's
///   Regular Pane Material). Used in Classic style, on macOS 15 and when `wantsGlassBackdrop` is
///   off. Under Reduce Transparency the fill is always fully opaque.
///
/// The hosted content never leaves the window: a real change moves it between the glass and this
/// view in place, so it keeps first responder and its drawable. Nothing is rebuilt when an input or
/// an accessibility notification leaves the resolved backdrop unchanged.
///
/// Put every pane host inside one `KorePaneGlassContainerView` so pane glass is batched.
@MainActor
public final class KorePaneGlassHostView: NSView {
    enum Backdrop: Equatable {
        case glass
        case fill(opaque: Bool)
    }

    private struct ResolvedState: Equatable {
        var backdrop: Backdrop
        var increaseContrast: Bool
    }

    /// Requested Interface Style.
    public var appearanceStyle: KoreAppearanceStyle = .glass {
        didSet { if oldValue != appearanceStyle { update() } }
    }
    /// Attach glass behind the pane. Feed it from the pane material
    /// (`KoreResolvedAppearance.paneMaterial == .glass`); leave it off to keep the terminal opaque.
    public var wantsGlassBackdrop: Bool = false {
        didSet { if oldValue != wantsGlassBackdrop { update() } }
    }
    /// Pane fill for the non-glass backdrop: the theme's `paneBackground`.
    public var fillColor: NSColor = .windowBackgroundColor { didSet { applyStyle() } }
    /// Fill opacity in Classic style. Ignored under Reduce Transparency, where the fill is opaque.
    public var fillOpacity: CGFloat = 1 { didSet { applyStyle() } }
    /// Hairline border for the non-glass backdrop (Rex: `SurfaceStrokeLayer`).
    public var borderColor: NSColor = .separatorColor { didSet { applyStyle() } }
    public var cornerRadius: CGFloat = 14 { didSet { applyStyle() } }
    /// Glass tint, for example `theme.paneBackground` at `KoreAdvancedAppearance.paneTintOpacity`.
    public var glassTintColor: NSColor? { didSet { applyStyle() } }
    public var isClearStyle: Bool = false { didSet { applyStyle() } }
    /// Applied only on macOS 27+ (`NSGlassEffectView.effectIsInteractive` is `macos(27.0)`).
    public var isInteractive: Bool = false { didSet { applyStyle() } }
    /// Called with `false` when glass is attached and `true` when it is removed. The terminal
    /// renderer should clear with alpha 0 while it is `false`.
    public var contentOpacityDidChange: ((_ isOpaque: Bool) -> Void)?

    /// `false` while glass is attached behind the hosted content.
    public private(set) var hostedContentShouldBeOpaque = true

    // Test seams.
    var accessibilityOptionsProvider: @MainActor () -> KoreAccessibilityDisplayOptions = { .current() } {
        didSet { update() }
    }
    var glassAvailable: Bool = KoreGlassSupport.isAvailable {
        didSet { update() }
    }
    private(set) var rebuildCount = 0
    var currentBackdrop: Backdrop? { state?.backdrop }

    private var glassView: NSView?          // NSGlassEffectView on macOS 26+
    private let contentContainer = NSView() // always owns the Metal terminal + chrome
    private var hostedView: NSView?
    private var hostedViewLayerWasOpaque = true
    private var hostedViewLayerBackground: CGColor?
    private var state: ResolvedState?

    public override init(frame frameRect: NSRect) {
        super.init(frame: frameRect)
        commonInit()
    }

    /// `fillColor` is the theme's `paneBackground`.
    public convenience init(frame frameRect: NSRect = .zero, fillColor: NSColor) {
        self.init(frame: frameRect)
        self.fillColor = fillColor
    }

    public required init?(coder: NSCoder) {
        super.init(coder: coder)
        commonInit()
    }

    private func commonInit() {
        wantsLayer = true
        contentContainer.frame = bounds
        contentContainer.autoresizingMask = [.width, .height]
        addSubview(contentContainer)
        NSWorkspace.shared.notificationCenter.addObserver(
            self,
            selector: #selector(accessibilityDisplayOptionsDidChange(_:)),
            name: NSWorkspace.accessibilityDisplayOptionsDidChangeNotification,
            object: nil
        )
        update()
    }

    @objc private func accessibilityDisplayOptionsDidChange(_ note: Notification) {
        update()
    }

    public override func viewDidChangeEffectiveAppearance() {
        super.viewDidChangeEffectiveAppearance()
        applyStyle() // re-resolve dynamic system colors
    }

    public func setHostedContent(_ view: NSView) {
        if let old = hostedView, old !== view {
            restoreHostedLayer(old)
            old.removeFromSuperview()
        }
        hostedView = view
        view.wantsLayer = true
        hostedViewLayerWasOpaque = view.layer?.isOpaque ?? true
        hostedViewLayerBackground = view.layer?.backgroundColor
        if view.superview !== contentContainer {
            view.translatesAutoresizingMaskIntoConstraints = false
            contentContainer.addSubview(view)
            NSLayoutConstraint.activate([
                view.leadingAnchor.constraint(equalTo: contentContainer.leadingAnchor),
                view.trailingAnchor.constraint(equalTo: contentContainer.trailingAnchor),
                view.topAnchor.constraint(equalTo: contentContainer.topAnchor),
                view.bottomAnchor.constraint(equalTo: contentContainer.bottomAnchor),
            ])
        }
        applyContentOpacity()
    }

    static func backdrop(for resolved: KoreResolvedAppearance, wantsGlassBackdrop: Bool) -> Backdrop {
        if resolved.paneMaterial == .glass && wantsGlassBackdrop { return .glass }
        return .fill(opaque: resolved.usesOpaqueSurfaces)
    }

    private func update() {
        let options = accessibilityOptionsProvider()
        let resolved = KoreResolvedAppearance.resolve(
            requested: appearanceStyle,
            reduceTransparency: options.reduceTransparency,
            glassAvailable: glassAvailable
        )
        var backdrop = Self.backdrop(for: resolved, wantsGlassBackdrop: wantsGlassBackdrop)
        if backdrop == .glass, !Self.osHasGlass { backdrop = .fill(opaque: false) }
        let newState = ResolvedState(backdrop: backdrop, increaseContrast: options.increaseContrast)
        guard newState != state else { return }
        let structureChanged = (state?.backdrop == .glass) != (backdrop == .glass)
        state = newState
        if structureChanged {
            rebuildBackdrop(glass: backdrop == .glass)
        }
        applyStyle()
    }

    private static var osHasGlass: Bool {
        if #available(macOS 26.0, *) { return true } else { return false }
    }

    /// Moves `contentContainer` between this view and the glass without removing it from the
    /// window. `NSView.addSubview` and `NSGlassEffectView.contentView` both re-parent in place;
    /// `removeFromSuperview` or `contentView = nil` would detach it and drop first responder.
    private func rebuildBackdrop(glass: Bool) {
        rebuildCount += 1
        let responder = window?.firstResponder as? NSView
        let keptResponder = responder.flatMap { $0.isDescendant(of: contentContainer) ? $0 : nil }

        if glass, #available(macOS 26.0, *) {
            let effect = NSGlassEffectView(frame: bounds)
            effect.autoresizingMask = [.width, .height]
            addSubview(effect, positioned: .below, relativeTo: contentContainer)
            contentContainer.frame = effect.bounds
            // NSGlassEffectView.h: only `contentView` is guaranteed to be placed inside the glass.
            effect.contentView = contentContainer
            glassView = effect
        } else {
            let oldGlass = glassView
            contentContainer.frame = bounds
            addSubview(contentContainer)
            // Leave `oldGlass.contentView` alone: clearing it would remove `contentContainer`.
            oldGlass?.removeFromSuperview()
            glassView = nil
        }

        if let keptResponder, let window, window.firstResponder !== keptResponder {
            window.makeFirstResponder(keptResponder)
        }
        applyContentOpacity()
    }

    private func applyContentOpacity() {
        let opaque = state?.backdrop != .glass
        if let view = hostedView {
            if opaque {
                restoreHostedLayer(view)
            } else {
                view.layer?.isOpaque = false
                view.layer?.backgroundColor = NSColor.clear.cgColor
            }
        }
        if opaque != hostedContentShouldBeOpaque {
            hostedContentShouldBeOpaque = opaque
            contentOpacityDidChange?(opaque)
        }
    }

    private func restoreHostedLayer(_ view: NSView) {
        view.layer?.isOpaque = hostedViewLayerWasOpaque
        view.layer?.backgroundColor = hostedViewLayerBackground
    }

    private func applyStyle() {
        guard let state, let layer else { return }
        switch state.backdrop {
        case .glass:
            // Reset everything the fill path sets, so nothing clips or covers the glass.
            layer.backgroundColor = nil
            layer.cornerRadius = 0
            layer.masksToBounds = false
            layer.borderWidth = 0
            layer.borderColor = nil
            if #available(macOS 26.0, *), let effect = glassView as? NSGlassEffectView {
                effect.cornerRadius = cornerRadius
                effect.tintColor = glassTintColor
                effect.style = isClearStyle ? .clear : .regular
                if #available(macOS 27.0, *) {
                    effect.effectIsInteractive = isInteractive
                }
            }
        case .fill(let opaque):
            let fill = fillColor.withAlphaComponent(opaque ? 1 : fillOpacity)
            let border = state.increaseContrast ? NSColor.labelColor.withAlphaComponent(0.45) : borderColor
            effectiveAppearance.performAsCurrentDrawingAppearance {
                layer.backgroundColor = fill.cgColor
                layer.borderColor = border.cgColor
            }
            layer.cornerRadius = cornerRadius
            layer.masksToBounds = true
            layer.borderWidth = state.increaseContrast ? 1 : 0.5
        }
    }
}

/// Wraps the pane split tree. On macOS 26+ the tree sits in an `NSGlassEffectContainerView`
/// `contentView` with `spacing = 0`, which batches the panes' glass without merging it across split
/// gutters (`NSGlassEffectView.h`; docs §5.1). On macOS 15 it is a plain view.
///
/// The wrapper is picked once from the OS, never from the appearance, so a style change never
/// re-parents the split tree. Add the split tree to `contentView`.
@MainActor
public final class KorePaneGlassContainerView: NSView {
    /// Add the split tree (the `KorePaneGlassHostView`s and dividers) here.
    public let contentView = NSView()
    private(set) var glassContainer: NSView?

    public override init(frame frameRect: NSRect = .zero) {
        super.init(frame: frameRect)
        commonInit()
    }

    public required init?(coder: NSCoder) {
        super.init(coder: coder)
        commonInit()
    }

    private func commonInit() {
        contentView.autoresizingMask = [.width, .height]
        if #available(macOS 26.0, *) {
            let container = NSGlassEffectContainerView(frame: bounds)
            container.spacing = 0
            container.autoresizingMask = [.width, .height]
            addSubview(container)
            contentView.frame = container.bounds
            container.contentView = contentView
            glassContainer = container
        } else {
            contentView.frame = bounds
            addSubview(contentView)
        }
    }
}
#endif
```

### 4.4 Sketch: iOS Bottom Sessions Dock

`Components/KoreSessionsDock.swift`:

```swift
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
```

### 4.5 Migration Path for Existing Kore Views
- Replace the hard-coded dark background `Color(red: 0.04, green: 0.045, blue: 0.055)` in `v2/apple/App/TerminalViewportView.swift` and the ad-hoc `.thinMaterial` / `.regularMaterial` capsules in `v2/apple/App/WorkspaceView.swift` and `TerminalViewportView.swift` with `KoreTheme` + `.koreGlassSurface`.
- On macOS, remove the quick-key row and `TerminalMetadataBar` that `PaneView` in `v2/apple/App/WorkspaceView.swift` draws below each terminal, so the whole pane below the header is the live terminal surface (matching Rex).
- Inject `KoreAppearanceStyle`, `KoreTheme`, `KorePaneDensity`, `KoreToolbarLayout`, and `KorePaneHeaderVisibility` at the `v2/apple/App/KoreApp.swift` root.

---

## 5. Pitfalls, Performance & Accessibility

### 5.1 GPU / Compositor Cost of Multiple Glass Views Over a Live Metal Terminal
**The Problem**: Each independent `NSGlassEffectView` / `.glassEffect(_:in:)` adds a backdrop capture and refraction/blur pass. In a terminal multiplexer with 4–9 concurrently streaming `CAMetalLayer` panes, unbatched glass views over or behind every pane cost WindowServer GPU time, can drop frames during scrollback, and drain battery.

**Official Apple Mitigations & Rex's Pattern**:
1. **Batch via `NSGlassEffectContainerView` with `spacing = 0` (`AK-Glass`) / `GlassEffectContainer` (`SUICore-mac`)**: `NSGlassEffectView.h` says the default spacing of zero "is sufficient for batch processing eligible glass effect views, while avoiding distortion and merging effects for other views in close proximity." Rex has a `SuperSplitGlassEffectContainerView` class (`specs/rex-mac-src/ui-strings.txt`); that it wraps the whole split tree with spacing 0 is unverified.
2. **Keep Terminal Content Opaque Unless Translucent Glass Is Requested** (Kore choice): When `windowTransparency == 0`, render the Metal terminal `CAMetalLayer` (`isOpaque = true`) with standard rounded corners and reserve Liquid Glass for chrome (sidebar, toolbar clusters, floating headers, Find Bar, Command Palette, Floating Taskbar). Attach `NSGlassEffectView` behind a pane only when transparency > 0 or Glass Pane Material (`PaneGlassMaterial`, the Glass option of Interface Style) is in effect: pass that as `KorePaneGlassHostView.wantsGlassBackdrop`. With glass attached, the terminal layer must be non-opaque and cleared with alpha 0, or the glass is fully covered while still costing backdrop and portal passes.
3. **Mount Floating Hover Headers Lazily**: In `On Hover` and `Hidden` header modes, do not keep invisible `opacity(0)` glass capsules alive over all panes. Insert the floating header view only for the hovered/revealed pane (using `.glassEffectTransition(.materialize)`), so idle panes run no refraction passes.
4. **Pause Off-Screen Panes & Throttle Live Resize**: Stream only visible panes in the active tab; pause subscriptions/redraws for hidden tabs/sessions, and throttle PTY rewrap during split divider drags (Rex's `LiveResizeRewrapThrottle`), so divider drags don't reallocate glass geometry every frame.
5. **Respect `NSGlassEffectView.contentView` Contract (`AK-Glass`)**: Never add direct subviews to `NSGlassEffectView` outside `contentView`; the header gives no z-order guarantee for them.

### 5.2 Glass-Over-Glass Anti-Pattern
**The Problem**: Nesting one `.glassEffect` or `NSGlassEffectView` inside another produces muddy double refraction, blown-out rims, illegible terminal text, and extra compositor cost.

**Mitigations**:
1. **Propagate `koreInsideGlassSurface`**: `KoreGlassSurfaceModifier` sets `.environment(\.koreInsideGlassSurface, true)` on its subtree in the glass, material and opaque cases, so any nested `.koreGlassSurface` call draws no backdrop in every mode, and `.koreGlassButton()` uses `.borderless` / `.borderedProminent` instead of a glass button style. Use `KoreGlassVariant.identity` (`Glass.identity`, `SUICore-mac`) when an inner view must opt out explicitly. (The spec previously attributed `noGlass` / `replacesGlass` states to Rex; neither string appears in the Rex research.)
2. **Concrete Non-Glass Inner Surfaces**:
   - **Active sidebar tab pill** inside the glass sidebar → flat tinted fill (`bg.rowSelected`), **not** glass.
   - **Command Palette search field & selected row** inside the glass `NSPanel` → flat tint fill, **not** glass.
   - **Always-visible pane header** inside a Glass Pane Material pane → `Glass.identity` / flat tint; only the **On Hover** floating header over an opaque Metal pane uses glass.
   - **Active segment inside iPhone Pane-Switcher Dock** → translucent white pill (`rgba(255,255,255,0.26)`), **not** nested glass.
3. **Suppress Duplicate Toolbar Capsules**: On macOS 26 / iOS 26 native toolbars, apply `.sharedBackgroundVisibility(.hidden)` (`SUI-mac`, `SUI-iOS`) or `UIBarButtonItem.hidesSharedBackground = true` (`UK-BarItem`) whenever a custom glass control (e.g., an already-styled search pill or status capsule) is placed inside a system toolbar.
4. **Separate Elevated Layers**: Floating panes (`FloatingWindowsContainerView`), Command Palette (`NSPanel`), and Popovers sit in distinct sibling z-layers above the workspace rather than inside a pane's `NSGlassEffectView.contentView`.

### 5.3 Accessibility (Reduce Transparency, Increase Contrast, Reduce Motion, VoiceOver)
| System Setting | Official SDK API | Required `KoreDesign` Behavior |
|---|---|---|
| **Reduce Transparency** | SwiftUI `@Environment(\.accessibilityReduceTransparency)`; AppKit `NSWorkspace.shared.accessibilityDisplayShouldReduceTransparency` + `NSWorkspace.accessibilityDisplayOptionsDidChangeNotification` (`AK-AX`); UIKit `UIAccessibility.isReduceTransparencyEnabled` (`UK-AX`) | `KoreResolvedAppearance` resolves to Classic with opaque surfaces: no `NSGlassEffectView`, `.glassEffect` or `NSVisualEffectView`; render opaque `theme.cardBackground` / `theme.paneBackground` with crisp `0.5–1pt` borders. `KorePaneGlassHostView` re-evaluates on the notification and fills its layer with `fillColor` at alpha 1. |
| **Increase Contrast** | SwiftUI `@Environment(\.colorSchemeContrast)` (`.increased`, `SUICore-mac`); AppKit `NSWorkspace.shared.accessibilityDisplayShouldIncreaseContrast` (`AK-AX`); UIKit `UIAccessibility.isDarkerSystemColorsEnabled` (`UK-AX`) | Add `1pt` high-contrast strokes around glass capsules, pane cards, and selected sidebar pills; raise terminal minimum contrast ratio; disable translucent tint wash on pane headers. Rex has an `Improve Text Contrast` setting and `RaisedTextContrastNotice`; whether they follow the system Increase Contrast setting is unverified. |
| **Reduce Motion** | SwiftUI `@Environment(\.accessibilityReduceMotion)`; AppKit `NSWorkspace.shared.accessibilityDisplayShouldReduceMotion` (`AK-AX`); UIKit `UIAccessibility.isReduceMotionEnabled` (`UK-AX`) | Force `KoreAnimationStyle` to `.off` (matching Rex), replace `.glassEffectTransition(.matchedGeometry)` with `.glassEffectTransition(.identity)` (`SUICore-mac`), and disable `Animate Blocked Tabs` (matching Rex) and `Animate Active Pane Highlight` (unverified for Rex). |
| **Differentiate Without Color** | SwiftUI `@Environment(\.accessibilityDifferentiateWithoutColor)`; AppKit `accessibilityDisplayShouldDifferentiateWithoutColor` (`AK-AX`); UIKit `UIAccessibility.shouldDifferentiateWithoutColor` (`UK-AX`) | Pair every status color dot (`Blocked`, `Error`, `Done`, unread) with an explicit glyph/text capsule (e.g., `Blocked` pill, checkmark, exclamation mark) so state is never conveyed by color alone. |
| **VoiceOver & Terminal Accessibility** | `NSAccessibilityElement` / `NSAccessibilityNavigableStaticText` (`AppKit.framework/Headers/NSAccessibilityProtocols.h`); `UIAccessibility` (`UK-AX`) | Expose pane cards, split dividers, floating header actions, and sidebar rows with explicit roles and move actions (mirroring Rex's `SuperSplitAccessibility` / `SuperSplitPaneMoveAccessibilityActions`). Exposing live scrollback text to VoiceOver is a Kore requirement; the research lists it as a gap, not as Rex behavior. |

### 5.4 Inactive Window State & OS Version Drift
- **Inactive Window Appearance**: Observe `@Environment(\.appearsActive)` in SwiftUI and `NSWindow.didBecomeKeyNotification` / `didResignKeyNotification` in AppKit (Rex has `MaterialWindowActivity` / `WindowFamilyActivityTracker` classes). When `Use system appearance when inactive` is enabled, neutralize custom `tintColor` on `NSGlassEffectView` (or set `NSVisualEffectView.state = .followsWindowActiveState` in Classic mode) and dim the active pane focus border. The Rex research marks this dimming behavior as inferred.
- **macOS 26 vs macOS 27 Interactivity Gap**: `Glass.interactive(_:)` (`SUICore-mac`) and `UIGlassEffect.isInteractive` (`UK-Glass`) ship in **OS 26.0**, whereas AppKit's `NSGlassEffectView.effectIsInteractive` ships in **macOS 27.0** (`AK-Glass`). Keep interactive buttons and capsules in SwiftUI (`.glassEffect(.regular.interactive(), in:)` or `.buttonStyle(.glass)`) hosted via `NSHostingView`, and reserve `NSGlassEffectView` for non-interactive AppKit backdrops (sidebar, tiled panes, floating pane bodies), gating `effectIsInteractive` behind `if #available(macOS 27.0, *)`.
- **SwiftUI `26.1` Constructor Trap**: `GlassButtonStyle(.regular.tint(...))` needs `#available(macOS 26.1, iOS 26.1, *)`; a probe compiled for iOS 26.0 fails with "'init(_:)' is only available in iOS 26.1 or newer". Use the `26.0` static factory `.buttonStyle(.glass(.regular.tint(...)))` (`SUI-mac`, `SUI-iOS`) instead.

---

## 6. Verification Log

The first draft of this document was checked against the SDK and the Rex research. Corrections made in place:

- **SDK signatures, names and availability**:
  - `ToolbarOverflowMenu` is iOS 27.0 only and unavailable on macOS (`SUI-mac`, `SUI-iOS`); it was listed as 27.0 on both.
  - `RoundedBorderTextFieldStyle` is not deprecated on macOS 26. It carries `deprecated: 100000.0`, a future deprecation that produces no warning (`SUI-mac`).
  - `ToolbarMinimizationBehavior.onScrollDown` / `.onScrollUp` / `.never` are unavailable on macOS (`SUI-mac`).
  - `UIGlassContainerEffect` has no `init(spacing:)`; create it with `UIGlassContainerEffect()` and set `spacing` (`UK-Glass`; the probe fails with "argument passed to call that takes no arguments").
  - `Color(hex:)` is not a SwiftUI API; the doc now uses `KoreDesign`'s `Color(koreHex:)`. `List(.insetGrouped)` and `padding(.horizontal, 8, .vertical, 2)` are not valid SwiftUI; they now read `.listStyle(.insetGrouped)` and `.padding(.horizontal, 8).padding(.vertical, 2)`.
  - The Swift name of `UIBarButtonItem.paddingRemoved` is `isPaddingRemoved` (`UK-BarItem`; confirmed by a compiler rename error).
  - The four-corner `ConcentricRectangle` initializer has no `isUniform` parameter (`SUICore-mac`).
  - `GlassEffectContainer`, `safeAreaBar` and `tabViewBottomAccessory` take `@ContentBuilder` closures, a typealias of `ViewBuilder` (`SUICore-mac`).
  - `sharedBackgroundVisibility(_:)` is unavailable on tvOS, watchOS and visionOS, and also exists on `CustomizableToolbarContent` (`SUI-mac`).
  - `.macOS(.v15)` / `.iOS(.v26)` in `Package.swift` need tools 6.0 / 6.2 (`PD`). The manifest is `swift-tools-version: 6.2`, so it uses them directly. (An earlier draft wrongly said the manifest was 5.9 and the Xcode project targeted 14.0 / 18.0.)
  - `NSToolbarItem.style` / `backgroundTintColor` are also `ios(26.0)`, for Mac Catalyst (`AK-Toolbar`).
- **Code**:
  - `KoreTheme.merinoLight` was referenced but never defined. This was the only compile error.
  - `KorePaneGlassHostView` had no initializer, so its backdrop and content were never attached until `appearanceStyle` changed.
  - The view did not observe Reduce Transparency changes, which §5.3 requires.
  - It left a stale layer background when switching modes.
  - `koreGlassButton` used glass even in Classic mode and under Reduce Transparency, and dropped the tint on the Classic non-prominent path.
  - The `koreSafeAreaBar` fallback turned `spacing: nil` (system default) into `0`.
  - `paneGlassTint` clamped to `0.92`, while §3.1 says `0.88`.
- **Review fixes** (each covered by `KoreDesignTests`):
  - `KorePaneGlassHostView` rebuilt its tree on every accessibility notification and every `appearanceStyle` assignment. It called `removeFromSuperview` on the content, which detached the Metal view from the window and moved first responder to the `NSWindow`. It now returns early when the resolved backdrop is unchanged and moves the content in place on a real change.
  - It put `NSGlassEffectView` behind an opaque `CAMetalLayer`, so the glass ran backdrop and portal passes but was never visible. Glass now needs `wantsGlassBackdrop`, and makes the hosted layer non-opaque and clear.
  - Its Reduce Transparency path set no background when `tintColor` was `nil`. The fill is now a required `fillColor` drawn at alpha 1.
  - Classic panes used `NSVisualEffectView` (`.hudWindow`, `.behindWindow`), which is a dark HUD material that shows the desktop. They now use a theme fill and hairline, as in Rex.
  - The host layer kept `cornerRadius` and `masksToBounds` after leaving the opaque path.
  - `koreGlassButton` ignored `koreInsideGlassSurface`, and only the glass case of `koreGlassSurface` set it.
  - Glass Pane Material and window transparency were theme fields. They are now derived from Interface Style and stored in `KoreAdvancedAppearance`.
  - The sessions dock used an `8pt` bottom offset and was not anchored through `koreSafeAreaBar`.
- **Rex claims**: these symbols do not appear in the Rex research and were removed or replaced: `paneLiquidGlass` (real: `PaneGlassMaterial`, "Glass Pane Material"), `glassMergeSpacingFactor`, `paneGlassContainerView` (real: `SuperSplitGlassEffectContainerView`), `noGlass`, `replacesGlass`, and the `inactivePaneContentOpacity` / `inactivePaneSurfaceOpacity` keys (real: setting titles). Unsupported macOS measurements, dark colors, typography, defaults and behaviors are marked (unverified). Values that differ from the research were corrected: sheet detent ~33%, iPad selected-row radius 12–14pt, and the macOS settings sidebar (AppKit `SettingsSidebarViewController`).
- **Kore repo facts**: the hard-coded terminal color lives in `TerminalViewportView.swift`, not `WorkspaceView.swift`. The quick-key and metadata rows live in `PaneView` in `WorkspaceView.swift`, not under `#if os(macOS)` in `TerminalViewportView.swift`.
