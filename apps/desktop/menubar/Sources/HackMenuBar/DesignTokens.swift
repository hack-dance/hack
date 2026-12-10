import SwiftUI

public enum AppearanceMode: String, Sendable {
    case light
    case dark

    public var colorScheme: ColorScheme {
        switch self {
        case .light: return .light
        case .dark: return .dark
        }
    }

    public var nsAppearance: NSAppearance? {
        switch self {
        case .light: return NSAppearance(named: .aqua)
        case .dark: return NSAppearance(named: .darkAqua)
        }
    }
}

/// Design tokens matching `apps/desktop/DESIGN-V1.md` (Builtin Light & Merino Dark).
struct Palette {
    let surface: Color
    let surfaceElevated: Color
    let hoverFill: Color
    let subtleFill: Color
    let border: Color
    let textPrimary: Color
    let textSecondary: Color
    let textTertiary: Color
    let statusRunning: Color
    let statusWarning: Color
    let statusFailed: Color
    let statusStopped: Color
    let noticeFill: Color
    let noticeBorder: Color
    let errorFill: Color
    let errorBorder: Color

    static func forScheme(_ scheme: ColorScheme) -> Palette {
        switch scheme {
        case .dark:
            return Palette(
                surface: Color(hex: 0x1A1918),
                surfaceElevated: Color(hex: 0x22211F),
                hoverFill: Color(hex: 0x2A2926),
                subtleFill: Color(hex: 0x242320),
                border: Color(hex: 0x2E2D2A),
                textPrimary: Color(hex: 0xF4F3F1),
                textSecondary: Color(hex: 0x9E9B95),
                textTertiary: Color(hex: 0x6E6B65),
                statusRunning: Color(hex: 0x4ADE80),
                statusWarning: Color(hex: 0xFBBF24),
                statusFailed: Color(hex: 0xF87171),
                statusStopped: Color(hex: 0x6E6B65),
                noticeFill: Color(hex: 0x2B2418),
                noticeBorder: Color(hex: 0x52401E),
                errorFill: Color(hex: 0x2E1B1B),
                errorBorder: Color(hex: 0x5C2828)
            )
        default:
            return Palette(
                surface: Color(hex: 0xFAF9F7),
                surfaceElevated: Color(hex: 0xFFFFFF),
                hoverFill: Color(hex: 0xF0EEEA),
                subtleFill: Color(hex: 0xF4F2EE),
                border: Color(hex: 0xE8E5DF),
                textPrimary: Color(hex: 0x1A1918),
                textSecondary: Color(hex: 0x6B6860),
                textTertiary: Color(hex: 0x96928A),
                statusRunning: Color(hex: 0x16A34A),
                statusWarning: Color(hex: 0xD97706),
                statusFailed: Color(hex: 0xDC2626),
                statusStopped: Color(hex: 0x96928A),
                noticeFill: Color(hex: 0xFEF8EC),
                noticeBorder: Color(hex: 0xF3DFB8),
                errorFill: Color(hex: 0xFEF2F2),
                errorBorder: Color(hex: 0xF5C2C2)
            )
        }
    }
}

extension Color {
    init(hex: UInt32, opacity: Double = 1.0) {
        let r = Double((hex >> 16) & 0xFF) / 255.0
        let g = Double((hex >> 8) & 0xFF) / 255.0
        let b = Double(hex & 0xFF) / 255.0
        self.init(.sRGB, red: r, green: g, blue: b, opacity: opacity)
    }
}
