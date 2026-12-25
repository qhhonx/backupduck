//! A bounded, receiver-scoped feed of accepted backup requests. Preparation
//! remains a different record type, not a fake transfer with invented bytes.
use super::*;

// Both manifest fields and history keys are strings. Unary + strips the
// columns' TEXT affinity without changing their values, matching the affinity
// of json_extract so SQLite can seek all three parts of jobs_source_revision.
const HISTORY_PUBLISHED_SQL: &str = "SELECT COUNT(*) FROM preparations.history_members h
    JOIN jobs j ON j.id=(SELECT MAX(id) FROM jobs WHERE receiver_id=h.receiver
      AND json_extract(manifest,'$.source_id') = +h.source
      AND json_extract(manifest,'$.revision') = +h.revision)
    JOIN processing_observations p ON p.job_id=j.id
    WHERE h.receiver=?1 AND j.state='received' AND p.state='complete'";

impl Sender {
    fn attach_preparations(&self, maintenance_db: &Path) -> Result<()> {
        let attached: bool = self
            .conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM pragma_database_list WHERE name='preparations')",
                [],
                |r| r.get(0),
            )
            .map_err(db)?;
        if !attached {
            self.conn
                .execute(
                    "ATTACH DATABASE ?1 AS preparations",
                    [maintenance_db.to_string_lossy().as_ref()],
                )
                .map_err(db)?;
        }
        Ok(())
    }

    /// Count confirmed gallery publications for the frozen historical members.
    /// Enumeration, original preparation and receipt are not publication. The
    /// latest attempt for the exact source revision owns the observed result.
    pub fn history_published(&self, maintenance_db: &Path, receiver: &str) -> Result<i64> {
        self.attach_preparations(maintenance_db)?;
        self.conn
            .query_row(HISTORY_PUBLISHED_SQL, [receiver], |r| r.get(0))
            .map_err(db)
    }

    /// The overview only needs counts. Do not build, sort or hydrate a task
    /// page while the caller holds the transfer and preparation locks.
    pub fn backup_summary(
        &self,
        maintenance_db: &Path,
        receiver: &str,
        source: Option<&str>,
    ) -> Result<serde_json::Value> {
        self.attach_preparations(maintenance_db)?;
        let tx = self.conn.unchecked_transaction().map_err(db)?;
        let result = self.task_counts(receiver, source)?;
        tx.commit().map_err(db)?;
        Ok(result)
    }

    fn task_counts(&self, receiver: &str, source: Option<&str>) -> Result<serde_json::Value> {
        let mut summary = self.summary_source(receiver, source)?;
        let (pending, failed) = if matches!(source, None | Some("library")) {
            // Count the narrow preparation index, then subtract only handoffs
            // that are still pending acknowledgement. The link key is unique
            // per receiver/request, even when several requests share one job.
            let counts = |from: &str| -> Result<(i64, i64)> {
                self.conn
                    .query_row(
                        &format!(
                            "SELECT COUNT(*), COUNT(CASE WHEN p.error_code NOT IN
                        ('local_cache_budget','local_free_space','network') THEN 1 END) {from}"
                        ),
                        [receiver],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .map_err(db)
            };
            let all = counts("FROM preparations.pending_sources p WHERE p.receiver=?1")?;
            let linked = counts(
                "FROM job_preparations l
                JOIN jobs j ON j.id=l.job_id AND j.receiver_id=l.receiver
                JOIN preparations.pending_sources p ON p.receiver=l.receiver AND p.source=l.request
                WHERE l.receiver=?1",
            )?;
            (all.0 - linked.0, all.1 - linked.1)
        } else {
            (0, 0)
        };
        let total = summary["total"].as_i64().unwrap() + pending;
        let saved = summary["published"].as_i64().unwrap();
        let attention = summary["failed"].as_i64().unwrap()
            + summary["publication_failed"].as_i64().unwrap()
            + failed;
        summary["total"] = total.into();
        summary["saved"] = saved.into();
        summary["attention"] = attention.into();
        summary["active"] = (total - saved - attention).into();
        summary["preparation_waiting"] = (pending - failed).into();
        summary["preparation_failed"] = failed.into();
        Ok(summary)
    }

    pub fn backup_tasks(
        &self,
        maintenance_db: &Path,
        query: JobQuery<'_>,
        source_filter: Option<&str>,
    ) -> Result<serde_json::Value> {
        self.attach_preparations(maintenance_db)?;
        let sort = match query.sort {
            "added" => "added",
            "capture" => "captured",
            "activity" => "activity",
            "retry" => "retry",
            _ => return Err(Error::Invalid("backup task sort".into())),
        };
        if !matches!(
            query.state,
            None | Some("all" | "active" | "attention" | "saved" | "running")
        ) {
            return Err(Error::Invalid("backup task category".into()));
        }
        let receiver = query
            .receiver
            .ok_or_else(|| Error::Invalid("backup task receiver".into()))?;
        let common = r#"WITH task_rows AS (
          SELECT COALESCE(l.cursor,j.id) AS cursor,
            COALESCE('preparation:'||l.request,'transfer:'||j.id) AS identity,
            j.id AS job_id,NULL AS request_id,NULL AS source,NULL AS revision,NULL AS error,
            CASE WHEN j.state='received' AND o.state='complete' THEN 'saved'
                 WHEN j.state='failed' OR (j.state='received' AND o.state='failed') THEN 'attention' ELSE 'active' END AS category,
            j.state AS execution,COALESCE(l.added_at_ms,j.added_at_ms) AS added,
            CAST(json_extract(j.manifest,'$.metadata.created_at_ms') AS INTEGER) AS captured,
            j.state_changed_at_ms AS activity,j.next_attempt_at*1000 AS retry
          FROM jobs j LEFT JOIN processing_observations o ON o.job_id=j.id
            LEFT JOIN job_preparations l ON l.rowid=(SELECT MIN(rowid) FROM job_preparations WHERE job_id=j.id AND receiver=j.receiver_id)
          WHERE j.receiver_id=?1 AND (?2 IS NULL OR COALESCE(json_extract(j.manifest,'$.metadata.source_ref'),'library')=?2)
            -- A metadata-only revision reuses the original receipt; History shows that receipt once.
            AND j.id NOT IN (SELECT job_id FROM received_revisions)
          UNION ALL
          SELECT p.feed_cursor,'preparation:'||p.source,NULL,p.source,COALESCE(r.source_ref,p.source),COALESCE(r.revision,''),p.error_code,
            CASE WHEN p.error_code IS NULL OR p.error_code IN ('local_cache_budget','local_free_space','network') THEN 'active' ELSE 'attention' END,
            'preparing',p.added_at_ms,p.created_at_ms,p.state_changed_at_ms,p.retry_at*1000
          FROM preparations.pending_sources p LEFT JOIN preparations.source_preparations r ON r.receiver=p.receiver AND r.request=p.source
          WHERE p.receiver=?1 AND (?2 IS NULL OR ?2='library') AND NOT EXISTS(
            SELECT 1 FROM job_preparations l JOIN jobs j ON j.id=l.job_id WHERE l.receiver=p.receiver AND l.request=p.source AND j.receiver_id=p.receiver)
        )"#;
        let tx = self.conn.unchecked_transaction().map_err(db)?;
        let summary = self.task_counts(receiver, source_filter)?;
        let unknown = if query.descending { i64::MIN } else { i64::MAX };
        let value = format!("CASE WHEN {sort}>0 THEN {sort} ELSE {unknown} END");
        let direction = if query.descending { "DESC" } else { "ASC" };
        let compare = if query.descending { "<" } else { ">" };
        let cursor = if query.after == 0 {
            0
        } else {
            query
                .after_value
                .ok_or_else(|| Error::Invalid("backup task cursor".into()))?
        };
        let sql=format!("{common} SELECT cursor,identity,job_id,request_id,source,revision,error,captured,{value},retry FROM task_rows WHERE (?3 IS NULL OR ?3='all' OR category=?3 OR (?3='running' AND execution='running')) AND (?4=0 OR ({value},cursor){compare}(?5,?4)) ORDER BY {value} {direction},cursor {direction} LIMIT ?6");
        let mut items = {
            let mut stmt = tx.prepare(&sql).map_err(db)?;
            let rows=stmt.query_map(params![receiver,source_filter,query.state,query.after,cursor,query.limit.clamp(1,500)],|r| {
                let job=r.get::<_,Option<i64>>(2)?;
                Ok(serde_json::json!({"id":r.get::<_,String>(1)?,"cursor":r.get::<_,i64>(0)?,"sort_value":r.get::<_,i64>(8)?,"job_id":job,"preparation":if job.is_none() {serde_json::json!({"cursor":r.get::<_,i64>(0)?,"request_id":r.get::<_,String>(3)?,"source":r.get::<_,String>(4)?,"revision":r.get::<_,String>(5)?,"error_code":r.get::<_,Option<String>>(6)?,"created_at_ms":r.get::<_,Option<i64>>(7)?,"retry_at":r.get::<_,i64>(9)?/1000,"state":"preparing"})}else{serde_json::Value::Null}}))
            }).map_err(db)?;
            rows.collect::<std::result::Result<Vec<_>, _>>()
                .map_err(db)?
        };
        for item in &mut items {
            if let Some(id) = item["job_id"].as_i64() {
                item["job"] = serde_json::to_value(self.job(id)?)?;
            }
        }
        tx.commit().map_err(db)?;
        Ok(serde_json::json!({"items":items,"summary":summary}))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    #[test]
    fn history_publication_probes_exact_revision_and_latest_attempt() {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "backupduck-history-publication-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let sender = Sender::open(&root).unwrap();
        let db = root.join("maintenance.sqlite3");
        sender.attach_preparations(&db).unwrap();
        sender.conn.execute_batch(
            r#"CREATE TABLE preparations.history_members(
                receiver TEXT NOT NULL, source TEXT NOT NULL, revision TEXT NOT NULL,
                PRIMARY KEY(receiver,source));
            INSERT INTO preparations.history_members VALUES
                ('r','001','01'),('r','retry','1'),('r','missing','1'),('other','001','01');
            INSERT INTO jobs(receiver_id,asset_id,manifest,sources,state) VALUES
                ('r','a','{"source_id":"001","revision":"01"}','{}','received'),
                ('r','b','{"source_id":"retry","revision":"1"}','{}','received'),
                ('r','c','{"source_id":"retry","revision":"1"}','{}','queued'),
                ('other','d','{"source_id":"missing","revision":"1"}','{}','received');
            INSERT INTO processing_observations(job_id,state) VALUES
                (1,'complete'),(2,'complete'),(4,'complete');
            WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<2000)
            INSERT INTO jobs(receiver_id,asset_id,manifest,sources,state)
                SELECT 'r','extra'||i,json_object('source_id','001','revision','v'||i),'{}','queued' FROM n;"#
        ).unwrap();
        assert_eq!(sender.history_published(&db, "r").unwrap(), 1);
        assert_eq!(sender.history_published(&db, "other").unwrap(), 0);
        {
            let mut stmt = sender.conn.prepare(HISTORY_PUBLISHED_SQL).unwrap();
            assert_eq!(stmt.query_row(["r"], |r| r.get::<_, i64>(0)).unwrap(), 1);
            let steps = stmt.get_status(rusqlite::StatementStatus::VmStep);
            assert!(
                steps < 2000,
                "unrelated revisions scanned: {steps} VM steps"
            );
        }
        drop(sender);
        fs::remove_dir_all(root).unwrap();
    }
}
