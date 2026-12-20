#if os(iOS)
import UIKit
import SwiftUI
import Combine
import KoreDesign
import KoreProtocol
import KoreTerminalCore

/// Native UIKit `UIInputView` (`inputAccessoryView`) docked directly above the iOS software
/// keyboard, built with official iOS 26 `UIGlassContainerEffect` and `UIGlassEffect`
/// (with opaque fallback when Reduce Transparency is enabled).
///
/// Keys: Esc, Tab, sticky Ctrl, Ctrl-C, ←, ↓, ↑, →, Paste (`UIPasteControl`), and Keyboard Dismiss.
/// Sticky Ctrl state is owned per-scene by `IOSStickyModifierState`.
@MainActor
final class IOSTerminalInputAccessoryView: UIInputView {
    var onKey: ((KoreKeyEvent) -> Void)?
    var onText: ((String) -> Void)?
    var onPaste: (() -> Void)?
    var onDismissKeyboard: (() -> Void)?
    var onSwipeUpComposer: (() -> Void)?

    var stickyModifiers: IOSStickyModifierState {
        didSet {
            guard stickyModifiers !== oldValue else { return }
            bindStickyObserver()
            updateCtrlAppearance()
        }
    }

    private weak var pasteTarget: (any UIPasteConfigurationSupporting)?
    private var ctrlButton: UIButton?
    private var ctrlGlassView: UIVisualEffectView?
    private var stickyObserver: AnyCancellable?

    init(
        pasteTarget: (any UIPasteConfigurationSupporting)? = nil,
        stickyModifiers: IOSStickyModifierState? = nil
    ) {
        self.pasteTarget = pasteTarget
        self.stickyModifiers = stickyModifiers ?? IOSStickyModifierState()
        super.init(frame: CGRect(x: 0, y: 0, width: 390, height: 48), inputViewStyle: .keyboard)
        allowsSelfSizing = true
        backgroundColor = .clear
        overrideUserInterfaceStyle = .dark
        buildLayout()
        bindStickyObserver()
        updateCtrlAppearance()
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    override var intrinsicContentSize: CGSize {
        CGSize(width: UIView.noIntrinsicMetric, height: 48)
    }

    private func bindStickyObserver() {
        stickyObserver = stickyModifiers.$isCtrlLatched
            .receive(on: RunLoop.main)
            .sink { [weak self] _ in
                self?.updateCtrlAppearance()
            }
    }

    private func buildLayout() {
        let containerEffectView: UIView
        let contentHost: UIView

        if !UIAccessibility.isReduceTransparencyEnabled {
            let containerEffect = UIGlassContainerEffect()
            containerEffect.spacing = 6
            let effectView = UIVisualEffectView(effect: containerEffect)
            effectView.translatesAutoresizingMaskIntoConstraints = false
            addSubview(effectView)
            NSLayoutConstraint.activate([
                effectView.leadingAnchor.constraint(equalTo: leadingAnchor),
                effectView.trailingAnchor.constraint(equalTo: trailingAnchor),
                effectView.topAnchor.constraint(equalTo: topAnchor),
                effectView.bottomAnchor.constraint(equalTo: bottomAnchor),
            ])
            containerEffectView = effectView
            contentHost = effectView.contentView
        } else {
            let opaque = UIView()
            opaque.translatesAutoresizingMaskIntoConstraints = false
            opaque.backgroundColor = UIColor(red: 0.11, green: 0.11, blue: 0.12, alpha: 1)
            addSubview(opaque)
            NSLayoutConstraint.activate([
                opaque.leadingAnchor.constraint(equalTo: leadingAnchor),
                opaque.trailingAnchor.constraint(equalTo: trailingAnchor),
                opaque.topAnchor.constraint(equalTo: topAnchor),
                opaque.bottomAnchor.constraint(equalTo: bottomAnchor),
            ])
            containerEffectView = opaque
            contentHost = opaque
        }

        let scroll = UIScrollView()
        scroll.translatesAutoresizingMaskIntoConstraints = false
        scroll.showsHorizontalScrollIndicator = false
        scroll.alwaysBounceHorizontal = true
        scroll.clipsToBounds = false
        contentHost.addSubview(scroll)

        let stack = UIStackView()
        stack.translatesAutoresizingMaskIntoConstraints = false
        stack.axis = .horizontal
        stack.alignment = .center
        stack.spacing = 6
        scroll.addSubview(stack)

        NSLayoutConstraint.activate([
            scroll.leadingAnchor.constraint(equalTo: contentHost.safeAreaLayoutGuide.leadingAnchor),
            scroll.trailingAnchor.constraint(equalTo: contentHost.safeAreaLayoutGuide.trailingAnchor),
            scroll.topAnchor.constraint(equalTo: contentHost.topAnchor),
            scroll.bottomAnchor.constraint(equalTo: contentHost.bottomAnchor),

            stack.leadingAnchor.constraint(equalTo: scroll.contentLayoutGuide.leadingAnchor, constant: 10),
            stack.trailingAnchor.constraint(equalTo: scroll.contentLayoutGuide.trailingAnchor, constant: -10),
            stack.topAnchor.constraint(equalTo: scroll.frameLayoutGuide.topAnchor, constant: 6),
            stack.bottomAnchor.constraint(equalTo: scroll.frameLayoutGuide.bottomAnchor, constant: -6),
        ])

        stack.addArrangedSubview(makeKeyPill(title: "Esc", minWidth: 44) { [weak self] in
            self?.sendKeyWithSticky(.escape)
        })
        stack.addArrangedSubview(makeKeyPill(title: "Tab", minWidth: 44) { [weak self] in
            self?.sendKeyWithSticky(.tab)
        })

        let (ctrlView, ctrlBtn, ctrlGlass) = makeCtrlPill()
        ctrlButton = ctrlBtn
        ctrlGlassView = ctrlGlass
        stack.addArrangedSubview(ctrlView)

        stack.addArrangedSubview(makeKeyPill(title: "⌃C", minWidth: 44) { [weak self] in
            self?.sendExplicitKey(KoreKeyEvent(key: .c, modifiers: .control, text: "c"))
        })

        // Arrows cluster: ← ↓ ↑ → (matches rex-ios-ui-spec §2.3)
        stack.addArrangedSubview(makeKeyPill(symbol: "arrow.left", label: "Left Arrow") { [weak self] in
            self?.sendKeyWithSticky(.arrowLeft)
        })
        stack.addArrangedSubview(makeKeyPill(symbol: "arrow.down", label: "Down Arrow") { [weak self] in
            self?.sendKeyWithSticky(.arrowDown)
        })
        stack.addArrangedSubview(makeKeyPill(symbol: "arrow.up", label: "Up Arrow") { [weak self] in
            self?.sendKeyWithSticky(.arrowUp)
        })
        stack.addArrangedSubview(makeKeyPill(symbol: "arrow.right", label: "Right Arrow") { [weak self] in
            self?.sendKeyWithSticky(.arrowRight)
        })

        stack.addArrangedSubview(makePastePill())
        stack.addArrangedSubview(makeKeyPill(symbol: "keyboard.chevron.compact.down", label: "Hide Keyboard") { [weak self] in
            self?.onDismissKeyboard?()
        })

        // Swipe up on the accessory row expands the multi-line prompt composer (spec §2.3).
        let swipeUp = UISwipeGestureRecognizer(target: self, action: #selector(handleSwipeUp))
        swipeUp.direction = .up
        containerEffectView.addGestureRecognizer(swipeUp)
    }

    private func sendKeyWithSticky(_ key: KorePhysicalKey) {
        let mods: KoreKeyModifiers = stickyModifiers.consumeCtrl() ? .control : []
        onKey?(KoreKeyEvent(key: key, modifiers: mods))
    }

    private func sendExplicitKey(_ event: KoreKeyEvent) {
        stickyModifiers.clear()
        onKey?(event)
    }

    @objc private func handleSwipeUp() {
        onSwipeUpComposer?()
    }

    private func makeCtrlPill() -> (UIView, UIButton, UIVisualEffectView?) {
        let button = UIButton(type: .system)
        button.translatesAutoresizingMaskIntoConstraints = false
        button.setTitle("Ctrl", for: .normal)
        button.titleLabel?.font = .systemFont(ofSize: 13, weight: .semibold)
        button.tintColor = .white
        button.accessibilityLabel = "Control Modifier"
        button.addAction(UIAction { [weak self] _ in
            self?.stickyModifiers.toggleCtrl()
        }, for: .touchUpInside)
        let (wrapper, glassView) = wrapInGlassPill(content: button, minWidth: 46, horizontalInset: 10)
        return (wrapper, button, glassView)
    }

    private func makePastePill() -> UIView {
        if let pasteTarget {
            let config = UIPasteControl.Configuration()
            config.displayMode = .iconOnly
            config.cornerStyle = .capsule
            config.baseBackgroundColor = .clear
            config.baseForegroundColor = .white
            let pasteControl = UIPasteControl(configuration: config)
            pasteControl.translatesAutoresizingMaskIntoConstraints = false
            pasteControl.target = pasteTarget
            pasteControl.accessibilityLabel = "Paste"
            return wrapInGlassPill(content: pasteControl, minWidth: 38, horizontalInset: 4).0
        }
        return makeKeyPill(symbol: "doc.on.clipboard", label: "Paste") { [weak self] in
            self?.onPaste?()
        }
    }

    private func updateCtrlAppearance() {
        let latched = stickyModifiers.isCtrlLatched
        if let ctrlGlassView {
            let effect = UIGlassEffect(style: .regular)
            effect.isInteractive = true
            effect.tintColor = latched ? UIColor(red: 0, green: 0.40, blue: 1.0, alpha: 0.9) : nil
            ctrlGlassView.effect = effect
        } else if let button = ctrlButton {
            button.superview?.backgroundColor = latched
                ? UIColor(red: 0, green: 0.40, blue: 1.0, alpha: 1)
                : UIColor(white: 0.20, alpha: 1)
        }
        ctrlButton?.accessibilityTraits = latched ? [.button, .selected] : [.button]
    }

    private func makeKeyPill(
        title: String? = nil,
        symbol: String? = nil,
        label: String? = nil,
        minWidth: CGFloat = 38,
        action: @escaping () -> Void
    ) -> UIView {
        let button = UIButton(type: .system)
        button.translatesAutoresizingMaskIntoConstraints = false
        button.tintColor = .white
        if let title {
            button.setTitle(title, for: .normal)
            button.titleLabel?.font = .systemFont(ofSize: 13, weight: .medium)
            button.accessibilityLabel = label ?? title
        } else if let symbol {
            let config = UIImage.SymbolConfiguration(pointSize: 13, weight: .semibold)
            button.setImage(UIImage(systemName: symbol, withConfiguration: config), for: .normal)
            button.accessibilityLabel = label ?? symbol
        }
        button.addAction(UIAction { _ in action() }, for: .touchUpInside)
        return wrapInGlassPill(content: button, minWidth: minWidth, horizontalInset: 10).0
    }

    private func wrapInGlassPill(content: UIView, minWidth: CGFloat, horizontalInset: CGFloat) -> (UIView, UIVisualEffectView?) {
        let height: CGFloat = 34
        if !UIAccessibility.isReduceTransparencyEnabled {
            let glass = UIGlassEffect(style: .regular)
            glass.isInteractive = true
            let pill = UIVisualEffectView(effect: glass)
            pill.translatesAutoresizingMaskIntoConstraints = false
            pill.layer.cornerRadius = height / 2
            pill.clipsToBounds = true
            pill.contentView.addSubview(content)
            NSLayoutConstraint.activate([
                pill.heightAnchor.constraint(equalToConstant: height),
                pill.widthAnchor.constraint(greaterThanOrEqualToConstant: minWidth),
                content.leadingAnchor.constraint(equalTo: pill.contentView.leadingAnchor, constant: horizontalInset),
                content.trailingAnchor.constraint(equalTo: pill.contentView.trailingAnchor, constant: -horizontalInset),
                content.topAnchor.constraint(equalTo: pill.contentView.topAnchor),
                content.bottomAnchor.constraint(equalTo: pill.contentView.bottomAnchor),
            ])
            return (pill, pill)
        } else {
            let pill = UIView()
            pill.translatesAutoresizingMaskIntoConstraints = false
            pill.backgroundColor = UIColor(white: 0.20, alpha: 1)
            pill.layer.cornerRadius = height / 2
            pill.layer.borderColor = UIColor.white.withAlphaComponent(0.14).cgColor
            pill.layer.borderWidth = 0.5
            pill.addSubview(content)
            NSLayoutConstraint.activate([
                pill.heightAnchor.constraint(equalToConstant: height),
                pill.widthAnchor.constraint(greaterThanOrEqualToConstant: minWidth),
                content.leadingAnchor.constraint(equalTo: pill.leadingAnchor, constant: horizontalInset),
                content.trailingAnchor.constraint(equalTo: pill.trailingAnchor, constant: -horizontalInset),
                content.topAnchor.constraint(equalTo: pill.topAnchor),
                content.bottomAnchor.constraint(equalTo: pill.bottomAnchor),
            ])
            return (pill, nil)
        }
    }
}

/// Expandable multi-line composer bar that rides above the software keyboard on both iPhone and iPad.
/// Submits via `sendTerminalPaste` (preserving bracketed paste and unsafe-paste confirmation)
/// before sending Enter.
struct IOSComposerBar: View {
    let onSubmitPaste: (String) -> Void
    let onClose: () -> Void
    var onFocusChange: ((Bool) -> Void)? = nil

    @State private var composerText = ""
    @FocusState private var isFocused: Bool

    var body: some View {
        HStack(alignment: .bottom, spacing: 8) {
            Button {
                isFocused = false
                onFocusChange?(false)
                onClose()
            } label: {
                Image(systemName: "chevron.down")
                    .font(.system(size: 14, weight: .semibold))
                    .foregroundStyle(Color.white.opacity(0.75))
                    .frame(width: 28, height: 34)
                    .contentShape(Rectangle())
            }
            .buttonStyle(.plain)
            .padding(.leading, 8)
            .padding(.bottom, 2)
            .accessibilityLabel("Close Composer")

            TextField("Message or command…", text: $composerText, axis: .vertical)
                .focused($isFocused)
                .lineLimit(1...5)
                .font(.system(size: 15))
                .foregroundStyle(.white)
                .textInputAutocapitalization(.never)
                .autocorrectionDisabled()
                .padding(.vertical, 8)

            Button {
                submit()
            } label: {
                Image(systemName: "arrow.up.circle.fill")
                    .font(.system(size: 26))
                    .foregroundStyle(composerText.isEmpty ? Color.white.opacity(0.35) : Color(koreHex: KorePalette.ctaFill))
                    .padding(6)
            }
            .buttonStyle(.plain)
            .disabled(composerText.isEmpty)
            .accessibilityLabel("Send")
        }
        .koreGlassSurface(.regular, in: RoundedRectangle(cornerRadius: 20, style: .continuous))
        .padding(.horizontal, 12)
        .padding(.bottom, 8)
        .environment(\.colorScheme, .dark)
        .onChange(of: isFocused) { _, focused in
            onFocusChange?(focused)
        }
        .onAppear {
            onFocusChange?(true)
            DispatchQueue.main.async {
                isFocused = true
            }
        }
        .onDisappear {
            onFocusChange?(false)
        }
    }

    private func submit() {
        let payload = composerText
        guard !payload.isEmpty else { return }
        composerText = ""
        onSubmitPaste(payload)
    }
}

/// SwiftUI Liquid Glass key accessory row for compact terminals and narrow-column iPad pager
/// (used when toggled from the bottom dock or when a hardware keyboard suppresses the software keyboard).
/// Shares the scene's `IOSStickyModifierState` with the UIKit accessory and terminal input view.
struct IOSKeyboardKeyRowBar: View {
    @Environment(\.colorScheme) private var colorScheme
    @ObservedObject var sticky: IOSStickyModifierState
    @Binding var composerExpanded: Bool
    let onKey: (KoreKeyEvent) -> Void
    var onPaste: (() -> Void)? = nil
    let onDismiss: () -> Void

    @Namespace private var rowNS
    @State private var altLatched = false

    private var keyForeground: Color {
        colorScheme == .dark ? .white : Color(koreHex: KorePalette.textPrimaryLight)
    }

    var body: some View {
        KoreGlassContainer(spacing: 6) {
            ScrollView(.horizontal, showsIndicators: false) {
                HStack(spacing: 6) {
                    keyPill("Esc", id: "esc") {
                        sendWithSticky(.escape)
                    }
                    keyPill("Tab", id: "tab") {
                        sendWithSticky(.tab)
                    }

                    Button {
                        withAnimation(.spring(response: 0.22, dampingFraction: 0.85)) {
                            sticky.toggleCtrl()
                        }
                    } label: {
                        Text("Ctrl")
                            .font(.system(size: 13, weight: .semibold))
                            .foregroundStyle(sticky.isCtrlLatched ? Color.white : keyForeground)
                            .padding(.horizontal, 10)
                            .frame(minWidth: 38, minHeight: 34)
                            .contentShape(Capsule())
                    }
                    .buttonStyle(.plain)
                    .koreGlassSurface(
                        sticky.isCtrlLatched ? .tinted(Color(koreHex: KorePalette.ctaFill), interactive: true) : .interactive(),
                        in: .capsule
                    )
                    .koreGlassID("ctrl", in: rowNS)
                    .accessibilityLabel("Control Modifier")

                    Button {
                        withAnimation(.spring(response: 0.22, dampingFraction: 0.85)) {
                            altLatched.toggle()
                        }
                    } label: {
                        Text("Alt")
                            .font(.system(size: 13, weight: .semibold))
                            .foregroundStyle(altLatched ? Color.white : keyForeground)
                            .padding(.horizontal, 10)
                            .frame(minWidth: 38, minHeight: 34)
                            .contentShape(Capsule())
                    }
                    .buttonStyle(.plain)
                    .koreGlassSurface(
                        altLatched ? .tinted(Color(koreHex: KorePalette.ctaFill), interactive: true) : .interactive(),
                        in: .capsule
                    )
                    .koreGlassID("alt", in: rowNS)
                    .accessibilityLabel("Alt Modifier")

                    keyPill("⌃C", id: "ctrl-c") {
                        sticky.clear()
                        altLatched = false
                        onKey(KoreKeyEvent(key: .c, modifiers: .control, text: "c"))
                    }

                    // Arrow keys: ← ↓ ↑ → (spec §2.3)
                    symbolPill("arrow.left", id: "left", label: "Left Arrow") {
                        sendWithSticky(.arrowLeft)
                    }
                    symbolPill("arrow.down", id: "down", label: "Down Arrow") {
                        sendWithSticky(.arrowDown)
                    }
                    symbolPill("arrow.up", id: "up", label: "Up Arrow") {
                        sendWithSticky(.arrowUp)
                    }
                    symbolPill("arrow.right", id: "right", label: "Right Arrow") {
                        sendWithSticky(.arrowRight)
                    }

                    if let onPaste {
                        symbolPill("doc.on.clipboard", id: "paste", label: "Paste") {
                            onPaste()
                        }
                    }

                    symbolPill(
                        composerExpanded ? "chevron.down" : "text.bubble",
                        id: "composer",
                        label: composerExpanded ? "Hide Composer" : "Open Composer"
                    ) {
                        withAnimation(.spring(response: 0.26, dampingFraction: 0.86)) {
                            composerExpanded.toggle()
                        }
                    }

                    symbolPill("keyboard.chevron.compact.down", id: "dismiss", label: "Close Key Row") {
                        onDismiss()
                    }
                }
                .padding(.horizontal, 12)
            }
        }
        .simultaneousGesture(
            DragGesture(minimumDistance: 16)
                .onEnded { value in
                    guard abs(value.translation.height) > abs(value.translation.width) else { return }
                    if value.translation.height < -24 {
                        withAnimation(.spring(response: 0.26, dampingFraction: 0.86)) {
                            composerExpanded = true
                        }
                    } else if value.translation.height > 24 && composerExpanded {
                        withAnimation(.spring(response: 0.26, dampingFraction: 0.86)) {
                            composerExpanded = false
                        }
                    }
                }
        )
        .padding(.bottom, 10)
    }

    private func sendWithSticky(_ key: KorePhysicalKey) {
        var mods: KoreKeyModifiers = sticky.consumeCtrl() ? .control : []
        if altLatched {
            mods.insert(.option)
            altLatched = false
        }
        onKey(KoreKeyEvent(key: key, modifiers: mods))
    }

    private func keyPill(_ title: String, id: String, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Text(title)
                .font(.system(size: 13, weight: .medium))
                .foregroundStyle(keyForeground)
                .padding(.horizontal, 10)
                .frame(minWidth: 38, minHeight: 34)
                .contentShape(Capsule())
        }
        .buttonStyle(.plain)
        .koreGlassSurface(.interactive(), in: .capsule)
        .koreGlassID(id, in: rowNS)
    }

    private func symbolPill(_ symbol: String, id: String, label: String, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Image(systemName: symbol)
                .font(.system(size: 13, weight: .semibold))
                .foregroundStyle(keyForeground)
                .frame(width: 34, height: 34)
                .contentShape(Capsule())
        }
        .buttonStyle(.plain)
        .koreGlassSurface(.interactive(), in: .capsule)
        .koreGlassID(id, in: rowNS)
        .accessibilityLabel(label)
    }
}

/// Shared bottom floating Liquid Glass Pane-Switcher Dock used on iPhone full-screen
/// terminals and on iPad windows whose split layout falls below the 40-column minimum.
struct IOSPaneSwitcherDock: View {
    @EnvironmentObject private var model: WorkspaceModel
    @Environment(\.colorScheme) private var colorScheme
    let paneIDs: [String]
    let activeBlockID: String
    let isBusy: Bool
    let onSelectPane: (String) -> Void
    let onAddPane: () -> Void
    let onShowKeyRow: () -> Void

    @Namespace private var dockNS

    private var activeForeground: Color {
        colorScheme == .dark ? .white : Color(koreHex: KorePalette.textPrimaryLight)
    }

    private var inactiveForeground: Color {
        colorScheme == .dark ? Color.white.opacity(0.60) : Color(koreHex: KorePalette.textSecondaryLight)
    }

    private var activePillFill: Color {
        colorScheme == .dark ? Color.white.opacity(0.26) : Color.black.opacity(0.11)
    }

    var body: some View {
        KoreGlassContainer(spacing: 10) {
            HStack(spacing: 10) {
                HStack(spacing: 2) {
                    ForEach(paneIDs, id: \.self) { id in
                        let isActive = id == activeBlockID
                        let block = model.block(id)
                        let kind = IOSProgramKind(block: block)
                        let isFloating = block?.layerKind == .floating
                        Button {
                            withAnimation(.spring(response: 0.28, dampingFraction: 0.85)) {
                                onSelectPane(id)
                            }
                        } label: {
                            HStack(spacing: 4) {
                                if isFloating {
                                    Image(systemName: "square.stack.3d.up.fill")
                                        .font(.system(size: 10, weight: .semibold))
                                        .foregroundStyle(Color(koreHex: KorePalette.accent))
                                }
                                Image(systemName: kind.dockSymbolName)
                                    .font(.system(size: 13, weight: isActive ? .semibold : .regular))
                                    .foregroundStyle(isActive ? activeForeground : inactiveForeground)
                            }
                            .padding(.horizontal, isFloating ? 9 : 11)
                            .frame(minWidth: 38, minHeight: 28, maxHeight: 28)
                            .background {
                                if isActive {
                                    Capsule()
                                        .fill(activePillFill)
                                        .matchedGeometryEffect(id: "active-pane-pill", in: dockNS)
                                }
                            }
                            .contentShape(Capsule())
                        }
                        .buttonStyle(.plain)
                        .accessibilityLabel(IOSBlockPresentation.displayTitle(block, fallback: id))
                    }
                }
                .padding(3)
                .frame(height: 34)
                .koreGlassSurface(.regular, in: .capsule)
                .koreGlassID("pane-strip", in: dockNS)

                Button(action: onAddPane) {
                    Image(systemName: "plus")
                        .font(.system(size: 15, weight: .semibold))
                        .foregroundStyle(activeForeground)
                        .frame(width: 34, height: 34)
                        .contentShape(Circle())
                }
                .buttonStyle(.plain)
                .koreGlassSurface(.interactive(), in: .circle)
                .koreGlassID("add-pane", in: dockNS)
                .disabled(isBusy)
                .accessibilityLabel("Add Pane")

                Button(action: onShowKeyRow) {
                    Image(systemName: "keyboard")
                        .font(.system(size: 14, weight: .medium))
                        .foregroundStyle(activeForeground)
                        .frame(width: 34, height: 34)
                        .contentShape(Circle())
                }
                .buttonStyle(.plain)
                .koreGlassSurface(.interactive(), in: .circle)
                .koreGlassID("key-row", in: dockNS)
                .accessibilityLabel("Show Key Row")
            }
        }
    }
}

/// Notification posted when the user swipes up on the UIKit input accessory row to open the composer.
/// The notification's `object` is the originating `UIWindowScene` (when available).
extension Notification.Name {
    static let koreIOSOpenComposer = Notification.Name("koreIOSOpenComposer")
}
#endif
