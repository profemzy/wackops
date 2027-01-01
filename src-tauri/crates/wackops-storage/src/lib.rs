use chrono::{DateTime, Utc};
use rusqlite::{
    Connection, OpenFlags, Transaction, TransactionBehavior,
    backup::{Backup, StepResult},
    params,
};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;
use thiserror::Error;
use uuid::Uuid;
use wackops_diagnostics::redact_text;
use wackops_domain::{
    ActivityEntry, AiAuthMode, AiContextEgressPolicy, AiContextPolicyEntry, AiEndpointClass,
    AiProviderPreset, AiProviderProfile, AiProxyMode, AiRequestDetails, AiSettings,
    AiStructuredOutputMode, ContextId, DEFAULT_MAX_OUTPUT_TOKENS, ProjectDefinition,
    UserPreferences,
};

const SCHEMA_VERSION: i32 = 4;
const MAX_ACTIVITY_ROWS: usize = 2000;
const DB_FILE: &str = "wackops.db";
/// Used before the product was renamed.
const LEGACY_DB_FILE: &str = "isakoso.db";
const IMPORT_PREFIX: &str = "wackops.import-";

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("The database from before the rename is locked by another program")]
    LegacyLocked,
    #[error("The AI profiles were changed in the old app while they were copied")]
    LegacyChanged,
    #[error("Could not copy an AI key: {0}")]
    KeyImport(String),
    #[error("Storage lock poisoned")]
    LockPoisoned,
}

pub struct AppStorage {
    db_path: PathBuf,
    conn: Mutex<Connection>,
}

impl AppStorage {
    /// Starts from a copy of the database from before the rename, if there is one and no newer
    /// database exists. Returns whether it was copied. A failed copy is an error, because an empty
    /// database would stop every later start from trying again.
    ///
    /// `import_key` takes over the API key of a copied AI profile. It runs before the copy counts
    /// as done, so a profile never ends up with a key for another server.
    pub fn open_or_import(
        data_dir: &Path,
        legacy_data_dir: &Path,
        import_key: &dyn Fn(&str) -> Result<bool, String>,
    ) -> Result<(Self, bool), StorageError> {
        fs::create_dir_all(data_dir)?;
        let imported = Self::import(
            &legacy_data_dir.join(LEGACY_DB_FILE),
            &data_dir.join(DB_FILE),
            import_key,
        )?;
        Ok((Self::open(data_dir)?, imported))
    }

    /// The file that `open_or_import` reads first.
    pub fn file_to_open(data_dir: &Path, legacy_data_dir: &Path) -> PathBuf {
        let (current, legacy) = (data_dir.join(DB_FILE), legacy_data_dir.join(LEGACY_DB_FILE));
        if !current.exists() && legacy.exists() {
            legacy
        } else {
            current
        }
    }

    fn import(
        legacy: &Path,
        db_path: &Path,
        import_key: &dyn Fn(&str) -> Result<bool, String>,
    ) -> Result<bool, StorageError> {
        if db_path.exists() {
            Self::remove_unfinished_imports(db_path);
            return Ok(false);
        }
        if !legacy.exists() {
            return Ok(false);
        }
        // Built next to the final file and then renamed, so a crash cannot leave half a database
        let partial = db_path.with_file_name(format!("{IMPORT_PREFIX}{}", Uuid::new_v4()));
        let result = Self::copy_database(legacy, &partial, import_key)
            .and_then(|()| fs::rename(&partial, db_path).map_err(Into::into));
        if let Err(err) = result {
            let _ = fs::remove_file(&partial);
            // Another window may have imported it in the meantime
            return if db_path.exists() {
                Ok(false)
            } else {
                Err(err)
            };
        }
        Ok(true)
    }

    /// A crash can leave one behind, and it may hold output that later schema versions erase.
    fn remove_unfinished_imports(db_path: &Path) {
        let Some(files) = db_path.parent().and_then(|dir| fs::read_dir(dir).ok()) else {
            return;
        };
        for file in files.flatten() {
            if file
                .file_name()
                .to_string_lossy()
                .starts_with(IMPORT_PREFIX)
            {
                let _ = fs::remove_file(file.path());
            }
        }
    }

    fn profiles_with_key(conn: &Connection) -> rusqlite::Result<Vec<(String, String)>> {
        if !conn.table_exists(None, "ai_profiles")? {
            return Ok(Vec::new());
        }
        conn.prepare("SELECT id, base_url FROM ai_profiles WHERE has_api_key = 1 ORDER BY id")?
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect()
    }

    fn copy_database(
        from: &Path,
        to: &Path,
        import_key: &dyn Fn(&str) -> Result<bool, String>,
    ) -> Result<(), StorageError> {
        let source = Connection::open_with_flags(
            from,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        source.busy_timeout(Duration::from_secs(2))?;
        let mut target = Connection::open(to)?;
        // All in one step, because retrying a locked source has no time limit
        if Backup::new(&source, &mut target)?.step(-1)? != StepResult::Done {
            return Err(StorageError::LegacyLocked);
        }
        let profiles = Self::profiles_with_key(&target)?;
        for (id, _) in &profiles {
            if !import_key(id).map_err(StorageError::KeyImport)? {
                target.execute(
                    "UPDATE ai_profiles SET has_api_key = 0, key_last4 = NULL, key_updated_at = NULL WHERE id = ?1",
                    [id],
                )?;
            }
        }
        target.close().map_err(|(_, err)| err)?;
        // The old app may be open and have moved a profile to another server in the meantime
        if Self::profiles_with_key(&source)? != profiles {
            return Err(StorageError::LegacyChanged);
        }
        Ok(())
    }

    pub fn open(data_dir: &Path) -> Result<Self, StorageError> {
        fs::create_dir_all(data_dir)?;
        let db_path = data_dir.join(DB_FILE);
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
        if current < 1 {
            conn.execute_batch(
                "BEGIN IMMEDIATE;
                 CREATE TABLE IF NOT EXISTS preferences (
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
                PRAGMA user_version = 1;
                COMMIT;",
            )?;
        }
        let after_v1: i32 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if after_v1 < 2 {
            // Schema v2: optional AI provider metadata (NO api_key column) + per-context egress policies
            conn.execute_batch(
                "BEGIN IMMEDIATE;
                 CREATE TABLE IF NOT EXISTS ai_profiles (
                    id TEXT PRIMARY KEY,
                    name TEXT NOT NULL,
                    preset TEXT NOT NULL,
                    base_url TEXT NOT NULL,
                    endpoint_class TEXT NOT NULL,
                    model TEXT NOT NULL,
                    auth_mode_json TEXT NOT NULL,
                    proxy_mode_json TEXT NOT NULL,
                    structured_output_mode TEXT NOT NULL,
                    ca_cert_path TEXT,
                    allow_insecure_lan_http INTEGER NOT NULL DEFAULT 0,
                    first_byte_timeout_secs INTEGER NOT NULL DEFAULT 30,
                    max_output_tokens INTEGER NOT NULL DEFAULT 1536,
                    temperature REAL NOT NULL DEFAULT 0.15,
                    is_default INTEGER NOT NULL DEFAULT 0,
                    has_api_key INTEGER NOT NULL DEFAULT 0,
                    key_last4 TEXT,
                    key_updated_at TEXT,
                    created_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL
                );
                CREATE UNIQUE INDEX IF NOT EXISTS idx_ai_profiles_single_default
                    ON ai_profiles (is_default) WHERE is_default = 1;
                CREATE TABLE IF NOT EXISTS ai_context_policies (
                    context_id TEXT PRIMARY KEY,
                    policy TEXT NOT NULL,
                    scrub_network_and_pii_override INTEGER,
                    updated_at TEXT NOT NULL
                );
                PRAGMA user_version = 2;
                COMMIT;",
            )?;
        }
        Self::add_ai_details_column(conn)?;
        let after_v2: i32 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        // From here a failure must not stop the app from opening its database. The next start
        // tries again.
        if after_v2 < 3 {
            let _ = Self::erase_saved_exec_output(conn);
        }
        let after_v3: i32 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if after_v3 == 3 {
            let _ = Self::raise_default_output_limit(conn);
        }
        Ok(())
    }

    /// Not tied to a schema version, because the later steps may be left for the next start and
    /// every read and write of the table needs this column.
    fn add_ai_details_column(conn: &Connection) -> rusqlite::Result<()> {
        let exists = || conn.column_exists(None, "session_activity", "ai_json");
        if exists()? {
            return Ok(());
        }
        // Another process may add it at the same time
        let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
        if !exists()? {
            tx.execute_batch("ALTER TABLE session_activity ADD COLUMN ai_json TEXT")?;
        }
        tx.commit()
    }

    /// Schema v4: 1536 was the default output limit and could not be edited, so nobody chose it.
    fn raise_default_output_limit(conn: &Connection) -> rusqlite::Result<()> {
        let tx = conn.unchecked_transaction()?;
        tx.execute(
            "UPDATE ai_profiles SET max_output_tokens = ?1 WHERE max_output_tokens = 1536",
            [DEFAULT_MAX_OUTPUT_TOKENS],
        )?;
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        tx.commit()
    }

    /// Schema v3: older versions saved failed exec output after the first line of `error_message`.
    /// SQLite keeps old text in free pages and the WAL, so this rebuilds the file as well.
    fn erase_saved_exec_output(conn: &Connection) -> rusqlite::Result<()> {
        conn.execute(
            "UPDATE session_activity
             SET error_message = substr(error_message, 1, instr(error_message, char(10)) - 1)
             WHERE action = 'Exec' AND instr(error_message, char(10)) > 0",
            [],
        )?;
        conn.execute_batch("VACUUM")?;
        let busy: i32 = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))?;
        if busy == 0 {
            conn.pragma_update(None, "user_version", 3)?;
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

    /// Whether the user turned on live GPU data for a cluster.
    pub fn gpu_live_enabled(&self, context_id: &str) -> Result<bool, StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::LockPoisoned)?;
        let mut stmt = conn.prepare("SELECT 1 FROM preferences WHERE key = ?1")?;
        Ok(stmt.exists([format!("gpu_live:{context_id}")])?)
    }

    pub fn set_gpu_live_enabled(&self, context_id: &str, on: bool) -> Result<(), StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::LockPoisoned)?;
        let key = format!("gpu_live:{context_id}");
        if on {
            conn.execute(
                "INSERT OR REPLACE INTO preferences (key, value_json, updated_at)
                 VALUES (?1, 'true', ?2)",
                params![key, Utc::now().to_rfc3339()],
            )?;
        } else {
            conn.execute("DELETE FROM preferences WHERE key = ?1", [key])?;
        }
        Ok(())
    }

    pub fn load_ai_settings(&self) -> Result<AiSettings, StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::LockPoisoned)?;
        let mut stmt =
            conn.prepare("SELECT value_json FROM preferences WHERE key = 'ai_settings'")?;
        let mut rows = stmt.query([])?;
        if let Some(row) = rows.next()? {
            let json: String = row.get(0)?;
            Ok(serde_json::from_str(&json)?)
        } else {
            Ok(AiSettings::default())
        }
    }

    pub fn save_ai_settings(&self, settings: &AiSettings) -> Result<(), StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::LockPoisoned)?;
        let json = serde_json::to_string(settings)?;
        conn.execute(
            "INSERT INTO preferences (key, value_json, updated_at)
             VALUES ('ai_settings', ?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json, updated_at = excluded.updated_at",
            params![json, Utc::now().to_rfc3339()],
        )?;
        Ok(())
    }

    pub fn list_ai_profiles(&self) -> Result<Vec<AiProviderProfile>, StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::LockPoisoned)?;
        let mut stmt = conn.prepare(
            "SELECT id, name, preset, base_url, endpoint_class, model, auth_mode_json, proxy_mode_json,
                    structured_output_mode, ca_cert_path, allow_insecure_lan_http, first_byte_timeout_secs,
                    max_output_tokens, temperature, is_default, has_api_key, key_last4, key_updated_at,
                    created_at, updated_at
             FROM ai_profiles
             ORDER BY is_default DESC, name ASC",
        )?;
        let mut rows = stmt.query([])?;
        let mut out = Vec::new();
        while let Some(row) = rows.next()? {
            out.push(row_to_ai_profile(row)?);
        }
        Ok(out)
    }

    pub fn get_ai_profile(&self, profile_id: &str) -> Result<Option<AiProviderProfile>, StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::LockPoisoned)?;
        let mut stmt = conn.prepare(
            "SELECT id, name, preset, base_url, endpoint_class, model, auth_mode_json, proxy_mode_json,
                    structured_output_mode, ca_cert_path, allow_insecure_lan_http, first_byte_timeout_secs,
                    max_output_tokens, temperature, is_default, has_api_key, key_last4, key_updated_at,
                    created_at, updated_at
             FROM ai_profiles WHERE id = ?1",
        )?;
        let mut rows = stmt.query(params![profile_id])?;
        if let Some(row) = rows.next()? {
            Ok(Some(row_to_ai_profile(row)?))
        } else {
            Ok(None)
        }
    }

    pub fn upsert_ai_profile(&self, profile: &AiProviderProfile) -> Result<(), StorageError> {
        let mut conn = self.conn.lock().map_err(|_| StorageError::LockPoisoned)?;
        let tx = conn.transaction()?;
        if profile.is_default {
            tx.execute(
                "UPDATE ai_profiles SET is_default = 0 WHERE id != ?1 AND is_default = 1",
                params![profile.id],
            )?;
        }
        tx.execute(
            "INSERT INTO ai_profiles (
                id, name, preset, base_url, endpoint_class, model, auth_mode_json, proxy_mode_json,
                structured_output_mode, ca_cert_path, allow_insecure_lan_http, first_byte_timeout_secs,
                max_output_tokens, temperature, is_default, has_api_key, key_last4, key_updated_at,
                created_at, updated_at
             ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8,
                ?9, ?10, ?11, ?12,
                ?13, ?14, ?15, ?16, ?17, ?18,
                ?19, ?20
             )
             ON CONFLICT(id) DO UPDATE SET
                name = excluded.name,
                preset = excluded.preset,
                base_url = excluded.base_url,
                endpoint_class = excluded.endpoint_class,
                model = excluded.model,
                auth_mode_json = excluded.auth_mode_json,
                proxy_mode_json = excluded.proxy_mode_json,
                structured_output_mode = excluded.structured_output_mode,
                ca_cert_path = excluded.ca_cert_path,
                allow_insecure_lan_http = excluded.allow_insecure_lan_http,
                first_byte_timeout_secs = excluded.first_byte_timeout_secs,
                max_output_tokens = excluded.max_output_tokens,
                temperature = excluded.temperature,
                is_default = excluded.is_default,
                has_api_key = excluded.has_api_key,
                key_last4 = excluded.key_last4,
                key_updated_at = excluded.key_updated_at,
                updated_at = excluded.updated_at",
            params![
                profile.id,
                profile.name,
                serde_json::to_string(&profile.preset)?,
                profile.base_url,
                serde_json::to_string(&profile.endpoint_class)?,
                profile.model,
                serde_json::to_string(&profile.auth_mode)?,
                serde_json::to_string(&profile.proxy_mode)?,
                serde_json::to_string(&profile.structured_output_mode)?,
                profile.ca_cert_path,
                i32::from(profile.allow_insecure_lan_http),
                profile.first_byte_timeout_secs as i64,
                i64::from(profile.max_output_tokens),
                f64::from(profile.temperature),
                i32::from(profile.is_default),
                i32::from(profile.has_api_key),
                profile.key_last4,
                profile.key_updated_at.map(|dt| dt.to_rfc3339()),
                profile.created_at.to_rfc3339(),
                profile.updated_at.to_rfc3339(),
            ],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn update_ai_profile_key_metadata(
        &self,
        profile_id: &str,
        has_api_key: bool,
        key_last4: Option<&str>,
        key_updated_at: Option<DateTime<Utc>>,
    ) -> Result<(), StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::LockPoisoned)?;
        conn.execute(
            "UPDATE ai_profiles
             SET has_api_key = ?2, key_last4 = ?3, key_updated_at = ?4, updated_at = ?5
             WHERE id = ?1",
            params![
                profile_id,
                i32::from(has_api_key),
                key_last4,
                key_updated_at.map(|dt| dt.to_rfc3339()),
                Utc::now().to_rfc3339(),
            ],
        )?;
        Ok(())
    }

    pub fn delete_ai_profile(&self, profile_id: &str) -> Result<(), StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::LockPoisoned)?;
        conn.execute("DELETE FROM ai_profiles WHERE id = ?1", params![profile_id])?;
        Ok(())
    }

    pub fn list_ai_context_policies(&self) -> Result<Vec<AiContextPolicyEntry>, StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::LockPoisoned)?;
        let mut stmt = conn.prepare(
            "SELECT context_id, policy, scrub_network_and_pii_override, updated_at
             FROM ai_context_policies ORDER BY context_id ASC",
        )?;
        let mut rows = stmt.query([])?;
        let mut out = Vec::new();
        while let Some(row) = rows.next()? {
            let ctx: String = row.get(0)?;
            let pol_str: String = row.get(1)?;
            let scrub_int: Option<i32> = row.get(2)?;
            let updated_str: String = row.get(3)?;
            let policy: AiContextEgressPolicy =
                serde_json::from_str(&pol_str).unwrap_or(AiContextEgressPolicy::Ask);
            out.push(AiContextPolicyEntry {
                context_id: ContextId::new(ctx),
                policy,
                scrub_network_and_pii_override: scrub_int.map(|v| v != 0),
                updated_at: DateTime::parse_from_rfc3339(&updated_str)
                    .map(|dt| dt.with_timezone(&Utc))
                    .unwrap_or_else(|_| Utc::now()),
            });
        }
        Ok(out)
    }

    pub fn set_ai_context_policy(&self, entry: &AiContextPolicyEntry) -> Result<(), StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::LockPoisoned)?;
        conn.execute(
            "INSERT INTO ai_context_policies (context_id, policy, scrub_network_and_pii_override, updated_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(context_id) DO UPDATE SET
                policy = excluded.policy,
                scrub_network_and_pii_override = excluded.scrub_network_and_pii_override,
                updated_at = excluded.updated_at",
            params![
                entry.context_id.as_str(),
                serde_json::to_string(&entry.policy)?,
                entry.scrub_network_and_pii_override.map(i32::from),
                entry.updated_at.to_rfc3339(),
            ],
        )?;
        Ok(())
    }

    pub fn record_activity(&self, entry: &ActivityEntry) -> Result<(), StorageError> {
        let conn = self.conn.lock().map_err(|_| StorageError::LockPoisoned)?;
        let safe_summary = redact_text(&entry.summary);
        let safe_error = entry.error_message.as_deref().map(redact_text);
        let ai_json = entry
            .ai
            .as_ref()
            .map(|ai| {
                serde_json::to_string(&AiRequestDetails {
                    profile_name: redact_text(&ai.profile_name),
                    model: redact_text(&ai.model),
                    ..ai.clone()
                })
            })
            .transpose()?;
        conn.execute(
            "INSERT OR REPLACE INTO session_activity
             (id, timestamp, context_id, namespace, kind, name, action, summary, outcome, error_message, correlation_id, ai_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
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
                ai_json,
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
                "SELECT id, timestamp, context_id, namespace, kind, name, action, summary, outcome, error_message, correlation_id, ai_json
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
                "SELECT id, timestamp, context_id, namespace, kind, name, action, summary, outcome, error_message, correlation_id, ai_json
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

fn row_to_ai_profile(row: &rusqlite::Row<'_>) -> Result<AiProviderProfile, StorageError> {
    let preset_json: String = row.get(2)?;
    let class_json: String = row.get(4)?;
    let auth_json: String = row.get(6)?;
    let proxy_json: String = row.get(7)?;
    let struct_json: String = row.get(8)?;
    let key_updated_str: Option<String> = row.get(17)?;
    let created_str: String = row.get(18)?;
    let updated_str: String = row.get(19)?;

    Ok(AiProviderProfile {
        id: row.get(0)?,
        name: row.get(1)?,
        preset: serde_json::from_str(&preset_json).unwrap_or(AiProviderPreset::Custom),
        base_url: row.get(3)?,
        endpoint_class: serde_json::from_str(&class_json).unwrap_or(AiEndpointClass::Loopback),
        model: row.get(5)?,
        auth_mode: serde_json::from_str(&auth_json).unwrap_or(AiAuthMode::None),
        proxy_mode: serde_json::from_str(&proxy_json).unwrap_or(AiProxyMode::System),
        structured_output_mode: serde_json::from_str(&struct_json)
            .unwrap_or(AiStructuredOutputMode::Auto),
        ca_cert_path: row.get(9)?,
        allow_insecure_lan_http: row.get::<_, i32>(10)? != 0,
        first_byte_timeout_secs: row.get::<_, i64>(11)?.clamp(5, 180) as u64,
        max_output_tokens: row.get::<_, i64>(12)?.clamp(128, 32768) as u32,
        temperature: row.get::<_, f64>(13)? as f32,
        is_default: row.get::<_, i32>(14)? != 0,
        has_api_key: row.get::<_, i32>(15)? != 0,
        key_last4: row.get(16)?,
        key_updated_at: key_updated_str.and_then(|s| {
            DateTime::parse_from_rfc3339(&s)
                .map(|dt| dt.with_timezone(&Utc))
                .ok()
        }),
        created_at: DateTime::parse_from_rfc3339(&created_str)
            .map(|dt| dt.with_timezone(&Utc))
            .unwrap_or_else(|_| Utc::now()),
        updated_at: DateTime::parse_from_rfc3339(&updated_str)
            .map(|dt| dt.with_timezone(&Utc))
            .unwrap_or_else(|_| Utc::now()),
    })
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
        ai: row
            .get::<_, Option<String>>(11)?
            .and_then(|json| serde_json::from_str(&json).ok()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_from_before_the_rename_is_copied_once_and_left_in_place() {
        let root = std::env::temp_dir().join(format!("wackops-import-{}", Uuid::new_v4()));
        let (old_dir, new_dir) = (root.join("old"), root.join("new"));
        fs::create_dir_all(&old_dir).unwrap();
        let legacy = old_dir.join(LEGACY_DB_FILE);
        let with_zoom = |zoom_percent| UserPreferences {
            zoom_percent,
            ..Default::default()
        };

        // The old app is still open, so its last changes are only in the write-ahead log
        let old_app = AppStorage::open(&root.join("made-by-old-app")).unwrap();
        old_app.save_preferences(&with_zoom(130)).unwrap();
        old_app
            .conn
            .lock()
            .unwrap()
            .execute("VACUUM INTO ?1", [legacy.to_str().unwrap()])
            .unwrap();
        let old_app = Connection::open(&legacy).unwrap();
        old_app
            .execute_batch(
                "PRAGMA journal_mode = WAL;
                 UPDATE preferences SET value_json = replace(value_json, '130', '140');",
            )
            .unwrap();
        assert!(old_dir.join("isakoso.db-wal").metadata().unwrap().len() > 0);

        let (store, imported) =
            AppStorage::open_or_import(&new_dir, &old_dir, &|_| Ok(true)).unwrap();
        assert!(imported);
        assert_eq!(store.load_preferences().unwrap().zoom_percent, 140);
        store.save_preferences(&with_zoom(90)).unwrap();
        store.set_gpu_live_enabled("prod", true).unwrap();
        store.set_gpu_live_enabled("prod", true).unwrap();
        drop(store);

        let (store, imported) =
            AppStorage::open_or_import(&new_dir, &old_dir, &|_| Ok(true)).unwrap();
        assert!(!imported, "newer data must not be replaced");
        assert!(store.gpu_live_enabled("prod").unwrap());
        assert!(!store.gpu_live_enabled("other").unwrap());
        store.set_gpu_live_enabled("prod", false).unwrap();
        assert!(!store.gpu_live_enabled("prod").unwrap());
        assert_eq!(store.load_preferences().unwrap().zoom_percent, 90);
        drop(store);

        let kept: String = old_app
            .query_row("SELECT value_json FROM preferences", [], |row| row.get(0))
            .unwrap();
        assert!(kept.contains("140"), "{kept}");
        let leftovers = fs::read_dir(&new_dir)
            .unwrap()
            .filter(|f| {
                let name = f.as_ref().unwrap().file_name();
                name.to_string_lossy().contains("import-")
            })
            .count();
        assert_eq!(leftovers, 0);
        drop(old_app);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_copy_only_counts_with_the_right_keys() {
        let root = std::env::temp_dir().join(format!("wackops-import-{}", Uuid::new_v4()));
        let (old_dir, new_dir) = (root.join("old"), root.join("new"));
        drop(AppStorage::open(&old_dir).unwrap());
        let legacy = old_dir.join(LEGACY_DB_FILE);
        fs::rename(old_dir.join(DB_FILE), &legacy).unwrap();
        let old_app = Connection::open(&legacy).unwrap();
        old_app
            .execute_batch(
                "INSERT INTO ai_profiles (id, name, preset, base_url, endpoint_class, model,
                    auth_mode_json, proxy_mode_json, structured_output_mode, has_api_key,
                    created_at, updated_at)
                 VALUES ('keyed', '', '', 'https://a', '', '', '', '', '', 1, '', ''),
                        ('lost-key', '', '', 'https://a', '', '', '', '', '', 1, '', ''),
                        ('no-key', '', '', 'https://a', '', '', '', '', '', 0, '', '');",
            )
            .unwrap();
        let files = || fs::read_dir(&new_dir).unwrap().count();

        let fails = |_: &str| Err("locked".to_string());
        assert!(AppStorage::open_or_import(&new_dir, &old_dir, &fails).is_err());
        assert_eq!(files(), 0, "the next start must try again");

        let moved_meanwhile = |_: &str| {
            old_app
                .execute("UPDATE ai_profiles SET base_url = 'https://b'", [])
                .unwrap();
            Ok(true)
        };
        assert!(AppStorage::open_or_import(&new_dir, &old_dir, &moved_meanwhile).is_err());
        assert_eq!(files(), 0);

        let keys = Mutex::new(Vec::new());
        let import = |id: &str| {
            assert!(!new_dir.join(DB_FILE).exists(), "keys come first");
            keys.lock().unwrap().push(id.to_string());
            Ok(id == "keyed")
        };
        for _ in 0..2 {
            AppStorage::open_or_import(&new_dir, &old_dir, &import).unwrap();
        }
        assert_eq!(*keys.lock().unwrap(), ["keyed", "lost-key"]);
        let copy = Connection::open(new_dir.join(DB_FILE)).unwrap();
        let with_key = AppStorage::profiles_with_key(&copy).unwrap();
        assert_eq!(with_key, [("keyed".into(), "https://b".into())]);
        drop(copy);
        drop(old_app);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_failed_copy_is_tried_again_at_the_next_start() {
        let root = std::env::temp_dir().join(format!("wackops-import-{}", Uuid::new_v4()));
        let (old_dir, new_dir) = (root.join("old"), root.join("new"));
        fs::create_dir_all(&old_dir).unwrap();
        let files = || fs::read_dir(&new_dir).unwrap().count();
        let legacy = Connection::open(old_dir.join(LEGACY_DB_FILE)).unwrap();
        legacy
            .execute_batch("CREATE TABLE t (x); BEGIN EXCLUSIVE;")
            .unwrap();
        // Another program keeps it locked: this must end, because there is no window yet
        assert!(AppStorage::open_or_import(&new_dir, &old_dir, &|_| Ok(true)).is_err());
        assert_eq!(files(), 0);

        legacy.execute_batch("COMMIT").unwrap();
        assert!(
            AppStorage::open_or_import(&new_dir, &old_dir, &|_| Ok(true))
                .unwrap()
                .1
        );

        // Left behind by a crash
        let partial = new_dir.join(format!("{IMPORT_PREFIX}1"));
        fs::write(&partial, "x").unwrap();
        assert!(
            !AppStorage::open_or_import(&new_dir, &old_dir, &|_| Ok(true))
                .unwrap()
                .1
        );
        assert!(!partial.exists());
        let _ = fs::remove_dir_all(&root);
    }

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
            ai: None,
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
    fn ai_details_are_kept_and_older_rows_still_load() {
        let tmp = std::env::temp_dir().join(format!("wackops-ai-details-{}", Uuid::new_v4()));
        {
            let store = AppStorage::open(&tmp).unwrap();
            let conn = store.conn.lock().unwrap();
            // As an older version left it, with a later step still to do
            conn.execute_batch(
                "ALTER TABLE session_activity DROP COLUMN ai_json;
                 INSERT INTO session_activity VALUES ('old', '2026-01-01T00:00:00Z', 'ctx-a', NULL,
                    'AiAssistant', 'host', 'Question', 'summary', 'succeeded', NULL, 'corr');
                 PRAGMA user_version = 2;",
            )
            .unwrap();
        }
        let store = AppStorage::open(&tmp).unwrap();
        let mut entry = store.list_activity(None, 10).unwrap().remove(0);
        assert!(entry.ai.is_none());

        entry.id = "new".into();
        entry.timestamp = Utc::now();
        entry.ai = Some(AiRequestDetails {
            target: Some("Pod/api-0".into()),
            profile_name: "Local token=my-leaked-token-999".into(),
            model: "qwen2.5:14b".into(),
            endpoint_class: AiEndpointClass::Loopback,
            egress_policy: AiContextEgressPolicy::Ask,
            pseudonymized: false,
            attachment_kinds: vec!["summary".into(), "logs".into()],
            context_bytes: 11_537,
            redactions: 7,
            duration_ms: 7900,
            end: None,
            usage: None,
            citations: None,
        });
        store.record_activity(&entry).unwrap();
        drop(store);

        let store = AppStorage::open(&tmp).unwrap();
        let rows = store.list_activity(Some("ctx-a"), 10).unwrap();
        let ai = rows[0].ai.as_ref().unwrap();
        assert_eq!(ai.attachment_kinds, ["summary", "logs"]);
        assert_eq!((ai.model.as_str(), ai.duration_ms), ("qwen2.5:14b", 7900));
        assert!(!ai.profile_name.contains("my-leaked-token-999"));
        assert!(rows[1].ai.is_none());
        drop(store);
        let _ = fs::remove_dir_all(&tmp);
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

    #[test]
    fn migrates_v1_database_idempotently_with_no_api_key_column() {
        let tmp = std::env::temp_dir().join(format!("wackops-sqlv2-{}", Uuid::new_v4()));
        fs::create_dir_all(&tmp).unwrap();
        let db_path = tmp.join(DB_FILE);
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE preferences (key TEXT PRIMARY KEY, value_json TEXT NOT NULL, updated_at TEXT NOT NULL);
                 INSERT INTO preferences (key, value_json, updated_at) VALUES ('default', '{\"theme\":\"dark\",\"density\":\"compact\",\"writeModeTimeoutMinutes\":15,\"reducedMotion\":false,\"autoRefreshSeconds\":30,\"zoomPercent\":120,\"extraKubeconfigPaths\":[]}', '2026-12-30T00:00:00Z');
                 CREATE TABLE session_activity (id TEXT PRIMARY KEY, action TEXT NOT NULL, error_message TEXT);
                 PRAGMA user_version = 1;",
            )
            .unwrap();
        }

        // First open upgrades v1 to the current version
        let store = AppStorage::open(&tmp).unwrap();
        assert_eq!(store.load_preferences().unwrap().theme, "dark");
        assert!(!store.load_ai_settings().unwrap().enabled);

        {
            let conn = store.conn.lock().unwrap();
            let ver: i32 = conn
                .query_row("PRAGMA user_version", [], |r| r.get(0))
                .unwrap();
            assert_eq!(ver, SCHEMA_VERSION);

            let mut stmt = conn.prepare("PRAGMA table_info(ai_profiles)").unwrap();
            let cols: Vec<String> = stmt
                .query_map([], |r| r.get::<_, String>(1))
                .unwrap()
                .filter_map(Result::ok)
                .collect();
            assert!(cols.contains(&"has_api_key".to_string()));
            assert!(!cols.contains(&"api_key".to_string()));
        }
        drop(store);

        // Second open is strictly idempotent
        let store2 = AppStorage::open(&tmp).unwrap();
        assert_eq!(store2.load_preferences().unwrap().zoom_percent, 120);
        drop(store2);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn upgrade_erases_exec_output_saved_by_older_versions() {
        let tmp = std::env::temp_dir().join(format!("wackops-sqlv3-{}", Uuid::new_v4()));
        let entry = |id: &str, action: &str, error: &str| ActivityEntry {
            id: id.into(),
            timestamp: Utc::now(),
            context_id: "ctx-a".into(),
            namespace: Some("payments".into()),
            kind: "Pod".into(),
            name: "api-0".into(),
            action: action.into(),
            summary: "summary".into(),
            outcome: "failed".into(),
            error_message: Some(error.into()),
            correlation_id: "corr-1".into(),
            ai: None,
        };
        {
            let store = AppStorage::open(&tmp).unwrap();
            let output = "exit status 3\ncustomer row 4471";
            for id in ["exec", "gone"] {
                store.record_activity(&entry(id, "Exec", output)).unwrap();
            }
            store
                .record_activity(&entry("apply", "Apply YAML", "line one\nline two"))
                .unwrap();
            let conn = store.conn.lock().unwrap();
            conn.execute_batch(
                "DELETE FROM session_activity WHERE id = 'gone'; PRAGMA user_version = 2;",
            )
            .unwrap();
        }

        let store = AppStorage::open(&tmp).unwrap();
        let rows = store.list_activity(None, 10).unwrap();
        let error_of = |id: &str| {
            rows.iter()
                .find(|r| r.id == id)
                .and_then(|r| r.error_message.clone())
        };
        assert_eq!(error_of("exec").as_deref(), Some("exit status 3"));
        assert_eq!(error_of("apply").as_deref(), Some("line one\nline two"));
        for file in fs::read_dir(&tmp).unwrap() {
            let path = file.unwrap().path();
            let bytes = fs::read(&path).unwrap();
            assert!(
                !bytes.windows(17).any(|w| w == b"customer row 4471"),
                "exec output left in {}",
                path.display()
            );
        }
        drop(store);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn upgrade_raises_only_the_old_default_output_limit() {
        let tmp = std::env::temp_dir().join(format!("wackops-sqlv4-{}", Uuid::new_v4()));
        let set_limits = |version: &str| {
            let store = AppStorage::open(&tmp).unwrap();
            let conn = store.conn.lock().unwrap();
            conn.execute_batch(&format!(
                "DELETE FROM ai_profiles;
                 INSERT INTO ai_profiles (id, name, preset, base_url, endpoint_class, model,
                    auth_mode_json, proxy_mode_json, structured_output_mode, max_output_tokens,
                    created_at, updated_at)
                 VALUES ('old', '', '', '', '', '', '', '', '', 1536, '', ''),
                        ('own', '', '', '', '', '', '', '', '', 2048, '', '');
                 {version}"
            ))
            .unwrap();
        };
        let limits = || -> Vec<i64> {
            let store = AppStorage::open(&tmp).unwrap();
            let conn = store.conn.lock().unwrap();
            let mut stmt = conn
                .prepare("SELECT max_output_tokens FROM ai_profiles ORDER BY id")
                .unwrap();
            let rows = stmt.query_map([], |r| r.get(0)).unwrap();
            rows.map(Result::unwrap).collect()
        };

        set_limits("PRAGMA user_version = 3;");
        assert_eq!(limits(), [4096, 2048]);
        // Once it can be edited, 1536 is a choice and must be kept.
        set_limits("");
        assert_eq!(limits(), [1536, 2048]);
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn ai_settings_profiles_and_context_policies_round_trip() {
        let store = AppStorage::open_in_memory().unwrap();
        let mut settings = store.load_ai_settings().unwrap();
        assert!(!settings.enabled && settings.scrub_network_and_pii);
        let partial: AiSettings = serde_json::from_str("{}").unwrap();
        assert!(partial.scrub_network_and_pii);
        settings.enabled = true;
        settings.scrub_network_and_pii = false;
        store.save_ai_settings(&settings).unwrap();
        let loaded_s = store.load_ai_settings().unwrap();
        assert!(loaded_s.enabled);
        assert!(!loaded_s.scrub_network_and_pii);

        let now = Utc::now();
        let p1 = AiProviderProfile {
            id: "prof-1".into(),
            name: "Local Ollama".into(),
            preset: AiProviderPreset::Ollama,
            base_url: "http://127.0.0.1:11434/v1".into(),
            endpoint_class: AiEndpointClass::Loopback,
            model: "qwen2.5:14b".into(),
            auth_mode: AiAuthMode::None,
            proxy_mode: AiProxyMode::Direct,
            structured_output_mode: AiStructuredOutputMode::Auto,
            ca_cert_path: None,
            allow_insecure_lan_http: false,
            first_byte_timeout_secs: 60,
            max_output_tokens: 1536,
            temperature: 0.15,
            is_default: true,
            has_api_key: false,
            key_last4: None,
            key_updated_at: None,
            created_at: now,
            updated_at: now,
        };
        let p2 = AiProviderProfile {
            id: "prof-2".into(),
            name: "OpenAI".into(),
            preset: AiProviderPreset::OpenAi,
            base_url: "https://api.openai.com/v1".into(),
            endpoint_class: AiEndpointClass::PublicCloud,
            model: "gpt-4.1-mini".into(),
            auth_mode: AiAuthMode::Bearer,
            proxy_mode: AiProxyMode::System,
            structured_output_mode: AiStructuredOutputMode::JsonSchema,
            ca_cert_path: None,
            allow_insecure_lan_http: false,
            first_byte_timeout_secs: 30,
            max_output_tokens: 2048,
            temperature: 0.1,
            is_default: true,
            has_api_key: true,
            key_last4: Some("abcd".into()),
            key_updated_at: Some(now),
            created_at: now,
            updated_at: now,
        };
        store.upsert_ai_profile(&p1).unwrap();
        store.upsert_ai_profile(&p2).unwrap();
        let profiles = store.list_ai_profiles().unwrap();
        assert_eq!(profiles.len(), 2);
        assert_eq!(profiles[0].id, "prof-2");
        assert!(profiles[0].is_default);
        assert!(!profiles[1].is_default);

        store
            .set_ai_context_policy(&AiContextPolicyEntry {
                context_id: ContextId::new("prod-cluster"),
                policy: AiContextEgressPolicy::Block,
                scrub_network_and_pii_override: Some(true),
                updated_at: now,
            })
            .unwrap();
        let policies = store.list_ai_context_policies().unwrap();
        assert_eq!(policies.len(), 1);
        assert_eq!(policies[0].policy, AiContextEgressPolicy::Block);
        assert_eq!(policies[0].scrub_network_and_pii_override, Some(true));
    }
}
