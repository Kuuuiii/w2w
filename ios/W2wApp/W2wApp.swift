import SwiftUI
import W2wCoreKit

@main
struct W2wApp: App {
    @StateObject private var appState = AppState()

    var body: some Scene {
        WindowGroup {
            RootContentView()
                .environmentObject(appState)
                .preferredColorScheme(appState.selectedTab == .viewer ? .dark : nil)
        }
    }
}

struct RootContentView: View {
    @EnvironmentObject private var appState: AppState

    var body: some View {
        Group {
            if appState.selectedTab == .viewer && appState.connState != .disconnected {
                // Canvas-First immersive fullscreen: no TabBar chrome, zero gray bars
                ViewerView()
            } else {
                TabView(selection: $appState.selectedTab) {
                    HomeView()
                        .tabItem {
                            Label(appState.tr("tab.home"), systemImage: "wifi")
                        }
                        .tag(MainTab.home)

                    HostView()
                        .tabItem {
                            Label(appState.tr("tab.host"), systemImage: "rectangle.inset.filled.and.person.filled")
                        }
                        .tag(MainTab.host)

                    ViewerView()
                        .tabItem {
                            Label(appState.tr("tab.viewer"), systemImage: "display")
                        }
                        .tag(MainTab.viewer)

                    LogsView()
                        .tabItem {
                            Label(appState.tr("tab.logs"), systemImage: "doc.text.magnifyingglass")
                        }
                        .tag(MainTab.logs)
                }
            }
        }
        .sheet(item: $appState.pendingAuthPrompt) { prompt in
            IncomingAuthSheet(prompt: prompt)
                .environmentObject(appState)
                .presentationDetents([.medium])
        }
    }
}

struct IncomingAuthSheet: View {
    @EnvironmentObject private var appState: AppState
    let prompt: IncomingAuthPrompt

    var body: some View {
        VStack(spacing: 20) {
            Image(systemName: "shield.lefthalf.filled.badge.checkmark")
                .font(.system(size: 44))
                .foregroundStyle(.blue)

            Text(appState.tr("host.auth_title"))
                .font(.title2.bold())

            Text("\(prompt.controllerName) (\(prompt.controllerPlatform.rawValue))")
                .font(.headline)
                .foregroundStyle(.secondary)

            Text(appState.tr("host.auth_sas_prompt"))
                .font(.subheadline)
                .multilineTextAlignment(.center)
                .padding(.horizontal)

            Text(prompt.sasCode)
                .font(.system(size: 46, weight: .bold, design: .monospaced))
                .tracking(6)
                .foregroundStyle(.blue)
                .padding(.vertical, 8)
                .padding(.horizontal, 24)
                .background(Color.blue.opacity(0.12), in: RoundedRectangle(cornerRadius: 14))

            HStack(spacing: 16) {
                Button(role: .destructive) {
                    appState.decideIncomingAuth(accept: false)
                } label: {
                    Text(appState.tr("host.auth_reject"))
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 10)
                }
                .buttonStyle(.bordered)

                Button {
                    appState.decideIncomingAuth(accept: true)
                } label: {
                    Text(appState.tr("host.auth_accept"))
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 10)
                }
                .buttonStyle(.borderedProminent)
            }
            .padding(.horizontal)
        }
        .padding(24)
    }
}
