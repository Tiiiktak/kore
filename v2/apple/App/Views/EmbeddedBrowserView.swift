import SwiftUI
import WebKit
import KoreDesign
import KoreProtocol
#if canImport(AppKit)
import AppKit
#elseif canImport(UIKit)
import UIKit
#endif

// MARK: - Daemon Listening Port Model (matches `/api/v2/ports`)

private struct KoreBrowserPortInfo: Codable, Identifiable, Hashable, Sendable {
    let port: UInt16
    let bind: String?
    let host: String?
    let process: String?
    let pid: UInt32?

    var id: String { "\(bind ?? ""):\(port)" }
}

// MARK: - Embedded Browser Controller (macOS & iOS WKWebView)

@MainActor
final class KoreEmbeddedBrowserController: NSObject, ObservableObject {
    @Published var currentURLString: String = ""
    @Published var pageTitle: String = ""
    @Published var isLoading: Bool = false
    @Published var estimatedProgress: Double = 0
    @Published var canGoBack: Bool = false
    @Published var canGoForward: Bool = false
    @Published var loadError: String?
    @Published var hasLoadedOnce: Bool = false

    let webView: WKWebView
    var tlsPin: KoreTLSPin?
    private var lastRequestedURL: URL?
    private var observations: [NSKeyValueObservation] = []

    override init() {
        let config = WKWebViewConfiguration()
        config.defaultWebpagePreferences.allowsContentJavaScript = true
        #if os(iOS)
        config.allowsInlineMediaPlayback = true
        #endif
        self.webView = WKWebView(frame: .zero, configuration: config)
        super.init()
        #if os(macOS) || os(iOS)
        webView.allowsBackForwardNavigationGestures = true
        #endif
        attachIfNeeded()
    }

    deinit {
        observations.forEach { $0.invalidate() }
    }

    func attachIfNeeded() {
        webView.navigationDelegate = self
        webView.uiDelegate = self
        guard observations.isEmpty else { return }
        observations = [
            webView.observe(\.estimatedProgress, options: [.new]) { [weak self] view, _ in
                Task { @MainActor in
                    self?.estimatedProgress = view.estimatedProgress
                }
            },
            webView.observe(\.isLoading, options: [.new]) { [weak self] view, _ in
                Task { @MainActor in
                    self?.isLoading = view.isLoading
                }
            },
            webView.observe(\.canGoBack, options: [.new]) { [weak self] view, _ in
                Task { @MainActor in
                    self?.canGoBack = view.canGoBack
                }
            },
            webView.observe(\.canGoForward, options: [.new]) { [weak self] view, _ in
                Task { @MainActor in
                    self?.canGoForward = view.canGoForward
                }
            },
            webView.observe(\.title, options: [.new]) { [weak self] view, _ in
                Task { @MainActor in
                    self?.pageTitle = view.title ?? ""
                }
            },
            webView.observe(\.url, options: [.new]) { [weak self] view, _ in
                Task { @MainActor in
                    if let url = view.url?.absoluteString, !url.isEmpty {
                        self?.currentURLString = url
                    }
                }
            }
        ]
    }

    func tearDown() {
        webView.stopLoading()
        webView.navigationDelegate = nil
        webView.uiDelegate = nil
        observations.forEach { $0.invalidate() }
        observations.removeAll()
    }

    func load(url: URL) {
        loadError = nil
        hasLoadedOnce = true
        lastRequestedURL = url
        var request = URLRequest(url: url)
        request.cachePolicy = .useProtocolCachePolicy
        webView.load(request)
    }

    func goBack() {
        loadError = nil
        if webView.canGoBack { webView.goBack() }
    }

    func goForward() {
        loadError = nil
        if webView.canGoForward { webView.goForward() }
    }

    func reloadOrStop() {
        if isLoading {
            webView.stopLoading()
        } else {
            retry()
        }
    }

    func retry() {
        loadError = nil
        if webView.url != nil {
            webView.reload()
        } else if let lastRequestedURL {
            webView.load(URLRequest(url: lastRequestedURL))
        }
    }
}

extension KoreEmbeddedBrowserController: WKNavigationDelegate, WKUIDelegate {
    nonisolated func webView(_ webView: WKWebView, didStartProvisionalNavigation navigation: WKNavigation!) {
        Task { @MainActor in
            self.loadError = nil
            self.hasLoadedOnce = true
        }
    }

    nonisolated func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        Task { @MainActor in
            self.loadError = nil
        }
    }

    nonisolated func webView(_ webView: WKWebView, didFail navigation: WKNavigation!, withError error: Error) {
        handleFailure(error)
    }

    nonisolated func webView(_ webView: WKWebView, didFailProvisionalNavigation navigation: WKNavigation!, withError error: Error) {
        handleFailure(error)
    }

    private nonisolated func handleFailure(_ error: Error) {
        let nsError = error as NSError
        // Ignore user-cancelled navigations and WebKit frame load interruptions.
        if nsError.domain == NSURLErrorDomain && nsError.code == NSURLErrorCancelled { return }
        if nsError.domain == "WebKitErrorDomain" && nsError.code == 102 { return }
        Task { @MainActor in
            self.loadError = error.localizedDescription
        }
    }

    nonisolated func webView(
        _ webView: WKWebView,
        didReceive challenge: URLAuthenticationChallenge,
        completionHandler: @escaping (URLSession.AuthChallengeDisposition, URLCredential?) -> Void
    ) {
        guard challenge.protectionSpace.authenticationMethod == NSURLAuthenticationMethodServerTrust,
              let serverTrust = challenge.protectionSpace.serverTrust else {
            completionHandler(.performDefaultHandling, nil)
            return
        }
        Task { @MainActor in
            if let pin = self.tlsPin, KoreTLSVerifier.matches(trust: serverTrust, pin: pin) {
                completionHandler(.useCredential, URLCredential(trust: serverTrust))
            } else {
                completionHandler(.performDefaultHandling, nil)
            }
        }
    }

    func webView(
        _ webView: WKWebView,
        createWebViewWith configuration: WKWebViewConfiguration,
        for navigationAction: WKNavigationAction,
        windowFeatures: WKWindowFeatures
    ) -> WKWebView? {
        if navigationAction.targetFrame == nil, let url = navigationAction.request.url {
            webView.load(URLRequest(url: url))
        }
        return nil
    }
}

// MARK: - Platform WKWebView Representable

#if os(macOS)
private struct KoreWKWebViewContainer: NSViewRepresentable {
    let webView: WKWebView

    func makeNSView(context: Context) -> WKWebView {
        webView
    }

    func updateNSView(_ nsView: WKWebView, context: Context) {}
}
#elseif os(iOS)
private struct KoreWKWebViewContainer: UIViewRepresentable {
    let webView: WKWebView

    func makeUIView(context: Context) -> WKWebView {
        webView
    }

    func updateUIView(_ uiView: WKWebView, context: Context) {}
}
#endif

// MARK: - Embedded Browser View (macOS 15+ & iOS 26+ Liquid Glass)

struct EmbeddedBrowserView: View {
    @EnvironmentObject private var model: WorkspaceModel
    @Environment(\.koreTheme) private var theme
    @Environment(\.colorScheme) private var colorScheme
    @Environment(\.openURL) private var openURL
    #if os(macOS)
    @Environment(\.shellTitlebarReserve) private var titlebarReserve
    #endif

    var initialURL: String = ""
    var nodeIP: String = ""
    var embeddedInPane: Bool = false
    var onURLChanged: ((String) -> Void)? = nil
    var onClose: (() -> Void)? = nil
    var onShowSidebar: (() -> Void)? = nil

    @StateObject private var controller = KoreEmbeddedBrowserController()
    @State private var addressText: String = ""
    @State private var activeDisplayURL: String = ""
    @State private var useDaemonProxy: Bool = false
    @State private var wviewTicket: String?
    @State private var loadingTicket: Bool = false
    @State private var discoveredPorts: [KoreBrowserPortInfo] = []
    @State private var containerWidth: CGFloat = 900
    @State private var lastReportedURL: String? = nil
    @FocusState private var addressFocused: Bool

    private var compactProxyLabel: Bool { containerWidth < 580 }
    private var ultraCompactWidth: Bool { containerWidth < 430 }

    private static let quickDevPorts: [UInt16] = [3000, 5173, 8000, 8080, 8427]

    private var activeEndpoint: KoreEndpoint? {
        if let ep = model.activeEndpoint { return ep }
        let raw = model.address.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !raw.isEmpty,
              let url = URL(string: raw.contains("://") ? raw : "http://\(raw)") else {
            return nil
        }
        return try? KoreEndpoint(
            baseURL: url,
            token: model.token,
            tlsPin: model.tlsPin,
            relayHostID: model.relayHostID
        )
    }

    private var isRemoteDaemon: Bool {
        guard let host = activeEndpoint?.baseURL.host?.lowercased() else { return false }
        return !["127.0.0.1", "localhost", "::1"].contains(host) || activeEndpoint?.relayHostID != nil
    }

    private var externalURL: URL? {
        let candidate = !activeDisplayURL.isEmpty ? activeDisplayURL : Self.normalizeTargetURL(addressText)
        return URL(string: candidate)
    }

    var body: some View {
        VStack(spacing: 0) {
            #if os(macOS)
            let topPad: CGFloat = embeddedInPane ? 8 : (titlebarReserve > 0 ? 44 : 10)
            #else
            let topPad: CGFloat = embeddedInPane ? 6 : 10
            #endif
            VStack(spacing: 8) {
                topGlassToolbar
                quickPortPillsBar
            }
            .padding(.horizontal, 12)
            .padding(.top, topPad)
            .padding(.bottom, 8)

            // Thin animated loading progress bar
            progressBar

            // Clean error banner if navigation failed
            if let errorMsg = controller.loadError {
                errorBanner(message: errorMsg)
                    .padding(.horizontal, 12)
                    .padding(.vertical, 8)
                    .transition(.move(edge: .top).combined(with: .opacity))
            }

            // Liquid Glass framed WKWebView card
            ZStack {
                if controller.hasLoadedOnce {
                    KoreWKWebViewContainer(webView: controller.webView)
                        .clipShape(RoundedRectangle(cornerRadius: 14, style: .continuous))
                } else {
                    emptyBrowserState
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .background(
                theme.cardBackground.opacity(colorScheme == .dark ? 0.72 : 0.90),
                in: RoundedRectangle(cornerRadius: 14, style: .continuous)
            )
            .overlay(
                RoundedRectangle(cornerRadius: 14, style: .continuous)
                    .strokeBorder(theme.divider, lineWidth: 0.6)
            )
            .padding(.horizontal, 12)
            .padding(.bottom, 12)
        }
        .background(theme.canvasBackground)
        .onGeometryChange(for: CGFloat.self) { $0.size.width } action: { w in
            if w > 0 { containerWidth = w }
        }
        .onAppear {
            controller.attachIfNeeded()
            controller.tlsPin = activeEndpoint?.tlsPin
            useDaemonProxy = isRemoteDaemon
            if !initialURL.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
                let normalizedInit = Self.normalizeTargetURL(initialURL)
                lastReportedURL = normalizedInit
                addressText = initialURL
                navigate(to: initialURL, reportChange: false)
            }
        }
        .task(id: model.activeHostID) {
            wviewTicket = nil
            controller.tlsPin = activeEndpoint?.tlsPin
            useDaemonProxy = isRemoteDaemon
            await refreshDaemonPorts()
        }
        .onDisappear {
            controller.tearDown()
        }
        .onChange(of: controller.currentURLString) { _, newURL in
            guard !addressFocused, !newURL.isEmpty else { return }
            if !newURL.contains("/api/v2/wview/") {
                addressText = newURL
                activeDisplayURL = newURL
                if lastReportedURL != newURL {
                    lastReportedURL = newURL
                    onURLChanged?(newURL)
                }
            }
        }
    }

    // MARK: - Top Liquid Glass Toolbar

    @ViewBuilder
    private var topGlassToolbar: some View {
        let btnSize: CGFloat = ultraCompactWidth ? 26 : 28
        HStack(spacing: ultraCompactWidth ? 5 : 8) {
            if let onShowSidebar {
                Button(action: onShowSidebar) {
                    Image(systemName: "sidebar.left")
                        .font(.system(size: 12.5, weight: .semibold))
                        .frame(width: btnSize, height: btnSize)
                        .background(ShellColors.chromeControl(colorScheme), in: Circle())
                        .contentShape(Circle())
                }
                .buttonStyle(.plain)
                .foregroundStyle(theme.primaryText)
                .help(ShellL10n.tr("browser.sidebar.show"))
            }

            // Navigation buttons cluster
            HStack(spacing: ultraCompactWidth ? 3 : 4) {
                Button {
                    controller.goBack()
                } label: {
                    Image(systemName: "chevron.left")
                        .font(.system(size: 12, weight: .semibold))
                        .frame(width: btnSize, height: btnSize)
                        .background(ShellColors.chromeControl(colorScheme), in: Circle())
                        .contentShape(Circle())
                }
                .buttonStyle(.plain)
                .foregroundStyle(controller.canGoBack ? theme.primaryText : theme.tertiaryText.opacity(0.45))
                .disabled(!controller.canGoBack)
                .help(ShellL10n.tr("browser.back"))

                if !ultraCompactWidth || controller.canGoForward {
                    Button {
                        controller.goForward()
                    } label: {
                        Image(systemName: "chevron.right")
                            .font(.system(size: 12, weight: .semibold))
                            .frame(width: btnSize, height: btnSize)
                            .background(ShellColors.chromeControl(colorScheme), in: Circle())
                            .contentShape(Circle())
                    }
                    .buttonStyle(.plain)
                    .foregroundStyle(controller.canGoForward ? theme.primaryText : theme.tertiaryText.opacity(0.45))
                    .disabled(!controller.canGoForward)
                    .help(ShellL10n.tr("browser.forward"))
                }

                Button {
                    controller.reloadOrStop()
                } label: {
                    Image(systemName: controller.isLoading ? "xmark" : "arrow.clockwise")
                        .font(.system(size: 12, weight: .semibold))
                        .frame(width: btnSize, height: btnSize)
                        .background(ShellColors.chromeControl(colorScheme), in: Circle())
                        .contentShape(Circle())
                }
                .buttonStyle(.plain)
                .foregroundStyle(theme.primaryText)
                .help(controller.isLoading ? ShellL10n.tr("browser.stop") : ShellL10n.tr("browser.reload"))
            }
            .fixedSize(horizontal: true, vertical: false)

            // Calm Inset URL Bar
            HStack(spacing: ultraCompactWidth ? 5 : 7) {
                Image(systemName: activeDisplayURL.hasPrefix("https://") ? "lock.fill" : "globe")
                    .font(.system(size: 11.5, weight: .medium))
                    .foregroundStyle(activeDisplayURL.hasPrefix("https://") ? Color.green : theme.tertiaryText)

                TextField(ShellL10n.tr("browser.url.placeholder"), text: $addressText)
                    .textFieldStyle(.plain)
                    .font(.system(size: 12, design: .monospaced))
                    .foregroundStyle(theme.primaryText)
                    .focused($addressFocused)
                    #if os(iOS)
                    .keyboardType(.URL)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled(true)
                    #endif
                    .onSubmit {
                        navigate(to: addressText)
                    }

                if !addressText.isEmpty && addressFocused {
                    Button {
                        addressText = ""
                    } label: {
                        Image(systemName: "xmark.circle.fill")
                            .font(.system(size: 12))
                            .foregroundStyle(theme.tertiaryText)
                    }
                    .buttonStyle(.plain)
                }

                Button {
                    navigate(to: addressText)
                } label: {
                    Text(ShellL10n.tr("browser.go"))
                        .font(.system(size: 11.5, weight: .semibold))
                        .foregroundStyle(Color.accentColor)
                        .lineLimit(1)
                        .fixedSize(horizontal: true, vertical: false)
                        .padding(.horizontal, ultraCompactWidth ? 4 : 6)
                        .padding(.vertical, 3)
                }
                .buttonStyle(.plain)
            }
            .padding(.horizontal, ultraCompactWidth ? 8 : 11)
            .frame(minWidth: 110, maxWidth: .infinity)
            .frame(height: 30)
            .layoutPriority(1)
            .background(ShellColors.fieldSurface(colorScheme), in: RoundedRectangle(cornerRadius: 8, style: .continuous))
            .overlay(
                RoundedRectangle(cornerRadius: 8, style: .continuous)
                    .strokeBorder(ShellColors.cardBorder(colorScheme), lineWidth: 0.5)
            )

            // Optional Daemon WView Reverse-Proxy Toggle (icon-only on compact widths so URL bar stays wide)
            if activeEndpoint != nil {
                Button {
                    useDaemonProxy.toggle()
                    if !activeDisplayURL.isEmpty {
                        navigate(to: activeDisplayURL)
                    }
                } label: {
                    HStack(spacing: 4) {
                        if loadingTicket {
                            ProgressView().controlSize(.mini)
                        } else {
                            Image(systemName: "network")
                                .font(.system(size: 11, weight: .semibold))
                        }
                        if !compactProxyLabel {
                            Text(useDaemonProxy ? ShellL10n.tr("browser.proxy.remote") : ShellL10n.tr("browser.proxy.direct"))
                                .font(.system(size: 11, weight: .medium))
                                .lineLimit(1)
                                .fixedSize(horizontal: true, vertical: false)
                        }
                    }
                    .foregroundStyle(useDaemonProxy ? Color.accentColor : theme.secondaryText)
                    .padding(.horizontal, compactProxyLabel ? 0 : 10)
                    .frame(width: compactProxyLabel ? btnSize : nil, height: btnSize)
                    .background(
                        Capsule().fill(useDaemonProxy ? Color.accentColor.opacity(colorScheme == .dark ? 0.18 : 0.12) : ShellColors.chromeControl(colorScheme))
                    )
                    .overlay(
                        Capsule().strokeBorder(useDaemonProxy ? Color.accentColor.opacity(0.35) : ShellColors.cardBorder(colorScheme), lineWidth: 0.5)
                    )
                    .contentShape(Capsule())
                }
                .buttonStyle(.plain)
                .fixedSize(horizontal: true, vertical: false)
                .help(useDaemonProxy ? ShellL10n.tr("browser.proxy.help.remote") : ShellL10n.tr("browser.proxy.help.direct"))
            }

            // Open in External Browser
            Button {
                if let url = externalURL {
                    openURL(url)
                }
            } label: {
                Image(systemName: "safari")
                    .font(.system(size: 12.5, weight: .medium))
                    .frame(width: btnSize, height: btnSize)
                    .background(ShellColors.chromeControl(colorScheme), in: Circle())
                    .contentShape(Circle())
            }
            .buttonStyle(.plain)
            .foregroundStyle(externalURL != nil ? theme.primaryText : theme.tertiaryText.opacity(0.45))
            .disabled(externalURL == nil)
            .help(ShellL10n.tr("browser.open_external"))

            if let onClose {
                Button(action: onClose) {
                    Image(systemName: "xmark")
                        .font(.system(size: 11.5, weight: .semibold))
                        .frame(width: btnSize, height: btnSize)
                        .background(ShellColors.chromeControl(colorScheme), in: Circle())
                        .contentShape(Circle())
                }
                .buttonStyle(.plain)
                .foregroundStyle(theme.secondaryText)
                .help(ShellL10n.tr("browser.close"))
            }
        }
    }

    // MARK: - Quick Dev-Server Port Pills Row

    private var quickPortPillsBar: some View {
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 6) {
                HStack(spacing: 4) {
                    Image(systemName: "bolt.horizontal.fill")
                        .font(.system(size: 10, weight: .semibold))
                        .foregroundStyle(Color.accentColor)
                    Text(ShellL10n.tr("browser.dev_ports"))
                        .font(.system(size: 11, weight: .medium))
                        .foregroundStyle(theme.secondaryText)
                }
                .padding(.trailing, 2)

                // Standard quick dev-server ports
                ForEach(Self.quickDevPorts, id: \.self) { port in
                    let live = discoveredPorts.first(where: { $0.port == port })
                    portPill(port: port, process: live?.process, isLive: live != nil)
                }

                // Extra live listening ports discovered from daemon
                let extraPorts = discoveredPorts.filter { !Self.quickDevPorts.contains($0.port) }.prefix(8)
                if !extraPorts.isEmpty {
                    Divider()
                        .frame(height: 14)
                        .padding(.horizontal, 2)

                    ForEach(Array(extraPorts)) { info in
                        portPill(port: info.port, process: info.process, isLive: true)
                    }
                }
            }
            .padding(.vertical, 2)
        }
    }

    private func portPill(port: UInt16, process: String?, isLive: Bool) -> some View {
        let target = "http://127.0.0.1:\(port)/"
        let isSelected = activeDisplayURL == target || activeDisplayURL == "http://127.0.0.1:\(port)"
        return Button {
            navigate(to: String(port))
        } label: {
            HStack(spacing: 5) {
                if isLive {
                    Circle()
                        .fill(isSelected ? Color.white : Color.green)
                        .frame(width: 5.5, height: 5.5)
                }
                Text(":\(port)")
                    .font(.system(size: 11, weight: isSelected ? .bold : .medium, design: .monospaced))
                if let process, !process.isEmpty {
                    Text(process)
                        .font(.system(size: 10.5))
                        .foregroundStyle(isSelected ? Color.white.opacity(0.9) : theme.tertiaryText)
                        .lineLimit(1)
                }
            }
            .foregroundStyle(isSelected ? Color.white : theme.primaryText)
            .padding(.horizontal, 10)
            .frame(height: 25)
            .background(
                Capsule().fill(isSelected ? Color.accentColor : ShellColors.chromeControl(colorScheme))
            )
            .overlay(
                Capsule().strokeBorder(isSelected ? Color.clear : ShellColors.cardBorder(colorScheme), lineWidth: 0.5)
            )
            .contentShape(Capsule())
        }
        .buttonStyle(.plain)
    }

    // MARK: - Thin Animated Progress Bar

    private var progressBar: some View {
        let show = controller.isLoading || (controller.estimatedProgress > 0 && controller.estimatedProgress < 1.0)
        return GeometryReader { geo in
            ZStack(alignment: .leading) {
                Rectangle()
                    .fill(theme.divider.opacity(0.35))
                Capsule()
                    .fill(theme.accent)
                    .frame(width: max(0, geo.size.width * min(1.0, controller.estimatedProgress)))
                    .animation(.easeOut(duration: 0.2), value: controller.estimatedProgress)
            }
        }
        .frame(height: show ? 2.5 : 0.5)
        .opacity(show ? 1 : 0.4)
        .animation(.easeInOut(duration: 0.2), value: show)
    }

    // MARK: - Error Banner & Empty State

    private func errorBanner(message: String) -> some View {
        HStack(spacing: 10) {
            Image(systemName: "exclamationmark.triangle.fill")
                .font(.system(size: 14))
                .foregroundStyle(.red)
            VStack(alignment: .leading, spacing: 2) {
                Text(ShellL10n.tr("browser.load_failed"))
                    .font(.system(size: 12, weight: .semibold))
                    .foregroundStyle(theme.primaryText)
                Text(message)
                    .font(.system(size: 11))
                    .foregroundStyle(theme.secondaryText)
                    .lineLimit(2)
            }
            Spacer(minLength: 8)
            Button {
                if useDaemonProxy, !activeDisplayURL.isEmpty {
                    wviewTicket = nil
                    navigate(to: activeDisplayURL)
                } else {
                    controller.retry()
                }
            } label: {
                HStack(spacing: 4) {
                    Image(systemName: "arrow.clockwise")
                        .font(.system(size: 11, weight: .semibold))
                    Text(ShellL10n.tr("common.retry"))
                        .font(.system(size: 11.5, weight: .semibold))
                }
                .foregroundStyle(Color.white)
                .padding(.horizontal, 11)
                .frame(height: 27)
                .background(Color.red, in: Capsule())
                .contentShape(Capsule())
            }
            .buttonStyle(.plain)
        }
        .padding(.horizontal, 12)
        .padding(.vertical, 9)
        .background(
            Color.red.opacity(colorScheme == .dark ? 0.14 : 0.08),
            in: RoundedRectangle(cornerRadius: 12, style: .continuous)
        )
        .overlay(
            RoundedRectangle(cornerRadius: 12, style: .continuous)
                .strokeBorder(Color.red.opacity(0.28), lineWidth: 0.5)
        )
    }

    private var emptyBrowserState: some View {
        VStack(spacing: 14) {
            Image(systemName: "globe")
                .font(.system(size: 38, weight: .light))
                .foregroundStyle(Color.accentColor.opacity(0.75))
            Text(ShellL10n.tr("browser.empty.title"))
                .font(.system(size: 15, weight: .semibold))
                .foregroundStyle(theme.primaryText)
            Text(ShellL10n.tr("browser.empty.desc"))
                .font(.system(size: 12))
                .foregroundStyle(theme.secondaryText)
                .multilineTextAlignment(.center)
                .frame(maxWidth: 340)

            HStack(spacing: 8) {
                ForEach(Self.quickDevPorts, id: \.self) { port in
                    Button {
                        navigate(to: String(port))
                    } label: {
                        Text(":\(port)")
                            .font(.system(size: 12, weight: .semibold, design: .monospaced))
                            .foregroundStyle(theme.primaryText)
                            .padding(.horizontal, 12)
                            .frame(height: 30)
                            .background(ShellColors.chromeControl(colorScheme), in: Capsule())
                            .overlay(Capsule().strokeBorder(ShellColors.cardBorder(colorScheme), lineWidth: 0.5))
                            .contentShape(Capsule())
                    }
                    .buttonStyle(.plain)
                }
            }
        }
        .padding(28)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    // MARK: - Navigation & Daemon Proxy Integration

    private func navigate(to rawInput: String, reportChange: Bool = true) {
        let normalized = Self.normalizeTargetURL(rawInput)
        guard !normalized.isEmpty else { return }
        addressText = normalized
        activeDisplayURL = normalized
        addressFocused = false
        if reportChange, lastReportedURL != normalized {
            lastReportedURL = normalized
            onURLChanged?(normalized)
        }

        guard let targetURL = URL(string: normalized) else {
            controller.loadError = ShellL10n.tr("browser.error.invalid_url", normalized)
            return
        }

        if useDaemonProxy, let endpoint = activeEndpoint, Self.isLoopbackURL(targetURL) {
            Task { await loadViaDaemonProxy(targetURL: targetURL, endpoint: endpoint) }
        } else {
            controller.tlsPin = activeEndpoint?.tlsPin
            controller.load(url: targetURL)
        }
    }

    private func loadViaDaemonProxy(targetURL: URL, endpoint: KoreEndpoint) async {
        controller.tlsPin = endpoint.tlsPin
        let ticket: String
        if let cached = wviewTicket, !cached.isEmpty {
            ticket = cached
        } else {
            loadingTicket = true
            defer { loadingTicket = false }
            do {
                ticket = try await fetchWviewTicket(endpoint: endpoint)
                wviewTicket = ticket
            } catch {
                controller.loadError = ShellL10n.tr("browser.error.ticket_failed", error.localizedDescription)
                return
            }
        }

        guard let proxied = Self.buildWviewProxyURL(endpoint: endpoint, ticket: ticket, target: targetURL) else {
            controller.loadError = ShellL10n.tr("browser.error.proxy_url_failed")
            return
        }
        controller.load(url: proxied)
    }

    private func fetchWviewTicket(endpoint: KoreEndpoint) async throws -> String {
        struct Resp: Decodable {
            let ok: Bool
            let ticket: String?
            let error: String?
        }
        let session = endpoint.tlsPin != nil ? endpoint.makeURLSession() : URLSession.shared
        defer { if endpoint.tlsPin != nil { session.invalidateAndCancel() } }
        let client = KoreHTTPClient(endpoint: endpoint, session: session)
        let data = try await client.send(path: "/api/v2/wview-ticket")
        let resp = try JSONDecoder().decode(Resp.self, from: data)
        guard resp.ok, let ticket = resp.ticket, !ticket.isEmpty else {
            throw KoreAPIError.rejected(message: resp.error ?? ShellL10n.trSync("browser.error.ticket_rejected"))
        }
        return ticket
    }

    private func refreshDaemonPorts() async {
        guard let endpoint = activeEndpoint else { return }
        struct Resp: Decodable {
            let ok: Bool
            let ports: [KoreBrowserPortInfo]?
        }
        let session = endpoint.tlsPin != nil ? endpoint.makeURLSession() : URLSession.shared
        defer { if endpoint.tlsPin != nil { session.invalidateAndCancel() } }
        let client = KoreHTTPClient(endpoint: endpoint, session: session)
        let path: String
        if nodeIP.isEmpty {
            path = "/api/v2/ports"
        } else {
            let enc = nodeIP.addingPercentEncoding(withAllowedCharacters: .urlQueryAllowed) ?? nodeIP
            path = "/api/v2/ports?node_ip=\(enc)"
        }
        if let data = try? await client.send(path: path),
           let resp = try? JSONDecoder().decode(Resp.self, from: data),
           resp.ok {
            discoveredPorts = resp.ports ?? []
        }
    }

    // MARK: - URL Normalization (matches `BrowserView.tsx`)

    static func normalizeTargetURL(_ raw: String) -> String {
        let s = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !s.isEmpty else { return "" }
        if s.hasPrefix(":"), s.dropFirst().prefix(while: { $0.isNumber }).isEmpty == false {
            return "http://127.0.0.1\(s)"
        }
        if s.allSatisfy({ $0.isNumber }) {
            return "http://127.0.0.1:\(s)/"
        }
        let lower = s.lowercased()
        if lower.hasPrefix("http://") || lower.hasPrefix("https://") {
            return s
        }
        return "http://\(s)"
    }

    private static func isLoopbackURL(_ url: URL) -> Bool {
        guard let host = url.host?.lowercased() else { return false }
        return host == "127.0.0.1" || host == "localhost" || host == "::1" || host == "0.0.0.0"
    }

    private static func buildWviewProxyURL(endpoint: KoreEndpoint, ticket: String, target: URL) -> URL? {
        guard let scheme = target.scheme?.lowercased(), (scheme == "http" || scheme == "https"),
              let host = target.host else {
            return nil
        }
        let portSuffix = target.port.map { ":\($0)" } ?? ""
        let origin = "\(scheme)://\(host)\(portSuffix)"
        let b64 = Data(origin.utf8)
            .base64EncodedString()
            .replacingOccurrences(of: "+", with: "-")
            .replacingOccurrences(of: "/", with: "_")
            .replacingOccurrences(of: "=", with: "")

        let pathPart = target.path.trimmingCharacters(in: CharacterSet(charactersIn: "/"))
        let queryPart = target.query.map { "?\($0)" } ?? ""
        let rest = pathPart + queryPart
        let encTicket = ticket.addingPercentEncoding(withAllowedCharacters: .urlPathAllowed) ?? ticket
        let proxyPath = "/api/v2/wview/\(encTicket)/\(b64)\(rest.isEmpty ? "" : "/\(rest)")"
        return try? endpoint.request(path: proxyPath).url
    }
}
