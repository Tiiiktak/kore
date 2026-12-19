import XCTest
import KoreProtocol
@testable import KoreTerminalCore

/// Expected bytes are the sequences libghostty-vt's key encoder documents
/// (xterm's PC-style function keys and modifier parameter `1 + mods`, and
/// the kitty keyboard protocol spec), checked through the real encoder.
final class KoreKeyEncoderTests: XCTestCase {
    private func encode(_ key: KorePhysicalKey, _ text: String = "", mods: KoreKeyModifiers = [],
                        consumed: KoreKeyModifiers = [], action: KoreKeyAction = .press,
                        options: KoreKeyEncoderOptions = KoreKeyEncoderOptions(),
                        optionAsAlt: KoreOptionAsAlt = .none) -> String {
        let encoder = KoreKeyEncoder(options: options, optionAsAlt: optionAsAlt)
        let bytes = encoder.encode(KoreKeyEvent(action: action, key: key, modifiers: mods,
                                                consumedModifiers: consumed, text: text))
        return String(decoding: bytes, as: UTF8.self)
    }

    private let esc = "\u{1B}"

    func testPlainText() {
        XCTAssertEqual(encode(.a, "a"), "a")
        XCTAssertEqual(encode(.a, "A", mods: .shift, consumed: .shift), "A")
        XCTAssertEqual(encode(.digit1, "!", mods: .shift, consumed: .shift), "!")
        XCTAssertEqual(encode(.space, " "), " ")
        // A non-US layout: the physical key is "a", the layout types "ф".
        XCTAssertEqual(encode(.a, "ф"), "ф")
    }

    func testEnterTabBackspaceEscape() {
        XCTAssertEqual(encode(.enter), "\r")
        XCTAssertEqual(encode(.numpadEnter), "\r")
        XCTAssertEqual(encode(.tab), "\t")
        XCTAssertEqual(encode(.tab, mods: .shift), "\(esc)[Z")
        XCTAssertEqual(encode(.backspace), "\u{7F}")
        XCTAssertEqual(encode(.backspace, options: KoreKeyEncoderOptions(backarrowSendsBS: true)), "\u{08}")
        XCTAssertEqual(encode(.escape), esc)
        XCTAssertEqual(encode(.delete), "\(esc)[3~")
        XCTAssertEqual(encode(.insert), "\(esc)[2~")
    }

    func testArrowsInNormalAndApplicationCursorMode() {
        XCTAssertEqual(encode(.arrowUp), "\(esc)[A")
        XCTAssertEqual(encode(.arrowDown), "\(esc)[B")
        XCTAssertEqual(encode(.arrowRight), "\(esc)[C")
        XCTAssertEqual(encode(.arrowLeft), "\(esc)[D")
        let decckm = KoreKeyEncoderOptions(cursorKeyApplication: true)
        XCTAssertEqual(encode(.arrowUp, options: decckm), "\(esc)OA")
        XCTAssertEqual(encode(.arrowDown, options: decckm), "\(esc)OB")
        XCTAssertEqual(encode(.arrowRight, options: decckm), "\(esc)OC")
        XCTAssertEqual(encode(.arrowLeft, options: decckm), "\(esc)OD")
        // Modified arrows use CSI even under DECCKM.
        XCTAssertEqual(encode(.arrowUp, mods: .control, options: decckm), "\(esc)[1;5A")
    }

    func testHomeEndPageKeys() {
        XCTAssertEqual(encode(.home), "\(esc)[H")
        XCTAssertEqual(encode(.end), "\(esc)[F")
        XCTAssertEqual(encode(.pageUp), "\(esc)[5~")
        XCTAssertEqual(encode(.pageDown), "\(esc)[6~")
        let decckm = KoreKeyEncoderOptions(cursorKeyApplication: true)
        XCTAssertEqual(encode(.home, options: decckm), "\(esc)OH")
        XCTAssertEqual(encode(.end, options: decckm), "\(esc)OF")
        XCTAssertEqual(encode(.pageUp, mods: .shift), "\(esc)[5;2~")
        XCTAssertEqual(encode(.end, mods: .control), "\(esc)[1;5F")
    }

    func testFunctionKeysWithModifiers() {
        let plain: [(KorePhysicalKey, String)] = [
            (.f1, "\(esc)OP"), (.f2, "\(esc)OQ"), (.f3, "\(esc)OR"), (.f4, "\(esc)OS"),
            (.f5, "\(esc)[15~"), (.f6, "\(esc)[17~"), (.f7, "\(esc)[18~"), (.f8, "\(esc)[19~"),
            (.f9, "\(esc)[20~"), (.f10, "\(esc)[21~"), (.f11, "\(esc)[23~"), (.f12, "\(esc)[24~"),
        ]
        for (key, expected) in plain {
            XCTAssertEqual(encode(key), expected, "\(key)")
        }
        XCTAssertEqual(encode(.f5, mods: .control), "\(esc)[15;5~")
        XCTAssertEqual(encode(.f12, mods: .shift), "\(esc)[24;2~")
        XCTAssertEqual(encode(.f1, mods: .shift), "\(esc)[1;2P")
        XCTAssertEqual(encode(.f4, mods: [.control, .shift]), "\(esc)[1;6S")
        XCTAssertEqual(encode(.f9, mods: .option, optionAsAlt: .both), "\(esc)[20;3~")
    }

    func testModifiedArrows() {
        XCTAssertEqual(encode(.arrowUp, mods: .shift), "\(esc)[1;2A")
        XCTAssertEqual(encode(.arrowDown, mods: .option, optionAsAlt: .both), "\(esc)[1;3B")
        XCTAssertEqual(encode(.arrowRight, mods: [.shift, .option], optionAsAlt: .both), "\(esc)[1;4C")
        XCTAssertEqual(encode(.arrowLeft, mods: .control), "\(esc)[1;5D")
        XCTAssertEqual(encode(.arrowUp, mods: [.control, .shift]), "\(esc)[1;6A")
        XCTAssertEqual(encode(.arrowUp, mods: [.control, .option, .shift], optionAsAlt: .both), "\(esc)[1;8A")
    }

    func testControlLettersAndPunctuation() {
        XCTAssertEqual(encode(.a, "a", mods: .control), "\u{01}")
        XCTAssertEqual(encode(.c, "c", mods: .control), "\u{03}")
        XCTAssertEqual(encode(.z, "z", mods: .control), "\u{1A}")
        XCTAssertEqual(encode(.space, " ", mods: .control), "\u{00}")
        XCTAssertEqual(encode(.backslash, "\\", mods: .control), "\u{1C}")
        XCTAssertEqual(encode(.bracketRight, "]", mods: .control), "\u{1D}")
        XCTAssertEqual(encode(.slash, "/", mods: .control), "\u{1F}")
        XCTAssertEqual(encode(.digit2, "2", mods: .control), "\u{00}")
        XCTAssertEqual(encode(.digit6, "6", mods: .control), "\u{1E}")
        XCTAssertEqual(encode(.digit3, "3", mods: .control), "\u{1B}")
        XCTAssertEqual(encode(.digit8, "8", mods: .control), "\u{7F}")
        XCTAssertEqual(encode(.minus, "_", mods: [.control, .shift], consumed: .shift), "\u{1F}")
        XCTAssertEqual(encode(.slash, "?", mods: [.control, .shift], consumed: .shift), "\u{7F}")
        XCTAssertEqual(encode(.digit6, "^", mods: [.control, .shift], consumed: .shift), "\u{1E}")
        // No C0 control for these: CSI u with the Ctrl parameter (5).
        XCTAssertEqual(encode(.minus, "-", mods: .control), "\(esc)[45;5u")
        XCTAssertEqual(encode(.backquote, "`", mods: .control), "\(esc)[96;5u")
        // The physical key decides on another layout.
        XCTAssertEqual(encode(.c, "с", mods: .control), "\u{03}")
    }

    /// Ctrl+[, Ctrl+I and Ctrl+M are ESC, TAB and CR in the legacy encoding
    /// (vim and readline use Ctrl+[ as Escape). libghostty-vt sends CSI u
    /// for them (fixterms), so `KoreKeyEncoder` substitutes the C0 byte.
    func testAwkwardControlKeysSendC0InLegacyMode() {
        XCTAssertEqual(encode(.bracketLeft, "[", mods: .control), "\u{1B}")
        XCTAssertEqual(encode(.i, "i", mods: .control), "\u{09}")
        XCTAssertEqual(encode(.m, "m", mods: .control), "\u{0D}")
        // The physical key decides when the layout types a letter of
        // another script (Cyrillic), and when the platform gave no text.
        XCTAssertEqual(encode(.i, "ш", mods: .control), "\u{09}")
        XCTAssertEqual(encode(.bracketLeft, "", mods: .control), "\u{1B}")
        // German Ctrl+ü sits on the US [ key but is not Escape: the
        // library's own CSI u form for ü stands.
        XCTAssertEqual(encode(.bracketLeft, "ü", mods: .control), "\(esc)[252;5u")
        // Caps Lock: Ctrl+I is still TAB.
        XCTAssertEqual(encode(.i, "I", mods: [.control, .capsLock]), "\u{09}")
        // A layout whose [ sits on another key (German: Option-5).
        XCTAssertEqual(encode(.digit5, "[", mods: .control), "\u{1B}")
        // Alt follows the library's own C0 rule: ESC-prefixed as Ctrl+Alt+A is.
        XCTAssertEqual(encode(.a, "a", mods: [.control, .option], optionAsAlt: .both), "\u{1B}\u{01}")
        XCTAssertEqual(encode(.bracketLeft, "[", mods: [.control, .option], optionAsAlt: .both), "\u{1B}\u{1B}")
        XCTAssertEqual(encode(.i, "i", mods: [.control, .option], optionAsAlt: .both), "\u{1B}\u{09}")
        // Shift (and Command) keep the CSI u form, as for every Ctrl+Shift letter.
        let ctrlShiftBracket = KoreKeyEvent(key: .bracketLeft, modifiers: [.control, .shift], consumedModifiers: .shift,
                                            text: "{", unshiftedCodepoint: 0x5B)
        XCTAssertEqual(KoreKeyEncoder().encode(ctrlShiftBracket), Data("\(esc)[123;5u".utf8))
        XCTAssertEqual(encode(.i, "I", mods: [.control, .shift], consumed: .shift), "\(esc)[105;6u")
        // Releases send nothing in legacy mode.
        XCTAssertEqual(encode(.bracketLeft, "[", mods: .control, action: .release), "")
        // Only these three: other letters come from the library unchanged.
        XCTAssertEqual(encode(.h, "h", mods: .control), "\u{08}")
        XCTAssertEqual(encode(.j, "j", mods: .control), "\u{0A}")
    }

    func testAwkwardControlKeysUnderKittyAndModifyOtherKeys() {
        let kitty = KoreKeyEncoderOptions(kittyFlags: .disambiguate)
        XCTAssertEqual(encode(.bracketLeft, "[", mods: .control, options: kitty), "\(esc)[91;5u")
        XCTAssertEqual(encode(.i, "i", mods: .control, options: kitty), "\(esc)[105;5u")
        XCTAssertEqual(encode(.m, "m", mods: .control, options: kitty), "\(esc)[109;5u")
        // xterm modifyOtherKeys 2: CSI 27 ; mods ; code ~.
        let mok = KoreKeyEncoderOptions(modifyOtherKeys2: true)
        XCTAssertEqual(encode(.bracketLeft, "[", mods: .control, options: mok), "\(esc)[27;5;91~")
        XCTAssertEqual(encode(.i, "i", mods: .control, options: mok), "\(esc)[27;5;105~")
        XCTAssertEqual(encode(.m, "m", mods: .control, options: mok), "\(esc)[27;5;109~")
    }

    func testOptionAsMeta() {
        // Off (Ghostty's default): Option composes, the layout's character
        // is sent as typed.
        XCTAssertEqual(encode(.a, "å", mods: .option, consumed: .option), "å")
        XCTAssertEqual(encode(.digit2, "™", mods: .option, consumed: .option), "™")
        // On: Option is Meta, ESC + the unmodified character.
        XCTAssertEqual(encode(.a, "a", mods: .option, optionAsAlt: .both), "\(esc)a")
        XCTAssertEqual(encode(.b, "b", mods: .option, optionAsAlt: .both), "\(esc)b")
        XCTAssertEqual(encode(.a, "A", mods: [.option, .shift], consumed: .shift, optionAsAlt: .both), "\(esc)A")
        XCTAssertEqual(encode(.backspace, mods: .option, optionAsAlt: .both), "\(esc)\u{7F}")
        XCTAssertEqual(encode(.a, "a", mods: [.control, .option], optionAsAlt: .both), "\(esc)\u{01}")
        // Left only: the right Option still composes.
        XCTAssertEqual(encode(.a, "a", mods: .option, optionAsAlt: .left), "\(esc)a")
        XCTAssertEqual(encode(.a, "å", mods: [.option, .rightOption], consumed: [.option, .rightOption],
                              optionAsAlt: .left), "å")
        // Mode 1036 off: no ESC prefix.
        XCTAssertEqual(encode(.a, "a", mods: .option, options: KoreKeyEncoderOptions(altEscPrefix: false),
                              optionAsAlt: .both), "a")
    }

    func testKittyDisambiguate() {
        let flags = KoreKeyEncoderOptions(kittyFlags: .disambiguate)
        XCTAssertEqual(encode(.a, "a", options: flags), "a")
        XCTAssertEqual(encode(.escape, options: flags), "\(esc)[27u")
        XCTAssertEqual(encode(.a, "a", mods: .control, options: flags), "\(esc)[97;5u")
        XCTAssertEqual(encode(.enter, options: flags), "\r")
        XCTAssertEqual(encode(.arrowUp, options: flags), "\(esc)[A")
        XCTAssertEqual(encode(.f5, mods: .control, options: flags), "\(esc)[15;5~")
    }

    func testKittyReportAll() {
        let flags = KoreKeyEncoderOptions(kittyFlags: [.disambiguate, .reportAll])
        XCTAssertEqual(encode(.a, "a", options: flags), "\(esc)[97u")
        XCTAssertEqual(encode(.enter, options: flags), "\(esc)[13u")
        XCTAssertEqual(encode(.tab, options: flags), "\(esc)[9u")
        XCTAssertEqual(encode(.backspace, options: flags), "\(esc)[127u")
        XCTAssertEqual(encode(.a, "A", mods: .shift, consumed: .shift, options: flags), "\(esc)[97;2u")
    }

    func testKittyReleaseInReportEventsMode() {
        let events = KoreKeyEncoderOptions(kittyFlags: [.disambiguate, .reportEvents])
        XCTAssertEqual(encode(.escape, action: .release, options: events), "\(esc)[27;1:3u")
        XCTAssertEqual(encode(.arrowUp, action: .release, options: events), "\(esc)[1;1:3A")
        XCTAssertEqual(encode(.arrowUp, action: .repeat, options: events), "\(esc)[1;1:2A")
        let all = KoreKeyEncoderOptions(kittyFlags: [.disambiguate, .reportEvents, .reportAll])
        XCTAssertEqual(encode(.a, "a", action: .release, options: all), "\(esc)[97;1:3u")
        // Without report-events a release sends nothing.
        XCTAssertEqual(encode(.a, "a", action: .release), "")
        XCTAssertEqual(encode(.escape, action: .release, options: KoreKeyEncoderOptions(kittyFlags: .disambiguate)), "")
    }

    func testNothingForModifiersAndComposition() {
        XCTAssertEqual(encode(.shiftLeft, mods: .shift), "")
        XCTAssertEqual(encode(.controlLeft, mods: .control), "")
        let composing = KoreKeyEncoder().encode(KoreKeyEvent(key: .n, text: "n", composing: true))
        XCTAssertTrue(composing.isEmpty)
    }

    func testControlAndFunctionCharactersAreNotPassedAsText() {
        XCTAssertEqual(KoreKeyEvent(key: .arrowUp, text: "\u{F700}").text, "")
        XCTAssertEqual(KoreKeyEvent(key: .a, text: "\u{01}").text, "")
        XCTAssertEqual(KoreKeyEvent(key: .a, text: "A").unshiftedCodepoint, 0x61)
        XCTAssertEqual(KoreKeyEvent(key: .bracketLeft).unshiftedCodepoint, 0x5B)
    }

    func testPhysicalKeyTables() {
        XCTAssertEqual(KorePhysicalKey(macKeyCode: 0x00), .a)
        XCTAssertEqual(KorePhysicalKey(macKeyCode: 0x24), .enter)
        XCTAssertEqual(KorePhysicalKey(macKeyCode: 0x60), .f5)
        XCTAssertEqual(KorePhysicalKey(macKeyCode: 0x7E), .arrowUp)
        XCTAssertEqual(KorePhysicalKey(macKeyCode: 0x3D), .altRight)
        XCTAssertEqual(KorePhysicalKey(hidUsage: 0x04), .a)
        XCTAssertEqual(KorePhysicalKey(hidUsage: 0x1D), .z)
        XCTAssertEqual(KorePhysicalKey(hidUsage: 0x27), .digit0)
        XCTAssertEqual(KorePhysicalKey(hidUsage: 0x3E), .f5)
        XCTAssertEqual(KorePhysicalKey(hidUsage: 0x52), .arrowUp)
        XCTAssertEqual(KorePhysicalKey(hidUsage: 0xE6), .altRight)
        // Raw values are GhosttyKey's.
        XCTAssertEqual(KorePhysicalKey.a.rawValue, 20)
        XCTAssertEqual(KorePhysicalKey.f12.rawValue, 132)
        XCTAssertEqual(KorePhysicalKey.arrowUp.rawValue, 78)
        XCTAssertEqual(KorePhysicalKey.numpadEnter.rawValue, 97)
    }

    func testOptionAsAltSetting() {
        let defaults = UserDefaults(suiteName: "KoreKeyEncoderTests-\(UUID().uuidString)")!
        // Rex's default: Automatic (by keyboard layout).
        XCTAssertEqual(KoreOptionAsAlt.current(defaults), .automatic)
        XCTAssertEqual(KoreOptionAsAlt.automatic.resolved(keyboardLayoutID: "com.apple.keylayout.US"), .both)
        XCTAssertEqual(KoreOptionAsAlt.automatic.resolved(keyboardLayoutID: "com.apple.keylayout.USInternational"), .both)
        XCTAssertEqual(KoreOptionAsAlt.automatic.resolved(keyboardLayoutID: "com.apple.keylayout.ABC"), KoreOptionAsAlt.none)
        XCTAssertEqual(KoreOptionAsAlt.automatic.resolved(keyboardLayoutID: "com.apple.keylayout.German"), KoreOptionAsAlt.none)
        XCTAssertEqual(KoreOptionAsAlt.automatic.resolved(keyboardLayoutID: nil), KoreOptionAsAlt.none)
        XCTAssertEqual(KoreOptionAsAlt.left.resolved(keyboardLayoutID: "com.apple.keylayout.German"), .left)
        XCTAssertFalse(KoreOptionAsAlt.automatic.treatsOptionAsAlt(.option), "unresolved automatic composes")
        defaults.set("false", forKey: KoreOptionAsAlt.defaultsKey)
        XCTAssertEqual(KoreOptionAsAlt.current(defaults), KoreOptionAsAlt.none)
        defaults.set("true", forKey: KoreOptionAsAlt.defaultsKey)
        XCTAssertEqual(KoreOptionAsAlt.current(defaults), .both)
        defaults.set("left", forKey: KoreOptionAsAlt.defaultsKey)
        XCTAssertEqual(KoreOptionAsAlt.current(defaults), .left)
        XCTAssertTrue(KoreOptionAsAlt.left.treatsOptionAsAlt(.option))
        XCTAssertFalse(KoreOptionAsAlt.left.treatsOptionAsAlt([.option, .rightOption]))
        XCTAssertTrue(KoreOptionAsAlt.right.treatsOptionAsAlt([.option, .rightOption]))
        XCTAssertFalse(KoreOptionAsAlt.none.treatsOptionAsAlt(.option))
    }

    // MARK: Engine sync

    func testEngineSyncsKeyModesFromTheTerminal() throws {
        try XCTSkipUnless(KoreVTEngine.isSupported)
        let engine = KoreVTEngine(cols: 80, rows: 24)
        let up = KoreKeyEvent(key: .arrowUp)
        XCTAssertEqual(engine.encodeKey(up), Data("\(esc)[A".utf8))
        engine.feed("\(esc)[?1h")
        XCTAssertEqual(engine.encodeKey(up), Data("\(esc)OA".utf8), "DECCKM from the stream")
        engine.feed("\(esc)[?1l")
        XCTAssertEqual(engine.encodeKey(up), Data("\(esc)[A".utf8))

        let escape = KoreKeyEvent(key: .escape)
        XCTAssertEqual(engine.encodeKey(escape), Data(esc.utf8))
        engine.feed("\(esc)[>1u")
        XCTAssertEqual(engine.encodeKey(escape), Data("\(esc)[27u".utf8), "kitty disambiguate pushed")
        engine.feed("\(esc)[>11u")
        XCTAssertEqual(engine.encodeKey(KoreKeyEvent(key: .a, text: "a")), Data("\(esc)[97u".utf8), "report-all")
        XCTAssertEqual(engine.encodeKey(KoreKeyEvent(action: .release, key: .a, text: "a")),
                       Data("\(esc)[97;1:3u".utf8), "release in report-events mode")
        engine.feed("\(esc)[<u\(esc)[<u")
        XCTAssertEqual(engine.encodeKey(escape), Data(esc.utf8), "flags popped")

        // Ctrl+[ follows the terminal's modes: C0 in legacy, CSI u under
        // kitty flags pushed by the program, CSI 27 under modifyOtherKeys 2.
        let ctrlBracket = KoreKeyEvent(key: .bracketLeft, modifiers: .control, text: "[")
        XCTAssertEqual(engine.encodeKey(ctrlBracket), Data([0x1B]))
        engine.feed("\(esc)[>1u")
        XCTAssertEqual(engine.encodeKey(ctrlBracket), Data("\(esc)[91;5u".utf8))
        engine.feed("\(esc)[<u")
        XCTAssertEqual(engine.encodeKey(ctrlBracket), Data([0x1B]))
        engine.feed("\(esc)[>4;2m")
        XCTAssertEqual(engine.encodeKey(ctrlBracket), Data("\(esc)[27;5;91~".utf8))
        engine.feed("\(esc)[>4m")
        XCTAssertEqual(engine.encodeKey(ctrlBracket), Data([0x1B]))
        XCTAssertEqual(engine.encodeKey(KoreKeyEvent(key: .m, modifiers: .control, text: "m")), Data([0x0D]))

        // modifyOtherKeys level 2.
        engine.feed("\(esc)[>4;2m")
        XCTAssertEqual(engine.encodeKey(KoreKeyEvent(key: .i, modifiers: .control, text: "i")),
                       Data("\(esc)[27;5;105~".utf8))
        XCTAssertEqual(engine.encodeKey(KoreKeyEvent(key: .a, modifiers: .control, text: "a")),
                       Data("\(esc)[27;5;97~".utf8))
        engine.feed("\(esc)[>4m")
        XCTAssertEqual(engine.encodeKey(KoreKeyEvent(key: .a, modifiers: .control, text: "a")), Data([0x01]))

        // Option as Alt is the app's setting, kept across syncs.
        let optionA = KoreKeyEvent(key: .a, modifiers: .option, text: "a")
        XCTAssertEqual(engine.encodeKey(optionA, optionAsAlt: .both), Data("\(esc)a".utf8))
        // Mode 1036 off removes the ESC prefix.
        engine.feed("\(esc)[?1036l")
        XCTAssertEqual(engine.encodeKey(optionA, optionAsAlt: .both), Data("a".utf8))
    }

    func testEngineFollowsSnapshotModeBits() throws {
        try XCTSkipUnless(KoreVTEngine.isSupported)
        let json: [String: Any] = [
            "size": ["cols": 80, "rows": 24],
            "cursor": ["x": 0, "y": 0, "visible": true, "style": 0],
            "mode_bits": KoreTerminalMode.appCursorKeys | KoreTerminalMode.kittyKeyboard,
            "seq": 1, "scrollback_lines": 0, "viewport_ansi": "",
        ]
        let snapshot = try JSONDecoder().decode(ViewportSnapshot.self, from: JSONSerialization.data(withJSONObject: json))
        let engine = KoreVTEngine(snapshot: snapshot)
        XCTAssertEqual(engine.encodeKey(KoreKeyEvent(key: .escape)), Data("\(esc)[27u".utf8))
        // Under the kitty protocol arrows are CSI whatever DECCKM says.
        XCTAssertEqual(engine.encodeKey(KoreKeyEvent(key: .arrowLeft)), Data("\(esc)[D".utf8))
        engine.feed("\(esc)[<u")
        XCTAssertEqual(engine.encodeKey(KoreKeyEvent(key: .arrowLeft)), Data("\(esc)OD".utf8), "DECCKM from mode_bits")
    }

    func testOptionsFromDaemonModeBits() {
        XCTAssertEqual(KoreKeyEncoderOptions(modeBits: 0), KoreKeyEncoderOptions())
        let options = KoreKeyEncoderOptions(modeBits: KoreTerminalMode.appCursorKeys | KoreTerminalMode.kittyKeyboard)
        XCTAssertTrue(options.cursorKeyApplication)
        XCTAssertEqual(options.kittyFlags, .disambiguate)
    }
}

/// The Swift encoder used where libghostty-vt has no slice (x86_64 iOS
/// simulator).
final class KoreFallbackKeyEncodingTests: XCTestCase {
    private func encode(_ key: KorePhysicalKey, _ text: String = "", mods: KoreKeyModifiers = [],
                        options: KoreKeyEncoderOptions = KoreKeyEncoderOptions(),
                        optionAsAlt: KoreOptionAsAlt = .none) -> String {
        String(decoding: KoreFallbackKeyEncoding.encode(KoreKeyEvent(key: key, modifiers: mods, text: text),
                                                        options: options, optionAsAlt: optionAsAlt), as: UTF8.self)
    }

    func testTextComesBeforeTheKey() {
        // A key that carries text sends it, whatever the key is.
        XCTAssertEqual(encode(.enter, "か"), "か")
        XCTAssertEqual(encode(.space, "你好"), "你好")
        XCTAssertEqual(encode(.a, "a"), "a")
        XCTAssertEqual(encode(.a, "å", mods: .option), "å")
    }

    func testSpecialAndControlKeys() {
        XCTAssertEqual(encode(.enter), "\r")
        XCTAssertEqual(encode(.arrowUp), "\u{1B}[A")
        XCTAssertEqual(encode(.arrowUp, options: KoreKeyEncoderOptions(cursorKeyApplication: true)), "\u{1B}OA")
        XCTAssertEqual(encode(.c, "c", mods: .control), "\u{03}")
        XCTAssertEqual(encode(.bracketLeft, "[", mods: .control), "\u{1B}")
        XCTAssertEqual(encode(.i, "i", mods: .control), "\u{09}")
        XCTAssertEqual(encode(.a, "a", mods: .option, optionAsAlt: .both), "\u{1B}a")
        XCTAssertEqual(KoreFallbackKeyEncoding.encode(KoreKeyEvent(action: .release, key: .a, text: "a"),
                                                      options: KoreKeyEncoderOptions(), optionAsAlt: .none), Data())
    }
}
