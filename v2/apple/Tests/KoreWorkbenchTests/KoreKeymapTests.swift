import XCTest
@testable import KoreWorkbench

/// Each test reproduces a request sent to `rex keymap --request` (Rex 1.0.1)
/// and checks the bindings, diagnostics, and modes it printed.
final class KoreKeymapTests: XCTestCase {
    func actions(_ names: String...) -> KoreActionCatalog {
        KoreActionCatalog(names.map { KoreActionInfo(name: $0, kind: .client, title: $0) })
    }

    func b(_ keys: [String], _ action: String, _ args: KoreJSONValue? = nil, mode: String? = nil) -> KoreBinding {
        KoreBinding(keys: keys, action: action, args: args, mode: mode)
    }

    func r(_ keys: [String], _ action: String? = nil, mode: String? = nil) -> KoreKeyRemoval {
        KoreKeyRemoval(keys: keys, action: action, mode: mode)
    }

    func lines(_ k: KoreKeymap) -> [String] { k.bindings.map { rexLine($0, withSource: true) } }

    func diags(_ k: KoreKeymap) -> [String] {
        k.diagnostics.map { d in
            [d.source ?? "-", d.key ?? "-", d.mode ?? "-", d.action ?? "-", d.message].joined(separator: " | ")
        }
    }

    func resolve(defaults: [KoreKeymapLayer] = [], config: [KoreKeymapLayer] = [],
                 overrides: [KoreKeymapLayer] = [], actions: KoreActionCatalog? = nil,
                 serverActions: [KoreActionInfo] = [],
                 options: KoreKeymap.Options = .rexServer) throws -> KoreKeymap {
        try KoreKeymap(defaults: defaults, config: config, overrides: overrides,
                       actions: actions ?? self.actions("a.one", "a.two", "a.three", "client.mode.enter",
                                                        "client.mode.exit", "pane.split", "pane.split.right"),
                       serverActions: serverActions, options: options)
    }

    // MARK: Layering

    func testLayersStackBottomToTopAndListTopFirst() throws {
        let k = try resolve(
            defaults: [
                KoreKeymapLayer(name: "default", bindings: [b(["cmd+1"], "a.one"), b(["cmd+2"], "a.two"), b(["cmd+1"], "a.two")]),
                KoreKeymapLayer(name: "d2", bindings: [b(["cmd+2"], "a.three"), b(["cmd+3"], "a.one")]),
            ],
            overrides: [
                KoreKeymapLayer(name: "o1", bindings: [b(["cmd+3"], "a.two"), b(["cmd+1"], "a.three"), b(["cmd+4"], "a.one")]),
                KoreKeymapLayer(name: "o2", bindings: [b(["cmd+2"], "a.one")]),
            ])
        XCTAssertEqual(lines(k), [
            "cmd+2 a.one (o2)", "cmd+4 a.one (o1)", "cmd+1 a.three (o1)", "cmd+3 a.two (o1)",
            "cmd+3 a.one (d2)", "cmd+2 a.three (d2)", "cmd+1 a.two (default)", "cmd+2 a.two (default)",
            "cmd+1 a.one (default)",
        ])
        XCTAssertEqual(k.stack(firstKey: KoreKeySpelling("cmd+1")).map(\.source), ["o1", "default", "default"])
        XCTAssertEqual(k.diagnostics, [])
    }

    func testConfigAndScriptLayersSitBetweenDefaultsAndOverrides() throws {
        let k = try KoreKeymap(
            defaults: [KoreKeymapLayer(name: "default", bindings: [b(["cmd+d"], "a.one")])],
            config: [KoreKeymapLayer(name: "init.lua", bindings: [
                KoreBinding(config: "cmd+d", action: "a.two", source: "init.lua:14")])],
            scripts: [KoreKeymapLayer(name: "script", bindings: [
                KoreBinding(config: "cmd+d", action: "a.three", source: "kore.lua:2")])],
            overrides: [KoreKeymapLayer(name: "settings", bindings: [b(["cmd+e"], "a.one")])],
            actions: actions("a.one", "a.two", "a.three"), options: .rexServer)
        XCTAssertEqual(lines(k), ["cmd+e a.one (settings)", "cmd+d a.three (kore.lua:2)",
                                  "cmd+d a.two (init.lua:14)", "cmd+d a.one (default)"])
    }

    func testTheRequestExampleFromTheSchema() throws {
        // client.keymap.txt's request example, without a configuration file.
        let k = try resolve(
            defaults: [KoreKeymapLayer(name: "default", bindings: [b(["cmd+d"], "pane.split", ["direction": "right"])])],
            overrides: [KoreKeymapLayer(name: "settings", bindings: [b(["cmd+e"], "pane.split")],
                                        removals: [r(["cmd+d"], "pane.split")])])
        XCTAssertEqual(lines(k), ["cmd+e pane.split (settings)"])
        XCTAssertEqual(k.diagnostics, [])
    }

    // MARK: Duplicates

    func testDuplicatesInOneLayer() throws {
        let k = try resolve(overrides: [KoreKeymapLayer(name: "o", bindings: [
            b(["cmd+d"], "pane.split", ["direction": "right"]),
            b(["cmd+d"], "pane.split", ["direction": "left"]),
            b(["cmd+d"], "pane.split", ["direction": "right"]),
            b(["cmd+d"], "pane.split.right"),
            b(["cmd+d"], "pane.split"),
            b(["cmd+d"], "pane.split", [:]),
        ])])
        XCTAssertEqual(lines(k), [
            "cmd+d pane.split {} (o)", "cmd+d pane.split (o)", "cmd+d pane.split.right (o)",
            "cmd+d pane.split {\"direction\":\"left\"} (o)", "cmd+d pane.split {\"direction\":\"right\"} (o)",
        ])
        XCTAssertEqual(diags(k), [
            "o | cmd+d | - | pane.split | \"cmd+d\" is already bound to \"pane.split\" at o, so the duplicate at o is ignored",
        ])
    }

    func testDuplicatesAcrossLayersAreKept() throws {
        let k = try resolve(
            defaults: [KoreKeymapLayer(name: "default", bindings: [b(["cmd+1"], "a.one")]),
                       KoreKeymapLayer(name: "d2", bindings: [b(["cmd+1"], "a.one")])],
            overrides: [
                KoreKeymapLayer(name: "o1", bindings: [b(["cmd+2"], "a.one")]),
                KoreKeymapLayer(name: "o2", bindings: [
                    b(["cmd+2"], "a.one"),
                    b(["cmd+4"], "a.one", ["a": 1]), b(["cmd+4"], "a.one", ["a": 1.0]),
                    b(["CMD+5"], "a.one"), b(["cmd+5"], "a.one"),
                    b(["x"], "a.one", mode: "m"), b(["x"], "a.one"),
                ]),
            ])
        XCTAssertEqual(lines(k), [
            "x a.one (o2)", "x a.one mode=m (o2)", "cmd+5 a.one (o2)",
            "cmd+4 a.one {\"a\":1} (o2)", "cmd+4 a.one {\"a\":1} (o2)",
            "cmd+2 a.one (o2)", "cmd+2 a.one (o1)", "cmd+1 a.one (d2)", "cmd+1 a.one (default)",
        ])
        XCTAssertEqual(diags(k), [
            "o2 | cmd+5 | - | a.one | \"cmd+5\" is already bound to \"a.one\" at o2, so the duplicate at o2 is ignored",
        ])
    }

    func testDuplicatesInDefaultsAreDroppedQuietly() throws {
        let k = try resolve(defaults: [KoreKeymapLayer(name: "default", bindings: [
            b(["cmd+d"], "pane.split.right"), b(["cmd+d"], "pane.split.right")])])
        XCTAssertEqual(lines(k), ["cmd+d pane.split.right (default)"])
        XCTAssertEqual(k.diagnostics, [])
    }

    func testDuplicateWithEmptyKeysHasNoKeyField() throws {
        let k = try resolve(overrides: [KoreKeymapLayer(name: "o", bindings: [b([], "a.one"), b([], "a.one")])])
        XCTAssertEqual(diags(k), ["o | - | - | a.one | \"\" is already bound to \"a.one\" at o, so the duplicate at o is ignored"])
    }

    // MARK: Removals

    let removalDefaults = [KoreKeymapLayer(name: "default", bindings: [
        KoreBinding(keys: ["cmd+d"], action: "a.one"), KoreBinding(keys: ["cmd+d"], action: "a.two"),
        KoreBinding(keys: ["ctrl+b"], action: "a.one"), KoreBinding(keys: ["ctrl+b", "c"], action: "a.two"),
        KoreBinding(keys: ["ctrl+b", "x"], action: "a.three"), KoreBinding(keys: ["cmd+e"], action: "a.one"),
        KoreBinding(keys: ["cmd+e"], action: "a.one", args: ["x": 1]),
    ])]

    func testRemovalsMatchKeysInFull() throws {
        let k = try resolve(defaults: removalDefaults, overrides: [KoreKeymapLayer(name: "o", removals: [
            r(["cmd+d"], "a.one"), r(["ctrl+b"]), r(["ctrl+b", "x"]), r(["cmd+e"], "a.one"),
            r(["cmd+z"]), r(["cmd+zz"]), r(["CMD+D"], "a.two"), r(["cmd+d"], "a.nope"),
        ])])
        XCTAssertEqual(lines(k), ["ctrl+b c a.two (default)"])
        XCTAssertEqual(diags(k), [
            "o | cmd+z | - | - | nothing is bound to \"cmd+z\"",
            "o | cmd+d | - | a.nope | \"a.nope\" is not bound to \"cmd+d\"",
        ])
    }

    func testRemovalsNeverTouchTheirOwnLayer() throws {
        let k = try resolve(defaults: removalDefaults, overrides: [KoreKeymapLayer(
            name: "o", bindings: [b(["cmd+d"], "a.three")], removals: [r(["cmd+d"])])])
        XCTAssertEqual(lines(k), [
            "cmd+d a.three (o)", "cmd+e a.one {\"x\":1} (default)", "cmd+e a.one (default)",
            "ctrl+b x a.three (default)", "ctrl+b c a.two (default)", "ctrl+b a.one (default)",
        ])
        XCTAssertEqual(k.diagnostics, [])
    }

    func testRemovalsReachEveryLayerBeneath() throws {
        let k = try resolve(defaults: removalDefaults, overrides: [
            KoreKeymapLayer(name: "o1", bindings: [b(["cmd+d"], "a.three")]),
            KoreKeymapLayer(name: "o2", removals: [r(["cmd+d"]), r(["shift+cmd+k"])]),
        ])
        XCTAssertFalse(lines(k).contains { $0.hasPrefix("cmd+d ") })
        XCTAssertEqual(diags(k), ["o2 | shift+cmd+k | - | - | nothing is bound to \"shift+cmd+k\""])
    }

    func testRemovalsInDefaultsAreQuiet() throws {
        let k = try resolve(defaults: removalDefaults + [KoreKeymapLayer(name: "d2", removals: [r(["cmd+d"]), r(["cmd+q"])])])
        XCTAssertFalse(lines(k).contains { $0.hasPrefix("cmd+d ") })
        XCTAssertEqual(k.diagnostics, [])
    }

    func testRemovalSpellingRules() throws {
        let k = try resolve(
            defaults: [KoreKeymapLayer(name: "default", bindings: [b(["cmd+%"], "a.one"), b(["shift+cmd+k"], "a.one")])],
            overrides: [KoreKeymapLayer(name: "o", removals: [r(["cmd+%"]), r(["cmd+shift+k"]), r(["cmd+5"]), r(["[KeyK]"])])])
        XCTAssertEqual(lines(k), [], "an unreadable key is removed by the same spelling; readable keys by meaning")
        XCTAssertEqual(diags(k), [
            "o | cmd+5 | - | - | nothing is bound to \"cmd+5\"",
            "o | [KeyK] | - | - | nothing is bound to \"[KeyK]\"",
        ])
    }

    func testRemovingASequenceKeepsTheRest() throws {
        let k = try resolve(
            defaults: [KoreKeymapLayer(name: "default", bindings: [b(["ctrl+b", "c"], "a.one"), b(["ctrl+b", "c"], "a.two")])],
            overrides: [KoreKeymapLayer(name: "o", removals: [r(["ctrl+b", "c"], "a.one"), r(["ctrl+b", "q"])])])
        XCTAssertEqual(lines(k), ["ctrl+b c a.two (default)"])
        XCTAssertEqual(diags(k), ["o | ctrl+b q | - | - | nothing is bound to \"ctrl+b q\""])
    }

    func testRemovingEmptyKeysOutsideModes() throws {
        let k = try resolve(overrides: [KoreKeymapLayer(name: "o", bindings: [b([], "a.one")]),
                                        KoreKeymapLayer(name: "o2", removals: [r([])])])
        XCTAssertEqual(lines(k), [])
        XCTAssertEqual(k.diagnostics, [])
        let none = try resolve(overrides: [KoreKeymapLayer(name: "o", removals: [r([])])])
        XCTAssertEqual(none.diagnostics, [])
    }

    // MARK: Unknown actions and arguments

    func testUnknownActionsAndServerArguments() throws {
        let server: [KoreActionInfo] = [
            KoreActionInfo(name: "com.superlogical.terminal.reset", kind: .block, title: "Reset Terminal"),
            KoreActionInfo(name: "com.superlogical.terminal.clear", kind: .block, title: "Clear Terminal"),
            KoreActionInfo(name: "com.superlogical.terminal.write", kind: .block, args: KoreArgsSchema(
                properties: [KoreArgProperty(name: "data", types: [.string])], required: ["data"],
                additionalProperties: false)),
            KoreActionInfo(name: "com.superlogical.terminal.pwd", kind: .block,
                           args: KoreArgsSchema(properties: [], additionalProperties: false)),
            KoreActionInfo(name: "com.superlogical.terminal.blob_read", kind: .block, args: KoreArgsSchema(
                properties: [KoreArgProperty(name: "id", types: [.integer], minimum: 0)], additionalProperties: false)),
        ]
        let k = try resolve(
            overrides: [KoreKeymapLayer(name: "o", bindings: [
                b(["cmd+1"], "nope.x"), b(["cmd+2"], "dev_layout"),
                b(["cmd+3"], "com.superlogical.terminal.reset"),
                b(["cmd+4"], "com.superlogical.terminal.reset", ["a": 1]),
                b(["cmd+5"], "com.superlogical.terminal.write", ["zzz": 1]),
                b(["cmd+6"], "client.mode.enter", ["name": "resize"]),
                b(["cmd+7"], "a.one", ["bogus": true]),
                b(["cmd+8"], "a.one", "str"),
                b(["cmd+9"], ""),
                b(["ctrl+0"], "com.superlogical.terminal.write"),
                b(["ctrl+1"], "com.superlogical.terminal.write", ["data": "x", "zzz": 1, "yyy": 2]),
                b(["ctrl+2"], "com.superlogical.terminal.blob_read", ["id": -1]),
                b(["ctrl+3"], "com.superlogical.terminal.pwd", ["x": 1]),
                b(["ctrl+4"], "com.superlogical.terminal.clear", [:]),
                b(["ctrl+5"], "com.superlogical.terminal.write", ["data": "a"]),
            ])],
            serverActions: server)
        XCTAssertEqual(k.bindings.count, 15, "bindings with problems are kept")
        XCTAssertEqual(diags(k), [
            "o | cmd+1 | - | nope.x | unknown action \"nope.x\"",
            "o | cmd+2 | - | dev_layout | unknown action \"dev_layout\"",
            "o | cmd+4 | - | com.superlogical.terminal.reset | \"com.superlogical.terminal.reset\" takes no arguments",
            "o | cmd+5 | - | com.superlogical.terminal.write | arguments for \"com.superlogical.terminal.write\": unknown property \"zzz\"",
            "o | cmd+9 | - | - | unknown action \"\"",
            "o | ctrl+0 | - | com.superlogical.terminal.write | arguments for \"com.superlogical.terminal.write\": missing required property \"data\"",
            // Rex lists unknown properties as written ("zzz", "yyy"); Kore sorts them.
            "o | ctrl+1 | - | com.superlogical.terminal.write | arguments for \"com.superlogical.terminal.write\": unknown properties \"yyy\", \"zzz\"",
            "o | ctrl+2 | - | com.superlogical.terminal.blob_read | arguments for \"com.superlogical.terminal.blob_read\": property \"id\": minimum: -1/1 is less than 0.000000",
            "o | ctrl+3 | - | com.superlogical.terminal.pwd | arguments for \"com.superlogical.terminal.pwd\": unknown property \"x\"",
            "o | cmd+6 | - | client.mode.enter | mode \"resize\" is not defined",
        ])
    }

    func testChecksAreSkippedWithoutActionsOrInDefaults() throws {
        let noActions = try KoreKeymap(defaults: [], overrides: [KoreKeymapLayer(name: "o", bindings: [b(["cmd+1"], "nope.x")])],
                                       actions: nil, options: .rexServer)
        XCTAssertEqual(noActions.diagnostics, [])
        let empty = try KoreKeymap(defaults: [], overrides: [KoreKeymapLayer(name: "o", bindings: [b(["cmd+1"], "nope.x")])],
                                   actions: KoreActionCatalog([]), options: .rexServer)
        XCTAssertEqual(empty.diagnostics, [])
        let inDefaults = try resolve(defaults: [KoreKeymapLayer(name: "default", bindings: [
            b(["cmd+1"], "nope.x"), b(["cmd+2"], "client.mode.enter", ["name": "zzz"])])])
        XCTAssertEqual(inDefaults.diagnostics, [])
    }

    func testKoreChecksClientArguments() throws {
        let k = try KoreKeymap(overrides: [KoreKeymapLayer(name: "o", bindings: [
            b(["cmd+1"], "pane.split", ["direction": "diagonal"]),
            b(["cmd+2"], "pane.split"),
            b(["cmd+3"], "client.mode.enter"),
            b(["cmd+4"], "pane.split.right", ["direction": "left"]),
            b(["cmd+5"], "pane.zoom", [:]),
            b(["cmd+6"], "client.tab.goto", ["index": 2]),
        ])])
        XCTAssertEqual(k.diagnostics.filter(\.isKoreCheck).map(\.message), [
            "arguments for \"pane.split\": property \"direction\": enum: diagonal does not equal any of: [\"right\", \"down\", \"left\", \"up\", \"auto\"]",
            "arguments for \"pane.split\": missing required property \"direction\"",
            "arguments for \"client.mode.enter\": missing required property \"name\"",
            "\"pane.split.right\" takes no arguments",
        ])
        // Rex's server doesn't check the client's own actions.
        let rex = try KoreKeymap(overrides: [KoreKeymapLayer(name: "o", bindings: [
            b(["cmd+1"], "pane.split", ["direction": "diagonal"])])], options: .rexServer)
        XCTAssertEqual(rex.diagnostics, [])
    }

    func testNeverBindKeys() throws {
        let k = try KoreKeymap(overrides: [KoreKeymapLayer(name: "o", bindings: [
            b(["cmd+q"], "client.settings"), b(["cmd+shift+3"], "client.settings"),
            b(["cmd+[KeyH]"], "client.settings"), b(["ctrl+a", "cmd+tab"], "client.settings"),
            b(["ctrl+cmd+q"], "client.settings"), b(["cmd+shift+q"], "client.settings"),
        ])])
        XCTAssertEqual(k.diagnostics.map(\.key), ["cmd+q", "shift+cmd+3", "cmd+[KeyH]", "ctrl+a cmd+tab", "ctrl+cmd+q"])
        XCTAssertTrue(k.diagnostics.allSatisfy(\.isKoreCheck))
        XCTAssertEqual(k.diagnostics.first?.message, "\"cmd+q\" is a key macOS keeps for itself, so the binding never fires")
        XCTAssertEqual(k.effectiveKeys(for: "client.settings").map(\.description), ["shift+cmd+q", "cmd+,"])
        XCTAssertEqual(KoreKeymap.neverBindKeys.count, 9)
        // Rex keeps such bindings and doesn't warn.
        let rex = try KoreKeymap(overrides: [KoreKeymapLayer(name: "o", bindings: [b(["cmd+q"], "client.settings")])],
                                 options: .rexServer)
        XCTAssertEqual(rex.diagnostics, [])
        XCTAssertEqual(rex.bindings.first.map { rexLine($0) }, "cmd+q client.settings")
    }

    // MARK: Sequences

    func testSequenceAndKeyInDefaultsDontWarn() throws {
        let k = try resolve(defaults: [KoreKeymapLayer(name: "default", bindings: [b(["ctrl+b"], "a.one"), b(["ctrl+b", "c"], "a.two")])])
        XCTAssertEqual(lines(k), ["ctrl+b c a.two (default)", "ctrl+b a.one (default)"])
        XCTAssertEqual(k.diagnostics, [])
        let two = try resolve(defaults: [KoreKeymapLayer(name: "default", bindings: [b(["ctrl+b"], "a.one")]),
                                         KoreKeymapLayer(name: "d2", bindings: [b(["ctrl+b", "c"], "a.two")])])
        XCTAssertEqual(two.diagnostics, [])
    }

    func testSequenceAboveAKey() throws {
        let k = try resolve(
            defaults: [KoreKeymapLayer(name: "default", bindings: [b(["ctrl+b"], "a.one")])],
            overrides: [KoreKeymapLayer(name: "o", bindings: [b(["ctrl+b", "c"], "a.two"), b(["ctrl+b", "x"], "a.three")])])
        XCTAssertEqual(lines(k), ["ctrl+b x a.three (o)", "ctrl+b c a.two (o)", "ctrl+b a.one (default)"])
        XCTAssertEqual(diags(k), [
            "default | ctrl+b | - | a.one | \"ctrl+b\" (default) cannot fire, because key sequence \"ctrl+b x\" is bound above it (o)",
        ])
    }

    func testKeyAboveASequence() throws {
        let k = try resolve(
            defaults: [KoreKeymapLayer(name: "default", bindings: [b(["ctrl+b", "c"], "a.two")])],
            overrides: [KoreKeymapLayer(name: "o", bindings: [b(["ctrl+b"], "a.one")])])
        XCTAssertEqual(lines(k), ["ctrl+b a.one (o)", "ctrl+b c a.two (default)"])
        XCTAssertEqual(diags(k), [
            "default | ctrl+b c | - | a.two | key sequence \"ctrl+b c\" (default) cannot start, because \"ctrl+b\" is bound to \"a.one\" above it (o)",
        ])
    }

    func testOneWarningPerKeyAboutTheHighestLoser() throws {
        let six = try resolve(
            defaults: [KoreKeymapLayer(name: "default", bindings: [b(["ctrl+b", "c"], "a.two"), b(["ctrl+b", "x"], "a.three")])],
            overrides: [KoreKeymapLayer(name: "o", bindings: [b(["ctrl+b"], "a.one"), b(["ctrl+b"], "a.two")])])
        XCTAssertEqual(diags(six), [
            "default | ctrl+b x | - | a.three | key sequence \"ctrl+b x\" (default) cannot start, because \"ctrl+b\" is bound to \"a.two\" above it (o)",
        ])
        let seven = try resolve(
            defaults: [KoreKeymapLayer(name: "default", bindings: [b(["ctrl+b"], "a.two"), b(["ctrl+b"], "a.three")])],
            overrides: [KoreKeymapLayer(name: "o", bindings: [b(["ctrl+b", "c"], "a.one")])])
        XCTAssertEqual(diags(seven), [
            "default | ctrl+b | - | a.three | \"ctrl+b\" (default) cannot fire, because key sequence \"ctrl+b c\" is bound above it (o)",
        ])
    }

    func testOnlyTheFirstKeyIsChecked() throws {
        let k = try resolve(overrides: [KoreKeymapLayer(name: "o", bindings: [
            b(["ctrl+b", "c"], "a.two"), b(["ctrl+b"], "a.one"), b(["ctrl+b", "c", "d"], "a.three"), b(["ctrl+b", "x"], "a.three"),
        ])])
        XCTAssertEqual(lines(k), ["ctrl+b x a.three (o)", "ctrl+b c d a.three (o)", "ctrl+b a.one (o)", "ctrl+b c a.two (o)"])
        XCTAssertEqual(diags(k), [
            "o | ctrl+b | - | a.one | \"ctrl+b\" (o) cannot fire, because key sequence \"ctrl+b x\" is bound above it (o)",
        ])
    }

    func testUnreadableKeysTakeNoPartInConflicts() throws {
        let k = try resolve(
            defaults: [KoreKeymapLayer(name: "default", bindings: [b(["C-b"], "a.one")])],
            overrides: [KoreKeymapLayer(name: "o", bindings: [b(["C-b", "c"], "a.two")])])
        XCTAssertEqual(lines(k), ["C-b c a.two (o)", "C-b a.one (default)"])
        XCTAssertEqual(k.diagnostics, [])
        for order in [[b(["ctrl+b"], "a.one"), b(["ctrl+b", "C-x"], "a.two")],
                      [b(["ctrl+b", "C-x"], "a.two"), b(["ctrl+b"], "a.one")]] {
            let later = try resolve(overrides: [KoreKeymapLayer(name: "o", bindings: order)])
            XCTAssertEqual(later.bindings.count, 2)
            XCTAssertEqual(later.diagnostics, [], "a sequence with any unreadable key is kept and not checked")
        }
    }

    func testDiagnosticOrder() throws {
        let k = try resolve(
            defaults: [KoreKeymapLayer(name: "default", bindings: [b(["ctrl+b"], "a.one")])],
            overrides: [
                KoreKeymapLayer(name: "o1", bindings: [
                    b(["cmd+1"], "zz1"), b(["ctrl+b", "c"], "a.two"), b(["x"], "a.one", mode: "m"),
                    b(["x"], "a.one", mode: "m"), b(["cmd+e"], "client.mode.enter", ["name": "nomode"]),
                ], removals: [r(["cmd+9"])]),
                KoreKeymapLayer(name: "o2", bindings: [b(["cmd+2"], "zz2"), b(["cmd+2"], "zz2")], removals: [
                    r(["cmd+8"]), r(["ctrl+b", "q"]), r(["y"], "a.one", mode: "m"), r(["ctrl+b", "c"], "a.one"),
                ]),
            ])
        XCTAssertEqual(lines(k), [
            "cmd+2 zz2 (o2)", "cmd+e client.mode.enter {\"name\":\"nomode\"} (o1)", "x a.one mode=m (o1)",
            "ctrl+b c a.two (o1)", "cmd+1 zz1 (o1)", "ctrl+b a.one (default)",
        ])
        XCTAssertEqual(diags(k), [
            "o1 | cmd+9 | - | - | nothing is bound to \"cmd+9\"",
            "o1 | cmd+1 | - | zz1 | unknown action \"zz1\"",
            "o1 | x | m | a.one | \"m/x\" is already bound to \"a.one\" at o1, so the duplicate at o1 is ignored",
            "o2 | cmd+8 | - | - | nothing is bound to \"cmd+8\"",
            "o2 | ctrl+b q | - | - | nothing is bound to \"ctrl+b q\"",
            "o2 | y | m | a.one | \"a.one\" is not bound to \"m/y\"",
            "o2 | ctrl+b c | - | a.one | \"a.one\" is not bound to \"ctrl+b c\"",
            "o2 | cmd+2 | - | zz2 | unknown action \"zz2\"",
            "o2 | cmd+2 | - | zz2 | unknown action \"zz2\"",
            "o2 | cmd+2 | - | zz2 | \"cmd+2\" is already bound to \"zz2\" at o2, so the duplicate at o2 is ignored",
            "o1 | cmd+e | - | client.mode.enter | mode \"nomode\" is not defined",
            "default | ctrl+b | - | a.one | \"ctrl+b\" (default) cannot fire, because key sequence \"ctrl+b c\" is bound above it (o1)",
        ])
    }

    func testConflictWarningsFollowEachKeysTopBinding() throws {
        let k = try resolve(overrides: [KoreKeymapLayer(name: "o", bindings: [
            b(["ctrl+z"], "a.one"), b(["ctrl+z", "c"], "a.two"), b(["ctrl+a"], "a.one"), b(["ctrl+a", "c"], "a.two"),
            b(["cmd+2"], "client.mode.enter", ["name": "q2"]),
            b(["ctrl+z"], "a.two", mode: "zz"), b(["ctrl+z", "c"], "a.two", mode: "zz"),
            b(["cmd+1"], "client.mode.enter", ["name": "q1"]),
        ])])
        XCTAssertEqual(diags(k), [
            "o | cmd+2 | - | client.mode.enter | mode \"q2\" is not defined",
            "o | cmd+1 | - | client.mode.enter | mode \"q1\" is not defined",
            "o | ctrl+z | zz | a.two | \"zz/ctrl+z\" (o) cannot fire, because key sequence \"zz/ctrl+z c\" is bound above it (o)",
            "o | ctrl+a | - | a.one | \"ctrl+a\" (o) cannot fire, because key sequence \"ctrl+a c\" is bound above it (o)",
            "o | ctrl+z | - | a.one | \"ctrl+z\" (o) cannot fire, because key sequence \"ctrl+z c\" is bound above it (o)",
        ])
        XCTAssertEqual(k.modes.map(\.name), ["zz"])
    }

    // MARK: Modes

    func testModesBlockedKeysAndUndefinedModes() throws {
        let k = try resolve(
            defaults: [KoreKeymapLayer(name: "default", bindings: [
                b(["left"], "a.one", mode: "resize"), b(["left"], "a.two"),
                b(["escape"], "client.mode.exit", mode: "resize"), b(["cmd+r"], "client.mode.enter", ["name": "resize"]),
            ])],
            overrides: [KoreKeymapLayer(
                name: "o",
                bindings: [b(["cmd+e"], "client.mode.enter", ["name": "copy"]), b(["x"], "a.one", mode: "zed")],
                removals: [r(["right"], mode: "resize"), r(["up"], "a.one", mode: "resize"), r(["left"], mode: "other")])])
        XCTAssertEqual(lines(k), [
            "x a.one mode=zed (o)", "cmd+e client.mode.enter {\"name\":\"copy\"} (o)",
            "cmd+r client.mode.enter {\"name\":\"resize\"} (default)", "esc client.mode.exit mode=resize (default)",
            "left a.two (default)", "left a.one mode=resize (default)",
        ])
        XCTAssertEqual(diags(k), [
            "o | up | resize | a.one | \"a.one\" is not bound to \"resize/up\"",
            "o | cmd+e | - | client.mode.enter | mode \"copy\" is not defined",
        ])
        XCTAssertEqual(k.modes, [
            KoreModeInfo(name: "other", exclusive: false, blocked: [KoreKeySequence(elements: ["left"])]),
            KoreModeInfo(name: "resize", exclusive: false, blocked: [KoreKeySequence(elements: ["right"])]),
            KoreModeInfo(name: "zed", exclusive: false, blocked: []),
        ])
    }

    func testRemovingAWholeMode() throws {
        let base = [KoreKeymapLayer(name: "default", bindings: [b(["left"], "a.one", mode: "resize"), b(["down"], "a.one", mode: "resize")])]
        let gone = try resolve(defaults: base, overrides: [KoreKeymapLayer(name: "o", removals: [r([], mode: "resize")])])
        XCTAssertEqual(lines(gone), [])
        XCTAssertEqual(gone.modes, [])
        XCTAssertEqual(gone.diagnostics, [])

        let back = try resolve(defaults: base, overrides: [
            KoreKeymapLayer(name: "o", removals: [r([], mode: "resize")]),
            KoreKeymapLayer(name: "o2", bindings: [b(["h"], "a.two", mode: "resize")]),
        ])
        XCTAssertEqual(lines(back), ["h a.two mode=resize (o2)"])
        XCTAssertEqual(back.modes.map(\.name), ["resize"])

        let ownBindings = try resolve(
            defaults: [KoreKeymapLayer(name: "default", bindings: [b(["y"], "a.one", mode: "r")])],
            overrides: [KoreKeymapLayer(name: "o", bindings: [b(["x"], "a.one", mode: "r")], removals: [r([], mode: "r")])])
        XCTAssertEqual(lines(ownBindings), ["x a.one mode=r (o)"])
        XCTAssertEqual(ownBindings.modes.map(\.name), ["r"])

        let missing = try resolve(overrides: [KoreKeymapLayer(name: "o", removals: [r([], mode: "nothere")])])
        XCTAssertEqual(missing.diagnostics, [])
        XCTAssertEqual(missing.modes, [])
    }

    func testBlockedKeysStackAndClear() throws {
        let deduped = try resolve(overrides: [
            KoreKeymapLayer(name: "o", removals: [r(["left"], mode: "r"), r(["left"], mode: "r"), r(["LEFT"], mode: "r")]),
            KoreKeymapLayer(name: "o2", removals: [r(["left"], mode: "r"), r(["a"], mode: "r")]),
        ])
        XCTAssertEqual(deduped.modes.first?.blocked.map(\.description), ["left", "a"])
        XCTAssertEqual(deduped.diagnostics, [])

        let cleared = try resolve(overrides: [
            KoreKeymapLayer(name: "o", removals: [r(["left"], mode: "r")]),
            KoreKeymapLayer(name: "o2", removals: [r([], mode: "r"), r(["b"], mode: "r")]),
        ])
        XCTAssertEqual(cleared.modes.first?.blocked.map(\.description), ["b"])

        let sameLayer = try resolve(overrides: [KoreKeymapLayer(name: "o", removals: [r(["b"], mode: "r"), r([], mode: "r")])])
        XCTAssertEqual(sameLayer.modes, [], "removals in one layer apply in order")

        let spelled = try resolve(overrides: [KoreKeymapLayer(name: "o", removals: [
            r(["CMD+X"], mode: "m"), r(["ctrl+a", "c"], mode: "m"), r(["cmd+%"], mode: "m")])])
        XCTAssertEqual(spelled.modes.first?.blocked.map(\.elements), [["cmd+x"], ["ctrl+a", "c"], ["cmd+%"]])

        let bindsAndBlocks = try resolve(
            defaults: [KoreKeymapLayer(name: "default", bindings: [b(["y"], "a.one", mode: "r")])],
            overrides: [KoreKeymapLayer(name: "o", bindings: [b(["x"], "a.one", mode: "r")], removals: [r(["x"], mode: "r")])])
        XCTAssertEqual(lines(bindsAndBlocks), ["x a.one mode=r (o)", "y a.one mode=r (default)"])
        XCTAssertEqual(bindsAndBlocks.modes.first?.blocked.map(\.description), ["x"])
    }

    func testAModeStaysListedAfterItsBindingsAreRemoved() throws {
        let k = try resolve(
            defaults: [KoreKeymapLayer(name: "default", bindings: [b(["left"], "a.one", mode: "resize")])],
            overrides: [KoreKeymapLayer(name: "o", removals: [r(["left"], "a.one", mode: "resize")])])
        XCTAssertEqual(lines(k), [])
        XCTAssertEqual(k.modes.map(\.name), ["resize"])
    }

    func testAKeyInAModeNeverHidesTheSameKeyOutside() throws {
        let k = try resolve(overrides: [
            KoreKeymapLayer(name: "o", bindings: [b(["x"], "a.one", mode: "resize")]),
            KoreKeymapLayer(name: "o2", removals: [r(["x"])]),
        ])
        XCTAssertEqual(lines(k), ["x a.one mode=resize (o)"])
        XCTAssertEqual(diags(k), ["o2 | x | - | - | nothing is bound to \"x\""])
    }

    func testModeConflictsAreSeparateFromRootOnes() throws {
        let k = try resolve(overrides: [KoreKeymapLayer(name: "o", bindings: [
            b(["ctrl+b"], "a.one", mode: "resize"), b(["ctrl+b", "c"], "a.two", mode: "resize"), b(["ctrl+b"], "a.three"),
        ])])
        XCTAssertEqual(diags(k), [
            "o | ctrl+b | resize | a.one | \"resize/ctrl+b\" (o) cannot fire, because key sequence \"resize/ctrl+b c\" is bound above it (o)",
        ])
    }

    func testDeclaredModes() throws {
        let k = try KoreKeymap(
            defaults: [],
            config: [KoreKeymapLayer(name: "init.lua", bindings: [
                KoreBinding(config: "resize/left", action: "pane.resize", args: ["direction": "left"], source: "init.lua:4"),
                KoreBinding(config: "cmd+r", action: "client.mode.enter", args: ["name": "resize"], source: "init.lua:5"),
            ], modes: [
                KoreModeDeclaration(name: "resize", exclusive: true, source: "init.lua:3"),
                KoreModeDeclaration(name: "empty", source: "init.lua:6"),
            ])])
        XCTAssertEqual(k.modes, [KoreModeInfo(name: "empty", exclusive: false, blocked: []),
                                 KoreModeInfo(name: "resize", exclusive: true, blocked: [])])
        XCTAssertEqual(k.diagnostics.map(\.message), ["mode \"empty\" is declared but nothing is bound in it"])
        XCTAssertEqual(k.diagnostics.first?.source, "init.lua:6")
        XCTAssertEqual(k.bindings.last.map { rexLine($0, withSource: true) },
                       "left pane.resize {\"direction\":\"left\"} mode=resize (init.lua:4)")
    }

    // MARK: Bad requests

    func testBadRequests() {
        func message(_ make: () throws -> KoreKeymap) -> String? {
            do { _ = try make(); return nil } catch { return (error as? KoreKeymapError)?.message }
        }
        let bad: [(String, String)] = [
            ("Resize", "may contain only lowercase letters, digits, underscores and hyphens"),
            ("re size", "may contain only lowercase letters, digits, underscores and hyphens"),
            ("a.b", "may contain only lowercase letters, digits, underscores and hyphens"),
            ("résumé", "may contain only lowercase letters, digits, underscores and hyphens"),
        ]
        for (name, tail) in bad {
            XCTAssertEqual(message { try resolve(overrides: [KoreKeymapLayer(name: "o", bindings: [b(["x"], "a.one", mode: name)])]) },
                           "overrides[0] (o): bindings[0]: mode name \(KoreGoQuote.quote(name)) \(tail)")
        }
        XCTAssertEqual(message { try resolve(overrides: [KoreKeymapLayer(name: "o", bindings: [b(["x"], "a.one", mode: "root")])]) },
                       "overrides[0] (o): bindings[0]: mode name \"root\" is reserved for bindings outside every mode")
        XCTAssertEqual(message { try resolve(overrides: [KoreKeymapLayer(name: "o", removals: [r([], "a.one", mode: "resize")])]) },
                       "overrides[0] (o): removals[0]: a removal with no keys removes mode \"resize\" and cannot name action \"a.one\"")
        XCTAssertEqual(message { try resolve(overrides: [KoreKeymapLayer(name: "")]) },
                       "overrides[0]: a layer needs a name, which is what its bindings report as their source")
        XCTAssertEqual(message { try resolve(overrides: [KoreKeymapLayer(name: "a:b")]) },
                       "overrides[0]: layer name \"a:b\" contains a colon, which is reserved for the \"file:line\" of a configuration")
        XCTAssertEqual(message { try resolve(defaults: [KoreKeymapLayer(name: "default")], overrides: [KoreKeymapLayer(name: "default")]) },
                       "overrides[0]: layer name \"default\" is used by another layer of this request")
        // Valid names, and an empty mode, which means no mode.
        XCTAssertNil(message { try resolve(overrides: [KoreKeymapLayer(name: "o", bindings: [
            b(["x"], "a.one", mode: "a_b-1"), b(["y"], "a.one", mode: "9"), b(["z"], "a.one", mode: "")])]) })
        let k = try? resolve(overrides: [KoreKeymapLayer(name: "o", bindings: [b(["z"], "a.one", mode: "")])])
        XCTAssertEqual(k.map(lines), ["z a.one (o)"])
    }
}
