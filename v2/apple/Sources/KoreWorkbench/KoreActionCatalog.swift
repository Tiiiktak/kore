import Foundation

/// What performs an action. client.keymap.txt: "client (the client itself),
/// lua (a rex.action in the configuration file), or block (a block of the
/// creator that the name starts with)."
public enum KoreActionKind: String, Sendable, Codable, Hashable {
    case client, lua, block
}

/// A JSON Schema type name, as the action schemas use them.
public enum KoreJSONType: String, Sendable, Codable, Hashable {
    case null, boolean, integer, number, string, array, object
}

/// One property of an action's arguments, with the checks Rex's schemas
/// declare: type, enum, and number bounds.
public struct KoreArgProperty: Sendable, Hashable {
    public var name: String
    public var types: [KoreJSONType]
    public var enumValues: [String]?
    public var minimum: Double?
    public var maximum: Double?
    public var exclusiveMinimum: Double?
    public var exclusiveMaximum: Double?
    public var description: String?

    public init(name: String, types: [KoreJSONType] = [], enumValues: [String]? = nil,
                minimum: Double? = nil, maximum: Double? = nil,
                exclusiveMinimum: Double? = nil, exclusiveMaximum: Double? = nil,
                description: String? = nil) {
        self.name = name
        self.types = types
        self.enumValues = enumValues
        self.minimum = minimum
        self.maximum = maximum
        self.exclusiveMinimum = exclusiveMinimum
        self.exclusiveMaximum = exclusiveMaximum
        self.description = description
    }
}

/// An action's argument schema: an object with typed properties.
public struct KoreArgsSchema: Sendable, Hashable {
    /// The properties in the order the schema lists them.
    public var properties: [KoreArgProperty]
    public var required: [String]
    public var minProperties: Int?
    /// `false` when the schema says `"additionalProperties": false`. Rex's
    /// client action schemas leave it out, which JSON Schema reads as allowed.
    public var additionalProperties: Bool?

    public init(properties: [KoreArgProperty], required: [String] = [],
                minProperties: Int? = nil, additionalProperties: Bool? = nil) {
        self.properties = properties
        self.required = required
        self.minProperties = minProperties
        self.additionalProperties = additionalProperties
    }

    public func property(_ name: String) -> KoreArgProperty? {
        properties.first { $0.name == name }
    }

    /// Checks arguments against the schema. Returns one message per problem
    /// (the first found), worded like Rex's server validator, such as
    /// `missing required property "direction"` or `"index" must be integer,
    /// not string`. Leaving arguments out counts as `{}`, as it does for a
    /// block method (client.keymap.txt).
    public func validate(_ args: KoreJSONValue?) -> String? {
        let value = args ?? .object([:])
        if case .null = value { return validate(nil) }
        guard case let .object(object) = value else {
            return "arguments must be object, not \(value.schemaTypeName)"
        }
        if additionalProperties == false {
            let unknown = object.keys.filter { property($0) == nil }.sorted()
            if unknown.count == 1 {
                return "unknown property \(KoreGoQuote.quote(unknown[0]))"
            } else if unknown.count > 1 {
                return "unknown properties " + unknown.map(KoreGoQuote.quote).joined(separator: ", ")
            }
        }
        // Observed: Rex reports unknown properties before missing ones.
        for name in required where object[name] == nil {
            return "missing required property \(KoreGoQuote.quote(name))"
        }
        if let minProperties, object.count < minProperties {
            return "minProperties: got \(object.count), want \(minProperties)"
        }
        for prop in properties {
            guard let v = object[prop.name] else { continue }
            if let message = prop.check(v) { return message }
        }
        return nil
    }

    /// The schema as JSON, in the shape `client.keymap` takes in `actions`.
    public var jsonValue: KoreJSONValue {
        var props: [String: KoreJSONValue] = [:]
        for p in properties {
            var o: [String: KoreJSONValue] = [:]
            if p.types.count == 1 {
                o["type"] = .string(p.types[0].rawValue)
            } else if !p.types.isEmpty {
                o["type"] = .array(p.types.map { .string($0.rawValue) })
            }
            if let e = p.enumValues { o["enum"] = .array(e.map { .string($0) }) }
            if let v = p.minimum { o["minimum"] = KoreArgProperty.jsonNumber(v) }
            if let v = p.maximum { o["maximum"] = KoreArgProperty.jsonNumber(v) }
            if let v = p.exclusiveMinimum { o["exclusiveMinimum"] = KoreArgProperty.jsonNumber(v) }
            if let v = p.exclusiveMaximum { o["exclusiveMaximum"] = KoreArgProperty.jsonNumber(v) }
            if let d = p.description { o["description"] = .string(d) }
            props[p.name] = .object(o)
        }
        var schema: [String: KoreJSONValue] = ["type": "object", "properties": .object(props)]
        if !required.isEmpty { schema["required"] = .array(required.map { .string($0) }) }
        if let minProperties { schema["minProperties"] = .integer(minProperties) }
        if let additionalProperties { schema["additionalProperties"] = .bool(additionalProperties) }
        return .object(schema)
    }
}

extension KoreArgProperty {
    static func jsonNumber(_ d: Double) -> KoreJSONValue {
        d.rounded() == d && abs(d) < 9.0e15 ? .integer(Int(d)) : .number(d)
    }

    private static func matches(_ value: KoreJSONValue, _ type: KoreJSONType) -> Bool {
        switch (type, value) {
        case (.null, .null), (.boolean, .bool), (.string, .string), (.array, .array), (.object, .object):
            return true
        case (.number, .integer), (.number, .number):
            return true
        case (.integer, _):
            return value.schemaTypeName == "integer"
        default:
            return false
        }
    }

    private static func format(_ d: Double) -> String { String(format: "%f", d) }

    /// A value the way Go's `%v` prints it: strings without quotes.
    private static func plain(_ v: KoreJSONValue) -> String {
        v.stringValue ?? v.description
    }

    /// A number as an exact fraction, the way Rex's validator prints the
    /// value in a bound message ("minimum: -1/1 is less than 0.000000").
    static func rational(_ d: Double) -> String {
        guard d.isFinite else { return String(d) }
        var num = d
        var den = 1.0
        while num.rounded() != num, den < 9.0e15 {
            num *= 2
            den *= 2
        }
        return "\(Int(num))/\(Int(den))"
    }

    /// Checks one property's value, worded like Rex's validator.
    func check(_ value: KoreJSONValue) -> String? {
        let q = KoreGoQuote.quote(name)
        if !types.isEmpty, !types.contains(where: { KoreArgProperty.matches(value, $0) }) {
            if types.count == 1 {
                return "\(q) must be \(types[0].rawValue), not \(value.schemaTypeName)"
            }
            let want = types.map(\.rawValue).joined(separator: ", ")
            return "property \(q): type: \(KoreArgProperty.plain(value)) has type \(KoreGoQuote.quote(value.schemaTypeName)), want one of \(KoreGoQuote.quote(want))"
        }
        if let enumValues {
            let ok = value.stringValue.map(enumValues.contains) ?? false
            if !ok {
                let list = enumValues.map(KoreGoQuote.quote).joined(separator: ", ")
                return "property \(q): enum: \(KoreArgProperty.plain(value)) does not equal any of: [\(list)]"
            }
        }
        if let n = value.numberValue {
            let r = KoreArgProperty.rational(n)
            if let m = minimum, n < m {
                return "property \(q): minimum: \(r) is less than \(KoreArgProperty.format(m))"
            }
            if let m = maximum, n > m {
                return "property \(q): maximum: \(r) is greater than \(KoreArgProperty.format(m))"
            }
            if let m = exclusiveMinimum, n <= m {
                return "property \(q): exclusiveMinimum: \(r) is less than or equal to \(KoreArgProperty.format(m))"
            }
            if let m = exclusiveMaximum, n >= m {
                return "property \(q): exclusiveMaximum: \(r) is greater than or equal to \(KoreArgProperty.format(m))"
            }
        }
        return nil
    }
}

/// An action that keys can be bound to, with the fields client.inspect and
/// client.keymap report for it.
public struct KoreActionInfo: Sendable, Hashable {
    public var name: String
    public var kind: KoreActionKind
    public var title: String?
    public var category: String?
    public var keywords: String?
    public var description: String?
    /// The arguments' schema. Nil when the action declares none.
    public var args: KoreArgsSchema?
    /// True if holding the key down runs the action again.
    public var repeats: Bool
    /// file:line for an action from the configuration file.
    public var source: String?

    public init(name: String, kind: KoreActionKind, title: String? = nil, category: String? = nil,
                keywords: String? = nil, description: String? = nil, args: KoreArgsSchema? = nil,
                repeats: Bool = false, source: String? = nil) {
        self.name = name
        self.kind = kind
        self.title = title
        self.category = category
        self.keywords = keywords
        self.description = description
        self.args = args
        self.repeats = repeats
        self.source = source
    }

    /// The action as JSON, in the shape client.keymap takes in `actions`.
    public var jsonValue: KoreJSONValue {
        var o: [String: KoreJSONValue] = ["name": .string(name), "kind": .string(kind.rawValue)]
        if let title { o["title"] = .string(title) }
        if let category { o["category"] = .string(category) }
        if let keywords { o["keywords"] = .string(keywords) }
        if let description { o["description"] = .string(description) }
        if let args { o["args"] = args.jsonValue }
        if repeats { o["repeats"] = true }
        if let source { o["source"] = .string(source) }
        return .object(o)
    }

    /// A block method: a block's action with an input schema and no title.
    /// client.keymap.txt: "A block method in `actions` has no `title`, and its
    /// `args` is its input schema."
    public var isBlockMethod: Bool { kind == .block && title == nil }
}

/// An action plus the arguments to run it with.
public struct KoreActionInvocation: Sendable, Equatable, CustomStringConvertible {
    public var action: String
    public var args: KoreJSONValue?

    public init(action: String, args: KoreJSONValue? = nil) {
        self.action = action
        self.args = args
    }

    public var description: String {
        args.map { "\(action)\($0)" } ?? action
    }
}

/// The actions keys can be bound to, looked up by name.
public struct KoreActionCatalog: Sendable {
    public let actions: [KoreActionInfo]
    private let byName: [String: Int]
    private let shorthands: [String: KoreActionInvocation]

    public init(_ actions: [KoreActionInfo]) {
        self.actions = actions
        var index: [String: Int] = [:]
        for (i, a) in actions.enumerated() where index[a.name] == nil { index[a.name] = i }
        self.byName = index
        self.shorthands = KoreActionCatalog.findShorthands(actions, index: index)
    }

    /// The 238 actions the Rex 1.0.1 Mac client declares.
    public static let rexMac = KoreActionCatalog(rexMacActions())

    public subscript(name: String) -> KoreActionInfo? {
        byName[name].map { actions[$0] }
    }

    public func contains(_ name: String) -> Bool { byName[name] != nil }

    /// A copy with more actions, such as the server's (configuration file
    /// actions, block methods, and block actions). Names already present keep
    /// their first definition.
    public func adding(_ more: [KoreActionInfo]) -> KoreActionCatalog {
        KoreActionCatalog(actions + more)
    }

    /// Every shorthand name and what it stands for, such as `pane.split.right`
    /// for `pane.split` with `{direction = "right"}`.
    public var shorthandTable: [String: KoreActionInvocation] { shorthands }

    /// What a dotted shorthand stands for. Returns nil for a name that isn't
    /// one. Rex documents `pane.split.right` as `pane.split` with
    /// `{ direction = "right" }`; a shorthand exists exactly where the catalog
    /// has both forms: an argument-less `parent.value` next to a `parent`
    /// whose only required argument is an enum that includes `value`.
    public func shorthand(_ name: String) -> KoreActionInvocation? { shorthands[name] }

    /// The canonical form of an invocation: a shorthand becomes its parent
    /// action with the argument filled in (when it has no arguments of its
    /// own); anything else is returned unchanged.
    public func canonical(_ invocation: KoreActionInvocation) -> KoreActionInvocation {
        if let expanded = shorthands[invocation.action] {
            let args = invocation.args
            if args == nil || args == .object([:]) { return expanded }
        }
        return invocation
    }

    /// Whether holding a key bound to the action should run it again.
    public func repeats(_ name: String) -> Bool { self[name]?.repeats ?? false }

    private static func findShorthands(_ actions: [KoreActionInfo],
                                       index: [String: Int]) -> [String: KoreActionInvocation] {
        var out: [String: KoreActionInvocation] = [:]
        for a in actions where a.args == nil {
            guard let dot = a.name.lastIndex(of: ".") else { continue }
            let parentName = String(a.name[..<dot])
            let value = String(a.name[a.name.index(after: dot)...])
            guard let pi = index[parentName], let schema = actions[pi].args,
                  schema.required.count == 1,
                  let prop = schema.property(schema.required[0]),
                  prop.enumValues?.contains(value) == true else { continue }
            out[a.name] = KoreActionInvocation(action: parentName, args: .object([prop.name: .string(value)]))
        }
        return out
    }
}
