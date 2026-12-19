import XCTest
import KoreProtocol
@testable import KoreTerminalCore
#if os(macOS)
import AppKit
#endif

/// Composition rules for the text input views. Real input methods need a
/// person at the keyboard, so these drive the composer with the call
/// sequences AppKit and UIKit make for pinyin, kana, dead keys and plain
/// typing, and check what reaches the PTY.
final class KoreTextInputComposerTests: XCTestCase {
    private var outputs: [KoreTextInputComposer.Output] = []
    private var composer: KoreTextInputComposer!
    private let encoder = KoreKeyEncoder()

    override func setUp() {
        outputs = []
        composer = KoreTextInputComposer { [unowned self] in self.outputs.append($0) }
    }

    /// The bytes the PTY would get, through the real key encoder.
    private var bytes: String {
        var data = Data()
        for output in outputs {
            switch output {
            case .key(let key): data.append(encoder.encode(key))
            case .text(let text): data.append(Data(text.utf8))
            case .preedit: break
            }
        }
        return String(decoding: data, as: UTF8.self)
    }

    private var preedits: [String] {
        outputs.compactMap { if case let .preedit(text, _) = $0 { return text } else { return nil } }
    }

    /// One key-down as `TerminalInputNSView.keyDown` handles it: the IME
    /// callbacks run between `beginKey` and `endKey`.
    private func key(_ key: KorePhysicalKey, _ text: String, mods: KoreKeyModifiers = [],
                     ime: () -> Void = {}) {
        composer.beginKey()
        ime()
        composer.endKey(KoreKeyEvent(key: key, modifiers: mods, text: text))
    }

    func testPlainTypingSendsEachKeyThroughTheEncoder() {
        key(.l, "l") { composer.insertText("l") }
        key(.s, "s") { composer.insertText("s") }
        key(.enter, "\r")
        XCTAssertEqual(bytes, "ls\r")
        XCTAssertTrue(preedits.isEmpty)
    }

    func testPinyinCompositionSendsOnlyTheCommittedText() {
        key(.n, "n") { composer.setMarkedText("n", selectedRange: NSRange(location: 1, length: 0)) }
        key(.i, "i") { composer.setMarkedText("ni", selectedRange: NSRange(location: 2, length: 0)) }
        XCTAssertEqual(bytes, "", "nothing reaches the PTY while composing")
        XCTAssertEqual(composer.markedText, "ni")
        XCTAssertEqual(composer.markedRange, NSRange(location: 0, length: 2))
        // Space picks the first candidate.
        key(.space, " ") { composer.insertText("你") }
        XCTAssertEqual(bytes, "你")
        XCTAssertFalse(composer.hasMarkedText)
        XCTAssertEqual(preedits, ["n", "ni", ""])
        XCTAssertEqual(outputs.last, .key(KoreTextInputComposer.committedText("你")),
                       "an IME commit is its own text event, not the Space key")
    }

    func testBackspaceAndEscapeInsideACompositionAreNotSent() {
        key(.k, "k") { composer.setMarkedText("k", selectedRange: NSRange(location: 1, length: 0)) }
        key(.backspace, "") { composer.setMarkedText("", selectedRange: NSRange(location: 0, length: 0)) }
        XCTAssertEqual(bytes, "", "Backspace ended the composition; it must not delete text before it")
        key(.a, "a") { composer.setMarkedText("あ", selectedRange: NSRange(location: 1, length: 0)) }
        key(.escape, "") { composer.unmarkText(commit: false) }
        XCTAssertEqual(bytes, "")
        // Now outside any composition Backspace is a key again.
        key(.backspace, "")
        XCTAssertEqual(bytes, "\u{7F}")
    }

    func testEnterCommitsKanaWithoutSendingReturn() {
        key(.k, "k") { composer.setMarkedText("k", selectedRange: NSRange(location: 1, length: 0)) }
        key(.a, "a") { composer.setMarkedText("か", selectedRange: NSRange(location: 1, length: 0)) }
        key(.enter, "\r") { composer.insertText("か") }
        XCTAssertEqual(bytes, "か")
    }

    func testDeadKeyComposesOneCharacter() {
        // Option-e on a US layout marks "´", then e commits "é".
        key(.e, "´", mods: .option) { composer.setMarkedText("´", selectedRange: NSRange(location: 1, length: 0)) }
        XCTAssertEqual(bytes, "")
        key(.e, "e") { composer.insertText("é") }
        XCTAssertEqual(bytes, "é")
        XCTAssertEqual(preedits, ["´", ""])
    }

    func testOptionComposedCharacterIsSentAsTyped() {
        composer.beginKey()
        composer.insertText("å")
        composer.endKey(KoreKeyEvent(key: .a, modifiers: .option, consumedModifiers: .option, text: "å"))
        XCTAssertEqual(bytes, "å")
    }

    func testTextCommittedOutsideAKeyIsSentAsTextNotAPaste() {
        composer.setMarkedText("zhongwen", selectedRange: NSRange(location: 8, length: 0))
        composer.insertText("中文")
        XCTAssertEqual(outputs.last, .text("中文"))
        XCTAssertEqual(bytes, "中文")
        XCTAssertFalse(bytes.contains("\u{1B}[200~"))
    }

    func testUIKitUnmarkCommitsTheMarkedText() {
        composer.setMarkedText("拼音", selectedRange: NSRange(location: 2, length: 0))
        composer.unmarkText(commit: true)
        XCTAssertEqual(bytes, "拼音")
        XCTAssertEqual(preedits, ["拼音", ""])
        composer.setMarkedText("x", selectedRange: NSRange(location: 1, length: 0))
        composer.discardMarkedText()
        XCTAssertEqual(bytes, "拼音")
    }

    func testCaretIsReportedInCharacters() {
        composer.setMarkedText("中文ab", selectedRange: NSRange(location: 1, length: 0))
        XCTAssertEqual(outputs.last, .preedit("中文ab", caret: 1))
        composer.setMarkedText("👍🏽x", selectedRange: NSRange(location: 4, length: 0))
        XCTAssertEqual(outputs.last, .preedit("👍🏽x", caret: 1))
        composer.setMarkedText("ab", selectedRange: NSRange(location: NSNotFound, length: 0))
        XCTAssertEqual(outputs.last, .preedit("ab", caret: 2))
        XCTAssertEqual(KoreTextInputComposer.characterOffset(utf16: 3, in: "👍🏽x"), 0, "inside a grapheme")
    }

    /// Under kitty report-all (Neovim, Helix) the key that commits a
    /// composition must not be encoded: `CSI 13 u` would replace the text.
    func testCommitUnderKittyReportAllSendsTheTextOnly() {
        let reportAll = KoreKeyEncoder(options: KoreKeyEncoderOptions(kittyFlags: [.disambiguate, .reportAll]))
        for (key, text) in [(KorePhysicalKey.enter, ""), (.space, " "), (.digit1, "1")] {
            var sent = Data()
            let composer = KoreTextInputComposer {
                switch $0 {
                case .key(let event): sent.append(reportAll.encode(event))
                case .text(let text): sent.append(Data(text.utf8))
                case .preedit: break
                }
            }
            composer.beginKey()
            composer.setMarkedText("nihao", selectedRange: NSRange(location: 5, length: 0))
            composer.endKey(KoreKeyEvent(key: .o, text: "o"))
            XCTAssertTrue(sent.isEmpty, "composing sends nothing")
            composer.beginKey()
            composer.insertText("你好")
            composer.endKey(KoreKeyEvent(key: key, text: text))
            XCTAssertEqual(String(decoding: sent, as: UTF8.self), "你好", "\(key)")
        }
        // Plain typing still goes through the encoder: report-all reports it.
        var sent = Data()
        let composer = KoreTextInputComposer { if case let .key(event) = $0 { sent.append(reportAll.encode(event)) } }
        composer.beginKey()
        composer.insertText("a")
        composer.endKey(KoreKeyEvent(key: .a, text: "a"))
        XCTAssertEqual(String(decoding: sent, as: UTF8.self), "\u{1B}[97u")
    }

    func testTextCommittedWithoutACompositionIsTheKeysText() {
        // A layout or text service that inserts more than one character
        // with no composition open: the key carries it, as in Ghostty.
        key(.a, "a") { composer.insertText("ab") }
        XCTAssertEqual(bytes, "ab")
        guard case let .key(event)? = outputs.last else { return XCTFail("expected a key") }
        XCTAssertEqual(event.key, .a)
        XCTAssertEqual(event.text, "ab")
    }

    /// The commit cases the review probed with the real encoder, under
    /// legacy, kitty disambiguate and disambiguate + report-all (and
    /// report-associated, which would attach the text to the key): the
    /// committed text arrives once, the committing key is dropped, and an
    /// arrow is replayed after the text. The Swift fallback encoder (x86_64
    /// simulator) gives the same bytes.
    func testCommitMatrixAcrossKittyFlags() {
        struct Case { let name: String; let marked: String; let commit: String
                      let key: KorePhysicalKey; let keyText: String; let mods: KoreKeyModifiers; let expected: [UInt8: String] }
        let right: [UInt8: String] = [0: "\u{1B}[C", 1: "\u{1B}[C", 9: "\u{1B}[C", 25: "\u{1B}[C"]
        let cases = [
            Case(name: "Korean + Right", marked: "한", commit: "한", key: .arrowRight, keyText: "", mods: [],
                 expected: right.mapValues { "한" + $0 }),
            Case(name: "Korean + Tab", marked: "한", commit: "한", key: .tab, keyText: "\t", mods: [],
                 expected: [0: "한", 1: "한", 9: "한", 25: "한"]),
            Case(name: "Pinyin + Space", marked: "zhong", commit: "中", key: .space, keyText: " ", mods: [],
                 expected: [0: "中", 1: "中", 9: "中", 25: "中"]),
            Case(name: "Pinyin + 1", marked: "zhong", commit: "中", key: .digit1, keyText: "1", mods: [],
                 expected: [0: "中", 1: "中", 9: "中", 25: "中"]),
            Case(name: "Kana + Enter", marked: "か", commit: "か", key: .enter, keyText: "\r", mods: [],
                 expected: [0: "か", 1: "か", 9: "か", 25: "か"]),
        ]
        for test in cases {
            for (flags, expected) in test.expected {
                let options = KoreKeyEncoderOptions(kittyFlags: KoreKittyKeyFlags(rawValue: flags))
                let encoder = KoreKeyEncoder(options: options)
                var sent = Data(), fallback = Data()
                let composer = KoreTextInputComposer {
                    switch $0 {
                    case .key(let event):
                        sent.append(encoder.encode(event))
                        fallback.append(KoreFallbackKeyEncoding.encode(event, options: options, optionAsAlt: .none))
                    case .text(let text):
                        sent.append(Data(text.utf8))
                        fallback.append(Data(text.utf8))
                    case .preedit: break
                    }
                }
                composer.beginKey()
                composer.setMarkedText(test.marked, selectedRange: NSRange(location: (test.marked as NSString).length, length: 0))
                composer.endKey(KoreKeyEvent(key: .g, text: "g"))
                XCTAssertTrue(sent.isEmpty, "\(test.name) flags \(flags): nothing while composing")
                composer.beginKey()
                composer.insertText(test.commit)
                composer.endKey(KoreKeyEvent(key: test.key, modifiers: test.mods, text: test.keyText))
                XCTAssertEqual(String(decoding: sent, as: UTF8.self), expected, "\(test.name) flags \(flags)")
                if flags == 0 {
                    XCTAssertEqual(String(decoding: fallback, as: UTF8.self), expected, "\(test.name) fallback")
                }
            }
        }
    }

    func testArrowThatEndsACompositionIsSentAfterTheText() {
        key(.g, "g") { composer.setMarkedText("한", selectedRange: NSRange(location: 1, length: 0)) }
        key(.arrowUp, "") { composer.insertText("한") }
        XCTAssertEqual(bytes, "한\u{1B}[A")
        outputs = []
        key(.g, "g") { composer.setMarkedText("한", selectedRange: NSRange(location: 1, length: 0)) }
        key(.arrowLeft, "") { composer.insertText("한") }
        XCTAssertEqual(bytes, "한", "a plain Left is not replayed (Korean leaves the caret)")
        outputs = []
        key(.g, "g") { composer.setMarkedText("한", selectedRange: NSRange(location: 1, length: 0)) }
        key(.arrowLeft, "", mods: .shift) { composer.insertText("한") }
        XCTAssertEqual(bytes, "한\u{1B}[1;2D")
        outputs = []
        // Enter commits without being sent.
        key(.g, "g") { composer.setMarkedText("한", selectedRange: NSRange(location: 1, length: 0)) }
        key(.enter, "") { composer.insertText("한") }
        XCTAssertEqual(bytes, "한")
    }

    func testKittyKeysCarryCommittedText() {
        let kitty = KoreKeyEncoder(options: KoreKeyEncoderOptions(kittyFlags: .disambiguate))
        var sent = Data()
        let composer = KoreTextInputComposer {
            if case let .key(key) = $0 { sent.append(kitty.encode(key)) }
            if case let .text(text) = $0 { sent.append(Data(text.utf8)) }
        }
        composer.beginKey()
        composer.setMarkedText("ni", selectedRange: NSRange(location: 2, length: 0))
        composer.endKey(KoreKeyEvent(key: .i, text: "i"))
        XCTAssertTrue(sent.isEmpty)
        composer.beginKey()
        composer.insertText("你")
        composer.endKey(KoreKeyEvent(key: .space, text: " "))
        XCTAssertEqual(String(decoding: sent, as: UTF8.self), "你")
    }
}

#if os(macOS)
final class KoreMacKeyInputTests: XCTestCase {
    private func event(_ type: NSEvent.EventType = .keyDown, keyCode: UInt16, characters: String,
                       ignoring: String? = nil, flags: NSEvent.ModifierFlags = [], repeating: Bool = false) -> NSEvent {
        NSEvent.keyEvent(with: type, location: .zero, modifierFlags: flags, timestamp: 0, windowNumber: 0,
                         context: nil, characters: characters, charactersIgnoringModifiers: ignoring ?? characters,
                         isARepeat: repeating, keyCode: keyCode)!
    }

    func testModifiersAndSides() {
        XCTAssertEqual(KoreMacKeyInput.modifiers([.shift, .control]), [.shift, .control])
        let rightOption = NSEvent.ModifierFlags(rawValue: NSEvent.ModifierFlags.option.rawValue | 0x40)
        XCTAssertEqual(KoreMacKeyInput.modifiers(rightOption), [.option, .rightOption])
        let leftOption = NSEvent.ModifierFlags(rawValue: NSEvent.ModifierFlags.option.rawValue | 0x20)
        XCTAssertEqual(KoreMacKeyInput.modifiers(leftOption), [.option])
        XCTAssertEqual(KoreMacKeyInput.modifiers(.capsLock), [.capsLock])
    }

    func testKeyEventsUsePhysicalKeysAndDropFunctionCharacters() {
        let up = KoreMacKeyInput.keyEvent(event(keyCode: 0x7E, characters: "\u{F700}", flags: [.shift, .numericPad, .function]))
        XCTAssertEqual(up.key, .arrowUp)
        XCTAssertEqual(up.text, "")
        XCTAssertEqual(up.modifiers, .shift)
        XCTAssertEqual(KoreKeyEncoder().encode(up), Data("\u{1B}[1;2A".utf8), "consumed Shift still reaches a function key")

        let a = KoreMacKeyInput.keyEvent(event(keyCode: 0x00, characters: "a"))
        XCTAssertEqual(a.key, .a)
        XCTAssertEqual(a.text, "a")
        XCTAssertEqual(a.action, .press)
        XCTAssertEqual(KoreMacKeyInput.keyEvent(event(keyCode: 0x00, characters: "a", repeating: true)).action, .repeat)
        XCTAssertEqual(KoreMacKeyInput.keyEvent(event(.keyUp, keyCode: 0x00, characters: "a")).action, .release)

        let ctrlC = KoreMacKeyInput.keyEvent(event(keyCode: 0x08, characters: "\u{03}", ignoring: "c", flags: .control))
        XCTAssertEqual(ctrlC.key, .c)
        XCTAssertFalse(ctrlC.text.unicodeScalars.contains { $0.value < 0x20 })
        XCTAssertFalse(ctrlC.consumedModifiers.contains(.control))
        XCTAssertEqual(KoreKeyEncoder().encode(ctrlC), Data([0x03]))

        // Ctrl+[ as AppKit delivers it: characters ESC, layout character "[".
        let ctrlBracket = KoreMacKeyInput.keyEvent(event(keyCode: 0x21, characters: "\u{1B}", ignoring: "[", flags: .control))
        XCTAssertEqual(ctrlBracket.key, .bracketLeft)
        XCTAssertEqual(KoreKeyEncoder().encode(ctrlBracket), Data([0x1B]))
        let ctrlI = KoreMacKeyInput.keyEvent(event(keyCode: 0x22, characters: "\t", ignoring: "i", flags: .control))
        XCTAssertEqual(KoreKeyEncoder().encode(ctrlI), Data([0x09]))
        let ctrlM = KoreMacKeyInput.keyEvent(event(keyCode: 0x2E, characters: "\r", ignoring: "m", flags: .control))
        XCTAssertEqual(KoreKeyEncoder().encode(ctrlM), Data([0x0D]))
    }

    func testOptionAsAltTranslationRemovesOption() {
        let optionA = event(keyCode: 0x00, characters: "å", ignoring: "a", flags: .option)
        XCTAssertTrue(KoreMacKeyInput.translationEvent(optionA, optionAsAlt: .none) === optionA)
        let translated = KoreMacKeyInput.translationEvent(optionA, optionAsAlt: .both)
        XCTAssertFalse(translated.modifierFlags.contains(.option))
        XCTAssertEqual(translated.keyCode, 0x00)
        let key = KoreMacKeyInput.keyEvent(optionA, translation: translated, text: "a")
        XCTAssertEqual(key.modifiers, .option)
        XCTAssertFalse(key.consumedModifiers.contains(.option))
        XCTAssertEqual(KoreKeyEncoder(optionAsAlt: .both).encode(key), Data("\u{1B}a".utf8))

        // Option composing: Option is consumed and the layout's text is sent.
        let composed = KoreMacKeyInput.keyEvent(optionA, translation: optionA, text: "å")
        XCTAssertTrue(composed.consumedModifiers.contains(.option))
        XCTAssertEqual(KoreKeyEncoder().encode(composed), Data("å".utf8))
    }

    func testReleasesCarryNoText() {
        // Shift-a released under kitty 1|2|4: no associated text, as Ghostty.
        let release = KoreMacKeyInput.keyEvent(event(.keyUp, keyCode: 0x00, characters: "A", ignoring: "a", flags: .shift))
        XCTAssertEqual(release.text, "")
        let encoder = KoreKeyEncoder(options: KoreKeyEncoderOptions(kittyFlags: [.disambiguate, .reportEvents, .reportAlternates]))
        XCTAssertEqual(String(decoding: encoder.encode(release), as: UTF8.self), "\u{1B}[97;2:3u")
        let press = KoreMacKeyInput.keyEvent(event(keyCode: 0x00, characters: "A", ignoring: "a", flags: .shift))
        XCTAssertEqual(press.text, "A")
    }

    func testBothOptionKeysSetTheRightSideBit() {
        // Left (0x20) and right (0x40) Option held together.
        let both = NSEvent.ModifierFlags(rawValue: NSEvent.ModifierFlags.option.rawValue | 0x20 | 0x40)
        XCTAssertEqual(KoreMacKeyInput.modifiers(both), [.option, .rightOption])
        let rightShift = NSEvent.ModifierFlags(rawValue: NSEvent.ModifierFlags.shift.rawValue | 0x02 | 0x04)
        XCTAssertEqual(KoreMacKeyInput.modifiers(rightShift), [.shift, .rightShift])
    }

    func testModifierKeyPressAndRelease() {
        func flags(_ device: UInt, _ flag: NSEvent.ModifierFlags) -> NSEvent.ModifierFlags {
            NSEvent.ModifierFlags(rawValue: flag.rawValue | device)
        }
        func changed(_ keyCode: UInt16, _ flags: NSEvent.ModifierFlags) -> KoreKeyEvent? {
            let event = NSEvent.keyEvent(with: .flagsChanged, location: .zero, modifierFlags: flags,
                                         timestamp: 0, windowNumber: 0, context: nil, characters: "",
                                         charactersIgnoringModifiers: "", isARepeat: false, keyCode: keyCode)!
            return KoreMacKeyInput.modifierKeyEvent(event)
        }
        XCTAssertEqual(changed(0x38, flags(0x02, .shift))?.action, .press)
        XCTAssertEqual(changed(0x38, flags(0x02, .shift))?.key, .shiftLeft)
        XCTAssertEqual(changed(0x38, [])?.action, .release)
        // Right Shift released while left Shift is still held.
        XCTAssertEqual(changed(0x3C, flags(0x02, .shift))?.action, .release)
        XCTAssertEqual(changed(0x3D, flags(0x40, .option))?.key, .altRight)
        XCTAssertEqual(changed(0x3D, flags(0x40, .option))?.modifiers, [.option, .rightOption])
        XCTAssertNil(changed(0x00, []), "not a modifier key")
        let report = KoreKeyEncoder(options: KoreKeyEncoderOptions(kittyFlags: [.disambiguate, .reportAll]))
        XCTAssertEqual(report.encode(KoreKeyEvent(key: .shiftLeft, modifiers: .shift)), Data("\u{1B}[57441;2u".utf8))
        XCTAssertTrue(KoreKeyEncoder().encode(KoreKeyEvent(key: .shiftLeft, modifiers: .shift)).isEmpty)
    }
}
#endif

/// iOS hardware keys: which presses the terminal encodes itself.
final class KoreHardwareKeyRoutingTests: XCTestCase {
    private func route(_ key: KorePhysicalKey, _ characters: String, ignoring: String? = nil,
                       mods: KoreKeyModifiers = [], composing: Bool = false, language: String? = "en-US",
                       optionAsAlt: KoreOptionAsAlt = .none) -> KoreHardwareKeyRouting.Route {
        KoreHardwareKeyRouting.route(key: key, modifiers: mods, characters: characters,
                                     charactersIgnoringModifiers: ignoring ?? characters, composing: composing,
                                     inputLanguage: language, optionAsAlt: optionAsAlt)
    }

    private func bytes(_ route: KoreHardwareKeyRouting.Route, _ encoder: KoreKeyEncoder = KoreKeyEncoder()) -> String? {
        guard case let .encode(event) = route else { return nil }
        return String(decoding: encoder.encode(event), as: UTF8.self)
    }

    func testSpecialKeysAreEncoded() {
        XCTAssertEqual(bytes(route(.arrowUp, "UIKeyInputUpArrow")), "\u{1B}[A")
        XCTAssertEqual(bytes(route(.arrowUp, "UIKeyInputUpArrow", mods: .shift)), "\u{1B}[1;2A")
        XCTAssertEqual(bytes(route(.escape, "UIKeyInputEscape")), "\u{1B}")
        XCTAssertEqual(bytes(route(.enter, "\r")), "\r")
        XCTAssertEqual(bytes(route(.tab, "\t")), "\t")
        XCTAssertEqual(bytes(route(.backspace, "\u{08}")), "\u{7F}")
        XCTAssertEqual(bytes(route(.f5, "UIKeyInputF5", mods: .control)), "\u{1B}[15;5~")
        // Even with a Chinese keyboard selected.
        XCTAssertEqual(bytes(route(.arrowLeft, "UIKeyInputLeftArrow", language: "zh-Hans")), "\u{1B}[D")
    }

    func testControlAndAltAreEncodedFromThePhysicalKey() {
        XCTAssertEqual(bytes(route(.c, "c", mods: .control)), "\u{03}")
        XCTAssertEqual(bytes(route(.c, "c", mods: .control, language: "ja-JP")), "\u{03}")
        XCTAssertEqual(bytes(route(.a, "å", ignoring: "a", mods: .option, optionAsAlt: .both),
                             KoreKeyEncoder(optionAsAlt: .both)), "\u{1B}a")
        // The setting applies to both sides: iOS cannot tell them apart,
        // so effective() turns left and right into both there.
        XCTAssertEqual(bytes(route(.a, "å", ignoring: "a", mods: .option, optionAsAlt: .left),
                             KoreKeyEncoder(optionAsAlt: .both)), "\u{1B}a")
        XCTAssertEqual(KoreOptionAsAlt.right.forSidelessModifiers, .both)
        XCTAssertEqual(KoreOptionAsAlt.left.forSidelessModifiers, .both)
        XCTAssertEqual(KoreOptionAsAlt.none.forSidelessModifiers, KoreOptionAsAlt.none)
        // With the raw .right the encoder never sees a right Option (no side
        // bit on iOS), so it would compose: the reason for the mapping.
        XCTAssertEqual(bytes(route(.a, "å", ignoring: "a", mods: .option, optionAsAlt: .right),
                             KoreKeyEncoder(optionAsAlt: .right)), "a")
        XCTAssertEqual(bytes(route(.a, "å", ignoring: "a", mods: .option, optionAsAlt: .right),
                             KoreKeyEncoder(optionAsAlt: KoreOptionAsAlt.right.forSidelessModifiers)), "\u{1B}a")
        // Option-Shift-A: Shift reaches the encoder (ESC A, not ESC a).
        let optionShiftA = route(.a, "Å", ignoring: "a", mods: [.option, .shift], optionAsAlt: .both)
        XCTAssertEqual(bytes(optionShiftA, KoreKeyEncoder(optionAsAlt: .both)), "\u{1B}A")
        if case let .encode(event) = optionShiftA { XCTAssertEqual(event.consumedModifiers, []) }
    }

    func testPlainTypingIsEncodedUnlessAnInputMethodOrDeadKeyNeedsIt() {
        XCTAssertEqual(bytes(route(.a, "a")), "a")
        XCTAssertEqual(bytes(route(.a, "A", ignoring: "a", mods: .shift)), "A")
        XCTAssertEqual(bytes(route(.a, "å", ignoring: "a", mods: .option)), "å", "Option composes when it is not Alt")
        let reportAll = KoreKeyEncoder(options: KoreKeyEncoderOptions(kittyFlags: [.disambiguate, .reportAll]))
        XCTAssertEqual(bytes(route(.a, "a"), reportAll), "\u{1B}[97u")
        XCTAssertEqual(route(.n, "n", language: "zh-Hans"), .textSystem)
        XCTAssertEqual(route(.k, "k", language: "ko-KR"), .textSystem)
        XCTAssertEqual(route(.e, "", ignoring: "e", mods: .option), .textSystem, "dead key")
        XCTAssertEqual(route(.a, "a", composing: true), .textSystem)
        XCTAssertEqual(route(.arrowUp, "UIKeyInputUpArrow", composing: true), .textSystem)
        XCTAssertEqual(route(.v, "v", mods: .command), .textSystem)
    }

    func testComposingLanguages() {
        XCTAssertTrue(KoreHardwareKeyRouting.isComposingLanguage("zh-Hans"))
        XCTAssertTrue(KoreHardwareKeyRouting.isComposingLanguage("ja-JP"))
        XCTAssertFalse(KoreHardwareKeyRouting.isComposingLanguage("en-US"))
        XCTAssertFalse(KoreHardwareKeyRouting.isComposingLanguage(nil))
        XCTAssertFalse(KoreHardwareKeyRouting.isComposingLanguage("zu"))
    }
}

final class KoreTextInputGeometryAndPasteTests: XCTestCase {
    func testCaretCellFollowsThePreeditLayout() {
        let cursor = KoreGridPoint(row: 3, col: 6)
        // Room to spare: the caret moves by cell widths.
        XCTAssertEqual(KoreTextInputComposer.caretCell(markedText: "中a", utf16Offset: 0, cursor: cursor, cols: 20).col, 6)
        XCTAssertEqual(KoreTextInputComposer.caretCell(markedText: "中a", utf16Offset: 1, cursor: cursor, cols: 20).col, 8)
        XCTAssertEqual(KoreTextInputComposer.caretCell(markedText: "中a", utf16Offset: 2, cursor: cursor, cols: 20).col, 9)
        // At the right edge the preedit shifts left; the caret goes with it
        // (cursor.col + cells would put it past the edge).
        let edge = KoreGridPoint(row: 0, col: 7)
        let start = KoreTextInputComposer.caretCell(markedText: "中文", utf16Offset: 0, cursor: edge, cols: 8)
        XCTAssertEqual(start.col, 4)
        XCTAssertEqual(KoreTextInputComposer.caretCell(markedText: "中文", utf16Offset: 1, cursor: edge, cols: 8).col, 6)
        XCTAssertEqual(KoreTextInputComposer.caretCell(markedText: "中文", utf16Offset: 2, cursor: edge, cols: 8).col, 7)
        XCTAssertEqual(KoreTextInputComposer.caretCell(markedText: "", utf16Offset: 0, cursor: edge, cols: 8), edge)
    }

    func testAbandonedKeySendsNothing() {
        var outputs: [KoreTextInputComposer.Output] = []
        let composer = KoreTextInputComposer { outputs.append($0) }
        composer.beginKey()
        composer.insertText("x")
        composer.abandonKey()
        XCTAssertTrue(outputs.isEmpty)
        XCTAssertFalse(composer.isHandlingKey)
    }

    func testUnsafePasteNeedsConfirmation() {
        XCTAssertFalse(KoreTerminalPaste.needsConfirmation("ls -la", bracketed: false))
        XCTAssertTrue(KoreTerminalPaste.needsConfirmation("rm -rf /tmp/x\n", bracketed: false))
        XCTAssertTrue(KoreTerminalPaste.needsConfirmation("a\r\nb", bracketed: false))
        XCTAssertFalse(KoreTerminalPaste.needsConfirmation("a\nb\n", bracketed: true), "bracketed: lines do not run")
        XCTAssertTrue(KoreTerminalPaste.needsConfirmation("x\u{1B}[201~y", bracketed: true))
        XCTAssertTrue(KoreTerminalPaste.needsConfirmation("x\u{03}y", bracketed: true))
        XCTAssertTrue(KoreTerminalPaste.needsConfirmation("x\u{1B}]52;c;Zm9v\u{07}", bracketed: true))
        XCTAssertFalse(KoreTerminalPaste.needsConfirmation("tab\there", bracketed: false))
    }
}
