import Foundation
#if canImport(CryptoKit)
import CryptoKit
#endif
#if canImport(Security)
import Security
#endif

/// Pure SHA-256 certificate & SubjectPublicKeyInfo (SPKI) pin verification helpers
/// for self-signed Kore daemon HTTPS & WSS certificates.
public enum KoreTLSVerifier {
    /// Compute SHA-256 digest of a DER-encoded X.509 certificate.
    public static func certificateSHA256(der: Data) -> Data {
        #if canImport(CryptoKit)
        return Data(SHA256.hash(data: der))
        #else
        return Data()
        #endif
    }

    /// Compute SHA-256 digest of the SubjectPublicKeyInfo DER extracted from an X.509 certificate.
    public static func spkiSHA256(der: Data) -> Data? {
        guard let spki = extractSPKIDER(from: der) else { return nil }
        #if canImport(CryptoKit)
        return Data(SHA256.hash(data: spki))
        #else
        return nil
        #endif
    }

    /// Canonical `sha256:<64hex>` fingerprint string for a DER-encoded certificate.
    public static func certificateFingerprint(der: Data) -> String {
        KoreTLSPin.certSHA256(certificateSHA256(der: der)).canonical
    }

    /// Canonical `spki-sha256:<64hex>` fingerprint string for a DER-encoded certificate.
    public static func spkiFingerprint(der: Data) -> String? {
        guard let digest = spkiSHA256(der: der) else { return nil }
        return KoreTLSPin.spkiSHA256(digest).canonical
    }

    /// Constant-time check of a DER-encoded leaf X.509 certificate against `pin`.
    public static func matches(certificateDER: Data, pin: KoreTLSPin) -> Bool {
        switch pin {
        case .certSHA256(let expected):
            let actual = certificateSHA256(der: certificateDER)
            return KoreTLSPin.constantTimeEqual(actual, expected)
        case .spkiSHA256(let expected):
            guard let actual = spkiSHA256(der: certificateDER) else { return false }
            return KoreTLSPin.constantTimeEqual(actual, expected)
        }
    }

    #if canImport(Security)
    /// Extract the leaf certificate DER from a `SecTrust` object and verify it against `pin`.
    public static func matches(trust: SecTrust, pin: KoreTLSPin) -> Bool {
        guard let chain = SecTrustCopyCertificateChain(trust) as? [SecCertificate],
              let leaf = chain.first else {
            return false
        }
        let der = SecCertificateCopyData(leaf) as Data
        return matches(certificateDER: der, pin: pin)
    }
    #endif

    /// Extract the raw SubjectPublicKeyInfo TLV (including SEQUENCE tag & length)
    /// from a DER-encoded X.509 certificate per RFC 5280 §4.1.
    public static func extractSPKIDER(from certDER: Data) -> Data? {
        let bytes = [UInt8](certDER)
        guard let (certBody, _) = readDERTLV(bytes, offset: 0, expectedTag: 0x30) else { return nil }
        guard let (tbs, _) = readDERTLV(certBody, offset: 0, expectedTag: 0x30) else { return nil }

        var cursor = 0
        // Optional [0] EXPLICIT Version (tag 0xA0)
        if cursor < tbs.count && tbs[cursor] == 0xA0 {
            guard let (_, next) = readDERTLVAny(tbs, offset: cursor) else { return nil }
            cursor = next
        }
        // 1. serialNumber (INTEGER 0x02)
        guard let (_, n1) = readDERTLV(tbs, offset: cursor, expectedTag: 0x02) else { return nil }
        // 2. signature AlgorithmIdentifier (SEQUENCE 0x30)
        guard let (_, n2) = readDERTLV(tbs, offset: n1, expectedTag: 0x30) else { return nil }
        // 3. issuer Name (SEQUENCE 0x30)
        guard let (_, n3) = readDERTLV(tbs, offset: n2, expectedTag: 0x30) else { return nil }
        // 4. validity Validity (SEQUENCE 0x30)
        guard let (_, n4) = readDERTLV(tbs, offset: n3, expectedTag: 0x30) else { return nil }
        // 5. subject Name (SEQUENCE 0x30)
        guard let (_, n5) = readDERTLV(tbs, offset: n4, expectedTag: 0x30) else { return nil }
        // 6. subjectPublicKeyInfo (SEQUENCE 0x30) — keep outer tag + length + body
        guard let (_, n6) = readDERTLV(tbs, offset: n5, expectedTag: 0x30) else { return nil }
        return Data(tbs[n5..<n6])
    }

    private static func readDERTLV(_ input: [UInt8], offset: Int, expectedTag: UInt8) -> ([UInt8], Int)? {
        guard offset < input.count, input[offset] == expectedTag else { return nil }
        return readDERTLVAny(input, offset: offset)
    }

    private static func readDERTLVAny(_ input: [UInt8], offset: Int) -> ([UInt8], Int)? {
        guard offset + 1 < input.count else { return nil }
        guard let (length, lenBytes) = readDERLength(input, offset: offset + 1) else { return nil }
        let bodyStart = offset + 1 + lenBytes
        let end = bodyStart + length
        guard end <= input.count else { return nil }
        return (Array(input[bodyStart..<end]), end)
    }

    private static func readDERLength(_ input: [UInt8], offset: Int) -> (Int, Int)? {
        guard offset < input.count else { return nil }
        let first = input[offset]
        if first & 0x80 == 0 {
            return (Int(first), 1)
        }
        let count = Int(first & 0x7F)
        guard count > 0, count <= 4, offset + 1 + count <= input.count else { return nil }
        var len = 0
        for i in 0..<count {
            len = (len << 8) | Int(input[offset + 1 + i])
        }
        return (len, 1 + count)
    }
}

/// `URLSessionDelegate` enforcing SHA-256 certificate or SPKI fingerprint pinning for
/// self-signed HTTPS and WSS Kore daemon endpoints across LAN/cross-subnet/cross-network links.
public final class KoreTLSDelegate: NSObject, URLSessionDelegate, @unchecked Sendable {
    public let pin: KoreTLSPin?

    public init(pin: KoreTLSPin?) {
        self.pin = pin
        super.init()
    }

    /// Create an ephemeral `URLSession` configured with this TLS pinning delegate.
    public func makeSession(
        configuration: URLSessionConfiguration = .ephemeral,
        delegateQueue: OperationQueue? = nil
    ) -> URLSession {
        URLSession(configuration: configuration, delegate: self, delegateQueue: delegateQueue)
    }

    public func urlSession(
        _ session: URLSession,
        didReceive challenge: URLAuthenticationChallenge,
        completionHandler: @escaping (URLSession.AuthChallengeDisposition, URLCredential?) -> Void
    ) {
        guard challenge.protectionSpace.authenticationMethod == NSURLAuthenticationMethodServerTrust,
              let serverTrust = challenge.protectionSpace.serverTrust else {
            completionHandler(.performDefaultHandling, nil)
            return
        }

        guard let pin else {
            // No pin configured: delegate strictly to OS CA trust validation.
            completionHandler(.performDefaultHandling, nil)
            return
        }

        #if canImport(Security)
        if KoreTLSVerifier.matches(trust: serverTrust, pin: pin) {
            completionHandler(.useCredential, URLCredential(trust: serverTrust))
        } else {
            // Fail closed on any certificate/SPKI mismatch.
            completionHandler(.cancelAuthenticationChallenge, nil)
        }
        #else
        completionHandler(.cancelAuthenticationChallenge, nil)
        #endif
    }
}
