#!/usr/bin/env python3
"""Generate KoreSettingsSchema.swift from a Rex inspect.json `.actions` snapshot.

Reads ONLY the `.actions` array from the input JSON file (never `.client` or any
runtime/machine state). Emits a platform-neutral Foundation-only Swift file with
all `client.setting.*` actions typed by tab, group, title, description, keywords,
and control kind.

Usage:
    python3 v2/apple/scripts/gen-settings-schema.py \
        --input path/to/inspect.json \
        --output v2/apple/Sources/KoreDesign/Settings/KoreSettingsSchema.swift
"""
from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path
from typing import Any

SETTING_PREFIX = "client.setting."

# Map inspect.json tab prefix -> Swift KoreSettingsTab case name.
TAB_CASE_BY_RAW: dict[str, str] = {
    "general": "general",
    "interface": "interface",
    "themes": "themes",
    "terminal": "terminal",
    "notifications": "notifications",
    "shortcuts": "shortcuts",
    "remote_hosts": "remoteHosts",
    "integrations": "integrations",
    "developer": "developer",
}

# Numeric range, step, default, unit, and slider presentation for the 11 numeric
# settings. inspect.json `.actions` schemas specify value/increase/decrease/reset
# without min/max/step/default bounds; units follow Rex binary UI strings where
# evidenced (points, percent, milliseconds).
NUMBER_SPECS: dict[str, dict[str, Any]] = {
    "notifications.activity.sound_volume": {
        "default": 1.0,
        "min": 0.0,
        "max": 1.0,
        "step": 0.05,
        "unit": "%",
        "uses_slider": True,
    },
    "interface.tabs.count": {
        "default": 3.0,
        "min": 0.0,
        "max": 5.0,
        "step": 1.0,
        "unit": None,
        "uses_slider": False,
    },
    "interface.window.sidebar_text_size": {
        "default": 12.0,
        "min": 10.0,
        "max": 18.0,
        "step": 1.0,
        "unit": "pt",
        "uses_slider": False,
    },
    "interface.pane_padding.horizontal": {
        "default": 12.0,
        "min": 0.0,
        "max": 48.0,
        "step": 1.0,
        "unit": "pt",
        "uses_slider": False,
    },
    "interface.pane_padding.vertical": {
        "default": 8.0,
        "min": 0.0,
        "max": 48.0,
        "step": 1.0,
        "unit": "pt",
        "uses_slider": False,
    },
    "interface.active_panes.active_border_opacity": {
        "default": 1.0,
        "min": 0.0,
        "max": 1.0,
        "step": 0.05,
        "unit": "%",
        "uses_slider": True,
    },
    "interface.inactive_panes.content_opacity": {
        "default": 0.85,
        "min": 0.0,
        "max": 1.0,
        "step": 0.05,
        "unit": "%",
        "uses_slider": True,
    },
    "interface.inactive_panes.surface_opacity": {
        "default": 0.85,
        "min": 0.0,
        "max": 1.0,
        "step": 0.05,
        "unit": "%",
        "uses_slider": True,
    },
    "terminal.typography.size": {
        "default": 13.0,
        "min": 6.0,
        "max": 72.0,
        "step": 1.0,
        "unit": "pt",
        "uses_slider": False,
    },
    "terminal.typography.line_height": {
        "default": 0.0,
        "min": -20.0,
        "max": 100.0,
        "step": 5.0,
        "unit": "%",
        "uses_slider": False,
    },
    "terminal.cursor.interval": {
        "default": 500.0,
        "min": 100.0,
        "max": 2000.0,
        "step": 50.0,
        "unit": "ms",
        "uses_slider": False,
    },
}

CHOICE_DEFAULTS: dict[str, str] = {
    "notifications.overview.position": "top_right",
    "interface.appearance.scheme": "auto",
    "interface.appearance.style": "glass",
    "interface.toolbar.layout": "left",
    "interface.toolbar.auto_hide_toolbar": "always_show",
    "interface.tab_closing.last_tab": "close_session",
    "interface.tabs.color": "always",
    "interface.tabs.shell_icon_theme": "default",
    "interface.panes.density": "comfortable",
    "interface.panes.headers": "always_show",
    "interface.window.sidebar_swipe": "swipe",
    "interface.pane_padding.color": "automatic",
    "interface.active_panes.active_border_color": "accent",
    "interface.active_panes.active_border_animation": "fade",
    "interface.animation.style": "snappy",
    "interface.app_icon.selection": "default",
    "interface.app_icon.show_app_icon": "dock_and_menu_bar",
    "terminal.advanced_fonts.bold_italic": "both",
    "terminal.colors.bold_bright": "off",
    "terminal.cursor.blink": "normal",
    "terminal.cursor.style": "block",
    "terminal.cursor.shader": "blaze_tapered",
    "terminal.keyboard.option": "automatic",
    "terminal.selection.foreground": "theme",
    "terminal.selection.background": "theme",
    "terminal.links.custom_schemes": "ask",
    "remote_hosts.ssh.agent": "system",
    "developer.experimental.terminal_anchor": "top",
}

BOOL_DEFAULTS: dict[str, bool] = {
    "notifications.activity.tab_activity": True,
    "notifications.activity.idle_in_activity": False,
    "notifications.activity.system_notifications": True,
    "notifications.activity.dock_badge": True,
    "notifications.activity.sounds": True,
    "notifications.macos.terminal_notifications": True,
    "interface.appearance.tint": True,
    "interface.tab_behavior.fill": False,
    "interface.window.window_width": False,
    "interface.pane_padding.program_background": False,
    "interface.active_panes.active_border": True,
    "interface.splits_focus.autobalance": False,
    "interface.splits_focus.focus_follows_mouse": False,
    "interface.keyboard_trackpad.use_gestures": True,
    "interface.launch.show_window": True,
    "themes.light.extended_palette": False,
    "themes.dark.extended_palette": False,
    "terminal.advanced_fonts.ligatures": True,
    "terminal.advanced_fonts.synthesize": False,
    "terminal.advanced_fonts.smoothing": True,
    "terminal.colors.contrast": False,
    "terminal.colors.palette": False,
    "terminal.colors.display_p3": True,
    "terminal.cursor.force": False,
    "terminal.cursor.shaders": False,
    "terminal.keyboard.sequence_hints": True,
    "terminal.scrolling.smooth": True,
    "terminal.resizing.smooth": True,
    "terminal.selection.copy_on_select": False,
    "terminal.selection.play_animation_on_copy": True,
    "terminal.selection.corners": True,
    "terminal.path_browser.recent_paths": True,
    "terminal.titles.prefer_generated": True,
    "developer.mode.enabled": False,
    "developer.experimental.new_quick_switcher": False,
}

STRING_DEFAULTS: dict[str, str] = {
    "themes.light.palette": "Merino Light",
    "themes.dark.palette": "Merino Dark",
    "terminal.typography.font": "SF Mono",
    "terminal.typography.style": "Regular",
    "terminal.advanced_fonts.character_spacing": "0",
    "terminal.advanced_fonts.fallback_fonts": "",
    "terminal.new_sessions.default_folder": "~",
    "terminal.shell.command": "",
    "remote_hosts.ssh.custom_path": "",
}

ACTIVITY_STATUS_DEFAULTS: dict[str, tuple[bool, str]] = {
    "notifications.activity.status_working": (True, "loading"),
    "notifications.activity.status_blocked": (True, "attention"),
    "notifications.activity.status_error": (True, "error"),
    "notifications.activity.status_done": (True, "success"),
}


def swift_string(value: str) -> str:
    escaped = (
        value.replace("\\", "\\\\")
        .replace('"', '\\"')
        .replace("\n", "\\n")
        .replace("\r", "\\r")
        .replace("\t", "\\t")
    )
    return f'"{escaped}"'


def swift_double(value: float) -> str:
    if value == int(value):
        return f"{int(value)}.0"
    return repr(float(value))


def swift_bool(value: bool) -> str:
    return "true" if value else "false"


def swift_opt_string(value: str | None) -> str:
    return "nil" if value is None else swift_string(value)


def render_kind(key: str, args: dict[str, Any]) -> str:
    props: dict[str, Any] = args.get("properties", {})
    if "tabs" in props and "sound_name" in props:
        sound_names = props["sound_name"].get("enum", [])
        if not sound_names:
            raise ValueError(f"{key}: activity status missing sound_name enum")
        default_enabled, default_sound = ACTIVITY_STATUS_DEFAULTS.get(
            key, (True, sound_names[0])
        )
        if default_sound not in sound_names:
            default_sound = sound_names[0]
        enum_list = ", ".join(swift_string(v) for v in sound_names)
        return (
            f".activityStatus(soundNames: [{enum_list}], "
            f"defaultEnabled: {swift_bool(default_enabled)}, "
            f"defaultSoundName: {swift_string(default_sound)})"
        )

    if "decrease" in props and "increase" in props:
        spec = NUMBER_SPECS.get(
            key,
            {
                "default": 0.0,
                "min": 0.0,
                "max": 100.0,
                "step": 1.0,
                "unit": None,
                "uses_slider": False,
            },
        )
        return (
            ".number(KoreNumberSpec("
            f"defaultValue: {swift_double(spec['default'])}, "
            f"min: {swift_double(spec['min'])}, "
            f"max: {swift_double(spec['max'])}, "
            f"step: {swift_double(spec['step'])}, "
            f"unit: {swift_opt_string(spec['unit'])}, "
            f"usesSlider: {swift_bool(spec['uses_slider'])}"
            "))"
        )

    value_prop = props.get("value")
    if not isinstance(value_prop, dict):
        raise ValueError(f"{key}: unsupported args schema: {args}")

    value_type = value_prop.get("type")
    if value_type == "boolean":
        default_val = BOOL_DEFAULTS.get(key, False)
        return f".bool(defaultValue: {swift_bool(default_val)})"

    if value_type == "string":
        enum_values = value_prop.get("enum")
        if enum_values is not None:
            if not enum_values:
                raise ValueError(f"{key}: empty enum list")
            default_val = CHOICE_DEFAULTS.get(key, enum_values[0])
            if default_val not in enum_values:
                default_val = enum_values[0]
            enum_list = ", ".join(swift_string(v) for v in enum_values)
            return f".choice(values: [{enum_list}], defaultValue: {swift_string(default_val)})"
        if value_prop.get("format") == "color":
            return '.color(defaultHex: "#007AFF")'
        default_val = STRING_DEFAULTS.get(key, "")
        return f".string(defaultValue: {swift_string(default_val)})"

    raise ValueError(f"{key}: unsupported value type {value_type!r}")


def parse_settings(data: dict[str, Any]) -> list[dict[str, Any]]:
    # Explicitly read ONLY `.actions`; ignore `.client` and any other top-level key.
    actions = data.get("actions")
    if not isinstance(actions, list):
        raise ValueError("Input JSON must contain an 'actions' list")

    settings: list[dict[str, Any]] = []
    for action in actions:
        if action.get("category") != "Settings":
            continue
        name = action.get("name", "")
        if not name.startswith(SETTING_PREFIX):
            raise ValueError(f"Settings action {name!r} missing {SETTING_PREFIX!r} prefix")
        key = name[len(SETTING_PREFIX) :]
        parts = key.split(".")
        if len(parts) < 3:
            raise ValueError(f"Settings key {key!r} must have <tab>.<group>.<setting>")
        tab_raw = parts[0]
        group = parts[1]
        if tab_raw not in TAB_CASE_BY_RAW:
            raise ValueError(f"Unknown settings tab {tab_raw!r} in {name!r}")
        settings.append(
            {
                "key": key,
                "tab_case": TAB_CASE_BY_RAW[tab_raw],
                "group": group,
                "title": str(action.get("title", "")),
                "description": str(action.get("description", "")),
                "keywords": str(action.get("keywords", "")),
                "args": action.get("args", {}),
            }
        )
    return settings


def generate_swift(settings: list[dict[str, Any]]) -> str:
    entries: list[str] = []
    for item in settings:
        kind_expr = render_kind(item["key"], item["args"])
        entries.append(
            "        KoreSettingDescriptor(\n"
            f"            key: {swift_string(item['key'])},\n"
            f"            tab: .{item['tab_case']},\n"
            f"            group: {swift_string(item['group'])},\n"
            f"            title: {swift_string(item['title'])},\n"
            f"            description: {swift_string(item['description'])},\n"
            f"            keywords: {swift_string(item['keywords'])},\n"
            f"            kind: {kind_expr}\n"
            "        ),"
        )

    entries_block = "\n".join(entries)
    return f"""// Generated by v2/apple/scripts/gen-settings-schema.py from Rex `.actions` metadata.
// Do not edit manually; regenerate with gen-settings-schema.py.

import Foundation

/// The 9 categories in the Settings window sidebar (Rex order).
public enum KoreSettingsTab: String, CaseIterable, Identifiable, Sendable, Codable, Hashable {{
    case general = "general"
    case interface = "interface"
    case themes = "themes"
    case terminal = "terminal"
    case notifications = "notifications"
    case shortcuts = "shortcuts"
    case remoteHosts = "remote_hosts"
    case integrations = "integrations"
    case developer = "developer"

    public var id: String {{ rawValue }}

    public var title: String {{
        switch self {{
        case .general: return "General"
        case .interface: return "Interface"
        case .themes: return "Themes"
        case .terminal: return "Terminal"
        case .notifications: return "Notifications"
        case .shortcuts: return "Shortcuts"
        case .remoteHosts: return "Remote"
        case .integrations: return "Integrations & Permissions"
        case .developer: return "Developer"
        }}
    }}

    /// SF Symbol used in the macOS and iOS Settings sidebar.
    public var systemImage: String {{
        switch self {{
        case .general: return "gearshape"
        case .interface: return "macwindow"
        case .themes: return "paintpalette"
        case .terminal: return "terminal"
        case .notifications: return "bell"
        case .shortcuts: return "command"
        case .remoteHosts: return "network"
        case .integrations: return "puzzlepiece.extension"
        case .developer: return "hammer"
        }}
    }}
}}

/// Numeric bounds, step increment, unit, and control style for a numeric setting.
public struct KoreNumberSpec: Sendable, Equatable, Hashable, Codable {{
    public let defaultValue: Double
    public let min: Double
    public let max: Double
    public let step: Double
    public let unit: String?
    public let usesSlider: Bool

    public init(
        defaultValue: Double,
        min: Double,
        max: Double,
        step: Double,
        unit: String? = nil,
        usesSlider: Bool = false
    ) {{
        self.defaultValue = defaultValue
        self.min = min
        self.max = max
        self.step = step
        self.unit = unit
        self.usesSlider = usesSlider
    }}

    public func clamp(_ value: Double) -> Double {{
        Swift.min(Swift.max(value, min), max)
    }}
}}

/// The value and control kind of a setting action.
public enum KoreSettingKind: Sendable, Equatable, Hashable, Codable {{
    case choice(values: [String], defaultValue: String)
    case bool(defaultValue: Bool)
    case number(KoreNumberSpec)
    case string(defaultValue: String)
    case color(defaultHex: String)
    case activityStatus(soundNames: [String], defaultEnabled: Bool, defaultSoundName: String)
}}

/// One typed setting entry derived from `client.setting.<tab>.<group>.<setting>`.
public struct KoreSettingDescriptor: Identifiable, Sendable, Equatable, Hashable, Codable {{
    public var id: String {{ key }}
    public let key: String
    public let tab: KoreSettingsTab
    public let group: String
    public let title: String
    public let description: String
    public let keywords: String
    public let kind: KoreSettingKind

    public init(
        key: String,
        tab: KoreSettingsTab,
        group: String,
        title: String,
        description: String,
        keywords: String,
        kind: KoreSettingKind
    ) {{
        self.key = key
        self.tab = tab
        self.group = group
        self.title = title
        self.description = description
        self.keywords = keywords
        self.kind = kind
    }}

    /// Full Rex action identifier (`client.setting.<key>`).
    public var actionName: String {{ "client.setting.\\(key)" }}
}}

/// One ordered group of settings within a tab.
public struct KoreSettingGroupSection: Identifiable, Sendable, Equatable, Hashable {{
    public var id: String {{ "\\(tab.rawValue).\\(group)" }}
    public let tab: KoreSettingsTab
    public let group: String
    public let title: String
    public let settings: [KoreSettingDescriptor]

    public init(
        tab: KoreSettingsTab,
        group: String,
        title: String,
        settings: [KoreSettingDescriptor]
    ) {{
        self.tab = tab
        self.group = group
        self.title = title
        self.settings = settings
    }}
}}

/// Generated catalog of all {len(settings)} Rex settings actions.
public enum KoreSettingsSchema {{
    public static let actionPrefix = "client.setting."

    public static let all: [KoreSettingDescriptor] = [
{entries_block}
    ]

    public static let byKey: [String: KoreSettingDescriptor] = Dictionary(
        uniqueKeysWithValues: all.map {{ ($0.key, $0) }}
    )

    public static func descriptor(forKey key: String) -> KoreSettingDescriptor? {{
        byKey[key]
    }}

    public static func descriptor(forAction action: String) -> KoreSettingDescriptor? {{
        guard action.hasPrefix(actionPrefix) else {{ return nil }}
        return byKey[String(action.dropFirst(actionPrefix.count))]
    }}

    public static func settings(in tab: KoreSettingsTab) -> [KoreSettingDescriptor] {{
        all.filter {{ $0.tab == tab }}
    }}

    public static func groups(in tab: KoreSettingsTab) -> [KoreSettingGroupSection] {{
        var order: [String] = []
        var grouped: [String: [KoreSettingDescriptor]] = [:]
        for item in settings(in: tab) {{
            if grouped[item.group] == nil {{
                order.append(item.group)
            }}
            grouped[item.group, default: []].append(item)
        }}
        return order.map {{ group in
            KoreSettingGroupSection(
                tab: tab,
                group: group,
                title: groupTitle(tab: tab, group: group),
                settings: grouped[group] ?? []
            )
        }}
    }}

    public static func groupTitle(tab: KoreSettingsTab, group: String) -> String {{
        let key = "\\(tab.rawValue).\\(group)"
        if let mapped = groupTitles[key] {{
            return mapped
        }}
        return group
            .split(separator: "_")
            .map {{ $0.prefix(1).uppercased() + $0.dropFirst() }}
            .joined(separator: " ")
    }}

    public static func choiceLabel(forKey key: String, choice: String) -> String {{
        if let overrides = choiceLabelsByKey[key], let label = overrides[choice] {{
            return label
        }}
        if let label = commonChoiceLabels[choice] {{
            return label
        }}
        return choice
            .split(separator: "_")
            .map {{ $0.prefix(1).uppercased() + $0.dropFirst() }}
            .joined(separator: " ")
    }}

    public static func search(_ query: String) -> [KoreSettingDescriptor] {{
        let trimmed = query.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else {{ return all }}
        let terms = trimmed.lowercased().split(whereSeparator: \\.isWhitespace).map(String.init)
        return all.filter {{ item in
            let haystack = searchableText(for: item)
            return terms.allSatisfy {{ haystack.contains($0) }}
        }}
    }}

    private static func searchableText(for item: KoreSettingDescriptor) -> String {{
        var parts = [
            item.title,
            item.description,
            item.keywords,
            item.key,
            item.tab.title,
            groupTitle(tab: item.tab, group: item.group),
        ]
        switch item.kind {{
        case .choice(let values, _):
            parts.append(contentsOf: values)
            parts.append(contentsOf: values.map {{ choiceLabel(forKey: item.key, choice: $0) }})
        case .activityStatus(let soundNames, _, _):
            parts.append(contentsOf: soundNames)
        case .bool, .number, .string, .color:
            break
        }}
        return parts.joined(separator: " ").lowercased()
    }}

    /// Serializes `all` back into the `inspect.json` `.actions` format so the
    /// generator can be verified via a lossless round trip.
    public static func exportInspectActionsJSON() throws -> Data {{
        let actions: [[String: Any]] = all.map {{ item in
            var action: [String: Any] = [
                "name": item.actionName,
                "kind": "client",
                "title": item.title,
                "description": item.description,
                "category": "Settings",
                "keywords": item.keywords,
            ]
            action["args"] = exportArgsSchema(for: item.kind)
            return action
        }}
        return try JSONSerialization.data(
            withJSONObject: ["actions": actions],
            options: [.sortedKeys]
        )
    }}

    private static func exportArgsSchema(for kind: KoreSettingKind) -> [String: Any] {{
        switch kind {{
        case .choice(let values, _):
            return [
                "type": "object",
                "properties": [
                    "value": [
                        "type": "string",
                        "enum": values,
                        "description": "The choice to select. Omit to move to the next choice.",
                    ] as [String: Any]
                ],
            ]
        case .bool:
            return [
                "type": "object",
                "properties": [
                    "value": [
                        "type": "boolean",
                        "description": "true turns the setting on and false turns it off. Omit to toggle.",
                    ]
                ],
            ]
        case .number:
            return [
                "type": "object",
                "minProperties": 1,
                "properties": [
                    "decrease": [
                        "type": "integer",
                        "description": "How many steps to lower the number by, as the Settings control steps.",
                    ],
                    "increase": [
                        "type": "integer",
                        "description": "How many steps to raise the number by, as the Settings control steps.",
                    ],
                    "reset": [
                        "type": "boolean",
                        "description": "true restores the setting's default.",
                    ],
                    "value": [
                        "type": "number",
                        "description": "The number to set. A number outside the setting's range moves to the nearest end of it.",
                    ],
                ],
            ]
        case .string:
            return [
                "type": "object",
                "required": ["value"],
                "properties": [
                    "value": [
                        "type": "string",
                        "description": "The text to set.",
                    ]
                ],
            ]
        case .color:
            return [
                "type": "object",
                "required": ["value"],
                "properties": [
                    "value": [
                        "type": "string",
                        "format": "color",
                        "description": "The hex color to set.",
                    ]
                ],
            ]
        case .activityStatus(let soundNames, _, _):
            return [
                "type": "object",
                "properties": [
                    "dock_badge": [
                        "type": "boolean",
                        "description": "Whether the status counts toward the Dock badge.",
                    ],
                    "notifications": [
                        "type": "boolean",
                        "description": "Whether the status sends a system notification.",
                    ],
                    "sound": [
                        "type": "boolean",
                        "description": "Whether the status plays a sound.",
                    ],
                    "sound_name": [
                        "type": "string",
                        "enum": soundNames,
                        "description": "The sound the status plays.",
                    ] as [String: Any],
                    "tabs": [
                        "type": "boolean",
                        "description": "Whether the status shows in tabs.",
                    ],
                    "value": [
                        "type": "boolean",
                        "description": "true enables all activity for the status and false disables it. With no arguments at all, the action toggles it.",
                    ],
                ],
            ]
        }}
    }}

    private static let groupTitles: [String: String] = [
        "notifications.overview": "Notifications",
        "notifications.activity": "Program Activity",
        "notifications.macos": "macOS",
        "interface.appearance": "Appearance",
        "interface.toolbar": "Toolbar",
        "interface.tab_behavior": "Horizontal Tab Behavior",
        "interface.tab_closing": "Tab Closing",
        "interface.tabs": "Tabs",
        "interface.panes": "Panes",
        "interface.window": "Window",
        "interface.pane_padding": "Pane Padding",
        "interface.active_panes": "Active Pane",
        "interface.inactive_panes": "Inactive Panes",
        "interface.splits_focus": "Splits & Focus",
        "interface.keyboard_trackpad": "Keyboard and Trackpad",
        "interface.animation": "Animation",
        "interface.app_icon": "App Icon",
        "interface.launch": "Launch",
        "themes.light": "Light Theme",
        "themes.dark": "Dark Theme",
        "terminal.typography": "Typography",
        "terminal.advanced_fonts": "Advanced Font Settings",
        "terminal.colors": "Colors",
        "terminal.cursor": "Cursor",
        "terminal.keyboard": "Keyboard",
        "terminal.scrolling": "Scrolling",
        "terminal.resizing": "Resizing",
        "terminal.selection": "Selection",
        "terminal.links": "Links",
        "terminal.path_browser": "Integrated Path Browser",
        "terminal.titles": "Titles",
        "terminal.new_sessions": "New Sessions",
        "terminal.shell": "Shell",
        "remote_hosts.ssh": "SSH Agent",
        "developer.mode": "Developer Mode",
        "developer.experimental": "Experimental Features",
    ]

    private static let choiceLabelsByKey: [String: [String: String]] = [
        "interface.toolbar.layout": [
            "above": "Above",
            "left": "Left",
            "right": "Right",
        ],
        "interface.app_icon.show_app_icon": [
            "dock_and_menu_bar": "Dock and Menu Bar",
            "dock_only": "Dock Only",
            "menu_bar_only": "Menu Bar Only",
        ],
        "remote_hosts.ssh.agent": [
            "system": "System",
            "secretive": "Secretive",
            "1password": "1Password",
            "bitwarden": "Bitwarden",
            "yubikey_agent": "YubiKey Agent",
            "gpg_agent": "GPG Agent",
            "custom": "Custom",
        ],
        "terminal.keyboard.option": [
            "automatic": "Automatic",
            "composes_characters": "Composes Characters",
            "sends_alt": "Sends Alt",
            "left_sends_alt": "Left Sends Alt",
            "right_sends_alt": "Right Sends Alt",
        ],
        "terminal.cursor.shader": [
            "warp": "Warp",
            "sweep": "Sweep",
            "comet": "Comet",
            "blaze": "Blaze",
            "blaze_tapered": "Blaze Tapered",
            "blaze_no_trail": "Blaze No Trail",
            "rainbow": "Rainbow",
            "gradient": "Gradient",
            "frozen": "Frozen",
        ],
    ]

    private static let commonChoiceLabels: [String: String] = [
        "always_show": "Always Show",
        "on_hover": "On Hover",
        "hidden": "Hidden",
        "close_session": "Close Session",
        "keep_session": "Keep Session",
        "active_panes": "Active Panes",
        "active_tabs": "Active Tabs",
        "theme_accent": "Theme Accent",
        "option_swipe": "Option + Swipe",
        "bold_only": "Bold Only",
        "italic_only": "Italic Only",
        "light_themes": "Light Themes",
        "dark_themes": "Dark Themes",
        "cell_foreground": "Cell Foreground",
        "cell_background": "Cell Background",
        "top_left": "Top Left",
        "top_center": "Top Center",
        "top_right": "Top Right",
        "bottom_left": "Bottom Left",
        "bottom_center": "Bottom Center",
        "bottom_right": "Bottom Right",
    ]
}}
"""


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(
        description="Generate KoreSettingsSchema.swift from a Rex inspect.json .actions file."
    )
    parser.add_argument(
        "--input",
        required=True,
        type=Path,
        help="Path to inspect.json (only the top-level .actions array is read).",
    )
    group = parser.add_mutually_exclusive_group(required=True)
    group.add_argument(
        "--output",
        type=Path,
        help="Destination path for the generated Swift file.",
    )
    group.add_argument(
        "--stdout",
        action="store_true",
        help="Write the generated Swift source to stdout.",
    )
    args = parser.parse_args(argv)

    with args.input.open("r", encoding="utf-8") as fh:
        data = json.load(fh)

    settings = parse_settings(data)
    swift_src = generate_swift(settings)

    if args.stdout:
        sys.stdout.write(swift_src)
    else:
        args.output.parent.mkdir(parents=True, exist_ok=True)
        args.output.write_text(swift_src, encoding="utf-8")
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
