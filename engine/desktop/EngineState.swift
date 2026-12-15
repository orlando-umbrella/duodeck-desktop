import Foundation

// The decisions behind engine start and the Accessibility grant, kept free of AppKit and I/O so CI can run them
// (tests/EngineStateTests.swift).

/// Decides when a login item that does not answer has to be registered again. That kills whatever runs, so an engine
/// that is alive but slow (macOS checks every new binary after an update) gets a minute; one that is not running gets 5 s.
struct EngineWatch {
    private let start: Date
    private var lastAlive: Date
    init(now: Date) { start = now; lastAlive = now }
    mutating func shouldRegister(alive: Bool, now: Date) -> Bool {
        if alive { lastAlive = now }
        return now.timeIntervalSince(lastAlive) >= 5 || now.timeIntervalSince(start) >= 60
    }
}

/// The process launchd runs for a job, from `launchctl print`; nil when it runs none.
func launchdPID(_ output: String) -> Int32? {
    for line in output.split(separator: "\n") {
        let line = line.trimmingCharacters(in: .whitespaces)
        if line.hasPrefix("pid = ") { return Int32(line.dropFirst(6)) }
    }
    return nil
}

/// Gets a new Accessibility grant to take effect: restart the engine once on its own, and if that does not help, ask the
/// person. A grant counts as made when the engine says a fresh process has it, or when macOS reports a change to the
/// Accessibility list within two minutes of the prompt and the engine still sees nothing.
struct AccessibilityRestart {
    enum Action: Equatable { case none, restart, ask }
    private enum Stage { case watching, restarted(session: String, at: Date, answeredAt: Date?), asked }
    private static let watch: TimeInterval = 120
    /// Time for a running engine to notice by itself.
    private static let settle: TimeInterval = 5
    /// The restart did not produce a new engine.
    private static let giveUp: TimeInterval = 30
    private var promptedAt: Date?
    private var listChangedAt: Date?
    private var stage: Stage

    /// `asked`: the person already restarted DuoDeck for this; do not go round again by ourselves.
    init(asked: Bool) { stage = asked ? .asked : .watching }

    mutating func prompted(now: Date) { promptedAt = now; listChangedAt = nil; stage = .watching }
    mutating func listChanged(now: Date) {
        guard let promptedAt, now.timeIntervalSince(promptedAt) < Self.watch else { return }
        listChangedAt = now
    }
    /// Called with every status the engine answers; `session` differs for every engine process.
    mutating func update(trusted: Bool, restartNeeded: Bool, session: String, now: Date) -> Action {
        if trusted { promptedAt = nil; listChangedAt = nil; stage = .watching; return .none }
        switch stage {
        case .watching:
            let changed = listChangedAt.map { now.timeIntervalSince($0) >= Self.settle } ?? false
            guard restartNeeded || changed else { return .none }
            stage = .restarted(session: session, at: now, answeredAt: nil)
            return .restart
        case let .restarted(old, at, answeredAt):
            if session == old {
                guard now.timeIntervalSince(at) >= Self.giveUp else { return .none }
            } else if let answeredAt {
                guard now.timeIntervalSince(answeredAt) >= Self.settle else { return .none }
            } else {
                stage = .restarted(session: old, at: at, answeredAt: now)
                return .none
            }
            stage = .asked
            return .ask
        case .asked:
            return .none
        }
    }
}
