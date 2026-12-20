#if os(macOS)
import AppKit
import KoreDesign
import SwiftUI

/// Highlights all case-insensitive query term occurrences in `text`.
func koreHighlightedText(_ text: String, query: String) -> AttributedString {
    var attributed = AttributedString(text)
    let trimmed = query.trimmingCharacters(in: .whitespacesAndNewlines)
    guard !trimmed.isEmpty else { return attributed }

    let terms = trimmed
        .split(whereSeparator: \.isWhitespace)
        .map(String.init)
        .filter { !$0.isEmpty }
    guard !terms.isEmpty else { return attributed }

    let lowerText = text.lowercased()
    for term in terms {
        let lowerTerm = term.lowercased()
        var searchStart = lowerText.startIndex
        while searchStart < lowerText.endIndex,
              let range = lowerText.range(of: lowerTerm, range: searchStart..<lowerText.endIndex)
        {
            if let attrStart = AttributedString.Index(range.lowerBound, within: attributed),
               let attrEnd = AttributedString.Index(range.upperBound, within: attributed)
            {
                attributed[attrStart..<attrEnd].backgroundColor = Color.accentColor.opacity(0.24)
                attributed[attrStart..<attrEnd].foregroundColor = .primary
            }
            searchStart = range.upperBound
        }
    }
    return attributed
}

/// Renders one localized setting row generated from `KoreSettingDescriptor`.
struct KoreSettingRowView: View {
    let descriptor: KoreSettingDescriptor
    @ObservedObject var store: KoreSettingsStore
    @ObservedObject private var lang = SettingsLanguageStore.shared
    let highlightQuery: String
    let isSpotlighted: Bool

    @State private var statusExpanded = false

    private var localizedTitle: String {
        SettingsL10n.settingTitle(for: descriptor)
    }

    private var localizedDescription: String {
        SettingsL10n.settingDescription(for: descriptor)
    }

    var body: some View {
        rowContent
            .padding(.vertical, 2)
            .background(
                RoundedRectangle(cornerRadius: 8, style: .continuous)
                    .fill(isSpotlighted ? Color.accentColor.opacity(0.14) : Color.clear)
                    .padding(.horizontal, -6)
            )
            .overlay(
                RoundedRectangle(cornerRadius: 8, style: .continuous)
                    .strokeBorder(isSpotlighted ? Color.accentColor.opacity(0.55) : Color.clear, lineWidth: 1)
                    .padding(.horizontal, -6)
            )
            .animation(.easeInOut(duration: 0.25), value: isSpotlighted)
    }

    @ViewBuilder
    private var rowContent: some View {
        switch descriptor.kind {
        case .choice(let values, _):
            choiceRow(values: values)
        case .bool:
            boolRow
        case .number(let spec):
            numberRow(spec: spec)
        case .string:
            stringRow
        case .color:
            colorRow
        case .activityStatus(let soundNames, _, _):
            activityStatusRow(soundNames: soundNames)
        }
    }

    private var titleBlock: some View {
        VStack(alignment: .leading, spacing: 2) {
            Text(koreHighlightedText(localizedTitle, query: highlightQuery))
                .font(.system(size: 13))
            if !localizedDescription.isEmpty {
                Text(koreHighlightedText(localizedDescription, query: highlightQuery))
                    .font(.system(size: 11.5))
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }
        }
    }

    private func choiceRow(values: [String]) -> some View {
        let binding = Binding<String>(
            get: { store.choice(forKey: descriptor.key) },
            set: { store.setChoice($0, forKey: descriptor.key) }
        )
        return HStack(alignment: .center, spacing: 12) {
            titleBlock
            Spacer(minLength: 12)
            Picker("", selection: binding) {
                ForEach(values, id: \.self) { choice in
                    Text(SettingsL10n.choiceLabel(forKey: descriptor.key, choice: choice))
                        .tag(choice)
                }
            }
            .labelsHidden()
            .pickerStyle(.menu)
            .frame(maxWidth: 210, alignment: .trailing)
        }
    }

    private var boolRow: some View {
        let binding = Binding<Bool>(
            get: { store.bool(forKey: descriptor.key) },
            set: { store.setBool($0, forKey: descriptor.key) }
        )
        return Toggle(isOn: binding) {
            titleBlock
        }
        .toggleStyle(.switch)
    }

    private func numberRow(spec: KoreNumberSpec) -> some View {
        let binding = Binding<Double>(
            get: { store.number(forKey: descriptor.key) },
            set: { store.setNumber($0, forKey: descriptor.key) }
        )
        let current = store.number(forKey: descriptor.key)
        let modified = store.isModified(key: descriptor.key)

        return HStack(alignment: .center, spacing: 12) {
            titleBlock
            Spacer(minLength: 12)
            HStack(spacing: 8) {
                if spec.usesSlider {
                    Slider(value: binding, in: spec.min...spec.max, step: spec.step)
                        .frame(width: 132)
                    SettingsNumericText(
                        text: formattedNumber(current, spec: spec),
                        value: current,
                        font: .callout.monospacedDigit(),
                        color: .secondary
                    )
                    .frame(width: 48, alignment: .trailing)
                } else {
                    SettingsNumericText(
                        text: formattedNumber(current, spec: spec),
                        value: current,
                        font: .callout.monospacedDigit(),
                        color: .primary
                    )
                    .frame(minWidth: 48, alignment: .trailing)
                    Stepper("", value: binding, in: spec.min...spec.max, step: spec.step)
                        .labelsHidden()
                }
                Button {
                    store.reset(key: descriptor.key)
                } label: {
                    Image(systemName: "arrow.counterclockwise")
                        .font(.caption)
                }
                .buttonStyle(.borderless)
                .disabled(!modified)
                .opacity(modified ? 1 : 0.35)
                .help(SettingsL10n.tr("settings.reset.item"))
                .accessibilityLabel(SettingsL10n.tr("settings.reset.item_a11y", localizedTitle))
            }
        }
    }

    private var stringRow: some View {
        let binding = Binding<String>(
            get: { store.string(forKey: descriptor.key) },
            set: { store.setString($0, forKey: descriptor.key) }
        )
        let modified = store.isModified(key: descriptor.key)

        return HStack(alignment: .center, spacing: 12) {
            titleBlock
            Spacer(minLength: 12)
            HStack(spacing: 6) {
                TextField(localizedTitle, text: binding)
                    .textFieldStyle(.roundedBorder)
                    .frame(width: 190)
                if modified {
                    Button {
                        store.reset(key: descriptor.key)
                    } label: {
                        Image(systemName: "arrow.counterclockwise")
                            .font(.caption)
                    }
                    .buttonStyle(.borderless)
                    .help(SettingsL10n.tr("settings.reset.item"))
                }
            }
        }
    }

    private var colorRow: some View {
        let binding = Binding<Color>(
            get: { Self.color(fromHex: store.colorHex(forKey: descriptor.key)) },
            set: { newColor in
                if let hex = Self.hex(from: newColor) {
                    store.setColorHex(hex, forKey: descriptor.key)
                }
            }
        )
        let modified = store.isModified(key: descriptor.key)

        return HStack(alignment: .center, spacing: 12) {
            titleBlock
            Spacer(minLength: 12)
            HStack(spacing: 8) {
                ColorPicker("", selection: binding, supportsOpacity: false)
                    .labelsHidden()
                Text(store.colorHex(forKey: descriptor.key))
                    .font(.caption.monospaced())
                    .foregroundStyle(.secondary)
                if modified {
                    Button {
                        store.reset(key: descriptor.key)
                    } label: {
                        Image(systemName: "arrow.counterclockwise")
                            .font(.caption)
                    }
                    .buttonStyle(.borderless)
                    .help(SettingsL10n.tr("settings.reset.item"))
                }
            }
        }
    }

    private func activityStatusRow(soundNames: [String]) -> some View {
        let status = store.activityStatus(forKey: descriptor.key)
        let masterBinding = Binding<Bool>(
            get: { store.activityStatus(forKey: descriptor.key).enabled },
            set: { newValue in
                var updated = store.activityStatus(forKey: descriptor.key)
                updated.enabled = newValue
                updated.tabs = newValue
                updated.notifications = newValue
                updated.dockBadge = newValue
                updated.sound = newValue
                store.setActivityStatus(updated, forKey: descriptor.key)
            }
        )

        return DisclosureGroup(isExpanded: $statusExpanded) {
            VStack(alignment: .leading, spacing: 8) {
                Toggle(SettingsL10n.tr("settings.notifications.status.toggle_tabs"), isOn: activityChannelBinding(\.tabs))
                Toggle(SettingsL10n.tr("settings.notifications.status.toggle_notifications"), isOn: activityChannelBinding(\.notifications))
                Toggle(SettingsL10n.tr("settings.notifications.status.toggle_badge"), isOn: activityChannelBinding(\.dockBadge))
                Toggle(SettingsL10n.tr("settings.notifications.status.toggle_sound"), isOn: activityChannelBinding(\.sound))
                Picker(SettingsL10n.tr("settings.notifications.status.sound_picker"), selection: Binding<String>(
                    get: { store.activityStatus(forKey: descriptor.key).soundName },
                    set: { name in
                        var updated = store.activityStatus(forKey: descriptor.key)
                        updated.soundName = name
                        store.setActivityStatus(updated, forKey: descriptor.key)
                    }
                )) {
                    ForEach(soundNames, id: \.self) { name in
                        Text(SettingsL10n.choiceLabel(forKey: descriptor.key, choice: name))
                            .tag(name)
                    }
                }
                .disabled(!status.sound)
            }
            .padding(.top, 6)
            .padding(.leading, 4)
        } label: {
            Toggle(isOn: masterBinding) {
                titleBlock
            }
            .toggleStyle(.switch)
        }
    }

    private func activityChannelBinding(_ keyPath: WritableKeyPath<KoreActivityStatusValue, Bool>) -> Binding<Bool> {
        Binding<Bool>(
            get: { store.activityStatus(forKey: descriptor.key)[keyPath: keyPath] },
            set: { newValue in
                var updated = store.activityStatus(forKey: descriptor.key)
                updated[keyPath: keyPath] = newValue
                updated.enabled = updated.tabs || updated.notifications || updated.dockBadge || updated.sound
                store.setActivityStatus(updated, forKey: descriptor.key)
            }
        )
    }

    private func formattedNumber(_ value: Double, spec: KoreNumberSpec) -> String {
        if spec.unit == "%", spec.min == 0.0, spec.max == 1.0 {
            return "\(Int((value * 100).rounded()))%"
        }
        let numberText: String
        if value.rounded() == value {
            numberText = "\(Int(value))"
        } else {
            numberText = String(format: "%.2f", value)
        }
        if let unit = spec.unit, !unit.isEmpty {
            return "\(numberText)\(unit)"
        }
        return numberText
    }

    private static func color(fromHex hex: String) -> Color {
        let cleaned = hex.trimmingCharacters(in: CharacterSet(charactersIn: "#"))
        guard cleaned.count == 6, let value = UInt32(cleaned, radix: 16) else {
            return Color(koreHex: KorePalette.accent)
        }
        return Color(koreHex: value)
    }

    private static func hex(from color: Color) -> String? {
        guard let nsColor = NSColor(color).usingColorSpace(.sRGB) else { return nil }
        let r = Int((nsColor.redComponent * 255).rounded())
        let g = Int((nsColor.greenComponent * 255).rounded())
        let b = Int((nsColor.blueComponent * 255).rounded())
        return String(format: "#%02X%02X%02X", r, g, b)
    }
}
#endif
