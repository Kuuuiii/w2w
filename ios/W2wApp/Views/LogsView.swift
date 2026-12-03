import SwiftUI
import UIKit
import W2wCoreKit

struct LogsView: View {
    @EnvironmentObject private var appState: AppState
    @ObservedObject private var logger = AppLogger.shared
    @State private var selectedLevel: LogEntry.Level? = nil
    @State private var copied: Bool = false

    private var filteredEntries: [LogEntry] {
        let all = logger.entries.reversed()
        guard let level = selectedLevel else { return Array(all) }
        return all.filter { $0.level == level }
    }

    var body: some View {
        NavigationStack {
            VStack(spacing: 0) {
                Picker("Filter", selection: $selectedLevel) {
                    Text(appState.tr("logs.filter_all")).tag(LogEntry.Level?.none)
                    ForEach(LogEntry.Level.allCases, id: \.self) { level in
                        Text(level.rawValue).tag(LogEntry.Level?.some(level))
                    }
                }
                .pickerStyle(.segmented)
                .padding(.horizontal)
                .padding(.vertical, 8)

                if filteredEntries.isEmpty {
                    Spacer()
                    Text(appState.tr("logs.empty"))
                        .font(.subheadline)
                        .foregroundStyle(.secondary)
                    Spacer()
                } else {
                    List(filteredEntries) { entry in
                        let rawLine = entry.formattedLine
                        let shown = appState.privacyMaskEnabled
                            ? PrivacyMaskUtils.maskAddressesInText(rawLine)
                            : rawLine
                        Text(shown)
                            .font(.system(size: 11, design: .monospaced))
                            .foregroundStyle(colorFor(entry.level))
                            .textSelection(.enabled)
                    }
                    .listStyle(.plain)
                }
            }
            .navigationTitle(appState.tr("logs.title"))
            .toolbar {
                ToolbarItem(placement: .topBarTrailing) {
                    Button(copied ? appState.tr("host.copied") : appState.tr("logs.copy")) {
                        UIPasteboard.general.string = logger.exportText(
                            privacyMask: appState.privacyMaskEnabled,
                            maskFn: PrivacyMaskUtils.maskAddressesInText
                        )
                        copied = true
                        DispatchQueue.main.asyncAfter(deadline: .now() + 1.5) {
                            copied = false
                        }
                    }
                }
                ToolbarItem(placement: .topBarTrailing) {
                    Button(role: .destructive) {
                        logger.clear()
                    } label: {
                        Text(appState.tr("logs.clear"))
                    }
                }
            }
        }
    }

    private func colorFor(_ level: LogEntry.Level) -> Color {
        switch level {
        case .info: return .primary
        case .warn: return .orange
        case .error: return .red
        }
    }
}
