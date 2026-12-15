import Foundation

// Exercise the production WebSocket client and the exact paged adapter the
// Mac invokes through its C callback. All credentials belong to the fixture.
func checkPagedController() async throws {
    let setup = try JSONDecoder().decode([String: String].self, from: Data(readLine()!.utf8))
    let credentials = RelayCredentials(
        relayURL: URL(string: setup["url"]!)!, macID: "mac-1", relayToken: "test-token",
        e2eKey: Data(base64Encoded: setup["key"]!)!
    )
    let connection = RemoteRelayConnection(credentials: credentials, deviceID: "dev1")
    let session = setup["session"]!
    let auth = setup["auth"]!
    let boot = try await connection.performForPagedController(
        request: RelayTunnelRequest(id: 1, method: "GET", path: "/mobile/bootstrap", auth: auth),
        requiredConnectionGeneration: nil, timeout: 5
    )
    guard await connection.supportsOutputPush else { throw URLError(.badServerResponse) }
    var cursor = UInt64(setup["offset"]!)!
    @Sendable func poll(_ id: UInt64, _ cursor: UInt64, push: Bool) async throws -> Data {
        let request = RelayTunnelRequest(
            id: id, method: "GET", path: "/mobile/output",
            query: ["session_id": session, "offset": String(cursor), "limit": "65536", "wait_ms": "1000"],
            auth: auth
        )
        let reply: RemoteRelayTransportResponse
        if push {
            reply = try await connection.performForPagedController(
                request: request, requiredConnectionGeneration: boot.connectionGeneration, timeout: 5
            )
        } else {
            reply = try await connection.perform(
                request: request, requiredConnectionGeneration: boot.connectionGeneration, timeout: 5
            )
        }
        let page = try JSONSerialization.jsonObject(with: reply.response.body) as! [String: Any]
        let data = Data(base64Encoded: page["dataBase64"] as! String)!
        guard reply.response.id == id, page["offset"] as? UInt64 == cursor,
              page["nextOffset"] as? UInt64 == cursor + UInt64(data.count)
        else { throw URLError(.cannotParseResponse) }
        return data
    }
    // Same PTY and socket, excluding the one-time subscription setup.
    // Timings are diagnostic only. Correctness must hold on slow CI too.
    var results = [String]()
    for push in [false, true] {
        if push {
            let caughtUp = try await poll(35, cursor, push: true)
            cursor += UInt64(caughtUp.count)
        }
        var samples = [Double]()
        for i in 0..<10 {
            let start = DispatchTime.now().uptimeNanoseconds
            let id = UInt64((push ? 40 : 10) + i * 2)
            let body = try JSONSerialization.data(withJSONObject: ["sessionID": session, "data": String(i)])
            let from = cursor
            async let echo = poll(id, from, push: push)
            let write = try await connection.performForPagedController(
                request: RelayTunnelRequest(id: id + 1, method: "POST", path: "/mobile/write",
                                            auth: auth, contentType: "application/json", body: body),
                requiredConnectionGeneration: boot.connectionGeneration, timeout: 5
            )
            let data = try await echo
            guard write.response.status == 200, data == Data(String(i).utf8) else {
                throw URLError(.cannotDecodeContentData)
            }
            cursor += UInt64(data.count)
            samples.append(Double(DispatchTime.now().uptimeNanoseconds - start) / 1_000_000)
        }
        let sorted = samples.sorted()
        let median = (sorted[4] + sorted[5]) / 2
        results.append((push ? "push" : "poll") + String(format: " %.2f ms", median))
    }
    await connection.close()
    print("10 echoes each, medians " + results.joined(separator: ", "))
}

if CommandLine.arguments.contains("--paged") {
    do { try await checkPagedController() } catch {
        print("Paged Controller failed: \(error)")
        exit(1)
    }
    exit(0)
}

setbuf(stdout, nil)
// Phone-crypto oracle: line-JSON on stdin/stdout, SHIPPED RelayProtocol.
var e2e = Data(); var dev = ""; var eph: RelayHandshake.EphemeralKeyPair?
var salt = Data(); var session: RelayCryptoSession?
while let line = readLine() {
    guard let d = line.data(using: .utf8),
          let o = try? JSONSerialization.jsonObject(with: d) as? [String: Any],
          let op = o["op"] as? String else { continue }
    var out: [String: Any] = [:]
    switch op {
    case "hello":
        e2e = Data(base64Encoded: o["e2eKeyB64"] as! String)!
        dev = o["deviceID"] as! String
        let k = RelayHandshake.EphemeralKeyPair(); eph = k
        salt = Data((0..<16).map { _ in UInt8.random(in: 0...255) })
        let hello = RelayClientHello(deviceID: dev, salt: salt, ephemeralPublicKey: k.publicKey)
        out["payloadB64"] = (try! JSONEncoder().encode(hello)).base64EncodedString()
    case "finish":
        let hh = try! JSONDecoder().decode(RelayHostHello.self,
            from: Data(base64Encoded: o["hostHelloB64"] as! String)!)
        let shared = try! RelayHandshake.sharedSecret(
            privateKey: eph!.privateKey, peerPublicKey: hh.ephemeralPublicKey!)
        let mac = RelayHandshake.transcriptMAC(e2eKey: e2e, deviceID: dev,
            clientSalt: salt, hostSalt: hh.salt!,
            clientEphemeralPublicKey: eph!.publicKey, hostEphemeralPublicKey: hh.ephemeralPublicKey!)
        guard RelayHandshake.constantTimeEqual(mac, hh.mac!) else { out["error"] = "MAC MISMATCH"; break }
        session = try! RelayCryptoSession(e2eKey: e2e, sharedSecret: shared,
            clientSalt: salt, hostSalt: hh.salt!, isHost: false)
        let body = (o["bodyB64"] as? String).flatMap { Data(base64Encoded: $0) }
        let req = RelayTunnelRequest(
            id: 1,
            method: "GET",
            path: "/mobile/bootstrap",
            auth: o["auth"] as? String,
            contentType: o["contentType"] as? String,
            body: body
        )
        let requestJSON = try! JSONEncoder().encode(req)
        out["requestJSONB64"] = requestJSON.base64EncodedString()
        out["frameB64"] = (try! session!.seal(requestJSON)).base64EncodedString()
    case "seal":
        guard session != nil else { out["error"] = "NO SESSION"; break }
        let body = (o["bodyB64"] as? String).flatMap { Data(base64Encoded: $0) }
        let req = RelayTunnelRequest(
            id: (o["id"] as? NSNumber)?.uint64Value ?? 0,
            method: o["method"] as! String,
            path: o["path"] as! String,
            query: o["query"] as? [String: String] ?? [:],
            auth: o["auth"] as? String,
            contentType: o["contentType"] as? String,
            body: body
        )
        let requestJSON = try! JSONEncoder().encode(req)
        out["requestJSONB64"] = requestJSON.base64EncodedString()
        out["frameB64"] = (try! session!.seal(requestJSON)).base64EncodedString()
    case "open":
        let pt = try! session!.open(Data(base64Encoded: o["frameB64"] as! String)!)
        out["plaintext"] = String(data: pt, encoding: .utf8) ?? ""
    default: break
    }
    let r = try! JSONSerialization.data(withJSONObject: out)
    print(String(data: r, encoding: .utf8)!)
}
