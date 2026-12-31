use chrono::{DateTime, Utc};
use isakoso_diagnostics::redact_text;
use isakoso_domain::{ActivityEntry, ProjectDefinition, UserPreferences};
use rusqlite::{Connection, params};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use thiserror::Error;

const SCHEMA_VERSION: i32 = 1;
const MAX_ACTIVITY_ROWS: usize = 2000;

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("Storage lock poisoned")]
    LockPoisoned,
}

pub struct AppStorage {
    db_path: PathBuf,
    conn: Mutex<Connection>,
}

impl AppStorage {
    pub fn open(data_dir: &Path) -> Result<Self, StorageError> {
        fs::create_dir_all(data_dir)?;
        let db_path = data_dir.join("isakoso.db");
        let conn = Connection::open(&db_path)?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA foreign_keys = ON;
             PRAGMA synchronous = NORMAL;",
        )?;
        Self::migrate(&conn)?;
        Ok(Self {
            db_path,
            conn: Mutex::new(conn),
        })
    }

    pub fn open_in_memory() -> Result<Self, StorageError> {
        let conn = Connection::open_in_memory()?;
        conn.execute_batch("PRAGMA foreign_keys = ON;")?;
        Self::migrate(&conn)?;
        Ok(Self {
            db_path: PathBuf::from(":memory:"),
            conn: Mutex::new(conn),
        })
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    fn migrate(conn: &Connection) -> Result<(), StorageError> {
        let current: i32 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if current < SCHEMA_VERSION {
            conn.execute_batch(
                "CREATE TABLE IF NOT EXISTS preferences (
                    key TEXT PRIMARY KEY,
                    value_json TEXT NOT NULL,
                    updated_at TEXT NOT NULL
                );
                CREATE TABLE IF NOT EXISTS projects (
                    id TEXT PRIMARY KEY,
                    name TEXT NOT NULL,
                    description TEXT NOT NULL,
                    context_ids_json TEXT NOT NULL,
                    namespaces_json TEXT NOT NULL,
                    label_selector TEXT,
                    created_at TEXT NOT NULL
                );
                CREATE TABLE IF NOT EXISTS session_activity (
                    id TEXT PRIMARY KEY,
                    timestamp TEXT NOT NULL,
                    context_id TEXT NOT NULL,
                    namespace TEXT,
                    kind TEXT NOT NULL,
                    name TEXT NOT NULL,
                    action TEXT NOT NULL,
                    summary TEXT NOT NULL,
                    outcome TEXT NOT NULL,
                    error_message TEXT,
                    correlation_id TEXT NOT NULL
                );
                CREATE INDEX IF NOT EXISTS idx_activity_ts ON session_activity (timestamp DESC);
                PRAGMA user_version = 1;",
            )?;
        }
        Ok(())
    }

    pub fn load_preferences(&self) -> Result<UserPreferences, StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::LockPoisoned)?;
        let mut stmt = conn.prepare("SELECT value_json FROM preferences WHERE key = 'default'")?;
        let mut rows = stmt.query([])?;
        if let Some(row) = rows.next()? {
            let json: String = row.get(0)?;
            Ok(serde_json::from_str(&json)?)
        } else {
            Ok(UserPreferences::default())
        }
    }

    pub fn save_preferences(&self, prefs: &UserPreferences) -> Result<(), StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::LockPoisoned)?;
        let json = serde_json::to_string(prefs)?;
        conn.execute(
            "INSERT INTO preferences (key, value_json, updated_at)
             VALUES ('default', ?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json, updated_at = excluded.updated_at",
            params![json, Utc::now().to_rfc3339()],
        )?;
        Ok(())
    }

    pub fn record_activity(&self, entry: &ActivityEntry) -> Result<(), StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::LockPoisoned)?;
        let safe_summary = redact_text(&entry.summary);
        let safe_error = entry.error_message.as_deref().map(redact_text);
        conn.execute(
            "INSERT OR REPLACE INTO session_activity
             (id, timestamp, context_id, namespace, kind, name, action, summary, outcome, error_message, correlation_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                entry.id,
                entry.timestamp.to_rfc3339(),
                entry.context_id,
                entry.namespace,
                entry.kind,
                entry.name,
                entry.action,
                safe_summary,
                entry.outcome,
                safe_error,
                entry.correlation_id,
            ],
        )?;
        conn.execute(
            "DELETE FROM session_activity WHERE id NOT IN (
                SELECT id FROM session_activity ORDER BY timestamp DESC LIMIT ?1
            )",
            params![MAX_ACTIVITY_ROWS as i64],
        )?;
        Ok(())
    }

    pub fn list_activity(
        &self,
        context_filter: Option<&str>,
        limit: usize,
    ) -> Result<Vec<ActivityEntry>, StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::LockPoisoned)?;
        let mut results = Vec::new();
        let effective_limit = limit.clamp(1, MAX_ACTIVITY_ROWS) as i64;
        if let Some(ctx) = context_filter {
            let mut stmt = conn.prepare(
                "SELECT id, timestamp, context_id, namespace, kind, name, action, summary, outcome, error_message, correlation_id
                 FROM session_activity
                 WHERE context_id = ?1
                 ORDER BY timestamp DESC
                 LIMIT ?2",
            )?;
            let mut rows = stmt.query(params![ctx, effective_limit])?;
            while let Some(row) = rows.next()? {
                results.push(row_to_activity(row)?);
            }
        } else {
            let mut stmt = conn.prepare(
                "SELECT id, timestamp, context_id, namespace, kind, name, action, summary, outcome, error_message, correlation_id
                 FROM session_activity
                 ORDER BY timestamp DESC
                 LIMIT ?1",
            )?;
            let mut rows = stmt.query(params![effective_limit])?;
            while let Some(row) = rows.next()? {
                results.push(row_to_activity(row)?);
            }
        }
        Ok(results)
    }

    pub fn list_projects(&self) -> Result<Vec<ProjectDefinition>, StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::LockPoisoned)?;
        let mut stmt = conn.prepare(
            "SELECT id, name, description, context_ids_json, namespaces_json, label_selector, created_at
             FROM projects ORDER BY name ASC",
        )?;
        let mut rows = stmt.query([])?;
        let mut out = Vec::new();
        while let Some(row) = rows.next()? {
            let ctx_json: String = row.get(3)?;
            let ns_json: String = row.get(4)?;
            let created_str: String = row.get(6)?;
            out.push(ProjectDefinition {
                id: row.get(0)?,
                name: row.get(1)?,
                description: row.get(2)?,
                context_ids: serde_json::from_str(&ctx_json)?,
                namespaces: serde_json::from_str(&ns_json)?,
                label_selector: row.get(5)?,
                created_at: DateTime::parse_from_rfc3339(&created_str)
                    .map(|dt| dt.with_timezone(&Utc))
                    .unwrap_or_else(|_| Utc::now()),
            });
        }
        Ok(out)
    }

    pub fn upsert_project(&self, project: &ProjectDefinition) -> Result<(), StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::LockPoisoned)?;
        conn.execute(
            "INSERT INTO projects (id, name, description, context_ids_json, namespaces_json, label_selector, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(id) DO UPDATE SET
               name = excluded.name,
               description = excluded.description,
               context_ids_json = excluded.context_ids_json,
               namespaces_json = excluded.namespaces_json,
               label_selector = excluded.label_selector",
            params![
                project.id,
                project.name,
                project.description,
                serde_json::to_string(&project.context_ids)?,
                serde_json::to_string(&project.namespaces)?,
                project.label_selector,
                project.created_at.to_rfc3339(),
            ],
        )?;
        Ok(())
    }

    pub fn delete_project(&self, project_id: &str) -> Result<(), StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::LockPoisoned)?;
        conn.execute("DELETE FROM projects WHERE id = ?1", params![project_id])?;
        Ok(())
    }
}

fn row_to_activity(row: &rusqlite::Row<'_>) -> Result<ActivityEntry, rusqlite::Error> {
    let ts_str: String = row.get(1)?;
    let timestamp = DateTime::parse_from_rfc3339(&ts_str)
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now());
    Ok(ActivityEntry {
        id: row.get(0)?,
        timestamp,
        context_id: row.get(2)?,
        namespace: row.get(3)?,
        kind: row.get(4)?,
        name: row.get(5)?,
        action: row.get(6)?,
        summary: row.get(7)?,
        outcome: row.get(8)?,
        error_message: row.get(9)?,
        correlation_id: row.get(10)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[test]
    fn activity_redacts_secrets_before_persisting() {
        let store = AppStorage::open_in_memory().unwrap();
        let entry = ActivityEntry {
            id: Uuid::new_v4().to_string(),
            timestamp: Utc::now(),
            context_id: "ctx-a".into(),
            namespace: Some("payments".into()),
            kind: "Secret".into(),
            name: "stripe-key".into(),
            action: "patch".into(),
            summary: "Updated Authorization: Bearer super-secret-value-123".into(),
            outcome: "succeeded".into(),
            error_message: Some("token=my-leaked-token-999".into()),
            correlation_id: "corr-1".into(),
        };
        store.record_activity(&entry).unwrap();
        let rows = store.list_activity(Some("ctx-a"), 10).unwrap();
        assert_eq!(rows.len(), 1);
        assert!(!rows[0].summary.contains("super-secret-value-123"));
        assert!(
            !rows[0]
                .error_message
                .as_deref()
                .unwrap_or("")
                .contains("my-leaked-token-999")
        );
    }

    #[test]
    fn preferences_and_projects_round_trip() {
        let store = AppStorage::open_in_memory().unwrap();
        let mut prefs = store.load_preferences().unwrap();
        prefs.theme = "dark".into();
        prefs.write_mode_timeout_minutes = 20;
        store.save_preferences(&prefs).unwrap();
        let loaded = store.load_preferences().unwrap();
        assert_eq!(loaded.theme, "dark");
        assert_eq!(loaded.write_mode_timeout_minutes, 20);

        let project = ProjectDefinition {
            id: "proj-payments".into(),
            name: "Payments Platform".into(),
            description: "Checkout and ledger services".into(),
            context_ids: vec!["ctx-prod".into()],
            namespaces: vec!["payments".into(), "ledger".into()],
            label_selector: Some("app.kubernetes.io/part-of=payments".into()),
            created_at: Utc::now(),
        };
        store.upsert_project(&project).unwrap();
        let projects = store.list_projects().unwrap();
        assert_eq!(projects.len(), 1);
        assert_eq!(projects[0].namespaces, vec!["payments", "ledger"]);
    }
}
