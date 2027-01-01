//! Keeps downloads in SQLite, so they survive a crash or restart.

use std::path::{Path, PathBuf};

use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions};
use sqlx::{Connection, Row};

use crate::http::Probe;
use crate::plan::Chunk;
use crate::{Options, Result, State};

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS download (
  id INTEGER PRIMARY KEY, url TEXT NOT NULL, headers TEXT NOT NULL, state TEXT NOT NULL, error TEXT,
  path TEXT, size INTEGER, ranges INTEGER, etag TEXT, modified TEXT
);
CREATE TABLE IF NOT EXISTS chunk (
  download_id INTEGER NOT NULL REFERENCES download(id) ON DELETE CASCADE,
  start INTEGER NOT NULL, len INTEGER NOT NULL, done INTEGER NOT NULL, adapter TEXT,
  PRIMARY KEY (download_id, start)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS setting (key TEXT PRIMARY KEY, value TEXT NOT NULL) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS usage (adapter TEXT NOT NULL, day TEXT NOT NULL, bytes INTEGER NOT NULL, PRIMARY KEY (adapter, day)) WITHOUT ROWID;
";

#[derive(Clone, Debug)]
pub struct Saved {
    pub id: i64,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub options: Options,
    pub state: State,
    pub error: Option<String>,
    /// Both are set once the server has answered.
    pub path: Option<PathBuf>,
    pub probe: Option<Probe>,
    pub chunks: Vec<Chunk>,
}

pub struct Store(SqlitePool);

impl Store {
    pub async fn open(path: &Path) -> Result<Self> {
        let options = SqliteConnectOptions::new().filename(path).create_if_missing(true).journal_mode(SqliteJournalMode::Wal).foreign_keys(true);
        let pool = SqlitePoolOptions::new().max_connections(4).connect_with(options).await?;
        sqlx::raw_sql(SCHEMA).execute(&pool).await?;
        // Phase 1 lists don't have this column yet.
        let known: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM pragma_table_info('download') WHERE name = 'options'").fetch_one(&pool).await?;
        if known == 0 {
            sqlx::raw_sql("ALTER TABLE download ADD COLUMN options TEXT NOT NULL DEFAULT '{}'").execute(&pool).await?;
        }
        Ok(Store(pool))
    }

    pub async fn add(&self, url: &str, headers: &[(String, String)], options: &Options) -> Result<i64> {
        let r = sqlx::query("INSERT INTO download (url, headers, options, state) VALUES (?, ?, ?, 'queued')")
            .bind(url)
            .bind(serde_json::to_string(headers).unwrap_or_default())
            .bind(serde_json::to_string(options).unwrap_or_default())
            .execute(&self.0)
            .await?;
        Ok(r.last_insert_rowid())
    }

    pub async fn save(&self, d: &Saved) -> Result<()> {
        let mut c = self.0.acquire().await?;
        let mut t = c.begin().await?;
        let p = d.probe.as_ref();
        sqlx::query("UPDATE download SET headers = CASE WHEN ? THEN '[]' ELSE headers END, options = ?, state = ?, error = ?, path = ?, size = ?, ranges = ?, etag = ?, modified = ? WHERE id = ?")
            // Cookies and the like aren't needed any more.
            .bind(d.state == State::Done)
            .bind(serde_json::to_string(&d.options).unwrap_or_default())
            .bind(d.state.as_str())
            .bind(&d.error)
            .bind(d.path.as_ref().map(|p| p.to_string_lossy().into_owned()))
            .bind(p.and_then(|p| p.size).map(|s| s as i64))
            .bind(p.map(|p| p.ranges))
            .bind(p.and_then(|p| p.etag.as_ref()))
            .bind(p.and_then(|p| p.modified.as_ref()))
            .bind(d.id)
            .execute(&mut *t)
            .await?;
        sqlx::query("DELETE FROM chunk WHERE download_id = ?").bind(d.id).execute(&mut *t).await?;
        // shortcut: rewrites every chunk each time, fine up to some thousand; write only changed ones for files over 50 GB.
        for c in &d.chunks {
            sqlx::query("INSERT INTO chunk (download_id, start, len, done, adapter) VALUES (?, ?, ?, ?, ?)")
                .bind(d.id)
                .bind(c.start as i64)
                // An unknown length is u64::MAX, which SQLite can't hold.
                .bind(c.len.min(i64::MAX as u64) as i64)
                .bind(c.done as i64)
                .bind(&c.adapter)
                .execute(&mut *t)
                .await?;
        }
        t.commit().await?;
        Ok(())
    }

    pub async fn load(&self) -> Result<Vec<Saved>> {
        let mut out = vec![];
        for r in sqlx::query("SELECT * FROM download ORDER BY id").fetch_all(&self.0).await? {
            let id: i64 = r.try_get("id")?;
            let chunks = sqlx::query("SELECT * FROM chunk WHERE download_id = ? ORDER BY start").bind(id).fetch_all(&self.0).await?;
            let chunks = chunks
                .iter()
                .map(|c| {
                    Ok(Chunk {
                        start: c.try_get::<i64, _>("start")? as u64,
                        len: match c.try_get::<i64, _>("len")? {
                            i64::MAX => u64::MAX,
                            n => n as u64,
                        },
                        done: c.try_get::<i64, _>("done")? as u64,
                        adapter: c.try_get("adapter")?,
                    })
                })
                .collect::<std::result::Result<_, sqlx::Error>>()?;
            let ranges: Option<bool> = r.try_get("ranges")?;
            let probe = match ranges {
                Some(ranges) => Some(Probe {
                    size: r.try_get::<Option<i64>, _>("size")?.map(|s| s as u64),
                    ranges,
                    etag: r.try_get("etag")?,
                    modified: r.try_get("modified")?,
                    disposition: None,
                    kind: None,
                }),
                None => None,
            };
            out.push(Saved {
                id,
                url: r.try_get("url")?,
                headers: serde_json::from_str(r.try_get("headers")?).unwrap_or_default(),
                options: serde_json::from_str(r.try_get("options")?).unwrap_or_default(),
                state: State::parse(r.try_get("state")?),
                error: r.try_get("error")?,
                path: r.try_get::<Option<String>, _>("path")?.map(PathBuf::from),
                probe,
                chunks,
            });
        }
        Ok(out)
    }

    pub async fn remove(&self, id: i64) -> Result<()> {
        sqlx::query("DELETE FROM download WHERE id = ?").bind(id).execute(&self.0).await?;
        Ok(())
    }

    pub async fn settings(&self) -> Result<Vec<(String, String)>> {
        Ok(sqlx::query_as("SELECT key, value FROM setting").fetch_all(&self.0).await?)
    }

    pub async fn set(&self, key: &str, value: &impl serde::Serialize) -> Result<()> {
        let value = serde_json::to_string(value).unwrap_or_default();
        sqlx::query("INSERT OR REPLACE INTO setting (key, value) VALUES (?, ?)").bind(key).bind(value).execute(&self.0).await?;
        Ok(())
    }

    /// Adapter, day as `2027-01-31`, bytes.
    pub async fn usage(&self) -> Result<Vec<(String, String, i64)>> {
        Ok(sqlx::query_as("SELECT adapter, day, bytes FROM usage").fetch_all(&self.0).await?)
    }

    pub async fn set_usage(&self, adapter: &str, day: &str, bytes: u64) -> Result<()> {
        sqlx::query("INSERT OR REPLACE INTO usage (adapter, day, bytes) VALUES (?, ?, ?)").bind(adapter).bind(day).bind(bytes as i64).execute(&self.0).await?;
        Ok(())
    }
}
