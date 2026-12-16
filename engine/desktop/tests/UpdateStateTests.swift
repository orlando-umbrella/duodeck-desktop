import Foundation

// swiftc -parse-as-library engine/desktop/UpdateState.swift engine/desktop/tests/UpdateStateTests.swift -o <out> && <out>

func expect(_ condition: Bool, _ what: String, line: Int = #line) {
    guard !condition else { return }
    print("FAILED line \(line): \(what)"); exit(1)
}

@main
struct UpdateStateTests {
    static let start = Date(timeIntervalSince1970: 1_000_000)
    static func at(_ seconds: Double) -> Date { start.addingTimeInterval(seconds) }

    static func main() {
        versions(); quietMoment(); blockers(); afterADay(); urgent(); failedUpdate()
        redirects(); sameReleaseOnce(); schedule(); note()
        print("UpdateState tests passed")
    }
    static func versions() {
        expect(isOlder("0.1.9", than: "0.1.10"), "numbers, not text")
        expect(!isOlder("0.1.10", than: "0.1.9"), "older release")
        expect(!isOlder("0.1.10", than: "0.1.10"), "same release")
        expect(!isOlder("0.1.x", than: "0.1.10") && !isOlder("0.1.10", than: ""), "not a release number")
    }
    static func quietMoment() {
        expect(installBlocker(InstallMoment(idle: 299)) == .recentInput, "under five minutes")
        expect(installBlocker(InstallMoment(idle: 300)) == nil, "five quiet minutes")
    }
    static func blockers() {
        expect(installBlocker(InstallMoment(idle: 900, held: true)) == .held, "held key")
        expect(installBlocker(InstallMoment(idle: 900, pluginInstall: true)) == .pluginInstall, "plugin install")
        expect(installBlocker(InstallMoment(idle: 900, pairing: true)) == .pairing, "pairing code")
        expect(installBlocker(InstallMoment(idle: 900, windowOpen: true)) == .window, "window")
    }
    static func afterADay() {
        let day: TimeInterval = 24 * 3600
        expect(installBlocker(InstallMoment(idle: 60, waited: day - 1)) == .recentInput, "not a day yet")
        expect(installBlocker(InstallMoment(idle: 59, waited: day)) == .recentInput, "no gap yet")
        expect(installBlocker(InstallMoment(idle: 60, waited: day)) == nil, "the next 60 s gap")
        expect(installBlocker(InstallMoment(idle: 60, windowOpen: true, waited: day)) == nil, "a window left open")
        expect(installBlocker(InstallMoment(idle: 60, held: true, waited: day)) == .held, "still not while a key is held")
        expect(installBlocker(InstallMoment(idle: 60, pluginInstall: true, waited: day)) == .pluginInstall, "nor during an install")
        expect(installBlocker(InstallMoment(idle: 60, pairing: true, waited: day)) == .pairing, "nor while pairing")
    }
    static func urgent() {
        expect(installBlocker(InstallMoment(idle: 10, windowOpen: true, urgent: true)) == nil, "a short gap is enough")
        expect(installBlocker(InstallMoment(idle: 9, urgent: true)) == .recentInput, "input in progress")
        expect(installBlocker(InstallMoment(idle: 10, held: true, urgent: true)) == .held, "held key")
        expect(installBlocker(InstallMoment(idle: 10, pluginInstall: true, urgent: true)) == .pluginInstall, "plugin install")
    }
    static func failedUpdate() {
        let failed = FailedUpdate(build: "12", at: start)
        expect(failed.blocks("12", now: at(3600)), "no retry every hour")
        expect(!failed.blocks("12", now: at(24 * 3600)), "once a day")
        expect(!failed.blocks("13", now: at(1)), "a newer build is tried at once")
        expect(!failed.blocks("12", now: at(-60)), "a clock set back does not block for ever")
    }
    static func redirects() {
        let base = "https://github.com/orlando-umbrella/duodeck-desktop/releases/download/"
        expect(releaseNumber(status: 302, location: base + "v0.1.10/appcast.xml") == "0.1.10", "GitHub's redirect")
        expect(releaseNumber(status: 200, location: base + "v0.1.10/appcast.xml") == nil, "not a redirect")
        expect(releaseNumber(status: 302, location: nil) == nil, "no location")
        for odd in [
            base + "0.1.10/appcast.xml", base + "v0.1/appcast.xml", base + "v0.1.10.1/appcast.xml", base + "v0.1.10-beta/appcast.xml",
            base + "v0.1.10/appcast.xml?x=1", base + "v0.1.10/appcast.xml\n", base + "v0.1.10/other.xml", base + "v٠.١.٢/appcast.xml",
            base + "v0.1.99999999999999999999/appcast.xml",
            "http://github.com/orlando-umbrella/duodeck-desktop/releases/download/v9.9.9/appcast.xml",
            "https://github.com.example.com/orlando-umbrella/duodeck-desktop/releases/download/v9.9.9/appcast.xml",
            "https://example.com/?" + base + "v9.9.9/appcast.xml",
            "https://github.com/someone-else/duodeck-desktop/releases/download/v9.9.9/appcast.xml",
        ] { expect(releaseNumber(status: 302, location: odd) == nil, odd) }
    }
    static func sameReleaseOnce() {
        var watch = ReleaseWatch(now: start)
        expect(!watch.answered("0.1.10", running: "0.1.10"), "already running it")
        expect(watch.answered("0.1.11", running: "0.1.10"), "a new release")
        expect(!watch.answered("0.1.11", running: "0.1.10"), "the same one again")
        expect(!watch.answered("0.1.9", running: "0.1.10"), "an older one")
        expect(watch.answered("0.1.12", running: "0.1.10"), "the next one")
    }
    static func schedule() {
        var watch = ReleaseWatch(now: start)
        expect(watch.next == at(10), "soon after launch")
        watch.asking(now: at(10), jitter: 0.5); _ = watch.answered("0.1.10", running: "0.1.10")
        expect(watch.next == at(10 + 945), "every 15 minutes, with jitter")
        watch.woke(now: at(20))
        expect(watch.next == at(310), "waking up often does not ask more often")
        watch.woke(now: at(305))
        expect(watch.next == at(310), "waking up never delays it")
        var asleep = ReleaseWatch(now: start)
        asleep.asking(now: start, jitter: 0); asleep.woke(now: at(600))
        expect(asleep.next == at(630), "soon after waking up")
        var last: TimeInterval = 0
        for _ in 0..<8 {
            watch.asking(now: start, jitter: 0)
            expect(!watch.answered(nil, running: "0.1.10"), "an error is no reason to check")
            let wait = watch.next.timeIntervalSince(start)
            expect(wait >= last && wait >= 1800 && wait <= 4 * 3600, "backs off: \(wait)")
            last = wait
        }
        expect(last == 4 * 3600, "up to four hours")
        watch.asking(now: start, jitter: 0); _ = watch.answered("0.1.10", running: "0.1.10")
        expect(watch.next == at(900), "back to normal after an answer")
    }
    static func note() {
        var calendar = Calendar(identifier: .gregorian)
        calendar.timeZone = TimeZone(identifier: "UTC")!; calendar.locale = Locale(identifier: "en_US")
        let noon = Date(timeIntervalSince1970: 1_797_422_400) // Wednesday 16 December 2026, 12:00 UTC
        func text(_ days: Double) -> String? { updatedNote(version: "0.1.11", at: noon, now: noon.addingTimeInterval(days * 86400), calendar: calendar) }
        expect(text(0) == "Updated to 0.1.11 today", "today")
        expect(text(0.6) == "Updated to 0.1.11 yesterday", "after midnight")
        expect(text(3) == "Updated to 0.1.11 on Wednesday", "this week")
        expect(text(7) == nil, "old news")
        expect(updatedNote(version: "0.1.11", at: nil, now: noon) == nil, "never updated")
    }
}
