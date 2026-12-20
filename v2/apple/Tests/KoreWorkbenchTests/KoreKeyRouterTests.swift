import XCTest
@testable import KoreWorkbench

final class KoreKeyRouterTests: XCTestCase {
    func chord(_ s: String) -> KoreKeyChord { KoreKeyChord(s)! }
    func press(_ s: String, repeat isRepeat: Bool = false) -> KoreKeyPress { KoreKeyPress(chord(s), isRepeat: isRepeat) }

    func performed(_ route: KoreKeyRoute) -> String? {
        guard case let .perform(p) = route else { return nil }
        return p.invocation.description
    }

    func pendingHints(_ route: KoreKeyRoute) -> [String]? {
        guard case let .pending(p) = route else { return nil }
        return p.hints.map { "\($0.key) \($0.continues ? "…" : $0.binding.action)" }
    }

    func router(config: [KoreBinding] = [], modes: [KoreModeDeclaration] = [],
                overrides: [KoreKeymapLayer] = [],
                isAvailable: @escaping @Sendable (KoreActionInvocation) -> Bool = { _ in true }) throws -> KoreKeyRouter {
        let keymap = try KoreKeymap(
            config: [KoreKeymapLayer(name: "init.lua", bindings: config, modes: modes)],
            overrides: overrides)
        return KoreKeyRouter(keymap: keymap, isAvailable: isAvailable)
    }

    func testDefaultsRunAndUnboundKeysGoToTheTerminal() throws {
        var r = try router()
        XCTAssertEqual(performed(r.route(press("cmd+d"))), "pane.split.right")
        XCTAssertEqual(performed(r.route(press("cmd+[Digit3]"))), "client.tab.goto{\"index\":3}")
        XCTAssertEqual(performed(r.route(press("cmd+backspace"))), "pane.send_key{\"key\":\"ctrl+u\"}")
        XCTAssertEqual(r.route(press("ctrl+c")), .forward)
        XCTAssertEqual(r.route(press("a")), .forward)
        XCTAssertEqual(r.route(press("cmd+3")), .forward, "cmd+[Digit3] names a physical key, not the 3 a layout types")
    }

    /// A real key press carries both spellings: the layout's `cmd+1` and
    /// the position `cmd+[Digit1]`. Either kind of binding matches it.
    func testAPressMatchesLayoutAndPhysicalBindings() throws {
        var r = try router()
        let digit = KoreKeyPress(chord("cmd+1"), physical: chord("cmd+[Digit1]"))
        XCTAssertEqual(performed(r.route(digit)), "client.tab.goto{\"index\":1}")
        let d = KoreKeyPress(chord("cmd+d"), physical: chord("cmd+[KeyD]"))
        XCTAssertEqual(performed(r.route(d)), "pane.split.right")
        let plain = KoreKeyPress(chord("ctrl+c"), physical: chord("ctrl+[KeyC]"))
        XCTAssertEqual(r.route(plain), .forward)
    }

    /// When both spellings are bound, the binding from the higher layer
    /// wins, whichever spelling it uses.
    func testTheHigherBindingWinsAcrossSpellings() throws {
        var layout = try router(config: [KoreBinding(config: "cmd+1", action: "pane.zoom", source: "init.lua:1")])
        let press = KoreKeyPress(chord("cmd+1"), physical: chord("cmd+[Digit1]"))
        XCTAssertEqual(performed(layout.route(press)), "pane.zoom", "init.lua sits above the defaults' cmd+[Digit1]")

        var physical = try router(config: [KoreBinding(config: "cmd+[KeyD]", action: "pane.zoom", source: "init.lua:1")])
        let d = KoreKeyPress(chord("cmd+d"), physical: chord("cmd+[KeyD]"))
        XCTAssertEqual(performed(physical.route(d)), "pane.zoom", "init.lua's cmd+[KeyD] sits above the defaults' cmd+d")
    }

    /// A sequence continues with either spelling of the next key.
    func testASequenceContinuesWithAPhysicalKey() throws {
        var r = try router(config: [KoreBinding(config: "ctrl+a>[KeyC]", action: "client.tab.new", source: "init.lua:1")])
        XCTAssertNotNil(pendingHints(r.route(KoreKeyPress(chord("ctrl+a"), physical: chord("ctrl+[KeyA]")))))
        XCTAssertEqual(performed(r.route(KoreKeyPress(chord("c"), physical: chord("[KeyC]")))), "client.tab.new")
    }

    func testFirstAvailableBindingRuns() throws {
        var r = try router(isAvailable: { $0.action != "pane.close" && $0.action != "client.find.previous" })
        XCTAssertEqual(performed(r.route(press("cmd+w"))), "client.close")
        XCTAssertEqual(performed(r.route(press("cmd+shift+g"))), "pane.go_to_directory")
        var all = try router()
        XCTAssertEqual(performed(all.route(press("cmd+w"))), "pane.close")
        XCTAssertEqual(performed(all.route(press("cmd+shift+g"))), "client.find.previous")
        var none = try router(isAvailable: { _ in false })
        XCTAssertEqual(none.route(press("cmd+w")), .forward)
    }

    func testUnknownActionsCantRun() throws {
        var r = try router(config: [KoreBinding(config: "ctrl+t", action: "no.such.action", source: "init.lua:1"),
                                    KoreBinding(config: "ctrl+y", action: "pane.zoom", source: "init.lua:2"),
                                    KoreBinding(config: "ctrl+y", action: "no.such.action", source: "init.lua:3")])
        XCTAssertEqual(r.route(press("ctrl+t")), .forward)
        XCTAssertEqual(performed(r.route(press("ctrl+y"))), "pane.zoom")
    }

    func testSequencesWaitAndShowHints() throws {
        var r = try router(config: [
            KoreBinding(config: "ctrl+a>c", action: "client.tab.new", source: "init.lua:1"),
            KoreBinding(config: "ctrl+a>shift+5", action: "pane.split.right", source: "init.lua:2"),
            KoreBinding(config: "ctrl+a>w>w", action: "pane.close", source: "init.lua:3"),
        ])
        let first = r.route(press("ctrl+a"))
        XCTAssertEqual(pendingHints(first), ["w …", "shift+5 pane.split.right", "c client.tab.new"])
        XCTAssertEqual(r.pending?.prefix, [chord("ctrl+a")])
        XCTAssertEqual(performed(r.route(press("shift+5"))), "pane.split.right")
        XCTAssertNil(r.pending)

        XCTAssertNotNil(pendingHints(r.route(press("ctrl+a"))))
        XCTAssertEqual(pendingHints(r.route(press("w"))), ["w pane.close"])
        let done = r.route(press("w"))
        guard case let .perform(p) = done else { return XCTFail("\(done)") }
        XCTAssertEqual(p.keys, [chord("ctrl+a"), chord("w"), chord("w")])
    }

    func testUnboundContinuationDropsThePrefixAndRoutesTheKey() throws {
        var r = try router(config: [KoreBinding(config: "ctrl+a>c", action: "client.tab.new", source: "init.lua:1")])
        _ = r.route(press("ctrl+a"))
        XCTAssertEqual(r.route(press("x")), .forward)
        XCTAssertNil(r.pending)
        _ = r.route(press("ctrl+a"))
        XCTAssertEqual(performed(r.route(press("cmd+d"))), "pane.split.right")
        _ = r.route(press("ctrl+a"))
        XCTAssertEqual(r.route(press("esc")), .swallowed(.cancelledSequence))
        XCTAssertNil(r.pending)
    }

    func testTheHigherOfAKeyAndASequenceWins() throws {
        // A sequence above a key: the key waits.
        var seq = try router(config: [
            KoreBinding(config: "ctrl+b", action: "pane.zoom", source: "init.lua:1"),
            KoreBinding(config: "ctrl+b>c", action: "client.tab.new", source: "init.lua:2"),
        ])
        XCTAssertNotNil(pendingHints(seq.route(press("ctrl+b"))))
        // A key above a sequence: the key runs.
        var key = try router(config: [
            KoreBinding(config: "ctrl+b>c", action: "client.tab.new", source: "init.lua:1"),
            KoreBinding(config: "ctrl+b", action: "pane.zoom", source: "init.lua:2"),
        ])
        XCTAssertEqual(performed(key.route(press("ctrl+b"))), "pane.zoom")
        // If the sequence on top can't run, the key below it does.
        var fallback = try router(config: [
            KoreBinding(config: "ctrl+b", action: "pane.zoom", source: "init.lua:1"),
            KoreBinding(config: "ctrl+b>c", action: "client.tab.new", source: "init.lua:2"),
        ], isAvailable: { $0.action != "client.tab.new" })
        XCTAssertEqual(performed(fallback.route(press("ctrl+b"))), "pane.zoom")
        // The same rule after the second key.
        var deep = try router(config: [
            KoreBinding(config: "ctrl+b>c", action: "client.tab.new", source: "init.lua:1"),
            KoreBinding(config: "ctrl+b>c>d", action: "pane.zoom", source: "init.lua:2"),
        ])
        _ = deep.route(press("ctrl+b"))
        XCTAssertEqual(pendingHints(deep.route(press("c"))), ["d pane.zoom"])
    }

    func testSequenceTimeoutIsDrivenByTheCaller() throws {
        var r = try router(config: [KoreBinding(config: "ctrl+a>c", action: "client.tab.new", source: "init.lua:1")])
        r.sequenceTimeout = 1.0
        _ = r.route(press("ctrl+a"), now: 10)
        XCTAssertEqual(r.pendingDeadline, 11)
        XCTAssertFalse(r.expirePending(now: 10.5))
        XCTAssertEqual(performed(r.route(press("c"), now: 10.9)), "client.tab.new")

        _ = r.route(press("ctrl+a"), now: 20)
        XCTAssertTrue(r.expirePending(now: 21))
        XCTAssertNil(r.pending)
        XCTAssertNil(r.pendingDeadline)

        _ = r.route(press("ctrl+a"), now: 30)
        XCTAssertEqual(r.route(press("c"), now: 32), .forward, "a key after the deadline starts over")
    }

    func testRepeats() throws {
        var r = try router(config: [KoreBinding(config: "ctrl+a>c", action: "client.tab.new", source: "init.lua:1")])
        XCTAssertEqual(performed(r.route(press("cmd+alt+left", repeat: true))), "pane.focus.left", "pane.focus.left repeats")
        XCTAssertEqual(r.route(press("cmd+d", repeat: true)), .swallowed(.repeatIgnored), "pane.split.right doesn't")
        XCTAssertEqual(r.route(press("x", repeat: true)), .forward)
        _ = r.route(press("ctrl+a"))
        XCTAssertEqual(r.route(press("ctrl+a", repeat: true)), .swallowed(.repeatIgnored))
        XCTAssertNotNil(r.pending, "holding the prefix keeps the sequence waiting")
        XCTAssertEqual(performed(r.route(press("c"))), "client.tab.new")
    }

    func testModes() throws {
        var r = try router(config: [
            KoreBinding(config: "cmd+r", action: "client.mode.enter", args: ["name": "resize"], source: "init.lua:2"),
            KoreBinding(config: "resize/left", action: "pane.resize", args: ["direction": "left"], source: "init.lua:3"),
            KoreBinding(config: "resize/q", action: "client.mode.exit", source: "init.lua:4"),
        ])
        XCTAssertEqual(r.route(press("left")), .forward)
        XCTAssertNotNil(performed(r.route(press("cmd+r"))))
        XCTAssertEqual(r.activeMode, "resize")
        XCTAssertEqual(performed(r.route(press("left"))), "pane.resize{\"direction\":\"left\"}")
        XCTAssertEqual(performed(r.route(press("left", repeat: true))), "pane.resize{\"direction\":\"left\"}")
        // Not exclusive: other keys do what they do outside the mode.
        XCTAssertEqual(performed(r.route(press("cmd+d"))), "pane.split.right")
        XCTAssertEqual(r.route(press("x")), .forward)
        XCTAssertEqual(performed(r.route(press("q"))), "client.mode.exit")
        XCTAssertNil(r.activeMode)
        XCTAssertEqual(r.route(press("q")), .forward)
    }

    func testExclusiveModeSwallowsAndEscapeLeaves() throws {
        var r = try router(config: [
            KoreBinding(config: "resize/left", action: "pane.resize", args: ["direction": "left"], source: "init.lua:3"),
        ], modes: [KoreModeDeclaration(name: "resize", exclusive: true, source: "init.lua:1")])
        r.enterMode("resize")
        XCTAssertEqual(r.route(press("cmd+d")), .swallowed(.exclusiveMode("resize")))
        XCTAssertEqual(r.route(press("x")), .swallowed(.exclusiveMode("resize")))
        XCTAssertNotNil(performed(r.route(press("left"))))
        XCTAssertEqual(r.route(press("esc")), .swallowed(.leftMode("resize")))
        XCTAssertNil(r.activeMode)
        XCTAssertEqual(performed(r.route(press("cmd+d"))), "pane.split.right")
    }

    func testAModeCanBindEscape() throws {
        var r = try router(config: [
            KoreBinding(config: "copy/escape", action: "pane.copy_mode.exit", source: "init.lua:1"),
        ])
        r.enterMode("copy")
        XCTAssertEqual(performed(r.route(press("esc"))), "pane.copy_mode.exit")
        XCTAssertEqual(r.activeMode, "copy")
    }

    func testOnceLeavesAfterOneOfItsOwnKeys() throws {
        var r = try router(config: [
            KoreBinding(config: "ctrl+w", action: "client.mode.enter", args: ["name": "win", "once": true], source: "init.lua:1"),
            KoreBinding(config: "win/h", action: "pane.focus.left", source: "init.lua:2"),
            KoreBinding(config: "win/g>g", action: "pane.focus_next", source: "init.lua:3"),
        ])
        _ = r.route(press("ctrl+w"))
        XCTAssertEqual(r.activeModes, [KoreKeyRouter.ActiveMode(name: "win", once: true)])
        XCTAssertEqual(r.route(press("x")), .forward, "a key outside the mode doesn't end it")
        XCTAssertEqual(r.activeMode, "win")
        XCTAssertEqual(performed(r.route(press("h"))), "pane.focus.left")
        XCTAssertNil(r.activeMode)

        _ = r.route(press("ctrl+w"))
        XCTAssertNotNil(pendingHints(r.route(press("g"))))
        XCTAssertEqual(r.activeMode, "win")
        XCTAssertEqual(performed(r.route(press("g"))), "pane.focus_next")
        XCTAssertNil(r.activeMode)
    }

    func testBlockedKeysSkipTheBindingsOutsideTheMode() throws {
        var r = try router(config: [KoreBinding(config: "nav/x", action: "pane.zoom", source: "init.lua:1")], overrides: [
            KoreKeymapLayer(name: "settings", removals: [KoreKeyRemoval(keys: ["cmd+d"], mode: "nav")]),
        ])
        r.enterMode("nav")
        XCTAssertEqual(r.route(press("cmd+d")), .forward, "blocked in nav: the key goes to the terminal")
        XCTAssertEqual(performed(r.route(press("cmd+t"))), "client.tab.new")
        r.exitAllModes()
        XCTAssertEqual(performed(r.route(press("cmd+d"))), "pane.split.right")
    }

    func testModeStack() throws {
        var r = try router(config: [
            KoreBinding(config: "a/x", action: "pane.zoom", source: "init.lua:1"),
            KoreBinding(config: "b/x", action: "pane.float", source: "init.lua:2"),
        ])
        r.enterMode("a")
        r.enterMode("b")
        XCTAssertEqual(performed(r.route(press("x"))), "pane.float")
        r.exitMode()
        XCTAssertEqual(performed(r.route(press("x"))), "pane.zoom")
        r.enterMode("b")
        r.perform(KoreActionInvocation(action: KoreKeyRouter.exitAllModesAction))
        XCTAssertEqual(r.activeModes, [])
        XCTAssertEqual(r.route(press("x")), .forward)
    }

    func testForwardBindingsAreAlwaysAvailable() throws {
        var r = try router(config: [
            KoreBinding(config: "cmd+d", action: KoreKeyRouter.forwardAction, source: "init.lua:1"),
            KoreBinding(config: "ctrl+b>x", action: KoreKeyRouter.forwardAction, source: "init.lua:2"),
            KoreBinding(config: "ctrl+b>c", action: "client.tab.new", source: "init.lua:3"),
        ], isAvailable: { _ in false })
        guard case let .perform(p) = r.route(press("cmd+d")) else { return XCTFail() }
        XCTAssertEqual(p.binding.action, "client.key.forward")
        XCTAssertEqual(p.keys, [chord("cmd+d")])
        XCTAssertEqual(pendingHints(r.route(press("ctrl+b"))), ["x client.key.forward"])
        guard case let .perform(q) = r.route(press("x")) else { return XCTFail() }
        XCTAssertEqual(q.keys, [chord("ctrl+b"), chord("x")])
        XCTAssertEqual(r.keymap.effectiveKeys(for: "pane.split.right").map(\.description), ["shift+cmd+right"],
                       "cmd+d is taken by the forward binding above it")
    }

    func testReplacingTheKeymap() throws {
        var r = try router(config: [KoreBinding(config: "nav/x", action: "pane.zoom", source: "init.lua:1"),
                                    KoreBinding(config: "ctrl+a>c", action: "client.tab.new", source: "init.lua:2")])
        r.enterMode("nav")
        _ = r.route(press("ctrl+a"))
        r.replaceKeymap(try KoreKeymap())
        XCTAssertNil(r.pending)
        XCTAssertNil(r.activeMode)
    }

    func testActionRepeatPolicyMatchesRouterForDefaultBindings() throws {
        var r = try router()

        // State-changing actions must never repeat (both router and UIKeyCommand repeatBehavior).
        let nonRepeating = [
            "pane.split", "pane.split.right", "pane.split.down", "pane.split.auto",
            "pane.close", "client.tab.new", "client.tab.close", "session.new",
            "pane.zoom", "session.undo_close", "client.sidebar.toggle",
        ]
        for action in nonRepeating {
            XCTAssertFalse(r.repeats(action), "\(action) must not repeat")
        }

        // Held Cmd+D splits once and ignores repeats.
        XCTAssertEqual(performed(r.route(press("cmd+d", repeat: false))), "pane.split.right")
        XCTAssertEqual(r.route(press("cmd+d", repeat: true)), .swallowed(.repeatIgnored))

        // Navigation, scrolling, font sizing, and send_key actions do repeat.
        let repeating = [
            "pane.focus_next", "pane.focus_previous", "pane.send_key",
            "client.font.increase", "client.font.decrease",
            "client.scroll.page_up", "client.scroll.page_down",
            "client.tab.next", "client.tab.previous",
        ]
        for action in repeating {
            XCTAssertTrue(r.repeats(action), "\(action) should repeat")
        }

        // Every single-chord default binding's router repeat decision matches `r.repeats(action)`.
        for binding in r.keymap.bindings(mode: nil, startingWith: []) where !binding.keys.isSequence {
            guard let chord = binding.keys.keys.first?.chord else { continue }
            var probe = try router()
            let initial = probe.route(KoreKeyPress(chord, isRepeat: false))
            guard case let .perform(firstPerform) = initial else { continue }
            let expectedRepeats = probe.repeats(firstPerform.binding.action)
            let repeated = probe.route(KoreKeyPress(chord, isRepeat: true))
            if expectedRepeats {
                XCTAssertEqual(performed(repeated), firstPerform.invocation.description,
                               "expected \(chord) (\(firstPerform.binding.action)) to repeat")
            } else {
                XCTAssertEqual(repeated, .swallowed(.repeatIgnored),
                               "expected \(chord) (\(firstPerform.binding.action)) to ignore repeat")
            }
        }
    }
}
