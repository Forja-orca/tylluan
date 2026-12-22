use anyhow::{Result, Context};
use rusqlite::Connection;
use std::path::Path;
use std::sync::Mutex;
use serde_json::Value;
use uuid::Uuid;

pub struct JobQueue {
    conn: Mutex<Connection>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Job {
    pub id: String,
    pub task_type: String,
    pub payload: String,
    pub status: String,
    pub created_at: String,
    pub updated_at: String,
}

impl JobQueue {
    pub fn open(db_path: &Path) -> Result<Self> {
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent).ok();
        }
        let conn = crate::config::open_db(db_path)
            .with_context(|| format!("Failed to open jobs DB: {db_path:?}"))?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS tylluan_jobs (
                id TEXT PRIMARY KEY,
                task_type TEXT NOT NULL,
                payload TEXT NOT NULL DEFAULT '{}',
                status TEXT NOT NULL DEFAULT 'pending',
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_jobs_status ON tylluan_jobs(status);
            CREATE INDEX IF NOT EXISTS idx_jobs_type ON tylluan_jobs(task_type);"
        )?;
        Ok(Self { conn: Mutex::new(conn) })
    }

    pub fn enqueue(&self, task_type: &str, payload: &Value) -> Result<String> {
        // C-06 (pentest DOS): cuota de cola — payload acotado, pendientes
        // acotados y poda de terminados antiguos. Sin esto todo lo que un
        // agente encolaba crecía hasta llenar el disco.
        const MAX_JOB_PAYLOAD: usize = 256 * 1024;
        const MAX_PENDING_JOBS: i64 = 10_000;
        if task_type.len() > 128 {
            anyhow::bail!("task_type too long");
        }
        let payload_str = serde_json::to_string(payload)?;
        if payload_str.len() > MAX_JOB_PAYLOAD {
            anyhow::bail!("job payload exceeds {MAX_JOB_PAYLOAD} bytes");
        }
        let id = format!("job:{}:{}", task_type, Uuid::new_v4().to_string().split('-').next().unwrap_or("x"));
        let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
        let conn = self.conn.lock().unwrap_or_else(|e| {
            tracing::warn!("JobQueue mutex poisoned, recovering");
            e.into_inner()
        });
        let cutoff = (chrono::Utc::now() - chrono::Duration::days(30))
            .format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
        let _ = conn.execute(
            "DELETE FROM tylluan_jobs WHERE status IN ('done','failed') AND updated_at < ?1",
            rusqlite::params![cutoff],
        );
        let pending: i64 = conn.query_row(
            "SELECT COUNT(*) FROM tylluan_jobs WHERE status IN ('pending','running')",
            [], |r| r.get(0),
        )?;
        if pending >= MAX_PENDING_JOBS {
            anyhow::bail!("job queue full ({MAX_PENDING_JOBS} pending/running)");
        }
        conn.execute(
            "INSERT INTO tylluan_jobs (id, task_type, payload, status, created_at, updated_at) VALUES (?1, ?2, ?3, 'pending', ?4, ?5)",
            rusqlite::params![id, task_type, payload_str, now, now],
        )?;
        Ok(id)
    }

    pub fn claim_next(&self, task_type: &str) -> Result<Option<Job>> {
        let conn = self.conn.lock().unwrap_or_else(|e| {
            tracing::warn!("JobQueue mutex poisoned, recovering");
            e.into_inner()
        });
        let mut stmt = conn.prepare(
            "SELECT id, task_type, payload, status, created_at, updated_at FROM tylluan_jobs WHERE status = 'pending' AND task_type = ?1 ORDER BY created_at ASC LIMIT 1"
        )?;
        let mut job = stmt.query_row(rusqlite::params![task_type], |row| {
            Ok(Job {
                id: row.get(0)?,
                task_type: row.get(1)?,
                payload: row.get(2)?,
                status: row.get(3)?,
                created_at: row.get(4)?,
                updated_at: row.get(5)?,
            })
        }).ok();

        if let Some(ref mut j) = job {
            let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
            conn.execute(
                "UPDATE tylluan_jobs SET status = 'running', updated_at = ?1 WHERE id = ?2 AND status = 'pending'",
                rusqlite::params![now, j.id],
            )?;
            j.status = "running".to_string();
        }

        Ok(job)
    }

    pub fn mark_done(&self, job_id: &str) -> Result<()> {
        let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
        let conn = self.conn.lock().unwrap_or_else(|e| {
            tracing::warn!("JobQueue mutex poisoned, recovering");
            e.into_inner()
        });
        conn.execute(
            "UPDATE tylluan_jobs SET status = 'done', updated_at = ?1 WHERE id = ?2",
            rusqlite::params![now, job_id],
        )?;
        Ok(())
    }

    pub fn mark_failed(&self, job_id: &str) -> Result<()> {
        let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
        let conn = self.conn.lock().unwrap_or_else(|e| {
            tracing::warn!("JobQueue mutex poisoned, recovering");
            e.into_inner()
        });
        conn.execute(
            "UPDATE tylluan_jobs SET status = 'failed', updated_at = ?1 WHERE id = ?2",
            rusqlite::params![now, job_id],
        )?;
        Ok(())
    }

    pub fn resume_pending(&self) -> Result<usize> {
        let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
        let conn = self.conn.lock().unwrap_or_else(|e| {
            tracing::warn!("JobQueue mutex poisoned, recovering");
            e.into_inner()
        });
        let count = conn.execute(
            "UPDATE tylluan_jobs SET status = 'pending', updated_at = ?1 WHERE status = 'running'",
            rusqlite::params![now],
        )?;
        Ok(count)
    }

    pub fn pending_count(&self) -> Result<usize> {
        let conn = self.conn.lock().unwrap_or_else(|e| {
            tracing::warn!("JobQueue mutex poisoned, recovering");
            e.into_inner()
        });
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM tylluan_jobs WHERE status IN ('pending', 'running')",
            [],
            |row| row.get(0),
        )?;
        Ok(count as usize)
    }

/// Retrieve all jobs from the queue, optionally filtered by status.
    /// Returns jobs ordered by created_at descending (newest first).
        /// Retrieve all jobs from the queue, optionally filtered by status.
    /// Returns jobs ordered by created_at descending (newest first), limited to 200.
    /// Does NOT include payload for security (RouteClass::AgentRead).
        /// Retrieve all jobs from the queue, optionally filtered by status.
    /// Returns jobs ordered by created_at descending (newest first), limited to 200.
    /// Does NOT include payload for security (RouteClass::AgentRead).
            /// Retrieve all jobs from the queue, optionally filtered by status.
    /// Returns jobs ordered by created_at descending (newest first), limited to 200.
    /// Does NOT include payload for security (RouteClass::AgentRead).
    pub fn list_jobs(&self, status_filter: Option<&str>) -> Result<Vec<Job>> {
        let conn = self.conn.lock().unwrap_or_else(|e| {
            tracing::warn!("JobQueue mutex poisoned, recovering");
            e.into_inner()
        });
        let (sql, params) = if let Some(s) = status_filter {
            (
                "SELECT id, task_type, status, created_at, updated_at FROM tylluan_jobs WHERE status = ?1 ORDER BY created_at DESC LIMIT 200",
                vec![s.to_string()],
            )
        } else {
            (
                "SELECT id, task_type, status, created_at, updated_at FROM tylluan_jobs ORDER BY created_at DESC LIMIT 200",
                Vec::<String>::new(),
            )
        };
        let mut stmt = conn.prepare(sql)?;
        let params_refs: Vec<&dyn rusqlite::ToSql> = params.iter().map(|s| s as &dyn rusqlite::ToSql).collect();
        let jobs = stmt.query_map(rusqlite::params_from_iter(params_refs), |row| {
            Ok(Job {
                id: row.get(0)?,
                task_type: row.get(1)?,
                // payload intentionally omitted for security (RouteClass::AgentRead)
                payload: String::new(),
                status: row.get(2)?,
                created_at: row.get(3)?,
                updated_at: row.get(4)?,
            })
        })?;
        let mut result = Vec::new();
        for job in jobs {
            result.push(job?);
        }
        Ok(result)
    }


    /// Retrieve a job by its unique ID.
    pub fn get_by_id(&self, job_id: &str) -> Result<Option<Job>> {
        let conn = self.conn.lock().unwrap_or_else(|e| {
            tracing::warn!("JobQueue mutex poisoned, recovering");
            e.into_inner()
        });
        let mut stmt = conn.prepare(
            "SELECT id, task_type, payload, status, created_at, updated_at FROM tylluan_jobs WHERE id = ?1"
        )?;
        let job = stmt.query_row(rusqlite::params![job_id], |row| {
            Ok(Job {
                id: row.get(0)?,
                task_type: row.get(1)?,
                payload: row.get(2)?,
                status: row.get(3)?,
                created_at: row.get(4)?,
                updated_at: row.get(5)?,
            })
        }).ok();
        Ok(job)
    }

    /// Cancel a pending, running, or working job by ID.
    pub fn cancel(&self, job_id: &str) -> Result<bool> {
        let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
        let conn = self.conn.lock().unwrap_or_else(|e| {
            tracing::warn!("JobQueue mutex poisoned, recovering");
            e.into_inner()
        });
        let rows = conn.execute(
            "UPDATE tylluan_jobs SET status = 'cancelled', updated_at = ?1 WHERE id = ?2 AND status NOT IN ('done', 'completed', 'failed', 'cancelled')",
            rusqlite::params![now, job_id],
        )?;
        Ok(rows > 0)
    }

    /// Update a job's status and optional payload.
    pub fn update_status(&self, job_id: &str, status: &str, payload: Option<&Value>) -> Result<bool> {
        let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
        let conn = self.conn.lock().unwrap_or_else(|e| {
            tracing::warn!("JobQueue mutex poisoned, recovering");
            e.into_inner()
        });
        let rows = if let Some(p) = payload {
            let p_str = serde_json::to_string(p)?;
            conn.execute(
                "UPDATE tylluan_jobs SET status = ?1, payload = ?2, updated_at = ?3 WHERE id = ?4",
                rusqlite::params![status, p_str, now, job_id],
            )?
        } else {
            conn.execute(
                "UPDATE tylluan_jobs SET status = ?1, updated_at = ?2 WHERE id = ?3",
                rusqlite::params![status, now, job_id],
            )?
        };
        Ok(rows > 0)
    }

    /// Count jobs stuck in 'running' status for more than 5 minutes (potential zombie jobs).
    pub fn count_stuck(&self) -> Result<u32> {
        let conn = self.conn.lock().unwrap_or_else(|e| {
            tracing::warn!("JobQueue mutex poisoned, recovering");
            e.into_inner()
        });
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM tylluan_jobs WHERE status = 'running' AND datetime(updated_at) < datetime('now', '-5 minutes')",
            [],
            |row| row.get(0),
        )?;
        Ok(count as u32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_queue() -> JobQueue {
        JobQueue::open(Path::new(":memory:")).unwrap()
    }

    #[test]
    fn test_enqueue_and_claim() {
        let q = test_queue();
        let id = q.enqueue("test", &serde_json::json!({"key": "value"})).unwrap();
        assert!(id.starts_with("job:test:"));

        let job = q.claim_next("test").unwrap().expect("should claim a job");
        assert_eq!(job.id, id);
        assert_eq!(job.status, "running");

        let none = q.claim_next("test").unwrap();
        assert!(none.is_none(), "should not claim same job twice");
    }

    #[test]
    fn test_mark_done() {
        let q = test_queue();
        let _id = q.enqueue("done_test", &serde_json::json!({})).unwrap();
        let job = q.claim_next("done_test").unwrap().unwrap();
        q.mark_done(&job.id).unwrap();

        let none = q.claim_next("done_test").unwrap();
        assert!(none.is_none());
    }

    #[test]
    fn test_resume_pending() {
        let q = test_queue();
        q.enqueue("failover", &serde_json::json!({})).unwrap();
        let job = q.claim_next("failover").unwrap().unwrap();
        assert_eq!(job.status, "running");

        let resumed = q.resume_pending().unwrap();
        assert_eq!(resumed, 1, "should resume 1 stuck running job");

        let job2 = q.claim_next("failover").unwrap().unwrap();
        assert_eq!(job2.id, job.id, "should reclaim the same job");
    }

    #[test]
    fn test_multiple_task_types() {
        let q = test_queue();
        q.enqueue("alpha", &serde_json::json!({"x": 1})).unwrap();
        q.enqueue("beta", &serde_json::json!({"y": 2})).unwrap();

        let a = q.claim_next("alpha").unwrap().unwrap();
        assert!(a.id.contains("alpha"));

        let b = q.claim_next("beta").unwrap().unwrap();
        assert!(b.id.contains("beta"));
    }

    #[test]
    fn test_mcp_tasks_get_cancel_update() {
        let q = test_queue();
        let id = q.enqueue("task_test", &serde_json::json!({"foo": "bar"})).unwrap();

        // test get_by_id
        let fetched = q.get_by_id(&id).unwrap().expect("should find job");
        assert_eq!(fetched.id, id);
        assert_eq!(fetched.status, "pending");

        // test update_status
        let ok_update = q.update_status(&id, "working", Some(&serde_json::json!({"progress": 50}))).unwrap();
        assert!(ok_update);
        let updated = q.get_by_id(&id).unwrap().unwrap();
        assert_eq!(updated.status, "working");
        assert!(updated.payload.contains("progress"));

        // test cancel
        let ok_cancel = q.cancel(&id).unwrap();
        assert!(ok_cancel);
        let cancelled = q.get_by_id(&id).unwrap().unwrap();
        assert_eq!(cancelled.status, "cancelled");
    }
}

#[cfg(test)]
mod c06_tests {
    use super::*;

    #[test]
    fn c06_job_queue_quota() {
        let dir = tempfile::tempdir().unwrap();
        let q = JobQueue::open(&dir.path().join("jobs.db")).unwrap();
        let big = serde_json::json!({"x": "a".repeat(300 * 1024)});
        assert!(q.enqueue("t", &big).is_err(), "payload gigante rechazado");
        assert!(q.enqueue("t", &serde_json::json!({"x": 1})).is_ok());
    }
}
