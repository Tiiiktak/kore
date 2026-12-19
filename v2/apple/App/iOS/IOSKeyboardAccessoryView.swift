#if os(iOS)
import UIKit
import SwiftUI
import KoreDesign
import KoreTerminalCore

/// Native UIKit `UIInputView` (`inputAccessoryView`) docked directly above the iOS software
/// keyboard, built with official iOS 26 `UIGlassContainerEffect` and `UIGlassEffect`
/// (with opaque fallback when Reduce Transparency is enabled).
///
/// Keys: Esc, Tab, sticky Ctrl, Ctrl-C, ←, ↓, ↑, →, Paste, and Keyboard Dismiss.
/// All keys route through `onKey` (`model.sendTerminalKey`) or `onText` (`model.sendTerminalText`).
@MainActor
final class IOSTerminalInputAccessoryView: UIInputView {
    var onKey: ((KoreKeyEvent) -> Void)?
    var onText: ((String) -> Void)?
    var onPaste: (() -> Void)?
    var onDismissKeyboard: (() -> Void)?
    var onSwipeUpComposer: (() -> Void)?
    var onCtrlToggle: ((Bool) -> Void)?

    private var ctrlButton: UIButton?
    private var ctrlGlassView: UIVisualEffectView?
    private(set) var isCtrlLatched: Bool = false {
        didSet { updateCtrlAppearance() }
    }

    init() {
        super.init(frame: CGRect(x: 0, y: 0, width: 390, height: 48), inputViewStyle: .keyboard)
        allowsSelfSizing = true
        backgroundColor = .clear
        overrideUserInterfaceStyle = .dark
        buildLayout()
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("init(coder:) has not been implemented")
    }

    override var intrinsicContentSize: CGSize {
        CGSize(width: UIView.noIntrinsicMetric, height: 48)
    }

    func setCtrlLatched(_ latched: Bool) {
        guard isCtrlLatched != latched else { return }
        isCtrlLatched = latched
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
            self?.sendKey(KoreKeyEvent(key: .escape))
        })
        stack.addArrangedSubview(makeKeyPill(title: "Tab", minWidth: 44) { [weak self] in
            self?.sendKey(KoreKeyEvent(key: .tab))
        })

        let (ctrlView, ctrlBtn, ctrlGlass) = makeCtrlPill()
        ctrlButton = ctrlBtn
        ctrlGlassView = ctrlGlass
        stack.addArrangedSubview(ctrlView)

        stack.addArrangedSubview(makeKeyPill(title: "⌃C", minWidth: 44) { [weak self] in
            self?.sendKey(KoreKeyEvent(key: .c, modifiers: .control, text: "c"))
        })

        // Arrows cluster: ← ↓ ↑ → (matches rex-ios-ui-spec §2.3)
        stack.addArrangedSubview(makeKeyPill(symbol: "arrow.left", label: "Left Arrow") { [weak self] in
            self?.sendKey(KoreKeyEvent(key: .arrowLeft, modifiers: self?.activeModifiers ?? []))
        })
        stack.addArrangedSubview(makeKeyPill(symbol: "arrow.down", label: "Down Arrow") { [weak self] in
            self?.sendKey(KoreKeyEvent(key: .arrowDown, modifiers: self?.activeModifiers ?? []))
        })
        stack.addArrangedSubview(makeKeyPill(symbol: "arrow.up", label: "Up Arrow") { [weak self] in
            self?.sendKey(KoreKeyEvent(key: .arrowUp, modifiers: self?.activeModifiers ?? []))
        })
        stack.addArrangedSubview(makeKeyPill(symbol: "arrow.right", label: "Right Arrow") { [weak self] in
            self?.sendKey(KoreKeyEvent(key: .arrowRight, modifiers: self?.activeModifiers ?? []))
        })

        stack.addArrangedSubview(makeKeyPill(symbol: "doc.on.clipboard", label: "Paste") { [weak self] in
            self?.onPaste?()
        })
        stack.addArrangedSubview(makeKeyPill(symbol: "keyboard.chevron.compact.down", label: "Hide Keyboard") { [weak self] in
            self?.onDismissKeyboard?()
        })

        // Swipe up on the accessory row expands the multi-line prompt composer (spec §2.3).
        let swipeUp = UISwipeGestureRecognizer(target: self, action: #selector(handleSwipeUp))
        swipeUp.direction = .up
        containerEffectView.addGestureRecognizer(swipeUp)
    }

    private var activeModifiers: KoreKeyModifiers {
        isCtrlLatched ? .control : []
    }

    private func sendKey(_ event: KoreKeyEvent) {
        onKey?(event)
        if isCtrlLatched {
            isCtrlLatched = false
            onCtrlToggle?(false)
        }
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
            guard let self else { return }
            self.isCtrlLatched.toggle()
            self.onCtrlToggle?(self.isCtrlLatched)
        }, for: .touchUpInside)
        let (wrapper, glassView) = wrapInGlassPill(button: button, minWidth: 46)
        return (wrapper, button, glassView)
    }

    private func updateCtrlAppearance() {
        if let ctrlGlassView {
            let effect = UIGlassEffect(style: .regular)
            effect.isInteractive = true
            effect.tintColor = isCtrlLatched ? UIColor(red: 0, green: 0.40, blue: 1.0, alpha: 0.9) : nil
            ctrlGlassView.effect = effect
        } else if let button = ctrlButton {
            button.superview?.backgroundColor = isCtrlLatched
                ? UIColor(red: 0, green: 0.40, blue: 1.0, alpha: 1)
                : UIColor(white: 0.20, alpha: 1)
        }
        ctrlButton?.accessibilityTraits = isCtrlLatched ? [.button, .selected] : [.button]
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
        return wrapInGlassPill(button: button, minWidth: minWidth).0
    }

    private func wrapInGlassPill(button: UIButton, minWidth: CGFloat) -> (UIView, UIVisualEffectView?) {
        let height: CGFloat = 34
        if !UIAccessibility.isReduceTransparencyEnabled {
            let glass = UIGlassEffect(style: .regular)
            glass.isInteractive = true
            let pill = UIVisualEffectView(effect: glass)
            pill.translatesAutoresizingMaskIntoConstraints = false
            pill.layer.cornerRadius = height / 2
            pill.clipsToBounds = true
            pill.contentView.addSubview(button)
            NSLayoutConstraint.activate([
                pill.heightAnchor.constraint(equalToConstant: height),
                pill.widthAnchor.constraint(greaterThanOrEqualToConstant: minWidth),
                button.leadingAnchor.constraint(equalTo: pill.contentView.leadingAnchor, constant: 10),
                button.trailingAnchor.constraint(equalTo: pill.contentView.trailingAnchor, constant: -10),
                button.topAnchor.constraint(equalTo: pill.contentView.topAnchor),
                button.bottomAnchor.constraint(equalTo: pill.contentView.bottomAnchor),
            ])
            return (pill, pill)
        } else {
            let pill = UIView()
            pill.translatesAutoresizingMaskIntoConstraints = false
            pill.backgroundColor = UIColor(white: 0.20, alpha: 1)
            pill.layer.cornerRadius = height / 2
            pill.layer.borderColor = UIColor.white.withAlphaComponent(0.14).cgColor
            pill.layer.borderWidth = 0.5
            pill.addSubview(button)
            NSLayoutConstraint.activate([
                pill.heightAnchor.constraint(equalToConstant: height),
                pill.widthAnchor.constraint(greaterThanOrEqualToConstant: minWidth),
                button.leadingAnchor.constraint(equalTo: pill.leadingAnchor, constant: 10),
                button.trailingAnchor.constraint(equalTo: pill.trailingAnchor, constant: -10),
                button.topAnchor.constraint(equalTo: pill.topAnchor),
                button.bottomAnchor.constraint(equalTo: pill.bottomAnchor),
            ])
            return (pill, nil)
        }
    }
}

/// SwiftUI Liquid Glass key accessory row & expandable composer bar for compact terminals
/// (used when toggled from the bottom dock or when a hardware keyboard suppresses the software keyboard).
struct IOSKeyboardKeyRowBar: View {
    let onKey: (KoreKeyEvent) -> Void
    let onSendText: (String) -> Void
    let onDismiss: () -> Void

    @State private var ctrlLatched = false
    @State private var composerExpanded = false
    @State private var composerText = ""
    @Namespace private var rowNS

    var body: some View {
        VStack(spacing: 8) {
            if composerExpanded {
                composerBar
                    .transition(.move(edge: .bottom).combined(with: .opacity))
            }

            KoreGlassContainer(spacing: 6) {
                ScrollView(.horizontal, showsIndicators: false) {
                    HStack(spacing: 6) {
                        keyPill("Esc", id: "esc") {
                            send(KoreKeyEvent(key: .escape))
                        }
                        keyPill("Tab", id: "tab") {
                            send(KoreKeyEvent(key: .tab))
                        }

                        Button {
                            withAnimation(.spring(response: 0.22, dampingFraction: 0.85)) {
                                ctrlLatched.toggle()
                            }
                        } label: {
                            Text("Ctrl")
                                .font(.system(size: 13, weight: .semibold))
                                .foregroundStyle(.white)
                                .padding(.horizontal, 10)
                                .frame(minWidth: 38, minHeight: 34)
                                .contentShape(Capsule())
                        }
                        .buttonStyle(.plain)
                        .koreGlassSurface(
                            ctrlLatched ? .tinted(Color(koreHex: KorePalette.ctaFill), interactive: true) : .interactive(),
                            in: .capsule
                        )
                        .koreGlassID("ctrl", in: rowNS)
                        .accessibilityLabel("Control Modifier")

                        keyPill("⌃C", id: "ctrl-c") {
                            send(KoreKeyEvent(key: .c, modifiers: .control, text: "c"))
                        }

                        // Arrow keys: ← ↓ ↑ → (spec §2.3)
                        symbolPill("arrow.left", id: "left", label: "Left Arrow") {
                            send(KoreKeyEvent(key: .arrowLeft, modifiers: ctrlLatched ? .control : []))
                        }
                        symbolPill("arrow.down", id: "down", label: "Down Arrow") {
                            send(KoreKeyEvent(key: .arrowDown, modifiers: ctrlLatched ? .control : []))
                        }
                        symbolPill("arrow.up", id: "up", label: "Up Arrow") {
                            send(KoreKeyEvent(key: .arrowUp, modifiers: ctrlLatched ? .control : []))
                        }
                        symbolPill("arrow.right", id: "right", label: "Right Arrow") {
                            send(KoreKeyEvent(key: .arrowRight, modifiers: ctrlLatched ? .control : []))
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
            .gesture(
                DragGesture(minimumDistance: 16)
                    .onEnded { value in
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
        }
        .padding(.bottom, 10)
    }

    private var composerBar: some View {
        HStack(alignment: .bottom, spacing: 8) {
            TextField("Message or command…", text: $composerText, axis: .vertical)
                .lineLimit(1...4)
                .font(.system(size: 15))
                .foregroundStyle(.white)
                .textInputAutocapitalization(.never)
                .autocorrectionDisabled()
                .padding(.vertical, 8)
                .padding(.leading, 14)

            Button {
                submitComposer()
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
    }

    private func submitComposer() {
        let payload = composerText
        guard !payload.isEmpty else { return }
        onSendText(payload)
        onKey(KoreKeyEvent(key: .enter))
        composerText = ""
    }

    private func send(_ event: KoreKeyEvent) {
        onKey(event)
        if ctrlLatched {
            ctrlLatched = false
        }
    }

    private func keyPill(_ title: String, id: String, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Text(title)
                .font(.system(size: 13, weight: .medium))
                .foregroundStyle(.white)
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
                .foregroundStyle(.white)
                .frame(width: 34, height: 34)
                .contentShape(Capsule())
        }
        .buttonStyle(.plain)
        .koreGlassSurface(.interactive(), in: .capsule)
        .koreGlassID(id, in: rowNS)
        .accessibilityLabel(label)
    }
}

/// Notification posted when the user swipes up on the UIKit input accessory row to open the composer.
extension Notification.Name {
    static let koreIOSOpenComposer = Notification.Name("koreIOSOpenComposer")
}
#endif
