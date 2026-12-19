import Foundation

/// A key event as the router sees it.
public struct KoreKeyPress: Sendable, Equatable {
    /// The key as the keyboard layout types it (`cmd+1`).
    public var chord: KoreKeyChord
    /// The same press by position (`cmd+[Digit1]`), when the key has a code.
    /// A press matches bindings written either way; when both match, the
    /// binding from the higher layer wins.
    public var physical: KoreKeyChord?
    /// True for an auto-repeat while the key is held down.
    public var isRepeat: Bool

    public init(_ chord: KoreKeyChord, physical: KoreKeyChord? = nil, isRepeat: Bool = false) {
        self.chord = chord
        self.physical = physical
        self.isRepeat = isRepeat
    }

    /// The spellings to look up, layout first.
    var chords: [KoreKeyChord] {
        guard let physical, physical != chord else { return [chord] }
        return [chord, physical]
    }
}

/// What a key a sequence is waiting for would do next.
public struct KoreSequenceHint: Sendable, Equatable {
    /// The next key to press.
    public var key: KoreKeyChord
    /// The binding that decides what the key does: the one it runs, or, when
    /// `continues` is true, the top one of the longer sequences it leads to.
    public var binding: KoreResolvedBinding
    /// True when the key leads to more keys rather than running an action.
    public var continues: Bool
}

/// A sequence the router is waiting to complete.
public struct KoreSequencePending: Sendable, Equatable {
    /// The keys pressed so far.
    public var prefix: [KoreKeyChord]
    /// The mode whose bindings the sequence belongs to; nil for none.
    public var mode: String?
    /// The keys that can come next, for which-key hints
    /// (`client.key_hints.show`), in the order of their bindings.
    public var hints: [KoreSequenceHint]
}

/// An action to run for a key.
public struct KoreKeyPerform: Sendable, Equatable {
    public var binding: KoreResolvedBinding
    /// Every key of the sequence, in order. For `client.key.forward`, send the
    /// last as `key` and the others as `prefix` to client.key (client.key.txt).
    public var keys: [KoreKeyChord]
    public var invocation: KoreActionInvocation { binding.invocation }
}

/// Why the router consumed a key without running anything.
public enum KoreSwallowReason: Sendable, Equatable {
    /// An exclusive mode ignores keys it doesn't bind.
    case exclusiveMode(String)
    /// Escape left the mode.
    case leftMode(String)
    /// Escape cancelled a sequence.
    case cancelledSequence
    /// A held key repeated, and its action doesn't repeat.
    case repeatIgnored
}

/// What to do with a key.
public enum KoreKeyRoute: Sendable, Equatable {
    case perform(KoreKeyPerform)
    case pending(KoreSequencePending)
    case swallowed(KoreSwallowReason)
    /// No binding takes the key: send it to the terminal.
    case forward
}

/// Routes keys through a keymap in the order of the Mac spec (§5.2): the
/// active mode, then the pending sequence, then the keymap, then the
/// terminal.
///
/// The router keeps the state the server doesn't: "The server keeps no state
/// between keys, so waiting is the client's job" and "The client decides
/// which mode is active ... The server keeps no mode state"
/// (client.keymap.txt). It never starts a timer. The caller drives time by
/// passing `now` and by calling `expirePending(now:)` when its own timer for
/// `pendingDeadline` fires.
///
/// The router applies `client.mode.enter`, `client.mode.exit`, and
/// `client.mode.exit_all` to its own mode stack when a key performs one, and
/// still returns them as `.perform`. Use `perform(_:)` for the same actions
/// run from a menu or the command palette.
public struct KoreKeyRouter: Sendable {
    public static let enterModeAction = "client.mode.enter"
    public static let exitModeAction = "client.mode.exit"
    public static let exitAllModesAction = "client.mode.exit_all"
    public static let forwardAction = "client.key.forward"
    static let escape = KoreKeyChord(.named(.esc))

    public struct ActiveMode: Sendable, Equatable {
        public var name: String
        /// Leave the mode after one of its own keys performs.
        public var once: Bool
    }

    public private(set) var keymap: KoreKeymap
    /// Active modes, innermost last. Only the innermost one routes keys.
    public private(set) var activeModes: [ActiveMode] = []
    public private(set) var pending: KoreSequencePending?
    /// How long a sequence waits for its next key. Nil waits forever.
    public var sequenceTimeout: TimeInterval?
    private var lastKeyTime: TimeInterval?

    /// Whether the client can perform a binding's action right now, such as
    /// pane.close only while a pane is focused. Rex runs "the first one whose
    /// action is available" (client.keymap.txt).
    public var isAvailable: @Sendable (KoreActionInvocation) -> Bool

    public init(keymap: KoreKeymap, sequenceTimeout: TimeInterval? = nil,
                isAvailable: @escaping @Sendable (KoreActionInvocation) -> Bool = { _ in true }) {
        self.keymap = keymap
        self.sequenceTimeout = sequenceTimeout
        self.isAvailable = isAvailable
    }

    /// Swaps in a new keymap, as after a `keymap_changed` event. A pending
    /// sequence is dropped; modes that no longer exist are left.
    public mutating func replaceKeymap(_ keymap: KoreKeymap) {
        self.keymap = keymap
        pending = nil
        activeModes.removeAll { keymap.mode(named: $0.name) == nil }
    }

    public var activeMode: String? { activeModes.last?.name }

    /// When the pending sequence gives up, if it has a timeout.
    public var pendingDeadline: TimeInterval? {
        guard pending != nil, let sequenceTimeout, let lastKeyTime else { return nil }
        return lastKeyTime + sequenceTimeout
    }

    /// Drops the pending sequence if its deadline has passed. Returns true if
    /// it dropped one. The keys of a dropped sequence go nowhere, as the
    /// keys in client.key's `prefix` "never do".
    @discardableResult
    public mutating func expirePending(now: TimeInterval) -> Bool {
        guard let deadline = pendingDeadline, now >= deadline else { return false }
        pending = nil
        return true
    }

    /// Drops the pending sequence, for example when focus moves away.
    public mutating func cancelPending() { pending = nil }

    // MARK: Modes

    public mutating func enterMode(_ name: String, once: Bool = false) {
        activeModes.removeAll { $0.name == name }
        activeModes.append(ActiveMode(name: name, once: once))
        pending = nil
    }

    public mutating func exitMode() {
        if !activeModes.isEmpty { activeModes.removeLast() }
        pending = nil
    }

    public mutating func exitAllModes() {
        activeModes.removeAll()
        pending = nil
    }

    /// Applies an action's effect on the router's state, for the mode
    /// actions. Other actions are left to the caller.
    public mutating func perform(_ invocation: KoreActionInvocation) {
        switch invocation.action {
        case KoreKeyRouter.enterModeAction:
            if let name = invocation.args?["name"]?.stringValue {
                enterMode(name, once: invocation.args?["once"]?.boolValue ?? false)
            }
        case KoreKeyRouter.exitModeAction: exitMode()
        case KoreKeyRouter.exitAllModesAction: exitAllModes()
        default: break
        }
    }

    // MARK: Routing

    /// Decides what a key does and updates the router's state.
    public mutating func route(_ press: KoreKeyPress, now: TimeInterval = 0) -> KoreKeyRoute {
        expirePending(now: now)
        defer { lastKeyTime = now }

        if let current = pending {
            // A held prefix key repeating doesn't continue the sequence.
            if press.isRepeat, let last = current.prefix.last, press.chords.contains(last) {
                return .swallowed(.repeatIgnored)
            }
            if let match = bestMatch(mode: current.mode, after: current.prefix, press) {
                return decide(match.candidates, prefix: match.prefix, mode: current.mode, press: press)
            }
            pending = nil
            // Kore: Escape cancels a sequence that doesn't bind it. Any other
            // key the sequence doesn't bind is routed as if pressed alone.
            if press.chord == KoreKeyRouter.escape { return .swallowed(.cancelledSequence) }
        }

        if let mode = activeModes.last {
            if let match = bestMatch(mode: mode.name, after: [], press) {
                return decide(match.candidates, prefix: match.prefix, mode: mode.name, press: press)
            }
            // Rex's migration rule: escape leaves a mode.
            if press.chord == KoreKeyRouter.escape {
                activeModes.removeLast()
                return .swallowed(.leftMode(mode.name))
            }
            // client.keymap.txt: "exclusive: True if keys the mode doesn't
            // bind are ignored while it's active. If false, they do what they
            // do outside the mode."
            if keymap.mode(named: mode.name)?.exclusive == true {
                return .swallowed(.exclusiveMode(mode.name))
            }
        }

        if let match = bestMatch(mode: nil, after: [], press) {
            return decide(match.candidates, prefix: match.prefix, mode: nil, press: press)
        }
        return .forward
    }

    /// The press's spelling whose top performable binding comes from the
    /// highest layer, with its candidates.
    private func bestMatch(mode: String?, after base: [KoreKeyChord],
                           _ press: KoreKeyPress) -> (prefix: [KoreKeyChord], candidates: [KoreResolvedBinding])? {
        var best: (prefix: [KoreKeyChord], candidates: [KoreResolvedBinding])?
        for chord in press.chords {
            let prefix = base + [chord]
            let candidates = performable(mode: mode, prefix: prefix)
            guard let top = candidates.first else { continue }
            if let current = best?.candidates.first, current.order >= top.order { continue }
            best = (prefix, candidates)
        }
        return best
    }

    /// The bindings that start with `prefix` and can run now, top first.
    private func performable(mode: String?, prefix: [KoreKeyChord]) -> [KoreResolvedBinding] {
        let blocked: [KoreKeySequence] = (mode == nil ? activeModes.last.flatMap {
            keymap.mode(named: $0.name)?.blocked
        } : nil) ?? []
        return keymap.bindings(mode: mode, startingWith: prefix).filter { b in
            guard b.keys.isReadable, !KoreKeymap.usesNeverBindKey(b.keys) else { return false }
            // client.keymap.txt: blocked keys "must not reach the bindings
            // outside the mode while it's active".
            if blocked.contains(where: { b.keys.hasPrefix($0.keys) }) { return false }
            return canPerform(b)
        }
    }

    private func canPerform(_ b: KoreResolvedBinding) -> Bool {
        // client.keymap.txt: a client.key.forward binding is "always
        // available: the bindings below it on that key never run".
        if b.action == KoreKeyRouter.forwardAction { return true }
        if let actions = keymap.actions, !actions.actions.isEmpty, !actions.contains(b.action) {
            return false
        }
        return isAvailable(b.invocation)
    }

    /// client.keymap.txt: "If the top binding a client can perform is a
    /// sequence, the client waits for the next key." The same rule applies
    /// after each key of a sequence.
    private mutating func decide(_ candidates: [KoreResolvedBinding], prefix: [KoreKeyChord],
                                 mode: String?, press: KoreKeyPress) -> KoreKeyRoute {
        let top = candidates[0]
        if top.keys.keys.count > prefix.count {
            if press.isRepeat, prefix.count == 1 { return .swallowed(.repeatIgnored) }
            let state = KoreSequencePending(prefix: prefix, mode: mode, hints: hints(candidates, prefix: prefix))
            pending = state
            return .pending(state)
        }
        pending = nil
        if press.isRepeat, !repeats(top.action) { return .swallowed(.repeatIgnored) }
        let onceMode = activeModes.last.flatMap { $0.once && $0.name == mode ? $0.name : nil }
        perform(top.invocation)
        // client.mode.enter's `once`: "Leave the mode after one of its own keys performs."
        if let onceMode { activeModes.removeAll { $0.name == onceMode } }
        return .perform(KoreKeyPerform(binding: top, keys: prefix))
    }

    /// Whether holding a key bound to `action` should run it again under this
    /// router's keymap (shared by router repeat checks and platform key-command
    /// builders).
    public func repeats(_ action: String) -> Bool {
        let catalog = keymap.actions ?? KoreActionCatalog.rexMac
        if let info = catalog[action] { return info.repeats }
        let canonical = catalog.canonical(KoreActionInvocation(action: action)).action
        return catalog.repeats(canonical)
    }

    private func hints(_ candidates: [KoreResolvedBinding], prefix: [KoreKeyChord]) -> [KoreSequenceHint] {
        var out: [KoreSequenceHint] = []
        var seen = Set<KoreKeyChord>()
        for b in candidates where b.keys.keys.count > prefix.count {
            guard let next = b.keys.keys[prefix.count].chord, seen.insert(next).inserted else { continue }
            let longer = prefix + [next]
            let spelled = longer.map(KoreKeySpelling.chord)
            guard let decider = candidates.first(where: { $0.keys.hasPrefix(spelled) }) else { continue }
            out.append(KoreSequenceHint(key: next, binding: decider,
                                        continues: decider.keys.keys.count > longer.count))
        }
        return out
    }
}
