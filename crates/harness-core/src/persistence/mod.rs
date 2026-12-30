use std::path::Path;
use std::sync::Mutex;

use chrono::Utc;
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};

use crate::error::{HarnessError, Result};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionRecord {
    pub id: String,
    pub task: String,
    pub profile: String,
    pub model: String,
    pub soul_id: Option<String>,
    pub messages_json: String,
    pub usage_json: String,
    pub created_at: String,
    pub ended_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryRecord {
    pub key: String,
    pub value: String,
    pub scope: String,
    pub updated_at: String,
}

/// Local SQLite persistence store (`rusqlite` bundled — zero system library dependencies).
/// Uses WAL journal mode and FTS5 for fast offline full-text memory search.
pub struct SqliteStore {
    conn: Mutex<Connection>,
}

impl SqliteStore {
    /// Open or create a persistent SQLite database at `path`.
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        let store = Self {
            conn: Mutex::new(conn),
        };
        store.initialize()?;
        Ok(store)
    }

    /// Create an ephemeral in-memory SQLite store (useful for tests or `--ephemeral` runs).
    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        let store = Self {
            conn: Mutex::new(conn),
        };
        store.initialize()?;
        Ok(store)
    }

    fn initialize(&self) -> Result<()> {
        let conn = self.lock()?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;

        conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS sessions (
                id TEXT PRIMARY KEY,
                task TEXT NOT NULL,
                profile TEXT NOT NULL,
                model TEXT NOT NULL,
                soul_id TEXT,
                messages_json TEXT NOT NULL,
                usage_json TEXT NOT NULL,
                created_at TEXT NOT NULL,
                ended_at TEXT
            );

            CREATE TABLE IF NOT EXISTS memory (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                key TEXT NOT NULL,
                value TEXT NOT NULL,
                scope TEXT NOT NULL DEFAULT 'global',
                updated_at TEXT NOT NULL,
                UNIQUE(key, scope)
            );

            CREATE VIRTUAL TABLE IF NOT EXISTS memory_fts USING fts5(
                key,
                value,
                scope,
                content='memory',
                content_rowid='id'
            );

            CREATE TRIGGER IF NOT EXISTS memory_ai AFTER INSERT ON memory BEGIN
                INSERT INTO memory_fts(rowid, key, value, scope)
                VALUES (new.id, new.key, new.value, new.scope);
            END;

            CREATE TRIGGER IF NOT EXISTS memory_ad AFTER DELETE ON memory BEGIN
                INSERT INTO memory_fts(memory_fts, rowid, key, value, scope)
                VALUES ('delete', old.id, old.key, old.value, old.scope);
            END;

            CREATE TRIGGER IF NOT EXISTS memory_au AFTER UPDATE ON memory BEGIN
                INSERT INTO memory_fts(memory_fts, rowid, key, value, scope)
                VALUES ('delete', old.id, old.key, old.value, old.scope);
                INSERT INTO memory_fts(rowid, key, value, scope)
                VALUES (new.id, new.key, new.value, new.scope);
            END;

            CREATE TABLE IF NOT EXISTS events_log (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id TEXT NOT NULL,
                event_type TEXT NOT NULL,
                payload_json TEXT NOT NULL,
                timestamp TEXT NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_events_session ON events_log(session_id);
            "#,
        )?;
        Ok(())
    }

    fn lock(&self) -> Result<std::sync::MutexGuard<'_, Connection>> {
        self.conn
            .lock()
            .map_err(|e| HarnessError::Persistence(format!("SQLite mutex poisoned: {e}")))
    }

    pub fn save_session(&self, session: &SessionRecord) -> Result<()> {
        let conn = self.lock()?;
        conn.execute(
            r#"
            INSERT INTO sessions (id, task, profile, model, soul_id, messages_json, usage_json, created_at, ended_at)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
            ON CONFLICT(id) DO UPDATE SET
                messages_json = excluded.messages_json,
                usage_json = excluded.usage_json,
                ended_at = excluded.ended_at
            "#,
            params![
                session.id,
                session.task,
                session.profile,
                session.model,
                session.soul_id,
                session.messages_json,
                session.usage_json,
                session.created_at,
                session.ended_at,
            ],
        )?;
        Ok(())
    }

    pub fn list_sessions(&self, limit: usize) -> Result<Vec<SessionRecord>> {
        let conn = self.lock()?;
        let mut stmt = conn.prepare(
            "SELECT id, task, profile, model, soul_id, messages_json, usage_json, created_at, ended_at
             FROM sessions ORDER BY created_at DESC LIMIT ?1",
        )?;
        let rows = stmt
            .query_map(params![limit as i64], |row| {
                Ok(SessionRecord {
                    id: row.get(0)?,
                    task: row.get(1)?,
                    profile: row.get(2)?,
                    model: row.get(3)?,
                    soul_id: row.get(4)?,
                    messages_json: row.get(5)?,
                    usage_json: row.get(6)?,
                    created_at: row.get(7)?,
                    ended_at: row.get(8)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn set_memory(&self, key: &str, value: &str, scope: &str) -> Result<()> {
        let conn = self.lock()?;
        let now = Utc::now().to_rfc3339();
        conn.execute(
            r#"
            INSERT INTO memory (key, value, scope, updated_at)
            VALUES (?1, ?2, ?3, ?4)
            ON CONFLICT(key, scope) DO UPDATE SET
                value = excluded.value,
                updated_at = excluded.updated_at
            "#,
            params![key, value, scope, now],
        )?;
        Ok(())
    }

    pub fn search_memory(&self, query: &str, limit: usize) -> Result<Vec<MemoryRecord>> {
        let conn = self.lock()?;
        let trimmed = query.trim();

        if trimmed.is_empty() {
            let mut stmt = conn.prepare(
                "SELECT key, value, scope, updated_at FROM memory ORDER BY updated_at DESC LIMIT ?1",
            )?;
            let rows = stmt
                .query_map(params![limit as i64], |row| {
                    Ok(MemoryRecord {
                        key: row.get(0)?,
                        value: row.get(1)?,
                        scope: row.get(2)?,
                        updated_at: row.get(3)?,
                    })
                })?
                .collect::<std::result::Result<Vec<_>, _>>()?;
            return Ok(rows);
        }

        // Quote user tokens so FTS5 special characters (e.g. '-', ':') never cause syntax errors
        let safe_fts_query: String = trimmed
            .split_whitespace()
            .map(|tok| format!("\"{}\"", tok.replace('"', "\"\"")))
            .collect::<Vec<_>>()
            .join(" ");

        let mut stmt = conn.prepare(
            r#"
            SELECT m.key, m.value, m.scope, m.updated_at
            FROM memory_fts f
            JOIN memory m ON m.id = f.rowid
            WHERE memory_fts MATCH ?1
            ORDER BY rank
            LIMIT ?2
            "#,
        )?;
        let rows = stmt
            .query_map(params![safe_fts_query, limit as i64], |row| {
                Ok(MemoryRecord {
                    key: row.get(0)?,
                    value: row.get(1)?,
                    scope: row.get(2)?,
                    updated_at: row.get(3)?,
                })
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn log_event(&self, session_id: &str, event_type: &str, payload_json: &str) -> Result<()> {
        let conn = self.lock()?;
        let now = Utc::now().to_rfc3339();
        conn.execute(
            "INSERT INTO events_log (session_id, event_type, payload_json, timestamp) VALUES (?1, ?2, ?3, ?4)",
            params![session_id, event_type, payload_json, now],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sqlite_fts5_memory_upsert_and_search() {
        let store = SqliteStore::open_in_memory().unwrap();
        store
            .set_memory(
                "machine",
                "Runs NixOS and macOS with local llama.cpp",
                "global",
            )
            .unwrap();
        store
            .set_memory("editor", "Neovim with rust-analyzer", "global")
            .unwrap();

        let hits = store.search_memory("NixOS", 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].key, "machine");

        // Update existing key and ensure FTS index stays consistent
        store
            .set_memory(
                "machine",
                "Runs NixOS 26.11 and Apple Silicon MLX",
                "global",
            )
            .unwrap();
        assert!(store.search_memory("llama", 10).unwrap().is_empty());
        assert_eq!(store.search_memory("MLX", 10).unwrap().len(), 1);
    }
}
