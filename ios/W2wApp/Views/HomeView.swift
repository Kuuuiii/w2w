import SwiftUI
import UIKit
import W2wCoreKit

struct HomeView: View {
    @EnvironmentObject private var appState: AppState
    @State private var manualTarget: String = ""
    @State private var showQrScanner: Bool = false

    var body: some View {
        NavigationStack {
            List {
                // Local Network Status Section
                Section(appState.tr("home.local_network")) {
                    HStack {
                        Image(systemName: "iphone.radiowaves.left.and.right")
                            .foregroundStyle(.blue)
                        VStack(alignment: .leading, spacing: 2) {
                            Text(appState.localDeviceName)
                                .font(.headline)
                            Text(localIpSummary)
                                .font(.caption.monospaced())
                                .foregroundStyle(.secondary)
                        }
                        Spacer()
                        Button {
                            appState.refreshLocalNetwork()
                        } label: {
                            Image(systemName: "arrow.clockwise")
                        }
                        .buttonStyle(.borderless)
                    }
                }

                // Direct Connect Card (IP, [IPv6]:Port, or w2w1: Offline Code + QR Scan)
                Section(appState.tr("home.direct_connect")) {
                    HStack(spacing: 8) {
                        TextField(appState.tr("home.endpoint_placeholder"), text: $manualTarget)
                            .textInputAutocapitalization(.never)
                            .autocorrectionDisabled()
                            .font(.subheadline.monospaced())
                            .submitLabel(.go)
                            .onSubmit {
                                appState.connectFromInput(manualTarget)
                            }
                        if !manualTarget.isEmpty {
                            Button {
                                manualTarget = ""
                            } label: {
                                Image(systemName: "xmark.circle.fill")
                                    .foregroundStyle(.secondary)
                            }
                            .buttonStyle(.plain)
                        }
                    }

                    HStack(spacing: 10) {
                        Button {
                            appState.connectFromInput(manualTarget)
                        } label: {
                            Label(appState.tr("home.btn_connect"), systemImage: "bolt.horizontal.fill")
                                .frame(maxWidth: .infinity)
                        }
                        .buttonStyle(.borderedProminent)
                        .disabled(manualTarget.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty)

                        Button {
                            if let pasted = UIPasteboard.general.string {
                                manualTarget = pasted.trimmingCharacters(in: .whitespacesAndNewlines)
                            }
                        } label: {
                            Label(appState.tr("home.btn_paste"), systemImage: "doc.on.clipboard")
                        }
                        .buttonStyle(.bordered)

                        Button {
                            showQrScanner = true
                        } label: {
                            Label(appState.tr("home.btn_scan_qr"), systemImage: "qrcode.viewfinder")
                        }
                        .buttonStyle(.bordered)
                    }
                }

                // Discovered LAN / Overlay Peers
                Section {
                    if appState.discoveredPeers.isEmpty {
                        VStack(spacing: 10) {
                            Image(systemName: "antenna.radiowaves.left.and.right.slash")
                                .font(.largeTitle)
                                .foregroundStyle(.secondary)
                            Text(appState.tr("home.no_peers"))
                                .font(.subheadline)
                                .foregroundStyle(.secondary)
                                .multilineTextAlignment(.center)
                        }
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 20)
                    } else {
                        ForEach(appState.discoveredPeers) { peer in
                            PeerRowView(
                                peer: peer,
                                privacyMask: appState.privacyMaskEnabled,
                                hostReadyLabel: appState.tr("home.host_ready"),
                                standbyLabel: appState.tr("home.standby")
                            ) {
                                appState.connectToPeer(peer)
                            }
                        }
                    }
                } header: {
                    HStack {
                        Text(appState.tr("home.discovered_peers"))
                        Spacer()
                        Button(appState.tr("home.refresh")) {
                            appState.refreshLocalNetwork()
                        }
                        .font(.caption)
                    }
                }
            }
            .navigationTitle(appState.tr("home.title"))
            .toolbar {
                ToolbarItem(placement: .topBarTrailing) {
                    Button {
                        appState.privacyMaskEnabled.toggle()
                    } label: {
                        Image(systemName: appState.privacyMaskEnabled ? "eye.slash.fill" : "eye")
                            .foregroundStyle(appState.privacyMaskEnabled ? .orange : .primary)
                    }
                    .accessibilityLabel(appState.tr(appState.privacyMaskEnabled ? "home.privacy_on" : "home.privacy_off"))
                }

                ToolbarItem(placement: .topBarTrailing) {
                    Menu {
                        ForEach(AppLanguage.allCases) { lang in
                            Button {
                                appState.language = lang
                            } label: {
                                if appState.language == lang {
                                    Label(lang.displayName, systemImage: "checkmark")
                                } else {
                                    Text(lang.displayName)
                                }
                            }
                        }
                    } label: {
                        Image(systemName: "globe")
                    }
                }
            }
            .sheet(isPresented: $showQrScanner) {
                QrScannerView(
                    title: appState.tr("qr.title"),
                    hint: appState.tr("qr.hint"),
                    noCameraMessage: appState.tr("qr.no_camera"),
                    cancelTitle: appState.tr("qr.cancel")
                ) { scanned in
                    showQrScanner = false
                    manualTarget = scanned
                    appState.connectFromInput(scanned)
                } onCancel: {
                    showQrScanner = false
                }
            }
        }
    }

    private var localIpSummary: String {
        let ips = appState.localIps.prefix(3).map { iface -> String in
            let shownIp = appState.privacyMaskEnabled ? PrivacyMaskUtils.maskIp(iface.address) : iface.address
            return "\(iface.channelKind.rawValue) \(shownIp)"
        }
        return ips.isEmpty ? "Offline" : ips.joined(separator: " · ")
    }
}

private struct PeerRowView: View {
    let peer: DiscoveredPeer
    let privacyMask: Bool
    let hostReadyLabel: String
    let standbyLabel: String
    let onTap: () -> Void

    var body: some View {
        Button(action: onTap) {
            HStack(spacing: 12) {
                Image(systemName: platformSymbol)
                    .font(.title2)
                    .foregroundStyle(peer.hostReady ? .green : .secondary)
                    .frame(width: 32)

                VStack(alignment: .leading, spacing: 3) {
                    HStack(spacing: 6) {
                        Text(peer.deviceName)
                            .font(.headline)
                            .foregroundStyle(.primary)
                        Text(peer.channelKind.rawValue)
                            .font(.caption2.bold())
                            .padding(.horizontal, 6)
                            .padding(.vertical, 2)
                            .background(channelColor.opacity(0.18), in: Capsule())
                            .foregroundStyle(channelColor)
                    }

                    let endpoint = "\(peer.primaryIp):\(peer.signalPort)"
                    Text(privacyMask ? PrivacyMaskUtils.maskIp(endpoint) : endpoint)
                        .font(.caption.monospaced())
                        .foregroundStyle(.secondary)
                }

                Spacer()

                Text(peer.hostReady ? hostReadyLabel : standbyLabel)
                    .font(.caption.bold())
                    .padding(.horizontal, 8)
                    .padding(.vertical, 4)
                    .background((peer.hostReady ? Color.green : Color.gray).opacity(0.16), in: Capsule())
                    .foregroundStyle(peer.hostReady ? .green : .secondary)
            }
            .padding(.vertical, 4)
        }
        .buttonStyle(.plain)
    }

    private var platformSymbol: String {
        switch peer.platform {
        case .windows: return "pc"
        case .macos: return "laptopcomputer"
        case .linux: return "terminal"
        case .android: return "smartphone"
        case .ios: return "iphone"
        }
    }

    private var channelColor: Color {
        switch peer.channelKind {
        case .overlay: return .purple
        case .lan: return .blue
        case .ipv6: return .teal
        case .cellular: return .orange
        }
    }
}
