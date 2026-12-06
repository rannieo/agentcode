//! SQLite store for projects, sessions and UI layout. No terminal output is ever stored.
//!
//! Delete means delete: `secure_delete` zeroes freed pages, and every delete is followed
//! by a WAL checkpoint (TRUNCATE) and VACUUM so no old copy survives in the -wal file
//! or in free pages.

use std::path::Path;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("db: {0}")]
    Db(#[from] rusqlite::Error),
    #[error("not found")]
    NotFound,
}

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, specta::Type)]
#[serde(rename_all = "lowercase")]
pub enum Agent {
    Shell,
    Claude,
    Codex,
}

impl Agent {
    pub fn as_str(self) -> &'static str {
        match self {
            Agent::Shell => "shell",
            Agent::Claude => "claude",
            Agent::Codex => "codex",
        }
    }
    fn parse(s: &str) -> Agent {
        match s {
            "claude" => Agent::Claude,
            "codex" => Agent::Codex,
            _ => Agent::Shell,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, specta::Type)]
pub struct Project {
    pub id: u32,
    pub path: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, specta::Type)]
pub struct Session {
    pub id: u32,
    pub project_id: u32,
    pub agent: Agent,
    /// The agent's config folder under HOME at creation (`.claude`, `.codex_x`, ...).
    /// Resume keeps it, because the conversation lives there. None for shells and
    /// sessions created before configs existed.
    pub config: Option<String>,
    /// The CLI's own session id (claude: assigned by us; codex: bound by the observer).
    pub agent_session_id: Option<String>,
    pub title: String,
    pub cwd: String,
    pub bypass: bool,
    /// The session's own branch when it runs in a worktree AgentCode created (then `cwd` is
    /// inside that worktree). None: the project's current checkout.
    pub branch: Option<String>,
    /// The commit the worktree started from; the diff panel compares against it.
    pub base: Option<String>,
    /// The branch checked out in the project folder when the worktree was made: the PR base.
    pub base_branch: Option<String>,
}

pub struct NewSession<'a> {
    pub project_id: u32,
    pub agent: Agent,
    pub agent_session_id: Option<&'a str>,
    pub title: &'a str,
    pub cwd: &'a str,
    pub bypass: bool,
    pub config: Option<&'a str>,
    pub branch: Option<&'a str>,
    pub base: Option<&'a str>,
    pub base_branch: Option<&'a str>,
}

const SCHEMA: &str = "
CREATE TABLE projects (
  id INTEGER PRIMARY KEY,
  path TEXT NOT NULL UNIQUE,
  name TEXT NOT NULL,
  created_at INTEGER NOT NULL
);
CREATE TABLE sessions (
  id INTEGER PRIMARY KEY,
  project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
  agent TEXT NOT NULL,
  agent_session_id TEXT,
  title TEXT NOT NULL,
  cwd TEXT NOT NULL,
  bypass INTEGER NOT NULL,
  created_at INTEGER NOT NULL,
  last_active_at INTEGER NOT NULL
);
CREATE TABLE kv (key TEXT PRIMARY KEY, value TEXT NOT NULL);
";

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

pub struct Store {
    conn: Mutex<Connection>,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        Self::init(Connection::open(path)?)
    }

    pub fn open_in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(mut conn: Connection) -> Result<Self> {
        conn.pragma_update(None, "secure_delete", true)?;
        conn.pragma_update(None, "foreign_keys", true)?;
        conn.query_row("PRAGMA journal_mode = WAL", [], |_| Ok(()))?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let version: i64 = tx.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if version == 0 {
            tx.execute_batch(SCHEMA)?;
        }
        if version < 2 {
            tx.execute_batch(
                "ALTER TABLE projects ADD COLUMN claude_profile TEXT NOT NULL DEFAULT '.claude';
                ALTER TABLE sessions ADD COLUMN claude_profile TEXT;
                PRAGMA user_version = 2;",
            )?;
        }
        if version < 3 {
            // One account per tool, chosen app-wide (kv `config.<agent>`), replaces the
            // per-project Claude profile. Sessions keep the folder they started with.
            tx.execute_batch(
                "ALTER TABLE sessions RENAME COLUMN claude_profile TO config;
                ALTER TABLE projects DROP COLUMN claude_profile;
                PRAGMA user_version = 3;",
            )?;
        }
        if version < 4 {
            tx.execute_batch(
                "ALTER TABLE sessions ADD COLUMN branch TEXT;
                ALTER TABLE sessions ADD COLUMN base TEXT;
                PRAGMA user_version = 4;",
            )?;
        }
        if version < 5 {
            tx.execute_batch(
                "ALTER TABLE sessions ADD COLUMN base_branch TEXT;
                PRAGMA user_version = 5;",
            )?;
        }
        tx.commit()?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    fn db(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Adds a project, or returns the existing one with the same path.
    pub fn add_project(&self, path: &str) -> Result<Project> {
        let name = Path::new(path)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.to_owned());
        let db = self.db();
        db.execute(
            "INSERT OR IGNORE INTO projects (path, name, created_at) VALUES (?1, ?2, ?3)",
            params![path, name, now_ms()],
        )?;
        Ok(db.query_row(
            "SELECT id, path, name FROM projects WHERE path = ?1",
            [path],
            project_row,
        )?)
    }

    pub fn projects(&self) -> Result<Vec<Project>> {
        let db = self.db();
        let mut stmt =
            db.prepare("SELECT id, path, name FROM projects ORDER BY name COLLATE NOCASE")?;
        let rows = stmt.query_map([], project_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Removes a project and all its sessions.
    pub fn delete_project(&self, id: u32) -> Result<()> {
        let db = self.db();
        if db.execute("DELETE FROM projects WHERE id = ?1", [id])? == 0 {
            return Err(Error::NotFound);
        }
        scrub(&db)
    }

    /// Erases every project, session and kv entry (layout, settings, accounts).
    pub fn clear_all(&self) -> Result<()> {
        let db = self.db();
        db.execute_batch("DELETE FROM sessions; DELETE FROM projects; DELETE FROM kv;")?;
        scrub(&db)
    }

    pub fn create_session(&self, s: NewSession<'_>) -> Result<Session> {
        let db = self.db();
        let now = now_ms();
        Ok(db.query_row(
            &format!("INSERT INTO sessions (project_id, agent, agent_session_id, title, cwd, bypass, created_at, last_active_at, config, branch, base, base_branch)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7, ?8, ?9, ?10, ?11)
             RETURNING {SESSION_COLUMNS}"),
            params![s.project_id, s.agent.as_str(), s.agent_session_id, s.title, s.cwd, s.bypass, now, s.config, s.branch, s.base, s.base_branch],
            session_row,
        )?)
    }

    pub fn session(&self, id: u32) -> Result<Session> {
        let db = self.db();
        db.query_row(
            &format!("SELECT {SESSION_COLUMNS} FROM sessions WHERE id = ?1"),
            [id],
            session_row,
        )
        .optional()?
        .ok_or(Error::NotFound)
    }

    /// All sessions, newest first.
    pub fn sessions(&self) -> Result<Vec<Session>> {
        let db = self.db();
        let mut stmt = db.prepare(&format!(
            "SELECT {SESSION_COLUMNS} FROM sessions ORDER BY created_at DESC, id DESC"
        ))?;
        let rows = stmt.query_map([], session_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn touch_session(&self, id: u32) -> Result<()> {
        self.db().execute(
            "UPDATE sessions SET last_active_at = ?2 WHERE id = ?1",
            params![id, now_ms()],
        )?;
        Ok(())
    }

    /// The CLI's own id for this session, learned from the CLI (Claude `/clear`, Codex rollout).
    pub fn set_agent_session_id(&self, id: u32, agent_session_id: &str) -> Result<()> {
        self.db().execute(
            "UPDATE sessions SET agent_session_id = ?2 WHERE id = ?1",
            params![id, agent_session_id],
        )?;
        Ok(())
    }

    pub fn delete_session(&self, id: u32) -> Result<()> {
        let db = self.db();
        if db.execute("DELETE FROM sessions WHERE id = ?1", [id])? == 0 {
            return Err(Error::NotFound);
        }
        scrub(&db)
    }

    pub fn kv_get(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .db()
            .query_row("SELECT value FROM kv WHERE key = ?1", [key], |r| r.get(0))
            .optional()?)
    }

    pub fn kv_set(&self, key: &str, value: &str) -> Result<()> {
        self.db().execute(
            "INSERT INTO kv (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }
}

fn project_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Project> {
    Ok(Project {
        id: r.get(0)?,
        path: r.get(1)?,
        name: r.get(2)?,
    })
}

const SESSION_COLUMNS: &str = "id, project_id, agent, agent_session_id, title, cwd, bypass, config, branch, base, base_branch";

fn session_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Session> {
    Ok(Session {
        id: r.get(0)?,
        project_id: r.get(1)?,
        agent: Agent::parse(&r.get::<_, String>(2)?),
        agent_session_id: r.get(3)?,
        title: r.get(4)?,
        cwd: r.get(5)?,
        bypass: r.get(6)?,
        config: r.get(7)?,
        branch: r.get(8)?,
        base: r.get(9)?,
        base_branch: r.get(10)?,
    })
}

/// Push deleted content out of the WAL and free pages.
fn scrub(db: &Connection) -> Result<()> {
    db.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
    db.execute_batch("VACUUM")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session<'a>(project_id: u32, title: &'a str) -> NewSession<'a> {
        NewSession {
            project_id,
            agent: Agent::Claude,
            agent_session_id: Some("0b6c8d3e-0000-4000-8000-000000000001"),
            title,
            cwd: "/tmp/p",
            bypass: true,
            config: Some(".claude"),
            branch: None,
            base: None,
            base_branch: None,
        }
    }

    #[test]
    fn projects_sessions_kv_roundtrip() {
        let s = Store::open_in_memory().unwrap();
        let p = s.add_project("/tmp/zeta").unwrap();
        assert_eq!(p.name, "zeta");
        assert_eq!(
            s.add_project("/tmp/zeta").unwrap(),
            p,
            "same path, same project"
        );
        s.add_project("/tmp/Alpha").unwrap();
        let names: Vec<_> = s.projects().unwrap().into_iter().map(|p| p.name).collect();
        assert_eq!(names, ["Alpha", "zeta"]);

        let a = s.create_session(session(p.id, "first")).unwrap();
        let b = s.create_session(session(p.id, "second")).unwrap();
        assert_eq!(s.session(a.id).unwrap(), a);
        let ids: Vec<_> = s.sessions().unwrap().into_iter().map(|x| x.id).collect();
        assert_eq!(ids, [b.id, a.id], "newest first");

        s.delete_session(a.id).unwrap();
        assert!(matches!(s.session(a.id), Err(Error::NotFound)));
        s.delete_project(p.id).unwrap();
        assert!(
            s.sessions().unwrap().is_empty(),
            "sessions cascade with their project"
        );

        assert_eq!(s.kv_get("layout").unwrap(), None);
        s.kv_set("layout", "a").unwrap();
        s.kv_set("layout", "b").unwrap();
        assert_eq!(s.kv_get("layout").unwrap().as_deref(), Some("b"));
    }

    #[test]
    fn older_databases_upgrade_and_sessions_keep_their_config() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(SCHEMA).unwrap();
        conn.execute_batch(
            "PRAGMA user_version = 1;
            INSERT INTO projects VALUES (1, '/tmp/work', 'work', 0);
            INSERT INTO sessions VALUES (1, 1, 'claude', 'old', 'old', '/tmp/work', 0, 0, 0);",
        )
        .unwrap();
        // v1 -> v2 adds the per-project profile, v3 replaces it with per-session config.
        let store = Store::init(conn).unwrap();
        assert_eq!(store.projects().unwrap()[0].name, "work");
        assert_eq!(store.session(1).unwrap().config, None);
        let pinned = store
            .create_session(NewSession {
                config: Some(".claude_personal"),
                ..session(1, "personal")
            })
            .unwrap();
        assert_eq!(
            store.session(pinned.id).unwrap().config.as_deref(),
            Some(".claude_personal")
        );
        let wt = store
            .create_session(NewSession {
                branch: Some("agentcode/x"),
                base: Some("abc"),
                base_branch: Some("main"),
                ..session(1, "worktree")
            })
            .unwrap();
        let wt = store.session(wt.id).unwrap();
        assert_eq!(
            (
                wt.branch.as_deref(),
                wt.base.as_deref(),
                wt.base_branch.as_deref()
            ),
            (Some("agentcode/x"), Some("abc"), Some("main"))
        );
    }

    #[test]
    fn deleted_data_leaves_no_trace_on_disk() {
        let dir = std::env::temp_dir().join(format!("agentcode-store-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.db");
        let secret = "SECRET-TITLE-7f3a9c";
        {
            let s = Store::open(&path).unwrap();
            let p = s.add_project("/tmp/p").unwrap();
            let x = s.create_session(session(p.id, secret)).unwrap();
            s.create_session(session(p.id, "keep")).unwrap();
            s.delete_session(x.id).unwrap();
            // Still open: the WAL and main file must already be clean.
            for f in ["t.db", "t.db-wal"] {
                let bytes = std::fs::read(dir.join(f)).unwrap_or_default();
                assert!(
                    !bytes.windows(secret.len()).any(|w| w == secret.as_bytes()),
                    "{f} still contains deleted data"
                );
            }
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn clear_all_erases_everything() {
        let s = Store::open_in_memory().unwrap();
        let p = s.add_project("/tmp/x").unwrap();
        s.create_session(session(p.id, "a")).unwrap();
        s.kv_set("settings", "{}").unwrap();
        s.clear_all().unwrap();
        assert!(s.projects().unwrap().is_empty());
        assert!(s.sessions().unwrap().is_empty());
        assert_eq!(s.kv_get("settings").unwrap(), None);
    }
}
