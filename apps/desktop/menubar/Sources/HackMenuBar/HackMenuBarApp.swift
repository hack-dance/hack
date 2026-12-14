import AppKit
import Foundation
import HackMenuBarCore
import SwiftUI

private let showPopoverNotification = Notification.Name("dance.hack.menubar.show")

struct LaunchOptions {
    var appearance: AppearanceMode?
    var fixture: String?
    var openOnLaunch: Bool = false
    var renderPopoverPath: String?
    var printStatus: Bool = false

    static func parse(_ args: [String]) -> LaunchOptions {
        var opts = LaunchOptions()
        var i = 1
        while i < args.count {
            switch args[i] {
            case "--appearance":
                if i + 1 < args.count {
                    opts.appearance = AppearanceMode(rawValue: args[i + 1].lowercased())
                    i += 1
                }
            case "--fixture":
                if i + 1 < args.count {
                    opts.fixture = args[i + 1]
                    i += 1
                }
            case "--open-on-launch":
                opts.openOnLaunch = true
            case "--render-popover":
                if i + 1 < args.count {
                    opts.renderPopoverPath = args[i + 1]
                    i += 1
                }
            case "--print-status":
                opts.printStatus = true
            default:
                break
            }
            i += 1
        }
        return opts
    }
}

@MainActor
final class MenuBarAppDelegate: NSObject, NSApplicationDelegate, NSPopoverDelegate {
    private let options: LaunchOptions
    private let controller: AppController
    private var statusItem: NSStatusItem?
    private var popover: NSPopover?
    private var keyMonitor: Any?

    init(options: LaunchOptions) {
        self.options = options
        self.controller = AppController(
            appearanceOverride: options.appearance,
            fixtureName: options.fixture
        )
        super.init()
    }

    func applicationDidFinishLaunching(_ notification: Notification) {
        if let renderPath = options.renderPopoverPath {
            renderAndExit(to: renderPath)
            return
        }

        if let appearance = options.appearance?.nsAppearance {
            NSApp.appearance = appearance
        }

        setupStatusItem()
        setupPopover()

        controller.onStatusItemChanged = { [weak self] presentation in
            guard let button = self?.statusItem?.button else { return }
            StatusItemRenderer.apply(presentation, to: button)
        }
        controller.onClosePopover = { [weak self] in
            self?.closePopover()
        }
        controller.start()

        DistributedNotificationCenter.default().addObserver(
            self,
            selector: #selector(handleExternalShowRequest),
            name: showPopoverNotification,
            object: nil
        )

        keyMonitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] event in
            guard let self, self.popover?.isShown == true else { return event }
            if event.modifierFlags.contains(.command) {
                switch event.charactersIgnoringModifiers?.lowercased() {
                case "o":
                    self.controller.openDesktop()
                    return nil
                case "q":
                    self.controller.quit()
                    return nil
                case "r":
                    self.controller.refreshNow()
                    return nil
                default:
                    break
                }
            }
            return event
        }

        if options.openOnLaunch {
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.25) { [weak self] in
                self?.openPopover()
            }
        }
    }

    func applicationWillTerminate(_ notification: Notification) {
        controller.stop()
        DistributedNotificationCenter.default().removeObserver(self)
        if let keyMonitor {
            NSEvent.removeMonitor(keyMonitor)
        }
    }

    private func setupStatusItem() {
        let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
        if let button = item.button {
            button.target = self
            button.action = #selector(togglePopover(_:))
            button.sendAction(on: [.leftMouseUp, .rightMouseUp])
            StatusItemRenderer.apply(controller.snapshot.statusItemPresentation, to: button)
        }
        statusItem = item
    }

    private func setupPopover() {
        let pop = NSPopover()
        pop.behavior = .transient
        pop.animates = true
        pop.delegate = self
        let hosting = NSHostingController(rootView: MenuPopoverView(controller: controller))
        hosting.sizingOptions = [.preferredContentSize]
        pop.contentViewController = hosting
        if let appearance = options.appearance?.nsAppearance {
            pop.appearance = appearance
        }
        popover = pop
    }

    @objc private func togglePopover(_ sender: AnyObject?) {
        guard let popover else { return }
        if popover.isShown {
            closePopover()
        } else {
            openPopover()
        }
    }

    @objc private func handleExternalShowRequest(_ notification: Notification) {
        openPopover()
    }

    private func openPopover() {
        guard let button = statusItem?.button, let popover else { return }
        controller.refreshNow()
        NSApp.activate(ignoringOtherApps: true)
        popover.show(relativeTo: button.bounds, of: button, preferredEdge: .minY)
        popover.contentViewController?.view.window?.makeKey()
    }

    private func closePopover() {
        popover?.performClose(nil)
    }

    private func renderAndExit(to path: String) {
        if let appearance = options.appearance?.nsAppearance {
            NSApp.appearance = appearance
        }

        let finalize: @MainActor () -> Void = { [weak self] in
            guard let self else { return }
            let scheme = self.options.appearance?.colorScheme ?? .light
            let palette = Palette.forScheme(scheme)
            let root = MenuPopoverView(controller: self.controller)
                .clipShape(RoundedRectangle(cornerRadius: 10))
                .overlay(
                    RoundedRectangle(cornerRadius: 10)
                        .strokeBorder(palette.border, lineWidth: 1)
                )
                .shadow(color: Color.black.opacity(scheme == .dark ? 0.45 : 0.14), radius: 10, x: 0, y: 4)
                .padding(18)
                .background(scheme == .dark ? Color(hex: 0x111110) : Color(hex: 0xEEEDE9))

            let hosting = NSHostingView(rootView: root)
            if let appearance = self.options.appearance?.nsAppearance {
                hosting.appearance = appearance
            }
            let size = hosting.fittingSize
            hosting.frame = NSRect(origin: .zero, size: size)

            let window = NSWindow(
                contentRect: NSRect(origin: .zero, size: size),
                styleMask: [.borderless],
                backing: .buffered,
                defer: false
            )
            if let appearance = self.options.appearance?.nsAppearance {
                window.appearance = appearance
            }
            window.isOpaque = false
            window.backgroundColor = .clear
            window.contentView = hosting
            window.layoutIfNeeded()
            hosting.layoutSubtreeIfNeeded()

            let scale: CGFloat = 2.0
            let pixelW = max(1, Int(ceil(size.width * scale)))
            let pixelH = max(1, Int(ceil(size.height * scale)))
            guard let rep = NSBitmapImageRep(
                bitmapDataPlanes: nil,
                pixelsWide: pixelW,
                pixelsHigh: pixelH,
                bitsPerSample: 8,
                samplesPerPixel: 4,
                hasAlpha: true,
                isPlanar: false,
                colorSpaceName: .deviceRGB,
                bytesPerRow: 0,
                bitsPerPixel: 0
            ) else {
                fputs("hack-menubar: failed to allocate bitmap\n", stderr)
                exit(1)
            }
            rep.size = size
            hosting.cacheDisplay(in: hosting.bounds, to: rep)

            guard let png = rep.representation(using: .png, properties: [:]) else {
                fputs("hack-menubar: failed to encode PNG\n", stderr)
                exit(1)
            }
            do {
                try png.write(to: URL(fileURLWithPath: path))
                exit(0)
            } catch {
                fputs("hack-menubar: failed to write PNG: \(error.localizedDescription)\n", stderr)
                exit(1)
            }
        }

        if options.fixture != nil {
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.1, execute: finalize)
        } else {
            Task { @MainActor [weak self] in
                await self?.controller.fetchOnce()
                try? await Task.sleep(for: .milliseconds(100))
                finalize()
            }
        }
    }
}

@main
enum HackMenuBarMain {
    @MainActor
    static func main() {
        let options = LaunchOptions.parse(CommandLine.arguments)

        if options.printStatus {
            let discovery = CliDiscovery.discover()
            if let cli = discovery.selected {
                print("cli=\(cli.path) channel=\(cli.channel.rawValue)")
            } else {
                print("cli=missing")
            }
            exit(0)
        }

        // Single-instance guard when running interactively as the bundled helper.
        if options.renderPopoverPath == nil, options.fixture == nil,
           let bundleId = Bundle.main.bundleIdentifier, !bundleId.isEmpty
        {
            let existing = NSRunningApplication.runningApplications(withBundleIdentifier: bundleId)
                .filter { $0.processIdentifier != ProcessInfo.processInfo.processIdentifier }
            if !existing.isEmpty {
                DistributedNotificationCenter.default().post(
                    name: showPopoverNotification,
                    object: nil
                )
                exit(0)
            }
        }

        let app = NSApplication.shared
        app.setActivationPolicy(.accessory)
        let delegate = MenuBarAppDelegate(options: options)
        app.delegate = delegate
        withExtendedLifetime(delegate) {
            app.run()
        }
    }
}
