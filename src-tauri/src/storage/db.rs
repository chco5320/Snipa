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
    pub saved_path: Option<String>,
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
    // 3: folder capture output path per turn (for reveal-in-Explorer, static filename display, and delete).
    "ALTER TABLE turns ADD COLUMN saved_path TEXT;",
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

const TURN_COLUMNS: &str = "id, thread_id, role, kind, text, media, clip_path, saved_path, status, error, model, parent_turn_id, created_at";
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
            "INSERT INTO turns (thread_id, role, kind, text, media, clip_path, saved_path, status, model, parent_turn_id, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                thread_id,
                enum_text(&turn.role)?,
                enum_text(&turn.kind)?,
                turn.text,
                media,
                turn.clip_path,
                turn.saved_path,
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
        let (media, _) = self.delete_turns(&[turn_id])?;
        Ok(media)
    }

    /// Delete a group of turns in one transaction. Returns `(unreferenced_media_paths, saved_paths)`
    /// where `saved_paths` are external folder capture files owned by those deleted turns.
    pub fn delete_turns(&self, turn_ids: &[i64]) -> anyhow::Result<(Vec<String>, Vec<String>)> {
        if turn_ids.is_empty() {
            return Ok((Vec::new(), Vec::new()));
        }
        let mut conn = self.inner.conn.lock();
        let tx = conn.transaction()?;
        let mut media_paths = Vec::new();
        let mut saved_paths = Vec::new();
        for &turn_id in turn_ids {
            collect_turn_media(&tx, "id = ?1", turn_id, &mut media_paths)?;
            let saved: Option<String> = tx
                .prepare_cached("SELECT saved_path FROM turns WHERE id = ?1")?
                .query_row([turn_id], |r| r.get(0))
                .optional()?
                .flatten();
            if let Some(p) = saved.filter(|s| !s.trim().is_empty()) {
                saved_paths.push(p);
            }
        }
        for &turn_id in turn_ids {
            tx.execute("DELETE FROM turns WHERE id = ?1", [turn_id])?;
        }
        let media_paths = unreferenced(&tx, media_paths)?;
        // Also avoid returning a saved_path if another surviving turn somehow points at it.
        let mut remaining_saved = HashSet::new();
        {
            let mut stmt = tx.prepare("SELECT saved_path FROM turns WHERE saved_path IS NOT NULL")?;
            for path in stmt.query_map([], |r| r.get::<_, String>(0))? {
                remaining_saved.insert(path_key(&path?));
            }
        }
        let mut seen_saved = HashSet::new();
        let saved_paths: Vec<String> = saved_paths
            .into_iter()
            .filter(|p| {
                let k = path_key(p);
                !remaining_saved.contains(&k) && seen_saved.insert(k)
            })
            .collect();
        tx.commit()?;
        Ok((media_paths, saved_paths))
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

        let id_match: Option<i64> = needle.strip_prefix('#').unwrap_or(needle).trim().parse::<i64>().ok().filter(|&n| n > 0);
        let (thread_filter, snip_filter) = if needle.is_empty() {
            ("1".to_string(), "1".to_string())
        } else {
            let (tf, sf) = if use_fts {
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
            match id_match {
                Some(id) => (format!("({tf} OR t.id = {id})"), format!("({sf} OR s.id = {id})")),
                None => (tf.to_string(), sf.to_string()),
            }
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

    /// Prune classic snips by age (`max_age_days`, 0 = off) and/or count (`max_count`, 0 = unlimited).
    /// Returns `(unreferenced_internal_paths, saved_copy_paths, deleted_snip_count)`.
    pub fn prune_snips(&self, max_age_days: u32, max_count: u32) -> anyhow::Result<(Vec<String>, Vec<String>, usize)> {
        self.prune_snips_at(now_ms(), max_age_days, max_count)
    }

    /// [`Db::prune_snips`] against an explicit clock (Unix ms).
    pub fn prune_snips_at(&self, now_ms: i64, max_age_days: u32, max_count: u32) -> anyhow::Result<(Vec<String>, Vec<String>, usize)> {
        if max_age_days == 0 && max_count == 0 {
            return Ok((Vec::new(), Vec::new(), 0));
        }
        let mut conn = self.inner.conn.lock();
        let tx = conn.transaction()?;
        let mut to_delete: Vec<(i64, String, Option<String>)> = Vec::new();
        let mut seen = HashSet::new();

        if max_age_days > 0 {
            let cutoff = now_ms - i64::from(max_age_days) * DAY_MS;
            let mut stmt = tx.prepare("SELECT id, path, saved_path FROM snips WHERE created_at < ?1")?;
            let rows = stmt.query_map([cutoff], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?)))?;
            for row in rows {
                let (id, path, saved) = row?;
                if seen.insert(id) {
                    to_delete.push((id, path, saved));
                }
            }
        }

        if max_count > 0 {
            let mut stmt = tx.prepare("SELECT id, path, saved_path FROM snips ORDER BY created_at DESC, id DESC")?;
            let rows: Vec<(i64, String, Option<String>)> = stmt
                .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?)))?
                .collect::<Result<_, _>>()?;
            let mut kept = 0u32;
            for (id, path, saved) in rows {
                if seen.contains(&id) {
                    continue;
                }
                if kept < max_count {
                    kept += 1;
                } else {
                    seen.insert(id);
                    to_delete.push((id, path, saved));
                }
            }
        }

        if to_delete.is_empty() {
            return Ok((Vec::new(), Vec::new(), 0));
        }

        let deleted_count = to_delete.len();
        let mut internal_paths = Vec::with_capacity(deleted_count);
        let mut saved_paths = Vec::new();
        for (id, path, saved) in to_delete {
            tx.execute("DELETE FROM snips WHERE id = ?1", [id])?;
            internal_paths.push(path);
            if let Some(s) = saved.filter(|p| !p.trim().is_empty()) {
                saved_paths.push(s);
            }
        }
        let internal_paths = unreferenced(&tx, internal_paths)?;
        tx.commit()?;
        Ok((internal_paths, saved_paths, deleted_count))
    }

    /// Lowercased, backslash-normalized set of all media paths currently referenced by any turn or snip.
    pub fn referenced_media_keys(&self) -> anyhow::Result<HashSet<String>> {
        let conn = self.inner.conn.lock();
        let mut live = HashSet::new();
        let mut remaining = Vec::new();
        collect_turn_media(&conn, "(media <> '[]' OR clip_path IS NOT NULL) AND ?1 = 0", 0, &mut remaining)?;
        live.extend(remaining.iter().map(|p| path_key(p)));
        let mut stmt = conn.prepare("SELECT path FROM snips")?;
        for path in stmt.query_map([], |r| r.get::<_, String>(0))? {
            live.insert(path_key(&path?));
        }
        Ok(live)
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
    saved_path: Option<String>,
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
        saved_path: r.get(7)?,
        status: r.get(8)?,
        error: r.get(9)?,
        model: r.get(10)?,
        parent_turn_id: r.get(11)?,
        created_at: r.get(12)?,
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
            saved_path: self.saved_path,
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
