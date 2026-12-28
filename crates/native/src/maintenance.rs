//! Private runtime settings, bounded diagnostics, and managed sender-cache policy.
mod discovery;
mod history;
pub use discovery::DiscoverySource;
mod preparation;

use super::*;
pub use history::HistoryAction;
pub use preparation::PreparationRegistration;
use rusqlite::{params, Connection};

// Probe each key separately. Putting the OR inside a scan of pending_sources
// makes every history member and visible library item walk the receiver's queue.
// A source may have both a legacy entry and multiple preparation requests.
const PENDING_SOURCE_MATCH: &str = "
    EXISTS (SELECT 1 FROM pending_sources p
            WHERE p.receiver=h.receiver AND p.source=h.source)
    OR EXISTS (SELECT 1 FROM source_preparations r
               WHERE r.receiver=h.receiver AND r.source_ref=h.source
                 AND EXISTS (SELECT 1 FROM pending_sources p
                             WHERE p.receiver=r.receiver AND p.source=r.request))";

#[cfg(test)]
mod ordering_tests {
    use super::*;

    #[test]
    fn legacy_pending_queue_is_backfilled_without_losing_retries_or_membership() {
        let root = std::env::temp_dir().join(format!("backupduck-order-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        let conn = Connection::open(root.join("maintenance.sqlite3")).unwrap();
        conn.execute_batch("CREATE TABLE pending_sources(receiver TEXT NOT NULL,source TEXT NOT NULL,retry_at INTEGER NOT NULL DEFAULT 0,PRIMARY KEY(receiver,source));
            INSERT INTO pending_sources VALUES('a','old',0),('a','new',0),('a','retry',9223372036854775807),('b','other',0);").unwrap();
        drop(conn);
        let m = Maintenance::open(&root).unwrap();
        assert_eq!(
            m.pending("a").unwrap()["unordered"]
                .as_array()
                .unwrap()
                .len(),
            3
        );
        m.source_dates(
            "a",
            &[
                ("old".into(), 100),
                ("new".into(), 900),
                ("retry".into(), 1000),
            ],
        )
        .unwrap();
        drop(m);
        let m = Maintenance::open(&root).unwrap();
        assert_eq!(m.pending("a").unwrap()["sources"], json!(["new", "old"]));
        assert_eq!(m.pending("a").unwrap()["count"], 3);
        assert_eq!(m.pending("a").unwrap()["unordered"], json!([]));
        assert_eq!(m.pending("b").unwrap()["unordered"], json!(["other"]));
        m.conn
            .execute(
                "UPDATE pending_sources SET retry_at=0 WHERE receiver='a' AND source='retry'",
                [],
            )
            .unwrap();
        assert_eq!(
            m.pending("a").unwrap()["sources"],
            json!(["retry", "new", "old"])
        );
        drop(m);
        fs::remove_dir_all(root).unwrap();
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub cache_budget_bytes: u64,
    pub receiver_budget_bytes: u64,
    pub min_free_bytes: u64,
    pub auto_reclaim: bool,
    #[serde(default)]
    pub receiver_relay: bool,
    pub log_days: u32,
    pub log_limit: u32,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            cache_budget_bytes: 5 << 30,
            receiver_budget_bytes: 6 << 30,
            min_free_bytes: 1 << 30,
            auto_reclaim: true,
            // Fresh receivers retire staging originals only after a verified
            // gallery copy. Explicit/legacy saved preferences are deserialized
            // unchanged (the field's serde default remains false).
            receiver_relay: true,
            log_days: 14,
            log_limit: 5000,
        }
    }
}
pub struct Maintenance {
    conn: Connection,
    pub settings: Settings,
}
/// Diagnostics accept counters, fixed vocabulary and bounded error-domain
/// identifiers, excluding descriptions, filenames, endpoints and credentials.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct EventContext {
    #[serde(deserialize_with = "diagnostic_error_domain")]
    pub error_domain: Option<String>,
    pub error_code: Option<i64>,
    #[serde(deserialize_with = "diagnostic_error_domain")]
    pub underlying_domain: Option<String>,
    pub underlying_code: Option<i64>,
    pub photos_error: Option<PhotosErrorCase>,
    pub publication_error: Option<PublicationError>,
    pub queued: Option<u64>,
    pub running: Option<u64>,
    pub waiting: Option<u64>,
    pub failed: Option<u64>,
    pub pending_imports: Option<u64>,
    pub discovery_pending: Option<u64>,
    pub paused: Option<bool>,
    pub access_blocked: Option<bool>,
    pub active_requests: Option<u32>,
    pub next_retry_at: Option<i64>,
    pub http_status: Option<u16>,
    pub system_error: Option<i64>,
    pub bytes_sent: Option<u64>,
    pub bytes_expected: Option<u64>,
    pub execution: Option<Execution>,
    pub phase: Option<RequestPhase>,
    pub reason: Option<DispatchReason>,
    pub transfer_mode: Option<TransferMode>,
    pub request_id: Option<u64>,
    pub task_id: Option<u64>,
    pub generation: Option<u64>,
    pub submitted_at_ms: Option<u64>,
    pub observed_at_ms: Option<u64>,
    pub submission_execution: Option<Execution>,
    pub battery_percent: Option<u8>,
    pub charging: Option<bool>,
    pub low_power: Option<bool>,
    pub thermal_state: Option<u8>,
    pub network_available: Option<bool>,
    pub network_wifi: Option<bool>,
    pub network_cellular: Option<bool>,
    pub network_expensive: Option<bool>,
    pub network_constrained: Option<bool>,
    pub metrics_available: Option<bool>,
    pub transaction_count: Option<u32>,
    pub fetch_at_ms: Option<u64>,
    pub connect_at_ms: Option<u64>,
    pub tls_at_ms: Option<u64>,
    pub tls_end_at_ms: Option<u64>,
    pub send_at_ms: Option<u64>,
    pub sent_at_ms: Option<u64>,
    pub response_at_ms: Option<u64>,
    pub response_end_at_ms: Option<u64>,
    pub metric_start_ms: Option<u64>,
    pub metric_end_ms: Option<u64>,
    pub connection_reused: Option<bool>,
    pub duration_ms: Option<u64>,
    pub bytes_received: Option<u64>,
    pub first_body_at_ms: Option<u64>,
    pub body_complete: Option<bool>,
    pub cache_used_bytes: Option<u64>,
    pub free_bytes: Option<u64>,
    pub min_free_bytes: Option<u64>,
    pub export_allowance: Option<u64>,
}
/// Public PhotoKit cases only; raw NSError userInfo never crosses this boundary.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PhotosErrorCase {
    InternalError,
    UserCancelled,
    LibraryVolumeOffline,
    RelinquishingLibraryBundleToWriter,
    SwitchingSystemPhotoLibrary,
    NetworkAccessRequired,
    NetworkError,
    IdentifierNotFound,
    MultipleIdentifiersFound,
    ChangeNotSupported,
    OperationInterrupted,
    InvalidResource,
    MissingResource,
    NotEnoughSpace,
    RequestNotSupportedForAsset,
    LimitExceeded,
    AccessRestricted,
    AccessUserDenied,
    LibraryInFileProviderSyncRoot,
    PersistentChangeTokenExpired,
    PersistentChangeDetailsUnavailable,
    Unknown,
}
fn diagnostic_error_domain<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<String>, D::Error> {
    let value = Option::<String>::deserialize(deserializer)?;
    if value.as_ref().is_some_and(|domain| {
        domain.is_empty()
            || domain.len() > 128
            || !domain
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
    }) {
        return Err(serde::de::Error::custom("invalid diagnostic error domain"));
    }
    Ok(value)
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PublicationError {
    Unsupported,
    BurstJpegMpf,
    BurstJpegExtendedXmp,
    BurstJpegMultipleXmp,
    BurstJpegXmpConflict,
    BurstJpegXmp,
    BurstJpegStructure,
    ConversionRequired,
    LowSpace,
    Storage,
    Integrity,
    InvalidInput,
    GalleryCopyChanged,
    GalleryCopyMissing,
    PublicationDateFailed,
    OperationFailed,
    Other,
}
impl PublicationError {
    pub fn from_code(code: Option<&str>) -> Self {
        match code {
            Some("unsupported") => Self::Unsupported,
            Some("burst_jpeg_mpf") => Self::BurstJpegMpf,
            Some("burst_jpeg_extended_xmp") => Self::BurstJpegExtendedXmp,
            Some("burst_jpeg_multiple_xmp") => Self::BurstJpegMultipleXmp,
            Some("burst_jpeg_xmp_conflict") => Self::BurstJpegXmpConflict,
            Some("burst_jpeg_xmp") => Self::BurstJpegXmp,
            Some("burst_jpeg_structure") => Self::BurstJpegStructure,
            Some("conversion_required") => Self::ConversionRequired,
            Some("low_space" | "processing_low_space") => Self::LowSpace,
            Some("storage") => Self::Storage,
            Some("integrity") => Self::Integrity,
            Some("invalid_input") => Self::InvalidInput,
            Some("gallery_copy_changed") => Self::GalleryCopyChanged,
            Some("gallery_copy_missing") => Self::GalleryCopyMissing,
            Some("publication_date_failed") => Self::PublicationDateFailed,
            Some("operation_failed") | None => Self::OperationFailed,
            Some(_) => Self::Other,
        }
    }
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferMode {
    Bundle,
    SpaceProbe,
    ResumeChunks,
    CacheLimitedChunks,
    LegacyChunks,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Execution {
    Foreground,
    Background,
    Inactive,
    Desktop,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestPhase {
    Bundle,
    Manifest,
    Upload,
    Commit,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DispatchReason {
    Paused,
    AccessExpired,
    Unpaired,
    ReceiverUnavailable,
    ActiveRequest,
    NoEligibleJob,
    PreparationFailed,
}
fn database(e: rusqlite::Error) -> Error {
    Error::Storage(e.to_string())
}
impl Maintenance {
    pub fn open(root: &Path) -> Result<Self> {
        fs::create_dir_all(root)?;
        let conn = Connection::open(root.join("maintenance.sqlite3")).map_err(database)?;
        conn.busy_timeout(std::time::Duration::from_secs(2))
            .map_err(database)?;
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;
          CREATE TABLE IF NOT EXISTS configuration(id INTEGER PRIMARY KEY CHECK(id=1), value TEXT NOT NULL);
          CREATE TABLE IF NOT EXISTS history_runs(receiver TEXT PRIMARY KEY, run INTEGER NOT NULL, state TEXT NOT NULL);
          CREATE TABLE IF NOT EXISTS history_members(receiver TEXT NOT NULL, source TEXT NOT NULL, revision TEXT NOT NULL, PRIMARY KEY(receiver,source));
          CREATE TABLE IF NOT EXISTS pending_sources(receiver TEXT NOT NULL, source TEXT NOT NULL, retry_at INTEGER NOT NULL DEFAULT 0, PRIMARY KEY(receiver,source));
          CREATE TABLE IF NOT EXISTS events(id INTEGER PRIMARY KEY, ts INTEGER NOT NULL, code TEXT NOT NULL, job_id INTEGER, amount INTEGER);") .map_err(database)?;
        Self::migrate_preparations(&conn)?;
        Self::migrate_discovery(&conn)?;
        let has_capture_date: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM pragma_table_info('pending_sources') WHERE name='created_at_ms')",
            [], |r| r.get(0)).map_err(database)?;
        if !has_capture_date {
            conn.execute(
                "ALTER TABLE pending_sources ADD COLUMN created_at_ms INTEGER",
                [],
            )
            .map_err(database)?;
        }
        let has_added: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('pending_sources') WHERE name='added_at_ms')", [], |r|r.get(0)).map_err(database)?;
        if !has_added {
            conn.execute(
                "ALTER TABLE pending_sources ADD COLUMN added_at_ms INTEGER",
                [],
            )
            .map_err(database)?;
        }
        for column in ["feed_cursor", "state_changed_at_ms"] {
            let present:bool=conn.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('pending_sources') WHERE name=?1)",[column],|r|r.get(0)).map_err(database)?;
            if !present {
                conn.execute(
                    &format!("ALTER TABLE pending_sources ADD COLUMN {column} INTEGER"),
                    [],
                )
                .map_err(database)?;
            }
        }
        conn.execute_batch("CREATE TABLE IF NOT EXISTS task_sequence(id INTEGER PRIMARY KEY CHECK(id=1),value INTEGER NOT NULL);
          UPDATE pending_sources SET feed_cursor=-rowid WHERE feed_cursor IS NULL;
          INSERT OR IGNORE INTO task_sequence SELECT 1,COALESCE(MAX(-feed_cursor),0) FROM pending_sources;
          DROP TRIGGER IF EXISTS pending_added_time;
          CREATE TRIGGER pending_added_time AFTER INSERT ON pending_sources BEGIN
            UPDATE task_sequence SET value=value+1 WHERE id=1;
            UPDATE pending_sources SET feed_cursor=-(SELECT value FROM task_sequence WHERE id=1),added_at_ms=CAST(strftime('%s','now') AS INTEGER)*1000,state_changed_at_ms=CAST(strftime('%s','now') AS INTEGER)*1000 WHERE rowid=new.rowid;
          END;
          CREATE TRIGGER IF NOT EXISTS pending_state_time AFTER UPDATE OF error_code,retry_at ON pending_sources WHEN old.error_code IS NOT new.error_code OR old.retry_at!=new.retry_at BEGIN UPDATE pending_sources SET state_changed_at_ms=CAST(strftime('%s','now') AS INTEGER)*1000 WHERE rowid=new.rowid; END;").map_err(database)?;
        let has_snapshot:bool=conn.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('history_runs') WHERE name='snapshot_id')",[],|r|r.get(0)).map_err(database)?;
        if !has_snapshot {
            conn.execute("ALTER TABLE history_runs ADD COLUMN snapshot_id TEXT", [])
                .map_err(database)?;
        }
        let history_date: bool = conn.query_row("SELECT EXISTS(SELECT 1 FROM pragma_table_info('history_members') WHERE name='created_at_ms')", [], |r|r.get(0)).map_err(database)?;
        if !history_date {
            conn.execute(
                "ALTER TABLE history_members ADD COLUMN created_at_ms INTEGER",
                [],
            )
            .map_err(database)?;
        }
        conn.execute("CREATE INDEX IF NOT EXISTS history_capture_order ON history_members(receiver,created_at_ms,source)", []).map_err(database)?;
        conn.execute("CREATE INDEX IF NOT EXISTS pending_capture_order ON pending_sources(receiver,created_at_ms DESC,source)", []).map_err(database)?;
        conn.execute(
            "CREATE INDEX IF NOT EXISTS pending_summary ON pending_sources(receiver,error_code)",
            [],
        )
        .map_err(database)?;
        let has_context: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_table_info('events') WHERE name='context')",
                [],
                |r| r.get(0),
            )
            .map_err(database)?;
        if !has_context {
            conn.execute("ALTER TABLE events ADD COLUMN context TEXT", [])
                .map_err(database)?;
        }
        let saved: Option<String> = conn
            .query_row("SELECT value FROM configuration WHERE id=1", [], |r| {
                r.get(0)
            })
            .optional()
            .map_err(database)?;
        let settings = saved
            .map(|s| serde_json::from_str(&s))
            .transpose()?
            .unwrap_or_default();
        let value = Self { conn, settings };
        value.prune()?;
        Ok(value)
    }
    pub fn save(&mut self, settings: Settings) -> Result<()> {
        if !(1..=(1u64 << 40)).contains(&settings.cache_budget_bytes)
            || !(1..=(1u64 << 40)).contains(&settings.receiver_budget_bytes)
            || !(0..=(100u64 << 30)).contains(&settings.min_free_bytes)
            || !(1..=90).contains(&settings.log_days)
            || !(100..=20000).contains(&settings.log_limit)
        {
            return Err(Error::Invalid("storage settings".into()));
        }
        self.conn.execute("INSERT INTO configuration VALUES(1,?1) ON CONFLICT(id) DO UPDATE SET value=excluded.value", [serde_json::to_string(&settings)?]).map_err(database)?;
        self.settings = settings;
        self.conn
            .execute("UPDATE pending_sources SET retry_at=0", [])
            .map_err(database)?;
        self.log("settings_changed", None, None)?;
        self.prune()
    }
    pub fn log(&self, code: &str, job: Option<i64>, amount: Option<u64>) -> Result<()> {
        self.log_context(code, job, amount, None)
    }
    pub fn log_context(
        &self,
        code: &str,
        job: Option<i64>,
        amount: Option<u64>,
        context: Option<&EventContext>,
    ) -> Result<()> {
        if code.is_empty()
            || code.len() > 48
            || !code.bytes().all(|c| c.is_ascii_lowercase() || c == b'_')
        {
            return Err(Error::Invalid("event code".into()));
        }
        let context = context.map(serde_json::to_string).transpose()?;
        let amount = amount.map(|v| v.min(i64::MAX as u64) as i64);
        // Waiting is a state observation, not a heartbeat. Compare with the last
        // observation of this code even across other events and process restarts.
        // The observation clock advances on every poll; it is not a state change.
        // One SQL statement keeps the comparison and append atomic.
        self.conn.execute(
            "INSERT INTO events(ts,code,job_id,amount,context)
             SELECT ?1,?2,?3,?4,?5 WHERE ?2<>'dispatch_waiting' OR NOT EXISTS (
               SELECT 1 FROM (SELECT job_id,amount,context FROM events WHERE code=?2 ORDER BY id DESC LIMIT 1)
               WHERE job_id IS ?3 AND amount IS ?4
                 AND json_remove(context,'$.observed_at_ms') IS json_remove(?5,'$.observed_at_ms'))",
            params![now(), code, job, amount, context],
        ).map_err(database)?;
        self.prune()
    }
    fn prune(&self) -> Result<()> {
        self.conn.execute("DELETE FROM events WHERE ts<?1 OR id NOT IN (SELECT id FROM events ORDER BY id DESC LIMIT ?2)",params![now()-i64::from(self.settings.log_days)*86400,self.settings.log_limit]).map_err(database)?;
        Ok(())
    }
    pub fn schedule_sources(&self, receiver: &str, sources: &[String]) -> Result<()> {
        if receiver.is_empty()
            || receiver.len() > 256
            || sources.len() > 10000
            || sources.iter().any(|s| s.is_empty() || s.len() > 8192)
        {
            return Err(Error::Invalid("pending sources".into()));
        }
        let tx = self.conn.unchecked_transaction().map_err(database)?;
        for source in sources {
            tx.execute(
                "INSERT OR IGNORE INTO pending_sources(receiver,source) VALUES(?1,?2)",
                params![receiver, source],
            )
            .map_err(database)?;
        }
        tx.commit().map_err(database)?;
        Ok(())
    }
    pub fn pending_states(
        &self,
        receiver: &str,
        sources: &[(String, String)],
    ) -> Result<std::collections::BTreeMap<String, String>> {
        if sources.len() > 400 {
            return Err(Error::Invalid("source window".into()));
        }
        let sql =
            format!("SELECT {PENDING_SOURCE_MATCH} FROM (SELECT ?1 AS receiver, ?2 AS source) h");
        let mut query = self.conn.prepare(&sql).map_err(database)?;
        let mut result = std::collections::BTreeMap::new();
        for (id, _) in sources {
            let pending: bool = query
                .query_row(params![receiver, id], |r| r.get(0))
                .map_err(database)?;
            if pending {
                result.insert(id.clone(), "preparing".into());
            }
        }
        Ok(result)
    }
    /// Ascending-page shorthand for the pagination regression tests.
    #[cfg(test)]
    pub fn source_page(&self, receiver: &str, history: bool, after: i64) -> Result<Value> {
        self.source_page_ordered(receiver, history, after, false)
    }
    /// Read-only, receiver-scoped browsing includes delayed preparation retries.
    pub fn source_page_ordered(
        &self,
        receiver: &str,
        history: bool,
        after: i64,
        descending: bool,
    ) -> Result<Value> {
        let tx = self.conn.unchecked_transaction().map_err(database)?;
        let comparison = if descending { "<" } else { ">" };
        let direction = if descending { "DESC" } else { "ASC" };
        let (count_sql, page_sql) = if history {
            ("SELECT COUNT(*) FROM history_members WHERE receiver=?1",
             format!("SELECT h.rowid,h.source,h.revision,p.retry_at FROM history_members h LEFT JOIN pending_sources p ON p.receiver=h.receiver AND p.source=h.source WHERE h.receiver=?1 AND (?2=0 OR h.rowid{comparison}?2) ORDER BY h.rowid {direction} LIMIT 100"))
        } else {
            ("SELECT COUNT(*) FROM pending_sources WHERE receiver=?1",
             format!("SELECT rowid,source,'',retry_at FROM pending_sources WHERE receiver=?1 AND (?2=0 OR rowid{comparison}?2) ORDER BY rowid {direction} LIMIT 100"))
        };
        let total: i64 = tx
            .query_row(count_sql, [receiver], |r| r.get(0))
            .map_err(database)?;
        let run: Option<i64> = tx
            .query_row(
                "SELECT run FROM history_runs WHERE receiver=?1",
                [receiver],
                |r| r.get(0),
            )
            .optional()
            .map_err(database)?;
        let rows =
            {
                let mut query = tx.prepare(&page_sql).map_err(database)?;
                let rows = query.query_map(params![receiver, after], |r| Ok(json!({
                "cursor": r.get::<_,i64>(0)?, "source": r.get::<_,String>(1)?,
                "revision": r.get::<_,String>(2)?, "retry_at": r.get::<_,Option<i64>>(3)?
            }))).map_err(database)?.collect::<std::result::Result<Vec<_>,_>>().map_err(database)?;
                rows
            };
        tx.commit().map_err(database)?;
        Ok(json!({"total":total,"run":run,"items":rows}))
    }
    pub fn missing_browse_dates(&self, receiver: &str, history: bool) -> Result<Vec<String>> {
        let table = if history {
            "history_members"
        } else {
            "pending_sources"
        };
        let mut stmt = self
            .conn
            .prepare(&format!(
                "SELECT source FROM {table} WHERE receiver=?1 AND created_at_ms IS NULL LIMIT 200"
            ))
            .map_err(database)?;
        let rows = stmt
            .query_map([receiver], |r| r.get(0))
            .map_err(database)?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(database)?;
        Ok(rows)
    }
    pub fn source_page_sorted(
        &self,
        receiver: &str,
        history: bool,
        after: i64,
        after_value: Option<i64>,
        sort: &str,
        descending: bool,
    ) -> Result<Value> {
        if sort != "capture" && sort != "added" {
            return Err(Error::Invalid("source sort".into()));
        }
        let table = if history {
            "history_members"
        } else {
            "pending_sources"
        };
        let raw = if sort == "capture" {
            "created_at_ms"
        } else {
            "rowid"
        };
        let unknown = if descending { i64::MIN } else { i64::MAX };
        let value = format!("CASE WHEN {raw}>0 THEN {raw} ELSE {unknown} END");
        let direction = if descending { "DESC" } else { "ASC" };
        let comparison = if descending { "<" } else { ">" };
        let cursor = if after == 0 {
            0
        } else {
            after_value.ok_or_else(|| Error::Invalid("sort cursor".into()))?
        };
        let tx = self.conn.unchecked_transaction().map_err(database)?;
        let total: i64 = tx
            .query_row(
                &format!("SELECT COUNT(*) FROM {table} WHERE receiver=?1"),
                [receiver],
                |r| r.get(0),
            )
            .map_err(database)?;
        let run: Option<i64> = tx
            .query_row(
                "SELECT run FROM history_runs WHERE receiver=?1",
                [receiver],
                |r| r.get(0),
            )
            .optional()
            .map_err(database)?;
        let source_ref = if history {
            "source"
        } else {
            "COALESCE((SELECT source_ref FROM source_preparations r WHERE r.receiver=pending_sources.receiver AND r.request=pending_sources.source),source)"
        };
        let revision = if history {
            "revision"
        } else {
            "COALESCE((SELECT revision FROM source_preparations r WHERE r.receiver=pending_sources.receiver AND r.request=pending_sources.source),'')"
        };
        let retry = if history {
            "(SELECT retry_at FROM pending_sources p WHERE p.receiver=history_members.receiver AND p.source=history_members.source)"
        } else {
            "retry_at"
        };
        let error = if history { "NULL" } else { "error_code" };
        let sql=format!("SELECT rowid,{source_ref},{revision},{retry},created_at_ms,{value},source,{error} FROM {table} WHERE receiver=?1 AND (?2=0 OR ({value},rowid){comparison}(?3,?2)) ORDER BY {value} {direction},rowid {direction} LIMIT 100");
        let rows = {
            let mut stmt = tx.prepare(&sql).map_err(database)?;
            let rows=stmt.query_map(params![receiver,after,cursor],|r|Ok(json!({"cursor":r.get::<_,i64>(0)?,"source":r.get::<_,String>(1)?,"revision":r.get::<_,String>(2)?,"retry_at":r.get::<_,Option<i64>>(3)?,"created_at_ms":r.get::<_,Option<i64>>(4)?,"sort_value":r.get::<_,i64>(5)?,"request_id":r.get::<_,String>(6)?,"error_code":r.get::<_,Option<String>>(7)?}))).map_err(database)?.collect::<std::result::Result<Vec<_>,_>>().map_err(database)?;
            rows
        };
        tx.commit().map_err(database)?;
        Ok(json!({"total":total,"run":run,"items":rows}))
    }
    pub fn pending(&self, receiver: &str) -> Result<Value> {
        self.pending_page(receiver, 5)
    }
    pub fn pending_page(&self, receiver: &str, limit: u32) -> Result<Value> {
        let count: i64 = self
            .conn
            .query_row(
                "SELECT COUNT(*) FROM pending_sources WHERE receiver=?1",
                [receiver],
                |r| r.get(0),
            )
            .map_err(database)?;
        if limit == 0 {
            return Ok(json!({"count":count,"sources":[],"unordered":[],"preparations":[]}));
        }
        let mut s=self.conn.prepare("SELECT source FROM pending_sources WHERE receiver=?1 AND retry_at<=?2 AND (error_code IS NULL OR error_code IN ('local_cache_budget','local_free_space','network')) ORDER BY created_at_ms DESC,source LIMIT ?3").map_err(database)?;
        let ids = s
            .query_map(params![receiver, now(), limit], |r| r.get::<_, String>(0))
            .map_err(database)?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(database)?;
        let mut query = self.conn.prepare("SELECT source FROM pending_sources WHERE receiver=?1 AND created_at_ms IS NULL ORDER BY rowid LIMIT 200").map_err(database)?;
        let unordered = query
            .query_map([receiver], |r| r.get::<_, String>(0))
            .map_err(database)?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(database)?;
        // Resolve native access identifiers without changing shared queue order.
        // Apple can resume explicit repeat requests after process exit without
        // retaining a second platform-owned scheduling queue.
        let preparations = ids.iter().map(|id| {
            let row: Option<(String, Option<String>, bool)> = self.conn.query_row(
                "SELECT source_ref,revision,repeating FROM source_preparations WHERE receiver=?1 AND request=?2",
                params![receiver,id], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?)))
                .optional().map_err(database)?;
            let (source, revision, repeating) = row.unwrap_or((id.clone(), None, false));
            Ok(json!({"request_id":id,"source":source,"revision":revision,"repeat":repeating}))
        }).collect::<Result<Vec<_>>>()?;
        Ok(json!({"count":count,"sources":ids,"unordered":unordered,"preparations":preparations}))
    }
    /// Metadata-only backfill also orders queues created by older app versions.
    /// Missing or inaccessible dates sort last; no source membership is removed.
    pub fn source_dates(&self, receiver: &str, dates: &[(String, i64)]) -> Result<()> {
        if dates.len() > 200 {
            return Err(Error::Invalid("source dates".into()));
        }
        let tx = self.conn.unchecked_transaction().map_err(database)?;
        for (source, date) in dates {
            tx.execute(
                "UPDATE history_members SET created_at_ms=?3 WHERE receiver=?1 AND source=?2",
                params![receiver, source, date],
            )
            .map_err(database)?;
            tx.execute(
                "UPDATE pending_sources SET created_at_ms=?3 WHERE receiver=?1 AND source=?2",
                params![receiver, source, date],
            )
            .map_err(database)?;
        }
        tx.commit().map_err(database)?;
        Ok(())
    }
    #[cfg(test)]
    pub fn source_result(&self, receiver: &str, source: &str, complete: bool) -> Result<()> {
        self.source_result_with_error(receiver, source, complete, None)
    }
    pub fn events(&self) -> Result<Value> {
        self.event_update(None)
    }
    /// Cursor queries decode only new records. Retention bounds let clients
    /// discard expired entries without downloading the entire journal again.
    pub fn event_update(&self, after: Option<i64>) -> Result<Value> {
        self.prune()?;
        let tx = self.conn.unchecked_transaction().map_err(database)?;
        let (oldest, newest): (Option<i64>, Option<i64>) = tx
            .query_row("SELECT MIN(id),MAX(id) FROM events", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .map_err(database)?;
        let reset = after.is_some_and(|cursor| cursor > newest.unwrap_or(0));
        let cursor = if reset { 0 } else { after.unwrap_or(0) };
        let entries = {
            let mut s = tx.prepare("SELECT ts,code,job_id,amount,context,id FROM events WHERE id>?1 ORDER BY id DESC LIMIT ?2").map_err(database)?;
            let rows = s.query_map(params![cursor, self.settings.log_limit], |r| {
                let context = r.get::<_,Option<String>>(4)?;
                let context = context.map(|s| serde_json::from_str::<EventContext>(&s)).transpose()
                    .map_err(|e| rusqlite::Error::FromSqlConversionFailure(4, rusqlite::types::Type::Text, Box::new(e)))?;
                Ok(json!({"id":r.get::<_,i64>(5)?,"timestamp":r.get::<_,i64>(0)?,"code":r.get::<_,String>(1)?,"job_id":r.get::<_,Option<i64>>(2)?,"bytes":r.get::<_,Option<i64>>(3)?,"context":context}))
            }).map_err(database)?;
            rows.collect::<std::result::Result<Vec<_>, _>>()
                .map_err(database)?
        };
        tx.commit().map_err(database)?;
        if after.is_none() {
            return Ok(Value::Array(entries));
        }
        Ok(json!({"entries":entries,"oldest_id":oldest,"newest_id":newest,"reset":reset}))
    }
}
use rusqlite::OptionalExtension;
/// Count only regular files; never follow a link outside the application's cache.
pub fn directory_bytes(root: &Path) -> u64 {
    fn visit(path: &Path, depth: u8) -> u64 {
        if depth > 4 {
            return 0;
        }
        let Ok(entries) = fs::read_dir(path) else {
            return 0;
        };
        entries
            .flatten()
            .map(|e| {
                let Ok(kind) = e.file_type() else {
                    return 0;
                };
                if kind.is_file() {
                    e.metadata().map(|m| m.len()).unwrap_or(0)
                } else if kind.is_dir() {
                    visit(&e.path(), depth + 1)
                } else {
                    0
                }
            })
            .fold(0, u64::saturating_add)
    }
    visit(root, 0)
}
impl SenderHost {
    pub fn storage_status(&self) -> Result<Value> {
        let m = self.maintenance.lock().map_err(lock)?;
        let used = directory_bytes(&self.export_root) + directory_bytes(&self.request_root);
        let free = fs2::available_space(&self.request_root)?;
        // Leave room for one in-flight request and filesystem bookkeeping.
        let allowance = m
            .settings
            .cache_budget_bytes
            .saturating_sub(used)
            .min(free.saturating_sub(m.settings.min_free_bytes))
            .saturating_sub(8 << 20);
        let reason = if free <= m.settings.min_free_bytes + (8 << 20) {
            Some("local_free_space")
        } else if used + (8 << 20) >= m.settings.cache_budget_bytes {
            Some("local_cache_budget")
        } else {
            None
        };
        Ok(
            json!({"settings":m.settings,"used_bytes":used,"free_bytes":free,"export_allowance":allowance,"reason":reason}),
        )
    }
    fn reclaim_job(&self, job: &Job) -> Result<u64> {
        if job.state != backupduck_sender::JobState::Received {
            return Ok(0);
        }
        self.reclaim_owned_sources(job)
    }
    fn reclaim_owned_sources(&self, job: &Job) -> Result<u64> {
        if fs::symlink_metadata(&self.export_root)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false)
        {
            return Ok(0);
        }
        let sender = self.sender.lock().map_err(lock)?;
        let Ok(root) = self.export_root.canonicalize() else {
            return Ok(0);
        };
        let mut removed = 0;
        for source in job.sources.values() {
            let p = Path::new(source);
            let Ok(metadata) = fs::symlink_metadata(p) else {
                continue;
            };
            if !metadata.file_type().is_file() || sender.source_in_use(source)? {
                continue;
            }
            let Ok(relative) = p.strip_prefix(&self.export_root) else {
                continue;
            };
            // Exports have exactly one app-created directory below exports/.
            if relative.components().count() != 2 {
                continue;
            }
            let Some(parent) = p.parent() else {
                continue;
            };
            if fs::symlink_metadata(parent)?.file_type().is_symlink() {
                continue;
            }
            let actual = p.canonicalize()?;
            if actual != root.join(relative) {
                continue;
            }
            fs::remove_file(p)?;
            removed += metadata.len();
            let _ = fs::remove_dir(parent);
        }
        drop(sender);
        if removed > 0 {
            self.maintenance.lock().map_err(lock)?.log(
                "cache_reclaimed",
                Some(job.id),
                Some(removed),
            )?;
        }
        Ok(removed)
    }
    pub fn retire_delivered_cache(&self, previous: &str, current: &str) -> Result<Value> {
        let jobs = self
            .sender
            .lock()
            .map_err(lock)?
            .archive_delivered_duplicates(previous, current)?;
        let mut reclaimed = 0;
        for job in &jobs {
            reclaimed += self.reclaim_owned_sources(job)?;
        }
        Ok(json!({"archived_jobs": jobs.len(), "reclaimed_bytes": reclaimed}))
    }
    pub fn reclaim_received(&self) -> Result<u64> {
        let mut cursor = 0;
        let mut total = 0;
        loop {
            let jobs = self.sender.lock().map_err(lock)?.list_filtered(
                cursor,
                200,
                None,
                Some("received"),
            )?;
            if jobs.is_empty() {
                break;
            }
            cursor = jobs.last().unwrap().id;
            for job in jobs {
                total += self.reclaim_job(&job)?;
            }
        }
        Ok(total)
    }
    pub fn record_result(&self, job: &Job) {
        let code = match job.state {
            backupduck_sender::JobState::Received => Some("transfer_received"),
            backupduck_sender::JobState::Waiting | backupduck_sender::JobState::Failed => {
                job.error_code.as_deref()
            }
            _ => None,
        };
        if let Some(code) = code {
            let _ = self
                .maintenance
                .lock()
                .map(|m| m.log(code, Some(job.id), Some(job.confirmed_bytes)));
        }
        let reclaim = self
            .maintenance
            .lock()
            .map(|m| m.settings.auto_reclaim)
            .unwrap_or(false);
        if reclaim && self.reclaim_job(job).is_err() {
            let _ = self
                .maintenance
                .lock()
                .map(|m| m.log("cache_reclaim_failed", Some(job.id), None));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use backupduck_sender::JobState;
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    #[test]
    fn fresh_receiver_recycles_verified_staging_without_overriding_saved_retention() {
        let root = Temp::new();
        let mut m = Maintenance::open(&root.0).unwrap();
        assert!(m.settings.receiver_relay);
        let mut retain = m.settings.clone();
        retain.receiver_relay = false;
        m.save(retain).unwrap();
        drop(m);
        assert!(!Maintenance::open(&root.0).unwrap().settings.receiver_relay);
        let mut legacy = serde_json::to_value(Settings::default()).unwrap();
        legacy.as_object_mut().unwrap().remove("receiver_relay");
        assert!(!serde_json::from_value::<Settings>(legacy).unwrap().receiver_relay,
            "An old settings record without a relay flag must not begin deleting staging copies silently");
    }
    #[test]
    fn event_ids_survive_new_entries_and_distinguish_identical_events() {
        let root = Temp::new();
        let m = Maintenance::open(&root.0).unwrap();
        m.log("sender_started", None, None).unwrap();
        m.log("sender_started", None, None).unwrap();
        let before = m.events().unwrap();
        assert_ne!(before[0]["id"], before[1]["id"]);
        m.log("app_foreground", None, None).unwrap();
        let after = m.events().unwrap();
        assert_eq!(before[0]["id"], after[1]["id"]);
        assert_eq!(before[1]["id"], after[2]["id"]);
    }

    #[test]
    fn event_cursor_returns_only_new_records_and_reports_retention() {
        let root = Temp::new();
        let m = Maintenance::open(&root.0).unwrap();
        m.log("sender_started", None, None).unwrap();
        let first = m.event_update(Some(0)).unwrap();
        let cursor = first["newest_id"].as_i64().unwrap();
        assert_eq!(first["entries"].as_array().unwrap().len(), 1);
        assert_eq!(first["reset"], false);
        m.log("app_foreground", None, None).unwrap();
        let next = m.event_update(Some(cursor)).unwrap();
        assert_eq!(next["entries"].as_array().unwrap().len(), 1);
        assert_eq!(next["entries"][0]["code"], "app_foreground");
        let newest = next["newest_id"].as_i64().unwrap();
        assert!(m.event_update(Some(newest)).unwrap()["entries"]
            .as_array()
            .unwrap()
            .is_empty());
        assert_eq!(m.events().unwrap().as_array().unwrap().len(), 2);
        m.conn
            .execute("UPDATE events SET ts=0 WHERE id=?1", [cursor])
            .unwrap();
        let retained = m.event_update(Some(newest)).unwrap();
        assert_eq!(retained["oldest_id"], newest);
        assert!(retained["entries"].as_array().unwrap().is_empty());
        m.conn.execute("DELETE FROM events", []).unwrap();
        let empty = m.event_update(Some(newest)).unwrap();
        assert_eq!(empty["reset"], true);
        assert!(empty["newest_id"].is_null());
    }

    #[test]
    fn waiting_observations_dedupe_across_events_restarts_and_cursor_exports() {
        let root = Temp::new();
        let m = Maintenance::open(&root.0).unwrap();
        let mut context = EventContext {
            queued: Some(0),
            running: Some(0),
            waiting: Some(0),
            reason: Some(DispatchReason::NoEligibleJob),
            ..Default::default()
        };
        m.log_context("dispatch_waiting", None, None, Some(&context))
            .unwrap();
        let cursor = m.event_update(Some(0)).unwrap()["newest_id"]
            .as_i64()
            .unwrap();
        for tick in 0..6 {
            context.observed_at_ms = Some(1_000 + tick * 62_000);
            m.log_context("dispatch_waiting", None, None, Some(&context))
                .unwrap();
        }
        assert_eq!(m.events().unwrap().as_array().unwrap().len(), 1);
        assert_eq!(m.event_update(Some(cursor)).unwrap()["entries"], json!([]));
        m.log("app_foreground", None, None).unwrap();
        drop(m);
        let m = Maintenance::open(&root.0).unwrap();
        m.log_context("dispatch_waiting", None, None, Some(&context))
            .unwrap();
        assert_eq!(m.events().unwrap().as_array().unwrap().len(), 2);
        // Counts, reason and error changes remain diagnostic evidence.
        context.queued = Some(1);
        m.log_context("dispatch_waiting", None, None, Some(&context))
            .unwrap();
        context.reason = Some(DispatchReason::ReceiverUnavailable);
        m.log_context("dispatch_waiting", None, None, Some(&context))
            .unwrap();
        context.system_error = Some(-1009);
        m.log_context("dispatch_waiting", None, None, Some(&context))
            .unwrap();
        // A return to an earlier state is recorded, rather than globally deduped.
        context.system_error = None;
        m.log_context("dispatch_waiting", None, None, Some(&context))
            .unwrap();
        m.log_context("dispatch_waiting", Some(7), None, Some(&context))
            .unwrap();
        m.log_context("dispatch_waiting", Some(7), Some(42), Some(&context))
            .unwrap();
        m.log_context("dispatch_waiting", None, None, None).unwrap();
        m.log_context("dispatch_waiting", None, None, None).unwrap();
        let exported = m.events().unwrap();
        assert_eq!(exported.as_array().unwrap().len(), 9);
        let delta = m.event_update(Some(cursor)).unwrap();
        assert_eq!(delta["entries"].as_array().unwrap().len(), 8);
        assert_eq!(delta["entries"][1]["bytes"], 42);
        assert_eq!(delta["entries"][4]["context"]["system_error"], -1009);
        assert_eq!(delta["reset"], false);
        // Ordinary events still represent occurrences and retain identical repeats.
        m.log("receiver_started", None, None).unwrap();
        m.log("receiver_started", None, None).unwrap();
        assert_eq!(m.events().unwrap().as_array().unwrap().len(), 11);
    }

    #[test]
    fn diagnostics_migrate_old_logs_and_reject_private_text() {
        let root = Temp::new();
        fs::create_dir_all(&root.0).unwrap();
        let conn = Connection::open(root.0.join("maintenance.sqlite3")).unwrap();
        conn.execute_batch("CREATE TABLE events(id INTEGER PRIMARY KEY, ts INTEGER NOT NULL, code TEXT NOT NULL, job_id INTEGER, amount INTEGER);").unwrap();
        conn.execute(
            "INSERT INTO events(ts,code,job_id,amount) VALUES(?1,'transfer_received',14,42)",
            [now()],
        )
        .unwrap();
        drop(conn);
        let maintenance = Maintenance::open(&root.0).unwrap();
        let context: EventContext = serde_json::from_value(json!({
            "queued":12,"running":1,"waiting":3,"failed":0,"paused":false,
            "access_blocked":true,"reason":"access_expired",
            "active_requests":1,"execution":"background","phase":"upload",
            "bytes_sent":4096,"bytes_expected":8192,"next_retry_at":now()+60,
            "request_id":123,"task_id":7,"generation":4,"charging":false,
            "low_power":true,"network_wifi":true,"observed_at_ms":1000,
            "metrics_available":true,"send_at_ms":900,"transfer_mode":"cache_limited_chunks"
        }))
        .unwrap();
        maintenance
            .log_context("app_background", Some(15), None, Some(&context))
            .unwrap();
        drop(maintenance);
        // Reopening must be idempotent and preserve pre-migration entries.
        let entries = Maintenance::open(&root.0).unwrap().events().unwrap();
        assert_eq!(entries.as_array().unwrap().len(), 2);
        assert_eq!(entries[0]["context"]["queued"], 12);
        assert_eq!(entries[0]["context"]["access_blocked"], true);
        assert_eq!(entries[0]["context"]["reason"], "access_expired");
        assert_eq!(entries[0]["context"]["bytes_expected"], 8192);
        assert_eq!(entries[0]["context"]["request_id"], 123);
        assert_eq!(entries[0]["context"]["charging"], false);
        assert_eq!(
            entries[0]["context"]["transfer_mode"],
            "cache_limited_chunks"
        );
        assert_eq!(entries[1]["job_id"], 14);
        assert!(entries[1]["context"].is_null());
        let failure = EventContext {
            publication_error: Some(PublicationError::from_code(Some("unsupported"))),
            ..Default::default()
        };
        let maintenance = Maintenance::open(&root.0).unwrap();
        maintenance
            .log_context("publication_failed", None, None, Some(&failure))
            .unwrap();
        assert_eq!(
            maintenance.events().unwrap()[0]["context"]["publication_error"],
            "unsupported"
        );
        for invalid in [
            json!({"token":"private"}),
            json!({"phase":"private-filename.jpg"}),
            json!({"queued":-1}),
            json!({"reason":"https://private.example"}),
            json!({"publication_error":"private-filename.jpg"}),
            json!({"error_domain":"/private/photo.jpg"}),
            json!({"error_domain":"https://private.example"}),
            json!({"error_domain":"x".repeat(129)}),
            json!({"photos_error":"private-filename.jpg"}),
            json!({"error_code":"private"}),
        ] {
            assert!(serde_json::from_value::<EventContext>(invalid).is_err());
        }
    }
    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            let p = std::env::temp_dir().join(format!(
                "backupduck-maintenance-{}-{}",
                std::process::id(),
                SEQ.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn job(host: &SenderHost, path: &Path, source: &str) -> Job {
        let bytes = fs::read(path).unwrap();
        let hash = digest(&bytes);
        let asset = Asset {
            version: PROTOCOL_VERSION,
            source_id: source.into(),
            revision: "1".into(),
            kind: AssetKind::Photo,
            metadata: BTreeMap::new(),
            resources: vec![Resource {
                role: ResourceRole::Photo,
                filename: "sample.jpg".into(),
                media_type: "image/jpeg".into(),
                size: bytes.len() as u64,
                sha256: hash.clone(),
            }],
        };
        host.enqueue(
            "receiver",
            asset,
            BTreeMap::from([(hash, path.to_str().unwrap().into())]),
        )
        .unwrap()
    }
    fn complete(host: &SenderHost, job: &Job) -> Job {
        let mut s = host.sender.lock().unwrap();
        let running = s.claim("receiver", now()).unwrap().unwrap();
        assert_eq!(running.id, job.id);
        s.acknowledge(
            &running.attempt(),
            &AssetStatus {
                asset_id: job.asset.id().unwrap(),
                receipt: ReceiptState::Received,
                processing: ProcessingState::NotRequested,
                processing_error: None,
                resources: job
                    .asset
                    .resources
                    .iter()
                    .map(|r| ResourceStatus {
                        sha256: r.sha256.clone(),
                        offset: r.size,
                        complete: true,
                    })
                    .collect(),
            },
        )
        .unwrap();
        s.job(job.id).unwrap()
    }
    #[test]
    fn retired_cache_requires_matching_receipt_and_retains_auditable_jobs() {
        let t = Temp::new();
        let host = SenderHost::open(&t.0.join("queue")).unwrap();
        let folder = t.0.join("exports/old");
        fs::create_dir_all(&folder).unwrap();
        let path = folder.join("photo.jpg");
        fs::write(&path, b"original").unwrap();
        let current = job(&host, &path, "same");
        let old = host
            .enqueue("previous", current.asset.clone(), current.sources.clone())
            .unwrap();
        assert_eq!(
            host.retire_delivered_cache("previous", "receiver").unwrap()["archived_jobs"],
            0
        );
        assert!(path.exists());
        let current = complete(&host, &current);
        // A third destination sharing the file must keep its original.
        let other = host
            .enqueue("other", current.asset.clone(), current.sources.clone())
            .unwrap();
        let result = host.retire_delivered_cache("previous", "receiver").unwrap();
        assert_eq!(result["archived_jobs"], 1);
        assert_eq!(result["reclaimed_bytes"], 0);
        assert!(path.exists());
        assert!(host.sender.lock().unwrap().job(old.id).is_err());
        assert_eq!(
            host.sender.lock().unwrap().job(current.id).unwrap().state,
            JobState::Received
        );
        assert_eq!(
            host.sender.lock().unwrap().job(other.id).unwrap().state,
            JobState::Queued
        );
        // Archive the other duplicate too, leaving only the valid receipt.
        assert_eq!(
            host.retire_delivered_cache("other", "receiver").unwrap()["reclaimed_bytes"],
            8
        );
        assert!(!path.exists());
        assert_eq!(
            host.retire_delivered_cache("previous", "receiver").unwrap()["archived_jobs"],
            1
        );
        assert_eq!(
            host.retire_delivered_cache("previous", "receiver").unwrap()["reclaimed_bytes"],
            0
        );
        assert!(host.retire_delivered_cache("receiver", "receiver").is_err());
    }
    #[test]
    fn reclaim_requires_receipt_and_preserves_shared_sources_and_receipts() {
        let t = Temp::new();
        let host = SenderHost::open(&t.0.join("queue")).unwrap();
        let folder = t.0.join("exports/owned");
        fs::create_dir_all(&folder).unwrap();
        let path = folder.join("photo.jpg");
        fs::write(&path, b"original").unwrap();
        let first = job(&host, &path, "one");
        let second = job(&host, &path, "two");
        assert_eq!(host.reclaim_job(&first).unwrap(), 0);
        let first = complete(&host, &first);
        assert_eq!(host.reclaim_job(&first).unwrap(), 0);
        assert!(path.exists());
        let second = complete(&host, &second);
        assert_eq!(host.reclaim_job(&second).unwrap(), 8);
        assert!(!path.exists());
        assert_eq!(
            host.sender.lock().unwrap().job(first.id).unwrap().state,
            JobState::Received
        );
        assert_eq!(host.reclaim_received().unwrap(), 0);
    }
    #[test]
    fn relocated_exports_recover_verified_failures_without_resuming_pause() {
        let t = Temp::new();
        let suffix = "Library/Application Support/BackupDuck";
        let old = t.0.join("old").join(suffix);
        let host = SenderHost::open(&old.join("queue")).unwrap();
        let folder = old.join("exports/owned");
        fs::create_dir_all(&folder).unwrap();
        let path = folder.join("photo.jpg");
        fs::write(&path, b"original").unwrap();
        let failed = job(&host, &path, "failed");
        let paused = job(&host, &path, "paused");
        {
            let mut sender = host.sender.lock().unwrap();
            let active = sender.claim("receiver", now()).unwrap().unwrap();
            assert_eq!(active.id, failed.id);
            sender
                .fail(&active.attempt(), Failure::SourceUnavailable, now())
                .unwrap();
            sender.pause_job(paused.id).unwrap();
            sender.set_paused(true).unwrap();
        }
        drop(host);
        fs::rename(t.0.join("old"), t.0.join("new")).unwrap();
        let new = t.0.join("new").join(suffix);
        let host = SenderHost::open(&new.join("queue")).unwrap();
        let sender = host.sender.lock().unwrap();
        let repaired = sender.job(failed.id).unwrap();
        assert_eq!(repaired.asset, failed.asset);
        assert_eq!(repaired.state, JobState::Queued);
        assert_eq!(repaired.error_code, None);
        assert_eq!(sender.job(paused.id).unwrap().state, JobState::Paused);
        assert!(sender.paused().unwrap());
        assert_eq!(
            Path::new(repaired.sources.values().next().unwrap()),
            new.join("exports/owned/photo.jpg")
        );
        drop(sender);
        drop(host);
        let reopened = SenderHost::open(&new.join("queue")).unwrap();
        assert_eq!(
            reopened
                .sender
                .lock()
                .unwrap()
                .job(failed.id)
                .unwrap()
                .sources,
            repaired.sources
        );
    }

    #[test]
    fn relocated_exports_reject_changed_and_linked_replacements() {
        let t = Temp::new();
        let suffix = "Library/Application Support/BackupDuck";
        let old = t.0.join("old").join(suffix);
        let host = SenderHost::open(&old.join("queue")).unwrap();
        let folder = old.join("exports/owned");
        fs::create_dir_all(&folder).unwrap();
        let path = folder.join("photo.jpg");
        fs::write(&path, b"original").unwrap();
        let original = job(&host, &path, "corrupt");
        drop(host);
        fs::rename(t.0.join("old"), t.0.join("new")).unwrap();
        let new = t.0.join("new").join(suffix);
        let replacement = new.join("exports/owned/photo.jpg");
        fs::write(&replacement, b"changed!").unwrap();
        let host = SenderHost::open(&new.join("queue")).unwrap();
        assert_eq!(
            host.sender
                .lock()
                .unwrap()
                .job(original.id)
                .unwrap()
                .sources,
            original.sources
        );
        drop(host);
        fs::remove_file(&replacement).unwrap();
        let external = t.0.join("external.jpg");
        fs::write(&external, b"original").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&external, &replacement).unwrap();
        let host = SenderHost::open(&new.join("queue")).unwrap();
        assert_eq!(
            host.sender
                .lock()
                .unwrap()
                .job(original.id)
                .unwrap()
                .sources,
            original.sources
        );
        assert!(external.exists());
    }

    #[test]
    fn relocated_motion_requires_both_original_components() {
        let t = Temp::new();
        let suffix = "Library/Application Support/BackupDuck";
        let old = t.0.join("old").join(suffix);
        let host = SenderHost::open(&old.join("queue")).unwrap();
        let folder = old.join("exports/owned");
        fs::create_dir_all(&folder).unwrap();
        let photo = folder.join("photo.jpg");
        let video = folder.join("video.mov");
        fs::write(&photo, b"original").unwrap();
        fs::write(&video, b"paired video").unwrap();
        let first = job(&host, &photo, "motion");
        let mut asset = first.asset.clone();
        asset.kind = AssetKind::Motion;
        let hash = digest(b"paired video");
        asset.resources.push(Resource {
            role: ResourceRole::PairedVideo,
            filename: "video.mov".into(),
            media_type: "video/quicktime".into(),
            size: 12,
            sha256: hash.clone(),
        });
        let mut sources = first.sources;
        sources.insert(hash, video.to_str().unwrap().into());
        let motion = host.enqueue("receiver", asset, sources).unwrap();
        drop(host);
        fs::rename(t.0.join("old"), t.0.join("new")).unwrap();
        let new = t.0.join("new").join(suffix);
        let video = new.join("exports/owned/video.mov");
        fs::remove_file(&video).unwrap();
        let host = SenderHost::open(&new.join("queue")).unwrap();
        assert_eq!(
            host.sender.lock().unwrap().job(motion.id).unwrap().sources,
            motion.sources
        );
        drop(host);
        fs::write(&video, b"paired video").unwrap();
        let host = SenderHost::open(&new.join("queue")).unwrap();
        let restored = host.sender.lock().unwrap().job(motion.id).unwrap();
        assert_eq!(restored.asset, motion.asset);
        assert!(restored
            .sources
            .values()
            .all(|p| Path::new(p).starts_with(&new)));
    }
    #[test]
    fn reclaim_never_removes_external_or_linked_sources() {
        let t = Temp::new();
        let host = SenderHost::open(&t.0.join("queue")).unwrap();
        let external = t.0.join("original.jpg");
        fs::write(&external, b"original").unwrap();
        let j = job(&host, &external, "external");
        let j = complete(&host, &j);
        assert_eq!(host.reclaim_job(&j).unwrap(), 0);
        assert!(external.exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            fs::create_dir_all(t.0.join("exports/owned")).unwrap();
            let linked = t.0.join("exports/owned/link.jpg");
            symlink(&external, &linked).unwrap();
            let j = job(&host, &linked, "link");
            let j = complete(&host, &j);
            assert_eq!(host.reclaim_job(&j).unwrap(), 0);
            assert!(linked.exists());
            let outside = t.0.join("outside");
            fs::create_dir_all(outside.join("child")).unwrap();
            let file = outside.join("child/file.jpg");
            fs::write(&file, b"data").unwrap();
            fs::remove_dir_all(t.0.join("exports")).unwrap();
            symlink(&outside, t.0.join("exports")).unwrap();
            let j = job(&host, &t.0.join("exports/child/file.jpg"), "root_link");
            let j = complete(&host, &j);
            assert_eq!(host.reclaim_job(&j).unwrap(), 0);
            assert!(file.exists());
        }
    }
    #[test]
    fn pending_sources_survive_restart_and_retry_without_crossing_receivers() {
        let t = Temp::new();
        {
            let m = Maintenance::open(&t.0).unwrap();
            m.schedule_sources("a", &["one".into(), "two".into(), "one".into()])
                .unwrap();
            m.schedule_sources("b", &["one".into()]).unwrap();
            m.source_result("a", "one", false).unwrap();
            m.source_result("a", "two", true).unwrap();
        }
        let mut m = Maintenance::open(&t.0).unwrap();
        assert_eq!(
            m.pending("a").unwrap(),
            json!({"count":1,"sources":[],"unordered":["one"],"preparations":[]})
        );
        assert_eq!(m.pending("b").unwrap()["sources"], json!(["one"]));
        let inputs = vec![("one".into(), "1".into()), ("two".into(), "1".into())];
        assert_eq!(
            m.pending_states("a", &inputs)
                .unwrap()
                .get("one")
                .map(String::as_str),
            Some("preparing")
        );
        assert!(!m.pending_states("a", &inputs).unwrap().contains_key("two"));
        assert!(m.pending_states("other", &inputs).unwrap().is_empty());
        m.save(m.settings.clone()).unwrap();
        assert_eq!(m.pending("a").unwrap()["sources"], json!(["one"]));
    }
    #[test]
    fn source_browser_paginates_delayed_work_and_history_by_receiver() {
        let t = Temp::new();
        let m = Maintenance::open(&t.0).unwrap();
        let sources = (0..205).map(|n| format!("asset-{n}")).collect::<Vec<_>>();
        m.schedule_sources("a", &sources).unwrap();
        m.schedule_sources("b", &["private-b".into()]).unwrap();
        m.source_result("a", "asset-0", false).unwrap();
        let page = m.source_page("a", false, 0).unwrap();
        assert_eq!(page["total"], 205);
        assert_eq!(page["items"].as_array().unwrap().len(), 100);
        assert!(page["items"][0]["retry_at"].as_i64().unwrap() > now());
        let cursor = page["items"][99]["cursor"].as_i64().unwrap();
        m.source_result("a", "asset-0", true).unwrap();
        let second = m.source_page("a", false, cursor).unwrap();
        assert_eq!(second["items"][0]["source"], "asset-100");
        let end = m
            .source_page("a", false, second["items"][99]["cursor"].as_i64().unwrap())
            .unwrap();
        assert_eq!(end["items"].as_array().unwrap().len(), 5);
        assert_eq!(m.source_page("b", false, 0).unwrap()["total"], 1);
        let run = m.history_control("a", HistoryAction::Start).unwrap().run;
        m.history_batch(
            "a",
            run,
            &[
                ("received-photo".into(), "42".into()),
                ("new-photo".into(), "43".into()),
            ],
            &BTreeMap::from([("received-photo".into(), "received".into())]),
            true,
        )
        .unwrap();
        let history = m.source_page("a", true, 0).unwrap();
        assert_eq!(history["total"], 2);
        assert_eq!(history["items"][0]["revision"], "42");
        assert!(history["items"][0]["retry_at"].is_null());
        assert_eq!(history["items"][1]["retry_at"], 0);
        assert_eq!(m.source_page("b", true, 0).unwrap()["total"], 0);
        let next = m.history_control("a", HistoryAction::Start).unwrap().run;
        assert_ne!(run, next);
        assert_eq!(m.source_page("a", true, 0).unwrap()["total"], 0);
    }
    #[test]
    fn source_browser_direction_covers_all_pages_and_survives_deleted_cursor() {
        let t = Temp::new();
        let m = Maintenance::open(&t.0).unwrap();
        let sources = (0..205).map(|n| format!("asset-{n}")).collect::<Vec<_>>();
        m.schedule_sources("a", &sources).unwrap();
        m.schedule_sources("b", &["private-b".into()]).unwrap();
        let run = m.history_control("a", HistoryAction::Start).unwrap().run;
        let members = sources
            .iter()
            .map(|s| (s.clone(), "42".into()))
            .collect::<Vec<_>>();
        for (i, chunk) in members.chunks(200).enumerate() {
            m.history_batch("a", run, chunk, &BTreeMap::new(), i == 1)
                .unwrap();
        }
        for history in [false, true] {
            let mut orders = Vec::new();
            for descending in [false, true] {
                let mut cursor = 0;
                let mut names = Vec::new();
                loop {
                    let page = m
                        .source_page_ordered("a", history, cursor, descending)
                        .unwrap();
                    assert_eq!(page["total"], 205);
                    let items = page["items"].as_array().unwrap();
                    if items.is_empty() {
                        break;
                    }
                    cursor = items.last().unwrap()["cursor"].as_i64().unwrap();
                    names.extend(
                        items
                            .iter()
                            .map(|item| item["source"].as_str().unwrap().to_owned()),
                    );
                }
                assert_eq!(names.len(), 205);
                orders.push(names);
            }
            assert_eq!(orders[0], sources);
            assert_eq!(orders[1], sources.iter().rev().cloned().collect::<Vec<_>>());
        }
        let first = m.source_page_ordered("a", false, 0, true).unwrap();
        let cursor = first["items"][99]["cursor"].as_i64().unwrap();
        let source = first["items"][99]["source"].as_str().unwrap();
        m.source_result("a", source, true).unwrap();
        let second = m.source_page_ordered("a", false, cursor, true).unwrap();
        assert_eq!(second["items"][0]["source"], "asset-104");
        assert_eq!(second["total"], 204);
    }
    #[test]
    fn source_capture_sort_hydrates_history_and_keeps_unknown_dates_last() {
        let t = Temp::new();
        let m = Maintenance::open(&t.0).unwrap();
        let sources = (0..205).map(|n| format!("s-{n}")).collect::<Vec<_>>();
        m.schedule_sources("r", &sources).unwrap();
        let run = m.history_control("r", HistoryAction::Start).unwrap().run;
        for (i, chunk) in sources.chunks(200).enumerate() {
            let members = chunk
                .iter()
                .map(|s| (s.clone(), "9999999".into()))
                .collect::<Vec<_>>();
            m.history_batch("r", run, &members, &BTreeMap::new(), i == 1)
                .unwrap();
        }
        assert_eq!(m.missing_browse_dates("r", true).unwrap().len(), 200);
        let dates = sources
            .iter()
            .enumerate()
            .map(|(n, s)| {
                (
                    s.clone(),
                    if n == 0 { 0 } else { (n as i64 / 3 + 1) * 1000 },
                )
            })
            .collect::<Vec<_>>();
        for chunk in dates.chunks(200) {
            m.source_dates("r", chunk).unwrap();
        }
        assert!(m.missing_browse_dates("r", true).unwrap().is_empty());
        for history in [false, true] {
            for descending in [false, true] {
                let mut cursor = 0;
                let mut value = None;
                let mut all = Vec::new();
                loop {
                    let page = m
                        .source_page_sorted("r", history, cursor, value, "capture", descending)
                        .unwrap();
                    let items = page["items"].as_array().unwrap();
                    if items.is_empty() {
                        break;
                    }
                    let last = items.last().unwrap();
                    cursor = last["cursor"].as_i64().unwrap();
                    value = last["sort_value"].as_i64();
                    all.extend(items.iter().cloned());
                }
                assert_eq!(all.len(), 205);
                assert_eq!(all.last().unwrap()["source"], "s-0");
                let dates = all[..204]
                    .iter()
                    .map(|v| v["created_at_ms"].as_i64().unwrap())
                    .collect::<Vec<_>>();
                assert!(dates.windows(2).all(|v| if descending {
                    v[0] >= v[1]
                } else {
                    v[0] <= v[1]
                }));
            }
        }
    }
    #[test]
    fn journal_is_bounded_private_and_settings_persist() {
        let t = Temp::new();
        {
            let mut m = Maintenance::open(&t.0).unwrap();
            let mut settings = m.settings.clone();
            settings.log_days = 1;
            settings.log_limit = 100;
            m.save(settings).unwrap();
            for _ in 0..110 {
                m.log("transfer_received", Some(7), Some(42)).unwrap();
            }
            assert!(m.log("/private/photo.jpg", None, None).is_err());
            assert_eq!(m.events().unwrap().as_array().unwrap().len(), 100);
            m.conn.execute("UPDATE events SET ts=0", []).unwrap();
            assert_eq!(m.events().unwrap(), json!([]));
        }
        let m = Maintenance::open(&t.0).unwrap();
        assert_eq!(m.settings.log_limit, 100);
        assert_eq!(m.settings.log_days, 1);
    }
}
