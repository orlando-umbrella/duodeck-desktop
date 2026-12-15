import Foundation

// swiftc -parse-as-library engine/desktop/EngineState.swift engine/desktop/tests/EngineStateTests.swift -o <out> && <out>

func expect(_ condition: Bool, _ what: String, line: Int = #line) {
    guard !condition else { return }
    print("FAILED line \(line): \(what)"); exit(1)
}

@main
struct EngineStateTests {
    static let start = Date(timeIntervalSince1970: 1_000_000)
    static func at(_ seconds: Double) -> Date { start.addingTimeInterval(seconds) }

    static func main() {
        registration(); launchd(); grantSeenAtOnce(); restartThenAsk(); restartWorks(); listChange(); askedOnlyOnce()
        print("EngineState tests passed")
    }
    static func registration() {
        var slow = EngineWatch(now: start)
        for s in 1..<60 { expect(!slow.shouldRegister(alive: true, now: at(Double(s))), "a live engine is left alone at \(s) s") }
        expect(slow.shouldRegister(alive: true, now: at(60)), "a hung engine is replaced after a minute")
        var gone = EngineWatch(now: start)
        expect(!gone.shouldRegister(alive: false, now: at(4)), "a job being started gets a moment")
        expect(gone.shouldRegister(alive: false, now: at(5)), "a job that does not run is registered again")
        var replaced = EngineWatch(now: start)
        expect(!replaced.shouldRegister(alive: true, now: at(7)), "the old engine is still stopping")
        expect(!replaced.shouldRegister(alive: false, now: at(8)), "the gap between two engines is not a failure")
    }
    static func launchd() {
        expect(launchdPID("gui/501/com.duodeck.engine = {\n\tstate = running\n\tpid = 4242\n}") == 4242, "running job")
        expect(launchdPID("gui/501/com.duodeck.engine = {\n\tstate = not running\n\tlast exit code = 78\n}") == nil, "stopped job")
    }
    static func grantSeenAtOnce() {
        var flow = AccessibilityRestart(asked: false)
        flow.prompted(now: start); flow.listChanged(now: at(10))
        expect(flow.update(trusted: true, restartNeeded: false, session: "a", now: at(11)) == .none, "no restart when the engine sees it")
        expect(flow.update(trusted: false, restartNeeded: false, session: "a", now: at(20)) == .none, "turned off again: nothing to do")
    }
    static func restartThenAsk() {
        var flow = AccessibilityRestart(asked: false)
        expect(flow.update(trusted: false, restartNeeded: false, session: "a", now: start) == .none, "not granted")
        expect(flow.update(trusted: false, restartNeeded: true, session: "a", now: at(1)) == .restart, "restart by itself first")
        expect(flow.update(trusted: false, restartNeeded: true, session: "a", now: at(2)) == .none, "old engine still answering")
        expect(flow.update(trusted: false, restartNeeded: false, session: "b", now: at(6)) == .none, "new engine just up")
        expect(flow.update(trusted: false, restartNeeded: false, session: "b", now: at(11)) == .ask, "still off: ask")
        expect(flow.update(trusted: false, restartNeeded: true, session: "b", now: at(90)) == .none, "ask once")
        flow.prompted(now: at(100))
        expect(flow.update(trusted: false, restartNeeded: true, session: "b", now: at(101)) == .restart, "a new attempt starts over")
        expect(flow.update(trusted: false, restartNeeded: true, session: "b", now: at(131)) == .ask, "the restart never happened")
    }
    static func restartWorks() {
        var flow = AccessibilityRestart(asked: false)
        expect(flow.update(trusted: false, restartNeeded: true, session: "a", now: start) == .restart, "restart")
        expect(flow.update(trusted: true, restartNeeded: false, session: "b", now: at(3)) == .none, "done")
    }
    static func listChange() {
        var flow = AccessibilityRestart(asked: false)
        flow.listChanged(now: start)
        expect(flow.update(trusted: false, restartNeeded: false, session: "a", now: at(9)) == .none, "someone else's change")
        flow.prompted(now: at(10)); flow.listChanged(now: at(20))
        expect(flow.update(trusted: false, restartNeeded: false, session: "a", now: at(22)) == .none, "give the engine time to notice")
        expect(flow.update(trusted: false, restartNeeded: false, session: "a", now: at(25)) == .restart, "it did not")
    }
    static func askedOnlyOnce() {
        var flow = AccessibilityRestart(asked: true)
        expect(flow.update(trusted: false, restartNeeded: true, session: "a", now: start) == .none, "no restart loop after DuoDeck was restarted")
    }
}
