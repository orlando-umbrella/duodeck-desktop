// Makes a throwaway Sparkle EdDSA key pair for tests: `swift ed25519.swift <private-key-file>` prints the
// public key (SUPublicEDKey) and writes the private seed (base64, the format `sign_update --ed-key-file` reads).
// Production keys come from Sparkle's `generate_keys` instead (see docs/DESKTOP-DISTRIBUTION.md).
import CryptoKit
import Foundation
let key = Curve25519.Signing.PrivateKey()
try key.rawRepresentation.base64EncodedString().write(toFile: CommandLine.arguments[1], atomically: false, encoding: .utf8)
try FileManager.default.setAttributes([.posixPermissions: 0o600], ofItemAtPath: CommandLine.arguments[1])
print(key.publicKey.rawRepresentation.base64EncodedString())
