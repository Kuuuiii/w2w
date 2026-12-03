import ReplayKit
import SwiftUI
import UIKit
import W2wCoreKit

struct HostView: View {
    @EnvironmentObject private var appState: AppState
    @State private var copiedFeedback: Bool = false

    var body: some View {
        NavigationStack {
            List {
                // Status & Arm/Stop Host Listener
                Section {
                    HStack(spacing: 12) {
                        Circle()
                            .fill(statusColor)
                            .frame(width: 12, height: 12)
                        VStack(alignment: .leading, spacing: 4) {
                            Text(statusTitle)
                                .font(.headline)
                            if appState.hostArmed {
                                let portInfo = "TCP :\(appState.hostPort)"
                                Text(appState.privacyMaskEnabled ? "TCP :•••••" : portInfo)
                                    .font(.caption.monospaced())
                                    .foregroundStyle(.secondary)
                            }
                        }
                        Spacer()
                    }

                    Button {
                        if appState.hostArmed {
                            appState.stopHostMode()
                        } else {
                            appState.startHostMode()
                        }
                    } label: {
                        Label(
                            appState.tr(appState.hostArmed ? "host.btn_stop" : "host.btn_start"),
                            systemImage: appState.hostArmed ? "stop.circle.fill" : "play.circle.fill"
                        )
                        .frame(maxWidth: .infinity)
                    }
                    .buttonStyle(.borderedProminent)
                    .tint(appState.hostArmed ? .red : .blue)
                }

                // ReplayKit System Broadcast Picker
                Section(appState.tr("host.broadcast_picker")) {
                    HStack(spacing: 14) {
                        ReplayKitBroadcastPicker()
                            .frame(width: 48, height: 48)
                        VStack(alignment: .leading, spacing: 4) {
                            Text(appState.tr(appState.broadcastActive ? "host.status_streaming" : "host.broadcast_picker"))
                                .font(.subheadline.weight(.semibold))
                            Text("W2wBroadcastExtension · H.264 / HEVC + IMA-ADPCM")
                                .font(.caption)
                                .foregroundStyle(.secondary)
                        }
                    }
                    .padding(.vertical, 4)
                }

                // Connected Controller Banner
                if let peerName = appState.hostConnectedControllerName {
                    Section(appState.tr("host.connected_controller")) {
                        HStack {
                            Image(systemName: "person.wave.2.fill")
                                .foregroundStyle(.green)
                            Text(peerName)
                                .font(.subheadline.bold())
                            Spacer()
                            Button(role: .destructive) {
                                appState.disconnectHostPeer()
                            } label: {
                                Text(appState.tr("host.btn_disconnect_peer"))
                            }
                            .buttonStyle(.bordered)
                        }
                    }
                }

                // Offline Connection Code (w2w1:)
                if appState.hostArmed && !appState.hostOfflineCode.isEmpty {
                    Section(appState.tr("host.offline_code")) {
                        let shownCode = appState.privacyMaskEnabled
                            ? PrivacyMaskUtils.maskCode(appState.hostOfflineCode)
                            : appState.hostOfflineCode
                        Text(shownCode)
                            .font(.caption.monospaced())
                            .lineLimit(3)
                            .textSelection(.enabled)

                        Button {
                            UIPasteboard.general.string = appState.hostOfflineCode
                            copiedFeedback = true
                            DispatchQueue.main.asyncAfter(deadline: .now() + 1.8) {
                                copiedFeedback = false
                            }
                        } label: {
                            Label(
                                appState.tr(copiedFeedback ? "host.copied" : "host.btn_copy_code"),
                                systemImage: copiedFeedback ? "checkmark.circle.fill" : "doc.on.doc"
                            )
                        }
                    }
                }

                // Clear Apple iOS Sandbox View-Only Notice
                Section {
                    HStack(alignment: .top, spacing: 12) {
                        Image(systemName: "info.circle.fill")
                            .font(.title3)
                            .foregroundStyle(.blue)
                            .padding(.top, 2)
                        VStack(alignment: .leading, spacing: 6) {
                            Text(appState.tr("host.ios_policy_title"))
                                .font(.subheadline.bold())
                            Text(appState.tr("host.ios_policy_body"))
                                .font(.caption)
                                .foregroundStyle(.secondary)
                        }
                    }
                    .padding(.vertical, 4)
                }
            }
            .navigationTitle(appState.tr("host.title"))
        }
    }

    private var statusColor: Color {
        if appState.broadcastActive { return .red }
        if appState.hostArmed { return .green }
        return .gray
    }

    private var statusTitle: String {
        if appState.broadcastActive { return appState.tr("host.status_streaming") }
        if appState.hostArmed { return appState.tr("host.status_ready") }
        return appState.tr("host.status_idle")
    }
}

/// SwiftUI wrapper for Apple's `RPSystemBroadcastPickerView` targeting `W2wBroadcastExtension`.
private struct ReplayKitBroadcastPicker: UIViewRepresentable {
    func makeUIView(context: Context) -> RPSystemBroadcastPickerView {
        let picker = RPSystemBroadcastPickerView(frame: CGRect(x: 0, y: 0, width: 48, height: 48))
        picker.showsMicrophoneButton = true
        if let bundleId = Bundle.main.bundleIdentifier {
            picker.preferredExtension = "\(bundleId).broadcast"
        }
        return picker
    }

    func updateUIView(_ uiView: RPSystemBroadcastPickerView, context: Context) {}
}
