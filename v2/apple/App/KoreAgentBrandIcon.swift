import SwiftUI

/// Official coding agent & terminal brand identities matching `v2/web/src/components/icons/official-svgs.ts`.
enum KoreAgentBrand: String, CaseIterable, Hashable, Sendable {
    case claude
    case codex
    case antigravity
    case gemini
    case opencode
    case file
    case browser
    case shell

    /// Resolves a provider / driver / executable token string into a canonical brand.
    init(provider raw: String?) {
        let token = (raw ?? "")
            .trimmingCharacters(in: .whitespacesAndNewlines)
            .lowercased()
        if token.isEmpty {
            self = .shell
            return
        }
        if token == "file" || token == "files" || token == "kore.panel.file" {
            self = .file
        } else if token == "browser" || token == "web" || token == "kore.panel.browser" {
            self = .browser
        } else if token.contains("claude") || token.contains("anthropic") {
            self = .claude
        } else if token.contains("codex") || token.contains("openai") {
            self = .codex
        } else if token == "agy" || token.contains("antigravity") || token.hasPrefix("agy ") {
            self = .antigravity
        } else if token.contains("gemini") {
            self = .gemini
        } else if token.contains("opencode") || token.contains("open-code") {
            self = .opencode
        } else {
            self = .shell
        }
    }

    /// Infers brand from a `KorePaneInfo` (polymorphic panel kind first, then OSC title/label/flavor).
    init(block: KorePaneInfo?) {
        guard let block else {
            self = .shell
            return
        }
        switch block.panelKind {
        case .file:
            self = .file
            return
        case .browser:
            self = .browser
            return
        case .terminal, .custom:
            break
        }
        let candidates = [
            block.title.split(whereSeparator: \.isWhitespace).first.map { ($0 as NSString).lastPathComponent },
            block.label,
            block.title,
            block.flavor
        ].compactMap { $0 }

        for candidate in candidates {
            let trimmed = candidate.hasPrefix("-") ? String(candidate.dropFirst()) : candidate
            let brand = KoreAgentBrand(provider: trimmed)
            if brand != .shell {
                self = brand
                return
            }
        }
        self = .shell
    }

    /// Official brand hex color.
    var brandColor: Color {
        switch self {
        case .claude:
            return Color(red: 0xD9 / 255.0, green: 0x77 / 255.0, blue: 0x57 / 255.0) // #D97757
        case .codex:
            return Color(red: 0x10 / 255.0, green: 0xA3 / 255.0, blue: 0x7F / 255.0) // #10A37F
        case .antigravity:
            return Color(red: 0x63 / 255.0, green: 0x66 / 255.0, blue: 0xF1 / 255.0) // #6366F1
        case .gemini:
            return Color(red: 0x42 / 255.0, green: 0x85 / 255.0, blue: 0xF4 / 255.0) // #4285F4
        case .opencode:
            return Color(red: 0xF5 / 255.0, green: 0x9E / 255.0, blue: 0x0B / 255.0) // #F59E0B
        case .file:
            return Color(red: 0x3B / 255.0, green: 0x82 / 255.0, blue: 0xF6 / 255.0) // #3B82F6 (macOS Finder Blue)
        case .browser:
            return Color(red: 0x0E / 255.0, green: 0xA5 / 255.0, blue: 0xE9 / 255.0) // #0EA5E9 (Safari Sky)
        case .shell:
            return .secondary
        }
    }

    var displayName: String {
        switch self {
        case .claude: return "Claude"
        case .codex: return "Codex"
        case .antigravity: return "AGY"
        case .gemini: return "Gemini"
        case .opencode: return "OpenCode"
        case .file: return "Files"
        case .browser: return "Browser"
        case .shell: return "Shell"
        }
    }
}

/// Crisp native SwiftUI vector brand icon for coding agents and shells (macOS & iOS).
struct KoreAgentBrandIcon: View {
    let brand: KoreAgentBrand
    var size: CGFloat = 16
    /// When set (e.g. inside an active accent-filled pill), overrides brand color for legibility.
    var monochromeColor: Color? = nil

    init(brand: KoreAgentBrand, size: CGFloat = 16, monochromeColor: Color? = nil) {
        self.brand = brand
        self.size = size
        self.monochromeColor = monochromeColor
    }

    init(provider: String?, size: CGFloat = 16, monochromeColor: Color? = nil) {
        self.brand = KoreAgentBrand(provider: provider)
        self.size = size
        self.monochromeColor = monochromeColor
    }

    init(block: KorePaneInfo?, size: CGFloat = 16, monochromeColor: Color? = nil) {
        self.brand = KoreAgentBrand(block: block)
        self.size = size
        self.monochromeColor = monochromeColor
    }

    private var activeFill: Color {
        monochromeColor ?? brand.brandColor
    }

    var body: some View {
        Group {
            switch brand {
            case .claude:
                ClaudeStarburstShape()
                    .fill(activeFill)
            case .codex:
                CodexKnotShape()
                    .stroke(activeFill, style: StrokeStyle(lineWidth: max(1.15, size * 0.105), lineCap: .round, lineJoin: .round))
            case .antigravity:
                AntigravityDeltaShape()
                    .fill(activeFill)
            case .gemini:
                if let monochromeColor {
                    GeminiFourPointStarShape()
                        .fill(monochromeColor)
                } else {
                    GeminiFourPointStarShape()
                        .fill(
                            LinearGradient(
                                colors: [
                                    Color(red: 0x42 / 255.0, green: 0x85 / 255.0, blue: 0xF4 / 255.0),
                                    Color(red: 0x5B / 255.0, green: 0x9C / 255.0, blue: 0xFF / 255.0),
                                    Color(red: 0x25 / 255.0, green: 0x63 / 255.0, blue: 0xEB / 255.0),
                                ],
                                startPoint: .topLeading,
                                endPoint: .bottomTrailing
                            )
                        )
                }
            case .opencode:
                OpenCodeBracketsShape()
                    .stroke(activeFill, style: StrokeStyle(lineWidth: max(1.25, size * 0.12), lineCap: .round, lineJoin: .round))
            case .file:
                Image(systemName: "folder.fill")
                    .font(.system(size: size * 0.84, weight: .semibold))
                    .foregroundStyle(activeFill)
            case .browser:
                Image(systemName: "globe")
                    .font(.system(size: size * 0.86, weight: .semibold))
                    .foregroundStyle(activeFill)
            case .shell:
                ShellPromptShape()
                    .stroke(activeFill, style: StrokeStyle(lineWidth: max(1.25, size * 0.115), lineCap: .round, lineJoin: .round))
            }
        }
        .frame(width: size, height: size)
        .accessibilityHidden(true)
    }
}

// MARK: - Native Vector Shapes (24x24 normalized coordinate space)

/// Claude warm terracotta 12-ray organic spark/starburst matching `official-svgs.ts#claude`.
private struct ClaudeStarburstShape: Shape {
    func path(in rect: CGRect) -> Path {
        let cx = rect.midX
        let cy = rect.midY
        let r = min(rect.width, rect.height) * 0.49
        let rayCount = 12
        var path = Path()
        let innerR = r * 0.16
        path.addEllipse(in: CGRect(x: cx - innerR, y: cy - innerR, width: innerR * 2, height: innerR * 2))

        for i in 0..<rayCount {
            let baseAngle = (Double(i) / Double(rayCount)) * (.pi * 2.0) - (.pi / 2.0)
            // Subtle alternating ray lengths matching Claude's organic starburst silhouette.
            let lengthFactor: CGFloat = (i % 2 == 0) ? 1.0 : 0.80
            let tipR = r * lengthFactor
            let halfBaseAngle = 0.115
            let halfTipAngle = 0.045

            let p0 = CGPoint(x: cx + cos(baseAngle - halfBaseAngle) * (innerR * 0.7),
                             y: cy + sin(baseAngle - halfBaseAngle) * (innerR * 0.7))
            let p1 = CGPoint(x: cx + cos(baseAngle - halfTipAngle) * tipR,
                             y: cy + sin(baseAngle - halfTipAngle) * tipR)
            let p2 = CGPoint(x: cx + cos(baseAngle + halfTipAngle) * tipR,
                             y: cy + sin(baseAngle + halfTipAngle) * tipR)
            let p3 = CGPoint(x: cx + cos(baseAngle + halfBaseAngle) * (innerR * 0.7),
                             y: cy + sin(baseAngle + halfBaseAngle) * (innerR * 0.7))

            path.move(to: p0)
            path.addLine(to: p1)
            path.addQuadCurve(
                to: p2,
                control: CGPoint(x: cx + cos(baseAngle) * (tipR * 1.04),
                                 y: cy + sin(baseAngle) * (tipR * 1.04))
            )
            path.addLine(to: p3)
            path.closeSubpath()
        }
        return path
    }
}

/// Codex / OpenAI interlocking 6-petal hexagonal knot matching `official-svgs.ts#openai`.
private struct CodexKnotShape: Shape {
    func path(in rect: CGRect) -> Path {
        let cx = rect.midX
        let cy = rect.midY
        let r = min(rect.width, rect.height) * 0.44
        let hexR = r * 0.34
        let lobeR = r * 0.56
        var path = Path()

        // Inner hexagon
        for i in 0..<6 {
            let a = (Double(i) * .pi / 3.0) - (.pi / 2.0)
            let pt = CGPoint(x: cx + cos(a) * hexR, y: cy + sin(a) * hexR)
            if i == 0 { path.move(to: pt) } else { path.addLine(to: pt) }
        }
        path.closeSubpath()

        // 6 interlocking radial petals wrapping around the central hex
        for i in 0..<6 {
            let a0 = (Double(i) * .pi / 3.0) - (.pi / 2.0)
            let a1 = (Double(i + 1) * .pi / 3.0) - (.pi / 2.0)
            let aMid = (a0 + a1) * 0.5
            let start = CGPoint(x: cx + cos(a0) * hexR, y: cy + sin(a0) * hexR)
            let outerA = CGPoint(x: cx + cos(a0 + 0.16) * r, y: cy + sin(a0 + 0.16) * r)
            let outerMid = CGPoint(x: cx + cos(aMid) * (r * 1.06), y: cy + sin(aMid) * (r * 1.06))
            let outerB = CGPoint(x: cx + cos(a1 - 0.08) * lobeR * 1.55, y: cy + sin(a1 - 0.08) * lobeR * 1.55)

            path.move(to: start)
            path.addLine(to: outerA)
            path.addQuadCurve(to: outerB, control: outerMid)
        }
        return path
    }
}

/// AGY / Antigravity swept delta arch matching `official-svgs.ts#antigravity` (24x24 viewBox).
private struct AntigravityDeltaShape: Shape {
    func path(in rect: CGRect) -> Path {
        let sx = rect.width / 24.0
        let sy = rect.height / 24.0
        func pt(_ x: CGFloat, _ y: CGFloat) -> CGPoint {
            CGPoint(x: rect.minX + x * sx, y: rect.minY + y * sy)
        }

        var path = Path()
        // Outer swept apex arch and inner levitation cutout
        path.move(to: pt(21.75, 22.2))
        path.addCurve(to: pt(23.1, 20.5), control1: pt(23.0, 23.1), control2: pt(24.3, 22.1))
        path.addCurve(to: pt(12.0, 1.5), control1: pt(17.7, 15.2), control2: pt(18.6, 1.5))
        path.addCurve(to: pt(0.9, 20.5), control1: pt(5.4, 1.5), control2: pt(6.3, 15.2))
        path.addCurve(to: pt(2.25, 22.2), control1: pt(-0.4, 22.1), control2: pt(1.0, 23.1))
        path.addCurve(to: pt(12.0, 12.8), control1: pt(7.4, 18.7), control2: pt(7.2, 12.8))
        path.addCurve(to: pt(21.75, 22.2), control1: pt(16.8, 12.8), control2: pt(16.6, 18.7))
        path.closeSubpath()
        return path
    }
}

/// Google Gemini 4-point concave diamond star matching `official-svgs.ts#gemini`.
private struct GeminiFourPointStarShape: Shape {
    func path(in rect: CGRect) -> Path {
        let cx = rect.midX
        let cy = rect.midY
        let rx = rect.width * 0.48
        let ry = rect.height * 0.48
        let k: CGFloat = 0.14

        var path = Path()
        path.move(to: CGPoint(x: cx, y: cy - ry))
        path.addCurve(
            to: CGPoint(x: cx + rx, y: cy),
            control1: CGPoint(x: cx + rx * k, y: cy - ry * 0.42),
            control2: CGPoint(x: cx + rx * 0.42, y: cy - ry * k)
        )
        path.addCurve(
            to: CGPoint(x: cx, y: cy + ry),
            control1: CGPoint(x: cx + rx * 0.42, y: cy + ry * k),
            control2: CGPoint(x: cx + rx * k, y: cy + ry * 0.42)
        )
        path.addCurve(
            to: CGPoint(x: cx - rx, y: cy),
            control1: CGPoint(x: cx - rx * k, y: cy + ry * 0.42),
            control2: CGPoint(x: cx - rx * 0.42, y: cy + ry * k)
        )
        path.addCurve(
            to: CGPoint(x: cx, y: cy - ry),
            control1: CGPoint(x: cx - rx * 0.42, y: cy - ry * k),
            control2: CGPoint(x: cx - rx * k, y: cy - ry * 0.42)
        )
        path.closeSubpath()
        return path
    }
}

/// OpenCode amber terminal brackets (`< / >`) matching the brand cue.
private struct OpenCodeBracketsShape: Shape {
    func path(in rect: CGRect) -> Path {
        let sx = rect.width / 24.0
        let sy = rect.height / 24.0
        func pt(_ x: CGFloat, _ y: CGFloat) -> CGPoint {
            CGPoint(x: rect.minX + x * sx, y: rect.minY + y * sy)
        }

        var path = Path()
        // Left bracket `<`
        path.move(to: pt(8.5, 6.5))
        path.addLine(to: pt(3.2, 12.0))
        path.addLine(to: pt(8.5, 17.5))
        // Right bracket `>`
        path.move(to: pt(15.5, 6.5))
        path.addLine(to: pt(20.8, 12.0))
        path.addLine(to: pt(15.5, 17.5))
        // Center slash `/`
        path.move(to: pt(13.6, 5.2))
        path.addLine(to: pt(10.4, 18.8))
        return path
    }
}

/// Crisp Shell / Terminal prompt (`>_`).
private struct ShellPromptShape: Shape {
    func path(in rect: CGRect) -> Path {
        let sx = rect.width / 24.0
        let sy = rect.height / 24.0
        func pt(_ x: CGFloat, _ y: CGFloat) -> CGPoint {
            CGPoint(x: rect.minX + x * sx, y: rect.minY + y * sy)
        }

        var path = Path()
        // Outer rounded frame
        path.addRoundedRect(
            in: CGRect(x: rect.minX + 2.0 * sx, y: rect.minY + 3.5 * sy, width: 20.0 * sx, height: 17.0 * sy),
            cornerSize: CGSize(width: 3.4 * sx, height: 3.4 * sy)
        )
        // Prompt chevron `>`
        path.move(to: pt(6.5, 9.2))
        path.addLine(to: pt(10.4, 12.2))
        path.addLine(to: pt(6.5, 15.2))
        // Underscore `_`
        path.move(to: pt(12.2, 15.2))
        path.addLine(to: pt(17.2, 15.2))
        return path
    }
}
