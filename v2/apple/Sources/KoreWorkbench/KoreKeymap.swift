import Foundation

/// One key binding as a layer states it.
public struct KoreBinding: Sendable, Equatable {
    public var keys: KoreKeySequence
    public var action: String
    /// The arguments "exactly as the user wrote them", or nil for none
    /// (client.keymap.txt).
    public var args: KoreJSONValue?
    /// The mode the binding belongs to. Nil for a binding outside every mode.
    public var mode: String?
    /// Where the binding came from, as file:line. Used only in config and
    /// script layers; client.keymap.txt says a request's `source` is ignored,
    /// so default and override bindings report their layer's name.
    public var source: String?
    /// What the binding does, for display. Not part of Rex's keymap.
    public var description: String?

    public init(keys: KoreKeySequence, action: String, args: KoreJSONValue? = nil,
                mode: String? = nil, source: String? = nil, description: String? = nil) {
        self.keys = keys
        self.action = action
        self.args = args
        self.mode = mode
        self.source = source
        self.description = description
    }

    /// A binding from a request's `keys` array, one key per element.
    public init(keys: [String], action: String, args: KoreJSONValue? = nil,
                mode: String? = nil, source: String? = nil) {
        self.init(keys: KoreKeySequence(elements: keys), action: action, args: args,
                  mode: mode, source: source)
    }

    /// A binding as the configuration file writes it: `rex.bind("resize/left", ...)`
    /// or `rex.bind("ctrl+a>c", ...)`.
    public init(config key: String, action: String, args: KoreJSONValue? = nil, source: String? = nil) {
        let parsed = KoreModeKey(configSpelling: key)
        self.init(keys: parsed.sequence, action: action, args: args, mode: parsed.mode, source: source)
    }

    public var invocation: KoreActionInvocation { KoreActionInvocation(action: action, args: args) }
}

/// Keys a layer takes off the layers beneath it.
public struct KoreKeyRemoval: Sendable, Equatable {
    /// The keys to clear. Empty, with `mode` set, removes that whole mode.
    public var keys: KoreKeySequence
    /// The one action to take off the keys. Nil clears whatever is bound.
    public var action: String?
    public var mode: String?

    public init(keys: KoreKeySequence, action: String? = nil, mode: String? = nil) {
        self.keys = keys
        self.action = action
        self.mode = mode
    }

    public init(keys: [String], action: String? = nil, mode: String? = nil) {
        self.init(keys: KoreKeySequence(elements: keys), action: action, mode: mode)
    }

    /// `rex.unbind("resize/left")` style spelling.
    public init(config key: String, action: String? = nil) {
        let parsed = KoreModeKey(configSpelling: key)
        self.init(keys: parsed.sequence, action: action, mode: parsed.mode)
    }
}

/// A mode a layer declares, as `rex.mode("resize", { exclusive = true })` does.
public struct KoreModeDeclaration: Sendable, Equatable {
    public var name: String
    public var exclusive: Bool
    public var source: String?

    public init(name: String, exclusive: Bool = false, source: String? = nil) {
        self.name = name
        self.exclusive = exclusive
        self.source = source
    }
}

/// Where a layer sits. client.keymap.txt: "Bindings stack in layers, from
/// bottom to top: your `defaults`, then the account's configuration file,
/// then the scripts this client loaded with `client.set_script`, then your
/// `overrides`."
public enum KoreKeymapLayerKind: Int, Sendable, Comparable, CaseIterable {
    case defaults, config, script, override

    public static func < (a: Self, b: Self) -> Bool { a.rawValue < b.rawValue }

    var requestListName: String {
        switch self {
        case .defaults: return "defaults"
        case .config: return "config"
        case .script: return "scripts"
        case .override: return "overrides"
        }
    }
}

/// A named set of bindings, removals, and mode declarations.
public struct KoreKeymapLayer: Sendable, Equatable {
    /// The layer's name, which default and override bindings report as their
    /// source. Unique among default and override layers, with no colon.
    public var name: String
    public var bindings: [KoreBinding]
    public var removals: [KoreKeyRemoval]
    public var modes: [KoreModeDeclaration]

    public init(name: String, bindings: [KoreBinding] = [], removals: [KoreKeyRemoval] = [],
                modes: [KoreModeDeclaration] = []) {
        self.name = name
        self.bindings = bindings
        self.removals = removals
        self.modes = modes
    }
}

/// A problem to show the user, shaped like an entry of client.keymap's
/// `diagnostics`.
public struct KoreKeymapDiagnostic: Sendable, Equatable, CustomStringConvertible {
    public enum Severity: String, Sendable { case warning, error }

    public var severity: Severity
    /// The problem in one sentence. Worded like Rex's server.
    public var message: String
    public var source: String?
    public var action: String?
    /// The key, with a sequence joined by spaces (`ctrl+a b`). Nil when the
    /// problem isn't about one key.
    public var key: String?
    public var mode: String?
    /// True for a check Kore adds that Rex's server doesn't make: arguments
    /// of the client's own actions, and keys macOS keeps for itself.
    public var isKoreCheck: Bool

    public init(severity: Severity = .warning, message: String, source: String? = nil,
                action: String? = nil, key: String? = nil, mode: String? = nil, isKoreCheck: Bool = false) {
        self.severity = severity
        self.message = message
        self.source = source
        self.action = action
        self.key = key
        self.mode = mode
        self.isKoreCheck = isKoreCheck
    }

    public var description: String {
        "\(severity.rawValue): \(source.map { $0 + ": " } ?? "")\(message)"
    }
}

/// A mode in the resolved keymap.
public struct KoreModeInfo: Sendable, Equatable {
    public var name: String
    /// True if keys the mode doesn't bind are ignored while it's active.
    public var exclusive: Bool
    /// Keys that must not reach the bindings outside the mode while it's active.
    public var blocked: [KoreKeySequence]
}

/// A binding in the resolved keymap.
public struct KoreResolvedBinding: Sendable, Equatable {
    public var keys: KoreKeySequence
    public var action: String
    public var args: KoreJSONValue?
    public var mode: String?
    /// The layer name, or file:line for a config or script binding.
    public var source: String
    public var layerKind: KoreKeymapLayerKind
    public var description: String?
    /// Position in bound order across all layers. Higher sits above lower.
    public var order: Int

    public var invocation: KoreActionInvocation { KoreActionInvocation(action: action, args: args) }

    /// The key as Rex's messages spell it: `resize/ctrl+b c`.
    var messageKey: String { KoreModeKey(mode: mode, sequence: keys).description }
}

/// The ways a request is malformed, each of which fails the whole
/// client.keymap call with `bad_request`. Messages follow Rex's.
public struct KoreKeymapError: Error, Equatable, CustomStringConvertible {
    public var message: String
    public var description: String { message }
}

/// A resolved keymap: Rex's client.keymap result, computed locally.
///
/// The resolution follows client.keymap.txt and what `rex keymap --request`
/// does with the same input; each rule is cited where it is applied.
public struct KoreKeymap: Sendable {
    public struct Options: Sendable {
        /// Check the arguments of the client's own actions against their
        /// schemas. Rex's server leaves this to the client ("The client's own
        /// actions aren't checked, because the client checks their arguments
        /// itself", client.keymap.txt); these diagnostics have `isKoreCheck`.
        public var checkClientArguments = true
        /// Warn about bindings on keys macOS keeps for itself (`neverBindKeys`).
        public var checkNeverBindKeys = true

        public init(checkClientArguments: Bool = true, checkNeverBindKeys: Bool = true) {
            self.checkClientArguments = checkClientArguments
            self.checkNeverBindKeys = checkNeverBindKeys
        }

        /// Only the checks Rex's server makes, for comparing with `rex keymap`.
        public static let rexServer = Options(checkClientArguments: false, checkNeverBindKeys: false)
    }

    /// Keys a binding must never use: macOS handles them before an app sees
    /// them (Quit, Hide, Minimize, app switcher, Spotlight, screenshots, Lock
    /// Screen). Rex's server doesn't check them; Kore warns and never fires them.
    public static let neverBindKeys: [KoreKeyChord] = [
        "cmd+q", "cmd+h", "cmd+m", "cmd+tab", "cmd+space",
        "cmd+shift+3", "cmd+shift+4", "cmd+shift+5", "ctrl+cmd+q",
    ].map { KoreKeyChord($0)! }

    /// The resolved bindings, top of each key's stack first, which is the
    /// order to try them in (client.keymap.txt).
    public let bindings: [KoreResolvedBinding]
    public let diagnostics: [KoreKeymapDiagnostic]
    /// Every mode, sorted by name.
    public let modes: [KoreModeInfo]
    /// The client's actions plus the server's, for availability and `repeats`.
    public let actions: KoreActionCatalog?

    private let stacks: [StackKey: [Int]]
    private let modeIndex: [String: Int]

    struct StackKey: Hashable {
        var mode: String?
        var first: KoreKeySpelling?
    }

    /// Builds the keymap from its layers.
    ///
    /// - Parameters:
    ///   - defaults: the client's built-in layers, lowest first.
    ///   - config: the configuration file's bindings (normally one layer).
    ///   - scripts: the layers of this client's Lua scripts.
    ///   - overrides: shortcuts a person recorded in the client, lowest first.
    ///   - actions: the client's actions. Nil or empty skips the checks for
    ///     unknown actions and wrong arguments, as leaving `actions` out of
    ///     the request does.
    ///   - serverActions: the server's actions (configuration file actions,
    ///     block methods, block actions), added before checking.
    /// - Throws: `KoreKeymapError` for what Rex rejects with `bad_request`.
    public init(defaults: [KoreKeymapLayer] = [KoreDefaultKeymap.layer],
                config: [KoreKeymapLayer] = [],
                scripts: [KoreKeymapLayer] = [],
                overrides: [KoreKeymapLayer] = [],
                actions: KoreActionCatalog? = .rexMac,
                serverActions: [KoreActionInfo] = [],
                options: Options = Options()) throws {
        var layers: [(KoreKeymapLayerKind, Int, KoreKeymapLayer)] = []
        for (kind, list) in [(KoreKeymapLayerKind.defaults, defaults), (.config, config),
                             (.script, scripts), (.override, overrides)] {
            for (i, layer) in list.enumerated() { layers.append((kind, i, layer)) }
        }
        try KoreKeymap.validate(layers)

        let checking = actions.map { !$0.actions.isEmpty } ?? false
        let catalog = actions.map { serverActions.isEmpty ? $0 : $0.adding(serverActions) }
        let clientNames = Set(actions?.actions.map(\.name) ?? [])
        var builder = Builder(catalog: catalog, clientNames: clientNames, checking: checking, options: options)
        for (kind, _, layer) in layers { builder.add(layer, kind: kind) }
        let result = builder.finish()

        self.bindings = result.bindings
        self.diagnostics = result.diagnostics
        self.modes = result.modes
        self.actions = catalog
        self.modeIndex = Dictionary(uniqueKeysWithValues: result.modes.enumerated().map { ($1.name, $0) })
        var stacks: [StackKey: [Int]] = [:]
        for (i, b) in result.bindings.enumerated() {
            stacks[StackKey(mode: b.mode, first: b.keys.keys.first), default: []].append(i)
        }
        self.stacks = stacks
    }

    /// client.keymap.txt: "If a mode name contains anything but lowercase
    /// letters, digits, `_`, and `-`, or is `root`, the call fails".
    public static func isValidModeName(_ name: String) -> Bool {
        !name.isEmpty && name != "root" && name.unicodeScalars.allSatisfy {
            ("a"..."z").contains($0) || ("0"..."9").contains($0) || $0 == "_" || $0 == "-"
        }
    }

    public func mode(named name: String) -> KoreModeInfo? {
        modeIndex[name].map { modes[$0] }
    }

    /// The bindings on a key, top first: those in `mode` (nil for outside
    /// every mode) whose sequence starts with `firstKey`. client.keymap.txt:
    /// "A sequence sits on the stack of its first key, in order among that
    /// key's other bindings."
    public func stack(mode: String? = nil, firstKey: KoreKeySpelling) -> [KoreResolvedBinding] {
        (stacks[StackKey(mode: mode, first: firstKey)] ?? []).map { bindings[$0] }
    }

    /// Bindings in `mode` whose keys start with `prefix`, top first.
    public func bindings(mode: String? = nil, startingWith prefix: [KoreKeyChord]) -> [KoreResolvedBinding] {
        guard let first = prefix.first else { return bindings.filter { $0.mode == mode } }
        let spelled = prefix.map(KoreKeySpelling.chord)
        return stack(mode: mode, firstKey: .chord(first)).filter { $0.keys.hasPrefix(spelled) }
    }

    /// The keys that run an action, for showing the live shortcut in a menu
    /// or the command palette, best first.
    ///
    /// Shorthands count as their long form, so `pane.split` with
    /// `{direction = "right"}` finds keys bound to `pane.split.right` too. A
    /// binding is left out when it can't fire: a sequence above it on the same
    /// first key (or a plain binding above a sequence), a binding that is
    /// always available above it on the same keys, an unreadable key, or a key
    /// macOS keeps for itself.
    public func effectiveKeys(for action: String, args: KoreJSONValue? = nil,
                              mode: String? = nil) -> [KoreKeySequence] {
        let want = canonical(KoreActionInvocation(action: action, args: args))
        var out: [KoreKeySequence] = []
        for b in bindings where b.mode == mode {
            guard canonical(b.invocation) == want, isReachable(b) else { continue }
            if !out.contains(b.keys) { out.append(b.keys) }
        }
        return out
    }

    func canonical(_ invocation: KoreActionInvocation) -> KoreActionInvocation {
        var inv = actions?.canonical(invocation) ?? KoreActionCatalog.rexMac.canonical(invocation)
        if inv.args == .object([:]) || inv.args == .null { inv.args = nil }
        return inv
    }

    /// Whether the binding can fire at all, by the rule the router applies:
    /// after each key, the top binding among those that start with the keys so
    /// far decides whether to run or wait.
    func isReachable(_ binding: KoreResolvedBinding) -> Bool {
        guard binding.keys.isReadable, !KoreKeymap.usesNeverBindKey(binding.keys) else { return false }
        let chords = binding.keys.keys.compactMap(\.chord)
        for p in 1...chords.count {
            let candidates = bindings(mode: binding.mode, startingWith: Array(chords.prefix(p)))
            guard let top = candidates.first else { return false }
            if p < chords.count {
                if top.keys.keys.count == p { return false }
            } else {
                if top.keys.keys.count > p { return false }
                for above in candidates where above.order > binding.order && above.keys == binding.keys {
                    if above.action == KoreKeyRouter.forwardAction { return false }
                }
            }
        }
        return true
    }

    static func usesNeverBindKey(_ keys: KoreKeySequence) -> Bool {
        keys.keys.contains { spelling in
            guard let chord = spelling.chord else { return false }
            return neverBindKeys.contains(chord.layoutEquivalent)
        }
    }

    private static func validate(_ layers: [(KoreKeymapLayerKind, Int, KoreKeymapLayer)]) throws {
        var seen = Set<String>()
        for (kind, i, layer) in layers {
            let at = "\(kind.requestListName)[\(i)]"
            if kind == .defaults || kind == .override {
                // client.keymap.txt: "If a name is empty, contains a colon, or
                // is used by another layer in either list, the call fails".
                if layer.name.isEmpty {
                    throw KoreKeymapError(message: "\(at): a layer needs a name, which is what its bindings report as their source")
                }
                if layer.name.contains(":") {
                    throw KoreKeymapError(message: "\(at): layer name \(KoreGoQuote.quote(layer.name)) contains a colon, which is reserved for the \"file:line\" of a configuration")
                }
                if !seen.insert(layer.name).inserted {
                    throw KoreKeymapError(message: "\(at): layer name \(KoreGoQuote.quote(layer.name)) is used by another layer of this request")
                }
            }
            let named = "\(at) (\(layer.name))"
            for (j, b) in layer.bindings.enumerated() {
                if let m = b.mode, !m.isEmpty {
                    try validateModeName(m, at: "\(named): bindings[\(j)]")
                }
            }
            for (j, r) in layer.removals.enumerated() {
                if let m = r.mode, !m.isEmpty {
                    try validateModeName(m, at: "\(named): removals[\(j)]")
                    // client.keymap.txt: "A removal with a `mode` and no `keys`
                    // removes the whole mode ... If it also names an `action`,
                    // the call fails with `bad_request`."
                    if r.keys.keys.isEmpty, let action = r.action {
                        throw KoreKeymapError(message: "\(named): removals[\(j)]: a removal with no keys removes mode \(KoreGoQuote.quote(m)) and cannot name action \(KoreGoQuote.quote(action))")
                    }
                }
            }
            for (j, d) in layer.modes.enumerated() {
                try validateModeName(d.name, at: "\(named): modes[\(j)]")
            }
        }
    }

    private static func validateModeName(_ name: String, at location: String) throws {
        if name == "root" {
            throw KoreKeymapError(message: "\(location): mode name \"root\" is reserved for bindings outside every mode")
        }
        if !isValidModeName(name) {
            throw KoreKeymapError(message: "\(location): mode name \(KoreGoQuote.quote(name)) may contain only lowercase letters, digits, underscores and hyphens")
        }
    }
}

extension KoreKeyChord {
    /// The chord with a physical letter, digit, Tab or Space key replaced by
    /// the key it types on a US layout, for matching the never-bind list.
    var layoutEquivalent: KoreKeyChord {
        guard case let .physical(p) = key else { return self }
        let code = p.rawValue
        if code.hasPrefix("Key"), code.count == 4 {
            return KoreKeyChord(.character(Character(code.suffix(1).lowercased())), modifiers: modifiers)
        }
        if code.hasPrefix("Digit"), code.count == 6 {
            return KoreKeyChord(.character(Character(String(code.suffix(1)))), modifiers: modifiers)
        }
        switch p {
        case .tab: return KoreKeyChord(.named(.tab), modifiers: modifiers)
        case .space: return KoreKeyChord(.named(.space), modifiers: modifiers)
        default: return self
        }
    }
}

// MARK: - Resolution

private struct Builder {
    let catalog: KoreActionCatalog?
    let clientNames: Set<String>
    let checking: Bool
    let options: KoreKeymap.Options

    /// Surviving bindings in bound order (bottom first).
    var stack: [KoreResolvedBinding] = []
    var diagnostics: [KoreKeymapDiagnostic] = []
    var nextOrder = 0

    struct ModeState {
        var present = false
        var exclusive = false
        var declaredBy: String?
        var declaredInDefaults = false
        var blocked: [KoreKeySequence] = []
    }
    var modes: [String: ModeState] = [:]

    init(catalog: KoreActionCatalog?, clientNames: Set<String>, checking: Bool, options: KoreKeymap.Options) {
        self.catalog = catalog
        self.clientNames = clientNames
        self.checking = checking
        self.options = options
    }

    /// An empty mode string is treated as no mode, as Rex does.
    static func normalizedMode(_ mode: String?) -> String? {
        guard let mode, !mode.isEmpty else { return nil }
        return mode
    }

    mutating func add(_ layer: KoreKeymapLayer, kind: KoreKeymapLayerKind) {
        // client.keymap.txt: "Problems found only in them [defaults] aren't
        // reported, because the user can't edit them."
        let report = kind != .defaults
        var layerDiagnostics: [KoreKeymapDiagnostic] = []

        // Removals act on the layers beneath, in order. "Removals never touch
        // the layer's own bindings."
        for removal in layer.removals {
            if let d = apply(removal, layerName: layer.name), report { layerDiagnostics.append(d) }
        }

        var added: [KoreResolvedBinding] = []
        var duplicateDiagnostics: [KoreKeymapDiagnostic] = []
        for b in layer.bindings {
            let source = (kind == .config || kind == .script) ? (b.source ?? layer.name) : layer.name
            let resolved = KoreResolvedBinding(
                keys: b.keys, action: b.action, args: b.args, mode: Builder.normalizedMode(b.mode),
                source: source, layerKind: kind, description: b.description, order: 0)
            if report { layerDiagnostics += check(resolved) }
            // Observed: an identical binding (same mode, keys, action, and
            // arguments) earlier in the same layer makes the later one a
            // duplicate. Layers don't dedupe against each other.
            if let earlier = added.first(where: { Builder.sameBinding($0, resolved) }) {
                if report {
                    duplicateDiagnostics.append(KoreKeymapDiagnostic(
                        message: "\(KoreGoQuote.quote(resolved.messageKey)) is already bound to \(KoreGoQuote.quote(earlier.action)) at \(earlier.source), so the duplicate at \(resolved.source) is ignored",
                        source: resolved.source, action: resolved.action,
                        key: resolved.keys.keys.isEmpty ? nil : resolved.keys.description, mode: resolved.mode))
                }
                continue
            }
            added.append(resolved)
            if let m = resolved.mode { modes[m, default: ModeState()].present = true }
        }
        for var r in added {
            r.order = nextOrder
            nextOrder += 1
            stack.append(r)
        }
        for d in layer.modes {
            var state = modes[d.name, default: ModeState()]
            state.present = true
            state.exclusive = d.exclusive
            state.declaredBy = d.source ?? layer.name
            state.declaredInDefaults = kind == .defaults
            modes[d.name] = state
        }
        diagnostics += layerDiagnostics + duplicateDiagnostics
    }

    /// Applies one removal to the bindings beneath. Returns a warning when it
    /// removed nothing and Rex would say so.
    mutating func apply(_ removal: KoreKeyRemoval, layerName: String) -> KoreKeymapDiagnostic? {
        let mode = Builder.normalizedMode(removal.mode)
        if let mode, removal.keys.keys.isEmpty {
            // client.keymap.txt: "A removal with a `mode` and no `keys` removes
            // the whole mode: its bindings, its blocked keys, and its
            // declarations in the layers beneath."
            stack.removeAll { $0.mode == mode }
            modes[mode] = nil
            return nil
        }
        // "A removal matches keys in full." Readable keys compare in standard
        // spelling; "Only the same spelling matches" an unreadable one.
        let before = stack.count
        stack.removeAll { b in
            b.mode == mode && b.keys == removal.keys && (removal.action == nil || b.action == removal.action)
        }
        let removed = stack.count != before
        if let mode, removal.action == nil {
            // "A removal in a mode that names no `action` always blocks its
            // key, so the key is listed in the mode's `blocked`, whether or not
            // anything was removed."
            var state = modes[mode, default: ModeState()]
            state.present = true
            if !state.blocked.contains(removal.keys) { state.blocked.append(removal.keys) }
            modes[mode] = state
            return nil
        }
        // "A removal that removes nothing gets a warning, unless it's in
        // `defaults`, names a key the server can't read, or blocks a key in a
        // mode."
        guard !removed, removal.keys.isReadable, !removal.keys.keys.isEmpty else { return nil }
        let key = KoreModeKey(mode: mode, sequence: removal.keys)
        if let action = removal.action {
            return KoreKeymapDiagnostic(
                message: "\(KoreGoQuote.quote(action)) is not bound to \(KoreGoQuote.quote(key.description))",
                source: layerName, action: action, key: removal.keys.description, mode: mode)
        }
        return KoreKeymapDiagnostic(
            message: "nothing is bound to \(KoreGoQuote.quote(key.description))",
            source: layerName, key: removal.keys.description, mode: mode)
    }

    /// Checks one binding's action and arguments.
    func check(_ b: KoreResolvedBinding) -> [KoreKeymapDiagnostic] {
        var out: [KoreKeymapDiagnostic] = []
        let key: String? = b.keys.keys.isEmpty ? nil : b.keys.description
        func warn(_ message: String, kore: Bool = false, action: String? = b.action) {
            out.append(KoreKeymapDiagnostic(message: message, source: b.source, action: action,
                                            key: key, mode: b.mode, isKoreCheck: kore))
        }
        if options.checkNeverBindKeys, KoreKeymap.usesNeverBindKey(b.keys) {
            warn("\(KoreGoQuote.quote(b.messageKey)) is a key macOS keeps for itself, so the binding never fires", kore: true)
        }
        guard checking, let catalog else { return out }
        guard let info = catalog[b.action] else {
            // client.keymap.txt: the server checks "for unknown actions" when
            // `actions` isn't empty. An empty name has no `action` field.
            warn("unknown action \(KoreGoQuote.quote(b.action))", action: b.action.isEmpty ? nil : b.action)
            return out
        }
        let hasArgs: Bool = {
            switch b.args {
            case .none, .some(.null): return false
            case let .some(.object(o)): return !o.isEmpty
            default: return true
            }
        }()
        if clientNames.contains(b.action) {
            guard options.checkClientArguments else { return out }
            if let schema = info.args {
                if let problem = schema.validate(b.args) {
                    warn("arguments for \(KoreGoQuote.quote(b.action)): \(problem)", kore: true)
                }
            } else if hasArgs {
                warn("\(KoreGoQuote.quote(b.action)) takes no arguments", kore: true)
            }
            return out
        }
        switch info.kind {
        case .block where !info.isBlockMethod, .block where info.args == nil:
            // "A binding to a block action, or to a method with no input
            // schema, must pass no arguments."
            if hasArgs { warn("\(KoreGoQuote.quote(b.action)) takes no arguments") }
        case .block, .lua:
            // "A binding to a block method must pass arguments that match the
            // method's input schema, and passing none counts as `{}`." A lua
            // action "must match the `args` schema the action declares, if it
            // declares one."
            if let schema = info.args, let problem = schema.validate(b.args) {
                warn("arguments for \(KoreGoQuote.quote(b.action)): \(problem)")
            }
        case .client:
            break
        }
        return out
    }

    static func sameBinding(_ a: KoreResolvedBinding, _ b: KoreResolvedBinding) -> Bool {
        a.mode == b.mode && a.keys == b.keys && a.action == b.action && strictlyEqual(a.args, b.args)
    }

    /// Equality that tells 1 from 1.0, as Rex does for arguments "exactly as
    /// the user wrote them".
    static func strictlyEqual(_ a: KoreJSONValue?, _ b: KoreJSONValue?) -> Bool {
        switch (a, b) {
        case (nil, nil): return true
        case let (.some(x), .some(y)):
            switch (x, y) {
            case let (.integer(i), .integer(j)): return i == j
            case let (.number(i), .number(j)): return i == j
            case (.integer, .number), (.number, .integer): return false
            case let (.array(p), .array(q)):
                return p.count == q.count && zip(p, q).allSatisfy { strictlyEqual($0, $1) }
            case let (.object(p), .object(q)):
                return p.count == q.count && p.allSatisfy { k, v in q[k].map { strictlyEqual(v, $0) } ?? false }
            default: return x == y
            }
        default: return false
        }
    }

    func finish() -> (bindings: [KoreResolvedBinding], diagnostics: [KoreKeymapDiagnostic], modes: [KoreModeInfo]) {
        // "The resolved bindings, in the order to try them": top first, which
        // is bound order reversed.
        let topFirst = Array(stack.reversed())
        var diagnostics = self.diagnostics

        let modeList = modes.filter { $0.value.present }.keys.sorted().map { name -> KoreModeInfo in
            let s = modes[name]!
            return KoreModeInfo(name: name, exclusive: s.exclusive, blocked: s.blocked)
        }
        let modeNames = Set(modeList.map(\.name))

        // "The server warns about a `client.mode.enter` binding whose `name`
        // argument isn't a mode in the keymap".
        for b in stack where b.layerKind != .defaults && b.action == KoreKeyRouter.enterModeAction {
            guard let name = b.args?["name"]?.stringValue, !modeNames.contains(name) else { continue }
            diagnostics.append(KoreKeymapDiagnostic(
                message: "mode \(KoreGoQuote.quote(name)) is not defined", source: b.source,
                action: b.action, key: b.keys.keys.isEmpty ? nil : b.keys.description, mode: b.mode))
        }
        // "... and about a declared mode with nothing bound in it."
        for info in modeList {
            let s = modes[info.name]!
            guard let declaredBy = s.declaredBy, !s.declaredInDefaults,
                  !stack.contains(where: { $0.mode == info.name }) else { continue }
            diagnostics.append(KoreKeymapDiagnostic(
                message: "mode \(KoreGoQuote.quote(info.name)) is declared but nothing is bound in it",
                source: declaredBy, mode: info.name))
        }

        // "A key can't both run a binding of its own and start a sequence, so
        // the higher of the two wins. The server keeps both and adds one
        // warning per key ... It warns even about a binding in `defaults`,
        // unless the one above it is in `defaults` too." Observed: only
        // bindings whose keys are all readable take part, and the warnings come
        // in the order of each key's top binding.
        var seenStacks = Set<KoreKeymap.StackKey>()
        for top in topFirst where top.keys.isReadable && !top.keys.keys.isEmpty {
            let stackKey = KoreKeymap.StackKey(mode: top.mode, first: top.keys.keys.first)
            guard seenStacks.insert(stackKey).inserted else { continue }
            guard top.layerKind != .defaults else { continue }
            let members = topFirst.filter {
                $0.keys.isReadable && $0.mode == top.mode && $0.keys.keys.first == top.keys.keys.first
            }
            let topIsSequence = top.keys.isSequence
            guard let victim = members.first(where: { $0.keys.isSequence != topIsSequence }) else { continue }
            let message: String
            if topIsSequence {
                message = "\(KoreGoQuote.quote(victim.messageKey)) (\(victim.source)) cannot fire, because key sequence \(KoreGoQuote.quote(top.messageKey)) is bound above it (\(top.source))"
            } else {
                message = "key sequence \(KoreGoQuote.quote(victim.messageKey)) (\(victim.source)) cannot start, because \(KoreGoQuote.quote(top.messageKey)) is bound to \(KoreGoQuote.quote(top.action)) above it (\(top.source))"
            }
            diagnostics.append(KoreKeymapDiagnostic(
                message: message, source: victim.source, action: victim.action,
                key: victim.keys.description, mode: victim.mode))
        }
        return (topFirst, diagnostics, modeList)
    }
}
