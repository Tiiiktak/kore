import XCTest
@testable import KoreWorkbench

/// One line per resolved binding, `keys action args [mode] (source)`, for
/// comparing with what `rex keymap --request` printed.
func rexLine(_ b: KoreResolvedBinding, withSource: Bool = false) -> String {
    var s = b.keys.elements.joined(separator: " ") + " " + b.action
    if let args = b.args { s += " \(args)" }
    if let mode = b.mode { s += " mode=\(mode)" }
    if withSource { s += " (\(b.source))" }
    return s
}

final class KoreDefaultKeymapTests: XCTestCase {
    /// `rex keymap --request` with the 86 rows bound in table order, as one
    /// `defaults` layer named default, against the Mac client's 238 actions.
    /// Rex printed these bindings, top first, and no diagnostics.
    static let rexResolvedInBoundOrder: [String] = [
        "shift+cmd+c pane.copy_mode.enter",
        "alt+shift+cmd+t client.pane_header.reveal",
        "alt+cmd+t client.toolbar.reveal",
        "shift+cmd+s client.tab_style.toggle",
        "alt+cmd+f client.sidebar.filter.focus",
        "cmd+. client.sidebar.activity.toggle",
        "cmd+/ client.sidebar.toggle",
        "cmd+[Digit0] client.font.reset",
        "cmd+- client.font.decrease",
        "cmd+= client.font.increase",
        "shift+cmd+= client.font.increase",
        "shift+cmd+g pane.go_to_directory",
        "shift+cmd+g client.find.previous",
        "cmd+g client.find.next",
        "cmd+f client.find.open",
        "cmd+y client.quick_look",
        "cmd+pagedown client.scroll.page_down",
        "cmd+pageup client.scroll.page_up",
        "cmd+end client.scroll.bottom",
        "cmd+home client.scroll.top",
        "cmd+down client.prompt.next",
        "cmd+up client.prompt.previous",
        "alt+right pane.send_key {\"key\":\"alt+f\"}",
        "alt+left pane.send_key {\"key\":\"alt+b\"}",
        "cmd+right pane.send_key {\"key\":\"ctrl+e\"}",
        "cmd+left pane.send_key {\"key\":\"ctrl+a\"}",
        "cmd+backspace pane.send_key {\"key\":\"ctrl+u\"}",
        "ctrl+cmd+i pane.insert_path",
        "alt+shift+cmd+enter pane.minimize_all_floating",
        "alt+cmd+m pane.minimize_floating",
        "alt+cmd+enter pane.float",
        "shift+cmd+enter pane.zoom",
        "alt+cmd+] client.navigate.forward",
        "alt+cmd+[ client.navigate.back",
        "cmd+[ pane.focus_previous",
        "cmd+] pane.focus_next",
        "alt+shift+cmd+down pane.move.down",
        "alt+shift+cmd+up pane.move.up",
        "alt+shift+cmd+right pane.move.right",
        "alt+shift+cmd+left pane.move.left",
        "alt+cmd+down pane.focus.down",
        "alt+cmd+up pane.focus.up",
        "alt+cmd+right pane.focus.right",
        "alt+cmd+left pane.focus.left",
        "cmd+enter pane.split.auto",
        "shift+cmd+up pane.split.up",
        "shift+cmd+left pane.split.left",
        "shift+cmd+down pane.split.down",
        "shift+cmd+d pane.split.down",
        "shift+cmd+right pane.split.right",
        "cmd+d pane.split.right",
        "alt+cmd+u client.tab.unread",
        "ctrl+shift+down client.tab.move.forward",
        "ctrl+shift+up client.tab.move.backward",
        "cmd+[Digit9] client.tab.goto {\"index\":-1}",
        "cmd+[Digit8] client.tab.goto {\"index\":8}",
        "cmd+[Digit7] client.tab.goto {\"index\":7}",
        "cmd+[Digit6] client.tab.goto {\"index\":6}",
        "cmd+[Digit5] client.tab.goto {\"index\":5}",
        "cmd+[Digit4] client.tab.goto {\"index\":4}",
        "cmd+[Digit3] client.tab.goto {\"index\":3}",
        "cmd+[Digit2] client.tab.goto {\"index\":2}",
        "cmd+[Digit1] client.tab.goto {\"index\":1}",
        "shift+cmd+[ client.tab.previous",
        "ctrl+shift+tab client.tab.previous",
        "shift+cmd+] client.tab.next",
        "ctrl+tab client.tab.next",
        "alt+cmd+w client.tab.close",
        "cmd+t client.tab.new",
        "shift+cmd+t session.undo_close",
        "cmd+r session.refresh",
        "cmd+p pane.go_to",
        "cmd+k session.switch",
        "alt+cmd+n session.new.on_host",
        "cmd+n session.new",
        "shift+cmd+. client.notice.dismiss",
        "alt+shift+cmd+u client.update.accept_when_idle",
        "shift+cmd+u client.update.accept",
        "shift+cmd+, client.diagnostics",
        "cmd+, client.settings",
        "shift+cmd+p client.palette.toggle",
        "cmd+w client.close",
        "cmd+w pane.close",
        "ctrl+cmd+f client.window.fullscreen.toggle",
        "shift+cmd+w client.window.close",
        "shift+cmd+n client.window.new",
    ]

    func testTableHas86Rows() {
        XCTAssertEqual(KoreDefaultKeymap.rows.count, 86)
        XCTAssertEqual(KoreDefaultKeymap.bindings.count, 86)
        XCTAssertEqual(KoreDefaultKeymap.layer.name, "default")
    }

    func testEveryRowNamesAMacActionWithValidArguments() {
        let catalog = KoreActionCatalog.rexMac
        for row in KoreDefaultKeymap.rows {
            guard let info = catalog[row.action] else {
                XCTFail("unknown action \(row.action)")
                continue
            }
            if let schema = info.args {
                XCTAssertNil(schema.validate(row.args), "\(row.key) \(row.action)")
            } else {
                XCTAssertNil(row.args, "\(row.action) takes no arguments")
            }
        }
    }

    func testEveryKeyIsReadableAndPrintsAsRexPrintsIt() {
        let rexKeys = Self.rexResolvedInBoundOrder.map { String($0.split(separator: " ")[0]) }
        let ours = KoreDefaultKeymap.rows.reversed().map { KoreKeySpelling($0.key) }
        XCTAssertTrue(ours.allSatisfy(\.isReadable))
        XCTAssertEqual(ours.map(\.description), rexKeys)
        for key in ours {
            XCTAssertEqual(KoreKeySpelling(key.description), key, "round trip of \(key)")
        }
    }

    func testResolvingTheTableInBoundOrderMatchesRex() throws {
        let inTableOrder = KoreKeymapLayer(name: "default", bindings: KoreDefaultKeymap.rows.map {
            KoreBinding(keys: [$0.key], action: $0.action, args: $0.args)
        })
        let keymap = try KoreKeymap(defaults: [inTableOrder], options: .rexServer)
        XCTAssertEqual(keymap.bindings.map { rexLine($0) }, Self.rexResolvedInBoundOrder)
        XCTAssertTrue(keymap.bindings.allSatisfy { $0.source == "default" })
        XCTAssertEqual(keymap.diagnostics, [])
        XCTAssertEqual(keymap.modes, [])
    }

    func testKoreDefaultsListTopFirstInTableOrder() throws {
        let keymap = try KoreKeymap()
        XCTAssertEqual(keymap.bindings.map { rexLine($0) }, Self.rexResolvedInBoundOrder.reversed())
        XCTAssertEqual(keymap.diagnostics, [], "the defaults pass every check, Kore's too")
        // The binding tried first on a shared key is the one the table's
        // descriptions put first.
        let w = keymap.stack(firstKey: KoreKeySpelling("cmd+w"))
        XCTAssertEqual(w.map(\.action), ["pane.close", "client.close"])
        let g = keymap.stack(firstKey: KoreKeySpelling("cmd+shift+g"))
        XCTAssertEqual(g.map(\.action), ["client.find.previous", "pane.go_to_directory"])
    }

    func testRecoveredSendKeyArguments() {
        let send = KoreDefaultKeymap.rows.filter { $0.action == "pane.send_key" }
        XCTAssertEqual(send.map(\.key), ["cmd+backspace", "cmd+left", "cmd+right", "alt+left", "alt+right"])
        XCTAssertEqual(send.map { $0.args?["key"]?.stringValue }, ["ctrl+u", "ctrl+a", "ctrl+e", "alt+b", "alt+f"])
        let goto = KoreDefaultKeymap.rows.filter { $0.action == "client.tab.goto" }
        XCTAssertEqual(goto.compactMap { $0.args?["index"] }, [1, 2, 3, 4, 5, 6, 7, 8, -1])
    }

    func testEffectiveKeysForMenus() throws {
        let keymap = try KoreKeymap()
        func keys(_ action: String, _ args: KoreJSONValue? = nil) -> [String] {
            keymap.effectiveKeys(for: action, args: args).map(\.description)
        }
        XCTAssertEqual(keys("pane.split.right"), ["cmd+d", "shift+cmd+right"])
        XCTAssertEqual(keys("pane.split", ["direction": "right"]), ["cmd+d", "shift+cmd+right"],
                       "the long form finds the shorthand's keys")
        XCTAssertEqual(keys("pane.split", ["direction": "auto"]), ["cmd+enter"])
        XCTAssertEqual(keys("client.tab.goto", ["index": 9]), [])
        XCTAssertEqual(keys("client.tab.goto", ["index": -1]), ["cmd+[Digit9]"])
        XCTAssertEqual(keys("client.font.increase"), ["shift+cmd+=", "cmd+="])
        XCTAssertEqual(keys("pane.close"), ["cmd+w"])
        XCTAssertEqual(keys("client.close"), ["cmd+w"], "a fallback below an action that may be unavailable")
        XCTAssertEqual(keys("client.settings"), ["cmd+,"])
        XCTAssertEqual(keys("pane.send_key", ["key": "ctrl+u"]), ["cmd+backspace"])
        XCTAssertEqual(keys("client.quick_terminal.toggle"), [])
    }
}
