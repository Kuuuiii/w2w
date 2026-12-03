import Foundation

public enum AppLanguage: String, CaseIterable, Identifiable, Sendable {
    case system = "system"
    case english = "en"
    case chinese = "zh-Hans"
    case japanese = "ja"

    public var id: String { rawValue }

    public var displayName: String {
        switch self {
        case .system: return "Auto"
        case .english: return "English"
        case .chinese: return "简体中文"
        case .japanese: return "日本語"
        }
    }

    public func bundle() -> Bundle {
        guard self != .system else { return .main }
        if let path = Bundle.main.path(forResource: rawValue, ofType: "lproj"),
           let b = Bundle(path: path) {
            return b
        }
        return .main
    }
}

public enum L10n {
    public static func tr(_ key: String, language: AppLanguage = .system, _ args: CVarArg...) -> String {
        let format = NSLocalizedString(key, tableName: "Localizable", bundle: language.bundle(), value: key, comment: "")
        if args.isEmpty {
            return format
        }
        return String(format: format, arguments: args)
    }
}
