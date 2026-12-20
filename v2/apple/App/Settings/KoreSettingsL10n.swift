import Foundation
import SwiftUI
import KoreDesign

// MARK: - Live Bilingual i18n Store (`zh-Hans` + `en`, zero-restart)

/// User-selectable interface language persisted under `kore.app.language`.
enum SettingsLanguageOption: String, CaseIterable, Identifiable, Sendable {
    case system = "system"
    case zhHans = "zh-Hans"
    case en = "en"

    var id: String { rawValue }

    var titleKey: String {
        switch self {
        case .system: return "settings.general.language.system"
        case .zhHans: return "settings.general.language.zh_hans"
        case .en: return "settings.general.language.en"
        }
    }
}

/// Live language store backed by `UserDefaults` (`kore.app.language`) and `.lproj/Settings.strings`.
/// Changing `language` immediately re-renders all observing Settings, Host, and Share views
/// without restarting the app, and interoperates with `KoreLocalizationStore` via the shared
/// `kore.app.language` UserDefaults key and notification.
@MainActor
final class SettingsLanguageStore: ObservableObject {
    static let shared = SettingsLanguageStore()
    static let defaultsKey = "kore.app.language"
    static let didChangeNotification = Notification.Name("kore.app.language.changed")

    @Published var language: SettingsLanguageOption {
        didSet {
            guard oldValue != language else { return }
            UserDefaults.standard.set(language.rawValue, forKey: Self.defaultsKey)
            rebuildBundleCache()
            if let appLang = KoreAppLanguage(rawValue: language.rawValue),
               KoreLocalizationStore.shared.language != appLang {
                KoreLocalizationStore.shared.language = appLang
            }
            NotificationCenter.default.post(name: Self.didChangeNotification, object: language.rawValue)
        }
    }

    /// Optional hook allowing `KoreLocalizationStore` on integration merge to synchronize changes.
    var onExternalLanguageSync: ((String) -> Void)?

    private var activeBundle: Bundle = .main
    private var enBundle: Bundle = .main
    private var zhBundle: Bundle = .main
    private var defaultsObserver: NSObjectProtocol?

    private init() {
        let raw = UserDefaults.standard.string(forKey: Self.defaultsKey) ?? SettingsLanguageOption.system.rawValue
        self.language = SettingsLanguageOption(rawValue: raw) ?? .system
        self.enBundle = Self.resolveBundle(forLanguageCode: "en")
        self.zhBundle = Self.resolveBundle(forLanguageCode: "zh-Hans")
        self.activeBundle = Self.resolveBundle(forLanguageCode: Self.resolveCode(for: self.language))

        defaultsObserver = NotificationCenter.default.addObserver(
            forName: UserDefaults.didChangeNotification,
            object: UserDefaults.standard,
            queue: .main
        ) { [weak self] _ in
            MainActor.assumeIsolated {
                self?.syncFromDefaultsIfNeeded()
            }
        }
    }

    var resolvedLanguageCode: String {
        Self.resolveCode(for: language)
    }

    var effectiveLocale: Locale {
        Locale(identifier: resolvedLanguageCode)
    }

    var isChinese: Bool {
        resolvedLanguageCode.hasPrefix("zh")
    }

    func setLanguage(_ next: SettingsLanguageOption) {
        language = next
        onExternalLanguageSync?(next.rawValue)
    }

    func syncFromDefaultsIfNeeded() {
        let raw = UserDefaults.standard.string(forKey: Self.defaultsKey) ?? SettingsLanguageOption.system.rawValue
        let option = SettingsLanguageOption(rawValue: raw) ?? .system
        if option != language {
            language = option
        }
    }

    func localized(_ key: String, fallback: String? = nil) -> String {
        // Subscribe any SwiftUI View reading SettingsL10n.tr(...) to @Observable KoreLocalizationStore
        // so language switches re-render every view immediately even without @ObservedObject.
        _ = KoreLocalizationStore.shared.resolvedLanguageCode
        let missingSentinel = "__KORE_L10N_MISSING__"
        let result = activeBundle.localizedString(forKey: key, value: missingSentinel, table: "Settings")
        if result != missingSentinel {
            return result
        }
        let enFallback = enBundle.localizedString(forKey: key, value: missingSentinel, table: "Settings")
        if enFallback != missingSentinel {
            return enFallback
        }
        return fallback ?? key
    }

    func localizedBothLanguages(_ key: String) -> (zh: String, en: String) {
        let missingSentinel = "__KORE_L10N_MISSING__"
        let zhVal = zhBundle.localizedString(forKey: key, value: missingSentinel, table: "Settings")
        let enVal = enBundle.localizedString(forKey: key, value: missingSentinel, table: "Settings")
        return (
            zh: zhVal == missingSentinel ? "" : zhVal,
            en: enVal == missingSentinel ? "" : enVal
        )
    }

    private func rebuildBundleCache() {
        activeBundle = Self.resolveBundle(forLanguageCode: resolvedLanguageCode)
    }

    private static func resolveCode(for option: SettingsLanguageOption) -> String {
        switch option {
        case .zhHans:
            return "zh-Hans"
        case .en:
            return "en"
        case .system:
            let preferred = Locale.preferredLanguages.first ?? "en"
            return preferred.lowercased().hasPrefix("zh") ? "zh-Hans" : "en"
        }
    }

    private static func resolveBundle(forLanguageCode code: String) -> Bundle {
        if let path = Bundle.main.path(forResource: code, ofType: "lproj"),
           let bundle = Bundle(path: path) {
            return bundle
        }
        if code == "zh-Hans",
           let path = Bundle.main.path(forResource: "zh_CN", ofType: "lproj"),
           let bundle = Bundle(path: path) {
            return bundle
        }
        return .main
    }
}

/// Concise translation namespace for all Settings, Unified Hosts, and Share UI.
@MainActor
enum SettingsL10n {
    static func tr(_ key: String, fallback: String? = nil) -> String {
        SettingsLanguageStore.shared.localized(key, fallback: fallback)
    }

    static func tr(_ key: String, _ args: CVarArg...) -> String {
        let format = SettingsLanguageStore.shared.localized(key)
        guard !args.isEmpty else { return format }
        return String(format: format, locale: SettingsLanguageStore.shared.effectiveLocale, arguments: args)
    }

    static func tabTitle(_ tab: KoreSettingsTab) -> String {
        tr("settings.tab.\(tab.rawValue)", fallback: tab.title)
    }

    static func groupTitle(tab: KoreSettingsTab, group: String) -> String {
        tr("schema.group.\(tab.rawValue).\(group)", fallback: KoreSettingsSchema.groupTitle(tab: tab, group: group))
    }

    static func settingTitle(for descriptor: KoreSettingDescriptor) -> String {
        tr("schema.key.\(descriptor.key).title", fallback: descriptor.title)
    }

    static func settingDescription(for descriptor: KoreSettingDescriptor) -> String {
        tr("schema.key.\(descriptor.key).desc", fallback: descriptor.description)
    }

    static func choiceLabel(forKey key: String, choice: String) -> String {
        let specificKey = "schema.choice.\(key).\(choice)"
        let specific = SettingsLanguageStore.shared.localized(specificKey, fallback: "")
        if !specific.isEmpty, specific != specificKey {
            return specific
        }
        let commonKey = "schema.choice.\(choice)"
        return tr(commonKey, fallback: KoreSettingsSchema.choiceLabel(forKey: key, choice: choice))
    }

    /// Bilingual search across all 87 schema settings (matches Chinese, English, keys, and keywords).
    static func search(_ query: String) -> [KoreSettingDescriptor] {
        let trimmed = query.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return KoreSettingsSchema.all }
        let terms = trimmed.lowercased().split(whereSeparator: \.isWhitespace).map(String.init)
        let store = SettingsLanguageStore.shared
        return KoreSettingsSchema.all.filter { item in
            let titleBoth = store.localizedBothLanguages("schema.key.\(item.key).title")
            let descBoth = store.localizedBothLanguages("schema.key.\(item.key).desc")
            let tabBoth = store.localizedBothLanguages("settings.tab.\(item.tab.rawValue)")
            let groupBoth = store.localizedBothLanguages("schema.group.\(item.tab.rawValue).\(item.group)")
            var parts: [String] = [
                item.title, item.description, item.keywords, item.key,
                titleBoth.zh, titleBoth.en, descBoth.zh, descBoth.en,
                tabBoth.zh, tabBoth.en, groupBoth.zh, groupBoth.en,
            ]
            if case .choice(let values, _) = item.kind {
                for v in values {
                    let cb = store.localizedBothLanguages("schema.choice.\(v)")
                    parts.append(contentsOf: [v, cb.zh, cb.en])
                }
            }
            let haystack = parts.joined(separator: " ").lowercased()
            return terms.allSatisfy { haystack.contains($0) }
        }
    }
}

// MARK: - Transparent Brand Mark (No Opaque Black Box)

/// Crisp Kore terracotta geometric brand glyph rendered on a 100% transparent background.
struct SettingsTransparentBrandGlyph: View {
    var size: CGFloat = 24
    var tint: Color = Color(red: 215.0 / 255.0, green: 119.0 / 255.0, blue: 87.0 / 255.0)

    var body: some View {
        Canvas { context, canvasSize in
            let glyphW = min(canvasSize.width, canvasSize.height)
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
        .accessibilityHidden(true)
    }
}

// MARK: - Rex Micro-Interactions & Motion Primitives

/// Tactile press scale button style respecting Reduce Motion.
struct SettingsPressButtonStyle: ButtonStyle {
    var pressedScale: CGFloat = 0.97
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .scaleEffect(configuration.isPressed ? (reduceMotion ? 1.0 : pressedScale) : 1.0)
            .opacity(configuration.isPressed ? 0.90 : 1.0)
            .animation(reduceMotion ? nil : .snappy(duration: 0.16, extraBounce: 0.04), value: configuration.isPressed)
    }
}

/// Staggered subtle entrance modifier for grouped settings cards (capped ~220ms).
struct SettingsStaggeredCardModifier: ViewModifier {
    let index: Int
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var appeared = false

    func body(content: Content) -> some View {
        content
            .opacity(appeared || reduceMotion ? 1 : 0)
            .offset(y: appeared || reduceMotion ? 0 : 8)
            .onAppear {
                guard !reduceMotion else {
                    appeared = true
                    return
                }
                let delay = min(Double(index) * 0.032, 0.22)
                withAnimation(.snappy(duration: 0.28, extraBounce: 0.04).delay(delay)) {
                    appeared = true
                }
            }
    }
}

extension View {
    func settingsStaggeredCard(index: Int) -> some View {
        modifier(SettingsStaggeredCardModifier(index: index))
    }
}

/// Rolling numeric display text with monospaced digits and Reduce Motion guard.
struct SettingsNumericText: View {
    let text: String
    let value: Double
    var font: Font = .system(size: 13, weight: .medium, design: .monospaced)
    var color: Color = .primary

    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    var body: some View {
        Text(text)
            .font(font)
            .monospacedDigit()
            .foregroundStyle(color)
            .contentTransition(reduceMotion ? .identity : .numericText(value: value))
            .animation(reduceMotion ? nil : .snappy(duration: 0.22), value: value)
    }
}

// MARK: - Rex-Caliber Grouped Card & Section Header

struct SettingsSectionHeader: View {
    let title: String
    var subtitle: String? = nil

    var body: some View {
        VStack(alignment: .leading, spacing: 2) {
            Text(title)
                .font(.system(size: 13.5, weight: .semibold))
                .foregroundStyle(.primary)
            if let subtitle, !subtitle.isEmpty {
                Text(subtitle)
                    .font(.system(size: 11.5))
                    .foregroundStyle(.secondary)
            }
        }
        .padding(.horizontal, 4)
        .padding(.top, 4)
    }
}

struct SettingsGroupedCard<Content: View>: View {
    @Environment(\.colorScheme) private var colorScheme
    var padding: CGFloat = 14
    @ViewBuilder let content: () -> Content

    var body: some View {
        VStack(alignment: .leading, spacing: 0) {
            content()
        }
        .padding(padding)
        .frame(maxWidth: .infinity, alignment: .leading)
        .background(
            RoundedRectangle(cornerRadius: 12, style: .continuous)
                .fill(colorScheme == .dark ? Color.white.opacity(0.055) : Color.black.opacity(0.032))
        )
        .overlay(
            RoundedRectangle(cornerRadius: 12, style: .continuous)
                .strokeBorder(colorScheme == .dark ? Color.white.opacity(0.08) : Color.black.opacity(0.065), lineWidth: 0.5)
        )
    }
}

/// Hairline horizontal divider inside `SettingsGroupedCard`.
struct SettingsCardDivider: View {
    @Environment(\.colorScheme) private var colorScheme
    var verticalPadding: CGFloat = 10

    var body: some View {
        Rectangle()
            .fill(colorScheme == .dark ? Color.white.opacity(0.075) : Color.black.opacity(0.065))
            .frame(height: 0.5)
            .padding(.vertical, verticalPadding)
    }
}

// MARK: - Rex Sliding Segmented Control (`matchedGeometryEffect`)

struct SettingsSegmentOption<Value: Hashable>: Identifiable {
    let value: Value
    let title: String
    var systemImage: String? = nil
    var id: Value { value }
}

struct SettingsSlidingSegmentedPicker<Value: Hashable>: View {
    let options: [SettingsSegmentOption<Value>]
    @Binding var selection: Value
    var namespaceID: String = "settings-segment"
    var compact: Bool = false

    @Namespace private var pillNamespace
    @Environment(\.colorScheme) private var colorScheme
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @State private var hoveredValue: Value?

    var body: some View {
        HStack(spacing: 2) {
            ForEach(options) { option in
                let isSelected = selection == option.value
                let isHovered = hoveredValue == option.value && !isSelected
                Button {
                    withAnimation(reduceMotion ? nil : .snappy(duration: 0.24, extraBounce: 0.04)) {
                        selection = option.value
                    }
                } label: {
                    HStack(spacing: 5) {
                        if let symbol = option.systemImage {
                            Image(systemName: symbol)
                                .font(.system(size: compact ? 10.5 : 11.5, weight: .medium))
                        }
                        Text(option.title)
                            .font(.system(size: compact ? 11.5 : 12.5, weight: isSelected ? .semibold : .regular))
                            .lineLimit(1)
                            .fixedSize(horizontal: true, vertical: false)
                    }
                    .foregroundStyle(isSelected ? .primary : .secondary)
                    .padding(.horizontal, compact ? 9 : 11)
                    .frame(height: compact ? 24 : 27)
                    .background {
                        if isSelected {
                            Capsule()
                                .fill(colorScheme == .dark ? Color.white.opacity(0.16) : Color.white)
                                .shadow(color: Color.black.opacity(colorScheme == .dark ? 0.28 : 0.10), radius: 2, y: 1)
                                .overlay(
                                    Capsule()
                                        .strokeBorder(colorScheme == .dark ? Color.white.opacity(0.14) : Color.black.opacity(0.06), lineWidth: 0.5)
                                )
                                .matchedGeometryEffect(id: namespaceID, in: pillNamespace)
                        } else if isHovered {
                            Capsule()
                                .fill(colorScheme == .dark ? Color.white.opacity(0.07) : Color.black.opacity(0.045))
                        }
                    }
                    .contentShape(Capsule())
                }
                .buttonStyle(SettingsPressButtonStyle(pressedScale: 0.97))
                .onHover { hovering in
                    withAnimation(.easeOut(duration: 0.12)) {
                        hoveredValue = hovering ? option.value : (hoveredValue == option.value ? nil : hoveredValue)
                    }
                }
            }
        }
        .padding(2.5)
        .background(
            Capsule()
                .fill(colorScheme == .dark ? Color.white.opacity(0.07) : Color.black.opacity(0.055))
        )
        .overlay(
            Capsule()
                .strokeBorder(colorScheme == .dark ? Color.white.opacity(0.07) : Color.black.opacity(0.05), lineWidth: 0.5)
        )
    }
}

// MARK: - Rex macOS Sidebar Colorful 22×22 Icon Badges

#if os(macOS)
/// Authentic macOS System Settings / Rex-style 22×22 rounded-square colorful icon badge for each tab.
struct SettingsSidebarIconBadge: View {
    let tab: KoreSettingsTab
    @Environment(\.colorScheme) private var colorScheme

    var body: some View {
        ZStack {
            badgeBackground
            badgeGlyph
        }
        .frame(width: 22, height: 22)
        .clipShape(RoundedRectangle(cornerRadius: 6, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 6, style: .continuous)
                .strokeBorder(Color.black.opacity(colorScheme == .dark ? 0.35 : 0.10), lineWidth: 0.5)
        )
        .shadow(color: Color.black.opacity(colorScheme == .dark ? 0.25 : 0.08), radius: 1, y: 0.5)
    }

    @ViewBuilder
    private var badgeBackground: some View {
        switch tab {
        case .general:
            LinearGradient(
                colors: [Color(red: 0.62, green: 0.64, blue: 0.67), Color(red: 0.48, green: 0.50, blue: 0.54)],
                startPoint: .top, endPoint: .bottom
            )
        case .remoteHosts:
            LinearGradient(
                colors: [Color(red: 0.72, green: 0.32, blue: 0.98), Color(red: 0.55, green: 0.19, blue: 0.88)],
                startPoint: .top, endPoint: .bottom
            )
        case .interface:
            LinearGradient(
                colors: [Color(white: 0.99), Color(white: 0.91)],
                startPoint: .top, endPoint: .bottom
            )
        case .themes:
            AngularGradient(
                colors: [
                    Color(red: 0.98, green: 0.35, blue: 0.35),
                    Color(red: 0.98, green: 0.75, blue: 0.20),
                    Color(red: 0.25, green: 0.82, blue: 0.45),
                    Color(red: 0.20, green: 0.60, blue: 0.98),
                    Color(red: 0.68, green: 0.36, blue: 0.96),
                    Color(red: 0.98, green: 0.35, blue: 0.35),
                ],
                center: .center
            )
        case .terminal:
            LinearGradient(
                colors: [Color(red: 0.18, green: 0.19, blue: 0.22), Color(red: 0.08, green: 0.09, blue: 0.11)],
                startPoint: .top, endPoint: .bottom
            )
        case .shortcuts:
            LinearGradient(
                colors: [Color(white: 0.95), Color(white: 0.83)],
                startPoint: .top, endPoint: .bottom
            )
        case .integrations:
            LinearGradient(
                colors: [Color(red: 0.96, green: 0.42, blue: 0.72), Color(red: 0.48, green: 0.45, blue: 0.98)],
                startPoint: .topLeading, endPoint: .bottomTrailing
            )
        case .notifications:
            LinearGradient(
                colors: [Color(red: 1.0, green: 0.43, blue: 0.29), Color(red: 0.93, green: 0.26, blue: 0.22)],
                startPoint: .top, endPoint: .bottom
            )
        case .developer:
            LinearGradient(
                colors: [Color(red: 0.64, green: 0.72, blue: 0.80), Color(red: 0.45, green: 0.53, blue: 0.62)],
                startPoint: .top, endPoint: .bottom
            )
        }
    }

    @ViewBuilder
    private var badgeGlyph: some View {
        switch tab {
        case .general:
            Image(systemName: "gearshape.2.fill")
                .font(.system(size: 11.5, weight: .semibold))
                .foregroundStyle(.white)
        case .remoteHosts:
            Image(systemName: "globe")
                .font(.system(size: 12.5, weight: .semibold))
                .foregroundStyle(.white)
        case .interface:
            VStack(spacing: 2) {
                HStack(spacing: 1.5) {
                    Circle().fill(Color(red: 1.0, green: 0.37, blue: 0.34)).frame(width: 2.8, height: 2.8)
                    Circle().fill(Color(red: 1.0, green: 0.74, blue: 0.18)).frame(width: 2.8, height: 2.8)
                    Circle().fill(Color(red: 0.16, green: 0.79, blue: 0.25)).frame(width: 2.8, height: 2.8)
                    Spacer(minLength: 0)
                }
                .padding(.horizontal, 3)
                .padding(.top, 3)
                HStack(spacing: 2) {
                    RoundedRectangle(cornerRadius: 1.5).fill(Color.black.opacity(0.10)).frame(width: 5)
                    RoundedRectangle(cornerRadius: 1.5).fill(Color.black.opacity(0.06))
                }
                .padding(.horizontal, 3)
                .padding(.bottom, 3)
            }
        case .themes:
            Image(systemName: "paintpalette.fill")
                .font(.system(size: 12, weight: .semibold))
                .foregroundStyle(.white)
                .shadow(color: .black.opacity(0.25), radius: 1, y: 0.5)
        case .terminal:
            Image(systemName: "chevron.right")
                .font(.system(size: 9.5, weight: .heavy))
                .foregroundStyle(Color(red: 0.30, green: 0.88, blue: 0.45))
                .offset(x: -2.5, y: -0.5)
                .overlay(
                    Rectangle()
                        .fill(Color.white.opacity(0.92))
                        .frame(width: 5.5, height: 1.6)
                        .offset(x: 3.5, y: 3.2)
                )
        case .shortcuts:
            Image(systemName: "command")
                .font(.system(size: 11.5, weight: .semibold))
                .foregroundStyle(Color(white: 0.35))
        case .integrations:
            Image(systemName: "puzzlepiece.extension.fill")
                .font(.system(size: 11.5, weight: .semibold))
                .foregroundStyle(.white)
        case .notifications:
            Image(systemName: "bell.and.waves.left.and.right.fill")
                .font(.system(size: 10.5, weight: .semibold))
                .foregroundStyle(.white)
        case .developer:
            Image(systemName: "hammer.fill")
                .font(.system(size: 11, weight: .semibold))
                .foregroundStyle(.white)
        }
    }
}
#endif
