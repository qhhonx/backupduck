import Combine
import Foundation
import Photos
import Security
import UniformTypeIdentifiers

#if os(macOS)
  import AppKit
#endif

#if os(iOS)
  import BackgroundTasks
  import UIKit
#endif

struct Pairing: Codable {
  let version: Int
  let receiverID: String
  let endpoint: String
  let certificate: String
  let token: String
  var certificateName: String? = nil
  enum CodingKeys: String, CodingKey {
    case version, endpoint, certificate, token
    case receiverID = "receiver_id"
    case certificateName = "certificate_name"
  }
}
struct BackupJob: Decodable, Identifiable, Equatable {
  struct Asset: Decodable, Equatable {
    struct Resource: Decodable, Equatable {
      let filename: String
      let size: UInt64
    }
    var metadata: [String: String]? = nil
    let kind: String
    let source_id: String
    let revision: String
    let resources: [Resource]
  }
  let id: Int64
  let asset: Asset
  let state: String
  let confirmedBytes: UInt64
  let errorCode: String?
  var processing: String? = nil
  var processingError: String? = nil
  var attempts: Int? = nil
  var nextAttemptAt: Int64? = nil
  var stateChangedAt: Int64? = nil
  var receivedAt: Int64? = nil
  var publishedAt: Int64? = nil
  var sortValue: Int64? = nil
  // A task's historical destination. Never substitute the current pairing.
  var receiverID: String? = nil
  var totalBytes: UInt64 { asset.resources.reduce(0) { $0 + $1.size } }
  enum CodingKeys: String, CodingKey {
    case id, asset, state, attempts
    case nextAttemptAt = "next_attempt_at"
    case stateChangedAt = "state_changed_at_ms"
    case receivedAt = "received_at_ms"
    case publishedAt = "published_at_ms"
    case sortValue = "sort_value"
    case receiverID = "receiver_id"
    case confirmedBytes = "confirmed_bytes"
    case errorCode = "error_code"
    case processing
    case processingError = "processing_error"
  }
}

enum Bridge {
  struct Failure: Error, LocalizedError {
    let code: String
    var errorDescription: String? { NSLocalizedString("error_" + code, comment: "") }
  }
  // The native worker owns no queue logic. Rust schedules and persists tasks.
  static func call(_ command: [String: Any]) async throws -> Data {
    let input = try JSONSerialization.data(withJSONObject: command)
    let output = try await BackupEnvironment.core.call(String(decoding: input, as: UTF8.self))
    guard let envelope = try JSONSerialization.jsonObject(with: output) as? [String: Any] else {
      throw Failure(code: "internal")
    }
    guard envelope["ok"] as? Bool == true else {
      throw Failure(code: envelope["error"] as? String ?? "internal")
    }
    return try JSONSerialization.data(
      withJSONObject: envelope["value"] ?? NSNull(), options: [.fragmentsAllowed])
  }
}
private struct ProcessingEventsResult: Decodable {
  let revision: UInt64
  let changed: Bool
  let active: Bool
}

/// Preparation failures retain only public error identity, never descriptions or userInfo.
enum OriginalPreparationFailure {
  static func reason(_ error: Error) -> String {
    if let failure = error as? Bridge.Failure { return failure.code }
    let error = error as NSError
    // A failing iCloud download (seen as missingResource wrapping an iCloud
    // Photos error under heavy earlier-photo runs) is retried, not reported missing.
    if isTransient(error) { return "network" }
    // These public Photos cases describe an unavailable original/resource or
    // an inability to download it onto this device, rather than a connection retry.
    if error.domain == PHPhotosErrorDomain,
      [3164, 3201, 3303, 3305].contains(error.code) { return "source_unavailable" }
    return "internal"
  }
  private static func isTransient(_ error: NSError, depth: Int = 0) -> Bool {
    if error.domain == PHPhotosErrorDomain && [3169, 3301, 3307].contains(error.code) { return true }
    if error.domain == NSURLErrorDomain && [NSURLErrorTimedOut, NSURLErrorCannotFindHost,
      NSURLErrorCannotConnectToHost, NSURLErrorNetworkConnectionLost, NSURLErrorDNSLookupFailed,
      NSURLErrorNotConnectedToInternet, NSURLErrorResourceUnavailable,
      NSURLErrorInternationalRoamingOff, NSURLErrorCallIsActive, NSURLErrorDataNotAllowed].contains(error.code) { return true }
    // CloudKit's public service-unavailable, throttling, zone-busy and network cases.
    if error.domain == "CKErrorDomain" && [3, 4, 6, 7, 23].contains(error.code) { return true }
    // iCloud Photos' own download failures (private domain, codes undocumented).
    if error.domain == "CloudPhotoLibraryErrorDomain" { return true }
    if depth < 4, let underlying = error.userInfo[NSUnderlyingErrorKey] as? NSError {
      return isTransient(underlying, depth: depth + 1)
    }
    return false
  }
  static func context(_ error: Error) -> [String: Any] {
    let error = error as NSError
    var context: [String: Any] = ["error_domain": error.domain, "error_code": error.code]
    if let underlying = error.userInfo[NSUnderlyingErrorKey] as? NSError {
      context["underlying_domain"] = underlying.domain; context["underlying_code"] = underlying.code
    }
    if error.domain == PHPhotosErrorDomain {
      context["photos_error"] = photosCases[error.code] ?? "unknown"
    }
    return context
  }
  private static let photosCases: [Int: String] = [
    -1: "internalError", 3072: "userCancelled", 3114: "libraryVolumeOffline",
    3142: "relinquishingLibraryBundleToWriter", 3143: "switchingSystemPhotoLibrary",
    3164: "networkAccessRequired", 3169: "networkError", 3201: "identifierNotFound",
    3202: "multipleIdentifiersFound", 3300: "changeNotSupported", 3301: "operationInterrupted",
    3302: "invalidResource", 3303: "missingResource", 3305: "notEnoughSpace",
    3306: "requestNotSupportedForAsset", 3307: "limitExceeded", 3310: "accessRestricted",
    3311: "accessUserDenied", 5423: "libraryInFileProviderSyncRoot",
    3105: "persistentChangeTokenExpired", 3210: "persistentChangeDetailsUnavailable"
  ]
}

@MainActor final class BackupModel: ObservableObject {
  static let shared = BackupModel()
  @Published var deferredPhotoAccess = false { didSet { updateHubBatch() } }
  @Published private(set) var photoAccess: PhotoAccess { didSet { updateHubBatch() } }
  func refreshPhotoAccess() {
    let access = BackupEnvironment.photoAccess()
    if photoAccess != access { photoAccess = access }
  }
  @Published var historicalImport: HistoricalImportStatus? { didSet { updateHubBatch() } }
  @Published var historyError: String?
  @Published var changingHistory = false
  var scanningHistory = false
  var historyControlRevision = 0
  var historicalCursor: HistoricalScanCursor?
  @Published var autoBackup = false { didSet { updateHubBatch() } }
  @Published var changingAutoBackup = false
  @Published var autoBackupError: String?
  @Published var changingPause = false
  @Published var pauseError: String?
  private var pauseRequests = 0
  @Published var discoveryPending = 0
  @Published var historyUnavailable = false
  @Published var waitingForNetwork = false
  @Published var concurrentUploads = 4
  @Published var savingConcurrency = false
  @Published var concurrencyError: String?
  @Published var transferProgress: [Int64: TransferProgress] = [:]
  @Published var receiverUnavailable = false { didSet { updateHubBatch() } }
  @Published var receiverConnection = ReceiverConnection.unknown { didSet { updateHubBatch() } }
  @Published var checkingConnection = false
  @Published var receiverReadings: ReceiverReadings?
  private var checkingReadings = false
  func refreshReceiverReadings() async {
    guard networkingStarted, let target = pairing, !checkingReadings else { return }
    checkingReadings = true
    defer { checkingReadings = false }
    do {
      let encoded = try JSONSerialization.jsonObject(with: JSONEncoder().encode(target))
      let data = try await Bridge.call(["op": "receiver_readings", "pairing": encoded])
      guard !Task.isCancelled, pairing?.receiverID == target.receiverID,
        pairing?.endpoint == target.endpoint, pairing?.token == target.token,
        pairing?.certificate == target.certificate else { return }
      receiverReadings = try JSONDecoder().decode(ReceiverReadings?.self, from: data)
    } catch { receiverReadings = nil }
  }
  private var photoAccessActivation: AnyCancellable?
  private var activeExport: BoundedExportWriter?
  /// Saved trust may exist while an unfinished first run restores its scanner.
  /// Only a completed connection or an eligible restored session starts workers.
  private(set) var networkingStarted = false
  private func observeNetwork() {
    guard pairing != nil, !networkingStarted else { return }
    networkingStarted = true
    availability.start()
    BackgroundTransfer.shared.connect()
  }
  private lazy var availability = ReceiverAvailability(monitorNetwork: BackupEnvironment.usesNetwork, changed: { [weak self] in
    // Path changes are candidates for a fresh probe, never an outage fact.
    guard let self, self.networkingStarted else { return }
    Task { await self.checkConnection() }
  })
  func canPrepareForReceiver() async -> Bool {
    guard networkingStarted, !executionBlocked, let target = pairing else { return false }
    return await checkReceiverConnection(target) && !executionBlocked
  }
  private func checkReceiverConnection(_ target: Pairing, force: Bool = false) async -> Bool {
    let result = await availability.diagnose(target, force: force)
    guard pairing?.receiverID == target.receiverID, pairing?.endpoint == target.endpoint,
      pairing?.token == target.token, pairing?.certificate == target.certificate else { return false }
    guard result != .unknown else { return false }
    let available = result == .ready
    let visible = availability.visibleConnection
    let recovered = receiverUnavailable && available
    if visible != .unknown {
      receiverConnection = visible
      receiverUnavailable = visible != .ready
    }
    if recovered {
      _ = try? await Bridge.call(["op": "recover_connection", "receiver_id": target.receiverID])
    }
    if !available { activeExport?.cancel() }
    return available && !executionBlocked
  }
  func checkConnection() async {
    guard networkingStarted, let target = pairing, !checkingConnection else { return }
    checkingConnection = true
    defer { checkingConnection = false }
    _ = await checkReceiverConnection(target, force: true)
    if receiverConnection == .ready && !executionBlocked { await BackgroundTransfer.shared.kick() }
  }
  #if os(iOS)
    func recoverBackgroundReceiverRoute() async {
      guard networkingStarted, !executionBlocked, let saved = pairing, !(await canPrepareForReceiver()) else { return }
      let discovery = ReceiverDiscovery(model: self)
      if await discovery.recoverInBackground(saved) {
        _ = await canPrepareForReceiver()
      }
    }
  #endif
  @Published var importingSourceID: String?
  @Published var exportProgress: Double?
  @Published var storage: StorageSnapshot? { didSet { updateHubBatch() } }
  @Published var storageError: String?
  @Published var storageSettingsError: String?
  @Published var cacheReclaimError: String?
  @Published var savingStorage = false
  @Published var reclaimingCache = false
  @Published var pendingImports = 0 { didSet { updateHubBatch() } }
  @Published var preparationReason: String?
  private var lastStorageRefresh = Date.distantPast
  @Published var hasMoreJobs = false
  private var jobsLimit = 200
  @Published var queueRevision: Int64 = -1
  @Published var summary = SenderSummary() { didSet { updateHubBatch() } }
  private var hubBatch = HubBatchProgress()
  var batchPeak: Int { hubBatch.batchPeak }
  var hubProgress: Double {
    guard case .backingUp(let remaining, _) = hubStatus else { return 0 }
    let partial = jobs.filter {
      $0.state == "running" && ($0.receiverID == nil || $0.receiverID == pairing?.receiverID)
    }.reduce(0.0) { sum, job in
      sum + (job.totalBytes == 0 ? 0 : Double(min(job.confirmedBytes, job.totalBytes)) / Double(job.totalBytes))
    }
    return hubBatch.fraction(remaining: remaining, partial: partial)
  }
  private func updateHubBatch() { hubBatch.observe(hubStatus) }
  private var refreshing = false
  private var discovery: PhotoLibraryChanges?
  private lazy var receiverDiscovery = ReceiverDiscovery(model: self)
  private var opening: Task<Void, Never>?
  @Published var pairing: Pairing? {
    didSet {
      if oldValue?.receiverID != pairing?.receiverID {
        recentReceipts = []
        queueRevision = -1
      }
      updateHubBatch()
      receiverReadings = nil
      if pairing == nil { networkingStarted = false }
      else if BackupEnvironment.restoresSenderNetwork() { observeNetwork() }
    }
  }
  @Published var pairingError: String?
  @Published var pairingNeedsSettings = false
  @Published var pairingCodeInvalid = false
  @Published var pairingInProgress = false
  @Published var deviceSnapshot: DeviceSnapshot?
  @Published var deviceError: String?
  @Published var savingDevice = false
  var exchangingDevice = false
  var lastDeviceExchange = Date.distantPast
  @Published var jobs: [BackupJob] = [] { didSet { updateHubBatch() } }
  @Published private(set) var recentReceipts: [BackupJob] = []

  // The general job page starts at the oldest ID. Once it fills, ask the
  // core to filter and order receipts before applying its page limit.
  static func overviewReceipts(_ jobs: [BackupJob], hasMore: Bool, receiver: String,
    load: ([String: Any]) async throws -> Data) async throws -> [BackupJob] {
    let candidates: [BackupJob]
    if hasMore {
      let data = try await load(["op": "jobs", "receiver_id": receiver, "state": "received",
        "sort": "activity", "descending": true])
      candidates = try JSONDecoder().decode([BackupJob].self, from: data)
    } else {
      candidates = jobs
    }
    return candidates.filter { $0.state == "received" && ($0.receiverID == nil || $0.receiverID == receiver) }
      .sorted { ($0.stateChangedAt ?? 0, $0.id) > ($1.stateChangedAt ?? 0, $1.id) }
  }
  @Published var message: String?
  @Published var paused = true { didSet { updateHubBatch() } }
  @Published private(set) var subscriptionAccessAllowed = true
  @Published private(set) var subscriptionAccessValidUntil: Date?
  // Background wakes can open the queue before the storefront host starts.
  private var subscriptionAccessConfigured = DuckProDistribution.shared.channel.includesTestAccess
  private var subscriptionAccessRevision = 0
  private var subscriptionDeadlineTask: Task<Void, Never>?
  private var subscriptionAccessWriteTask: Task<Void, Error>?
  var subscriptionExecutionBlocked: Bool {
    !subscriptionAccessAllowed || subscriptionAccessValidUntil.map { $0 <= Date() } == true
  }
  var executionBlocked: Bool { paused || subscriptionExecutionBlocked }

  /// Access constrains execution without rewriting the person's pause or scope.
  /// Hosts must explicitly clear it when entering an unrestricted distribution.
  func setSubscriptionAccess(allowed: Bool, validUntil: Date? = nil) async {
    subscriptionAccessConfigured = true
    subscriptionAccessAllowed = allowed
    subscriptionAccessValidUntil = validUntil
    subscriptionAccessRevision += 1
    let revision = subscriptionAccessRevision
    subscriptionDeadlineTask?.cancel()
    subscriptionDeadlineTask = nil
    if allowed, let validUntil, validUntil > Date() {
      subscriptionDeadlineTask = Task { [weak self] in
        let interval = max(0, validUntil.timeIntervalSinceNow)
        do { try await Task.sleep(for: .seconds(interval)) } catch { return }
        guard let self, self.subscriptionAccessRevision == revision else { return }
        await self.setSubscriptionAccess(allowed: allowed, validUntil: validUntil)
      }
    }
    if subscriptionExecutionBlocked { activeExport?.cancel() }
    guard queueOpened else { return }
    if executionBlocked, networkingStarted {
      await BackgroundTransfer.shared.cancelAll()
      guard revision == subscriptionAccessRevision else { return }
    }
    do {
      try await persistSubscriptionAccess()
      guard revision == subscriptionAccessRevision else { return }
      if !executionBlocked {
        startWorker()
        await discoverPhotos()
        await scanHistoricalImport()
        await processPendingImports()
      }
      scheduleBackgroundWork()
    } catch { message = error.localizedDescription }
  }
  private func persistSubscriptionAccess() async throws {
    var command: [String: Any] = ["op": "set_sender_access", "allowed": subscriptionAccessAllowed]
    if let deadline = subscriptionAccessValidUntil {
      command["valid_until"] = Int64(deadline.timeIntervalSince1970.rounded(.down))
    }
    let previous = subscriptionAccessWriteTask
    let write = Task {
      // A failed older write does not discard a newer verified access update.
      _ = try? await previous?.value
      _ = try await Bridge.call(command)
    }
    subscriptionAccessWriteTask = write
    try await write.value
  }
  @Published var importing = false
  @Published var ready = false { didSet { updateHubBatch() } }
  private var opened = false
  private var queueOpened = false
  private var refreshTask: Task<Void, Never>?
  private var preparationTask: Task<Void, Never>?
  private var lastRemovedSourceCheck = Date.distantPast
  private var processingEventsTask: Task<Void, Never>?
  private var lastScheduleError: Int?
  let root: URL
  init(root: URL? = nil) {
    photoAccess = BackupEnvironment.photoAccess()
    var directoryName = "BackupDuck"
    #if BACKUPDUCK_SUBSCRIPTION_TESTING
      if Bundle.main.bundleIdentifier == "app.backupduck.storekittest" {
        directoryName = "BackupDuckStoreKitTest"
      }
    #endif
    self.root = root ?? FileManager.default.urls(
      for: .applicationSupportDirectory, in: .userDomainMask)[0].appendingPathComponent(
        directoryName, isDirectory: true)
    #if os(iOS)
      let activeNotification = UIApplication.didBecomeActiveNotification
    #else
      let activeNotification = NSApplication.didBecomeActiveNotification
    #endif
    photoAccessActivation = NotificationCenter.default.publisher(for: activeNotification)
      .receive(on: RunLoop.main).sink { [weak self] _ in self?.refreshPhotoAccess() }
  }

  func open() async {
    if ready { return }
    if let opening {
      await opening.value
      return
    }
    let work = Task { await initialize() }
    opening = work
    await work.value
    opening = nil
  }
  private func initialize() async {
    guard !opened else { return }
    opened = true
    message = nil
    do {
      // The keychain outlives a deleted app; its pairing without the app's own
      // queue is a leftover, so a reinstall starts as a new installation.
      let reinstalled = !FileManager.default.fileExists(atPath: root.appendingPathComponent("queue").path)
      try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true)
      #if os(iOS)
        try FileManager.default.setAttributes(
          [.protectionKey: FileProtectionType.completeUntilFirstUserAuthentication],
          ofItemAtPath: root.path)
      #endif
      var privateRoot = root
      var values = URLResourceValues()
      values.isExcludedFromBackup = true
      try privateRoot.setResourceValues(values)
      if !queueOpened {
        await refreshDeviceStatus()
        _ = try await Bridge.call([
          "op": "open_sender", "root": root.appendingPathComponent("queue").path,
        ])
        queueOpened = true
      }
      if subscriptionAccessConfigured { try await persistSubscriptionAccess() }
      if reinstalled { try? BackupEnvironment.credentials.discardLeftover() }
      if let data = try await Keychain.readAsync() {
        pairing = try JSONDecoder().decode(Pairing.self, from: data)
      }
      // Opening the UI never silently resumes an explicitly paused queue.
      let state = try await Bridge.call(["op": "sender_status"])
      paused =
        ((try JSONSerialization.jsonObject(with: state)) as? [String: Any])?["paused"] as? Bool
        ?? true
      concurrentUploads = ((try JSONSerialization.jsonObject(with: state)) as? [String: Any])?["concurrent_uploads"] as? Int ?? 4
      discovery = try PhotoLibraryChanges(root: root)
      try await discovery?.matchReceiver(pairing?.receiverID)
      updateDiscoveryStatus()
      let arguments = ProcessInfo.processInfo.arguments
      if let flag = arguments.firstIndex(of: "--retire-delivered-cache"),
        arguments.indices.contains(flag + 1), let current = pairing?.receiverID {
        let result = try await Bridge.call(["op": "retire_delivered_cache",
          "previous_receiver": arguments[flag + 1], "current_receiver": current])
        try result.write(to: root.appendingPathComponent("cache-retirement-result.json"), options: .atomic)
      }
      ready = true
      await refreshPendingImportCount()
      // Initial lifecycle callbacks may arrive before storage is ready. Capture
      // the actual state now without inventing an earlier foreground transition.
      await BackgroundTransfer.shared.recordSnapshot("sender_ready")
      Task { await syncDeviceProfile() }
      await refreshStorage()
      await refreshHistoricalImport()
      if storage?.settings.auto_reclaim == true { await reclaimCache() }
      refreshTask = Task {
        while !Task.isCancelled {
          receiverDiscovery.update(pairing: pairing, active: networkingStarted && Self.canPoll && BackupEnvironment.discoversReceivers && BackupEnvironment.usesNetwork)
          if Self.canPoll {
            Task { await self.syncDeviceProfile() }
            await refresh()
            if !executionBlocked { _ = await canPrepareForReceiver() }
            await BackgroundTransfer.shared.kick()
            await discoverPhotos()
            await scanHistoricalImport()
            requestPreparation()
            if Date().timeIntervalSince(lastRemovedSourceCheck) >= 60 {
              lastRemovedSourceCheck = Date()
              await closeRemovedSources()
            }
          }
          try? await Task.sleep(nanoseconds: 3_000_000_000)
        }
      }
      startProcessingEvents()
      if !executionBlocked { startWorker() }
      scheduleBackgroundWork()
    } catch {
      opened = false
      message = error.localizedDescription
    }
  }
  @discardableResult func pair(_ payload: String) async -> Bool {
    guard !pairingInProgress else { return false }
    pairingInProgress = true
    pairingError = nil
    pairingNeedsSettings = false
    pairingCodeInvalid = false
    defer { pairingInProgress = false }
    do {
      let parsed = try JSONDecoder().decode(Pairing.self, from: Data(payload.utf8))
      try await BackupEnvironment.prepareConnection(parsed)
      try Task.checkCancellation()
      // Rust validates identity/certificate and establishes TLS before trust is saved.
      _ = try await Bridge.call([
        "op": "check_pairing",
        "pairing": try JSONSerialization.jsonObject(with: JSONEncoder().encode(parsed)),
      ])
      try Task.checkCancellation()
      if let saved = pairing, saved.receiverID == parsed.receiverID, saved.endpoint != parsed.endpoint {
        // Keep saved trust when a QR code supplies a new route for the same peer.
        let restored = await relocateReceiver(to: parsed.endpoint, expected: saved)
        if restored { observeNetwork() }
        pairingError = restored ? nil : NSLocalizedString("error_network", comment: "")
        return restored
      }
      // Cancel requests signed for the old receiver before replacing its trust.
      if pairing?.receiverID != parsed.receiverID {
        guard await setPaused(true) else {
          throw Bridge.Failure(code: "pairing_pause_failed")
        }
        try await discovery?.matchReceiver(parsed.receiverID)
        updateDiscoveryStatus()
      }
      try Task.checkCancellation()
      try await Keychain.saveAsync(try JSONEncoder().encode(parsed))
      pairing = parsed
      observeNetwork()
      receiverConnection = .ready
      receiverUnavailable = false
      historyControlRevision += 1
      historicalImport = nil
      historicalCursor = nil
      historyError = nil
      await refreshHistoricalImport()
      Task { await self.syncDeviceProfile(force: true) }
      queueRevision = -1
      await refresh()
      if !executionBlocked { startWorker() }
      return true
    } catch {
      pairingCodeInvalid = error is DecodingError || ["invalid_input", "authentication", "expired"].contains((error as? Bridge.Failure)?.code ?? "")
      pairingNeedsSettings = error is ConnectAccessFailure || (error as? Bridge.Failure)?.code == "network"
      pairingError = (error as? Bridge.Failure)?.code == "network"
        ? NSLocalizedString("connect_network_unavailable", comment: "") : error.localizedDescription
      return false
    }
  }
  @discardableResult func relocateReceiver(to endpoint: String, expected: Pairing) async -> Bool {
    guard pairing?.receiverID == expected.receiverID, pairing?.endpoint == expected.endpoint,
      endpoint != expected.endpoint else { return false }
    do {
      let checked = try await Bridge.call(["op": "relocate_pairing",
        "pairing": try JSONSerialization.jsonObject(with: JSONEncoder().encode(expected)), "endpoint": endpoint])
      let updated = try JSONDecoder().decode(Pairing.self, from: checked)
      try Task.checkCancellation()
      await BackgroundTransfer.shared.replaceRoute(updated, expected: expected)
      return pairing?.receiverID == updated.receiverID && pairing?.endpoint == updated.endpoint
    } catch {
      // Unauthenticated discovery must not overwrite trust or turn a transient
      // route probe into a permanent transfer failure. Normal retry/QR remains.
      return false
    }
  }
  func setConcurrentUploads(_ limit: Int) async {
    guard !savingConcurrency else { return }
    savingConcurrency = true
    concurrencyError = nil
    defer { savingConcurrency = false }
    do {
      _ = try await Bridge.call(["op": "set_transfer_concurrency", "limit": limit])
      concurrentUploads = limit
      if !executionBlocked { await BackgroundTransfer.shared.kick() }
    } catch { concurrencyError = error.localizedDescription; message = concurrencyError }
  }
  @discardableResult func setPaused(_ value: Bool, discoverAfterResume: Bool = true) async -> Bool {
    pauseRequests += 1
    changingPause = true
    pauseError = nil
    defer { pauseRequests -= 1; changingPause = pauseRequests > 0 }
    do {
      _ = try await Bridge.call(["op": "pause_sender", "paused": value])
      paused = value
      if value {
        if networkingStarted { await BackgroundTransfer.shared.cancelAll() }
      } else {
        startWorker()
        if discoverAfterResume { await discoverPhotos() }
        requestPreparation()
      }
      scheduleBackgroundWork()
      return true
    } catch { pauseError = error.localizedDescription; message = pauseError; return false }
  }
  private func startWorker() {
    guard networkingStarted, pairing != nil, ready, !executionBlocked else { return }
    Task { await BackgroundTransfer.shared.kick() }
  }
  func updateDiscoveryStatus() {
    autoBackup = discovery?.state.enabled ?? false
    discoveryPending = discovery?.state.pending.count ?? 0
    historyUnavailable = discovery?.state.historyUnavailable ?? false
  }
  func setAutoBackup(_ enabled: Bool) async {
    guard ready, pairing != nil, !changingAutoBackup else { return }
    changingAutoBackup = true
    autoBackupError = nil
    defer { changingAutoBackup = false }
    if enabled, !(await authorizePhotos()) {
      autoBackupError = NSLocalizedString("photos_permission_needed", comment: "")
      return
    }
    do {
      try await discovery?.setEnabled(enabled, receiverID: pairing?.receiverID)
      updateDiscoveryStatus()
      scheduleBackgroundWork()
      if !executionBlocked { await discoverPhotos() }
    } catch { autoBackupError = error.localizedDescription; message = autoBackupError }
  }
  func discoverPhotos() async {
    guard ready else { return }
    await discovery?.discoverAndQueue(using: self)
  }
  func becameActive() async {
    refreshPhotoAccess()
    await open()
    discovery?.observeIfAllowed()
    await BackgroundTransfer.shared.kick(reconcile: true)
    await discoverPhotos()
    await scanHistoricalImport()
    await processPendingImports()
    await refresh()
  }
  func scheduleBackgroundWork() {
    #if os(iOS)
      BGTaskScheduler.shared.cancel(taskRequestWithIdentifier: AppDelegate.processingIdentifier)
      guard networkingStarted, ready, !executionBlocked, pairing != nil,
        autoBackup || discoveryPending > 0 || discovery?.state.closingToken != nil
          || historicalImport?.state == "scanning" || pendingImports > 0
          || jobs.contains(where: { ["queued", "running", "waiting"].contains($0.state) })
      else { return }
      let request = BGProcessingTaskRequest(identifier: AppDelegate.processingIdentifier)
      request.requiresNetworkConnectivity = true
      request.earliestBeginDate = Date().addingTimeInterval(15 * 60)
      do {
        try BGTaskScheduler.shared.submit(request)
        lastScheduleError = nil
      } catch {
        let code = (error as NSError).code
        if lastScheduleError != code {
          lastScheduleError = code
          Task { await BackgroundTransfer.shared.record("processing_schedule_rejected",
            context: ["system_error": code]) }
        }
      }
    #endif
  }
  private static var canPoll: Bool {
    #if os(iOS)
      return UIApplication.shared.applicationState == .active
    #else
      return true
    #endif
  }
  func loadMoreJobs() async {
    jobsLimit += 200
    queueRevision = -1
    await refresh()
  }
  func stopProcessingEvents() { processingEventsTask?.cancel(); processingEventsTask = nil }
  /// Ends this model's polling. The app keeps one model for its lifetime; the
  /// design catalog replaces the model whenever a scenario changes.
  func stop() {
    refreshTask?.cancel(); refreshTask = nil
    preparationTask?.cancel(); preparationTask = nil
    stopProcessingEvents()
    receiverDiscovery.update(pairing: nil, active: false)
  }
  func startProcessingEvents(pollingAllowed: @escaping @MainActor () -> Bool = { BackupModel.canPoll }) {
    processingEventsTask?.cancel()
    processingEventsTask = Task {
      var revision: UInt64 = 0
      var route: String?
      while !Task.isCancelled {
        guard networkingStarted, pollingAllowed(), let target = pairing else {
          try? await Task.sleep(for: .seconds(1)); continue
        }
        let currentRoute = target.receiverID + "|" + target.endpoint
        if currentRoute != route { route = currentRoute; revision = 0 }
        do {
          let value = try JSONSerialization.jsonObject(with: JSONEncoder().encode(target))
          let data = try await Bridge.call(["op": "watch_processing", "pairing": value, "after": revision])
          guard !Task.isCancelled, pairing?.receiverID == target.receiverID, pairing?.endpoint == target.endpoint else { continue }
          let result = try JSONDecoder().decode(ProcessingEventsResult.self, from: data)
          revision = result.revision
          await refresh(includeStorage: false)
          try? await Task.sleep(for: result.active && revision > 0 ? .milliseconds(100) : .seconds(1))
        } catch {
          // A legacy receiver has no event route. Its existing bounded status
          // query is kept as compatibility fallback, outside original preparation.
          if (error as? Bridge.Failure)?.code == "unsupported",
            let value = try? JSONSerialization.jsonObject(with: JSONEncoder().encode(target)) {
            _ = try? await Bridge.call(["op": "refresh_processing", "pairing": value])
            await refresh(includeStorage: false)
          }
          try? await Task.sleep(for: .seconds(3))
        }
      }
    }
  }
  func refresh(includeStorage: Bool = true) async {
    if includeStorage, Date().timeIntervalSince(lastStorageRefresh) > 15 { Task { await refreshStorage() } }
    guard !refreshing else { return }
    refreshing = true
    defer { refreshing = false }
    // Periodic refreshes publish only changes: every assignment of a published
    // property re-evaluates each view observing the model, which on the Mac is
    // the whole window, and dropped frames from a scrolling library.
    updateWaitingForNetwork()
    do {
      let revisionData = try await Bridge.call(["op": "sender_revision"])
      let revision = try JSONDecoder().decode(Int64.self, from: revisionData)
      guard revision != queueRevision else { return }
      var all: [BackupJob] = []
      var after: Int64 = 0
      repeat {
        let data = try await Bridge.call(["op": "jobs", "after": after])
        let page = try JSONDecoder().decode([BackupJob].self, from: data)
        all.append(contentsOf: page)
        guard page.count == 200, let last = page.last else { break }
        after = last.id
      } while all.count < jobsLimit
      hasMoreJobs = all.count >= jobsLimit
      if jobs != all { jobs = all }
      if let receiver = pairing?.receiverID {
        let receipts = try await Self.overviewReceipts(all, hasMore: hasMoreJobs,
          receiver: receiver, load: Bridge.call)
        guard pairing?.receiverID == receiver else { return }
        if recentReceipts != receipts { recentReceipts = receipts }
        let data = try await Bridge.call(["op": "backup_summary", "receiver_id": receiver])
        guard pairing?.receiverID == receiver else { return }
        summary = try JSONDecoder().decode(SenderSummary.self, from: data)
      }
      queueRevision = revision
      updateWaitingForNetwork()
      // Publication can finish after preparation and receipt; refresh the
      // frozen run's confirmed facts when the core observations change.
      await refreshHistoricalImport()
    } catch { message = error.localizedDescription }
  }
  private func updateWaitingForNetwork() {
    let waiting = BackgroundTransfer.shared.waitingForNetwork
    if waitingForNetwork != waiting { waitingForNetwork = waiting }
  }
  /// Whether a library photo is known to be deleted, rather than outside a
  /// limited selection, hidden or temporarily unavailable. Only full access
  /// can tell, and only Photos identifiers are checked.
  nonisolated static func sourceRemoved(_ id: String) -> Bool {
    guard BackupEnvironment.usesPhotoLibrary, PHPhotoLibrary.authorizationStatus(for: .readWrite) == .authorized,
      id.range(of: #"^[0-9A-Fa-f-]{36}/L0/\d{3}$"#, options: .regularExpression) != nil else { return false }
    let options = PHFetchOptions()
    options.includeHiddenAssets = true; options.includeAllBurstAssets = true
    options.includeAssetSourceTypes = [.typeUserLibrary, .typeCloudShared, .typeiTunesSynced]
    return PHAsset.fetchAssets(withLocalIdentifiers: [id], options: options).count == 0
  }
  private func closeRemovedSource(_ request: String, receiver: String) async {
    _ = try? await Bridge.call(["op": "record_event", "receiver": false, "code": "source_removed",
      "context": [String: Any]()])
    _ = try? await Bridge.call(["op": "source_result", "receiver_id": receiver, "source": request,
      "complete": true])
  }
  /// Closes earlier preparations whose photo has since been deleted, so Needs
  /// You lists only what the person can still act on.
  func closeRemovedSources() async {
    guard BackupEnvironment.usesPhotoLibrary, photoAccess == .full, let receiver = pairing?.receiverID,
      let data = try? await Bridge.call(["op": "backup_tasks", "receiver_id": receiver, "state": "attention"]),
      let page = try? JSONDecoder().decode(AttentionPage.self, from: data) else { return }
    let waiting = page.items.compactMap(\.preparation).filter { $0.error_code == "source_unavailable" }
    guard !waiting.isEmpty else { return }
    let removed = await Task.detached(priority: .utility) {
      waiting.filter { Self.sourceRemoved($0.source) }
    }.value
    guard !removed.isEmpty, pairing?.receiverID == receiver else { return }
    for item in removed { await closeRemovedSource(item.id, receiver: receiver) }
    await refresh()
  }
  private struct AttentionPage: Decodable { let items: [BackupTaskItem] }
  /// Prepares a source again after its preparation failed.
  @discardableResult func retryPreparation(_ request: String) async -> Bool {
    guard let receiver = pairing?.receiverID else { return false }
    do {
      _ = try await Bridge.call(["op": "retry_source", "receiver_id": receiver, "source": request])
      await processPendingImports()
      await refresh()
      return true
    } catch { message = error.localizedDescription; return false }
  }
  @discardableResult func retry(_ id: Int64) async -> Bool {
    do {
      _ = try await Bridge.call(["op": "retry", "id": id])
      await refresh()
      if !executionBlocked { startWorker() }
      return true
    } catch { message = error.localizedDescription; return false }
  }
  func authorizePhotos() async -> Bool {
    let allowed = await BackupEnvironment.requestPhotoAccess()
    refreshPhotoAccess()
    if !allowed { message = NSLocalizedString("photos_permission_needed", comment: "") }
    return allowed
  }
  static func shouldSkipSource(_ state: String?, rebackupReceived: Bool) -> Bool {
    guard let state else { return false }
    return state != "failed" && !(rebackupReceived && state == "received")
  }
  struct SourcePreparation: Decodable {
    let request_id: String
    let source: String
    let revision: String?
    let `repeat`: Bool
  }
  /// Only a matching, observed Photos publication warrants repeat-send consent.
  /// Receipt and pending publication must not be promoted to a saved photo.
  func selectedBackupRepeatSources(_ identifiers: [String], receiver: String) async throws -> Set<String> {
    let sources = await PhotoBackupOrder.sources(identifiers)
    let data = try await Bridge.call(["op": "library_source_states", "receiver_id": receiver])
    let observations = try JSONDecoder().decode([String: LibrarySourceObservation].self, from: data)
    return Self.selectedBackupRepeatSources(sources, observations: observations)
  }
  static func selectedBackupRepeatSources(_ sources: [PhotoBackupOrder.Source],
    observations: [String: LibrarySourceObservation]) -> Set<String> {
    Set(sources.filter { source in
      source.revision != nil && observations[source.id]?.revision == source.revision
        && observations[source.id]?.tile_state == "saved"
    }.map(\.id))
  }
  /// Acknowledge durable submission, not completion of potentially long iCloud
  /// downloads. The existing worker consumes shared Rust membership on restart.
  @discardableResult func backupSelectedAssets(_ identifiers: [String],
    requestAuthorization: Bool = true, rebackupReceived: Bool = false,
    repeatSources: Set<String>? = nil) async -> Bool
  {
    guard BackupEnvironment.usesPhotoLibrary, !identifiers.isEmpty, let target = pairing else {
      message = NSLocalizedString("apple_selected_receiver_needed", comment: "")
      return false
    }
    if requestAuthorization {
      _ = await PHPhotoLibrary.requestAuthorization(for: .readWrite)
      refreshPhotoAccess()
    }
    guard photoAccess == .full || photoAccess == .limited else {
      message = NSLocalizedString("photos_permission_needed", comment: "")
      return false
    }
    let sources = await PhotoBackupOrder.sources(identifiers)
    guard pairing?.receiverID == target.receiverID else { return false }
    do {
      for start in stride(from: 0, to: sources.count, by: 200) {
        let batch = Array(sources[start..<min(start + 200, sources.count)])
        let stateData = try await Bridge.call(["op": "source_states", "receiver_id": target.receiverID,
          "sources": batch.compactMap { source in source.revision.map { [source.id, $0] } }])
        let states = try JSONDecoder().decode([String: String].self, from: stateData)
        let registrations: [[String: Any]] = batch.map { source in
          ["receiver_id": target.receiverID, "request_id": UUID().uuidString,
           "source": source.id, "revision": source.revision as Any? ?? NSNull(),
           "captured_at_ms": source.capturedAt as Any? ?? NSNull(),
           "repeat": rebackupReceived && states[source.id] == "received" && (repeatSources?.contains(source.id) ?? true),
           "error": source.revision == nil ? "source_unavailable" as Any : NSNull()]
        }
        _ = try await Bridge.call(["op": "register_preparations", "registrations": registrations])
      }
      // Submission is already saved even if the peer is temporarily offline.
      // A failed resume is reported in the persistent task state, not as a lost selection.
      if pairing?.receiverID == target.receiverID { _ = await setPaused(false, discoverAfterResume: false) }
      await refreshPendingImportCount()
      scheduleBackgroundWork()
      requestPreparation()
      return true
    } catch {
      message = error.localizedDescription
      return false
    }
  }
  private func selectedImportAllowed(rebackupReceived: Bool) -> Bool {
    guard pairing != nil else {
      message = NSLocalizedString("apple_selected_receiver_needed", comment: "")
      return false
    }
    guard !importing else {
      message = NSLocalizedString("apple_selected_already_preparing", comment: "")
      return false
    }
    guard !rebackupReceived || !scanningHistory else {
      message = NSLocalizedString("apple_selected_history_scanning", comment: "")
      return false
    }
    return true
  }
  @discardableResult func importAssets(_ identifiers: [String], requestAuthorization: Bool = true,
    rebackupReceived: Bool = false, preparation: SourcePreparation? = nil)
    async -> Bool
  {
    guard BackupEnvironment.usesPhotoLibrary, selectedImportAllowed(rebackupReceived: rebackupReceived), let target = pairing else { return false }
    message = nil
    var succeeded = true
    var preparationFailure: String?
    #if os(macOS)
      // Scope the activity to actual preparation work. Display and system
      // idle sleep remain available during unattended imports.
      let activity = ProcessInfo.processInfo.beginActivity(
        options: .userInitiatedAllowingIdleSystemSleep, reason: "Preparing backup originals")
      defer { ProcessInfo.processInfo.endActivity(activity) }
    #endif
    importing = true
    defer {
      importing = false
      importingSourceID = nil
      exportProgress = nil
    }
    do {
      for start in stride(from: 0, to: preparation == nil ? identifiers.count : 0, by: 10000) {
        _ = try await Bridge.call([
          "op": "schedule_sources", "receiver_id": target.receiverID,
          "sources": Array(identifiers[start..<min(start + 10000, identifiers.count)]),
        ])
      }
      if preparation == nil { await refreshPendingImportCount() }
    } catch {
      message = error.localizedDescription
      return false
    }
    // Keep enumeration batches and preparation separate. If discovery/manual
    // selection arrives during a scan, its identifiers are already durable;
    // the regular preparation worker will consume them after the batch finishes.
    // This prevents a rescan from replacing source membership during export.
    if scanningHistory { return true }
    if requestAuthorization {
      _ = await PHPhotoLibrary.requestAuthorization(for: .readWrite)
      refreshPhotoAccess()
    }
    guard photoAccess == .full || photoAccess == .limited else {
      message = NSLocalizedString("photos_permission_needed", comment: "")
      return false
    }
    let options = photoLibraryFetchOptions()
    options.sortDescriptors = [NSSortDescriptor(key: "creationDate", ascending: false)]
    let assets = PHAsset.fetchAssets(withLocalIdentifiers: identifiers, options: options)
    let orderedAssets = (0..<assets.count).map { assets.object(at: $0) }.sorted {
      PhotoBackupOrder.precedes($0.localIdentifier, PhotoBackupOrder.timestamp($0.creationDate),
        $1.localIdentifier, PhotoBackupOrder.timestamp($1.creationDate))
    }
    do { try await scheduleBurstSiblings(of: assets, receiver: target.receiverID) }
    catch { message = error.localizedDescription; return false }
    if assets.count != identifiers.count {
      let found = Set((0..<assets.count).map { assets.object(at: $0).localIdentifier })
      var unavailable = false
      for missing in identifiers where !found.contains(missing) {
        let request = preparation?.request_id ?? missing
        // A photo deleted before it was backed up has nothing left to send:
        // its preparation closes instead of waiting in Needs You.
        if Self.sourceRemoved(missing) { await closeRemovedSource(request, receiver: target.receiverID); continue }
        unavailable = true
        _ = try? await Bridge.call([
          "op": "source_result", "receiver_id": target.receiverID, "source": request,
          "complete": false, "error": "source_unavailable",
        ])
      }
      if unavailable {
        succeeded = false
        message = Bridge.Failure(code: "source_unavailable").localizedDescription
        preparationFailure = message
        preparationReason = "source_unavailable"
      }
    }
    for index in 0..<assets.count {
      guard !Task.isCancelled, pairing?.receiverID == target.receiverID else { return false }
      if executionBlocked && !requestAuthorization { return false }
      guard await canPrepareForReceiver() else { return false }
      let sourceID = orderedAssets[index].localIdentifier
      let requestID = preparation?.request_id ?? sourceID
      let folder = root.appendingPathComponent("exports/" + UUID().uuidString, isDirectory: true)
      var retained = false
      defer { if !retained { try? FileManager.default.removeItem(at: folder) } }
      do {
        let asset = orderedAssets[index]
        let currentRevision = PhotoLibraryModel.revision(asset)
        if let revision = preparation?.revision, revision != currentRevision {
          guard preparation?.repeat == false else { throw Bridge.Failure(code: "source_changed") }
          // Leave the old identity intact. The next pass checks the current
          // revision against existing transfers before reading any originals.
          _ = try await Bridge.call(["op": "refresh_photo_revision", "receiver_id": target.receiverID,
            "request_id": requestID, "source": sourceID, "previous": revision, "current": currentRevision])
          continue
        }
        // Check the source revision before downloading originals, including
        // manual selection and metadata replay after a historical-scan restart.
        let existingData = try await Bridge.call(["op": "source_states", "receiver_id": target.receiverID,
          "sources": [[sourceID, currentRevision]]])
        let existing = try JSONDecoder().decode([String: String].self, from: existingData)
        let rebackupThisSource = preparation?.repeat ?? (rebackupReceived && existing[sourceID] == "received")
        if !rebackupThisSource && Self.shouldSkipSource(existing[sourceID], rebackupReceived: rebackupReceived) {
          _ = try await Bridge.call(["op": "source_result", "receiver_id": target.receiverID,
            "source": requestID, "complete": true])
          continue
        }
        importingSourceID = asset.localIdentifier
        exportProgress = nil
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        let available = PHAssetResource.assetResources(for: asset)
        let live = asset.mediaSubtypes.contains(.photoLive)
        let video = asset.mediaType == .video
        guard let primary = available.first(where: { $0.type == (video ? .video : .photo) }) else {
          throw Bridge.Failure(code: "source_unavailable")
        }
        var selected: [(PHAssetResource, String)] = [(primary, video ? "video" : "photo")]
        if live {
          guard let paired = available.first(where: { $0.type == .pairedVideo }) else {
            throw Bridge.Failure(code: "source_unavailable")
          }
          selected.append((paired, "paired_video"))
        }
        var resources: [[String: Any]] = []
        for (resource, role) in selected {
          let destination = folder.appendingPathComponent(role + "-" + resource.originalFilename)
          try await export(resource, to: destination)
          try Task.checkCancellation()
          guard pairing?.receiverID == target.receiverID else { return false }
          let ext = (resource.originalFilename as NSString).pathExtension.lowercased()
          let mime: [String: String] = [
            "heic": "image/heic", "heif": "image/heif", "jpg": "image/jpeg", "jpeg": "image/jpeg",
            "png": "image/png", "mov": "video/quicktime", "mp4": "video/mp4",
          ]
          guard let type = UTType(resource.uniformTypeIdentifier)?.preferredMIMEType ?? mime[ext] else {
            throw Bridge.Failure(code: "unsupported")
          }
          resources.append([
            "role": role, "filename": resource.originalFilename, "media_type": type,
            "path": destination.path,
          ])
        }
        guard await canPrepareForReceiver() else { return false }
        var metadata = try await burstFields(for: asset)
        // Keep the PhotoKit source/revision stable while creating a distinct,
        // auditable receiver asset for an explicit repeat backup.
        if rebackupThisSource { metadata["backupduck_rebackup_id"] = preparation?.request_id ?? UUID().uuidString }
        metadata["favorite"] = String(asset.isFavorite)
        if let date = asset.creationDate {
          metadata["created_at_ms"] = String(Int64(date.timeIntervalSince1970 * 1000))
        }
        if let location = asset.location {
          metadata["latitude"] = String(location.coordinate.latitude)
          metadata["longitude"] = String(location.coordinate.longitude)
        }
        let added = try await Bridge.call([
          "op": "enqueue", "receiver_id": target.receiverID, "source_id": asset.localIdentifier,
          "revision": currentRevision,
          "kind": live ? "motion" : video ? "video" : "photo", "preparation_id": requestID, "metadata": metadata,
          "resources": resources,
        ])
        retained = true
        if let response = try? JSONSerialization.jsonObject(with: added) as? [String: Any],
          let sources = response["sources"] as? [String: String]
        {
          retained = sources.values.contains { $0.hasPrefix(folder.path + "/") }
        }
        _ = try await Bridge.call([
          "op": "source_result", "receiver_id": target.receiverID, "source": requestID,
          "complete": true,
        ])
        preparationReason = nil
        message = nil
        if !executionBlocked { startWorker() }
        // Automatic preparation can move on as soon as the handoff is durable.
        // Receipt callbacks and the periodic refresh update the overview.
        if preparation == nil { await refresh() }
      } catch {
        // An access hold interrupts export without turning durable preparation
        // into a failed source that would need a manual retry after renewal.
        if executionBlocked || Task.isCancelled { return false }
        succeeded = false
        message = error.localizedDescription
        if preparationFailure == nil { preparationFailure = message }
        let reason = OriginalPreparationFailure.reason(error)
        preparationReason = reason
        _ = try? await Bridge.call(["op": "record_event", "receiver": false, "code": reason,
          "context": OriginalPreparationFailure.context(error)])
        _ = try? await Bridge.call([
          "op": "source_result", "receiver_id": target.receiverID, "source": requestID,
          "complete": false, "error": reason,
        ])
      }
    }
    if preparation == nil {
      await refreshPendingImportCount()
      if !executionBlocked { startWorker() }
      scheduleBackgroundWork()
    }
    if !succeeded, let preparationFailure { message = preparationFailure }
    return succeeded
  }
  func refreshStorage() async {
    guard ready else { return }
    do {
      let data = try await Bridge.call(["op": "storage_status", "receiver": false])
      var snapshot = try JSONDecoder().decode(StorageSnapshot.self, from: data)
      if snapshot.settings.log_days != 14 {
        snapshot.settings.log_days = 14
        _ = try await Bridge.call(["op": "save_storage_settings", "receiver": false,
          "settings": JSONSerialization.jsonObject(with: JSONEncoder().encode(snapshot.settings))])
      }
      if storage != snapshot { storage = snapshot }
      if storageError != nil { storageError = nil }
      lastStorageRefresh = Date()
    } catch { storageError = error.localizedDescription }
  }
  func saveStorage(_ settings: StorageSettings, performMaintenance: Bool = true) async {
    guard !savingStorage else { return }
    var settings = settings
    settings.log_days = 14
    savingStorage = true
    storageSettingsError = nil
    defer { savingStorage = false }
    do {
      _ = try await Bridge.call([
        "op": "save_storage_settings", "receiver": false,
        "settings": JSONSerialization.jsonObject(with: JSONEncoder().encode(settings)),
      ])
      await refreshStorage()
      if performMaintenance {
        if settings.auto_reclaim { await reclaimCache() }
        await processPendingImports()
      }
    } catch let error as Bridge.Failure where error.code == "invalid_input" {
      storageSettingsError = NSLocalizedString("storage_settings_invalid", comment: "")
    } catch { storageSettingsError = error.localizedDescription }
  }
  func reclaimCache() async {
    guard !reclaimingCache else { return }
    reclaimingCache = true
    cacheReclaimError = nil
    defer { reclaimingCache = false }
    do {
      _ = try await Bridge.call(["op": "reclaim_sender_cache"])
      await refreshStorage()
    } catch { cacheReclaimError = error.localizedDescription }
  }
  /// Durable work must be loaded even when storage/network gates prevent export.
  func refreshPendingImportCount() async {
    guard ready, let target = pairing else { return }
    do {
      let data = try await Bridge.call(["op": "pending_sources", "receiver_id": target.receiverID])
      guard pairing?.receiverID == target.receiverID else { return }
      let result = try JSONSerialization.jsonObject(with: data) as? [String: Any]
      if let count = result?["count"] as? Int { pendingImports = count }
    } catch { /* Preserve the last known count rather than reporting an empty queue. */ }
  }
  func updatePreparationStorageState() async {
    guard let storage else { return }
    if storage.export_allowance == 0 && (pendingImports > 0 || discoveryPending > 0) {
      let reason = storage.reason ?? storage.limitingReason
      if preparationReason != reason {
        preparationReason = reason
        await BackgroundTransfer.shared.recordSnapshot("preparation_storage_blocked")
      }
    } else if preparationReason == "local_free_space" || preparationReason == "local_cache_budget" {
      preparationReason = nil
    }
  }
  // Receipt callbacks can wake the producer without holding up the URLSession
  // executor. There is only one PhotoKit writer and no host-side job queue.
  func requestPreparation() {
    guard preparationTask == nil, Self.canPoll, !executionBlocked, ready, networkingStarted,
      BackupEnvironment.usesPhotoLibrary, let receiver = pairing?.receiverID else { return }
    preparationTask = Task { [weak self] in
      guard let self else { return }
      defer { self.preparationTask = nil }
      guard !Task.isCancelled, self.pairing?.receiverID == receiver else { return }
      await self.processPendingImports(continuous: true)
    }
  }
  private struct ExportPage: Decodable {
    let count: Int
    let unordered: [String]
    let preparations: [SourcePreparation]
  }
  private func nextOriginal(_ receiver: String, continuous: Bool) async throws -> SourcePreparation? {
    while !Task.isCancelled && pairing?.receiverID == receiver && (!continuous || Self.canPoll) {
      let data = try await Bridge.call(["op": "next_export", "receiver_id": receiver])
      guard pairing?.receiverID == receiver else { return nil }
      let page = try JSONDecoder().decode(ExportPage.self, from: data)
      if pendingImports != page.count { pendingImports = page.count }
      if page.count == 0 { preparationReason = nil }
      guard !executionBlocked, !scanningHistory, !importing, photoAccess == .full || photoAccess == .limited,
        !page.unordered.isEmpty || !page.preparations.isEmpty, await canPrepareForReceiver() else { return nil }
      if page.unordered.isEmpty {
        if storage?.export_allowance == 0 {
          await refreshStorage()
          guard storage?.export_allowance != 0 else { preparationReason = storage?.reason; return nil }
        }
        return page.preparations.first
      }
      // Backfill only capture dates. Never export originals for ordering.
      let dates = await PhotoBackupOrder.captureDates(page.unordered)
      try Task.checkCancellation()
      guard pairing?.receiverID == receiver else { return nil }
      _ = try await Bridge.call(["op": "source_dates", "receiver_id": receiver,
        "dates": page.unordered.map { [$0, dates[$0] ?? Int64.min] as [Any] }])
    }
    return nil
  }
  static func fillOriginals(continuous: Bool, next: () async throws -> SourcePreparation?,
    prepare: (SourcePreparation) async -> Void) async rethrows {
    var previous: String?
    var count = 0
    // Explicit background wakes retain their bounded pass. In the foreground
    // the core rechecks the window and receiver holds after every handoff.
    while !Task.isCancelled && (continuous || count < 5) {
      guard let request = try await next(), !Task.isCancelled,
        request.request_id != previous else { return }
      previous = request.request_id
      await prepare(request)
      count += 1
    }
  }
  private var orderingPendingSources = false
  func processPendingImports(continuous: Bool = false) async {
    guard BackupEnvironment.usesPhotoLibrary, ready, !importing, !orderingPendingSources,
      let receiver = pairing?.receiverID else { return }
    orderingPendingSources = true
    defer { orderingPendingSources = false }
    var attempted = false
    do {
      try await Self.fillOriginals(continuous: continuous) {
        try await self.nextOriginal(receiver, continuous: continuous)
      } prepare: { request in
        guard self.pairing?.receiverID == receiver, !self.executionBlocked,
          !self.scanningHistory, !self.importing, !continuous || Self.canPoll else { return }
        attempted = true
        _ = await self.importAssets([request.source], requestAuthorization: false,
          rebackupReceived: request.repeat, preparation: request)
      }
      if attempted {
        if !continuous { await refreshPendingImportCount() }
        scheduleBackgroundWork()
      }
    } catch is CancellationError {
      return
    } catch { message = error.localizedDescription }
  }
  var waitingReason: String? {
    if executionBlocked { return nil }
    if receiverUnavailable { return "receiver_unavailable" }
    if let preparationReason { return preparationReason }
    if waitingForNetwork { return "network" }
    if summary.running == 0 && summary.queued == 0 { return summary.waiting_reason }
    return nil
  }
  /// The compact footer describes the whole backup. Preparation can wait for
  /// cache space while transfers continue; full details retain that reason.
  var compactWaitingReason: String? {
    if executionBlocked { return nil }
    if receiverUnavailable { return "receiver_unavailable" }
    if waitingForNetwork { return "network" }
    if importing || summary.running > 0 { return nil }
    return waitingReason
  }
  private func export(_ resource: PHAssetResource, to url: URL) async throws {
    await refreshStorage()
    guard let snapshot = storage else { throw Bridge.Failure(code: "storage") }
    guard snapshot.export_allowance > 0 else {
      throw Bridge.Failure(code: snapshot.reason ?? snapshot.limitingReason)
    }
    guard await canPrepareForReceiver() else { throw Bridge.Failure(code: "receiver_unavailable") }
    let writer = try BoundedExportWriter(url: url, snapshot: snapshot)
    activeExport = writer
    defer { activeExport = nil }
    let options = PHAssetResourceRequestOptions()
    options.isNetworkAccessAllowed = true
    options.progressHandler = { progress in Task { @MainActor in self.exportProgress = progress } }
    try await withTaskCancellationHandler {
      try await withCheckedThrowingContinuation {
        (continuation: CheckedContinuation<Void, Error>) in
        let id = PHAssetResourceManager.default().requestData(
          for: resource, options: options, dataReceivedHandler: { writer.consume($0) },
          completionHandler: { error in
            if let error = writer.finish(error) {
              continuation.resume(throwing: error)
            } else {
              continuation.resume()
            }
          })
        writer.bind(id)
      }
    } onCancel: {
      writer.cancel()
    }
  }

}

enum Keychain {
  // Security framework calls can wait for system authorization after an ad-hoc
  // build changes. Never make that wait block AppKit or SwiftUI's main thread.
  static func readAsync() async throws -> Data? {
    try await withCheckedThrowingContinuation { continuation in
      DispatchQueue.global(qos: .userInitiated).async {
        continuation.resume(with: Result { try read() })
      }
    }
  }
  static func saveAsync(_ data: Data) async throws {
    try await withCheckedThrowingContinuation { (continuation: CheckedContinuation<Void, Error>) in
      DispatchQueue.global(qos: .userInitiated).async {
        continuation.resume(with: Result { try save(data) })
      }
    }
  }
  static func read() throws -> Data? { try BackupEnvironment.credentials.read() }
  static func save(_ data: Data) throws { try BackupEnvironment.credentials.save(data) }
}

/// The pairing record in the system keychain.
struct SystemKeychain: CredentialStore {
  private static var query: [String: Any] {
    #if BACKUPDUCK_IN_HOUSE
    let service = "app.backupduck.inhouse.pairing"
    #else
    var service = "app.backupduck.pairing"
    #if BACKUPDUCK_SUBSCRIPTION_TESTING
      if Bundle.main.bundleIdentifier == "app.backupduck.storekittest" {
        service = "app.backupduck.storekittest.pairing"
      }
    #endif
    #endif
    return [kSecClass as String: kSecClassGenericPassword,
      kSecAttrService as String: service, kSecAttrAccount as String: "receiver"]
  }
  func read() throws -> Data? {
    var q = Self.query
    q[kSecReturnData as String] = true
    q[kSecMatchLimit as String] = kSecMatchLimitOne
    var item: CFTypeRef?
    let status = SecItemCopyMatching(q as CFDictionary, &item)
    if status == errSecItemNotFound { return nil }
    guard status == errSecSuccess else { throw Bridge.Failure(code: "storage") }
    return item as? Data
  }
  func save(_ data: Data) throws {
    let update: [String: Any] = [kSecValueData as String: data]
    var status = SecItemUpdate(Self.query as CFDictionary, update as CFDictionary)
    if status == errSecItemNotFound {
      var q = Self.query
      q[kSecValueData as String] = data
      q[kSecAttrAccessible as String] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
      status = SecItemAdd(q as CFDictionary, nil)
    }
    guard status == errSecSuccess else { throw Bridge.Failure(code: "storage") }
  }
  func discardLeftover() throws {
    let status = SecItemDelete(Self.query as CFDictionary)
    guard status == errSecSuccess || status == errSecItemNotFound else { throw Bridge.Failure(code: "storage") }
  }
}

struct SenderSummary: Decodable {
  var waiting_reason: String?
  var next_retry_at: Int64?
  var active: Int? = nil
  var attention: Int? = nil
  var preparation_waiting: Int? = nil
  var preparation_failed: Int? = nil
  var total = 0
  var received = 0
  var published = 0
  var publication_failed = 0
  var conversion_required: Int? = nil
  var waiting = 0
  var failed = 0
  var queued = 0
  var running = 0
  var paused = 0
  var confirmed_bytes: Int64 = 0
  func count(for state: String) -> Int {
    switch state {
    case "active": return active ?? (queued + running + waiting + paused + max(0, received - published - publication_failed))
    case "attention": return attention ?? (failed + publication_failed + (preparation_failed ?? 0))
    case "saved": return published
    case "received": return received
    case "waiting": return waiting
    case "failed": return failed
    case "queued": return queued
    case "running": return running
    case "paused": return paused
    default: return total
    }
  }
}

extension BackupModel {
  func transferCount(for state: String) -> Int {
    switch state {
    case "preparing": return pendingImports
    case "scanned": return historicalImport?.checked ?? 0
    default: return summary.count(for: state)
    }
  }
}

/// Physical receiver readings fetched over the paired, pinned TLS channel.
struct ReceiverReadings: Decodable {
  let temperature_deci_celsius: Int?
  let temperature_observed_at_ms: UInt64?
  let free_bytes: UInt64?
}
