import Foundation
import SwiftUI
import KoreDesign
import KoreProtocol

// MARK: - Daemon `/api/v2/sysinfo` Models

/// Single GPU telemetry row reported by `kore-daemon` (`nvidia-smi`).
struct KoreTelemetryGpuMetric: Codable, Sendable, Equatable, Identifiable {
    let util: Int
    let memUsedMB: Int
    let memTotalMB: Int

    var id: String { "\(util)-\(memUsedMB)-\(memTotalMB)" }

    enum CodingKeys: String, CodingKey {
        case util
        case memUsedMB = "mem_used"
        case memTotalMB = "mem_total"
    }

    init(util: Int, memUsedMB: Int, memTotalMB: Int) {
        self.util = util
        self.memUsedMB = memUsedMB
        self.memTotalMB = memTotalMB
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        util = (try? c.decode(Int.self, forKey: .util)) ?? 0
        memUsedMB = (try? c.decode(Int.self, forKey: .memUsedMB)) ?? 0
        memTotalMB = (try? c.decode(Int.self, forKey: .memTotalMB)) ?? 0
    }
}

/// Real per-node system telemetry decoded from `GET /api/v2/sysinfo`.
/// Matches `v2/crates/kore-daemon/src/sysinfo.rs` (`NodeMetrics`) and gracefully
/// accepts optional extended fields (`cpu_pct`, `uptime_s`, `os`, `arch`, `hostname`).
struct KoreTelemetryNodeSysinfo: Codable, Sendable, Equatable {
    let load1: Double
    let load5: Double
    let load15: Double
    let cpus: Int
    let memTotalKB: UInt64
    let memAvailKB: UInt64
    let memUsedKBExplicit: UInt64?
    let diskUsedKB: UInt64
    let diskTotalKB: UInt64
    let gpus: [KoreTelemetryGpuMetric]
    let koreVersion: String?
    let cpuPctExplicit: Double?
    let uptimeSeconds: UInt64?
    let osName: String?
    let archName: String?
    let hostname: String?

    enum CodingKeys: String, CodingKey {
        case load1, load5, load15, cpus, gpus, hostname
        case osName = "os"
        case archName = "arch"
        case memTotalKB = "mem_total_kb"
        case memAvailKB = "mem_avail_kb"
        case memUsedKBExplicit = "mem_used_kb"
        case diskUsedKB = "disk_used_kb"
        case diskTotalKB = "disk_total_kb"
        case koreVersion = "kore_version"
        case cpuPctExplicit = "cpu_pct"
        case uptimeSeconds = "uptime_s"
    }

    init(
        load1: Double = 0,
        load5: Double = 0,
        load15: Double = 0,
        cpus: Int = 1,
        memTotalKB: UInt64 = 0,
        memAvailKB: UInt64 = 0,
        memUsedKBExplicit: UInt64? = nil,
        diskUsedKB: UInt64 = 0,
        diskTotalKB: UInt64 = 0,
        gpus: [KoreTelemetryGpuMetric] = [],
        koreVersion: String? = nil,
        cpuPctExplicit: Double? = nil,
        uptimeSeconds: UInt64? = nil,
        osName: String? = nil,
        archName: String? = nil,
        hostname: String? = nil
    ) {
        self.load1 = load1
        self.load5 = load5
        self.load15 = load15
        self.cpus = max(1, cpus)
        self.memTotalKB = memTotalKB
        self.memAvailKB = memAvailKB
        self.memUsedKBExplicit = memUsedKBExplicit
        self.diskUsedKB = diskUsedKB
        self.diskTotalKB = diskTotalKB
        self.gpus = gpus
        self.koreVersion = koreVersion
        self.cpuPctExplicit = cpuPctExplicit
        self.uptimeSeconds = uptimeSeconds
        self.osName = osName
        self.archName = archName
        self.hostname = hostname
    }

    init(from decoder: Decoder) throws {
        let c = try decoder.container(keyedBy: CodingKeys.self)
        load1 = (try? c.decode(Double.self, forKey: .load1)) ?? 0
        load5 = (try? c.decode(Double.self, forKey: .load5)) ?? 0
        load15 = (try? c.decode(Double.self, forKey: .load15)) ?? 0
        cpus = max(1, (try? c.decode(Int.self, forKey: .cpus)) ?? 1)
        memTotalKB = (try? c.decode(UInt64.self, forKey: .memTotalKB)) ?? 0
        memAvailKB = (try? c.decode(UInt64.self, forKey: .memAvailKB)) ?? 0
        memUsedKBExplicit = try? c.decode(UInt64.self, forKey: .memUsedKBExplicit)
        diskUsedKB = (try? c.decode(UInt64.self, forKey: .diskUsedKB)) ?? 0
        diskTotalKB = (try? c.decode(UInt64.self, forKey: .diskTotalKB)) ?? 0
        gpus = (try? c.decode([KoreTelemetryGpuMetric].self, forKey: .gpus)) ?? []
        koreVersion = try? c.decode(String.self, forKey: .koreVersion)
        cpuPctExplicit = try? c.decode(Double.self, forKey: .cpuPctExplicit)
        uptimeSeconds = try? c.decode(UInt64.self, forKey: .uptimeSeconds)
        osName = try? c.decode(String.self, forKey: .osName)
        archName = try? c.decode(String.self, forKey: .archName)
        hostname = try? c.decode(String.self, forKey: .hostname)
    }

    // MARK: Derived Metrics

    /// CPU utilization percentage (`0...100`), using explicit `cpu_pct` when reported
    /// or normalized 1-minute load average against logical CPU count.
    var cpuPercent: Double {
        if let explicit = cpuPctExplicit {
            return min(100, max(0, explicit))
        }
        let ratio = load1 / Double(max(1, cpus))
        return min(100, max(0, ratio * 100.0))
    }

    var memUsedKB: UInt64 {
        if let explicit = memUsedKBExplicit {
            return min(memTotalKB, explicit)
        }
        return memTotalKB >= memAvailKB ? (memTotalKB - memAvailKB) : 0
    }

    var memUsedGB: Double { Double(memUsedKB) / (1024.0 * 1024.0) }
    var memTotalGB: Double { Double(memTotalKB) / (1024.0 * 1024.0) }

    var memoryPercent: Double {
        guard memTotalKB > 0 else { return 0 }
        return min(100, max(0, (Double(memUsedKB) / Double(memTotalKB)) * 100.0))
    }

    var diskUsedGB: Double { Double(diskUsedKB) / (1024.0 * 1024.0) }
    var diskTotalGB: Double { Double(diskTotalKB) / (1024.0 * 1024.0) }

    var diskPercent: Double {
        guard diskTotalKB > 0 else { return 0 }
        return min(100, max(0, (Double(diskUsedKB) / Double(diskTotalKB)) * 100.0))
    }

    var gpuAveragePercent: Double? {
        guard !gpus.isEmpty else { return nil }
        let sum = gpus.reduce(0) { $0 + $1.util }
        return min(100, max(0, Double(sum) / Double(gpus.count)))
    }

    var gpuMemorySummary: String? {
        guard !gpus.isEmpty else { return nil }
        let usedMB = gpus.reduce(0) { $0 + $1.memUsedMB }
        let totalMB = gpus.reduce(0) { $0 + $1.memTotalMB }
        guard totalMB > 0 else { return nil }
        let usedGB = Double(usedMB) / 1024.0
        let totalGB = Double(totalMB) / 1024.0
        return String(format: "%.1f/%.0f GB", usedGB, totalGB)
    }

    var loadAverageText: String {
        String(format: "%.2f · %.2f · %.2f", load1, load5, load15)
    }

    var osArchText: String? {
        let parts = [osName, archName].compactMap { $0?.trimmingCharacters(in: .whitespacesAndNewlines) }.filter { !$0.isEmpty }
        return parts.isEmpty ? nil : parts.joined(separator: " / ")
    }

    var formattedUptime: String? {
        guard let seconds = uptimeSeconds, seconds > 0 else { return nil }
        return Self.formatDuration(seconds)
    }

    static func formatDuration(_ totalSeconds: UInt64) -> String {
        let days = totalSeconds / 86_400
        let hours = (totalSeconds % 86_400) / 3_600
        let minutes = (totalSeconds % 3_600) / 60
        if days > 0 { return "\(days)d \(hours)h" }
        if hours > 0 { return "\(hours)h \(minutes)m" }
        if minutes > 0 { return "\(minutes)m" }
        return "\(totalSeconds)s"
    }

    static func formatGigabytes(_ gb: Double) -> String {
        if gb >= 1000 {
            return String(format: "%.1f TB", gb / 1024.0)
        } else if gb >= 100 {
            return String(format: "%.0f GB", gb)
        } else {
            return String(format: "%.1f GB", gb)
        }
    }
}

private struct KoreSysinfoEnvelope: Decodable {
    let ok: Bool?
    let at: UInt64?
    let selfIP: String?
    let nodes: [String: KoreTelemetryNodeSysinfo]?

    enum CodingKeys: String, CodingKey {
        case ok, at, nodes
        case selfIP = "self_ip"
    }
}

// MARK: - Live `/api/v2/sysinfo` Poller

/// Self-contained live `/api/v2/sysinfo` poller with TLS pin support, RTT measurement,
/// and clean lifecycle cancellation.
@MainActor
final class KoreSysinfoPoller: ObservableObject {
    @Published private(set) var nodesByIP: [String: KoreTelemetryNodeSysinfo] = [:]
    @Published private(set) var primaryMetrics: KoreTelemetryNodeSysinfo?
    @Published private(set) var lastUpdatedAt: Date?
    @Published private(set) var isPolling: Bool = false
    @Published private(set) var isLoading: Bool = false
    @Published private(set) var lastError: String?
    @Published private(set) var latencyMs: Int?

    private var pollTask: Task<Void, Never>?
    private var currentEndpointKey: String?

    deinit {
        pollTask?.cancel()
    }

    /// Starts (or retargets) periodic polling of `GET /api/v2/sysinfo`.
    func start(endpoint: KoreEndpoint?, interval: TimeInterval = 5.0) {
        guard let endpoint else {
            stop()
            return
        }
        let key = "\(endpoint.baseURL.absoluteString)|\(endpoint.relayHostID ?? "")|\(endpoint.tlsPin?.canonical ?? "")"
        if isPolling, currentEndpointKey == key {
            return
        }
        stop()
        currentEndpointKey = key
        isPolling = true

        let clampedInterval = max(2.0, interval)
        pollTask = Task { [weak self] in
            while !Task.isCancelled {
                guard let self else { break }
                await self.fetchOnce(endpoint: endpoint)
                do {
                    try await Task.sleep(nanoseconds: UInt64(clampedInterval * 1_000_000_000))
                } catch {
                    break
                }
            }
        }
    }

    func stop() {
        pollTask?.cancel()
        pollTask = nil
        currentEndpointKey = nil
        isPolling = false
        isLoading = false
    }

    func refreshNow(endpoint: KoreEndpoint?) async {
        guard let endpoint else { return }
        await fetchOnce(endpoint: endpoint)
    }

    func metrics(forNodeIP ip: String?) -> KoreTelemetryNodeSysinfo? {
        if let ip, !ip.isEmpty, let match = nodesByIP[ip] {
            return match
        }
        return primaryMetrics
    }

    private func fetchOnce(endpoint: KoreEndpoint) async {
        isLoading = true
        defer { isLoading = false }

        let session = endpoint.makeURLSession(configuration: .ephemeral)
        let shouldInvalidate = endpoint.tlsPin != nil
        defer {
            if shouldInvalidate {
                session.finishTasksAndInvalidate()
            }
        }

        let client = KoreHTTPClient(endpoint: endpoint, session: session)
        let started = Date()
        do {
            let data = try await client.send(path: "/api/v2/sysinfo", method: "GET")
            let elapsedMs = max(1, Int((Date().timeIntervalSince(started) * 1000.0).rounded()))
            let decoder = JSONDecoder()

            if let envelope = try? decoder.decode(KoreSysinfoEnvelope.self, from: data),
               let nodes = envelope.nodes, !nodes.isEmpty {
                nodesByIP = nodes
                // Prefer daemon-reported self_ip, then loopback, then deterministic sorted key
                let primaryKey = envelope.selfIP.flatMap { nodes[$0] != nil ? $0 : nil }
                    ?? nodes.keys.first(where: { $0 == "127.0.0.1" })
                    ?? nodes.keys.sorted().first
                primaryMetrics = primaryKey.flatMap { nodes[$0] }
            } else if let flat = try? decoder.decode(KoreTelemetryNodeSysinfo.self, from: data) {
                nodesByIP = ["local": flat]
                primaryMetrics = flat
            }
            latencyMs = elapsedMs
            lastUpdatedAt = Date()
            lastError = nil
        } catch {
            if !Task.isCancelled {
                lastError = error.localizedDescription
            }
        }
    }
}

// MARK: - LiveHostTelemetryCard

/// Calm, crisp content card displaying live CPU, RAM, Disk, optional GPU bars,
/// uptime/version pill, transport badge, live online pulse, session/pane counts,
/// and a Liquid Glass `+ 新建终端` floating action control.
///
/// Follows Apple HIG Liquid Glass layering: the telemetry card itself is a calm
/// non-glass content surface for effortless readability, while interactive controls
/// (`+ 新建终端`, refresh) adopt Liquid Glass via `KoreGlassContainer` & `.koreGlassButton`.
/// Adapts seamlessly to compact (iPhone) and wide (macOS / iPad) layouts.
struct LiveHostTelemetryCard: View {
    enum LayoutMode: Sendable, Equatable {
        case automatic
        case compact
        case wide
    }

    @Environment(\.colorScheme) private var colorScheme
    @Environment(\.koreTheme) private var theme
    @Environment(\.horizontalSizeClass) private var horizontalSizeClass
    @Environment(\.accessibilityReduceMotion) private var reduceMotion

    let hostLabel: String
    var hostname: String? = nil
    var transportBadge: String = "DIRECT"
    var online: Bool = true
    var isSelected: Bool = false
    var sessionCount: Int = 0
    var paneCount: Int = 0
    var metrics: KoreTelemetryNodeSysinfo? = nil
    var latencyMs: Int? = nil
    var isLoading: Bool = false
    var layoutMode: LayoutMode = .automatic
    var onSelect: (() -> Void)? = nil
    var onNewTerminal: (() -> Void)? = nil
    var onRefresh: (() -> Void)? = nil

    @State private var pulseExpanded = false

    private var isCompact: Bool {
        switch layoutMode {
        case .compact: return true
        case .wide: return false
        case .automatic:
            #if os(iOS)
            return horizontalSizeClass == .compact
            #else
            return false
            #endif
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: isCompact ? 11 : 13) {
            headerSection
            metricsSection
            footerSection
        }
        .padding(isCompact ? 14 : 16)
        .frame(maxWidth: .infinity, alignment: .leading)
        .contentShape(RoundedRectangle(cornerRadius: 16, style: .continuous))
        .onTapGesture {
            onSelect?()
        }
        .background(cardFill, in: RoundedRectangle(cornerRadius: 14, style: .continuous))
        .overlay(
            RoundedRectangle(cornerRadius: 14, style: .continuous)
                .strokeBorder(
                    isSelected ? Color.accentColor.opacity(0.60) : cardBorderColor,
                    lineWidth: isSelected ? 1.0 : 0.5
                )
        )
        .onAppear {
            guard online, !reduceMotion else { return }
            withAnimation(.easeInOut(duration: 1.8).repeatForever(autoreverses: true)) {
                pulseExpanded = true
            }
        }
        .onChange(of: online) { _, isNowOnline in
            if isNowOnline, !reduceMotion {
                withAnimation(.easeInOut(duration: 1.8).repeatForever(autoreverses: true)) {
                    pulseExpanded = true
                }
            } else {
                pulseExpanded = false
            }
        }
    }

    private var cardFill: Color {
        colorScheme == .dark ? Color(koreHex: 0x16171C) : Color(koreHex: 0xFFFFFF)
    }

    private var cardBorderColor: Color {
        colorScheme == .dark ? Color.white.opacity(0.085) : Color.black.opacity(0.08)
    }

    // MARK: Header

    private var headerSection: some View {
        HStack(alignment: .center, spacing: 10) {
            // Online status pulse dot
            ZStack {
                if online {
                    Circle()
                        .fill(Color.green.opacity(0.28))
                        .frame(width: pulseExpanded ? 16 : 10, height: pulseExpanded ? 16 : 10)
                        .opacity(pulseExpanded ? 0.15 : 0.65)
                }
                Circle()
                    .fill(online ? Color(koreHex: 0x22C55E) : Color.secondary.opacity(0.55))
                    .frame(width: 8, height: 8)
            }
            .frame(width: 16, height: 16)
            .accessibilityLabel(online ? ShellL10n.tr("telemetry.online") : ShellL10n.tr("telemetry.offline"))

            VStack(alignment: .leading, spacing: 3) {
                HStack(spacing: 6) {
                    Text(hostLabel)
                        .font(.system(size: isCompact ? 14 : 14.5, weight: .semibold))
                        .foregroundStyle(theme.primaryText)
                        .lineLimit(1)

                    transportChip
                }

                if let subtitle = hostSubtitle {
                    Text(subtitle)
                        .font(.system(size: 11, design: .monospaced))
                        .foregroundStyle(theme.secondaryText)
                        .lineLimit(1)
                }
            }

            Spacer(minLength: 6)

            if !isCompact, let uptimePillText {
                metaPill(icon: "clock", text: uptimePillText)
            }

            if let onNewTerminal {
                Button(action: onNewTerminal) {
                    HStack(spacing: 4) {
                        Image(systemName: "plus")
                            .font(.system(size: 11, weight: .semibold))
                        Text(isCompact ? ShellL10n.tr("telemetry.terminal_compact") : ShellL10n.tr("overview.new_terminal"))
                            .font(.system(size: 11.5, weight: .medium))
                    }
                    .foregroundStyle(theme.primaryText)
                    .padding(.horizontal, isCompact ? 9 : 11)
                    .frame(height: 27)
                    .background(ShellColors.chromeControl(colorScheme), in: Capsule())
                    .overlay(Capsule().strokeBorder(ShellColors.cardBorder(colorScheme), lineWidth: 0.5))
                    .contentShape(Capsule())
                }
                .buttonStyle(.plain)
                .disabled(!online)
                .opacity(online ? 1 : 0.45)
                .accessibilityLabel(ShellL10n.tr("overview.new_terminal_on_host", hostLabel))
            }
        }
    }

    private var hostSubtitle: String? {
        var parts: [String] = []
        let resolvedHost = (hostname?.isEmpty == false ? hostname : metrics?.hostname)
        if let h = resolvedHost, !h.isEmpty, h.caseInsensitiveCompare(hostLabel) != .orderedSame {
            parts.append(h)
        }
        if let osArch = metrics?.osArchText {
            parts.append(osArch)
        } else if let ver = metrics?.koreVersion, !ver.isEmpty {
            parts.append("kore \(ver)")
        }
        if let rtt = latencyMs {
            parts.append("\(rtt)ms")
        }
        return parts.isEmpty ? nil : parts.joined(separator: " · ")
    }

    private var uptimePillText: String? {
        if let up = metrics?.formattedUptime {
            return ShellL10n.tr("telemetry.uptime", up)
        }
        if let cpus = metrics?.cpus, cpus > 0 {
            return ShellL10n.tr("telemetry.cores", cpus)
        }
        return nil
    }

    private var transportChip: some View {
        let color = transportColor(for: transportBadge)
        return Text(transportBadge.uppercased())
            .font(.system(size: 9.5, weight: .bold, design: .monospaced))
            .foregroundStyle(color)
            .padding(.horizontal, 6)
            .padding(.vertical, 2)
            .background(color.opacity(colorScheme == .dark ? 0.18 : 0.12), in: Capsule())
    }

    private func metaPill(icon: String, text: String) -> some View {
        HStack(spacing: 4) {
            Image(systemName: icon)
                .font(.system(size: 10, weight: .medium))
            Text(text)
                .font(.system(size: 10.5, weight: .medium, design: .monospaced))
        }
        .foregroundStyle(theme.secondaryText)
        .padding(.horizontal, 8)
        .padding(.vertical, 4)
        .background(
            (colorScheme == .dark ? Color.white.opacity(0.07) : Color.black.opacity(0.05)),
            in: Capsule()
        )
    }

    // MARK: Metric Bars

    @ViewBuilder
    private var metricsSection: some View {
        if let m = metrics {
            if isCompact {
                VStack(spacing: 8) {
                    metricBarRow(
                        title: "CPU",
                        icon: "cpu",
                        percent: m.cpuPercent,
                        detail: String(format: "%.0f%% · %.1f/%dc", m.cpuPercent, m.load1, m.cpus),
                        tint: cpuBarColor(m.cpuPercent)
                    )
                    metricBarRow(
                        title: ShellL10n.tr("telemetry.memory"),
                        icon: "memorychip",
                        percent: m.memoryPercent,
                        detail: m.memTotalKB > 0
                            ? "\(KoreTelemetryNodeSysinfo.formatGigabytes(m.memUsedGB)) / \(KoreTelemetryNodeSysinfo.formatGigabytes(m.memTotalGB))"
                            : "—",
                        tint: usageBarColor(m.memoryPercent, normal: Color(koreHex: 0x3B82F6))
                    )
                    metricBarRow(
                        title: ShellL10n.tr("telemetry.disk"),
                        icon: "internaldrive",
                        percent: m.diskPercent,
                        detail: m.diskTotalKB > 0
                            ? "\(KoreTelemetryNodeSysinfo.formatGigabytes(m.diskUsedGB)) / \(KoreTelemetryNodeSysinfo.formatGigabytes(m.diskTotalGB))"
                            : "—",
                        tint: usageBarColor(m.diskPercent, normal: Color(koreHex: 0x8B5CF6))
                    )
                    if let gpuAvg = m.gpuAveragePercent {
                        metricBarRow(
                            title: m.gpus.count > 1 ? "GPU ×\(m.gpus.count)" : "GPU",
                            icon: "sparkles.rectangle.stack",
                            percent: gpuAvg,
                            detail: [String(format: "%.0f%%", gpuAvg), m.gpuMemorySummary].compactMap { $0 }.joined(separator: " · "),
                            tint: usageBarColor(gpuAvg, normal: Color.accentColor)
                        )
                    }
                }
            } else {
                let columns = m.gpus.isEmpty
                    ? [GridItem(.flexible(), spacing: 10), GridItem(.flexible(), spacing: 10), GridItem(.flexible(), spacing: 10)]
                    : [GridItem(.flexible(), spacing: 10), GridItem(.flexible(), spacing: 10)]
                LazyVGrid(columns: columns, spacing: 10) {
                    metricTile(
                        title: "CPU",
                        icon: "cpu",
                        percent: m.cpuPercent,
                        primaryValue: String(format: "%.0f%%", m.cpuPercent),
                        secondaryValue: String(format: "load %.1f / %dc", m.load1, m.cpus),
                        tint: cpuBarColor(m.cpuPercent)
                    )
                    metricTile(
                        title: ShellL10n.tr("telemetry.memory"),
                        icon: "memorychip",
                        percent: m.memoryPercent,
                        primaryValue: m.memTotalKB > 0 ? String(format: "%.0f%%", m.memoryPercent) : "—",
                        secondaryValue: m.memTotalKB > 0
                            ? "\(KoreTelemetryNodeSysinfo.formatGigabytes(m.memUsedGB)) / \(KoreTelemetryNodeSysinfo.formatGigabytes(m.memTotalGB))"
                            : ShellL10n.tr("telemetry.pending"),
                        tint: usageBarColor(m.memoryPercent, normal: Color(koreHex: 0x3B82F6))
                    )
                    metricTile(
                        title: ShellL10n.tr("telemetry.disk"),
                        icon: "internaldrive",
                        percent: m.diskPercent,
                        primaryValue: m.diskTotalKB > 0 ? String(format: "%.0f%%", m.diskPercent) : "—",
                        secondaryValue: m.diskTotalKB > 0
                            ? "\(KoreTelemetryNodeSysinfo.formatGigabytes(m.diskUsedGB)) / \(KoreTelemetryNodeSysinfo.formatGigabytes(m.diskTotalGB))"
                            : ShellL10n.tr("telemetry.pending"),
                        tint: usageBarColor(m.diskPercent, normal: Color(koreHex: 0x8B5CF6))
                    )
                    if let gpuAvg = m.gpuAveragePercent {
                        metricTile(
                            title: m.gpus.count > 1 ? "GPU ×\(m.gpus.count)" : "GPU",
                            icon: "sparkles.rectangle.stack",
                            percent: gpuAvg,
                            primaryValue: String(format: "%.0f%%", gpuAvg),
                            secondaryValue: m.gpuMemorySummary ?? "Active",
                            tint: usageBarColor(gpuAvg, normal: Color.accentColor)
                        )
                    }
                }
            }
        } else {
            HStack(spacing: 8) {
                if isLoading {
                    ProgressView().controlSize(.small)
                    Text(ShellL10n.tr("telemetry.collecting"))
                        .font(.system(size: 11.5))
                        .foregroundStyle(theme.secondaryText)
                } else {
                    Image(systemName: online ? "waveform.path.ecg" : "wifi.slash")
                        .font(.system(size: 12))
                        .foregroundStyle(theme.tertiaryText)
                    Text(online ? ShellL10n.tr("telemetry.no_data") : ShellL10n.tr("telemetry.host_offline"))
                        .font(.system(size: 11.5))
                        .foregroundStyle(theme.secondaryText)
                }
                Spacer()
            }
            .padding(.horizontal, 10)
            .padding(.vertical, 9)
            .background(
                (colorScheme == .dark ? Color.white.opacity(0.045) : Color.black.opacity(0.035)),
                in: RoundedRectangle(cornerRadius: 10, style: .continuous)
            )
        }
    }

    private func metricBarRow(
        title: String,
        icon: String,
        percent: Double,
        detail: String,
        tint: Color
    ) -> some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(spacing: 5) {
                Image(systemName: icon)
                    .font(.system(size: 10, weight: .semibold))
                    .foregroundStyle(tint)
                Text(title)
                    .font(.system(size: 11, weight: .semibold))
                    .foregroundStyle(theme.secondaryText)
                Spacer()
                Text(detail)
                    .font(.system(size: 11, weight: .medium, design: .monospaced))
                    .foregroundStyle(theme.primaryText)
                    .monospacedDigit()
                    .contentTransition(.numericText(value: percent))
                    .animation(reduceMotion ? nil : .snappy(duration: 0.28), value: percent)
            }
            animatedBar(percent: percent, tint: tint, height: 6)
        }
    }

    private func metricTile(
        title: String,
        icon: String,
        percent: Double,
        primaryValue: String,
        secondaryValue: String,
        tint: Color
    ) -> some View {
        VStack(alignment: .leading, spacing: 6) {
            HStack(spacing: 5) {
                Image(systemName: icon)
                    .font(.system(size: 10.5, weight: .semibold))
                    .foregroundStyle(tint)
                Text(title)
                    .font(.system(size: 11, weight: .semibold))
                    .foregroundStyle(theme.secondaryText)
                Spacer(minLength: 4)
                Text(primaryValue)
                    .font(.system(size: 12.5, weight: .bold, design: .monospaced))
                    .foregroundStyle(tint)
                    .monospacedDigit()
                    .contentTransition(.numericText(value: percent))
                    .animation(reduceMotion ? nil : .snappy(duration: 0.28), value: percent)
            }
            animatedBar(percent: percent, tint: tint, height: 6)
            Text(secondaryValue)
                .font(.system(size: 10, design: .monospaced))
                .foregroundStyle(theme.tertiaryText)
                .lineLimit(1)
                .monospacedDigit()
        }
        .padding(.horizontal, 10)
        .padding(.vertical, 9)
        .background(
            (colorScheme == .dark ? Color.white.opacity(0.05) : Color.black.opacity(0.035)),
            in: RoundedRectangle(cornerRadius: 12, style: .continuous)
        )
        .overlay(
            RoundedRectangle(cornerRadius: 12, style: .continuous)
                .strokeBorder(colorScheme == .dark ? Color.white.opacity(0.06) : Color.black.opacity(0.05), lineWidth: 0.6)
        )
    }

    private func animatedBar(percent: Double, tint: Color, height: CGFloat) -> some View {
        let fraction = CGFloat(min(1, max(0, percent / 100.0)))
        return GeometryReader { geo in
            ZStack(alignment: .leading) {
                Capsule()
                    .fill(colorScheme == .dark ? Color.white.opacity(0.09) : Color.black.opacity(0.08))
                Capsule()
                    .fill(
                        LinearGradient(
                            colors: [tint.opacity(0.85), tint],
                            startPoint: .leading,
                            endPoint: .trailing
                        )
                    )
                    .frame(width: max(fraction > 0 ? height : 0, geo.size.width * fraction))
                    .animation(reduceMotion ? nil : .spring(response: 0.45, dampingFraction: 0.85), value: fraction)
            }
        }
        .frame(height: height)
    }

    // MARK: Footer

    private var footerSection: some View {
        HStack(spacing: 8) {
            statBadge(icon: "rectangle.stack", text: ShellL10n.tr("telemetry.sessions_badge", sessionCount))
            statBadge(icon: "uiwindow.split.2x1", text: ShellL10n.tr("telemetry.panes_badge", paneCount))

            if isCompact, let uptimePillText {
                statBadge(icon: "clock", text: uptimePillText)
            }

            Spacer(minLength: 4)

            if !isCompact, let m = metrics {
                Text("Load \(m.loadAverageText)")
                    .font(.system(size: 10.5, design: .monospaced))
                    .foregroundStyle(theme.tertiaryText)
                    .monospacedDigit()
            }

            if let onRefresh {
                Button(action: onRefresh) {
                    Image(systemName: "arrow.clockwise")
                        .font(.system(size: 11, weight: .medium))
                        .foregroundStyle(theme.secondaryText)
                        .rotationEffect(.degrees(isLoading ? 360 : 0))
                        .animation(isLoading && !reduceMotion ? .linear(duration: 0.9).repeatForever(autoreverses: false) : .default, value: isLoading)
                        .frame(width: 24, height: 24)
                        .contentShape(Circle())
                }
                .buttonStyle(.plain)
                .disabled(isLoading)
                .accessibilityLabel(ShellL10n.tr("telemetry.refresh.a11y"))
            }
        }
    }

    private func statBadge(icon: String, text: String) -> some View {
        HStack(spacing: 4) {
            Image(systemName: icon)
                .font(.system(size: 10))
                .foregroundStyle(theme.tertiaryText)
            Text(text)
                .font(.system(size: 11, weight: .medium, design: .monospaced))
                .foregroundStyle(theme.secondaryText)
                .monospacedDigit()
        }
        .padding(.horizontal, 7)
        .padding(.vertical, 3)
        .background(
            (colorScheme == .dark ? Color.white.opacity(0.055) : Color.black.opacity(0.04)),
            in: Capsule()
        )
    }

    // MARK: Dynamic Semantic Colors

    private func cpuBarColor(_ percent: Double) -> Color {
        if percent >= 80 { return Color(koreHex: 0xE26D5A) } // Coral
        if percent >= 55 { return Color(koreHex: 0xF59E0B) } // Amber
        return Color(koreHex: 0x22C55E)                      // Emerald
    }

    private func usageBarColor(_ percent: Double, normal: Color) -> Color {
        if percent >= 90 { return Color(koreHex: 0xE26D5A) }
        if percent >= 75 { return Color(koreHex: 0xF59E0B) }
        return normal
    }

    private func transportColor(for raw: String) -> Color {
        switch raw.uppercased() {
        case "HTTPS": return Color(koreHex: 0x22C55E)
        case "SSH": return Color(koreHex: 0xA855F7)
        case "MOSH": return Color(koreHex: 0xF59E0B)
        case "RELAY": return Color.accentColor
        case "UNIX": return Color(koreHex: 0x06B6D4)
        default: return Color(koreHex: 0x3B82F6)
        }
    }
}

// MARK: - Workspace-Bound Convenience Wrapper

/// Self-polling Liquid Glass host telemetry card wired directly to `WorkspaceModel`.
/// Drop this into any macOS, iPadOS, or iOS Overview screen to display live `/api/v2/sysinfo`.
struct LiveWorkspaceTelemetryCard: View {
    @EnvironmentObject private var model: WorkspaceModel
    @StateObject private var poller = KoreSysinfoPoller()

    var pollInterval: TimeInterval = 5.0
    var layoutMode: LiveHostTelemetryCard.LayoutMode = .automatic
    var onNewTerminal: (() -> Void)? = nil

    private var hostLabel: String {
        if let friendly = model.friendlyHostLabel(for: nil), !friendly.isEmpty { return friendly }
        if let active = model.activeHost { return active.label }
        if let host = model.host?.hostname, !host.isEmpty { return host }
        return ShellL10n.tr("overview.current_host")
    }

    private var transportBadge: String {
        let raw = (model.activeHost?.primaryEndpoint ?? model.address).lowercased()
        if raw.hasPrefix("https://") { return "HTTPS" }
        if raw.hasPrefix("http://") { return "HTTP" }
        if raw.hasPrefix("ssh://") { return "SSH" }
        if raw.hasPrefix("mosh://") { return "MOSH" }
        if raw.hasPrefix("relay://") { return "RELAY" }
        if raw.hasPrefix("unix://") { return "UNIX" }
        return "DIRECT"
    }

    var body: some View {
        LiveHostTelemetryCard(
            hostLabel: hostLabel,
            hostname: model.host?.hostname,
            transportBadge: transportBadge,
            online: model.connected && model.host?.online != false,
            isSelected: false,
            sessionCount: model.sessions.count,
            paneCount: model.allPaneIDs.count,
            metrics: poller.primaryMetrics,
            latencyMs: poller.latencyMs ?? model.terminalRTTms,
            isLoading: poller.isLoading,
            layoutMode: layoutMode,
            onNewTerminal: onNewTerminal,
            onRefresh: {
                Task { await poller.refreshNow(endpoint: model.activeEndpoint) }
            }
        )
        .onAppear {
            poller.start(endpoint: model.activeEndpoint, interval: pollInterval)
        }
        .onChange(of: model.connected) { _, isConnected in
            if isConnected {
                poller.start(endpoint: model.activeEndpoint, interval: pollInterval)
            } else {
                poller.stop()
            }
        }
        .onChange(of: model.activeHostID) { _, _ in
            poller.start(endpoint: model.activeEndpoint, interval: pollInterval)
        }
        .onDisappear {
            poller.stop()
        }
    }
}
