import XCTest
@testable import KoreWorkbench

final class KoreActionCatalogTests: XCTestCase {
    let catalog = KoreActionCatalog.rexMac

    func testCatalogHasRexsActions() {
        XCTAssertEqual(catalog.actions.count, 238)
        XCTAssertEqual(KoreActionCatalog.rexMacActionCount, 238)
        XCTAssertEqual(Set(catalog.actions.map(\.name)).count, 238, "names are unique")
        XCTAssertTrue(catalog.actions.allSatisfy { $0.kind == .client })
        XCTAssertTrue(catalog.actions.allSatisfy { $0.title != nil && $0.category != nil && $0.keywords != nil })
        XCTAssertEqual(catalog.actions.filter(\.repeats).count, 41)
        XCTAssertEqual(catalog.actions.filter { $0.args != nil }.count, 118)
        XCTAssertEqual(catalog.actions.filter { $0.description != nil }.count, 135)
        XCTAssertEqual(catalog.actions.first?.name, "client.window.new")
        XCTAssertEqual(catalog.actions.last?.name, "client.setting.developer.experimental.new_quick_switcher")
        let categories = Dictionary(grouping: catalog.actions, by: { $0.category! }).mapValues(\.count)
        XCTAssertEqual(categories, ["Settings": 87, "Pane": 65, "App": 22, "View": 16, "Tab": 15,
                                    "Session": 13, "Host": 7, "Keys": 6, "Window": 4, "Find": 3])
    }

    func testFieldsOfSomeActions() throws {
        let split = try XCTUnwrap(catalog["pane.split"])
        XCTAssertEqual(split.title, "Split Pane")
        XCTAssertEqual(split.category, "Pane")
        XCTAssertEqual(split.keywords, "pane split terminal divide new")
        XCTAssertEqual(split.args?.required, ["direction"])
        XCTAssertEqual(split.args?.property("direction")?.enumValues, ["right", "down", "left", "up", "auto"])
        XCTAssertFalse(split.repeats)

        let resize = try XCTUnwrap(catalog["pane.resize"]?.args)
        XCTAssertEqual(resize.property("amount")?.types, [.number])
        XCTAssertEqual(resize.property("amount")?.exclusiveMinimum, 0)
        XCTAssertTrue(catalog.repeats("pane.resize"))

        let size = try XCTUnwrap(catalog["client.setting.terminal.typography.size"]?.args)
        XCTAssertEqual(size.minProperties, 1)
        XCTAssertEqual(size.properties.map(\.name), ["decrease", "increase", "reset", "value"])

        let forward = try XCTUnwrap(catalog["client.key.forward"])
        XCTAssertEqual(forward.title, "Send Key to Server")
        XCTAssertTrue(forward.repeats)
        XCTAssertNil(catalog["nope"])
    }

    func testShorthandsExistExactlyWhereRexHasBothForms() {
        let table = catalog.shorthandTable
        XCTAssertEqual(Set(table.keys), [
            "client.tab.move.backward", "client.tab.move.forward",
            "pane.split.left", "pane.split.right", "pane.split.up", "pane.split.down", "pane.split.auto",
            "pane.focus.left", "pane.focus.right", "pane.focus.up", "pane.focus.down",
            "pane.move.left", "pane.move.right", "pane.move.up", "pane.move.down",
        ])
        XCTAssertEqual(catalog.shorthand("pane.split.right"),
                       KoreActionInvocation(action: "pane.split", args: ["direction": "right"]))
        XCTAssertEqual(catalog.shorthand("client.tab.move.backward"),
                       KoreActionInvocation(action: "client.tab.move", args: ["direction": "backward"]))
        XCTAssertNil(catalog.shorthand("session.new.on_host"), "session.new takes no arguments")
        XCTAssertNil(catalog.shorthand("pane.split"))
        XCTAssertNil(catalog.shorthand("client.window.fullscreen.toggle"))
        // Every shorthand's arguments are valid for its long form.
        for (_, long) in table {
            XCTAssertNil(catalog[long.action]?.args?.validate(long.args), long.description)
        }
        // A shorthand keeps its own repeats flag, which matches its long form.
        for (short, long) in table {
            XCTAssertEqual(catalog.repeats(short), catalog.repeats(long.action), short)
        }
    }

    func testCanonicalInvocation() {
        XCTAssertEqual(catalog.canonical(KoreActionInvocation(action: "pane.split.down")),
                       KoreActionInvocation(action: "pane.split", args: ["direction": "down"]))
        XCTAssertEqual(catalog.canonical(KoreActionInvocation(action: "pane.split.down", args: [:])),
                       KoreActionInvocation(action: "pane.split", args: ["direction": "down"]))
        let odd = KoreActionInvocation(action: "pane.split.down", args: ["direction": "up"])
        XCTAssertEqual(catalog.canonical(odd), odd, "a shorthand with arguments of its own stays as written")
        let plain = KoreActionInvocation(action: "pane.zoom")
        XCTAssertEqual(catalog.canonical(plain), plain)
    }

    func testArgumentValidation() throws {
        let split = try XCTUnwrap(catalog["pane.split"]?.args)
        XCTAssertNil(split.validate(["direction": "right"]))
        XCTAssertEqual(split.validate(nil), "missing required property \"direction\"")
        XCTAssertEqual(split.validate([:]), "missing required property \"direction\"")
        XCTAssertEqual(split.validate(["direction": 3]), "\"direction\" must be string, not integer")
        XCTAssertEqual(split.validate(["direction": "diagonal"]),
                       "property \"direction\": enum: diagonal does not equal any of: [\"right\", \"down\", \"left\", \"up\", \"auto\"]")
        XCTAssertEqual(split.validate("right"), "arguments must be object, not string")
        XCTAssertEqual(split.validate([1]), "arguments must be object, not array")
        // Rex's client schemas don't forbid other properties.
        XCTAssertNil(split.validate(["direction": "up", "extra": true]))

        let goto = try XCTUnwrap(catalog["client.tab.goto"]?.args)
        XCTAssertNil(goto.validate(["index": -1]))
        XCTAssertNil(goto.validate(["index": 2.0]), "a whole number is an integer")
        XCTAssertEqual(goto.validate(["index": 1.5]), "\"index\" must be integer, not number")
        XCTAssertEqual(goto.validate(["index": "1"]), "\"index\" must be integer, not string")

        let resize = try XCTUnwrap(catalog["pane.resize"]?.args)
        XCTAssertNil(resize.validate(["direction": "left", "amount": 2.5]))
        XCTAssertEqual(resize.validate(["direction": "left", "amount": 0]),
                       "property \"amount\": exclusiveMinimum: 0/1 is less than or equal to 0.000000")
        XCTAssertEqual(resize.validate(["direction": "left", "amount": true]),
                       "\"amount\" must be number, not boolean")

        let size = try XCTUnwrap(catalog["client.setting.terminal.typography.size"]?.args)
        XCTAssertEqual(size.validate([:]), "minProperties: got 0, want 1")
        XCTAssertNil(size.validate(["increase": 1]))

        let mode = try XCTUnwrap(catalog["client.mode.enter"]?.args)
        XCTAssertNil(mode.validate(["name": "resize", "once": true]))
        XCTAssertEqual(mode.validate(["name": 5]), "\"name\" must be string, not integer")
        XCTAssertEqual(mode.validate(["name": nil]), "\"name\" must be string, not null")
    }

    /// Messages for the server's block schemas, matched to `rex keymap`.
    func testValidationMessagesMatchRexServer() {
        let write = KoreArgsSchema(properties: [KoreArgProperty(name: "data", types: [.string])],
                                   required: ["data"], additionalProperties: false)
        XCTAssertEqual(write.validate(nil), "missing required property \"data\"")
        XCTAssertEqual(write.validate(["data": 1]), "\"data\" must be string, not integer")
        XCTAssertEqual(write.validate(["data": "x", "zzz": 1]), "unknown property \"zzz\"")
        XCTAssertEqual(write.validate("str"), "arguments must be object, not string")
        XCTAssertEqual(write.validate([1]), "arguments must be object, not array")

        let blob = KoreArgsSchema(properties: [KoreArgProperty(name: "id", types: [.integer], minimum: 0)])
        XCTAssertEqual(blob.validate(["id": -1]), "property \"id\": minimum: -1/1 is less than 0.000000")
        XCTAssertEqual(blob.validate(["id": 1.5]), "\"id\" must be integer, not number")
        XCTAssertEqual(blob.validate(["id": "x"]), "\"id\" must be integer, not string")

        let resize = KoreArgsSchema(properties: [
            KoreArgProperty(name: "columns", types: [.integer], minimum: 0, maximum: 4294967295),
            KoreArgProperty(name: "cell_width_px", types: [.null, .integer], minimum: 0, maximum: 4294967295),
        ])
        XCTAssertEqual(resize.validate(["columns": 99999999999]),
                       "property \"columns\": maximum: 99999999999/1 is greater than 4294967295.000000")
        XCTAssertEqual(resize.validate(["cell_width_px": "x"]),
                       "property \"cell_width_px\": type: x has type \"string\", want one of \"null, integer\"")
        XCTAssertEqual(resize.validate(["columns": true]), "\"columns\" must be integer, not boolean")
        XCTAssertNil(resize.validate(["cell_width_px": nil]))
    }

    func testJSONShapeOfAnAction() throws {
        let json = try XCTUnwrap(catalog["pane.focus"]?.jsonValue)
        XCTAssertEqual(json["name"], "pane.focus")
        XCTAssertEqual(json["kind"], "client")
        XCTAssertEqual(json["repeats"], true)
        XCTAssertEqual(json["args"]?["required"], ["direction"])
        XCTAssertEqual(json["args"]?["properties"]?["direction"]?["enum"], ["left", "right", "up", "down"])
        XCTAssertNil(catalog["pane.zoom"]?.jsonValue["args"])
    }

    func testAddingServerActions() {
        let more = catalog.adding([KoreActionInfo(name: "dev_layout", kind: .lua, title: "Dev Layout")])
        XCTAssertEqual(more.actions.count, 239)
        XCTAssertEqual(more["dev_layout"]?.kind, .lua)
        XCTAssertEqual(more.shorthandTable.count, 15)
    }
}
