# Shared sender and native host contract

The shared Rust engine is the authority for preparation and transfer state.
Native hosts supply platform access and execution without inventing a second
queue, concurrency policy or success model.

| Responsibility | Authority | Native adaptation |
| --- | --- | --- |
| Asset/request identity, revision and receiver ownership | Rust core/native/sender | Stable media identifiers, revisions and resource access |
| Preparation order, retry and completion | Rust native maintenance | Export originals and report access, capacity or source errors |
| Transfer claims, concurrency and attempt generations | Rust sender | Execute claimed requests through the appropriate OS runtime |
| Pause, retry and durable byte confirmation | Rust sender/native | Lifecycle events and typed execution results |
| Receipt and receiver processing observations | Rust sender/native | Render confirmed facts and observe results |
| Permissions, credentials and OS scheduling | Native host | Platform APIs and explicit capability limits |

## Execution adapters

Apple hosts execute immutable Rust-planned requests with OS-managed URLSession
and reconcile platform tasks after restart. A Rust network future is not expected
to survive iOS suspension. Foreground-capable hosts can use `run_sender_batch`;
claim eligibility and compatibility fallback remain shared policy.

An authenticated `low_space` response closes admission for that receiver across
restarts. Outstanding requests can finish, including reserved chunk transfers.
While transfer candidates remain, automatic preparation for that receiver waits.
The next eligible admission check sends a single manifest after a minute, even
when previous versions stored longer low-space delays on individual jobs.
Only the matching attempt's accepted registration reopens the transfer window
and requeues the same receiver's remaining low-space waits immediately.
Replayed receipts, other receivers and explicit user pauses remain independent.

## Durable preparation

`register_preparations` stores request identity, receiver, revision, capture time
and repeat intent. `source_preparations` returns eligible work; `pending_sources`
provides the Apple-compatible view. `source_result` records completion or failure;
`retry_sources` restores the selected receiver's preparation work.

Apple hosts use `next_export` before each automatic original export. This reads
one eligible intent in durable order while the receiver has fewer than two
transfer windows of queued and running jobs. A full window or an execution
hold returns the backlog count without exporting originals. A receipt can
wake preparation directly. The periodic poll remains a fallback.

Temporary receiver loss during original export uses a timed network retry.
On the next eligible Apple export, earlier receiver-unavailable waits and
ordinary photo version conflicts are reconsidered for that receiver. When
PhotoKit reports a different revision for the same local identifier,
`refresh_photo_revision` retires the obsolete ordinary request and retains
the current one in a single transaction. The host checks that revision for
existing transfers before export. Explicit repeats keep the selected revision.
The historical snapshot and all prior receipt facts remain unchanged.

Hosts persist access descriptions before core registration and reconcile the
handoff by stable identity. Independent databases are not a cross-store atomic
transaction. Replay cannot revive completed work or redirect it to another target.
Metadata-only submission does not wait for original export inside a dialog.

## Source membership

Existing-library scans bind immutable snapshots to receiver and run identity.
Pause/resume preserves that binding. Replaying an acknowledged batch must retain
its exact membership rather than include newly discovered media. Missing snapshots
must not be silently rebuilt from the current library.

New-media discovery uses PhotoKit tokens, MediaStore generations or filesystem
snapshots as platform evidence. Enable/disable boundaries and receiver changes
must preserve their original context. Capture time is metadata, not a substitute
for discovery membership. Unknown boundaries remain unknown.

## State and UI

Preparation and transfer are separate stages. The UI distinguishes queued work,
byte receipt, phone-gallery publication and unknown cloud upload. Counts and
queries filter before pagination. Result observation must not block behind
original export. Background updates preserve list identity and selection.

This contract applies to future hosts as well as current Apple hosts. Android and
Windows sender completion, background execution and cross-device coverage must
be established independently; a shared API or matching prototype is not proof.

## Host access gate

`set_sender_access` persists host-verified `allowed` and optional `valid_until`
(Unix seconds). It is independent of the saved user pause and discovery settings.
The default is unrestricted; Apple store distribution supplies verified access,
while unrestricted distributions explicitly clear the deadline. `sender_status`
returns the stored `access_allowed`, stored `access_valid_until`, and effective
`execution_blocked` (user pause, denied access, or reached deadline).

Rust checks this gate before transfer claims, native task binding and eligible
preparation queries. Folder preparation rechecks access around resource copies
and atomically at queue handoff; interruption removes only its own staging copy.
Hosts also stop discovery, source preparation and active OS requests when access
closes, and recheck after suspension before resuming work.
Pending membership, attempts, confirmed progress and receipts remain durable.
Renewal removes only the access hold; explicit user pause and discovery choices
still apply. Result reconciliation remains available while execution is held.
An authenticated late receipt is recorded even when access has already ended.

OS-owned requests may finish while the app is suspended or cancellation is in
flight. The local gate cannot revoke a request at an exact wall-clock instant
without the app running. It does not reverse receipt, Pixel gallery publication,
or Google Photos activity, and none of these facts proves cloud backup.
