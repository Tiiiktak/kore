#if os(macOS)
import SwiftUI
import KoreDesign
import KoreWorkbench

/// The palette's in-window entry point. The palette itself is Rex's
/// floating panel (`PalettePanelController`, `PalettePanel.swift`); views
/// that set `ShellState.paletteVisible` (the top-row Command Palette
/// button) open it through this bridge, which hands over and clears the
/// flag at once.
struct CommandPaletteView: View {
    @ObservedObject var shell: ShellState

    var body: some View {
        Color.clear
            .frame(width: 0, height: 0)
            .allowsHitTesting(false)
            .onAppear {
                shell.paletteVisible = false
                PalettePanelController.shared.toggle(.commands, over: shell.window)
            }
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
