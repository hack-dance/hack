import AppKit
import HackMenuBarCore
import SwiftUI

/// Renders the pixel-art Hack mark (`apps/desktop/app/assets/hack-mark.svg`, 24x24 grid)
/// both as an AppKit `NSStatusItem` image and as a SwiftUI view inside the popover header.
enum HackMarkGeometry {
    static let gridSize: CGFloat = 24.0

    /// Exact silhouette of `hack-mark.svg` (24x24 viewBox) expressed as 4
    /// contiguous rectangles so fractional DPI scaling never introduces seams.
    static let rects: [CGRect] = [
        CGRect(x: 4, y: 2, width: 6, height: 20),   // left stem
        CGRect(x: 10, y: 8, width: 8, height: 4),   // upper arch
        CGRect(x: 18, y: 10, width: 2, height: 2),  // corner step
        CGRect(x: 14, y: 12, width: 6, height: 10), // right leg
    ]
}

struct HackMarkView: View {
    let size: CGFloat
    let color: Color

    var body: some View {
        Canvas { context, canvasSize in
            let scale = min(canvasSize.width, canvasSize.height) / HackMarkGeometry.gridSize
            let offsetX = (canvasSize.width - HackMarkGeometry.gridSize * scale) * 0.5
            let offsetY = (canvasSize.height - HackMarkGeometry.gridSize * scale) * 0.5
            for r in HackMarkGeometry.rects {
                let scaled = CGRect(
                    x: offsetX + r.origin.x * scale,
                    y: offsetY + r.origin.y * scale,
                    width: r.width * scale,
                    height: r.height * scale
                )
                context.fill(Path(scaled), with: .color(color))
            }
        }
        .frame(width: size, height: size)
        .accessibilityHidden(true)
    }
}

@MainActor
enum StatusItemRenderer {
    static func apply(_ presentation: StatusItemPresentation, to button: NSStatusBarButton) {
        switch presentation.icon {
        case .daemonOff:
            button.image = makeIcon(alpha: 0.38, dotColor: nil, isTemplate: true)
            button.title = ""
            button.imagePosition = .imageOnly

        case .idle:
            button.image = makeIcon(alpha: 1.0, dotColor: nil, isTemplate: true)
            button.title = ""
            button.imagePosition = .imageOnly

        case .running(let count):
            button.image = makeIcon(alpha: 1.0, dotColor: nil, isTemplate: true)
            let font = NSFont.monospacedDigitSystemFont(ofSize: 12, weight: .medium)
            button.attributedTitle = NSAttributedString(
                string: " \(count)",
                attributes: [
                    .font: font,
                    .baselineOffset: 0.5,
                ]
            )
            button.imagePosition = .imageLeading

        case .transitioning:
            button.image = makeIcon(alpha: 1.0, dotColor: .systemOrange, isTemplate: false)
            button.title = ""
            button.imagePosition = .imageOnly

        case .unknown:
            button.image = makeIcon(alpha: 1.0, dotColor: .secondaryLabelColor, isTemplate: false)
            button.title = ""
            button.imagePosition = .imageOnly

        case .failure:
            button.image = makeIcon(alpha: 1.0, dotColor: .systemRed, isTemplate: false)
            button.title = ""
            button.imagePosition = .imageOnly
        }
        button.toolTip = presentation.toolTip
        button.setAccessibilityLabel(presentation.accessibilityLabel)
    }

    static func makeIcon(alpha: CGFloat, dotColor: NSColor?, isTemplate: Bool) -> NSImage {
        let size = NSSize(width: 18, height: 18)
        let image = NSImage(size: size, flipped: true) { bounds in
            let glyphSize: CGFloat = 15.0
            let scale = glyphSize / HackMarkGeometry.gridSize
            let originX = (bounds.width - glyphSize) * 0.5
            let originY = (bounds.height - glyphSize) * 0.5

            let ink: NSColor = isTemplate
                ? NSColor.black.withAlphaComponent(alpha)
                : NSColor.labelColor.withAlphaComponent(alpha)
            ink.setFill()

            for r in HackMarkGeometry.rects {
                let rect = CGRect(
                    x: originX + r.origin.x * scale,
                    y: originY + r.origin.y * scale,
                    width: r.width * scale,
                    height: r.height * scale
                )
                NSBezierPath(rect: rect).fill()
            }

            if let dotColor {
                let dotDiameter: CGFloat = 5.5
                let dotRect = CGRect(
                    x: bounds.width - dotDiameter - 0.5,
                    y: bounds.height - dotDiameter - 0.5,
                    width: dotDiameter,
                    height: dotDiameter
                )
                dotColor.setFill()
                NSBezierPath(ovalIn: dotRect).fill()
            }
            return true
        }
        image.isTemplate = isTemplate
        return image
    }
}
