use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, params};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ask::Ask;
use crate::instance::ensure_private_dir;
use crate::session::{SessionKind, SessionState};

pub use crate::AppResult as PersistResult;

/// One time a session became the selected one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionVisit {
    /// Milliseconds since the Unix epoch.
    pub at: u64,
    pub session_id: String,
    /// The session's name at that time; the session may be closed by now.
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionRecord {
    pub id: String,
    pub name: String,
    pub kind: SessionKind,
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub project_root: Option<PathBuf>,
    pub worktree_path: Option<PathBuf>,
    pub conversation_id: Option<String>,
    pub socket_path: PathBuf,
    pub created_at: u64,
    pub state: SessionState,
    /// Zero for records saved before this field existed.
    #[serde(default)]
    pub state_changed_at: u64,
    pub position: i64,
    /// True once the user named the session, as opposed to a generated name.
    #[serde(default)]
    pub renamed: bool,
    /// agtk made the name up, such as "shop 5", and nobody has chosen one since.
    /// False for records saved before this field existed: those keep their name.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub has_made_up_name: bool,
    /// When the user parked the session: its agent stopped, its row kept for later.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parked_at: Option<u64>,
    /// The day the user wants a parked session back, in Unix milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parked_until: Option<u64>,
    /// An agent parked it, not the user.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub parked_by_agent: bool,
    /// Its agent was in the middle of a turn when it was parked.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub parked_at_work: bool,
    /// Set while the session is stopped because its project is on the shelf: it
    /// ran before, so it starts again when the project comes back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shelved: Option<ShelvedSession>,
    /// When the agent's last turn ended, in Unix milliseconds. Looking at the
    /// session leaves it alone; only new work for the agent moves it on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waiting_since: Option<u64>,
    /// Whose move it is, as the user said by dragging the session in the queue
    /// or its agent reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_mark: Option<TurnMark>,
    /// What the agent needs from the user or from the agent that started it.
    /// Each stays until it is settled, also when the agent works or says more.
    /// The last few closed ones are kept, so that the agent can open one again.
    #[serde(
        default,
        alias = "openQuestion",
        deserialize_with = "crate::ask::read_saved",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub asks: Vec<Ask>,
    /// When the agent reported that its work is done, in Unix milliseconds,
    /// until it gets new work.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub done_at: Option<u64>,
    /// When the agent reported that its turn left something to read and nothing
    /// else, until it gets new work.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read_at: Option<u64>,
    /// The session whose agent started this one through agtk, such as a review
    /// it asked for. That session waits on others while this one works.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_by: Option<String>,
    /// The user keeps this session going, such as an assistant or a manager:
    /// it is never finished, so the queue lists it apart from the work.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub always_on: bool,
}

/// What a session was doing when its project went on the shelf.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ShelvedSession {
    AtRest,
    /// Its agent was in the middle of a turn, which does not go on by itself.
    AtWork,
}

/// Whose move a session is, as the user set it by hand or its agent reported.
/// The newest of the two counts. The user's lasts until the agent gets work or
/// ends a turn, the agent's until it gets new work; news on the session's pull
/// request ends both.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnMark {
    /// True when the session was handed to others, false when the user took it back.
    pub on_others: bool,
    /// When that was, in Unix milliseconds.
    pub at: u64,
    /// The pull request linked to the session then: its review activity after
    /// `at`, or its closing, ends the mark.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_id: Option<u64>,
    /// Set when the session's agent reported this, not the user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report: Option<WaitReport>,
    /// What the session waits for, when the user said so with their own mark, or
    /// why it is the user's move.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl TurnMark {
    /// What the session waits for, in the words of whoever set the mark.
    pub fn wait_reason(&self) -> Option<&str> {
        let reported = self
            .report
            .as_ref()
            .and_then(|report| report.reason.as_deref());
        reported.or(self.reason.as_deref())
    }
}

/// An agent's own report that it waits on others.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WaitReport {
    /// What it waits for, in the agent's words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The approvals on the pull request at the report. One more is news.
    #[serde(default)]
    pub approvals: usize,
    /// The votes against it at the report. One more is news.
    #[serde(default)]
    pub objections: usize,
    /// When the wait should be over, in Unix milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<u64>,
    /// The session it waits for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

impl SessionRecord {
    pub fn discovered(id: &str, socket_path: PathBuf) -> Self {
        Self {
            id: id.into(),
            name: id.into(),
            kind: SessionKind::Shell,
            program: PathBuf::new(),
            args: Vec::new(),
            cwd: None,
            project_root: None,
            worktree_path: None,
            conversation_id: None,
            socket_path,
            created_at: now_millis(),
            state: SessionState::Running,
            state_changed_at: 0,
            position: 0,
            renamed: false,
            has_made_up_name: false,
            parked_at: None,
            parked_until: None,
            parked_by_agent: false,
            parked_at_work: false,
            shelved: None,
            waiting_since: None,
            turn_mark: None,
            asks: Vec::new(),
            done_at: None,
            read_at: None,
            started_by: None,
            always_on: false,
        }
    }

    pub const fn is_parked(&self) -> bool {
        self.parked_at.is_some()
    }

    /// Whether its agent may name the session, which it does once. One that is
    /// always on has no single task to be named after.
    pub const fn awaits_name(&self) -> bool {
        self.has_made_up_name && !self.always_on
    }

    /// Whether the session keeps its worktree in use: a running one, or one
    /// that is parked or shelved to pick up again.
    pub fn holds_worktree(&self) -> bool {
        self.state != SessionState::Exited || self.is_parked() || self.shelved.is_some()
    }

    /// Makes it the user's move when the session is about to come back from the
    /// shelf and its agent was at work: the turn does not go on by itself.
    pub fn mark_cut_off_by_shelf(&mut self, now: u64) {
        if self.shelved == Some(ShelvedSession::AtWork) {
            self.turn_mark = Some(TurnMark {
                on_others: false,
                at: now,
                pr_id: None,
                report: None,
                reason: Some("Stopped mid-work when you shelved the project".to_owned()),
            });
        }
    }
}

#[derive(Clone)]
pub struct Store(Arc<Mutex<Connection>>);

impl Store {
    // Connection is Send but not Sync. Serialize access here, execute calls on the I/O worker.
    // https://docs.rs/rusqlite/0.40.2/rusqlite/struct.Connection.html
    pub fn open(path: &Path) -> PersistResult<Self> {
        if let Some(parent) = path.parent() {
            ensure_private_dir(parent)?;
        }
        let mut conn = Connection::open(path)?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
        conn.busy_timeout(Duration::from_secs(2))?;
        let version: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if version > 1 {
            return Err(format!("database schema {version} is newer than this application").into());
        }
        if version == 0 {
            let tx = conn.transaction()?;
            tx.execute_batch(
                "CREATE TABLE sessions (id TEXT PRIMARY KEY, position INTEGER NOT NULL, data TEXT NOT NULL);
                 CREATE TABLE preferences (key TEXT PRIMARY KEY, data TEXT NOT NULL);
                 PRAGMA user_version = 1;"
            )?;
            tx.commit()?;
        }
        // Only adds a table, so no version bump: an older build can still open this database.
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS quota_samples (
                provider TEXT NOT NULL,
                at INTEGER NOT NULL,
                used REAL NOT NULL,
                PRIMARY KEY (provider, at)
             ) WITHOUT ROWID;
             CREATE TABLE IF NOT EXISTS session_visits (
                at INTEGER NOT NULL,
                session_id TEXT NOT NULL,
                name TEXT NOT NULL
             );
             CREATE INDEX IF NOT EXISTS session_visits_at ON session_visits(at);",
        )?;
        Ok(Self(Arc::new(Mutex::new(conn))))
    }

    pub fn sessions(&self) -> PersistResult<Vec<SessionRecord>> {
        let conn = self.0.lock().map_err(|_| "database lock poisoned")?;
        let mut query = conn.prepare("SELECT data FROM sessions ORDER BY position, id")?;
        let rows = query.query_map([], |row| row.get::<_, String>(0))?;
        let mut sessions = Vec::new();
        for row in rows {
            // A record another agtk build wrote differently skips only itself.
            match serde_json::from_str(&row?) {
                Ok(session) => sessions.push(session),
                Err(error) => eprintln!("agtk: skipping a saved session: {error}"),
            }
        }
        Ok(sessions)
    }

    pub fn save_session(&self, session: &SessionRecord) -> PersistResult<()> {
        let data = serde_json::to_string(session)?;
        self.0
            .lock()
            .map_err(|_| "database lock poisoned")?
            .execute(
                "INSERT INTO sessions(id, position, data) VALUES (?1, ?2, ?3)
             ON CONFLICT(id) DO UPDATE SET position=excluded.position, data=excluded.data",
                params![session.id, session.position, data],
            )?;
        Ok(())
    }

    pub fn remove_session(&self, id: &str) -> PersistResult<()> {
        self.0
            .lock()
            .map_err(|_| "database lock poisoned")?
            .execute("DELETE FROM sessions WHERE id=?1", [id])?;
        Ok(())
    }

    /// Save one account quota reading, replacing any at the same time, and drop
    /// readings from before `keep_since`.
    pub fn save_quota_sample(
        &self,
        provider: &str,
        at: u64,
        used: f64,
        keep_since: u64,
    ) -> PersistResult<()> {
        let conn = self.0.lock().map_err(|_| "database lock poisoned")?;
        conn.execute(
            "INSERT INTO quota_samples(provider, at, used) VALUES (?1, ?2, ?3)
             ON CONFLICT(provider, at) DO UPDATE SET used=excluded.used",
            params![provider, at as i64, used],
        )?;
        conn.execute(
            "DELETE FROM quota_samples WHERE provider=?1 AND at<?2",
            params![provider, keep_since as i64],
        )?;
        Ok(())
    }

    /// Account quota readings since a time, oldest first.
    pub fn quota_samples(&self, provider: &str, since: u64) -> PersistResult<Vec<(u64, f64)>> {
        let conn = self.0.lock().map_err(|_| "database lock poisoned")?;
        let mut query = conn.prepare(
            "SELECT at, used FROM quota_samples WHERE provider=?1 AND at>=?2 ORDER BY at",
        )?;
        let rows = query.query_map(params![provider, since as i64], |row| {
            Ok((row.get::<_, i64>(0)? as u64, row.get::<_, f64>(1)?))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Record that a session became the selected one, and drop visits from
    /// before `keep_since`. Selecting the session of the latest visit again,
    /// as a restart of agtk does, adds nothing.
    pub fn save_session_visit(&self, visit: &SessionVisit, keep_since: u64) -> PersistResult<()> {
        let conn = self.0.lock().map_err(|_| "database lock poisoned")?;
        conn.execute(
            "INSERT INTO session_visits(at, session_id, name)
             SELECT ?1, ?2, ?3
             WHERE ?2 IS NOT (SELECT session_id FROM session_visits ORDER BY rowid DESC LIMIT 1)",
            params![visit.at as i64, visit.session_id, visit.name],
        )?;
        conn.execute(
            "DELETE FROM session_visits WHERE at<?1",
            [keep_since as i64],
        )?;
        Ok(())
    }

    /// The latest `limit` visits at or after `since`, oldest first.
    pub fn session_visits(&self, since: u64, limit: u32) -> PersistResult<Vec<SessionVisit>> {
        let conn = self.0.lock().map_err(|_| "database lock poisoned")?;
        let mut query = conn.prepare(
            "SELECT at, session_id, name FROM session_visits
             WHERE at>=?1 ORDER BY rowid DESC LIMIT ?2",
        )?;
        let rows = query.query_map(params![since.min(i64::MAX as u64) as i64, limit], |row| {
            Ok(SessionVisit {
                at: row.get::<_, i64>(0)? as u64,
                session_id: row.get(1)?,
                name: row.get(2)?,
            })
        })?;
        let mut visits = rows.collect::<Result<Vec<_>, _>>()?;
        visits.reverse();
        Ok(visits)
    }

    pub fn preference(&self, key: &str) -> PersistResult<Option<Value>> {
        let data: Option<String> = self
            .0
            .lock()
            .map_err(|_| "database lock poisoned")?
            .query_row("SELECT data FROM preferences WHERE key=?1", [key], |row| {
                row.get(0)
            })
            .optional()?;
        data.map(|data| serde_json::from_str(&data).map_err(Into::into))
            .transpose()
    }

    /// A saved preference, or its default when it is missing or no longer
    /// parses, so one bad value cannot stop the workspace from loading.
    pub fn preference_or_default<T: DeserializeOwned + Default>(
        &self,
        key: &str,
    ) -> PersistResult<T> {
        let Some(value) = self.preference(key)? else {
            return Ok(T::default());
        };
        Ok(serde_json::from_value(value).unwrap_or_else(|error| {
            eprintln!("agtk: ignoring saved preference {key}: {error}");
            T::default()
        }))
    }

    pub fn set_preference(&self, key: &str, value: &Value) -> PersistResult<()> {
        self.0
            .lock()
            .map_err(|_| "database lock poisoned")?
            .execute(
                "INSERT INTO preferences(key, data) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET data=excluded.data",
                params![key, serde_json::to_string(value)?],
            )?;
        Ok(())
    }
}

pub fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
