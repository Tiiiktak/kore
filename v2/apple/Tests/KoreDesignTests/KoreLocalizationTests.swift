import XCTest
@testable import KoreDesign

@MainActor
final class KoreLocalizationTests: XCTestCase {
    func testLocalizableStringsKeyParityBetweenEnAndZhHans() {
        let report = KoreLocalizationStore.checkKeyParity(
            table: "Localizable",
            in: KoreLocalizationStore.designResourceBundle
        )
        XCTAssertGreaterThan(report.enKeyCount, 0, "en.lproj/Localizable.strings must not be empty")
        XCTAssertEqual(report.enKeyCount, report.zhHansKeyCount, "en and zh-Hans key counts must match")
        XCTAssertTrue(report.missingInZhHans.isEmpty, "Missing keys in zh-Hans.lproj/Localizable.strings: \(report.missingInZhHans)")
        XCTAssertTrue(report.missingInEn.isEmpty, "Missing keys in en.lproj/Localizable.strings: \(report.missingInEn)")
        XCTAssertTrue(report.isComplete)
    }

    func testDynamicLanguageSwitchingAndPersistence() throws {
        let suite = "com.kore.tests.l10n.\(UUID().uuidString)"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }

        // Default `.system` with Chinese preferred language resolves to zh-Hans.
        let store = KoreLocalizationStore(defaults: defaults, preferredLanguagesProvider: { ["zh-Hans-CN", "en-US"] })
        XCTAssertEqual(store.language, .system)
        XCTAssertEqual(store.resolvedLanguageCode, "zh-Hans")
        XCTAssertEqual(store.localized("common.cancel"), "取消")
        XCTAssertEqual(store.localized("terminal.scrollToBottomCount", 12), "回到底部（12 行）")

        // Switch live to English without restarting.
        store.language = .en
        XCTAssertEqual(store.resolvedLanguageCode, "en")
        XCTAssertEqual(store.effectiveLocale.identifier, "en")
        XCTAssertEqual(store.localized("common.cancel"), "Cancel")
        XCTAssertEqual(store.localized("terminal.scrollToBottomCount", 12), "Scroll to Bottom (12 lines)")
        XCTAssertEqual(defaults.string(forKey: KoreLocalizationStore.defaultsKey), "en")

        // Reload from same UserDefaults preserves chosen language.
        let reloaded = KoreLocalizationStore(defaults: defaults, preferredLanguagesProvider: { ["zh-Hans-CN"] })
        XCTAssertEqual(reloaded.language, .en)
        XCTAssertEqual(reloaded.resolvedLanguageCode, "en")
        XCTAssertEqual(reloaded.localized("status.connected"), "Connected")

        // Switch to zh-Hans explicitly.
        reloaded.language = .zhHans
        XCTAssertEqual(reloaded.resolvedLanguageCode, "zh-Hans")
        XCTAssertEqual(reloaded.localized("status.connected"), "已连接")
    }

    func testAppShellAndSettingsStringsKeyParity() throws {
        // Locate v2/apple/App/{en,zh-Hans}.lproj relative to this test file.
        let testFile = URL(fileURLWithPath: #filePath)
        let appleRoot = testFile
            .deletingLastPathComponent() // KoreDesignTests
            .deletingLastPathComponent() // Tests
            .deletingLastPathComponent() // v2/apple
        let appDir = appleRoot.appendingPathComponent("App", isDirectory: true)

        for table in ["Shell", "Settings"] {
            let enURL = appDir.appendingPathComponent("en.lproj/\(table).strings")
            let zhURL = appDir.appendingPathComponent("zh-Hans.lproj/\(table).strings")
            let enDict = try XCTUnwrap(NSDictionary(contentsOf: enURL) as? [String: String], "Failed to parse \(enURL.path)")
            let zhDict = try XCTUnwrap(NSDictionary(contentsOf: zhURL) as? [String: String], "Failed to parse \(zhURL.path)")
            let enKeys = Set(enDict.keys)
            let zhKeys = Set(zhDict.keys)
            XCTAssertGreaterThan(enKeys.count, 0, "\(table).strings must not be empty")
            XCTAssertEqual(enKeys.subtracting(zhKeys).sorted(), [], "Missing keys in zh-Hans.lproj/\(table).strings")
            XCTAssertEqual(zhKeys.subtracting(enKeys).sorted(), [], "Missing keys in en.lproj/\(table).strings")
        }
    }
}
