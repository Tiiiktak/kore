import SwiftUI
#if os(macOS)
import AppKit
#endif

// MARK: - Canonical Motion Tokens (Apple HIG Motion)

/// Canonical spring & timing curves for Kore across macOS and iOS.
///
/// Follows Apple HIG (`motion.md`): brief, purposeful, cancellable, and
/// automatically disabled when `accessibilityReduceMotion` is enabled.
enum KoreMotion {
    /// Crisp tactile response for tabs, pills, buttons, and rolling numbers.
    static let snappy = Animation.spring(duration: 0.22, bounce: 0.08)
    /// Fluid, zero-overshoot motion for sidebars, sheets, and layout transitions.
    static let smooth = Animation.spring(duration: 0.30, bounce: 0.0)
    /// Instant micro-feedback for press states and icon swaps.
    static let quick = Animation.spring(duration: 0.14, bounce: 0.04)
    /// Calm, measured cadence for staggered cards and large workspace reveals.
    static let gentle = Animation.spring(duration: 0.38, bounce: 0.0)
    /// Zero-overshoot ease for hover surface highlights.
    static let hover = Animation.easeOut(duration: 0.12)

    static func resolved(_ animation: Animation, reduceMotion: Bool) -> Animation? {
        reduceMotion ? nil : animation
    }
}

private struct KoreReduceMotionAnimationModifier<V: Equatable>: ViewModifier {
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    let animation: Animation
    let value: V

    func body(content: Content) -> some View {
        content.animation(reduceMotion ? nil : animation, value: value)
    }
}

extension View {
    /// Applies `animation` for `value` changes while automatically respecting
    /// `@Environment(\.accessibilityReduceMotion)`.
    func koreAnimation<V: Equatable>(_ animation: Animation, value: V) -> some View {
        modifier(KoreReduceMotionAnimationModifier(animation: animation, value: value))
    }
}

// MARK: - Hover Pointer Cursor (macOS)

private struct KorePointerCursorModifier: ViewModifier {
    let enabled: Bool
    @State private var isHovering = false

    func body(content: Content) -> some View {
        #if os(macOS)
        content
            .onHover { hovering in
                guard enabled else { return }
                if hovering && !isHovering {
                    isHovering = true
                    NSCursor.pointingHand.push()
                } else if !hovering && isHovering {
                    isHovering = false
                    NSCursor.pop()
                }
            }
            .onDisappear {
                if isHovering {
                    isHovering = false
                    NSCursor.pop()
                }
            }
        #else
        content
        #endif
    }
}

extension View {
    /// Shows the standard pointing-hand cursor on macOS while hovering interactive controls.
    func korePointerCursor(_ enabled: Bool = true) -> some View {
        modifier(KorePointerCursorModifier(enabled: enabled))
    }
}

// MARK: - Hover Icon Button Style

/// Apple HIG icon button style with instant `.onHover` highlight, tactile press scale,
/// and guaranteed platform hit targets (`>= 28×28pt` macOS, `>= 44×44pt` iOS).
struct KoreHoverIconButtonStyle: ButtonStyle {
    var size: CGFloat? = nil
    var cornerRadius: CGFloat = 7
    var isActive: Bool = false
    var activeTint: Color = .accentColor
    var isDestructive: Bool = false
    var showsPointerCursor: Bool = false

    private var resolvedSize: CGFloat {
        if let size {
            #if os(macOS)
            return max(28, size)
            #else
            return max(44, size)
            #endif
        }
        #if os(macOS)
        return 28
        #else
        return 44
        #endif
    }

    func makeBody(configuration: Configuration) -> some View {
        KoreHoverIconButtonBody(
            configuration: configuration,
            size: resolvedSize,
            cornerRadius: cornerRadius,
            isActive: isActive,
            activeTint: activeTint,
            isDestructive: isDestructive,
            showsPointerCursor: showsPointerCursor
        )
    }
}

private struct KoreHoverIconButtonBody: View {
    @Environment(\.colorScheme) private var scheme
    @Environment(\.isEnabled) private var isEnabled
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    let configuration: ButtonStyle.Configuration
    let size: CGFloat
    let cornerRadius: CGFloat
    let isActive: Bool
    let activeTint: Color
    let isDestructive: Bool
    let showsPointerCursor: Bool

    @State private var isHovered = false

    private var backgroundFill: Color {
        guard isEnabled else { return .clear }
        if isActive {
            return activeTint.opacity(isHovered ? (scheme == .dark ? 0.28 : 0.20) : (scheme == .dark ? 0.20 : 0.14))
        }
        if configuration.isPressed {
            if isDestructive { return Color.red.opacity(scheme == .dark ? 0.24 : 0.16) }
            return scheme == .dark ? Color.white.opacity(0.14) : Color.black.opacity(0.10)
        }
        if isHovered {
            if isDestructive { return Color.red.opacity(scheme == .dark ? 0.16 : 0.11) }
            return scheme == .dark ? Color.white.opacity(0.09) : Color.black.opacity(0.06)
        }
        return .clear
    }

    private var foregroundColor: Color {
        if !isEnabled { return .secondary.opacity(0.45) }
        if isActive { return activeTint }
        if isDestructive && (isHovered || configuration.isPressed) { return .red }
        if isHovered || configuration.isPressed { return .primary }
        return .secondary
    }

    var body: some View {
        configuration.label
            .foregroundStyle(foregroundColor)
            .frame(minWidth: size, minHeight: size)
            .background(
                RoundedRectangle(cornerRadius: cornerRadius, style: .continuous)
                    .fill(backgroundFill)
            )
            .contentShape(RoundedRectangle(cornerRadius: cornerRadius, style: .continuous))
            .scaleEffect(configuration.isPressed && isEnabled ? 0.95 : 1.0)
            .opacity(configuration.isPressed && isEnabled ? 0.84 : 1.0)
            .animation(reduceMotion ? nil : KoreMotion.quick, value: configuration.isPressed)
            .animation(reduceMotion ? nil : KoreMotion.hover, value: isHovered)
            .onHover { isHovered = $0 }
            .korePointerCursor(showsPointerCursor && isEnabled)
    }
}

extension ButtonStyle where Self == KoreHoverIconButtonStyle {
    static func koreHoverIcon(
        size: CGFloat? = nil,
        cornerRadius: CGFloat = 7,
        isActive: Bool = false,
        activeTint: Color = .accentColor,
        isDestructive: Bool = false,
        showsPointerCursor: Bool = false
    ) -> KoreHoverIconButtonStyle {
        KoreHoverIconButtonStyle(
            size: size,
            cornerRadius: cornerRadius,
            isActive: isActive,
            activeTint: activeTint,
            isDestructive: isDestructive,
            showsPointerCursor: showsPointerCursor
        )
    }
}

// MARK: - Interactive Row Style (Sidebar, Lists, Menus)

/// Interactive row button style with instant hover fill, tactile press compression,
/// and crisp selected appearance. Never uses scale on hover (HIG `pointing-devices.md`).
struct KoreInteractiveRowStyle: ButtonStyle {
    var isSelected: Bool = false
    var cornerRadius: CGFloat = 8
    var tint: Color = .accentColor
    var horizontalPadding: CGFloat = 8
    var verticalPadding: CGFloat = 5

    func makeBody(configuration: Configuration) -> some View {
        KoreInteractiveRowBody(
            configuration: configuration,
            isSelected: isSelected,
            cornerRadius: cornerRadius,
            tint: tint,
            horizontalPadding: horizontalPadding,
            verticalPadding: verticalPadding
        )
    }
}

private struct KoreInteractiveRowBody: View {
    @Environment(\.colorScheme) private var scheme
    @Environment(\.isEnabled) private var isEnabled
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    let configuration: ButtonStyle.Configuration
    let isSelected: Bool
    let cornerRadius: CGFloat
    let tint: Color
    let horizontalPadding: CGFloat
    let verticalPadding: CGFloat

    @State private var isHovered = false

    private var fillColor: Color {
        if isSelected {
            return tint.opacity(isHovered ? (scheme == .dark ? 0.24 : 0.18) : (scheme == .dark ? 0.18 : 0.13))
        }
        guard isEnabled else { return .clear }
        if configuration.isPressed {
            return scheme == .dark ? Color.white.opacity(0.11) : Color.black.opacity(0.08)
        }
        if isHovered {
            return scheme == .dark ? Color.white.opacity(0.065) : Color.black.opacity(0.045)
        }
        return .clear
    }

    var body: some View {
        configuration.label
            .padding(.horizontal, horizontalPadding)
            .padding(.vertical, verticalPadding)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(
                RoundedRectangle(cornerRadius: cornerRadius, style: .continuous)
                    .fill(fillColor)
            )
            .contentShape(RoundedRectangle(cornerRadius: cornerRadius, style: .continuous))
            .scaleEffect(configuration.isPressed && isEnabled ? 0.985 : 1.0)
            .opacity(configuration.isPressed && isEnabled ? 0.88 : (isEnabled ? 1.0 : 0.5))
            .animation(reduceMotion ? nil : KoreMotion.quick, value: configuration.isPressed)
            .animation(reduceMotion ? nil : KoreMotion.hover, value: isHovered)
            .onHover { isHovered = $0 }
    }
}

extension ButtonStyle where Self == KoreInteractiveRowStyle {
    static func koreInteractiveRow(
        isSelected: Bool = false,
        cornerRadius: CGFloat = 8,
        tint: Color = .accentColor,
        horizontalPadding: CGFloat = 8,
        verticalPadding: CGFloat = 5
    ) -> KoreInteractiveRowStyle {
        KoreInteractiveRowStyle(
            isSelected: isSelected,
            cornerRadius: cornerRadius,
            tint: tint,
            horizontalPadding: horizontalPadding,
            verticalPadding: verticalPadding
        )
    }
}

/// ViewModifier variant of `KoreInteractiveRowStyle` for rows that manage their own
/// tap/context-menu gestures or external `matchedGeometryEffect` selection pills.
struct KoreInteractiveRowHoverModifier: ViewModifier {
    @Environment(\.colorScheme) private var scheme
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    let isSelected: Bool
    let cornerRadius: CGFloat
    var showsSelectedFill: Bool = true
    var tint: Color = .accentColor

    @State private var isHovered = false

    private var fillColor: Color {
        if isSelected && showsSelectedFill {
            return tint.opacity(isHovered ? (scheme == .dark ? 0.24 : 0.18) : (scheme == .dark ? 0.18 : 0.13))
        }
        if isHovered {
            return scheme == .dark ? Color.white.opacity(0.065) : Color.black.opacity(0.045)
        }
        return .clear
    }

    func body(content: Content) -> some View {
        content
            .background(
                RoundedRectangle(cornerRadius: cornerRadius, style: .continuous)
                    .fill(fillColor)
            )
            .contentShape(RoundedRectangle(cornerRadius: cornerRadius, style: .continuous))
            .animation(reduceMotion ? nil : KoreMotion.hover, value: isHovered)
            .onHover { isHovered = $0 }
    }
}

extension View {
    func koreInteractiveRow(
        isSelected: Bool = false,
        cornerRadius: CGFloat = 8,
        showsSelectedFill: Bool = true,
        tint: Color = .accentColor
    ) -> some View {
        modifier(KoreInteractiveRowHoverModifier(
            isSelected: isSelected,
            cornerRadius: cornerRadius,
            showsSelectedFill: showsSelectedFill,
            tint: tint
        ))
    }
}

// MARK: - Capsule Button Style

/// Sleek Apple HIG capsule button style with instant hover feedback, tactile press
/// compression (`0.97`), and restrained color prominence variants.
struct KoreCapsuleButtonStyle: ButtonStyle {
    enum Prominence {
        case quiet
        case bordered
        case prominent
        case destructive
    }

    var prominence: Prominence = .bordered
    var tint: Color = .accentColor
    var controlHeight: CGFloat? = nil
    var horizontalPadding: CGFloat = 12

    private var resolvedHeight: CGFloat {
        if let controlHeight {
            #if os(macOS)
            return max(28, controlHeight)
            #else
            return max(44, controlHeight)
            #endif
        }
        #if os(macOS)
        return 28
        #else
        return 44
        #endif
    }

    func makeBody(configuration: Configuration) -> some View {
        KoreCapsuleButtonBody(
            configuration: configuration,
            prominence: prominence,
            tint: tint,
            height: resolvedHeight,
            horizontalPadding: horizontalPadding
        )
    }
}

private struct KoreCapsuleButtonBody: View {
    @Environment(\.colorScheme) private var scheme
    @Environment(\.isEnabled) private var isEnabled
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    let configuration: ButtonStyle.Configuration
    let prominence: KoreCapsuleButtonStyle.Prominence
    let tint: Color
    let height: CGFloat
    let horizontalPadding: CGFloat

    @State private var isHovered = false

    private var backgroundFill: Color {
        switch prominence {
        case .quiet:
            if configuration.isPressed {
                return scheme == .dark ? Color.white.opacity(0.14) : Color.black.opacity(0.09)
            }
            if isHovered {
                return scheme == .dark ? Color.white.opacity(0.08) : Color.black.opacity(0.05)
            }
            return .clear
        case .bordered:
            if configuration.isPressed {
                return scheme == .dark ? Color.white.opacity(0.16) : Color.black.opacity(0.10)
            }
            if isHovered {
                return scheme == .dark ? Color.white.opacity(0.11) : Color.black.opacity(0.065)
            }
            return scheme == .dark ? Color.white.opacity(0.06) : Color.black.opacity(0.035)
        case .prominent:
            if configuration.isPressed { return tint.opacity(0.78) }
            if isHovered { return tint.opacity(0.92) }
            return tint
        case .destructive:
            if configuration.isPressed { return Color.red.opacity(scheme == .dark ? 0.30 : 0.20) }
            if isHovered { return Color.red.opacity(scheme == .dark ? 0.22 : 0.14) }
            return Color.red.opacity(scheme == .dark ? 0.14 : 0.09)
        }
    }

    private var strokeColor: Color {
        switch prominence {
        case .quiet:
            return .clear
        case .bordered:
            return scheme == .dark ? Color.white.opacity(isHovered ? 0.18 : 0.10) : Color.black.opacity(isHovered ? 0.14 : 0.08)
        case .prominent:
            return Color.white.opacity(0.14)
        case .destructive:
            return Color.red.opacity(isHovered ? 0.35 : 0.20)
        }
    }

    private var labelColor: Color {
        switch prominence {
        case .quiet:
            return isHovered || configuration.isPressed ? .primary : .secondary
        case .bordered:
            return .primary
        case .prominent:
            return .white
        case .destructive:
            return .red
        }
    }

    var body: some View {
        configuration.label
            .foregroundStyle(labelColor)
            .padding(.horizontal, horizontalPadding)
            .frame(minHeight: height)
            .background(Capsule().fill(backgroundFill))
            .overlay(Capsule().strokeBorder(strokeColor, lineWidth: 0.5))
            .contentShape(Capsule())
            .scaleEffect(configuration.isPressed && isEnabled ? 0.97 : 1.0)
            .opacity(isEnabled ? (configuration.isPressed ? 0.88 : 1.0) : 0.45)
            .animation(reduceMotion ? nil : KoreMotion.quick, value: configuration.isPressed)
            .animation(reduceMotion ? nil : KoreMotion.hover, value: isHovered)
            .onHover { isHovered = $0 }
    }
}

extension ButtonStyle where Self == KoreCapsuleButtonStyle {
    static func koreCapsule(
        _ prominence: KoreCapsuleButtonStyle.Prominence = .bordered,
        tint: Color = .accentColor,
        height: CGFloat? = nil,
        horizontalPadding: CGFloat = 12
    ) -> KoreCapsuleButtonStyle {
        KoreCapsuleButtonStyle(
            prominence: prominence,
            tint: tint,
            controlHeight: height,
            horizontalPadding: horizontalPadding
        )
    }
}

// MARK: - Staggered Appearance Modifier (错峰动画)

/// Subtle staggered entrance animation for cards, list rows, and popover items.
/// Uses 25–35ms per-item stagger capped at 240ms, and disables motion immediately
/// under `accessibilityReduceMotion`.
struct KoreStaggeredAppearanceModifier: ViewModifier {
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    let index: Int
    var stepMilliseconds: Int = 30
    var maxDelayMilliseconds: Int = 240
    var offsetY: CGFloat = 6

    @State private var appeared = false

    private var delaySeconds: Double {
        let clampedStep = max(0, stepMilliseconds)
        let clampedIndex = max(0, index)
        let ms = min(maxDelayMilliseconds, clampedIndex * clampedStep)
        return Double(ms) / 1000.0
    }

    func body(content: Content) -> some View {
        let visible = reduceMotion || appeared
        content
            .opacity(visible ? 1 : 0)
            .offset(y: visible ? 0 : offsetY)
            .onAppear {
                guard !appeared else { return }
                if reduceMotion {
                    appeared = true
                } else {
                    withAnimation(KoreMotion.smooth.delay(delaySeconds)) {
                        appeared = true
                    }
                }
            }
    }
}

extension View {
    /// Applies a subtle staggered entrance (错峰动画: default 30ms/item, capped at 240ms).
    func koreStaggeredAppearance(
        index: Int,
        stepMs: Int = 30,
        maxDelayMs: Int = 240,
        offsetY: CGFloat = 6
    ) -> some View {
        modifier(KoreStaggeredAppearanceModifier(
            index: index,
            stepMilliseconds: stepMs,
            maxDelayMilliseconds: maxDelayMs,
            offsetY: offsetY
        ))
    }
}

// MARK: - Rolling Number View & Modifier (数字滚动)

private struct KoreNumericTextModifier: ViewModifier {
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    let numericValue: Double

    func body(content: Content) -> some View {
        content
            .monospacedDigit()
            .contentTransition(reduceMotion ? .identity : .numericText(value: numericValue))
            .animation(reduceMotion ? nil : KoreMotion.snappy, value: numericValue)
    }
}

extension View {
    /// Applies Apple's native rolling-digit numeric transition (`contentTransition(.numericText(value:))`)
    /// with monospaced digits and snappy spring motion, respecting `accessibilityReduceMotion`.
    func koreNumericText(value: Double) -> some View {
        modifier(KoreNumericTextModifier(numericValue: value))
    }

    func koreNumericText(value: Int) -> some View {
        modifier(KoreNumericTextModifier(numericValue: Double(value)))
    }
}

/// Ready-to-use rolling numeric text view (数字滚动) for telemetry metrics, counters,
/// RTT latency, font size, and match indices.
struct KoreRollingNumberView: View {
    let value: Double
    let text: String

    init(value: Int, prefix: String = "", suffix: String = "") {
        self.value = Double(value)
        self.text = "\(prefix)\(value)\(suffix)"
    }

    init(value: Double, format: String = "%.0f", prefix: String = "", suffix: String = "") {
        self.value = value
        self.text = "\(prefix)\(String(format: format, value))\(suffix)"
    }

    init(value: Double, text: String) {
        self.value = value
        self.text = text
    }

    var body: some View {
        Text(text)
            .koreNumericText(value: value)
    }
}

// MARK: - Frosted Floating Hover Tooltip Card (Rex Style)

/// Sleek frosted floating hover tooltip card (matching Rex's crisp hover popover style:
/// title + optional status indicator + optional monospace subtitle/cwd).
///
/// Renders non-hit-testing in an overlay with a brief cancellable hover delay so it
/// never causes layout jitter or intercepts clicks.
struct KoreHoverTooltipModifier: ViewModifier {
    @Environment(\.colorScheme) private var scheme
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    let title: String
    var status: String? = nil
    var statusColor: Color = .secondary
    var subtitle: String? = nil
    var alignment: Alignment = .bottom
    var delay: TimeInterval = 0.26

    @State private var isPresented = false
    @State private var hoverTask: Task<Void, Never>?

    func body(content: Content) -> some View {
        #if os(macOS)
        content
            .onHover { hovering in
                hoverTask?.cancel()
                hoverTask = nil
                if hovering {
                    let waitNanos = UInt64(max(0, delay) * 1_000_000_000)
                    hoverTask = Task { @MainActor in
                        if waitNanos > 0 {
                            try? await Task.sleep(nanoseconds: waitNanos)
                        }
                        guard !Task.isCancelled else { return }
                        withAnimation(KoreMotion.resolved(KoreMotion.quick, reduceMotion: reduceMotion)) {
                            isPresented = true
                        }
                    }
                } else if isPresented {
                    withAnimation(KoreMotion.resolved(KoreMotion.hover, reduceMotion: reduceMotion)) {
                        isPresented = false
                    }
                }
            }
            .onDisappear {
                hoverTask?.cancel()
                hoverTask = nil
                isPresented = false
            }
            .overlay(alignment: alignment) {
                if isPresented {
                    tooltipCard
                        .offset(y: alignment == .top || alignment == .topLeading || alignment == .topTrailing ? -36 : 36)
                        .transition(
                            reduceMotion
                                ? .opacity
                                : .opacity.combined(with: .scale(scale: 0.96, anchor: alignment == .top ? .bottom : .top))
                        )
                        .allowsHitTesting(false)
                        .zIndex(999)
                }
            }
        #else
        content
        #endif
    }

    private var tooltipCard: some View {
        VStack(alignment: .leading, spacing: 3) {
            HStack(spacing: 6) {
                Text(title)
                    .font(.system(size: 12, weight: .semibold))
                    .foregroundStyle(.primary)
                    .lineLimit(1)

                if let status, !status.isEmpty {
                    HStack(spacing: 4) {
                        Circle()
                            .fill(statusColor)
                            .frame(width: 6, height: 6)
                        Text(status)
                            .font(.system(size: 10.5, weight: .medium))
                            .foregroundStyle(.secondary)
                    }
                    .padding(.horizontal, 6)
                    .padding(.vertical, 2)
                    .background(
                        Capsule().fill(scheme == .dark ? Color.white.opacity(0.08) : Color.black.opacity(0.055))
                    )
                }
            }

            if let subtitle, !subtitle.isEmpty {
                Text(subtitle)
                    .font(.system(size: 10.5, design: .monospaced))
                    .foregroundStyle(.secondary)
                    .lineLimit(1)
                    .truncationMode(.middle)
            }
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 7)
        .fixedSize(horizontal: true, vertical: true)
        .background(.regularMaterial, in: RoundedRectangle(cornerRadius: 10, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 10, style: .continuous)
                .strokeBorder(
                    scheme == .dark ? Color.white.opacity(0.14) : Color.black.opacity(0.10),
                    lineWidth: 0.5
                )
        )
        .shadow(color: .black.opacity(scheme == .dark ? 0.36 : 0.14), radius: 12, y: 4)
    }
}

extension View {
    /// Attaches a sleek Rex-style frosted floating hover tooltip card on macOS.
    func koreHoverTooltip(
        title: String,
        status: String? = nil,
        statusColor: Color = .secondary,
        subtitle: String? = nil,
        alignment: Alignment = .bottom,
        delay: TimeInterval = 0.26
    ) -> some View {
        modifier(KoreHoverTooltipModifier(
            title: title,
            status: status,
            statusColor: statusColor,
            subtitle: subtitle,
            alignment: alignment,
            delay: delay
        ))
    }
}
