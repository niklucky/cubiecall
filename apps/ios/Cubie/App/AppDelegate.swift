import UIKit

@main
final class AppDelegate: UIResponder, UIApplicationDelegate {
    func application(
        _ application: UIApplication,
        didFinishLaunchingWithOptions launchOptions: [UIApplication.LaunchOptionsKey: Any]?
    ) -> Bool {
        true
    }
}

/// The one window: signing in, or your rooms. A call covers it full screen.
final class SceneDelegate: UIResponder, UIWindowSceneDelegate {
    var window: UIWindow?

    func scene(
        _ scene: UIScene,
        willConnectTo session: UISceneSession,
        options connectionOptions: UIScene.ConnectionOptions
    ) {
        guard let scene = scene as? UIWindowScene else { return }
        let window = UIWindow(windowScene: scene)
        self.window = window
        showRoot()
        window.makeKeyAndVisible()

        let opened = connectionOptions.urlContexts.first?.url
            ?? connectionOptions.userActivities.first(where: { $0.activityType == NSUserActivityTypeBrowsingWeb })?.webpageURL
        if let url = opened {
            take(url)
        }
        joinLaunchLink()
    }

    /// `cubie://join/<room>`, `cubie://invite/<token>`, as on the Mac.
    func scene(_ scene: UIScene, openURLContexts contexts: Set<UIOpenURLContext>) {
        guard let url = contexts.first?.url else { return }
        take(url)
        joinLaunchLink()
    }

    /// A link to the site, opened in the app instead of the browser
    /// (universal links: the site's `apple-app-site-association`).
    func scene(_ scene: UIScene, continue userActivity: NSUserActivity) {
        guard userActivity.activityType == NSUserActivityTypeBrowsingWeb,
              let url = userActivity.webpageURL else { return }
        take(url)
        joinLaunchLink()
    }

    /// Keep the call a link asks for until it can be gone to.
    private func take(_ url: URL) {
        guard let link = AppEnv.shared.client.findLink(text: url.absoluteString) else { return }
        AppEnv.shared.launchLink = link
        AppEnv.shared.launchLinkAsks = true
    }

    /// Signing in, or the tabs: whichever the session says.
    func showRoot() {
        let client = AppEnv.shared.client
        let root: UIViewController = client.signedIn() ? MainTabs() : SignInViewController()
        window?.rootViewController = root
        guard client.signedIn() else { return }
        // An account that never said its name (the app was closed at the
        // question) is asked again before anything else.
        Task { [weak self] in
            guard let account = try? await client.refresh(), account.name.isEmpty else { return }
            self?.window?.rootViewController = SignInViewController(askingName: true)
        }
    }

    /// The session ended (or you signed out): back to signing in.
    static func signedOut() {
        for case let scene as UIWindowScene in UIApplication.shared.connectedScenes {
            (scene.delegate as? SceneDelegate)?.showRoot()
        }
    }

    /// Signed in: on to the rooms, and into the room a link asked for.
    static func signedIn() {
        for case let scene as UIWindowScene in UIApplication.shared.connectedScenes {
            guard let delegate = scene.delegate as? SceneDelegate else { continue }
            delegate.showRoot()
            delegate.joinLaunchLink()
        }
    }

    private func joinLaunchLink() {
        guard AppEnv.shared.client.signedIn(), let link = AppEnv.shared.launchLink,
              let root = window?.rootViewController, root.presentedViewController == nil
        else { return }
        AppEnv.shared.launchLink = nil
        let asks = AppEnv.shared.launchLinkAsks
        AppEnv.shared.launchLinkAsks = false
        // `-room` at launch: straight in.
        if !asks, case let .room(id) = link {
            CallViewController.present(room: id, name: nil, from: root)
            return
        }
        Self.go(to: link, asking: asks, from: root)
    }

    /// Into the call `link` leads to. The server says first whether it can
    /// get you in (and why not); a link from elsewhere asks before joining.
    static func go(to link: Link, asking: Bool, from presenter: UIViewController) {
        let client = AppEnv.shared.client
        Task { @MainActor [weak presenter] in
            do {
                let check = try await client.checkLink(link: link)
                guard let presenter else { return }
                if let title = check.refusalTitle {
                    tell(title, check.refusalDetail, from: presenter)
                    return
                }
                guard asking else {
                    try await accept(link, from: presenter)
                    return
                }
                let ask = UIAlertController(
                    title: check.question,
                    message: "A link opened Cubie to join a call. Your microphone turns on when you join.",
                    preferredStyle: .alert
                )
                ask.addAction(UIAlertAction(title: "Cancel", style: .cancel))
                ask.addAction(UIAlertAction(title: "Join", style: .default) { [weak presenter] _ in
                    Task { @MainActor in
                        guard let presenter else { return }
                        do {
                            try await accept(link, from: presenter)
                        } catch AppError.SignedOut {
                            SceneDelegate.signedOut()
                        } catch {
                            tell("Can’t Join", error.shown, from: presenter)
                        }
                    }
                })
                presenter.present(ask, animated: true)
            } catch AppError.SignedOut {
                SceneDelegate.signedOut()
            } catch {
                if let presenter { tell("Can’t Open This Link", error.shown, from: presenter) }
            }
        }
    }

    /// An invitation is taken first; then the call.
    @MainActor
    private static func accept(_ link: Link, from presenter: UIViewController) async throws {
        let room = try await AppEnv.shared.client.acceptLink(link: link)
        CallViewController.present(room: room, name: nil, from: presenter)
    }

    @MainActor
    private static func tell(_ title: String, _ message: String?, from presenter: UIViewController) {
        let alert = UIAlertController(title: title, message: message, preferredStyle: .alert)
        alert.addAction(UIAlertAction(title: "OK", style: .default))
        presenter.present(alert, animated: true)
    }
}

/// Calls, Rooms, Contacts, Settings: the system's tab bar. The app opens on
/// Calls, or on Rooms while there are no calls to show yet.
final class MainTabs: UITabBarController {
    override func viewDidLoad() {
        super.viewDidLoad()
        func tab(_ root: UIViewController, _ title: String, _ symbol: String) -> UIViewController {
            let navigation = UINavigationController(rootViewController: root)
            navigation.navigationBar.prefersLargeTitles = true
            navigation.tabBarItem = UITabBarItem(title: title, image: UIImage(systemName: symbol), selectedImage: nil)
            return navigation
        }
        viewControllers = [
            tab(CallsViewController(), "Calls", "phone.fill"),
            tab(RoomsViewController(), "Rooms", "bubble.left.and.bubble.right.fill"),
            tab(ContactsViewController(), "Contacts", "person.crop.circle.fill"),
            tab(SettingsViewController(), "Settings", "gear"),
        ]
        selectedIndex = AppEnv.shared.client.calls().isEmpty ? 1 : 0
    }
}
