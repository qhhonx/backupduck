//! Durable local receiver storage. One writer owns the root; resources are
//! content-addressed, and an asset is received only after every resource verifies.
pub mod catalog;
pub mod devices;
pub mod progress;
pub mod retention;
pub mod usage;

use backupduck_core::*;
use fs2::FileExt;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

fn now_ms() -> Result<i64> {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| Error::Storage("system clock before epoch".into()))?
        .as_millis();
    i64::try_from(millis).map_err(|_| Error::Storage("system clock overflow".into()))
}

fn db(error: rusqlite::Error) -> Error {
    Error::Storage(error.to_string())
}
#[derive(serde::Serialize)]
pub struct Publication {
    pub id: String,
    pub asset: Asset,
    pub resources: std::collections::BTreeMap<String, PathBuf>,
    pub processing: ProcessingState,
}
// Failed manifests roll back, so the database cannot report their space needs.
// The sender renews this hint with its minute probes. It never reserves bytes.
struct AdmissionWait {
    asset_id: String,
    pending: u64,
    rejected_at: Instant,
}

impl AdmissionWait {
    fn blocked_bytes(&self, free: u64, reserve: u64, now: Instant) -> u64 {
        if now.saturating_duration_since(self.rejected_at) < Duration::from_secs(180)
            && free < reserve.saturating_add(self.pending)
        {
            self.pending
        } else {
            0
        }
    }
}

// Only the gallery host makes a second physical copy of a received video.
// Its serial publisher needs one working set, never the sum of all videos.
const GALLERY_OVERHEAD: u64 = 32 << 20;
const LARGE_VIDEO: u64 = 1 << 30;

#[derive(serde::Serialize)]
struct GalleryPriority {
    id: String,
    bytes: u64,
}

pub struct Receiver {
    gallery_enabled: bool,
    root: PathBuf,
    conn: Connection,
    capacity: u64,
    min_free: u64,
    admission_held: bool,
    admission_wait: Option<AdmissionWait>,
    progress: std::sync::Arc<progress::ProgressFeed>,
    _lock: File,
}
impl Receiver {
    pub fn observe_sender(
        &self,
        id: &str,
        ip: Option<std::net::IpAddr>,
        kind: Option<&str>,
    ) -> Result<()> {
        devices::DeviceDirectory::open(&self.root, "en")?.observe(id, ip, kind)
    }
    pub fn check_sender(&self, id: &str) -> Result<()> {
        if !devices::DeviceDirectory::open(&self.root, "en")?.enabled(id)? {
            return Err(Error::Conflict("sender reception paused".into()));
        }
        Ok(())
    }
    pub fn attribute_sender(&self, asset: &str, sender: &str) -> Result<()> {
        self.check_sender(sender)?;
        self.conn
            .execute(
                "INSERT OR IGNORE INTO asset_senders(asset_id,sender_id) VALUES(?1,?2)",
                params![asset, sender],
            )
            .map_err(db)?;
        Ok(())
    }
    pub fn exchange_device_profile(&self, peer: &DeviceProfile) -> Result<DeviceProfile> {
        peer.validate()?;
        let devices = devices::DeviceDirectory::open(&self.root, "en")?;
        devices.remember(&peer.id, peer)?;
        devices.profile()
    }
    pub fn open(root: impl AsRef<Path>, capacity: u64) -> Result<Self> {
        if capacity == 0 || capacity > i64::MAX as u64 {
            return Err(Error::Invalid("capacity".into()));
        }
        let root = root.as_ref().to_path_buf();
        fs::create_dir_all(root.join("blobs"))?;
        fs::create_dir_all(root.join("partial"))?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(root.join("receiver.lock"))?;
        lock.try_lock_exclusive()
            .map_err(|_| Error::Conflict("receiver already open".into()))?;
        let conn = Connection::open(root.join("receiver.sqlite3")).map_err(db)?;
        conn.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;
            CREATE TABLE IF NOT EXISTS assets(id TEXT PRIMARY KEY, manifest TEXT NOT NULL, received INTEGER NOT NULL DEFAULT 0, processing TEXT NOT NULL DEFAULT 'not_requested');
            CREATE TABLE IF NOT EXISTS blobs(hash TEXT PRIMARY KEY, size INTEGER NOT NULL, ready INTEGER NOT NULL DEFAULT 0);
            CREATE TABLE IF NOT EXISTS gallery_copies(asset_id TEXT PRIMARY KEY, copy TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS relay_exclusions(asset_id TEXT PRIMARY KEY);
            CREATE TABLE IF NOT EXISTS asset_senders(asset_id TEXT NOT NULL,sender_id TEXT NOT NULL,PRIMARY KEY(asset_id,sender_id));
            CREATE TABLE IF NOT EXISTS gallery_expected(asset_id TEXT PRIMARY KEY, copy TEXT NOT NULL);").map_err(db)?;
        let columns: Vec<String> = conn
            .prepare("PRAGMA table_info(assets)")
            .map_err(db)?
            .query_map([], |r| r.get(1))
            .map_err(db)?
            .collect::<std::result::Result<_, _>>()
            .map_err(db)?;
        if !columns.iter().any(|c| c == "originals_released") {
            conn.execute(
                "ALTER TABLE assets ADD COLUMN originals_released INTEGER NOT NULL DEFAULT 0",
                [],
            )
            .map_err(db)?;
        }
        if !columns.iter().any(|c| c == "release_reason") {
            conn.execute("ALTER TABLE assets ADD COLUMN release_reason TEXT", [])
                .map_err(db)?;
        }
        if !columns.iter().any(|c| c == "processing_error") {
            conn.execute("ALTER TABLE assets ADD COLUMN processing_error TEXT", [])
                .map_err(db)?;
        }
        if !columns.iter().any(|c| c == "received_at_ms") {
            conn.execute("ALTER TABLE assets ADD COLUMN received_at_ms INTEGER", [])
                .map_err(db)?;
        }
        if !columns.iter().any(|c| c == "published_at_ms") {
            conn.execute("ALTER TABLE assets ADD COLUMN published_at_ms INTEGER", [])
                .map_err(db)?;
        }
        if !columns.iter().any(|c| c == "state_changed_at_ms") {
            conn.execute(
                "ALTER TABLE assets ADD COLUMN state_changed_at_ms INTEGER",
                [],
            )
            .map_err(db)?;
            conn.execute("UPDATE assets SET state_changed_at_ms=NULLIF(MAX(COALESCE(received_at_ms,0),COALESCE(published_at_ms,0)),0)", []).map_err(db)?;
        }
        // A receipt, processing outcome/retry or release is a recorded state change.
        // Byte progress does not move a photo through the timeline.
        conn.execute_batch("CREATE TABLE IF NOT EXISTS receiver_history_revision(singleton INTEGER PRIMARY KEY CHECK(singleton=1), revision INTEGER NOT NULL);
            INSERT OR IGNORE INTO receiver_history_revision VALUES(1,0);
            CREATE TRIGGER IF NOT EXISTS history_asset_insert AFTER INSERT ON assets BEGIN
              UPDATE assets SET state_changed_at_ms=CAST(unixepoch('subsec')*1000 AS INTEGER) WHERE id=NEW.id;
              UPDATE receiver_history_revision SET revision=revision+1;
            END;
            CREATE TRIGGER IF NOT EXISTS history_asset_change AFTER UPDATE OF received,processing,processing_error,originals_released,release_reason,manifest ON assets
            WHEN OLD.received IS NOT NEW.received OR OLD.processing IS NOT NEW.processing OR OLD.processing_error IS NOT NEW.processing_error OR OLD.originals_released IS NOT NEW.originals_released OR OLD.release_reason IS NOT NEW.release_reason OR OLD.manifest IS NOT NEW.manifest BEGIN
              UPDATE assets SET state_changed_at_ms=MAX(CAST(unixepoch('subsec')*1000 AS INTEGER),COALESCE(OLD.state_changed_at_ms,0)) WHERE id=NEW.id;
              UPDATE receiver_history_revision SET revision=revision+1;
            END;
            CREATE TRIGGER IF NOT EXISTS history_asset_delete AFTER DELETE ON assets BEGIN UPDATE receiver_history_revision SET revision=revision+1; END;
            CREATE TRIGGER IF NOT EXISTS history_sender_insert AFTER INSERT ON asset_senders BEGIN UPDATE receiver_history_revision SET revision=revision+1; END;
            CREATE TRIGGER IF NOT EXISTS history_sender_delete AFTER DELETE ON asset_senders BEGIN UPDATE receiver_history_revision SET revision=revision+1; END;") .map_err(db)?;
        let mut receiver = Self {
            gallery_enabled: false,
            root,
            conn,
            capacity,
            min_free: 0,
            admission_held: false,
            admission_wait: None,
            progress: std::sync::Arc::default(),
            _lock: lock,
        };
        receiver.reclaim_unreferenced()?;
        Ok(receiver)
    }
    pub fn hold_transfers(&mut self, held: bool) {
        self.admission_held = held;
    }
    pub fn progress_feed(&self) -> std::sync::Arc<progress::ProgressFeed> {
        self.progress.clone()
    }
    fn publish_progress(&self, asset: &Asset, status: AssetStatus) -> AssetStatus {
        self.progress
            .publish(&status, asset.resources.iter().map(|r| r.size).sum());
        status
    }
    fn check_admission(&self) -> Result<()> {
        if self.admission_held {
            return Err(Error::Conflict("receiver maintenance".into()));
        }
        Ok(())
    }
    pub fn configure_storage(&mut self, capacity: u64, min_free: u64) -> Result<()> {
        if capacity == 0 || capacity > i64::MAX as u64 || min_free > i64::MAX as u64 {
            return Err(Error::Invalid("storage limits".into()));
        }
        if self.capacity != capacity || self.min_free != min_free {
            self.admission_wait = None;
        }
        self.capacity = capacity;
        self.min_free = min_free;
        Ok(())
    }
    fn ensure_free(&self, additional: u64) -> Result<()> {
        if self.min_free > 0
            && fs2::available_space(&self.root)? < self.min_free.saturating_add(additional)
        {
            return Err(Error::LowSpace);
        }
        Ok(())
    }
    pub fn enable_gallery(&mut self) -> Result<()> {
        // Keep the index tied to receipt, retry and publication transactions.
        // It also covers videos received before a restart or an upgrade.
        self.conn
            .execute_batch(
                "CREATE INDEX IF NOT EXISTS gallery_waiting_video ON assets(
               json_extract(manifest,'$.resources[0].size') DESC, id)
             WHERE received=1 AND originals_released=0
               AND processing IN ('not_requested','pending')
               AND json_extract(manifest,'$.kind')='video';",
            )
            .map_err(db)?;
        self.gallery_enabled = true;
        Ok(())
    }

    fn gallery_priority(&self) -> Result<Option<GalleryPriority>> {
        if !self.gallery_enabled {
            return Ok(None);
        }
        // Do not block the queue for a video whose original and copy together
        // cannot fit even on an otherwise empty device.
        let largest = self
            .capacity
            .saturating_sub(self.min_free)
            .saturating_sub(GALLERY_OVERHEAD)
            / 2;
        self.conn
            .query_row(
                "SELECT id, json_extract(manifest,'$.resources[0].size') FROM assets
             WHERE received=1 AND originals_released=0
               AND processing IN ('not_requested','pending')
               AND json_extract(manifest,'$.kind')='video'
               AND json_extract(manifest,'$.resources[0].size') BETWEEN ?1 AND ?2
             ORDER BY json_extract(manifest,'$.resources[0].size') DESC, id LIMIT 1",
                params![LARGE_VIDEO as i64, largest as i64],
                |row| {
                    Ok(GalleryPriority {
                        id: row.get(0)?,
                        bytes: row.get::<_, i64>(1)? as u64 + GALLERY_OVERHEAD,
                    })
                },
            )
            .optional()
            .map_err(db)
    }

    /// Only the serial publisher can bypass pagination. History and metadata
    /// lookups must still see the exact page they requested.
    pub fn publication_batch(&self, after: &str, limit: u32) -> Result<Vec<Publication>> {
        if let Some(priority) = self.gallery_priority()? {
            return self.publication_items(vec![priority.id]);
        }
        self.publications(after, limit)
    }

    /// Local host-only publication view, never exposed by the network router.
    pub fn publications(&self, after: &str, limit: u32) -> Result<Vec<Publication>> {
        let mut stmt = self.conn.prepare("SELECT id FROM assets WHERE received=1 AND originals_released=0 AND processing!='complete' AND id>?1 ORDER BY id LIMIT ?2").map_err(db)?;
        let page = stmt
            .query_map(params![after, limit.clamp(1, 100)], |r| {
                r.get::<_, String>(0)
            })
            .map_err(db)?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(db)?;
        self.publication_items(page)
    }

    fn publication_items(&self, ids: Vec<String>) -> Result<Vec<Publication>> {
        ids.into_iter()
            .map(|id| {
                let asset = self.asset(&id)?;
                let processing = self.status(&id)?.processing;
                let resources = asset
                    .resources
                    .iter()
                    .map(|r| (r.sha256.clone(), self.paths(&r.sha256).1))
                    .collect();
                Ok(Publication {
                    id,
                    asset,
                    resources,
                    processing,
                })
            })
            .collect()
    }
    pub fn originals_released(&self, id: &str) -> Result<bool> {
        self.conn
            .query_row(
                "SELECT originals_released FROM assets WHERE id=?1",
                [id],
                |r| r.get(0),
            )
            .map_err(db)
    }
    /// Stable, bounded original archive batch. Only fully published assets qualify.
    pub fn archive_batch(&self) -> Result<Vec<Publication>> {
        let mut query=self.conn.prepare("SELECT id FROM assets WHERE received=1 AND processing='complete' AND originals_released=0 ORDER BY id LIMIT 100").map_err(db)?;
        let ids = query
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(db)?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(db)?;
        ids.into_iter()
            .map(|id| {
                let asset = self.asset(&id)?;
                let resources = asset
                    .resources
                    .iter()
                    .map(|r| (r.sha256.clone(), self.paths(&r.sha256).1))
                    .collect();
                Ok(Publication {
                    id,
                    asset,
                    resources,
                    processing: ProcessingState::Complete,
                })
            })
            .collect()
    }
    /// Platform adapters must freshly re-read the archive and supply its computed
    /// digests. This local-only operation never trusts a gallery publication alone.
    pub fn release_archived(
        &mut self,
        ids: &[String],
        verified: &std::collections::BTreeSet<String>,
    ) -> Result<u64> {
        if ids.is_empty() || ids.len() > 100 {
            return Err(Error::Invalid("archive batch".into()));
        }
        for id in ids {
            let status = self.status(id)?;
            if status.receipt != ReceiptState::Received
                || status.processing != ProcessingState::Complete
                || self
                    .asset(id)?
                    .resources
                    .iter()
                    .any(|r| !verified.contains(&r.sha256))
            {
                return Err(Error::Integrity);
            }
        }
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db)?;
        for id in ids {
            tx.execute("UPDATE assets SET originals_released=1,release_reason='archive' WHERE id=?1 AND originals_released=0", [id])
                .map_err(db)?;
        }
        tx.commit().map_err(db)?;
        // Mark first; a crash only leaks reclaimable cache, never loses receipts.
        self.reclaim_unreferenced()
    }
    pub fn reclaim_unreferenced(&mut self) -> Result<u64> {
        // Build the retained set once while the receiver is locked. Include
        // unfinished transfers: both partial and complete files may be shared.
        let mut query = self
            .conn
            .prepare(
                "SELECT hash, size FROM blobs
                 WHERE hash NOT IN (
                     SELECT json_extract(r.value, '$.sha256')
                     FROM assets, json_each(assets.manifest, '$.resources') AS r
                     WHERE originals_released = 0
                       AND json_extract(r.value, '$.sha256') IS NOT NULL
                 )",
            )
            .map_err(db)?;
        let blobs = query
            .query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as u64))
            })
            .map_err(db)?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(db)?;
        drop(query);
        let mut freed = 0u64;
        for folder in ["blobs", "partial"] {
            if fs::symlink_metadata(self.root.join(folder))?
                .file_type()
                .is_symlink()
            {
                return Err(Error::Integrity);
            }
        }
        for (hash, size) in blobs {
            // Hash-addressed names only, never paths supplied by an archive.
            if !valid_digest(&hash) {
                return Err(Error::Integrity);
            }
            let (partial, complete) = self.paths(&hash);
            for path in [partial, complete] {
                match fs::remove_file(path) {
                    Ok(()) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e.into()),
                }
            }
            self.conn
                .execute("DELETE FROM blobs WHERE hash=?1", [hash])
                .map_err(db)?;
            freed = freed.saturating_add(size);
        }
        Ok(freed)
    }
    /// Bounded, host-only receiver dashboard. Never returns source paths or credentials.
    pub fn overview(&self) -> Result<serde_json::Value> {
        let (total, received, published, failed, waiting): (i64,i64,i64,i64,i64) = self.conn.query_row(
            "SELECT COUNT(*),COALESCE(SUM(received),0),COALESCE(SUM(processing='complete'),0),COALESCE(SUM(processing='failed'),0),COALESCE(SUM(received=1 AND processing IN ('pending','not_requested')),0) FROM assets", [],
            |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))).map_err(db)?;
        let reserved: i64 = self
            .conn
            .query_row("SELECT COALESCE(SUM(size),0) FROM blobs", [], |r| r.get(0))
            .map_err(db)?;
        let mut stmt = self
            .conn
            .prepare("SELECT id FROM assets ORDER BY received ASC,rowid DESC LIMIT 12")
            .map_err(db)?;
        let ids = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(db)?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(db)?;
        let mut items = Vec::new();
        for id in ids {
            let asset = self.asset(&id)?;
            let status = self.status(&id)?;
            let bytes: u64 = asset.resources.iter().map(|r| r.size).sum();
            let confirmed: u64 = status.resources.iter().map(|r| r.offset).sum();
            items.push(serde_json::json!({"id":id,"filename":asset.resources[0].filename,"kind":asset.kind,"total_bytes":bytes,"confirmed_bytes":confirmed,"receipt":status.receipt,"processing":status.processing,"originals_released":self.originals_released(&id)?}));
        }
        let free = fs2::available_space(&self.root)?;
        let blocked = self
            .admission_wait
            .as_ref()
            .filter(|_| !self.admission_held)
            .map_or(0, |wait| {
                wait.blocked_bytes(free, self.min_free, Instant::now())
            });
        Ok(
            serde_json::json!({"gallery_priority":self.gallery_priority()?,"total":total,"received":received,"published":published,"failed":failed,"waiting":waiting,"reserved_bytes":reserved,"capacity_bytes":self.capacity,"free_bytes":free,"blocked_transfer_bytes":blocked,"min_free_bytes":self.min_free,"recent":items}),
        )
    }
    pub fn register(&mut self, asset: Asset) -> Result<AssetStatus> {
        let id = asset.id()?;
        if let Ok(status) = self.status(&id) {
            if status.receipt == backupduck_core::ReceiptState::Received {
                return Ok(self.publish_progress(&asset, status));
            }
        }
        self.check_admission()?;
        let free = if self.min_free > 0 {
            Some(fs2::available_space(&self.root)?)
        } else {
            None
        };
        self.admit(asset, id, free)
    }

    fn admit(&mut self, asset: Asset, id: String, free: Option<u64>) -> Result<AssetStatus> {
        let priority = self.gallery_priority()?;
        let mut new_bytes = false;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(db)?;
        let mut reserved: i64 = tx
            .query_row("SELECT COALESCE(SUM(size), 0) FROM blobs", [], |r| r.get(0))
            .map_err(db)?;
        for r in &asset.resources {
            let size: Option<i64> = tx
                .query_row("SELECT size FROM blobs WHERE hash=?1", [&r.sha256], |row| {
                    row.get(0)
                })
                .optional()
                .map_err(db)?;
            if let Some(size) = size {
                if size != r.size as i64 {
                    return Err(Error::Conflict("digest has a different size".into()));
                }
            } else {
                new_bytes = true;
                reserved = reserved.checked_add(r.size as i64).ok_or(Error::Capacity)?;
                if reserved > self.capacity as i64 {
                    return Err(Error::Capacity);
                }
                tx.execute(
                    "INSERT INTO blobs(hash,size) VALUES(?1,?2)",
                    params![r.sha256, r.size as i64],
                )
                .map_err(db)?;
            }
        }
        if let Some(free) = free {
            let pending: i64 = tx
                .query_row(
                    "SELECT COALESCE(SUM(size),0) FROM blobs WHERE ready=0",
                    [],
                    |r| r.get(0),
                )
                .map_err(db)?;
            let required = self.min_free.saturating_add(pending as u64);
            if free < required {
                self.admission_wait = Some(AdmissionWait {
                    asset_id: id,
                    pending: pending as u64,
                    rejected_at: Instant::now(),
                });
                return Err(Error::LowSpace);
            }
            // A reservation-only refusal is not a new cleanup request. The
            // publisher reports its own shortfall, even between sender probes.
            if new_bytes && priority.is_some_and(|p| free < required.saturating_add(p.bytes)) {
                return Err(Error::LowSpace);
            }
        }
        tx.execute(
            "INSERT OR IGNORE INTO assets(id,manifest) VALUES(?1,?2)",
            params![id, serde_json::to_string(&asset)?],
        )
        .map_err(db)?;
        tx.commit().map_err(db)?;
        if self
            .admission_wait
            .as_ref()
            .is_some_and(|wait| wait.asset_id == id)
        {
            self.admission_wait = None;
        }
        Ok(self.publish_progress(&asset, self.status(&id)?))
    }
    pub fn asset(&self, id: &str) -> Result<Asset> {
        if !valid_digest(id) {
            return Err(Error::Invalid("asset id".into()));
        }
        let value: Option<String> = self
            .conn
            .query_row("SELECT manifest FROM assets WHERE id=?1", [id], |row| {
                row.get(0)
            })
            .optional()
            .map_err(db)?;
        Ok(serde_json::from_str(&value.ok_or(Error::NotFound)?)?)
    }
    fn paths(&self, hash: &str) -> (PathBuf, PathBuf) {
        (
            self.root.join("partial").join(hash),
            self.root.join("blobs").join(hash),
        )
    }
    fn resource_status(&self, r: &Resource) -> Result<ResourceStatus> {
        let ready: bool = self
            .conn
            .query_row(
                "SELECT ready FROM blobs WHERE hash=?1",
                [&r.sha256],
                |row| row.get(0),
            )
            .map_err(db)?;
        let (partial, complete) = self.paths(&r.sha256);
        if complete.exists() {
            if complete.metadata()?.len() != r.size {
                return Err(Error::Integrity);
            }
            // Recover a crash after file rename but before the database acknowledgement.
            if !ready {
                if digest_reader(File::open(&complete)?)? != r.sha256 {
                    return Err(Error::Integrity);
                }
                self.conn
                    .execute("UPDATE blobs SET ready=1 WHERE hash=?1", [&r.sha256])
                    .map_err(db)?;
            }
            return Ok(ResourceStatus {
                sha256: r.sha256.clone(),
                offset: r.size,
                complete: true,
            });
        }
        if ready {
            return Err(Error::Integrity);
        }
        let offset = if partial.exists() {
            partial.metadata()?.len()
        } else {
            0
        };
        if offset > r.size {
            return Err(Error::Integrity);
        }
        if offset == r.size {
            if digest_reader(File::open(&partial)?)? != r.sha256 {
                fs::remove_file(&partial)?;
                return Err(Error::Integrity);
            }
            fs::rename(&partial, &complete)?;
            #[cfg(unix)]
            File::open(self.root.join("blobs"))?.sync_all()?;
            self.conn
                .execute("UPDATE blobs SET ready=1 WHERE hash=?1", [&r.sha256])
                .map_err(db)?;
            return Ok(ResourceStatus {
                sha256: r.sha256.clone(),
                offset,
                complete: true,
            });
        }
        Ok(ResourceStatus {
            sha256: r.sha256.clone(),
            offset,
            complete: false,
        })
    }
    pub fn status(&self, id: &str) -> Result<AssetStatus> {
        let asset = self.asset(id)?;
        let (received, processing, released, processing_error): (bool, String, bool, Option<String>) = self
            .conn
            .query_row(
                "SELECT received,processing,originals_released,processing_error FROM assets WHERE id=?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .map_err(db)?;
        let processing = match processing.as_str() {
            "not_requested" => ProcessingState::NotRequested,
            "pending" => ProcessingState::Pending,
            "complete" => ProcessingState::Complete,
            "failed" => ProcessingState::Failed,
            _ => return Err(Error::Integrity),
        };
        Ok(AssetStatus {
            asset_id: id.into(),
            receipt: if received {
                ReceiptState::Received
            } else {
                ReceiptState::Receiving
            },
            processing,
            processing_error,
            resources: asset
                .resources
                .iter()
                .map(|r| {
                    if received && released {
                        Ok(ResourceStatus {
                            sha256: r.sha256.clone(),
                            offset: r.size,
                            complete: true,
                        })
                    } else {
                        self.resource_status(r)
                    }
                })
                .collect::<Result<_>>()?,
        })
    }
    pub fn append(
        &mut self,
        id: &str,
        hash: &str,
        offset: u64,
        body: &[u8],
        chunk_hash: &str,
    ) -> Result<AssetStatus> {
        self.check_admission()?;
        if body.is_empty() || body.len() > MAX_CHUNK_BYTES {
            return Err(Error::Invalid("chunk size".into()));
        }
        if digest(body) != chunk_hash {
            return Err(Error::Integrity);
        }
        let asset = self.asset(id)?;
        let r = asset
            .resources
            .iter()
            .find(|r| r.sha256 == hash)
            .ok_or(Error::NotFound)?;
        let current = self.resource_status(r)?;
        let end = offset
            .checked_add(body.len() as u64)
            .ok_or_else(|| Error::Invalid("offset overflow".into()))?;
        if end > r.size {
            return Err(Error::Invalid("resource length".into()));
        }
        let (partial, complete) = self.paths(hash);
        if offset < current.offset {
            // Lost responses may cause exact chunk replays; contradictory writes fail.
            if end > current.offset {
                return Err(Error::Conflict("overlapping chunk".into()));
            }
            let mut file = File::open(if current.complete { complete } else { partial })?;
            file.seek(SeekFrom::Start(offset))?;
            let mut existing = vec![0; body.len()];
            file.read_exact(&mut existing)?;
            if existing != body {
                return Err(Error::Conflict("replayed chunk differs".into()));
            }
            return self.status(id);
        }
        if offset != current.offset || current.complete {
            return Err(Error::Conflict("offset mismatch".into()));
        }
        self.ensure_free(body.len() as u64)?;
        let mut file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(partial)?;
        file.seek(SeekFrom::Start(offset))?;
        file.write_all(body)?;
        file.sync_all()?;
        drop(file);
        Ok(self.publish_progress(&asset, self.status(id)?))
    }
    pub fn commit(&mut self, id: &str) -> Result<AssetStatus> {
        let state = self.status(id)?;
        if self.originals_released(id)? {
            return Ok(state);
        }
        if state.resources.iter().any(|r| !r.complete) {
            return Err(Error::Conflict("asset has incomplete resources".into()));
        }
        let asset = self.asset(id)?;
        for r in &asset.resources {
            if digest_reader(File::open(self.paths(&r.sha256).1)?)? != r.sha256 {
                return Err(Error::Integrity);
            }
        }
        self.conn
            .execute("UPDATE assets SET received_at_ms=CASE WHEN received=0 THEN ?2 ELSE received_at_ms END,received=1 WHERE id=?1", params![id, now_ms()?])
            .map_err(db)?;
        Ok(self.publish_progress(&asset, self.status(id)?))
    }
    /// Local user action: retry target work without touching original receipts.
    pub fn retry_processing(&mut self) -> Result<usize> {
        self.retry_processing_item(None)
    }
    /// An individual retry is scoped to the selected received, failed item.
    pub fn retry_processing_item(&mut self, id: Option<&str>) -> Result<usize> {
        if let Some(id) = id {
            self.status(id)?;
        }
        let mut query=self.conn.prepare("SELECT id FROM assets WHERE received=1 AND processing='failed' AND (?1 IS NULL OR id=?1) ORDER BY rowid DESC LIMIT 128").map_err(db)?;
        let ids = query
            .query_map([id], |row| row.get::<_, String>(0))
            .map_err(db)?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(db)?;
        drop(query);
        let count=self.conn.execute(
            "UPDATE assets SET processing='pending',processing_error=NULL WHERE received=1 AND processing='failed' AND (?1 IS NULL OR id=?1)",
            [id],
        ).map_err(db)?;
        for id in ids {
            self.publish_progress(&self.asset(&id)?, self.status(&id)?);
        }
        Ok(count)
    }
    /// Target work has its own state. Failure never rolls back the receipt.
    pub fn set_processing(&mut self, id: &str, next: ProcessingState) -> Result<AssetStatus> {
        self.set_processing_result(id, next, None)
    }
    pub fn set_processing_result(
        &mut self,
        id: &str,
        next: ProcessingState,
        error: Option<&str>,
    ) -> Result<AssetStatus> {
        if error.is_some_and(|code| {
            code.is_empty()
                || code.len() > 40
                || !code.bytes().all(|c| c.is_ascii_lowercase() || c == b'_')
        }) || (error.is_some() && next != ProcessingState::Failed)
        {
            return Err(Error::Invalid("processing error code".into()));
        }
        let current = self.status(id)?;
        if current.receipt != ReceiptState::Received {
            return Err(Error::Conflict("asset not received".into()));
        }
        let valid = matches!(
            (&current.processing, &next),
            (ProcessingState::NotRequested, ProcessingState::Pending)
                | (
                    ProcessingState::Pending,
                    ProcessingState::Complete | ProcessingState::Failed
                )
                | (ProcessingState::Failed, ProcessingState::Pending)
        );
        if !valid && current.processing != next {
            return Err(Error::Conflict("processing transition".into()));
        }
        let value = match next {
            ProcessingState::NotRequested => "not_requested",
            ProcessingState::Pending => "pending",
            ProcessingState::Complete => "complete",
            ProcessingState::Failed => "failed",
        };
        self.conn
            .execute(
                "UPDATE assets SET processing=?2,processing_error=?3,published_at_ms=CASE WHEN ?2='complete' THEN COALESCE(published_at_ms,?4) ELSE published_at_ms END WHERE id=?1",
                params![id, value, error, now_ms()?],
            )
            .map_err(db)?;
        Ok(self.publish_progress(&self.asset(id)?, self.status(id)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocked_admission_expires_and_clears_at_exact_fit() {
        let now = Instant::now();
        let reserve = 1 << 30;
        let request = AdmissionWait {
            asset_id: "large".into(),
            pending: 2395 * 1024 * 1024 + 256 * 1024,
            rejected_at: now,
        };
        let need = reserve + request.pending;
        assert_eq!(
            request.blocked_bytes(3086 << 20, reserve, now + Duration::from_secs(65)),
            request.pending
        );
        assert_eq!(
            request.blocked_bytes(need - 1, reserve, now),
            request.pending
        );
        assert_eq!(request.blocked_bytes(need, reserve, now), 0);
        assert_eq!(
            request.blocked_bytes(need - 1, reserve, now + Duration::from_secs(180)),
            0
        );
    }
    fn sample(kind: AssetKind, size: u64, key: &str) -> Asset {
        let video = kind == AssetKind::Video;
        Asset {
            version: PROTOCOL_VERSION,
            source_id: key.into(),
            revision: "1".into(),
            kind,
            metadata: Default::default(),
            resources: vec![Resource {
                role: if video {
                    ResourceRole::Video
                } else {
                    ResourceRole::Photo
                },
                filename: if video { "fixture.mp4" } else { "fixture.jpg" }.into(),
                media_type: if video { "video/mp4" } else { "image/jpeg" }.into(),
                size,
                sha256: digest(key.as_bytes()),
            }],
        }
    }

    // Model already-verified receipts with sparse files, without writing gigabytes.
    fn seed_video(receiver: &Receiver, size: u64, key: &str) -> Asset {
        let video = sample(AssetKind::Video, size, key);
        let hash = &video.resources[0].sha256;
        File::create(receiver.paths(hash).1)
            .unwrap()
            .set_len(size)
            .unwrap();
        receiver
            .conn
            .execute(
                "INSERT INTO blobs(hash,size,ready) VALUES(?1,?2,1)",
                params![hash, size as i64],
            )
            .unwrap();
        receiver
            .conn
            .execute(
                "INSERT INTO assets(id,manifest,received) VALUES(?1,?2,1)",
                params![video.id().unwrap(), serde_json::to_string(&video).unwrap()],
            )
            .unwrap();
        video
    }

    #[test]
    fn gallery_preserves_one_copy_across_restart_until_outcome() {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "gallery-reserve-{}-{}-{}",
            std::process::id(),
            now_ms().unwrap(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let capacity = 16_u64 << 30;
        let reserve = 1_u64 << 30;
        let size = 2_511_602_280;
        let mut r = Receiver::open(&root, capacity).unwrap();
        let video = seed_video(&r, size, "large");
        let id = video.id().unwrap();
        let next = seed_video(&r, LARGE_VIDEO, "next").id().unwrap();
        seed_video(&r, LARGE_VIDEO - 1, "small");
        seed_video(&r, capacity / 2, "impossible");
        let active = sample(AssetKind::Photo, 40, "partial");
        let active_id = r.register(active.clone()).unwrap().asset_id;
        assert!(r.gallery_priority().unwrap().is_none());
        drop(r);
        let mut r = Receiver::open(&root, capacity).unwrap();
        r.configure_storage(capacity, reserve).unwrap();
        r.enable_gallery().unwrap();
        let priority = r.overview().unwrap()["gallery_priority"].clone();
        assert_eq!(priority["id"], id);
        assert_eq!(priority["bytes"], size + (32 << 20));
        assert!(r.publications("zz", 1).unwrap().is_empty());
        assert_eq!(r.publication_batch("zz", 1).unwrap()[0].id, id);
        assert_eq!(r.register(video).unwrap().receipt, ReceiptState::Received);
        r.admit(active, active_id, Some(reserve + 40)).unwrap();
        let small = sample(AssetKind::Photo, 100, "new");
        let small_id = small.id().unwrap();
        let needed = reserve + size + GALLERY_OVERHEAD + 40 + 100;
        assert!(matches!(
            r.admit(small.clone(), small_id.clone(), Some(needed - 1)),
            Err(Error::LowSpace)
        ));
        assert!(r.admission_wait.is_none());
        assert!(matches!(r.asset(&small_id), Err(Error::NotFound)));
        r.admit(small, small_id, Some(needed)).unwrap();
        r.set_processing(&id, ProcessingState::Pending).unwrap();
        r.set_processing(&id, ProcessingState::Failed).unwrap();
        assert_eq!(r.gallery_priority().unwrap().unwrap().id, next);
        r.retry_processing_item(Some(&id)).unwrap();
        assert_eq!(r.gallery_priority().unwrap().unwrap().id, id);
        for item in [&id, &next] {
            r.set_processing(item, ProcessingState::Pending).unwrap();
            r.set_processing(item, ProcessingState::Complete).unwrap();
        }
        assert!(r.gallery_priority().unwrap().is_none());
        let last = sample(AssetKind::Photo, 100, "after");
        r.admit(last.clone(), last.id().unwrap(), Some(reserve + 240))
            .unwrap();
        drop(r);
        fs::remove_dir_all(root).unwrap();
    }
}
