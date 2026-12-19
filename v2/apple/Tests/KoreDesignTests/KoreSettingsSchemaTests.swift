import Foundation
import XCTest
@testable import KoreDesign

final class KoreSettingsSchemaTests: XCTestCase {
    func testAllNineSidebarTabsExistInRexOrder() {
        XCTAssertEqual(
            KoreSettingsTab.allCases,
            [.general, .interface, .themes, .terminal, .notifications, .shortcuts, .remoteHosts, .integrations, .developer]
        )
        XCTAssertEqual(
            KoreSettingsTab.allCases.map(\.title),
            [
                "General",
                "Interface",
                "Themes",
                "Terminal",
                "Notifications",
                "Shortcuts",
                "Remote",
                "Integrations & Permissions",
                "Developer",
            ]
        )
        for tab in KoreSettingsTab.allCases {
            XCTAssertFalse(tab.systemImage.isEmpty, "Missing SF Symbol for \(tab)")
        }
    }

    func testAll87KeysArePresentAndUnique() {
        XCTAssertEqual(KoreSettingsSchema.all.count, 87)
        XCTAssertEqual(KoreSettingsSchema.byKey.count, 87)

        let expectedKeys: [String] = [
            // Notifications (12)
            "notifications.overview.position",
            "notifications.activity.tab_activity",
            "notifications.activity.idle_in_activity",
            "notifications.activity.system_notifications",
            "notifications.activity.dock_badge",
            "notifications.activity.sounds",
            "notifications.activity.sound_volume",
            "notifications.activity.status_working",
            "notifications.activity.status_blocked",
            "notifications.activity.status_error",
            "notifications.activity.status_done",
            "notifications.macos.terminal_notifications",
            // Interface (32)
            "interface.appearance.scheme",
            "interface.appearance.style",
            "interface.appearance.tint",
            "interface.toolbar.layout",
            "interface.toolbar.auto_hide_toolbar",
            "interface.tab_behavior.fill",
            "interface.tab_closing.last_tab",
            "interface.tabs.color",
            "interface.tabs.shell_icon_theme",
            "interface.tabs.count",
            "interface.panes.density",
            "interface.panes.headers",
            "interface.window.sidebar_text_size",
            "interface.window.window_width",
            "interface.window.sidebar_swipe",
            "interface.pane_padding.horizontal",
            "interface.pane_padding.vertical",
            "interface.pane_padding.color",
            "interface.pane_padding.program_background",
            "interface.active_panes.active_border",
            "interface.active_panes.active_border_color",
            "interface.active_panes.active_border_opacity",
            "interface.active_panes.active_border_animation",
            "interface.inactive_panes.content_opacity",
            "interface.inactive_panes.surface_opacity",
            "interface.splits_focus.autobalance",
            "interface.splits_focus.focus_follows_mouse",
            "interface.keyboard_trackpad.use_gestures",
            "interface.animation.style",
            "interface.app_icon.selection",
            "interface.app_icon.show_app_icon",
            "interface.launch.show_window",
            // Themes (4)
            "themes.light.palette",
            "themes.light.extended_palette",
            "themes.dark.palette",
            "themes.dark.extended_palette",
            // Terminal (34)
            "terminal.typography.font",
            "terminal.typography.size",
            "terminal.typography.style",
            "terminal.typography.line_height",
            "terminal.advanced_fonts.character_spacing",
            "terminal.advanced_fonts.ligatures",
            "terminal.advanced_fonts.bold_italic",
            "terminal.advanced_fonts.synthesize",
            "terminal.advanced_fonts.smoothing",
            "terminal.advanced_fonts.fallback_fonts",
            "terminal.colors.contrast",
            "terminal.colors.palette",
            "terminal.colors.bold_bright",
            "terminal.colors.display_p3",
            "terminal.cursor.blink",
            "terminal.cursor.interval",
            "terminal.cursor.style",
            "terminal.cursor.force",
            "terminal.cursor.shaders",
            "terminal.cursor.shader",
            "terminal.keyboard.sequence_hints",
            "terminal.keyboard.option",
            "terminal.scrolling.smooth",
            "terminal.resizing.smooth",
            "terminal.selection.copy_on_select",
            "terminal.selection.play_animation_on_copy",
            "terminal.selection.foreground",
            "terminal.selection.background",
            "terminal.selection.corners",
            "terminal.links.custom_schemes",
            "terminal.path_browser.recent_paths",
            "terminal.titles.prefer_generated",
            "terminal.new_sessions.default_folder",
            "terminal.shell.command",
            // Remote (2)
            "remote_hosts.ssh.agent",
            "remote_hosts.ssh.custom_path",
            // Developer (3)
            "developer.mode.enabled",
            "developer.experimental.terminal_anchor",
            "developer.experimental.new_quick_switcher",
        ]

        XCTAssertEqual(expectedKeys.count, 87)
        XCTAssertEqual(KoreSettingsSchema.all.map(\.key), expectedKeys)
    }

    func testExactEnumListsForAllChoiceAndActivityStatusSettings() throws {
        let expectedChoices: [String: [String]] = [
            "notifications.overview.position": ["top_left", "top_center", "top_right", "bottom_left", "bottom_center", "bottom_right"],
            "interface.appearance.scheme": ["auto", "light", "dark"],
            "interface.appearance.style": ["glass", "classic"],
            "interface.toolbar.layout": ["above", "left", "right"],
            "interface.toolbar.auto_hide_toolbar": ["always_show", "on_hover", "hidden"],
            "interface.tab_closing.last_tab": ["close_session", "keep_session"],
            "interface.tabs.color": ["always", "active_panes", "active_tabs", "never"],
            "interface.tabs.shell_icon_theme": ["default", "theme", "theme_accent"],
            "interface.panes.density": ["comfortable", "compact"],
            "interface.panes.headers": ["always_show", "on_hover", "hidden"],
            "interface.window.sidebar_swipe": ["swipe", "option_swipe", "off"],
            "interface.pane_padding.color": ["off", "automatic", "always"],
            "interface.active_panes.active_border_color": ["accent", "red", "blue", "green", "yellow", "cyan", "magenta", "text"],
            "interface.active_panes.active_border_animation": ["fade", "move", "off"],
            "interface.animation.style": ["snappy", "natural", "off"],
            "interface.app_icon.selection": ["default", "bright", "twilight", "vibe", "shell", "spook"],
            "interface.app_icon.show_app_icon": ["dock_and_menu_bar", "dock_only", "menu_bar_only"],
            "terminal.advanced_fonts.bold_italic": ["both", "bold_only", "italic_only", "neither"],
            "terminal.colors.bold_bright": ["off", "always", "light_themes", "dark_themes"],
            "terminal.cursor.blink": ["off", "slow", "normal", "fast", "custom"],
            "terminal.cursor.style": ["block", "bar", "underline"],
            "terminal.cursor.shader": ["warp", "sweep", "comet", "blaze", "blaze_tapered", "blaze_no_trail", "rainbow", "gradient", "frozen"],
            "terminal.keyboard.option": ["automatic", "composes_characters", "sends_alt", "left_sends_alt", "right_sends_alt"],
            "terminal.selection.foreground": ["theme", "cell_foreground", "cell_background"],
            "terminal.selection.background": ["theme", "cell_foreground", "cell_background"],
            "terminal.links.custom_schemes": ["ask", "always", "never"],
            "remote_hosts.ssh.agent": ["system", "secretive", "1password", "bitwarden", "yubikey_agent", "gpg_agent", "custom"],
            "developer.experimental.terminal_anchor": ["top", "bottom"],
        ]

        XCTAssertEqual(expectedChoices.count, 28)
        let actualChoiceDescriptors = KoreSettingsSchema.all.filter {
            if case .choice = $0.kind { return true }
            return false
        }
        XCTAssertEqual(actualChoiceDescriptors.count, 28)

        for (key, expected) in expectedChoices {
            let desc = try XCTUnwrap(KoreSettingsSchema.descriptor(forKey: key), "Missing \(key)")
            guard case .choice(let actual, let defaultValue) = desc.kind else {
                XCTFail("\(key) expected .choice, got \(desc.kind)")
                continue
            }
            XCTAssertEqual(actual, expected, "Enum mismatch for \(key)")
            XCTAssertTrue(actual.contains(defaultValue), "Default \(defaultValue) not in \(actual) for \(key)")
        }

        let expectedSounds = ["attention", "warning", "error", "success", "ready", "loading", "tap"]
        for statusKey in [
            "notifications.activity.status_working",
            "notifications.activity.status_blocked",
            "notifications.activity.status_error",
            "notifications.activity.status_done",
        ] {
            let desc = try XCTUnwrap(KoreSettingsSchema.descriptor(forKey: statusKey))
            guard case .activityStatus(let sounds, _, let defaultSound) = desc.kind else {
                XCTFail("\(statusKey) expected .activityStatus, got \(desc.kind)")
                continue
            }
            XCTAssertEqual(sounds, expectedSounds, "Sound enum mismatch for \(statusKey)")
            XCTAssertTrue(sounds.contains(defaultSound))
        }
    }

    func testKindDistributionMatchesInspectActions() {
        var choiceCount = 0
        var boolCount = 0
        var numberCount = 0
        var stringCount = 0
        var colorCount = 0
        var activityCount = 0

        for desc in KoreSettingsSchema.all {
            switch desc.kind {
            case .choice: choiceCount += 1
            case .bool: boolCount += 1
            case .number(let spec):
                numberCount += 1
                XCTAssertGreaterThan(spec.step, 0, desc.key)
                XCTAssertLessThan(spec.min, spec.max, desc.key)
                XCTAssertGreaterThanOrEqual(spec.defaultValue, spec.min, desc.key)
                XCTAssertLessThanOrEqual(spec.defaultValue, spec.max, desc.key)
            case .string: stringCount += 1
            case .color: colorCount += 1
            case .activityStatus: activityCount += 1
            }
            XCTAssertFalse(desc.title.isEmpty, desc.key)
            XCTAssertFalse(desc.description.isEmpty, desc.key)
            XCTAssertEqual(desc.actionName, "client.setting.\(desc.key)")
        }

        XCTAssertEqual(choiceCount, 28)
        XCTAssertEqual(boolCount, 35)
        XCTAssertEqual(numberCount, 11)
        XCTAssertEqual(stringCount, 9)
        XCTAssertEqual(colorCount, 0)
        XCTAssertEqual(activityCount, 4)
        XCTAssertEqual(choiceCount + boolCount + numberCount + stringCount + colorCount + activityCount, 87)
    }

    func testTabDistributionAndGrouping() {
        XCTAssertEqual(KoreSettingsSchema.settings(in: .general).count, 0)
        XCTAssertEqual(KoreSettingsSchema.settings(in: .interface).count, 32)
        XCTAssertEqual(KoreSettingsSchema.settings(in: .themes).count, 4)
        XCTAssertEqual(KoreSettingsSchema.settings(in: .terminal).count, 34)
        XCTAssertEqual(KoreSettingsSchema.settings(in: .notifications).count, 12)
        XCTAssertEqual(KoreSettingsSchema.settings(in: .shortcuts).count, 0)
        XCTAssertEqual(KoreSettingsSchema.settings(in: .remoteHosts).count, 2)
        XCTAssertEqual(KoreSettingsSchema.settings(in: .integrations).count, 0)
        XCTAssertEqual(KoreSettingsSchema.settings(in: .developer).count, 3)

        let totalFromGroups = KoreSettingsTab.allCases
            .flatMap { KoreSettingsSchema.groups(in: $0) }
            .flatMap(\.settings)
            .count
        XCTAssertEqual(totalFromGroups, 87)
    }

    func testSearchFindsMatchesAcrossTabsAndKeywords() {
        let layoutHits = KoreSettingsSchema.search("toolbar layout")
        XCTAssertTrue(layoutHits.contains { $0.key == "interface.toolbar.layout" })

        let sshHits = KoreSettingsSchema.search("1password")
        XCTAssertTrue(sshHits.contains { $0.key == "remote_hosts.ssh.agent" })

        let p3Hits = KoreSettingsSchema.search("display p3")
        XCTAssertTrue(p3Hits.contains { $0.key == "terminal.colors.display_p3" })

        XCTAssertEqual(KoreSettingsSchema.search("   ").count, 87)
    }

    func testNavigationHistoryBackAndForwardStack() {
        var history = KoreSettingsNavigationHistory(initial: .general)
        XCTAssertFalse(history.canGoBack)
        XCTAssertFalse(history.canGoForward)
        XCTAssertEqual(history.current, .general)

        // Duplicate navigation is ignored.
        history.navigate(to: .general)
        XCTAssertFalse(history.canGoBack)

        history.navigate(to: .interface)
        history.navigate(to: .terminal)
        XCTAssertEqual(history.current, .terminal)
        XCTAssertTrue(history.canGoBack)
        XCTAssertFalse(history.canGoForward)

        XCTAssertEqual(history.goBack(), .interface)
        XCTAssertEqual(history.current, .interface)
        XCTAssertTrue(history.canGoBack)
        XCTAssertTrue(history.canGoForward)

        XCTAssertEqual(history.goForward(), .terminal)
        XCTAssertEqual(history.current, .terminal)
        XCTAssertFalse(history.canGoForward)

        // Navigating after going back clears the forward stack.
        XCTAssertEqual(history.goBack(), .interface)
        history.navigate(to: .notifications)
        XCTAssertEqual(history.current, .notifications)
        XCTAssertFalse(history.canGoForward)
        XCTAssertEqual(history.goBack(), .interface)
        XCTAssertEqual(history.goBack(), .general)
        XCTAssertNil(history.goBack())
    }

    #if os(macOS)
    func testSchemaSurvivesRoundTripThroughGenerator() throws {
        // Locate v2/apple relative to this test file without any hardcoded user paths.
        let thisFile = URL(fileURLWithPath: #filePath)
        let appleRoot = thisFile
            .deletingLastPathComponent() // KoreDesignTests
            .deletingLastPathComponent() // Tests
            .deletingLastPathComponent() // v2/apple

        let scriptURL = appleRoot.appendingPathComponent("scripts/gen-settings-schema.py")
        let checkedInURL = appleRoot.appendingPathComponent("Sources/KoreDesign/Settings/KoreSettingsSchema.swift")

        XCTAssertTrue(FileManager.default.fileExists(atPath: scriptURL.path), "Missing generator script")
        XCTAssertTrue(FileManager.default.fileExists(atPath: checkedInURL.path), "Missing generated schema")

        let exportedJSON = try KoreSettingsSchema.exportInspectActionsJSON()
        let tempDir = FileManager.default.temporaryDirectory
            .appendingPathComponent("kore-schema-roundtrip-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: tempDir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: tempDir) }

        let tempInput = tempDir.appendingPathComponent("actions.json")
        try exportedJSON.write(to: tempInput)

        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/usr/bin/env")
        process.arguments = ["python3", scriptURL.path, "--input", tempInput.path, "--stdout"]
        let stdoutPipe = Pipe()
        let stderrPipe = Pipe()
        process.standardOutput = stdoutPipe
        process.standardError = stderrPipe

        try process.run()
        let generatedData = stdoutPipe.fileHandleForReading.readDataToEndOfFile()
        let stderrData = stderrPipe.fileHandleForReading.readDataToEndOfFile()
        process.waitUntilExit()

        let stderrText = String(data: stderrData, encoding: .utf8) ?? ""
        XCTAssertEqual(process.terminationStatus, 0, "Generator failed: \(stderrText)")

        let generatedSwift = try XCTUnwrap(String(data: generatedData, encoding: .utf8))
        let checkedInSwift = try String(contentsOf: checkedInURL, encoding: .utf8)
        XCTAssertEqual(generatedSwift, checkedInSwift)
    }

    @MainActor
    func testSidebarBackdropUsesGlassOn26AndSidebarMaterialOn15() {
        let host = KoreSidebarBackdropHostView(frame: NSRect(x: 0, y: 0, width: 220, height: 400))
        host.accessibilityOptionsProvider = {
            KoreAccessibilityDisplayOptions(reduceTransparency: false, increaseContrast: false)
        }

        // macOS 15 fallback uses NSVisualEffectView with `.sidebar` material.
        host.glassAvailable = false
        host.appearanceStyle = .glass
        XCTAssertEqual(host.activeMode, .sidebarMaterial)
        let visual = host.subviews.compactMap { $0 as? NSVisualEffectView }.first
        XCTAssertNotNil(visual)
        XCTAssertEqual(visual?.material, .sidebar)

        // Classic style also uses `.sidebar` material.
        host.glassAvailable = true
        host.appearanceStyle = .classic
        XCTAssertEqual(host.activeMode, .sidebarMaterial)

        // Reduce Transparency uses opaque fill.
        host.accessibilityOptionsProvider = {
            KoreAccessibilityDisplayOptions(reduceTransparency: true, increaseContrast: false)
        }
        host.appearanceStyle = .glass
        XCTAssertEqual(host.activeMode, .opaque)

        // macOS 26+ Glass uses NSGlassEffectView.
        if #available(macOS 26.0, *) {
            host.accessibilityOptionsProvider = {
                KoreAccessibilityDisplayOptions(reduceTransparency: false, increaseContrast: false)
            }
            host.glassAvailable = true
            host.appearanceStyle = .glass
            XCTAssertEqual(host.activeMode, .glass)
            XCTAssertTrue(host.subviews.contains { $0 is NSGlassEffectView })
        }
    }
    #endif
}
