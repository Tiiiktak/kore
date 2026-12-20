import Combine
import Foundation
import XCTest
@testable import KoreDesign

final class KoreSettingsStoreTests: XCTestCase {
    private var suiteName: String!
    private var defaults: UserDefaults!
    private var store: KoreSettingsStore!

    override func setUp() {
        super.setUp()
        suiteName = "com.kore.tests.settings.\(UUID().uuidString)"
        defaults = UserDefaults(suiteName: suiteName)!
        defaults.removePersistentDomain(forName: suiteName)
        store = KoreSettingsStore(defaults: defaults)
    }

    override func tearDown() {
        defaults.removePersistentDomain(forName: suiteName)
        store = nil
        defaults = nil
        suiteName = nil
        super.tearDown()
    }

    // MARK: - Choice Semantics

    func testChoiceActionSetsAndCyclesWithWrap() throws {
        let action = "client.setting.interface.toolbar.layout"
        let key = "interface.toolbar.layout"

        // Set explicitly to first enum value ("above").
        XCTAssertEqual(try store.perform(action: action, args: ["value": "above"]), .choice("above"))
        XCTAssertEqual(store.choice(forKey: key), "above")

        // Omit value -> cycles through ["above", "left", "right"] and wraps to "above".
        XCTAssertEqual(try store.perform(action: action), .choice("left"))
        XCTAssertEqual(try store.perform(action: action), .choice("right"))
        XCTAssertEqual(try store.perform(action: action), .choice("above"))
        XCTAssertEqual(store.choice(forKey: key), "above")
    }

    func testChoiceActionRejectsInvalidChoice() {
        XCTAssertThrowsError(
            try store.perform(action: "client.setting.interface.toolbar.layout", args: ["value": "below"])
        ) { error in
            guard case KoreSettingsActionError.invalidValue = error else {
                return XCTFail("Expected .invalidValue, got \(error)")
            }
        }
    }

    // MARK: - Bool Semantics

    func testBoolActionTogglesAndSetsExplicitly() throws {
        let action = "client.setting.developer.mode.enabled"
        let key = "developer.mode.enabled"

        XCTAssertFalse(store.bool(forKey: key))
        // Omit value -> toggle.
        XCTAssertEqual(try store.perform(action: action), .bool(true))
        XCTAssertTrue(store.bool(forKey: key))
        XCTAssertEqual(try store.perform(action: action), .bool(false))
        XCTAssertFalse(store.bool(forKey: key))

        // Explicit values.
        XCTAssertEqual(try store.perform(action: action, args: ["value": true]), .bool(true))
        XCTAssertEqual(try store.perform(action: action, args: ["value": false]), .bool(false))
    }

    func testBoolActionRejectsIntegerInsteadOfBool() {
        XCTAssertThrowsError(
            try store.perform(action: "client.setting.developer.mode.enabled", args: ["value": 1])
        ) { error in
            guard case KoreSettingsActionError.invalidValue = error else {
                return XCTFail("Expected .invalidValue, got \(error)")
            }
        }
    }

    // MARK: - Number Semantics

    func testNumberActionIncreaseDecreaseClampAndReset() throws {
        let action = "client.setting.terminal.typography.size"
        let key = "terminal.typography.size"
        // Default is 13, min 6, max 72, step 1.
        XCTAssertEqual(store.number(forKey: key), 13.0)

        XCTAssertEqual(try store.perform(action: action, args: ["increase": 3]), .number(16.0))
        XCTAssertEqual(try store.perform(action: action, args: ["decrease": 2]), .number(14.0))
        XCTAssertTrue(store.isModified(key: key))

        // Direct set clamps to [min, max].
        XCTAssertEqual(try store.perform(action: action, args: ["value": 999.0]), .number(72.0))
        XCTAssertEqual(try store.perform(action: action, args: ["value": -5.0]), .number(6.0))

        // Step clamping at boundary.
        XCTAssertEqual(try store.perform(action: action, args: ["decrease": 10]), .number(6.0))

        // Reset restores default.
        XCTAssertEqual(try store.perform(action: action, args: ["reset": true]), .number(13.0))
        XCTAssertEqual(store.number(forKey: key), 13.0)
        XCTAssertFalse(store.isModified(key: key))
    }

    func testNumberActionFractionalStepsAvoidDrift() throws {
        let action = "client.setting.interface.inactive_panes.content_opacity"
        // Default 0.85, step 0.05, range 0.0...1.0.
        XCTAssertEqual(try store.perform(action: action, args: ["increase": 1]), .number(0.9))
        XCTAssertEqual(try store.perform(action: action, args: ["increase": 2]), .number(1.0))
        XCTAssertEqual(try store.perform(action: action, args: ["decrease": 3]), .number(0.85))
    }

    func testNumberActionRequiresAtLeastOneArgument() {
        XCTAssertThrowsError(
            try store.perform(action: "client.setting.terminal.typography.size", args: [:])
        ) { error in
            guard case KoreSettingsActionError.missingArgument = error else {
                return XCTFail("Expected .missingArgument, got \(error)")
            }
        }
    }

    // MARK: - String Semantics

    func testStringActionSetsAndRequiresValue() throws {
        let action = "client.setting.terminal.new_sessions.default_folder"
        let key = "terminal.new_sessions.default_folder"

        XCTAssertEqual(try store.perform(action: action, args: ["value": "~/projects"]), .string("~/projects"))
        XCTAssertEqual(store.string(forKey: key), "~/projects")

        XCTAssertThrowsError(try store.perform(action: action, args: [:])) { error in
            guard case KoreSettingsActionError.missingArgument = error else {
                return XCTFail("Expected .missingArgument, got \(error)")
            }
        }
    }

    // MARK: - Color Semantics

    func testColorActionNormalizesPersistsAndValidates() throws {
        let customDescriptor = KoreSettingDescriptor(
            key: "interface.custom.tint_color",
            tab: .interface,
            group: "custom",
            title: "Custom Tint",
            description: "Test color setting.",
            keywords: "color",
            kind: .color(defaultHex: "#007AFF")
        )
        let colorStore = KoreSettingsStore(defaults: defaults, descriptors: [customDescriptor])

        XCTAssertEqual(colorStore.colorHex(forKey: customDescriptor.key), "#007AFF")
        XCTAssertEqual(
            try colorStore.perform(action: customDescriptor.actionName, args: ["value": "abc"]),
            .color("#AABBCC")
        )
        XCTAssertEqual(
            try colorStore.perform(action: customDescriptor.actionName, args: ["value": "#12ab34"]),
            .color("#12AB34")
        )

        let reloaded = KoreSettingsStore(defaults: defaults, descriptors: [customDescriptor])
        XCTAssertEqual(reloaded.colorHex(forKey: customDescriptor.key), "#12AB34")

        XCTAssertThrowsError(
            try colorStore.perform(action: customDescriptor.actionName, args: ["value": "not-a-color"])
        ) { error in
            guard case KoreSettingsActionError.invalidValue = error else {
                return XCTFail("Expected .invalidValue, got \(error)")
            }
        }
    }

    // MARK: - Activity Status Semantics

    func testActivityStatusToggleMasterAndChannelOverrides() throws {
        let action = "client.setting.notifications.activity.status_blocked"
        let key = "notifications.activity.status_blocked"

        // Default is enabled with sound_name "attention".
        XCTAssertTrue(store.activityStatus(forKey: key).enabled)
        XCTAssertEqual(store.activityStatus(forKey: key).soundName, "attention")

        // Empty args toggles all channels off.
        _ = try store.perform(action: action)
        var status = store.activityStatus(forKey: key)
        XCTAssertFalse(status.enabled)
        XCTAssertFalse(status.tabs)
        XCTAssertFalse(status.notifications)
        XCTAssertFalse(status.dockBadge)
        XCTAssertFalse(status.sound)

        // Sub-field overrides enable only the requested channels and set sound_name.
        _ = try store.perform(action: action, args: [
            "notifications": true,
            "sound": true,
            "sound_name": "warning",
        ])
        status = store.activityStatus(forKey: key)
        XCTAssertTrue(status.enabled)
        XCTAssertFalse(status.tabs)
        XCTAssertTrue(status.notifications)
        XCTAssertFalse(status.dockBadge)
        XCTAssertTrue(status.sound)
        XCTAssertEqual(status.soundName, "warning")

        // Invalid sound_name throws.
        XCTAssertThrowsError(
            try store.perform(action: action, args: ["sound_name": "airhorn"])
        ) { error in
            guard case KoreSettingsActionError.invalidValue = error else {
                return XCTFail("Expected .invalidValue, got \(error)")
            }
        }
    }

    // MARK: - Persistence, JSON Args & Unknown Actions

    func testPersistenceAcrossStoreInstances() throws {
        _ = try store.perform(action: "client.setting.interface.toolbar.layout", args: ["value": "right"])
        _ = try store.perform(action: "client.setting.developer.mode.enabled", args: ["value": true])
        _ = try store.perform(action: "client.setting.terminal.cursor.interval", args: ["value": 750])
        _ = try store.perform(action: "client.setting.terminal.typography.font", args: ["value": "JetBrains Mono"])
        _ = try store.perform(action: "client.setting.notifications.activity.status_done", args: [
            "sound_name": "tap",
            "dock_badge": false,
        ])

        let reloaded = KoreSettingsStore(defaults: defaults)
        XCTAssertEqual(reloaded.choice(forKey: "interface.toolbar.layout"), "right")
        XCTAssertEqual(reloaded.bool(forKey: "developer.mode.enabled"), true)
        XCTAssertEqual(reloaded.number(forKey: "terminal.cursor.interval"), 750)
        XCTAssertEqual(reloaded.string(forKey: "terminal.typography.font"), "JetBrains Mono")
        XCTAssertEqual(reloaded.activityStatus(forKey: "notifications.activity.status_done").soundName, "tap")
        XCTAssertEqual(reloaded.activityStatus(forKey: "notifications.activity.status_done").dockBadge, false)
    }

    func testJSONDeserializedArgumentsWorkWithNSNumberBridging() throws {
        let boolJSON = Data(#"{"value": true}"#.utf8)
        let boolArgs = try XCTUnwrap(JSONSerialization.jsonObject(with: boolJSON) as? [String: Any])
        XCTAssertEqual(
            try store.perform(action: "client.setting.developer.mode.enabled", args: boolArgs),
            .bool(true)
        )

        let incJSON = Data(#"{"increase": 2}"#.utf8)
        let incArgs = try XCTUnwrap(JSONSerialization.jsonObject(with: incJSON) as? [String: Any])
        XCTAssertEqual(
            try store.perform(action: "client.setting.interface.tabs.count", args: incArgs),
            .number(5.0)
        )

        // JSON boolean `true` must not be accepted as integer for `increase`.
        let badIncJSON = Data(#"{"increase": true}"#.utf8)
        let badIncArgs = try XCTUnwrap(JSONSerialization.jsonObject(with: badIncJSON) as? [String: Any])
        XCTAssertThrowsError(
            try store.perform(action: "client.setting.interface.tabs.count", args: badIncArgs)
        )
    }

    func testUnknownActionThrows() {
        XCTAssertThrowsError(try store.perform(action: "pane.close")) { error in
            XCTAssertEqual(error as? KoreSettingsActionError, .unknownAction("pane.close"))
        }
        XCTAssertThrowsError(try store.perform(action: "client.setting.does.not.exist")) { error in
            XCTAssertEqual(
                error as? KoreSettingsActionError,
                .unknownAction("client.setting.does.not.exist")
            )
        }
    }

    func testObservableObjectPublishesUpdates() throws {
        var notifications = 0
        let cancellable = store.objectWillChange.sink { _ in notifications += 1 }
        defer { cancellable.cancel() }

        _ = try store.perform(action: "client.setting.interface.appearance.style")
        XCTAssertGreaterThanOrEqual(notifications, 1)
    }
}
