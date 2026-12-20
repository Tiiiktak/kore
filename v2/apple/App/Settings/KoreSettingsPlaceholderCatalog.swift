#if os(macOS)
import Foundation
import KoreDesign

/// Placeholder sections for Rex Settings areas that are not backed by
/// `client.setting.*` actions yet (Shortcuts, Remote hosts/server, Integrations,
/// General/About, Quick Terminal, Advanced Appearance, Theme Customizer, etc.).
struct KoreSettingsPlaceholderSection: Identifiable, Hashable {
    let id: String
    let tab: KoreSettingsTab
    let title: String
    let rows: [KoreSettingsPlaceholderRow]
}

struct KoreSettingsPlaceholderRow: Identifiable, Hashable {
    let id: String
    let title: String
    let description: String
    let systemImage: String
}

enum KoreSettingsPlaceholderCatalog {
    static let all: [KoreSettingsPlaceholderSection] = [
        // MARK: General (no `client.setting.general.*` actions in Rex inspect.json)
        KoreSettingsPlaceholderSection(
            id: "general.startup",
            tab: .general,
            title: "Startup & Login",
            rows: [
                KoreSettingsPlaceholderRow(
                    id: "general.startup.login",
                    title: "Open Kore at Login",
                    description: "Launch at Login item management (SMAppService) will be wired later.",
                    systemImage: "power"
                ),
            ]
        ),
        KoreSettingsPlaceholderSection(
            id: "general.identity",
            tab: .general,
            title: "Client Identity",
            rows: [
                KoreSettingsPlaceholderRow(
                    id: "general.identity.device_label",
                    title: "Device Label",
                    description: "Custom client label shown to peers and paired devices will be wired later.",
                    systemImage: "laptopcomputer"
                ),
            ]
        ),
        KoreSettingsPlaceholderSection(
            id: "general.updates",
            tab: .general,
            title: "Automatic Updates",
            rows: [
                KoreSettingsPlaceholderRow(
                    id: "general.updates.checks",
                    title: "Allow Automatic Update Checks",
                    description: "Background update checks and update channel selection (stable / preview / snapshot) will be wired later.",
                    systemImage: "arrow.triangle.2.circlepath"
                ),
            ]
        ),
        KoreSettingsPlaceholderSection(
            id: "general.devices",
            tab: .general,
            title: "Companion Devices",
            rows: [
                KoreSettingsPlaceholderRow(
                    id: "general.devices.ios",
                    title: "Use Kore on iOS and iPadOS",
                    description: "Companion device setup and QR pairing instructions will be wired later.",
                    systemImage: "iphone.and.ipad"
                ),
            ]
        ),
        KoreSettingsPlaceholderSection(
            id: "general.about",
            tab: .general,
            title: "About & Version",
            rows: [
                KoreSettingsPlaceholderRow(
                    id: "general.about.version",
                    title: "App Version & Changelog",
                    description: "Version details, Copy Version Info, and Changelog sheet will be wired later.",
                    systemImage: "info.circle"
                ),
            ]
        ),

        // MARK: Interface non-action sections
        KoreSettingsPlaceholderSection(
            id: "interface.advanced_appearance",
            tab: .interface,
            title: "Advanced Appearance",
            rows: [
                KoreSettingsPlaceholderRow(
                    id: "interface.advanced_appearance.materials",
                    title: "Window Transparency, Background Blur & Specular Highlights",
                    description: "Fine-grained Glass material sliders (window transparency, background blur, brightness, saturation) will be wired later.",
                    systemImage: "sparkles.rectangle.stack"
                ),
            ]
        ),
        KoreSettingsPlaceholderSection(
            id: "interface.quick_terminal",
            tab: .interface,
            title: "Quick Terminal",
            rows: [
                KoreSettingsPlaceholderRow(
                    id: "interface.quick_terminal.panel",
                    title: "Quick Terminal Window & Global Hotkey",
                    description: "Global hotkey recorder, display/edge pinning, and screen-sharing visibility will be wired later.",
                    systemImage: "macwindow.on.rectangle"
                ),
            ]
        ),

        // MARK: Themes non-action sections
        KoreSettingsPlaceholderSection(
            id: "themes.customizer",
            tab: .themes,
            title: "Import & Customizer",
            rows: [
                KoreSettingsPlaceholderRow(
                    id: "themes.customizer.import",
                    title: "Import Theme File & Custom Theme Editor",
                    description: "Theme gallery carousel, Ghostty / iTerm theme import, and Display P3 palette editor will be wired later.",
                    systemImage: "swatchpalette"
                ),
            ]
        ),

        // MARK: Terminal non-action sections
        KoreSettingsPlaceholderSection(
            id: "terminal.trusted_links",
            tab: .terminal,
            title: "Trusted Links",
            rows: [
                KoreSettingsPlaceholderRow(
                    id: "terminal.trusted_links.list",
                    title: "Trusted Link Schemes",
                    description: "Per-scheme allowlist for links that open external apps will be wired later.",
                    systemImage: "link"
                ),
            ]
        ),

        // MARK: Shortcuts
        KoreSettingsPlaceholderSection(
            id: "shortcuts.global",
            tab: .shortcuts,
            title: "Global Shortcuts",
            rows: [
                KoreSettingsPlaceholderRow(
                    id: "shortcuts.global.recorder",
                    title: "Filter Shortcuts & Shortcut Recorder",
                    description: "Searchable keybinding table, inline shortcut recording, conflict detection, and provenance badges will be wired later.",
                    systemImage: "keyboard"
                ),
            ]
        ),
        KoreSettingsPlaceholderSection(
            id: "shortcuts.modes",
            tab: .shortcuts,
            title: "Key Modes",
            rows: [
                KoreSettingsPlaceholderRow(
                    id: "shortcuts.modes.lua",
                    title: "Key Modes & Copy Shortcuts as Lua",
                    description: "Multi-key sequence modes, Restore Default Shortcut, and Lua export will be wired later.",
                    systemImage: "command.square"
                ),
            ]
        ),

        // MARK: Remote non-action sections
        KoreSettingsPlaceholderSection(
            id: "remote.server",
            tab: .remoteHosts,
            title: "Local Server",
            rows: [
                KoreSettingsPlaceholderRow(
                    id: "remote.server.status",
                    title: "Server Status & Web Client Origins",
                    description: "Bundled vs source server selection, Restart Server, and allowed web client origins will be wired later.",
                    systemImage: "server.rack"
                ),
            ]
        ),
        KoreSettingsPlaceholderSection(
            id: "remote.tailscale",
            tab: .remoteHosts,
            title: "Networking & Tailscale",
            rows: [
                KoreSettingsPlaceholderRow(
                    id: "remote.tailscale.serve",
                    title: "Serve over Tailscale",
                    description: "Tailnet hostname, DNS settings, and account access controls will be wired later.",
                    systemImage: "globe"
                ),
            ]
        ),
        KoreSettingsPlaceholderSection(
            id: "remote.paired",
            tab: .remoteHosts,
            title: "Paired Devices",
            rows: [
                KoreSettingsPlaceholderRow(
                    id: "remote.paired.qr",
                    title: "Pair Device with QR Code",
                    description: "Paired client management and QR code pairing sheet will be wired later.",
                    systemImage: "qrcode"
                ),
            ]
        ),
        KoreSettingsPlaceholderSection(
            id: "remote.hosts",
            tab: .remoteHosts,
            title: "Remote Hosts",
            rows: [
                KoreSettingsPlaceholderRow(
                    id: "remote.hosts.list",
                    title: "Saved Remote Hosts & Port Forwards",
                    description: "Saved remote host connections, port forwarding rules, and remote server updates will be wired later.",
                    systemImage: "externaldrive.connected.to.line.below"
                ),
            ]
        ),
        KoreSettingsPlaceholderSection(
            id: "remote.control",
            tab: .remoteHosts,
            title: "Remote Control",
            rows: [
                KoreSettingsPlaceholderRow(
                    id: "remote.control.toggle",
                    title: "Allow Remote Control",
                    description: "Remote CLI control gating will be wired later.",
                    systemImage: "antenna.radiowaves.left.and.right"
                ),
            ]
        ),

        // MARK: Integrations & Permissions
        KoreSettingsPlaceholderSection(
            id: "integrations.agents",
            tab: .integrations,
            title: "Agent Integrations",
            rows: [
                KoreSettingsPlaceholderRow(
                    id: "integrations.agents.install",
                    title: "Install Kore for Agents",
                    description: "Automatic detection and installation of coding agent hooks and skills will be wired later.",
                    systemImage: "cpu"
                ),
            ]
        ),
        KoreSettingsPlaceholderSection(
            id: "integrations.permissions",
            tab: .integrations,
            title: "System Permissions",
            rows: [
                KoreSettingsPlaceholderRow(
                    id: "integrations.permissions.privacy",
                    title: "Full Disk Access, Microphone & Privacy Permissions",
                    description: "Live macOS privacy status indicators and Manage Permissions shortcuts will be wired later.",
                    systemImage: "hand.raised"
                ),
            ]
        ),

        // MARK: Developer non-action sections
        KoreSettingsPlaceholderSection(
            id: "developer.diagnostics",
            tab: .developer,
            title: "Diagnostics & Server Source",
            rows: [
                KoreSettingsPlaceholderRow(
                    id: "developer.diagnostics.tools",
                    title: "Open Diagnostics, Record from Launch & Server Source Checkout",
                    description: "Network trace recording, animation debugging, and local server checkout switching will be wired later.",
                    systemImage: "wrench.and.screwdriver"
                ),
            ]
        ),
    ]

    static func sections(in tab: KoreSettingsTab) -> [KoreSettingsPlaceholderSection] {
        all.filter { $0.tab == tab }
    }

    static func search(_ query: String) -> [(section: KoreSettingsPlaceholderSection, row: KoreSettingsPlaceholderRow)] {
        let trimmed = query.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return [] }
        let terms = trimmed.lowercased().split(whereSeparator: \.isWhitespace).map(String.init)
        var matches: [(KoreSettingsPlaceholderSection, KoreSettingsPlaceholderRow)] = []
        for section in all {
            for row in section.rows {
                let haystack = "\(section.tab.title) \(section.title) \(row.title) \(row.description)".lowercased()
                if terms.allSatisfy({ haystack.contains($0) }) {
                    matches.append((section, row))
                }
            }
        }
        return matches
    }
}
#endif
