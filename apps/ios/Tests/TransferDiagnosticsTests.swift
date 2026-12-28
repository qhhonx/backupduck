import XCTest
@testable import BackupDuck

@MainActor final class TransferDiagnosticsTests: XCTestCase {
  func testBackgroundPreparationUsesTheDurableQueueAndLeavesTheRestForAnotherWake() async throws {
    await BackupModel.shared.open()
    let receiver = "bounded-export-" + UUID().uuidString
    let sources = (0..<12).map { "asset-\($0)" }
    _ = try await Bridge.call(["op": "schedule_sources", "receiver_id": receiver, "sources": sources])
    let dates = sources.enumerated().map { [$0.element, $0.offset] as [Any] }
    _ = try await Bridge.call(["op": "source_dates", "receiver_id": receiver, "dates": dates])
    var prepared: [String] = []
    try await BackupModel.fillOriginals(continuous: false) {
      let data = try await Bridge.call(["op": "next_export", "receiver_id": receiver])
      struct Page: Decodable { let preparations: [BackupModel.SourcePreparation] }
      return try JSONDecoder().decode(Page.self, from: data).preparations.first
    } prepare: { item in
      prepared.append(item.source)
      _ = try? await Bridge.call(["op": "source_result", "receiver_id": receiver,
        "source": item.request_id, "complete": true])
    }
    XCTAssertEqual(prepared, Array(sources.reversed().prefix(5)))
    let data = try await Bridge.call(["op": "pending_sources", "receiver_id": receiver])
    XCTAssertEqual((try JSONSerialization.jsonObject(with: data) as? [String: Any])?["count"] as? Int, 7)
    for id in sources {
      _ = try await Bridge.call(["op": "source_result", "receiver_id": receiver, "source": id, "complete": true])
    }
  }

  func testOldPersistedTasksRemainReadableAndNewCorrelationSurvivesRelaunch() throws {
    let legacy = try JSONDecoder().decode(NativeAttempt.self,
      from: Data(#"{"job_id":7,"generation":2,"receiver_id":"peer"}"#.utf8))
    XCTAssertNil(legacy.requestID)
    var updated = legacy
    updated.requestID = 12345
    updated.submittedAtMS = 1789430000000
    updated.submissionExecution = "background"
    let saved = try JSONDecoder().decode(NativeAttempt.self, from: JSONEncoder().encode(updated))
    XCTAssertEqual(saved.requestID, 12345)
    XCTAssertEqual(saved.submittedAtMS, 1789430000000)
    XCTAssertEqual(saved.submissionExecution, "background")
    XCTAssertEqual(saved.jobID, 7)
  }
  func testDiagnosticSnapshotIsMetadataOnly() {
    let snapshot = TransferDiagnostics.shared.snapshot()
    let allowed: Set<String> = ["observed_at_ms", "low_power", "thermal_state", "battery_percent",
      "charging", "network_available", "network_wifi", "network_cellular", "network_expensive", "network_constrained"]
    XCTAssertTrue(Set(snapshot.keys).isSubset(of: allowed))
    XCTAssertNotNil(snapshot["observed_at_ms"] as? UInt64)
    XCTAssertEqual(TransferDiagnostics.milliseconds(Date(timeIntervalSince1970: 123.456)), 123456)
  }
  func testColdSnapshotRefreshesPreparationBacklogEvenWhenStorageBlocksExport() async throws {
    await BackupModel.shared.open()
    _ = try await Bridge.call(["op": "sender_status"])
    // Keep the durable store, but isolate the storage snapshot from the host
    // application's periodic refresh while the diagnostic awaits the queue.
    let receiver = "preparation-test-" + UUID().uuidString
    let root = FileManager.default.temporaryDirectory.appendingPathComponent(receiver)
    let model = BackupModel(root: root)
    model.ready = true
    let activeModel = BackupEnvironment.activeModel
    let restoresNetwork = BackupEnvironment.restoresSenderNetwork
    BackupEnvironment.activeModel = { model }
    BackupEnvironment.restoresSenderNetwork = { true }
    defer {
      model.stop()
      model.pairing = nil
      BackupEnvironment.activeModel = activeModel
      BackupEnvironment.restoresSenderNetwork = restoresNetwork
    }
    model.pairing = Pairing(version: 2, receiverID: receiver,
      endpoint: "https://127.0.0.1:1", certificate: "fixture", token: "fixture")
    _ = try await Bridge.call(["op": "schedule_sources", "receiver_id": receiver,
      "sources": ["fixture-a", "fixture-b", "fixture-c"]])
    let queued = try await Bridge.call(["op": "pending_sources", "receiver_id": receiver])
    XCTAssertEqual((try JSONSerialization.jsonObject(with: queued) as? [String: Any])?["count"] as? Int, 3)
    model.pendingImports = 0
    let data = Data(#"{"settings":{"cache_budget_bytes":5368709120,"receiver_budget_bytes":6442450944,"min_free_bytes":5368709120,"auto_reclaim":true,"log_days":14,"log_limit":5000},"used_bytes":1000,"free_bytes":1000000,"export_allowance":0,"reason":"local_free_space"}"#.utf8)
    model.storage = try JSONDecoder().decode(StorageSnapshot.self, from: data)
    await BackgroundTransfer.shared.recordSnapshot("processing_wake")
    XCTAssertEqual(model.pendingImports, 3)
    await model.updatePreparationStorageState()
    XCTAssertEqual(model.preparationReason, "local_free_space")
    let log = try await Bridge.call(["op": "activity_log", "receiver": false])
    let entries = try XCTUnwrap(JSONSerialization.jsonObject(with: log) as? [[String: Any]])
    let entry = try XCTUnwrap(entries.first { $0["code"] as? String == "preparation_storage_blocked" })
    let context = try XCTUnwrap(entry["context"] as? [String: Any])
    XCTAssertEqual(context["pending_imports"] as? Int, 3)
    XCTAssertEqual(context["export_allowance"] as? Int, 0)
    XCTAssertEqual(context["free_bytes"] as? Int, 1000000)
    for source in ["fixture-a", "fixture-b", "fixture-c"] {
      _ = try await Bridge.call(["op": "source_result", "receiver_id": receiver,
        "source": source, "complete": true])
    }
  }
}
