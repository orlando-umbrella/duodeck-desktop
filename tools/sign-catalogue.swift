// The signing side of the engine's remote catalogue (engine/src/install/remote.rs). Run through tools/sign-catalogue.
// Ed25519 over the exact bytes of docs/catalogue/catalogue.json; the signature file is that signature in base64.
import CryptoKit
import Foundation
import Security

let service = "DuoDeck catalogue signing key"
let account = "ed25519"
let root = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent()

func fail(_ message: String) -> Never {
    FileHandle.standardError.write(Data("sign-catalogue: \(message)\n".utf8))
    exit(1)
}

func keychainSeed() -> Data? {
    let query: [String: Any] = [
        kSecClass as String: kSecClassGenericPassword,
        kSecAttrService as String: service,
        kSecAttrAccount as String: account,
        kSecReturnData as String: true,
        kSecMatchLimit as String: kSecMatchLimitOne,
    ]
    var out: CFTypeRef?
    guard SecItemCopyMatching(query as CFDictionary, &out) == errSecSuccess, let data = out as? Data,
          let text = String(data: data, encoding: .utf8) else { return nil }
    return Data(base64Encoded: text.trimmingCharacters(in: .whitespacesAndNewlines))
}

func keychainKey() -> Curve25519.Signing.PrivateKey {
    guard let seed = keychainSeed() else { fail("no keychain item \"\(service)\"; run tools/sign-catalogue --generate once") }
    guard let key = try? Curve25519.Signing.PrivateKey(rawRepresentation: seed) else { fail("the keychain item is not a 32-byte Ed25519 seed") }
    return key
}

func generate() {
    if keychainSeed() != nil { fail("\"\(service)\" already exists in the keychain; refusing to replace it") }
    let key = Curve25519.Signing.PrivateKey()
    let item: [String: Any] = [
        kSecClass as String: kSecClassGenericPassword,
        kSecAttrService as String: service,
        kSecAttrAccount as String: account,
        kSecAttrLabel as String: service,
        kSecValueData as String: Data(key.rawRepresentation.base64EncodedString().utf8),
    ]
    let status = SecItemAdd(item as CFDictionary, nil)
    guard status == errSecSuccess else { fail("could not add the keychain item (status \(status))") }
    print(key.publicKey.rawRepresentation.base64EncodedString())
    FileHandle.standardError.write(Data("Pin this public key as PUBLIC_KEY in engine/src/install/remote.rs. Back up the keychain item; a lost key means an engine release to pin a new one.\n".utf8))
}

struct Header: Decodable { let schemaVersion: Int; let updatedAt: String }

func header(_ data: Data, _ name: String) -> Header {
    guard let h = try? JSONDecoder().decode(Header.self, from: data) else { fail("\(name) is not a catalogue (schemaVersion, updatedAt)") }
    guard h.schemaVersion == 1 else { fail("\(name): the engine reads schemaVersion 1 only") }
    guard h.updatedAt.range(of: #"^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\dZ$"#, options: .regularExpression) != nil else {
        fail("\(name): updatedAt must look like 2026-12-15T10:00:00Z")
    }
    return h
}

/// The PUBLIC_KEY pinned in the engine source, or nil when none is pinned yet.
func pinnedKey() -> String? {
    guard let source = try? String(contentsOf: root.appendingPathComponent("engine/src/install/remote.rs"), encoding: .utf8),
          let line = source.split(separator: "\n").first(where: { $0.hasPrefix("pub const PUBLIC_KEY: &str = ") }) else { return nil }
    let value = line.split(separator: "\"").dropFirst().first.map(String.init) ?? ""
    return value.isEmpty ? nil : value
}

func sign(source: URL, outDir: URL, key: Curve25519.Signing.PrivateKey, checkPinned: Bool) throws {
    let bytes = try Data(contentsOf: source)
    let new = header(bytes, source.lastPathComponent)
    let out = outDir.appendingPathComponent("catalogue.json")
    if let old = try? Data(contentsOf: out) {
        let published = header(old, "published catalogue")
        // The engine refuses a catalogue that is not newer than the one it has.
        if old != bytes && new.updatedAt <= published.updatedAt {
            fail("updatedAt \(new.updatedAt) must be later than the published \(published.updatedAt); bump it in \(source.lastPathComponent)")
        }
    }
    let signature = try key.signature(for: bytes)
    guard key.publicKey.isValidSignature(signature, for: bytes) else { fail("signature did not verify") }
    try FileManager.default.createDirectory(at: outDir, withIntermediateDirectories: true)
    try bytes.write(to: out, options: .atomic)
    try Data((signature.base64EncodedString() + "\n").utf8).write(to: outDir.appendingPathComponent("catalogue.json.sig"), options: .atomic)
    let publicKey = key.publicKey.rawRepresentation.base64EncodedString()
    print("Signed \(new.updatedAt) -> \(out.path)(.sig)")
    if checkPinned {
        switch pinnedKey() {
        case nil: print("Note: the engine pins no key yet (remote.rs PUBLIC_KEY is empty): set it to \(publicKey)")
        case publicKey?: print("Matches the key pinned in the engine.")
        case let other?: fail("this key (\(publicKey)) is not the one pinned in the engine (\(other)); engines would refuse it")
        }
    }
}

func selfTest() throws {
    let dir = FileManager.default.temporaryDirectory.appendingPathComponent("sign-catalogue-\(UUID().uuidString)")
    defer { try? FileManager.default.removeItem(at: dir) }
    try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
    let catalogue = root.appendingPathComponent("catalogue/catalogue.json")
    _ = header(try Data(contentsOf: catalogue), "catalogue/catalogue.json")
    let key = Curve25519.Signing.PrivateKey()
    let out = dir.appendingPathComponent("out")
    try sign(source: catalogue, outDir: out, key: key, checkPinned: false)
    let bytes = try Data(contentsOf: out.appendingPathComponent("catalogue.json"))
    let text = try String(contentsOf: out.appendingPathComponent("catalogue.json.sig"), encoding: .utf8)
    guard let signature = Data(base64Encoded: text.trimmingCharacters(in: .whitespacesAndNewlines)), signature.count == 64,
          key.publicKey.isValidSignature(signature, for: bytes),
          !key.publicKey.isValidSignature(signature, for: bytes + Data("\n".utf8)) else { fail("self-test: signature check failed") }
    print("self-test ok")
}

let args = Array(CommandLine.arguments.dropFirst())
do {
    switch args.first {
    case "--generate": generate()
    case "--public-key": print(keychainKey().publicKey.rawRepresentation.base64EncodedString())
    case "--self-test": try selfTest()
    case nil: try sign(source: root.appendingPathComponent("catalogue/catalogue.json"), outDir: root.appendingPathComponent("docs/catalogue"), key: keychainKey(), checkPinned: true)
    default: fail("unknown argument \(args[0]); see tools/sign-catalogue")
    }
} catch {
    fail("\(error)")
}
