//! SQLite store (`rusqlite`, bundled) for threads, turns and classic snips (PRD §2.1, §8.2).
//! Owner: WS-4.
//!
//! The database holds metadata and text; pixels live as files under `<data>/media` and rows
//! reference them by absolute path. Deleting rows returns the file paths to remove; `Db` never
//! touches the files itself, and never returns a path that a surviving row still references.
//!
//! Search uses FTS5 trigram indexes (substring matching, Unicode case folding) when the SQLite
//! build has FTS5, and `LIKE` with escaped wildcards otherwise. Queries shorter than three
//! characters and answers that are still streaming always take the `LIKE` path, which folds
//! case for ASCII only.

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use anyhow::{anyhow, bail, Context};
use parking_lot::Mutex;
use rusqlite::{params, Connection, OptionalExtension, Row};
use serde::de::DeserializeOwned;
use serde::Serialize;

use crate::ipc::{
    ClassicMode, HistoryItem, HistoryKind, HistoryQuery, MediaRef, ProviderId, Role, Snip, Thread, Turn, TurnKind, TurnStatus,
};

#[derive(Debug, Clone)]
pub struct NewThread {
    pub title: String,
    pub color: String,
    pub protocol: String,
    pub provider: ProviderId,
    pub model: String,
}

#[derive(Debug, Clone)]
pub struct NewTurn {
    pub role: Role,
    pub kind: TurnKind,
    pub text: String,
    pub media: Vec<MediaRef>,
    pub clip_path: Option<String>,
    pub status: TurnStatus,
    pub model: Option<String>,
    pub parent_turn_id: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct NewSnip {
    pub path: String,
    pub width: u32,
    pub height: u32,
    pub mode: ClassicMode,
    pub saved_path: Option<String>,
}

/// `list_history` page size when `HistoryQuery::limit` is 0.
pub const DEFAULT_HISTORY_LIMIT: u32 = 200;
/// Upper bound on one `list_history` page.
pub const MAX_HISTORY_LIMIT: u32 = 1000;

const PREVIEW_CHARS: usize = 200;
const DAY_MS: i64 = 86_400_000;

/// Schema migrations, applied in order. `PRAGMA user_version` records how many have run, so a
/// future schema change is one more entry appended here: never edit an entry that has shipped.
const MIGRATIONS: &[&str] = &[
    // 1: threads, turns, snips.
    "CREATE TABLE threads (
        id         INTEGER PRIMARY KEY AUTOINCREMENT,
        title      TEXT    NOT NULL,
        color      TEXT    NOT NULL,
        protocol   TEXT    NOT NULL,
        provider   TEXT    NOT NULL,
        model      TEXT    NOT NULL,
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL
     );
     CREATE INDEX threads_by_updated ON threads (updated_at DESC, id DESC);
     CREATE TABLE turns (
        id         INTEGER PRIMARY KEY AUTOINCREMENT,
        thread_id  INTEGER NOT NULL REFERENCES threads (id) ON DELETE CASCADE,
        role       TEXT    NOT NULL,
        kind       TEXT    NOT NULL,
        text       TEXT    NOT NULL DEFAULT '',
        media      TEXT    NOT NULL DEFAULT '[]',
        clip_path  TEXT,
        status     TEXT    NOT NULL,
        error      TEXT,
        model      TEXT,
        created_at INTEGER NOT NULL
     );
     CREATE INDEX turns_by_thread ON turns (thread_id, id);
     CREATE INDEX turns_in_flight ON turns (status) WHERE status IN ('pending', 'streaming');
     CREATE TABLE snips (
        id         INTEGER PRIMARY KEY AUTOINCREMENT,
        path       TEXT    NOT NULL,
        width      INTEGER NOT NULL,
        height     INTEGER NOT NULL,
        mode       TEXT    NOT NULL,
        saved_path TEXT,
        ocr_text   TEXT,
        created_at INTEGER NOT NULL
     );
     CREATE INDEX snips_by_created ON snips (created_at DESC, id DESC);",
    // 2: snip-linked follow-up threading.
    "ALTER TABLE turns ADD COLUMN parent_turn_id INTEGER REFERENCES turns (id) ON DELETE SET NULL;
     CREATE INDEX turns_by_parent ON turns (parent_turn_id) WHERE parent_turn_id IS NOT NULL;",
];

/// The search index is derived data, so it lives outside the migration ladder: it is rebuilt
/// from the base tables whenever a table or trigger is missing (first open, or a file last
/// written by a build without FTS5). In-flight answers are left out so that the frequent
/// `update_turn` calls during streaming never pay for re-indexing; `list_history` covers them
/// with a `LIKE` over the (tiny) set of pending / streaming turns.
const FTS_TABLES: [&str; 3] = ["threads_fts", "turns_fts", "snips_fts"];
const FTS_TRIGGERS: [&str; 10] = [
    "threads_fts_ai",
    "threads_fts_au",
    "threads_fts_ad",
    "turns_fts_ai",
    "turns_fts_au_settled",
    "turns_fts_au_finished",
    "turns_fts_ad",
    "snips_fts_ai",
    "snips_fts_au",
    "snips_fts_ad",
];
const FTS_SCHEMA: &str = "
    CREATE VIRTUAL TABLE threads_fts USING fts5(title, content='', contentless_delete=1, tokenize='trigram');
    CREATE VIRTUAL TABLE turns_fts USING fts5(text, content='', contentless_delete=1, tokenize='trigram');
    CREATE VIRTUAL TABLE snips_fts USING fts5(ocr_text, content='', contentless_delete=1, tokenize='trigram');

    CREATE TRIGGER threads_fts_ai AFTER INSERT ON threads BEGIN
        INSERT INTO threads_fts (rowid, title) VALUES (NEW.id, NEW.title);
    END;
    CREATE TRIGGER threads_fts_au AFTER UPDATE OF title ON threads BEGIN
        DELETE FROM threads_fts WHERE rowid = OLD.id;
        INSERT INTO threads_fts (rowid, title) VALUES (NEW.id, NEW.title);
    END;
    CREATE TRIGGER threads_fts_ad AFTER DELETE ON threads BEGIN
        DELETE FROM threads_fts WHERE rowid = OLD.id;
    END;

    CREATE TRIGGER turns_fts_ai AFTER INSERT ON turns WHEN NEW.status NOT IN ('pending', 'streaming') BEGIN
        INSERT INTO turns_fts (rowid, text) VALUES (NEW.id, NEW.text);
    END;
    CREATE TRIGGER turns_fts_au_settled AFTER UPDATE OF text, status ON turns
    WHEN OLD.status NOT IN ('pending', 'streaming') BEGIN
        DELETE FROM turns_fts WHERE rowid = OLD.id;
        INSERT INTO turns_fts (rowid, text)
            SELECT NEW.id, NEW.text WHERE NEW.status NOT IN ('pending', 'streaming');
    END;
    CREATE TRIGGER turns_fts_au_finished AFTER UPDATE OF text, status ON turns
    WHEN OLD.status IN ('pending', 'streaming') AND NEW.status NOT IN ('pending', 'streaming') BEGIN
        INSERT INTO turns_fts (rowid, text) VALUES (NEW.id, NEW.text);
    END;
    CREATE TRIGGER turns_fts_ad AFTER DELETE ON turns BEGIN
        DELETE FROM turns_fts WHERE rowid = OLD.id;
    END;

    CREATE TRIGGER snips_fts_ai AFTER INSERT ON snips WHEN NEW.ocr_text IS NOT NULL BEGIN
        INSERT INTO snips_fts (rowid, ocr_text) VALUES (NEW.id, NEW.ocr_text);
    END;
    CREATE TRIGGER snips_fts_au AFTER UPDATE OF ocr_text ON snips BEGIN
        DELETE FROM snips_fts WHERE rowid = OLD.id;
        INSERT INTO snips_fts (rowid, ocr_text) SELECT NEW.id, NEW.ocr_text WHERE NEW.ocr_text IS NOT NULL;
    END;
    CREATE TRIGGER snips_fts_ad AFTER DELETE ON snips BEGIN
        DELETE FROM snips_fts WHERE rowid = OLD.id;
    END;

    INSERT INTO threads_fts (rowid, title) SELECT id, title FROM threads;
    INSERT INTO turns_fts (rowid, text) SELECT id, text FROM turns WHERE status NOT IN ('pending', 'streaming');
    INSERT INTO snips_fts (rowid, ocr_text) SELECT id, ocr_text FROM snips WHERE ocr_text IS NOT NULL;
";

const TURN_COLUMNS: &str = "id, thread_id, role, kind, text, media, clip_path, status, error, model, parent_turn_id, created_at";
const SNIP_COLUMNS: &str = "id, path, width, height, mode, saved_path, ocr_text, created_at";

struct Inner {
    conn: Mutex<Connection>,
    /// The FTS5 trigram index exists and is kept current by triggers.
    fts: bool,
}

/// Thread-safe handle (`Arc<Mutex<Connection>>` inside). Cheap to clone. All methods block
/// briefly; call from `spawn_blocking` on hot async paths.
#[derive(Clone)]
pub struct Db {
    inner: Arc<Inner>,
}

impl Db {
    /// Open (creating and migrating as needed) the database file.
    pub fn open(path: &Path) -> anyhow::Result<Self> {
        Self::open_file(path, true)
    }

    pub fn open_in_memory() -> anyhow::Result<Self> {
        Self::setup(Connection::open_in_memory().context("open in-memory database")?, true)
    }

    fn open_file(path: &Path, allow_fts: bool) -> anyhow::Result<Self> {
        let conn = Connection::open(path).with_context(|| format!("open database {}", path.display()))?;
        Self::setup(conn, allow_fts)
    }

    fn setup(mut conn: Connection, allow_fts: bool) -> anyhow::Result<Self> {
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        // WAL keeps readers (another process inspecting the file, a backup) from blocking the
        // writer; in-memory databases report "memory" here, which is fine.
        let _mode: String = conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        migrate(&mut conn)?;
        let fts = allow_fts && fts5_compiled_in(&conn) && ensure_search_index(&mut conn);
        if !fts {
            drop_search_triggers(&conn)?;
        }
        Ok(Self { inner: Arc::new(Inner { conn: Mutex::new(conn), fts }) })
    }

    pub fn create_thread(&self, thread: NewThread) -> anyhow::Result<i64> {
        let now = now_ms();
        let conn = self.inner.conn.lock();
        conn.execute(
            "INSERT INTO threads (title, color, protocol, provider, model, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
            params![thread.title, thread.color, thread.protocol, enum_text(&thread.provider)?, thread.model, now],
        )?;
        Ok(conn.last_insert_rowid())
    }

    /// Thread with all turns, oldest first. `Thread::window_id` is always `None` here (the app
    /// layer fills it in for live Windows).
    pub fn get_thread(&self, thread_id: i64) -> anyhow::Result<Option<Thread>> {
        let conn = self.inner.conn.lock();
        let head = conn
            .query_row(
                "SELECT title, color, protocol, provider, model, created_at, updated_at FROM threads WHERE id = ?1",
                [thread_id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, i64>(5)?,
                        r.get::<_, i64>(6)?,
                    ))
                },
            )
            .optional()?;
        let Some((title, color, protocol, provider, model, created_at, updated_at)) = head else {
            return Ok(None);
        };
        let mut stmt = conn.prepare_cached(&format!("SELECT {TURN_COLUMNS} FROM turns WHERE thread_id = ?1 ORDER BY id"))?;
        let turns = stmt.query_map([thread_id], raw_turn)?.map(|raw| raw?.into_turn()).collect::<anyhow::Result<Vec<_>>>()?;
        Ok(Some(Thread {
            id: thread_id,
            window_id: None,
            title,
            color,
            protocol,
            provider: text_enum(&provider)?,
            model,
            created_at,
            updated_at,
            turns,
        }))
    }

    pub fn set_thread_title(&self, thread_id: i64, title: &str) -> anyhow::Result<()> {
        let n = self.inner.conn.lock().execute("UPDATE threads SET title = ?2 WHERE id = ?1", params![thread_id, title])?;
        found(n, "thread", thread_id)
    }

    /// Record a provider / model / protocol switch mid-thread.
    pub fn set_thread_model(&self, thread_id: i64, provider: ProviderId, model: &str, protocol: &str) -> anyhow::Result<()> {
        let n = self.inner.conn.lock().execute(
            "UPDATE threads SET provider = ?2, model = ?3, protocol = ?4 WHERE id = ?1",
            params![thread_id, enum_text(&provider)?, model, protocol],
        )?;
        found(n, "thread", thread_id)
    }

    /// Append a turn and bump the thread's `updated_at`. Returns the turn id.
    pub fn add_turn(&self, thread_id: i64, turn: NewTurn) -> anyhow::Result<i64> {
        let now = now_ms();
        let media = serde_json::to_string(&turn.media)?;
        let mut conn = self.inner.conn.lock();
        let tx = conn.transaction()?;
        let n = tx.execute("UPDATE threads SET updated_at = MAX(updated_at, ?2) WHERE id = ?1", params![thread_id, now])?;
        found(n, "thread", thread_id)?;
        tx.execute(
            "INSERT INTO turns (thread_id, role, kind, text, media, clip_path, status, model, parent_turn_id, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                thread_id,
                enum_text(&turn.role)?,
                enum_text(&turn.kind)?,
                turn.text,
                media,
                turn.clip_path,
                enum_text(&turn.status)?,
                turn.model,
                turn.parent_turn_id,
                now
            ],
        )?;
        let id = tx.last_insert_rowid();
        tx.commit()?;
        Ok(id)
    }

    pub fn get_turn(&self, turn_id: i64) -> anyhow::Result<Option<Turn>> {
        let conn = self.inner.conn.lock();
        let raw = conn.query_row(&format!("SELECT {TURN_COLUMNS} FROM turns WHERE id = ?1"), [turn_id], raw_turn).optional()?;
        raw.map(RawTurn::into_turn).transpose()
    }

    /// Overwrite an assistant turn's text / status (called as streaming progresses and ends).
    pub fn update_turn(&self, turn_id: i64, text: &str, status: TurnStatus, error: Option<&str>) -> anyhow::Result<()> {
        let conn = self.inner.conn.lock();
        let n = conn
            .prepare_cached("UPDATE turns SET text = ?2, status = ?3, error = ?4 WHERE id = ?1")?
            .execute(params![turn_id, text, enum_text(&status)?, error])?;
        found(n, "turn", turn_id)?;
        // A finished answer is activity on the thread; deltas in between are not worth a write.
        if !in_flight(status) {
            conn.execute(
                "UPDATE threads SET updated_at = MAX(updated_at, ?2) WHERE id = (SELECT thread_id FROM turns WHERE id = ?1)",
                params![turn_id, now_ms()],
            )?;
        }
        Ok(())
    }

    /// Edit a user turn's text (Quick-Context Plan B adds the typed context to the capture turn).
    pub fn set_turn_text(&self, turn_id: i64, text: &str) -> anyhow::Result<()> {
        let n = self.inner.conn.lock().execute("UPDATE turns SET text = ?2 WHERE id = ?1", params![turn_id, text])?;
        found(n, "turn", turn_id)
    }

    /// Delete one turn; returns media file paths it referenced.
    pub fn delete_turn(&self, turn_id: i64) -> anyhow::Result<Vec<String>> {
        let mut conn = self.inner.conn.lock();
        let tx = conn.transaction()?;
        let mut paths = Vec::new();
        collect_turn_media(&tx, "id = ?1", turn_id, &mut paths)?;
        tx.execute("DELETE FROM turns WHERE id = ?1", [turn_id])?;
        let paths = unreferenced(&tx, paths)?;
        tx.commit()?;
        Ok(paths)
    }

    /// Any turn left `Pending` / `Streaming` by a crash becomes `Cancelled`. Call once at startup.
    pub fn repair_interrupted(&self) -> anyhow::Result<usize> {
        Ok(self
            .inner
            .conn
            .lock()
            .execute("UPDATE turns SET status = 'cancelled' WHERE status IN ('pending', 'streaming')", [])?)
    }

    pub fn add_snip(&self, snip: NewSnip) -> anyhow::Result<Snip> {
        let now = now_ms();
        let conn = self.inner.conn.lock();
        conn.execute(
            "INSERT INTO snips (path, width, height, mode, saved_path, created_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![snip.path, snip.width, snip.height, enum_text(&snip.mode)?, snip.saved_path, now],
        )?;
        Ok(Snip {
            id: conn.last_insert_rowid(),
            path: snip.path,
            width: snip.width,
            height: snip.height,
            mode: snip.mode,
            saved_path: snip.saved_path,
            ocr_text: None,
            created_at: now,
        })
    }

    pub fn get_snip(&self, snip_id: i64) -> anyhow::Result<Option<Snip>> {
        let conn = self.inner.conn.lock();
        let raw = conn.query_row(&format!("SELECT {SNIP_COLUMNS} FROM snips WHERE id = ?1"), [snip_id], raw_snip).optional()?;
        raw.map(RawSnip::into_snip).transpose()
    }

    pub fn last_snip(&self) -> anyhow::Result<Option<Snip>> {
        let conn = self.inner.conn.lock();
        let raw = conn
            .query_row(&format!("SELECT {SNIP_COLUMNS} FROM snips ORDER BY created_at DESC, id DESC LIMIT 1"), [], raw_snip)
            .optional()?;
        raw.map(RawSnip::into_snip).transpose()
    }

    pub fn set_snip_ocr(&self, snip_id: i64, text: &str) -> anyhow::Result<()> {
        let n = self.inner.conn.lock().execute("UPDATE snips SET ocr_text = ?2 WHERE id = ?1", params![snip_id, text])?;
        found(n, "snip", snip_id)
    }

    /// Record new dimensions after the editor overwrote the snip's PNG.
    pub fn set_snip_size(&self, snip_id: i64, width: u32, height: u32) -> anyhow::Result<()> {
        let n = self
            .inner
            .conn
            .lock()
            .execute("UPDATE snips SET width = ?2, height = ?3 WHERE id = ?1", params![snip_id, width, height])?;
        found(n, "snip", snip_id)
    }

    /// Searchable history of threads and snips, newest first. Threads with zero turns are hidden.
    ///
    /// The search text is matched as one case-insensitive substring of a thread's title, any of
    /// its turns' text, or a snip's OCR text. A `limit` of 0 means [`DEFAULT_HISTORY_LIMIT`];
    /// pages are capped at [`MAX_HISTORY_LIMIT`].
    pub fn list_history(&self, query: &HistoryQuery) -> anyhow::Result<Vec<HistoryItem>> {
        let needle = query.text.trim();
        let like = format!("%{}%", escape_like(needle));
        let phrase = format!("\"{}\"", needle.replace('"', "\"\""));
        // Trigrams cannot match anything shorter than three characters.
        let use_fts = self.inner.fts && needle.chars().count() >= 3;

        let (thread_filter, snip_filter) = if needle.is_empty() {
            ("1", "1")
        } else if use_fts {
            (
                "(t.id IN (SELECT rowid FROM threads_fts WHERE threads_fts MATCH ?1)
                  OR t.id IN (SELECT thread_id FROM turns WHERE id IN (SELECT rowid FROM turns_fts WHERE turns_fts MATCH ?1))
                  OR t.id IN (SELECT thread_id FROM turns
                              WHERE status IN ('pending', 'streaming') AND text LIKE ?2 ESCAPE '\\'))",
                "s.id IN (SELECT rowid FROM snips_fts WHERE snips_fts MATCH ?1)",
            )
        } else {
            (
                "(t.title LIKE ?2 ESCAPE '\\'
                  OR t.id IN (SELECT thread_id FROM turns WHERE text LIKE ?2 ESCAPE '\\'))",
                "s.ocr_text LIKE ?2 ESCAPE '\\'",
            )
        };
        let threads = format!(
            "SELECT 0 AS kind, t.id AS id, t.title AS title, t.color AS color, t.created_at AS created_at,
                    t.updated_at AS updated_at, NULL AS path, NULL AS ocr_text, NULL AS mode, 0 AS width, 0 AS height
             FROM threads t
             WHERE EXISTS (SELECT 1 FROM turns WHERE thread_id = t.id) AND {thread_filter}"
        );
        let snips = format!(
            "SELECT 1 AS kind, s.id AS id, '' AS title, NULL AS color, s.created_at AS created_at,
                    s.created_at AS updated_at, s.path AS path, s.ocr_text AS ocr_text, s.mode AS mode,
                    s.width AS width, s.height AS height
             FROM snips s WHERE {snip_filter}"
        );
        let body = match query.kind {
            Some(HistoryKind::Thread) => threads,
            Some(HistoryKind::Snip) => snips,
            None => format!("{threads} UNION ALL {snips}"),
        };
        // The unused parameters keep the numbering stable whichever filter was chosen.
        let sql = format!(
            "SELECT * FROM ({body}) WHERE ?1 IS NOT NULL AND ?2 IS NOT NULL
             ORDER BY updated_at DESC, kind, id DESC LIMIT ?3 OFFSET ?4"
        );
        let limit = if query.limit == 0 { DEFAULT_HISTORY_LIMIT } else { query.limit.min(MAX_HISTORY_LIMIT) };

        let conn = self.inner.conn.lock();
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt
            .query_map(params![phrase, like, limit, query.offset], |r| {
                Ok(HistoryRow {
                    is_snip: r.get::<_, i64>(0)? == 1,
                    id: r.get(1)?,
                    title: r.get(2)?,
                    color: r.get(3)?,
                    created_at: r.get(4)?,
                    updated_at: r.get(5)?,
                    path: r.get(6)?,
                    ocr_text: r.get(7)?,
                    mode: r.get(8)?,
                    width: r.get(9)?,
                    height: r.get(10)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut items = Vec::with_capacity(rows.len());
        for row in rows {
            items.push(if row.is_snip { snip_item(row)? } else { thread_item(&conn, row)? });
        }
        Ok(items)
    }

    /// Delete a thread and its turns; returns media file paths to remove.
    pub fn delete_thread(&self, thread_id: i64) -> anyhow::Result<Vec<String>> {
        let mut conn = self.inner.conn.lock();
        let tx = conn.transaction()?;
        let mut paths = Vec::new();
        remove_thread(&tx, thread_id, &mut paths)?;
        let paths = unreferenced(&tx, paths)?;
        tx.commit()?;
        Ok(paths)
    }

    /// Delete a snip row; returns its media path (the auto-saved copy in Pictures is never touched).
    pub fn delete_snip(&self, snip_id: i64) -> anyhow::Result<Vec<String>> {
        let mut conn = self.inner.conn.lock();
        let tx = conn.transaction()?;
        let path: Option<String> = tx.query_row("SELECT path FROM snips WHERE id = ?1", [snip_id], |r| r.get(0)).optional()?;
        tx.execute("DELETE FROM snips WHERE id = ?1", [snip_id])?;
        let paths = unreferenced(&tx, path.into_iter().collect())?;
        tx.commit()?;
        Ok(paths)
    }

    /// One-click purge: delete everything except threads in `keep_threads` (live Windows).
    /// Returns media file paths to remove.
    pub fn purge(&self, keep_threads: &[i64]) -> anyhow::Result<Vec<String>> {
        self.remove_older_than(i64::MAX, keep_threads)
    }

    /// Delete history older than `days` (0 = keep forever), except `keep_threads`.
    /// Returns media file paths to remove.
    ///
    /// A thread's age is measured from its last activity, a snip's from its creation.
    pub fn apply_retention(&self, days: u32, keep_threads: &[i64]) -> anyhow::Result<Vec<String>> {
        self.apply_retention_at(now_ms(), days, keep_threads)
    }

    /// [`Db::apply_retention`] against an explicit clock (Unix ms).
    pub fn apply_retention_at(&self, now_ms: i64, days: u32, keep_threads: &[i64]) -> anyhow::Result<Vec<String>> {
        if days == 0 {
            return Ok(Vec::new());
        }
        self.remove_older_than(now_ms - i64::from(days) * DAY_MS, keep_threads)
    }

    /// Delete every thread last active before `cutoff` (except `keep_threads`) and every snip
    /// created before it.
    fn remove_older_than(&self, cutoff: i64, keep_threads: &[i64]) -> anyhow::Result<Vec<String>> {
        let keep: HashSet<i64> = keep_threads.iter().copied().collect();
        let mut conn = self.inner.conn.lock();
        let tx = conn.transaction()?;
        let mut paths = Vec::new();

        let stale: Vec<i64> = tx
            .prepare("SELECT id FROM threads WHERE updated_at < ?1")?
            .query_map([cutoff], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        for id in stale.into_iter().filter(|id| !keep.contains(id)) {
            remove_thread(&tx, id, &mut paths)?;
        }

        let snip_paths: Vec<String> = tx
            .prepare("SELECT path FROM snips WHERE created_at < ?1")?
            .query_map([cutoff], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        paths.extend(snip_paths);
        tx.execute("DELETE FROM snips WHERE created_at < ?1", [cutoff])?;

        let paths = unreferenced(&tx, paths)?;
        tx.commit()?;
        Ok(paths)
    }
}

fn migrate(conn: &mut Connection) -> anyhow::Result<()> {
    let current: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    let latest = MIGRATIONS.len() as i64;
    if current > latest {
        bail!("the history database was written by a newer Snipa (schema {current}, this build knows {latest})");
    }
    for (index, sql) in MIGRATIONS.iter().enumerate().skip(current as usize) {
        let version = index + 1;
        let tx = conn.transaction()?;
        tx.execute_batch(sql).with_context(|| format!("database migration {version}"))?;
        tx.pragma_update(None, "user_version", version as i64)?;
        tx.commit()?;
    }
    Ok(())
}

fn fts5_compiled_in(conn: &Connection) -> bool {
    conn.query_row("SELECT 1 FROM pragma_compile_options WHERE compile_options = 'ENABLE_FTS5'", [], |_| Ok(()))
        .optional()
        .map(|found| found.is_some())
        .unwrap_or(false)
}

/// Make sure the trigram index and its triggers exist, rebuilding all of it from the base
/// tables when anything is missing. Returns `false` (leaving no partial index behind) when
/// the SQLite build cannot create it, in which case search falls back to `LIKE`.
fn ensure_search_index(conn: &mut Connection) -> bool {
    let build = |conn: &mut Connection| -> rusqlite::Result<()> {
        let existing: HashSet<String> = conn
            .prepare("SELECT name FROM sqlite_master WHERE name LIKE '%\\_fts%' ESCAPE '\\'")?
            .query_map([], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        if FTS_TABLES.iter().chain(FTS_TRIGGERS.iter()).all(|name| existing.contains(*name)) {
            return Ok(());
        }
        let tx = conn.transaction()?;
        for trigger in FTS_TRIGGERS {
            tx.execute_batch(&format!("DROP TRIGGER IF EXISTS {trigger}"))?;
        }
        for table in FTS_TABLES {
            tx.execute_batch(&format!("DROP TABLE IF EXISTS {table}"))?;
        }
        tx.execute_batch(FTS_SCHEMA)?;
        tx.commit()
    };
    match build(conn) {
        Ok(()) => true,
        Err(e) => {
            tracing::warn!("history search index unavailable, falling back to LIKE: {e}");
            false
        }
    }
}

/// Without FTS5 the triggers would fail every write, so they must go; the index tables stay
/// (they cannot be dropped without the module) and are rebuilt by the next FTS-capable open.
fn drop_search_triggers(conn: &Connection) -> anyhow::Result<()> {
    for trigger in FTS_TRIGGERS {
        conn.execute_batch(&format!("DROP TRIGGER IF EXISTS {trigger}"))?;
    }
    Ok(())
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn in_flight(status: TurnStatus) -> bool {
    matches!(status, TurnStatus::Pending | TurnStatus::Streaming)
}

fn found(rows: usize, what: &str, id: i64) -> anyhow::Result<()> {
    if rows == 0 {
        bail!("{what} {id} not found");
    }
    Ok(())
}

/// Enums are stored as their serde names (`"open_ai_compat"`-style snake case strings), the
/// same spelling the frontend sees.
fn enum_text<T: Serialize>(value: &T) -> anyhow::Result<String> {
    match serde_json::to_value(value)? {
        serde_json::Value::String(s) => Ok(s),
        other => Err(anyhow!("expected a string enum, got {other}")),
    }
}

fn text_enum<T: DeserializeOwned>(text: &str) -> anyhow::Result<T> {
    serde_json::from_value(serde_json::Value::String(text.to_string()))
        .with_context(|| format!("unknown value {text:?} in the history database"))
}

/// Escape `%`, `_` and the escape character itself for `LIKE ... ESCAPE '\'`.
fn escape_like(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(c, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

struct RawTurn {
    id: i64,
    thread_id: i64,
    role: String,
    kind: String,
    text: String,
    media: String,
    clip_path: Option<String>,
    status: String,
    error: Option<String>,
    model: Option<String>,
    parent_turn_id: Option<i64>,
    created_at: i64,
}

fn raw_turn(r: &Row<'_>) -> rusqlite::Result<RawTurn> {
    Ok(RawTurn {
        id: r.get(0)?,
        thread_id: r.get(1)?,
        role: r.get(2)?,
        kind: r.get(3)?,
        text: r.get(4)?,
        media: r.get(5)?,
        clip_path: r.get(6)?,
        status: r.get(7)?,
        error: r.get(8)?,
        model: r.get(9)?,
        parent_turn_id: r.get(10)?,
        created_at: r.get(11)?,
    })
}

impl RawTurn {
    fn into_turn(self) -> anyhow::Result<Turn> {
        Ok(Turn {
            id: self.id,
            thread_id: self.thread_id,
            role: text_enum(&self.role)?,
            kind: text_enum(&self.kind)?,
            text: self.text,
            media: serde_json::from_str(&self.media).with_context(|| format!("media list of turn {}", self.id))?,
            clip_path: self.clip_path,
            status: text_enum(&self.status)?,
            error: self.error,
            model: self.model,
            parent_turn_id: self.parent_turn_id,
            created_at: self.created_at,
        })
    }
}

struct RawSnip {
    id: i64,
    path: String,
    width: u32,
    height: u32,
    mode: String,
    saved_path: Option<String>,
    ocr_text: Option<String>,
    created_at: i64,
}

fn raw_snip(r: &Row<'_>) -> rusqlite::Result<RawSnip> {
    Ok(RawSnip {
        id: r.get(0)?,
        path: r.get(1)?,
        width: r.get(2)?,
        height: r.get(3)?,
        mode: r.get(4)?,
        saved_path: r.get(5)?,
        ocr_text: r.get(6)?,
        created_at: r.get(7)?,
    })
}

impl RawSnip {
    fn into_snip(self) -> anyhow::Result<Snip> {
        Ok(Snip {
            id: self.id,
            path: self.path,
            width: self.width,
            height: self.height,
            mode: text_enum(&self.mode)?,
            saved_path: self.saved_path,
            ocr_text: self.ocr_text,
            created_at: self.created_at,
        })
    }
}

struct HistoryRow {
    is_snip: bool,
    id: i64,
    title: String,
    color: Option<String>,
    created_at: i64,
    updated_at: i64,
    path: Option<String>,
    ocr_text: Option<String>,
    mode: Option<String>,
    width: u32,
    height: u32,
}

fn snip_item(row: HistoryRow) -> anyhow::Result<HistoryItem> {
    let mode = match row.mode.as_deref().map(text_enum::<ClassicMode>).transpose()? {
        Some(ClassicMode::Freeform) => "Freeform snip",
        Some(ClassicMode::Window) => "Window snip",
        Some(ClassicMode::Fullscreen) => "Full screen snip",
        Some(ClassicMode::Rect) | None => "Rectangle snip",
    };
    Ok(HistoryItem {
        kind: HistoryKind::Snip,
        id: row.id,
        title: format!("{mode} {} × {}", row.width, row.height),
        preview: clip_chars(&collapse_whitespace(row.ocr_text.as_deref().unwrap_or(""))),
        thumb_path: row.path,
        color: None,
        created_at: row.created_at,
        updated_at: row.updated_at,
    })
}

fn thread_item(conn: &Connection, row: HistoryRow) -> anyhow::Result<HistoryItem> {
    // Latest answer with any text; a thread whose first answer has not arrived yet falls back
    // to the newest text of any kind so the row is not blank.
    let latest: Option<String> = conn
        .prepare_cached(
            "SELECT text FROM turns WHERE thread_id = ?1 AND TRIM(text, ' ' || char(9, 10, 13)) <> ''
             ORDER BY (kind = 'answer') DESC, id DESC LIMIT 1",
        )?
        .query_row([row.id], |r| r.get(0))
        .optional()?;
    let first_media: Option<String> = conn
        .prepare_cached("SELECT media FROM turns WHERE thread_id = ?1 AND media <> '[]' ORDER BY id LIMIT 1")?
        .query_row([row.id], |r| r.get(0))
        .optional()?;
    let thumb_path = match first_media {
        Some(json) => serde_json::from_str::<Vec<MediaRef>>(&json)?.into_iter().next().map(|m| m.path),
        None => None,
    };
    Ok(HistoryItem {
        kind: HistoryKind::Thread,
        id: row.id,
        title: row.title,
        preview: latest.as_deref().map(first_line).unwrap_or_default(),
        thumb_path,
        color: row.color,
        created_at: row.created_at,
        updated_at: row.updated_at,
    })
}

fn first_line(text: &str) -> String {
    clip_chars(text.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or(""))
}

fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn clip_chars(text: &str) -> String {
    match text.char_indices().nth(PREVIEW_CHARS) {
        Some((cut, _)) => format!("{}…", text[..cut].trim_end()),
        None => text.to_string(),
    }
}

/// Append the image and clip paths of every turn matching `filter` (a `WHERE` body over
/// `turns` taking one integer parameter).
fn collect_turn_media(conn: &Connection, filter: &str, param: i64, out: &mut Vec<String>) -> anyhow::Result<()> {
    let mut stmt = conn.prepare_cached(&format!("SELECT media, clip_path FROM turns WHERE {filter}"))?;
    let rows = stmt.query_map([param], |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)))?;
    for row in rows {
        let (media, clip) = row?;
        out.extend(serde_json::from_str::<Vec<MediaRef>>(&media)?.into_iter().map(|m| m.path));
        out.extend(clip);
    }
    Ok(())
}

fn remove_thread(conn: &Connection, thread_id: i64, paths: &mut Vec<String>) -> anyhow::Result<()> {
    collect_turn_media(conn, "thread_id = ?1", thread_id, paths)?;
    // Turns go first and explicitly, so their search-index triggers run whatever SQLite decides
    // about firing triggers for cascaded deletes.
    conn.execute("DELETE FROM turns WHERE thread_id = ?1", [thread_id])?;
    conn.execute("DELETE FROM threads WHERE id = ?1", [thread_id])?;
    Ok(())
}

/// Windows paths compare case-insensitively and with either separator.
fn path_key(path: &str) -> String {
    path.replace('/', "\\").to_lowercase()
}

/// Drop duplicates and every path that a surviving turn or snip still points at (a snip sent
/// to "Ask AI" shares its PNG with the thread's capture turn: deleting one must not orphan
/// the other).
fn unreferenced(conn: &Connection, candidates: Vec<String>) -> anyhow::Result<Vec<String>> {
    if candidates.is_empty() {
        return Ok(candidates);
    }
    let mut live = HashSet::new();
    let mut remaining = Vec::new();
    collect_turn_media(conn, "(media <> '[]' OR clip_path IS NOT NULL) AND ?1 = 0", 0, &mut remaining)?;
    live.extend(remaining.iter().map(|p| path_key(p)));
    let mut stmt = conn.prepare("SELECT path FROM snips")?;
    for path in stmt.query_map([], |r| r.get::<_, String>(0))? {
        live.insert(path_key(&path?));
    }
    let mut seen = HashSet::new();
    Ok(candidates
        .into_iter()
        .filter(|p| {
            let key = path_key(p);
            !live.contains(&key) && seen.insert(key)
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn thread(title: &str) -> NewThread {
        NewThread {
            title: title.into(),
            color: "#9ccbf2".into(),
            protocol: "fast-answer".into(),
            provider: ProviderId::Gemini,
            model: "gemini-test".into(),
        }
    }

    fn media(path: &str) -> MediaRef {
        MediaRef { path: path.into(), mime: "image/png".into(), width: 640, height: 480, t_ms: None }
    }

    fn capture(text: &str, image: &str) -> NewTurn {
        NewTurn {
            role: Role::User,
            kind: TurnKind::Capture,
            text: text.into(),
            media: vec![media(image)],
            clip_path: None,
            status: TurnStatus::Done,
            model: None,
            parent_turn_id: None,
        }
    }

    fn answer(text: &str, status: TurnStatus) -> NewTurn {
        NewTurn {
            role: Role::Assistant,
            kind: TurnKind::Answer,
            text: text.into(),
            media: vec![],
            clip_path: None,
            status,
            model: Some("gemini-test".into()),
            parent_turn_id: None,
        }
    }

    fn snip(path: &str) -> NewSnip {
        NewSnip { path: path.into(), width: 800, height: 600, mode: ClassicMode::Rect, saved_path: None }
    }

    fn search(db: &Db, text: &str) -> Vec<(HistoryKind, i64)> {
        db.list_history(&HistoryQuery { text: text.into(), ..Default::default() })
            .unwrap()
            .into_iter()
            .map(|item| (item.kind, item.id))
            .collect()
    }

    fn set_thread_time(db: &Db, id: i64, at: i64) {
        db.inner.conn.lock().execute("UPDATE threads SET created_at = ?2, updated_at = ?2 WHERE id = ?1", params![id, at]).unwrap();
    }

    fn set_snip_time(db: &Db, id: i64, at: i64) {
        db.inner.conn.lock().execute("UPDATE snips SET created_at = ?2 WHERE id = ?1", params![id, at]).unwrap();
    }

    /// Every search behaviour is checked against both the FTS5 index and the `LIKE` fallback.
    fn both_modes(test: impl Fn(&Db)) {
        let fts = Db::open_in_memory().unwrap();
        assert!(fts.inner.fts, "the bundled SQLite build is expected to have FTS5");
        test(&fts);
        let like = Db::setup(Connection::open_in_memory().unwrap(), false).unwrap();
        assert!(!like.inner.fts);
        test(&like);
    }

    #[test]
    fn thread_and_turn_round_trip() {
        let db = Db::open_in_memory().unwrap();
        let id = db.create_thread(thread("Window 1")).unwrap();
        let empty = db.get_thread(id).unwrap().unwrap();
        assert_eq!((empty.title.as_str(), empty.window_id, empty.turns.len()), ("Window 1", None, 0));
        assert_eq!(empty.provider, ProviderId::Gemini);
        assert_eq!(empty.created_at, empty.updated_at);

        let recording = NewTurn {
            role: Role::User,
            kind: TurnKind::Recording,
            text: String::new(),
            media: vec![
                MediaRef { path: "C:\\m\\k1.png".into(), mime: "image/png".into(), width: 1280, height: 720, t_ms: Some(0) },
                MediaRef { path: "C:\\m\\k2.png".into(), mime: "image/png".into(), width: 1280, height: 720, t_ms: Some(2500) },
            ],
            clip_path: Some("C:\\m\\clip.mp4".into()),
            status: TurnStatus::Done,
            model: None,
            parent_turn_id: None,
        };
        let cap = db.add_turn(id, capture("what is this?", "C:\\m\\a.png")).unwrap();
        let rec = db.add_turn(id, recording.clone()).unwrap();
        let ans = db.add_turn(id, answer("", TurnStatus::Pending)).unwrap();
        assert!(cap < rec && rec < ans);

        let got = db.get_turn(rec).unwrap().unwrap();
        assert_eq!(got.media, recording.media);
        assert_eq!(got.clip_path.as_deref(), Some("C:\\m\\clip.mp4"));
        assert_eq!((got.role, got.kind, got.status), (Role::User, TurnKind::Recording, TurnStatus::Done));

        db.update_turn(ans, "The ans", TurnStatus::Streaming, None).unwrap();
        assert_eq!(db.get_turn(ans).unwrap().unwrap().status, TurnStatus::Streaming);
        db.update_turn(ans, "The answer", TurnStatus::Error, Some("rate limited")).unwrap();
        let failed = db.get_turn(ans).unwrap().unwrap();
        assert_eq!((failed.text.as_str(), failed.status, failed.error.as_deref()), ("The answer", TurnStatus::Error, Some("rate limited")));
        assert_eq!(failed.model.as_deref(), Some("gemini-test"));
        db.update_turn(ans, "The answer", TurnStatus::Done, None).unwrap();
        assert_eq!(db.get_turn(ans).unwrap().unwrap().error, None);

        db.set_turn_text(cap, "what is this? (see the chart)").unwrap();
        db.set_thread_title(id, "Chart question").unwrap();
        db.set_thread_model(id, ProviderId::OpenaiCompat, "llava", "explain").unwrap();
        let full = db.get_thread(id).unwrap().unwrap();
        assert_eq!(full.title, "Chart question");
        assert_eq!((full.provider, full.model.as_str(), full.protocol.as_str()), (ProviderId::OpenaiCompat, "llava", "explain"));
        assert_eq!(full.turns.iter().map(|t| t.id).collect::<Vec<_>>(), vec![cap, rec, ans]);
        assert_eq!(full.turns[0].text, "what is this? (see the chart)");
        assert!(full.updated_at >= full.created_at);

        assert_eq!(db.delete_turn(rec).unwrap(), vec!["C:\\m\\k1.png", "C:\\m\\k2.png", "C:\\m\\clip.mp4"]);
        assert!(db.get_turn(rec).unwrap().is_none());
        assert_eq!(db.delete_turn(rec).unwrap(), Vec::<String>::new());
        assert_eq!(db.delete_thread(id).unwrap(), vec!["C:\\m\\a.png"]);
        assert!(db.get_thread(id).unwrap().is_none());
        assert!(db.get_turn(ans).unwrap().is_none(), "turns go with their thread");
    }

    #[test]
    fn missing_rows_are_errors_or_none() {
        let db = Db::open_in_memory().unwrap();
        assert!(db.get_thread(7).unwrap().is_none());
        assert!(db.get_turn(7).unwrap().is_none());
        assert!(db.get_snip(7).unwrap().is_none());
        assert!(db.last_snip().unwrap().is_none());
        assert!(db.add_turn(7, answer("x", TurnStatus::Done)).is_err());
        assert!(db.update_turn(7, "x", TurnStatus::Done, None).is_err());
        assert!(db.set_turn_text(7, "x").is_err());
        assert!(db.set_thread_title(7, "x").is_err());
        assert!(db.set_thread_model(7, ProviderId::Claude, "m", "p").is_err());
        assert!(db.set_snip_ocr(7, "x").is_err());
        assert!(db.set_snip_size(7, 1, 1).is_err());
        assert!(db.delete_thread(7).unwrap().is_empty());
        assert!(db.delete_snip(7).unwrap().is_empty());
    }

    #[test]
    fn snip_round_trip() {
        let db = Db::open_in_memory().unwrap();
        let first = db
            .add_snip(NewSnip {
                path: "C:\\m\\s1.png".into(),
                width: 320,
                height: 200,
                mode: ClassicMode::Freeform,
                saved_path: Some("C:\\Pictures\\Screenshots\\s1.png".into()),
            })
            .unwrap();
        assert_eq!(db.get_snip(first.id).unwrap().unwrap(), first);
        assert_eq!(first.ocr_text, None);
        let second = db.add_snip(snip("C:\\m\\s2.png")).unwrap();
        assert_eq!(db.last_snip().unwrap().unwrap().id, second.id);

        db.set_snip_ocr(first.id, "Total due 42").unwrap();
        db.set_snip_size(first.id, 300, 180).unwrap();
        let edited = db.get_snip(first.id).unwrap().unwrap();
        assert_eq!((edited.ocr_text.as_deref(), edited.width, edited.height), (Some("Total due 42"), 300, 180));
        assert_eq!(edited.mode, ClassicMode::Freeform);

        // Only the media file is returned: the auto-saved copy belongs to the user.
        assert_eq!(db.delete_snip(first.id).unwrap(), vec!["C:\\m\\s1.png"]);
        assert!(db.get_snip(first.id).unwrap().is_none());
        assert_eq!(db.last_snip().unwrap().unwrap().id, second.id);
    }

    #[test]
    fn file_database_persists_and_reopens() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("snipa.db");
        std::fs::File::create(&path).unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 0, "migration starts from an empty file");

        let (thread_id, turn_id, snip_id) = {
            let db = Db::open(&path).unwrap();
            let journal: String = db.inner.conn.lock().query_row("PRAGMA journal_mode", [], |r| r.get(0)).unwrap();
            assert_eq!(journal, "wal");
            let fk: i64 = db.inner.conn.lock().query_row("PRAGMA foreign_keys", [], |r| r.get(0)).unwrap();
            assert_eq!(fk, 1);
            let t = db.create_thread(thread("Persisted")).unwrap();
            db.add_turn(t, capture("q", "C:\\m\\p.png")).unwrap();
            let a = db.add_turn(t, answer("stored answer text", TurnStatus::Done)).unwrap();
            let s = db.add_snip(snip("C:\\m\\s.png")).unwrap();
            db.set_snip_ocr(s.id, "invoice number").unwrap();
            (t, a, s.id)
        };

        let db = Db::open(&path).unwrap();
        let version: i64 = db.inner.conn.lock().query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
        assert_eq!(version, MIGRATIONS.len() as i64);
        let reread = db.get_thread(thread_id).unwrap().unwrap();
        assert_eq!(reread.title, "Persisted");
        assert_eq!(reread.turns.len(), 2);
        assert_eq!(db.get_turn(turn_id).unwrap().unwrap().text, "stored answer text");
        assert_eq!(db.get_snip(snip_id).unwrap().unwrap().ocr_text.as_deref(), Some("invoice number"));
        assert_eq!(search(&db, "stored answer"), vec![(HistoryKind::Thread, thread_id)]);
        assert_eq!(search(&db, "invoice"), vec![(HistoryKind::Snip, snip_id)]);
        // Ids are never reused, so a stale `chat-t<id>` label can never open someone else's thread.
        db.delete_thread(thread_id).unwrap();
        assert!(db.create_thread(thread("Next")).unwrap() > thread_id);
    }

    #[test]
    fn refuses_a_database_from_a_newer_build() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("snipa.db");
        drop(Db::open(&path).unwrap());
        Connection::open(&path).unwrap().pragma_update(None, "user_version", 999).unwrap();
        let err = Db::open(&path).err().expect("must not open").to_string();
        assert!(err.contains("newer"), "{err}");
    }

    #[test]
    fn search_index_survives_switching_between_fts_and_like_builds() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("snipa.db");
        let id = {
            let db = Db::open_file(&path, false).unwrap();
            let id = db.create_thread(thread("Quarterly report")).unwrap();
            db.add_turn(id, answer("revenue grew", TurnStatus::Done)).unwrap();
            assert_eq!(search(&db, "revenue"), vec![(HistoryKind::Thread, id)]);
            id
        };
        {
            // First FTS-capable open builds the index from the rows already there.
            let db = Db::open(&path).unwrap();
            assert!(db.inner.fts);
            assert_eq!(search(&db, "revenue"), vec![(HistoryKind::Thread, id)]);
            assert_eq!(search(&db, "quarterly"), vec![(HistoryKind::Thread, id)]);
        }
        {
            // A build without FTS5 must still be able to write (the triggers are gone)...
            let db = Db::open_file(&path, false).unwrap();
            db.add_turn(id, answer("margins shrank", TurnStatus::Done)).unwrap();
            assert_eq!(search(&db, "margins"), vec![(HistoryKind::Thread, id)]);
        }
        // ...and what it wrote is indexed when FTS5 comes back.
        let db = Db::open(&path).unwrap();
        assert_eq!(search(&db, "margins"), vec![(HistoryKind::Thread, id)]);
    }

    #[test]
    fn history_merges_threads_and_snips_newest_first() {
        both_modes(|db| {
            let old = db.create_thread(thread("Old thread")).unwrap();
            db.add_turn(old, capture("", "C:\\m\\old-1.png")).unwrap();
            db.add_turn(old, capture("", "C:\\m\\old-2.png")).unwrap();
            db.add_turn(old, answer("First answer.\nMore detail.", TurnStatus::Done)).unwrap();
            db.add_turn(old, answer("\n\n  Latest answer line  \nand the rest", TurnStatus::Done)).unwrap();
            let s = db.add_snip(snip("C:\\m\\s.png")).unwrap();
            db.set_snip_ocr(s.id, "Line one\n  line   two").unwrap();
            let new = db.create_thread(thread("New thread")).unwrap();
            db.add_turn(new, capture("typed context", "C:\\m\\new.png")).unwrap();
            db.add_turn(new, answer("", TurnStatus::Pending)).unwrap();
            let empty = db.create_thread(thread("No turns yet")).unwrap();
            set_thread_time(db, old, 1_000);
            set_snip_time(db, s.id, 2_000);
            set_thread_time(db, new, 3_000);
            set_thread_time(db, empty, 4_000);

            let all = db.list_history(&HistoryQuery::default()).unwrap();
            assert_eq!(
                all.iter().map(|i| (i.kind, i.id)).collect::<Vec<_>>(),
                vec![(HistoryKind::Thread, new), (HistoryKind::Snip, s.id), (HistoryKind::Thread, old)],
                "newest first, and the thread without turns is hidden"
            );
            let (new_item, snip_item, old_item) = (&all[0], &all[1], &all[2]);
            assert_eq!(old_item.title, "Old thread");
            assert_eq!(old_item.preview, "Latest answer line");
            assert_eq!(old_item.thumb_path.as_deref(), Some("C:\\m\\old-1.png"));
            assert_eq!(old_item.color.as_deref(), Some("#9ccbf2"));
            assert_eq!((old_item.created_at, old_item.updated_at), (1_000, 1_000));
            assert_eq!(new_item.preview, "typed context", "no answer text yet: fall back to the newest text");
            assert_eq!(snip_item.title, "Rectangle snip 800 × 600");
            assert_eq!(snip_item.preview, "Line one line two");
            assert_eq!(snip_item.thumb_path.as_deref(), Some("C:\\m\\s.png"));
            assert_eq!(snip_item.color, None);
            assert_eq!((snip_item.created_at, snip_item.updated_at), (2_000, 2_000));

            let kinds = |kind| {
                db.list_history(&HistoryQuery { kind: Some(kind), ..Default::default() })
                    .unwrap()
                    .into_iter()
                    .map(|i| i.id)
                    .collect::<Vec<_>>()
            };
            assert_eq!(kinds(HistoryKind::Thread), vec![new, old]);
            assert_eq!(kinds(HistoryKind::Snip), vec![s.id]);

            let page = |limit, offset| {
                db.list_history(&HistoryQuery { limit, offset, ..Default::default() })
                    .unwrap()
                    .into_iter()
                    .map(|i| i.id)
                    .collect::<Vec<_>>()
            };
            assert_eq!(page(2, 0), vec![new, s.id]);
            assert_eq!(page(2, 2), vec![old]);
            assert_eq!(page(1, 1), vec![s.id]);
            assert!(page(5, 3).is_empty());
        });
    }

    #[test]
    fn search_is_case_insensitive_and_wildcards_are_literal() {
        both_modes(|db| {
            let title = db.create_thread(thread("Kubernetes Deployment YAML")).unwrap();
            db.add_turn(title, answer("looks fine", TurnStatus::Done)).unwrap();
            let percent = db.create_thread(thread("Battery")).unwrap();
            db.add_turn(percent, answer("Charge is at 100% now", TurnStatus::Done)).unwrap();
            let plain = db.create_thread(thread("Numbers")).unwrap();
            db.add_turn(plain, answer("Charge is at 1000 units", TurnStatus::Done)).unwrap();
            let underscore = db.create_thread(thread("Code")).unwrap();
            db.add_turn(underscore, capture("why does snake_case_name fail?", "C:\\m\\c.png")).unwrap();
            let spaced = db.create_thread(thread("Prose")).unwrap();
            db.add_turn(spaced, answer("snake case name is a style", TurnStatus::Done)).unwrap();
            let ocr = db.add_snip(snip("C:\\m\\o.png")).unwrap();
            db.set_snip_ocr(ocr.id, "Invoice #A_17 Total 50% off").unwrap();
            let no_text = db.add_snip(snip("C:\\m\\n.png")).unwrap();
            // Distinct, increasing timestamps so "newest first" is unambiguous.
            for (age, id) in [title, percent, plain, underscore, spaced].into_iter().enumerate() {
                set_thread_time(db, id, 1_000 + age as i64);
            }
            set_snip_time(db, ocr.id, 2_000);
            set_snip_time(db, no_text.id, 2_001);

            let t = |id| (HistoryKind::Thread, id);
            assert_eq!(search(db, "kubernetes"), vec![t(title)]);
            assert_eq!(search(db, "DEPLOYMENT yaml"), vec![t(title)]);
            assert_eq!(search(db, "  Deploy  "), vec![t(title)], "the query is trimmed");
            assert_eq!(search(db, "100%"), vec![t(percent)], "% must not act as a wildcard");
            assert_eq!(search(db, "at 100"), vec![t(plain), t(percent)]);
            assert_eq!(search(db, "snake_case"), vec![t(underscore)], "_ must not match any character");
            assert_eq!(search(db, "SNAKE CASE"), vec![t(spaced)]);
            assert_eq!(search(db, "50% off"), vec![(HistoryKind::Snip, ocr.id)]);
            assert_eq!(search(db, "a_17"), vec![(HistoryKind::Snip, ocr.id)]);
            // One and two character queries cannot use trigrams; they still work.
            assert_eq!(search(db, "%"), vec![(HistoryKind::Snip, ocr.id), t(percent)]);
            assert_eq!(search(db, "_"), vec![(HistoryKind::Snip, ocr.id), t(underscore)]);
            assert_eq!(search(db, "#a"), vec![(HistoryKind::Snip, ocr.id)]);
            assert!(search(db, "no such text anywhere").is_empty());
            assert!(search(db, "\"quoted\" 'text' \\ back").is_empty(), "odd characters are data, not syntax");
            assert_eq!(search(db, "").len(), 7);
            assert!(search(db, "").contains(&(HistoryKind::Snip, no_text.id)));

            let only_snips = db
                .list_history(&HistoryQuery { text: "50%".into(), kind: Some(HistoryKind::Thread), ..Default::default() })
                .unwrap();
            assert!(only_snips.is_empty(), "the kind filter applies to search results too");
        });
    }

    #[test]
    fn search_follows_edits_streaming_and_deletes() {
        both_modes(|db| {
            let id = db.create_thread(thread("Draft title")).unwrap();
            let cap = db.add_turn(id, capture("", "C:\\m\\c.png")).unwrap();
            let ans = db.add_turn(id, answer("", TurnStatus::Pending)).unwrap();
            let hit = vec![(HistoryKind::Thread, id)];

            db.update_turn(ans, "The mitochondria", TurnStatus::Streaming, None).unwrap();
            assert_eq!(search(db, "mitochondria"), hit, "an answer is searchable while it streams");
            db.update_turn(ans, "The mitochondria is the powerhouse", TurnStatus::Streaming, None).unwrap();
            assert_eq!(search(db, "powerhouse"), hit);
            db.update_turn(ans, "The mitochondria is the powerhouse of the cell", TurnStatus::Done, None).unwrap();
            assert_eq!(search(db, "of the cell"), hit);
            db.update_turn(ans, "Rewritten entirely", TurnStatus::Done, None).unwrap();
            assert!(search(db, "mitochondria").is_empty(), "old text leaves the index");
            assert_eq!(search(db, "rewritten"), hit);

            db.set_turn_text(cap, "explain the organelle").unwrap();
            assert_eq!(search(db, "organelle"), hit);
            db.set_turn_text(cap, "something else").unwrap();
            assert!(search(db, "organelle").is_empty());

            db.set_thread_title(id, "Cell biology").unwrap();
            assert!(search(db, "draft title").is_empty());
            assert_eq!(search(db, "cell bio"), hit);

            // Retrying an answer puts it back in flight; it must not vanish from search.
            db.update_turn(ans, "Second attempt", TurnStatus::Streaming, None).unwrap();
            assert!(search(db, "rewritten").is_empty());
            assert_eq!(search(db, "second attempt"), hit);
            assert_eq!(db.repair_interrupted().unwrap(), 1);
            assert_eq!(search(db, "second attempt"), hit);

            let s = db.add_snip(snip("C:\\m\\s.png")).unwrap();
            db.set_snip_ocr(s.id, "first reading").unwrap();
            db.set_snip_ocr(s.id, "second reading").unwrap();
            assert!(search(db, "first reading").is_empty());
            assert_eq!(search(db, "second reading"), vec![(HistoryKind::Snip, s.id)]);
            db.delete_snip(s.id).unwrap();
            assert!(search(db, "second reading").is_empty());

            db.delete_turn(ans).unwrap();
            assert!(search(db, "second attempt").is_empty());
            db.delete_thread(id).unwrap();
            assert!(search(db, "cell bio").is_empty());
            assert!(search(db, "").is_empty());
        });
    }

    #[test]
    fn repair_interrupted_cancels_only_in_flight_turns() {
        let db = Db::open_in_memory().unwrap();
        let id = db.create_thread(thread("Crash")).unwrap();
        let done = db.add_turn(id, answer("complete", TurnStatus::Done)).unwrap();
        let failed = db.add_turn(id, answer("", TurnStatus::Error)).unwrap();
        let pending = db.add_turn(id, answer("", TurnStatus::Pending)).unwrap();
        let streaming = db.add_turn(id, answer("half an ans", TurnStatus::Streaming)).unwrap();
        assert_eq!(db.repair_interrupted().unwrap(), 2);
        let status = |turn| db.get_turn(turn).unwrap().unwrap().status;
        assert_eq!(status(done), TurnStatus::Done);
        assert_eq!(status(failed), TurnStatus::Error);
        assert_eq!(status(pending), TurnStatus::Cancelled);
        assert_eq!(status(streaming), TurnStatus::Cancelled);
        assert_eq!(db.get_turn(streaming).unwrap().unwrap().text, "half an ans", "partial text is kept");
        assert_eq!(db.repair_interrupted().unwrap(), 0);
    }

    #[test]
    fn retention_boundaries() {
        let db = Db::open_in_memory().unwrap();
        let now = 100 * DAY_MS;
        let make_thread = |title: &str, age_ms: i64| {
            let id = db.create_thread(thread(title)).unwrap();
            db.add_turn(id, capture("", &format!("C:\\m\\{title}.png"))).unwrap();
            set_thread_time(&db, id, now - age_ms);
            id
        };
        let make_snip = |name: &str, age_ms: i64| {
            let s = db.add_snip(snip(&format!("C:\\m\\{name}.png"))).unwrap();
            set_snip_time(&db, s.id, now - age_ms);
            s.id
        };
        let fresh = make_thread("fresh", DAY_MS);
        let edge = make_thread("edge", 30 * DAY_MS);
        let stale = make_thread("stale", 30 * DAY_MS + 1);
        let live = make_thread("live", 90 * DAY_MS);
        let snip_edge = make_snip("snip-edge", 30 * DAY_MS);
        let snip_stale = make_snip("snip-stale", 30 * DAY_MS + 1);

        assert!(db.apply_retention_at(now, 0, &[]).unwrap().is_empty(), "0 days keeps everything");
        assert!(db.apply_retention(0, &[]).unwrap().is_empty());
        assert_eq!(search(&db, "").len(), 6);

        let mut removed = db.apply_retention_at(now, 30, &[live]).unwrap();
        removed.sort();
        assert_eq!(removed, vec!["C:\\m\\snip-stale.png", "C:\\m\\stale.png"]);
        assert!(db.get_thread(stale).unwrap().is_none());
        assert!(db.get_snip(snip_stale).unwrap().is_none());
        for kept in [fresh, edge, live] {
            assert!(db.get_thread(kept).unwrap().is_some());
        }
        assert!(db.get_snip(snip_edge).unwrap().is_some(), "exactly 30 days old is not yet older than 30 days");

        // Once the Window is closed its thread is ordinary history again.
        assert_eq!(db.apply_retention_at(now, 30, &[]).unwrap(), vec!["C:\\m\\live.png"]);
        assert!(db.apply_retention_at(now, 30, &[]).unwrap().is_empty());
        // The real clock: everything here is decades old.
        assert_eq!(db.apply_retention(1, &[fresh]).unwrap().len(), 2);
        assert!(db.get_thread(fresh).unwrap().is_some() && db.get_thread(edge).unwrap().is_none());
    }

    #[test]
    fn purge_keeps_live_threads() {
        let db = Db::open_in_memory().unwrap();
        let live = db.create_thread(thread("Live window")).unwrap();
        db.add_turn(live, capture("", "C:\\m\\live.png")).unwrap();
        let gone = db.create_thread(thread("Closed window")).unwrap();
        db.add_turn(gone, capture("", "C:\\m\\gone.png")).unwrap();
        let mut clip = capture("", "C:\\m\\frame.png");
        clip.clip_path = Some("C:\\m\\clip.mp4".into());
        db.add_turn(gone, clip).unwrap();
        let s = db.add_snip(snip("C:\\m\\snip.png")).unwrap();

        let mut removed = db.purge(&[live]).unwrap();
        removed.sort();
        assert_eq!(removed, vec!["C:\\m\\clip.mp4", "C:\\m\\frame.png", "C:\\m\\gone.png", "C:\\m\\snip.png"]);
        assert!(db.get_thread(gone).unwrap().is_none());
        assert!(db.get_snip(s.id).unwrap().is_none());
        assert_eq!(db.get_thread(live).unwrap().unwrap().turns.len(), 1);
        assert_eq!(search(&db, ""), vec![(HistoryKind::Thread, live)]);

        assert_eq!(db.purge(&[]).unwrap(), vec!["C:\\m\\live.png"]);
        assert!(search(&db, "").is_empty());
    }

    #[test]
    fn shared_media_is_only_released_with_its_last_owner() {
        let db = Db::open_in_memory().unwrap();
        // "Ask AI" on a classic snip: the capture turn points at the snip's own PNG.
        let s = db.add_snip(snip("C:\\media\\snips\\shot.png")).unwrap();
        let asked = db.create_thread(thread("Ask AI")).unwrap();
        db.add_turn(asked, capture("", "c:/media/snips/SHOT.png")).unwrap();
        let again = db.add_turn(asked, capture("", "C:\\media\\snips\\shot.png")).unwrap();

        assert!(db.delete_turn(again).unwrap().is_empty(), "the snip and another turn still use the file");
        assert!(db.delete_snip(s.id).unwrap().is_empty(), "the thread still shows the file");
        assert_eq!(db.delete_thread(asked).unwrap(), vec!["c:/media/snips/SHOT.png"]);

        // The same file listed twice inside one deletion comes back once.
        let twice = db.create_thread(thread("Twice")).unwrap();
        db.add_turn(twice, capture("", "C:\\m\\same.png")).unwrap();
        db.add_turn(twice, capture("", "C:\\m\\same.png")).unwrap();
        assert_eq!(db.purge(&[]).unwrap(), vec!["C:\\m\\same.png"]);
    }

    #[test]
    fn add_turn_bumps_thread_activity() {
        let db = Db::open_in_memory().unwrap();
        let id = db.create_thread(thread("Activity")).unwrap();
        set_thread_time(&db, id, 5);
        let ans = db.add_turn(id, answer("", TurnStatus::Pending)).unwrap();
        let after_add = db.get_thread(id).unwrap().unwrap();
        assert_eq!(after_add.created_at, 5);
        assert!(after_add.updated_at > 5);

        db.inner.conn.lock().execute("UPDATE threads SET updated_at = 5", []).unwrap();
        db.update_turn(ans, "partial", TurnStatus::Streaming, None).unwrap();
        assert_eq!(db.get_thread(id).unwrap().unwrap().updated_at, 5, "deltas do not touch the thread row");
        db.update_turn(ans, "final", TurnStatus::Done, None).unwrap();
        assert!(db.get_thread(id).unwrap().unwrap().updated_at > 5);
    }

    #[test]
    fn concurrent_use_from_several_threads() {
        let dir = tempfile::tempdir().unwrap();
        let db = Db::open(&dir.path().join("snipa.db")).unwrap();
        const WORKERS: usize = 8;
        const TURNS: usize = 25;
        let handles: Vec<_> = (0..WORKERS)
            .map(|w| {
                let db = db.clone();
                std::thread::spawn(move || {
                    let id = db.create_thread(thread(&format!("worker {w}"))).unwrap();
                    for n in 0..TURNS {
                        let turn = db.add_turn(id, answer("", TurnStatus::Streaming)).unwrap();
                        db.update_turn(turn, &format!("worker {w} answer {n}"), TurnStatus::Done, None).unwrap();
                        assert_eq!(db.get_turn(turn).unwrap().unwrap().thread_id, id);
                        if n % 5 == 0 {
                            db.list_history(&HistoryQuery { text: "answer".into(), ..Default::default() }).unwrap();
                            db.add_snip(snip(&format!("C:\\m\\{w}-{n}.png"))).unwrap();
                        }
                    }
                    id
                })
            })
            .collect();
        let ids: Vec<i64> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        assert_eq!(ids.iter().collect::<HashSet<_>>().len(), WORKERS);
        for (w, id) in ids.iter().enumerate() {
            let t = db.get_thread(*id).unwrap().unwrap();
            assert_eq!(t.turns.len(), TURNS);
            assert!(t.turns.iter().enumerate().all(|(n, turn)| turn.text == format!("worker {w} answer {n}")));
        }
        let listed = db.list_history(&HistoryQuery { kind: Some(HistoryKind::Snip), ..Default::default() }).unwrap();
        assert_eq!(listed.len(), WORKERS * 5);
        assert_eq!(search(&db, "worker 3 answer 24"), vec![(HistoryKind::Thread, ids[3])]);
    }

    #[test]
    fn preview_and_limits_are_bounded() {
        let db = Db::open_in_memory().unwrap();
        let id = db.create_thread(thread("Long")).unwrap();
        db.add_turn(id, answer(&"é".repeat(500), TurnStatus::Done)).unwrap();
        let item = &db.list_history(&HistoryQuery::default()).unwrap()[0];
        assert_eq!(item.preview.chars().count(), PREVIEW_CHARS + 1);
        assert!(item.preview.ends_with('…'));

        for n in 0..(DEFAULT_HISTORY_LIMIT + 5) {
            db.add_snip(snip(&format!("C:\\m\\{n}.png"))).unwrap();
        }
        assert_eq!(db.list_history(&HistoryQuery::default()).unwrap().len(), DEFAULT_HISTORY_LIMIT as usize);
        let huge = HistoryQuery { limit: u32::MAX, ..Default::default() };
        assert_eq!(db.list_history(&huge).unwrap().len(), DEFAULT_HISTORY_LIMIT as usize + 6);
    }

    #[test]
    fn like_escaping() {
        assert_eq!(escape_like("50%_a\\b"), "50\\%\\_a\\\\b");
        assert_eq!(escape_like("plain"), "plain");
    }
}
