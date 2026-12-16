import Foundation

// The decisions behind automatic updates, kept free of AppKit, Sparkle and I/O so CI can run them
// (tests/UpdateStateTests.swift).

/// True when release number `a` is older than `b` (`0.1.9` < `0.1.10`); false if either is not numeric.
func isOlder(_ a: String, than b: String) -> Bool {
    let parse = { (v: String) -> [Int]? in
        let parts = v.split(separator: ".", omittingEmptySubsequences: false).map { Int($0) }
        return parts.contains(where: { $0 == nil }) || parts.isEmpty ? nil : parts.map { $0! }
    }
    guard var x = parse(a), var y = parse(b) else { return false }
    let n = max(x.count, y.count)
    x += Array(repeating: 0, count: n - x.count); y += Array(repeating: 0, count: n - y.count)
    return x.lexicographicallyPrecedes(y)
}

/// What is going on at the moment a downloaded update could be installed. Installing restarts the app and the engine,
/// so every phone loses its connection for a few seconds.
struct InstallMoment {
    /// Seconds since the last press, dial turn, pointer or key input from a phone.
    var idle: TimeInterval
    /// A key, pointer button or modifier is held down on a phone.
    var held = false
    var pluginInstall = false
    /// A phone is waiting for its pairing code to be typed.
    var pairing = false
    /// A DuoDeck window, dialog or menu is open.
    var windowOpen = false
    /// Seconds since the update was ready to install.
    var waited: TimeInterval = 0
    /// Pushed as urgent, or the person asked for it.
    var urgent = false
}

enum InstallBlocker: Equatable { case held, pluginInstall, pairing, window, recentInput }

/// Why the update must wait, or nil to install it now. Nothing ever interrupts a held key, a plugin install or pairing.
/// An update that found no quiet moment for a day stops waiting for windows and for a long pause.
func installBlocker(_ moment: InstallMoment) -> InstallBlocker? {
    if moment.held { return .held }
    if moment.pluginInstall { return .pluginInstall }
    if moment.pairing { return .pairing }
    let overdue = moment.waited >= 24 * 3600
    if moment.windowOpen && !moment.urgent && !overdue { return .window }
    let pause: TimeInterval = moment.urgent ? 10 : overdue ? 60 : 300
    return moment.idle < pause ? .recentInput : nil
}

/// A build that failed to install: it is not tried again by itself for a day (a newer build is).
struct FailedUpdate {
    let build: String
    let at: Date
    func blocks(_ candidate: String, now: Date) -> Bool { candidate == build && (0..<24 * 3600).contains(now.timeIntervalSince(at)) }
}

let latestAppcast = URL(string: "https://github.com/orlando-umbrella/duodeck-desktop/releases/latest/download/appcast.xml")!

/// The release number in GitHub's redirect from `latestAppcast` to the newest release's copy; nil for anything else.
func releaseNumber(status: Int, location: String?) -> String? {
    let expected = #/https://github\.com/orlando-umbrella/duodeck-desktop/releases/download/v([0-9]{1,6}\.[0-9]{1,6}\.[0-9]{1,6})/appcast\.xml/#
    guard status == 302, let match = location?.wholeMatch(of: expected) else { return nil }
    return String(match.1)
}

/// When to ask GitHub for the newest release number, and whether the answer is worth an update check. The number is only
/// a hint: Sparkle then reads the feed and verifies the download, so a false one costs a check and nothing else.
struct ReleaseWatch {
    static let interval: TimeInterval = 15 * 60
    /// Between two questions, however often the Mac wakes up.
    static let shortest: TimeInterval = 5 * 60
    private(set) var next: Date
    private var asked = Date.distantPast
    private var failures = 0
    private var handled: String?

    init(now: Date) { next = now.addingTimeInterval(10) }

    /// The network needs a moment after waking up.
    mutating func woke(now: Date) { next = min(next, max(now.addingTimeInterval(30), asked.addingTimeInterval(Self.shortest))) }
    /// Call before asking. `jitter` (0 to 1) keeps Macs from asking in step.
    mutating func asking(now: Date, jitter: Double) {
        asked = now
        next = now.addingTimeInterval(Self.interval * (1 + jitter / 10))
    }
    /// True when Sparkle should check. Failures double the wait, up to four hours.
    mutating func answered(_ number: String?, running: String) -> Bool {
        guard let number else {
            failures = min(failures + 1, 4)
            next = asked.addingTimeInterval(next.timeIntervalSince(asked) * pow(2, Double(failures)))
            return false
        }
        failures = 0
        guard isOlder(running, than: number), number != handled else { return false }
        handled = number
        return true
    }
}

/// "Updated to 0.1.11 today", for a week; nil after that.
func updatedNote(version: String, at: Date?, now: Date, calendar: Calendar = .current) -> String? {
    guard let at, let days = calendar.dateComponents([.day], from: calendar.startOfDay(for: at), to: calendar.startOfDay(for: now)).day,
          (0..<7).contains(days) else { return nil }
    let day = days == 0 ? "today" : days == 1 ? "yesterday" : "on " + calendar.weekdaySymbols[calendar.component(.weekday, from: at) - 1]
    return "Updated to \(version) \(day)"
}
