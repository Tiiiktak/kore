#if os(macOS)
import SwiftUI
import KoreDesign
import KoreWorkbench

/// Rex's command palette (`CommandPalettePanel`): a centred glass panel
/// with a search field and every action the client can run, each row
/// showing the title, its category and the live keys. Return runs the
/// highlighted row; arrows move; Escape closes.
///
/// The ranking follows Rex's `CommandPaletteRanking` in spirit: a title
/// prefix beats a word prefix, which beats a subsequence, and keywords
/// count after the title.
struct CommandPaletteView: View {
    /// Passed in: the palette is an overlay outside the shell's
    /// environment objects.
    @ObservedObject var shell: ShellState
    @ObservedObject private var actions = WorkspaceActions.shared
    @State private var query = ""
    @State private var highlighted = 0
    @FocusState private var searchFocused: Bool

    struct Row: Identifiable {
        let action: String
        let title: String
        let category: String
        let keys: String?
        var id: String { action }
    }

    /// Actions the palette offers: the ones with a title, minus Settings
    /// rows (Rex lists those under Settings) and argument-only parents.
    private var allRows: [Row] {
        actions.catalog.actions.compactMap { info -> Row? in
            guard let title = info.title, !info.name.hasPrefix("client.setting."),
                  info.args?.required.isEmpty ?? true else { return nil }
            return Row(action: info.name, title: title, category: info.category ?? "",
                       keys: actions.shortcutLabel(info.name))
        }
    }

    private var rows: [Row] {
        let available = allRows.filter { actions.canPerform(KoreActionInvocation(action: $0.action)) }
        let q = query.trimmingCharacters(in: .whitespaces).lowercased()
        guard !q.isEmpty else { return available }
        return available
            .compactMap { row -> (Row, Int)? in
                let keywords = actions.catalog[row.action]?.keywords ?? ""
                guard let score = Self.score(q, title: row.title.lowercased(), extra: "\(row.category) \(keywords) \(row.action)".lowercased())
                else { return nil }
                return (row, score)
            }
            .sorted { $0.1 > $1.1 }
            .map(\.0)
    }

    static func score(_ q: String, title: String, extra: String) -> Int? {
        if title.hasPrefix(q) { return 400 - title.count }
        if title.split(separator: " ").contains(where: { $0.hasPrefix(q) }) { return 300 - title.count }
        if title.contains(q) { return 250 - title.count }
        if isSubsequence(q, of: title) { return 200 - title.count }
        if extra.contains(q) { return 100 }
        return nil
    }

    private static func isSubsequence(_ q: String, of s: String) -> Bool {
        var it = s.makeIterator()
        return q.allSatisfy { c in
            while let next = it.next() { if next == c { return true } }
            return false
        }
    }

    var body: some View {
        let visible = rows
        ZStack(alignment: .top) {
            Color.black.opacity(0.001)
                .contentShape(Rectangle())
                .onTapGesture { close() }
            VStack(spacing: 0) {
                HStack(spacing: 8) {
                    Image(systemName: "magnifyingglass").foregroundStyle(.secondary)
                    TextField("Command Palette Search", text: $query, prompt: Text("Search commands"))
                        .textFieldStyle(.plain)
                        .font(.system(size: 15))
                        .focused($searchFocused)
                        .onSubmit { run(visible) }
                        .onKeyPress(.downArrow) { move(1, visible.count); return .handled }
                        .onKeyPress(.upArrow) { move(-1, visible.count); return .handled }
                        .onKeyPress(.escape) { close(); return .handled }
                }
                .padding(.horizontal, 14)
                .frame(height: 44)
                Divider().opacity(0.5)
                ScrollViewReader { proxy in
                    ScrollView {
                        LazyVStack(spacing: 2) {
                            ForEach(Array(visible.enumerated()), id: \.element.id) { index, row in
                                PaletteRow(row: row, highlighted: index == highlighted)
                                    .id(row.id)
                                    .onTapGesture { highlighted = index; run(visible) }
                                    .onHover { if $0 { highlighted = index } }
                            }
                            if visible.isEmpty {
                                Text("No Matching Commands")
                                    .font(.system(size: 13)).foregroundStyle(.secondary)
                                    .padding(.vertical, 24)
                            }
                        }
                        .padding(6)
                    }
                    .frame(maxHeight: 360)
                    .onChange(of: highlighted) { _, index in
                        if visible.indices.contains(index) { proxy.scrollTo(visible[index].id) }
                    }
                }
                Divider().opacity(0.5)
                HStack(spacing: 14) {
                    hint("↩", "Run")
                    hint("↑↓", "Move")
                    hint("⎋", "Close")
                    Spacer()
                }
                .font(.system(size: 11))
                .foregroundStyle(.secondary)
                .padding(.horizontal, 14)
                .frame(height: 28)
            }
            .frame(width: 560)
            .koreGlassSurface(.regular, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
            .shadow(color: .black.opacity(0.18), radius: 24, y: 10)
            .padding(.top, 72)
        }
        .onAppear { searchFocused = true; highlighted = 0 }
        .onChange(of: query) { _, _ in highlighted = 0 }
    }

    private func hint(_ key: String, _ label: String) -> some View {
        HStack(spacing: 4) { Text(key).fontWeight(.semibold); Text(label) }
    }

    private func move(_ delta: Int, _ count: Int) {
        guard count > 0 else { return }
        highlighted = (highlighted + delta + count) % count
    }

    private func run(_ visible: [Row]) {
        guard visible.indices.contains(highlighted) else { return }
        let action = visible[highlighted].action
        close()
        // After the panel is gone, so the action sees the pane focused.
        DispatchQueue.main.async { actions.perform(action) }
    }

    private func close() {
        query = ""
        shell.paletteVisible = false
    }
}

private struct PaletteRow: View {
    let row: CommandPaletteView.Row
    let highlighted: Bool

    var body: some View {
        HStack(spacing: 10) {
            Text(row.title).font(.system(size: 13))
            Text(row.category).font(.system(size: 12)).foregroundStyle(.secondary)
            Spacer(minLength: 8)
            if let keys = row.keys {
                Text(keys)
                    .font(.system(size: 12, design: .rounded))
                    .foregroundStyle(.secondary)
            }
        }
        .padding(.horizontal, 10)
        .frame(height: 30)
        .background(highlighted ? Color.accentColor.opacity(0.18) : .clear,
                    in: RoundedRectangle(cornerRadius: 7, style: .continuous))
        .contentShape(Rectangle())
    }
}

/// Rex's key sequence hints: while a sequence waits for its next key, the
/// keys that continue it and what each does.
struct SequenceHintView: View {
    @ObservedObject private var actions = WorkspaceActions.shared

    var body: some View {
        if let pending = actions.pending, !pending.hints.isEmpty {
            VStack(alignment: .leading, spacing: 4) {
                Text(pending.prefix.map(KoreMacKeyChord.glyphs).joined(separator: " "))
                    .font(.system(size: 12, weight: .semibold))
                ForEach(Array(pending.hints.enumerated()), id: \.offset) { _, hint in
                    HStack(spacing: 8) {
                        Text(KoreMacKeyChord.glyphs(hint.key))
                            .font(.system(size: 12, weight: .medium, design: .rounded))
                            .frame(minWidth: 28, alignment: .leading)
                        Text(hint.continues ? "…" : (hint.binding.description ?? actions.title(hint.binding.action)))
                            .font(.system(size: 12))
                            .foregroundStyle(.secondary)
                    }
                }
            }
            .padding(12)
            .koreGlassSurface(.regular, in: RoundedRectangle(cornerRadius: 12, style: .continuous))
            .padding(.bottom, 24)
            .transition(.opacity)
        }
    }
}
#endif
